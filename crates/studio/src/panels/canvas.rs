mod view;

use std::time::Instant;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyWindowHandle, App, Bounds, ContentMask, Context, CursorStyle, DispatchPhase, Entity,
    FocusHandle, InteractiveElement, IntoElement, KeyDownEvent, KeyUpEvent,
    Modifiers, ModifiersChangedEvent, MouseButton, MouseDownEvent, MouseExitEvent, MouseMoveEvent,
    MouseUpEvent, ParentElement, PenEvent, PenPhase, PenSample, PenTip, PinchEvent, Pixels, Point,
    Render, ScrollEvent, StatefulInteractiveElement, Styled, Subscription, TouchId, Window, black,
    canvas, div, fill, point, px, size, white,
};
use euclid::Vector2D;
use studio_core::{
    document::{Document, DocumentEvent},
    space::DocumentPoint,
    tool::{self, Pointer, ToolEvent, ToolSample},
};

use crate::{
    documents::{DocumentChanged, DocumentManager},
    shortcut::{
        ActualSize, BrushTool, CANVAS, HandTool, HoldTarget, ShortcutManager, SwapColors,
        ToggleTransparent, ZoomIn, ZoomOut,
    },
    tools::{ToolKind, ToolManager},
};

use studio_shell::{
    theme::{colors, radius},
    widgets::icon,
};

use view::CanvasView;

const ZOOM_STEPS: [f32; 5] = [0.5, 1., 2., 4., 8.];

const MIN_ZOOM: f32 = 1. / 32.;

const MAX_ZOOM: f32 = 64.;

#[derive(Clone, Copy, PartialEq)]
enum StrokeInput {
    Mouse,
    Pen(TouchId),
}

struct OutlineRun {
    row: i64,
    start: i64,
    end: i64,
    white: bool,
}

pub struct CanvasPanel {
    zoom: f32,
    playing: bool,
    document: Option<Entity<Document>>,
    pan: Option<Point<f32>>,
    bounds: Option<Bounds<Pixels>>,
    drag: Option<(MouseButton, Point<Pixels>)>,
    pen_drag: Option<(TouchId, Point<Pixels>)>,
    stroke: Option<StrokeInput>,
    pointer: Option<Point<Pixels>>,
    epoch: Instant,
    view: CanvasView,
    focus: FocusHandle,
    watched: Option<(AnyWindowHandle, [Subscription; 2])>,
    outline: Option<(i64, Vec<OutlineRun>)>,
    _document: Vec<Subscription>,
}

