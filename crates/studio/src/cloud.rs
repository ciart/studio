use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex};

use anyhow::{Context as _, Result, bail};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use futures::{StreamExt as _, stream};
use gpui::http_client::{AsyncBody, Method, StatusCode};
use gpui::{AsyncApp, Global};
use studio_core::{
    tile_store::{TileHash, TilePixels},
    document::revision::{Revision, tile_bytes, tile_from_bytes},
    layer::raster::RASTER_TILE_PIXEL_COUNT,
    operation::{Operation, OperationKind},
};

use crate::auth::{API, Session, SignedOut, read_body};

const CACHE_LIMIT: usize = 8192;

static CACHE: LazyLock<Mutex<HashMap<TileHash, TilePixels>>> = LazyLock::new(Mutex::default);

static UPLOADED: LazyLock<Mutex<HashMap<String, HashSet<TileHash>>>> = LazyLock::new(Mutex::default);

fn uploaded() -> std::sync::MutexGuard<'static, HashMap<String, HashSet<TileHash>>> {
    UPLOADED.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub(crate) fn remember(tiles: impl IntoIterator<Item = (TileHash, TilePixels)>) {
    let mut cache = CACHE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    for (hash, pixels) in tiles {
        if cache.len() >= CACHE_LIMIT {
            cache.clear();
        }
        cache.insert(hash, pixels);
    }
}

pub(crate) fn cached(hash: &TileHash) -> Option<TilePixels> {
    CACHE.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).get(hash).cloned()
}

const PARALLEL_BATCHES: usize = 4;

const FETCH_TILES: usize = 256;

const BATCH_RETRY_SECONDS: [u64; 3] = [1, 3, 10];

const PASTE_PACK_BYTES: usize = 16 << 20;

const SNAPSHOT_MAGIC: &[u8; 8] = b"CIARTSN1";

const PART_BYTES: usize = 8 * 1024 * 1024;

const MAX_PART_BYTES: usize = 16 * 1024 * 1024;

const MAX_PARTS: usize = 9000;

const OPS_BATCH: u64 = 10000;

const RAW: u8 = 0;

const ZSTD: u8 = 1;

const ZSTD_LEVEL: i32 = 3;

pub fn pack_tile(pixels: &TilePixels) -> Vec<u8> {
    let raw = tile_bytes(pixels);
    match zstd::bulk::compress(&raw, ZSTD_LEVEL) {
        Ok(compressed) if compressed.len() < raw.len() => [&[ZSTD][..], &compressed].concat(),
        _ => [&[RAW][..], &raw].concat(),
    }
}

pub fn unpack_tile(bytes: &[u8]) -> Option<TilePixels> {
    let (format, body) = bytes.split_first()?;
    match *format {
        RAW => tile_from_bytes(body),
        ZSTD => tile_from_bytes(&zstd::bulk::decompress(body, RASTER_TILE_PIXEL_COUNT * 8).ok()?),
        _ => None,
    }
}

#[derive(Clone)]
pub struct CloudDocument {
    pub id: String,
    pub title: String,
    pub thumbnail: u64,
    pub complete: bool,
}

#[derive(Default)]
pub struct CloudList(pub Vec<CloudDocument>);

impl Global for CloudList {}

pub struct StoredOps {
    pub seq: u64,
    pub participant: u32,
    pub data: Vec<u8>,
}

fn session(cx: &AsyncApp) -> Result<Session> {
    cx.update(|cx| cx.try_global::<Session>().cloned())
        .ok_or_else(|| SignedOut.into())
}

pub(crate) async fn call(
    cx: &AsyncApp,
    method: Method,
    path: &str,
    body: Option<(&'static str, Vec<u8>)>,
) -> Result<(StatusCode, Vec<u8>)> {
    let session = session(cx)?;
    let url = format!("{API}/{path}");
    let mut response = session
        .send(cx, move |builder| {
            let builder = builder.method(method).uri(url);
            match body {
                Some((content_type, body)) => builder
                    .header("Content-Type", content_type)
                    .body(AsyncBody::from(body)),
                None => builder.body(AsyncBody::empty()),
            }
        })
        .await?;
    let body = read_body(&mut response).await?;
    Ok((response.status(), body))
}

pub(crate) fn whole(value: &serde_json::Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_f64().filter(|value| *value >= 0. && value.fract() == 0.).map(|value| value as u64))
}

