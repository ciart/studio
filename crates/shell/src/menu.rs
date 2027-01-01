use gpui::prelude::FluentBuilder as _;
use gpui::{
    Action, Anchor, AnyElement, App, Menu as PlatformMenu, MenuItem as PlatformMenuItem, DispatchPhase, ElementId, Entity, HitboxBehavior, InteractiveElement,
    IntoElement, LongPressEvent, MouseButton,
    ParentElement, Pixels, Point, RenderOnce, SharedString, Stateful, StatefulInteractiveElement,
    StyleRefinement, Styled, TouchPhase, Window, canvas, div, px, Div,
};
use gpui_base::{Popover, PopoverState, Selectable};

use crate::theme::{colors, radius};

pub struct MenuItem {
    label: SharedString,
    handler: Box<dyn Fn(&mut Window, &mut App)>,
}

impl MenuItem {
    pub fn new(
        label: impl Into<SharedString>,
        handler: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            label: label.into(),
            handler: Box::new(handler),
        }
    }
}

fn menu_panel(items: Vec<MenuItem>, state: Entity<PopoverState>) -> impl IntoElement {
    div()
        .min_w(px(160.))
        .p(px(4.))
        .flex()
        .flex_col()
        .bg(colors().surface)
        .border_1()
        .border_color(colors().border)
        .rounded(radius())
        .children(items.into_iter().enumerate().map(move |(index, item)| {
            let state = state.clone();
            div()
                .id(index)
                .px(px(8.))
                .py(px(4.))
                .rounded(radius())
                .cursor_pointer()
                .hover(|style| style.bg(colors().accent))
                .child(item.label)
                .on_click(move |_, window, cx| {
                    state.update(cx, |state, cx| state.dismiss(window, cx));
                    (item.handler)(window, cx);
                })
        }))
}

fn shortcut_text(action: &dyn Action, window: &Window, cx: &App) -> Option<SharedString> {
    let binding = window.highest_precedence_binding_for_action(action, cx)?;
    let os = cx.platform_info().os;
    Some(
        binding
            .keystrokes()
            .iter()
            .map(|keystroke| keystroke.display(os).to_string())
            .collect::<Vec<_>>()
            .join(" ")
            .into(),
    )
}

fn platform_menu_rows(
    items: Vec<PlatformMenuItem>,
    menu_disabled: bool,
    state: &Entity<PopoverState>,
    window: &Window,
    cx: &App,
    rows: &mut Vec<AnyElement>,
) {
    #[allow(deprecated)]
    for item in items {
        let index = rows.len();
        match item {
            PlatformMenuItem::Separator => rows.push(
                div()
                    .h(px(1.))
                    .my(px(4.))
                    .bg(colors().border)
                    .into_any_element(),
            ),
            PlatformMenuItem::Submenu(menu) => {
                rows.push(
                    div()
                        .px(px(8.))
                        .py(px(4.))
                        .text_color(colors().muted_foreground)
                        .child(menu.name)
                        .into_any_element(),
                );
                platform_menu_rows(menu.items, menu_disabled || menu.disabled, state, window, cx, rows);
            }
            PlatformMenuItem::SystemMenu(_) => {}
            PlatformMenuItem::Action {
                name,
                action,
                checked,
                disabled,
                ..
            } => {
                let enabled =
                    !menu_disabled && !disabled && window.is_action_available(action.as_ref(), cx);
                let shortcut = shortcut_text(action.as_ref(), window, cx);
                let state = state.clone();
                rows.push(
                    div()
                        .id(index)
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .px(px(8.))
                        .py(px(4.))
                        .rounded(radius())
                        .when(!enabled, |row| row.text_color(colors().muted_foreground))
                        .when(enabled, |row| {
                            row.cursor_pointer()
                                .hover(|style| style.bg(colors().accent))
                                .on_click(move |_, window, cx| {
                                    state.update(cx, |state, cx| state.dismiss(window, cx));
                                    window.dispatch_action(action.boxed_clone(), cx);
                                })
                        })
                        .child(div().w(px(12.)).flex_none().when(checked, |el| el.child("✓")))
                        .child(div().flex_1().child(name))
                        .children(shortcut.map(|shortcut| {
                            div()
                                .pl(px(16.))
                                .text_color(colors().muted_foreground)
                                .child(shortcut)
                        }))
                        .into_any_element(),
                );
            }
        }
    }
}

fn platform_menu_panel(
    menu: PlatformMenu,
    state: Entity<PopoverState>,
    window: &Window,
    cx: &App,
) -> Stateful<Div> {
    let mut rows = Vec::new();
    platform_menu_rows(menu.items, menu.disabled, &state, window, cx, &mut rows);
    div()
        .id("menu-bar-panel")
        .min_w(px(200.))
        .p(px(4.))
        .flex()
        .flex_col()
        .bg(colors().surface)
        .border_1()
        .border_color(colors().border)
        .rounded(radius())
        .children(rows)
}

#[derive(IntoElement)]
pub struct MenuBar {
    menus: Vec<PlatformMenu>,
}

impl MenuBar {
    pub fn new(menus: Vec<PlatformMenu>) -> Self {
        Self { menus }
    }
}

