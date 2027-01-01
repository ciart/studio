use crate::{
    document::Document,
    layer::Layer,
    operation::{LiquifyOperation, OperationKind},
    tool::{Tool, ToolEvent, ToolResponse},
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LiquifySettings {
    pub size: f64,
    pub strength: f64,
}

impl Default for LiquifySettings {
    fn default() -> Self {
        Self {
            size: 100.,
            strength: 0.5,
        }
    }
}

pub struct Liquify {
    settings: LiquifySettings,
    is_active: bool,
}

impl Liquify {
    pub fn new(settings: LiquifySettings) -> Self {
        Self {
            settings,
            is_active: false,
        }
    }

    pub fn settings(&self) -> &LiquifySettings {
        &self.settings
    }

    pub fn settings_mut(&mut self) -> &mut LiquifySettings {
        &mut self.settings
    }

    pub fn is_active(&self) -> bool {
        self.is_active
    }
}

impl Tool for Liquify {
    fn event(&mut self, event: &ToolEvent, doc: &mut Document) -> ToolResponse {
        match event {
            ToolEvent::Begin { sample, .. } => {
                if std::mem::take(&mut self.is_active) {
                    doc.submit(OperationKind::Liquify(LiquifyOperation::End));
                }
                let Some(layer) = doc.active_layer() else {
                    return ToolResponse::Ignored;
                };
                if !doc.layer(layer).is_some_and(Layer::is_visible) {
                    return ToolResponse::Ignored;
                }
                let begin = LiquifyOperation::Begin {
                    layer,
                    frame: doc.current_frame(),
                    size: self.settings.size,
                    strength: self.settings.strength,
                };
                if !doc.submit(OperationKind::Liquify(begin)) {
                    return ToolResponse::Ignored;
                }
                doc.submit(OperationKind::Liquify(LiquifyOperation::Samples(vec![sample.position])));
                self.is_active = true;
                ToolResponse::Changed
            }
            ToolEvent::Update { samples, .. } => {
                if !self.is_active || samples.is_empty() {
                    return ToolResponse::Ignored;
                }
                let points = samples.iter().map(|sample| sample.position).collect();
                doc.submit(OperationKind::Liquify(LiquifyOperation::Samples(points)));
                ToolResponse::Changed
            }
            ToolEvent::End => {
                if !std::mem::take(&mut self.is_active) {
                    return ToolResponse::Ignored;
                }
                doc.submit(OperationKind::Liquify(LiquifyOperation::End));
                ToolResponse::Changed
            }
            ToolEvent::Cancel => {
                if !std::mem::take(&mut self.is_active) {
                    return ToolResponse::Ignored;
                }
                doc.submit(OperationKind::Liquify(LiquifyOperation::Cancel));
                ToolResponse::Changed
            }
            ToolEvent::Hover(_) | ToolEvent::Revise(_) | ToolEvent::Leave => ToolResponse::Ignored,
        }
    }
}
