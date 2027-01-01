use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Rc,
};

use gpui::{
    AnyElement, AnyView, AnyWindowHandle, App, Axis, Bounds, DispatchPhase, Div, DragMoveEvent,
    Entity, HitboxBehavior, InteractiveElement, IntoElement, MouseButton, MouseMoveEvent,
    MouseUpEvent, ParentElement, Pixels, Point, Stateful, StatefulInteractiveElement, Styled,
    TouchDragEvent, TouchPhase, WeakEntity, Window, canvas, div, point, prelude::*, px,
    transparent_black,
};
use gpui_base::{
    ElementExt, Placement,
    dock::{
        AnyDrag, DockArea, DockAreaRenderer, DockContext, DockPlacement, DropIndicator,
        InsertTarget, NodeId, PanelId, TabGroupContext, TabGroupRenderer,
    },
    h_flex,
};

use super::{
    AreaKind, CloseAction, DockPanel, PanelClosed, PanelDrag, PanelZone, TAB_HEIGHT, TITLEBAR_HEIGHT, TRAFFIC_LIGHT_PAD,
    detach::{living_source, transfer_panel},
    drag::{AreaEntry, DragState, Grab, MergeSpot},
    util::{
        EmptyDockCache, GroupBoundsCache, background_of, center_panels, drop_allowed, gap_axes,
        grab_within, panel_title, placement_of, zone_of,
    },
};
use crate::{
    caption,
    theme::{GAP, colors, drop_target, font, font_size, radius},
    widgets::{empty_hint, icon},
};

#[cfg(target_os = "ios")]
const TOUCH_RESIZE_REACH: Option<f32> = Some(10.);
#[cfg(not(target_os = "ios"))]
const TOUCH_RESIZE_REACH: Option<f32> = None;

#[derive(Clone)]
pub struct DockSkin {
    kind: AreaKind,
    window: AnyWindowHandle,
    area: WeakEntity<DockArea>,
    drag: DragState,
    resizing: Rc<RefCell<Option<DockContext>>>,
    empty_docks: Rc<RefCell<Vec<DockPlacement>>>,
    empty_center_root: Rc<Cell<Option<NodeId>>>,
    group_bounds: GroupBoundsCache,
    empty_dock_bounds: EmptyDockCache,
    gaps: Rc<RefCell<HashMap<NodeId, Axis>>>,
    tab_bounds: Rc<RefCell<HashMap<PanelId, Bounds<Pixels>>>>,
    tab_drop: Rc<Cell<Option<(NodeId, usize)>>>,
    press: Rc<Cell<Point<Pixels>>>,
}

impl DockSkin {
    pub(crate) fn new(
        kind: AreaKind,
        window: AnyWindowHandle,
        area: WeakEntity<DockArea>,
        drag: DragState,
    ) -> Self {
        let group_bounds: GroupBoundsCache = Rc::new(RefCell::new(HashMap::new()));
        let empty_dock_bounds: EmptyDockCache = Rc::new(RefCell::new(Vec::new()));
        drag.register_area(AreaEntry {
            kind,
            window,
            area: area.clone(),
            groups: group_bounds.clone(),
            empty_docks: empty_dock_bounds.clone(),
        });
        Self {
            kind,
            window,
            area,
            drag,
            resizing: Rc::new(RefCell::new(None)),
            empty_docks: Rc::new(RefCell::new(Vec::new())),
            empty_center_root: Rc::new(Cell::new(None)),
            group_bounds,
            empty_dock_bounds,
            gaps: Rc::new(RefCell::new(HashMap::new())),
            tab_bounds: Rc::new(RefCell::new(HashMap::new())),
            tab_drop: Rc::new(Cell::new(None)),
            press: Rc::new(Cell::new(Point::default())),
        }
    }

    pub fn window_drag_active(&self) -> bool {
        self.drag.window_drag_active()
    }

    fn merge_spot(&self) -> Option<MergeSpot> {
        let target = self.drag.merge_target.borrow();
        let target = target.as_ref()?;
        (target.area.entity_id() == self.area.entity_id()).then_some(target.spot)
    }