impl CanvasPanel {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let document = cx.global::<DocumentManager>().active();
        let subscription = document
            .as_ref()
            .map(|document| {
                vec![
                    cx.observe(document, |_, _, cx| cx.notify()),
                    cx.subscribe(document, |this, _, event: &DocumentChanged, _| {
                        if let DocumentEvent::TilesChanged(change) = &event.0 {
                            this.view.forget(change);
                        }
                    }),
                ]
            })
            .unwrap_or_default();
        Self {
            zoom: 1.,
            playing: false,
            document,
            pan: None,
            bounds: None,
            drag: None,
            pen_drag: None,
            stroke: None,
            pointer: None,
            epoch: Instant::now(),
            view: CanvasView::new(),
            focus: cx.focus_handle(),
            watched: None,
            outline: None,
            _document: subscription,
        }
    }

    fn toggle_play(&mut self, cx: &mut Context<Self>) {
        self.playing = !self.playing;
        cx.notify();
    }

    fn cycle_zoom(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let next = ZOOM_STEPS
            .iter()
            .position(|step| *step > self.zoom)
            .unwrap_or(0);
        self.zoom_centred(ZOOM_STEPS[next], window, cx);
    }

    fn zoom_centred(&mut self, zoom: f32, window: &mut Window, cx: &mut Context<Self>) {
        let centre = self.bounds.map(|bounds| bounds.center());
        self.zoom_to(zoom, centre, window);
        cx.notify();
    }

    fn zoom_in(&mut self, _: &ZoomIn, window: &mut Window, cx: &mut Context<Self>) {
        let level = (self.zoom.log2() + 1e-3).floor() + 1.;
        self.zoom_centred(level.exp2(), window, cx);
    }

    fn zoom_out(&mut self, _: &ZoomOut, window: &mut Window, cx: &mut Context<Self>) {
        let level = (self.zoom.log2() - 1e-3).ceil() - 1.;
        self.zoom_centred(level.exp2(), window, cx);
    }

    fn actual_size(&mut self, _: &ActualSize, window: &mut Window, cx: &mut Context<Self>) {
        self.zoom_centred(1., window, cx);
    }

    fn zoom_to(&mut self, zoom: f32, anchor: Option<Point<Pixels>>, window: &Window) {
        let zoom = zoom.clamp(MIN_ZOOM, MAX_ZOOM);
        if let (Some(pan), Some(bounds), Some(anchor)) = (self.pan, self.bounds, anchor) {
            let scale_factor = window.scale_factor();
            let local = point(
                f32::from(anchor.x - bounds.origin.x) * scale_factor,
                f32::from(anchor.y - bounds.origin.y) * scale_factor,
            );
            let ratio = zoom / self.zoom;
            self.pan = Some(point(
                local.x - (local.x - pan.x) * ratio,
                local.y - (local.y - pan.y) * ratio,
            ));
        }
        self.zoom = zoom;
    }

    fn pan_by(&mut self, delta: Point<Pixels>, window: &Window) {
        let scale_factor = window.scale_factor();
        if let Some(pan) = self.pan {
            self.pan = Some(point(
                pan.x + f32::from(delta.x) * scale_factor,
                pan.y + f32::from(delta.y) * scale_factor,
            ));
        }
    }

    fn scroll(&mut self, event: &ScrollEvent, window: &mut Window, cx: &mut Context<Self>) {
        let delta = event.delta.pixel_delta(
            window.line_height(),
            self.bounds.map_or_else(|| window.viewport_size(), |bounds| bounds.size),
        );
        if event.modifiers.secondary(cx) {
            let factor = (f32::from(delta.y) / 120.).exp2();
            self.zoom_to(self.zoom * factor, Some(event.position), window);
        } else {
            self.pan_by(delta, window);
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn pinch(&mut self, event: &PinchEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.zoom_to(self.zoom * (1. + event.delta), Some(event.position), window);
        cx.notify();
    }

    fn key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if ShortcutManager::key_down(CANVAS, event, cx) {
            cx.stop_propagation();
            cx.notify();
        }
    }

    fn key_up(&mut self, event: &KeyUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if ShortcutManager::key_up(event, cx) {
            cx.stop_propagation();
            cx.notify();
        }
    }

    fn brush_tool(&mut self, _: &BrushTool, _: &mut Window, cx: &mut Context<Self>) {
        ToolManager::flush(cx);
        cx.global_mut::<ToolManager>().set_current(ToolKind::Brush);
        cx.notify();
    }

    fn hand_tool(&mut self, _: &HandTool, _: &mut Window, cx: &mut Context<Self>) {
        ToolManager::flush(cx);
        cx.global_mut::<ToolManager>().set_current(ToolKind::Hand);
        cx.notify();
    }

    fn swap_colors(&mut self, _: &SwapColors, _: &mut Window, cx: &mut Context<Self>) {
        cx.global_mut::<ToolManager>().swap_slots();
    }

    fn toggle_transparent(&mut self, _: &ToggleTransparent, _: &mut Window, cx: &mut Context<Self>) {
        cx.global_mut::<ToolManager>().toggle_transparent();
    }

    fn to_document(&self, position: Point<Pixels>, window: &Window) -> Option<DocumentPoint> {
        let (Some(pan), Some(bounds)) = (self.pan, self.bounds) else {
            return None;
        };
        let scale_factor = window.scale_factor() as f64;
        let scale = self.zoom as f64 * scale_factor;
        let local = position - bounds.origin;
        Some(DocumentPoint::new(
            (f32::from(local.x) as f64 * scale_factor - pan.x as f64) / scale,
            (f32::from(local.y) as f64 * scale_factor - pan.y as f64) / scale,
        ))
    }

    fn mouse_sample(&self, position: Point<Pixels>, window: &Window) -> Option<ToolSample> {
        Some(ToolSample {
            position: self.to_document(position, window)?,
            pressure: None,
            tilt: None,
            rotation: None,
            timestamp: self.epoch.elapsed().as_secs_f64(),
        })
    }

    fn pen_samples<'a>(
        &self,
        samples: impl IntoIterator<Item = &'a PenSample>,
        window: &Window,
    ) -> Vec<ToolSample> {
        samples
            .into_iter()
            .filter_map(|sample| {
                Some(ToolSample {
                    position: self.to_document(sample.position, window)?,
                    pressure: Some(sample.pressure),
                    tilt: sample.tilt.map(|tilt| Vector2D::new(tilt.x, tilt.y)),
                    rotation: sample.rotation,
                    timestamp: sample.timestamp.as_secs_f64(),
                })
            })
            .collect()
    }

    fn begin_stroke(
        &mut self,
        input: StrokeInput,
        pointer: Pointer,
        sample: ToolSample,
        modifiers: Modifiers,
        cx: &mut Context<Self>,
    ) {
        self.stroke = Some(input);
        ShortcutManager::freeze(cx);
        ToolManager::queue(
            ToolEvent::Begin {
                pointer,
                sample,
                modifiers: tool::Modifiers {
                    control: modifiers.control,
                    alt: modifiers.alt,
                    shift: modifiers.shift,
                    platform: modifiers.platform,
                },
            },
            cx,
        );
        cx.notify();
    }

    fn update_stroke(
        &mut self,
        samples: Vec<ToolSample>,
        predicted: Vec<ToolSample>,
        cx: &mut Context<Self>,
    ) {
        ToolManager::queue(ToolEvent::Update { samples, predicted }, cx);
        cx.notify();
    }

    fn finish_stroke(&mut self, event: ToolEvent, cx: &mut Context<Self>) {
        if self.stroke.take().is_some() {
            ToolManager::queue(event, cx);
            ToolManager::flush(cx);
            ShortcutManager::thaw(cx);
            cx.notify();
        }
    }

    fn set_pointer(&mut self, pointer: Option<Point<Pixels>>, cx: &mut Context<Self>) {
        let pointer = pointer.filter(|pointer| {
            self.bounds.is_some_and(|bounds| bounds.contains(pointer))
        });
        if self.pointer == pointer {
            return;
        }
        let shown = |pointer: Option<Point<Pixels>>| {
            pointer.is_some() && cx.global::<ToolManager>().effective() == ToolKind::Brush
        };
        let repaint = shown(self.pointer) || shown(pointer);
        self.pointer = pointer;
        if repaint {
            cx.notify();
        }
    }

    fn pen(&mut self, event: &PenEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event.phase {
            PenPhase::Exited => self.set_pointer(None, cx),
            _ => self.set_pointer(Some(event.position()), cx),
        }
        let stroking = self.stroke == Some(StrokeInput::Pen(event.id));
        let dragging = self.pen_drag.is_some_and(|(id, _)| id == event.id);
        match event.phase {
            PenPhase::Down => {
                window.focus(&self.focus, cx);
                if self.drag.is_some() || self.pen_drag.is_some() || self.stroke.is_some() {
                    return;
                }
                match cx.global::<ToolManager>().effective() {
                    ToolKind::Hand => {
                        window.prevent_default();
                        self.pen_drag = Some((event.id, event.position()));
                        ShortcutManager::freeze(cx);
                    }
                    ToolKind::Brush => {
                        let samples = self.pen_samples(&event.samples, window);
                        let Some((first, rest)) = samples.split_first() else {
                            return;
                        };
                        window.prevent_default();
                        let pointer = match event.tip {
                            PenTip::Tip => Pointer::PenTip,
                            PenTip::Eraser => Pointer::PenEraser,
                        };
                        self.begin_stroke(
                            StrokeInput::Pen(event.id),
                            pointer,
                            *first,
                            event.modifiers,
                            cx,
                        );
                        let predicted = self.pen_samples(&event.predicted, window);
                        if !rest.is_empty() || !predicted.is_empty() {
                            self.update_stroke(rest.to_vec(), predicted, cx);
                        }
                    }
                }
            }
            PenPhase::Moved if stroking => {
                let samples = self.pen_samples(&event.samples, window);
                let predicted = self.pen_samples(&event.predicted, window);
                self.update_stroke(samples, predicted, cx);
            }
            PenPhase::Moved if dragging => {
                if let Some((id, last)) = self.pen_drag {
                    self.pan_by(event.position() - last, window);
                    self.pen_drag = Some((id, event.position()));
                    cx.notify();
                }
            }
            PenPhase::Entered | PenPhase::Moved => {
                if let Some(sample) = self.pen_samples(event.samples.last(), window).pop() {
                    ToolManager::queue(ToolEvent::Hover(sample), cx);
                }
            }
            PenPhase::Up | PenPhase::Cancelled if dragging => {
                self.pen_drag = None;
                ShortcutManager::thaw(cx);
                cx.notify();
            }
            PenPhase::Up if stroking => {
                let samples = self.pen_samples(&event.samples, window);
                if !samples.is_empty() {
                    self.update_stroke(samples, Vec::new(), cx);
                }
                self.finish_stroke(ToolEvent::End, cx);
            }
            PenPhase::Cancelled if stroking => self.finish_stroke(ToolEvent::Cancel, cx),
            PenPhase::Exited => {
                ToolManager::queue(ToolEvent::Leave, cx);
            }
            PenPhase::Up | PenPhase::Cancelled | PenPhase::Revised => {}
        }
    }

    fn modifiers_changed(
        &mut self,
        event: &ModifiersChangedEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        ShortcutManager::modifiers_changed(CANVAS, event, cx);
        cx.notify();
    }

    fn mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        ShortcutManager::mouse_down(CANVAS, event.button, cx);
        cx.notify();
        if self.drag.is_some() || self.pen_drag.is_some() || self.stroke.is_some() {
            return;
        }
        let tools = cx.global::<ToolManager>();
        let effective = tools.effective();
        if tools.top() == Some(HoldTarget::Pan)
            || (effective == ToolKind::Hand && event.button == MouseButton::Left)
        {
            self.drag = Some((event.button, event.position));
            ShortcutManager::freeze(cx);
        } else if effective == ToolKind::Brush
            && event.button == MouseButton::Left
            && let Some(sample) = self.mouse_sample(event.position, window)
        {
            self.begin_stroke(StrokeInput::Mouse, Pointer::Mouse, sample, event.modifiers, cx);
        }
    }

    fn drag_to(&mut self, event: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.set_pointer(Some(event.position), cx);
        if self.stroke == Some(StrokeInput::Mouse) {
            if event.pressed_button != Some(MouseButton::Left) {
                self.finish_stroke(ToolEvent::End, cx);
            } else if let Some(sample) = self.mouse_sample(event.position, window) {
                self.update_stroke(vec![sample], Vec::new(), cx);
            }
            return;
        }
        let Some((button, last)) = self.drag else {
            if self.stroke.is_none()
                && self.pen_drag.is_none()
                && self.bounds.is_some_and(|bounds| bounds.contains(&event.position))
                && let Some(sample) = self.mouse_sample(event.position, window)
            {
                ToolManager::queue(ToolEvent::Hover(sample), cx);
            }
            return;
        };
        if event.pressed_button != Some(button) {
            self.end_drag(cx);
            return;
        }
        self.pan_by(event.position - last, window);
        self.drag = Some((button, event.position));
        cx.notify();
    }

    fn mouse_up(&mut self, event: &MouseUpEvent, cx: &mut Context<Self>) {
        if self.drag.is_some_and(|(button, _)| button == event.button) {
            self.end_drag(cx);
        }
        if self.stroke == Some(StrokeInput::Mouse) && event.button == MouseButton::Left {
            self.finish_stroke(ToolEvent::End, cx);
        }
        ShortcutManager::mouse_up(event.button, cx);
        cx.notify();
    }

    fn end_drag(&mut self, cx: &mut App) {
        if self.drag.take().is_some() {
            ShortcutManager::thaw(cx);
        }
    }

    fn watch_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let handle = window.window_handle();
        if self.watched.as_ref().is_some_and(|(watched, _)| *watched == handle) {
            return;
        }
        let activation = cx.observe_window_activation(window, |_, window, cx| {
            if !window.is_window_active() {
                ToolManager::flush(cx);
                ShortcutManager::release_all(cx);
                cx.notify();
            }
        });
        let focus = cx.on_focus_out(&self.focus, window, |_, _, _, cx| {
            ShortcutManager::release_all(cx);
            cx.notify();
        });
        self.watched = Some((handle, [activation, focus]));
    }

    fn paint(&mut self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let scale_factor = window.scale_factor();
        let scale = self.zoom * scale_factor;
        self.bounds = Some(bounds);
        self.watch_window(window, cx);
        ToolManager::flush(cx);
        let Some(document) = self.document.clone() else {
            return;
        };
        let size = document.read(cx).size();
        let pan = *self.pan.get_or_insert_with(|| {
            point(
                ((f32::from(bounds.size.width) * scale_factor - size.width as f32 * scale) / 2.)
                    .round(),
                ((f32::from(bounds.size.height) * scale_factor - size.height as f32 * scale) / 2.)
                    .round(),
            )
        });

        let view = &mut self.view;
        if let Err(error) = document.update(cx, |document, _| {
            view.paint(bounds, window, document, pan, scale)
        }) {
            eprintln!("painting canvas: {error:#}");
        }
        self.paint_outline(bounds, window, cx);

        let entity = cx.entity().downgrade();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
            if phase == DispatchPhase::Bubble {
                entity
                    .update(cx, |this, cx| this.drag_to(event, window, cx))
                    .ok();
            }
        });
        let entity = cx.entity().downgrade();
        window.on_mouse_event(move |_: &MouseExitEvent, phase, _, cx| {
            if phase == DispatchPhase::Bubble {
                entity.update(cx, |this, cx| this.set_pointer(None, cx)).ok();
            }
        });
        let entity = cx.entity().downgrade();
        window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
            if phase == DispatchPhase::Bubble {
                entity.update(cx, |this, cx| this.mouse_up(event, cx)).ok();
            }
        });
    }
}

