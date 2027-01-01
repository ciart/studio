use studio_core::layer::{
    adjustment::GradientStop,
    blend::BlendMode,
    effects::{
        Effect, EffectKind, GlowSource, GradientFill, GradientStyle, Glow, LayerEffects, OpacityStop, Shadow, Stroke,
        StrokePosition,
    },
};
use studio_psd::descriptor::{Descriptor, Value, descriptor_block};

use super::paint;

pub struct Converted {
    pub effects: LayerEffects,
    pub missing: Vec<&'static str>,
}

fn number(descriptor: &Descriptor, key: &[u8]) -> Option<f64> {
    match descriptor.get(key)? {
        Value::Double(value) => Some(*value),
        Value::UnitFloat { value, .. } => Some(*value),
        Value::Integer(value) => Some(*value as f64),
        Value::LargeInteger(value) => Some(*value as f64),
        _ => None,
    }
    .filter(|value| value.is_finite())
}

fn boolean(descriptor: &Descriptor, key: &[u8]) -> Option<bool> {
    match descriptor.get(key)? {
        Value::Boolean(value) => Some(*value),
        _ => None,
    }
}

fn enumerated<'d>(descriptor: &'d Descriptor, key: &[u8]) -> Option<&'d [u8]> {
    match descriptor.get(key)? {
        Value::Enumerated { value, .. } => Some(value),
        _ => None,
    }
}

fn percent(descriptor: &Descriptor, key: &[u8], default: f64) -> u8 {
    (number(descriptor, key).unwrap_or(default).clamp(0., 100.) * 2.55).round() as u8
}

fn pixels(descriptor: &Descriptor, key: &[u8], default: f64, max: f64) -> u16 {
    number(descriptor, key).unwrap_or(default).clamp(0., max).round() as u16
}

fn rgb(descriptor: &Descriptor) -> [u8; 3] {
    let color = match descriptor.get(b"Clr ") {
        Some(Value::Descriptor(color)) => paint::color(color),
        _ => None,
    }
    .unwrap_or([0.; 3]);
    color.map(|value| (value.clamp(0., 1.) * 255.).round() as u8)
}

fn blend_mode(descriptor: &Descriptor) -> Option<BlendMode> {
    Some(match enumerated(descriptor, b"Md  ").unwrap_or(b"Nrml") {
        b"Nrml" | b"normal" => BlendMode::Normal,
        b"Dslv" | b"dissolve" => BlendMode::Dissolve,
        b"Drkn" | b"darken" => BlendMode::Darken,
        b"Mltp" | b"multiply" => BlendMode::Multiply,
        b"CBrn" | b"colorBurn" => BlendMode::ColorBurn,
        b"linearBurn" => BlendMode::LinearBurn,
        b"darkerColor" => BlendMode::DarkerColor,
        b"Lghn" | b"lighten" => BlendMode::Lighten,
        b"Scrn" | b"screen" => BlendMode::Screen,
        b"CDdg" | b"colorDodge" => BlendMode::ColorDodge,
        b"linearDodge" => BlendMode::LinearDodge,
        b"lighterColor" => BlendMode::LighterColor,
        b"Ovrl" | b"overlay" => BlendMode::Overlay,
        b"SftL" | b"softLight" => BlendMode::SoftLight,
        b"HrdL" | b"hardLight" => BlendMode::HardLight,
        b"vividLight" => BlendMode::VividLight,
        b"linearLight" => BlendMode::LinearLight,
        b"pinLight" => BlendMode::PinLight,
        b"hardMix" => BlendMode::HardMix,
        b"Dfrn" | b"difference" => BlendMode::Difference,
        b"Xclu" | b"exclusion" => BlendMode::Exclusion,
        b"blendSubtraction" | b"subtract" => BlendMode::Subtract,
        b"blendDivide" | b"divide" => BlendMode::Divide,
        b"H   " | b"hue" => BlendMode::Hue,
        b"Strt" | b"saturation" => BlendMode::Saturation,
        b"Clr " | b"color" => BlendMode::Color,
        b"Lmns" | b"luminosity" => BlendMode::Luminosity,
        _ => return None,
    })
}

fn entries<'d>(root: &'d Descriptor, single: &[u8], multi: &[u8]) -> Vec<&'d Descriptor> {
    match root.get(multi) {
        Some(Value::List(items)) => items
            .iter()
            .filter_map(|item| match item {
                Value::Descriptor(descriptor) => Some(descriptor),
                _ => None,
            })
            .collect(),
        _ => match root.get(single) {
            Some(Value::Descriptor(descriptor)) => vec![descriptor],
            _ => Vec::new(),
        },
    }
}

