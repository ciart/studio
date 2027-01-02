use serde::{Deserialize, Serialize};
use worker::{Env, Headers, Method, Request, RequestInit, Response, Result, Stub, wasm_bindgen::JsValue};

use crate::{
    auth::User,
    util::{fail, json, now, uuid},
};

const MAX_TILE_BYTES: usize = 64 * 1024;
const MAX_REVISION_BYTES: usize = 64 * 1024 * 1024;
pub(crate) const MAX_SNAPSHOT_BYTES: u64 = 64 << 30;
const MAX_SIDE: f64 = 300_000.;
const MAX_MISSING_QUERY: usize = 2000;
pub(crate) const MAX_BATCH_TILES: usize = 256;
pub(crate) const MAX_BATCH_BYTES: usize = 8 * 1024 * 1024;
const BATCH_PARALLEL: usize = 16;
const MAX_PART_BYTES: usize = 16 * 1024 * 1024;
const MAX_PARTS: usize = 10_000;
const MAX_THUMBNAIL_BYTES: usize = 512 * 1024;
const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
const DELETE_PAGES: usize = 20;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Viewer,
    Editor,
    Owner,
}

impl Role {
    pub fn name(self) -> &'static str {
        match self {
            Role::Viewer => "viewer",
            Role::Editor => "editor",
            Role::Owner => "owner",
        }
    }
}