    pub fn dock_area(
        id: &'static str,
        window: &mut Window,
        cx: &mut App,
    ) -> (Entity<DockArea>, Rc<Self>) {
        let drag = DragState::new();
        let handle = window.window_handle();
        let mut skin = None;
        let area = cx.new(|cx| {
            let this = Rc::new(DockSkin::new(
                AreaKind::Main,
                handle,
                cx.weak_entity(),
                drag.clone(),
            ));
            skin = Some(this.clone());
            DockArea::new(id, Some(1), window, cx).with_renderer(this)
        });
        *drag.main_area.borrow_mut() = Some(area.downgrade());
        *drag.main_window.borrow_mut() = Some(window.window_handle());
        drag.open_chip(cx);
        cx.on_window_closed({
            let drag = drag.clone();
            move |cx, _| crate::dock::detach::close_spare_if_last(&drag, cx)
        })
        .detach();
        (
            area,
            skin.expect("DockSkin built in the DockArea constructor"),
        )
    }

    pub fn sync_layout(&self, area: &DockArea, cx: &App) {
        *self.gaps.borrow_mut() = gap_axes(area);

        if self.kind.is_detached() {
            return;
        }

        *self.empty_docks.borrow_mut() = [
            DockPlacement::Left,
            DockPlacement::Right,
            DockPlacement::Bottom,
        ]
        .into_iter()
        .filter(|&placement| area.is_dock_open(placement) && area.is_empty(placement, cx))
        .collect();

        self.empty_center_root.set(
            area.is_empty(DockPlacement::Center, cx)
                .then(|| {
                    area.layout(DockPlacement::Center)
                        .map(|tree| tree.root().id())
                })
                .flatten(),
        );

        let docks = self.empty_docks.borrow();
        self.empty_dock_bounds
            .borrow_mut()
            .retain(|(placement, _)| match placement {
                DockPlacement::Center => self.empty_center_root.get().is_some(),
                placement => docks.contains(placement),
            });
    }

    fn group_zone(&self, node: NodeId, cx: &App) -> PanelZone {
        match self.kind {
            AreaKind::Detached(zone) => zone,
            AreaKind::Main => self
                .area
                .upgrade()
                .and_then(|area| placement_of(area.read(cx), node))
                .map_or(PanelZone::Canvas, |placement| match placement {
                    DockPlacement::Center => PanelZone::Canvas,
                    _ => PanelZone::Dock,
                }),
        }
    }

    fn gap_after(&self, node: NodeId) -> Option<Axis> {
        self.gaps.borrow().get(&node).copied()
    }

    /// The tab slot a drop at `x` lands in: ahead of the first tab whose
    /// midpoint the cursor has not passed, or after the last one.
    fn insert_slot(&self, tabs: &[PanelId], x: Pixels) -> usize {
        let bounds = self.tab_bounds.borrow();
        tabs.iter()
            .position(|panel| bounds.get(panel).is_some_and(|tab| x < tab.center().x))
            .unwrap_or(tabs.len())
    }

    /// The slot a hovering drag would land in, for the group drawing its own
    /// strip. Gated on a live drag so a slot left over from the last one does
    /// not paint a caret.
    fn drop_slot(&self, node: NodeId, cx: &App) -> Option<usize> {
        cx.has_active_drag()
            .then(|| self.tab_drop.get())
            .flatten()
            .filter(|(hovered, _)| *hovered == node)
            .map(|(_, slot)| slot)
    }

    /// Land a tab-strip drop in a named slot. Within one group that is a
    /// reorder, which the shared drop path declines to do because a
    /// `DropTarget` cannot name a slot.
    fn drop_in_slot(
        &self,
        group: &TabGroupContext,
        item: &AnyDrag,
        slot: usize,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(drag) = item.value().downcast_ref::<PanelDrag>() else {
            return;
        };
        let Some(area) = self.area.upgrade() else {
            return;
        };
        let node = group.node();
        let Some(region) = placement_of(area.read(cx), node) else {
            return;
        };
        if !drop_allowed(self.kind, zone_of(&drag.view, cx), region) {
            return;
        }

        let target = |ix| InsertTarget::Tabs {
            node,
            ix: Some(ix),
            activate: true,
        };

        let same_group =
            drag.source == Some(node) && living_source(drag).entity_id() == area.entity_id();
        if !same_group {
            transfer_panel(drag, &area, region, Some(target(slot)), window, cx);
            return;
        }

        // The slot is read off the strip as it stands, but the move vacates
        // the panel's own seat first, so every seat to its right shifts down.
        let Some(from) = group
            .panels()
            .iter()
            .position(|panel| panel.panel_id(cx) == drag.panel)
        else {
            return;
        };
        let slot = slot - usize::from(slot > from);
        if slot == from || drag.landed.replace(true) {
            return;
        }
        area.update(cx, |area, cx| {
            area.move_panel(drag.panel, target(slot), window, cx)
        });
    }

