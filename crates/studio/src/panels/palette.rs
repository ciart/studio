use gpui::prelude::FluentBuilder as _;
use gpui::{
    AppContext as _, Context, Div, ElementId, Entity, InteractiveElement, IntoElement, MouseButton,
    ParentElement, Render, Rgba, SharedString, Stateful, StatefulInteractiveElement, Styled,
    Subscription, Window, div, px,
};
use gpui_base::input::{Input, InputBase, InputEvent, InputState};
use studio_shell::theme::{colors, drop_target, radius};

use crate::{
    color_history::ColorHistory,
    palettes::{Palettes, Swatch},
};

const SWATCH: f32 = 24.;

#[derive(Clone, Copy)]
enum SwatchDrag {
    Palette(usize),
    History(usize),
}

struct SwatchPreview(Rgba);

impl Render for SwatchPreview {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size(px(SWATCH))
            .rounded(radius())
            .border_1()
            .border_color(colors().ring)
            .bg(self.0)
    }
}

pub struct PalettePanel {
    selected: Option<usize>,
    renaming: Option<String>,
    name: Option<(Entity<InputState>, Subscription)>,
    _palettes: Subscription,
    _history: Subscription,
}

impl PalettePanel {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            selected: None,
            renaming: None,
            name: None,
            _palettes: cx.observe_global::<Palettes>(|this, cx| {
                let count = cx
                    .global::<Palettes>()
                    .selected()
                    .map_or(0, |palette| palette.colors.len());
                if this.selected.is_some_and(|index| index >= count) {
                    this.selected = None;
                }
                cx.notify();
            }),
            _history: cx.observe_global::<ColorHistory>(|_, cx| cx.notify()),
        }
    }

    fn name_input(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<InputState> {
        if let Some((input, _)) = &self.name {
            return input.clone();
        }
        let input = cx.new(|cx| InputState::new(window, cx));
        let subscription = cx.subscribe_in(&input, window, |this, input, event, _, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.commit_name(input, cx);
            }
        });
        self.name = Some((input.clone(), subscription));
        input
    }

    fn start_renaming(&mut self, id: String, name: String, window: &mut Window, cx: &mut Context<Self>) {
        let input = self.name_input(window, cx);
        input.update(cx, |input, cx| {
            input.set_value(name, window, cx);
            input.focus(window, cx);
        });
        self.renaming = Some(id);
        cx.notify();
    }

    fn commit_name(&mut self, input: &Entity<InputState>, cx: &mut Context<Self>) {
        let name = input.read(cx).value().trim().to_string();
        let Some(id) = self.renaming.take() else {
            return;
        };
        if !name.is_empty() {
            Palettes::rename(&id, name, cx);
        }
        cx.notify();
    }

    fn drop_at(&mut self, drag: SwatchDrag, at: Option<usize>, cx: &mut Context<Self>) {
        match drag {
            SwatchDrag::Palette(from) => {
                let last = cx
                    .global::<Palettes>()
                    .selected()
                    .map_or(0, |palette| palette.colors.len().saturating_sub(1));
                let to = at.unwrap_or(last);
                Palettes::move_color(from, to, cx);
                self.selected = Some(to.min(last));
            }
            SwatchDrag::History(index) => {
                let Some(swatch) = cx.global::<ColorHistory>().colors().get(index).copied() else {
                    return;
                };
                Palettes::insert_color(swatch, at, cx);
            }
        }
        cx.notify();
    }

    fn button(
        &self,
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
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
            .bg(if selected { colors().primary } else { colors().secondary })
            .hover(|this| this.border_color(colors().input))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                on_click(this, window, cx);
            }))
            .child(label.into())
    }

    fn swatch(
        &self,
        id: impl Into<ElementId>,
        swatch: Swatch,
        selected: bool,
        drag: SwatchDrag,
    ) -> Stateful<Div> {
        let fill = swatch.fill();
        div()
            .id(id)
            .size(px(SWATCH))
            .flex_none()
            .rounded(radius())
            .border_2()
            .border_color(if selected { colors().ring } else { colors().border })
            .bg(fill)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_drag(drag, move |_, _, _, cx| cx.new(|_| SwatchPreview(fill)))
    }

    fn palette_row(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let palettes = cx.global::<Palettes>();
        let current = palettes.selected().map(|palette| (palette.id.clone(), palette.name.clone()));
        let deletable = palettes.palettes().count() > 1;
        let entries: Vec<(String, String)> = palettes
            .palettes()
            .map(|palette| (palette.id.clone(), palette.name.clone()))
            .collect();
        let default_name = palettes.default_name();
        let list = div().flex().flex_wrap().gap(px(4.)).children(entries.into_iter().enumerate().map(
            |(index, (id, name))| {
                let active = current.as_ref().is_some_and(|(current, _)| *current == id);
                self.button(
                    ("palette-choice", index),
                    name,
                    active,
                    move |this, _, cx| {
                        this.selected = None;
                        this.renaming = None;
                        Palettes::select(&id, cx);
                    },
                    cx,
                )
            },
        ));
        let actions = if self.renaming.is_some() {
            let input = self.name_input(window, cx);
            let field = InputBase::new("palette-name")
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
            div()
                .flex()
                .gap(px(4.))
                .child(field)
                .child(self.button(
                    "palette-name-save",
                    "Save",
                    false,
                    move |this, _, cx| this.commit_name(&input, cx),
                    cx,
                ))
                .child(self.button(
                    "palette-name-cancel",
                    "Cancel",
                    false,
                    |this, _, cx| {
                        this.renaming = None;
                        cx.notify();
                    },
                    cx,
                ))
        } else {
            div()
                .flex()
                .flex_wrap()
                .gap(px(4.))
                .child(self.button(
                    "palette-new",
                    "New",
                    false,
                    move |this, window, cx| {
                        let id = Palettes::create(default_name.clone(), cx);
                        this.selected = None;
                        this.start_renaming(id, default_name.clone(), window, cx);
                    },
                    cx,
                ))
                .when_some(current.clone(), |this, (id, name)| {
                    this.child(self.button(
                        "palette-rename",
                        "Rename",
                        false,
                        move |this, window, cx| {
                            this.start_renaming(id.clone(), name.clone(), window, cx)
                        },
                        cx,
                    ))
                })
                .when_some(current.filter(|_| deletable), |this, (id, _)| {
                    this.child(self.button(
                        "palette-delete",
                        "Delete palette",
                        false,
                        move |this, _, cx| {
                            this.selected = None;
                            Palettes::delete(&id, cx);
                        },
                        cx,
                    ))
                })
        };
        div().flex().flex_col().gap(px(4.)).child(list).child(actions)
    }

    fn colors_grid(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let colors_list: Vec<Swatch> = cx
            .global::<Palettes>()
            .selected()
            .map(|palette| palette.colors.clone())
            .unwrap_or_default();
        let selected = self.selected;
        div()
            .id("palette-colors")
            .min_h(px(SWATCH + 8.))
            .p(px(4.))
            .flex()
            .flex_wrap()
            .gap(px(4.))
            .rounded(radius())
            .border_1()
            .border_color(colors().border)
            .drag_over::<SwatchDrag>(|style, _, _, _| style.bg(drop_target()))
            .on_drop(cx.listener(|this, drag: &SwatchDrag, _, cx| this.drop_at(*drag, None, cx)))
            .children(colors_list.into_iter().enumerate().map(|(index, swatch)| {
                self.swatch(
                    ("palette-color", index),
                    swatch,
                    selected == Some(index),
                    SwatchDrag::Palette(index),
                )
                .drag_over::<SwatchDrag>(|style, _, _, _| style.border_color(colors().ring))
                .on_drop(cx.listener(move |this, drag: &SwatchDrag, _, cx| {
                    cx.stop_propagation();
                    this.drop_at(*drag, Some(index), cx);
                }))
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.selected = Some(index);
                    swatch.apply(cx);
                    cx.notify();
                }))
            }))
    }

    fn history_grid(&self, cx: &mut Context<Self>) -> Div {
        let history: Vec<Swatch> = cx.global::<ColorHistory>().colors().to_vec();
        div()
            .flex()
            .flex_wrap()
            .gap(px(4.))
            .children(history.into_iter().enumerate().map(|(index, swatch)| {
                self.swatch(("history-color", index), swatch, false, SwatchDrag::History(index))
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.stop_propagation();
                        swatch.apply(cx);
                    }))
            }))
    }
}

impl Render for PalettePanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let selected = self.selected;
        let palette_row = self.palette_row(window, cx);
        let grid = self.colors_grid(cx);
        let history = self.history_grid(cx);
        let actions = div()
            .flex()
            .gap(px(4.))
            .child(self.button(
                "palette-add",
                "Add current",
                false,
                |this, _, cx| {
                    let swatch = Swatch::current(cx);
                    Palettes::insert_color(swatch, None, cx);
                    this.selected = cx
                        .global::<Palettes>()
                        .selected()
                        .and_then(|palette| palette.colors.len().checked_sub(1));
                },
                cx,
            ))
            .when_some(selected, |this, index| {
                this.child(self.button(
                    "palette-remove",
                    "Remove",
                    false,
                    move |this, _, cx| {
                        this.selected = None;
                        Palettes::remove_color(index, cx);
                    },
                    cx,
                ))
            });
        div()
            .id("palette-panel")
            .size_full()
            .overflow_y_scroll()
            .p(px(8.))
            .flex()
            .flex_col()
            .gap(px(8.))
            .text_color(colors().foreground)
            .child(palette_row)
            .child(grid)
            .child(actions)
            .child(div().child("Recent"))
            .child(history)
    }
}
