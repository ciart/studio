mod assets;
mod auth;
mod panels;
mod workspace;

use std::sync::Arc;

use gpui::{
    App, AppContext, Bounds, TaskExt as _, TitlebarOptions, WindowBounds, WindowOptions, point, px,
    size,
};
use gpui_platform::application;
use gpui_tokio::Tokio;
use reqwest_client::ReqwestClient;

use crate::{assets::Assets, workspace::Workspace};

fn main() {
    application().with_assets(Assets).run(|cx: &mut App| {
        studio_shell::theme::install(cx);
        gpui_tokio::init(cx);
        let http_client = {
            let _guard = Tokio::handle(cx).enter();
            ReqwestClient::proxy_and_user_agent(
                None,
                concat!("Ciart Studio/", env!("CARGO_PKG_VERSION")),
            )
            .expect("HTTP 클라이언트 초기화 실패")
        };
        cx.set_http_client(Arc::new(http_client));
        auth::restore(cx);
        let design = size(px(1512.), px(982.));
        let window_size = match cx.primary_display() {
            Some(display) => {
                let screen = display.bounds().size;
                size(
                    design.width.min(screen.width - px(48.)),
                    design.height.min(screen.height - px(96.)),
                )
            }
            None => design,
        };
        let bounds = Bounds::centered(None, window_size, cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("Ciart Studio".into()),
                    appears_transparent: cfg!(not(target_os = "macos")),
                    traffic_light_position: cfg!(not(target_os = "macos"))
                        .then(|| point(px(13.0), px(13.0))),
                }),
                ..Default::default()
            },
            |window, cx| {
                #[cfg(target_os = "macos")]
                {
                    use studio_shell::mac;
                    mac::force_dark_appearance();
                    mac::attach_toolbar(window, "Ciart Studio");
                    mac::attach_dock_buttons(window);
                }
                cx.new(|cx| Workspace::new(window, cx))
            },
        )
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}
