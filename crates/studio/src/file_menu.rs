use gpui::prelude::FluentBuilder as _;
use gpui::{
    Anchor, AppContext as _, Context, ElementId, Entity, InteractiveElement, IntoElement, MouseButton,
    ParentElement, Render, SharedString, StatefulInteractiveElement as _, Styled, Subscription, Window, div, px,
};
use gpui_base::{
    Button, Dialog, DialogBackdrop, DialogPopup, DialogTitle,
    input::{Input, InputBase, InputEvent, InputState},
};
use studio_shell::{
    menu::DropdownMenu,
    theme::{colors, radius},
};

use studio_core::{color_space::ColorSpace, pixel::Depth};

use crate::{
    document_presets::{BUILTIN, DocumentPresets, DocumentSetup},
    file,
    unit::{Unit, format_number, parse_positive},
};

const MAX_SIDE: u32 = 300_000;

const MAX_PPI: f64 = 10_000.;

struct NewDialog {
    width: Entity<InputState>,
    height: Entity<InputState>,
    ppi: Entity<InputState>,
    name: Entity<InputState>,
    unit: Unit,
    color_space: ColorSpace,
    depth: Depth,
    _subscriptions: Vec<Subscription>,
}

impl NewDialog {
    fn number(input: &Entity<InputState>, cx: &Context<FileMenu>) -> Option<f64> {
        parse_positive(&input.read(cx).value())
    }

    fn setup(&self, cx: &Context<FileMenu>) -> Option<DocumentSetup> {
        Some(DocumentSetup {
            width: Self::number(&self.width, cx)?,
            height: Self::number(&self.height, cx)?,
            unit: self.unit,
            ppi: Self::number(&self.ppi, cx).filter(|ppi| *ppi <= MAX_PPI)?,
        })
    }

    fn pixels(&self, cx: &Context<FileMenu>) -> Option<(u32, u32, f64)> {
        let setup = self.setup(cx)?;
        let side = |value: f64| {
            setup
                .unit
                .pixels(value, setup.ppi)
                .filter(|side| (1..=MAX_SIDE).contains(side))
        };
        Some((side(setup.width)?, side(setup.height)?, setup.ppi))
    }

    fn apply(&mut self, setup: DocumentSetup, window: &mut Window, cx: &mut Context<FileMenu>) {
        self.unit = setup.unit;
        let values = [
            (&self.width, setup.unit.format(setup.width)),
            (&self.height, setup.unit.format(setup.height)),
            (&self.ppi, format_number(setup.ppi)),
        ];
        for (input, value) in values {
            input.update(cx, |input, cx| input.set_value(value, window, cx));
        }
    }
}

fn same_setup(a: DocumentSetup, b: DocumentSetup) -> bool {
    let close = |a: f64, b: f64| (a - b).abs() < 0.005;
    a.unit == b.unit && close(a.width, b.width) && close(a.height, b.height) && close(a.ppi, b.ppi)
}

pub struct FileMenu {
    new_dialog: Option<NewDialog>,
}

impl FileMenu {
    pub fn new() -> Self {
        Self { new_dialog: None }
    }

