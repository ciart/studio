use std::path::PathBuf;

use gpui::{
    App, AppContext as _, BorrowAppContext as _, Menu, MenuItem, PathPromptOptions, PromptLevel,
    actions,
};
use studio_core::{color_space::ColorSpace, document::Document, pixel::Depth, space::DocumentSize};

use crate::{
    cloud::CloudList,
    image_menu::{CanvasSize, CropToSelection},
    clipboard::{CopyPixels, PastePixels},
    export::{ExportPng, ExportSrgbPng},
    proof::{ProofColors, StopProofing},
    settings::OpenSettings,
    documents::{self, DocumentManager, Redo, Undo},
    timelapse::PlayTimelapse,
    workspace::Workspace,
};

actions!(studio, [NewDocument, OpenFile, Quit]);

pub fn init(cx: &mut App) {
    cx.on_action(|_: &NewDocument, cx| cx.defer(show_new_dialog));
    cx.on_action(|_: &OpenFile, cx| prompt_open(cx));
    cx.on_action(|_: &Quit, cx| cx.defer(quit));
    cx.set_global(CloudList::default());
    install_menus(cx);
    cx.observe_global::<crate::auth::Session>(|cx| {
        if cx.has_global::<crate::auth::Session>() {
            refresh_cloud(cx);
        }
    })
    .detach();
}

pub fn refresh_cloud(cx: &mut App) {
    cx.spawn(async move |cx| match crate::cloud::list(cx).await {
        Ok(list) => cx.update(|cx| {
            crate::local::save_list(&list);
            cx.set_global(CloudList(list))
        }),
        Err(error) => {
            eprintln!("클라우드 목록 실패: {error:#}");
            let saved = crate::local::list();
            cx.update(|cx| {
                if cx.try_global::<CloudList>().is_none_or(|list| list.0.is_empty()) && !saved.is_empty() {
                    cx.set_global(CloudList(saved));
                }
            });
        }
    })
    .detach();
}

pub fn install_menus(cx: &mut App) {
    cx.set_menus([
        Menu::new("Ciart Studio").items([
            MenuItem::action("Settings…", OpenSettings),
            MenuItem::separator(),
            MenuItem::action("Quit Ciart Studio", Quit),
        ]),
        Menu::new("File").items([
            MenuItem::action("New…", NewDocument),
            MenuItem::action("Open…", OpenFile),
            MenuItem::separator(),
            MenuItem::action("Export PNG…", ExportPng),
            MenuItem::action("Export PNG as sRGB…", ExportSrgbPng),
            MenuItem::separator(),
            MenuItem::action("Timelapse", PlayTimelapse),
        ]),
        Menu::new("Edit").items([
            MenuItem::action("Undo", Undo),
            MenuItem::action("Redo", Redo),
            MenuItem::separator(),
            MenuItem::action("Copy", CopyPixels),
            MenuItem::action("Paste", PastePixels),
        ]),
        Menu::new("Image").items([
            MenuItem::action("Canvas Size…", CanvasSize),
            MenuItem::action("Crop to Selection", CropToSelection),
        ]),
        Menu::new("View").items([
            MenuItem::action("Proof Colors…", ProofColors),
            MenuItem::action("Stop Proofing", StopProofing),
        ]
        .into_iter()
        .chain(crate::menu_bar::view_items(cx))),
        Menu::new("Layer").items(
            crate::adjustment_menu::menu_items()
                .into_iter()
                .chain(crate::effect_menu::menu_items()),
        ),
    ]);
}

fn quit(cx: &mut App) {
    if crate::room::upload_all(cx) {
        cx.spawn(async move |cx| {
            let started = std::time::Instant::now();
            while started.elapsed() < std::time::Duration::from_secs(3) && cx.update(|cx| crate::room::uploading(cx)) {
                cx.background_executor().timer(std::time::Duration::from_millis(100)).await;
            }
            cx.update(confirm_quit);
        })
        .detach();
        return;
    }
    confirm_quit(cx);
}