    fn render_resize_strip(&self, dock: &DockContext) -> impl IntoElement {
        let placement = dock.placement();
        let touch_dock = dock.clone();
        let touch_resizing = self.resizing.clone();
        let dock = dock.clone();
        let resizing = self.resizing.clone();

        div()
            .absolute()
            .flex()
            .items_center()
            .justify_center()
            .map(|this| match placement {
                DockPlacement::Bottom => {
                    this.top_0().left_0().w_full().h(px(4.)).cursor_row_resize()
                }
                DockPlacement::Right => {
                    this.top_0().left_0().h_full().w(px(4.)).cursor_col_resize()
                }
                _ => this
                    .top_0()
                    .right_0()
                    .h_full()
                    .w(px(4.))
                    .cursor_col_resize(),
            })
            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                cx.stop_propagation();
                *resizing.borrow_mut() = Some(dock.clone());
            })
            .child(
                canvas(
                    |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
                    move |bounds, hitbox, window, _| {
                        let dock = touch_dock.clone();
                        let resizing = touch_resizing.clone();
                        let reach = TOUCH_RESIZE_REACH.filter(|_| dock.is_open()).map(|reach| {
                            let reach = px(reach);
                            match placement {
                                DockPlacement::Bottom => Bounds::from_corners(
                                    point(bounds.left(), bounds.top() - reach),
                                    point(bounds.right(), bounds.top() + reach),
                                ),
                                DockPlacement::Right => Bounds::from_corners(
                                    point(bounds.left() - reach, bounds.top()),
                                    point(bounds.left() + reach, bounds.bottom()),
                                ),
                                _ => Bounds::from_corners(
                                    point(bounds.right() - reach, bounds.top()),
                                    point(bounds.right() + reach, bounds.bottom()),
                                ),
                            }
                        });
                        window.on_mouse_event(move |event: &TouchDragEvent, phase, window, cx| {
                            let reached =
                                reach.is_some_and(|reach| reach.contains(&event.start_position));
                            if phase != DispatchPhase::Bubble
                                || event.phase != TouchPhase::Started
                                || window.default_prevented()
                                || !(reached || hitbox.is_hovered(window))
                            {
                                return;
                            }
                            window.prevent_default();
                            cx.stop_propagation();
                            *resizing.borrow_mut() = Some(dock.clone());
                        });
                    },
                )
                .absolute()
                .size_full(),
            )
    }

    fn render_empty_dock(&self, placement: DockPlacement) -> impl IntoElement {
        let area = self.area.clone();
        let kind = self.kind;
        let merging = self.merge_spot() == Some(MergeSpot::EmptyDock(placement));
        div()
            .flex_1()
            .flex()
            .items_center()
            .justify_center()
            .when(merging, |this| this.bg(drop_target()))
            .on_prepaint({
                let bounds_cache = self.empty_dock_bounds.clone();
                move |bounds, _, _| {
                    let mut cache = bounds_cache.borrow_mut();
                    cache.retain(|(cached, _)| *cached != placement);
                    cache.push((placement, bounds));
                }
            })
            .child(empty_hint("Drop panels here"))
            .drag_over::<AnyDrag>({
                let drag_state = self.drag.clone();
                move |style, _, _, _| match !drag_state.window_drag_active()
                    && drop_allowed(kind, drag_state.dragging_zone.get(), placement)
                {
                    true => style.bg(drop_target()),
                    false => style,
                }
            })
            .on_drop({
                let drag_state = self.drag.clone();
                move |item: &AnyDrag, window, cx| {
                    if drag_state.window_drag_active() {
                        return;
                    }
                    let Some(drag) = item.value().downcast_ref::<PanelDrag>() else {
                        return;
                    };
                    if !drop_allowed(kind, zone_of(&drag.view, cx), placement) {
                        return;
                    }
                    let Some(area) = area.upgrade() else {
                        return;
                    };

                    let same_area = living_source(drag).entity_id() == area.entity_id();
                    if same_area {
                        let root = area.read(cx).layout(placement).map(|tree| tree.root().id());
                        let Some(root) = root else {
                            return;
                        };
                        if drag.landed.replace(true) {
                            return;
                        }
                        area.update(cx, |area, cx| {
                            area.move_panel(
                                drag.panel,
                                InsertTarget::Split {
                                    node: root,
                                    placement: Placement::Right,
                                    size: None,
                                },
                                window,
                                cx,
                            )
                        });
                    } else {
                        transfer_panel(drag, &area, placement, None, window, cx);
                    }
                }
            })
    }
}

