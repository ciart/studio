use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use gpui::http_client::{Method, StatusCode};
use gpui::{App, AppContext as _, AsyncApp, BorrowAppContext as _, Entity, EntityId, Global, WeakEntity};
use studio_core::{
    document::Document,
    operation::{Participant, decode},
};

use crate::{
    auth,
    cloud,
    room,
};

const INTERVAL: Duration = Duration::from_secs(300);
const REVISION_OPS: u64 = 256;
const MAX_REVISION_OPS: u64 = 4096;
const SNAPSHOT_BYTES_PER_OP: u64 = 32 * 1024;

#[derive(Default)]
pub struct Direct {
    pub on: bool,
    pub stalled: HashMap<EntityId, String>,
    running: HashSet<EntityId>,
    syncing: HashSet<EntityId>,
    busy: usize,
}

impl Global for Direct {}

#[derive(Debug)]
struct Stalled(&'static str);

impl std::fmt::Display for Stalled {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for Stalled {}

const BEHIND: Stalled = Stalled("이 기기에 없는 최근 획이 실시간 방에만 있어서, 실시간이 돌아와야 이어서 주고받을 수 있습니다.");

const IMPORTED: Stalled = Stalled("보낸 획이 이미 실시간 방에 들어갔습니다. 실시간을 다시 켜면 이어집니다.");

fn setting() -> Option<PathBuf> {
    dirs::data_local_dir().map(|dir| dir.join("Ciart Studio").join("direct-mode"))
}

pub fn init(cx: &mut App) {
    let on = setting().is_some_and(|path| path.exists());
    cx.set_global(Direct { on, ..Default::default() });
    cx.on_app_quit(|cx| quitting(cx)).detach();
}

fn quitting(cx: &mut App) -> futures::future::LocalBoxFuture<'static, ()> {
    let documents = if on(cx) { cx.global::<crate::documents::DocumentManager>().documents().to_vec() } else { Vec::new() };
    let pending: Vec<_> = documents
        .into_iter()
        .filter_map(|document| {
            let view = room::direct_view(&document, cx)?;
            let outgoing = room::direct_outgoing(&document, cx);
            let me = document.read(cx).participant().0;
            (!outgoing.is_empty()).then_some((view, outgoing, me))
        })
        .collect();
    let cx = cx.to_async();
    Box::pin(async move {
        for (view, outgoing, me) in pending {
            for (data, actions) in &outgoing {
                if push(&cx, &view.id, view.seq, me, *actions, data).await.is_err() {
                    break;
                }
            }
        }
    })
}

pub fn on(cx: &App) -> bool {
    cx.try_global::<Direct>().is_some_and(|direct| direct.on)
}

pub fn busy(cx: &App) -> bool {
    cx.try_global::<Direct>().is_some_and(|direct| direct.busy > 0 || !direct.syncing.is_empty())
}

pub fn stalled(document: &Entity<Document>, cx: &App) -> Option<String> {
    cx.try_global::<Direct>()?.stalled.get(&document.entity_id()).cloned()
}

pub fn set(on: bool, cx: &mut App) {
    if let Some(path) = setting() {
        let result = if on {
            path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|_| std::fs::write(&path, b"on"))
        } else {
            std::fs::remove_file(&path).or_else(|error| {
                if error.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(error) }
            })
        };
        if let Err(error) = result {
            eprintln!("실시간 끄기 설정을 저장하지 못함: {error}");
        }
    }
    cx.update_global(|direct: &mut Direct, _| {
        direct.on = on;
        direct.stalled.clear();
    });
    if on {
        room::disconnect_all(cx);
    }
}

pub fn start(document: &Entity<Document>, cx: &mut App) {
    let key = document.entity_id();
    if !cx.update_global(|direct: &mut Direct, _| direct.running.insert(key)) {
        return;
    }
    let weak = document.downgrade();
    cx.spawn(async move |cx| {
        loop {
            if !cx.update(|cx| on(cx)) || !sync(&weak, cx).await {
                break;
            }
            cx.background_executor().timer(INTERVAL).await;
        }
        cx.update(|cx| cx.update_global(|direct: &mut Direct, _| direct.running.remove(&key)));
    })
    .detach();
}