pub(crate) async fn call_json(
    cx: &AsyncApp,
    method: Method,
    path: &str,
    body: Option<serde_json::Value>,
) -> Result<serde_json::Value> {
    let body = body.map(|body| ("application/json", body.to_string().into_bytes()));
    let (status, body) = call(cx, method, path, body).await?;
    if !status.is_success() {
        bail!("{path}: {status} {}", String::from_utf8_lossy(&body));
    }
    if body.is_empty() {
        return Ok(serde_json::Value::Null);
    }
    Ok(serde_json::from_slice(&body)?)
}

pub async fn list(cx: &AsyncApp) -> Result<Vec<CloudDocument>> {
    let value = call_json(cx, Method::GET, "documents", None).await?;
    Ok(value
        .as_array()
        .context("목록 형식이 다름")?
        .iter()
        .filter_map(|document| {
            Some(CloudDocument {
                id: document["id"].as_str()?.to_owned(),
                title: document["title"].as_str().unwrap_or_default().to_owned(),
                thumbnail: document["thumbnail"].as_u64().unwrap_or_default(),
                complete: document["updatedAt"].as_i64() > document["createdAt"].as_i64(),
            })
        })
        .collect())
}

pub async fn create(cx: &AsyncApp, title: &str, width: u32, height: u32) -> Result<String> {
    let value = call_json(
        cx,
        Method::POST,
        "documents",
        Some(serde_json::json!({ "title": title, "width": width, "height": height })),
    )
    .await?;
    Ok(value["id"].as_str().context("id 없음")?.to_owned())
}

pub type Progress<'a> = &'a dyn Fn(usize, usize);

pub async fn upload_paste(cx: &AsyncApp, id: &str, tiles: Vec<(TileHash, TilePixels)>) -> Result<Vec<String>> {
    remember(tiles.iter().cloned());
    let packs = cx.background_executor().spawn(async move { pack_paste(tiles) }).await;
    let names: Vec<String> = packs.iter().map(|(name, _)| name.clone()).collect();
    let results: Vec<Result<()>> = stream::iter(packs)
        .map(|(name, body)| async move {
            send_body(cx, Method::PUT, &format!("documents/{id}/pastes/{name}"), body).await
        })
        .buffer_unordered(PARALLEL_BATCHES)
        .collect()
        .await;
    results.into_iter().collect::<Result<Vec<()>>>()?;
    Ok(names)
}

fn pack_paste(mut tiles: Vec<(TileHash, TilePixels)>) -> Vec<(String, Vec<u8>)> {
    use sha2::Digest as _;
    tiles.sort_by(|a, b| a.0.cmp(&b.0));
    tiles.dedup_by(|a, b| a.0 == b.0);
    let mut packs = Vec::new();
    let mut pack = Vec::new();
    for (hash, pixels) in tiles {
        let packed = pack_tile(&pixels);
        if !pack.is_empty() && pack.len() + 36 + packed.len() > PASTE_PACK_BYTES {
            packs.push(std::mem::take(&mut pack));
        }
        pack.extend_from_slice(&hash.0);
        pack.extend_from_slice(&(packed.len() as u32).to_le_bytes());
        pack.extend_from_slice(&packed);
    }
    if !pack.is_empty() {
        packs.push(pack);
    }
    packs
        .into_iter()
        .map(|pack| {
            let name: String = sha2::Sha256::digest(&pack).iter().map(|byte| format!("{byte:02x}")).collect();
            (name, pack)
        })
        .collect()
}

async fn send_body(cx: &AsyncApp, method: Method, path: &str, body: Vec<u8>) -> Result<()> {
    let mut attempt = 0;
    loop {
        let result = match call(cx, method.clone(), path, Some(("application/octet-stream", body.clone()))).await {
            Ok((status, _)) if status.is_success() => return Ok(()),
            Ok((status, response)) => {
                let error = anyhow::anyhow!("{path}: {status} {}", String::from_utf8_lossy(&response));
                if status.is_client_error() && status != StatusCode::TOO_MANY_REQUESTS {
                    return Err(error);
                }
                error
            }
            Err(error) if error.is::<SignedOut>() => return Err(error),
            Err(error) => error,
        };
        let Some(wait) = BATCH_RETRY_SECONDS.get(attempt) else {
            return Err(result);
        };
        attempt += 1;
        cx.background_executor().timer(std::time::Duration::from_secs(*wait)).await;
    }
}

