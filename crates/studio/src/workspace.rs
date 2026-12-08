use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Context, Entity, InteractiveElement, IntoElement, ParentElement, Render,
    StatefulInteractiveElement, Styled, Subscription, Task, Window, WindowControlArea, div, px,
    white,
};
use gpui_base::dock::{DockArea, DockEvent, DockLayout, DockPlacement};

use studio_shell::{
    caption,
    dock::{self, DockSkin, PanelZone},
    fullscreen::FullscreenTitlebar,
    theme::{colors, font, font_size},
};

use crate::{auth, panels::PanelKind};

pub struct Workspace {
    area: Entity<DockArea>,
    skin: Rc<DockSkin>,
    fullscreen: FullscreenTitlebar,
    pending_sign_in: Option<(String, Task<()>)>,
    _drop_rules: Subscription,
    _session: Subscription,
}

impl Workspace {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let canvas = PanelKind::Canvas.panel("Hello", PanelZone::Canvas, cx);
        let project = PanelKind::Project.panel("Project", PanelZone::Dock, cx);
        let timeline = PanelKind::Timeline.panel("Timeline", PanelZone::Dock, cx);
        let color_picker = PanelKind::ColorPicker.panel("Color Picker", PanelZone::Dock, cx);
        let palette = PanelKind::Palette.panel("Palette", PanelZone::Dock, cx);

        let (area, skin) = DockSkin::dock_area("workspace", window, cx);

        area.update(cx, |area, cx| {
            area.set_center(DockLayout::tabs().panel(canvas), window, cx);
            area.set_dock(
                DockPlacement::Left,
                DockLayout::tabs().panel(project),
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

        Workspace {
            area,
            skin,
            fullscreen: FullscreenTitlebar::default(),
            pending_sign_in: None,
            _drop_rules,
            _session: cx.observe_global::<auth::Session>(|_, cx| cx.notify()),
        }
    }

    fn sign_in(&mut self, cx: &mut Context<Self>) {
        if cx.has_global::<auth::Session>() {
            return;
        }
        if let Some((url, _)) = &self.pending_sign_in {
            return cx.open_url(url);
        }
        let pending = match auth::start() {
            Ok(pending) => pending,
            Err(error) => return eprintln!("로그인 시작 실패: {error:#}"),
        };
        let url = pending.authorize_url.clone();
        cx.open_url(&url);
        let task = cx.spawn(async move |this, cx| {
            let result = pending.finish(cx).await;
            let _ = this.update(cx, |this, cx| {
                this.pending_sign_in = None;
                match result {
                    Ok(session) => auth::sign_in(session, cx),
                    Err(error) => eprintln!("로그인 실패: {error:#}"),
                }
                cx.activate(true);
                cx.notify();
            });
        });
        self.pending_sign_in = Some((url, task));
        cx.notify();
    }

    fn on_dock_event(
        &mut self,
        area: &Entity<DockArea>,
        event: &DockEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            DockEvent::LayoutChanged => self.skin.sync_layout(area.read(cx), cx),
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

        div()
            .id("workspace-root")
            .size_full()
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
                        .h(px(38.))
                        .flex_none()
                        .flex()
                        .items_center()
                        .window_control_area(WindowControlArea::Drag)
                        .child(div().w(px(caption::caption_buttons_width())).flex_none())
                        .child(
                            div()
                                .flex_1()
                                .flex()
                                .items_center()
                                .justify_center()
                                .child("Ciart Studio"),
                        )
                        .child(caption::caption_buttons(window)),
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
                    .child("Size: 128, 128 - Cursor: 13, 29")
                    .child(
                        div()
                            .id("account")
                            .cursor_pointer()
                            .child(if cx.has_global::<auth::Session>() {
                                "로그인됨"
                            } else if self.pending_sign_in.is_some() {
                                "브라우저에서 로그인 중…"
                            } else {
                                "로그인"
                            })
                            .on_click(cx.listener(|this, _, _, cx| this.sign_in(cx))),
                    ),
            )
    }
}
