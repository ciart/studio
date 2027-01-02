use serde::Deserialize;
use worker::{Env, Method, Request, Response, Result, wasm_bindgen::JsValue};

use crate::{
    auth::User,
    documents::{Role, revision_hashes},
    room::tile_key,
    util::{fail, json, now, sha256, uuid},
};

pub const DIRECT_PARTICIPANTS: i64 = 1 << 30;
const MAX_OP_BYTES: usize = 1 << 20;
const MAX_TILE_BYTES: usize = 64 * 1024;
const MAX_REVISION_BYTES: usize = 64 * 1024 * 1024;
const MAX_MISSING: usize = 500;
const PULL_ROWS: i64 = 200;
const PULL_BYTES: usize = 4 << 20;

fn tile_hash(hash: &str) -> bool {
    hash.len() == 64 && hash.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn number(value: &serde_json::Value) -> Option<i64> {
    value.as_f64().filter(|value| value.fract() == 0.).map(|value| value as i64)
}

fn whole(value: i64) -> JsValue {
    JsValue::from_f64(value as f64)
}

async fn room_head(env: &Env, document: &str) -> Result<i64> {
    #[derive(Deserialize)]
    struct Row {
        room_head: Option<f64>,
    }
    let row: Option<Row> = env
        .d1("DB")?
        .prepare("SELECT room_head FROM documents WHERE id = ?")
        .bind(&[document.into()])?
        .first(None)
        .await?;
    Ok(row.and_then(|row| row.room_head).unwrap_or(0.) as i64)
}

async fn pull(env: &Env, document: &str, after: i64) -> Result<Response> {
    #[derive(Deserialize)]
    struct Row {
        seq: f64,
        participant: f64,
        data: String,
    }
    let rows: Vec<Row> = env
        .d1("DB")?
        .prepare("SELECT seq, participant, data FROM direct_ops WHERE document_id = ? AND seq > ? ORDER BY seq LIMIT ?")
        .bind(&[document.into(), whole(after), whole(PULL_ROWS)])?
        .all()
        .await?
        .results()?;
    let mut bytes = 0;
    let mut ops = Vec::new();
    let full = rows.len() as i64 == PULL_ROWS;
    let mut more = false;
    for row in rows {
        if !ops.is_empty() && bytes + row.data.len() > PULL_BYTES {
            more = true;
            break;
        }
        bytes += row.data.len();
        ops.push(serde_json::json!({ "seq": row.seq as i64, "participant": row.participant as i64, "data": row.data }));
    }
    json(
        &serde_json::json!({ "head": room_head(env, document).await?, "ops": ops, "more": more || full }),
        200,
    )
}

async fn push(env: &Env, document: &str, body: serde_json::Value) -> Result<Response> {
    let (Some(base), Some(participant), Some(data)) =
        (number(&body["base"]), number(&body["participant"]), body["data"].as_str())
    else {
        return fail(400, "base, participant and data are required");
    };
    let Some(bytes) = crate::util::decode(data) else {
        return fail(400, "malformed");
    };
    if bytes.is_empty() || bytes.len() > MAX_OP_BYTES {
        return fail(413, "size");
    }
    let actions = number(&body["actions"]).filter(|actions| (0..1_000_000_000).contains(actions)).unwrap_or(0);
    let digest = sha256(data);
    let db = env.d1("DB")?;
    db.prepare(
        "INSERT INTO direct_ops (document_id, seq, participant, digest, actions, data, at)
         SELECT ?1, MAX(COALESCE((SELECT MAX(seq) FROM direct_ops WHERE document_id = ?1), 0),
                        COALESCE((SELECT room_head FROM documents WHERE id = ?1), 0), ?2) + 1,
                ?3, ?4, ?5, ?6, ?7
         WHERE true
         ON CONFLICT (document_id, participant, digest) DO NOTHING",
    )
    .bind(&[
        document.into(),
        whole(base),
        whole(participant),
        digest.clone().into(),
        whole(actions),
        data.into(),
        whole(now()),
    ])?
    .run()
    .await?;
    #[derive(Deserialize)]
    struct Row {
        seq: f64,
    }
    let row: Option<Row> = db
        .prepare("SELECT seq FROM direct_ops WHERE document_id = ? AND participant = ? AND digest = ?")
        .bind(&[document.into(), whole(participant), digest.into()])?
        .first(None)
        .await?;
    match row {
        Some(row) => json(&serde_json::json!({ "seq": row.seq as i64 }), 200),
        None => fail(409, "already imported"),
    }
}

async fn participant(env: &Env, document: &str, user: &User, body: serde_json::Value) -> Result<Response> {
    let Some(device) = body["device"].as_str().filter(|device| crate::documents::device_allowed(device)) else {
        return fail(400, "bad device");
    };
    let db = env.d1("DB")?;
    db.prepare(
        "INSERT INTO direct_devices (document_id, user_id, device, number)
         SELECT ?1, ?2, ?3, MAX(COALESCE((SELECT MAX(number) FROM direct_devices WHERE document_id = ?1), 0) + 1, ?4)
         WHERE true
         ON CONFLICT (document_id, user_id, device) DO NOTHING",
    )
    .bind(&[document.into(), user.id.clone().into(), device.into(), whole(DIRECT_PARTICIPANTS)])?
    .run()
    .await?;
    #[derive(Deserialize)]
    struct Row {
        number: f64,
    }
    let row: Option<Row> = db
        .prepare("SELECT number FROM direct_devices WHERE document_id = ? AND user_id = ? AND device = ?")
        .bind(&[document.into(), user.id.clone().into(), device.into()])?
        .first(None)
        .await?;
    let Some(row) = row else {
        return fail(500, "participant not recorded");
    };
    json(&serde_json::json!({ "participant": row.number as i64 }), 200)
}

async fn missing(env: &Env, document: &str, body: serde_json::Value) -> Result<Response> {
    let Some(hashes) = body["hashes"].as_array() else {
        return fail(400, "hashes is required");
    };
    let hashes: Vec<&str> = hashes.iter().filter_map(serde_json::Value::as_str).collect();
    if hashes.len() > MAX_MISSING || !hashes.iter().all(|hash| tile_hash(hash)) {
        return fail(400, "hashes must be up to 500 lowercase hex BLAKE3 digests");
    }
    let pinned = body["pin"].as_bool().unwrap_or(false);
    let bucket = env.bucket("BLOBS")?;
    let mut absent = Vec::new();
    let mut present = Vec::new();
    for hash in hashes {
        if bucket.head(tile_key(document, hash)).await?.is_none() {
            absent.push(hash);
        } else {
            present.push(hash);
        }
    }
    if !present.is_empty() {
        keep(env, document, &present, pinned).await?;
    }
    json(&serde_json::json!({ "missing": absent }), 200)
}

async fn keep(env: &Env, document: &str, hashes: &[&str], pinned: bool) -> Result<()> {
    env.d1("DB")?
        .prepare(
            "INSERT INTO direct_tiles (document_id, hash, pinned) SELECT ?1, value, ?2 FROM json_each(?3) WHERE true
             ON CONFLICT (document_id, hash) DO UPDATE SET pinned = MAX(pinned, excluded.pinned)",
        )
        .bind(&[document.into(), whole(pinned as i64), serde_json::to_string(hashes)?.into()])?
        .run()
        .await?;
    Ok(())
}

async fn put_tile(env: &Env, document: &str, hash: &str, pinned: bool, body: Vec<u8>) -> Result<Response> {
    if !tile_hash(hash) {
        return fail(400, "bad hash");
    }
    if body.is_empty() || body.len() > MAX_TILE_BYTES {
        return fail(413, "size");
    }
    env.bucket("BLOBS")?.put(tile_key(document, hash), body).execute().await?;
    keep(env, document, &[hash], pinned).await?;
    Ok(Response::empty()?.with_status(204))
}

async fn put_batch(env: &Env, document: &str, pinned: bool, body: Vec<u8>) -> Result<Response> {
    if body.len() > crate::documents::MAX_BATCH_BYTES {
        return fail(413, "size");
    }
    let Some(tiles) = crate::documents::batch_tiles(&body) else {
        return fail(400, "batch must be up to 256 tiles of hash, length and bytes");
    };
    drop(body);
    let wanted = tiles.len();
    let stored = crate::documents::put_tiles(env, document, tiles).await?;
    let hashes: Vec<&str> = stored.iter().map(|(hash, _)| hash.as_str()).collect();
    keep(env, document, &hashes, pinned).await?;
    if stored.len() < wanted {
        return fail(502, "some tiles were not stored");
    }
    json(&serde_json::json!({ "stored": stored.len() }), 200)
}

async fn put_revision(env: &Env, document: &str, user: &User, seq: i64, body: Vec<u8>) -> Result<Response> {
    if body.is_empty() || body.len() > MAX_REVISION_BYTES {
        return fail(413, "size");
    }
    let Some(hashes) = revision_hashes(&body) else {
        return fail(400, "revision must be JSON");
    };
    let bytes = body.len() as i64;
    let key = format!("docs/{document}/revs/{seq:012}-{}.json", uuid());
    env.bucket("BLOBS")?.put(key.clone(), body).execute().await?;
    record_revision(env, document, user, seq, key, bytes, &hashes).await
}

async fn record_revision(
    env: &Env,
    document: &str,
    user: &User,
    seq: i64,
    key: String,
    bytes: i64,
    hashes: &[String],
) -> Result<Response> {
    env.d1("DB")?
        .prepare(
            "INSERT OR REPLACE INTO direct_revisions (document_id, seq, key, user_id, bytes, hashes, at)
             VALUES (?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&[
            document.into(),
            whole(seq),
            key.into(),
            user.id.clone().into(),
            whole(bytes),
            serde_json::to_string(hashes)?.into(),
            whole(now()),
        ])?
        .run()
        .await?;
    json(&serde_json::json!({ "seq": seq }), 201)
}

async fn base(env: &Env, document: &str) -> Result<Response> {
    #[derive(Deserialize)]
    struct Row {
        seq: f64,
        key: String,
    }
    let direct: Option<Row> = env
        .d1("DB")?
        .prepare("SELECT seq, key FROM direct_revisions WHERE document_id = ? ORDER BY seq DESC LIMIT 1")
        .bind(&[document.into()])?
        .first(None)
        .await?;
    let mut best = direct.map(|row| (row.seq as i64, row.key));
    let bucket = env.bucket("BLOBS")?;
    let prefix = format!("docs/{document}/revs/");
    let mut cursor: Option<String> = None;
    loop {
        let mut list = bucket.list().prefix(prefix.clone());
        if let Some(cursor) = cursor.take() {
            list = list.cursor(cursor);
        }
        let page = list.execute().await?;
        for object in page.objects() {
            let key = object.key();
            let Some(seq) = key
                .strip_prefix(&prefix)
                .and_then(|name| name.split('-').next())
                .and_then(|seq| seq.parse::<i64>().ok())
            else {
                continue;
            };
            if best.as_ref().is_none_or(|(best, _)| seq > *best) {
                best = Some((seq, key));
            }
        }
        if !page.truncated() {
            break;
        }
        cursor = page.cursor();
        if cursor.is_none() {
            break;
        }
    }
    let Some((seq, key)) = best else {
        return fail(404, "no revision");
    };
    crate::documents::stream_object(env, key, Some(seq as u64)).await
}

pub async fn route(
    mut request: Request,
    env: &Env,
    user: &User,
    document: &str,
    role: Role,
    rest: &[&str],
) -> Result<Response> {
    let method = request.method();
    let writes = !matches!(method, Method::Get);
    if writes && role < Role::Editor {
        return fail(403, "read-only");
    }
    match (method, rest) {
        (Method::Get, ["ops"]) => {
            let after = request
                .url()?
                .query_pairs()
                .find(|(key, _)| key == "after")
                .and_then(|(_, value)| value.parse::<i64>().ok())
                .unwrap_or(0);
            pull(env, document, after).await
        }
        (Method::Post, ["ops"]) => {
            let Ok(body) = request.json::<serde_json::Value>().await else {
                return fail(400, "body must be JSON");
            };
            push(env, document, body).await
        }
        (Method::Post, ["participant"]) => {
            let Ok(body) = request.json::<serde_json::Value>().await else {
                return fail(400, "body must be JSON");
            };
            participant(env, document, user, body).await
        }
        (Method::Post, ["tiles", "missing"]) => {
            let Ok(body) = request.json::<serde_json::Value>().await else {
                return fail(400, "body must be JSON");
            };
            missing(env, document, body).await
        }
        (Method::Post, ["tiles", "batch"]) => {
            let pinned = request.url()?.query_pairs().any(|(key, value)| key == "pin" && value == "1");
            let body = request.bytes().await?;
            put_batch(env, document, pinned, body).await
        }
        (Method::Put, ["tiles", hash]) => {
            let pinned = request.url()?.query_pairs().any(|(key, value)| key == "pin" && value == "1");
            let body = request.bytes().await?;
            put_tile(env, document, hash, pinned, body).await
        }
        (Method::Put, ["revisions", seq]) => {
            let Ok(seq) = seq.parse::<i64>() else {
                return fail(400, "bad seq");
            };
            let body = request.bytes().await?;
            put_revision(env, document, user, seq, body).await
        }
        (Method::Get, ["base"]) => base(env, document).await,
        (Method::Post, ["snapshots"]) => crate::documents::start_snapshot(&mut request, env, document).await,
        (Method::Put, ["snapshots", "parts"]) => crate::documents::snapshot_part(&mut request, env, document).await,
        (Method::Post, ["snapshots", "abort"]) => crate::documents::abort_snapshot(&mut request, env, document).await,
        (Method::Post, ["snapshots", "complete"]) => {
            match crate::documents::finish_snapshot(&mut request, env, document).await? {
                Ok(finished) => {
                    record_revision(env, document, user, finished.seq as i64, finished.key, finished.bytes as i64, &[])
                        .await
                }
                Err(response) => Ok(response),
            }
        }
        _ => fail(404, "not found"),
    }
}
