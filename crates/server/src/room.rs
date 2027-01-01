use std::{
    cell::{Cell, RefCell},
    io::{Read, Write},
};

use flate2::{Compression, read::GzDecoder, write::GzEncoder};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use worker::{
    DurableObject, Env, Request, Response, Result, SqlStorage, SqlStorageValue, State, WebSocket,
    WebSocketIncomingMessage, WebSocketPair, durable_object,
};

mod direct;
mod storage;

pub use storage::tile_key;

use crate::{
    documents::Role,
    util::{decode, fail, json, now},
};

pub const SNAPSHOT_ACTIONS: i64 = 256;
pub const MAX_SNAPSHOT_ACTIONS: i64 = 4096;
pub const SNAPSHOT_BYTES_PER_ACTION: i64 = 32 * 1024;
pub const CHUNK_OPS: i64 = 1024;
pub const REVISION_OPS: i64 = 16384;
const DELETED: u16 = 4410;
const MAX_OP_BYTES: usize = 1 << 20;
const BACKLOG_BATCH: usize = 512;
const MAX_READ: i64 = 10_000;
const BACKLOG_BYTES: usize = 512 * 1024;
const PERSIST_BYTES: usize = 1 << 20;
const PERSIST_AGE: i64 = 30_000;
const REQUEST_TIMEOUT: i64 = 60_000;
const RESYNC: u16 = 4412;

#[derive(Clone, Serialize, Deserialize)]
struct Attachment {
    user: String,
    participant: i64,
    role: Role,
}

#[derive(Serialize, Deserialize)]
pub struct Revision {
    seq: i64,
    key: String,
    #[serde(rename = "createdBy")]
    created_by: String,
    at: i64,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct StoredOp {
    seq: i64,
    participant: i64,
    actions: i64,
    at: i64,
    data: String,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
enum ClientMessage {
    Ops {
        tag: Option<f64>,
        actions: Option<f64>,
        data: String,
    },
    Signal {
        data: serde_json::Value,
    },
    Flush,
}

#[derive(Serialize)]
struct BacklogOp<'a> {
    seq: i64,
    participant: i64,
    data: &'a str,
}

fn send(socket: &WebSocket, message: &serde_json::Value) {
    let _ = socket.send_with_str(message.to_string());
}

fn int(value: i64) -> SqlStorageValue {
    SqlStorageValue::Integer(value)
}

fn text(value: &str) -> SqlStorageValue {
    SqlStorageValue::String(value.to_string())
}

#[durable_object]
pub struct DocumentRoom {
    state: State,
    env: Env,
    sql: SqlStorage,
    flushing: Cell<bool>,
    pending: RefCell<Vec<StoredOp>>,
    pending_bytes: Cell<usize>,
    since: Cell<i64>,
    actions: Cell<Option<i64>>,
    checked: Cell<bool>,
    direct_checked: Cell<bool>,
}

impl DocumentRoom {
    fn rows<T: DeserializeOwned>(&self, query: &str, bindings: Vec<SqlStorageValue>) -> Result<Vec<T>> {
        self.sql.exec(query, bindings)?.to_array()
    }

    fn meta(&self, key: &str) -> Result<Option<String>> {
        #[derive(Deserialize)]
        struct Row {
            value: String,
        }
        Ok(self
            .rows::<Row>("SELECT value FROM meta WHERE key = ?", vec![text(key)])?
            .pop()
            .map(|row| row.value))
    }

    fn set_meta(&self, key: &str, value: impl ToString) -> Result<()> {
        self.sql.exec(
            "INSERT OR REPLACE INTO meta (key, value) VALUES (?, ?)",
            vec![text(key), text(&value.to_string())],
        )?;
        Ok(())
    }

    fn clear_meta(&self, key: &str) -> Result<()> {
        self.sql.exec("DELETE FROM meta WHERE key = ?", vec![text(key)])?;
        Ok(())
    }

    fn number(&self, key: &str) -> Result<i64> {
        Ok(self.meta(key)?.and_then(|value| value.parse().ok()).unwrap_or(0))
    }

