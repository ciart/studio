use crate::{brush::pressure::PressureCurve, space::DocumentPoint};

pub mod pressure;

#[derive(Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct PressureMapping {
    pub enabled: bool,
    pub curve: PressureCurve,
}

impl Default for PressureMapping {
    fn default() -> Self {
        Self {
            enabled: true,
            curve: PressureCurve::LINEAR,
        }
    }
}

impl PressureMapping {
    pub const OFF: Self = Self {
        enabled: false,
        curve: PressureCurve::LINEAR,
    };

    fn off() -> Self {
        Self::OFF
    }

    fn is_off(&self) -> bool {
        !self.enabled
    }

    pub fn factor(&self, pressure: f32) -> f32 {
        if !self.enabled {
            return 1.;
        }
        self.curve.evaluate(pressure)
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug, serde::Serialize, serde::Deserialize)]
pub enum AntiAliasing {
    None,
    #[default]
    Weak,
    Medium,
    Strong,
}

impl AntiAliasing {
    pub const ALL: [AntiAliasing; 4] = [
        AntiAliasing::None,
        AntiAliasing::Weak,
        AntiAliasing::Medium,
        AntiAliasing::Strong,
    ];

    fn width(self) -> f32 {
        match self {
            AntiAliasing::None => 0.,
            AntiAliasing::Weak => 1.,
            AntiAliasing::Medium => 2.,
            AntiAliasing::Strong => 3.,
        }
    }
}

#[derive(Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct BrushSettings {
    pub size: f64,
    pub hardness: f32,
    pub opacity: f32,
    pub flow: f32,
    pub spacing: f64,
    #[serde(default)]
    pub anti_aliasing: AntiAliasing,
    pub size_pressure: PressureMapping,
    pub flow_pressure: PressureMapping,
    #[serde(default = "PressureMapping::off", skip_serializing_if = "PressureMapping::is_off")]
    pub opacity_pressure: PressureMapping,
}

impl Default for BrushSettings {
    fn default() -> Self {
        Self {
            size: 12.,
            hardness: 1.,
            opacity: 1.,
            flow: 1.,
            spacing: 0.1,
            anti_aliasing: AntiAliasing::default(),
            size_pressure: PressureMapping::default(),
            flow_pressure: PressureMapping::default(),
            opacity_pressure: PressureMapping::OFF,
        }
    }
}

pub const MAX_BRUSH_SIZE: f64 = 4096.;

impl BrushSettings {
    pub fn normalized(mut self) -> Self {
        if !self.opacity_pressure.enabled {
            self.opacity_pressure = PressureMapping::OFF;
        }
        self
    }

    pub(crate) fn is_valid(&self) -> bool {
        (0. ..=MAX_BRUSH_SIZE).contains(&self.size)
            && self.spacing.is_finite()
            && self.spacing > 0.
            && self.hardness.is_finite()
            && self.opacity.is_finite()
            && self.flow.is_finite()
    }

    fn diameter(&self, pressure: f32) -> f64 {
        (self.size * self.size_pressure.factor(pressure) as f64).clamp(1., MAX_BRUSH_SIZE)
    }

    pub(crate) fn step(&self, pressure: f32) -> f64 {
        (self.diameter(pressure) * self.spacing).max(0.5)
    }

    pub(crate) fn advance(
        &self,
        stroke: &mut Stroke,
        position: DocumentPoint,
        target: f32,
        mut stamp: impl FnMut(&Dab),
    ) {
        let delta = position - stroke.last;
        let length = delta.length();
        if length > 0. {
            let mut travelled = 0.;
            while stroke.until_next <= length - travelled {
                travelled += stroke.until_next;
                let t = travelled / length;
                let pressure = stroke.pressure + (target - stroke.pressure) * t as f32;
                stamp(&self.dab(stroke.last + delta * t, pressure));
                stroke.until_next = self.step(pressure);
            }
            stroke.until_next -= length - travelled;
        }
        stroke.last = position;
        stroke.pressure = target;
    }

