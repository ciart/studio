use serde::{Deserialize, Serialize};
use serde_json::Value;
use worker::{Env, Request, Response, Result, wasm_bindgen::JsValue};

use crate::{
    auth::User,
    util::{fail, json, now},
};

const MAX_ITEMS: usize = 40;
const MAX_VALUE_BYTES: usize = 32 * 1024;
const MAX_KIND: usize = 32;
const MAX_KEY: usize = 200;
const PAGE: usize = 500;
const CURSOR_MARGIN: i64 = 30_000;

#[derive(Deserialize)]
struct SyncRequest {
    #[serde(default)]
    since: i64,
    #[serde(default)]
    items: Vec<Item>,
}

#[derive(Deserialize, Serialize)]
struct Item {
    kind: String,
    key: String,
    #[serde(default)]
    value: Option<Value>,
    updated_at: i64,
}

#[derive(Deserialize)]
struct Row {
    kind: String,
    key: String,
    value: Option<String>,
    updated_at: f64,
    synced_at: f64,
}

#[derive(Serialize)]
struct SyncResponse {
    user: String,
    items: Vec<Item>,
    cursor: i64,
    more: bool,
}

fn valid_kind(kind: &str) -> bool {
    !kind.is_empty()
        && kind.len() <= MAX_KIND
        && kind.bytes().all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
}

fn valid_key(key: &str) -> bool {
    !key.is_empty() && key.len() <= MAX_KEY && !key.chars().any(char::is_control)
}

pub async fn sync(mut request: Request, env: &Env, user: &User) -> Result<Response> {
    let body: SyncRequest = match request.json().await {
        Ok(body) => body,
        Err(_) => return fail(400, "expected {since, items}"),
    };
    if body.items.len() > MAX_ITEMS {
        return fail(413, "too many items");
    }
    let started = now();
    let mut writes = Vec::with_capacity(body.items.len());
    let db = env.d1("DB")?;
    for item in &body.items {
        if !valid_kind(&item.kind) || !valid_key(&item.key) || item.updated_at <= 0 {
            return fail(400, "bad item");
        }
        let value = match &item.value {
            Some(value) => {
                let text = serde_json::to_string(value)?;
                if text.len() > MAX_VALUE_BYTES {
                    return fail(413, "value too large");
                }
                JsValue::from_str(&text)
            }
            None => JsValue::NULL,
        };
        let updated_at = item.updated_at.min(started);
        writes.push(
            db.prepare(
                "INSERT INTO user_settings (user_id, kind, key, value, updated_at, synced_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT (user_id, kind, key) DO UPDATE SET
                   value = excluded.value, updated_at = excluded.updated_at, synced_at = excluded.synced_at
                 WHERE excluded.updated_at > user_settings.updated_at",
            )
            .bind(&[
                user.id.clone().into(),
                item.kind.clone().into(),
                item.key.clone().into(),
                value,
                JsValue::from_f64(updated_at as f64),
                JsValue::from_f64(started as f64),
            ])?,
        );
    }
    if !writes.is_empty() {
        db.batch(writes).await?;
    }
    let rows: Vec<Row> = db
        .prepare(
            "SELECT kind, key, value, updated_at, synced_at FROM user_settings
             WHERE user_id = ?1 AND synced_at >= ?2 ORDER BY synced_at LIMIT ?3",
        )
        .bind(&[
            user.id.clone().into(),
            JsValue::from_f64(body.since.max(0) as f64),
            JsValue::from_f64(PAGE as f64),
        ])?
        .all()
        .await?
        .results()?;
    let more = rows.len() == PAGE;
    let cursor = match rows.last() {
        Some(last) if more => last.synced_at as i64,
        _ => started - CURSOR_MARGIN,
    };
    let items = rows
        .into_iter()
        .map(|row| Item {
            kind: row.kind,
            key: row.key,
            value: row.value.and_then(|text| serde_json::from_str(&text).ok()),
            updated_at: row.updated_at as i64,
        })
        .collect();
    json(
        &SyncResponse {
            user: user.id.clone(),
            items,
            cursor,
            more,
        },
        200,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_names() {
        assert!(valid_kind("brush_presets"));
        assert!(!valid_kind("Brush"));
        assert!(!valid_kind(""));
        assert!(valid_key("brush/Preset 1"));
        assert!(!valid_key("a\nb"));
        assert!(!valid_key(&"k".repeat(201)));
    }
}
