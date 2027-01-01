use std::{
    io::{ErrorKind, Write as _},
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use gpui::{App, Global, Task};
use serde_json::{Map, Value, json};
use studio_core::{
    brush::{
        AntiAliasing, BrushSettings, PressureMapping,
        pressure::{CurvePoint, PressureCurve},
    },
    tool::stabiliser::StabiliserSettings,
};

use crate::tools::{ToolKind, ToolManager};

const FORMAT_VERSION: u64 = 2;
const SAVE_DELAY: Duration = Duration::from_millis(400);

#[derive(Clone, Copy, PartialEq)]
pub struct BrushState {
    pub settings: BrushSettings,
    pub stabiliser: StabiliserSettings,
}

impl Default for BrushState {
    fn default() -> Self {
        Self {
            settings: BrushSettings::default(),
            stabiliser: StabiliserSettings::default(),
        }
    }
}

#[derive(Clone, PartialEq)]
pub struct BrushPreset {
    pub id: String,
    pub name: String,
    pub current: BrushState,
    pub reset: BrushState,
    pub modified_at: u64,
    pub deleted: bool,
}

impl BrushPreset {
    fn new(name: String, state: BrushState) -> Self {
        Self {
            id: new_id(),
            name,
            current: state,
            reset: state,
            modified_at: now(),
            deleted: false,
        }
    }

    pub fn is_edited(&self) -> bool {
        self.current != self.reset
    }
}

#[derive(Default)]
struct PresetList {
    presets: Vec<BrushPreset>,
    selected: Option<String>,
}

impl PresetList {
    fn live(&self) -> impl Iterator<Item = &BrushPreset> {
        self.presets.iter().filter(|preset| !preset.deleted)
    }

    fn selected_mut(&mut self) -> Option<&mut BrushPreset> {
        let id = self.selected.as_deref()?;
        self.presets.iter_mut().find(|preset| preset.id == id && !preset.deleted)
    }

    fn selected(&self) -> Option<&BrushPreset> {
        let id = self.selected.as_deref()?;
        self.live().find(|preset| preset.id == id)
    }

    fn ensure(&mut self, default_id: &str, default_name: &str) -> bool {
        let mut changed = false;
        if self.live().next().is_none() {
            let mut preset = BrushPreset::new(default_name.to_string(), BrushState::default());
            preset.id = default_id.to_string();
            preset.modified_at = 0;
            if let Some(index) = self.presets.iter().position(|existing| existing.id == default_id) {
                self.presets.remove(index);
            }
            self.presets.push(preset);
            changed = true;
        }
        if self.selected().is_none() {
            let first = self.live().next().map(|preset| preset.id.clone());
            self.selected = first;
            changed = true;
        }
        changed
    }
}

pub struct BrushPresets {
    brush: PresetList,
    eraser: PresetList,
    generation: u64,
    dirty: bool,
    save_task: Option<Task<()>>,
}

impl Global for BrushPresets {}

impl BrushPresets {
    fn list(&self, tool: ToolKind) -> Option<&PresetList> {
        match tool {
            ToolKind::Brush => Some(&self.brush),
            ToolKind::Eraser => Some(&self.eraser),
            _ => None,
        }
    }

    fn list_mut(&mut self, tool: ToolKind) -> Option<&mut PresetList> {
        match tool {
            ToolKind::Brush => Some(&mut self.brush),
            ToolKind::Eraser => Some(&mut self.eraser),
            _ => None,
        }
    }

    pub fn presets(&self, tool: ToolKind) -> Vec<&BrushPreset> {
        self.list(tool).map_or(Vec::new(), |list| list.live().collect())
    }

    pub fn selected(&self, tool: ToolKind) -> Option<&BrushPreset> {
        self.list(tool).and_then(PresetList::selected)
    }

    pub fn default_name(&self, tool: ToolKind) -> String {
        let presets = self.presets(tool);
        (1..)
            .map(|index| format!("Preset {index}"))
            .find(|name| !presets.iter().any(|preset| preset.name == *name))
            .unwrap_or_default()
    }

    pub fn save_as_new(tool: ToolKind, name: String, cx: &mut App) {
        let Some(state) = tool_state(tool, cx) else {
            return;
        };
        let this = cx.global_mut::<Self>();
        let Some(list) = this.list_mut(tool) else {
            return;
        };
        let preset = BrushPreset::new(name, state);
        list.selected = Some(preset.id.clone());
        list.presets.push(preset);
        Self::schedule_save(cx);
    }

    pub fn select(tool: ToolKind, id: &str, cx: &mut App) {
        let this = cx.global_mut::<Self>();
        let Some(list) = this.list_mut(tool) else {
            return;
        };
        let Some(state) = list.live().find(|preset| preset.id == id).map(|preset| preset.current) else {
            return;
        };
        list.selected = Some(id.to_string());
        apply(tool, state, cx);
        Self::schedule_save(cx);
    }

    pub fn set_reset_point(tool: ToolKind, cx: &mut App) {
        let Some(state) = tool_state(tool, cx) else {
            return;
        };
        let this = cx.global_mut::<Self>();
        let Some(preset) = this.list_mut(tool).and_then(PresetList::selected_mut) else {
            return;
        };
        preset.current = state;
        preset.reset = state;
        preset.modified_at = now();
        Self::schedule_save(cx);
    }

    pub fn reset(tool: ToolKind, cx: &mut App) {
        let this = cx.global_mut::<Self>();
        let Some(preset) = this.list_mut(tool).and_then(PresetList::selected_mut) else {
            return;
        };
        preset.current = preset.reset;
        preset.modified_at = now();
        let state = preset.reset;
        apply(tool, state, cx);
        Self::schedule_save(cx);
    }

    pub fn delete_selected(tool: ToolKind, cx: &mut App) {
        let this = cx.global_mut::<Self>();
        let Some(list) = this.list_mut(tool) else {
            return;
        };
        if list.live().count() <= 1 {
            return;
        }
        let Some(index) = list
            .selected
            .as_deref()
            .and_then(|id| list.presets.iter().position(|preset| preset.id == id && !preset.deleted))
        else {
            return;
        };
        list.presets[index].deleted = true;
        list.presets[index].modified_at = now();
        let next = list.presets[index + 1..]
            .iter()
            .chain(list.presets[..index].iter().rev())
            .find(|preset| !preset.deleted)
            .map(|preset| (preset.id.clone(), preset.current));
        list.selected = next.as_ref().map(|(id, _)| id.clone());
        if let Some((_, state)) = next {
            apply(tool, state, cx);
        }
        Self::schedule_save(cx);
    }

    fn capture(cx: &mut App) {
        let mut changed = false;
        for tool in [ToolKind::Brush, ToolKind::Eraser] {
            let Some(state) = tool_state(tool, cx) else {
                continue;
            };
            let Some(current) = cx.global::<Self>().selected(tool).map(|preset| preset.current) else {
                continue;
            };
            if current == state {
                continue;
            }
            if let Some(preset) = cx.global_mut::<Self>().list_mut(tool).and_then(PresetList::selected_mut) {
                preset.current = state;
                preset.modified_at = now();
                changed = true;
            }
        }
        if changed {
            Self::schedule_save(cx);
        }
    }

    fn schedule_save(cx: &mut App) {
        let task = cx.spawn(async move |cx| {
            cx.background_executor().timer(SAVE_DELAY).await;
            let Some(job) = cx.update(|cx| cx.global_mut::<Self>().snapshot()) else {
                return;
            };
            cx.background_executor().spawn(async move { job.write() }).await;
        });
        let this = cx.global_mut::<Self>();
        this.dirty = true;
        this.save_task = Some(task);
    }

    fn snapshot(&mut self) -> Option<SaveJob> {
        let path = presets_path()?;
        self.dirty = false;
        self.generation += 1;
        let list = |list: &PresetList| list.presets.iter().map(encode).collect::<Vec<_>>();
        let value = json!({
            "version": FORMAT_VERSION,
            "brush": list(&self.brush),
            "eraser": list(&self.eraser),
            "selected": {
                "brush": self.brush.selected,
                "eraser": self.eraser.selected,
            },
        });
        match serde_json::to_string_pretty(&value) {
            Ok(text) => Some(SaveJob {
                path,
                text,
                generation: self.generation,
            }),
            Err(error) => {
                eprintln!("brush_presets.json: {error}");
                None
            }
        }
    }
}

struct SaveJob {
    path: PathBuf,
    text: String,
    generation: u64,
}

static WRITTEN: Mutex<u64> = Mutex::new(0);

impl SaveJob {
    fn write(self) {
        let mut written = WRITTEN.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if self.generation <= *written {
            return;
        }
        match write_atomic(&self.path, self.text.as_bytes()) {
            Ok(()) => *written = self.generation,
            Err(error) => eprintln!("{}: {error}", self.path.display()),
        }
    }
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let dir = path.parent().ok_or(ErrorKind::InvalidInput)?;
    std::fs::create_dir_all(dir)?;
    let temporary = path.with_extension("json.tmp");
    let mut file = std::fs::File::create(&temporary)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&temporary, path)?;
    if let Ok(dir) = std::fs::File::open(dir) {
        let _ = dir.sync_all();
    }
    Ok(())
}

