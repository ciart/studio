use std::{
    io::{ErrorKind, Write as _},
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use gpui::{App, Global, Rgba, Task};
use image::{Rgba as Pixel, RgbaImage};
use serde_json::{Value, json};
use studio_core::color_space::ColorSpace;

use crate::{
    color_profile,
    documents::DocumentManager,
    tools::{Hsva, ToolManager},
};

const FORMAT_VERSION: u64 = 1;
const SAVE_DELAY: Duration = Duration::from_millis(400);
const DEFAULT_ID: &str = "default-palette";
const DEFAULT_NAME: &str = "Palette";

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Swatch {
    pub color: Hsva,
    pub space: ColorSpace,
}

impl Swatch {
    pub fn current(cx: &App) -> Self {
        Self {
            color: cx.global::<ToolManager>().editing_color(),
            space: active_space(cx),
        }
    }

    pub fn same(&self, other: &Self) -> bool {
        self.space == other.space && self.color.bgra8() == other.color.bgra8()
    }

    pub fn in_space(self, space: ColorSpace) -> Hsva {
        if space == self.space {
            return self.color;
        }
        let bytes = self.color.bgra8();
        let mut image = RgbaImage::from_pixel(1, 1, Pixel([bytes.r, bytes.g, bytes.b, 255]));
        color_profile::convert(&mut image, self.space, space);
        let Pixel([r, g, b, _]) = *image.get_pixel(0, 0);
        Hsva::from_rgb([r, g, b].map(|value| value as f32 / 255.), self.color)
    }

    pub fn fill(self) -> Rgba {
        let [r, g, b] = self.color.rgb();
        Rgba { r, g, b, a: 1. }
    }

    pub fn apply(self, cx: &mut App) {
        let color = self.in_space(active_space(cx));
        cx.global_mut::<ToolManager>().set_editing_color(color);
    }

    pub fn encode(&self) -> Value {
        let color = self.color;
        json!({
            "space": self.space,
            "hsv": [round(color.h.rem_euclid(360.)), round(color.s), round(color.v)],
            "rgb": color.rgb().map(round),
            "alpha": round(color.a),
        })
    }

    pub fn decode(value: &Value) -> Option<Self> {
        let space = value
            .get("space")
            .and_then(|space| serde_json::from_value::<ColorSpace>(space.clone()).ok())
            .unwrap_or_default();
        let triple = |key: &str| -> Option<[f32; 3]> {
            let values = value.get(key)?.as_array()?;
            Some([
                values.first()?.as_f64()? as f32,
                values.get(1)?.as_f64()? as f32,
                values.get(2)?.as_f64()? as f32,
            ])
        };
        let alpha = value.get("alpha").and_then(Value::as_f64).unwrap_or(1.).clamp(0., 1.) as f32;
        let color = if let Some([h, s, v]) = triple("hsv") {
            Hsva {
                h: h.rem_euclid(360.),
                s: s.clamp(0., 1.),
                v: v.clamp(0., 1.),
                a: alpha,
            }
        } else {
            let rgb = triple("rgb")?.map(|value| value.clamp(0., 1.));
            Hsva::from_rgb(rgb, Hsva { a: alpha, ..Hsva::BLACK })
        };
        Some(Self { color, space })
    }
}

pub fn active_space(cx: &App) -> ColorSpace {
    cx.global::<DocumentManager>()
        .active()
        .map_or(ColorSpace::Srgb, |document| document.read(cx).color_space())
}

#[derive(Clone, PartialEq)]
pub struct Palette {
    pub id: String,
    pub name: String,
    pub colors: Vec<Swatch>,
    pub modified_at: u64,
    pub deleted: bool,
}

impl Palette {
    fn new(name: String) -> Self {
        Self {
            id: new_id(),
            name,
            colors: Vec::new(),
            modified_at: now(),
            deleted: false,
        }
    }

    fn default_palette() -> Self {
        let srgb = |h: f32, s: f32, v: f32| Swatch {
            color: Hsva { h, s, v, a: 1. },
            space: ColorSpace::Srgb,
        };
        Self {
            id: DEFAULT_ID.to_string(),
            name: DEFAULT_NAME.to_string(),
            colors: vec![
                srgb(0., 0., 0.),
                srgb(0., 0., 0.5),
                srgb(0., 0., 1.),
                srgb(0., 1., 1.),
                srgb(30., 1., 1.),
                srgb(60., 1., 1.),
                srgb(120., 1., 0.8),
                srgb(210., 1., 1.),
                srgb(270., 0.8, 0.9),
            ],
            modified_at: 0,
            deleted: false,
        }
    }

    fn touch(&mut self) {
        self.modified_at = now();
    }

    fn encode(&self) -> Value {
        json!({
            "id": self.id,
            "name": self.name,
            "modified_at": self.modified_at,
            "deleted": self.deleted,
            "colors": self.colors.iter().map(Swatch::encode).collect::<Vec<_>>(),
        })
    }

    fn decode(value: &Value) -> Option<Self> {
        let name = value.get("name")?.as_str()?.to_string();
        Some(Self {
            id: value
                .get("id")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
                .map_or_else(new_id, str::to_string),
            name,
            colors: value
                .get("colors")
                .and_then(Value::as_array)
                .map(|colors| colors.iter().filter_map(Swatch::decode).collect())
                .unwrap_or_default(),
            modified_at: value.get("modified_at").and_then(Value::as_u64).unwrap_or_else(now),
            deleted: value.get("deleted").and_then(Value::as_bool).unwrap_or(false),
        })
    }
}

pub struct Palettes {
    palettes: Vec<Palette>,
    selected: Option<String>,
    generation: u64,
    dirty: bool,
    save_task: Option<Task<()>>,
}

impl Global for Palettes {}

impl Palettes {
    pub fn palettes(&self) -> impl Iterator<Item = &Palette> {
        self.palettes.iter().filter(|palette| !palette.deleted)
    }

    pub fn selected(&self) -> Option<&Palette> {
        let id = self.selected.as_deref()?;
        self.palettes().find(|palette| palette.id == id)
    }

    fn selected_mut(&mut self) -> Option<&mut Palette> {
        let id = self.selected.as_deref()?;
        self.palettes
            .iter_mut()
            .find(|palette| palette.id == id && !palette.deleted)
    }

    fn ensure(&mut self) -> bool {
        let mut changed = false;
        if self.palettes().next().is_none() {
            self.palettes.retain(|palette| palette.id != DEFAULT_ID);
            self.palettes.push(Palette::default_palette());
            changed = true;
        }
        if self.selected().is_none() {
            let first = self.palettes().next().map(|palette| palette.id.clone());
            self.selected = first;
            changed = true;
        }
        changed
    }

    pub fn default_name(&self) -> String {
        (1..)
            .map(|index| format!("Palette {index}"))
            .find(|name| !self.palettes().any(|palette| palette.name == *name))
            .unwrap_or_default()
    }

    pub fn create(name: String, cx: &mut App) -> String {
        let palette = Palette::new(name);
        let id = palette.id.clone();
        let this = cx.global_mut::<Self>();
        this.selected = Some(id.clone());
        this.palettes.push(palette);
        Self::schedule_save(cx);
        id
    }

    pub fn select(id: &str, cx: &mut App) {
        let this = cx.global_mut::<Self>();
        if this.palettes().any(|palette| palette.id == id) {
            this.selected = Some(id.to_string());
            Self::schedule_save(cx);
        }
    }

    pub fn rename(id: &str, name: String, cx: &mut App) {
        let this = cx.global_mut::<Self>();
        let Some(palette) = this
            .palettes
            .iter_mut()
            .find(|palette| palette.id == id && !palette.deleted)
        else {
            return;
        };
        if palette.name == name {
            return;
        }
        palette.name = name;
        palette.touch();
        Self::schedule_save(cx);
    }

    pub fn delete(id: &str, cx: &mut App) {
        let this = cx.global_mut::<Self>();
        if this.palettes().count() <= 1 {
            return;
        }
        let Some(index) = this
            .palettes
            .iter()
            .position(|palette| palette.id == id && !palette.deleted)
        else {
            return;
        };
        this.palettes[index].deleted = true;
        this.palettes[index].colors.clear();
        this.palettes[index].touch();
        if this.selected.as_deref() == Some(id) {
            this.selected = this.palettes[index + 1..]
                .iter()
                .chain(this.palettes[..index].iter().rev())
                .find(|palette| !palette.deleted)
                .map(|palette| palette.id.clone());
        }
        Self::schedule_save(cx);
    }

    pub fn insert_color(swatch: Swatch, at: Option<usize>, cx: &mut App) {
        let Some(palette) = cx.global_mut::<Self>().selected_mut() else {
            return;
        };
        let at = at.map_or(palette.colors.len(), |at| at.min(palette.colors.len()));
        palette.colors.insert(at, swatch);
        palette.touch();
        Self::schedule_save(cx);
    }

    pub fn remove_color(index: usize, cx: &mut App) {
        let Some(palette) = cx.global_mut::<Self>().selected_mut() else {
            return;
        };
        if index >= palette.colors.len() {
            return;
        }
        palette.colors.remove(index);
        palette.touch();
        Self::schedule_save(cx);
    }

    pub fn move_color(from: usize, to: usize, cx: &mut App) {
        let Some(palette) = cx.global_mut::<Self>().selected_mut() else {
            return;
        };
        if from >= palette.colors.len() {
            return;
        }
        let to = to.min(palette.colors.len() - 1);
        if from == to {
            return;
        }
        let swatch = palette.colors.remove(from);
        palette.colors.insert(to, swatch);
        palette.touch();
        Self::schedule_save(cx);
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
        let path = palettes_path()?;
        self.dirty = false;
        self.generation += 1;
        let value = json!({
            "version": FORMAT_VERSION,
            "palettes": self.palettes.iter().map(Palette::encode).collect::<Vec<_>>(),
            "selected": self.selected,
        });
        SaveJob::new(path, &value, self.generation, &WRITTEN)
    }
}

pub(crate) struct SaveJob {
    path: PathBuf,
    text: String,
    generation: u64,
    written: &'static Mutex<u64>,
}

static WRITTEN: Mutex<u64> = Mutex::new(0);

impl SaveJob {
    pub(crate) fn new(
        path: PathBuf,
        value: &Value,
        generation: u64,
        written: &'static Mutex<u64>,
    ) -> Option<Self> {
        match serde_json::to_string_pretty(value) {
            Ok(text) => Some(Self {
                path,
                text,
                generation,
                written,
            }),
            Err(error) => {
                eprintln!("{}: {error}", path.display());
                None
            }
        }
    }

    pub(crate) fn write(self) {
        let mut written = self.written.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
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

pub(crate) fn read_json(path: &Path) -> Option<Value> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => return None,
        Err(error) => {
            eprintln!("{}: {error}", path.display());
            return None;
        }
    };
    match serde_json::from_str(&text) {
        Ok(value) => Some(value),
        Err(error) => {
            eprintln!("{}: {error}", path.display());
            None
        }
    }
}

pub(crate) fn config_path(file: &str) -> Option<PathBuf> {
    dirs::config_dir().map(|dir| dir.join("Ciart Studio").join(file))
}

fn palettes_path() -> Option<PathBuf> {
    config_path("palettes.json")
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_millis() as u64)
}

