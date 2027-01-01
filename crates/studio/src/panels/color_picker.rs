use gpui::{
    Bounds, Context, DispatchPhase, Hitbox, HitboxBehavior, InteractiveElement, IntoElement,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, Pixels, Point,
    Render, Rgba, ShaderProgram, StatefulInteractiveElement, Styled, Subscription, TouchDragEvent, TouchPhase, Window, black,
    canvas, div, img, linear_color_stop, linear_gradient, prelude::FluentBuilder as _, px,
    transparent_black, white,
};
use studio_core::color_space::ColorSpace;

use studio_shell::theme::{colors, radius};

use crate::{
    documents::DocumentManager,
    tools::{ColorSlot, Hsva, ToolManager},
};

const RING: f32 = 268.;
const CENTRE: f32 = RING / 2.;
const HUE_RADIUS: f32 = 127.;
const SQUARE_ORIGIN: f32 = 62.;
const SQUARE_SIZE: f32 = 143.;
const RING_INNER: f32 = 118.6;
const SLOT: f32 = 26.;

#[derive(Clone, Copy)]
enum Swatch {
    Picker,
    Circle,
    Rect,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Drag {
    Hue,
    Square,
}

#[derive(Clone, Copy, PartialEq)]
struct Slots {
    primary: Hsva,
    secondary: Hsva,
    active: ColorSlot,
    drawing: ColorSlot,
}

impl Slots {
    fn read(tools: &ToolManager) -> Self {
        Self {
            primary: tools.slot_color(ColorSlot::Primary).unwrap_or(Hsva::BLACK),
            secondary: tools.slot_color(ColorSlot::Secondary).unwrap_or(Hsva::WHITE),
            active: tools.active_slot(),
            drawing: tools.drawing_slot(),
        }
    }
}

pub struct ColorPickerPanel {
    color: Hsva,
    slots: Slots,
    bounds: Option<Bounds<Pixels>>,
    drag: Option<Drag>,
    program: ShaderProgram,
    _tools: Subscription,
    _documents: Subscription,
}

impl ColorPickerPanel {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            color: cx.global::<ToolManager>().editing_color(),
            slots: Slots::read(cx.global::<ToolManager>()),
            bounds: None,
            drag: None,
            program: ShaderProgram::new(format!(
                "{}\n{}",
                include_str!("display_p3.wgsl"),
                include_str!("color_picker.wgsl")
            )),
            _documents: cx.observe_global::<DocumentManager>(|_, cx| cx.notify()),
            _tools: cx.observe_global::<ToolManager>(|this, cx| {
                let color = cx.global::<ToolManager>().editing_color();
                let slots = Slots::read(cx.global::<ToolManager>());
                if color != this.color || slots != this.slots {
                    this.color = color;
                    this.slots = slots;
                    cx.notify();
                }
            }),
        }
    }

    fn target(&self, position: Point<Pixels>) -> Option<Drag> {
        let (x, y) = self.local(position)?;
        let square = SQUARE_ORIGIN..=SQUARE_ORIGIN + SQUARE_SIZE;
        let distance = (x - CENTRE).hypot(y - CENTRE);
        if square.contains(&x) && square.contains(&y) {
            Some(Drag::Square)
        } else if (110.0..=CENTRE + 6.).contains(&distance) {
            Some(Drag::Hue)
        } else {
            None
        }
    }

    fn mouse_down(&mut self, event: &MouseDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.drag = self.target(event.position);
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
                self.drag = self.target(event.start_position);
                if self.drag.is_none() {
                    return;
                }
                window.prevent_default();
                cx.stop_propagation();
                self.drag_to(event.start_position, cx);
            }
            TouchPhase::Moved => {
                if self.drag.is_some() {
                    cx.stop_propagation();
                    self.drag_to(event.position, cx);
                }
            }
            TouchPhase::Ended | TouchPhase::Cancelled => {
                if self.drag.take().is_some() {
                    cx.stop_propagation();
                    cx.notify();
                }
            }
        }
    }

    fn paint(
        &mut self,
        bounds: Bounds<Pixels>,
        hitbox: Hitbox,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.bounds = Some(bounds);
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

fn slot_button(
    slot: ColorSlot,
    slots: Slots,
    cx: &mut Context<ColorPickerPanel>,
) -> impl IntoElement {
    let selected = slots.active == slot;
    let remembered = slot != ColorSlot::Transparent && slots.drawing == slot;
    let (id, color) = match slot {
        ColorSlot::Primary => ("color-slot-primary", Some(slots.primary)),
        ColorSlot::Secondary => ("color-slot-secondary", Some(slots.secondary)),
        ColorSlot::Transparent => ("color-slot-transparent", None),
    };
    div()
        .id(id)
        .size(px(SLOT))
        .flex_none()
        .rounded(radius())
        .border_2()
        .border_color(if selected {
            colors().ring
        } else if remembered {
            colors().input
        } else {
            colors().border
        })
        .p(px(2.))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(cx.listener(move |_, _, _, cx| {
            cx.stop_propagation();
            let tools = cx.global_mut::<ToolManager>();
            if slot == ColorSlot::Transparent {
                tools.toggle_transparent();
            } else {
                tools.select_slot(slot);
            }
        }))
        .child(match color {
            Some(color) => div().size_full().rounded(px(2.)).bg(fill(color)),
            None => div()
                .size_full()
                .rounded(px(2.))
                .bg(white())
                .flex()
                .items_center()
                .justify_center()
                .text_color(black())
                .child("∅"),
        })
}

fn fill(color: Hsva) -> Rgba {
    let [r, g, b] = color.rgb();
    Rgba { r, g, b, a: 1. }
}

fn wide(program: &ShaderProgram, swatch: Swatch, color: Hsva) -> impl IntoElement {
    let program = program.clone();
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let scale = window.scale_factor();
            let [r, g, b] = color.rgb();
            let params = [
                swatch as u32 as f32,
                color.h,
                CENTRE * scale,
                CENTRE * scale,
                RING_INNER * scale,
                SQUARE_ORIGIN * scale,
                SQUARE_SIZE * scale,
                0.,
                r,
                g,
                b,
                1.,
            ];
            let bytes: Vec<u8> = params.iter().flat_map(|value| value.to_ne_bytes()).collect();
            if let Err(error) = window.paint_shader(bounds, &program, &bytes, &[]) {
                eprintln!("color picker shader: {error:#}");
            }
        },
    )
    .absolute()
    .size_full()
}

