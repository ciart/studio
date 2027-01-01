use std::{
    io::ErrorKind,
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

use gpui::{App, Global};
use serde_json::{Value, json};
use studio_core::color_space::ColorSpace;

use crate::unit::Unit;

const FORMAT_VERSION: u64 = 1;

#[derive(Clone, Copy, PartialEq)]
pub struct DocumentSetup {
    pub width: f64,
    pub height: f64,
    pub unit: Unit,
    pub ppi: f64,
}

pub struct BuiltinPreset {
    pub category: &'static str,
    pub name: &'static str,
    pub setup: DocumentSetup,
}

const fn builtin(category: &'static str, name: &'static str, width: f64, height: f64, unit: Unit, ppi: f64) -> BuiltinPreset {
    BuiltinPreset {
        category,
        name,
        setup: DocumentSetup {
            width,
            height,
            unit,
            ppi,
        },
    }
}

pub const BUILTIN: &[BuiltinPreset] = &[
    builtin("Paper", "A4", 210., 297., Unit::Millimetre, 300.),
    builtin("Paper", "A5", 148., 210., Unit::Millimetre, 300.),
    builtin("Paper", "A3", 297., 420., Unit::Millimetre, 300.),
    builtin("Paper", "B5", 182., 257., Unit::Millimetre, 300.),
    builtin("Paper", "Letter", 8.5, 11., Unit::Inch, 300.),
    builtin("Paper", "Postcard", 100., 148., Unit::Millimetre, 300.),
    builtin("Screen", "HD", 1280., 720., Unit::Pixel, 72.),
    builtin("Screen", "Full HD", 1920., 1080., Unit::Pixel, 72.),
    builtin("Screen", "QHD", 2560., 1440., Unit::Pixel, 72.),
    builtin("Screen", "4K UHD", 3840., 2160., Unit::Pixel, 72.),
    builtin("Screen", "Phone Wallpaper", 1290., 2796., Unit::Pixel, 72.),
    builtin("Social", "Square Post", 1080., 1080., Unit::Pixel, 72.),
    builtin("Social", "Portrait Post", 1080., 1350., Unit::Pixel, 72.),
    builtin("Social", "Story", 1080., 1920., Unit::Pixel, 72.),
    builtin("Social", "Landscape Post", 1600., 900., Unit::Pixel, 72.),
    builtin("Social", "Video Thumbnail", 1280., 720., Unit::Pixel, 72.),
    builtin("Webtoon", "Webtoon Page", 690., 5000., Unit::Pixel, 72.),
    builtin("Webtoon", "Webtoon Page 2x", 1380., 10000., Unit::Pixel, 72.),
    builtin("Comic", "Manga Page B5", 182., 257., Unit::Millimetre, 600.),
];

#[derive(Clone, PartialEq)]
pub struct DocumentPreset {
    pub id: String,
    pub name: String,
    pub setup: DocumentSetup,
    pub color_space: ColorSpace,
    pub modified: u64,
    pub deleted: bool,
}

pub struct DocumentPresets {
    presets: Vec<DocumentPreset>,
}

impl Global for DocumentPresets {}

impl DocumentPresets {
    pub fn visible(&self) -> impl Iterator<Item = &DocumentPreset> {
        self.presets.iter().filter(|preset| !preset.deleted)
    }

    pub fn get(&self, id: &str) -> Option<&DocumentPreset> {
        self.visible().find(|preset| preset.id == id)
    }

    pub fn default_name(&self) -> String {
        (1..)
            .map(|index| format!("Preset {index}"))
            .find(|name| !self.visible().any(|preset| preset.name == *name))
            .unwrap_or_default()
    }

    pub fn save(name: String, setup: DocumentSetup, color_space: ColorSpace, cx: &mut App) -> String {
        let this = cx.global_mut::<Self>();
        let modified = now();
        let id = match this.presets.iter_mut().find(|preset| !preset.deleted && preset.name == name) {
            Some(preset) => {
                preset.setup = setup;
                preset.color_space = color_space;
                preset.modified = modified;
                preset.id.clone()
            }
            None => {
                let id = new_id();
                this.presets.push(DocumentPreset {
                    id: id.clone(),
                    name,
                    setup,
                    color_space,
                    modified,
                    deleted: false,
                });
                id
            }
        };
        this.write();
        id
    }

    pub fn delete(id: &str, cx: &mut App) {
        let this = cx.global_mut::<Self>();
        let Some(preset) = this.presets.iter_mut().find(|preset| preset.id == id && !preset.deleted) else {
            return;
        };
        preset.deleted = true;
        preset.modified = now();
        this.write();
    }

    fn write(&self) {
        let Some(path) = presets_path() else {
            return;
        };
        let value = json!({
            "version": FORMAT_VERSION,
            "presets": self.presets.iter().map(encode).collect::<Vec<_>>(),
        });
        let text = match serde_json::to_string_pretty(&value) {
            Ok(text) => text,
            Err(error) => {
                eprintln!("document_presets.json: {error}");
                return;
            }
        };
        let temporary = path.with_extension("json.tmp");
        let result = path
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|_| std::fs::write(&temporary, text))
            .and_then(|_| std::fs::rename(&temporary, &path));
        if let Err(error) = result {
            eprintln!("{}: {error}", path.display());
        }
    }
}

