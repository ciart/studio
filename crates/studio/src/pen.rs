use std::{io::ErrorKind, path::PathBuf};

use gpui::{App, Global};
use serde_json::{Value, json};
use studio_core::brush::pressure::{CurvePoint, PressureCurve};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SqueezeAction {
    #[default]
    Eraser,
    Transparent,
}

impl SqueezeAction {
    pub const ALL: [Self; 2] = [Self::Eraser, Self::Transparent];

    pub fn label(self) -> &'static str {
        match self {
            Self::Eraser => "지우개 전환",
            Self::Transparent => "투명색 전환",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::Eraser => "eraser",
            Self::Transparent => "transparent",
        }
    }

    fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|action| action.key() == key)
    }
}

pub struct PenSettings {
    calibration: PressureCurve,
    estimates: bool,
    squeeze: SqueezeAction,
    live: Option<f32>,
}

impl Global for PenSettings {}

impl PenSettings {
    pub fn calibration(&self) -> PressureCurve {
        self.calibration
    }

    pub fn calibrate(&self, raw: f32) -> f32 {
        self.calibration.evaluate(raw)
    }

    pub fn live(&self) -> Option<f32> {
        self.live
    }

    pub fn estimates(&self) -> bool {
        self.estimates
    }

    pub fn set_calibration(curve: PressureCurve, persist: bool, cx: &mut App) {
        if cx.global::<Self>().calibration != curve {
            cx.global_mut::<Self>().calibration = curve;
        }
        if persist {
            save(cx.global::<Self>());
        }
    }

    pub fn set_estimates(enabled: bool, cx: &mut App) {
        if cx.global::<Self>().estimates != enabled {
            cx.global_mut::<Self>().estimates = enabled;
            save(cx.global::<Self>());
        }
    }

    pub fn squeeze(&self) -> SqueezeAction {
        self.squeeze
    }

    pub fn set_squeeze(action: SqueezeAction, cx: &mut App) {
        if cx.global::<Self>().squeeze != action {
            cx.global_mut::<Self>().squeeze = action;
            save(cx.global::<Self>());
        }
    }

    pub fn set_live(raw: Option<f32>, cx: &mut App) {
        if cx.global::<Self>().live != raw {
            cx.global_mut::<Self>().live = raw;
        }
    }
}

fn pen_path() -> Option<PathBuf> {
    dirs::config_dir().map(|dir| dir.join("Ciart Studio").join("pen.json"))
}

fn load() -> (PressureCurve, bool, SqueezeAction) {
    let fallback = (PressureCurve::LINEAR, true, SqueezeAction::default());
    let Some(path) = pen_path() else {
        return fallback;
    };
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => return fallback,
        Err(error) => {
            eprintln!("{}: {error}", path.display());
            return fallback;
        }
    };
    let value = serde_json::from_str::<Value>(&text).ok();
    let estimates = value
        .as_ref()
        .and_then(|value| value.get("pressure_estimate")?.as_bool())
        .unwrap_or(true);
    let squeeze = value
        .as_ref()
        .and_then(|value| SqueezeAction::from_key(value.get("squeeze")?.as_str()?))
        .unwrap_or_default();
    let points = value.and_then(|value| {
        value
            .get("calibration")?
            .as_array()?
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
    let curve = match points {
        Some(points) if points.len() >= 2 => PressureCurve::from_points(&points),
        _ => {
            eprintln!("{}: expected {{\"calibration\": [[x, y], ...]}}", path.display());
            PressureCurve::LINEAR
        }
    };
    (curve, estimates, squeeze)
}

fn round(value: f32) -> f64 {
    (value as f64 * 1000.).round() / 1000.
}

fn save(settings: &PenSettings) {
    let Some(path) = pen_path() else {
        return;
    };
    let points: Vec<Value> = settings
        .calibration
        .points()
        .iter()
        .map(|point| json!([round(point.x), round(point.y)]))
        .collect();
    let text = match serde_json::to_string_pretty(&json!({
        "calibration": points,
        "pressure_estimate": settings.estimates,
        "squeeze": settings.squeeze.key(),
    })) {
        Ok(text) => text,
        Err(error) => {
            eprintln!("pen.json: {error}");
            return;
        }
    };
    let result = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|_| std::fs::write(&path, text));
    if let Err(error) = result {
        eprintln!("{}: {error}", path.display());
    }
}

pub fn init(cx: &mut App) {
    let (calibration, estimates, squeeze) = load();
    cx.set_global(PenSettings {
        calibration,
        estimates,
        squeeze,
        live: None,
    });
}