    fn head(&self) -> Result<i64> {
        if let Some(op) = self.pending.borrow().last() {
            return Ok(op.seq);
        }
        self.number("head")
    }

    fn stored(&self, from: i64, to: i64) -> Result<Vec<StoredOp>> {
        #[derive(Deserialize)]
        struct Batch {
            data: String,
        }
        let mut result = self.rows::<StoredOp>(
            "SELECT seq, participant, actions, at, data FROM ops WHERE seq BETWEEN ? AND ? ORDER BY seq",
            vec![int(from), int(to)],
        )?;
        for batch in self.rows::<Batch>(
            "SELECT data FROM batches WHERE first <= ? AND last >= ? ORDER BY first",
            vec![int(to), int(from)],
        )? {
            let ops: Vec<StoredOp> = serde_json::from_str(&batch.data)?;
            result.extend(ops.into_iter().filter(|op| (from..=to).contains(&op.seq)));
        }
        result.extend(
            self.pending
                .borrow()
                .iter()
                .filter(|op| (from..=to).contains(&op.seq))
                .cloned(),
        );
        result.sort_by_key(|op| op.seq);
        result.dedup_by_key(|op| op.seq);
        Ok(result)
    }

    fn persist(&self) -> Result<()> {
        let data = {
            let pending = self.pending.borrow();
            let (Some(first), Some(last)) = (pending.first(), pending.last()) else {
                return Ok(());
            };
            (first.seq, last.seq, serde_json::to_string(&*pending)?)
        };
        let (first, last, data) = data;
        self.sql.exec(
            "INSERT INTO batches (first, last, data) VALUES (?, ?, ?)",
            vec![int(first), int(last), text(&data)],
        )?;
        self.set_meta("head", last)?;
        self.set_meta("actions", self.actions_since_revision()?)?;
        self.clear_meta("dirty")?;
        self.pending.borrow_mut().clear();
        self.pending_bytes.set(0);
        for (socket, _) in self.sockets() {
            send(&socket, &serde_json::json!({ "type": "persisted", "seq": last }));
        }
        Ok(())
    }

    fn recover(&self) -> Result<bool> {
        if self.checked.replace(true) || self.meta("dirty")?.is_none() {
            return Ok(false);
        }
        self.clear_meta("dirty")?;
        for (socket, _) in self.sockets() {
            let _ = socket.close(Some(RESYNC), Some("room restarted"));
        }
        Ok(true)
    }

    fn latest(&self) -> Result<Option<Revision>> {
        Ok(self
            .rows::<Revision>(
                "SELECT seq, key, created_by AS createdBy, at FROM revisions WHERE dropped IS NULL ORDER BY seq DESC LIMIT 1",
                vec![],
            )?
            .pop())
    }

    fn count_actions_after(&self, since: i64) -> Result<i64> {
        let total = self
            .stored(since + 1, self.head()?)?
            .iter()
            .map(|op| op.actions)
            .sum();
        self.set_meta("actions", total)?;
        self.actions.set(Some(total));
        Ok(total)
    }

    fn actions_since_revision(&self) -> Result<i64> {
        if let Some(total) = self.actions.get() {
            return Ok(total);
        }
        if let Some(total) = self.meta("actions")?.and_then(|value| value.parse().ok()) {
            self.actions.set(Some(total));
            return Ok(total);
        }
        self.count_actions_after(self.latest()?.map_or(0, |revision| revision.seq))
    }

    fn revision_due(&self) -> Result<bool> {
        #[derive(Deserialize)]
        struct Row {
            bytes: i64,
        }
        let bytes = self
            .rows::<Row>("SELECT bytes FROM revisions WHERE dropped IS NULL ORDER BY seq DESC LIMIT 1", vec![])?
            .pop()
            .map_or(0, |row| row.bytes);
        let due = (bytes / SNAPSHOT_BYTES_PER_ACTION).clamp(SNAPSHOT_ACTIONS, MAX_SNAPSHOT_ACTIONS);
        if self.actions_since_revision()? >= due {
            return Ok(true);
        }
        let since = self.latest()?.map_or(0, |revision| revision.seq);
        Ok(self.head()? - since >= REVISION_OPS)
    }