/// The seam a dragged tab would drop into, drawn on the edge of the tab that
/// borders it.
fn drop_caret(before: bool) -> impl IntoElement {
    div()
        .absolute()
        .top(px(5.))
        .bottom(px(5.))
        .w(px(2.))
        .rounded(px(1.))
        .bg(colors().primary)
        .map(|this| match before {
            true => this.left_0(),
            false => this.right_0(),
        })
}

fn gutter<T: Styled>(element: T, axis: Axis) -> T {
    match axis {
        Axis::Horizontal => element.mr(px(GAP)),
        Axis::Vertical => element.mb(px(GAP)),
    }
}

impl DockAreaRenderer for DockSkin {
    fn frame(&self, _: &mut Window, _: &mut App) -> Stateful<Div> {
        let dragging = self.resizing.clone();
        let finished = self.resizing.clone();
        let drag = self.drag.clone();

        div()
            .id("workspace-dock")
            .size_full()
            .flex()
            .flex_row()
            .overflow_hidden()
            .bg(colors().background)
            .font_family(font())
            .text_size(font_size())
            .text_color(colors().foreground)
            .on_mouse_move(move |event: &MouseMoveEvent, window, cx| {
                let dock = dragging.borrow().clone();
                let Some(dock) = dock else {
                    return;
                };
                dock.resize_to(event.position, window, cx);
            })
            .child(
                canvas(
                    |_, _, _| (),
                    move |_, _, window, _| {
                        let drag = drag.clone();
                        window.on_mouse_event(move |_: &MouseMoveEvent, phase, window, cx| {
                            if phase == DispatchPhase::Bubble {
                                drag.pointer_moved(window, cx);
                            }
                        });
                        let touching = finished.clone();
                        window.on_mouse_event(move |event: &TouchDragEvent, phase, window, cx| {
                            if phase != DispatchPhase::Bubble {
                                return;
                            }
                            match event.phase {
                                TouchPhase::Started => {}
                                TouchPhase::Moved => {
                                    let dock = touching.borrow().clone();
                                    if let Some(dock) = dock {
                                        dock.resize_to(event.position, window, cx);
                                    }
                                }
                                TouchPhase::Ended | TouchPhase::Cancelled => {
                                    let dock = touching.borrow_mut().take();
                                    if let Some(dock) = dock {
                                        dock.end_resize(window, cx);
                                    }
                                }
                            }
                        });
                        let finished = finished.clone();
                        window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                            if phase != DispatchPhase::Capture || event.button != MouseButton::Left
                            {
                                return;
                            }
                            let finished = finished.borrow_mut().take();
                            let Some(dock) = finished else {
                                return;
                            };
                            dock.end_resize(window, cx);
                        });
                    },
                )
                .absolute()
                .w_0()
                .h_0(),
            )
    }

    fn center_frame(&self, _: &mut Window, _: &mut App) -> Stateful<Div> {
        div()
            .id("workspace-dock-center")
            .flex()
            .flex_1()
            .flex_col()
            .overflow_hidden()
    }

    fn split_frame(&self, node: NodeId, _: Axis, _: &mut Window, _: &mut App) -> Stateful<Div> {
        div()
            .id(("workspace-dock-split", node.as_u64()))
            .flex_1()
            .min_h(px(0.))
            .overflow_hidden()
            .when_some(self.gap_after(node), gutter)
            .when(self.empty_center_root.get() == Some(node), |this| {
                this.relative().child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full()
                        .flex()
                        .child(self.render_empty_dock(DockPlacement::Center)),
                )
            })
    }

    fn render_dock(
        &self,
        dock: &DockContext,
        content: AnyElement,
        _: &mut Window,
        _: &mut App,
    ) -> AnyElement {
        if !dock.is_open() {
            return div().into_any_element();
        }

        let placement = dock.placement();
        let empty = self.empty_docks.borrow().contains(&placement);

        div()
            .size_full()
            .flex()
            .relative()
            .map(|this| match placement {
                DockPlacement::Bottom => this.flex_col().pt(px(GAP)),
                DockPlacement::Right => this.flex_row().pl(px(GAP)),
                _ => this.flex_row().pr(px(GAP)),
            })
            .map(|this| match empty {
                false => this.child(content),
                true => this.child(self.render_empty_dock(placement)),
            })
            .child(self.render_resize_strip(dock))
            .into_any_element()
    }

    fn closed_dock_extent(&self, _: DockPlacement) -> Pixels {
        px(0.)
    }

    fn tab_group_renderer(&self) -> Rc<dyn TabGroupRenderer> {
        Rc::new(self.clone())
    }
}

