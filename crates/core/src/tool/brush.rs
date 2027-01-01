use std::collections::VecDeque;

use crate::{
    brush::BrushSettings,
    document::Document,
    layer::Layer,
    operation::{OperationKind, StrokeOperation, StrokeSample},
    stroke::StrokeColor,
    tool::{
        Tool, ToolEvent, ToolResponse, ToolSample,
        stabiliser::{Stabiliser, StabiliserSettings},
    },
};

pub struct Brush {
    settings: BrushSettings,
    color: StrokeColor,
    is_stroking: bool,
    stabiliser_settings: StabiliserSettings,
    stabiliser: Stabiliser,
    waiting: VecDeque<(StrokeSample, f64, Option<u64>)>,
    predicted: Vec<(StrokeSample, f64)>,
    show_pending: bool,
}

impl Brush {
    pub fn new(settings: BrushSettings, color: StrokeColor) -> Self {
        Self {
            settings,
            color,
            is_stroking: false,
            stabiliser_settings: StabiliserSettings::default(),
            stabiliser: Stabiliser::default(),
            waiting: VecDeque::new(),
            predicted: Vec::new(),
            show_pending: true,
        }
    }

    pub fn set_show_pending(&mut self, show: bool) {
        self.show_pending = show;
    }

    pub fn set_stabiliser(&mut self, settings: StabiliserSettings) {
        self.stabiliser_settings = settings;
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
        self.is_stroking
    }

    fn begin(&mut self, sample: &ToolSample, doc: &mut Document) -> ToolResponse {
        if std::mem::take(&mut self.is_stroking) {
            self.release(true, doc);
            doc.submit(OperationKind::Stroke(StrokeOperation::End));
        }
        self.waiting.clear();
        self.predicted.clear();
        let Some(layer) = doc.active_layer() else {
            return ToolResponse::Ignored;
        };
        if !doc.layer(layer).is_some_and(Layer::is_visible) {
            return ToolResponse::Ignored;
        }
        let opacity = (self.settings.opacity.clamp(0., 1.) * 255.).round() as u8;
        let begin = StrokeOperation::Begin {
            layer,
            frame: doc.current_frame(),
            brush: self.settings.normalized(),
            color: self.color,
            opacity,
            selection: doc.selection().cloned(),
            mask: doc.is_editing_mask(),
            symmetry: doc.active_symmetry(),
        };
        if !doc.submit(OperationKind::Stroke(begin)) {
            return ToolResponse::Ignored;
        }
        self.stabiliser = Stabiliser::new(self.stabiliser_settings);
        self.waiting.push_back(waiting(sample));
        self.release(false, doc);
        self.show(doc);
        self.is_stroking = true;
        ToolResponse::Changed
    }

    fn release(&mut self, all: bool, doc: &mut Document) {
        let mut ready = Vec::new();
        while let Some(&(sample, view_scale, pending)) = self.waiting.front() {
            if pending.is_some() && !all {
                break;
            }
            ready.push((sample, view_scale));
            self.waiting.pop_front();
        }
        if ready.is_empty() {
            return;
        }
        let samples = self.stabiliser.push(&ready);
        if !samples.is_empty() {
            doc.submit(OperationKind::Stroke(StrokeOperation::Samples(samples)));
        }
    }

    fn show(&self, doc: &mut Document) {
        if !self.show_pending {
            doc.preview_stroke(&[]);
            return;
        }
        let samples: Vec<_> = self
            .waiting
            .iter()
            .map(|&(sample, view_scale, _)| (sample, view_scale))
            .chain(self.predicted.iter().copied())
            .collect();
        doc.preview_stroke(&self.stabiliser.preview(&samples));
    }
}

impl Tool for Brush {
    fn event(&mut self, event: &ToolEvent, doc: &mut Document) -> ToolResponse {
        match event {
            ToolEvent::Begin { sample, .. } => self.begin(sample, doc),
            ToolEvent::Update { samples, predicted } => {
                if !self.is_stroking {
                    return ToolResponse::Ignored;
                }
                self.waiting.extend(samples.iter().map(waiting));
                self.predicted = predicted.iter().map(stabiliser_input).collect();
                self.release(false, doc);
                self.show(doc);
                ToolResponse::Changed
            }
            ToolEvent::Revise(revisions) => {
                if !self.is_stroking {
                    return ToolResponse::Ignored;
                }
                let mut revised = false;
                for (id, sample) in revisions {
                    let entry = self.waiting.iter_mut().find(|entry| entry.2 == Some(*id));
                    if let Some(entry) = entry {
                        *entry = waiting(sample);
                        revised = true;
                    }
                }
                if !revised {
                    return ToolResponse::Ignored;
                }
                self.release(false, doc);
                self.show(doc);
                ToolResponse::Changed
            }
            ToolEvent::End => {
                if !std::mem::take(&mut self.is_stroking) {
                    return ToolResponse::Ignored;
                }
                self.release(true, doc);
                self.predicted.clear();
                let tail = self.stabiliser.finish();
                if !tail.is_empty() {
                    doc.submit(OperationKind::Stroke(StrokeOperation::Samples(tail)));
                }
                doc.submit(OperationKind::Stroke(StrokeOperation::End));
                ToolResponse::Changed
            }
            ToolEvent::Cancel => {
                if !std::mem::take(&mut self.is_stroking) {
                    return ToolResponse::Ignored;
                }
                self.waiting.clear();
                self.predicted.clear();
                doc.submit(OperationKind::Stroke(StrokeOperation::Cancel));
                ToolResponse::Changed
            }
            ToolEvent::Hover(_) | ToolEvent::Leave => ToolResponse::Ignored,
        }
    }
}

fn waiting(sample: &ToolSample) -> (StrokeSample, f64, Option<u64>) {
    let (stroke, view_scale) = stabiliser_input(sample);
    (stroke, view_scale, sample.pending)
}

fn stabiliser_input(sample: &ToolSample) -> (StrokeSample, f64) {
    let stroke = StrokeSample {
        position: sample.position,
        pressure: pressure(sample),
    };
    (stroke, sample.view_scale)
}

fn pressure(sample: &ToolSample) -> f32 {
    sample.pressure.unwrap_or(1.).clamp(0., 1.)
}