pub async fn delete(cx: &AsyncApp, id: &str) -> Result<()> {
    loop {
        let (status, body) = call(cx, Method::DELETE, &format!("documents/{id}"), None).await?;
        if status == StatusCode::ACCEPTED {
            continue;
        }
        if !status.is_success() {
            bail!("documents/{id}: {status} {}", String::from_utf8_lossy(&body));
        }
        uploaded().remove(id);
        return Ok(());
    }
}

pub async fn rename(cx: &AsyncApp, id: &str, title: &str) -> Result<String> {
    let value = call_json(cx, Method::PATCH, &format!("documents/{id}"), Some(serde_json::json!({ "title": title }))).await?;
    Ok(value["title"].as_str().context("이름 없음")?.to_owned())
}

pub async fn put_thumbnail(cx: &AsyncApp, id: &str, png: Vec<u8>) -> Result<()> {
    let path = format!("documents/{id}/thumbnail");
    let (status, body) = call(cx, Method::PUT, &path, Some(("image/png", png))).await?;
    if !status.is_success() {
        bail!("{path}: {status} {}", String::from_utf8_lossy(&body));
    }
    Ok(())
}

struct SnapshotWriter {
    fingerprint: u64,
    tiles: Vec<(TileHash, TilePixels)>,
    next: usize,
    pending: Vec<u8>,
    part: usize,
}

impl SnapshotWriter {
    fn new(revision: &Revision, mut tiles: Vec<(TileHash, TilePixels)>) -> Result<Self> {
        tiles.sort_by_key(|(hash, _)| *hash);
        tiles.dedup_by_key(|(hash, _)| *hash);
        let json = serde_json::to_vec(revision)?;
        let fingerprint = {
            use std::hash::{Hash as _, Hasher as _};
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            json.hash(&mut hasher);
            hasher.finish()
        };
        let json = zstd::bulk::compress(&json, ZSTD_LEVEL)?;
        let mut pending = SNAPSHOT_MAGIC.to_vec();
        pending.extend_from_slice(&(json.len() as u64).to_le_bytes());
        pending.extend_from_slice(&json);
        let bound = pending.len() + tiles.iter().map(|(_, pixels)| pixels.bytes().len() + 37).sum::<usize>();
        let part = bound.div_ceil(MAX_PARTS).next_multiple_of(1024 * 1024).clamp(PART_BYTES, MAX_PART_BYTES);
        Ok(Self { fingerprint, tiles, next: 0, pending, part })
    }

    fn total(&self) -> usize {
        self.tiles.len()
    }

    fn next_part(&mut self) -> Option<Vec<u8>> {
        while self.pending.len() < self.part && self.next < self.tiles.len() {
            let (hash, pixels) = &self.tiles[self.next];
            let bytes = pack_tile(pixels);
            self.pending.extend_from_slice(&hash.0);
            self.pending.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
            self.pending.extend_from_slice(&bytes);
            self.next += 1;
        }
        if self.pending.is_empty() {
            return None;
        }
        let rest = self.pending.split_off(self.pending.len().min(self.part));
        Some(std::mem::replace(&mut self.pending, rest))
    }
}

pub fn read_snapshot(bytes: &[u8]) -> Result<(Revision, HashMap<TileHash, TilePixels>)> {
    let rest = bytes.strip_prefix(SNAPSHOT_MAGIC.as_slice()).context("저장본 형식이 다름")?;
    let (length, rest) = rest.split_at_checked(8).context("저장본이 잘림")?;
    let length = u64::from_le_bytes(length.try_into()?) as usize;
    let (json, rest) = rest.split_at_checked(length).context("저장본이 잘림")?;
    let json = zstd::stream::decode_all(json)?;
    let revision: Revision = serde_json::from_slice(&json)?;
    let tiles = read_fetched(rest)?.into_iter().collect();
    Ok((revision, tiles))
}

pub(crate) fn is_snapshot(bytes: &[u8]) -> bool {
    bytes.starts_with(SNAPSHOT_MAGIC)
}

