use std::{
    collections::{BTreeMap, BTreeSet},
    io::ErrorKind,
    path::PathBuf,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Result, bail};
use gpui::{App, AsyncApp, Global, Task, http_client::AsyncBody};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest as _, Sha256};

use crate::{
    auth::{API, Session, read_body},
    document_presets::DocumentPresets,
    palettes::Palettes,
    presets::BrushPresets,
};

const PUSH_DELAY: Duration = Duration::from_secs(3);
const PULL_INTERVAL: Duration = Duration::from_secs(60);
const BATCH: usize = 40;
const MAX_KEY: usize = 200;

#[derive(Clone, Copy)]
enum Source {
    Lists(&'static [&'static str]),
    Contexts,
}

struct Provider {
    kind: &'static str,
    file: &'static str,
    source: Source,
    flush: Option<fn(&mut App)>,
    reload: fn(&mut App),
}

const PROVIDERS: &[Provider] = &[
    Provider {
        kind: "brush_presets",
        file: "brush_presets.json",
        source: Source::Lists(&["brush", "eraser"]),
        flush: Some(crate::presets::flush),
        reload: crate::presets::init,
    },
    Provider {
        kind: "document_presets",
        file: "document_presets.json",
        source: Source::Lists(&["presets"]),
        flush: None,
        reload: crate::document_presets::init,
    },
    Provider {
        kind: "palettes",
        file: "palettes.json",
        source: Source::Lists(&["palettes"]),
        flush: Some(crate::palettes::flush),
        reload: crate::palettes::init,
    },
    Provider {
        kind: "shortcuts",
        file: "shortcuts.json",
        source: Source::Contexts,
        flush: None,
        reload: crate::shortcut::reload,
    },
];

const GLOBAL_CONTEXT: &str = "*";

type Id = (String, String);

#[derive(Clone, Serialize, Deserialize)]
struct Entry {
    kind: String,
    key: String,
    value: Option<Value>,
    updated_at: i64,
    #[serde(default)]
    dirty: bool,
}

#[derive(Default, Serialize, Deserialize)]
struct ProfileFile {
    #[serde(default)]
    claimed: bool,
    #[serde(default)]
    cursor: i64,
    #[serde(default)]
    entries: Vec<Entry>,
}

#[derive(Default)]
struct Profile {
    claimed: bool,
    cursor: i64,
    entries: BTreeMap<Id, Entry>,
}

#[derive(Default, Serialize, Deserialize)]
struct State {
    user: Option<String>,
    session: Option<String>,
}

#[derive(Serialize)]
struct Outgoing<'a> {
    kind: &'a str,
    key: &'a str,
    value: &'a Option<Value>,
    updated_at: i64,
}

#[derive(Deserialize)]
struct Incoming {
    kind: String,
    key: String,
    #[serde(default)]
    value: Option<Value>,
    updated_at: i64,
}

#[derive(Deserialize)]
struct SyncResponse {
    user: String,
    items: Vec<Incoming>,
    cursor: i64,
    more: bool,
}

#[derive(Deserialize)]
struct Me {
    id: String,
}

#[derive(Default)]
pub struct SettingsSync {
    owner: Option<String>,
    session: Option<String>,
    profile: Profile,
    push: Option<Task<()>>,
    pending: BTreeSet<&'static str>,
    identify: Option<(String, Task<()>)>,
    running: bool,
    again: bool,
    last_pull: Option<Instant>,
}

impl Global for SettingsSync {}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as i64)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn fingerprint(text: &str) -> String {
    hex(&Sha256::digest(text.as_bytes())[..16])
}

fn config_dir() -> Option<PathBuf> {
    dirs::config_dir().map(|dir| dir.join("Ciart Studio"))
}

fn sync_dir() -> Option<PathBuf> {
    config_dir().map(|dir| dir.join("sync"))
}

fn profile_path(owner: Option<&str>) -> Option<PathBuf> {
    let name = match owner {
        Some(user) => format!("account-{}.json", fingerprint(user)),
        None => "device.json".into(),
    };
    sync_dir().map(|dir| dir.join(name))
}