impl RenderOnce for MenuBar {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let current = window.use_keyed_state("menu-bar-open", cx, |_, _| None::<usize>);
        let open_index = *current.read(cx);
        div()
            .id("menu-bar")
            .occlude()
            .h_full()
            .flex()
            .items_center()
            .children(self.menus.into_iter().enumerate().map(|(index, menu)| {
                let open = open_index == Some(index);
                let trigger = div()
                    .id(("menu-bar-trigger", index))
                    .h(px(26.))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .rounded(radius())
                    .cursor_pointer()
                    .hover(|style| style.bg(colors().accent))
                    .when(open, |el| el.bg(colors().accent))
                    .on_hover({
                        let current = current.clone();
                        move |hovered, _, cx| {
                            current.update(cx, |current, cx| {
                                if *hovered && current.is_some_and(|open| open != index) {
                                    *current = Some(index);
                                    cx.notify();
                                }
                            });
                        }
                    })
                    .child(menu.name.clone());
                Popover::new(("menu-bar", index))
                    .anchor(Anchor::TopLeft)
                    .offset(px(4.))
                    .open(open)
                    .on_open_change({
                        let current = current.clone();
                        move |open, _, cx| {
                            current.update(cx, |current, cx| {
                                if *open {
                                    *current = Some(index);
                                } else if *current == Some(index) {
                                    *current = None;
                                }
                                cx.notify();
                            });
                        }
                    })
                    .trigger(Trigger {
                        child: trigger.into_any_element(),
                        open: false,
                    })
                    .content(move |_, window, cx| {
                        platform_menu_panel(menu, cx.entity(), window, cx)
                    })
            }))
    }
}

#[derive(IntoElement)]
struct Trigger {
    child: AnyElement,
    open: bool,
}

impl Selectable for Trigger {
    fn selected(mut self, selected: bool) -> Self {
        self.open = selected;
        self
    }

    fn is_selected(&self) -> bool {
        self.open
    }
}

impl RenderOnce for Trigger {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        self.child
    }
}

#[derive(IntoElement)]
pub struct DropdownMenu {
    id: ElementId,
    trigger: AnyElement,
    anchor: Anchor,
    items: Vec<MenuItem>,
}

impl DropdownMenu {
    pub fn new(id: impl Into<ElementId>, trigger: impl IntoElement) -> Self {
        Self {
            id: id.into(),
            trigger: trigger.into_any_element(),
            anchor: Anchor::TopLeft,
            items: Vec::new(),
        }
    }

    pub fn anchor(mut self, anchor: Anchor) -> Self {
        self.anchor = anchor;
        self
    }

    pub fn item(
        mut self,
        label: impl Into<SharedString>,
        handler: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        self.items.push(MenuItem::new(label, handler));
        self
    }
}

impl RenderOnce for DropdownMenu {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let items = self.items;
        Popover::new(self.id)
            .anchor(self.anchor)
            .offset(px(4.))
            .trigger(Trigger {
                child: self.trigger,
                open: false,
            })
            .content(move |_, _, cx| menu_panel(items, cx.entity()))
    }
}

#[derive(Default)]
struct ContextMenuState {
    origin: Point<Pixels>,
    position: Option<Point<Pixels>>,
}

#[derive(IntoElement)]
pub struct ContextMenu {
    id: ElementId,
    base: Stateful<Div>,
    child: AnyElement,
    items: Vec<MenuItem>,
}

impl ContextMenu {
    pub fn new(id: impl Into<ElementId>, child: impl IntoElement) -> Self {
        let id = id.into();
        Self {
            base: div().id(id.clone()),
            id,
            child: child.into_any_element(),
            items: Vec::new(),
        }
    }

    pub fn item(
        mut self,
        label: impl Into<SharedString>,
        handler: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        self.items.push(MenuItem::new(label, handler));
        self
    }
}

impl Styled for ContextMenu {
    fn style(&mut self) -> &mut StyleRefinement {
        self.base.style()
    }
}

impl RenderOnce for ContextMenu {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = window.use_keyed_state(
            (self.id, "context-menu"),
            cx,
            |_, _| ContextMenuState::default(),
        );
        let position = state.read(cx).position;
        let items = self.items;
        self.base
            .relative()
            .child(
                canvas(
                    {
                        let state = state.clone();
                        move |bounds, window, cx| {
                            state.update(cx, |state, _| state.origin = bounds.origin);
                            window.insert_hitbox(bounds, HitboxBehavior::Normal)
                        }
                    },
                    {
                        let state = state.clone();
                        move |_, hitbox, window, _| {
                            window.on_mouse_event(move |event: &LongPressEvent, phase, window, cx| {
                                if phase != DispatchPhase::Bubble
                                    || event.phase != TouchPhase::Started
                                    || !hitbox.is_hovered(window)
                                    || window.default_prevented()
                                {
                                    return;
                                }
                                window.prevent_default();
                                state.update(cx, |state, cx| {
                                    state.position = Some(event.position - state.origin);
                                    cx.notify();
                                });
                            });
                        }
                    },
                )
                .absolute()
                .inset_0(),
            )
            .child(self.child)
            .on_mouse_down(MouseButton::Right, {
                let state = state.clone();
                move |event, _, cx| {
                    cx.stop_propagation();
                    state.update(cx, |state, cx| {
                        state.position = Some(event.position - state.origin);
                        cx.notify();
                    });
                }
            })
            .when_some(position, |this, position| {
                this.child(
                    Popover::new("menu")
                        .absolute()
                        .left(position.x)
                        .top(position.y)
                        .open(true)
                        .on_open_change(move |open, _, cx| {
                            if !open {
                                state.update(cx, |state, cx| {
                                    state.position = None;
                                    cx.notify();
                                });
                            }
                        })
                        .trigger(Trigger {
                            child: div().into_any_element(),
                            open: false,
                        })
                        .content(move |_, _, cx| menu_panel(items, cx.entity())),
                )
            })
    }
}