    pub fn show_new_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.new_dialog.is_some() {
            return cx.notify();
        }
        let mut subscriptions = Vec::new();
        let mut field = |value: &'static str, confirm: bool, window: &mut Window, cx: &mut Context<Self>| {
            let input = cx.new(|cx| InputState::new(window, cx).default_value(value));
            subscriptions.push(cx.subscribe_in(&input, window, move |this, _, event, window, cx| match event {
                InputEvent::PressEnter { .. } if confirm => {
                    this.confirm_new(cx);
                }
                InputEvent::PressEnter { .. } => this.save_preset(window, cx),
                InputEvent::Change => cx.notify(),
                _ => {}
            }));
            input
        };
        let width = field("1920", true, window, cx);
        let height = field("1080", true, window, cx);
        let ppi = field("72", true, window, cx);
        let name = field("", false, window, cx);
        width.update(cx, |input, cx| input.focus(window, cx));
        self.new_dialog = Some(NewDialog {
            width,
            height,
            ppi,
            name,
            unit: Unit::Pixel,
            color_space: ColorSpace::default(),
            depth: Depth::default(),
            _subscriptions: subscriptions,
        });
        cx.notify();
    }

    fn close_new_dialog(&mut self, cx: &mut Context<Self>) {
        self.new_dialog = None;
        cx.notify();
    }

    fn confirm_new(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(dialog) = &self.new_dialog else {
            return true;
        };
        let Some((width, height, ppi)) = dialog.pixels(cx) else {
            return false;
        };
        let color_space = dialog.color_space;
        let depth = dialog.depth;
        self.new_dialog = None;
        file::create(width, height, color_space, depth, ppi, cx);
        cx.notify();
        true
    }

    fn set_unit(&mut self, unit: Unit, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = &mut self.new_dialog else {
            return;
        };
        match dialog.setup(cx) {
            Some(setup) => {
                let convert = |value: f64| unit.from_pixels(setup.unit.to_pixels(value, setup.ppi), setup.ppi);
                let converted = DocumentSetup {
                    width: convert(setup.width),
                    height: convert(setup.height),
                    unit,
                    ppi: setup.ppi,
                };
                dialog.apply(converted, window, cx);
            }
            None => dialog.unit = unit,
        }
        cx.notify();
    }

    fn swap_sides(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = &self.new_dialog else {
            return;
        };
        let width = dialog.width.read(cx).value();
        let height = dialog.height.read(cx).value();
        dialog.width.update(cx, |input, cx| input.set_value(height, window, cx));
        dialog.height.update(cx, |input, cx| input.set_value(width, window, cx));
        cx.notify();
    }

    fn apply_builtin(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(dialog), Some(preset)) = (&mut self.new_dialog, BUILTIN.get(index)) else {
            return;
        };
        dialog.apply(preset.setup, window, cx);
        cx.notify();
    }

    fn apply_saved(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(preset) = cx.global::<DocumentPresets>().get(id).cloned() else {
            return;
        };
        let Some(dialog) = &mut self.new_dialog else {
            return;
        };
        dialog.apply(preset.setup, window, cx);
        dialog.color_space = preset.color_space;
        dialog.name.update(cx, |input, cx| input.set_value(preset.name, window, cx));
        cx.notify();
    }

    fn save_preset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = &self.new_dialog else {
            return;
        };
        let Some(setup) = dialog.setup(cx) else {
            return;
        };
        let typed = dialog.name.read(cx).value().trim().to_string();
        let name = if typed.is_empty() {
            cx.global::<DocumentPresets>().default_name()
        } else {
            typed
        };
        let color_space = dialog.color_space;
        let input = dialog.name.clone();
        DocumentPresets::save(name.clone(), setup, color_space, cx);
        input.update(cx, |input, cx| input.set_value(name, window, cx));
        cx.notify();
    }

    fn delete_preset(&mut self, id: String, cx: &mut Context<Self>) {
        DocumentPresets::delete(&id, cx);
        cx.notify();
    }

    fn field(id: &'static str, width: f32, input: &Entity<InputState>) -> impl IntoElement {
        InputBase::new(id)
            .w(px(width))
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
            .child(Input::new(input))
    }

    fn row(label: &'static str) -> gpui::Div {
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(div().w(px(72.)).flex_none().child(label))
    }

    fn size_field(id: &'static str, label: &'static str, input: &Entity<InputState>, suffix: &'static str) -> impl IntoElement {
        Self::row(label)
            .child(Self::field(id, 120., input))
            .child(div().text_color(colors().muted_foreground).child(suffix))
    }

    fn unit_field(&self, selected: Unit, cx: &mut Context<Self>) -> impl IntoElement {
        Self::row("Unit").child(div().flex().gap(px(4.)).children(Unit::ALL.map(|unit| {
            Self::button(("new-unit", unit as usize), unit.label(), unit == selected)
                .on_click(cx.listener(move |this, _, window, cx| this.set_unit(unit, window, cx)))
        })))
    }

    fn color_space_field(&self, selected: ColorSpace, cx: &mut Context<Self>) -> impl IntoElement {
        Self::row("Color").child(div().flex().gap(px(4.)).children(ColorSpace::ALL.map(|color_space| {
            Self::button(color_space.label(), color_space.label(), color_space == selected).on_click(
                cx.listener(move |this, _, _, cx| {
                    if let Some(dialog) = &mut this.new_dialog {
                        dialog.color_space = color_space;
                        cx.notify();
                    }
                }),
            )
        })))
    }

    fn depth_field(&self, selected: Depth, cx: &mut Context<Self>) -> impl IntoElement {
        Self::row("Depth").child(div().flex().gap(px(4.)).children(Depth::ALL.map(|depth| {
            Self::button(depth.label(), depth.label(), depth == selected).on_click(cx.listener(move |this, _, _, cx| {
                if let Some(dialog) = &mut this.new_dialog {
                    dialog.depth = depth;
                    cx.notify();
                }
            }))
        })))
    }

    fn summary(dialog: &NewDialog, cx: &Context<Self>) -> SharedString {
        let Some(setup) = dialog.setup(cx) else {
            return "Enter a size and resolution".into();
        };
        let Some((width, height, ppi)) = dialog.pixels(cx) else {
            return format!("Each side must be 1 to {MAX_SIDE} px").into();
        };
        if setup.unit != Unit::Pixel {
            return format!("{width} × {height} px").into();
        }
        let millimetre = |side: u32| format_number(Unit::Millimetre.from_pixels(side as f64, ppi));
        format!("{} × {} mm at {} ppi", millimetre(width), millimetre(height), format_number(ppi)).into()
    }

    fn preset_list(&self, current: Option<DocumentSetup>, color_space: ColorSpace, cx: &mut Context<Self>) -> impl IntoElement {
        let matches = |setup: DocumentSetup| current.is_some_and(|current| same_setup(current, setup));
        let mut list = div().flex().flex_col().gap(px(2.));
        let mut category = "";
        for (index, preset) in BUILTIN.iter().enumerate() {
            if preset.category != category {
                category = preset.category;
                list = list.child(Self::heading(category));
            }
            list = list.child(
                Self::list_button(("new-builtin", index), preset.name, matches(preset.setup))
                    .on_click(cx.listener(move |this, _, window, cx| this.apply_builtin(index, window, cx))),
            );
        }
        let saved: Vec<(String, String, bool)> = cx
            .global::<DocumentPresets>()
            .visible()
            .map(|preset| {
                let selected = matches(preset.setup) && preset.color_space == color_space;
                (preset.id.clone(), preset.name.clone(), selected)
            })
            .collect();
        list = list.child(Self::heading("My Presets"));
        if saved.is_empty() {
            list = list.child(div().px(px(6.)).text_color(colors().muted_foreground).child("None yet"));
        }
        for (index, (id, name, selected)) in saved.into_iter().enumerate() {
            list = list.child(
                Self::list_button(("new-saved", index), name, selected)
                    .on_click(cx.listener(move |this, _, window, cx| this.apply_saved(&id, window, cx))),
            );
        }
        div()
            .id("new-presets")
            .w(px(180.))
            .h(px(360.))
            .flex_none()
            .overflow_y_scroll()
            .border_1()
            .border_color(colors().border)
            .rounded(radius())
            .p(px(4.))
            .child(list)
    }

    fn heading(label: &'static str) -> impl IntoElement {
        div()
            .pt(px(6.))
            .px(px(6.))
            .text_color(colors().muted_foreground)
            .child(label)
    }

    fn list_button(id: impl Into<ElementId>, label: impl Into<SharedString>, selected: bool) -> Button {
        Button::new(id)
            .h(px(26.))
            .px(px(6.))
            .flex()
            .items_center()
            .justify_start()
            .rounded(radius())
            .when(selected, |this| this.bg(colors().primary).text_color(colors().primary_foreground))
            .child(label.into())
    }

    fn preset_actions(&self, dialog: &NewDialog, current: Option<DocumentSetup>, cx: &mut Context<Self>) -> impl IntoElement {
        let selected = current.and_then(|current| {
            let name = dialog.name.read(cx).value();
            cx.global::<DocumentPresets>()
                .visible()
                .find(|preset| preset.name == name.trim() && same_setup(preset.setup, current))
                .map(|preset| preset.id.clone())
        });
        Self::row("Preset")
            .child(Self::field("new-preset-name", 120., &dialog.name))
            .child(
                Self::button("new-preset-save", "Save", false)
                    .on_click(cx.listener(|this, _, window, cx| this.save_preset(window, cx))),
            )
            .when_some(selected, |this, id| {
                this.child(
                    Self::button("new-preset-delete", "Delete", false)
                        .on_click(cx.listener(move |this, _, _, cx| this.delete_preset(id.clone(), cx))),
                )
            })
    }

    fn button(id: impl Into<ElementId>, label: impl Into<SharedString>, primary: bool) -> Button {
        Button::new(id)
            .h(px(28.))
            .px(px(12.))
            .flex()
            .items_center()
            .rounded(radius())
            .border_1()
            .border_color(colors().border)
            .when(primary, |this| this.bg(colors().primary).text_color(colors().primary_foreground))
            .child(label.into())
    }

    fn new_dialog(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let dialog = self.new_dialog.as_ref()?;
        let entity = cx.entity().downgrade();
        let confirm = entity.clone();
        let current = dialog.setup(cx);
        let unit = dialog.unit;
        let settings = div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(Self::size_field("new-width", "Width", &dialog.width, unit.label()))
            .child(Self::size_field("new-height", "Height", &dialog.height, unit.label()))
            .child(Self::row("").child(
                Self::button("new-swap", "Swap", false).on_click(cx.listener(|this, _, window, cx| this.swap_sides(window, cx))),
            ))
            .child(self.unit_field(unit, cx))
            .child(Self::size_field("new-ppi", "Resolution", &dialog.ppi, "ppi"))
            .child(Self::row("").child(div().text_color(colors().muted_foreground).child(Self::summary(dialog, cx))))
            .child(self.color_space_field(dialog.color_space, cx))
            .child(self.depth_field(dialog.depth, cx))
            .child(self.preset_actions(dialog, current, cx));
        Some(
            Dialog::new(cx)
                .on_ok(move |_, _, cx| {
                    confirm
                        .update(cx, |this, cx| this.confirm_new(cx))
                        .unwrap_or(true)
                })
                .on_open_change(move |open, _, _, cx| {
                    if !open {
                        entity.update(cx, |this, cx| this.close_new_dialog(cx)).ok();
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
                        .w(px(620.))
                        .p(px(16.))
                        .flex()
                        .flex_col()
                        .gap(px(12.))
                        .bg(colors().surface)
                        .border_1()
                        .border_color(colors().border)
                        .rounded(radius())
                        .child(DialogTitle::new().child("New Document"))
                        .child(
                            div()
                                .flex()
                                .gap(px(16.))
                                .child(self.preset_list(current, dialog.color_space, cx))
                                .child(settings),
                        )
                        .child(
                            div()
                                .flex()
                                .justify_end()
                                .gap(px(8.))
                                .child(Self::button("new-cancel", "Cancel", false).on_click(
                                    cx.listener(|this, _, _, cx| this.close_new_dialog(cx)),
                                ))
                                .child(Self::button("new-create", "Create", true).on_click(
                                    cx.listener(|this, _, _, cx| {
                                        this.confirm_new(cx);
                                    }),
                                )),
                        ),
                ),
        )
    }
}

impl Render for FileMenu {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if cfg!(any(target_os = "ios", target_os = "macos", target_os = "windows")) {
            return div().children(self.new_dialog(cx)).into_any_element();
        }
        let entity = cx.entity().downgrade();
        let trigger = div()
            .id("file-menu-trigger")
            .px(px(6.))
            .rounded(radius())
            .cursor_pointer()
            .hover(|style| style.bg(colors().accent))
            .child("File");
        div()
            .child(
                DropdownMenu::new("file-menu", trigger)
                    .anchor(Anchor::BottomLeft)
                    .item("New…", move |window, cx| {
                        entity
                            .update(cx, |this, cx| this.show_new_dialog(window, cx))
                            .ok();
                    })
                    .item("Open…", |_, cx| file::prompt_open(cx))
                    .item("Export PNG…", |_, cx| crate::export::export_png(cx))
                    .item("Export PNG as sRGB…", |_, cx| crate::export::export_srgb_png(cx))
                    .item("Timelapse", |_, cx| crate::timelapse::play_active(cx)),
            )
            .children(self.new_dialog(cx))
            .into_any_element()
    }
}