fn write_atomic(path: &PathBuf, bytes: &[u8]) {
    let temporary = path.with_extension("json.tmp");
    let result = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|_| std::fs::write(&temporary, bytes))
        .and_then(|_| std::fs::rename(&temporary, path));
    if let Err(error) = result {
        eprintln!("{}: {error}", path.display());
    }
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &PathBuf) -> Option<T> {
    match std::fs::read(path) {
        Ok(bytes) => match serde_json::from_slice(&bytes) {
            Ok(value) => Some(value),
            Err(error) => {
                eprintln!("{}: {error}", path.display());
                None
            }
        },
        Err(error) if error.kind() == ErrorKind::NotFound => None,
        Err(error) => {
            eprintln!("{}: {error}", path.display());
            None
        }
    }
}

impl Profile {
    fn load(owner: Option<&str>) -> Option<Self> {
        let file: ProfileFile = read_json(&profile_path(owner)?)?;
        Some(Self {
            claimed: file.claimed,
            cursor: file.cursor,
            entries: file
                .entries
                .into_iter()
                .map(|entry| ((entry.kind.clone(), entry.key.clone()), entry))
                .collect(),
        })
    }

    fn save(&self, owner: Option<&str>) {
        let Some(path) = profile_path(owner) else {
            return;
        };
        let file = ProfileFile {
            claimed: self.claimed,
            cursor: self.cursor,
            entries: self.entries.values().cloned().collect(),
        };
        match serde_json::to_vec_pretty(&file) {
            Ok(bytes) => write_atomic(&path, &bytes),
            Err(error) => eprintln!("{}: {error}", path.display()),
        }
    }

    fn values(&self, kind: &str) -> BTreeMap<String, Value> {
        self.entries
            .values()
            .filter(|entry| entry.kind == kind)
            .filter_map(|entry| Some((entry.key.clone(), entry.value.clone()?)))
            .collect()
    }

    fn has_dirty(&self) -> bool {
        self.entries.values().any(|entry| entry.dirty)
    }

    fn record(&mut self, kind: &str, current: BTreeMap<String, Value>) -> bool {
        let stamp = now();
        let mut changed = false;
        let known: Vec<String> = self
            .entries
            .values()
            .filter(|entry| entry.kind == kind && entry.value.is_some())
            .map(|entry| entry.key.clone())
            .collect();
        for key in known {
            if !current.contains_key(&key)
                && let Some(entry) = self.entries.get_mut(&(kind.to_string(), key))
            {
                entry.value = None;
                entry.updated_at = stamp;
                entry.dirty = true;
                changed = true;
            }
        }
        for (key, value) in current {
            let id = (kind.to_string(), key.clone());
            let previous = self.entries.get(&id);
            if previous.is_some_and(|entry| entry.value.as_ref() == Some(&value)) {
                continue;
            }
            let updated_at = match (modified_at(&value), previous) {
                (Some(modified), Some(previous)) => modified.max(previous.updated_at + 1),
                (Some(modified), None) => modified,
                (None, _) => stamp,
            };
            self.entries.insert(
                id,
                Entry {
                    kind: kind.to_string(),
                    key,
                    value: Some(value),
                    updated_at,
                    dirty: true,
                },
            );
            changed = true;
        }
        changed
    }
}

fn modified_at(value: &Value) -> Option<i64> {
    let stamp = value.get("modified_at").or_else(|| value.get("modified"))?.as_i64()?;
    Some(stamp.max(1))
}

fn provider_path(provider: &Provider) -> Option<PathBuf> {
    config_dir().map(|dir| dir.join(provider.file))
}

fn read_object(provider: &Provider) -> Option<Map<String, Value>> {
    let path = provider_path(provider)?;
    match std::fs::read(&path) {
        Ok(bytes) => match serde_json::from_slice::<Value>(&bytes) {
            Ok(Value::Object(object)) => Some(object),
            Ok(_) => {
                eprintln!("{}: expected an object", path.display());
                None
            }
            Err(error) => {
                eprintln!("{}: {error}", path.display());
                None
            }
        },
        Err(error) if error.kind() == ErrorKind::NotFound => Some(Map::new()),
        Err(error) => {
            eprintln!("{}: {error}", path.display());
            None
        }
    }
}