    fn participant(&self, user: &str, device: &str, owner: bool) -> Result<i64> {
        #[derive(Deserialize)]
        struct Row {
            number: Option<i64>,
        }
        if let Some(number) = self
            .rows::<Row>(
                "SELECT number FROM devices WHERE user_id = ? AND device = ?",
                vec![text(user), text(device)],
            )?
            .pop()
            .and_then(|row| row.number)
        {
            return Ok(number);
        }
        let taken = |number: i64| -> Result<bool> {
            Ok(!self
                .rows::<Row>("SELECT number FROM devices WHERE number = ?", vec![int(number)])?
                .is_empty())
        };
        let number = if owner && !taken(0)? {
            0
        } else {
            let top = self
                .rows::<Row>(
                    "SELECT MAX(number) AS number FROM devices WHERE number < ?",
                    vec![int(crate::direct::DIRECT_PARTICIPANTS)],
                )?
                .pop()
                .and_then(|row| row.number)
                .unwrap_or(0);
            (top + 1).max(1)
        };
        self.sql.exec(
            "INSERT INTO devices (user_id, device, number) VALUES (?, ?, ?)",
            vec![text(user), text(device), int(number)],
        )?;
        Ok(number)
    }

    fn sockets(&self) -> Vec<(WebSocket, Attachment)> {
        self.state
            .get_websockets()
            .into_iter()
            .filter_map(|socket| {
                let attachment = socket.deserialize_attachment::<Attachment>().ok().flatten()?;
                Some((socket, attachment))
            })
            .collect()
    }

    fn same(a: &WebSocket, b: &WebSocket) -> bool {
        let a: &worker::web_sys::WebSocket = a.as_ref();
        let b: &worker::web_sys::WebSocket = b.as_ref();
        worker::js_sys::Object::is(a, b)
    }

    fn join(&self, request: &Request) -> Result<Response> {
        let headers = request.headers();
        let (Some(user), Some(role), Some(device)) = (
            headers.get("x-studio-user")?,
            headers.get("x-studio-role")?,
            headers.get("x-studio-device")?,
        ) else {
            return fail(400, "bad request");
        };
        let Ok(role) = serde_json::from_value::<Role>(serde_json::Value::String(role)) else {
            return fail(400, "bad role");
        };
        let participant = self.participant(&user, &device, role == Role::Owner)?;
        for (socket, attachment) in self.sockets() {
            if attachment.participant == participant {
                let _ = socket.close(Some(4409), Some("replaced by a newer connection"));
            }
        }

        let pair = WebSocketPair::new()?;
        let server = pair.server;
        self.state.accept_web_socket(&server);
        server.serialize_attachment(Attachment {
            user,
            participant,
            role,
        })?;

        let revision = self.latest()?;
        let online: Vec<i64> = self
            .sockets()
            .into_iter()
            .filter(|(socket, _)| !Self::same(socket, &server))
            .map(|(_, attachment)| attachment.participant)
            .collect();
        send(
            &server,
            &serde_json::json!({
                "type": "welcome",
                "participant": participant,
                "role": role,
                "head": self.head()?,
                "persisted": self.number("head")?,
                "revision": revision.as_ref().map(|revision| serde_json::json!({ "seq": revision.seq })),
                "participants": online,
                "imported": self.renumbered()?,
            }),
        );
        let tail = self.stored(revision.map_or(0, |revision| revision.seq) + 1, self.head()?)?;
        let mut batches: Vec<Vec<&StoredOp>> = vec![Vec::new()];
        let mut bytes = 0;
        for op in &tail {
            let current = batches.last().map_or(0, Vec::len);
            if current > 0 && (current >= BACKLOG_BATCH || bytes + op.data.len() > BACKLOG_BYTES) {
                batches.push(Vec::new());
                bytes = 0;
            }
            bytes += op.data.len();
            if let Some(batch) = batches.last_mut() {
                batch.push(op);
            }
        }
        let count = batches.len();
        for (index, batch) in batches.into_iter().enumerate() {
            let ops: Vec<BacklogOp> = batch
                .iter()
                .map(|op| BacklogOp {
                    seq: op.seq,
                    participant: op.participant,
                    data: &op.data,
                })
                .collect();
            let message = serde_json::json!({ "type": "backlog", "ops": ops, "done": index + 1 == count });
            if server.send_with_str(message.to_string()).is_err() {
                let _ = server.close(Some(1011), Some("backlog too large"));
                return Response::from_websocket(pair.client);
            }
        }
        for (socket, _) in self.sockets() {
            if !Self::same(&socket, &server) {
                send(&socket, &serde_json::json!({ "type": "joined", "participant": participant }));
            }
        }
        Response::from_websocket(pair.client)
    }

