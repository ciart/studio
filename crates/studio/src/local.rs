use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Write as _};
use std::path::PathBuf;
use std::sync::mpsc::{Sender, channel};
use std::sync::{LazyLock, Mutex};

use anyhow::{Context as _, Result};
use studio_core::{
    document::revision::Revision,
    operation::{OperationKind, decode},
    tile_store::{TileHash, TilePixels},
};

use crate::cloud::{CloudDocument, pack_tile, unpack_tile};

#[derive(Clone)]
pub enum Record {
    Op { seq: u64, participant: u32, data: Vec<u8> },
    Local { data: Vec<u8> },
    Sent { count: u32 },
    Confirm { seq: u64, count: u32 },
    Kept { seq: u64, data: Vec<u8> },
    Persisted { seq: u64 },
}

pub struct Stored {
    pub participant: u32,
    pub revision: Revision,
    pub tiles: HashMap<TileHash, TilePixels>,
    pub records: Vec<Record>,
}

enum Job {
    Append(String, Record),
    Base(String, u32, Box<Revision>, Vec<(TileHash, TilePixels)>, Vec<Record>),
    Tiles(String, Vec<(TileHash, TilePixels)>),
    List(Vec<(String, String)>),
    Sync(Sender<()>),
}

static WRITER: LazyLock<Mutex<Sender<Job>>> = LazyLock::new(|| {
    let (sender, receiver) = channel::<Job>();
    std::thread::Builder::new()
        .name("local-store".into())
        .spawn(move || {
            let mut logs: HashMap<String, BufWriter<File>> = HashMap::new();
            while let Ok(job) = receiver.recv() {
                let mut pending = vec![job];
                while let Ok(next) = receiver.try_recv() {
                    pending.push(next);
                }
                for job in pending {
                    if let Err(error) = run(job, &mut logs) {
                        eprintln!("기기 저장 실패: {error:#}");
                        failed().insert(error.to_string());
                    }
                }
                for log in logs.values_mut() {
                    let _ = log.flush();
                }
            }
        })
        .expect("local-store thread");
    Mutex::new(sender)
});

static FAILED: LazyLock<Mutex<std::collections::HashSet<String>>> = LazyLock::new(Mutex::default);

fn failed() -> std::sync::MutexGuard<'static, std::collections::HashSet<String>> {
    FAILED.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub fn healthy() -> bool {
    failed().is_empty()
}

fn send(job: Job) {
    let _ = WRITER.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).send(job);
}

fn root() -> Option<PathBuf> {
    dirs::data_local_dir().map(|dir| dir.join("Ciart Studio").join("cloud"))
}

fn dir(id: &str) -> Option<PathBuf> {
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        return None;
    }
    root().map(|root| root.join(id))
}

fn hex(hash: &TileHash) -> String {
    hash.0.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn write_record(out: &mut impl std::io::Write, record: &Record) -> std::io::Result<()> {
    let mut body = Vec::new();
    let tag: u8 = match record {
        Record::Op { seq, participant, data } => {
            body.extend(seq.to_le_bytes());
            body.extend(participant.to_le_bytes());
            body.extend(data);
            1
        }
        Record::Local { data } => {
            body.extend(data);
            2
        }
        Record::Sent { count } => {
            body.extend(count.to_le_bytes());
            3
        }
        Record::Confirm { seq, count } => {
            body.extend(seq.to_le_bytes());
            body.extend(count.to_le_bytes());
            4
        }
        Record::Kept { seq, data } => {
            body.extend(seq.to_le_bytes());
            body.extend(data);
            5
        }
        Record::Persisted { seq } => {
            body.extend(seq.to_le_bytes());
            6
        }
    };
    out.write_all(&[tag])?;
    out.write_all(&(body.len() as u32).to_le_bytes())?;
    out.write_all(&body)
}

fn read_records(bytes: &[u8]) -> Vec<Record> {
    let mut records = Vec::new();
    let mut rest = bytes;
    loop {
        let Some((&tag, after)) = rest.split_first() else {
            break;
        };
        let Some(length) = after.get(..4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize) else {
            break;
        };
        let Some(body) = after.get(4..4 + length) else {
            break;
        };
        rest = &after[4 + length..];
        let u64_at = |at: usize| body.get(at..at + 8).map(|b| u64::from_le_bytes(b.try_into().unwrap_or_default()));
        let u32_at = |at: usize| body.get(at..at + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap_or_default()));
        let record = match tag {
            1 => u64_at(0).zip(u32_at(8)).map(|(seq, participant)| Record::Op {
                seq,
                participant,
                data: body[12..].to_vec(),
            }),
            2 => Some(Record::Local { data: body.to_vec() }),
            3 => u32_at(0).map(|count| Record::Sent { count }),
            4 => u64_at(0).zip(u32_at(8)).map(|(seq, count)| Record::Confirm { seq, count }),
            5 => u64_at(0).map(|seq| Record::Kept {
                seq,
                data: body[8..].to_vec(),
            }),
            6 => u64_at(0).map(|seq| Record::Persisted { seq }),
            _ => None,
        };
        let Some(record) = record else {
            break;
        };
        records.push(record);
    }
    records
}

