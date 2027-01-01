use std::{path::PathBuf, sync::Arc};

use gpui::{App, AppContext as _, Global, PathPromptOptions, actions};
use studio_color::Profile;

use crate::file::report;

actions!(studio, [ProofColors, StopProofing]);

#[derive(Default)]
pub struct Proof {
    active: Option<(u64, Arc<Profile>)>,
    generation: u64,
}

impl Global for Proof {}

impl Proof {
    pub fn active(cx: &App) -> Option<(u64, Arc<Profile>)> {
        cx.try_global::<Self>()?.active.clone()
    }
}

pub fn init(cx: &mut App) {
    cx.set_global(Proof::default());
    cx.on_action(|_: &ProofColors, cx| prompt(cx));
    cx.on_action(|_: &StopProofing, cx| set(None, cx));
}

fn set(profile: Option<Profile>, cx: &mut App) {
    let proof = cx.global_mut::<Proof>();
    proof.generation += 1;
    let generation = proof.generation;
    proof.active = profile.map(|profile| (generation, Arc::new(profile)));
    cx.refresh_windows();
}

fn prompt(cx: &mut App) {
    let paths = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: false,
        multiple: false,
        prompt: Some("Proof".into()),
        starting_directory: None,
    });
    cx.spawn(async move |cx| {
        let path: PathBuf = match paths.await {
            Ok(Ok(Some(paths))) => match paths.into_iter().next() {
                Some(path) => path,
                None => return,
            },
            Ok(Ok(None)) | Err(_) => return,
            Ok(Err(error)) => return cx.update(|cx| report(format!("{error:#}"), cx)),
        };
        let loaded = cx
            .background_spawn(async move {
                let bytes = std::fs::read(&path)?;
                let profile = Profile::from_icc(&bytes)?;
                studio_color::proof_lut(
                    studio_core::color_space::ColorSpace::Srgb,
                    &profile,
                    studio_color::Intent::RelativeColorimetric,
                    2,
                )?;
                anyhow::Ok(profile)
            })
            .await;
        cx.update(|cx| match loaded {
            Ok(profile) => set(Some(profile), cx),
            Err(error) => report(format!("교정 프로파일을 쓸 수 없음: {error:#}"), cx),
        });
    })
    .detach();
}
