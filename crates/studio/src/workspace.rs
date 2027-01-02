use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AppContext as _, BorrowAppContext as _, Context, Entity, InteractiveElement, IntoElement, ParentElement, Render,
    SharedString, Styled, Subscription, WeakEntity, Window, WindowControlArea, div, px,
    white,
};
use gpui_base::dock::{DockArea, DockEvent, DockLayout, DockPlacement, PaneRef, PanelId};
use gpui_base::{Button, Dialog, DialogBackdrop, DialogPopup, DialogTitle};
use studio_core::document::Document;

use studio_shell::{
    caption,
    dock::{self, CloseAction, DockPanel, DockSkin, PanelClosed, PanelZone},
    fullscreen::FullscreenTitlebar,
    menu::MenuBar,
    theme::{colors, font, font_size, radius},
};

use crate::{
    adjustment_menu::AdjustmentMenu,
    effect_menu::EffectMenu,
    documents::DocumentManager,
    file_menu::FileMenu,
    image_menu::ImageMenu,
    panels::PanelKind,
    settings::SettingsDialog,
};

pub struct Workspace {
    area: Entity<DockArea>,
    skin: Rc<DockSkin>,
    fullscreen: FullscreenTitlebar,
    file_menu: Entity<FileMenu>,
    image_menu: Entity<ImageMenu>,
    adjustment_menu: Entity<AdjustmentMenu>,
    effect_menu: Entity<EffectMenu>,
    settings: Entity<SettingsDialog>,
    canvases: Vec<(Entity<DockPanel>, Entity<Document>)>,
    close_prompt: Option<(SharedString, CloseAction)>,
    _drop_rules: Subscription,
    _documents: Subscription,
}

impl Workspace {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let canvases: Vec<_> = cx
            .global::<DocumentManager>()
            .active()
            .map(|document| {
                let title = document.read(cx).title().to_string();
                (PanelKind::Canvas.panel(title, PanelZone::Canvas, cx), document)
            })
            .into_iter()
            .collect();
        let project = PanelKind::Project.panel("Project", PanelZone::Dock, cx);
        let timeline = PanelKind::Timeline.panel("Timeline", PanelZone::Dock, cx);
        let color_picker = PanelKind::ColorPicker.panel("Color Picker", PanelZone::Dock, cx);
        let palette = PanelKind::Palette.panel("Palette", PanelZone::Dock, cx);
        let tool_options = PanelKind::ToolOptions.panel("Tools", PanelZone::Dock, cx);

        for (canvas, document) in &canvases {
            Self::watch_canvas(canvas, document, window, cx);
        }

        let (area, skin) = DockSkin::dock_area("workspace", window, cx);

        area.update(cx, |area, cx| {
            area.set_center_emptiable(true, window, cx);
            let center = canvases
                .iter()
                .fold(DockLayout::tabs(), |layout, (canvas, _)| layout.panel(canvas.clone()));
            area.set_center(center, window, cx);
            area.set_dock(
                DockPlacement::Left,
                DockLayout::v_split()
                    .child(DockLayout::tabs().panel(tool_options), Some(px(420.)))
                    .child(DockLayout::tabs().panel(project), None),
                window,
                cx,
            );
            area.set_dock_size(DockPlacement::Left, px(300.), window, cx);
            area.set_dock(
                DockPlacement::Right,
                DockLayout::v_split()
                    .child(DockLayout::tabs().panel(color_picker), Some(px(320.)))
                    .child(DockLayout::tabs().panel(palette), None),
                window,
                cx,
            );
            area.set_dock_size(DockPlacement::Right, px(300.), window, cx);
            area.set_dock(
                DockPlacement::Bottom,
                DockLayout::tabs().panel(timeline),
                window,
                cx,
            );
            area.set_dock_size(DockPlacement::Bottom, px(245.), window, cx);
        });

