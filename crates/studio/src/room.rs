use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use futures::channel::{mpsc, oneshot};
use futures::{SinkExt as _, StreamExt as _};
use gpui::{App, AppContext as _, AsyncApp, BorrowAppContext as _, Entity, EntityId, Global, WeakEntity};
use studio_core::{
    tile_store::{TileHash, TilePixels},
    document::{Document, Receive, revision::Revision},
    operation::{LiquifyOperation, Operation, OperationKind, Participant, StrokeOperation, decode, encode},
};
use tokio_tungstenite::tungstenite::{self, Message, client::IntoClientRequest as _};

use crate::{
    auth::{self, API, Session, SignedOut},
    cloud::{self, CloudList, StoredOps},
    documents::{DocumentManager, edit_document},
    file::report,
    http::runtime,
    local::{self, Record},
};

const RETRY_SECONDS: [u64; 5] = [1, 2, 5, 10, 30];
const COALESCE: Duration = Duration::from_millis(80);
const IDLE_FLUSH: Duration = Duration::from_secs(4);
const REVISION_RETRY_SECONDS: [u64; 5] = [5, 15, 30, 60, 300];
const THUMBNAIL_INTERVAL: Duration = Duration::from_secs(300);
const SOLO_UPLOAD: Duration = Duration::from_secs(300);
const BATCH_BYTES: usize = 256 * 1024;
const UPLOAD_RETRY_SECONDS: [u64; 4] = [2, 10, 30, 60];

#[derive(Default)]
pub struct Rooms(HashMap<EntityId, Room>);

impl Global for Rooms {}

#[derive(Default)]
pub struct Opening(pub HashSet<String>);

impl Global for Opening {}

pub enum Status {
    Connected,
    Loading,
    Reconnecting,
    Replaced,
    Stopped,
}

pub fn status(document: &Entity<Document>, cx: &App) -> Option<Status> {
    let room = cx.global::<Rooms>().0.get(&document.entity_id())?;
    Some(if room.stopped {
        Status::Stopped
    } else if room.replaced {
        Status::Replaced
    } else if room.out.is_none() {
        Status::Reconnecting
    } else if room.loading {
        Status::Loading
    } else {
        Status::Connected
    })
}

pub fn unsent(document: &Entity<Document>, cx: &App) -> Option<bool> {
    let room = cx.global::<Rooms>().0.get(&document.entity_id())?;
    Some(
        !local::healthy()
            && (!room.sent.is_empty()
                || (!room.kept.is_empty() && !crate::direct::on(cx))
                || !room.buffer.is_empty()
                || document.read(cx).has_pending()),
    )
}

pub fn cloud_id(document: &Entity<Document>, cx: &App) -> Option<String> {
    Some(cx.global::<Rooms>().0.get(&document.entity_id())?.id.clone())
}

pub fn close(document: &Entity<Document>, cx: &mut App) {
    crate::direct::closing(document, cx);
    cx.update_global(|rooms: &mut Rooms, _| {
        if let Some(room) = rooms.0.get_mut(&document.entity_id()) {
            upload_held(room);
        }
        rooms.0.remove(&document.entity_id())
    });
}

pub fn upload_all(cx: &mut App) -> bool {
    cx.update_global(|rooms: &mut Rooms, _| {
        let mut waiting = false;
        for room in rooms.0.values_mut() {
            upload_held(room);
            waiting |= room.out.is_some() && !room.sent.is_empty();
        }
        waiting
    })
}

pub fn disconnect_all(cx: &mut App) {
    cx.update_global(|rooms: &mut Rooms, _| {
        for room in rooms.0.values_mut() {
            room.out = None;
        }
    });
}

pub fn uploading(cx: &App) -> bool {
    cx.global::<Rooms>()
        .0
        .values()
        .any(|room| room.out.is_some() && !room.sent.is_empty())
}

fn closed(entity: &Option<WeakEntity<Document>>, cx: &AsyncApp) -> bool {
    let Some(entity) = entity else {
        return false;
    };
    let key = entity.entity_id();
    entity.upgrade().is_none() || cx.update(|cx| !cx.global::<Rooms>().0.contains_key(&key))
}

fn listed_title(id: &str, document: &mut Document, cx: &App) {
    if let Some(listed) = cx
        .try_global::<CloudList>()
        .and_then(|list| list.0.iter().find(|listed| listed.id == id))
        .filter(|listed| !listed.title.is_empty() && listed.title != document.title())
    {
        document.set_title(listed.title.clone());
    }
}

fn open_documents(id: &str, cx: &App) -> Vec<Entity<Document>> {
    let rooms = &cx.global::<Rooms>().0;
    cx.global::<DocumentManager>()
        .documents()
        .iter()
        .filter(|document| rooms.get(&document.entity_id()).is_some_and(|room| room.id == id))
        .cloned()
        .collect()
}

pub fn rename(id: String, title: String, cx: &mut App) {
    let title = title.trim().to_owned();
    if title.is_empty() {
        return;
    }
    cx.spawn(async move |cx| {
        let result = cloud::rename(cx, &id, &title).await;
        cx.update(|cx| {
            let title = match result {
                Ok(title) => title,
                Err(error) => return report(format!("클라우드 문서 이름을 바꾸지 못함: {error:#}"), cx),
            };
            cx.update_global(|list: &mut CloudList, _| {
                if let Some(listed) = list.0.iter_mut().find(|listed| listed.id == id) {
                    listed.title = title.clone();
                }
            });
            for document in open_documents(&id, cx) {
                document.update(cx, |document, cx| {
                    document.set_title(title.clone());
                    cx.notify();
                });
            }
            crate::file::refresh_cloud(cx);
        });
    })
    .detach();
}

pub fn remove(id: String, title: String, window: &mut gpui::Window, cx: &mut App) {
    let open = !open_documents(&id, cx).is_empty();
    let detail = if open {
        "지우면 되돌릴 수 없습니다. 열려 있는 창은 기기에만 남는 로컬 문서가 되고, 다른 기기에서 열린 창은 연결이 멈춥니다."
    } else {
        "지우면 되돌릴 수 없습니다. 다른 기기에서 열린 창은 연결이 멈춥니다."
    };
    let answer = window.prompt(
        gpui::PromptLevel::Warning,
        &format!("'{title}'을 클라우드에서 지울까요?"),
        Some(detail),
        &["지우기", "취소"],
        cx,
    );
    cx.spawn(async move |cx| {
        if answer.await != Ok(0) {
            return;
        }
        let result = cloud::delete(cx, &id).await;
        cx.update(|cx| {
            if let Err(error) = result {
                return report(format!("클라우드 문서를 지우지 못함: {error:#}"), cx);
            }
            for document in open_documents(&id, cx) {
                close(&document, cx);
                cx.notify(document.entity_id());
            }
            local::remove(&id);
            cx.update_global(|uploads: &mut Uploads, _| uploads.0.retain(|_, job| job.id.as_deref() != Some(id.as_str())));
            forget_upload(&id);
            cx.update_global(|list: &mut CloudList, _| list.0.retain(|listed| listed.id != id));
            crate::file::refresh_cloud(cx);
        });
    })
    .detach();
}

fn opened(id: &str, cx: &mut App) {
    cx.update_global(|opening: &mut Opening, _| opening.0.remove(id));
}