fn is_present(descriptor: &Descriptor) -> bool {
    boolean(descriptor, b"present").unwrap_or(true)
}

fn shadow(descriptor: &Descriptor, global_angle: f64) -> Shadow {
    let angle = if boolean(descriptor, b"uglg").unwrap_or(false) {
        global_angle
    } else {
        number(descriptor, b"lagl").unwrap_or(global_angle)
    };
    Shadow {
        color: rgb(descriptor),
        angle: (angle.round() as i64).rem_euclid(360).try_into().unwrap_or(0),
        distance: pixels(descriptor, b"Dstn", 5., 30000.),
        spread: number(descriptor, b"Ckmt").unwrap_or(0.).clamp(0., 100.).round() as u8,
        size: pixels(descriptor, b"blur", 5., 250.),
        knocks_out: boolean(descriptor, b"layerConceals").unwrap_or(true),
    }
}

fn gradient(descriptor: &Descriptor, layer: Option<[i32; 4]>) -> Option<GradientFill> {
    let Value::Descriptor(gradient) = descriptor.get(b"Grad")? else {
        return None;
    };
    if enumerated(gradient, b"GrdF").is_some_and(|form| form != b"CstS") {
        return None;
    }
    let list = |key: &[u8]| -> Vec<&Descriptor> {
        match gradient.get(key) {
            Some(Value::List(items)) => items
                .iter()
                .filter_map(|item| match item {
                    Value::Descriptor(stop) => Some(stop),
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        }
    };
    let location = |stop: &Descriptor| number(stop, b"Lctn").unwrap_or(0.).clamp(0., 4096.).round() as u16;
    let midpoint = |stop: &Descriptor| number(stop, b"Mdpn").unwrap_or(50.).clamp(0., 100.).round() as u8;
    let stops: Vec<GradientStop> = list(b"Clrs")
        .into_iter()
        .map(|stop| GradientStop {
            location: location(stop),
            midpoint: midpoint(stop),
            color: match enumerated(stop, b"Type") {
                Some(b"BckC") if stop.get(b"Clr ").is_none() => [255; 3],
                _ => rgb(stop),
            },
        })
        .collect();
    if stops.is_empty() {
        return None;
    }
    let opacity_stops = list(b"Trns")
        .into_iter()
        .map(|stop| OpacityStop {
            location: location(stop),
            midpoint: midpoint(stop),
            opacity: percent(stop, b"Opct", 100.),
        })
        .collect();
    let style = match enumerated(descriptor, b"Type").unwrap_or(b"Lnr ") {
        b"Rdl " => GradientStyle::Radial,
        b"Angl" => GradientStyle::Angle,
        b"Rflc" => GradientStyle::Reflected,
        b"Dmnd" => GradientStyle::Diamond,
        _ => GradientStyle::Linear,
    };
    let (right, down) = match descriptor.get(b"Ofst") {
        Some(Value::Descriptor(offset)) => (
            number(offset, b"Hrzn").unwrap_or(0.),
            number(offset, b"Vrtc").unwrap_or(0.),
        ),
        _ => (0., 0.),
    };
    let offset = |value: f64| value.clamp(-1000., 1000.).round() as i16;
    Some(GradientFill {
        stops,
        opacity_stops,
        style,
        angle: number(descriptor, b"Angl").unwrap_or(90.).clamp(-360., 360.).round() as i16,
        scale: number(descriptor, b"Scl ").unwrap_or(100.).clamp(1., 1000.).round() as u16,
        reversed: boolean(descriptor, b"Rvrs").unwrap_or(false),
        offset: [offset(right), offset(down)],
        bounds: if boolean(descriptor, b"Algn").unwrap_or(true) {
            layer
        } else {
            None
        },
    })
}

pub fn convert(data: &[u8], global_angle: f64, fill_opacity: u8, layer: Option<[i32; 4]>) -> Option<Converted> {
    let root = descriptor_block(data.get(4..)?).ok()?;
    let mut missing = Vec::new();
    let mut effects = Vec::new();
    let kinds: [(&[u8], &[u8]); 10] = [
        (b"ebbl", b"bevelEmbossMulti"),
        (b"FrFX", b"frameFXMulti"),
        (b"IrSh", b"innerShadowMulti"),
        (b"IrGl", b"innerGlowMulti"),
        (b"ChFX", b"satinMulti"),
        (b"SoFi", b"solidFillMulti"),
        (b"GrFl", b"gradientFillMulti"),
        (b"patternFill", b"patternFillMulti"),
        (b"OrGl", b"outerGlowMulti"),
        (b"DrSh", b"dropShadowMulti"),
    ];
    for (single, multi) in kinds.iter().rev() {
        for descriptor in entries(&root, single, multi).into_iter().rev() {
            if !is_present(descriptor) {
                continue;
            }
            let enabled = boolean(descriptor, b"enab").unwrap_or(true);
            let kind = match *single {
                b"DrSh" => Some(EffectKind::DropShadow(shadow(descriptor, global_angle))),
                b"OrGl" => {
                    if descriptor.get(b"Grad").is_some() && descriptor.get(b"Clr ").is_none() {
                        None
                    } else {
                        Some(EffectKind::OuterGlow(Glow {
                            color: rgb(descriptor),
                            spread: number(descriptor, b"Ckmt").unwrap_or(0.).clamp(0., 100.).round() as u8,
                            size: pixels(descriptor, b"blur", 5., 250.),
                            range: number(descriptor, b"Inpr").unwrap_or(50.).clamp(1., 100.).round() as u8,
                            ..Glow::default()
                        }))
                    }
                }
                b"IrSh" => Some(EffectKind::InnerShadow(shadow(descriptor, global_angle))),
                b"IrGl" => {
                    if descriptor.get(b"Grad").is_some() && descriptor.get(b"Clr ").is_none() {
                        None
                    } else {
                        Some(EffectKind::InnerGlow(Glow {
                            color: rgb(descriptor),
                            spread: number(descriptor, b"Ckmt").unwrap_or(0.).clamp(0., 100.).round() as u8,
                            size: pixels(descriptor, b"blur", 5., 250.),
                            range: number(descriptor, b"Inpr").unwrap_or(50.).clamp(1., 100.).round() as u8,
                            source: match enumerated(descriptor, b"glwS") {
                                Some(b"SrcC") => GlowSource::Center,
                                _ => GlowSource::Edge,
                            },
                        }))
                    }
                }
                b"SoFi" => Some(EffectKind::ColorOverlay(rgb(descriptor))),
                b"GrFl" => gradient(descriptor, layer).map(EffectKind::GradientOverlay),
                b"FrFX" => match enumerated(descriptor, b"PntT").unwrap_or(b"SClr") {
                    b"SClr" => Some(EffectKind::Stroke(Stroke {
                        color: rgb(descriptor),
                        size: pixels(descriptor, b"Sz  ", 3., 250.).max(1),
                        position: match enumerated(descriptor, b"Styl").unwrap_or(b"OutF") {
                            b"InsF" => StrokePosition::Inside,
                            b"CtrF" => StrokePosition::Center,
                            _ => StrokePosition::Outside,
                        },
                    })),
                    _ => None,
                },
                _ => None,
            };
            let Some(kind) = kind else {
                if enabled {
                    missing.push(match *single {
                        b"ebbl" => "경사와 엠보스",
                        b"ChFX" => "새틴",
                        b"patternFill" => "패턴 오버레이",
                        b"IrGl" => "그라디언트 내부 광선",
                        b"OrGl" => "그라디언트 외부 광선",
                        b"FrFX" => "그라디언트, 패턴 테두리",
                        b"GrFl" => "읽지 못한 그라디언트 오버레이",
                        _ => "알 수 없는 효과",
                    });
                }
                continue;
            };
            let Some(mode) = blend_mode(descriptor) else {
                if enabled {
                    missing.push("읽지 못한 효과 블렌드 모드");
                }
                continue;
            };
            if enabled
                && matches!(kind, EffectKind::OuterGlow(_) | EffectKind::InnerGlow(_))
                && enumerated(descriptor, b"GlwT") == Some(b"PrBL")
            {
                missing.push("정밀 광선");
            }
            effects.push(Effect {
                enabled,
                blend_mode: mode,
                opacity: percent(descriptor, b"Opct", 100.),
                kind,
            });
        }
    }
    Some(Converted {
        effects: LayerEffects {
            enabled: boolean(&root, b"masterFXSwitch").unwrap_or(true),
            fill_opacity,
            effects,
        },
        missing,
    })
}