impl TabGroupRenderer for DockSkin {
    fn frame(&self, group: &TabGroupContext, _: &mut Window, cx: &mut App) -> Stateful<Div> {
        let node = group.node();
        let zone = self.group_zone(node, cx);
        let in_dock = zone == PanelZone::Dock;
        self.drag.hovered_group_accepts.set(
            !cx.has_active_drag()
                || (self.drag.drag_accepted(zone) && !self.drag.window_drag_active()),
        );
        div()
            .id("tab-group")
            .flex_1()
            .flex()
            .flex_col()
            .min_h(px(0.))
            .overflow_hidden()
            .rounded(radius())
            .bg(if in_dock {
                colors().surface
            } else {
                colors().background
            })
            .when_some(self.gap_after(node), gutter)
    }

    fn content_frame(
        &self,
        group: &TabGroupContext,
        _: &mut Window,
        cx: &mut App,
    ) -> Stateful<Div> {
        let node = group.node();
        let in_dock = self.group_zone(node, cx) == PanelZone::Dock;
        let background = group
            .panels()
            .get(group.active_ix())
            .and_then(|panel| background_of(panel, cx))
            .unwrap_or(if in_dock {
                colors().surface
            } else {
                colors().muted
            });
        let bounds_cache = self.group_bounds.clone();

        div()
            .id("tab-group-content")
            .relative()
            .flex_1()
            .min_h(px(0.))
            .overflow_hidden()
            .bg(background)
            .rounded_b(radius())
            .when(!in_dock, |this| this.rounded_tr(radius()))
            .on_prepaint(move |bounds, _, _| {
                bounds_cache.borrow_mut().entry(node).or_default().content = Some(bounds);
            })
    }

    fn render_active_panel(
        &self,
        panel: AnyView,
        group: &TabGroupContext,
        _: &mut Window,
        _: &mut App,
    ) -> AnyElement {
        let node = group.node();
        let merging = match self.merge_spot() {
            Some(MergeSpot::Group {
                node: target,
                placement,
            }) if target == node => Some(placement),
            _ => None,
        };

        div()
            .relative()
            .size_full()
            .child(panel)
            .when_some(merging, |this, placement| {
                this.child(
                    div()
                        .absolute()
                        .bg(drop_target())
                        .map(|this| match placement {
                            Some(Placement::Left) => this.top_0().left_0().w_1_2().h_full(),
                            Some(Placement::Right) => this.top_0().right_0().w_1_2().h_full(),
                            Some(Placement::Top) => this.top_0().left_0().w_full().h_1_2(),
                            Some(Placement::Bottom) => this.bottom_0().left_0().w_full().h_1_2(),
                            None => this.top_0().left_0().size_full(),
                        }),
                )
            })
            .into_any_element()
    }

