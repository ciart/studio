mod edit;
mod symmetry;
mod view;

use std::collections::HashSet;
use std::time::{Duration, Instant};

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyWindowHandle, App, BorrowAppContext as _, Bounds, ContentMask, Context, CursorStyle, DispatchPhase, Entity,
    FocusHandle, Hitbox, HitboxBehavior, InteractiveElement, IntoElement, KeyDownEvent, KeyUpEvent,
    Modifiers, ModifiersChangedEvent, MouseButton, MouseDownEvent, MouseExitEvent, MouseMoveEvent,
    MouseUpEvent, ParentElement, PenAxes, PenEvent, PenPhase, PenSample, PenTip, PinchEvent, Pixels, Point,
    Render, ScrollEvent, StatefulInteractiveElement, Styled, Subscription, Task, TouchDragEvent, TouchId, TouchPhase, WeakEntity,
    Window, black, canvas, div, fill, point, px, size, white, Global,
};
use euclid::Vector2D;
use studio_core::{
    document::{Document, DocumentEvent},
    space::DocumentPoint,
    tool::{self, Pointer, ToolEvent, ToolSample, eyedropper},
    layer::LayerId,
};

use crate::{
    documents::{DocumentChanged, DocumentManager, Undo},
    shortcut::{
        ActualSize, ApplyTransform, BrushTool, CANVAS, CancelTransform, Deselect, EraserTool,
        EyedropperTool, FillTool, HandTool, HoldTarget, LiquifyTool, MoveTool, RotateTool,
        SelectTool, ShortcutManager, SwapColors, SymmetryTool, ToggleSymmetry, ToggleTransparent, TransformTool, ZoomIn,
        ZoomOut, ZoomTool,
    },
    pen::PenSettings,
    tools::{ToolKind, ToolManager},
};

use studio_shell::{
    theme::{colors, radius},
    widgets::icon,
};

pub use symmetry::SymmetryAnchor;
use view::CanvasView;

const ZOOM_STEPS: [f32; 5] = [0.5, 1., 2., 4., 8.];

const MIN_ZOOM: f32 = 1. / 512.;

const MAX_ZOOM: f32 = 64.;

const ROTATION_SNAP: f32 = 5.;

const PEN_SETTLE: Duration = Duration::from_millis(200);

#[derive(Clone, Copy, PartialEq)]
enum StrokeInput {
    Mouse,
    Pen(TouchId),
    Touch,
}

#[derive(Clone, Copy)]
enum Gesture {
    Pick,
    Zoom {
        origin: Point<Pixels>,
        zoom: f32,
        out: bool,
        moved: bool,
    },
    Rotate {
        start: f32,
        rotation: f32,
    },
    Move {
        layer: LayerId,
        frame: u32,
        origin: DocumentPoint,
        base: (i32, i32),
        offset: (i32, i32),
    },
    Select {
        origin: Point<Pixels>,
        start: DocumentPoint,
        current: DocumentPoint,
        combine: edit::Combine,
        moved: bool,
    },
    Transform {
        handle: edit::Handle,
        origin: DocumentPoint,
        matrix: [f64; 6],
    },
    Symmetry {
        part: symmetry::RulerPart,
        origin: DocumentPoint,
        ruler: studio_core::symmetry::Symmetry,
        previous: Option<studio_core::symmetry::Symmetry>,
    },
}

#[derive(Default)]
pub struct ActiveCanvas {
    canvas: Option<WeakEntity<CanvasPanel>>,
    rotation: f32,
    transforming: bool,
    symmetry: Option<studio_core::symmetry::Symmetry>,
    symmetry_enabled: bool,
}

impl Global for ActiveCanvas {}

impl ActiveCanvas {
    pub fn rotation(cx: &App) -> f32 {
        cx.try_global::<Self>().map_or(0., |this| this.rotation)
    }

    pub fn transforming(cx: &App) -> bool {
        cx.try_global::<Self>().is_some_and(|this| this.transforming)
    }

    pub fn symmetry(cx: &App) -> (Option<studio_core::symmetry::Symmetry>, bool) {
        cx.try_global::<Self>()
            .map_or((None, true), |this| (this.symmetry, this.symmetry_enabled))
    }

    pub fn update(cx: &mut App, change: impl FnOnce(&mut CanvasPanel, &mut Context<CanvasPanel>)) {
        let canvas = cx
            .try_global::<Self>()
            .and_then(|this| this.canvas.as_ref())
            .and_then(WeakEntity::upgrade);
        if let Some(canvas) = canvas {
            canvas.update(cx, change);
        }
    }
}

struct OutlineRun {
    row: i64,
    start: i64,
    end: i64,
    white: bool,
}

