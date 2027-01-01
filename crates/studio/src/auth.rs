#[cfg(not(target_os = "ios"))]
use std::collections::HashMap;
use std::fmt;
use std::fs::{File, OpenOptions};
#[cfg(not(target_os = "ios"))]
use std::io::{BufRead, BufReader, Write};
#[cfg(not(target_os = "ios"))]
use std::net::{SocketAddr, TcpListener};
use std::sync::{Arc, OnceLock};

use anyhow::{Context as _, Result, bail};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use futures::AsyncReadExt as _;
use gpui::http_client::{AsyncBody, Request, Response, StatusCode, http};
use gpui::{App, AsyncApp, Global, Task};
#[cfg(not(target_os = "ios"))]
use socket2::{Domain, Socket, Type};
use sha2::{Digest as _, Sha256};
use url::Url;

#[cfg(target_os = "ios")]
mod web;

pub const API: &str = env!("STUDIO_API_URL");

pub const OPENS_BROWSER: bool = cfg!(not(target_os = "ios"));

const DEVICE: &str = "ciart-studio-device";

#[derive(Clone)]
pub struct Session(Arc<String>);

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
    pub fn token(&self) -> &str {
        &self.0
    }

    pub async fn send(
        &self,
        cx: &AsyncApp,
        request: impl FnOnce(http::request::Builder) -> http::Result<Request<AsyncBody>>,
    ) -> Result<Response<AsyncBody>> {
        let http = cx.update(|cx| cx.http_client());
        let builder = Request::builder().header("Authorization", format!("Bearer {}", self.0));
        let response = http.send(request(builder)?).await?;
        if response.status() == StatusCode::UNAUTHORIZED {
            let token = self.0.clone();
            cx.update(|cx| {
                if cx.try_global::<Session>().is_some_and(|session| session.0 == token) {
                    forget(cx);
                }
            });
            return Err(SignedOut.into());
        }
        Ok(response)
    }
}

pub async fn read_body(response: &mut Response<AsyncBody>) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    response.body_mut().read_to_end(&mut body).await?;
    Ok(body)
}

pub struct Pending {
    pub authorize_url: String,
    secret: String,
    #[cfg(not(target_os = "ios"))]
    listener: TcpListener,
    #[cfg(target_os = "ios")]
    callback: futures::channel::oneshot::Receiver<Result<String>>,
}

#[cfg(not(target_os = "ios"))]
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

fn login_secret() -> (String, String) {
    let secret = URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>());
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(secret.as_bytes()));
    (secret, challenge)
}

#[cfg(not(target_os = "ios"))]
pub fn start() -> Result<Pending> {
    let listener = bind_loopback()?;
    let redirect = format!("http://127.0.0.1:{}/callback", listener.local_addr()?.port());
    let (secret, challenge) = login_secret();
    let authorize_url = Url::parse_with_params(
        &format!("{API}/native-login/start"),
        [("redirect", redirect.as_str()), ("challenge", challenge.as_str())],
    )?
    .into();
    Ok(Pending {
        authorize_url,
        secret,
        listener,
    })
}

#[cfg(target_os = "ios")]
pub fn start() -> Result<Pending> {
    let (secret, challenge) = login_secret();
    let authorize_url: String = Url::parse_with_params(
        &format!("{API}/native-login/start"),
        [("redirect", web::REDIRECT), ("challenge", challenge.as_str())],
    )?
    .into();
    let callback = web::start(&authorize_url)?;
    Ok(Pending {
        authorize_url,
        secret,
        callback,
    })
}

impl Pending {
    pub async fn finish(self, cx: &AsyncApp) -> Result<String> {
        let secret = self.secret.clone();
        let one_time = self.one_time(cx).await?;
        let body = serde_json::json!({ "token": one_time, "secret": secret }).to_string();
        let request = Request::post(format!("{API}/auth/one-time-token/verify"))
            .header("Content-Type", "application/json")
            .body(AsyncBody::from(body))?;
        let mut response = cx.update(|cx| cx.http_client()).send(request).await?;
        let body = read_body(&mut response).await?;
        if !response.status().is_success() {
            bail!("{}: {}", response.status(), String::from_utf8_lossy(&body));
        }
        let body: serde_json::Value = serde_json::from_slice(&body)?;
        Ok(body["token"].as_str().context("token 없음")?.to_owned())
    }

    #[cfg(not(target_os = "ios"))]
    async fn one_time(self, cx: &AsyncApp) -> Result<String> {
        let this = Arc::new(self);
        cx.background_executor()
            .spawn(async move { this.wait_for_token() })
            .await
    }

    #[cfg(target_os = "ios")]
    async fn one_time(self, _cx: &AsyncApp) -> Result<String> {
        self.callback.await.context("로그인이 취소되었습니다")?
    }