#[derive(Clone)]
pub struct SnapshotUpload {
    document: String,
    fingerprint: u64,
    key: String,
    upload: String,
    etags: Vec<String>,
}

fn snapshot_prefix(direct: bool) -> &'static str {
    if direct { "direct/" } else { "" }
}

pub async fn put_snapshot(
    cx: &AsyncApp,
    id: &str,
    revision: &Revision,
    tiles: Vec<(TileHash, TilePixels)>,
    direct: bool,
    progress: Progress<'_>,
    resume: &std::cell::RefCell<Option<SnapshotUpload>>,
) -> Result<u64> {
    let prefix = snapshot_prefix(direct);
    let seq = revision.seq;
    let revision = revision.clone();
    let mut writer = cx
        .background_executor()
        .spawn(async move { SnapshotWriter::new(&revision, tiles) })
        .await?;
    let fingerprint = writer.fingerprint;
    let stale = resume.borrow().as_ref().is_some_and(|upload| upload.document != id || upload.fingerprint != fingerprint);
    if stale {
        let stale = resume.borrow_mut().take();
        if let Some(stale) = stale {
            abort_snapshot(cx, &stale.document, direct, &stale).await;
        }
    }
    if resume.borrow().is_none() {
        let value = call_json(cx, Method::POST, &format!("documents/{id}/{prefix}snapshots"), Some(serde_json::json!({ "seq": seq })))
            .await?;
        *resume.borrow_mut() = Some(SnapshotUpload {
            document: id.to_owned(),
            fingerprint,
            key: value["key"].as_str().context("key 없음")?.to_owned(),
            upload: value["upload"].as_str().context("upload 없음")?.to_owned(),
            etags: Vec::new(),
        });
    }
    let upload = resume.borrow().clone().context("올리기 없음")?;
    let total = writer.total();
    progress(0, total);
    let mut part = 0usize;
    let mut bytes = 0u64;
    loop {
        let (returned, body) = cx
            .background_executor()
            .spawn(async move {
                let body = writer.next_part();
                (writer, body)
            })
            .await;
        writer = returned;
        let Some(body) = body else {
            break;
        };
        part += 1;
        bytes += body.len() as u64;
        if part > upload.etags.len() {
            let query = url::form_urlencoded::Serializer::new(String::new())
                .append_pair("key", &upload.key)
                .append_pair("upload", &upload.upload)
                .append_pair("part", &part.to_string())
                .finish();
            let path = format!("documents/{id}/{prefix}snapshots/parts?{query}");
            let response = send_part(cx, &path, body).await?;
            let etag: serde_json::Value = serde_json::from_slice(&response)?;
            let etag = etag["etag"].as_str().context("etag 없음")?.to_owned();
            if let Some(upload) = resume.borrow_mut().as_mut() {
                upload.etags.push(etag);
            }
        }
        progress(writer.next, total);
    }
    let etags = resume.borrow().as_ref().map(|upload| upload.etags.clone()).unwrap_or_default();
    let parts: Vec<(usize, String)> = etags.into_iter().enumerate().map(|(index, etag)| (index + 1, etag)).collect();
    let path = format!("documents/{id}/{prefix}snapshots/complete");
    let body = serde_json::json!({ "key": upload.key, "upload": upload.upload, "parts": parts });
    let (status, response) = call(cx, Method::POST, &path, Some(("application/json", body.to_string().into_bytes()))).await?;
    if status.is_client_error() {
        resume.borrow_mut().take();
    }
    if !status.is_success() {
        bail!("{path}: {status} {}", String::from_utf8_lossy(&response));
    }
    resume.borrow_mut().take();
    Ok(bytes)
}

pub async fn abort_snapshot(cx: &AsyncApp, id: &str, direct: bool, upload: &SnapshotUpload) {
    let path = format!("documents/{id}/{}snapshots/abort", snapshot_prefix(direct));
    let body = serde_json::json!({ "key": upload.key, "upload": upload.upload });
    if let Err(error) = call_json(cx, Method::POST, &path, Some(body)).await {
        eprintln!("올리다 만 저장본을 지우지 못함: {error:#}");
    }
}