struct Room {
    id: String,
    others: HashSet<u32>,
    due: bool,
    out: Option<mpsc::UnboundedSender<String>>,
    sent: VecDeque<Vec<Operation>>,
    kept: VecDeque<(u64, Vec<Operation>)>,
    buffer: Vec<Operation>,
    buffering: bool,
    last_sent: Instant,
    idle: bool,
    persisted: u64,
    tag: u64,
    seq: u64,
    revision: Option<u64>,
    wanted: bool,
    uploading: bool,
    loading: bool,
    replaced: bool,
    stopped: bool,
    failures: usize,
    thumbnail_at: Option<Instant>,
    snapshot_bytes: u64,
    snapshot: Option<cloud::SnapshotUpload>,
}

enum Ended {
    Closed,
    Dropped,
}

const REPLACED: u16 = 4409;

const DELETED: u16 = 4410;

#[derive(Debug)]
struct Unreadable(String);

impl std::fmt::Display for Unreadable {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Unreadable {}

fn unreadable(message: impl Into<String>) -> anyhow::Error {
    Unreadable(message.into()).into()
}

#[derive(Debug)]
struct Replaced;

impl std::fmt::Display for Replaced {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("같은 기기의 다른 연결이 이 문서를 열어 연결을 끊었습니다")
    }
}

impl std::error::Error for Replaced {}

pub fn init(cx: &mut App) {
    cx.set_global(Rooms::default());
    cx.set_global(Opening::default());
    cx.set_global(Uploads::default());
    cx.on_app_lifecycle(|phase, cx| {
        if phase == gpui::AppLifecyclePhase::Foreground {
            crate::direct::save_all(cx);
        }
        if matches!(phase, gpui::AppLifecyclePhase::Background | gpui::AppLifecyclePhase::Disconnected) {
            local::sync();
            let direct = crate::direct::save_all(cx);
            if upload_all(cx) || direct {
                keep_alive(cx);
            }
        }
    })
    .detach();
}

fn keep_alive(cx: &mut App) {
    #[cfg(target_os = "ios")]
    let task = background::begin();
    cx.spawn(async move |cx| {
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(25) && cx.update(|cx| uploading(cx) || crate::direct::busy(cx)) {
            cx.background_executor().timer(Duration::from_millis(200)).await;
        }
        local::sync();
        #[cfg(target_os = "ios")]
        cx.update(|_| background::end(task));
    })
    .detach();
}

#[cfg(target_os = "ios")]
mod background {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use block2::RcBlock;
    use objc2::MainThreadMarker;
    use objc2_ui_kit::{UIApplication, UIBackgroundTaskIdentifier, UIBackgroundTaskInvalid};

    static CURRENT: AtomicUsize = AtomicUsize::new(0);

    pub fn begin() -> UIBackgroundTaskIdentifier {
        let Some(mtm) = MainThreadMarker::new() else {
            return unsafe { UIBackgroundTaskInvalid };
        };
        let application = UIApplication::sharedApplication(mtm);
        let expire = RcBlock::new(move || {
            if let Some(mtm) = MainThreadMarker::new() {
                let task = CURRENT.swap(0, Ordering::SeqCst);
                if task != 0 {
                    UIApplication::sharedApplication(mtm).endBackgroundTask(task);
                }
            }
        });
        let task = application.beginBackgroundTaskWithExpirationHandler(Some(&expire));
        let previous = CURRENT.swap(task, Ordering::SeqCst);
        if previous != 0 {
            application.endBackgroundTask(previous);
        }
        task
    }

    pub fn end(task: UIBackgroundTaskIdentifier) {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        if CURRENT.compare_exchange(task, 0, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
            UIApplication::sharedApplication(mtm).endBackgroundTask(task);
        }
    }
}

fn actions(ops: &[Operation]) -> usize {
    ops.iter()
        .filter(|op| {
            !matches!(
                op.kind,
                OperationKind::Stroke(StrokeOperation::Samples(_) | StrokeOperation::End | StrokeOperation::Cancel)
                    | OperationKind::Liquify(LiquifyOperation::Samples(_) | LiquifyOperation::End | LiquifyOperation::Cancel)
            )
        })
        .count()
}

fn transmit(room: &mut Room, ops: &[Operation]) {
    let Some(out) = &room.out else {
        return;
    };
    room.tag += 1;
    let message = serde_json::json!({
        "type": "ops",
        "tag": room.tag,
        "actions": actions(ops),
        "data": STANDARD.encode(encode(ops)),
    });
    let _ = out.unbounded_send(message.to_string());
}

fn send_batches(room: &mut Room, ops: Vec<Operation>) {
    let mut batch = Vec::new();
    let mut bytes = 0;
    for operation in ops {
        let size = encode(std::slice::from_ref(&operation)).len();
        if !batch.is_empty() && bytes + size > BATCH_BYTES {
            send_batch(room, std::mem::take(&mut batch));
            bytes = 0;
        }
        bytes += size;
        batch.push(operation);
    }
    if !batch.is_empty() {
        send_batch(room, batch);
    }
}

fn send_batch(room: &mut Room, ops: Vec<Operation>) {
    transmit(room, &ops);
    local::append(&room.id, Record::Sent { count: ops.len() as u32 });
    room.sent.push_back(ops);
}

fn solo(room: &Room) -> bool {
    room.out.is_none() || room.others.is_empty()
}

fn upload_held(room: &mut Room) -> bool {
    room.due = false;
    if room.out.is_none() || room.buffer.is_empty() {
        return false;
    }
    room.buffering = false;
    let ops = std::mem::take(&mut room.buffer);
    send_batches(room, ops);
    room.last_sent = Instant::now();
    if let Some(out) = &room.out {
        let _ = out.unbounded_send(r#"{"type":"flush"}"#.to_owned());
    }
    true
}

fn schedule_upload(key: EntityId, cx: &mut App) {
    cx.spawn(async move |cx| {
        cx.background_executor().timer(SOLO_UPLOAD).await;
        cx.update(|cx| {
            cx.update_global(|rooms: &mut Rooms, _| {
                if let Some(room) = rooms.0.get_mut(&key)
                    && room.due
                {
                    upload_held(room);
                }
            })
        });
    })
    .detach();
}

fn samples(ops: &[Operation]) -> bool {
    ops.iter().all(|op| {
        matches!(
            op.kind,
            OperationKind::Stroke(StrokeOperation::Samples(_)) | OperationKind::Liquify(LiquifyOperation::Samples(_))
        )
    })
}

fn drain(room: &mut Room) -> bool {
    room.buffering = false;
    if room.buffer.is_empty() {
        return false;
    }
    let ops = std::mem::take(&mut room.buffer);
    send_batches(room, ops);
    room.last_sent = Instant::now();
    !std::mem::replace(&mut room.idle, true)
}

pub fn forward(document: &Entity<Document>, ops: Vec<Operation>, cx: &mut App) {
    let key = document.entity_id();
    let coalesce = samples(&ops);
    let mut schedule = false;
    let Some((wait, idle)) = cx.update_global(|rooms: &mut Rooms, _| {
        let room = rooms.0.get_mut(&key)?;
        local::append(&room.id, Record::Local { data: encode(&ops) });
        room.buffer.extend(ops);
        if solo(room) {
            schedule = !std::mem::replace(&mut room.due, true);
            return Some((false, false));
        }
        if coalesce {
            let wait = !std::mem::replace(&mut room.buffering, true);
            return Some((wait, false));
        }
        Some((false, drain(room)))
    }) else {
        return;
    };
    if schedule {
        schedule_upload(key, cx);
    }
    if wait {
        cx.spawn(async move |cx| {
            cx.background_executor().timer(COALESCE).await;
            let idle = cx.update(|cx| {
                cx.update_global(|rooms: &mut Rooms, _| {
                    rooms.0.get_mut(&key).is_some_and(|room| room.buffering && drain(room))
                })
            });
            if idle {
                cx.update(|cx| watch_idle(key, cx));
            }
        })
        .detach();
    }
    if idle {
        watch_idle(key, cx);
    }
}

fn watch_idle(key: EntityId, cx: &mut App) {
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(Duration::from_secs(1)).await;
            let done = cx.update(|cx| {
                cx.update_global(|rooms: &mut Rooms, _| {
                    let Some(room) = rooms.0.get_mut(&key) else {
                        return true;
                    };
                    if room.buffering || room.last_sent.elapsed() < IDLE_FLUSH {
                        return false;
                    }
                    room.idle = false;
                    if let Some(out) = &room.out {
                        let _ = out.unbounded_send(r#"{"type":"flush"}"#.to_owned());
                    }
                    true
                })
            });
            if done {
                return;
            }
        }
    })
    .detach();
}