fn item_id(item: &Value) -> Option<&str> {
    item.get("id")
        .and_then(Value::as_str)
        .or_else(|| item.get("name").and_then(Value::as_str))
        .filter(|id| !id.is_empty())
}

fn list_key(list: &str, item: &Value) -> Option<String> {
    let key = format!("{list}/{}", item_id(item)?);
    (key.len() <= MAX_KEY && !key.chars().any(char::is_control)).then_some(key)
}

fn export(provider: &Provider) -> Option<BTreeMap<String, Value>> {
    let object = read_object(provider)?;
    let mut items = BTreeMap::new();
    match provider.source {
        Source::Lists(lists) => {
            for list in lists {
                for item in object.get(*list).and_then(Value::as_array).into_iter().flatten() {
                    if let Some(key) = list_key(list, item) {
                        items.insert(key, item.clone());
                    }
                }
            }
        }
        Source::Contexts => {
            for (context, triggers) in object {
                let key = if context.is_empty() { GLOBAL_CONTEXT.to_string() } else { context };
                if key.len() <= MAX_KEY {
                    items.insert(key, triggers);
                }
            }
        }
    }
    Some(items)
}

fn import(provider: &Provider, items: BTreeMap<String, Value>, cx: &mut App) {
    if let Some(flush) = provider.flush {
        flush(cx);
    }
    let Some(mut object) = read_object(provider) else {
        return;
    };
    let before = object.clone();
    match provider.source {
        Source::Lists(lists) => {
            let mut remaining = items;
            for list in lists {
                let existing = object.get(*list).and_then(Value::as_array).cloned().unwrap_or_default();
                let mut merged = Vec::new();
                for item in existing {
                    if let Some(key) = list_key(list, &item)
                        && let Some(value) = remaining.remove(&key)
                    {
                        merged.push(value);
                    }
                }
                let prefix = format!("{list}/");
                let added: Vec<String> = remaining.keys().filter(|key| key.starts_with(&prefix)).cloned().collect();
                for key in added {
                    if let Some(value) = remaining.remove(&key) {
                        merged.push(value);
                    }
                }
                if merged.is_empty() && !object.contains_key(*list) {
                    continue;
                }
                object.insert(list.to_string(), Value::Array(merged));
            }
        }
        Source::Contexts => {
            object = items
                .into_iter()
                .map(|(key, value)| (if key == GLOBAL_CONTEXT { String::new() } else { key }, value))
                .collect();
        }
    }
    if object == before {
        return;
    }
    let Some(path) = provider_path(provider) else {
        return;
    };
    match serde_json::to_vec_pretty(&Value::Object(object)) {
        Ok(bytes) => write_atomic(&path, &bytes),
        Err(error) => {
            eprintln!("{}: {error}", path.display());
            return;
        }
    }
    (provider.reload)(cx);
}

fn state_path() -> Option<PathBuf> {
    sync_dir().map(|dir| dir.join("state.json"))
}

fn save_state(this: &SettingsSync) {
    let Some(path) = state_path() else {
        return;
    };
    let state = State {
        user: this.owner.clone(),
        session: this.session.clone(),
    };
    if let Ok(bytes) = serde_json::to_vec_pretty(&state) {
        write_atomic(&path, &bytes);
    }
}

