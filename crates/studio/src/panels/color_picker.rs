use gpui::{
    Bounds, Context, DispatchPhase, InteractiveElement, IntoElement, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, ParentElement, Pixels, Point, Render, Rgba, Styled,
    Subscription, Window, black, canvas, div, img, linear_color_stop, linear_gradient, px,
    transparent_black, white,
};

use crate::tools::{Hsva, ToolManager};

const RING: f32 = 268.;
const CENTRE: f32 = RING / 2.;
const HUE_RADIUS: f32 = 127.;
const SQUARE_ORIGIN: f32 = 62.;
const SQUARE_SIZE: f32 = 143.;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Drag {
    Hue,
    Square,
}

pub struct ColorPickerPanel {
    color: Hsva,
    bounds: Option<Bounds<Pixels>>,
    drag: Option<Drag>,
    _tools: Subscription,
}

impl ColorPickerPanel {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            color: cx.global::<ToolManager>().editing_color(),
            bounds: None,
            drag: None,
            _tools: cx.observe_global::<ToolManager>(|this, cx| {
                let color = cx.global::<ToolManager>().editing_color();
                if color != this.color {
                    this.color = color;
                    cx.notify();
                }
            }),
        }
    }

    fn mouse_down(&mut self, event: &MouseDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some((x, y)) = self.local(event.position) else {
            return;
        };
        let square = SQUARE_ORIGIN..=SQUARE_ORIGIN + SQUARE_SIZE;
        let distance = (x - CENTRE).hypot(y - CENTRE);
        self.drag = if square.contains(&x) && square.contains(&y) {
            Some(Drag::Square)
        } else if (110.0..=CENTRE + 6.).contains(&distance) {
            Some(Drag::Hue)
        } else {
            None
        };
        if self.drag.is_some() {
            cx.stop_propagation();
            self.drag_to(event.position, cx);
        }
    }

    fn drag_to(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let (Some(drag), Some((x, y))) = (self.drag, self.local(position)) else {
            return;
        };
        let mut color = cx.global::<ToolManager>().editing_color();
        match drag {
            Drag::Hue => {
                color.h = (y - CENTRE).atan2(x - CENTRE).to_degrees().rem_euclid(360.);
            }
            Drag::Square => {
                color.s = ((x - SQUARE_ORIGIN) / SQUARE_SIZE).clamp(0., 1.);
                color.v = (1. - (y - SQUARE_ORIGIN) / SQUARE_SIZE).clamp(0., 1.);
            }
        }
        cx.global_mut::<ToolManager>().set_editing_color(color);
        self.color = color;
        cx.notify();
    }

    fn local(&self, position: Point<Pixels>) -> Option<(f32, f32)> {
        let origin = self.bounds?.origin;
        Some((
            f32::from(position.x - origin.x),
            f32::from(position.y - origin.y),
        ))
    }

    fn paint(&mut self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        self.bounds = Some(bounds);
        if self.drag.is_none() {
            return;
        }
        let entity = cx.entity().downgrade();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
            if phase == DispatchPhase::Bubble && event.pressed_button == Some(MouseButton::Left) {
                entity
                    .update(cx, |this, cx| this.drag_to(event.position, cx))
                    .ok();
            }
        });
        let entity = cx.entity().downgrade();
        window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
            if phase == DispatchPhase::Bubble && event.button == MouseButton::Left {
                entity
                    .update(cx, |this, cx| {
                        this.drag = None;
                        cx.notify();
                    })
                    .ok();
            }
        });
    }
}

fn fill(color: Hsva) -> Rgba {
    let [r, g, b] = color.rgb();
    Rgba { r, g, b, a: 1. }
}

impl Render for ColorPickerPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entity = cx.entity();
        let color = self.color;
        let hue = fill(Hsva { s: 1., v: 1., ..color });
        let angle = color.h.to_radians();
        let hue_x = CENTRE + HUE_RADIUS * angle.cos();
        let hue_y = CENTRE + HUE_RADIUS * angle.sin();
        let sv_x = SQUARE_ORIGIN + color.s.clamp(0., 1.) * SQUARE_SIZE;
        let sv_y = SQUARE_ORIGIN + (1. - color.v.clamp(0., 1.)) * SQUARE_SIZE;

        div()
            .size_full()
            .flex()
            .flex_col()
            .justify_center()
            .p(px(12.))
            .child(
                div()
                    .id("color-picker")
                    .relative()
                    .w_full()
                    .h(px(RING))
                    .flex_none()
                    .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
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
                        img("images/hue_ring.png")
                            .absolute()
                            .left_0()
                            .top_0()
                            .size(px(RING)),
                    )
                    .child(
                        div()
                            .absolute()
                            .left(px(SQUARE_ORIGIN))
                            .top(px(SQUARE_ORIGIN))
                            .size(px(SQUARE_SIZE))
                            .bg(linear_gradient(
                                90.,
                                linear_color_stop(white(), 0.),
                                linear_color_stop(hue, 1.),
                            ))
                            .child(div().size_full().bg(linear_gradient(
                                180.,
                                linear_color_stop(transparent_black(), 0.),
                                linear_color_stop(black(), 1.),
                            ))),
                    )
                    .child(
                        div()
                            .absolute()
                            .left(px(sv_x - 12.))
                            .top(px(sv_y - 12.))
                            .size(px(24.))
                            .rounded_full()
                            .bg(fill(color))
                            .border_2()
                            .border_color(white()),
                    )
                    .child(
                        div()
                            .absolute()
                            .left(px(hue_x - 6.5))
                            .top(px(hue_y - 12.))
                            .w(px(13.))
                            .h(px(24.))
                            .bg(hue)
                            .border_2()
                            .border_color(white()),
                    ),
            )
    }
}