pub fn open(id: String, cx: &mut App) {
    let open = cx
        .global::<Rooms>()
        .0
        .iter()
        .find(|(_, room)| room.id == id)
        .map(|(entity, _)| *entity);
    if let Some(entity) = open {
        let document = cx
            .global::<DocumentManager>()
            .documents()
            .iter()
            .find(|document| document.entity_id() == entity)
            .cloned();
        if let Some(document) = document {
            cx.update_global(|manager: &mut DocumentManager, _| manager.set_active(&document));
            let resume = cx.update_global(|rooms: &mut Rooms, _| {
                let room = rooms.0.get_mut(&entity)?;
                if !room.replaced && !room.stopped {
                    return None;
                }
                room.replaced = false;
                room.stopped = false;
                Some(())
            });
            if resume.is_some() && cx.update_global(|opening: &mut Opening, _| opening.0.insert(id.clone())) {
                let weak = document.downgrade();
                cx.spawn(async move |cx| {
                    let result = run(id.clone(), Some(weak), cx).await;
                    cx.update(|cx| {
                        opened(&id, cx);
                        if let Err(error) = result {
                            report(format!("클라우드 문서 연결 실패: {error:#}"), cx);
                        }
                    });
                })
                .detach();
            }
            return;
        }
    }
    if !cx.update_global(|opening: &mut Opening, _| opening.0.insert(id.clone())) {
        return;
    }
    cx.spawn(async move |cx| {
        let mut entity = None;
        if local::exists(&id) {
            let loading = id.clone();
            match cx.background_spawn(async move { restore(&loading) }).await {
                Ok(restored) => entity = Some(cx.update(|cx| install_restored(id.clone(), restored, cx))),
                Err(error) => eprintln!("기기에 저장된 문서를 열지 못함: {error:#}"),
            }
        }
        let result = run(id.clone(), entity, cx).await;
        cx.update(|cx| {
            opened(&id, cx);
            if let Err(error) = result {
                report(format!("클라우드 문서 연결 실패: {error:#}"), cx);
            }
        });
    })
    .detach();
}

struct Restored {
    document: Document,
    participant: u32,
    seq: u64,
    revision: u64,
    persisted: u64,
    kept: VecDeque<(u64, Vec<Operation>)>,
    sent: VecDeque<Vec<Operation>>,
    buffer: Vec<Operation>,
}

fn restore(id: &str) -> Result<Restored> {
    let stored = local::load(id)?;
    let me = Participant(stored.participant);
    let mut document =
        Document::from_revision(&stored.revision, &stored.tiles, me).context("기기 저장본을 열지 못함")?;
    document.enter_room(me);
    let decoded = |data: &[u8]| decode(data).context("기기 저장본의 변경을 읽지 못함");
    let mut seq = stored.revision.seq;
    let mut persisted = 0;
    let mut unconfirmed: VecDeque<Operation> = VecDeque::new();
    let mut sizes: VecDeque<usize> = VecDeque::new();
    let mut kept: VecDeque<(u64, Vec<Operation>)> = VecDeque::new();
    for record in stored.records {
        match record {
            Record::Op { seq: at, data, .. } => {
                for operation in decoded(&data)? {
                    document.receive(operation, false, at);
                }
                seq = seq.max(at);
            }
            Record::Local { data } => {
                for operation in decoded(&data)? {
                    document.resubmit(operation.clone());
                    unconfirmed.push_back(operation);
                }
            }
            Record::Sent { count } => sizes.push_back(count as usize),
            Record::Confirm { seq: at, count } => {
                let count = count as usize;
                if count > unconfirmed.len() {
                    bail!("기기 저장본의 확인 기록이 맞지 않음");
                }
                let ops: Vec<Operation> = unconfirmed.drain(..count).collect();
                for operation in &ops {
                    if document.receive(operation.clone(), true, at) == Receive::Mismatch {
                        bail!("기기 저장본의 변경 순서가 맞지 않음");
                    }
                }
                sizes.pop_front();
                kept.push_back((at, ops));
                seq = seq.max(at);
            }
            Record::Kept { seq: at, data } => kept.push_back((at, decoded(&data)?)),
            Record::Persisted { seq: at } => {
                persisted = persisted.max(at);
                kept.retain(|(kept, _)| *kept > persisted);
            }
        }
    }
    document.take_outbox();
    document.take_events();
    let mut sent = VecDeque::new();
    for size in sizes {
        if size > unconfirmed.len() {
            break;
        }
        sent.push_back(unconfirmed.drain(..size).collect());
    }
    Ok(Restored {
        document,
        participant: stored.participant,
        seq,
        revision: stored.revision.seq,
        persisted,
        kept,
        sent,
        buffer: unconfirmed.into_iter().collect(),
    })
}

fn install_restored(id: String, mut restored: Restored, cx: &mut App) -> WeakEntity<Document> {
    let _ = restored.participant;
    listed_title(&id, &mut restored.document, cx);
    let room = Room {
        id,
        others: HashSet::new(),
        due: false,
        out: None,
        sent: restored.sent,
        kept: restored.kept,
        buffer: restored.buffer,
        buffering: false,
        last_sent: Instant::now(),
        idle: false,
        persisted: restored.persisted,
        tag: 0,
        seq: restored.seq,
        revision: Some(restored.revision),
        wanted: false,
        uploading: false,
        loading: false,
        replaced: false,
        stopped: false,
        failures: 0,
        thumbnail_at: None,
        snapshot_bytes: 0,
        snapshot: None,
    };
    opened(&room.id, cx);
    let handle = cx.update_global(|manager: &mut DocumentManager, cx| manager.open(restored.document, cx));
    cx.update_global(|rooms: &mut Rooms, _| rooms.0.insert(handle.entity_id(), room));
    handle.downgrade()
}

