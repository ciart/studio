use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, Context, IntoElement, ParentElement, PenGesture, PenGestureEvent, PenGesturePhase, Render, Styled,
    Window, actions, div, px,
};
use gpui_base::{Button, Dialog, DialogBackdrop, DialogPopup, DialogTitle};
use studio_shell::theme::{colors, radius};

use crate::{
    pen::{PenSettings, SqueezeAction},
    tools::ToolManager,
    workspace::Workspace,
};

actions!(studio, [OpenSettings]);

pub fn init(cx: &mut App) {
    cx.on_action(|_: &OpenSettings, cx| cx.defer(show_settings));
}

fn show_settings(cx: &mut App) {
    let windows = cx.active_window().into_iter().chain(cx.windows());
    for window in windows.collect::<Vec<_>>() {
        let Some(window) = window.downcast::<Workspace>() else {
            continue;
        };
        if window
            .update(cx, |workspace, _, cx| workspace.show_settings(cx))
            .is_ok()
        {
            return;
        }
    }
}

pub fn pen_gesture(event: &PenGestureEvent, window: &mut Window, cx: &mut App) {
    if event.gesture != PenGesture::Squeeze(PenGesturePhase::Ended) {
        return;
    }
    ToolManager::flush(cx);
    match cx.global::<PenSettings>().squeeze() {
        SqueezeAction::Eraser => cx.global_mut::<ToolManager>().toggle_eraser(),
        SqueezeAction::Transparent => cx.global_mut::<ToolManager>().toggle_transparent(),
    }
    window.refresh();
}

pub struct SettingsDialog {
    open: bool,
}

impl SettingsDialog {
    pub fn new() -> Self {
        Self { open: false }
    }

    pub fn show(&mut self, cx: &mut Context<Self>) {
        self.open = true;
        cx.notify();
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        self.open = false;
        cx.notify();
    }

    fn button(id: impl Into<gpui::ElementId>, label: &'static str, primary: bool) -> Button {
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

    fn squeeze_field(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let selected = cx.global::<PenSettings>().squeeze();
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(div().w(px(96.)).child("펜슬 스퀴즈"))
            .child(div().flex().gap(px(4.)).children(SqueezeAction::ALL.into_iter().enumerate().map(
                |(ix, action)| {
                    Self::button(("settings-squeeze", ix), action.label(), action == selected).on_click(
                        cx.listener(move |_, _, _, cx| {
                            PenSettings::set_squeeze(action, cx);
                            cx.notify();
                        }),
                    )
                },
            )))
    }

    fn dialog(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        if !self.open {
            return None;
        }
        let entity = cx.entity().downgrade();
        let ok = entity.clone();
        Some(
            Dialog::new(cx)
                .on_ok(move |_, _, cx| {
                    ok.update(cx, |this, cx| this.close(cx)).ok();
                    true
                })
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
                        .w(px(360.))
                        .p(px(16.))
                        .flex()
                        .flex_col()
                        .gap(px(12.))
                        .bg(colors().surface)
                        .border_1()
                        .border_color(colors().border)
                        .rounded(radius())
                        .child(DialogTitle::new().child("설정"))
                        .child(self.squeeze_field(cx))
                        .child(
                            div().flex().justify_end().child(
                                Self::button("settings-close", "닫기", false)
                                    .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
                            ),
                        ),
                ),
        )
    }
}

impl Render for SettingsDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div().children(self.dialog(cx))
    }
}