    fn request_revision_if_due(&self, sockets: &[(WebSocket, Attachment)]) -> Result<()> {
        if !self.revision_due()? {
            return Ok(());
        }
        let recent = self
            .number("requested_at")
            .map(|at| now() - at < REQUEST_TIMEOUT)?;
        if let Some(pending) = self.meta("requested")?
            && recent
            && sockets
                .iter()
                .any(|(_, attachment)| attachment.participant.to_string() == pending)
        {
            return Ok(());
        }
        let Some((socket, attachment)) = sockets
            .iter()
            .filter(|(_, attachment)| attachment.role != Role::Viewer)
            .min_by_key(|(_, attachment)| attachment.participant)
        else {
            return Ok(());
        };
        self.set_meta("requested", attachment.participant)?;
        self.set_meta("requested_at", now())?;
        send(socket, &serde_json::json!({ "type": "revision-request", "seq": self.head()? }));
        Ok(())
    }

    async fn flush(&self) -> Result<()> {
        if self.flushing.replace(true) {
            return Ok(());
        }
        let result = self.flush_chunks().await;
        self.sync_direct().await;
        self.flushing.set(false);
        result
    }

    async fn flush_chunks(&self) -> Result<()> {
        while self.number("head")? - self.number("chunked")? >= CHUNK_OPS {
            let start = self.number("chunked")? + 1;
            let last = start + CHUNK_OPS - 1;
            let rows = self.stored(start, last)?;
            let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
            for (index, row) in rows.iter().enumerate() {
                if index > 0 {
                    encoder.write_all(b"\n")?;
                }
                encoder.write_all(serde_json::to_string(row)?.as_bytes())?;
            }
            let compressed = encoder.finish()?;
            let bytes = compressed.len() as i64;
            let key = format!(
                "docs/{}/ops/{start:012}.jsonl.gz",
                self.meta("document")?.unwrap_or_default()
            );
            self.env.bucket("BLOBS")?.put(key.clone(), compressed).execute().await?;
            self.sql.exec(
                "INSERT OR REPLACE INTO chunks (start, last, key, bytes) VALUES (?, ?, ?, ?)",
                vec![int(start), int(last), text(&key), int(bytes)],
            )?;
            self.set_meta("chunked", last)?;
            self.prune()?;
        }
        Ok(())
    }

    fn prune(&self) -> Result<()> {
        let through = self
            .number("chunked")?
            .min(self.latest()?.map_or(0, |revision| revision.seq));
        if through > 0 {
            self.sql.exec("DELETE FROM ops WHERE seq <= ?", vec![int(through)])?;
            self.sql.exec("DELETE FROM batches WHERE last <= ?", vec![int(through)])?;
        }
        Ok(())
    }

    fn query(request: &Request, name: &str) -> Result<Option<String>> {
        Ok(request
            .url()?
            .query_pairs()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.into_owned()))
    }

    fn state_json(&self) -> Result<Response> {
        let revision = self.latest()?;
        json(
            &serde_json::json!({
                "head": self.head()?,
                "revision": revision.map(|revision| serde_json::json!({ "seq": revision.seq, "at": revision.at })),
                "actionsSinceRevision": self.actions_since_revision()?,
            }),
            200,
        )
    }