fn record_tiles(records: &[Record]) -> Vec<TileHash> {
    let mut hashes: Vec<TileHash> = records
        .iter()
        .filter_map(|record| match record {
            Record::Op { data, .. } | Record::Local { data } | Record::Kept { data, .. } => decode(data),
            _ => None,
        })
        .flatten()
        .filter_map(|operation| match operation.kind {
            OperationKind::PasteLayer { tiles, .. } => Some(tiles),
            _ => None,
        })
        .flatten()
        .map(|(_, hash)| hash)
        .collect();
    hashes.sort();
    hashes.dedup();
    hashes
}

fn write_tiles(dir: &std::path::Path, tiles: &[(TileHash, TilePixels)]) -> Result<()> {
    let tile_dir = dir.join("tiles");
    fs::create_dir_all(&tile_dir)?;
    for (hash, pixels) in tiles {
        let path = tile_dir.join(hex(hash));
        if !path.exists() {
            let temporary = tile_dir.join(format!("{}.tmp", hex(hash)));
            fs::write(&temporary, pack_tile(pixels))?;
            fs::rename(&temporary, &path)?;
        }
    }
    Ok(())
}

fn run(job: Job, logs: &mut HashMap<String, BufWriter<File>>) -> Result<()> {
    match job {
        Job::Append(id, record) => {
            let log = match logs.entry(id.clone()) {
                std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::hash_map::Entry::Vacant(entry) => {
                    let dir = dir(&id).context("기기 저장 위치 없음")?;
                    if !dir.join("base.json").exists() {
                        return Ok(());
                    }
                    let file = OpenOptions::new().create(true).append(true).open(dir.join("log"))?;
                    entry.insert(BufWriter::new(file))
                }
            };
            write_record(log, &record)?;
        }
        Job::Base(id, participant, revision, tiles, records) => {
            if let Some(mut log) = logs.remove(&id) {
                let _ = log.flush();
            }
            let dir = dir(&id).context("기기 저장 위치 없음")?;
            let tile_dir = dir.join("tiles");
            write_tiles(&dir, &tiles)?;
            let mut log = Vec::new();
            for record in &records {
                write_record(&mut log, record)?;
            }
            let base = serde_json::json!({ "participant": participant, "revision": *revision });
            fs::write(dir.join("log.tmp"), log)?;
            fs::write(dir.join("base.tmp"), serde_json::to_vec(&base)?)?;
            fs::rename(dir.join("log.tmp"), dir.join("log"))?;
            fs::rename(dir.join("base.tmp"), dir.join("base.json"))?;
            let keep: std::collections::HashSet<String> = revision
                .tile_hashes()
                .iter()
                .chain(&record_tiles(&records))
                .map(hex)
                .collect();
            if let Ok(entries) = fs::read_dir(&tile_dir) {
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    if !keep.contains(&name) {
                        let _ = fs::remove_file(entry.path());
                    }
                }
            }
        }
        Job::Tiles(id, tiles) => {
            let dir = dir(&id).context("기기 저장 위치 없음")?;
            if dir.join("base.json").exists() {
                write_tiles(&dir, &tiles)?;
            }
        }
        Job::List(list) => {
            let root = root().context("기기 저장 위치 없음")?;
            fs::create_dir_all(&root)?;
            let value: Vec<_> = list
                .iter()
                .map(|(id, title)| serde_json::json!({ "id": id, "title": title }))
                .collect();
            fs::write(root.join("list.tmp"), serde_json::to_vec(&value)?)?;
            fs::rename(root.join("list.tmp"), root.join("list.json"))?;
        }
        Job::Sync(done) => {
            for log in logs.values_mut() {
                let _ = log.flush();
            }
            let _ = done.send(());
        }
    }
    Ok(())
}