async fn send_part(cx: &AsyncApp, path: &str, body: Vec<u8>) -> Result<Vec<u8>> {
    let mut attempt = 0;
    loop {
        let error = match call(cx, Method::PUT, path, Some(("application/octet-stream", body.clone()))).await {
            Ok((status, response)) if status.is_success() => return Ok(response),
            Ok((status, response)) => {
                let error = anyhow::anyhow!("{path}: {status} {}", String::from_utf8_lossy(&response));
                if status.is_client_error() && status != StatusCode::TOO_MANY_REQUESTS {
                    return Err(error);
                }
                error
            }
            Err(error) if error.is::<SignedOut>() => return Err(error),
            Err(error) => error,
        };
        let Some(wait) = BATCH_RETRY_SECONDS.get(attempt) else {
            return Err(error);
        };
        attempt += 1;
        cx.background_executor().timer(std::time::Duration::from_secs(*wait)).await;
    }
}

pub async fn stored_revision(cx: &AsyncApp, id: &str, path: &str) -> Result<(Revision, HashMap<TileHash, TilePixels>)> {
    let (status, body) = call(cx, Method::GET, path, None).await?;
    if !status.is_success() {
        bail!("{path}: {status}");
    }
    if is_snapshot(&body) {
        let (revision, tiles) = cx.background_executor().spawn(async move { read_snapshot(&body) }).await?;
        remember(tiles.iter().map(|(hash, pixels)| (*hash, pixels.clone())));
        return Ok((revision, tiles));
    }
    let revision: Revision = serde_json::from_slice(&body)?;
    let tiles = tiles(cx, id, revision.tile_hashes()).await?;
    Ok((revision, tiles))
}

pub async fn thumbnail(cx: &AsyncApp, id: &str) -> Result<Vec<u8>> {
    let path = format!("documents/{id}/thumbnail");
    let (status, body) = call(cx, Method::GET, &path, None).await?;
    if !status.is_success() {
        bail!("{path}: {status}");
    }
    Ok(body)
}

pub async fn revisions(cx: &AsyncApp, id: &str) -> Result<Vec<u64>> {
    let value = call_json(cx, Method::GET, &format!("documents/{id}/revisions"), None).await?;
    let mut seqs: Vec<u64> = value
        .as_array()
        .context("revisions 형식이 다름")?
        .iter()
        .filter_map(|revision| revision["seq"].as_u64())
        .collect();
    if seqs.is_empty() {
        bail!("리비전이 없는 문서");
    }
    seqs.sort_unstable();
    Ok(seqs)
}

pub async fn tiles(cx: &AsyncApp, id: &str, hashes: Vec<TileHash>) -> Result<HashMap<TileHash, TilePixels>> {
    let mut found = HashMap::new();
    let mut missing = Vec::new();
    for hash in hashes {
        match cached(&hash) {
            Some(pixels) => {
                found.insert(hash, pixels);
            }
            None => missing.push(hash),
        }
    }
    let path = format!("documents/{id}/tiles/fetch");
    let results: Vec<Result<Vec<(TileHash, TilePixels)>>> = stream::iter(missing.chunks(FETCH_TILES).map(<[TileHash]>::to_vec))
        .map(|batch| {
            let path = path.as_str();
            async move {
                let hashes: Vec<String> = batch.iter().map(TileHash::to_hex).collect();
                let body = serde_json::json!({ "hashes": hashes }).to_string().into_bytes();
                let (status, body) = call(cx, Method::POST, path, Some(("application/json", body))).await?;
                if !status.is_success() {
                    bail!("{path}: {status}");
                }
                let tiles = cx
                    .background_executor()
                    .spawn(async move { read_fetched(&body) })
                    .await?;
                if let Some(hash) = batch.iter().find(|hash| !tiles.iter().any(|(found, _)| found == *hash)) {
                    bail!("{path}: 타일 {} 없음", hash.to_hex());
                }
                Ok(tiles)
            }
        })
        .buffer_unordered(PARALLEL_BATCHES)
        .collect()
        .await;
    let fetched: HashMap<TileHash, TilePixels> = results
        .into_iter()
        .collect::<Result<Vec<_>>>()?
        .into_iter()
        .flatten()
        .collect();
    remember(fetched.iter().map(|(hash, pixels)| (*hash, pixels.clone())));
    found.extend(fetched);
    Ok(found)
}

