use crate::{
    document::Document,
    space::DocumentPoint,
    stroke::StrokeColor,
    tool::{Tool, ToolEvent, ToolResponse, ToolSample},
};

#[derive(Clone, Copy, PartialEq)]
pub struct BrushSettings {
    pub size: f64,
    pub hardness: f32,
    pub opacity: f32,
    pub flow: f32,
    pub spacing: f64,
}

impl Default for BrushSettings {
    fn default() -> Self {
        Self {
            size: 12.,
            hardness: 1.,
            opacity: 1.,
            flow: 1.,
            spacing: 0.1,
        }
    }
}

impl BrushSettings {
    fn diameter(&self, pressure: f32) -> f64 {
        (self.size * pressure as f64).max(1.)
    }

    fn step(&self, pressure: f32) -> f64 {
        (self.diameter(pressure) * self.spacing).max(0.5)
    }

    fn advance(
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

    fn dab(&self, center: DocumentPoint, pressure: f32) -> Dab {
        Dab {
            center,
            radius: (self.diameter(pressure) / 2.) as f32,
            hardness: self.hardness.clamp(0., 1.),
            alpha: (self.flow * pressure).clamp(0., 1.),
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub struct Dab {
    pub center: DocumentPoint,
    pub radius: f32,
    pub hardness: f32,
    pub alpha: f32,
}

impl Dab {
    pub(crate) fn reach(&self) -> f64 {
        self.radius as f64 + 1.
    }

    pub(crate) fn coverage(&self, dx: f32, dy: f32) -> u16 {
        let distance = (dx * dx + dy * dy).sqrt();
        let edge = (self.radius + 0.5 - distance).clamp(0., 1.);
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
struct Stroke {
    last: DocumentPoint,
    pressure: f32,
    until_next: f64,
}

pub struct Brush {
    settings: BrushSettings,
    color: StrokeColor,
    stroke: Option<Stroke>,
}

impl Brush {
    pub fn new(settings: BrushSettings, color: StrokeColor) -> Self {
        Self {
            settings,
            color,
            stroke: None,
        }
    }

    pub fn settings(&self) -> &BrushSettings {
        &self.settings
    }

    pub fn settings_mut(&mut self) -> &mut BrushSettings {
        &mut self.settings
    }

    pub fn set_color(&mut self, color: StrokeColor) {
        self.color = color;
    }

    pub fn is_stroking(&self) -> bool {
        self.stroke.is_some()
    }

    fn begin(&mut self, sample: &ToolSample, doc: &mut Document) -> ToolResponse {
        let opacity = (self.settings.opacity.clamp(0., 1.) * 255.).round() as u8;
        if !doc.begin_stroke(self.color, opacity) {
            self.stroke = None;
            return ToolResponse::Ignored;
        }
        let pressure = pressure(sample);
        doc.stamp(&self.settings.dab(sample.position, pressure));
        self.stroke = Some(Stroke {
            last: sample.position,
            pressure,
            until_next: self.settings.step(pressure),
        });
        ToolResponse::Changed
    }

    fn extend(&mut self, sample: &ToolSample, doc: &mut Document) {
        let settings = self.settings;
        let Some(stroke) = self.stroke.as_mut() else {
            return;
        };
        settings.advance(stroke, sample.position, pressure(sample), |dab| {
            doc.stamp(dab)
        });
    }

    fn predict(&self, predicted: &[ToolSample], doc: &mut Document) {
        doc.clear_tentative();
        let Some(mut stroke) = self.stroke else {
            return;
        };
        for sample in predicted {
            self.settings
                .advance(&mut stroke, sample.position, pressure(sample), |dab| {
                    doc.stamp_tentative(dab)
                });
        }
    }
}

impl Tool for Brush {
    fn event(&mut self, event: &ToolEvent, doc: &mut Document) -> ToolResponse {
        match event {
            ToolEvent::Begin { sample, .. } => self.begin(sample, doc),
            ToolEvent::Update { samples, predicted } => {
                if self.stroke.is_none() {
                    return ToolResponse::Ignored;
                }
                for sample in samples {
                    self.extend(sample, doc);
                }
                self.predict(predicted, doc);
                ToolResponse::Changed
            }
            ToolEvent::End => {
                if self.stroke.take().is_none() {
                    return ToolResponse::Ignored;
                }
                doc.end_stroke();
                ToolResponse::Changed
            }
            ToolEvent::Cancel => {
                if self.stroke.take().is_none() {
                    return ToolResponse::Ignored;
                }
                doc.cancel_stroke();
                ToolResponse::Changed
            }
            ToolEvent::Hover(_) | ToolEvent::Leave => ToolResponse::Ignored,
        }
    }
}

fn pressure(sample: &ToolSample) -> f32 {
    sample.pressure.unwrap_or(1.).clamp(0., 1.)
}