fn reconcile(kinds: &[&'static str], cx: &mut App) -> bool {
    let mut changed = false;
    for provider in PROVIDERS.iter().filter(|provider| kinds.contains(&provider.kind)) {
        if let Some(flush) = provider.flush {
            flush(cx);
        }
        if let Some(current) = export(provider) {
            changed |= cx.global_mut::<SettingsSync>().profile.record(provider.kind, current);
        }
    }
    if changed {
        let this = cx.global::<SettingsSync>();
        this.profile.save(this.owner.as_deref());
    }
    changed
}

fn reconcile_all(cx: &mut App) -> bool {
    cx.global_mut::<SettingsSync>().pending.clear();
    let kinds: Vec<&'static str> = PROVIDERS.iter().map(|provider| provider.kind).collect();
    reconcile(&kinds, cx)
}

fn apply_profile(kinds: &BTreeSet<String>, cx: &mut App) {
    for provider in PROVIDERS.iter().filter(|provider| kinds.contains(provider.kind)) {
        let values = cx.global::<SettingsSync>().profile.values(provider.kind);
        import(provider, values, cx);
    }
}

fn all_kinds() -> BTreeSet<String> {
    PROVIDERS.iter().map(|provider| provider.kind.to_string()).collect()
}

fn local_changed(kind: &'static str, cx: &mut App) {
    let this = cx.global_mut::<SettingsSync>();
    this.pending.insert(kind);
    let task = cx.spawn(async move |cx| {
        cx.background_executor().timer(PUSH_DELAY).await;
        cx.update(sync_now);
    });
    cx.global_mut::<SettingsSync>().push = Some(task);
}

pub fn activated(active: bool, cx: &mut App) {
    if !active || !cx.has_global::<SettingsSync>() {
        return;
    }
    let changed = reconcile_all(cx);
    let this = cx.global::<SettingsSync>();
    let stale = this.last_pull.is_none_or(|at| at.elapsed() >= PULL_INTERVAL);
    if changed || stale || this.profile.has_dirty() {
        sync_now(cx);
    }
}

fn session_changed(cx: &mut App) {
    let token = cx.try_global::<Session>().map(|session| session.token().to_string());
    let Some(token) = token else {
        let this = cx.global_mut::<SettingsSync>();
        this.identify = None;
        this.session = None;
        if this.owner.is_some() {
            leave_account(cx);
        } else {
            save_state(cx.global::<SettingsSync>());
        }
        return;
    };
    let session = fingerprint(&token);
    let this = cx.global::<SettingsSync>();
    if this.session.as_deref() == Some(session.as_str()) && this.owner.is_some() {
        sync_now(cx);
        return;
    }
    if this.identify.as_ref().is_some_and(|(pending, _)| *pending == session) {
        return;
    }
    let pending = session.clone();
    let task = cx.spawn(async move |cx| {
        let result = identify(cx).await;
        cx.update(|cx| {
            let this = cx.global_mut::<SettingsSync>();
            if this.identify.as_ref().is_none_or(|(pending, _)| *pending != session) {
                return;
            }
            this.identify = None;
            match result {
                Ok(user) => enter_account(user, session, cx),
                Err(error) => eprintln!("설정 동기화 계정 확인 실패: {error:#}"),
            }
        });
    });
    cx.global_mut::<SettingsSync>().identify = Some((pending, task));
}

async fn identify(cx: &AsyncApp) -> Result<String> {
    let Some(session) = cx.update(|cx| cx.try_global::<Session>().cloned()) else {
        bail!("로그인 없음");
    };
    let mut response = session
        .send(cx, |builder| builder.method("GET").uri(format!("{API}/me")).body(AsyncBody::empty()))
        .await?;
    let status = response.status();
    let body = read_body(&mut response).await?;
    if !status.is_success() {
        bail!("HTTP {status}");
    }
    Ok(serde_json::from_slice::<Me>(&body)?.id)
}

fn enter_account(user: String, session: String, cx: &mut App) {
    reconcile_all(cx);
    let this = cx.global_mut::<SettingsSync>();
    if this.owner.as_deref() == Some(user.as_str()) {
        this.session = Some(session);
        save_state(this);
        sync_now(cx);
        return;
    }
    let mut carried = Vec::new();
    if this.owner.is_none() {
        let device = &mut this.profile;
        let everything = !device.claimed;
        for entry in device.entries.values_mut() {
            if everything || entry.dirty {
                carried.push(entry.clone());
            }
            entry.dirty = false;
        }
        device.claimed = true;
        device.save(None);
    }
    let mut target = Profile::load(Some(&user)).unwrap_or_default();
    for entry in carried {
        let id = (entry.kind.clone(), entry.key.clone());
        if target.entries.get(&id).is_none_or(|existing| entry.updated_at > existing.updated_at) {
            target.entries.insert(id, Entry { dirty: true, ..entry });
        }
    }
    target.save(Some(&user));
    this.profile = target;
    this.owner = Some(user);
    this.session = Some(session);
    this.last_pull = None;
    save_state(this);
    apply_profile(&all_kinds(), cx);
    sync_now(cx);
}

fn leave_account(cx: &mut App) {
    reconcile_all(cx);
    let this = cx.global_mut::<SettingsSync>();
    let mut device = Profile::load(None).unwrap_or_default();
    device.claimed = true;
    device.cursor = 0;
    device.entries = this
        .profile
        .entries
        .values()
        .map(|entry| {
            let mut entry = entry.clone();
            entry.dirty = false;
            ((entry.kind.clone(), entry.key.clone()), entry)
        })
        .collect();
    device.save(None);
    this.profile = device;
    this.owner = None;
    this.session = None;
    this.push = None;
    save_state(this);
}

fn sync_now(cx: &mut App) {
    let kinds: Vec<&'static str> = std::mem::take(&mut cx.global_mut::<SettingsSync>().pending)
        .into_iter()
        .collect();
    if !kinds.is_empty() {
        reconcile(&kinds, cx);
    }
    let this = cx.global::<SettingsSync>();
    if this.owner.is_none() || this.session.is_none() || !cx.has_global::<Session>() {
        return;
    }
    let this = cx.global_mut::<SettingsSync>();
    this.push = None;
    if this.running {
        this.again = true;
        return;
    }
    this.running = true;
    cx.spawn(async move |cx| {
        let result = run(cx).await;
        cx.update(|cx| {
            if let Err(error) = result {
                eprintln!("설정 동기화 실패: {error:#}");
            }
            let this = cx.global_mut::<SettingsSync>();
            this.running = false;
            if std::mem::take(&mut this.again) {
                sync_now(cx);
            }
        });
    })
    .detach();
}

async fn run(cx: &AsyncApp) -> Result<()> {
    loop {
        let prepared = cx.update(|cx| {
            let session = cx.try_global::<Session>()?.clone();
            let this = cx.global::<SettingsSync>();
            let owner = this.owner.clone()?;
            let sent: Vec<(Id, i64)> = this
                .profile
                .entries
                .iter()
                .filter(|(_, entry)| entry.dirty)
                .take(BATCH)
                .map(|(id, entry)| (id.clone(), entry.updated_at))
                .collect();
            let items: Vec<Outgoing> = sent
                .iter()
                .filter_map(|(id, _)| this.profile.entries.get(id))
                .map(|entry| Outgoing {
                    kind: &entry.kind,
                    key: &entry.key,
                    value: &entry.value,
                    updated_at: entry.updated_at,
                })
                .collect();
            let body = serde_json::to_vec(&json!({ "since": this.profile.cursor, "items": items })).ok()?;
            Some((session, owner, sent, body))
        });
        let Some((session, owner, sent, body)) = prepared else {
            return Ok(());
        };
        let mut response = session
            .send(cx, move |builder| {
                builder
                    .method("POST")
                    .uri(format!("{API}/settings/sync"))
                    .header("Content-Type", "application/json")
                    .body(AsyncBody::from(body))
            })
            .await?;
        let status = response.status();
        let body = read_body(&mut response).await?;
        if !status.is_success() {
            bail!("HTTP {status}: {}", String::from_utf8_lossy(&body));
        }
        let response: SyncResponse = serde_json::from_slice(&body)?;
        let proceed = cx.update(|cx| merge(&owner, sent, response, cx))?;
        if !proceed {
            return Ok(());
        }
    }
}

fn merge(owner: &str, sent: Vec<(Id, i64)>, response: SyncResponse, cx: &mut App) -> Result<bool> {
    let this = cx.global_mut::<SettingsSync>();
    if this.owner.as_deref() != Some(owner) {
        return Ok(false);
    }
    if response.user != owner {
        this.session = None;
        this.identify = None;
        save_state(this);
        session_changed(cx);
        bail!("로그인한 계정이 바뀜");
    }
    let profile = &mut this.profile;
    for (id, updated_at) in sent {
        if let Some(entry) = profile.entries.get_mut(&id)
            && entry.updated_at == updated_at
        {
            entry.dirty = false;
        }
    }
    let mut kinds = BTreeSet::new();
    for item in response.items {
        let id = (item.kind.clone(), item.key.clone());
        let local = profile.entries.get(&id);
        if local.is_some_and(|local| local.updated_at >= item.updated_at) {
            continue;
        }
        if local.is_none_or(|local| local.value != item.value) {
            kinds.insert(item.kind.clone());
        }
        profile.entries.insert(
            id,
            Entry {
                kind: item.kind,
                key: item.key,
                value: item.value,
                updated_at: item.updated_at,
                dirty: false,
            },
        );
    }
    profile.cursor = response.cursor;
    let proceed = response.more || profile.has_dirty();
    profile.save(Some(owner));
    this.last_pull = Some(Instant::now());
    apply_profile(&kinds, cx);
    Ok(proceed)
}

pub fn init(cx: &mut App) {
    let state = state_path().and_then(|path| read_json::<State>(&path)).unwrap_or_default();
    let profile = Profile::load(state.user.as_deref()).unwrap_or_default();
    cx.set_global(SettingsSync {
        owner: state.user,
        session: state.session,
        profile,
        ..Default::default()
    });
    reconcile_all(cx);
    cx.observe_global::<Session>(session_changed).detach();
    cx.observe_global::<BrushPresets>(|cx| local_changed("brush_presets", cx)).detach();
    cx.observe_global::<DocumentPresets>(|cx| local_changed("document_presets", cx)).detach();
    cx.observe_global::<Palettes>(|cx| local_changed("palettes", cx)).detach();
    if cx.has_global::<Session>() {
        session_changed(cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_edits_and_deletions() {
        let mut profile = Profile::default();
        let mut current = BTreeMap::new();
        current.insert("brush/a".to_string(), json!({ "name": "a" }));
        current.insert("brush/b".to_string(), json!({ "name": "b" }));
        assert!(profile.record("brush_presets", current.clone()));
        assert!(!profile.record("brush_presets", current.clone()));
        current.remove("brush/a");
        assert!(profile.record("brush_presets", current));
        let id = ("brush_presets".to_string(), "brush/a".to_string());
        assert!(profile.entries[&id].value.is_none());
        assert!(profile.entries[&id].dirty);
        assert_eq!(profile.values("brush_presets").len(), 1);
    }

    #[test]
    fn untouched_defaults_lose_and_revivals_win() {
        let mut profile = Profile::default();
        let id = ("brush_presets".to_string(), "brush/default-brush".to_string());
        let mut current = BTreeMap::new();
        current.insert(id.1.clone(), json!({ "id": "default-brush", "modified_at": 0 }));
        profile.record("brush_presets", current.clone());
        assert_eq!(profile.entries[&id].updated_at, 1);
        profile.entries.get_mut(&id).unwrap().updated_at = 5000;
        current.insert(id.1.clone(), json!({ "id": "default-brush", "modified_at": 0, "size": 3 }));
        profile.record("brush_presets", current);
        assert_eq!(profile.entries[&id].updated_at, 5001);
    }

    #[test]
    fn keys_prefer_id() {
        assert_eq!(list_key("presets", &json!({ "id": "x", "name": "A4" })).as_deref(), Some("presets/x"));
        assert_eq!(list_key("brush", &json!({ "name": "Ink" })).as_deref(), Some("brush/Ink"));
        assert_eq!(list_key("brush", &json!({ "size": 3 })), None);
    }
}