fn tool_state(tool: ToolKind, cx: &App) -> Option<BrushState> {
    let tools = cx.global::<ToolManager>();
    Some(BrushState {
        settings: *tools.settings(tool)?,
        stabiliser: tools.stabiliser(tool)?,
    })
}

fn apply(tool: ToolKind, state: BrushState, cx: &mut App) {
    let tools = cx.global_mut::<ToolManager>();
    tools.set_settings(tool, state.settings);
    tools.set_stabiliser(tool, state.stabiliser);
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_millis() as u64)
}

fn new_id() -> String {
    format!("{:032x}", rand::random::<u128>())
}

fn presets_path() -> Option<PathBuf> {
    dirs::config_dir().map(|dir| dir.join("Ciart Studio").join("brush_presets.json"))
}

fn round(value: f64) -> f64 {
    (value * 1000.).round() / 1000.
}

fn encode_mapping(mapping: &PressureMapping) -> Value {
    let points: Vec<Value> = mapping
        .curve
        .points()
        .iter()
        .map(|point| json!([round(point.x as f64), round(point.y as f64)]))
        .collect();
    json!({ "enabled": mapping.enabled, "curve": points })
}

fn anti_aliasing_name(level: AntiAliasing) -> &'static str {
    match level {
        AntiAliasing::None => "none",
        AntiAliasing::Weak => "weak",
        AntiAliasing::Medium => "medium",
        AntiAliasing::Strong => "strong",
    }
}

