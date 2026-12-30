use gpui::{App, BorrowAppContext as _, Entity, Global};
use studio_core::{
    document::Document,
    pixel::Bgra8,
    stroke::StrokeColor,
    tool::{
        Tool, ToolEvent, ToolResponse,
        brush::{Brush, BrushSettings},
    },
};

use crate::{
    documents::{DocumentManager, edit_document},
    shortcut::HoldTarget,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolKind {
    Brush,
    Hand,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorSlot {
    Primary,
    Secondary,
    Transparent,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hsva {
    pub h: f32,
    pub s: f32,
    pub v: f32,
    pub a: f32,
}

impl Hsva {
    pub const BLACK: Self = Self { h: 0., s: 0., v: 0., a: 1. };
    pub const WHITE: Self = Self { h: 0., s: 0., v: 1., a: 1. };

    pub fn rgb(self) -> [f32; 3] {
        let h = self.h.rem_euclid(360.) / 60.;
        let s = self.s.clamp(0., 1.);
        let v = self.v.clamp(0., 1.);
        let c = v * s;
        let x = c * (1. - (h % 2. - 1.).abs());
        let (r, g, b) = match h as u32 {
            0 => (c, x, 0.),
            1 => (x, c, 0.),
            2 => (0., c, x),
            3 => (0., x, c),
            4 => (x, 0., c),
            _ => (c, 0., x),
        };
        let m = v - c;
        [r + m, g + m, b + m]
    }

    pub fn bgra8(self) -> Bgra8 {
        let [r, g, b] = self.rgb();
        let byte = |value: f32| (value.clamp(0., 1.) * 255.).round() as u8;
        Bgra8 {
            b: byte(b),
            g: byte(g),
            r: byte(r),
            a: byte(self.a),
        }
    }
}

pub struct ToolManager {
    temporary: Vec<HoldTarget>,
    current: ToolKind,
    brush: Brush,
    stroke: Option<ToolKind>,
    pending: Vec<(Entity<Document>, ToolKind, ToolEvent, Option<StrokeColor>)>,
    primary: Hsva,
    secondary: Hsva,
    active: ColorSlot,
    drawing: ColorSlot,
}

impl Global for ToolManager {}

impl ToolManager {
    pub fn new() -> Self {
        Self {
            temporary: Vec::new(),
            current: ToolKind::Brush,
            brush: Brush::new(BrushSettings::default(), StrokeColor::Paint(Hsva::BLACK.bgra8())),
            stroke: None,
            pending: Vec::new(),
            primary: Hsva::BLACK,
            secondary: Hsva::WHITE,
            active: ColorSlot::Primary,
            drawing: ColorSlot::Primary,
        }
    }

    pub fn editing_color(&self) -> Hsva {
        match self.drawing {
            ColorSlot::Secondary => self.secondary,
            _ => self.primary,
        }
    }

    pub fn set_editing_color(&mut self, color: Hsva) {
        self.active = self.drawing;
        match self.drawing {
            ColorSlot::Secondary => self.secondary = color,
            _ => self.primary = color,
        }
    }

    pub fn swap_slots(&mut self) {
        self.active = match self.active {
            ColorSlot::Primary => ColorSlot::Secondary,
            ColorSlot::Secondary | ColorSlot::Transparent => ColorSlot::Primary,
        };
        self.drawing = self.active;
    }

    pub fn toggle_transparent(&mut self) {
        self.active = match self.active {
            ColorSlot::Transparent => self.drawing,
            _ => ColorSlot::Transparent,
        };
    }

    fn stroke_color(&self) -> StrokeColor {
        match self.active {
            ColorSlot::Primary => StrokeColor::Paint(self.primary.bgra8()),
            ColorSlot::Secondary => StrokeColor::Paint(self.secondary.bgra8()),
            ColorSlot::Transparent => StrokeColor::Erase,
        }
    }

    pub fn set_current(&mut self, tool: ToolKind) {
        self.current = tool;
    }

    pub fn brush_settings(&self) -> &BrushSettings {
        self.brush.settings()
    }

    pub fn effective(&self) -> ToolKind {
        match self.top() {
            Some(HoldTarget::Pan) => ToolKind::Hand,
            None => self.current,
        }
    }

    pub fn queue(event: ToolEvent, cx: &mut App) {
        let Some(document) = cx.global::<DocumentManager>().active() else {
            return;
        };
        let this = cx.global_mut::<Self>();
        let kind = match event {
            ToolEvent::Begin { .. } => *this.stroke.insert(this.effective()),
            _ => this.stroke.unwrap_or(this.effective()),
        };
        if matches!(event, ToolEvent::End | ToolEvent::Cancel) {
            this.stroke = None;
        }
        if kind == ToolKind::Hand {
            return;
        }
        if let ToolEvent::Update { samples, predicted } = event {
            if let Some((
                last_document,
                last_kind,
                ToolEvent::Update {
                    samples: queued,
                    predicted: queued_predicted,
                },
                _,
            )) = this.pending.last_mut()
                && *last_document == document
                && *last_kind == kind
            {
                queued.extend(samples);
                *queued_predicted = predicted;
                return;
            }
            this.pending
                .push((document, kind, ToolEvent::Update { samples, predicted }, None));
            return;
        }
        let color = matches!(event, ToolEvent::Begin { .. }).then(|| this.stroke_color());
        this.pending.push((document, kind, event, color));
    }

    pub fn flush(cx: &mut App) {
        if cx.global::<Self>().pending.is_empty() {
            return;
        }
        cx.update_global(|this: &mut Self, cx| {
            for (document, kind, event, color) in std::mem::take(&mut this.pending) {
                if let Some(color) = color {
                    this.brush.set_color(color);
                }
                let tool: &mut dyn Tool = match kind {
                    ToolKind::Brush => &mut this.brush,
                    ToolKind::Hand => continue,
                };
                if edit_document(&document, cx, |document| tool.event(&event, document))
                    == ToolResponse::Changed
                {
                    cx.notify(document.entity_id());
                }
            }
        })
    }

    pub fn push(&mut self, target: HoldTarget) {
        self.temporary.push(target);
    }

    pub fn pop(&mut self) -> Option<HoldTarget> {
        self.temporary.pop()
    }

    pub fn clear(&mut self) {
        self.temporary.clear();
    }

    pub fn top(&self) -> Option<HoldTarget> {
        self.temporary.last().copied()
    }

    pub fn stack(&self) -> &[HoldTarget] {
        &self.temporary
    }
}

pub fn init(cx: &mut App) {
    cx.set_global(ToolManager::new());
}
