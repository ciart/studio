use serde::{Deserialize, Serialize};
use worker::{Response, Result};

use super::{DocumentRoom, int, text};
use crate::util::{json, now};

pub const KEEP_RECENT: usize = 4;
pub const HISTORY_RATIO: i64 = 2;
pub const HISTORY_MIN: i64 = 64 << 20;
pub const HISTORY_MAX: i64 = 1 << 30;
const DROP_GRACE: i64 = 60 * 60 * 1000;
const UPLOAD_GRACE: i64 = 24 * 60 * 60 * 1000;
const PURGE_LIMIT: i64 = 1000;
const CLAIM_GRACE: i64 = 60 * 60 * 1000;
const THIN_STEPS: usize = 32;
const SCHEMA: i64 = 3;
const STORED: i64 = 1;
const PENDING: i64 = 0;

const NEEDED: &str = "EXISTS (SELECT 1 FROM spans s JOIN revisions r ON r.seq >= s.start AND (s.stop IS NULL OR r.seq < s.stop)
     WHERE s.hash = t.hash AND r.dropped IS NULL)";
const REFERENCED: &str = "EXISTS (SELECT 1 FROM spans s JOIN revisions r ON r.seq >= s.start AND (s.stop IS NULL OR r.seq < s.stop)
     WHERE s.hash = t.hash)";

#[derive(Serialize, Default, Clone, Copy)]
pub struct Usage {
    pub tiles: i64,
    pub revisions: i64,
    pub ops: i64,
    pub live: i64,
    pub pinned: i64,
    pub history: i64,
    pub allowance: i64,
}

impl Usage {
    pub fn total(&self) -> i64 {
        self.tiles + self.revisions + self.ops
    }
}

#[derive(Deserialize)]
struct Count {
    n: Option<i64>,
}

#[derive(Deserialize)]
struct Kept {
    seq: i64,
    bytes: i64,
}

pub fn tile_key(document: &str, hash: &str) -> String {
    format!("docs/{document}/tiles/{hash}")
}

fn allowance(live: i64) -> i64 {
    (live * HISTORY_RATIO).clamp(HISTORY_MIN, HISTORY_MAX)
}

pub fn thin_choice(kept: &[i64]) -> Option<usize> {
    if kept.len() <= KEEP_RECENT + 1 {
        return None;
    }
    (1..kept.len() - KEEP_RECENT).min_by_key(|&index| (kept[index + 1] - kept[index - 1], index))
}

impl DocumentRoom {
    pub(super) fn migrate(&self) -> Result<()> {
        let schema = self.number("schema")?;
        if schema >= SCHEMA {
            return Ok(());
        }
        if schema < 2 {
            self.migrate_index()?;
        }
        self.sql.exec(
            "CREATE TABLE IF NOT EXISTS claims (id INTEGER PRIMARY KEY, hashes TEXT NOT NULL, at INTEGER NOT NULL);",
            None,
        )?;
        self.set_meta("schema", SCHEMA)
    }

    fn migrate_index(&self) -> Result<()> {
        self.sql.exec(
            "CREATE TABLE IF NOT EXISTS tiles (hash TEXT PRIMARY KEY, bytes INTEGER NOT NULL, state INTEGER NOT NULL, pinned INTEGER NOT NULL DEFAULT 0, at INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS spans (hash TEXT NOT NULL, start INTEGER NOT NULL, stop INTEGER, PRIMARY KEY (hash, start));
             CREATE INDEX IF NOT EXISTS spans_open ON spans (stop, hash);
             CREATE TABLE IF NOT EXISTS trash (key TEXT PRIMARY KEY);
             ALTER TABLE revisions ADD COLUMN bytes INTEGER NOT NULL DEFAULT 0;
             ALTER TABLE revisions ADD COLUMN dropped INTEGER;
             ALTER TABLE chunks ADD COLUMN bytes INTEGER NOT NULL DEFAULT 0;",
            None,
        )?;
        Ok(())
    }

    fn document(&self) -> Result<String> {
        self.meta("document")?.ok_or_else(|| "room without document".into())
    }

    fn count(&self, query: &str, bindings: Vec<worker::SqlStorageValue>) -> Result<i64> {
        Ok(self.rows::<Count>(query, bindings)?.pop().and_then(|row| row.n).unwrap_or(0))
    }