fn tile_hash(hash: &str) -> bool {
    hash.len() == 64 && hash.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

pub(crate) fn batch_tiles(body: &[u8]) -> Option<Vec<(String, Vec<u8>)>> {
    let mut tiles: Vec<(String, Vec<u8>)> = Vec::new();
    let mut rest = body;
    while !rest.is_empty() {
        let (hash, tail) = rest.split_at_checked(32)?;
        let (length, tail) = tail.split_at_checked(4)?;
        let length = u32::from_le_bytes(length.try_into().ok()?) as usize;
        if length == 0 || length > MAX_TILE_BYTES {
            return None;
        }
        let (bytes, tail) = tail.split_at_checked(length)?;
        let hash: String = hash.iter().map(|byte| format!("{byte:02x}")).collect();
        if !tiles.iter().any(|(known, _)| *known == hash) {
            tiles.push((hash, bytes.to_vec()));
        }
        if tiles.len() > MAX_BATCH_TILES {
            return None;
        }
        rest = tail;
    }
    (!tiles.is_empty()).then_some(tiles)
}

pub(crate) async fn put_tiles(env: &Env, document: &str, tiles: Vec<(String, Vec<u8>)>) -> Result<Vec<(String, usize)>> {
    use futures::{StreamExt as _, stream};
    let bucket = env.bucket("BLOBS")?;
    let results: Vec<Result<(String, usize)>> = stream::iter(tiles)
        .map(|(hash, bytes)| {
            let bucket = &bucket;
            async move {
                let size = bytes.len();
                bucket.put(tile_key(document, &hash), bytes).execute().await?;
                Ok((hash, size))
            }
        })
        .buffer_unordered(BATCH_PARALLEL)
        .collect()
        .await;
    let mut stored = Vec::new();
    let mut failure = None;
    for result in results {
        match result {
            Ok(tile) => stored.push(tile),
            Err(error) => failure = Some(error),
        }
    }
    if stored.is_empty()
        && let Some(error) = failure
    {
        return Err(error);
    }
    Ok(stored)
}

async fn fetch_tiles(env: &Env, document: &str, hashes: Vec<String>) -> Result<Response> {
    use futures::{StreamExt as _, stream};
    let bucket = env.bucket("BLOBS")?;
    let found: Vec<Result<Option<(String, Vec<u8>)>>> = stream::iter(hashes)
        .map(|hash| {
            let bucket = &bucket;
            async move {
                let Some(object) = bucket.get(tile_key(document, &hash)).execute().await? else {
                    return Ok(None);
                };
                let bytes = object.body().ok_or("tile without body")?.bytes().await?;
                Ok(Some((hash, bytes)))
            }
        })
        .buffer_unordered(BATCH_PARALLEL)
        .collect()
        .await;
    let mut body = Vec::new();
    for tile in found {
        let Some((hash, bytes)) = tile? else {
            continue;
        };
        for index in 0..32 {
            body.push(u8::from_str_radix(&hash[index * 2..index * 2 + 2], 16).map_err(|_| "bad hash")?);
        }
        body.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        body.extend_from_slice(&bytes);
    }
    let headers = Headers::new();
    headers.set("content-type", "application/octet-stream")?;
    Ok(Response::from_bytes(body)?.with_headers(headers))
}

fn snapshot_key(document: &str, seq: u64) -> String {
    format!("docs/{document}/revs/{seq:012}-{}.snap", uuid())
}

fn own_snapshot(document: &str, key: &str) -> bool {
    key.strip_prefix(&format!("docs/{document}/revs/"))
        .and_then(|name| name.strip_suffix(".snap"))
        .is_some_and(|name| {
            name.len() == 49 && name.bytes().all(|byte| byte.is_ascii_hexdigit() || byte == b'-')
        })
}

pub(crate) fn snapshot_seq(key: &str) -> Option<u64> {
    key.rsplit('/').next()?.split('-').next()?.parse().ok()
}

pub(crate) async fn start_snapshot(request: &mut Request, env: &Env, document: &str) -> Result<Response> {
    #[derive(Deserialize)]
    struct Start {
        seq: u64,
    }
    let Ok(body) = request.json::<Start>().await else {
        return fail(400, "seq is required");
    };
    let key = snapshot_key(document, body.seq);
    let upload = env.bucket("BLOBS")?.create_multipart_upload(key.clone()).execute().await?;
    json(&serde_json::json!({ "key": key, "upload": upload.upload_id().await }), 200)
}

pub(crate) async fn snapshot_part(request: &mut Request, env: &Env, document: &str) -> Result<Response> {
    let url = request.url()?;
    let query = |name: &str| url.query_pairs().find(|(key, _)| key == name).map(|(_, value)| value.into_owned());
    let (Some(key), Some(upload), Some(part)) = (query("key"), query("upload"), query("part")) else {
        return fail(400, "key, upload and part are required");
    };
    let Some(part) = part.parse::<u16>().ok().filter(|part| (1..=MAX_PARTS as u16).contains(part)) else {
        return fail(400, "bad part");
    };
    if !own_snapshot(document, &key) {
        return fail(400, "bad key");
    }
    let body = request.bytes().await?;
    if body.is_empty() || body.len() > MAX_PART_BYTES {
        return fail(413, "size");
    }
    let uploaded = env.bucket("BLOBS")?.resume_multipart_upload(key, upload)?.upload_part(part, body).await?;
    json(&serde_json::json!({ "etag": uploaded.etag() }), 200)
}

fn paste_key(document: &str, name: &str) -> String {
    format!("docs/{document}/pastes/{name}.pack")
}

async fn put_paste(request: &mut Request, env: &Env, document: &str, name: &str) -> Result<Response> {
    if !tile_hash(name) {
        return fail(400, "bad paste name");
    }
    let body = request.bytes().await?;
    if body.is_empty() || body.len() > MAX_PART_BYTES {
        return fail(413, "size");
    }
    let bucket = env.bucket("BLOBS")?;
    let key = paste_key(document, name);
    if bucket.head(key.clone()).await?.is_none() {
        bucket.put(key, body).execute().await?;
    }
    Ok(Response::empty()?.with_status(201))
}

pub(crate) async fn abort_snapshot(request: &mut Request, env: &Env, document: &str) -> Result<Response> {
    #[derive(Deserialize)]
    struct Abort {
        key: String,
        upload: String,
    }
    let Ok(body) = request.json::<Abort>().await else {
        return fail(400, "key and upload are required");
    };
    if !own_snapshot(document, &body.key) {
        return fail(400, "bad key");
    }
    let _ = env.bucket("BLOBS")?.resume_multipart_upload(body.key, body.upload)?.abort().await;
    Ok(Response::empty()?.with_status(204))
}

pub(crate) struct Finished {
    pub key: String,
    pub seq: u64,
    pub bytes: u64,
}

pub(crate) async fn finish_snapshot(
    request: &mut Request,
    env: &Env,
    document: &str,
) -> Result<std::result::Result<Finished, Response>> {
    #[derive(Deserialize)]
    struct Finish {
        key: String,
        upload: String,
        parts: Vec<(u16, String)>,
    }
    let Ok(body) = request.json::<Finish>().await else {
        return Ok(Err(fail(400, "key, upload and parts are required")?));
    };
    let Some(seq) = snapshot_seq(&body.key).filter(|_| own_snapshot(document, &body.key)) else {
        return Ok(Err(fail(400, "bad key")?));
    };
    if body.parts.is_empty() || body.parts.len() > MAX_PARTS {
        return Ok(Err(fail(400, "bad parts")?));
    }
    let upload = env.bucket("BLOBS")?.resume_multipart_upload(body.key.clone(), body.upload)?;
    let parts = body.parts.into_iter().map(|(part, etag)| worker::UploadedPart::new(part, etag));
    let object = upload.complete(parts).await?;
    let bytes = object.size();
    if bytes > MAX_SNAPSHOT_BYTES {
        env.bucket("BLOBS")?.delete(body.key).await?;
        return Ok(Err(fail(413, "size")?));
    }
    Ok(Ok(Finished { key: body.key, seq, bytes }))
}

pub(crate) async fn stream_object(env: &Env, key: String, seq: Option<u64>) -> Result<Response> {
    let Some(object) = env.bucket("BLOBS")?.get(key.clone()).execute().await? else {
        return fail(404, "no such revision");
    };
    let headers = Headers::new();
    let kind = if key.ends_with(".snap") || key.ends_with(".pack") { "application/octet-stream" } else { "application/json" };
    headers.set("content-type", kind)?;
    headers.set("content-length", &object.size().to_string())?;
    if let Some(seq) = seq {
        headers.set("x-studio-seq", &seq.to_string())?;
    }
    let body = object.body().ok_or("revision without body")?.response_body()?;
    Ok(Response::from_body(body)?.with_headers(headers))
}

async fn commit_revision(
    env: &Env,
    document: &str,
    user: &User,
    seq: u64,
    key: String,
    bytes: u64,
    hashes: Vec<String>,
) -> Result<Response> {
    let mut added = ask_room(
        env,
        document,
        "/add-revision",
        Some(serde_json::json!({ "seq": seq, "key": key, "user": user.id, "bytes": bytes, "hashes": hashes }).to_string()),
    )
    .await?;
    if added.status_code() != 200 {
        env.bucket("BLOBS")?.delete(key).await?;
        let reason: serde_json::Value = added.json().await.unwrap_or_default();
        return json(&reason, 409);
    }
    let added: serde_json::Value = added.json().await.unwrap_or_default();
    let total = added["total"].as_f64().unwrap_or_default();
    env.d1("DB")?
        .prepare("UPDATE documents SET updated_at = ?, stored_bytes = ? WHERE id = ?")
        .bind(&[JsValue::from_f64(now() as f64), JsValue::from_f64(total), document.into()])?
        .run()
        .await?;
    json(&serde_json::json!({ "seq": seq }), 201)
}

fn thumbnail_key(document: &str) -> String {
    format!("docs/{document}/thumb")
}

fn tile_key(document: &str, hash: &str) -> String {
    crate::room::tile_key(document, hash)
}

#[derive(Deserialize)]
struct RevisionTiles {
    #[serde(default)]
    layers: Vec<LayerTiles>,
}

#[derive(Deserialize)]
struct LayerTiles {
    #[serde(default)]
    kind: std::collections::HashMap<String, KindTiles>,
    #[serde(default)]
    mask: Option<CelTiles>,
}

#[derive(Deserialize)]
struct KindTiles {
    #[serde(default)]
    spans: Vec<SpanTiles>,
}

#[derive(Deserialize)]
struct SpanTiles {
    #[serde(default)]
    cel: Option<CelTiles>,
}

#[derive(Deserialize)]
struct CelTiles {
    #[serde(default)]
    tiles: Vec<(i64, i64, TileRef)>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum TileRef {
    Hash(String),
    Other(serde::de::IgnoredAny),
}

pub(crate) fn revision_hashes(body: &[u8]) -> Option<Vec<String>> {
    let revision: RevisionTiles = serde_json::from_slice(body).ok()?;
    let mut hashes: Vec<String> = revision
        .layers
        .into_iter()
        .flat_map(|layer| {
            layer
                .kind
                .into_values()
                .flat_map(|kind| kind.spans)
                .filter_map(|span| span.cel)
                .chain(layer.mask)
                .collect::<Vec<_>>()
        })
        .flat_map(|cel| cel.tiles)
        .filter_map(|(_, _, tile)| match tile {
            TileRef::Hash(hash) if tile_hash(&hash) => Some(hash),
            _ => None,
        })
        .collect();
    hashes.sort();
    hashes.dedup();
    Some(hashes)
}

#[derive(Deserialize)]
struct RoleRow {
    role: Role,
}

pub async fn role_of(env: &Env, document: &str, user: &str) -> Result<Option<Role>> {
    let row: Option<RoleRow> = env
        .d1("DB")?
        .prepare("SELECT role FROM members WHERE document_id = ? AND user_id = ?")
        .bind(&[document.into(), user.into()])?
        .first(None)
        .await?;
    Ok(row.map(|row| row.role))
}

fn room(env: &Env, document: &str) -> Result<Stub> {
    env.durable_object("ROOMS")?.id_from_name(document)?.get_stub()
}

async fn ask_room(env: &Env, document: &str, path: &str, body: Option<String>) -> Result<Response> {
    ask_room_with(env, document, path, body.map(|body| JsValue::from_str(&body))).await
}

async fn ask_room_with(env: &Env, document: &str, path: &str, body: Option<JsValue>) -> Result<Response> {
    let mut init = RequestInit::new();
    let headers = Headers::new();
    headers.set("x-studio-document", document)?;
    init.with_headers(headers);
    if let Some(body) = body {
        init.with_method(Method::Post).with_body(Some(body));
    }
    room(env, document)?
        .fetch_with_request(Request::new_with_init(&format!("https://room.invalid{path}"), &init)?)
        .await
}

pub fn device_allowed(device: &str) -> bool {
    (1..=64).contains(&device.len())
        && device
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

pub async fn live(env: &Env, user: &User, document: &str, device: &str) -> Result<Response> {
    let Some(role) = role_of(env, document, &user.id).await? else {
        return fail(404, "no such document");
    };
    let headers = Headers::new();
    headers.set("upgrade", "websocket")?;
    headers.set("x-studio-user", &user.id)?;
    headers.set("x-studio-role", role.name())?;
    headers.set("x-studio-device", device)?;
    headers.set("x-studio-document", document)?;
    let mut init = RequestInit::new();
    init.with_headers(headers);
    room(env, document)?
        .fetch_with_request(Request::new_with_init("https://room.invalid/live", &init)?)
        .await
}

#[derive(Deserialize)]
struct NewDocument {
    title: Option<String>,
    width: Option<f64>,
    height: Option<f64>,
}

#[derive(Serialize, Deserialize)]
struct DocumentRow {
    id: String,
    title: String,
    width: i64,
    height: i64,
    created_at: f64,
    updated_at: f64,
    #[serde(default)]
    thumbnail: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    role: Option<Role>,
}

#[derive(Serialize)]
struct DocumentSummary {
    id: String,
    title: String,
    width: i64,
    height: i64,
    role: Role,
    #[serde(rename = "createdAt")]
    created_at: i64,
    #[serde(rename = "updatedAt")]
    updated_at: i64,
    thumbnail: i64,
}

fn summary(row: DocumentRow, role: Role) -> DocumentSummary {
    DocumentSummary {
        id: row.id,
        title: row.title,
        width: row.width,
        height: row.height,
        role,
        created_at: row.created_at as i64,
        updated_at: row.updated_at as i64,
        thumbnail: row.thumbnail as i64,
    }
}

pub async fn create(mut request: Request, env: &Env, user: &User) -> Result<Response> {
    let body: NewDocument = request.json().await.unwrap_or(NewDocument {
        title: None,
        width: None,
        height: None,
    });
    let title = body
        .title
        .as_deref()
        .and_then(clean_title)
        .unwrap_or_else(|| "Untitled".into());
    let valid = |size: Option<f64>| size.filter(|size| size.fract() == 0. && (1. ..=MAX_SIDE).contains(size));
    let (Some(width), Some(height)) = (valid(body.width), valid(body.height)) else {
        return fail(400, "width and height must be 1..300000");
    };
    let id = uuid();
    let created = now();
    let db = env.d1("DB")?;
    db.batch(vec![
        db.prepare(
            "INSERT INTO documents (id, owner_id, title, width, height, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&[
            id.clone().into(),
            user.id.clone().into(),
            title.clone().into(),
            width.into(),
            height.into(),
            JsValue::from_f64(created as f64),
            JsValue::from_f64(created as f64),
        ])?,
        db.prepare("INSERT INTO members (document_id, user_id, role) VALUES (?, ?, 'owner')")
            .bind(&[id.clone().into(), user.id.clone().into()])?,
    ])
    .await?;
    json(
        &DocumentSummary {
            id,
            title,
            width: width as i64,
            height: height as i64,
            role: Role::Owner,
            created_at: created,
            updated_at: created,
            thumbnail: 0,
        },
        201,
    )
}

pub async fn list(env: &Env, user: &User) -> Result<Response> {
    let rows: Vec<DocumentRow> = env
        .d1("DB")?
        .prepare(
            "SELECT d.id, d.title, d.width, d.height, d.created_at, d.updated_at, d.thumbnail, m.role
             FROM members m JOIN documents d ON d.id = m.document_id
             WHERE m.user_id = ? ORDER BY d.updated_at DESC",
        )
        .bind(&[user.id.clone().into()])?
        .all()
        .await?
        .results()?;
    let documents: Vec<DocumentSummary> = rows
        .into_iter()
        .map(|row| {
            let role = row.role.unwrap_or(Role::Viewer);
            summary(row, role)
        })
        .collect();
    json(&documents, 200)
}

async fn require(env: &Env, document: &str, user: &User, minimum: Role) -> Result<Option<Role>> {
    Ok(role_of(env, document, &user.id)
        .await?
        .filter(|role| *role >= minimum))
}

#[derive(Deserialize)]
struct Rename {
    title: String,
}

fn clean_title(title: &str) -> Option<String> {
    Some(title.trim().chars().take(200).collect::<String>()).filter(|title| !title.is_empty())
}

async fn rename(request: &mut Request, env: &Env, document: &str) -> Result<Response> {
    let Ok(body) = request.json::<Rename>().await else {
        return fail(400, "title required");
    };
    let Some(title) = clean_title(&body.title) else {
        return fail(400, "title required");
    };
    env.d1("DB")?
        .prepare("UPDATE documents SET title = ? WHERE id = ?")
        .bind(&[title.clone().into(), document.into()])?
        .run()
        .await?;
    json(&serde_json::json!({ "title": title }), 200)
}

async fn delete(env: &Env, document: &str) -> Result<Response> {
    let bucket = env.bucket("BLOBS")?;
    let prefix = format!("docs/{document}/");
    let mut cursor: Option<String> = None;
    for _ in 0..DELETE_PAGES {
        let mut list = bucket.list().prefix(prefix.clone());
        if let Some(cursor) = cursor.take() {
            list = list.cursor(cursor);
        }
        let page = list.execute().await?;
        let keys: Vec<String> = page.objects().iter().map(|object| object.key()).collect();
        if !keys.is_empty() {
            bucket.delete_multiple(keys).await?;
        }
        if !page.truncated() {
            ask_room(env, document, "/destroy", None).await?;
            let db = env.d1("DB")?;
            db.batch(vec![
                db.prepare("DELETE FROM members WHERE document_id = ?").bind(&[document.into()])?,
                db.prepare("DELETE FROM documents WHERE id = ?").bind(&[document.into()])?,
            ])
            .await?;
            return Ok(Response::empty()?.with_status(204));
        }
        cursor = page.cursor();
    }
    json(&serde_json::json!({ "more": true }), 202)
}

pub async fn route(
    mut request: Request,
    env: &Env,
    user: &User,
    document: &str,
    rest: &[&str],
) -> Result<Response> {
    let method = request.method();
    let minimum = match (&method, rest) {
        (Method::Delete, []) => Role::Owner,
        (Method::Patch, [])
        | (Method::Put, ["revisions", _])
        | (Method::Post, ["tiles", "missing"])
        | (Method::Put, ["tiles", _])
        | (Method::Post, ["tiles", "batch"])
        | (Method::Post, ["snapshots", ..])
        | (Method::Put, ["snapshots", ..])
        | (Method::Put, ["pastes", _])
        | (Method::Put, ["thumbnail"]) => {
            Role::Editor
        }
        _ => Role::Viewer,
    };
    let Some(role) = require(env, document, user, minimum).await? else {
        return fail(404, "no such document");
    };

    match (method, rest) {
        (Method::Delete, []) => delete(env, document).await,
        (Method::Patch, []) => rename(&mut request, env, document).await,
        (Method::Get, []) => {
            let row: Option<DocumentRow> = env
                .d1("DB")?
                .prepare("SELECT id, title, width, height, created_at, updated_at, thumbnail FROM documents WHERE id = ?")
                .bind(&[document.into()])?
                .first(None)
                .await?;
            let Some(row) = row else {
                return fail(404, "no such document");
            };
            let state: serde_json::Value = ask_room(env, document, "/state", None).await?.json().await?;
            let mut value = serde_json::to_value(summary(row, role))?;
            if let (Some(object), Some(state)) = (value.as_object_mut(), state.as_object()) {
                for (key, field) in state {
                    object.insert(key.clone(), field.clone());
                }
            }
            json(&value, 200)
        }
        (Method::Get, ["revisions"]) => ask_room(env, document, "/revisions", None).await,
        (Method::Get, ["revisions", seq]) => {
            let Ok(seq) = seq.parse::<u64>() else {
                return fail(400, "bad seq");
            };
            let mut found = ask_room(env, document, &format!("/revision-key?seq={seq}"), None).await?;
            if found.status_code() != 200 {
                return fail(404, "no such revision");
            }
            let key: String = found.json().await?;
            stream_object(env, key, Some(seq)).await
        }
        (Method::Put, ["revisions", seq]) => {
            let Ok(seq) = seq.parse::<u64>() else {
                return fail(400, "bad seq");
            };
            let body = request.bytes().await?;
            if body.is_empty() || body.len() > MAX_REVISION_BYTES {
                return fail(413, "size");
            }
            let Some(hashes) = revision_hashes(&body) else {
                return fail(400, "revision must be JSON");
            };
            let bytes = body.len() as u64;
            let key = format!("docs/{document}/revs/{seq:012}-{}.json", uuid());
            env.bucket("BLOBS")?.put(key.clone(), body).execute().await?;
            commit_revision(env, document, user, seq, key, bytes, hashes).await
        }
        (Method::Post, ["snapshots"]) => start_snapshot(&mut request, env, document).await,
        (Method::Put, ["snapshots", "parts"]) => snapshot_part(&mut request, env, document).await,
        (Method::Post, ["snapshots", "abort"]) => abort_snapshot(&mut request, env, document).await,
        (Method::Post, ["snapshots", "complete"]) => match finish_snapshot(&mut request, env, document).await? {
            Ok(finished) => commit_revision(env, document, user, finished.seq, finished.key, finished.bytes, Vec::new()).await,
            Err(response) => Ok(response),
        },
        (Method::Put, ["pastes", name]) => put_paste(&mut request, env, document, name).await,
        (Method::Get, ["pastes", name]) => {
            if !tile_hash(name) {
                return fail(400, "bad paste name");
            }
            stream_object(env, paste_key(document, name), None).await
        }
        (Method::Get, ["ops"]) => {
            let url = request.url()?;
            ask_room(env, document, &format!("/ops?{}", url.query().unwrap_or_default()), None).await
        }
        (Method::Post, ["tiles", "missing"]) => {
            #[derive(Deserialize)]
            struct Missing {
                hashes: Vec<String>,
                #[serde(default)]
                pin: bool,
            }
            let Ok(body) = request.json::<Missing>().await else {
                return fail(400, "hashes is required");
            };
            if body.hashes.len() > MAX_MISSING_QUERY || !body.hashes.iter().all(|hash| tile_hash(hash)) {
                return fail(400, "hashes must be up to 500 lowercase hex BLAKE3 digests");
            }
            let mut unique = body.hashes;
            unique.sort();
            unique.dedup();
            ask_room(
                env,
                document,
                "/tiles-missing",
                Some(serde_json::json!({ "hashes": unique, "pin": body.pin }).to_string()),
            )
            .await
        }
        (Method::Put, ["tiles", hash]) => {
            if !tile_hash(hash) {
                return fail(400, "bad hash");
            }
            let body = request.bytes().await?;
            if body.is_empty() || body.len() > MAX_TILE_BYTES {
                return fail(413, "size");
            }
            let array = worker::js_sys::Uint8Array::from(body.as_slice());
            ask_room_with(env, document, &format!("/tile-put?hash={hash}"), Some(array.into())).await
        }
        (Method::Post, ["tiles", "batch"]) => {
            let body = request.bytes().await?;
            if body.len() > MAX_BATCH_BYTES {
                return fail(413, "size");
            }
            let Some(tiles) = batch_tiles(&body) else {
                return fail(400, "batch must be up to 256 tiles of hash, length and bytes");
            };
            drop(body);
            let hashes: Vec<&str> = tiles.iter().map(|(hash, _)| hash.as_str()).collect();
            let mut claimed = ask_room(
                env,
                document,
                "/tiles-claim",
                Some(serde_json::json!({ "hashes": hashes }).to_string()),
            )
            .await?;
            if claimed.status_code() != 200 {
                return fail(503, "room unavailable");
            }
            let claimed: serde_json::Value = claimed.json().await?;
            let claim = claimed["claim"].as_f64().unwrap_or_default();
            let present: std::collections::HashSet<&str> = claimed["stored"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(serde_json::Value::as_str)
                .collect();
            let total = tiles.len();
            let absent: Vec<(String, Vec<u8>)> =
                tiles.iter().filter(|(hash, _)| !present.contains(hash.as_str())).cloned().collect();
            drop(tiles);
            let wanted = absent.len();
            let stored = if absent.is_empty() { Vec::new() } else { put_tiles(env, document, absent).await? };
            let recorded = ask_room(
                env,
                document,
                "/tiles-stored",
                Some(serde_json::json!({ "claim": claim, "tiles": stored }).to_string()),
            )
            .await?;
            if recorded.status_code() != 200 {
                return fail(503, "room unavailable");
            }
            if stored.len() < wanted {
                return fail(502, "some tiles were not stored");
            }
            json(&serde_json::json!({ "stored": stored.len(), "present": total - wanted }), 200)
        }
        (Method::Post, ["tiles", "fetch"]) => {
            #[derive(Deserialize)]
            struct Fetch {
                hashes: Vec<String>,
            }
            let Ok(body) = request.json::<Fetch>().await else {
                return fail(400, "hashes is required");
            };
            if body.hashes.len() > MAX_BATCH_TILES || !body.hashes.iter().all(|hash| tile_hash(hash)) {
                return fail(400, "hashes must be up to 256 lowercase hex BLAKE3 digests");
            }
            let mut unique = body.hashes;
            unique.sort();
            unique.dedup();
            fetch_tiles(env, document, unique).await
        }
        (Method::Get, ["usage"]) => ask_room(env, document, "/usage", None).await,
        (Method::Get, ["tiles", hash]) => {
            if !tile_hash(hash) {
                return fail(400, "bad hash");
            }
            let Some(object) = env.bucket("BLOBS")?.get(tile_key(document, hash)).execute().await? else {
                return fail(404, "no such tile");
            };
            let bytes = object.body().ok_or("tile without body")?.bytes().await?;
            let headers = Headers::new();
            headers.set("content-type", "application/octet-stream")?;
            headers.set("cache-control", "private, max-age=31536000, immutable")?;
            Ok(Response::from_bytes(bytes)?.with_headers(headers))
        }
        (Method::Put, ["thumbnail"]) => {
            let body = request.bytes().await?;
            if body.is_empty() || body.len() > MAX_THUMBNAIL_BYTES {
                return fail(413, "size");
            }
            if !body.starts_with(PNG_SIGNATURE) {
                return fail(400, "thumbnail must be PNG");
            }
            let size = body.len();
            env.bucket("BLOBS")?.put(thumbnail_key(document), body).execute().await?;
            let version = now();
            env.d1("DB")?
                .prepare("UPDATE documents SET thumbnail = ?, thumbnail_bytes = ? WHERE id = ?")
                .bind(&[JsValue::from_f64(version as f64), JsValue::from_f64(size as f64), document.into()])?
                .run()
                .await?;
            json(&serde_json::json!({ "thumbnail": version }), 200)
        }
        (Method::Get, ["thumbnail"]) => {
            let Some(object) = env.bucket("BLOBS")?.get(thumbnail_key(document)).execute().await? else {
                return fail(404, "no thumbnail");
            };
            let bytes = object.body().ok_or("thumbnail without body")?.bytes().await?;
            let headers = Headers::new();
            headers.set("content-type", "image/png")?;
            headers.set("cache-control", "private, no-cache")?;
            Ok(Response::from_bytes(bytes)?.with_headers(headers))
        }
        (_, ["direct", rest @ ..]) => crate::direct::route(request, env, user, document, role, rest).await,
        _ => fail(404, "not found"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(hash: u8, bytes: &[u8]) -> Vec<u8> {
        [&[hash; 32][..], &(bytes.len() as u32).to_le_bytes(), bytes].concat()
    }

    #[test]
    fn reads_batches() {
        let body = [record(1, b"ab"), record(2, b"c"), record(1, b"ab")].concat();
        let tiles = batch_tiles(&body).unwrap();
        assert_eq!(tiles.len(), 2);
        assert_eq!(tiles[0].0, "01".repeat(32));
        assert_eq!(tiles[1].1, b"c");
    }

    #[test]
    fn checks_snapshot_keys() {
        let key = "docs/d1/revs/000000000042-0123abcd-0123-4567-89ab-0123456789ab.snap";
        assert!(own_snapshot("d1", key));
        assert_eq!(snapshot_seq(key), Some(42));
        assert!(!own_snapshot("d2", key));
        assert!(!own_snapshot("d1", "docs/d1/revs/../../d2/revs/000000000042-0123abcd-0123-4567-89ab-0123456789ab.snap"));
        assert!(!own_snapshot("d1", "docs/d1/revs/000000000042-0123abcd-0123-4567-89ab-0123456789ab.json"));
    }

    #[test]
    fn rejects_bad_batches() {
        assert!(batch_tiles(&[]).is_none());
        assert!(batch_tiles(&record(1, b"ab")[..35]).is_none());
        assert!(batch_tiles(&record(1, b"")).is_none());
        let many: Vec<u8> = (0..=MAX_BATCH_TILES).flat_map(|index| {
            let mut tile = record(0, b"x");
            tile[..8].copy_from_slice(&(index as u64).to_le_bytes());
            tile
        }).collect();
        assert!(batch_tiles(&many).is_none());
    }
}
