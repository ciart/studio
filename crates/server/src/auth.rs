use serde::{Deserialize, Serialize};
use worker::{
    Env, Fetch, Headers, Method, Request, RequestInit, Response, Result, Url,
    wasm_bindgen::JsValue,
};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use sha2::{Digest as _, Sha256};

use crate::util::{basic, fail, hmac, json, now, random_token, redirect, same_bytes, setting, sha256};

const DAY: i64 = 24 * 60 * 60 * 1000;
pub const SESSION_LIFETIME: i64 = 7 * DAY;
pub const SESSION_REFRESH_BELOW: i64 = 6 * DAY;
const LOGIN_STATE_LIFETIME: i64 = 10 * 60 * 1000;
const ONE_TIME_TOKEN_LIFETIME: i64 = 3 * 60 * 1000;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct User {
    pub id: String,
    pub email: Option<String>,
    pub name: String,
}

#[derive(Deserialize)]
struct Discovery {
    authorization_endpoint: String,
    token_endpoint: String,
    userinfo_endpoint: String,
}

#[derive(Deserialize)]
struct Profile {
    sub: Option<String>,
    email: Option<String>,
    name: Option<String>,
    given_name: Option<String>,
    family_name: Option<String>,
}

#[derive(Serialize)]
pub struct Session {
    pub token: String,
    #[serde(rename = "expiresAt")]
    pub expires_at: i64,
}

fn issuer(env: &Env) -> String {
    setting(env, "STUDIO_CIART_ISSUER")
        .unwrap_or_default()
        .trim_end_matches('/')
        .to_string()
}

fn base_url(env: &Env) -> String {
    setting(env, "STUDIO_BASE_URL")
        .unwrap_or_default()
        .trim_end_matches('/')
        .to_string()
}

fn callback_url(env: &Env) -> String {
    format!("{}/api/native-login/callback", base_url(env))
}

fn client(env: &Env) -> Option<(String, String)> {
    Some((
        setting(env, "STUDIO_CIART_CLIENT_ID")?,
        setting(env, "STUDIO_CIART_CLIENT_SECRET")?,
    ))
}

pub const APP_REDIRECT: &str = "com.ciart.studio:/callback";

pub fn redirect_allowed(redirect: &str) -> bool {
    if redirect == APP_REDIRECT {
        return true;
    }
    let Some(rest) = redirect.strip_prefix("http://127.0.0.1:") else {
        return false;
    };
    let Some(port) = rest.strip_suffix("/callback") else {
        return false;
    };
    !port.is_empty()
        && port.len() <= 5
        && port.bytes().all(|byte| byte.is_ascii_digit())
        && port.parse::<u32>().is_ok_and(|port| (1024..=65535).contains(&port))
}

async fn discover(env: &Env) -> Result<Discovery> {
    let url = format!("{}/.well-known/openid-configuration", issuer(env));
    let mut response = Fetch::Url(Url::parse(&url)?).send().await?;
    if response.status_code() != 200 {
        return Err(format!("discovery failed: {}", response.status_code()).into());
    }
    response.json().await
}

fn bearer(request: &Request) -> Option<String> {
    let header = request.headers().get("authorization").ok().flatten()?;
    let (scheme, token) = header.split_once(' ')?;
    let token = token.trim();
    (scheme.eq_ignore_ascii_case("bearer") && !token.is_empty() && !token.contains(' '))
        .then(|| token.to_string())
}

pub async fn create_session(env: &Env, user_id: &str) -> Result<Session> {
    let token = random_token();
    let created = now();
    let expires_at = created + SESSION_LIFETIME;
    env.d1("DB")?
        .prepare("INSERT INTO sessions (token_hash, user_id, created_at, expires_at) VALUES (?, ?, ?, ?)")
        .bind(&[
            sha256(&token).into(),
            user_id.into(),
            JsValue::from_f64(created as f64),
            JsValue::from_f64(expires_at as f64),
        ])?
        .run()
        .await?;
    Ok(Session { token, expires_at })
}

#[derive(Deserialize)]
struct SessionRow {
    expires_at: f64,
    id: String,
    email: Option<String>,
    name: String,
}

pub async fn authenticate(env: &Env, request: &Request) -> Result<Option<User>> {
    let Some(token) = bearer(request) else {
        return Ok(None);
    };
    let token_hash = sha256(&token);
    let db = env.d1("DB")?;
    let row: Option<SessionRow> = db
        .prepare(
            "SELECT s.expires_at, u.id, u.email, u.name FROM sessions s JOIN users u ON u.id = s.user_id WHERE s.token_hash = ?",
        )
        .bind(&[token_hash.clone().into()])?
        .first(None)
        .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let current = now();
    let expires_at = row.expires_at as i64;
    if expires_at <= current {
        db.prepare("DELETE FROM sessions WHERE token_hash = ?")
            .bind(&[token_hash.into()])?
            .run()
            .await?;
        return Ok(None);
    }
    if expires_at - current < SESSION_REFRESH_BELOW {
        db.prepare("UPDATE sessions SET expires_at = ? WHERE token_hash = ?")
            .bind(&[JsValue::from_f64((current + SESSION_LIFETIME) as f64), token_hash.into()])?
            .run()
            .await?;
    }
    Ok(Some(User {
        id: row.id,
        email: row.email,
        name: row.name,
    }))
}

