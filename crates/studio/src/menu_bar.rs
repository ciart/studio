use std::path::PathBuf;

use gpui::{App, Global, MenuItem, actions};

actions!(studio, [ToggleMenuBar]);

struct MenuBarSetting {
    on: bool,
}

impl Global for MenuBarSetting {}

fn shown_marker() -> Option<PathBuf> {
    dirs::data_local_dir().map(|dir| dir.join("Ciart Studio").join("menu-bar-shown"))
}

pub fn init(cx: &mut App) {
    let on = shown_marker().is_some_and(|path| path.exists());
    cx.set_global(MenuBarSetting { on });
    cx.on_action(|_: &ToggleMenuBar, cx| toggle(cx));
}

pub fn shown(cx: &App) -> bool {
    cfg!(target_os = "windows")
        || cfg!(target_os = "ios") && cx.try_global::<MenuBarSetting>().is_some_and(|setting| setting.on)
}

pub fn view_items(cx: &App) -> Vec<MenuItem> {
    if !cfg!(target_os = "ios") {
        return Vec::new();
    }
    vec![
        MenuItem::separator(),
        MenuItem::action("Show In-App Menu Bar", ToggleMenuBar).checked(shown(cx)),
    ]
}

fn toggle(cx: &mut App) {
    let on = !shown(cx);
    if let Some(path) = shown_marker() {
        let result = if on {
            path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|_| std::fs::write(&path, b"shown"))
        } else {
            std::fs::remove_file(&path).or_else(|error| {
                if error.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(error) }
            })
        };
        if let Err(error) = result {
            eprintln!("메뉴 막대 설정을 저장하지 못함: {error}");
        }
    }
    cx.set_global(MenuBarSetting { on });
    crate::file::install_menus(cx);
    cx.refresh_windows();
}