pub fn append(id: &str, record: Record) {
    send(Job::Append(id.to_owned(), record));
}

pub fn save_base(
    id: &str,
    participant: u32,
    revision: Revision,
    tiles: Vec<(TileHash, TilePixels)>,
    records: Vec<Record>,
) {
    send(Job::Base(id.to_owned(), participant, Box::new(revision), tiles, records));
}

pub fn save_tiles(id: &str, tiles: Vec<(TileHash, TilePixels)>) {
    if !tiles.is_empty() {
        send(Job::Tiles(id.to_owned(), tiles));
    }
}

pub fn save_list(list: &[CloudDocument]) {
    send(Job::List(list.iter().map(|document| (document.id.clone(), document.title.clone())).collect()));
}

pub fn sync() {
    let (done, wait) = channel();
    send(Job::Sync(done));
    let _ = wait.recv_timeout(std::time::Duration::from_secs(2));
}

pub fn exists(id: &str) -> bool {
    dir(id).is_some_and(|dir| dir.join("base.json").exists())
}

pub fn load(id: &str) -> Result<Stored> {
    sync();
    let dir = dir(id).context("기기 저장 위치 없음")?;
    let base: serde_json::Value = serde_json::from_slice(&fs::read(dir.join("base.json"))?)?;
    let participant = base["participant"].as_u64().context("participant 없음")? as u32;
    let revision: Revision = serde_json::from_value(base["revision"].clone())?;
    let mut tiles = HashMap::new();
    for hash in revision.tile_hashes() {
        let bytes = fs::read(dir.join("tiles").join(hex(&hash))).with_context(|| format!("타일 {} 없음", hex(&hash)))?;
        tiles.insert(hash, unpack_tile(&bytes).context("타일을 읽지 못함")?);
    }
    let records = fs::read(dir.join("log")).map(|bytes| read_records(&bytes)).unwrap_or_default();
    for hash in record_tiles(&records) {
        if let Some(pixels) = fs::read(dir.join("tiles").join(hex(&hash))).ok().and_then(|bytes| unpack_tile(&bytes)) {
            tiles.insert(hash, pixels);
        }
    }
    Ok(Stored {
        participant,
        revision,
        tiles,
        records,
    })
}

pub fn remove(id: &str) {
    if let Some(dir) = dir(id) {
        sync();
        let _ = fs::remove_dir_all(dir);
    }
}

pub fn list() -> Vec<CloudDocument> {
    let Some(root) = root() else {
        return Vec::new();
    };
    let Ok(bytes) = fs::read(root.join("list.json")) else {
        return Vec::new();
    };
    let Ok(value) = serde_json::from_slice::<Vec<serde_json::Value>>(&bytes) else {
        return Vec::new();
    };
    value
        .iter()
        .filter_map(|entry| {
            let id = entry["id"].as_str()?.to_owned();
            exists(&id).then(|| CloudDocument {
                id,
                title: entry["title"].as_str().unwrap_or_default().to_owned(),
                thumbnail: 0,
                complete: true,
            })
        })
        .collect()
}
