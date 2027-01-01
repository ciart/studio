use std::time::{Duration, Instant};

use gpui::{
    App, Bounds, Context, Div, DispatchPhase, ElementId, Hitbox, HitboxBehavior,
    InteractiveElement, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    ParentElement, PathBuilder, Pixels, Point, Render, Stateful, StatefulInteractiveElement,
    Styled, Subscription, TouchDragEvent, TouchPhase, Window, canvas, div, fill, point, px, size,
    white,
};
use studio_core::brush::{
    BrushSettings, PressureMapping,
    pressure::{CurvePoint, PressureCurve},
};
use studio_shell::theme::{colors, radius};

use crate::{pen::PenSettings, tools::ToolManager};

const SIZE: f32 = 160.;
const PAD: f32 = 10.;
const HIT: f32 = 14.;
const REMOVE_DISTANCE: f32 = 24.;
const DOUBLE_PRESS: Duration = Duration::from_millis(400);

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum CurveTarget {
    Calibration,
    Size,
    Flow,
    Opacity,
}

impl CurveTarget {
    fn key(self) -> &'static str {
        match self {
            CurveTarget::Calibration => "pressure-graph-calibration",
            CurveTarget::Size => "pressure-graph-size",
            CurveTarget::Flow => "pressure-graph-flow",
            CurveTarget::Opacity => "pressure-graph-opacity",
        }
    }

    fn mapping(self, settings: &mut BrushSettings) -> Option<&mut PressureMapping> {
        match self {
            CurveTarget::Calibration => None,
            CurveTarget::Size => Some(&mut settings.size_pressure),
            CurveTarget::Flow => Some(&mut settings.flow_pressure),
            CurveTarget::Opacity => Some(&mut settings.opacity_pressure),
        }
    }
}

#[derive(Clone, Copy)]
struct GraphDrag {
    index: usize,
    original: PressureCurve,
}

pub struct PressureGraph {
    target: CurveTarget,
    bounds: Option<Bounds<Pixels>>,
    drag: Option<GraphDrag>,
    last_press: Option<(usize, Instant)>,
    _tools: Subscription,
    _pen: Subscription,
}

fn shaped(preset: PressureCurve, from: PressureCurve) -> PressureCurve {
    let points = from.points();
    let start = points[0].y;
    let end = points[points.len() - 1].y;
    let mapped: Vec<CurvePoint> = preset
        .points()
        .iter()
        .map(|point| CurvePoint::new(point.x, start + (end - start) * point.y))
        .collect();
    PressureCurve::from_points(&mapped)
}

impl PressureGraph {
    pub fn new(target: CurveTarget, cx: &mut Context<Self>) -> Self {
        Self {
            target,
            bounds: None,
            drag: None,
            last_press: None,
            _tools: cx.observe_global::<ToolManager>(|_, cx| cx.notify()),
            _pen: cx.observe_global::<PenSettings>(|_, cx| cx.notify()),
        }
    }

    fn curve(&self, cx: &App) -> Option<PressureCurve> {
        if self.target == CurveTarget::Calibration {
            return Some(cx.global::<PenSettings>().calibration());
        }
        let tools = cx.global::<ToolManager>();
        let mut settings = tools.settings(tools.current()).copied()?;
        self.target.mapping(&mut settings).map(|mapping| mapping.curve)
    }

    fn set_curve(&self, curve: PressureCurve, persist: bool, cx: &mut App) {
        if self.target == CurveTarget::Calibration {
            PenSettings::set_calibration(curve, persist, cx);
            return;
        }
        let tool = cx.global::<ToolManager>().current();
        let Some(mut settings) = cx.global::<ToolManager>().settings(tool).copied() else {
            return;
        };
        let Some(mapping) = self.target.mapping(&mut settings) else {
            return;
        };
        if mapping.curve == curve {
            return;
        }
        mapping.curve = curve;
        cx.global_mut::<ToolManager>().set_settings(tool, settings);
    }

    fn live(&self, curve: PressureCurve, cx: &App) -> Option<(f32, f32)> {
        let pen = cx.global::<PenSettings>();
        let raw = pen.live()?;
        let x = match self.target {
            CurveTarget::Calibration => raw,
            _ => pen.calibrate(raw),
        };
        Some((x, curve.evaluate(x)))
    }