pub struct CanvasPanel {
    zoom: f32,
    rotation: f32,
    scale_factor: f32,
    gesture: Option<(StrokeInput, Gesture)>,
    transform: Option<edit::TransformSession>,
    lasso: Vec<(f64, f64)>,
    playing: bool,
    document: Option<Entity<Document>>,
    pan: Option<Point<f32>>,
    bounds: Option<Bounds<Pixels>>,
    drag: Option<(MouseButton, Point<Pixels>)>,
    pen_drag: Option<(TouchId, Point<Pixels>)>,
    stroke: Option<StrokeInput>,
    pen_pending: HashSet<u64>,
    pen_ending: Option<Task<()>>,
    pointer: Option<Point<Pixels>>,
    epoch: Instant,
    view: CanvasView,
    focus: FocusHandle,
    watched: Option<(AnyWindowHandle, [Subscription; 2])>,
    outline: Option<(i64, Vec<OutlineRun>)>,
    touch_pan: Option<Point<Pixels>>,
    touch_rotation: Option<f32>,
    _document: Vec<Subscription>,
}

impl CanvasPanel {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let document = cx.global::<DocumentManager>().active();
        Self::showing(document, cx)
    }

    pub fn showing(document: Option<Entity<Document>>, cx: &mut Context<Self>) -> Self {
        let subscription = document
            .as_ref()
            .map(|document| {
                vec![
                    cx.observe(document, |_, _, cx| cx.notify()),
                    cx.subscribe(document, |this, _, event: &DocumentChanged, _| match &event.0 {
                        DocumentEvent::TilesChanged(change) => this.view.forget(change),
                        DocumentEvent::CanvasShifted(offset) => this.shift(*offset),
                        _ => {}
                    }),
                ]
            })
            .unwrap_or_default();
        Self {
            zoom: 1.,
            rotation: 0.,
            scale_factor: 1.,
            gesture: None,
            transform: None,
            lasso: Vec::new(),
            playing: false,
            document,
            pan: None,
            bounds: None,
            drag: None,
            pen_drag: None,
            stroke: None,
            pen_pending: HashSet::new(),
            pen_ending: None,
            pointer: None,
            epoch: Instant::now(),
            view: CanvasView::new(),
            focus: cx.focus_handle(),
            watched: None,
            outline: None,
            touch_pan: None,
            touch_rotation: None,
            _document: subscription,
        }
    }

    fn shift(&mut self, offset: (i32, i32)) {
        let scale = self.zoom * self.scale_factor;
        if let Some(pan) = self.pan.as_mut() {
            pan.x -= offset.0 as f32 * scale;
            pan.y -= offset.1 as f32 * scale;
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

    fn step_zoom(&self, up: bool) -> f32 {
        let level = if up {
            (self.zoom.log2() + 1e-3).floor() + 1.
        } else {
            (self.zoom.log2() - 1e-3).ceil() - 1.
        };
        level.exp2()
    }

    fn zoom_in(&mut self, _: &ZoomIn, window: &mut Window, cx: &mut Context<Self>) {
        self.zoom_centred(self.step_zoom(true), window, cx);
    }

    fn zoom_out(&mut self, _: &ZoomOut, window: &mut Window, cx: &mut Context<Self>) {
        self.zoom_centred(self.step_zoom(false), window, cx);
    }

    pub fn actual_pixels(&mut self, cx: &mut Context<Self>) {
        let centre = self.bounds.map(|bounds| bounds.center());
        self.zoom_with(1., centre, self.scale_factor);
        cx.notify();
    }

    pub fn fit(&mut self, cx: &mut Context<Self>) {
        let (Some(bounds), Some(document)) = (self.bounds, &self.document) else {
            return;
        };
        let size = document.read(cx).size();
        let (width, height) = (size.width.max(1) as f32, size.height.max(1) as f32);
        let (sin, cos) = self.rotation.to_radians().sin_cos();
        let (sin, cos) = (sin.abs(), cos.abs());
        let fitted_width = width * cos + height * sin;
        let fitted_height = width * sin + height * cos;
        let zoom = (f32::from(bounds.size.width) / fitted_width)
            .min(f32::from(bounds.size.height) / fitted_height)
            .clamp(MIN_ZOOM, MAX_ZOOM);
        let scale = zoom * self.scale_factor;
        self.zoom = zoom;
        self.pan = Some(point(
            ((f32::from(bounds.size.width) * self.scale_factor - width * scale) / 2.).round(),
            ((f32::from(bounds.size.height) * self.scale_factor - height * scale) / 2.).round(),
        ));
        cx.notify();
    }

    pub fn rotation(&self) -> f32 {
        self.rotation
    }

    pub fn set_rotation(&mut self, degrees: f32, cx: &mut Context<Self>) {
        let degrees = 180. - (180. - degrees).rem_euclid(360.);
        let degrees = if degrees.abs() < 1e-3 { 0. } else { degrees };
        if degrees == self.rotation {
            return;
        }
        self.rotation = degrees;
        self.activate(cx);
        cx.update_global(|active: &mut ActiveCanvas, _| active.rotation = degrees);
        cx.notify();
    }

    fn activate(&mut self, cx: &mut Context<Self>) {
        let id = cx.entity_id();
        let active = cx.default_global::<ActiveCanvas>();
        let current = active
            .canvas
            .as_ref()
            .is_some_and(|canvas| canvas.entity_id() == id && canvas.upgrade().is_some());
        if current && active.rotation == self.rotation {
            return;
        }
        let canvas = cx.entity().downgrade();
        let rotation = self.rotation;
        cx.update_global(|active: &mut ActiveCanvas, _| {
            active.canvas = Some(canvas);
            active.rotation = rotation;
        });
    }

    fn select_tool(&mut self, tool: ToolKind, cx: &mut Context<Self>) {
        ToolManager::flush(cx);
        cx.global_mut::<ToolManager>().set_current(tool);
        cx.notify();
    }

    fn eraser_tool(&mut self, _: &EraserTool, _: &mut Window, cx: &mut Context<Self>) {
        self.select_tool(ToolKind::Eraser, cx);
    }

    fn eyedropper_tool(&mut self, _: &EyedropperTool, _: &mut Window, cx: &mut Context<Self>) {
        self.select_tool(ToolKind::Eyedropper, cx);
    }

    fn zoom_tool(&mut self, _: &ZoomTool, _: &mut Window, cx: &mut Context<Self>) {
        self.select_tool(ToolKind::Zoom, cx);
    }

    fn rotate_tool(&mut self, _: &RotateTool, _: &mut Window, cx: &mut Context<Self>) {
        self.select_tool(ToolKind::Rotate, cx);
    }

    fn move_tool(&mut self, _: &MoveTool, _: &mut Window, cx: &mut Context<Self>) {
        self.select_tool(ToolKind::Move, cx);
    }

    fn selection_tool(&mut self, _: &SelectTool, _: &mut Window, cx: &mut Context<Self>) {
        self.select_tool(ToolKind::Select, cx);
    }

    fn fill_tool(&mut self, _: &FillTool, _: &mut Window, cx: &mut Context<Self>) {
        self.select_tool(ToolKind::Fill, cx);
    }

    fn transform_tool(&mut self, _: &TransformTool, _: &mut Window, cx: &mut Context<Self>) {
        self.select_tool(ToolKind::Transform, cx);
        if self.transform.is_none() {
            self.start_transform(cx);
        }
    }

    fn liquify_tool(&mut self, _: &LiquifyTool, _: &mut Window, cx: &mut Context<Self>) {
        self.select_tool(ToolKind::Liquify, cx);
    }

    fn symmetry_tool(&mut self, _: &SymmetryTool, _: &mut Window, cx: &mut Context<Self>) {
        self.select_tool(ToolKind::Symmetry, cx);
    }

    fn toggle_symmetry_action(&mut self, _: &ToggleSymmetry, _: &mut Window, cx: &mut Context<Self>) {
        let (_, enabled) = ActiveCanvas::symmetry(cx);
        self.set_symmetry_enabled(!enabled, cx);
    }

    fn deselect_action(&mut self, _: &Deselect, _: &mut Window, cx: &mut Context<Self>) {
        self.deselect(cx);
    }

    fn apply_transform_action(&mut self, _: &ApplyTransform, _: &mut Window, cx: &mut Context<Self>) {
        self.apply_transform(cx);
    }

    fn cancel_transform_action(&mut self, _: &CancelTransform, _: &mut Window, cx: &mut Context<Self>) {
        self.cancel_transform(cx);
    }

    fn unrotate(&self, local: Point<f32>, scale_factor: f32) -> Point<f32> {
        let Some(bounds) = self.bounds else {
            return local;
        };
        if self.rotation == 0. {
            return local;
        }
        let centre = point(
            f32::from(bounds.size.width) * scale_factor / 2.,
            f32::from(bounds.size.height) * scale_factor / 2.,
        );
        let (sin, cos) = self.rotation.to_radians().sin_cos();
        let x = local.x - centre.x;
        let y = local.y - centre.y;
        point(cos * x + sin * y + centre.x, cos * y - sin * x + centre.y)
    }

    fn pointer_angle(&self, position: Point<Pixels>) -> Option<f32> {
        let centre = self.bounds?.center();
        let x = f32::from(position.x - centre.x);
        let y = f32::from(position.y - centre.y);
        (x.hypot(y) > 1.).then(|| y.atan2(x).to_degrees())
    }

    fn pick(&mut self, position: Point<Pixels>, window: &Window, cx: &mut Context<Self>) {
        let (Some(document), Some(point)) = (self.document.clone(), self.to_document(position, window))
        else {
            return;
        };
        let source = cx.global::<ToolManager>().sample_source();
        let color = document.update(cx, |document, _| {
            if source == eyedropper::SampleSource::Canvas {
                eyedropper::prepare(document, point);
            }
            eyedropper::sample(document, point, source)
        });
        if let Some(color) = color {
            cx.global_mut::<ToolManager>().pick_color(color);
        }
    }

    fn begin_gesture(
        &mut self,
        input: StrokeInput,
        tool: ToolKind,
        position: Point<Pixels>,
        modifiers: Modifiers,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let gesture = match tool {
            ToolKind::Eyedropper => Gesture::Pick,
            ToolKind::Zoom => Gesture::Zoom {
                origin: position,
                zoom: self.zoom,
                out: modifiers.alt,
                moved: false,
            },
            ToolKind::Rotate => Gesture::Rotate {
                start: self.pointer_angle(position).unwrap_or(0.),
                rotation: self.rotation,
            },
            ToolKind::Move | ToolKind::Select | ToolKind::Fill | ToolKind::Transform => {
                match self.edit_gesture(tool, position, modifiers, window, cx) {
                    Some(gesture) => gesture,
                    None => return false,
                }
            }
            ToolKind::Symmetry => {
                match self.symmetry_gesture(position, input == StrokeInput::Touch, window, cx) {
                    Some(gesture) => gesture,
                    None => return false,
                }
            }
            _ => return false,
        };
        self.gesture = Some((input, gesture));
        ShortcutManager::freeze(cx);
        if let Gesture::Pick = gesture {
            self.pick(position, window, cx);
        }
        cx.notify();
        true
    }

    fn move_gesture(
        &mut self,
        position: Point<Pixels>,
        modifiers: Modifiers,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let Some((input, gesture)) = self.gesture else {
            return;
        };
        match gesture {
            Gesture::Pick => self.pick(position, window, cx),
            Gesture::Zoom { origin, zoom, out, moved } => {
                let distance = f32::from(position.x - origin.x);
                if !moved && distance.abs() < 4. {
                    return;
                }
                self.gesture = Some((input, Gesture::Zoom { origin, zoom, out, moved: true }));
                self.zoom_to(zoom * (distance / 100.).exp2(), Some(origin), window);
                cx.notify();
            }
            Gesture::Rotate { start, rotation } => {
                let Some(angle) = self.pointer_angle(position) else {
                    return;
                };
                let mut degrees = rotation + angle - start;
                if modifiers.shift {
                    degrees = (degrees / 15.).round() * 15.;
                }
                self.set_rotation(degrees, cx);
            }
            Gesture::Move { .. } | Gesture::Select { .. } | Gesture::Transform { .. } => {
                self.drag_edit(input, gesture, position, modifiers, window, cx);
            }
            Gesture::Symmetry { .. } => self.drag_symmetry(input, gesture, position, modifiers, window, cx),
        }
    }

    fn end_gesture(&mut self, cancelled: bool, window: &Window, cx: &mut Context<Self>) {
        let Some((_, gesture)) = self.gesture.take() else {
            return;
        };
        if let Gesture::Zoom { origin, out, moved: false, .. } = gesture
            && !cancelled
        {
            self.zoom_to(self.step_zoom(!out), Some(origin), window);
        }
        self.finish_symmetry(gesture, cancelled, cx);
        self.finish_edit(gesture, cancelled, cx);
        ShortcutManager::thaw(cx);
        cx.notify();
    }

    fn actual_size(&mut self, _: &ActualSize, window: &mut Window, cx: &mut Context<Self>) {
        self.zoom_centred(1., window, cx);
    }

    fn zoom_to(&mut self, zoom: f32, anchor: Option<Point<Pixels>>, window: &Window) {
        self.zoom_with(zoom, anchor, window.scale_factor());
    }

    fn zoom_with(&mut self, zoom: f32, anchor: Option<Point<Pixels>>, scale_factor: f32) {
        let zoom = zoom.clamp(MIN_ZOOM, MAX_ZOOM);
        if let (Some(pan), Some(bounds), Some(anchor)) = (self.pan, self.bounds, anchor) {
            let local = self.unrotate(
                point(
                    f32::from(anchor.x - bounds.origin.x) * scale_factor,
                    f32::from(anchor.y - bounds.origin.y) * scale_factor,
                ),
                scale_factor,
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
        let (sin, cos) = self.rotation.to_radians().sin_cos();
        let x = f32::from(delta.x) * scale_factor;
        let y = f32::from(delta.y) * scale_factor;
        if let Some(pan) = self.pan {
            self.pan = Some(point(pan.x + cos * x + sin * y, pan.y + cos * y - sin * x));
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
        if event.delta != 0. {
            self.zoom_to(self.zoom * (1. + event.delta), Some(event.position), window);
        }
        if event.rotation != 0. {
            let raw = self.touch_rotation.unwrap_or(self.rotation) + event.rotation;
            self.touch_rotation = Some(raw);
            self.rotate_about(snap_rotation(raw), event.position, window, cx);
        }
        if matches!(event.phase, TouchPhase::Ended | TouchPhase::Cancelled) {
            self.touch_rotation = None;
        }
        cx.notify();
    }

    fn rotate_about(&mut self, degrees: f32, anchor: Point<Pixels>, window: &Window, cx: &mut Context<Self>) {
        let scale_factor = window.scale_factor();
        let local = self.bounds.map(|bounds| {
            point(
                f32::from(anchor.x - bounds.origin.x) * scale_factor,
                f32::from(anchor.y - bounds.origin.y) * scale_factor,
            )
        });
        let before = local.map(|local| self.unrotate(local, scale_factor));
        self.set_rotation(degrees, cx);
        if let (Some(local), Some(before), Some(pan)) = (local, before, self.pan) {
            let after = self.unrotate(local, scale_factor);
            self.pan = Some(point(pan.x + after.x - before.x, pan.y + after.y - before.y));
        }
    }

    fn touch_drag(
        &mut self,
        event: &TouchDragEvent,
        hitbox: &Hitbox,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event.phase {
            TouchPhase::Started => {
                if window.default_prevented() || !hitbox.is_hovered(window) {
                    return;
                }
                window.prevent_default();
                cx.stop_propagation();
                if self.gesture.is_none()
                    && self.stroke.is_none()
                    && cx.global::<ToolManager>().effective() == ToolKind::Symmetry
                    && self.begin_gesture(
                        StrokeInput::Touch,
                        ToolKind::Symmetry,
                        event.position,
                        Modifiers::default(),
                        window,
                        cx,
                    )
                {
                    return;
                }
                self.touch_pan = Some(event.position);
            }
            TouchPhase::Moved if self.gesture.is_some_and(|(input, _)| input == StrokeInput::Touch) => {
                cx.stop_propagation();
                self.move_gesture(event.position, Modifiers::default(), window, cx);
            }
            TouchPhase::Ended | TouchPhase::Cancelled
                if self.gesture.is_some_and(|(input, _)| input == StrokeInput::Touch) =>
            {
                cx.stop_propagation();
                self.end_gesture(event.phase == TouchPhase::Cancelled, window, cx);
            }
            TouchPhase::Moved => {
                let Some(last) = self.touch_pan else {
                    return;
                };
                cx.stop_propagation();
                if self.stroke.is_none() {
                    self.pan_by(event.position - last, window);
                    cx.notify();
                }
                self.touch_pan = Some(event.position);
            }
            TouchPhase::Ended | TouchPhase::Cancelled => {
                if self.touch_pan.take().is_some() {
                    cx.stop_propagation();
                }
            }
        }
    }

    fn listen_touch(&mut self, hitbox: Hitbox, window: &mut Window, cx: &mut Context<Self>) {
        let entity = cx.entity().downgrade();
        window.on_mouse_event(move |event: &TouchDragEvent, phase, window, cx| {
            if phase == DispatchPhase::Bubble {
                entity
                    .update(cx, |this, cx| this.touch_drag(event, &hitbox, window, cx))
                    .ok();
            }
        });
    }

    fn two_finger_tap(&mut self, _: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.stroke.is_none() && self.gesture.is_none() && self.drag.is_none() {
            window.dispatch_action(Box::new(Undo), cx);
        }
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
        let mut x = f32::from(local.x) as f64 * scale_factor;
        let mut y = f32::from(local.y) as f64 * scale_factor;
        if self.rotation != 0. {
            let centre_x = f32::from(bounds.size.width) as f64 * scale_factor / 2.;
            let centre_y = f32::from(bounds.size.height) as f64 * scale_factor / 2.;
            let (sin, cos) = (self.rotation as f64).to_radians().sin_cos();
            let (dx, dy) = (x - centre_x, y - centre_y);
            x = cos * dx + sin * dy + centre_x;
            y = cos * dy - sin * dx + centre_y;
        }
        Some(DocumentPoint::new(
            (x - pan.x as f64) / scale,
            (y - pan.y as f64) / scale,
        ))
    }

    fn mouse_sample(&self, position: Point<Pixels>, window: &Window) -> Option<ToolSample> {
        Some(ToolSample {
            position: self.to_document(position, window)?,
            pressure: None,
            tilt: None,
            rotation: None,
            timestamp: self.epoch.elapsed().as_secs_f64(),
            view_scale: self.zoom as f64,
            pending: None,
        })
    }

    fn pen_samples<'a>(
        &self,
        samples: impl IntoIterator<Item = &'a PenSample>,
        window: &Window,
        cx: &App,
    ) -> Vec<ToolSample> {
        let pen = cx.global::<PenSettings>();
        samples
            .into_iter()
            .filter_map(|sample| {
                Some(ToolSample {
                    position: self.to_document(sample.position, window)?,
                    pressure: Some(pen.calibrate(sample.pressure)),
                    tilt: sample.tilt.map(|tilt| Vector2D::new(tilt.x, tilt.y)),
                    rotation: sample.rotation,
                    timestamp: sample.timestamp.as_secs_f64(),
                    view_scale: self.zoom as f64,
                    pending: sample
                        .id
                        .filter(|_| sample.provisional.intersects(PenAxes::POSITION | PenAxes::PRESSURE))
                        .map(|id| id.0),
                })
            })
            .collect()
    }

    fn pen_predicted(&self, event: &PenEvent, window: &Window, cx: &App) -> Vec<ToolSample> {
        if !cx.global::<PenSettings>().estimates() {
            return Vec::new();
        }
        self.pen_samples(&event.predicted, window, cx)
    }

    fn begin_stroke(
        &mut self,
        input: StrokeInput,
        pointer: Pointer,
        sample: ToolSample,
        modifiers: Modifiers,
        cx: &mut Context<Self>,
    ) {
        if let Some(document) = &self.document {
            cx.update_global(|manager: &mut DocumentManager, _| manager.set_active(document));
        }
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
        self.pen_pending.clear();
        self.pen_ending = None;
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
            pointer.is_some()
                && matches!(
                    cx.global::<ToolManager>().effective(),
                    ToolKind::Brush | ToolKind::Eraser | ToolKind::Liquify
                )
        };
        let repaint = shown(self.pointer) || shown(pointer);
        self.pointer = pointer;
        if repaint {
            cx.notify();
        }
    }

    fn pen(&mut self, event: &PenEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.phase == PenPhase::Down && window.default_prevented() {
            return;
        }
        match event.phase {
            PenPhase::Exited => self.set_pointer(None, cx),
            PenPhase::Revised => {}
            _ => self.set_pointer(Some(event.position()), cx),
        }
        if event.phase == PenPhase::Down {
            self.settle_pen(cx);
            self.drop_stale_pen(event, window, cx);
        }
        if event.phase != PenPhase::Revised {
            let eraser = event.tip == PenTip::Eraser && event.phase != PenPhase::Exited;
            ShortcutManager::pen_eraser(CANVAS, eraser, cx);
        }
        let stroking = self.stroke == Some(StrokeInput::Pen(event.id));
        if (event.phase == PenPhase::Down || (stroking && event.phase == PenPhase::Moved))
            && let Some(sample) = event.samples.last()
        {
            PenSettings::set_live(Some(sample.pressure), cx);
        }
        let dragging = self.pen_drag.is_some_and(|(id, _)| id == event.id);
        let gesturing = self
            .gesture
            .is_some_and(|(input, _)| input == StrokeInput::Pen(event.id));
        match event.phase {
            PenPhase::Down => {
                window.focus(&self.focus, cx);
                self.activate(cx);
                if self.drag.is_some()
                    || self.pen_drag.is_some()
                    || self.stroke.is_some()
                    || self.gesture.is_some()
                {
                    return;
                }
                match cx.global::<ToolManager>().effective() {
                    tool @ (ToolKind::Eyedropper
                    | ToolKind::Zoom
                    | ToolKind::Rotate
                    | ToolKind::Move
                    | ToolKind::Select
                    | ToolKind::Fill
                    | ToolKind::Transform
                    | ToolKind::Symmetry) => {
                        window.prevent_default();
                        self.begin_gesture(
                            StrokeInput::Pen(event.id),
                            tool,
                            event.position(),
                            event.modifiers,
                            window,
                            cx,
                        );
                    }
                    ToolKind::Hand => {
                        window.prevent_default();
                        self.pen_drag = Some((event.id, event.position()));
                        ShortcutManager::freeze(cx);
                    }
                    ToolKind::Brush | ToolKind::Eraser | ToolKind::Liquify => {
                        let samples = self.pen_samples(&event.samples, window, cx);
                        let Some((first, rest)) = samples.split_first() else {
                            return;
                        };
                        self.pen_pending = samples.iter().filter_map(|sample| sample.pending).collect();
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
                        let predicted = self.pen_predicted(event, window, cx);
                        if !rest.is_empty() || !predicted.is_empty() {
                            self.update_stroke(rest.to_vec(), predicted, cx);
                        }
                    }
                }
            }
            PenPhase::Moved if stroking => {
                let samples = self.pen_samples(&event.samples, window, cx);
                self.pen_pending.extend(samples.iter().filter_map(|sample| sample.pending));
                let predicted = self.pen_predicted(event, window, cx);
                self.update_stroke(samples, predicted, cx);
            }
            PenPhase::Moved if gesturing => {
                self.move_gesture(event.position(), event.modifiers, window, cx);
            }
            PenPhase::Up | PenPhase::Cancelled if gesturing => {
                self.end_gesture(event.phase == PenPhase::Cancelled, window, cx);
            }
            PenPhase::Moved if dragging => {
                if let Some((id, last)) = self.pen_drag {
                    self.pan_by(event.position() - last, window);
                    self.pen_drag = Some((id, event.position()));
                    cx.notify();
                }
            }
            PenPhase::Entered | PenPhase::Moved => {
                if let Some(sample) = self.pen_samples(event.samples.last(), window, cx).pop() {
                    ToolManager::queue(ToolEvent::Hover(sample), cx);
                }
            }
            PenPhase::Up | PenPhase::Cancelled if dragging => {
                self.pen_drag = None;
                ShortcutManager::thaw(cx);
                cx.notify();
            }
            PenPhase::Up if stroking => {
                let samples = self.pen_samples(&event.samples, window, cx);
                self.pen_pending.extend(samples.iter().filter_map(|sample| sample.pending));
                if !samples.is_empty() {
                    self.update_stroke(samples, Vec::new(), cx);
                }
                if self.pen_pending.is_empty() {
                    self.finish_stroke(ToolEvent::End, cx);
                } else {
                    self.pen_ending = Some(cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(PEN_SETTLE).await;
                        this.update(cx, |this, cx| this.settle_pen(cx)).ok();
                    }));
                }
            }
            PenPhase::Revised if stroking => {
                let revisions: Vec<_> = event
                    .samples
                    .iter()
                    .filter_map(|sample| {
                        let id = sample.id?.0;
                        if !self.pen_pending.contains(&id) {
                            return None;
                        }
                        let sample = self.pen_samples(std::iter::once(sample), window, cx).pop()?;
                        Some((id, sample))
                    })
                    .collect();
                for (id, sample) in &revisions {
                    if sample.pending.is_none() {
                        self.pen_pending.remove(id);
                    }
                }
                if !revisions.is_empty() {
                    ToolManager::queue(ToolEvent::Revise(revisions), cx);
                    cx.notify();
                }
                if self.pen_pending.is_empty() {
                    self.settle_pen(cx);
                }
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

    fn drop_stale_pen(&mut self, event: &PenEvent, window: &Window, cx: &mut Context<Self>) {
        let own = StrokeInput::Pen(event.id);
        if matches!(self.stroke, Some(input @ StrokeInput::Pen(_)) if input != own) {
            self.finish_stroke(ToolEvent::Cancel, cx);
        }
        if matches!(self.gesture, Some((input @ StrokeInput::Pen(_), _)) if input != own) {
            self.end_gesture(true, window, cx);
        }
        if self.pen_drag.is_some_and(|(id, _)| id != event.id) {
            self.pen_drag = None;
            ShortcutManager::thaw(cx);
        }
    }

    fn settle_pen(&mut self, cx: &mut Context<Self>) {
        if self.pen_ending.is_some() {
            self.finish_stroke(ToolEvent::End, cx);
        }
    }

    fn mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.settle_pen(cx);
        window.focus(&self.focus, cx);
        self.activate(cx);
        ShortcutManager::mouse_down(CANVAS, event.button, cx);
        cx.notify();
        if self.drag.is_some()
            || self.pen_drag.is_some()
            || self.stroke.is_some()
            || self.gesture.is_some()
        {
            return;
        }
        let tools = cx.global::<ToolManager>();
        let effective = tools.effective();
        if tools.top() == Some(HoldTarget::Pan)
            || (effective == ToolKind::Hand && event.button == MouseButton::Left)
        {
            self.drag = Some((event.button, event.position));
            ShortcutManager::freeze(cx);
        } else if matches!(effective, ToolKind::Brush | ToolKind::Eraser | ToolKind::Liquify)
            && event.button == MouseButton::Left
            && let Some(sample) = self.mouse_sample(event.position, window)
        {
            self.begin_stroke(StrokeInput::Mouse, Pointer::Mouse, sample, event.modifiers, cx);
        } else if event.button == MouseButton::Left {
            self.begin_gesture(
                StrokeInput::Mouse,
                effective,
                event.position,
                event.modifiers,
                window,
                cx,
            );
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
        if self
            .gesture
            .is_some_and(|(input, _)| input == StrokeInput::Mouse)
        {
            if event.pressed_button != Some(MouseButton::Left) {
                self.end_gesture(false, window, cx);
            } else {
                self.move_gesture(event.position, event.modifiers, window, cx);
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

    fn mouse_up(&mut self, event: &MouseUpEvent, window: &Window, cx: &mut Context<Self>) {
        if self.drag.is_some_and(|(button, _)| button == event.button) {
            self.end_drag(cx);
        }
        if event.button == MouseButton::Left
            && self
                .gesture
                .is_some_and(|(input, _)| input == StrokeInput::Mouse)
        {
            self.end_gesture(false, window, cx);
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
        self.scale_factor = scale_factor;
        if cx
            .try_global::<ActiveCanvas>()
            .is_none_or(|active| active.canvas.as_ref().is_none_or(|canvas| canvas.upgrade().is_none()))
        {
            self.activate(cx);
        }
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
        let rotation = self.rotation.to_radians();
        let proof = crate::proof::Proof::active(cx);
        if let Err(error) = document.update(cx, |document, _| {
            view.paint(bounds, window, document, pan, scale, rotation, proof.as_ref())
        }) {
            eprintln!("painting canvas: {error:#}");
        }
        self.paint_outline(bounds, window, cx);
        self.paint_overlays(bounds, window, cx);
        self.paint_symmetry(bounds, window, cx);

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
        window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
            if phase == DispatchPhase::Bubble {
                entity.update(cx, |this, cx| this.mouse_up(event, window, cx)).ok();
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
        let Some(brush_size) = tools.cursor_size(tools.effective()) else {
            return;
        };
        let scale_factor = window.scale_factor();
        let diameter = (brush_size as f32 * self.zoom * scale_factor)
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

fn snap_rotation(degrees: f32) -> f32 {
    let nearest = (degrees / 90.).round() * 90.;
    if (degrees - nearest).abs() < ROTATION_SNAP { nearest } else { degrees }
}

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
        let effective = cx.global::<ToolManager>().effective();
        let brush = matches!(effective, ToolKind::Brush | ToolKind::Eraser | ToolKind::Liquify);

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
            .on_action(cx.listener(Self::eraser_tool))
            .on_action(cx.listener(Self::eyedropper_tool))
            .on_action(cx.listener(Self::zoom_tool))
            .on_action(cx.listener(Self::rotate_tool))
            .on_action(cx.listener(Self::move_tool))
            .on_action(cx.listener(Self::selection_tool))
            .on_action(cx.listener(Self::fill_tool))
            .on_action(cx.listener(Self::transform_tool))
            .on_action(cx.listener(Self::liquify_tool))
            .on_action(cx.listener(Self::symmetry_tool))
            .on_action(cx.listener(Self::toggle_symmetry_action))
            .on_action(cx.listener(Self::deselect_action))
            .on_action(cx.listener(Self::apply_transform_action))
            .on_action(cx.listener(Self::cancel_transform_action))
            .on_action(cx.listener(Self::swap_colors))
            .on_action(cx.listener(Self::toggle_transparent))
            .on_pen(cx.listener(Self::pen))
            .when(brush, |this| this.cursor(CursorStyle::None))
            .when(effective == ToolKind::Eyedropper, |this| this.cursor(CursorStyle::Crosshair))
            .on_scroll(cx.listener(Self::scroll))
            .on_pinch(cx.listener(Self::pinch))
            .on_any_mouse_down(cx.listener(Self::mouse_down))
            .when(cfg!(target_os = "ios"), |this| {
                this.on_mouse_down(MouseButton::Right, cx.listener(Self::two_finger_tap))
            })
            .child(
                canvas(
                    |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
                    move |bounds, hitbox, window, cx| {
                        entity.update(cx, |this, cx| {
                            this.paint(bounds, window, cx);
                            this.listen_touch(hitbox, window, cx);
                        });
                    },
                )
                .absolute()
                .size_full(),
            )
            .child(
                div()
                    .id("canvas-play")
                    .block_mouse_except_scroll()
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
                    .block_mouse_except_scroll()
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
