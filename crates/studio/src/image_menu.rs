use gpui::prelude::FluentBuilder as _;
use gpui::{
    Anchor, App, AppContext as _, Context, Entity, InteractiveElement, IntoElement, MouseButton,
    ParentElement, Render, Styled, Subscription, Window, actions, div, px,
};
use gpui_base::{
    Button, Dialog, DialogBackdrop, DialogPopup, DialogTitle,
    input::{Input, InputBase, InputEvent, InputState},
};
use studio_core::{
    document::Document,
    operation::OperationKind,
    selection::{PixelRect, Selection, SelectionShape},
};
use studio_shell::{
    menu::DropdownMenu,
    theme::{colors, radius},
};

use crate::{
    documents::{DocumentManager, edit_document},
    unit::{Unit, parse_positive},
    workspace::Workspace,
};

const MAX_SIDE: u32 = 300_000;

actions!(studio, [CanvasSize, CropToSelection]);

pub fn init(cx: &mut App) {
    cx.on_action(|_: &CanvasSize, cx| cx.defer(show_canvas_size_dialog));
    cx.on_action(|_: &CropToSelection, cx| crop_to_selection(cx));
}

fn show_canvas_size_dialog(cx: &mut App) {
    let windows = cx.active_window().into_iter().chain(cx.windows());
    for window in windows.collect::<Vec<_>>() {
        let Some(window) = window.downcast::<Workspace>() else {
            continue;
        };
        if window
            .update(cx, |workspace, window, cx| {
                workspace.show_canvas_size_dialog(window, cx)
            })
            .is_ok()
        {
            return;
        }
    }
}

fn shifted(selection: &Selection, offset: (i32, i32)) -> Selection {
    Selection {
        shapes: selection
            .shapes
            .iter()
            .map(|shape| SelectionShape {
                points: shape
                    .points
                    .iter()
                    .map(|(x, y)| (x + offset.0 as f64, y + offset.1 as f64))
                    .collect(),
                subtract: shape.subtract,
            })
            .collect(),
    }
}

fn resize(document: &mut Document, width: u32, height: u32, offset: (i32, i32)) -> bool {
    document.group(|document| {
        let selection = document.selection().map(|selection| shifted(selection, offset));
        let resized = document.submit(OperationKind::ResizeCanvas {
            width,
            height,
            offset,
        });
        if resized && selection.is_some() {
            document.set_selection(selection);
        }
        resized
    })
}

pub fn crop_to_selection(cx: &mut App) {
    let Some(document) = cx.global::<DocumentManager>().active() else {
        return;
    };
    edit_document(&document, cx, |document| {
        let size = document.size();
        let canvas = PixelRect {
            x: 0,
            y: 0,
            width: size.width as i32,
            height: size.height as i32,
        };
        let Some(rect) = document
            .selection()
            .and_then(Selection::bounds)
            .and_then(|bounds| bounds.intersect(&canvas))
        else {
            return;
        };
        resize(document, rect.width as u32, rect.height as u32, (-rect.x, -rect.y));
    });
}

struct SizeDialog {
    width: Entity<InputState>,
    height: Entity<InputState>,
    anchor: (u8, u8),
    unit: Unit,
    ppi: f64,
    _enter: [Subscription; 2],
}

impl SizeDialog {
    fn side(&self, input: &Entity<InputState>, cx: &Context<ImageMenu>) -> Option<u32> {
        parse_positive(&input.read(cx).value())
            .and_then(|value| self.unit.pixels(value, self.ppi))
            .filter(|side| (1..=MAX_SIDE).contains(side))
    }
}

pub struct ImageMenu {
    dialog: Option<SizeDialog>,
}

impl ImageMenu {
    pub fn new() -> Self {
        Self { dialog: None }
    }