fn presets_path() -> Option<PathBuf> {
    dirs::config_dir().map(|dir| dir.join("Ciart Studio").join("document_presets.json"))
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as u64)
}

fn new_id() -> String {
    format!("{:032x}", rand::random::<u128>())
}

fn round(value: f64) -> f64 {
    (value * 1000.).round() / 1000.
}

fn encode(preset: &DocumentPreset) -> Value {
    let mut value = json!({
        "id": preset.id,
        "name": preset.name,
        "width": round(preset.setup.width),
        "height": round(preset.setup.height),
        "unit": preset.setup.unit.label(),
        "ppi": round(preset.setup.ppi),
        "color_space": preset.color_space,
        "modified": preset.modified,
    });
    if preset.deleted {
        value["deleted"] = Value::Bool(true);
    }
    value
}

fn decode(value: &Value) -> Option<DocumentPreset> {
    let number = |key: &str| value.get(key).and_then(Value::as_f64).filter(|number| number.is_finite() && *number > 0.);
    Some(DocumentPreset {
        id: value.get("id")?.as_str()?.to_string(),
        name: value.get("name")?.as_str()?.to_string(),
        setup: DocumentSetup {
            width: number("width")?,
            height: number("height")?,
            unit: value
                .get("unit")
                .and_then(Value::as_str)
                .and_then(Unit::from_label)
                .unwrap_or_default(),
            ppi: number("ppi").unwrap_or(studio_core::document::DEFAULT_PPI),
        },
        color_space: value
            .get("color_space")
            .and_then(|color_space| serde_json::from_value(color_space.clone()).ok())
            .unwrap_or_default(),
        modified: value.get("modified").and_then(Value::as_u64).unwrap_or(0),
        deleted: value.get("deleted").and_then(Value::as_bool).unwrap_or(false),
    })
}

fn read() -> Vec<DocumentPreset> {
    let Some(path) = presets_path() else {
        return Vec::new();
    };
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => return Vec::new(),
        Err(error) => {
            eprintln!("{}: {error}", path.display());
            return Vec::new();
        }
    };
    let value: Value = match serde_json::from_str(&text) {
        Ok(value) => value,
        Err(error) => {
            eprintln!("{}: {error}", path.display());
            return Vec::new();
        }
    };
    value
        .get("presets")
        .and_then(Value::as_array)
        .map(|presets| presets.iter().filter_map(decode).collect())
        .unwrap_or_default()
}

pub fn init(cx: &mut App) {
    cx.set_global(DocumentPresets { presets: read() });
}