    fn local(&self, position: Point<Pixels>) -> Option<(f32, f32)> {
        let origin = self.bounds?.origin;
        Some((
            (f32::from(position.x - origin.x) - PAD) / SIZE,
            1. - (f32::from(position.y - origin.y) - PAD) / SIZE,
        ))
    }

    fn hit(&self, curve: &PressureCurve, x: f32, y: f32) -> Option<usize> {
        curve
            .points()
            .iter()
            .enumerate()
            .map(|(index, point)| {
                let dx = (point.x - x) * SIZE;
                let dy = (point.y - y) * SIZE;
                (index, dx * dx + dy * dy)
            })
            .filter(|&(_, distance)| distance <= HIT * HIT)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(index, _)| index)
    }

    fn press(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) -> bool {
        let (Some((x, y)), Some(mut curve)) = (self.local(position), self.curve(cx)) else {
            return false;
        };
        let margin = PAD / SIZE;
        if !(-margin..=1. + margin).contains(&x) || !(-margin..=1. + margin).contains(&y) {
            return false;
        }
        let now = Instant::now();
        if let Some(index) = self.hit(&curve, x, y) {
            let double = self.last_press.is_some_and(|(last, time)| {
                last == index && now.duration_since(time) <= DOUBLE_PRESS
            });
            if double && curve.remove(index) {
                self.last_press = None;
                self.drag = None;
                self.set_curve(curve, true, cx);
                cx.notify();
                return true;
            }
            self.last_press = Some((index, now));
            self.drag = Some(GraphDrag {
                index,
                original: curve,
            });
            return true;
        }
        self.last_press = None;
        if let Some(index) = curve.insert(CurvePoint::new(x, y)) {
            self.drag = Some(GraphDrag {
                index,
                original: curve,
            });
            self.set_curve(curve, false, cx);
            cx.notify();
        }
        true
    }

    fn drag_to(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let (Some(drag), Some((x, y))) = (self.drag, self.local(position)) else {
            return;
        };
        let mut curve = drag.original;
        let outside = (x.min(1. - x).min(0.) + y.min(1. - y).min(0.)) * SIZE;
        if !curve.is_end(drag.index) && -outside > REMOVE_DISTANCE {
            curve.remove(drag.index);
        } else {
            curve.move_point(drag.index, CurvePoint::new(x, y));
        }
        self.set_curve(curve, false, cx);
        cx.notify();
    }

    fn release(&mut self, cx: &mut Context<Self>) {
        if self.drag.take().is_some() {
            if let Some(curve) = self.curve(cx) {
                self.set_curve(curve, true, cx);
            }
            cx.notify();
        }
    }

    fn mouse_down(&mut self, event: &MouseDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.press(event.position, cx) {
            cx.stop_propagation();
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
                if self.drag.is_none() && !self.press(event.start_position, cx) {
                    return;
                }
                window.prevent_default();
                cx.stop_propagation();
                self.drag_to(event.position, cx);
            }
            TouchPhase::Moved => {
                if self.drag.is_some() {
                    cx.stop_propagation();
                    self.drag_to(event.position, cx);
                }
            }
            TouchPhase::Ended | TouchPhase::Cancelled => {
                if self.drag.is_some() {
                    cx.stop_propagation();
                    self.release(cx);
                }
            }
        }
    }

    fn paint(
        &mut self,
        bounds: Bounds<Pixels>,
        hitbox: Hitbox,
        curve: PressureCurve,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.bounds = Some(bounds);
        let origin = bounds.origin + point(px(PAD), px(PAD));
        let at = |x: f32, y: f32| origin + point(px(x * SIZE), px((1. - y) * SIZE));
        for step in 1..4 {
            let offset = SIZE * step as f32 / 4.;
            window.paint_quad(fill(
                Bounds::new(origin + point(px(offset), px(0.)), size(px(1.), px(SIZE))),
                colors().border,
            ));
            window.paint_quad(fill(
                Bounds::new(origin + point(px(0.), px(offset)), size(px(SIZE), px(1.))),
                colors().border,
            ));
        }
        let mut diagonal = PathBuilder::stroke(px(1.));
        diagonal.move_to(at(0., 0.));
        diagonal.line_to(at(1., 1.));
        if let Ok(path) = diagonal.build() {
            window.paint_path(path, colors().border);
        }
        let mut line = PathBuilder::stroke(px(2.));
        line.move_to(at(0., curve.evaluate(0.)));
        for step in 1..=96 {
            let x = step as f32 / 96.;
            line.line_to(at(x, curve.evaluate(x)));
        }
        if let Ok(path) = line.build() {
            window.paint_path(path, colors().foreground);
        }

        let entity = cx.entity().downgrade();
        window.on_mouse_event(move |event: &TouchDragEvent, phase, window, cx| {
            if phase == DispatchPhase::Bubble {
                entity
                    .update(cx, |this, cx| this.touch_drag(event, &hitbox, window, cx))
                    .ok();
            }
        });
        if self.drag.is_none() {
            return;
        }
        let entity = cx.entity().downgrade();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
            if phase == DispatchPhase::Bubble && event.pressed_button == Some(MouseButton::Left) {
                entity
                    .update(cx, |this, cx| {
                        cx.stop_propagation();
                        this.drag_to(event.position, cx);
                    })
                    .ok();
            }
        });
        let entity = cx.entity().downgrade();
        window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
            if phase == DispatchPhase::Bubble && event.button == MouseButton::Left {
                entity.update(cx, |this, cx| this.release(cx)).ok();
            }
        });
    }

    fn button(
        &self,
        id: impl Into<ElementId>,
        label: &'static str,
        selected: bool,
        curve: impl Fn(PressureCurve) -> PressureCurve + 'static,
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
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                if let Some(current) = this.curve(cx) {
                    this.set_curve(curve(current), true, cx);
                    cx.notify();
                }
            }))
            .child(label)
    }
}