    #[cfg(not(target_os = "ios"))]
    fn wait_for_token(&self) -> Result<String> {
        for stream in self.listener.incoming() {
            let Ok(mut stream) = stream else {
                continue;
            };
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
            let mut line = String::new();
            if BufReader::new(&stream).read_line(&mut line).is_err() {
                continue;
            }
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
            if let Some(error) = query.get("error") {
                bail!("{error}");
            }
            return Ok(query.get("token").context("token 없음")?.to_string());
        }
        unreachable!("TcpListener::incoming은 끝나지 않는다")
    }
}

pub fn sign_in(token: String, cx: &mut App) {
    cx.write_credentials(API, "session", token.as_bytes()).detach();
    cx.set_global(Session(Arc::new(token)));
}

pub(crate) fn forget(cx: &mut App) {
    cx.delete_credentials(API).detach();
    if cx.has_global::<Session>() {
        cx.remove_global::<Session>();
    }
}

pub fn sign_out(cx: &mut App) {
    if let Some(session) = cx.try_global::<Session>().cloned() {
        let http = cx.http_client();
        cx.background_executor().spawn(async move {
            let request = Request::post(format!("{API}/auth/sign-out"))
                .header("Authorization", format!("Bearer {}", session.token()))
                .body(AsyncBody::empty());
            if let Ok(request) = request {
                let _ = http.send(request).await;
            }
        })
        .detach();
    }
    forget(cx);
}

#[derive(Default)]
pub struct SignIn {
    pending: Option<(String, Task<()>)>,
    pub error: Option<String>,
}

impl Global for SignIn {}

impl SignIn {
    pub fn pending(&self) -> bool {
        self.pending.is_some()
    }
}

pub fn begin_sign_in(cx: &mut App) {
    if cx.has_global::<Session>() {
        return;
    }
    if let Some((url, _)) = &cx.global::<SignIn>().pending {
        if OPENS_BROWSER {
            cx.open_url(url);
        }
        return;
    }
    let pending = match start() {
        Ok(pending) => pending,
        Err(error) => {
            cx.set_global(SignIn {
                pending: None,
                error: Some(format!("로그인을 시작하지 못함: {error:#}")),
            });
            return;
        }
    };
    let url = pending.authorize_url.clone();
    if OPENS_BROWSER {
        cx.open_url(&url);
    }
    let task = cx.spawn(async move |cx| {
        let result = pending.finish(cx).await;
        cx.update(|cx| {
            let error = match result {
                Ok(session) => {
                    sign_in(session, cx);
                    None
                }
                Err(error) => Some(format!("로그인 실패: {error:#}")),
            };
            cx.set_global(SignIn { pending: None, error });
            cx.activate(true);
        });
    });
    cx.set_global(SignIn {
        pending: Some((url, task)),
        error: None,
    });
}

pub fn restore(cx: &mut App) {
    cx.set_global(SignIn::default());
    let stored = cx.read_credentials(API);
    cx.spawn(async move |cx| match stored.await {
        Ok(Some((_, token))) => match String::from_utf8(token) {
            Ok(token) if !token.is_empty() => {
                cx.update(|cx| cx.set_global(Session(Arc::new(token))));
            }
            _ => {}
        },
        Ok(None) => {}
        Err(error) => eprintln!("로그인 복원 실패: {error:#}"),
    })
    .detach();
}

pub async fn device(cx: &AsyncApp) -> Result<String> {
    let base = base_device(cx).await?;
    Ok(match slot() {
        0 => base,
        slot => format!("{base}-{slot}"),
    })
}

async fn base_device(cx: &AsyncApp) -> Result<String> {
    let stored = cx.update(|cx| cx.read_credentials(DEVICE)).await?;
    if let Some((_, device)) = stored
        && let Ok(device) = String::from_utf8(device)
        && !device.is_empty()
    {
        return Ok(device);
    }
    let device = URL_SAFE_NO_PAD.encode(rand::random::<[u8; 16]>());
    cx.update(|cx| cx.write_credentials(DEVICE, "device", device.as_bytes()))
        .await?;
    Ok(device)
}

fn slot() -> u32 {
    static SLOT: OnceLock<(u32, Option<File>)> = OnceLock::new();
    SLOT.get_or_init(claim_slot).0
}

fn claim_slot() -> (u32, Option<File>) {
    let Some(directory) = dirs::data_local_dir().map(|dir| dir.join("Ciart Studio").join("device-slots")) else {
        return (0, None);
    };
    if std::fs::create_dir_all(&directory).is_err() {
        return (0, None);
    }
    for slot in 0..64 {
        let Ok(file) = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(directory.join(format!("{slot}.lock")))
        else {
            return (0, None);
        };
        if file.try_lock().is_ok() {
            return (slot, Some(file));
        }
    }
    (0, None)
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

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
