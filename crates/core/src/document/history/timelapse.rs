use super::{Document, Recorded};
use crate::{
    layer::LayerId,
    operation::{ActionId, Participant},
};

const STEP_WEIGHT: usize = 30;

const VIEWER: Participant = Participant(u32::MAX);

struct Step {
    author: Participant,
    action: ActionId,
    recorded: Recorded,
}

impl Step {
    fn weight(&self) -> usize {
        match &self.recorded {
            Recorded::StrokeEnd(samples) => samples.len().max(1),
            _ => STEP_WEIGHT,
        }
    }
}

pub struct Timelapse {
    steps: Vec<Step>,
    next: usize,
    sample: usize,
    played: usize,
    total: usize,
}

impl Timelapse {
    pub fn total(&self) -> usize {
        self.total
    }

    pub fn played(&self) -> usize {
        self.played
    }

    pub fn is_finished(&self) -> bool {
        self.next >= self.steps.len()
    }

    pub fn advance(&mut self, document: &mut Document, mut budget: usize) {
        while budget > 0 && !self.is_finished() {
            let step = &self.steps[self.next];
            if let Recorded::StrokeEnd(samples) = &step.recorded
                && self.sample < samples.len()
            {
                let take = budget.min(samples.len() - self.sample);
                document.add_stroke_samples(step.author, &samples[self.sample..self.sample + take]);
                self.sample += take;
                self.played += take;
                budget -= take;
                continue;
            }
            match &step.recorded {
                Recorded::StrokeEnd(samples) => {
                    let _ = document.perform(step.author, step.action, &Recorded::StrokeEnd(Vec::new()), true);
                    if samples.is_empty() {
                        self.played += 1;
                        budget -= 1;
                    }
                }
                recorded => {
                    let _ = document.perform(step.author, step.action, recorded, true);
                    self.played += STEP_WEIGHT;
                    budget = budget.saturating_sub(STEP_WEIGHT);
                }
            }
            self.next += 1;
            self.sample = 0;
        }
        if self.is_finished() {
            self.played = self.total;
        }
    }
}

fn duplicate(recorded: &Recorded) -> Recorded {
    match recorded {
        Recorded::Operation(kind) => Recorded::Operation(kind.clone()),
        Recorded::StrokeEnd(samples) => Recorded::StrokeEnd(samples.clone()),
        Recorded::Selection(selection) => Recorded::Selection(selection.clone()),
    }
}

impl Document {
    pub fn timelapse(&self) -> Option<(Document, Timelapse)> {
        let history = &self.history;
        let first = history
            .entries
            .keys()
            .next()
            .copied()
            .unwrap_or(history.next_seq);
        let base = history.archive.as_ref()?.base(first)?;
        let steps: Vec<Step> = history
            .entries
            .range(base.seq..)
            .filter(|(seq, _)| history.is_applied(**seq))
            .map(|(_, entry)| Step {
                author: entry.author,
                action: entry.action,
                recorded: duplicate(&entry.recorded),
            })
            .collect();
        let total = steps.iter().map(Step::weight).sum();
        let mut document = base.restore();
        document.title = format!("{} (Timelapse)", self.title);
        document.tile_store = self.tile_store.clone();
        document.participant = VIEWER;
        let layers: Vec<LayerId> = document.layers.keys().copied().collect();
        for layer in layers {
            document.mark_layer_dirty(layer);
        }
        let active = document.automatic_layer(None);
        document.change_active_layer(active);
        document.take_events();
        Some((
            document,
            Timelapse {
                steps,
                next: 0,
                sample: 0,
                played: 0,
                total,
            },
        ))
    }
}