fn encode_state(state: &BrushState) -> Map<String, Value> {
    let settings = &state.settings;
    let value = json!({
        "size": round(settings.size),
        "hardness": round(settings.hardness as f64),
        "opacity": round(settings.opacity as f64),
        "flow": round(settings.flow as f64),
        "spacing": round(settings.spacing),
        "anti_aliasing": anti_aliasing_name(settings.anti_aliasing),
        "size_pressure": encode_mapping(&settings.size_pressure),
        "flow_pressure": encode_mapping(&settings.flow_pressure),
        "opacity_pressure": encode_mapping(&settings.opacity_pressure),
        "stabiliser": state.stabiliser.amount,
        "catch_up": state.stabiliser.catch_up,
    });
    match value {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

fn encode(preset: &BrushPreset) -> Value {
    let mut map = encode_state(&preset.current);
    map.insert("id".into(), json!(preset.id));
    map.insert("name".into(), json!(preset.name));
    map.insert("modified_at".into(), json!(preset.modified_at));
    map.insert("deleted".into(), json!(preset.deleted));
    map.insert("reset".into(), Value::Object(encode_state(&preset.reset)));
    Value::Object(map)
}

fn decode_mapping(value: Option<&Value>, fallback: PressureMapping) -> PressureMapping {
    let mut mapping = fallback;
    let Some(value) = value.and_then(Value::as_object) else {
        return mapping;
    };
    if let Some(enabled) = value.get("enabled").and_then(Value::as_bool) {
        mapping.enabled = enabled;
    }
    let points = value.get("curve").and_then(Value::as_array).and_then(|points| {
        points
            .iter()
            .map(|point| {
                let pair = point.as_array()?;
                Some(CurvePoint::new(
                    pair.first()?.as_f64()? as f32,
                    pair.get(1)?.as_f64()? as f32,
                ))
            })
            .collect::<Option<Vec<_>>>()
    });
    if let Some(points) = points.filter(|points| points.len() >= 2) {
        mapping.curve = PressureCurve::from_points(&points);
    }
    mapping
}

fn decode_state(value: &Map<String, Value>) -> BrushState {
    let number = |key: &str| value.get(key).and_then(Value::as_f64);
    let mut settings = BrushSettings::default();
    if let Some(size) = number("size") {
        settings.size = size.clamp(1., 1000.);
    }
    if let Some(hardness) = number("hardness") {
        settings.hardness = hardness.clamp(0., 1.) as f32;
    }
    if let Some(opacity) = number("opacity") {
        settings.opacity = opacity.clamp(0., 1.) as f32;
    }
    if let Some(flow) = number("flow") {
        settings.flow = flow.clamp(0., 1.) as f32;
    }
    if let Some(spacing) = number("spacing") {
        settings.spacing = spacing.clamp(0.01, 2.);
    }
    if let Some(anti_aliasing) = value
        .get("anti_aliasing")
        .and_then(Value::as_str)
        .and_then(|name| AntiAliasing::ALL.into_iter().find(|level| anti_aliasing_name(*level) == name))
    {
        settings.anti_aliasing = anti_aliasing;
    }
    settings.size_pressure = decode_mapping(value.get("size_pressure"), PressureMapping::default());
    settings.flow_pressure = decode_mapping(value.get("flow_pressure"), PressureMapping::default());
    settings.opacity_pressure = decode_mapping(value.get("opacity_pressure"), PressureMapping::OFF);
    let mut stabiliser = StabiliserSettings::default();
    if let Some(amount) = number("stabiliser") {
        stabiliser.amount = amount.clamp(0., 100.) as u8;
    }
    if let Some(catch_up) = value.get("catch_up").and_then(Value::as_bool) {
        stabiliser.catch_up = catch_up;
    }
    BrushState { settings, stabiliser }
}

fn decode(value: &Value) -> Option<BrushPreset> {
    let value: &Map<String, Value> = value.as_object()?;
    let name = value.get("name")?.as_str()?.to_string();
    let current = decode_state(value);
    let reset = value
        .get("reset")
        .and_then(Value::as_object)
        .map_or(current, decode_state);
    Some(BrushPreset {
        id: value
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .map_or_else(new_id, str::to_string),
        name,
        current,
        reset,
        modified_at: value.get("modified_at").and_then(Value::as_u64).unwrap_or_else(now),
        deleted: value.get("deleted").and_then(Value::as_bool).unwrap_or(false),
    })
}

fn read() -> (PresetList, PresetList, u64) {
    let Some(path) = presets_path() else {
        return (Default::default(), Default::default(), FORMAT_VERSION);
    };
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return (Default::default(), Default::default(), FORMAT_VERSION);
        }
        Err(error) => {
            eprintln!("{}: {error}", path.display());
            return (Default::default(), Default::default(), FORMAT_VERSION);
        }
    };
    let value: Value = match serde_json::from_str(&text) {
        Ok(value) => value,
        Err(error) => {
            eprintln!("{}: {error}", path.display());
            return (Default::default(), Default::default(), FORMAT_VERSION);
        }
    };
    let version = value.get("version").and_then(Value::as_u64).unwrap_or(1);
    let list = |key: &str| PresetList {
        presets: value
            .get(key)
            .and_then(Value::as_array)
            .map(|presets| presets.iter().filter_map(decode).collect())
            .unwrap_or_default(),
        selected: value
            .get("selected")
            .and_then(|selected| selected.get(key))
            .and_then(Value::as_str)
            .map(str::to_string),
    };
    (list("brush"), list("eraser"), version)
}

