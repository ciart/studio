use std::time::Duration;

use gpui::{App, BorrowAppContext as _, actions};

use crate::documents::{DocumentManager, edit_document};

actions!(studio, [PlayTimelapse]);

const FRAME: Duration = Duration::from_millis(16);

const FRAMES_PER_SECOND: f64 = 60.0;

const UNITS_PER_SECOND: f64 = 2000.0;

const SHORTEST_SECONDS: f64 = 4.0;

const LONGEST_SECONDS: f64 = 30.0;

pub fn init(cx: &mut App) {
    cx.on_action(|_: &PlayTimelapse, cx| play_active(cx));
}

pub fn play_active(cx: &mut App) {
    let Some(source) = cx.global::<DocumentManager>().active() else {
        return;
    };
    if let (Some(id), Some(view)) = (crate::room::cloud_id(&source, cx), crate::room::direct_view(&source, cx)) {
        let participant = source.read(cx).participant();
        cx.spawn(async move |cx| match crate::room::replay_all(&id, view.seq, participant, cx).await {
            Ok(document) => cx.update(|cx| match document.timelapse() {
                Some((document, timelapse)) => play(document, timelapse, cx),
                None => crate::file::report("타임랩스로 보여 줄 기록이 없습니다.".into(), cx),
            }),
            Err(error) => cx.update(|cx| crate::file::report(format!("타임랩스 기록을 받지 못함: {error:#}"), cx)),
        })
        .detach();
        return;
    }
    let Some((document, timelapse)) = source.read(cx).timelapse() else {
        return;
    };
    play(document, timelapse, cx);
}

fn play(document: studio_core::document::Document, mut timelapse: studio_core::document::Timelapse, cx: &mut App) {
    let total = timelapse.total() as f64;
    let seconds = (total / UNITS_PER_SECOND).clamp(SHORTEST_SECONDS, LONGEST_SECONDS);
    let budget = ((total / (seconds * FRAMES_PER_SECOND)).ceil() as usize).max(1);
    let document = cx
        .update_global(|manager: &mut DocumentManager, cx| manager.open(document, cx))
        .downgrade();
    cx.spawn(async move |cx| {
        while !timelapse.is_finished() {
            cx.background_executor().timer(FRAME).await;
            let playing = cx.update(|cx| {
                let Some(document) = document.upgrade() else {
                    return false;
                };
                if !cx.global::<DocumentManager>().documents().contains(&document) {
                    return false;
                }
                edit_document(&document, cx, |document| timelapse.advance(document, budget));
                true
            });
            if !playing {
                return;
            }
        }
    })
    .detach();
}