    fn add_revision(&self, seq: i64, key: &str, user: &str, bytes: i64) -> Result<Response> {
        self.persist()?;
        if seq < 0 || seq > self.head()? {
            return fail(409, "seq beyond head");
        }
        if seq <= self.latest()?.map_or(-1, |revision| revision.seq) {
            return fail(409, "seq not after latest revision");
        }
        self.sql.exec(
            "INSERT INTO revisions (seq, key, created_by, at, bytes) VALUES (?, ?, ?, ?, ?)",
            vec![int(seq), text(key), text(user), int(now()), int(bytes)],
        )?;
        if key.ends_with(".snap") {
            self.sql.exec(
                "UPDATE revisions SET dropped = ? WHERE dropped IS NULL AND seq < ? AND seq > (SELECT MIN(seq) FROM revisions)",
                vec![int(now()), int(seq)],
            )?;
        }
        self.count_actions_after(seq)?;
        self.clear_meta("requested")?;
        self.prune()?;
        for (socket, _) in self.sockets() {
            send(&socket, &serde_json::json!({ "type": "revision", "seq": seq }));
        }
        json(&serde_json::json!({ "ok": true }), 200)
    }

    async fn destroy(&self) -> Result<Response> {
        for (socket, _) in self.sockets() {
            let _ = socket.close(Some(DELETED), Some("document deleted"));
        }
        self.pending.borrow_mut().clear();
        self.state.storage().delete_all().await?;
        json(&serde_json::json!({ "ok": true }), 200)
    }

    async fn read_ops(&self, from: i64, to: i64) -> Result<Vec<StoredOp>> {
        let last = to.min(from + MAX_READ - 1).min(self.head()?);
        if last < from {
            return Ok(Vec::new());
        }
        #[derive(Deserialize)]
        struct Chunk {
            key: String,
        }
        let mut result = Vec::new();
        for chunk in self.rows::<Chunk>(
            "SELECT key FROM chunks WHERE last >= ? AND start <= ? ORDER BY start",
            vec![int(from), int(last)],
        )? {
            let object = self
                .env
                .bucket("BLOBS")?
                .get(chunk.key.clone())
                .execute()
                .await?
                .ok_or_else(|| format!("missing op chunk {}", chunk.key))?;
            let compressed = object.body().ok_or("op chunk without body")?.bytes().await?;
            let mut lines = String::new();
            GzDecoder::new(compressed.as_slice()).read_to_string(&mut lines)?;
            for line in lines.lines() {
                let op: StoredOp = serde_json::from_str(line)?;
                if (from..=last).contains(&op.seq) {
                    result.push(op);
                }
            }
        }
        let seen: std::collections::HashSet<i64> = result.iter().map(|op| op.seq).collect();
        for op in self.stored(from, last)? {
            if !seen.contains(&op.seq) {
                result.push(op);
            }
        }
        result.sort_by_key(|op| op.seq);
        Ok(result)
    }

    fn receive_ops(
        &self,
        socket: &WebSocket,
        attachment: &Attachment,
        tag: Option<f64>,
        actions: Option<f64>,
        data: String,
    ) -> Result<bool> {
        let error = |reason: &str| {
            send(socket, &serde_json::json!({ "type": "error", "tag": tag, "reason": reason }));
            Ok(false)
        };
        if attachment.role == Role::Viewer {
            return error("read-only");
        }
        let Some(bytes) = decode(&data) else {
            return error("malformed");
        };
        if bytes.is_empty() || bytes.len() > MAX_OP_BYTES {
            return error("size");
        }
        let actions = actions
            .filter(|actions| actions.fract() == 0. && *actions > 0. && *actions < 1e9)
            .map_or(0, |actions| actions as i64);
        let seq = self.head()? + 1;
        let total = self.actions_since_revision()? + actions;
        if self.pending.borrow().is_empty() {
            self.set_meta("dirty", 1)?;
            self.since.set(now());
        }
        self.pending.borrow_mut().push(StoredOp {
            seq,
            participant: attachment.participant,
            actions,
            at: now(),
            data: data.clone(),
        });
        self.pending_bytes.set(self.pending_bytes.get() + data.len());
        self.actions.set(Some(total));

        let sockets = self.sockets();
        for (other, _) in &sockets {
            let mut message = serde_json::json!({
                "type": "op",
                "seq": seq,
                "participant": attachment.participant,
                "data": data,
            });
            if Self::same(other, socket)
                && let Some(tag) = tag
            {
                message["tag"] = serde_json::json!(tag);
            }
            send(other, &message);
        }
        self.request_revision_if_due(&sockets)?;
        Ok(self.pending_bytes.get() >= PERSIST_BYTES || now() - self.since.get() >= PERSIST_AGE)
    }
}

