use gpui::prelude::FluentBuilder as _;
use gpui::{
    Anchor, AnyElement, App, DispatchPhase, ElementId, Entity, HitboxBehavior, InteractiveElement,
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