async fn run(id: String, mut entity: Option<WeakEntity<Document>>, cx: &mut AsyncApp) -> Result<()> {
    let mut attempt = 0;
    loop {
        while cx.update(|cx| crate::direct::on(cx)) {
            if entity.is_none() {
                entity = Some(crate::direct::open_fresh(&id, cx).await?);
            }
            if let Some(document) = entity.as_ref().and_then(WeakEntity::upgrade) {
                cx.update(|cx| crate::direct::start(&document, cx));
            }
            cx.background_executor().timer(Duration::from_secs(2)).await;
            if closed(&entity, cx) {
                return Ok(());
            }
        }
        let result = connect_once(&id, &mut entity, cx).await;
        let Some(document) = entity.as_ref().and_then(WeakEntity::upgrade) else {
            return result.map(|_| ());
        };
        let open = cx.update(|cx| cx.global::<DocumentManager>().documents().contains(&document));
        if !open || matches!(result, Ok(Ended::Closed)) {
            cx.update(|cx| {
                cx.update_global(|rooms: &mut Rooms, _| rooms.0.remove(&document.entity_id()));
            });
            return Ok(());
        }
        match result {
            Err(error) if error.is::<SignedOut>() => {
                cx.update(|cx| {
                    cx.update_global(|rooms: &mut Rooms, _| {
                        if let Some(room) = rooms.0.get_mut(&document.entity_id()) {
                            room.out = None;
                        }
                    });
                    report("로그인이 만료되었습니다. 다시 로그인하면 안 보낸 변경을 이어서 보냅니다.".into(), cx);
                });
                while !cx.update(|cx| cx.has_global::<Session>()) {
                    cx.background_executor().timer(Duration::from_secs(2)).await;
                    if closed(&entity, cx) {
                        return Ok(());
                    }
                }
                attempt = 0;
                continue;
            }
            Err(error) if error.is::<Unreadable>() => {
                if error.to_string().starts_with("클라우드 문서가 지워졌") {
                    local::remove(&id);
                }
                cx.update(|cx| {
                    cx.update_global(|rooms: &mut Rooms, _| {
                        if let Some(room) = rooms.0.get_mut(&document.entity_id()) {
                            room.out = None;
                            room.stopped = true;
                        }
                    });
                    report(format!("{error}"), cx);
                });
                return Ok(());
            }
            Err(error) if error.is::<Replaced>() => {
                cx.update(|cx| {
                    cx.update_global(|rooms: &mut Rooms, _| {
                        if let Some(room) = rooms.0.get_mut(&document.entity_id()) {
                            room.out = None;
                            room.replaced = true;
                        }
                    });
                    report(format!("{error}"), cx);
                });
                return Ok(());
            }
            Err(error) => eprintln!("클라우드 연결 끊김: {error:#}"),
            Ok(_) => attempt = 0,
        }
        cx.update(|cx| {
            cx.update_global(|rooms: &mut Rooms, _| {
                if let Some(room) = rooms.0.get_mut(&document.entity_id()) {
                    room.out = None;
                }
            })
        });
        let wait = RETRY_SECONDS[attempt.min(RETRY_SECONDS.len() - 1)];
        attempt += 1;
        cx.background_executor().timer(Duration::from_secs(wait)).await;
        if closed(&entity, cx) {
            return Ok(());
        }
    }
}

