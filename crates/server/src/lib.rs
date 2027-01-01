mod auth;
mod direct;
mod documents;
mod room;
mod settings;
mod util;

use worker::{Context, Env, Method, Request, Response, Result, ScheduleContext, ScheduledEvent, event};

pub use room::DocumentRoom;

use crate::util::{fail, json};

#[event(fetch)]
async fn fetch(request: Request, env: Env, _context: Context) -> Result<Response> {
    let path = request.path();
    let segments: Vec<&str> = path.trim_matches('/').split('/').filter(|part| !part.is_empty()).collect();
    let method = request.method();
    match (method.clone(), segments.as_slice()) {
        (Method::Get, ["api", "health"]) => json(&serde_json::json!({ "ok": true }), 200),
        (Method::Get, ["api", "native-login", "start"]) => auth::start(request, env).await,
        (Method::Get, ["api", "native-login", "callback"]) => auth::callback(request, env).await,
        (Method::Post, ["api", "auth", "one-time-token", "verify"]) => auth::verify(request, env).await,
        (Method::Post, ["api", "auth", "sign-out"]) => auth::sign_out(request, env).await,
        (_, ["api", rest @ ..]) => {
            let Some(user) = auth::authenticate(&env, &request).await? else {
                return fail(401, "unauthenticated");
            };
            match (method, rest) {
                (Method::Get, ["me"]) => json(&user, 200),
                (Method::Post, ["settings", "sync"]) => settings::sync(request, &env, &user).await,
                (Method::Get, ["documents"]) => documents::list(&env, &user).await,
                (Method::Post, ["documents"]) => documents::create(request, &env, &user).await,
                (Method::Get, ["documents", id, "room"]) => {
                    if request.headers().get("upgrade")?.as_deref() != Some("websocket") {
                        return fail(426, "expected websocket");
                    }
                    let device = request
                        .url()?
                        .query_pairs()
                        .find(|(key, _)| key == "device")
                        .map(|(_, value)| value.into_owned())
                        .unwrap_or_default();
                    if !documents::device_allowed(&device) {
                        return fail(400, "bad device");
                    }
                    documents::live(&env, &user, id, &device).await
                }
                (_, ["documents", id, rest @ ..]) => documents::route(request, &env, &user, id, rest).await,
                _ => fail(404, "not found"),
            }
        }
        _ => fail(404, "not found"),
    }
}

#[event(scheduled)]
async fn scheduled(_event: ScheduledEvent, env: Env, _context: ScheduleContext) {
    if let Err(error) = auth::purge_expired(&env).await {
        worker::console_error!("purge failed: {error}");
    }
}