fn read_fetched(mut rest: &[u8]) -> Result<Vec<(TileHash, TilePixels)>> {
    let mut tiles = Vec::new();
    while !rest.is_empty() {
        let (hash, tail) = rest.split_at_checked(32).context("타일 묶음이 잘림")?;
        let (length, tail) = tail.split_at_checked(4).context("타일 묶음이 잘림")?;
        let length = u32::from_le_bytes(length.try_into()?) as usize;
        let (bytes, tail) = tail.split_at_checked(length).context("타일 묶음이 잘림")?;
        let hash = TileHash(hash.try_into()?);
        let pixels = unpack_tile(bytes).context("타일을 읽지 못함")?;
        if TileHash::of(&pixels) != hash {
            bail!("타일 {} 해시 불일치", hash.to_hex());
        }
        tiles.push((hash, pixels));
        rest = tail;
    }
    Ok(tiles)
}

pub async fn pasted_tiles<'a>(
    cx: &AsyncApp,
    id: &str,
    operations: impl IntoIterator<Item = &'a Operation>,
) -> Vec<(TileHash, TilePixels)> {
    let mut hashes = Vec::new();
    let mut packs = Vec::new();
    for operation in operations {
        if let OperationKind::PasteLayer { tiles, packs: named, .. } = &operation.kind {
            hashes.extend(tiles.iter().map(|(_, hash)| *hash));
            packs.extend(named.iter().cloned());
        }
    }
    hashes.sort();
    hashes.dedup();
    packs.sort();
    packs.dedup();
    if hashes.is_empty() {
        return Vec::new();
    }
    let mut found: HashMap<TileHash, TilePixels> = HashMap::new();
    let missing: Vec<TileHash> = hashes.iter().filter(|hash| cached(hash).is_none()).copied().collect();
    if !missing.is_empty() && !packs.is_empty() {
        let results: Vec<Result<Vec<(TileHash, TilePixels)>>> = stream::iter(packs)
            .map(|name| async move { fetch_pack(cx, id, &name).await })
            .buffer_unordered(PARALLEL_BATCHES)
            .collect()
            .await;
        for result in results {
            match result {
                Ok(tiles) => found.extend(tiles),
                Err(error) => eprintln!("붙여넣은 그림을 받지 못함: {error:#}"),
            }
        }
        remember(found.iter().map(|(hash, pixels)| (*hash, pixels.clone())));
    }
    let rest: Vec<TileHash> = hashes.into_iter().filter(|hash| !found.contains_key(hash)).collect();
    if rest.is_empty() {
        return found.into_iter().collect();
    }
    if let Ok(fetched) = tiles(cx, id, rest.clone()).await {
        found.extend(fetched);
        return found.into_iter().collect();
    }
    for hash in rest {
        match tiles(cx, id, vec![hash]).await {
            Ok(fetched) => found.extend(fetched),
            Err(error) => eprintln!("붙여넣은 타일을 받지 못함: {error:#}"),
        }
    }
    found.into_iter().collect()
}

async fn fetch_pack(cx: &AsyncApp, id: &str, name: &str) -> Result<Vec<(TileHash, TilePixels)>> {
    let path = format!("documents/{id}/pastes/{name}");
    let (status, body) = call(cx, Method::GET, &path, None).await?;
    if !status.is_success() {
        bail!("{path}: {status}");
    }
    cx.background_executor().spawn(async move { read_fetched(&body) }).await
}

pub fn decode_stored(value: &serde_json::Value) -> Option<StoredOps> {
    Some(StoredOps {
        seq: value["seq"].as_u64()?,
        participant: value["participant"].as_u64()? as u32,
        data: STANDARD.decode(value["data"].as_str()?).ok()?,
    })
}