    pub fn show_canvas_size_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog.is_some() {
            return cx.notify();
        }
        let Some(document) = cx.global::<DocumentManager>().active() else {
            return;
        };
        let size = document.read(cx).size();
        let ppi = document.read(cx).ppi();
        let field = |value: u32, window: &mut Window, cx: &mut Context<Self>| {
            let input = cx.new(|cx| InputState::new(window, cx).default_value(value.to_string()));
            let enter = cx.subscribe_in(&input, window, |this, _, event, _, cx| match event {
                InputEvent::PressEnter { .. } => {
                    this.confirm(cx);
                }
                InputEvent::Change => cx.notify(),
                _ => {}
            });
            (input, enter)
        };
        let (width, width_enter) = field(size.width, window, cx);
        let (height, height_enter) = field(size.height, window, cx);
        width.update(cx, |input, cx| input.focus(window, cx));
        self.dialog = Some(SizeDialog {
            width,
            height,
            anchor: (1, 1),
            unit: Unit::Pixel,
            ppi,
            _enter: [width_enter, height_enter],
        });
        cx.notify();
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        self.dialog = None;
        cx.notify();
    }

    fn set_anchor(&mut self, anchor: (u8, u8), cx: &mut Context<Self>) {
        if let Some(dialog) = &mut self.dialog {
            dialog.anchor = anchor;
            cx.notify();
        }
    }

    fn set_unit(&mut self, unit: Unit, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = &mut self.dialog else {
            return;
        };
        let (from, ppi) = (dialog.unit, dialog.ppi);
        for input in [dialog.width.clone(), dialog.height.clone()] {
            if let Some(value) = parse_positive(&input.read(cx).value()) {
                let converted = unit.format(unit.from_pixels(from.to_pixels(value, ppi), ppi));
                input.update(cx, |input, cx| input.set_value(converted, window, cx));
            }
        }
        dialog.unit = unit;
        cx.notify();
    }

    fn confirm(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(dialog) = &self.dialog else {
            return true;
        };
        let (Some(width), Some(height)) = (dialog.side(&dialog.width, cx), dialog.side(&dialog.height, cx)) else {
            return false;
        };
        let anchor = dialog.anchor;
        self.dialog = None;
        if let Some(document) = cx.global::<DocumentManager>().active() {
            edit_document(&document, cx, |document| {
                let size = document.size();
                let shift = |grown: i64, position: u8| match position {
                    0 => 0,
                    1 => grown.div_euclid(2),
                    _ => grown,
                } as i32;
                let offset = (
                    shift(width as i64 - size.width as i64, anchor.0),
                    shift(height as i64 - size.height as i64, anchor.1),
                );
                if (width, height, offset) != (size.width, size.height, (0, 0)) {
                    resize(document, width, height, offset);
                }
            });
        }
        cx.notify();
        true
    }

    fn unit_field(&self, dialog: &SizeDialog, cx: &mut Context<Self>) -> impl IntoElement {
        let selected = dialog.unit;
        let summary = match (dialog.side(&dialog.width, cx), dialog.side(&dialog.height, cx)) {
            (Some(width), Some(height)) if selected != Unit::Pixel => format!("{width} × {height} px"),
            (Some(_), Some(_)) => String::new(),
            _ => format!("Each side must be 1 to {MAX_SIDE} px"),
        };
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().w(px(48.)).child("Unit"))
                    .child(div().flex().gap(px(4.)).children(Unit::ALL.map(|unit| {
                        Self::button(unit.label(), unit.label(), unit == selected)
                            .on_click(cx.listener(move |this, _, window, cx| this.set_unit(unit, window, cx)))
                    }))),
            )
            .child(
                div()
                    .pl(px(56.))
                    .text_color(colors().muted_foreground)
                    .child(summary),
            )
    }

    fn size_field(id: &'static str, label: &'static str, input: &Entity<InputState>) -> impl IntoElement {
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(div().w(px(48.)).child(label))
            .child(
                InputBase::new(id)
                    .w(px(120.))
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
                    .child(Input::new(input)),
            )
    }

    fn button(id: &'static str, label: &'static str, primary: bool) -> Button {
        Button::new(id)
            .h(px(28.))
            .px(px(12.))
            .flex()
            .items_center()
            .rounded(radius())
            .border_1()
            .border_color(colors().border)
            .when(primary, |this| this.bg(colors().primary).text_color(colors().primary_foreground))
            .child(label)
    }

    fn anchor_grid(&self, selected: (u8, u8), cx: &mut Context<Self>) -> impl IntoElement {
        let mut rows = Vec::new();
        for row in 0..3u8 {
            let mut cells = Vec::new();
            for column in 0..3u8 {
                let anchor = (column, row);
                cells.push(
                    Button::new(("canvas-anchor", (row * 3 + column) as usize))
                        .size(px(20.))
                        .rounded(radius())
                        .border_1()
                        .border_color(colors().border)
                        .when(anchor == selected, |this| this.bg(colors().primary))
                        .on_click(cx.listener(move |this, _, _, cx| this.set_anchor(anchor, cx))),
                );
            }
            rows.push(div().flex().gap(px(2.)).children(cells));
        }
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(div().w(px(48.)).child("Anchor"))
            .child(div().flex().flex_col().gap(px(2.)).children(rows))
    }

    fn dialog(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let dialog = self.dialog.as_ref()?;
        let entity = cx.entity().downgrade();
        let confirm = entity.clone();
        Some(
            Dialog::new(cx)
                .on_ok(move |_, _, cx| confirm.update(cx, |this, cx| this.confirm(cx)).unwrap_or(true))
                .on_open_change(move |open, _, _, cx| {
                    if !open {
                        entity.update(cx, |this, cx| this.close(cx)).ok();
                    }
                })
                .backdrop(
                    DialogBackdrop::new()
                        .absolute()
                        .inset_0()
                        .bg(gpui::black())
                        .opacity(0.4),
                )
                .popup(
                    DialogPopup::new()
                        .w(px(280.))
                        .p(px(16.))
                        .flex()
                        .flex_col()
                        .gap(px(12.))
                        .bg(colors().surface)
                        .border_1()
                        .border_color(colors().border)
                        .rounded(radius())
                        .child(DialogTitle::new().child("Canvas Size"))
                        .child(Self::size_field("canvas-width", "Width", &dialog.width))
                        .child(Self::size_field("canvas-height", "Height", &dialog.height))
                        .child(self.unit_field(dialog, cx))
                        .child(self.anchor_grid(dialog.anchor, cx))
                        .child(
                            div()
                                .flex()
                                .justify_end()
                                .gap(px(8.))
                                .child(
                                    Self::button("canvas-cancel", "Cancel", false)
                                        .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
                                )
                                .child(Self::button("canvas-apply", "Apply", true).on_click(
                                    cx.listener(|this, _, _, cx| {
                                        this.confirm(cx);
                                    }),
                                )),
                        ),
                ),
        )
    }
}

impl Render for ImageMenu {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if cfg!(any(target_os = "ios", target_os = "macos", target_os = "windows")) {
            return div().children(self.dialog(cx)).into_any_element();
        }
        let entity = cx.entity().downgrade();
        let trigger = div()
            .id("image-menu-trigger")
            .px(px(6.))
            .rounded(radius())
            .cursor_pointer()
            .hover(|style| style.bg(colors().accent))
            .child("Image");
        div()
            .child(
                DropdownMenu::new("image-menu", trigger)
                    .anchor(Anchor::BottomLeft)
                    .item("Canvas Size…", move |window, cx| {
                        entity
                            .update(cx, |this, cx| this.show_canvas_size_dialog(window, cx))
                            .ok();
                    })
                    .item("Crop to Selection", |_, cx| crop_to_selection(cx)),
            )
            .children(self.dialog(cx))
            .into_any_element()
    }
}