impl Render for ColorPickerPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entity = cx.entity();
        let color = self.color;
        let display_p3 = cx
            .global::<DocumentManager>()
            .active()
            .is_some_and(|document| document.read(cx).color_space() == ColorSpace::DisplayP3);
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
                            |bounds, window, _| {
                                window.insert_hitbox(bounds, HitboxBehavior::Normal)
                            },
                            move |bounds, hitbox, window, cx| {
                                entity
                                    .update(cx, |this, cx| this.paint(bounds, hitbox, window, cx));
                            },
                        )
                        .absolute()
                        .size_full(),
                    )
                    .when(display_p3, |this| {
                        this.child(
                            div()
                                .absolute()
                                .left_0()
                                .top_0()
                                .size(px(RING))
                                .child(wide(&self.program, Swatch::Picker, color)),
                        )
                    })
                    .when(!display_p3, |this| {
                        this.child(
                            img("images/hue_ring.png")
                                .absolute()
                                .left_0()
                                .top_0()
                                .size(px(RING)),
                        )
                    })
                    .when(!display_p3, |this| this.child(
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
                    ))
                    .child(
                        div()
                            .absolute()
                            .left_0()
                            .top(px(RING - SLOT))
                            .flex()
                            .gap(px(2.))
                            .child(slot_button(ColorSlot::Primary, self.slots, cx))
                            .child(slot_button(ColorSlot::Secondary, self.slots, cx)),
                    )
                    .child(
                        div()
                            .absolute()
                            .left(px(RING - SLOT * 2. - 2.))
                            .top(px(RING - SLOT))
                            .flex()
                            .gap(px(2.))
                            .child(
                                div()
                                    .id("color-slot-swap")
                                    .size(px(SLOT))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(radius())
                                    .border_1()
                                    .border_color(colors().border)
                                    .bg(colors().secondary)
                                    .text_color(colors().foreground)
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                    .on_click(cx.listener(|_, _, _, cx| {
                                        cx.stop_propagation();
                                        cx.global_mut::<ToolManager>().swap_slots();
                                    }))
                                    .child("⇄"),
                            )
                            .child(slot_button(ColorSlot::Transparent, self.slots, cx)),
                    )
                    .child(
                        div()
                            .absolute()
                            .left(px(sv_x - 12.))
                            .top(px(sv_y - 12.))
                            .size(px(24.))
                            .rounded_full()
                            .when(!display_p3, |this| this.bg(fill(color)))
                            .border_2()
                            .border_color(white())
                            .when(display_p3, |this| {
                                this.child(wide(&self.program, Swatch::Circle, color))
                            }),
                    )
                    .child(
                        div()
                            .absolute()
                            .left(px(hue_x - 6.5))
                            .top(px(hue_y - 12.))
                            .w(px(13.))
                            .h(px(24.))
                            .when(!display_p3, |this| this.bg(hue))
                            .border_2()
                            .border_color(white())
                            .when(display_p3, |this| {
                                this.child(wide(&self.program, Swatch::Rect, Hsva { s: 1., v: 1., ..color }))
                            }),
                    ),
            )
    }
}