impl Render for PressureGraph {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(curve) = self.curve(cx) else {
            return div();
        };
        let entity = cx.entity();
        let key = self.target.key();
        let dragging = self.drag.map(|drag| drag.index);
        let points = curve.points().iter().enumerate().map(|(index, point)| {
            let selected = dragging == Some(index);
            div()
                .absolute()
                .left(px(PAD + point.x * SIZE - 5.))
                .top(px(PAD + (1. - point.y) * SIZE - 5.))
                .size(px(10.))
                .rounded_full()
                .border_2()
                .border_color(white())
                .bg(if selected {
                    colors().primary
                } else {
                    colors().secondary
                })
        });
        let live = self.live(curve, cx).map(|(x, y)| {
            div()
                .absolute()
                .left(px(PAD + x * SIZE - 4.))
                .top(px(PAD + (1. - y) * SIZE - 4.))
                .size(px(8.))
                .rounded_full()
                .bg(colors().ring)
        });
        let presets = [
            ("Linear", PressureCurve::LINEAR),
            ("Soft", PressureCurve::SOFT),
            ("Hard", PressureCurve::HARD),
        ];
        div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(
                div()
                    .id(key)
                    .relative()
                    .flex_none()
                    .size(px(SIZE + PAD * 2.))
                    .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
                    .child(
                        div()
                            .absolute()
                            .left(px(PAD))
                            .top(px(PAD))
                            .size(px(SIZE))
                            .rounded(px(2.))
                            .border_1()
                            .border_color(colors().border)
                            .bg(colors().muted),
                    )
                    .child(
                        canvas(
                            |bounds, window, _| {
                                window.insert_hitbox(bounds, HitboxBehavior::Normal)
                            },
                            move |bounds, hitbox, window, cx| {
                                entity.update(cx, |this, cx| {
                                    this.paint(bounds, hitbox, curve, window, cx)
                                });
                            },
                        )
                        .absolute()
                        .size_full(),
                    )
                    .children(points)
                    .children(live),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(4.))
                    .children(presets.into_iter().enumerate().map(|(slot, (label, preset))| {
                        self.button(
                            ElementId::NamedInteger(format!("{key}-preset").into(), slot as u64),
                            label,
                            shaped(preset, curve) == curve,
                            move |current| shaped(preset, current),
                            cx,
                        )
                    }))
                    .child(self.button(
                        ElementId::Name(format!("{key}-reset").into()),
                        "Reset",
                        false,
                        |_| PressureCurve::LINEAR,
                        cx,
                    )),
            )
    }
}
