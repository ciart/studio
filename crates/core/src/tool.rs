use euclid::Vector2D;

use crate::{
    document::Document,
    space::{DocumentPoint, DocumentSpace},
};

pub mod brush;
pub mod eyedropper;
pub mod liquify;
pub mod stabiliser;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ToolSample {
    pub position: DocumentPoint,
    pub pressure: Option<f32>,
    pub tilt: Option<Vector2D<f32, DocumentSpace>>,
    pub rotation: Option<f32>,
    pub timestamp: f64,
    pub view_scale: f64,
    pub pending: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pointer {
    Mouse,
    PenTip,
    PenEraser,
    Touch,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Modifiers {
    pub control: bool,
    pub alt: bool,
    pub shift: bool,
    pub platform: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ToolEvent {
    Hover(ToolSample),
    Begin {
        pointer: Pointer,
        sample: ToolSample,
        modifiers: Modifiers,
    },
    Update {
        samples: Vec<ToolSample>,
        predicted: Vec<ToolSample>,
    },
    Revise(Vec<(u64, ToolSample)>),
    End,
    Cancel,
    Leave,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolResponse {
    Ignored,
    Changed,
}

pub trait Tool {
    fn event(&mut self, event: &ToolEvent, doc: &mut Document) -> ToolResponse;
}
