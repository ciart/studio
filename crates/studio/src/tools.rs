use gpui::{App, BorrowAppContext as _, Entity, Global};
use studio_core::{
    brush::BrushSettings,
    document::Document,
    operation::TransformFilter,
    pixel::Bgra8,
    stroke::StrokeColor,
    tool::{
        Tool, ToolEvent, ToolResponse,
        brush::Brush,
        eyedropper::SampleSource,
        liquify::{Liquify, LiquifySettings},
        stabiliser::StabiliserSettings,
    },
};

use crate::{
    color_history::ColorHistory,
    documents::{DocumentManager, edit_document},
    palettes::Swatch,
    pen::PenSettings,
    shortcut::HoldTarget,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolKind {
    Brush,
    Eraser,
    Eyedropper,
    Zoom,
    Rotate,
    Hand,
    Move,
    Select,
    Fill,
    Transform,
    Liquify,
    Symmetry,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SelectMode {
    #[default]
    Rect,
    Lasso,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FillSettings {
    pub tolerance: u8,
    pub gap: u8,
    pub all_layers: bool,
}

impl Default for FillSettings {
    fn default() -> Self {
        Self {
            tolerance: 0,
            gap: 0,
            all_layers: false,
        }
    }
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

    pub fn from_bgra8(color: Bgra8, like: Self) -> Self {
        let [r, g, b] = [color.r, color.g, color.b].map(|value| value as f32 / 255.);
        Self::from_rgb([r, g, b], like)
    }

    pub fn from_rgb([r, g, b]: [f32; 3], like: Self) -> Self {
        let max = r.max(g).max(b);
        let min = r.min(g).min(b);
        let delta = max - min;
        let h = if delta <= 0. {
            like.h
        } else if max == r {
            60. * ((g - b) / delta).rem_euclid(6.)
        } else if max == g {
            60. * ((b - r) / delta + 2.)
        } else {
            60. * ((r - g) / delta + 4.)
        };
        let s = if max <= 0. {
            like.s
        } else {
            delta / max
        };
        Self { h, s, v: max, a: like.a }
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
    before_eraser: ToolKind,
    brush: Brush,
    next_brush: Option<BrushSettings>,
    eraser: Brush,
    next_eraser: Option<BrushSettings>,
    brush_stabiliser: StabiliserSettings,
    eraser_stabiliser: StabiliserSettings,
    sample_source: SampleSource,
    liquify: Liquify,
    liquify_settings: LiquifySettings,
    select_mode: SelectMode,
    fill: FillSettings,
    transform_filter: TransformFilter,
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
            before_eraser: ToolKind::Brush,
            brush: Brush::new(BrushSettings::default(), StrokeColor::Paint(Hsva::BLACK.bgra8())),
            next_brush: None,
            eraser: Brush::new(BrushSettings::default(), StrokeColor::Erase),
            next_eraser: None,
            brush_stabiliser: StabiliserSettings::default(),
            eraser_stabiliser: StabiliserSettings::default(),
            sample_source: SampleSource::Canvas,
            liquify: Liquify::new(LiquifySettings::default()),
            liquify_settings: LiquifySettings::default(),
            select_mode: SelectMode::Rect,
            fill: FillSettings::default(),
            transform_filter: TransformFilter::default(),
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

    pub fn pick_color(&mut self, color: Bgra8) {
        if self.active == ColorSlot::Transparent {
            self.drawing = ColorSlot::Primary;
        }
        let color = Hsva::from_bgra8(color, self.editing_color());
        self.set_editing_color(color);
    }

    pub fn slot_color(&self, slot: ColorSlot) -> Option<Hsva> {
        match slot {
            ColorSlot::Primary => Some(self.primary),
            ColorSlot::Secondary => Some(self.secondary),
            ColorSlot::Transparent => None,
        }
    }

    pub fn active_slot(&self) -> ColorSlot {
        self.active
    }

    pub fn drawing_slot(&self) -> ColorSlot {
        self.drawing
    }

    pub fn paint_color(&self) -> Option<Hsva> {
        self.slot_color(self.active)
    }

    pub fn select_slot(&mut self, slot: ColorSlot) {
        match slot {
            ColorSlot::Transparent => self.active = ColorSlot::Transparent,
            slot => {
                self.active = slot;
                self.drawing = slot;
            }
        }
    }

    pub fn sample_source(&self) -> SampleSource {
        self.sample_source
    }

    pub fn set_sample_source(&mut self, source: SampleSource) {
        self.sample_source = source;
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

    pub fn liquify_settings(&self) -> LiquifySettings {
        self.liquify_settings
    }

    pub fn set_liquify_settings(&mut self, settings: LiquifySettings) {
        self.liquify_settings = settings;
    }

    pub fn select_mode(&self) -> SelectMode {
        self.select_mode
    }

    pub fn set_select_mode(&mut self, mode: SelectMode) {
        self.select_mode = mode;
    }

    pub fn fill_settings(&self) -> FillSettings {
        self.fill
    }

    pub fn set_fill_settings(&mut self, settings: FillSettings) {
        self.fill = settings;
    }

    pub fn transform_filter(&self) -> TransformFilter {
        self.transform_filter
    }

    pub fn set_transform_filter(&mut self, filter: TransformFilter) {
        self.transform_filter = filter;
    }

    pub fn cursor_size(&self, tool: ToolKind) -> Option<f64> {
        match tool {
            ToolKind::Liquify => Some(self.liquify_settings.size),
            _ => self.settings(tool).map(|settings| settings.size),
        }
    }

    pub fn stroke_color(&self) -> StrokeColor {
        match self.active {
            ColorSlot::Primary => StrokeColor::Paint(self.primary.bgra8()),
            ColorSlot::Secondary => StrokeColor::Paint(self.secondary.bgra8()),
            ColorSlot::Transparent => StrokeColor::Erase,
        }
    }

    pub fn set_current(&mut self, tool: ToolKind) {
        self.current = tool;
    }

    pub fn toggle_eraser(&mut self) {
        if self.current == ToolKind::Eraser {
            self.current = self.before_eraser;
        } else {
            self.before_eraser = self.current;
            self.current = ToolKind::Eraser;
        }
    }

    pub fn current(&self) -> ToolKind {
        self.current
    }

    pub fn settings(&self, tool: ToolKind) -> Option<&BrushSettings> {
        match tool {
            ToolKind::Brush => Some(self.next_brush.as_ref().unwrap_or(self.brush.settings())),
            ToolKind::Eraser => Some(self.next_eraser.as_ref().unwrap_or(self.eraser.settings())),
            _ => None,
        }
    }

    pub fn set_settings(&mut self, tool: ToolKind, settings: BrushSettings) {
        let idle = self.stroke.is_none() && self.pending.is_empty();
        let (brush, next) = match tool {
            ToolKind::Brush => (&mut self.brush, &mut self.next_brush),
            ToolKind::Eraser => (&mut self.eraser, &mut self.next_eraser),
            _ => return,
        };
        if idle && !brush.is_stroking() {
            *brush.settings_mut() = settings;
            *next = None;
        } else {
            *next = Some(settings);
        }
    }

    pub fn stabiliser(&self, tool: ToolKind) -> Option<StabiliserSettings> {
        match tool {
            ToolKind::Brush => Some(self.brush_stabiliser),
            ToolKind::Eraser => Some(self.eraser_stabiliser),
            _ => None,
        }
    }

    pub fn set_stabiliser(&mut self, tool: ToolKind, settings: StabiliserSettings) {
        match tool {
            ToolKind::Brush => self.brush_stabiliser = settings,
            ToolKind::Eraser => self.eraser_stabiliser = settings,
            _ => {}
        }
    }

    pub fn effective(&self) -> ToolKind {
        self.temporary
            .iter()
            .fold(self.current, |below, target| match target {
                HoldTarget::Pan => ToolKind::Hand,
                HoldTarget::Eraser => ToolKind::Eraser,
                HoldTarget::Eyedropper => match below {
                    ToolKind::Brush | ToolKind::Eraser => ToolKind::Eyedropper,
                    other => other,
                },
            })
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
        if !matches!(kind, ToolKind::Brush | ToolKind::Eraser | ToolKind::Liquify) {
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
        let color = matches!(event, ToolEvent::Begin { .. }).then(|| match kind {
            ToolKind::Eraser => StrokeColor::Erase,
            _ => this.stroke_color(),
        });
        let used = (kind == ToolKind::Brush && color.is_some())
            .then(|| this.paint_color())
            .flatten();
        this.pending.push((document.clone(), kind, event, color));
        if let Some(used) = used {
            let space = document.read(cx).color_space();
            ColorHistory::record(Swatch { color: used, space }, cx);
        }
    }

    pub fn flush(cx: &mut App) {
        if cx.global::<Self>().pending.is_empty() {
            return;
        }
        cx.update_global(|this: &mut Self, cx| {
            for (document, kind, event, color) in std::mem::take(&mut this.pending) {
                let (brush, next, stabiliser) = match kind {
                    ToolKind::Brush => (&mut this.brush, &mut this.next_brush, this.brush_stabiliser),
                    ToolKind::Eraser => (&mut this.eraser, &mut this.next_eraser, this.eraser_stabiliser),
                    ToolKind::Liquify => {
                        if color.is_some() && !this.liquify.is_active() {
                            *this.liquify.settings_mut() = this.liquify_settings;
                        }
                        let tool: &mut dyn Tool = &mut this.liquify;
                        if edit_document(&document, cx, |document| tool.event(&event, document))
                            == ToolResponse::Changed
                        {
                            cx.notify(document.entity_id());
                        }
                        continue;
                    }
                    _ => continue,
                };
                if let Some(color) = color {
                    if let Some(settings) = next.take() {
                        *brush.settings_mut() = settings;
                    }
                    brush.set_color(color);
                    brush.set_stabiliser(stabiliser);
                    brush.set_show_pending(cx.global::<PenSettings>().estimates());
                }
                let tool: &mut dyn Tool = brush;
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
