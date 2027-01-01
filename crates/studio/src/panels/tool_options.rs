use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, AppContext as _, Context, Div, Entity, ElementId, InteractiveElement, IntoElement, MouseButton, ParentElement, Render,
    SharedString, Stateful, StatefulInteractiveElement, Styled, Subscription, Window, div, px, relative,
};
use gpui_base::{
    Slider, SliderIndicator, SliderThumb, SliderTrack, ValueMapping,
    input::{Input, InputBase, InputEvent, InputState},
    slider::{SliderEvent, SliderState},
};
use studio_core::{
    brush::{AntiAliasing, BrushSettings, PressureMapping},
    operation::TransformFilter,
    symmetry::{MAX_SYMMETRY_LINES, MIN_SYMMETRY_LINES, Symmetry},
    tool::{
        eyedropper::SampleSource,
        liquify::LiquifySettings,
        stabiliser::StabiliserSettings,
    },
};
use studio_shell::{
    theme::{colors, radius},
    widgets::{empty_hint, icon},
};

use crate::{
    panels::{
        canvas::{ActiveCanvas, SymmetryAnchor},
        pressure_graph::{CurveTarget, PressureGraph},
    },
    pen::PenSettings,
    presets::BrushPresets,
    tools::{FillSettings, SelectMode, ToolKind, ToolManager},
};

const TOOLS: [ToolKind; 12] = [
    ToolKind::Brush,
    ToolKind::Eraser,
    ToolKind::Eyedropper,
    ToolKind::Zoom,
    ToolKind::Rotate,
    ToolKind::Hand,
    ToolKind::Move,
    ToolKind::Select,
    ToolKind::Fill,
    ToolKind::Transform,
    ToolKind::Liquify,
    ToolKind::Symmetry,
];

fn tool_icon(tool: ToolKind) -> Option<&'static str> {
    match tool {
        ToolKind::Brush => Some("icons/pencil.svg"),
        ToolKind::Eraser => Some("icons/eraser.svg"),
        _ => None,
    }
}

fn tool_name(tool: ToolKind) -> &'static str {
    match tool {
        ToolKind::Brush => "Brush",
        ToolKind::Eraser => "Eraser",
        ToolKind::Eyedropper => "Eyedropper",
        ToolKind::Zoom => "Zoom",
        ToolKind::Rotate => "Rotate",
        ToolKind::Hand => "Hand",
        ToolKind::Move => "Move",
        ToolKind::Select => "Select",
        ToolKind::Fill => "Fill",
        ToolKind::Transform => "Transform",
        ToolKind::Liquify => "Liquify",
        ToolKind::Symmetry => "Symmetry",
    }
}

#[derive(Clone, Copy, PartialEq)]
struct Snapshot {
    current: ToolKind,
    effective: ToolKind,
    brush: BrushSettings,
    stabiliser: StabiliserSettings,
    source: SampleSource,
    rotation: f32,
    select_mode: SelectMode,
    fill: FillSettings,
    filter: TransformFilter,
    liquify: LiquifySettings,
    transforming: bool,
    symmetry: Option<Symmetry>,
    symmetry_enabled: bool,
}

