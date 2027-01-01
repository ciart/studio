use std::{sync::Mutex, time::Duration};

use gpui::{App, Global, Task};
use serde_json::{Value, json};

use crate::palettes::{SaveJob, Swatch, config_path, read_json};

const FORMAT_VERSION: u64 = 1;
const SAVE_DELAY: Duration = Duration::from_millis(1000);
pub const LIMIT: usize = 32;

pub struct ColorHistory {
    colors: Vec<Swatch>,
    generation: u64,
    dirty: bool,
    save_task: Option<Task<()>>,
}

impl Global for ColorHistory {}

static WRITTEN: Mutex<u64> = Mutex::new(0);

impl ColorHistory {
    pub fn colors(&self) -> &[Swatch] {
        &self.colors
    }

    pub fn record(swatch: Swatch, cx: &mut App) {
        if swatch.color.a <= 0. {
            return;
        }
        let Some(this) = cx.try_global::<Self>() else {
            return;
        };
        if this.colors.first() == Some(&swatch) {
            return;
        }
        let this = cx.global_mut::<Self>();
        this.colors.retain(|existing| !existing.same(&swatch));
        this.colors.insert(0, swatch);
        this.colors.truncate(LIMIT);
        Self::schedule_save(cx);
    }

    fn schedule_save(cx: &mut App) {
        let task = cx.spawn(async move |cx| {
            cx.background_executor().timer(SAVE_DELAY).await;
            let Some(job) = cx.update(|cx| cx.global_mut::<Self>().snapshot()) else {
                return;
            };
            cx.background_executor().spawn(async move { job.write() }).await;
        });
        let this = cx.global_mut::<Self>();
        this.dirty = true;
        this.save_task = Some(task);
    }

    fn snapshot(&mut self) -> Option<SaveJob> {
        let path = config_path("color_history.json")?;
        self.dirty = false;
        self.generation += 1;
        let value = json!({
            "version": FORMAT_VERSION,
            "colors": self.colors.iter().map(Swatch::encode).collect::<Vec<_>>(),
        });
        SaveJob::new(path, &value, self.generation, &WRITTEN)
    }
}

pub fn init(cx: &mut App) {
    let mut colors: Vec<Swatch> = config_path("color_history.json")
        .and_then(|path| read_json(&path))
        .and_then(|value| {
            value.get("colors").and_then(Value::as_array).map(|colors| {
                colors.iter().filter_map(Swatch::decode).collect()
            })
        })
        .unwrap_or_default();
    colors.truncate(LIMIT);
    cx.set_global(ColorHistory {
        colors,
        generation: 0,
        dirty: false,
        save_task: None,
    });
    cx.on_app_quit(|cx| {
        let this = cx.global_mut::<ColorHistory>();
        let job = if this.dirty { this.snapshot() } else { None };
        async move {
            if let Some(job) = job {
                job.write();
            }
        }
    })
    .detach();
}