fn back(redirect: &str, pairs: &[(&str, &str)]) -> Result<Response> {
    let mut url = Url::parse(redirect)?;
    url.query_pairs_mut().extend_pairs(pairs);
    crate::util::redirect(url.as_str())
}

fn query(request: &Request, name: &str) -> Result<Option<String>> {
    Ok(request
        .url()?
        .query_pairs()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.into_owned()))
}

pub async fn start(request: Request, env: Env) -> Result<Response> {
    let target = query(&request, "redirect")?.unwrap_or_default();
    if !redirect_allowed(&target) {
        return fail(400, "bad redirect");
    }
    let challenge = query(&request, "challenge")?.unwrap_or_default();
    if !challenge_allowed(&challenge) {
        return fail(400, "bad challenge");
    }
    let Some((client_id, client_secret)) = client(&env) else {
        return fail(503, "sign-in unavailable");
    };
    let provider = discover(&env).await?;
    let login = LoginState {
        random: random_token(),
        redirect: target,
        challenge,
        expires_at: now() + LOGIN_STATE_LIFETIME,
    };
    let key = state_key(&client_secret);
    let state = login.seal(&key)?;
    let verifier = derive(&key, "verifier", &state);
    let nonce = derive(&key, "nonce", &state);
    let mut url = Url::parse(&provider.authorization_endpoint)?;
    url.query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", &client_id)
        .append_pair("redirect_uri", &callback_url(&env))
        .append_pair("scope", "openid email profile")
        .append_pair("state", &state)
        .append_pair("nonce", &nonce)
        .append_pair("code_challenge", &sha256(&verifier))
        .append_pair("code_challenge_method", "S256");
    redirect(url.as_str())
}

#[derive(Serialize, Deserialize)]
struct LoginState {
    random: String,
    redirect: String,
    challenge: String,
    expires_at: i64,
}

impl LoginState {
    fn seal(&self, key: &[u8; 32]) -> Result<String> {
        let payload = URL_SAFE_NO_PAD.encode(serde_json::to_vec(self)?);
        let signature = URL_SAFE_NO_PAD.encode(hmac(key, payload.as_bytes()));
        Ok(format!("{payload}.{signature}"))
    }

    fn open(key: &[u8; 32], state: &str) -> Option<Self> {
        let (payload, signature) = state.split_once('.')?;
        let signature = URL_SAFE_NO_PAD.decode(signature).ok()?;
        if !same_bytes(&signature, &hmac(key, payload.as_bytes())) {
            return None;
        }
        let login: Self = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload).ok()?).ok()?;
        (login.expires_at > now()).then_some(login)
    }
}

fn state_key(client_secret: &str) -> [u8; 32] {
    Sha256::digest(format!("studio-login-state:{client_secret}").as_bytes()).into()
}

fn derive(key: &[u8; 32], purpose: &str, state: &str) -> String {
    URL_SAFE_NO_PAD.encode(hmac(key, format!("{purpose}:{state}").as_bytes()))
}