pub fn save_all(cx: &mut App) -> bool {
    if !on(cx) {
        return false;
    }
    let documents = cx.global::<crate::documents::DocumentManager>().documents().to_vec();
    let mut started = false;
    for document in documents {
        if room::direct_view(&document, cx).is_some() {
            started = true;
            let weak = document.downgrade();
            cx.spawn(async move |cx| {
                sync(&weak, cx).await;
            })
            .detach();
        }
    }
    started
}

pub fn closing(document: &Entity<Document>, cx: &mut App) {
    if !on(cx) {
        return;
    }
    let Some(view) = room::direct_view(document, cx) else {
        return;
    };
    let outgoing = room::direct_outgoing(document, cx);
    if outgoing.is_empty() {
        return;
    }
    let me = document.read(cx).participant().0;
    cx.update_global(|direct: &mut Direct, _| direct.busy += 1);
    cx.spawn(async move |cx| {
        for (data, actions) in &outgoing {
            if let Err(error) = push(cx, &view.id, view.seq, me, *actions, data).await {
                eprintln!("닫으면서 획을 보내지 못함: {error:#}");
                break;
            }
        }
        cx.update(|cx| cx.update_global(|direct: &mut Direct, _| direct.busy -= 1));
    })
    .detach();
}

async fn sync(weak: &WeakEntity<Document>, cx: &mut AsyncApp) -> bool {
    let Some(document) = weak.upgrade() else {
        return false;
    };
    let key = document.entity_id();
    if cx.update(|cx| room::direct_view(&document, cx).is_none()) {
        return false;
    }
    if !cx.update(|cx| cx.update_global(|direct: &mut Direct, _| direct.syncing.insert(key))) {
        return true;
    }
    let result = cycle(&document, cx).await;
    cx.update(|cx| {
        cx.update_global(|direct: &mut Direct, _| {
            direct.syncing.remove(&key);
            match &result {
                Ok(()) => {
                    direct.stalled.remove(&key);
                }
                Err(error) => {
                    if let Some(stalled) = error.downcast_ref::<Stalled>() {
                        direct.stalled.insert(key, stalled.0.to_owned());
                    }
                }
            }
        });
        cx.notify(key);
    });
    if let Err(error) = result
        && !error.is::<Stalled>()
    {
        eprintln!("실시간 없이 주고받기 실패: {error:#}");
    }
    true
}

async fn cycle(document: &Entity<Document>, cx: &mut AsyncApp) -> Result<()> {
    receive_all(document, cx).await?;
    let outgoing = cx.update(|cx| room::direct_outgoing(document, cx));
    if !outgoing.is_empty() {
        let view = cx.update(|cx| room::direct_view(document, cx)).context("방 없음")?;
        let me = cx.update(|cx| document.read(cx).participant().0);
        for (data, actions) in &outgoing {
            push(cx, &view.id, view.seq, me, *actions, data).await?;
        }
        receive_all(document, cx).await?;
    }
    revise(document, cx).await
}

