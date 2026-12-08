use std::collections::HashMap;
use std::fmt;
use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener};
use std::sync::Arc;

use anyhow::{Context as _, Result, anyhow, bail};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use futures::AsyncReadExt as _;
use futures::lock::Mutex;
use gpui::http_client::{AsyncBody, HttpClient, Request, Response, StatusCode, http};
use gpui::{App, AsyncApp, Global, Task};
use sha2::{Digest, Sha256};
use socket2::{Domain, Socket, Type};
use url::Url;

const ISSUER: &str = env!("CIART_AUTH_URL");
const CLIENT_ID: &str = env!("CIART_AUTH_CLIENT_ID");

pub struct Tokens {
    access_token: String,
    refresh_token: Option<String>,
}

#[derive(Clone)]
pub struct Session(Arc<Mutex<String>>);

impl Global for Session {}

#[derive(Debug)]
pub struct SignedOut;

impl fmt::Display for SignedOut {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("로그인이 만료되었습니다")
    }
}

impl std::error::Error for SignedOut {}

impl Session {
    pub async fn send(
        &self,
        cx: &AsyncApp,
        request: impl Fn(http::request::Builder) -> http::Result<Request<AsyncBody>>,
    ) -> Result<Response<AsyncBody>> {
        let http = cx.update(|cx| cx.http_client());
        let mut token = self.0.lock().await.clone();
        let mut renewals = 0;
        loop {
            let builder = Request::builder().header("Authorization", format!("Bearer {token}"));
            let response = http.send(request(builder)?).await?;
            if response.status() != StatusCode::UNAUTHORIZED || renewals == 2 {
                return Ok(response);
            }
            renewals += 1;
            let mut current = self.0.lock().await;
            if *current == token {
                *current = renew(cx, Some(&token)).await?;
            }
            token = current.clone();
        }
    }
}

pub struct Pending {
    pub authorize_url: String,
    listener: TcpListener,
    redirect_uri: String,
    verifier: String,
    state: String,
}

fn random_token() -> String {
    URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>())
}

fn bind_loopback() -> Result<TcpListener> {
    let socket = Socket::new(Domain::IPV4, Type::STREAM, None)?;
    #[cfg(windows)]
    exclusive_address_use(&socket)?;
    socket.bind(&SocketAddr::from(([127, 0, 0, 1], 0)).into())?;
    socket.listen(128)?;
    Ok(socket.into())
}

#[cfg(windows)]
fn exclusive_address_use(socket: &Socket) -> Result<()> {
    use std::os::windows::io::AsRawSocket;
    use windows_sys::Win32::Networking::WinSock::{SO_EXCLUSIVEADDRUSE, SOL_SOCKET, setsockopt};

    let enable: i32 = 1;
    let result = unsafe {
        setsockopt(
            socket.as_raw_socket() as _,
            SOL_SOCKET,
            SO_EXCLUSIVEADDRUSE,
            (&raw const enable).cast(),
            size_of::<i32>() as i32,
        )
    };
    if result != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}

pub fn start() -> Result<Pending> {
    let listener = bind_loopback()?;
    let redirect_uri = format!(
        "http://127.0.0.1:{}/callback",
        listener.local_addr()?.port()
    );
    let verifier = random_token();
    let state = random_token();
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(&verifier));
    let authorize_url = Url::parse_with_params(
        &format!("{ISSUER}/oauth2/auth"),
        [
            ("response_type", "code"),
            ("client_id", CLIENT_ID),
            ("redirect_uri", &redirect_uri),
            ("scope", "openid offline_access"),
            ("state", &state),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
        ],
    )?
    .into();
    Ok(Pending {
        authorize_url,
        listener,
        redirect_uri,
        verifier,
        state,
    })
}

async fn request_token(http: Arc<dyn HttpClient>, form: &[(&str, &str)]) -> Result<Tokens> {
    let form = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("client_id", CLIENT_ID)
        .extend_pairs(form)
        .finish();
    let request = Request::post(format!("{ISSUER}/oauth2/token"))
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(AsyncBody::from(form))?;
    let mut response = http.send(request).await?;
    let mut body = Vec::new();
    response.body_mut().read_to_end(&mut body).await?;
    if !response.status().is_success() {
        return Err(anyhow!("{}", String::from_utf8_lossy(&body)).context(response.status()));
    }
    let body: serde_json::Value = serde_json::from_slice(&body)?;
    Ok(Tokens {
        access_token: body["access_token"]
            .as_str()
            .context("access_token 없음")?
            .to_owned(),
        refresh_token: body["refresh_token"].as_str().map(str::to_owned),
    })
}

async fn refresh(http: Arc<dyn HttpClient>, refresh_token: &str) -> Result<Tokens> {
    request_token(
        http,
        &[
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
        ],
    )
    .await
    .map_err(
        |error| match error.downcast_ref::<StatusCode>().map(StatusCode::as_u16) {
            Some(400 | 401) => SignedOut.into(),
            _ => error,
        },
    )
}

fn save(access_token: &str, refresh_token: &str, cx: &App) -> Task<Result<()>> {
    cx.write_credentials(
        ISSUER,
        "tokens",
        format!("{access_token}\n{refresh_token}").as_bytes(),
    )
}