impl DurableObject for DocumentRoom {
    fn new(state: State, env: Env) -> Self {
        let sql = state.storage().sql();
        sql.exec(
            "CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS devices (user_id TEXT NOT NULL, device TEXT NOT NULL, number INTEGER NOT NULL UNIQUE, PRIMARY KEY (user_id, device));
             CREATE TABLE IF NOT EXISTS ops (seq INTEGER PRIMARY KEY, participant INTEGER NOT NULL, actions INTEGER NOT NULL, at INTEGER NOT NULL, data TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS revisions (seq INTEGER PRIMARY KEY, key TEXT NOT NULL, created_by TEXT NOT NULL, at INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS chunks (start INTEGER PRIMARY KEY, last INTEGER NOT NULL, key TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS batches (first INTEGER PRIMARY KEY, last INTEGER NOT NULL, data TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS imported (first INTEGER PRIMARY KEY, last INTEGER NOT NULL, offset INTEGER NOT NULL);",
            None,
        )
        .expect("room schema");
        let room = Self {
            state,
            env,
            sql,
            flushing: Cell::new(false),
            pending: RefCell::new(Vec::new()),
            pending_bytes: Cell::new(0),
            since: Cell::new(0),
            actions: Cell::new(None),
            checked: Cell::new(false),
            direct_checked: Cell::new(false),
        };
        room.migrate().expect("room migration");
        room
    }

    async fn fetch(&self, mut request: Request) -> Result<Response> {
        self.recover()?;
        if let Some(document) = request.headers().get("x-studio-document")?
            && self.meta("document")?.is_none()
        {
            self.set_meta("document", document)?;
        }
        if !self.direct_checked.replace(true) {
            self.sync_direct().await;
        }
        match request.path().as_str() {
            "/live" => {
                if request.headers().get("upgrade")?.as_deref() != Some("websocket") {
                    return fail(426, "expected websocket");
                }
                self.sync_direct().await;
                self.join(&request)
            }
            "/state" => self.state_json(),
            "/revisions" => json(
                &self.rows::<Revision>(
                    "SELECT seq, key, created_by AS createdBy, at FROM revisions WHERE dropped IS NULL ORDER BY seq",
                    vec![],
                )?,
                200,
            ),
            "/revision-key" => {
                let seq = Self::query(&request, "seq")?.and_then(|seq| seq.parse::<i64>().ok());
                #[derive(Deserialize)]
                struct Row {
                    key: String,
                }
                match seq.and_then(|seq| {
                    self.rows::<Row>("SELECT key FROM revisions WHERE seq = ? AND dropped IS NULL", vec![int(seq)])
                        .ok()?
                        .pop()
                }) {
                    Some(row) => json(&row.key, 200),
                    None => fail(404, "no such revision"),
                }
            }
            "/add-revision" => {
                #[derive(Deserialize)]
                struct Body {
                    seq: i64,
                    key: String,
                    user: String,
                    #[serde(default)]
                    bytes: i64,
                    #[serde(default)]
                    hashes: Vec<String>,
                }
                let body: Body = request.json().await?;
                self.add_revision_checked(body.seq, &body.key, &body.user, body.bytes, &body.hashes)
                    .await
            }
            "/tiles-missing" => {
                #[derive(Deserialize)]
                struct Body {
                    hashes: Vec<String>,
                    #[serde(default)]
                    pin: bool,
                }
                let body: Body = request.json().await?;
                json(
                    &serde_json::json!({ "missing": self.missing_tiles(&body.hashes, body.pin).await? }),
                    200,
                )
            }
            "/tiles-claim" => {
                #[derive(Deserialize)]
                struct Body {
                    hashes: Vec<String>,
                }
                let body: Body = request.json().await?;
                self.claim_tiles(&body.hashes).await
            }
            "/tiles-stored" => {
                #[derive(Deserialize)]
                struct Body {
                    claim: f64,
                    tiles: Vec<(String, i64)>,
                }
                let body: Body = request.json().await?;
                self.store_tiles(body.claim as i64, &body.tiles)
            }
            "/tile-put" => {
                let Some(hash) = Self::query(&request, "hash")? else {
                    return fail(400, "hash");
                };
                let body = request.bytes().await?;
                self.put_tile(&hash, body).await
            }
            "/usage" => {
                self.ensure_index().await?;
                self.usage_json()
            }
            "/destroy" => self.destroy().await,
            "/ops" => {
                let from = Self::query(&request, "from")?
                    .and_then(|value| value.parse::<i64>().ok())
                    .unwrap_or(1);
                let to = Self::query(&request, "to")?
                    .and_then(|value| value.parse::<i64>().ok())
                    .unwrap_or(i64::MAX);
                if from < 1 {
                    return fail(400, "bad range");
                }
                json(&self.read_ops(from, to).await?, 200)
            }
            _ => fail(404, "not found"),
        }
    }

    async fn websocket_message(&self, socket: WebSocket, message: WebSocketIncomingMessage) -> Result<()> {
        if self.recover()? {
            return Ok(());
        }
        if !self.direct_checked.replace(true) {
            self.sync_direct().await;
        }
        let Some(attachment) = socket.deserialize_attachment::<Attachment>()? else {
            return Ok(());
        };
        let WebSocketIncomingMessage::String(raw) = message else {
            send(&socket, &serde_json::json!({ "type": "error", "reason": "text frames only" }));
            return Ok(());
        };
        let Ok(message) = serde_json::from_str::<ClientMessage>(&raw) else {
            send(&socket, &serde_json::json!({ "type": "error", "reason": "malformed" }));
            return Ok(());
        };
        match message {
            ClientMessage::Signal { data } => {
                for (other, _) in self.sockets() {
                    if !Self::same(&other, &socket) {
                        send(
                            &other,
                            &serde_json::json!({ "type": "signal", "participant": attachment.participant, "data": data }),
                        );
                    }
                }
            }
            ClientMessage::Ops { tag, actions, data } => {
                if self.receive_ops(&socket, &attachment, tag, actions, data)? {
                    self.persist()?;
                    self.flush().await?;
                }
            }
            ClientMessage::Flush => {
                self.persist()?;
                self.flush().await?;
            }
        }
        Ok(())
    }

    async fn websocket_close(&self, socket: WebSocket, _code: usize, _reason: String, _clean: bool) -> Result<()> {
        self.recover()?;
        let Some(attachment) = socket.deserialize_attachment::<Attachment>()? else {
            return Ok(());
        };
        if self.meta("requested")? == Some(attachment.participant.to_string()) {
            self.clear_meta("requested")?;
        }
        let remaining: Vec<_> = self
            .sockets()
            .into_iter()
            .filter(|(other, _)| !Self::same(other, &socket))
            .collect();
        if remaining.is_empty() {
            self.persist()?;
            self.flush().await?;
        }
        if remaining
            .iter()
            .any(|(_, other)| other.participant == attachment.participant)
        {
            return Ok(());
        }
        for (other, _) in &remaining {
            send(other, &serde_json::json!({ "type": "left", "participant": attachment.participant }));
        }
        self.request_revision_if_due(&remaining)
    }

    async fn websocket_error(&self, _socket: WebSocket, _error: worker::Error) -> Result<()> {
        Ok(())
    }
}