    pub(crate) fn dab(&self, center: DocumentPoint, pressure: f32) -> Dab {
        Dab {
            center,
            radius: (self.diameter(pressure) / 2.) as f32,
            hardness: self.hardness.clamp(0., 1.),
            alpha: (self.flow * self.flow_pressure.factor(pressure)).clamp(0., 1.),
            anti_aliasing: self.anti_aliasing,
            ceiling: (self.opacity_pressure.factor(pressure).clamp(0., 1.) * 65535.).round() as u16,
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub struct Dab {
    pub center: DocumentPoint,
    pub radius: f32,
    pub hardness: f32,
    pub alpha: f32,
    pub anti_aliasing: AntiAliasing,
    pub ceiling: u16,
}

impl Dab {
    pub(crate) fn reach(&self) -> f64 {
        (self.radius + self.anti_aliasing.width() / 2.) as f64 + 1.
    }

    pub(crate) fn coverage(&self, dx: f32, dy: f32) -> u16 {
        let distance = (dx * dx + dy * dy).sqrt();
        let width = self.anti_aliasing.width();
        let edge = if width == 0. {
            let centre = dx.abs() <= 0.5 && dy.abs() <= 0.5;
            if distance <= self.radius || centre { 1. } else { 0. }
        } else {
            ((self.radius + width / 2. - distance) / width).clamp(0., 1.)
        };
        if edge == 0. {
            return 0;
        }
        let inner = self.radius * self.hardness;
        let falloff = if distance <= inner || self.radius <= inner {
            1.
        } else {
            let t = ((self.radius - distance) / (self.radius - inner)).clamp(0., 1.);
            t * t * (3. - 2. * t)
        };
        (edge.min(falloff) * self.alpha * 65535.).round() as u16
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Stroke {
    pub(crate) last: DocumentPoint,
    pub(crate) pressure: f32,
    pub(crate) until_next: f64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        layer::LayerId,
        operation::StrokeSample,
        space::TileGridPoint,
        stroke::{StrokeBuffer, StrokeColor},
    };

    #[derive(serde::Serialize, serde::Deserialize)]
    struct OldSettings {
        size: f64,
        hardness: f32,
        opacity: f32,
        flow: f32,
        spacing: f64,
        anti_aliasing: AntiAliasing,
        size_pressure: PressureMapping,
        flow_pressure: PressureMapping,
    }

    #[test]
    fn opacity_pressure_off_keeps_the_old_layout() {
        let settings = BrushSettings::default();
        let old = OldSettings {
            size: settings.size,
            hardness: settings.hardness,
            opacity: settings.opacity,
            flow: settings.flow,
            spacing: settings.spacing,
            anti_aliasing: settings.anti_aliasing,
            size_pressure: settings.size_pressure,
            flow_pressure: settings.flow_pressure,
        };
        let new = rmp_serde::to_vec(&settings).unwrap();
        assert_eq!(new, rmp_serde::to_vec(&old).unwrap());
        let decoded: BrushSettings = rmp_serde::from_slice(&new).unwrap();
        assert!(decoded == settings);
    }

    #[test]
    fn opacity_pressure_round_trips() {
        let settings = BrushSettings {
            opacity_pressure: PressureMapping {
                enabled: true,
                curve: PressureCurve::SOFT,
            },
            ..BrushSettings::default()
        };
        let bytes = rmp_serde::to_vec(&settings).unwrap();
        let decoded: BrushSettings = rmp_serde::from_slice(&bytes).unwrap();
        assert!(decoded == settings);
        assert!(rmp_serde::from_slice::<OldSettings>(&bytes).is_err());
    }

    fn peak(settings: BrushSettings, pressure: f32) -> u16 {
        let mut buffer = StrokeBuffer::new(
            LayerId(1),
            0,
            Default::default(),
            StrokeColor::Erase,
            255,
            settings,
            None,
        );
        let samples: Vec<_> = (0..40)
            .map(|index| StrokeSample {
                position: DocumentPoint::new(20. + index as f64 * 0.5, 20.),
                pressure,
            })
            .collect();
        buffer.add_samples(&samples);
        let tile = buffer.tile(TileGridPoint::new(0, 0)).unwrap();
        tile.iter().copied().max().unwrap()
    }

    #[test]
    fn opacity_pressure_caps_the_stroke() {
        let settings = BrushSettings {
            flow: 0.3,
            size_pressure: PressureMapping::OFF,
            flow_pressure: PressureMapping::OFF,
            opacity_pressure: PressureMapping {
                enabled: true,
                curve: PressureCurve::LINEAR,
            },
            ..BrushSettings::default()
        };
        let light = peak(settings, 0.4);
        assert!(light <= (0.4 * 65535.) as u16 + 1);
        assert!(light >= (0.38 * 65535.) as u16);
        assert!(peak(settings, 1.) > 60000);
        let off = BrushSettings { opacity_pressure: PressureMapping::OFF, ..settings };
        assert!(peak(off, 0.4) > 60000);
    }
}