fn new_id() -> String {
    format!("{:032x}", rand::random::<u128>())
}

fn round(value: f32) -> f64 {
    (value as f64 * 10000.).round() / 10000.
}

fn read() -> (Vec<Palette>, Option<String>, u64) {
    let Some(value) = palettes_path().and_then(|path| read_json(&path)) else {
        return (Vec::new(), None, FORMAT_VERSION);
    };
    let palettes = value
        .get("palettes")
        .and_then(Value::as_array)
        .map(|palettes| palettes.iter().filter_map(Palette::decode).collect())
        .unwrap_or_default();
    let selected = value.get("selected").and_then(Value::as_str).map(str::to_string);
    let version = value.get("version").and_then(Value::as_u64).unwrap_or(FORMAT_VERSION);
    (palettes, selected, version)
}

pub fn flush(cx: &mut App) {
    let Some(this) = cx.try_global::<Palettes>() else {
        return;
    };
    if !this.dirty {
        return;
    }
    let this = cx.global_mut::<Palettes>();
    this.save_task = None;
    if let Some(job) = this.snapshot() {
        job.write();
    }
}

pub fn init(cx: &mut App) {
    let first = !cx.has_global::<Palettes>();
    let generation = cx.try_global::<Palettes>().map_or(0, |this| this.generation);
    let (palettes, selected, version) = read();
    let mut this = Palettes {
        palettes,
        selected,
        generation,
        dirty: false,
        save_task: None,
    };
    let created = this.ensure();
    cx.set_global(this);
    if created || version < FORMAT_VERSION {
        Palettes::schedule_save(cx);
    }
    if !first {
        return;
    }
    cx.on_app_quit(|cx| {
        let this = cx.global_mut::<Palettes>();
        let job = if this.dirty { this.snapshot() } else { None };
        async move {
            if let Some(job) = job {
                job.write();
            }
        }
    })
    .detach();
}