async fn socket(
    id: &str,
    cx: &AsyncApp,
) -> Result<(mpsc::UnboundedSender<String>, mpsc::UnboundedReceiver<String>)> {
    let session = cx
        .update(|cx| cx.try_global::<Session>().cloned())
        .ok_or(SignedOut)?;
    let device = auth::device(cx).await?;
    let base = API.replacen("http", "ws", 1);
    let mut request = format!("{base}/documents/{id}/room?device={device}").into_client_request()?;
    request
        .headers_mut()
        .insert("Authorization", format!("Bearer {}", session.token()).parse()?);
    let (out, mut outgoing) = mpsc::unbounded::<String>();
    let (mut incoming, inbox) = mpsc::unbounded::<String>();
    let (ready, connected) = oneshot::channel::<Result<(), tungstenite::Error>>();
    runtime().spawn(async move {
        let connector = crate::http::tls(&[]).map(tokio_tungstenite::Connector::Rustls);
        let connected = match connector {
            Ok(connector) => {
                tokio_tungstenite::connect_async_tls_with_config(request, None, false, Some(connector)).await
            }
            Err(error) => Err(tungstenite::Error::Io(std::io::Error::other(error.to_string()))),
        };
        let stream = match connected {
            Ok((stream, _)) => {
                let _ = ready.send(Ok(()));
                stream
            }
            Err(error) => {
                let _ = ready.send(Err(error));
                return;
            }
        };
        let (mut write, mut read) = stream.split();
        let writer = runtime().spawn(async move {
            while let Some(text) = outgoing.next().await {
                if write.send(Message::text(text)).await.is_err() {
                    return;
                }
            }
            let _ = write.send(Message::Close(None)).await;
        });
        while let Some(Ok(message)) = read.next().await {
            match message {
                Message::Text(text) => {
                    if incoming.send(text.to_string()).await.is_err() {
                        break;
                    }
                }
                Message::Close(frame) => {
                    match frame.map(|frame| u16::from(frame.code)) {
                        Some(REPLACED) => {
                            let _ = incoming.send(r#"{"type":"replaced"}"#.to_owned()).await;
                        }
                        Some(DELETED) => {
                            let _ = incoming.send(r#"{"type":"deleted"}"#.to_owned()).await;
                        }
                        _ => {}
                    }
                    break;
                }
                _ => {}
            }
        }
        writer.abort();
    });
    match connected.await? {
        Ok(()) => Ok((out, inbox)),
        Err(tungstenite::Error::Http(response)) if response.status().as_u16() == 401 => {
            cx.update(auth::forget);
            Err(SignedOut.into())
        }
        Err(tungstenite::Error::Http(response)) if response.status().as_u16() == 404 => {
            Err(unreadable("클라우드 문서가 지워졌거나 열 권한이 없습니다."))
        }
        Err(error) => Err(error.into()),
    }
}

async fn next(inbox: &mut mpsc::UnboundedReceiver<String>) -> Result<serde_json::Value> {
    let text = inbox.next().await.context("연결이 닫힘")?;
    let message: serde_json::Value = serde_json::from_str(&text)?;
    if message["type"] == "replaced" {
        return Err(Replaced.into());
    }
    if message["type"] == "deleted" {
        return Err(unreadable("클라우드 문서가 지워졌습니다."));
    }
    Ok(message)
}

fn own_operations(entity: &Option<WeakEntity<Document>>, cx: &AsyncApp) -> Vec<Operation> {
    let Some(existing) = entity.as_ref().and_then(WeakEntity::upgrade) else {
        return Vec::new();
    };
    cx.update(|cx| {
        let Some(room) = cx.global::<Rooms>().0.get(&existing.entity_id()) else {
            return Vec::new();
        };
        room.kept
            .iter()
            .flat_map(|(_, ops)| ops)
            .chain(room.sent.iter().flatten())
            .chain(&room.buffer)
            .cloned()
            .collect()
    })
}

fn unpack(stored: &[StoredOps]) -> Result<Vec<(u64, u32, Operation)>> {
    let mut result = Vec::new();
    for op in stored {
        let ops = decode(&op.data).ok_or_else(|| {
            unreadable(format!("이 문서에 지금 앱이 읽지 못하는 변경({})이 있습니다. 앱을 업데이트해 주세요.", op.seq))
        })?;
        result.extend(ops.into_iter().map(|operation| (op.seq, op.participant, operation)));
    }
    Ok(result)
}

async fn apply_all(
    id: &str,
    mut document: Document,
    stored: Vec<StoredOps>,
    saved: &mut Vec<(TileHash, TilePixels)>,
    cx: &AsyncApp,
) -> Result<Document> {
    let operations = unpack(&stored)?;
    for (hash, pixels) in cloud::pasted_tiles(cx, id, operations.iter().map(|(_, _, operation)| operation)).await {
        saved.push((hash, pixels.clone()));
        document.put_tile(pixels);
    }
    let document = cx
        .background_spawn(async move {
            let mut document = document;
            for (seq, _, operation) in operations {
                document.receive(operation, false, seq);
            }
            document
        })
        .await;
    Ok(document)
}

async fn connect_once(
    id: &str,
    entity: &mut Option<WeakEntity<Document>>,
    cx: &mut AsyncApp,
) -> Result<Ended> {
    let (out, mut inbox) = socket(id, cx).await?;
    let welcome = next(&mut inbox).await?;
    if welcome["type"] != "welcome" {
        bail!("welcome 대신 {}", welcome["type"]);
    }
    let me = welcome["participant"].as_u64().context("participant 없음")? as u32;
    let earlier = entity
        .as_ref()
        .and_then(WeakEntity::upgrade)
        .map(|existing| cx.update(|cx| existing.read(cx).participant().0));
    if let Some(existing) = entity.as_ref().and_then(WeakEntity::upgrade) {
        let moves: Vec<(u64, u64, i64)> = welcome["imported"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|range| Some((range["first"].as_u64()?, range["last"].as_u64()?, range["offset"].as_i64()?)))
            .collect();
        if !moves.is_empty() {
            cx.update(|cx| {
                cx.update_global(|rooms: &mut Rooms, _| {
                    if let Some(room) = rooms.0.get_mut(&existing.entity_id()) {
                        for (seq, _) in room.kept.iter_mut() {
                            if let Some((_, _, offset)) =
                                moves.iter().find(|(first, last, _)| (*first..=*last).contains(seq))
                            {
                                *seq = seq.saturating_add_signed(*offset);
                            }
                        }
                    }
                })
            });
        }
    }
    let others: HashSet<u32> = welcome["participants"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|participant| participant.as_u64().map(|participant| participant as u32))
        .filter(|participant| *participant != me)
        .collect();
    let latest = match welcome["revision"]["seq"].as_u64() {
        Some(latest) => latest,
        None => *cloud::revisions(cx, id).await?.last().context("리비전 없음")?,
    };
    let (mut revision, mut tiles) = cloud::stored_revision(cx, id, &format!("documents/{id}/revisions/{latest}")).await?;
    if revision.seq != latest {
        let first = cloud::revisions(cx, id).await?[0];
        (revision, tiles) = cloud::stored_revision(cx, id, &format!("documents/{id}/revisions/{first}")).await?;
    }
    let base = revision.seq;
    let mut document = Document::from_revision(&revision, &tiles, Participant(me))
        .ok_or_else(|| unreadable("클라우드 문서의 저장본을 열지 못했습니다. 앱을 업데이트해 주세요."))?;
    document.enter_room(Participant(me));
    let ours = own_operations(entity, cx);
    let mut saved: Vec<(TileHash, TilePixels)> = tiles.iter().map(|(hash, pixels)| (*hash, pixels.clone())).collect();
    for (hash, pixels) in cloud::pasted_tiles(cx, id, &ours).await {
        saved.push((hash, pixels.clone()));
        document.put_tile(pixels);
    }
    let prior = if base < latest { cloud::ops(cx, id, base + 1, latest).await? } else { Vec::new() };
    let after = match entity.as_ref().and_then(WeakEntity::upgrade) {
        Some(existing) => cx.update(|cx| {
            cx.global::<Rooms>()
                .0
                .get(&existing.entity_id())
                .map_or(0, |room| room.persisted)
        }),
        None => 0,
    };
    let persisted = welcome["persisted"].as_u64().unwrap_or(0).max(after);
    let mut backlog = Vec::new();
    loop {
        let message = next(&mut inbox).await?;
        if message["type"] != "backlog" {
            continue;
        }
        backlog.extend(
            message["ops"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(cloud::decode_stored),
        );
        if message["done"].as_bool() == Some(true) {
            break;
        }
    }
    let seq = backlog.last().map_or(latest, |op| op.seq);
    let mine: Vec<u64> = prior
        .iter()
        .chain(backlog.iter())
        .filter(|op| (op.participant == me || Some(op.participant) == earlier) && op.seq > persisted)
        .map(|op| op.seq)
        .collect();
    let records: Vec<Record> = prior
        .iter()
        .chain(backlog.iter())
        .map(|op| Record::Op {
            seq: op.seq,
            participant: op.participant,
            data: op.data.clone(),
        })
        .collect();
    let document = apply_all(id, document, prior.into_iter().chain(backlog).collect(), &mut saved, cx).await?;
    if closed(entity, cx) {
        return Ok(Ended::Closed);
    }
    let latest = Some(latest);
    let owned = id.to_owned();
    let handle = cx.update(|cx| install(owned, document, seq, latest, persisted, mine, out, others, entity, cx));
    *entity = Some(handle.downgrade());
    cx.update(|cx| save_base(id, me, revision, saved, records, &handle, cx));
    let thumbnail = cx.update(|cx| {
        let missing = cx
            .global::<cloud::CloudList>()
            .0
            .iter()
            .any(|document| document.id == id && document.thumbnail == 0);
        missing.then(|| crate::export::thumbnail_png(handle.read(cx)))
    });
    if let Some(thumbnail) = thumbnail {
        send_thumbnail(id, thumbnail, cx).await;
        cx.update(crate::file::refresh_cloud);
    }
    while let Some(text) = inbox.next().await {
        let Ok(message) = serde_json::from_str::<serde_json::Value>(&text) else {
            continue;
        };
        if !cx.update(|cx| cx.global::<DocumentManager>().documents().contains(&handle)) {
            return Ok(Ended::Closed);
        }
        if message["type"] == "op" {
            let operations = message["data"]
                .as_str()
                .and_then(|data| STANDARD.decode(data).ok())
                .and_then(|data| decode(&data))
                .unwrap_or_default();
            let pasted = cloud::pasted_tiles(cx, id, &operations).await;
            local::save_tiles(id, pasted.clone());
            cx.update(|cx| {
                if !pasted.is_empty() {
                    handle.update(cx, |document, _| {
                        for (_, pixels) in pasted {
                            document.put_tile(pixels);
                        }
                    });
                }
                receive_ops(&handle, message, cx)
            })?;
            continue;
        }
        if message["type"] == "replaced" {
            return Err(Replaced.into());
        }
        if message["type"] == "deleted" {
            return Err(unreadable("클라우드 문서가 지워졌습니다."));
        }
        cx.update(|cx| handle_message(&handle, message, cx))?;
    }
    Ok(Ended::Dropped)
}

#[allow(clippy::too_many_arguments)]
fn install(
    id: String,
    mut document: Document,
    seq: u64,
    latest: Option<u64>,
    persisted: u64,
    mine: Vec<u64>,
    out: mpsc::UnboundedSender<String>,
    others: HashSet<u32>,
    entity: &Option<WeakEntity<Document>>,
    cx: &mut App,
) -> Entity<Document> {
    let existing = entity.as_ref().and_then(WeakEntity::upgrade);
    listed_title(&id, &mut document, cx);
    let mut room = Room {
        id,
        others,
        due: false,
        out: Some(out),
        sent: VecDeque::new(),
        kept: VecDeque::new(),
        buffer: Vec::new(),
        buffering: false,
        last_sent: Instant::now(),
        idle: false,
        persisted,
        tag: 0,
        seq,
        revision: latest,
        wanted: false,
        uploading: false,
        loading: false,
        replaced: false,
        stopped: false,
        failures: 0,
        thumbnail_at: None,
        snapshot_bytes: 0,
        snapshot: None,
    };
    opened(&room.id, cx);
    let Some(existing) = existing else {
        let handle = cx.update_global(|manager: &mut DocumentManager, cx| manager.open(document, cx));
        cx.update_global(|rooms: &mut Rooms, _| rooms.0.insert(handle.entity_id(), room));
        return handle;
    };
    let (kept, unsent): (Vec<(u64, Vec<Operation>)>, Vec<Vec<Operation>>) =
        cx.update_global(|rooms: &mut Rooms, _| {
            let Some(old) = rooms.0.remove(&existing.entity_id()) else {
                return Default::default();
            };
            room.tag = old.tag;
            room.thumbnail_at = old.thumbnail_at;
            let mut kept = Vec::new();
            let mut lost = Vec::new();
            for (seq, ops) in old.kept {
                if seq <= persisted {
                    continue;
                }
                if mine.contains(&seq) {
                    kept.push((seq, ops));
                } else {
                    lost.push(ops);
                }
            }
            let newest = kept.last().map_or(0, |(seq, _)| *seq);
            let mut ours = old.sent.into_iter().chain((!old.buffer.is_empty()).then_some(old.buffer));
            kept.extend(
                mine.iter()
                    .filter(|seq| **seq > newest)
                    .map_while(|seq| ours.next().map(|ops| (*seq, ops))),
            );
            (kept, lost.into_iter().chain(ours).collect())
        });
    room.kept.extend(kept);
    let resent = !unsent.is_empty();
    let previous = existing.read(cx);
    let active = previous.active_layer();
    let frame = previous.current_frame();
    for batch in unsent {
        for operation in batch {
            document.resubmit(operation);
        }
        let ops = document.take_outbox();
        if !ops.is_empty() {
            send_batches(&mut room, ops);
        }
    }
    if let Some(active) = active {
        document.set_active_layer(active);
    }
    document.set_current_frame(frame.min(document.frame_count().saturating_sub(1)));
    room.idle = resent;
    cx.update_global(|rooms: &mut Rooms, _| rooms.0.insert(existing.entity_id(), room));
    if resent {
        watch_idle(existing.entity_id(), cx);
    }
    edit_document(&existing, cx, |current| *current = document);
    existing
}

fn save_base(
    id: &str,
    me: u32,
    revision: Revision,
    tiles: Vec<(TileHash, TilePixels)>,
    mut records: Vec<Record>,
    document: &Entity<Document>,
    cx: &mut App,
) {
    let Some(room) = cx.global::<Rooms>().0.get(&document.entity_id()) else {
        return;
    };
    records.extend(room.kept.iter().map(|(seq, ops)| Record::Kept {
        seq: *seq,
        data: encode(ops),
    }));
    for batch in &room.sent {
        records.push(Record::Local { data: encode(batch) });
        records.push(Record::Sent { count: batch.len() as u32 });
    }
    if !room.buffer.is_empty() {
        records.push(Record::Local { data: encode(&room.buffer) });
    }
    records.push(Record::Persisted { seq: room.persisted });
    local::save_base(id, me, revision, tiles, records);
}

pub(crate) fn receive_ops(document: &Entity<Document>, message: serde_json::Value, cx: &mut App) -> Result<()> {
    let key = document.entity_id();
    let seq = message["seq"].as_u64().context("seq 없음")?;
    let mine = message.get("tag").is_some_and(|tag| !tag.is_null());
    let data = STANDARD.decode(message["data"].as_str().context("data 없음")?)?;
    let ops = decode(&data).ok_or_else(|| {
        unreadable(format!("이 문서에 지금 앱이 읽지 못하는 변경({seq})이 있습니다. 앱을 업데이트해 주세요."))
    })?;
    let participant = message["participant"].as_u64().unwrap_or(0) as u32;
    if let Some(room) = cx.global::<Rooms>().0.get(&key) {
        match room.sent.front() {
            Some(ops) if mine => local::append(&room.id, Record::Confirm { seq, count: ops.len() as u32 }),
            _ => local::append(&room.id, Record::Op { seq, participant, data }),
        }
    }
    let mismatch = edit_document(document, cx, |document| {
        ops.into_iter()
            .any(|operation| document.receive(operation, mine, seq) == Receive::Mismatch)
    });
    if mismatch {
        bail!("서버 순서와 미확정 연산이 맞지 않음");
    }
    cx.update_global(|rooms: &mut Rooms, _| {
        if let Some(room) = rooms.0.get_mut(&key) {
            room.seq = seq;
            if mine && let Some(ops) = room.sent.pop_front() {
                room.kept.push_back((seq, ops));
            }
        }
    });
    upload_revision(document, cx);
    Ok(())
}

fn handle_message(document: &Entity<Document>, message: serde_json::Value, cx: &mut App) -> Result<()> {
    let key = document.entity_id();
    match message["type"].as_str() {
        Some("revision-request") => {
            cx.update_global(|rooms: &mut Rooms, _| {
                if let Some(room) = rooms.0.get_mut(&key) {
                    room.wanted = true;
                }
            });
            upload_revision(document, cx);
        }
        Some("joined") => {
            let participant = message["participant"].as_u64().map(|participant| participant as u32);
            cx.update_global(|rooms: &mut Rooms, _| {
                if let Some(room) = rooms.0.get_mut(&key)
                    && let Some(participant) = participant
                {
                    room.others.insert(participant);
                    upload_held(room);
                }
            });
        }
        Some("left") => {
            let participant = message["participant"].as_u64().map(|participant| participant as u32);
            cx.update_global(|rooms: &mut Rooms, _| {
                if let Some(room) = rooms.0.get_mut(&key)
                    && let Some(participant) = participant
                {
                    room.others.remove(&participant);
                }
            });
        }
        Some("persisted") => {
            let seq = message["seq"].as_u64().unwrap_or(0);
            cx.update_global(|rooms: &mut Rooms, _| {
                if let Some(room) = rooms.0.get_mut(&key) {
                    local::append(&room.id, Record::Persisted { seq });
                    room.persisted = room.persisted.max(seq);
                    room.kept.retain(|(kept, _)| *kept > seq);
                }
            });
        }
        Some("revision") => {
            let seq = message["seq"].as_u64();
            cx.update_global(|rooms: &mut Rooms, _| {
                if let Some(room) = rooms.0.get_mut(&key) {
                    room.revision = room.revision.max(seq);
                }
            });
        }
        Some("error") => {
            if message.get("tag").is_some_and(|tag| !tag.is_null()) {
                cx.update_global(|rooms: &mut Rooms, _| {
                    if let Some(room) = rooms.0.get_mut(&key) {
                        room.sent.pop_front();
                    }
                });
                report(format!("서버가 변경 하나를 받지 않아 되돌립니다: {}", message["reason"]), cx);
                bail!("서버가 연산을 거절함: {}", message["reason"]);
            }
            eprintln!("방 오류: {}", message["reason"]);
        }
        _ => {}
    }
    Ok(())
}

fn upload_revision(document: &Entity<Document>, cx: &mut App) {
    let key = document.entity_id();
    let publishable = document.read(cx).can_publish();
    let Some((id, seq, fresh)) = cx.update_global(|rooms: &mut Rooms, _| {
        let room = rooms.0.get_mut(&key)?;
        let due = room.wanted && !room.uploading && room.revision.is_none_or(|latest| room.seq > latest);
        if !due || !publishable {
            return None;
        }
        room.wanted = false;
        room.uploading = true;
        let fresh = room.thumbnail_at.is_none_or(|at| at.elapsed() >= THUMBNAIL_INTERVAL);
        Some((room.id.clone(), room.seq, fresh))
    }) else {
        return;
    };
    let (revision, tiles) = document.read(cx).revision();
    let me = document.read(cx).participant().0;
    save_base(&id, me, revision.clone(), tiles.clone(), Vec::new(), document, cx);
    let thumbnail = fresh.then(|| crate::export::thumbnail_png(document.read(cx)));
    let resume = std::cell::RefCell::new(cx.update_global(|rooms: &mut Rooms, _| {
        rooms.0.get_mut(&key).and_then(|room| room.snapshot.take())
    }));
    let weak = document.downgrade();
    cx.spawn(async move |cx| {
        let result = cloud::put_snapshot(cx, &id, &revision, tiles, false, &|_, _| {}, &resume).await;
        if result.is_ok()
            && let Some(thumbnail) = thumbnail
        {
            send_thumbnail(&id, thumbnail, cx).await;
        }
        let retry = cx.update(|cx| {
            cx.update_global(|rooms: &mut Rooms, _| {
                let room = rooms.0.get_mut(&key)?;
                room.uploading = false;
                room.snapshot = resume.take();
                if let Ok(bytes) = &result {
                    room.snapshot_bytes = *bytes;
                    room.revision = room.revision.max(Some(seq));
                    room.failures = 0;
                    if fresh {
                        room.thumbnail_at = Some(Instant::now());
                    }
                    return None;
                }
                room.wanted = true;
                let wait = REVISION_RETRY_SECONDS[room.failures.min(REVISION_RETRY_SECONDS.len() - 1)];
                room.failures += 1;
                Some(wait)
            })
        });
        if let Err(error) = result {
            eprintln!("리비전 올리기 실패: {error:#}");
        }
        if let Some(wait) = retry {
            cx.background_executor().timer(Duration::from_secs(wait)).await;
            if let Some(document) = weak.upgrade() {
                cx.update(|cx| upload_revision(&document, cx));
            }
        }
    })
    .detach();
}

async fn send_thumbnail(id: &str, thumbnail: Result<Vec<u8>>, cx: &AsyncApp) {
    let result = match thumbnail {
        Ok(png) => cloud::put_thumbnail(cx, id, png).await,
        Err(error) => Err(error),
    };
    if let Err(error) = result {
        eprintln!("썸네일을 올리지 못함: {error:#}");
    }
}

#[derive(Clone, Default)]
pub struct UploadJob {
    pub id: Option<String>,
    pub done: usize,
    pub total: usize,
    pub snapshot: Option<cloud::SnapshotUpload>,
    pub running: bool,
    pub error: Option<String>,
}

#[derive(Default)]
pub struct Uploads(pub HashMap<EntityId, UploadJob>);

impl Global for Uploads {}

pub fn upload_job(document: &Entity<Document>, cx: &App) -> Option<UploadJob> {
    cx.try_global::<Uploads>()?.0.get(&document.entity_id()).cloned()
}

pub fn resumable(id: &str, cx: &App) -> Option<Entity<Document>> {
    let uploads = cx.try_global::<Uploads>()?;
    cx.global::<DocumentManager>()
        .documents()
        .iter()
        .find(|document| {
            uploads
                .0
                .get(&document.entity_id())
                .is_some_and(|job| job.id.as_deref() == Some(id))
        })
        .cloned()
}

fn uploads_file() -> Option<std::path::PathBuf> {
    dirs::data_local_dir().map(|dir| dir.join("Ciart Studio").join("uploads.json"))
}

fn saved_uploads() -> HashMap<String, String> {
    uploads_file()
        .and_then(|path| std::fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn save_upload(path: Option<&std::path::Path>, id: Option<&str>) {
    let (Some(path), Some(file)) = (path, uploads_file()) else {
        return;
    };
    let mut saved = saved_uploads();
    let key = path.to_string_lossy().into_owned();
    match id {
        Some(id) => saved.insert(key, id.to_owned()),
        None => saved.remove(&key),
    };
    let result = file
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|_| std::fs::write(&file, serde_json::to_vec(&saved).unwrap_or_default()));
    if let Err(error) = result {
        eprintln!("올리던 문서 기록을 저장하지 못함: {error}");
    }
}

fn update_job(key: EntityId, cx: &mut App, change: impl FnOnce(&mut UploadJob)) {
    if !cx.has_global::<Uploads>() {
        cx.set_global(Uploads::default());
    }
    cx.update_global(|uploads: &mut Uploads, _| change(uploads.0.entry(key).or_default()));
}

pub fn upload(document: &Entity<Document>, cx: &mut App) {
    let key = document.entity_id();
    if upload_job(document, cx).is_some_and(|job| job.running) {
        return;
    }
    let path = cx.global::<DocumentManager>().path(document);
    let pending = upload_job(document, cx)
        .and_then(|job| job.id)
        .or_else(|| path.as_ref().and_then(|path| saved_uploads().get(&*path.to_string_lossy()).cloned()));
    update_job(key, cx, |job| {
        let snapshot = job.snapshot.take();
        *job = UploadJob { id: pending.clone(), running: true, snapshot, ..Default::default() };
    });
    let (revision, tiles) = document.read(cx).revision();
    let thumbnail = crate::export::thumbnail_png(document.read(cx));
    cx.spawn(async move |cx| {
        let result = send_upload(key, path.as_deref(), pending, revision, tiles, cx).await;
        match result {
            Ok(id) => {
                send_thumbnail(&id, thumbnail, cx).await;
                save_upload(path.as_deref(), None);
                cx.update(|cx| {
                    cx.update_global(|uploads: &mut Uploads, _| uploads.0.remove(&key));
                    crate::file::refresh_cloud(cx);
                    open(id, cx);
                })
            }
            Err(error) => cx.update(|cx| {
                let message = format!("{error:#}");
                update_job(key, cx, |job| {
                    job.running = false;
                    job.error = Some(message.clone());
                });
                crate::file::refresh_cloud(cx);
                report(format!("클라우드에 올리지 못함: {message}\n다시 올리면 이어서 올립니다."), cx)
            }),
        }
    })
    .detach();
}

pub fn discard(id: String, title: String, window: &mut gpui::Window, cx: &mut App) {
    let answer = window.prompt(
        gpui::PromptLevel::Warning,
        &format!("다 올리지 못한 '{title}'을 클라우드에서 지울까요?"),
        Some("지운 뒤에는 처음부터 다시 올려야 합니다."),
        &["지우기", "취소"],
        cx,
    );
    cx.spawn(async move |cx| {
        if answer.await != Ok(0) {
            return;
        }
        let result = cloud::delete(cx, &id).await;
        cx.update(|cx| {
            if let Err(error) = result {
                return report(format!("클라우드 문서를 지우지 못함: {error:#}"), cx);
            }
            cx.update_global(|uploads: &mut Uploads, _| uploads.0.retain(|_, job| job.id.as_deref() != Some(id.as_str())));
            forget_upload(&id);
            crate::file::refresh_cloud(cx);
        });
    })
    .detach();
}

fn forget_upload(id: &str) {
    let Some(file) = uploads_file() else {
        return;
    };
    let mut saved = saved_uploads();
    let before = saved.len();
    saved.retain(|_, known| known != id);
    if saved.len() != before
        && let Err(error) = std::fs::write(&file, serde_json::to_vec(&saved).unwrap_or_default())
    {
        eprintln!("올리던 문서 기록을 저장하지 못함: {error}");
    }
}

async fn send_upload(
    key: EntityId,
    path: Option<&std::path::Path>,
    pending: Option<String>,
    revision: Revision,
    tiles: Vec<(TileHash, TilePixels)>,
    cx: &mut AsyncApp,
) -> Result<String> {
    let mut id = pending;
    if let Some(known) = id.clone()
        && !cloud::list(cx).await?.iter().any(|document| document.id == known)
    {
        id = None;
    }
    let id = match id {
        Some(id) => id,
        None => {
            let id = cloud::create(cx, &revision.title, revision.width, revision.height).await?;
            save_upload(path, Some(&id));
            let created = id.clone();
            cx.update(|cx| update_job(key, cx, |job| job.id = Some(created)));
            id
        }
    };
    let app = cx.clone();
    let progress = move |done: usize, total: usize| {
        app.update(|cx| {
            update_job(key, cx, |job| {
                job.done = done;
                job.total = total;
            })
        })
    };
    let resume = std::cell::RefCell::new(cx.update(|cx| {
        cx.global::<Uploads>().0.get(&key).and_then(|job| job.snapshot.clone())
    }));
    let mut failures = 0;
    loop {
        let error = match cloud::put_snapshot(cx, &id, &revision, tiles.clone(), false, &progress, &resume).await {
            Ok(_) => return Ok(id),
            Err(error) => error,
        };
        let kept = resume.borrow().clone();
        cx.update(|cx| update_job(key, cx, |job| job.snapshot = kept));
        if error.is::<SignedOut>() || failures >= UPLOAD_RETRY_SECONDS.len() {
            return Err(error);
        }
        eprintln!("올리기를 다시 시도함: {error:#}");
        cx.background_executor()
            .timer(Duration::from_secs(UPLOAD_RETRY_SECONDS[failures]))
            .await;
        failures += 1;
    }
}

pub(crate) async fn replay_all(id: &str, head: u64, participant: Participant, cx: &AsyncApp) -> Result<Document> {
    let first = *cloud::revisions(cx, id).await?.first().context("리비전 없음")?;
    let (revision, tiles) = cloud::stored_revision(cx, id, &format!("documents/{id}/revisions/{first}")).await?;
    let document = Document::from_revision(&revision, &tiles, participant)
        .ok_or_else(|| unreadable("클라우드 문서의 처음 형태를 열지 못했습니다. 앱을 업데이트해 주세요."))?;
    let stored = if revision.seq < head { cloud::ops(cx, id, revision.seq + 1, head).await? } else { Vec::new() };
    let mut saved = Vec::new();
    apply_all(id, document, stored, &mut saved, cx).await
}

pub(crate) struct DirectView {
    pub id: String,
    pub seq: u64,
    pub revision: Option<u64>,
    pub front: Option<String>,
    pub snapshot_bytes: u64,
}

pub(crate) fn direct_view(document: &Entity<Document>, cx: &App) -> Option<DirectView> {
    let room = cx.global::<Rooms>().0.get(&document.entity_id())?;
    Some(DirectView {
        id: room.id.clone(),
        seq: room.seq,
        revision: room.revision,
        front: room.sent.front().map(|ops| STANDARD.encode(encode(ops))),
        snapshot_bytes: room.snapshot_bytes,
    })
}

pub(crate) fn direct_outgoing(document: &Entity<Document>, cx: &mut App) -> Vec<(String, usize)> {
    cx.update_global(|rooms: &mut Rooms, _| {
        let Some(room) = rooms.0.get_mut(&document.entity_id()) else {
            return Vec::new();
        };
        if room.out.is_some() {
            return Vec::new();
        }
        if !room.buffer.is_empty() {
            room.buffering = false;
            room.due = false;
            let ops = std::mem::take(&mut room.buffer);
            send_batches(room, ops);
        }
        room.sent
            .iter()
            .map(|ops| (STANDARD.encode(encode(ops)), actions(ops)))
            .collect()
    })
}

pub(crate) fn direct_revised(document: &Entity<Document>, seq: u64, bytes: u64, cx: &mut App) {
    cx.update_global(|rooms: &mut Rooms, _| {
        if let Some(room) = rooms.0.get_mut(&document.entity_id()) {
            room.snapshot_bytes = bytes;
            room.revision = room.revision.max(Some(seq));
        }
    });
}

pub(crate) fn install_direct(
    id: String,
    mut document: Document,
    revision: Revision,
    tiles: Vec<(TileHash, TilePixels)>,
    cx: &mut App,
) -> WeakEntity<Document> {
    listed_title(&id, &mut document, cx);
    let me = document.participant().0;
    let seq = revision.seq;
    let room = Room {
        id: id.clone(),
        others: HashSet::new(),
        due: false,
        out: None,
        sent: VecDeque::new(),
        kept: VecDeque::new(),
        buffer: Vec::new(),
        buffering: false,
        last_sent: Instant::now(),
        idle: false,
        persisted: 0,
        tag: 0,
        seq,
        revision: Some(seq),
        wanted: false,
        uploading: false,
        loading: false,
        replaced: false,
        stopped: false,
        failures: 0,
        thumbnail_at: None,
        snapshot_bytes: 0,
        snapshot: None,
    };
    opened(&id, cx);
    let handle = cx.update_global(|manager: &mut DocumentManager, cx| manager.open(document, cx));
    cx.update_global(|rooms: &mut Rooms, _| rooms.0.insert(handle.entity_id(), room));
    save_base(&id, me, revision, tiles, Vec::new(), &handle, cx);
    handle.downgrade()
}