    fn render_tab_bar(
        &self,
        group: &TabGroupContext,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let group_zone = self.group_zone(group.node(), cx);
        let in_dock = group_zone == PanelZone::Dock;
        let window_handle = window.window_handle();
        let single_window_panel = self.kind.is_detached()
            && self
                .area
                .upgrade()
                .map(|area| center_panels(area.read(cx)).len() == 1)
                .unwrap_or(false);

        let in_titlebar = self.kind.is_detached();
        // With no traffic lights to clear, the strip sits flush and a dock tab
        // has to carry the lead the strip would otherwise hold.
        let flush_titlebar = in_titlebar && TRAFFIC_LIGHT_PAD == 0.;
        let merging = self.merge_spot()
            == Some(MergeSpot::Group {
                node: group.node(),
                placement: None,
            });
        let tabs: Vec<PanelId> = group
            .panels()
            .iter()
            .map(|panel| panel.panel_id(cx))
            .collect();
        let last = tabs.len().saturating_sub(1);
        let slot = self.drop_slot(group.node(), cx);

        h_flex()
            .h(px(if in_titlebar {
                TITLEBAR_HEIGHT
            } else {
                TAB_HEIGHT
            }))
            .flex_none()
            .items_center()
            .overflow_hidden()
            .when(in_dock, |this| {
                this.bg(colors().surface)
                    .justify_between()
                    .when(!in_titlebar, |this| {
                        this.pr(px(9.))
                            .rounded_t(radius())
                            .border_t_1()
                            .border_color(colors().border)
                    })
            })
            .map(|this| match (in_titlebar, in_dock) {
                (true, _) => this.pl(px(TRAFFIC_LIGHT_PAD)),
                (false, true) => this.pl(px(12.)),
                (false, false) => this,
            })
            .when(merging, |this| this.bg(drop_target()))
            .on_prepaint({
                let node = group.node();
                let bounds_cache = self.group_bounds.clone();
                move |bounds, _, _| {
                    bounds_cache.borrow_mut().entry(node).or_default().tab_bar = Some(bounds);
                }
            })
            .drag_over::<AnyDrag>({
                let skin = self.clone();
                move |style, _, _, _| match !skin.drag.window_drag_active()
                    && skin.drag.drag_accepted(group_zone)
                {
                    true => style.bg(drop_target()),
                    false => style,
                }
            })
            .on_drag_move::<AnyDrag>({
                let skin = self.clone();
                let node = group.node();
                let tabs = tabs.clone();
                move |event: &DragMoveEvent<AnyDrag>, window, _| {
                    let over = event.bounds.contains(&event.event.position)
                        && !skin.drag.window_drag_active()
                        && skin.drag.drag_accepted(group_zone);
                    let next =
                        over.then(|| (node, skin.insert_slot(&tabs, event.event.position.x)));
                    // A strip the cursor left clears only its own slot; the
                    // strip it moved onto owns the state now.
                    let previous = skin.tab_drop.get();
                    if next == previous || (!over && previous.is_some_and(|(at, _)| at != node)) {
                        return;
                    }
                    skin.tab_drop.set(next);
                    window.refresh();
                }
            })
            .on_drop({
                let group = group.clone();
                let skin = self.clone();
                let tabs = tabs.clone();
                move |item: &AnyDrag, window, cx| {
                    if skin.drag.window_drag_active() {
                        return;
                    }
                    let slot = skin
                        .tab_drop
                        .take()
                        .filter(|(at, _)| *at == group.node())
                        .map_or(tabs.len(), |(_, slot)| slot);
                    skin.drop_in_slot(&group, item, slot, window, cx);
                }
            })
            .child(h_flex().h_full().items_center().children(
                group.panels().iter().enumerate().map(|(ix, panel)| {
                    let selected = ix == group.active_ix();
                    let title = panel_title(panel, cx);
                    let zone = zone_of(panel, cx);
                    let panel_id = panel.panel_id(cx);
                    let drag = AnyDrag::new(PanelDrag {
                        panel: panel_id,
                        source: Some(group.node()),
                        source_area: self.area.clone(),
                        source_window: window_handle,
                        view: panel.clone(),
                        detached: RefCell::new(
                            single_window_panel.then(|| (window_handle, self.area.clone())),
                        ),
                        landed: Cell::new(false),
                    });
                    let caret = match slot {
                        Some(slot) if slot == ix => Some(true),
                        Some(slot) if slot > last && ix == last => Some(false),
                        _ => None,
                    };
                    div()
                        .id(("tab", ix))
                        .relative()
                        .on_mouse_down(MouseButton::Left, {
                            let press = self.press.clone();
                            let drag_state = self.drag.clone();
                            let title = title.clone();
                            move |event, window, cx| {
                                press.set(event.position);
                                drag_state.prime_chip(title.clone(), window.scale_factor(), cx);
                            }
                        })
                        .on_prepaint({
                            let cache = self.tab_bounds.clone();
                            move |bounds, _, _| {
                                cache.borrow_mut().insert(panel_id, bounds);
                            }
                        })
                        .h_full()
                        .flex()
                        .items_center()
                        .cursor_pointer()
                        .map(|this| match in_dock {
                            true => this,
                            false => this
                                .rounded_t(radius())
                                .border_t_1()
                                .border_color(if selected {
                                    colors().border
                                } else {
                                    transparent_black()
                                })
                                .when(selected, |this| this.bg(colors().muted)),
                        })
                        .text_color(if selected {
                            colors().foreground
                        } else {
                            colors().muted_foreground
                        })
                        .child(
                            div()
                                .h_full()
                                .flex()
                                .items_center()
                                .map(|this| match in_dock {
                                    true => this
                                        .when(flush_titlebar, |this| this.pl(px(12.)))
                                        .pr(px(12.)),
                                    false => this.pl(px(12.)).pr(px(4.)),
                                })
                                .child(title.clone())
                                .when(!in_dock, |this| {
                                    this.child(
                                        div()
                                            .id(("tab-close", ix))
                                            .flex()
                                            .items_center()
                                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                cx.stop_propagation();
                                            })
                                            .on_click({
                                                let group = group.clone();
                                                let view = panel.view();
                                                move |_, window, cx| {
                                                    cx.stop_propagation();
                                                    if !group.is_panel_closable(panel_id, cx) {
                                                        return;
                                                    }
                                                    let panel = view.clone().downcast::<DockPanel>().ok();
                                                    let origin = window.window_handle();
                                                    let close: CloseAction = Rc::new({
                                                        let group = group.clone();
                                                        let panel = panel.clone();
                                                        move |window, cx| {
                                                            let run = |window: &mut Window, cx: &mut App| {
                                                                group.close(panel_id, window, cx);
                                                                if let Some(panel) = &panel {
                                                                    panel.update(cx, |_, cx| cx.emit(PanelClosed));
                                                                }
                                                            };
                                                            if window.window_handle() == origin {
                                                                run(window, cx);
                                                            } else {
                                                                origin.update(cx, |_, window, cx| run(window, cx)).ok();
                                                            }
                                                        }
                                                    });
                                                    match panel.and_then(|panel| panel.read(cx).confirm_close()) {
                                                        Some(confirm) => confirm(close, window, cx),
                                                        None => close(window, cx),
                                                    }
                                                }
                                            })
                                            .child(icon(
                                                "icons/close_small.svg",
                                                20.,
                                                20.,
                                                colors().foreground,
                                            )),
                                    )
                                }),
                        )
                        .when_some(caret, |this, before| this.child(drop_caret(before)))
                        .on_click({
                            let group = group.clone();
                            move |_, window, cx| group.select_tab(ix, window, cx)
                        })
                        .on_drag(drag.clone(), {
                            let state = self.drag.clone();
                            let cache = self.tab_bounds.clone();
                            let press = self.press.clone();
                            move |_, _, window, cx| {
                                let grab = cache
                                    .borrow()
                                    .get(&panel_id)
                                    .map(|bounds| Grab {
                                        offset: grab_within(press.get(), *bounds),
                                        size: bounds.size,
                                    })
                                    .unwrap_or_default();
                                let preview = state.start_drag_preview(
                                    title.clone(),
                                    zone,
                                    drag.clone(),
                                    grab,
                                    window,
                                    cx,
                                );
                                cx.observe_release(&preview, {
                                    let state = state.clone();
                                    move |_, cx| state.finish_drag_preview(cx)
                                })
                                .detach();
                                preview
                            }
                        })
                }),
            ))
            .when(in_titlebar, |this| {
                this.child(div().id("titlebar-drag").flex_1().h_full().on_mouse_down(
                    MouseButton::Left,
                    |event, window, _| {
                        if event.click_count >= 2 {
                            window.titlebar_double_click();
                        } else {
                            window.start_window_move();
                        }
                    },
                ))
            })
            .when(in_dock, |this| {
                this.child(
                    div()
                        .flex()
                        .items_center()
                        .when(in_titlebar, |this| this.px(px(9.)))
                        .child(icon(
                            "icons/more_horiz.svg",
                            20.,
                            8.,
                            colors().muted_foreground,
                        )),
                )
            })
            .when(in_titlebar, |this| {
                this.child(caption::caption_buttons(window))
            })
            .into_any_element()
    }

    fn render_drop_indicator(
        &self,
        indicator: DropIndicator,
        _: &mut Window,
        _: &mut App,
    ) -> Option<AnyElement> {
        if !self.drag.hovered_group_accepts.get() {
            return None;
        }

        let to = indicator.to();
        Some(
            div()
                .absolute()
                .left(to.origin().x)
                .top(to.origin().y)
                .w(to.size().width)
                .h(to.size().height)
                .bg(drop_target())
                .into_any_element(),
        )
    }
}