        #[cfg(target_os = "macos")]
        {
            let dock = area.downgrade();
            let handle = window.window_handle();
            let async_app = cx.to_async();
            studio_shell::mac::set_toolbar_action(move |button| {
                let placement = match button {
                    studio_shell::mac::TitlebarButton::LeftDock => DockPlacement::Left,
                    studio_shell::mac::TitlebarButton::RightDock => DockPlacement::Right,
                    studio_shell::mac::TitlebarButton::BottomDock => DockPlacement::Bottom,
                };
                let dock = dock.clone();
                let mut async_app = async_app.clone();
                let _ = handle.update(&mut async_app, move |_, window, cx| {
                    let Some(dock) = dock.upgrade() else {
                        return;
                    };
                    dock.update(cx, |dock, cx| dock.toggle_dock(placement, window, cx));
                });
            });
        }

        let _drop_rules = cx.subscribe_in(&area, window, Self::on_dock_event);
        skin.sync_layout(area.read(cx), cx);

        cx.observe_window_activation(window, |_, _, cx| {
            crate::direct::save_all(cx);
        })
        .detach();
        cx.observe_window_activation(window, |_, window, cx| {
            crate::settings_sync::activated(window.is_window_active(), cx);
        })
        .detach();
        Workspace {
            area,
            skin,
            fullscreen: FullscreenTitlebar::default(),
            file_menu: cx.new(|_| FileMenu::new()),
            image_menu: cx.new(|_| ImageMenu::new()),
            adjustment_menu: cx.new(|_| AdjustmentMenu::new()),
            effect_menu: cx.new(|_| EffectMenu::new()),
            settings: cx.new(|_| SettingsDialog::new()),
            canvases,
            close_prompt: None,
            _documents: cx.observe_global_in::<DocumentManager>(window, Self::open_canvases),
            _drop_rules,
        }
    }

    pub fn show_new_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.file_menu
            .update(cx, |menu, cx| menu.show_new_dialog(window, cx));
    }

    pub fn show_canvas_size_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.image_menu
            .update(cx, |menu, cx| menu.show_canvas_size_dialog(window, cx));
    }

    pub fn show_adjustment_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.adjustment_menu
            .update(cx, |menu, cx| menu.show_settings(window, cx));
    }

    pub fn show_effect_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.effect_menu
            .update(cx, |menu, cx| menu.show_settings(window, cx));
    }

    pub fn show_settings(&mut self, cx: &mut Context<Self>) {
        self.settings.update(cx, |settings, cx| settings.show(cx));
    }

    fn open_canvases(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let documents = cx.global::<DocumentManager>().documents().to_vec();
        for document in documents {
            if self.canvases.iter().any(|(_, shown)| *shown == document) {
                continue;
            }
            let title = document.read(cx).title().to_string();
            let canvas = PanelKind::canvas(title, document.clone(), cx);
            Self::watch_canvas(&canvas, &document, window, cx);
            self.canvases.push((canvas.clone(), document));
            self.area.update(cx, |area, cx| {
                area.add_panel(canvas, DockPlacement::Center, None, window, cx)
            });
        }
        let active = cx.global::<DocumentManager>().active();
        let Some((canvas, _)) = self
            .canvases
            .iter()
            .find(|(_, shown)| Some(shown) == active.as_ref())
        else {
            return;
        };
        let canvas = canvas.clone();
        let panel = PanelId::from(canvas.entity_id());
        let mut held = false;
        for placement in [
            DockPlacement::Center,
            DockPlacement::Left,
            DockPlacement::Right,
            DockPlacement::Bottom,
        ] {
            if let Some(tree) = self.area.read(cx).layout(placement) {
                tree.root().walk(&mut |node| {
                    if let PaneRef::Tabs { panels, .. } = node.kind() {
                        held |= panels.contains(&panel);
                    }
                });
            }
        }
        self.area.update(cx, |area, cx| {
            if held {
                area.select_panel(panel, window, cx);
            } else {
                area.add_panel(canvas, DockPlacement::Center, None, window, cx);
            }
        });
    }

    fn on_canvas_closed(
        &mut self,
        canvas: Entity<DockPanel>,
        _: &PanelClosed,
        cx: &mut Context<Self>,
    ) {
        let Some(ix) = self.canvases.iter().position(|(panel, _)| *panel == canvas) else {
            return;
        };
        let (_, document) = self.canvases.remove(ix);
        cx.update_global(|manager: &mut DocumentManager, _| manager.close(&document));
        crate::room::close(&document, cx);
    }

    fn watch_canvas(
        canvas: &Entity<DockPanel>,
        document: &Entity<Document>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.subscribe(canvas, Self::on_canvas_closed).detach();
        let workspace = cx.weak_entity();
        let main = window.window_handle();
        let document = document.downgrade();
        canvas.update(cx, |canvas, _| {
            canvas.set_confirm_close(move |close, window, cx| {
                let Some(message) = document.upgrade().and_then(|document| close_warning(&document, cx)) else {
                    return close(window, cx);
                };
                Self::prompt_close(&workspace, message, close, cx);
                if window.window_handle() != main {
                    main.update(cx, |_, window, _| window.activate_window()).ok();
                }
            });
        });
    }

    fn prompt_close(workspace: &WeakEntity<Self>, message: &'static str, close: CloseAction, cx: &mut gpui::App) {
        workspace
            .update(cx, |workspace, cx| {
                workspace.close_prompt = Some((message.into(), close));
                cx.notify();
            })
            .ok();
    }

    pub fn prompt_quit(&mut self, cx: &mut Context<Self>) -> bool {
        let documents = cx.global::<DocumentManager>().documents().to_vec();
        let Some(message) = documents.iter().find_map(|document| close_warning(document, cx)) else {
            return false;
        };
        let quit: CloseAction = Rc::new(|_: &mut Window, cx: &mut gpui::App| cx.quit());
        self.close_prompt = Some((message.into(), quit));
        cx.notify();
        true
    }

    fn confirm_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((_, close)) = self.close_prompt.take() {
            window.defer(cx, move |window, cx| close(window, cx));
        }
        cx.notify();
    }

    fn cancel_close(&mut self, cx: &mut Context<Self>) {
        self.close_prompt = None;
        cx.notify();
    }

    fn close_dialog(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let (message, _) = self.close_prompt.as_ref()?;
        let entity = cx.entity().downgrade();
        let confirm = entity.clone();
        let button = |id: &'static str, label: &'static str, primary: bool| {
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
        };
        Some(
            Dialog::new(cx)
                .on_ok(move |_, window, cx| {
                    confirm.update(cx, |this, cx| this.confirm_close(window, cx)).ok();
                    true
                })
                .on_open_change(move |open, _, _, cx| {
                    if !open {
                        entity.update(cx, |this, cx| this.cancel_close(cx)).ok();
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
                        .w(px(320.))
                        .p(px(16.))
                        .flex()
                        .flex_col()
                        .gap(px(12.))
                        .bg(colors().surface)
                        .border_1()
                        .border_color(colors().border)
                        .rounded(radius())
                        .child(DialogTitle::new().child(message.clone()))
                        .child(
                            div()
                                .flex()
                                .justify_end()
                                .gap(px(8.))
                                .child(button("close-cancel", "취소", false).on_click(
                                    cx.listener(|this, _, _, cx| this.cancel_close(cx)),
                                ))
                                .child(button("close-confirm", "닫기", true).on_click(
                                    cx.listener(|this, _, window, cx| this.confirm_close(window, cx)),
                                )),
                        ),
                ),
        )
    }

    fn follow_selected_canvas(&mut self, cx: &mut Context<Self>) {
        let mut selected = Vec::new();
        if let Some(tree) = self.area.read(cx).layout(DockPlacement::Center) {
            tree.root().walk(&mut |node| {
                if let PaneRef::Tabs { panels, active_ix } = node.kind() {
                    selected.extend(panels.get(active_ix).copied());
                }
            });
        }
        let active = cx.global::<DocumentManager>().active();
        let shown = |document: &Entity<Document>| {
            self.canvases.iter().any(|(panel, shown)| {
                shown == document && selected.contains(&PanelId::from(panel.entity_id()))
            })
        };
        if active.as_ref().is_some_and(shown) {
            return;
        }
        let Some((_, document)) = self
            .canvases
            .iter()
            .find(|(panel, _)| selected.contains(&PanelId::from(panel.entity_id())))
        else {
            return;
        };
        let document = document.clone();
        cx.update_global(|manager: &mut DocumentManager, _| manager.set_active(&document));
    }

    fn on_dock_event(
        &mut self,
        area: &Entity<DockArea>,
        event: &DockEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            DockEvent::LayoutChanged => {
                self.skin.sync_layout(area.read(cx), cx);
                self.follow_selected_canvas(cx);
            }
            DockEvent::DragDrop { item, target } => {
                if self.skin.window_drag_active() {
                    return;
                }
                dock::apply_drop(area, item, target, window, cx)
            }
        }
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.fullscreen.sync(window);
        #[cfg(target_os = "macos")]
        studio_shell::mac::attach_dock_buttons(window);
        let native_titlebar = cfg!(target_os = "macos");
        let menu_bar = crate::menu_bar::shown(cx);
        let controls = window.insets().window_controls;
        let viewport_width = window.viewport_size().width;
        let controls_lead = !controls.is_empty() && controls.center().x < viewport_width / 2.;
        let titlebar_height =
            if controls.is_empty() { px(38.) } else { controls.top() + controls.bottom() };

        div()
            .id("workspace-root")
            .size_full()
            .on_pen_gesture(crate::settings::pen_gesture)
            .bg(colors().background)
            .font_family(font())
            .text_size(font_size())
            .text_color(colors().foreground)
            .flex()
            .flex_col()
            .when(!native_titlebar, |el| {
                el.child(
                    div()
                        .id("titlebar")
                        .h(titlebar_height)
                        .flex_none()
                        .flex()
                        .items_center()
                        .window_control_area(WindowControlArea::Drag)
                        .child(
                            div()
                                .flex_1()
                                .h_full()
                                .flex()
                                .items_center()
                                .px(px(6.))
                                .when(controls_lead, |el| el.pl(controls.right()))
                                .when(menu_bar, |el| {
                                    el.child(MenuBar::new(cx.get_menus().unwrap_or_default()))
                                }),
                        )
                        .when(!menu_bar, |el| el.child(div().flex_none().child("Ciart Studio")))
                        .child(
                            div()
                                .flex_1()
                                .h_full()
                                .flex()
                                .justify_end()
                                .when(!controls.is_empty() && !controls_lead, |el| {
                                    el.pr(viewport_width - controls.left())
                                })
                                .child(caption::caption_buttons(window)),
                        ),
                )
            })
            .child(div().flex_1().min_h(px(0.)).child(self.area.clone()))
            .child(
                div()
                    .h(px(30.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px(px(12.))
                    .text_color(white())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(12.))
                            .child(self.file_menu.clone())
                            .child(self.image_menu.clone())
                            .child(self.adjustment_menu.clone())
                            .child(self.effect_menu.clone())
                            .child(self.settings.clone())
                            .child("Size: 128, 128 - Cursor: 13, 29"),
                    )
            )
            .children(self.close_dialog(cx))
    }
}

fn close_warning(document: &Entity<Document>, cx: &gpui::App) -> Option<&'static str> {
    match crate::room::unsent(document, cx) {
        Some(true) => Some("아직 서버에 보내지 않은 변경이 있습니다. 닫으면 사라집니다."),
        Some(false) => None,
        None => document
            .read(cx)
            .can_undo()
            .then_some("저장되지 않은 그림은 닫으면 사라집니다."),
    }
}