    pub(super) async fn ensure_index(&self) -> Result<()> {
        if self.meta("indexed")?.is_some() {
            return Ok(());
        }
        let document = self.document()?;
        let bucket = self.env.bucket("BLOBS")?;
        for folder in ["tiles", "revs", "ops"] {
            let prefix = format!("docs/{document}/{folder}/");
            let mut cursor: Option<String> = None;
            loop {
                let mut list = bucket.list().prefix(prefix.clone());
                if let Some(cursor) = cursor.take() {
                    list = list.cursor(cursor);
                }
                let page = list.execute().await?;
                for object in page.objects() {
                    let key = object.key();
                    let size = object.size() as i64;
                    match folder {
                        "tiles" => {
                            let hash = key.trim_start_matches(&prefix).to_owned();
                            self.sql.exec(
                                "INSERT OR IGNORE INTO tiles (hash, bytes, state, pinned, at) VALUES (?, ?, ?, 1, ?)",
                                vec![text(&hash), int(size), int(STORED), int(now())],
                            )?;
                        }
                        "revs" => {
                            self.sql.exec(
                                "UPDATE revisions SET bytes = ? WHERE key = ?",
                                vec![int(size), text(&key)],
                            )?;
                        }
                        _ => {
                            self.sql.exec("UPDATE chunks SET bytes = ? WHERE key = ?", vec![int(size), text(&key)])?;
                        }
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
        }
        self.set_meta("indexed", now())
    }

    pub(super) async fn missing_tiles(&self, hashes: &[String], pin: bool) -> Result<Vec<String>> {
        self.ensure_index().await?;
        let list = serde_json::to_string(hashes)?;
        if pin {
            self.sql.exec(
                "INSERT INTO tiles (hash, bytes, state, pinned, at) SELECT value, 0, ?, 1, ? FROM json_each(?) WHERE true
                 ON CONFLICT (hash) DO UPDATE SET pinned = 1",
                vec![int(PENDING), int(now()), text(&list)],
            )?;
        }
        #[derive(Deserialize)]
        struct Row {
            hash: String,
        }
        Ok(self
            .rows::<Row>(
                "SELECT j.value AS hash FROM json_each(?) j LEFT JOIN tiles t ON t.hash = j.value AND t.state = ?
                 WHERE t.hash IS NULL",
                vec![text(&list), int(STORED)],
            )?
            .into_iter()
            .map(|row| row.hash)
            .collect())
    }

    pub(super) async fn put_tile(&self, hash: &str, body: Vec<u8>) -> Result<Response> {
        self.ensure_index().await?;
        let stored = self.count(
            "SELECT COUNT(*) AS n FROM tiles WHERE hash = ? AND state = ?",
            vec![text(hash), int(STORED)],
        )?;
        if stored > 0 {
            return Ok(Response::empty()?.with_status(204));
        }
        let key = tile_key(&self.document()?, hash);
        self.sql.exec(
            "INSERT INTO tiles (hash, bytes, state, pinned, at) VALUES (?, 0, ?, 0, ?)
             ON CONFLICT (hash) DO UPDATE SET state = excluded.state, at = excluded.at",
            vec![text(hash), int(PENDING), int(now())],
        )?;
        self.sql.exec("DELETE FROM trash WHERE key = ?", vec![text(&key)])?;
        let bytes = body.len() as i64;
        self.env.bucket("BLOBS")?.put(key, body).execute().await?;
        self.sql.exec(
            "UPDATE tiles SET state = ?, bytes = ? WHERE hash = ?",
            vec![int(STORED), int(bytes), text(hash)],
        )?;
        Ok(Response::empty()?.with_status(204))
    }

    pub(super) async fn claim_tiles(&self, hashes: &[String]) -> Result<Response> {
        self.ensure_index().await?;
        let document = self.document()?;
        let list = serde_json::to_string(hashes)?;
        #[derive(Deserialize)]
        struct Row {
            hash: String,
        }
        let stored: Vec<String> = self
            .rows::<Row>(
                "SELECT j.value AS hash FROM json_each(?) j JOIN tiles t ON t.hash = j.value AND t.state = ?",
                vec![text(&list), int(STORED)],
            )?
            .into_iter()
            .map(|row| row.hash)
            .collect();
        let wanted: Vec<&String> = hashes.iter().filter(|hash| !stored.contains(hash)).collect();
        if wanted.is_empty() {
            return json(&serde_json::json!({ "claim": 0, "stored": stored }), 200);
        }
        let keys: Vec<String> = wanted.iter().map(|hash| tile_key(&document, hash)).collect();
        self.sql.exec(
            "DELETE FROM trash WHERE key IN (SELECT value FROM json_each(?))",
            vec![text(&serde_json::to_string(&keys)?)],
        )?;
        #[derive(Deserialize)]
        struct Claim {
            id: i64,
        }
        let claim = self
            .rows::<Claim>(
                "INSERT INTO claims (hashes, at) VALUES (?, ?) RETURNING id",
                vec![text(&serde_json::to_string(&wanted)?), int(now())],
            )?
            .pop()
            .map_or(0, |row| row.id);
        json(&serde_json::json!({ "claim": claim, "stored": stored }), 200)
    }

    pub(super) fn store_tiles(&self, claim: i64, tiles: &[(String, i64)]) -> Result<Response> {
        if !tiles.is_empty() {
            self.sql.exec(
                "INSERT INTO tiles (hash, bytes, state, pinned, at)
                 SELECT json_extract(value, '$[0]'), json_extract(value, '$[1]'), ?, 0, ? FROM json_each(?) WHERE true
                 ON CONFLICT (hash) DO UPDATE SET state = excluded.state, bytes = excluded.bytes, at = excluded.at",
                vec![int(STORED), int(now()), text(&serde_json::to_string(tiles)?)],
            )?;
        }
        if claim > 0 {
            self.sql.exec("DELETE FROM claims WHERE id = ?", vec![int(claim)])?;
        }
        json(&serde_json::json!({ "ok": true }), 200)
    }

    pub(super) fn keep_tile(&self, document: &str, hash: &str, pinned: bool) -> Result<()> {
        self.sql.exec(
            "INSERT INTO tiles (hash, bytes, state, pinned, at) VALUES (?, 0, ?, ?, ?)
             ON CONFLICT (hash) DO UPDATE SET state = excluded.state, pinned = MAX(pinned, excluded.pinned), at = excluded.at",
            vec![text(hash), int(STORED), int(pinned as i64), int(now())],
        )?;
        self.sql.exec("DELETE FROM trash WHERE key = ?", vec![text(&tile_key(document, hash))])?;
        Ok(())
    }

    pub(super) fn open_spans(&self, seq: i64, hashes: &[String]) -> Result<()> {
        let list = serde_json::to_string(hashes)?;
        self.sql.exec(
            "UPDATE spans SET stop = ? WHERE stop IS NULL AND hash NOT IN (SELECT value FROM json_each(?))",
            vec![int(seq), text(&list)],
        )?;
        self.sql.exec(
            "INSERT OR IGNORE INTO spans (hash, start, stop) SELECT value, ?, NULL FROM json_each(?)
             WHERE value NOT IN (SELECT hash FROM spans WHERE stop IS NULL)",
            vec![int(seq), text(&list)],
        )?;
        Ok(())
    }

    fn kept(&self) -> Result<Vec<Kept>> {
        self.rows::<Kept>(
            "SELECT seq, bytes FROM revisions WHERE dropped IS NULL ORDER BY seq",
            vec![],
        )
    }

    pub fn usage(&self) -> Result<Usage> {
        let tiles = self.count("SELECT SUM(bytes) AS n FROM tiles WHERE state = 1", vec![])?;
        let revisions = self.count("SELECT SUM(bytes) AS n FROM revisions", vec![])?;
        let ops = self.count("SELECT SUM(bytes) AS n FROM chunks", vec![])?
            + self.count("SELECT SUM(length(data)) AS n FROM batches", vec![])?
            + self.count("SELECT SUM(length(data)) AS n FROM ops", vec![])?;
        let live = self.count(
            "SELECT SUM(t.bytes) AS n FROM spans s JOIN tiles t ON t.hash = s.hash WHERE s.stop IS NULL AND t.state = 1",
            vec![],
        )?;
        let latest = self.kept()?.last().map_or(0, |revision| revision.bytes);
        let live = live + latest;
        Ok(Usage {
            tiles,
            revisions,
            ops,
            live,
            pinned: self.count("SELECT SUM(bytes) AS n FROM tiles WHERE state = 1 AND pinned = 1", vec![])?,
            history: self.history()?,
            allowance: allowance(live),
        })
    }

    fn history(&self) -> Result<i64> {
        let tiles = self.count(
            &format!(
                "SELECT SUM(t.bytes) AS n FROM tiles t WHERE t.state = 1 AND t.pinned = 0 AND {NEEDED}
                 AND NOT EXISTS (SELECT 1 FROM spans o WHERE o.hash = t.hash AND o.stop IS NULL)"
            ),
            vec![],
        )?;
        let kept = self.kept()?;
        let revisions: i64 = kept.iter().rev().skip(1).map(|revision| revision.bytes).sum();
        Ok(tiles + revisions)
    }

    pub(super) fn thin(&self) -> Result<Usage> {
        let mut usage = self.usage()?;
        for _ in 0..THIN_STEPS {
            if usage.history <= usage.allowance {
                break;
            }
            let kept: Vec<i64> = self.kept()?.into_iter().map(|revision| revision.seq).collect();
            let Some(index) = thin_choice(&kept) else {
                break;
            };
            self.sql.exec(
                "UPDATE revisions SET dropped = ? WHERE seq = ?",
                vec![int(now()), int(kept[index])],
            )?;
            usage.history = self.history()?;
        }
        Ok(usage)
    }

    fn doomed(&self) -> Result<Vec<String>> {
        #[derive(Deserialize)]
        struct Row {
            key: String,
            seq: i64,
        }
        let document = self.document()?;
        let old = now() - DROP_GRACE;
        let revisions = self.rows::<Row>(
            "SELECT key, seq FROM revisions WHERE dropped IS NOT NULL AND dropped <= ? LIMIT ?",
            vec![int(old), int(PURGE_LIMIT)],
        )?;
        for revision in &revisions {
            self.sql.exec("DELETE FROM revisions WHERE seq = ?", vec![int(revision.seq)])?;
        }
        #[derive(Deserialize)]
        struct Tile {
            hash: String,
        }
        self.sql.exec("DELETE FROM claims WHERE at < ?", vec![int(now() - CLAIM_GRACE)])?;
        let tiles = self.rows::<Tile>(
            &format!(
                "SELECT t.hash FROM tiles t WHERE t.pinned = 0 AND NOT {REFERENCED}
                 AND t.hash NOT IN (SELECT j.value FROM claims c, json_each(c.hashes) j)
                 AND (t.at < ? OR (t.state = 1 AND EXISTS (SELECT 1 FROM spans s WHERE s.hash = t.hash)))
                 LIMIT ?"
            ),
            vec![
                int(now() - UPLOAD_GRACE),
                int(PURGE_LIMIT - revisions.len() as i64),
            ],
        )?;
        for tile in &tiles {
            self.sql.exec("DELETE FROM tiles WHERE hash = ?", vec![text(&tile.hash)])?;
            self.sql.exec("DELETE FROM spans WHERE hash = ?", vec![text(&tile.hash)])?;
        }
        let keys: Vec<String> = revisions
            .into_iter()
            .map(|revision| revision.key)
            .chain(tiles.iter().map(|tile| tile_key(&document, &tile.hash)))
            .collect();
        for key in &keys {
            self.sql.exec("INSERT OR IGNORE INTO trash (key) VALUES (?)", vec![text(key)])?;
        }
        #[derive(Deserialize)]
        struct Trash {
            key: String,
        }
        Ok(self
            .rows::<Trash>("SELECT key FROM trash LIMIT ?", vec![int(PURGE_LIMIT)])?
            .into_iter()
            .map(|row| row.key)
            .collect())
    }

    pub(super) async fn purge(&self) -> Result<usize> {
        let keys = self.doomed()?;
        if keys.is_empty() {
            return Ok(0);
        }
        let bucket = self.env.bucket("BLOBS")?;
        let storage = self.state.storage();
        let count = keys.len();
        let deleted = self
            .state
            .block_concurrency_while(async move {
                let deleted = bucket.delete_multiple(keys.clone()).await.is_ok();
                if deleted {
                    let sql = storage.sql();
                    for key in &keys {
                        sql.exec("DELETE FROM trash WHERE key = ?", vec![text(key)])?;
                    }
                }
                Ok(deleted)
            })
            .await?;
        if !deleted {
            worker::console_error!("purge: R2 delete failed, kept in trash");
            return Ok(0);
        }
        Ok(count)
    }

    pub(super) async fn add_revision_checked(
        &self,
        seq: i64,
        key: &str,
        user: &str,
        bytes: i64,
        hashes: &[String],
    ) -> Result<Response> {
        let mut missing = self.missing_tiles(hashes, false).await?;
        if !missing.is_empty() {
            self.sync_direct().await;
            missing = self.missing_tiles(hashes, false).await?;
        }
        if !missing.is_empty() {
            return json(&serde_json::json!({ "reason": "missing tiles", "missing": missing }), 409);
        }
        let added = self.add_revision(seq, key, user, bytes)?;
        if added.status_code() != 200 {
            return Ok(added);
        }
        self.open_spans(seq, hashes)?;
        let usage = self.thin()?;
        let purged = self.purge().await.unwrap_or_else(|error| {
            worker::console_error!("purge failed: {error}");
            0
        });
        json(&serde_json::json!({ "ok": true, "usage": usage, "total": usage.total(), "purged": purged }), 200)
    }

    pub(super) fn usage_json(&self) -> Result<Response> {
        let usage = self.usage()?;
        json(&serde_json::json!({ "usage": usage, "total": usage.total() }), 200)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_first_and_recent() {
        assert_eq!(thin_choice(&[0, 256, 512, 768, 1024]), None);
        assert_eq!(thin_choice(&[0, 256, 512, 768, 1024, 1280]), Some(1));
    }

    #[test]
    fn drops_the_densest_gap() {
        assert_eq!(thin_choice(&[0, 1000, 1100, 1200, 2000, 2256, 2512, 2768, 3024]), Some(2));
    }

    #[test]
    fn allowance_scales() {
        assert_eq!(allowance(0), HISTORY_MIN);
        assert_eq!(allowance(100 << 20), 200 << 20);
        assert_eq!(allowance(10 << 30), HISTORY_MAX);
    }
}