fn parse_stored(stored: Vec<u8>) -> Result<(String, String)> {
    let stored = String::from_utf8(stored)?;
    Ok(match stored.split_once('\n') {
        Some((access_token, refresh_token)) => (access_token.to_owned(), refresh_token.to_owned()),
        None => (String::new(), stored),
    })
}

fn lock_file() -> std::io::Result<File> {
    File::options()
        .create(true)
        .write(true)
        .truncate(false)
        .open(std::env::temp_dir().join("ciart-studio-auth.lock"))
}

async fn lock_refresh(cx: &AsyncApp) -> Option<File> {
    cx.background_executor()
        .spawn(async {
            let file = lock_file().ok()?;
            file.lock().ok()?;
            Some(file)
        })
        .await
}

async fn renew(cx: &AsyncApp, expired: Option<&str>) -> Result<String> {
    let result = renew_locked(cx, expired).await;
    if result.as_ref().is_err_and(|error| error.is::<SignedOut>()) {
        cx.update(sign_out);
    }
    result
}

async fn renew_locked(cx: &AsyncApp, expired: Option<&str>) -> Result<String> {
    let _lock = lock_refresh(cx).await;
    let stored = cx.update(|cx| cx.read_credentials(ISSUER)).await?;
    let (access_token, refresh_token) = parse_stored(stored.context(SignedOut)?.1)?;
    if !access_token.is_empty() && expired != Some(access_token.as_str()) {
        return Ok(access_token);
    }
    let tokens = refresh(cx.update(|cx| cx.http_client()), &refresh_token).await?;
    let refresh_token = tokens.refresh_token.unwrap_or(refresh_token);
    cx.update(|cx| save(&tokens.access_token, &refresh_token, cx))
        .await?;
    Ok(tokens.access_token)
}

pub fn sign_in(tokens: Tokens, cx: &mut App) {
    if let Some(refresh_token) = &tokens.refresh_token {
        save(&tokens.access_token, refresh_token, cx).detach();
    }
    cx.set_global(Session(Arc::new(Mutex::new(tokens.access_token))));
}

pub fn sign_out(cx: &mut App) {
    cx.delete_credentials(ISSUER).detach();
    if cx.has_global::<Session>() {
        cx.remove_global::<Session>();
    }
}

pub fn restore(cx: &mut App) {
    cx.spawn(async move |cx| match renew(cx, None).await {
        Ok(token) => cx.update(|cx| cx.set_global(Session(Arc::new(Mutex::new(token))))),
        Err(error) if !error.is::<SignedOut>() => eprintln!("로그인 복원 실패: {error:#}"),
        Err(_) => {}
    })
    .detach();
}

impl Pending {
    pub async fn finish(self, cx: &AsyncApp) -> Result<Tokens> {
        let this = Arc::new(self);
        let code = cx
            .background_executor()
            .spawn({
                let this = this.clone();
                async move { this.wait_for_code() }
            })
            .await?;
        request_token(
            cx.update(|cx| cx.http_client()),
            &[
                ("grant_type", "authorization_code"),
                ("code", &code),
                ("redirect_uri", &this.redirect_uri),
                ("code_verifier", &this.verifier),
            ],
        )
        .await
    }

    fn wait_for_code(&self) -> Result<String> {
        for stream in self.listener.incoming() {
            let mut stream = stream?;
            let mut line = String::new();
            BufReader::new(&stream).read_line(&mut line)?;
            let Some(path) = line.split_whitespace().nth(1) else {
                continue;
            };
            let url = Url::parse(&format!("http://127.0.0.1{path}"))?;
            if url.path() != "/callback" {
                let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
                continue;
            }
            let _ = stream.write_all(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nConnection: close\r\n\r\n\
                 <p>Ciart Studio로 돌아가세요. 이 창은 닫아도 됩니다.</p>"
                    .as_bytes(),
            );
            let query: HashMap<_, _> = url.query_pairs().collect();
            if query.get("state").map(|s| s.as_ref()) != Some(self.state.as_str()) {
                bail!("state 불일치");
            }
            if let Some(error) = query.get("error") {
                bail!(
                    "{error}: {}",
                    query.get("error_description").map_or("", |d| d.as_ref())
                );
            }
            return Ok(query.get("code").context("code 없음")?.to_string());
        }
        unreachable!("TcpListener::incoming은 끝나지 않는다")
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn stored_tokens_parse() {
        assert_eq!(
            parse_stored(b"access\nrefresh".to_vec()).unwrap(),
            ("access".to_owned(), "refresh".to_owned())
        );
        assert_eq!(
            parse_stored(b"refresh".to_vec()).unwrap(),
            (String::new(), "refresh".to_owned())
        );
    }

    #[test]
    fn refresh_lock_excludes_other_handles() {
        let held = lock_file().unwrap();
        held.lock().unwrap();
        let other = lock_file().unwrap();
        assert!(other.try_lock().is_err());
        drop(held);
        other.try_lock().unwrap();
    }

    #[test]
    fn loopback_port_cannot_be_hijacked() {
        let listener = bind_loopback().unwrap();
        let hijacker = Socket::new(Domain::IPV4, Type::STREAM, None).unwrap();
        hijacker.set_reuse_address(true).unwrap();
        assert!(
            hijacker
                .bind(&listener.local_addr().unwrap().into())
                .is_err()
        );
    }
}
