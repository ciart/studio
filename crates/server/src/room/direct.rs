use serde::Deserialize;
use worker::{Result, wasm_bindgen::JsValue};

use super::{DocumentRoom, StoredOp, int, send, text};
use crate::util::now;

const IMPORT_ROWS: i64 = 500;

#[derive(Deserialize)]
struct Pending {
    n: Option<f64>,
}

#[derive(Deserialize)]
struct Device {
    user_id: String,
    device: String,
    number: f64,
}

#[derive(Deserialize)]
struct Tile {
    hash: String,
    pinned: f64,
}

#[derive(Deserialize)]
struct Op {
    seq: f64,
    participant: f64,
    actions: f64,
    at: f64,
    data: String,
}

#[derive(Deserialize)]
struct DirectRevision {
    seq: f64,
    key: String,
    user_id: String,
    bytes: f64,
    hashes: String,
}

#[derive(Deserialize, serde::Serialize)]
pub(super) struct Renumbered {
    first: i64,
    last: i64,
    offset: i64,
}

fn whole(value: i64) -> JsValue {
    JsValue::from_f64(value as f64)
}

impl DocumentRoom {
    pub(super) fn renumbered(&self) -> Result<Vec<Renumbered>> {
        self.rows::<Renumbered>("SELECT first, last, offset FROM imported ORDER BY first", vec![])
    }

    pub(super) async fn report_head(&self) -> Result<()> {
        let Some(document) = self.meta("document")? else {
            return Ok(());
        };
        let head = self.number("head")?;
        if self.number("reported")? == head && self.meta("reported")?.is_some() {
            return Ok(());
        }
        self.env
            .d1("DB")?
            .prepare("UPDATE documents SET room_head = MAX(room_head, ?) WHERE id = ?")
            .bind(&[whole(head), document.as_str().into()])?
            .run()
            .await?;
        self.set_meta("reported", head)
    }

    pub(super) async fn sync_direct(&self) {
        if let Err(error) = self.import_direct().await {
            worker::console_error!("direct import failed: {error}");
        }
        if let Err(error) = self.report_head().await {
            worker::console_error!("room head report failed: {error}");
        }
    }

    async fn import_direct(&self) -> Result<()> {
        let Some(document) = self.meta("document")? else {
            return Ok(());
        };
        let db = self.env.d1("DB")?;
        let through = self.number("direct_through")?;
        let pending: Option<Pending> = db
            .prepare(
                "SELECT (SELECT COUNT(*) FROM direct_ops WHERE document_id = ?1)
                      + (SELECT COUNT(*) FROM direct_tiles WHERE document_id = ?1)
                      + (SELECT COUNT(*) FROM direct_revisions WHERE document_id = ?1) AS n",
            )
            .bind(&[document.as_str().into()])?
            .first(None)
            .await?;
        if pending.and_then(|row| row.n).unwrap_or(0.) == 0. {
            return Ok(());
        }
        let devices: Vec<Device> = db
            .prepare("SELECT user_id, device, number FROM direct_devices WHERE document_id = ?")
            .bind(&[document.as_str().into()])?
            .all()
            .await?
            .results()?;
        for device in &devices {
            self.sql.exec(
                "INSERT OR IGNORE INTO devices (user_id, device, number) VALUES (?, ?, ?)",
                vec![text(&device.user_id), text(&device.device), int(device.number as i64)],
            )?;
            self.sql.exec(
                "INSERT OR IGNORE INTO devices (user_id, device, number) VALUES (?, ?, ?)",
                vec![
                    text(&device.user_id),
                    text(&format!("direct:{}", device.device)),
                    int(device.number as i64),
                ],
            )?;
        }
        let tiles: Vec<Tile> = db
            .prepare("SELECT hash, pinned FROM direct_tiles WHERE document_id = ?")
            .bind(&[document.as_str().into()])?
            .all()
            .await?
            .results()?;
        if !tiles.is_empty() {
            self.ensure_index().await?;
            for tile in &tiles {
                self.keep_tile(&document, &tile.hash, tile.pinned != 0.)?;
            }
        }
        let mut through = through;
        let mut moved: Option<i64> = None;
        loop {
            let ops: Vec<Op> = db
                .prepare(
                    "SELECT seq, participant, actions, at, data FROM direct_ops
                     WHERE document_id = ? AND seq > ? ORDER BY seq LIMIT ?",
                )
                .bind(&[document.as_str().into(), whole(through), whole(IMPORT_ROWS)])?
                .all()
                .await?
                .results()?;
            if ops.is_empty() {
                break;
            }
            let count = ops.len() as i64;
            let sockets = self.sockets();
            for op in ops {
                let direct = op.seq as i64;
                let seq = self.head()? + 1;
                if seq != direct {
                    moved.get_or_insert(direct);
                    self.sql.exec(
                        "INSERT OR REPLACE INTO imported (first, last, offset) VALUES (?, ?, ?)",
                        vec![int(direct), int(direct), int(seq - direct)],
                    )?;
                }
                if self.pending.borrow().is_empty() {
                    self.set_meta("dirty", 1)?;
                    self.since.set(now());
                }
                let actions = op.actions as i64;
                let total = self.actions_since_revision()? + actions;
                self.pending_bytes.set(self.pending_bytes.get() + op.data.len());
                let message = serde_json::json!({
                    "type": "op",
                    "seq": seq,
                    "participant": op.participant as i64,
                    "data": op.data,
                });
                self.pending.borrow_mut().push(StoredOp {
                    seq,
                    participant: op.participant as i64,
                    actions,
                    at: op.at as i64,
                    data: op.data,
                });
                self.actions.set(Some(total));
                for (socket, _) in &sockets {
                    send(socket, &message);
                }
                through = direct;
            }
            self.set_meta("direct_through", through)?;
            self.persist()?;
            if count < IMPORT_ROWS {
                break;
            }
        }
        let revisions: Vec<DirectRevision> = db
            .prepare(
                "SELECT seq, key, user_id, bytes, hashes FROM direct_revisions
                 WHERE document_id = ? AND seq <= ? ORDER BY seq",
            )
            .bind(&[document.as_str().into(), whole(through)])?
            .all()
            .await?
            .results()?;
        let bucket = self.env.bucket("BLOBS")?;
        for revision in &revisions {
            let seq = revision.seq as i64;
            let moved = moved.is_some_and(|first| seq >= first);
            let hashes: Vec<String> = serde_json::from_str(&revision.hashes).unwrap_or_default();
            let added = !moved
                && self
                    .add_revision(seq, &revision.key, &revision.user_id, revision.bytes as i64)?
                    .status_code()
                    == 200;
            if added {
                self.open_spans(seq, &hashes)?;
            } else {
                bucket.delete(revision.key.clone()).await?;
            }
        }
        if !revisions.is_empty()
            && let Err(error) = self.purge().await
        {
            worker::console_error!("purge failed: {error}");
        }
        self.report_head().await?;
        db.batch(vec![
            db.prepare("DELETE FROM direct_ops WHERE document_id = ? AND seq <= ?")
                .bind(&[document.as_str().into(), whole(through)])?,
            db.prepare("DELETE FROM direct_revisions WHERE document_id = ? AND seq <= ?")
                .bind(&[document.as_str().into(), whole(through)])?,
            db.prepare("DELETE FROM direct_tiles WHERE document_id = ? AND hash IN (SELECT value FROM json_each(?))")
                .bind(&[
                    document.as_str().into(),
                    serde_json::to_string(&tiles.iter().map(|tile| tile.hash.as_str()).collect::<Vec<_>>())?.into(),
                ])?,
        ])
        .await?;
        Ok(())
    }
}