pub async fn ops(cx: &AsyncApp, id: &str, from: u64, to: u64) -> Result<Vec<StoredOps>> {
    let mut result = Vec::new();
    let mut next = from;
    while next <= to {
        let last = to.min(next + OPS_BATCH - 1);
        let value = call_json(cx, Method::GET, &format!("documents/{id}/ops?from={next}&to={last}"), None).await?;
        let batch: Vec<StoredOps> = value
            .as_array()
            .context("ops 형식이 다름")?
            .iter()
            .filter_map(decode_stored)
            .collect();
        if batch.is_empty() {
            bail!("ops {next}..{last}를 받지 못함");
        }
        next = batch.last().map_or(last, |op| op.seq) + 1;
        result.extend(batch);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::Rng as _;

    #[test]
    fn paste_packs_round_trip() {
        let mut rng = rand::rng();
        let tiles: Vec<(TileHash, TilePixels)> = (0..2200)
            .map(|index| {
                let mut bytes = vec![0u8; RASTER_TILE_PIXEL_COUNT * if index % 4 == 1 { 8 } else { 4 }];
                if index % 2 == 0 {
                    bytes.iter_mut().for_each(|byte| *byte = rng.random());
                } else {
                    bytes[..8].copy_from_slice(&(index as u64).to_le_bytes());
                }
                let pixels = tile_from_bytes(&bytes).unwrap();
                (TileHash::of(&pixels), pixels)
            })
            .collect();
        let packs = pack_paste(tiles.clone());
        assert!(packs.len() > 1);
        assert!(packs.iter().all(|(_, pack)| pack.len() <= PASTE_PACK_BYTES));
        let mut reversed = tiles.clone();
        reversed.reverse();
        assert_eq!(pack_paste(reversed), packs);
        let read: HashMap<TileHash, TilePixels> =
            packs.iter().flat_map(|(_, pack)| read_fetched(pack).unwrap()).collect();
        assert_eq!(read.len(), tiles.len());
        assert!(tiles.iter().all(|(hash, pixels)| read.get(hash) == Some(pixels)));
    }

    #[test]
    fn paste_operation_keeps_old_format() {
        use studio_core::operation::{NewLayer, NewLayerKind, decode, encode};
        let kind = |packs: Vec<String>| OperationKind::PasteLayer {
            id: studio_core::layer::LayerId(3),
            parent: None,
            above: None,
            layer: NewLayer::new("Pasted".into(), NewLayerKind::Raster { length: std::num::NonZeroU32::MIN }),
            frame: 0,
            offset: (0, 0),
            tiles: Vec::new(),
            packs,
        };
        let operation = |kind| Operation { author: Default::default(), action: Default::default(), kind };
        let old_bytes = encode(&[operation(kind(Vec::new()))]);
        assert!(decode(&old_bytes).unwrap()[0] == operation(kind(Vec::new())));
        let new_bytes = encode(&[operation(kind(vec!["ab".repeat(32)]))]);
        assert!(new_bytes.len() > old_bytes.len());
        assert!(decode(&new_bytes).unwrap()[0] == operation(kind(vec!["ab".repeat(32)])));
    }

    #[test]
    fn snapshot_round_trip() {
        let revision: Revision = serde_json::from_value(serde_json::json!({
            "title": "t", "width": 64, "height": 64, "frame_count": 1, "next_sequence": [], "root": [], "layers": [], "seq": 7
        }))
        .unwrap();
        let mut rng = rand::rng();
        let tiles: Vec<(TileHash, TilePixels)> = (0..1200)
            .map(|index| {
                let mut bytes = vec![0u8; RASTER_TILE_PIXEL_COUNT * if index % 4 == 1 { 8 } else { 4 }];
                if index % 3 != 2 {
                    bytes.iter_mut().for_each(|byte| *byte = rng.random());
                } else {
                    bytes[..8].copy_from_slice(&(index as u64).to_le_bytes());
                }
                let pixels = tile_from_bytes(&bytes).unwrap();
                (TileHash::of(&pixels), pixels)
            })
            .collect();
        let mut writer = SnapshotWriter::new(&revision, tiles.clone()).unwrap();
        let mut parts = Vec::new();
        while let Some(part) = writer.next_part() {
            parts.push(part);
        }
        assert!(parts.len() > 1);
        assert!(parts[..parts.len() - 1].iter().all(|part| part.len() == PART_BYTES));
        let bytes = parts.concat();
        let (read, found) = read_snapshot(&bytes).unwrap();
        assert_eq!(read.seq, revision.seq);
        assert_eq!(found.len(), tiles.len());
        assert!(tiles.iter().all(|(hash, pixels)| found[hash] == *pixels));
        let again: Vec<u8> = {
            let mut writer = SnapshotWriter::new(&revision, tiles.into_iter().rev().collect()).unwrap();
            std::iter::from_fn(|| writer.next_part()).flatten().collect()
        };
        assert_eq!(again, bytes);
    }
}