impl Snapshot {
    fn read(cx: &App) -> Self {
        let tools = cx.global::<ToolManager>();
        Self {
            current: tools.current(),
            effective: tools.effective(),
            brush: tools.settings(tools.current()).copied().unwrap_or_default(),
            stabiliser: tools.stabiliser(tools.current()).unwrap_or_default(),
            source: tools.sample_source(),
            rotation: ActiveCanvas::rotation(cx),
            select_mode: tools.select_mode(),
            fill: tools.fill_settings(),
            filter: tools.transform_filter(),
            liquify: tools.liquify_settings(),
            transforming: ActiveCanvas::transforming(cx),
            symmetry: ActiveCanvas::symmetry(cx).0,
            symmetry_enabled: ActiveCanvas::symmetry(cx).1,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Field {
    Size,
    Hardness,
    Opacity,
    Flow,
    Spacing,
}

impl Field {
    const ALL: [Field; 5] = [
        Field::Size,
        Field::Hardness,
        Field::Opacity,
        Field::Flow,
        Field::Spacing,
    ];

    fn label(self) -> &'static str {
        match self {
            Field::Size => "Size",
            Field::Hardness => "Hardness",
            Field::Opacity => "Opacity",
            Field::Flow => "Flow",
            Field::Spacing => "Spacing",
        }
    }

    fn unit(self) -> &'static str {
        match self {
            Field::Size => "px",
            _ => "%",
        }
    }

    fn range(self) -> (f64, f64) {
        match self {
            Field::Size => (1., 1000.),
            Field::Spacing => (1., 200.),
            _ => (0., 100.),
        }
    }

    fn get(self, settings: &BrushSettings) -> f64 {
        match self {
            Field::Size => settings.size,
            Field::Hardness => settings.hardness as f64 * 100.,
            Field::Opacity => settings.opacity as f64 * 100.,
            Field::Flow => settings.flow as f64 * 100.,
            Field::Spacing => settings.spacing * 100.,
        }
    }

    fn set(self, settings: &mut BrushSettings, value: f64) {
        let (min, max) = self.range();
        let value = value.round().clamp(min, max);
        match self {
            Field::Size => settings.size = value,
            Field::Hardness => settings.hardness = (value / 100.) as f32,
            Field::Opacity => settings.opacity = (value / 100.) as f32,
            Field::Flow => settings.flow = (value / 100.) as f32,
            Field::Spacing => settings.spacing = value / 100.,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Slot {
    Brush(Field),
    Stabiliser,
    Tolerance,
    Gap,
    LiquifySize,
    LiquifyStrength,
}

impl Slot {
    const ALL: [Slot; 10] = [
        Slot::Brush(Field::Size),
        Slot::Brush(Field::Hardness),
        Slot::Brush(Field::Opacity),
        Slot::Brush(Field::Flow),
        Slot::Brush(Field::Spacing),
        Slot::Stabiliser,
        Slot::Tolerance,
        Slot::Gap,
        Slot::LiquifySize,
        Slot::LiquifyStrength,
    ];

    fn index(self) -> usize {
        Self::ALL.iter().position(|slot| *slot == self).unwrap_or_default()
    }

    fn label(self) -> &'static str {
        match self {
            Slot::Brush(field) => field.label(),
            Slot::Stabiliser => "Stabiliser",
            Slot::Tolerance => "Tolerance",
            Slot::Gap => "Gap",
            Slot::LiquifySize => "Size",
            Slot::LiquifyStrength => "Strength",
        }
    }

    fn unit(self) -> &'static str {
        match self {
            Slot::Brush(field) => field.unit(),
            Slot::Gap | Slot::LiquifySize => "px",
            Slot::LiquifyStrength => "%",
            Slot::Stabiliser | Slot::Tolerance => "",
        }
    }

    fn range(self) -> (f32, f32) {
        match self {
            Slot::Brush(field) => {
                let (min, max) = field.range();
                (min as f32, max as f32)
            }
            Slot::Stabiliser | Slot::LiquifyStrength => (0., 100.),
            Slot::Tolerance => (0., 255.),
            Slot::Gap => (0., 10.),
            Slot::LiquifySize => (2., 1000.),
        }
    }

    fn logarithmic(self) -> bool {
        matches!(self, Slot::Brush(Field::Size) | Slot::LiquifySize)
    }

    fn read(self, snapshot: &Snapshot) -> f32 {
        match self {
            Slot::Brush(field) => field.get(&snapshot.brush).round() as f32,
            Slot::Stabiliser => snapshot.stabiliser.amount as f32,
            Slot::Tolerance => snapshot.fill.tolerance as f32,
            Slot::Gap => snapshot.fill.gap as f32,
            Slot::LiquifySize => snapshot.liquify.size.round() as f32,
            Slot::LiquifyStrength => (snapshot.liquify.strength * 100.).round() as f32,
        }
    }

    fn write(self, panel: &mut ToolOptionsPanel, value: f32, cx: &mut Context<ToolOptionsPanel>) {
        let (min, max) = self.range();
        let value = value.round().clamp(min, max);
        match self {
            Slot::Brush(field) => panel.apply(field, value as f64, cx),
            Slot::Stabiliser => panel.set_stabiliser(|settings| settings.amount = value as u8, cx),
            Slot::Tolerance => panel.update_fill(|fill| fill.tolerance = value as u8, cx),
            Slot::Gap => panel.update_fill(|fill| fill.gap = value as u8, cx),
            Slot::LiquifySize => panel.update_liquify(|liquify| liquify.size = value.into(), cx),
            Slot::LiquifyStrength => {
                panel.update_liquify(|liquify| liquify.strength = (value / 100.).into(), cx)
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SymmetryField {
    X,
    Y,
    Angle,
}

impl SymmetryField {
    const ALL: [SymmetryField; 3] = [SymmetryField::X, SymmetryField::Y, SymmetryField::Angle];

    fn format(self, ruler: &Symmetry) -> String {
        let value = match self {
            SymmetryField::X => ruler.center.x,
            SymmetryField::Y => ruler.center.y,
            SymmetryField::Angle => ruler.angle,
        };
        let rounded = (value * 10.).round() / 10.;
        if rounded.fract() == 0. {
            format!("{}", rounded as i64)
        } else {
            format!("{rounded:.1}")
        }
    }

    fn set(self, ruler: &mut Symmetry, value: f64) {
        match self {
            SymmetryField::X => ruler.center.x = value,
            SymmetryField::Y => ruler.center.y = value,
            SymmetryField::Angle => ruler.angle = value.rem_euclid(360.),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pressure {
    Size,
    Flow,
    Opacity,
}

impl Pressure {
    fn of(field: Field) -> Option<Self> {
        match field {
            Field::Size => Some(Pressure::Size),
            Field::Flow => Some(Pressure::Flow),
            Field::Opacity => Some(Pressure::Opacity),
            _ => None,
        }
    }

    fn get(self, settings: &BrushSettings) -> PressureMapping {
        match self {
            Pressure::Size => settings.size_pressure,
            Pressure::Flow => settings.flow_pressure,
            Pressure::Opacity => settings.opacity_pressure,
        }
    }

    fn get_mut(self, settings: &mut BrushSettings) -> &mut PressureMapping {
        match self {
            Pressure::Size => &mut settings.size_pressure,
            Pressure::Flow => &mut settings.flow_pressure,
            Pressure::Opacity => &mut settings.opacity_pressure,
        }
    }
}

pub struct ToolOptionsPanel {
    snapshot: Snapshot,
    size_graph: Entity<PressureGraph>,
    flow_graph: Entity<PressureGraph>,
    opacity_graph: Entity<PressureGraph>,
    calibration_graph: Entity<PressureGraph>,
    sliders: [(Entity<SliderState>, Subscription); 10],
    preset_name: Option<(Entity<InputState>, Subscription)>,
    naming: bool,
    pen_open: bool,
    curve_open: [bool; 3],
    symmetry_inputs: Option<[(Entity<InputState>, Subscription); 3]>,
    _tools: Subscription,
    _canvas: Subscription,
    _presets: Subscription,
}

impl ToolOptionsPanel {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            snapshot: Snapshot::read(cx),
            size_graph: cx.new(|cx| PressureGraph::new(CurveTarget::Size, cx)),
            flow_graph: cx.new(|cx| PressureGraph::new(CurveTarget::Flow, cx)),
            opacity_graph: cx.new(|cx| PressureGraph::new(CurveTarget::Opacity, cx)),
            calibration_graph: cx.new(|cx| PressureGraph::new(CurveTarget::Calibration, cx)),
            sliders: Slot::ALL.map(|slot| {
                let (min, max) = slot.range();
                let mut state = SliderState::new().min(min).max(max).step(1.);
                if slot.logarithmic() {
                    state = state.mapping(ValueMapping::Logarithmic);
                }
                let state = cx.new(|_| state);
                let subscription = cx.subscribe(&state, move |this, _, event: &SliderEvent, cx| {
                    let (SliderEvent::Change(value) | SliderEvent::Release(value)) = event;
                    slot.write(this, value.end(), cx);
                });
                (state, subscription)
            }),
            preset_name: None,
            naming: false,
            pen_open: false,
            curve_open: [false; 3],
            symmetry_inputs: None,
            _tools: cx.observe_global::<ToolManager>(Self::refresh),
            _canvas: cx.observe_global::<ActiveCanvas>(Self::refresh),
            _presets: cx.observe_global::<BrushPresets>(|_, cx| cx.notify()),
        }
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let snapshot = Snapshot::read(cx);
        if snapshot != self.snapshot {
            self.snapshot = snapshot;
            cx.notify();
        }
    }

    fn set_source(&mut self, source: SampleSource, cx: &mut Context<Self>) {
        cx.global_mut::<ToolManager>().set_sample_source(source);
        self.refresh(cx);
    }

    fn rotate(&mut self, change: impl FnOnce(f32) -> f32 + 'static, cx: &mut Context<Self>) {
        ActiveCanvas::update(cx, |canvas, cx| {
            let degrees = change(canvas.rotation());
            canvas.set_rotation(degrees, cx);
        });
        self.refresh(cx);
    }

    fn row(&self) -> Div {
        div().flex().flex_wrap().items_center().gap(px(4.))
    }

    fn column(&self, gap: f32) -> Div {
        div().flex().flex_col().gap(px(gap))
    }

    fn label(&self, text: impl Into<SharedString>) -> Div {
        div().flex_1().text_color(colors().foreground).child(text.into())
    }

    fn value(&self, text: String) -> Div {
        div()
            .w(px(64.))
            .flex()
            .justify_center()
            .text_color(colors().foreground)
            .child(text)
    }

    fn eyedropper_options(&self, cx: &mut Context<Self>) -> Div {
        self.choice(
            "tool-sample-source",
            "Sample",
            self.snapshot.source,
            &[(SampleSource::Canvas, "Canvas"), (SampleSource::Layer, "Layer")],
            |this, source, cx| this.set_source(source, cx),
            cx,
        )
    }

    fn zoom_options(&self, cx: &mut Context<Self>) -> Div {
        self.row()
            .child(self.button(
                "tool-zoom-fit",
                "Fit",
                false,
                |_, cx| ActiveCanvas::update(cx, |canvas, cx| canvas.fit(cx)),
                cx,
            ))
            .child(self.button(
                "tool-zoom-actual",
                "100%",
                false,
                |_, cx| ActiveCanvas::update(cx, |canvas, cx| canvas.actual_pixels(cx)),
                cx,
            ))
    }

    fn divider(&self) -> Div {
        div().h(px(1.)).bg(colors().border)
    }

    fn sync_sliders(&self, window: &mut Window, cx: &mut Context<Self>) {
        for (slot, (state, _)) in Slot::ALL.iter().zip(&self.sliders) {
            let value = slot.read(&self.snapshot);
            if state.read(cx).value().end() != value {
                state.update(cx, |state, cx| state.set_value(value, window, cx));
            }
        }
    }

    fn slider_row(
        &self,
        slot: Slot,
        extra: impl IntoIterator<Item = Stateful<Div>>,
        cx: &mut Context<Self>,
    ) -> Div {
        let state = &self.sliders[slot.index()].0;
        let percent = state.read(cx).percentage().end;
        let value = format!("{} {}", slot.read(&self.snapshot), slot.unit());
        let slider = Slider::new(state)
            .flex_1()
            .min_w(px(60.))
            .h(px(24.))
            .accessibility_label(slot.label())
            .child(
                SliderTrack::new(state)
                    .relative()
                    .w_full()
                    .h_full()
                    .child(
                        div()
                            .absolute()
                            .top(px(11.))
                            .left_0()
                            .w_full()
                            .h(px(2.))
                            .bg(colors().input),
                    )
                    .child(
                        SliderIndicator::new(state)
                            .absolute()
                            .top(px(11.))
                            .left_0()
                            .w_full()
                            .h(px(2.))
                            .child(
                                div()
                                    .absolute()
                                    .top_0()
                                    .bottom_0()
                                    .left_0()
                                    .right(relative(1. - percent))
                                    .bg(colors().primary),
                            ),
                    )
                    .child(
                        SliderThumb::new(state)
                            .absolute()
                            .top(px(5.))
                            .left(relative(percent))
                            .ml(px(-7.))
                            .size(px(14.))
                            .rounded_full()
                            .bg(colors().foreground),
                    ),
            );
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(
                div()
                    .w(px(72.))
                    .text_color(colors().foreground)
                    .child(slot.label()),
            )
            .child(slider)
            .child(self.value(value.trim_end().to_string()))
            .children(extra)
    }

    fn choice<T: Copy + PartialEq + 'static>(
        &self,
        id: &'static str,
        label: &'static str,
        current: T,
        options: &[(T, &'static str)],
        apply: fn(&mut Self, T, &mut Context<Self>),
        cx: &mut Context<Self>,
    ) -> Div {
        self.row()
            .child(self.label(label))
            .children(options.iter().enumerate().map(|(index, &(option, name))| {
                self.button(
                    (id, index),
                    name,
                    current == option,
                    move |this, cx| apply(this, option, cx),
                    cx,
                )
            }))
    }

    fn update_tools(&mut self, change: impl FnOnce(&mut ToolManager), cx: &mut Context<Self>) {
        change(cx.global_mut::<ToolManager>());
        self.refresh(cx);
    }

    fn select_options(&self, cx: &mut Context<Self>) -> Div {
        self.column(8.)
            .child(self.choice(
                "tool-select-mode",
                "Shape",
                self.snapshot.select_mode,
                &[(SelectMode::Rect, "Rect"), (SelectMode::Lasso, "Lasso")],
                |this, mode, cx| this.update_tools(|tools| tools.set_select_mode(mode), cx),
                cx,
            ))
            .child(self.row().child(self.button(
                "tool-deselect",
                "Deselect",
                false,
                |_, cx| ActiveCanvas::update(cx, |canvas, cx| canvas.deselect(cx)),
                cx,
            )))
    }

    fn update_fill(&mut self, change: impl FnOnce(&mut FillSettings), cx: &mut Context<Self>) {
        self.update_tools(
            |tools| {
                let mut settings = tools.fill_settings();
                change(&mut settings);
                tools.set_fill_settings(settings);
            },
            cx,
        )
    }

    fn fill_options(&self, cx: &mut Context<Self>) -> Div {
        self.column(8.)
            .child(self.slider_row(Slot::Tolerance, None, cx))
            .child(self.slider_row(Slot::Gap, None, cx))
            .child(self.choice(
                "tool-fill-reference",
                "Reference",
                self.snapshot.fill.all_layers,
                &[(false, "This layer"), (true, "All layers")],
                |this, all, cx| this.update_fill(|fill| fill.all_layers = all, cx),
                cx,
            ))
    }

    fn transform_options(&self, cx: &mut Context<Self>) -> Div {
        self.column(8.)
            .child(self.choice(
                "tool-transform-filter",
                "Filter",
                self.snapshot.filter,
                &[
                    (TransformFilter::Nearest, "Nearest"),
                    (TransformFilter::Bilinear, "Bilinear"),
                ],
                |this, filter, cx| {
                    this.update_tools(|tools| tools.set_transform_filter(filter), cx);
                    ActiveCanvas::update(cx, |canvas, cx| canvas.refresh_transform(cx));
                },
                cx,
            ))
            .child(
                self.row()
                    .child(self.button(
                        "tool-transform-apply",
                        "Apply",
                        false,
                        |_, cx| ActiveCanvas::update(cx, |canvas, cx| canvas.apply_transform(cx)),
                        cx,
                    ))
                    .child(self.button(
                        "tool-transform-cancel",
                        "Cancel",
                        false,
                        |_, cx| ActiveCanvas::update(cx, |canvas, cx| canvas.cancel_transform(cx)),
                        cx,
                    ))
                    .when(!self.snapshot.transforming, |this| {
                        this.child(
                            div()
                                .text_color(colors().muted_foreground)
                                .child("Press the canvas to start"),
                        )
                    }),
            )
    }

    fn symmetry_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) -> [Entity<InputState>; 3] {
        if self.symmetry_inputs.is_none() {
            self.symmetry_inputs = Some(SymmetryField::ALL.map(|field| {
                let input = cx.new(|cx| InputState::new(window, cx));
                let subscription = cx.subscribe_in(&input, window, move |this, input, event, window, cx| {
                    if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                        this.commit_symmetry(field, input, window, cx);
                    }
                });
                (input, subscription)
            }));
        }
        let inputs = self.symmetry_inputs.as_ref().map(|inputs| inputs.each_ref().map(|(input, _)| input.clone()));
        let inputs = inputs.unwrap_or_else(|| unreachable!());
        let ruler = self.snapshot.symmetry.unwrap_or_default();
        for (field, input) in SymmetryField::ALL.iter().zip(&inputs) {
            let text = field.format(&ruler);
            if !input.read(cx).has_selection_focus(window, cx) && input.read(cx).value() != text {
                input.update(cx, |input, cx| input.set_value(text, window, cx));
            }
        }
        inputs
    }

    fn commit_symmetry(
        &mut self,
        field: SymmetryField,
        input: &Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = input.read(cx).value().trim().trim_end_matches('°').to_string();
        if let Ok(value) = text.parse::<f64>()
            && value.is_finite()
        {
            self.update_symmetry(move |ruler| field.set(ruler, value), cx);
        } else {
            let ruler = self.snapshot.symmetry.unwrap_or_default();
            input.update(cx, |input, cx| input.set_value(field.format(&ruler), window, cx));
        }
    }

    fn update_symmetry(&mut self, change: impl FnOnce(&mut Symmetry) + 'static, cx: &mut Context<Self>) {
        ActiveCanvas::update(cx, |canvas, cx| canvas.update_symmetry(change, cx));
        self.refresh(cx);
    }

    fn symmetry_input(&self, id: &'static str, input: Entity<InputState>) -> impl IntoElement {
        InputBase::new(id)
            .w(px(64.))
            .h(px(28.))
            .px(px(6.))
            .flex()
            .items_center()
            .rounded(radius())
            .border_1()
            .border_color(colors().input)
            .styles(|styles| styles.focused(|style| style.border_color(colors().ring)))
            .on_mouse_down(MouseButton::Left, {
                let input = input.clone();
                move |_, window, cx| input.update(cx, |input, cx| input.focus(window, cx))
            })
            .child(Input::new(&input))
    }

    fn symmetry_options(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let [x, y, angle] = self.symmetry_inputs(window, cx);
        let ruler = self.snapshot.symmetry;
        let current = ruler.unwrap_or_default();
        let count = current.count;
        self.column(8.)
            .child(
                self.row()
                    .child(self.button(
                        "tool-symmetry-enabled",
                        if self.snapshot.symmetry_enabled { "On" } else { "Off" },
                        self.snapshot.symmetry_enabled && ruler.is_some(),
                        |this, cx| {
                            let enabled = !this.snapshot.symmetry_enabled;
                            ActiveCanvas::update(cx, |canvas, cx| canvas.set_symmetry_enabled(enabled, cx));
                            this.refresh(cx);
                        },
                        cx,
                    ))
                    .child(self.button(
                        "tool-symmetry-remove",
                        "Remove",
                        false,
                        |this, cx| {
                            ActiveCanvas::update(cx, |canvas, cx| canvas.remove_symmetry(cx));
                            this.refresh(cx);
                        },
                        cx,
                    ))
                    .when(ruler.is_none(), |this| {
                        this.child(
                            div()
                                .text_color(colors().muted_foreground)
                                .child("Press the canvas to place"),
                        )
                    }),
            )
            .child(self.choice(
                "tool-symmetry-kind",
                "Type",
                current.mirror,
                &[(true, "Mirror"), (false, "Rotate")],
                |this, mirror, cx| {
                    this.update_symmetry(
                        move |ruler| {
                            ruler.mirror = mirror;
                            *ruler = ruler.normalized();
                        },
                        cx,
                    )
                },
                cx,
            ))
            .child(
                self.row()
                    .child(self.label("Lines"))
                    .child(self.button(
                        "tool-symmetry-fewer",
                        "-",
                        false,
                        |this, cx| {
                            this.update_symmetry(
                                |ruler| {
                                    let step = if ruler.mirror { 2 } else { 1 };
                                    ruler.count = ruler.count.saturating_sub(step).max(MIN_SYMMETRY_LINES);
                                },
                                cx,
                            )
                        },
                        cx,
                    ))
                    .child(self.value(count.to_string()))
                    .child(self.button(
                        "tool-symmetry-more",
                        "+",
                        false,
                        |this, cx| {
                            this.update_symmetry(
                                |ruler| {
                                    let step = if ruler.mirror { 2 } else { 1 };
                                    ruler.count = (ruler.count + step).min(MAX_SYMMETRY_LINES);
                                },
                                cx,
                            )
                        },
                        cx,
                    )),
            )
            .child(
                self.row()
                    .child(self.label("Angle"))
                    .child(self.button(
                        "tool-symmetry-angle-minus",
                        "-15",
                        false,
                        |this, cx| this.update_symmetry(|ruler| ruler.angle = ((ruler.angle / 15.).ceil() - 1.) * 15., cx),
                        cx,
                    ))
                    .child(self.symmetry_input("tool-symmetry-angle", angle))
                    .child(self.button(
                        "tool-symmetry-angle-plus",
                        "+15",
                        false,
                        |this, cx| this.update_symmetry(|ruler| ruler.angle = ((ruler.angle / 15.).floor() + 1.) * 15., cx),
                        cx,
                    ))
                    .child(self.button(
                        "tool-symmetry-vertical",
                        "Vertical",
                        false,
                        |this, cx| this.update_symmetry(|ruler| ruler.angle = 90., cx),
                        cx,
                    ))
                    .child(self.button(
                        "tool-symmetry-horizontal",
                        "Horizontal",
                        false,
                        |this, cx| this.update_symmetry(|ruler| ruler.angle = 0., cx),
                        cx,
                    )),
            )
            .child(
                self.row()
                    .child(self.label("Center"))
                    .child(self.symmetry_input("tool-symmetry-x", x))
                    .child(self.symmetry_input("tool-symmetry-y", y)),
            )
            .child(
                self.row()
                    .child(self.label("Place at"))
                    .child(self.button(
                        "tool-symmetry-canvas",
                        "Canvas",
                        false,
                        |this, cx| {
                            ActiveCanvas::update(cx, |canvas, cx| canvas.place_symmetry(SymmetryAnchor::Canvas, cx));
                            this.refresh(cx);
                        },
                        cx,
                    ))
                    .child(self.button(
                        "tool-symmetry-selection",
                        "Selection",
                        false,
                        |this, cx| {
                            ActiveCanvas::update(cx, |canvas, cx| canvas.place_symmetry(SymmetryAnchor::Selection, cx));
                            this.refresh(cx);
                        },
                        cx,
                    ))
                    .child(self.button(
                        "tool-symmetry-layer",
                        "Layer",
                        false,
                        |this, cx| {
                            ActiveCanvas::update(cx, |canvas, cx| canvas.place_symmetry(SymmetryAnchor::Layer, cx));
                            this.refresh(cx);
                        },
                        cx,
                    )),
            )
            .child(
                div()
                    .text_color(colors().muted_foreground)
                    .child("Drag the centre to move, a handle to turn. Shift snaps 15°, Alt skips snapping."),
            )
    }

    fn update_liquify(&mut self, change: impl FnOnce(&mut LiquifySettings), cx: &mut Context<Self>) {
        self.update_tools(
            |tools| {
                let mut settings = tools.liquify_settings();
                change(&mut settings);
                tools.set_liquify_settings(settings);
            },
            cx,
        )
    }

    fn liquify_options(&self, cx: &mut Context<Self>) -> Div {
        self.column(8.)
            .child(self.slider_row(Slot::LiquifySize, None, cx))
            .child(self.slider_row(Slot::LiquifyStrength, None, cx))
    }

    fn rotate_options(&self, cx: &mut Context<Self>) -> Div {
        let rotation = self.snapshot.rotation;
        self.row()
            .child(self.label("Angle"))
            .child(self.button(
                "tool-rotate-minus",
                "-15",
                false,
                |this, cx| this.rotate(|degrees| ((degrees / 15.).ceil() - 1.) * 15., cx),
                cx,
            ))
            .child(self.value(format!("{}°", rotation.round() as i32)))
            .child(self.button(
                "tool-rotate-plus",
                "+15",
                false,
                |this, cx| this.rotate(|degrees| ((degrees / 15.).floor() + 1.) * 15., cx),
                cx,
            ))
            .child(self.button(
                "tool-rotate-reset",
                "Reset",
                rotation == 0.,
                |this, cx| this.rotate(|_| 0., cx),
                cx,
            ))
    }

    fn select(&mut self, tool: ToolKind, cx: &mut Context<Self>) {
        ToolManager::flush(cx);
        cx.global_mut::<ToolManager>().set_current(tool);
        self.snapshot = Snapshot::read(cx);
        cx.notify();
    }

    fn apply(&mut self, field: Field, value: f64, cx: &mut Context<Self>) {
        let tool = self.snapshot.current;
        let Some(mut settings) = cx.global::<ToolManager>().settings(tool).copied() else {
            return;
        };
        field.set(&mut settings, value);
        cx.global_mut::<ToolManager>().set_settings(tool, settings);
        self.snapshot = Snapshot::read(cx);
        cx.notify();
    }

    fn set_anti_aliasing(&mut self, level: AntiAliasing, cx: &mut Context<Self>) {
        let tool = self.snapshot.current;
        let Some(mut settings) = cx.global::<ToolManager>().settings(tool).copied() else {
            return;
        };
        settings.anti_aliasing = level;
        cx.global_mut::<ToolManager>().set_settings(tool, settings);
        self.refresh(cx);
    }

    fn anti_aliasing_options(&self, cx: &mut Context<Self>) -> Div {
        self.choice(
            "tool-anti-aliasing",
            "Anti-aliasing",
            self.snapshot.brush.anti_aliasing,
            &[
                (AntiAliasing::None, "None"),
                (AntiAliasing::Weak, "Weak"),
                (AntiAliasing::Medium, "Medium"),
                (AntiAliasing::Strong, "Strong"),
            ],
            |this, level, cx| this.set_anti_aliasing(level, cx),
            cx,
        )
    }

    fn apply_pressure(
        &mut self,
        pressure: Pressure,
        change: impl FnOnce(&mut PressureMapping),
        cx: &mut Context<Self>,
    ) {
        let tool = self.snapshot.current;
        let Some(mut settings) = cx.global::<ToolManager>().settings(tool).copied() else {
            return;
        };
        let mapping = pressure.get_mut(&mut settings);
        change(mapping);
        cx.global_mut::<ToolManager>().set_settings(tool, settings);
        self.snapshot = Snapshot::read(cx);
        cx.notify();
    }


    fn set_stabiliser(&mut self, change: impl FnOnce(&mut StabiliserSettings), cx: &mut Context<Self>) {
        let tool = self.snapshot.current;
        let Some(mut settings) = cx.global::<ToolManager>().stabiliser(tool) else {
            return;
        };
        change(&mut settings);
        cx.global_mut::<ToolManager>().set_stabiliser(tool, settings);
        self.refresh(cx);
    }

    fn stabiliser_options(&self, cx: &mut Context<Self>) -> Div {
        let catch_up = self.button(
            "tool-stabiliser-catch-up",
            "Catch up",
            self.snapshot.stabiliser.catch_up,
            |this, cx| this.set_stabiliser(|settings| settings.catch_up = !settings.catch_up, cx),
            cx,
        );
        self.slider_row(Slot::Stabiliser, [catch_up], cx)
    }

    fn name_input(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<InputState> {
        if let Some((input, _)) = &self.preset_name {
            return input.clone();
        }
        let input = cx.new(|cx| InputState::new(window, cx));
        let subscription = cx.subscribe_in(&input, window, |this, input, event, _, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.save_preset(input, cx);
            }
        });
        self.preset_name = Some((input.clone(), subscription));
        input
    }

    fn start_naming(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let tool = self.snapshot.current;
        let name = cx.global::<BrushPresets>().default_name(tool);
        let input = self.name_input(window, cx);
        input.update(cx, |input, cx| {
            input.set_value(name, window, cx);
            input.focus(window, cx);
        });
        self.naming = true;
        cx.notify();
    }

    fn save_preset(&mut self, input: &Entity<InputState>, cx: &mut Context<Self>) {
        let name = input.read(cx).value().trim().to_string();
        if name.is_empty() {
            return;
        }
        BrushPresets::save_as_new(self.snapshot.current, name, cx);
        self.naming = false;
        cx.notify();
    }

    fn preset_options(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let tool = self.snapshot.current;
        let presets = cx.global::<BrushPresets>();
        let selected = presets.selected(tool).map(|preset| preset.id.clone());
        let edited = presets.selected(tool).is_some_and(|preset| preset.is_edited());
        let deletable = presets.presets(tool).len() > 1;
        let entries: Vec<(String, String, bool)> = presets
            .presets(tool)
            .iter()
            .map(|preset| (preset.id.clone(), preset.name.clone(), preset.is_edited()))
            .collect();
        let list = self.row().flex_wrap().children(entries.into_iter().enumerate().map(
            |(index, (id, name, changed))| {
                let active = selected.as_deref() == Some(id.as_str());
                self.button(
                    ("tool-brush-preset", index),
                    if changed { format!("{name} *") } else { name },
                    active,
                    move |this, cx| {
                        BrushPresets::select(this.snapshot.current, &id, cx);
                        this.refresh(cx);
                        cx.notify();
                    },
                    cx,
                )
            },
        ));
        let actions = if self.naming {
            let input = self.name_input(window, cx);
            let field = InputBase::new("tool-preset-name")
                .flex_1()
                .min_w(px(80.))
                .h(px(28.))
                .px(px(6.))
                .flex()
                .items_center()
                .rounded(radius())
                .border_1()
                .border_color(colors().input)
                .styles(|styles| styles.focused(|style| style.border_color(colors().ring)))
                .on_mouse_down(MouseButton::Left, {
                    let input = input.clone();
                    move |_, window, cx| input.update(cx, |input, cx| input.focus(window, cx))
                })
                .child(Input::new(&input));
            self.row()
                .child(field)
                .child(self.button(
                    "tool-preset-save",
                    "Save",
                    false,
                    move |this, cx| this.save_preset(&input, cx),
                    cx,
                ))
                .child(self.button(
                    "tool-preset-cancel",
                    "Cancel",
                    false,
                    |this, cx| {
                        this.naming = false;
                        cx.notify();
                    },
                    cx,
                ))
        } else {
            self.row()
                .child(self.window_button(
                    "tool-preset-save-as",
                    "Save as…",
                    false,
                    |this, window, cx| this.start_naming(window, cx),
                    cx,
                ))
                .child(self.button(
                    "tool-preset-reset-point",
                    "Set default",
                    false,
                    |this, cx| {
                        BrushPresets::set_reset_point(this.snapshot.current, cx);
                        cx.notify();
                    },
                    cx,
                ))
                .when(edited, |this| {
                    this.child(self.button(
                        "tool-preset-reset",
                        "Reset",
                        false,
                        |this, cx| {
                            BrushPresets::reset(this.snapshot.current, cx);
                            this.refresh(cx);
                            cx.notify();
                        },
                        cx,
                    ))
                })
                .when(deletable, |this| {
                    this.child(self.button(
                        "tool-preset-delete",
                        "Delete",
                        false,
                        |this, cx| {
                            BrushPresets::delete_selected(this.snapshot.current, cx);
                            this.refresh(cx);
                            cx.notify();
                        },
                        cx,
                    ))
                })
        };
        self.column(4.)
            .child(div().text_color(colors().foreground).child("Presets"))
            .child(list)
            .child(actions)
    }

    fn pen_options(&self, cx: &mut Context<Self>) -> Div {
        let open = self.pen_open;
        let header = self.button(
            "pen-section",
            if open { "Pen pressure ▾" } else { "Pen pressure ▸" },
            false,
            |this, cx| {
                this.pen_open = !this.pen_open;
                cx.notify();
            },
            cx,
        );
        self.column(4.)
            .child(self.row().child(header))
            .when(open, |this| this.child(self.calibration_graph.clone()))
            .when(open && cfg!(target_os = "ios"), |this| {
                let estimates = cx.global::<PenSettings>().estimates();
                this.child(self.row().child(self.button(
                    "pen-estimates",
                    "Estimated pressure",
                    estimates,
                    |_, cx| {
                        let enabled = cx.global::<PenSettings>().estimates();
                        PenSettings::set_estimates(!enabled, cx);
                        cx.notify();
                    },
                    cx,
                )))
            })
    }

    fn button(
        &self,
        id: impl Into<ElementId>,
        content: impl IntoElement,
        selected: bool,
        on_click: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        self.window_button(id, content, selected, move |this, _, cx| on_click(this, cx), cx)
    }

    fn window_button(
        &self,
        id: impl Into<ElementId>,
        content: impl IntoElement,
        selected: bool,
        on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        div()
            .id(id)
            .min_w(px(28.))
            .h(px(28.))
            .px(px(8.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(radius())
            .border_1()
            .border_color(colors().border)
            .text_color(colors().foreground)
            .bg(if selected {
                colors().primary
            } else {
                colors().secondary
            })
            .hover(|this| this.border_color(colors().input))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                on_click(this, window, cx);
            }))
            .child(content)
    }

    fn field(&self, field: Field, cx: &mut Context<Self>) -> impl IntoElement {
        let pressure = Pressure::of(field)
            .map(|pressure| (pressure, pressure.get(&self.snapshot.brush).enabled));
        let mut extras = Vec::new();
        let mut graph = None;
        if let Some((pressure, enabled)) = pressure {
            extras.push(self.button(
                ("tool-pressure-toggle", pressure as usize),
                "Pressure",
                enabled,
                move |this, cx| {
                    this.apply_pressure(pressure, |mapping| mapping.enabled = !mapping.enabled, cx)
                },
                cx,
            ));
            if enabled {
                let index = pressure as usize;
                let open = self.curve_open[index];
                extras.push(self.button(
                    ("tool-pressure-curve", index),
                    if open { "▾" } else { "▸" },
                    false,
                    move |this, cx| {
                        this.curve_open[index] = !this.curve_open[index];
                        cx.notify();
                    },
                    cx,
                ));
                if open {
                    graph = Some(match pressure {
                        Pressure::Size => self.size_graph.clone(),
                        Pressure::Flow => self.flow_graph.clone(),
                        Pressure::Opacity => self.opacity_graph.clone(),
                    });
                }
            }
        }
        self.column(4.)
            .child(self.slider_row(Slot::Brush(field), extras, cx))
            .children(graph)
    }
}

impl Render for ToolOptionsPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_sliders(window, cx);
        let snapshot = self.snapshot;
        let brush = matches!(snapshot.current, ToolKind::Brush | ToolKind::Eraser).then(|| {
            [
                self.preset_options(window, cx).into_any_element(),
                self.divider().into_any_element(),
                self.column(8.)
                    .children(Field::ALL.map(|field| self.field(field, cx).into_any_element()))
                    .child(self.anti_aliasing_options(cx))
                    .child(self.stabiliser_options(cx))
                    .into_any_element(),
                self.divider().into_any_element(),
                self.pen_options(cx).into_any_element(),
            ]
        });
        div()
            .id("tool-options")
            .size_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(12.))
            .p(px(12.))
            .child(
                div()
                    .flex()
                    .gap(px(4.))
                    .flex_wrap()
                    .children(TOOLS.iter().enumerate().map(|(index, &tool)| {
                        let path = tool_icon(tool);
                        self.button(
                            ("tool-select", index),
                            match path {
                                Some(path) => {
                                    icon(path, 24., 24., colors().foreground).into_any_element()
                                }
                                None => tool_name(tool).into_any_element(),
                            },
                            snapshot.current == tool,
                            move |this, cx| this.select(tool, cx),
                            cx,
                        )
                        .when(path.is_some(), |this| this.w(px(28.)).px(px(0.)))
                        .into_any_element()
                    }))
                    .when(snapshot.effective != snapshot.current, |this| {
                        this.child(
                            div()
                                .h(px(28.))
                                .flex()
                                .items_center()
                                .text_color(colors().muted_foreground)
                                .child(format!("({})", tool_name(snapshot.effective))),
                        )
                    }),
            )
            .child(self.divider())
            .map(|this| match snapshot.current {
                ToolKind::Brush | ToolKind::Eraser => this.children(brush.into_iter().flatten()),
                ToolKind::Eyedropper => this.child(self.eyedropper_options(cx)),
                ToolKind::Zoom => this.child(self.zoom_options(cx)),
                ToolKind::Rotate => this.child(self.rotate_options(cx)),
                ToolKind::Hand | ToolKind::Move => this.child(empty_hint("No options")),
                ToolKind::Select => this.child(self.select_options(cx)),
                ToolKind::Fill => this.child(self.fill_options(cx)),
                ToolKind::Transform => this.child(self.transform_options(cx)),
                ToolKind::Liquify => this.child(self.liquify_options(cx)),
                ToolKind::Symmetry => this.child(self.symmetry_options(window, cx)),
            })
    }
}
