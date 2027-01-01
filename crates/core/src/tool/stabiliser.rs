use std::collections::VecDeque;

use crate::operation::StrokeSample;

pub const MAX_STABILISER: u8 = 100;

const MAX_STEPS: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StabiliserSettings {
    pub amount: u8,
    pub catch_up: bool,
}

impl Default for StabiliserSettings {
    fn default() -> Self {
        Self {
            amount: 0,
            catch_up: true,
        }
    }
}

impl StabiliserSettings {
    fn screen_radius(&self) -> f64 {
        self.amount.min(MAX_STABILISER) as f64 * 0.3
    }

    fn window(&self) -> usize {
        1 + self.amount.min(MAX_STABILISER) as usize / 8
    }
}

#[derive(Clone, Default)]
pub struct Stabiliser {
    settings: StabiliserSettings,
    anchor: Option<StrokeSample>,
    pen: Option<StrokeSample>,
    recent: VecDeque<StrokeSample>,
    radius: f64,
    pixel: f64,
}

impl Stabiliser {
    pub fn new(settings: StabiliserSettings) -> Self {
        Self {
            settings,
            ..Self::default()
        }
    }

    pub fn push(&mut self, samples: &[(StrokeSample, f64)]) -> Vec<StrokeSample> {
        if self.settings.amount == 0 {
            return samples.iter().map(|(sample, _)| *sample).collect();
        }
        let mut output = Vec::new();
        for &(sample, view_scale) in samples {
            self.pixel = 1. / view_scale.max(f64::EPSILON);
            self.radius = self.settings.screen_radius() * self.pixel;
            self.feed(sample, &mut output);
        }
        output
    }

    pub fn preview(&self, samples: &[(StrokeSample, f64)]) -> Vec<StrokeSample> {
        self.clone().push(samples)
    }

    pub fn finish(&mut self) -> Vec<StrokeSample> {
        if self.settings.amount == 0 || !self.settings.catch_up {
            return Vec::new();
        }
        let (Some(pen), Some(anchor)) = (self.pen, self.anchor) else {
            return Vec::new();
        };
        let mut output = Vec::new();
        let steps = self.steps(anchor, pen);
        for step in 1..=steps {
            let t = step as f64 / steps as f64;
            self.settle(lerp(anchor, pen, t), &mut output);
        }
        for _ in 0..self.settings.window() {
            self.settle(pen, &mut output);
        }
        if output.last() != Some(&pen) {
            output.push(pen);
        }
        output
    }

    fn steps(&self, from: StrokeSample, to: StrokeSample) -> usize {
        let distance = (to.position - from.position).length();
        let step = (self.radius / 4.).max(self.pixel);
        ((distance / step).ceil() as usize).clamp(1, MAX_STEPS)
    }

    fn feed(&mut self, sample: StrokeSample, output: &mut Vec<StrokeSample>) {
        let previous = self.pen.replace(sample);
        let Some(anchor) = self.anchor else {
            self.anchor = Some(sample);
            self.recent.push_back(sample);
            output.push(sample);
            return;
        };
        let from = previous.unwrap_or(anchor);
        let steps = self.steps(from, sample);
        for step in 1..=steps {
            let target = lerp(from, sample, step as f64 / steps as f64);
            self.pull(target, output);
        }
    }

    fn pull(&mut self, target: StrokeSample, output: &mut Vec<StrokeSample>) {
        let Some(anchor) = self.anchor else {
            return;
        };
        let delta = target.position - anchor.position;
        let distance = delta.length();
        if distance <= self.radius {
            return;
        }
        let t = (distance - self.radius) / distance;
        self.settle(lerp(anchor, target, t), output);
    }

    fn settle(&mut self, anchor: StrokeSample, output: &mut Vec<StrokeSample>) {
        self.anchor = Some(anchor);
        self.recent.push_back(anchor);
        while self.recent.len() > self.settings.window() {
            self.recent.pop_front();
        }
        let count = self.recent.len() as f64;
        let mut x = 0.;
        let mut y = 0.;
        let mut pressure = 0.;
        for sample in &self.recent {
            x += sample.position.x;
            y += sample.position.y;
            pressure += sample.pressure as f64;
        }
        let mut position = anchor.position;
        position.x = x / count;
        position.y = y / count;
        output.push(StrokeSample {
            position,
            pressure: (pressure / count) as f32,
        });
    }
}

fn lerp(from: StrokeSample, to: StrokeSample, t: f64) -> StrokeSample {
    StrokeSample {
        position: from.position.lerp(to.position, t),
        pressure: from.pressure + (to.pressure - from.pressure) * t as f32,
    }
}