async fn receive_all(document: &Entity<Document>, cx: &mut AsyncApp) -> Result<()> {
    let me = cx.update(|cx| document.read(cx).participant().0);
    loop {
        let view = cx.update(|cx| room::direct_view(document, cx)).context("방 없음")?;
        let value = cloud::call_json(cx, Method::GET, &format!("documents/{}/direct/ops?after={}", view.id, view.seq), None)
            .await?;
        let head = cloud::whole(&value["head"]).unwrap_or(0);
        let ops = value["ops"].as_array().context("ops 형식이 다름")?.clone();
        match ops.first().and_then(|op| cloud::whole(&op["seq"])) {
            Some(first) if first != view.seq + 1 => return Err(BEHIND.into()),
            None if head > view.seq => return Err(BEHIND.into()),
            _ => {}
        }
        for op in &ops {
            let seq = cloud::whole(&op["seq"]).context("seq 없음")?;
            let participant = cloud::whole(&op["participant"]).context("participant 없음")? as u32;
            let data = op["data"].as_str().context("data 없음")?.to_owned();
            let front = cx.update(|cx| room::direct_view(document, cx)).and_then(|view| view.front);
            let mine = participant == me && front.as_deref() == Some(data.as_str());
            let operations = STANDARD.decode(&data).ok().and_then(|bytes| decode(&bytes)).unwrap_or_default();
            let pasted = cloud::pasted_tiles(cx, &view.id, &operations).await;
            crate::local::save_tiles(&view.id, pasted.clone());
            let mut message = serde_json::json!({ "seq": seq, "participant": participant, "data": data });
            if mine {
                message["tag"] = serde_json::json!(0);
            }
            cx.update(|cx| {
                if !pasted.is_empty() {
                    document.update(cx, |document, _| {
                        for (_, pixels) in pasted {
                            document.put_tile(pixels);
                        }
                    });
                }
                room::receive_ops(document, message, cx)
            })?;
        }
        if !value["more"].as_bool().unwrap_or(false) || ops.is_empty() {
            return Ok(());
        }
    }
}

async fn push(cx: &AsyncApp, id: &str, base: u64, participant: u32, actions: usize, data: &str) -> Result<u64> {
    let body = serde_json::json!({ "base": base, "participant": participant, "actions": actions, "data": data });
    let path = format!("documents/{id}/direct/ops");
    let (status, response) = cloud::call(cx, Method::POST, &path, Some(("application/json", body.to_string().into_bytes()))).await?;
    if status == StatusCode::CONFLICT {
        return Err(IMPORTED.into());
    }
    if !status.is_success() {
        bail!("{path}: {status} {}", String::from_utf8_lossy(&response));
    }
    let value: serde_json::Value = serde_json::from_slice(&response)?;
    cloud::whole(&value["seq"]).context("seq 없음")
}

async fn revise(document: &Entity<Document>, cx: &mut AsyncApp) -> Result<()> {
    let view = cx.update(|cx| room::direct_view(document, cx)).context("방 없음")?;
    let publishable = cx.update(|cx| document.read(cx).can_publish());
    let due = (view.snapshot_bytes / SNAPSHOT_BYTES_PER_OP).clamp(REVISION_OPS, MAX_REVISION_OPS);
    if !publishable || view.seq < view.revision.unwrap_or(0) + due {
        return Ok(());
    }
    let (revision, tiles) = cx.update(|cx| document.read(cx).revision());
    if revision.seq != view.seq {
        return Ok(());
    }
    let resume = std::cell::RefCell::new(None);
    let bytes = cloud::put_snapshot(cx, &view.id, &revision, tiles, true, &|_, _| {}, &resume).await;
    if let Some(stale) = resume.take() {
        cloud::abort_snapshot(cx, &view.id, true, &stale).await;
    }
    let bytes = bytes?;
    cx.update(|cx| room::direct_revised(document, view.seq, bytes, cx));
    Ok(())
}

pub async fn open_fresh(id: &str, cx: &mut AsyncApp) -> Result<WeakEntity<Document>> {
    let device = auth::device(cx).await?;
    let value = cloud::call_json(
        cx,
        Method::POST,
        &format!("documents/{id}/direct/participant"),
        Some(serde_json::json!({ "device": device })),
    )
    .await?;
    let participant = cloud::whole(&value["participant"]).context("participant 없음")? as u32;
    let (revision, tiles) = cloud::stored_revision(cx, id, &format!("documents/{id}/direct/base")).await?;
    let me = Participant(participant);
    let loading = revision.clone();
    let loaded = tiles.clone();
    let mut document = cx
        .background_spawn(async move { Document::from_revision(&loading, &loaded, me) })
        .await
        .context("클라우드 문서의 저장본을 열지 못했습니다")?;
    document.enter_room(me);
    let id = id.to_owned();
    Ok(cx.update(|cx| room::install_direct(id, document, revision, tiles.into_iter().collect(), cx)))
}