impl CanvasPanel {
    fn paint_outline(&mut self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pointer) = self.pointer else {
            return;
        };
        let tools = cx.global::<ToolManager>();
        if tools.effective() != ToolKind::Brush {
            return;
        }
        let scale_factor = window.scale_factor();
        let diameter = (tools.brush_settings().size as f32 * self.zoom * scale_factor)
            .round()
            .max(4.);
        let origin = point(
            (f32::from(pointer.x) * scale_factor - diameter / 2.).round(),
            (f32::from(pointer.y) * scale_factor - diameter / 2.).round(),
        );
        let diameter = diameter as i64;
        if self.outline.as_ref().is_none_or(|(cached, _)| *cached != diameter) {
            self.outline = Some((diameter, outline_runs(diameter)));
        }
        let Some((_, runs)) = &self.outline else {
            return;
        };
        window.with_content_mask(Some(ContentMask { bounds, ..Default::default() }), |window| {
            for run in runs {
                window.paint_quad(fill(
                    Bounds::new(
                        point(
                            px((origin.x + run.start as f32) / scale_factor),
                            px((origin.y + run.row as f32) / scale_factor),
                        ),
                        size(
                            px((run.end - run.start) as f32 / scale_factor),
                            px(1. / scale_factor),
                        ),
                    ),
                    if run.white { white() } else { black() },
                ));
            }
        });
    }
}

