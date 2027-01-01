use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::{mem, time::Duration};

use anyhow::{Result, anyhow};
use futures::future::BoxFuture;
use futures::{AsyncReadExt as _, FutureExt as _, TryStreamExt as _};
use gpui::http_client::{
    self, AsyncBody, HttpClient, RedirectPolicy, RequestTimeout, Response, Url, http,
};
use reqwest::header::{HeaderMap, HeaderValue};
use reqwest::redirect;
use tokio::task::AbortHandle;

static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();

pub(crate) fn runtime() -> &'static tokio::runtime::Runtime {
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("Tokio 런타임 초기화 실패")
    })
}

pub(crate) fn tls(alpn: &[&[u8]]) -> anyhow::Result<std::sync::Arc<rustls::ClientConfig>> {
    use rustls_platform_verifier::BuilderVerifierExt as _;
    #[allow(deprecated)]
    let provider = std::sync::Arc::new(rustls::crypto::ring::default_provider());
    let mut config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_platform_verifier()?
        .with_no_client_auth();
    config.alpn_protocols = alpn.iter().map(|protocol| protocol.to_vec()).collect();
    Ok(std::sync::Arc::new(config))
}

pub struct Client {
    headers: HeaderMap,
    user_agent: HeaderValue,
    tls: std::sync::Arc<rustls::ClientConfig>,
    clients: Mutex<HashMap<Option<RedirectPolicy>, reqwest::Client>>,
}

impl Client {
    pub fn new(user_agent: &str) -> Result<Self> {
        let user_agent = HeaderValue::from_str(user_agent)?;
        let mut headers = HeaderMap::new();
        headers.insert(http::header::USER_AGENT, user_agent.clone());
        runtime();
        let client = Self {
            headers,
            user_agent,
            tls: tls(&[b"h2", b"http/1.1"])?,
            clients: Mutex::default(),
        };
        client.client(None)?;
        Ok(client)
    }

    fn client(&self, policy: Option<&RedirectPolicy>) -> reqwest::Result<reqwest::Client> {
        let mut clients = self.clients.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(client) = clients.get(&policy.cloned()) {
            return Ok(client.clone());
        }
        let redirect = match policy {
            None => redirect::Policy::default(),
            Some(RedirectPolicy::NoFollow) => redirect::Policy::none(),
            Some(RedirectPolicy::FollowLimit(limit)) => redirect::Policy::limited(*limit as usize),
            Some(RedirectPolicy::FollowAll) => redirect::Policy::limited(100),
        };
        let client = reqwest::Client::builder()
            .use_preconfigured_tls((*self.tls).clone())
            .connect_timeout(Duration::from_secs(10))
            .tcp_keepalive(Duration::from_secs(30))
            .pool_idle_timeout(Duration::from_secs(30))
            .http2_keep_alive_interval(Duration::from_secs(15))
            .http2_keep_alive_timeout(Duration::from_secs(10))
            .http2_keep_alive_while_idle(true)
            .default_headers(self.headers.clone())
            .redirect(redirect)
            .build()?;
        clients.insert(policy.cloned(), client.clone());
        Ok(client)
    }
}

struct AbortOnDrop(AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl HttpClient for Client {
    fn proxy(&self) -> Option<&Url> {
        None
    }

    fn user_agent(&self) -> Option<&HeaderValue> {
        Some(&self.user_agent)
    }

    fn send(
        &self,
        request: http::Request<AsyncBody>,
    ) -> BoxFuture<'static, Result<Response<AsyncBody>>> {
        let (parts, body) = request.into_parts();
        let client = match self.client(parts.extensions.get::<RedirectPolicy>()) {
            Ok(client) => client,
            Err(error) => return futures::future::ready(Err(error.into())).boxed(),
        };
        let mut builder = client
            .request(parts.method, parts.uri.to_string())
            .headers(parts.headers);
        if let Some(timeout) = parts.extensions.get::<RequestTimeout>() {
            builder = builder.timeout(timeout.0);
        }
        let request = builder.body(match body.0 {
            http_client::Inner::Empty => reqwest::Body::default(),
            http_client::Inner::Bytes(cursor) => cursor.into_inner().into(),
            http_client::Inner::AsyncReader(reader) => reqwest::Body::wrap_stream(
                futures::stream::try_unfold(reader, |mut reader| async move {
                    let mut chunk = vec![0; 4096];
                    let n = reader.read(&mut chunk).await?;
                    if n == 0 {
                        return Ok::<_, std::io::Error>(None);
                    }
                    chunk.truncate(n);
                    Ok(Some((chunk, reader)))
                }),
            ),
        });
        async move {
            let task = runtime().spawn(request.send());
            let _abort = AbortOnDrop(task.abort_handle());
            let mut response = task.await??;
            let headers = mem::take(response.headers_mut());
            let mut builder = http::Response::builder()
                .status(response.status().as_u16())
                .version(response.version());
            *builder.headers_mut().unwrap() = headers;
            let body = response
                .bytes_stream()
                .map_err(std::io::Error::other)
                .into_async_read();
            builder
                .body(AsyncBody::from_reader(body))
                .map_err(|e| anyhow!(e))
        }
        .boxed()
    }
}