fn confirm_quit(cx: &mut App) {
    crate::local::sync();
    let windows = cx.active_window().into_iter().chain(cx.windows());
    for window in windows.collect::<Vec<_>>() {
        let Some(window) = window.downcast::<Workspace>() else {
            continue;
        };
        let Ok(prompted) = window.update(cx, |workspace, window, cx| {
            let prompted = workspace.prompt_quit(cx);
            if prompted {
                window.activate_window();
            }
            prompted
        }) else {
            continue;
        };
        if !prompted {
            cx.quit();
        }
        return;
    }
    cx.quit();
}

fn show_new_dialog(cx: &mut App) {
    let windows = cx.active_window().into_iter().chain(cx.windows());
    for window in windows.collect::<Vec<_>>() {
        let Some(window) = window.downcast::<Workspace>() else {
            continue;
        };
        if window
            .update(cx, |workspace, window, cx| {
                workspace.show_new_dialog(window, cx)
            })
            .is_ok()
        {
            return;
        }
    }
}

pub fn create(width: u32, height: u32, color_space: ColorSpace, depth: Depth, ppi: f64, cx: &mut App) {
    let count = cx.global::<DocumentManager>().documents().len();
    let title = format!("Untitled {}", count + 1);
    show(
        documents::blank_document(title, DocumentSize::new(width, height), color_space, depth, ppi),
        cx,
    );
}

pub fn prompt_open(cx: &mut App) {
    let paths = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: false,
        multiple: true,
        prompt: Some("Open".into()),
        starting_directory: None,
    });
    cx.spawn(async move |cx| {
        let paths: Vec<PathBuf> = match paths.await {
            Ok(Ok(Some(paths))) => paths,
            Ok(Ok(None)) | Err(_) => return,
            Ok(Err(error)) => return cx.update(|cx| report(format!("{error:#}"), cx)),
        };
        let mut unique: Vec<PathBuf> = Vec::new();
        for path in paths {
            let path = std::fs::canonicalize(&path).unwrap_or(path);
            if !unique.contains(&path) {
                unique.push(path);
            }
        }
        let pending = cx.update(|cx| {
            let manager = cx.global::<DocumentManager>();
            let (open, pending): (Vec<_>, Vec<_>) = unique
                .into_iter()
                .partition(|path| manager.find_file(path).is_some());
            if let Some(path) = open.last() {
                focus_file(path, cx);
            }
            pending
        });
        let opened = cx
            .background_spawn(async move {
                pending
                    .into_iter()
                    .map(|path| (open_document(&path), path))
                    .collect::<Vec<_>>()
            })
            .await;
        cx.update(|cx| {
            for (result, path) in opened {
                match result {
                    Ok(_) if focus_file(&path, cx) => {}
                    Ok((document, notice)) => {
                        cx.update_global(|manager: &mut DocumentManager, cx| {
                            manager.open_file(document, path, cx)
                        });
                        if let Some(notice) = notice {
                            prompt(PromptLevel::Warning, notice, cx);
                        }
                    }
                    Err(error) => report(format!("{error:#}"), cx),
                }
            }
        });
    })
    .detach();
}

fn open_document(path: &std::path::Path) -> anyhow::Result<(Document, Option<String>)> {
    if !crate::psd::is_psd(path) {
        return documents::image_document(path).map(|document| (document, None));
    }
    let (document, notes) = crate::psd::open(path)?;
    let notice = (!notes.is_empty()).then(|| notes.message(document.title()));
    Ok((document, notice))
}

fn focus_file(path: &std::path::Path, cx: &mut App) -> bool {
    let Some(document) = cx.global::<DocumentManager>().find_file(path) else {
        return false;
    };
    cx.update_global(|manager: &mut DocumentManager, _| manager.set_active(&document));
    true
}

fn show(document: Document, cx: &mut App) {
    cx.update_global(|manager: &mut DocumentManager, cx| manager.open(document, cx));
}

pub(crate) fn report(message: String, cx: &mut App) {
    eprintln!("{message}");
    prompt(PromptLevel::Critical, message, cx);
}

pub(crate) fn warn(message: String, cx: &mut App) {
    prompt(PromptLevel::Warning, message, cx);
}

fn prompt(level: PromptLevel, message: String, cx: &mut App) {
    let Some(window) = cx
        .active_window()
        .or_else(|| cx.windows().into_iter().next())
    else {
        return;
    };
    window
        .update(cx, |_, window, cx| {
            let _ = window.prompt(level, &message, None, &["OK"], cx);
        })
        .ok();
}