const HORIZONTAL: [(i64, i64); 2] = [(-1, 0), (1, 0)];
const VERTICAL: [(i64, i64); 2] = [(0, -1), (0, 1)];
const SIDES: [(i64, i64); 4] = [(-1, 0), (1, 0), (0, -1), (0, 1)];
const NEIGHBOURS: [(i64, i64); 8] = [(-1, -1), (0, -1), (1, -1), (-1, 0), (1, 0), (-1, 1), (0, 1), (1, 1)];

fn outline_runs(diameter: i64) -> Vec<OutlineRun> {
    let side = (diameter + 2) as usize;
    let traced = ring_pixels(diameter);
    let is_traced = |x: i64, y: i64| outline_cell(diameter, x, y).is_some_and(|i| traced[i]);
    let count = |x: i64, y: i64, offsets: &[(i64, i64)]| {
        offsets.iter().filter(|(dx, dy)| is_traced(x + dx, y + dy)).count()
    };
    let mut pixels: Vec<Option<bool>> = vec![None; side * side];
    for y in 0..diameter {
        for x in 0..diameter {
            let elbow = count(x, y, &HORIZONTAL) == 1
                && count(x, y, &VERTICAL) == 1
                && count(x, y, &NEIGHBOURS) == 2;
            if is_traced(x, y) && !elbow {
                pixels[outline_cell(diameter, x, y).unwrap()] = Some(true);
            }
        }
    }
    let span = diameter - 1;
    for y in 0..diameter {
        for x in 0..diameter {
            if pixels[outline_cell(diameter, x, y).unwrap()] != Some(true) {
                continue;
            }
            for (dx, dy) in SIDES {
                let (qx, qy) = (x + dx, y + dy);
                let (ex, ey) = (2 * qx - span, 2 * qy - span);
                if let Some(i) = outline_cell(diameter, qx, qy)
                    && pixels[i].is_none()
                    && ex * ex + ey * ey > span * span
                {
                    pixels[i] = Some(false);
                }
            }
        }
    }
    let mut runs = Vec::new();
    for (row, line) in (-1..).zip(pixels.chunks(side)) {
        let mut start = -1;
        for group in line.chunk_by(|a, b| a == b) {
            let end = start + group.len() as i64;
            if let Some(white) = group[0] {
                runs.push(OutlineRun { row, start, end, white });
            }
            start = end;
        }
    }
    runs
}

