use std::{io::ErrorKind, path::PathBuf};

use gpui::{App, Global};
use serde_json::{Value, json};
use studio_core::brush::pressure::{CurvePoint, PressureCurve};

pub struct PenSettings {
    calibration: PressureCurve,
    estimates: bool,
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

    pub fn set_live(raw: Option<f32>, cx: &mut App) {
        if cx.global::<Self>().live != raw {
            cx.global_mut::<Self>().live = raw;
        }
    }
}

fn pen_path() -> Option<PathBuf> {
    dirs::config_dir().map(|dir| dir.join("Ciart Studio").join("pen.json"))
}

fn load() -> (PressureCurve, bool) {
    let Some(path) = pen_path() else {
        return (PressureCurve::LINEAR, true);
    };
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => return (PressureCurve::LINEAR, true),
        Err(error) => {
            eprintln!("{}: {error}", path.display());
            return (PressureCurve::LINEAR, true);
        }
    };
    let value = serde_json::from_str::<Value>(&text).ok();
    let estimates = value
        .as_ref()
        .and_then(|value| value.get("pressure_estimate")?.as_bool())
        .unwrap_or(true);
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
    (curve, estimates)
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
    let (calibration, estimates) = load();
    cx.set_global(PenSettings {
        calibration,
        estimates,
        live: None,
    });
}
