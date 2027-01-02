mod assets;
mod auth;
mod clipboard;
mod color_history;
mod color_profile;
mod cloud;
mod direct;
mod document_presets;
mod documents;
mod export;
mod file;
mod file_menu;
mod http;
mod image_menu;
mod adjustment_menu;
mod effect_menu;
mod image_tiles;
mod local;
mod menu_bar;
mod panels;
mod palettes;
mod pen;
mod presets;
mod proof;
mod psd;
mod room;
mod settings;
mod settings_sync;
mod shortcut;
mod timelapse;
mod tools;
mod unit;
mod workspace;

use std::sync::Arc;

use gpui::{
    App, AppContext, Bounds, TaskExt as _, TitlebarOptions, WindowAppearance, WindowBounds, WindowOptions,
    point, px, size,
};
use gpui_platform::application;

use crate::{assets::Assets, workspace::Workspace};

fn main() {
    application().with_assets(Assets).run(|cx: &mut App| {
        gpui_base::init(cx);
        studio_shell::theme::install(cx);
        let http_client = http::Client::new(concat!("Ciart Studio/", env!("CARGO_PKG_VERSION")))
            .expect("HTTP 클라이언트 초기화 실패");
        cx.set_http_client(Arc::new(http_client));
        auth::restore(cx);
        room::init(cx);
        direct::init(cx);
        documents::init(cx);
        menu_bar::init(cx);
        file::init(cx);
        export::init(cx);
        proof::init(cx);
        image_menu::init(cx);
        adjustment_menu::init(cx);
        effect_menu::init(cx);
        tools::init(cx);
        pen::init(cx);
        presets::init(cx);
        document_presets::init(cx);
        palettes::init(cx);
        color_history::init(cx);
        clipboard::init(cx);
        shortcut::init(cx);
        settings::init(cx);
        settings_sync::init(cx);
        timelapse::init(cx);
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
        if cfg!(target_os = "ios") {
            cx.set_window_appearance(Some(WindowAppearance::Dark));
        }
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