fn ring_pixels(diameter: i64) -> Vec<bool> {
    let side = (diameter + 2) as usize;
    let mut ring = vec![false; side * side];
    let span = diameter - 1;
    let odd = diameter % 2;
    let mut u = 1 - odd;
    loop {
        let v = 2 * (((span * span - u * u).max(0).isqrt() + odd) / 2) + 1 - odd;
        if u > v {
            break;
        }
        for (a, b) in [(u, v), (v, u)] {
            for (sa, sb) in [(1, 1), (1, -1), (-1, 1), (-1, -1)] {
                if let Some(i) = outline_cell(diameter, (span + sa * a) / 2, (span + sb * b) / 2) {
                    ring[i] = true;
                }
            }
        }
        u += 2;
    }
    ring
}

fn outline_cell(diameter: i64, x: i64, y: i64) -> Option<usize> {
    let range = -1..=diameter;
    (range.contains(&x) && range.contains(&y)).then(|| ((y + 1) * (diameter + 2) + x + 1) as usize)
}

impl Render for CanvasPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entity = cx.entity();
        let brush = cx.global::<ToolManager>().effective() == ToolKind::Brush;

        div()
            .id("canvas")
            .size_full()
            .relative()
            .track_focus(&self.focus)
            .key_context(CANVAS)
            .on_key_down(cx.listener(Self::key_down))
            .on_key_up(cx.listener(Self::key_up))
            .on_modifiers_changed(cx.listener(Self::modifiers_changed))
            .on_action(cx.listener(Self::zoom_in))
            .on_action(cx.listener(Self::zoom_out))
            .on_action(cx.listener(Self::actual_size))
            .on_action(cx.listener(Self::brush_tool))
            .on_action(cx.listener(Self::hand_tool))
            .on_action(cx.listener(Self::swap_colors))
            .on_action(cx.listener(Self::toggle_transparent))
            .on_pen(cx.listener(Self::pen))
            .when(brush, |this| this.cursor(CursorStyle::None))
            .on_scroll(cx.listener(Self::scroll))
            .on_pinch(cx.listener(Self::pinch))
            .on_any_mouse_down(cx.listener(Self::mouse_down))
            .child(
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, cx| {
                        entity.update(cx, |this, cx| this.paint(bounds, window, cx));
                    },
                )
                .absolute()
                .size_full(),
            )
            .child(
                div()
                    .id("canvas-play")
                    .absolute()
                    .left(px(11.))
                    .bottom(px(10.))
                    .size(px(24.))
                    .rounded(radius())
                    .border_1()
                    .border_color(colors().input)
                    .flex()
                    .items_center()
                    .justify_center()
                    .when(self.playing, |this| this.bg(colors().primary))
                    .child(icon("icons/play_arrow.svg", 16., 16., colors().foreground))
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_play(cx))),
            )
            .child(
                div()
                    .id("canvas-zoom")
                    .absolute()
                    .right(px(9.))
                    .bottom(px(10.))
                    .w(px(56.))
                    .h(px(24.))
                    .rounded(radius())
                    .border_1()
                    .border_color(colors().input)
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(colors().foreground)
                    .child(format!("{}%", (self.zoom * 100.).round() as i32))
                    .on_click(cx.listener(|this, _, window, cx| this.cycle_zoom(window, cx))),
            )
    }
}