pub fn flush(cx: &mut App) {
    let Some(this) = cx.try_global::<BrushPresets>() else {
        return;
    };
    if !this.dirty {
        return;
    }
    let this = cx.global_mut::<BrushPresets>();
    this.save_task = None;
    if let Some(job) = this.snapshot() {
        job.write();
    }
}

pub fn init(cx: &mut App) {
    let first = !cx.has_global::<BrushPresets>();
    let generation = cx.try_global::<BrushPresets>().map_or(0, |this| this.generation);
    let (mut brush, mut eraser, version) = read();
    let created = brush.ensure("default-brush", "Brush") | eraser.ensure("default-eraser", "Eraser");
    let states = [
        (ToolKind::Brush, brush.selected().map(|preset| preset.current)),
        (ToolKind::Eraser, eraser.selected().map(|preset| preset.current)),
    ];
    cx.set_global(BrushPresets {
        brush,
        eraser,
        generation,
        dirty: false,
        save_task: None,
    });
    for (tool, state) in states {
        if let Some(state) = state {
            apply(tool, state, cx);
        }
    }
    if created || version < FORMAT_VERSION {
        BrushPresets::schedule_save(cx);
    }
    if !first {
        return;
    }
    cx.observe_global::<ToolManager>(BrushPresets::capture).detach();
    cx.on_app_quit(|cx| {
        let this = cx.global_mut::<BrushPresets>();
        let job = if this.dirty { this.snapshot() } else { None };
        async move {
            if let Some(job) = job {
                job.write();
            }
        }
    })
    .detach();
}