fn challenge_allowed(challenge: &str) -> bool {
    challenge.len() == 43
        && challenge
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

#[derive(Deserialize)]
struct Tokens {
    access_token: Option<String>,
}

pub async fn callback(request: Request, env: Env) -> Result<Response> {
    let state = query(&request, "state")?.unwrap_or_default();
    let Some((client_id, client_secret)) = client(&env) else {
        return fail(503, "sign-in unavailable");
    };
    let key = state_key(&client_secret);
    let Some(login) = LoginState::open(&key, &state) else {
        return fail(400, "unknown sign-in");
    };
    let verifier = derive(&key, "verifier", &state);
    let db = env.d1("DB")?;
    let code = query(&request, "code")?;
    let Some(code) = code.filter(|_| query(&request, "error").ok().flatten().is_none()) else {
        let error = query(&request, "error")?.unwrap_or_else(|| "no_code".into());
        return back(&login.redirect, &[("error", &error)]);
    };
    let provider = discover(&env).await?;

    let body = Url::parse_with_params(
        "http://form.invalid/",
        &[
            ("grant_type", "authorization_code"),
            ("code", code.as_str()),
            ("redirect_uri", callback_url(&env).as_str()),
            ("code_verifier", verifier.as_str()),
        ],
    )?
    .query()
    .unwrap_or_default()
    .to_string();
    let headers = Headers::new();
    headers.set("content-type", "application/x-www-form-urlencoded")?;
    headers.set(
        "authorization",
        &basic(
            &url_encode(&client_id),
            &url_encode(&client_secret),
        ),
    )?;
    let mut init = RequestInit::new();
    init.with_method(Method::Post)
        .with_headers(headers)
        .with_body(Some(body.into()));
    let mut exchanged = Fetch::Request(Request::new_with_init(&provider.token_endpoint, &init)?)
        .send()
        .await?;
    if exchanged.status_code() != 200 {
        return back(&login.redirect, &[("error", "token_exchange")]);
    }
    let Some(access_token) = exchanged.json::<Tokens>().await?.access_token else {
        return back(&login.redirect, &[("error", "token_exchange")]);
    };

    let headers = Headers::new();
    headers.set("authorization", &format!("Bearer {access_token}"))?;
    let mut init = RequestInit::new();
    init.with_headers(headers);
    let mut info = Fetch::Request(Request::new_with_init(&provider.userinfo_endpoint, &init)?)
        .send()
        .await?;
    if info.status_code() != 200 {
        return back(&login.redirect, &[("error", "userinfo")]);
    }
    let profile: Profile = info.json().await?;
    let Some(subject) = profile.sub.clone() else {
        return back(&login.redirect, &[("error", "userinfo")]);
    };

    let user_id = upsert_user(&env, &subject, &profile).await?;
    let token = random_token();
    db.prepare("INSERT INTO one_time_tokens (token_hash, user_id, expires_at, challenge) VALUES (?, ?, ?, ?)")
        .bind(&[
            sha256(&token).into(),
            user_id.into(),
            JsValue::from_f64((now() + ONE_TIME_TOKEN_LIFETIME) as f64),
            login.challenge.into(),
        ])?
        .run()
        .await?;
    back(&login.redirect, &[("token", &token)])
}

fn url_encode(value: &str) -> String {
    Url::parse_with_params("http://form.invalid/", &[("v", value)])
        .ok()
        .and_then(|url| url.query().map(|query| query[2..].to_string()))
        .unwrap_or_default()
}

#[derive(Deserialize)]
struct Id {
    id: String,
}

async fn upsert_user(env: &Env, subject: &str, profile: &Profile) -> Result<String> {
    let name = profile
        .name
        .clone()
        .filter(|name| !name.is_empty())
        .or_else(|| {
            let joined = [&profile.given_name, &profile.family_name]
                .into_iter()
                .flatten()
                .filter(|part| !part.is_empty())
                .cloned()
                .collect::<Vec<_>>()
                .join(" ");
            (!joined.is_empty()).then_some(joined)
        })
        .or_else(|| {
            profile
                .email
                .as_deref()
                .and_then(|email| email.split('@').next())
                .map(str::to_string)
        })
        .unwrap_or_default();
    let email = profile.email.clone().map(JsValue::from).unwrap_or(JsValue::NULL);
    let row: Option<Id> = env
        .d1("DB")?
        .prepare(
            "INSERT INTO users (id, subject, email, name, created_at) VALUES (?, ?, ?, ?, ?)
             ON CONFLICT (subject) DO UPDATE SET email = excluded.email, name = excluded.name
             RETURNING id",
        )
        .bind(&[
            crate::util::uuid().into(),
            subject.into(),
            email,
            name.into(),
            JsValue::from_f64(now() as f64),
        ])?
        .first(None)
        .await?;
    row.map(|row| row.id).ok_or_else(|| "user upsert returned nothing".into())
}

#[derive(Deserialize)]
struct Verify {
    token: Option<String>,
    secret: Option<String>,
}

#[derive(Deserialize)]
struct OneTime {
    user_id: String,
    expires_at: f64,
    challenge: String,
}

pub async fn verify(mut request: Request, env: Env) -> Result<Response> {
    let body: Verify = request.json().await.unwrap_or(Verify { token: None, secret: None });
    let (Some(token), Some(secret)) = (body.token, body.secret) else {
        return fail(400, "token and secret are required");
    };
    let row: Option<OneTime> = env
        .d1("DB")?
        .prepare("DELETE FROM one_time_tokens WHERE token_hash = ? RETURNING user_id, expires_at, challenge")
        .bind(&[sha256(&token).into()])?
        .first(None)
        .await?;
    let Some(row) = row.filter(|row| {
        row.expires_at as i64 > now() && same_bytes(sha256(&secret).as_bytes(), row.challenge.as_bytes())
    }) else {
        return fail(401, "invalid token");
    };
    json(&create_session(&env, &row.user_id).await?, 200)
}

pub async fn sign_out(request: Request, env: Env) -> Result<Response> {
    if let Some(token) = bearer(&request) {
        env.d1("DB")?
            .prepare("DELETE FROM sessions WHERE token_hash = ?")
            .bind(&[sha256(&token).into()])?
            .run()
            .await?;
    }
    json(&serde_json::json!({ "ok": true }), 200)
}

pub async fn purge_expired(env: &Env) -> Result<()> {
    let db = env.d1("DB")?;
    let current = JsValue::from_f64(now() as f64);
    db.batch(vec![
        db.prepare("DELETE FROM sessions WHERE expires_at <= ?").bind(&[current.clone()])?,
        db.prepare("DELETE FROM one_time_tokens WHERE expires_at <= ?").bind(&[current])?,
    ])
    .await?;
    Ok(())
}
