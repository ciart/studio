use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    num::NonZeroU32,
};

use super::{Document, DocumentEvent};
use crate::{
    layer::{
        Group, Layer, LayerId, LayerKind, LayerMask,
        raster::{AnyCel, AnyRaster, AnySpans, AnyTiles, CelTiles, RasterCel, RasterTile},
    },
    operation::{
        ActionId, LayerChange, LiquifyOperation, NewLayerKind, Operation, OperationKind, Participant, StrokeOperation,
        StrokeSample, TransformOperation,
    },
    pixel::{Bgra8, Bgra16, Color, Depth},
    selection::Selection,
    space::{DocumentSize, TileGridPoint},
};

mod room;
pub(super) mod timelapse;

pub use room::{Backfill, Receive};
use room::{LOCAL, Pending};

const MEMORY_WINDOW: usize = 512;

const REFILL_SEGMENT: usize = 256;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Key {
    Document,
    Selection,
    Place(LayerId),
    Children(Option<LayerId>),
    Content(LayerId),
}

#[must_use]
pub(super) enum Change {
    Tiles {
        layer: LayerId,
        frame: u32,
        tiles: AnyTiles,
    },
    Cel {
        layer: LayerId,
        frame: u32,
        cel: AnyCel,
    },
    Spans {
        layer: LayerId,
        start: usize,
        inserted: usize,
        spans: AnySpans,
    },
    SpanLength {
        layer: LayerId,
        index: usize,
        length: NonZeroU32,
    },
    Mask {
        layer: LayerId,
        mask: Option<LayerMask>,
    },
    MaskTiles {
        layer: LayerId,
        tiles: Vec<(TileGridPoint, Option<RasterTile<u8>>)>,
    },
    Layer {
        id: LayerId,
        change: LayerChange,
    },
    Place {
        id: LayerId,
        place: Option<(Option<LayerId>, usize)>,
    },
    Created {
        id: LayerId,
        layer: Option<Layer>,
    },
    FrameCount(u32),
    Selection(Option<Selection>),
    Canvas {
        size: DocumentSize,
        offset: (i32, i32),
    },
}

impl Change {
    fn key(&self) -> Key {
        match self {
            Self::Tiles { layer, .. }
            | Self::Cel { layer, .. }
            | Self::Spans { layer, .. }
            | Self::SpanLength { layer, .. }
            | Self::Mask { layer, .. }
            | Self::MaskTiles { layer, .. }
            | Self::Layer { id: layer, .. }
            | Self::Created { id: layer, .. } => Key::Content(*layer),
            Self::Place { id, .. } => Key::Place(*id),
            Self::FrameCount(_) | Self::Canvas { .. } => Key::Document,
            Self::Selection(_) => Key::Selection,
        }
    }
}

enum Recorded {
    Operation(OperationKind),
    StrokeEnd(Vec<StrokeSample>),
    Selection(Option<Selection>),
}

struct HistoryEntry {
    author: Participant,
    action: ActionId,
    recorded: Recorded,
    changes: Vec<Change>,
    keys: Vec<Key>,
    reads: Vec<Key>,
    applied: bool,
    origin: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ActionState {
    Done,
    Undone,
    Gone,
    Cancelled,
}

impl ActionState {
    fn is_applied(self) -> bool {
        matches!(self, Self::Done | Self::Cancelled)
    }
}

struct ActionRecord {
    seqs: Vec<u64>,
    state: ActionState,
    held: bool,
    first: u64,
    keys: Vec<Key>,
}

#[derive(Default)]
struct Parked {
    tools: BTreeMap<Participant, (Option<crate::stroke::StrokeBuffer>, Option<super::edit::Liquify>, Option<CreatedCel>)>,
    reopened: BTreeSet<Participant>,
}

#[derive(Clone)]
struct CreatedCel {
    layer: LayerId,
    frame: u32,
    start: usize,
    inserted: usize,
    lengths: Vec<NonZeroU32>,
}

struct Performed {
    applied: bool,
    changes: Vec<Change>,
    keys: Vec<Key>,
    reads: Vec<Key>,
}

pub(super) struct Snapshot {
    seq: u64,
    title: String,
    size: DocumentSize,
    depth: Depth,
    layers: Vec<(LayerId, Layer)>,
    root: Vec<LayerId>,
    next_sequence: Vec<(Participant, u32)>,
    participant: Participant,
    frame_count: u32,
    states: Vec<((Participant, ActionId), bool)>,
    strokes: Vec<(Participant, OperationKind)>,
}

impl Snapshot {
    fn capture(document: &Document, seq: u64) -> Self {
        let mut layers: Vec<_> = document
            .layers
            .iter()
            .map(|(id, layer)| (*id, duplicate_layer(layer)))
            .collect();
        layers.sort_by_key(|(id, _)| *id);
        let mut next_sequence: Vec<_> = document
            .next_sequence
            .iter()
            .map(|(participant, next)| (*participant, *next))
            .collect();
        next_sequence.sort();
        let states = document
            .history
            .actions
            .iter()
            .filter(|((author, _), record)| *author != LOCAL && record.first != u64::MAX)
            .map(|(action, record)| (*action, record.state.is_applied()))
            .collect();
        let strokes = document
            .history
            .open
            .iter()
            .filter(|(author, _)| document.strokes.contains_key(author))
            .filter_map(|(author, action)| Some((*author, document.begin_of(*author, *action)?)))
            .collect();
        Self {
            seq,
            title: document.title.clone(),
            size: document.size,
            depth: document.depth,
            layers,
            root: document.root.clone(),
            next_sequence,
            participant: document.participant,
            frame_count: document.frame_count,
            states,
            strokes,
        }
    }

    fn restore(&self) -> Document {
        let mut document = Document::new(self.title.clone(), self.size);
        document.set_depth(self.depth);
        document.participant = self.participant;
        document.frame_count = self.frame_count;
        document.root = self.root.clone();
        document.next_sequence = self.next_sequence.iter().copied().collect();
        document.layers = self
            .layers
            .iter()
            .map(|(id, layer)| (*id, duplicate_layer(layer)))
            .collect();
        for (author, begin) in &self.strokes {
            document.open_stroke(*author, begin, &[]);
        }
        document
    }
}

fn duplicate_layer(layer: &Layer) -> Layer {
    let kind = match layer.kind() {
        LayerKind::Raster(raster) => LayerKind::Raster(raster.duplicate()),
        LayerKind::Group(group) => {
            let mut copy = Group::new();
            copy.set_pass_through(group.is_pass_through());
            copy.children_mut().extend_from_slice(group.children());
            LayerKind::Group(copy)
        }
        LayerKind::Solid(color) => LayerKind::Solid(*color),
        LayerKind::Adjustment(adjustment) => LayerKind::Adjustment(adjustment.clone()),
    };
    let mut copy = Layer::new(layer.name().to_string(), kind);
    copy.replace_mask(layer.mask().map(LayerMask::duplicate));
    copy.set_visible(layer.is_visible());
    copy.set_locked(layer.is_locked());
    copy.set_opacity(layer.opacity());
    copy.set_blend_mode(layer.blend_mode());
    copy.set_clipped(layer.is_clipped());
    if let Some(effects) = layer.effects() {
        copy.set_effects(effects.clone());
    }
    copy
}

pub(super) trait Archive: Send + Sync {
    fn base(&self, before: u64) -> Option<&Snapshot>;
    fn bases(&self) -> Vec<&Snapshot>;
    fn add(&mut self, snapshot: Snapshot);
}

struct Snapshots {
    list: Vec<Snapshot>,
}

impl Archive for Snapshots {
    fn base(&self, before: u64) -> Option<&Snapshot> {
        self.list.iter().rev().find(|snapshot| snapshot.seq <= before)
    }

    fn bases(&self) -> Vec<&Snapshot> {
        self.list.iter().rev().collect()
    }

    fn add(&mut self, snapshot: Snapshot) {
        let position = self.list.partition_point(|existing| existing.seq <= snapshot.seq);
        self.list.insert(position, snapshot);
    }
}

#[derive(Default)]
pub(super) struct History {
    entries: BTreeMap<u64, HistoryEntry>,
    keys: BTreeMap<Key, Vec<u64>>,
    readers: BTreeMap<Key, Vec<u64>>,
    actions: BTreeMap<(Participant, ActionId), ActionRecord>,
    order: BTreeMap<Participant, Vec<ActionId>>,
    redo: BTreeMap<Participant, Vec<ActionId>>,
    next_seq: u64,
    next_action: BTreeMap<Participant, u32>,
    open: BTreeMap<Participant, ActionId>,
    samples: BTreeMap<Participant, Vec<StrokeSample>>,
    created: BTreeMap<Participant, CreatedCel>,
    merge: Option<(ActionId, LayerId)>,
    group: Option<Option<ActionId>>,
    archive: Option<Box<dyn Archive>>,
    room: bool,
    pending: std::collections::VecDeque<Pending>,
    gone: Vec<(Participant, ActionId)>,
    floor: u64,
    lowest: u64,
    confirmed: u64,
    starved: Option<u64>,
    frozen: bool,
    links: BTreeMap<ActionId, ActionId>,
    grouped: Vec<ActionId>,
    begun: BTreeMap<Participant, OperationKind>,
    retry: Option<OperationKind>,
    stall: room::Stall,
    received: u64,
}

impl History {
    fn is_applied(&self, seq: u64) -> bool {
        self.entries.get(&seq).is_some_and(|entry| {
            entry.applied
                && self
                    .actions
                    .get(&(entry.author, entry.action))
                    .is_some_and(|record| record.state.is_applied())
        })
    }

    fn is_held(&self, seq: u64) -> bool {
        self.entries.get(&seq).is_some_and(|entry| {
            self.actions
                .get(&(entry.author, entry.action))
                .is_some_and(|record| record.held)
        })
    }

    fn index(&mut self, seq: u64, keys: &[Key], reads: &[Key]) {
        for (map, keys) in [(&mut self.keys, keys), (&mut self.readers, reads)] {
            for key in keys {
                let list = map.entry(*key).or_default();
                if let Err(position) = list.binary_search(&seq) {
                    list.insert(position, seq);
                }
            }
        }
    }

    fn unloaded(&self, record: &ActionRecord) -> Option<u64> {
        (record.first <= self.floor).then(|| record.first.saturating_sub(1))
    }

    fn closure(
        &self,
        target: (Participant, ActionId),
        mut keys: BTreeSet<Key>,
    ) -> Result<(BTreeSet<Key>, Vec<u64>), Option<u64>> {
        let mut actions = BTreeSet::from([target]);
        let mut pending = vec![target];
        loop {
            while let Some(action) = pending.pop() {
                let record = self.actions.get(&action).ok_or(None)?;
                if let Some(needed) = self.unloaded(record) {
                    return Err(Some(needed));
                }
                for seq in &record.seqs {
                    let entry = self.entries.get(seq).ok_or(None)?;
                    keys.extend(entry.keys.iter().chain(&entry.reads).copied());
                }
            }
            let start = actions
                .iter()
                .filter_map(|action| self.actions.get(action)?.seqs.first().copied())
                .min()
                .ok_or(None)?;
            for key in &keys {
                for list in [self.keys.get(key), self.readers.get(key)].into_iter().flatten() {
                    let from = list.partition_point(|seq| *seq < start);
                    for seq in &list[from..] {
                        let entry = &self.entries[seq];
                        let action = (entry.author, entry.action);
                        if actions.insert(action) {
                            pending.push(action);
                        }
                    }
                }
            }
            if pending.is_empty() {
                break;
            }
        }
        let mut seqs: Vec<u64> = actions
            .iter()
            .flat_map(|action| self.actions[action].seqs.iter().copied())
            .collect();
        seqs.sort_unstable();
        Ok((keys, seqs))
    }

    fn reach(&self, target: (Participant, ActionId)) -> (Vec<Key>, Vec<Key>) {
        let Some(record) = self.actions.get(&target) else {
            return Default::default();
        };
        let mut writes: BTreeSet<Key> = record.keys.iter().copied().collect();
        let mut reads = BTreeSet::new();
        for seq in &record.seqs {
            if let Some(entry) = self.entries.get(seq) {
                writes.extend(entry.keys.iter().copied());
                reads.extend(entry.reads.iter().copied());
            }
        }
        let start = match self.unloaded(record) {
            Some(_) => 0,
            None => record.seqs.first().copied().unwrap_or(u64::MAX),
        };
        let mut todo: Vec<Key> = writes.iter().copied().collect();
        while let Some(key) = todo.pop() {
            let Some(list) = self.keys.get(&key) else {
                continue;
            };
            let from = list.partition_point(|seq| *seq < start);
            for seq in &list[from..] {
                let Some(entry) = self.entries.get(seq) else {
                    continue;
                };
                for key in &entry.keys {
                    if writes.insert(*key) {
                        todo.push(*key);
                    }
                }
            }
        }
        (writes.into_iter().collect(), reads.into_iter().collect())
    }

    fn tidy(&mut self) {
        if !self.room || (!self.frozen && self.pending.is_empty()) {
            self.trim();
        }
    }

    fn starve(&mut self, needed: u64) {
        self.starved = Some(self.starved.map_or(needed, |existing| existing.min(needed)));
    }

    fn valid(&self, snapshot: &Snapshot) -> bool {
        snapshot.states.iter().all(|(action, applied)| {
            self.actions
                .get(action)
                .is_some_and(|record| record.state.is_applied() == *applied)
        })
    }

    fn release(&mut self, action: (Participant, ActionId)) {
        let Some(record) = self.actions.get_mut(&action) else {
            return;
        };
        record.held = false;
        for seq in &record.seqs {
            if let Some(entry) = self.entries.get_mut(seq) {
                entry.changes = Vec::new();
            }
        }
    }

    fn trim(&mut self) {
        let mut held: Vec<_> = self
            .order
            .iter()
            .flat_map(|(author, actions)| actions.iter().map(move |action| (*author, *action)))
            .filter(|action| {
                self.actions.get(action).is_some_and(|record| {
                    record.held && matches!(record.state, ActionState::Done | ActionState::Undone)
                })
            })
            .collect();
        if held.len() <= MEMORY_WINDOW {
            return;
        }
        held.sort_by_key(|action| self.actions[action].seqs.first().copied().unwrap_or(0));
        let mut excess = held.len() - MEMORY_WINDOW;
        let undone: Vec<_> = held
            .iter()
            .rev()
            .filter(|action| self.actions[*action].state == ActionState::Undone)
            .copied()
            .collect();
        for action in undone.into_iter().take(excess) {
            self.release(action);
            excess -= 1;
        }
        let done: Vec<_> = held
            .iter()
            .filter(|action| self.actions[*action].state == ActionState::Done)
            .copied()
            .take(excess)
            .collect();
        for action in done {
            self.release(action);
        }
    }
}

impl Document {
    pub(super) fn capture_base(&mut self) {
        let initial = Snapshot::capture(self, self.history.next_seq);
        self.history.archive = Some(Box::new(Snapshots { list: vec![initial] }));
    }

    pub(super) fn layer_value(&self, id: LayerId, change: &LayerChange) -> Option<LayerChange> {
        let layer = self.layers.get(&id)?;
        Some(match change {
            LayerChange::Name(_) => LayerChange::Name(layer.name().to_string()),
            LayerChange::Visible(_) => LayerChange::Visible(layer.is_visible()),
            LayerChange::Locked(_) => LayerChange::Locked(layer.is_locked()),
            LayerChange::Opacity(_) => LayerChange::Opacity(layer.opacity()),
            LayerChange::Blend(_) => LayerChange::Blend(layer.blend_mode()),
            LayerChange::Clipped(_) => LayerChange::Clipped(layer.is_clipped()),
            LayerChange::PassThrough(_) => match layer.kind() {
                LayerKind::Group(group) => LayerChange::PassThrough(group.is_pass_through()),
                _ => return None,
            },
            LayerChange::MaskEnabled(_) => LayerChange::MaskEnabled(layer.mask()?.is_enabled()),
            LayerChange::Adjustment(_) => match layer.kind() {
                LayerKind::Adjustment(adjustment) => LayerChange::Adjustment(adjustment.settings().clone()),
                _ => return None,
            },
            LayerChange::Effects(_) => match layer.kind() {
                LayerKind::Adjustment(_) => return None,
                _ => LayerChange::Effects(layer.effects().cloned().unwrap_or_default()),
            },
        })
    }

    #[must_use]
    pub(super) fn ensure_cel(&mut self, id: LayerId, frame: u32) -> Option<Change> {
        let Some(LayerKind::Raster(raster)) = self.layers.get_mut(&id).map(Layer::kind_mut) else {
            return None;
        };
        if raster.has_cel_at(frame) {
            return None;
        }
        let before = raster.span_count();
        let original = raster
            .span_at(frame)
            .map(|(index, _)| (index, raster.span_lengths()[index].0));
        raster.ensure_cel_at(frame);
        let after = raster.span_count();
        let depth = raster.depth();
        let (start, spans) = match original {
            Some((index, length)) => (index, AnySpans::blank(depth, [length])),
            None => (before, AnySpans::blank(depth, [])),
        };
        let inserted = after + spans.len() - before;
        self.push_event(DocumentEvent::LayersChanged);
        Some(Change::Spans {
            layer: id,
            start,
            inserted,
            spans,
        })
    }

    pub fn selection(&self) -> Option<&Selection> {
        self.selection.as_ref()
    }

    pub fn set_selection(&mut self, selection: Option<Selection>) -> bool {
        if self.selection == selection {
            return false;
        }
        let author = if self.history.room { LOCAL } else { self.participant };
        self.history.merge = None;
        let action = self.choose_action(author, None);
        let recorded = Recorded::Selection(selection);
        let performed = self.perform(author, action, &recorded, false);
        self.commit(author, action, recorded, performed, false);
        if author == LOCAL && self.history.group.is_some() {
            self.history.grouped.push(action);
        }
        true
    }

    pub fn seal(&mut self) {
        self.history.merge = None;
    }

    pub fn group<R>(&mut self, edit: impl FnOnce(&mut Self) -> R) -> R {
        let outer = self.history.group.is_some();
        if !outer {
            self.history.group = Some(None);
        }
        let result = edit(self);
        if !outer {
            let grouped = std::mem::take(&mut self.history.grouped);
            if let Some(Some(action)) = self.history.group.take() {
                for local in grouped {
                    self.history.links.insert(local, action);
                }
            }
        }
        result
    }

    pub fn can_undo(&self) -> bool {
        self.undo_target(self.participant).is_some()
            || (self.history.room && self.undo_target(LOCAL).is_some())
    }

    pub fn can_redo(&self) -> bool {
        [self.participant, LOCAL].iter().any(|author| {
            (*author != LOCAL || self.history.room)
                && self
                    .history
                    .redo
                    .get(author)
                    .is_some_and(|redo| !redo.is_empty())
        })
    }

    pub fn submit(&mut self, kind: OperationKind) -> bool {
        let author = self.participant;
        self.history.retry = None;
        match &kind {
            OperationKind::Undo | OperationKind::Redo if self.history.room => {
                return self.request_rewrite(kind);
            }
            OperationKind::Undo => return self.undo(author),
            OperationKind::Redo => return self.redo(author),
            OperationKind::Stroke(StrokeOperation::Begin { .. }) if self.strokes.contains_key(&author) => {
                self.submit(OperationKind::Stroke(StrokeOperation::End));
            }
            OperationKind::Liquify(LiquifyOperation::Begin { .. }) if self.liquify_active(author) => {
                self.submit(OperationKind::Liquify(LiquifyOperation::End));
            }
            _ => {}
        }
        let samples = matches!(kind, OperationKind::Stroke(StrokeOperation::Samples(_)));
        let merging = !samples && self.merging(author, &kind);
        let action = if samples {
            let Some(action) = self.history.open.get(&author).copied() else {
                return false;
            };
            action
        } else {
            if !merging {
                self.history.merge = None;
            }
            self.choose_action(author, Some(&kind))
        };
        let saved = self.history.room.then(|| self.save_point(author));
        let start = self.history.next_seq;
        let applied = self.run(author, action, &kind, merging, true);
        if !applied {
            return false;
        }
        let operation = Operation {
            author,
            action,
            kind,
        };
        if self.history.room {
            self.history.pending.push_back(Pending {
                operation: operation.clone(),
                start,
                applied,
                saved,
                target: None,
                starved: false,
            });
        }
        self.outbox.push(operation);
        true
    }

    fn run(
        &mut self,
        author: Participant,
        action: ActionId,
        kind: &OperationKind,
        merging: bool,
        local: bool,
    ) -> bool {
        if let OperationKind::Stroke(StrokeOperation::Samples(samples)) = kind {
            if !self.add_stroke_samples(author, samples)
                && !self
                    .history
                    .open
                    .get(&author)
                    .is_some_and(|open| self.begin_of(author, *open).is_some())
            {
                return false;
            }
            self.history
                .samples
                .entry(author)
                .or_default()
                .extend_from_slice(samples);
            return true;
        }
        if matches!(
            kind,
            OperationKind::Stroke(StrokeOperation::Begin { .. }) | OperationKind::Liquify(LiquifyOperation::Begin { .. })
        ) && let Some(open) = self.history.open.get(&author).copied()
        {
            if self.strokes.contains_key(&author) {
                self.run(author, open, &OperationKind::Stroke(StrokeOperation::End), false, local);
            } else if self.liquify_state(author).is_some() {
                self.run(author, open, &OperationKind::Liquify(LiquifyOperation::End), false, local);
            } else {
                self.history.open.remove(&author);
            }
        }
        if matches!(kind, OperationKind::Stroke(StrokeOperation::Begin { .. })) {
            self.history.samples.remove(&author);
            self.history.begun.remove(&author);
        }
        let recorded = match kind {
            OperationKind::Stroke(StrokeOperation::End) => {
                Recorded::StrokeEnd(self.history.samples.remove(&author).unwrap_or_default())
            }
            _ => Recorded::Operation(kind.clone()),
        };
        let performed = self.perform(author, action, &recorded, false);
        if !performed.applied {
            return false;
        }
        self.commit(author, action, recorded, performed, merging);
        match kind {
            OperationKind::Stroke(StrokeOperation::Begin { .. }) | OperationKind::Liquify(LiquifyOperation::Begin { .. }) => {
                self.history.open.insert(author, action);
            }
            OperationKind::Stroke(StrokeOperation::End) | OperationKind::Liquify(LiquifyOperation::End) => {
                self.history.open.remove(&author);
                self.history.begun.remove(&author);
            }
            OperationKind::Stroke(StrokeOperation::Cancel) | OperationKind::Liquify(LiquifyOperation::Cancel) => {
                self.history.open.remove(&author);
                self.history.samples.remove(&author);
                self.history.begun.remove(&author);
                if let Some(record) = self.history.actions.get_mut(&(author, action)) {
                    record.state = ActionState::Cancelled;
                }
            }
            OperationKind::SetLayer {
                id,
                change: LayerChange::Opacity(_) | LayerChange::Adjustment(_) | LayerChange::Effects(_),
            } if local && self.history.group.is_none() => {
                self.history.merge = Some((action, *id));
            }
            _ => {}
        }
        true
    }

    fn merging(&self, author: Participant, kind: &OperationKind) -> bool {
        let OperationKind::SetLayer {
            id,
            change: LayerChange::Opacity(_) | LayerChange::Adjustment(_) | LayerChange::Effects(_),
        } = kind
        else {
            return false;
        };
        let Some((action, layer)) = self.history.merge else {
            return false;
        };
        layer == *id
            && self.history.entries.last_key_value().is_some_and(|(_, entry)| {
                entry.author == author && entry.action == action
            })
            && self
                .history
                .actions
                .get(&(author, action))
                .is_some_and(|record| record.state == ActionState::Done && record.held)
    }

    fn choose_action(&self, author: Participant, kind: Option<&OperationKind>) -> ActionId {
        if let Some((action, _)) = self.history.merge
            && kind.is_some_and(|kind| self.merging(author, kind))
        {
            return action;
        }
        let continues = matches!(
            kind,
            Some(
                OperationKind::Stroke(StrokeOperation::Samples(_) | StrokeOperation::End | StrokeOperation::Cancel)
                    | OperationKind::Liquify(LiquifyOperation::Samples(_) | LiquifyOperation::End | LiquifyOperation::Cancel)
            )
        );
        if continues && let Some(action) = self.history.open.get(&author) {
            return *action;
        }
        if author != LOCAL
            && let Some(Some(action)) = self.history.group
        {
            return action;
        }
        ActionId(self.history.next_action.get(&author).copied().unwrap_or(1))
    }

    fn commit(
        &mut self,
        author: Participant,
        action: ActionId,
        recorded: Recorded,
        performed: Performed,
        merging: bool,
    ) {
        if merging
            && !self.history.room
            && let Some(mut last) = self.history.entries.last_entry()
        {
            last.get_mut().recorded = recorded;
            return;
        }
        if !self.history.actions.contains_key(&(author, action)) {
            self.history.next_action.insert(author, action.0 + 1);
            for gone in self.history.redo.remove(&author).unwrap_or_default() {
                if self.history.room && author == self.participant {
                    self.history.gone.push((author, gone));
                } else {
                    self.history.release((author, gone));
                }
                if let Some(record) = self.history.actions.get_mut(&(author, gone)) {
                    record.state = ActionState::Gone;
                }
            }
            self.history.actions.insert(
                (author, action),
                ActionRecord {
                    seqs: Vec::new(),
                    state: ActionState::Done,
                    held: true,
                    first: u64::MAX,
                    keys: Vec::new(),
                },
            );
            self.history.order.entry(author).or_default().push(action);
            if author != LOCAL
                && let Some(None) = self.history.group
            {
                self.history.group = Some(Some(action));
            }
            self.history.tidy();
        }
        let seq = self.history.next_seq;
        self.history.next_seq += 1;
        self.history.index(seq, &performed.keys, &performed.reads);
        self.history.entries.insert(
            seq,
            HistoryEntry {
                author,
                action,
                recorded,
                changes: performed.changes,
                keys: performed.keys,
                reads: performed.reads,
                applied: true,
                origin: 0,
            },
        );
        if let Some(record) = self.history.actions.get_mut(&(author, action)) {
            record.seqs.push(seq);
        }
    }

    fn perform(
        &mut self,
        author: Participant,
        action: ActionId,
        recorded: &Recorded,
        replay: bool,
    ) -> Performed {
        let (mut keys, reads) = self.keys_of(author, recorded);
        let changes = match recorded {
            Recorded::Operation(kind) => self
                .apply(&Operation {
                    author,
                    action,
                    kind: kind.clone(),
                })
                .ok()
                .map(|mut changes| {
                    self.follow_cel(author, kind, &mut changes);
                    changes
                }),
            Recorded::StrokeEnd(samples) => {
                if replay {
                    self.add_stroke_samples(author, samples);
                }
                self.history.created.remove(&author);
                self.end_stroke(author)
            }
            Recorded::Selection(selection) => {
                let previous = std::mem::replace(&mut self.selection, selection.clone());
                self.push_event(DocumentEvent::SelectionChanged);
                Some(vec![Change::Selection(previous)])
            }
        };
        let Some(changes) = changes else {
            return Performed {
                applied: false,
                changes: Vec::new(),
                keys,
                reads,
            };
        };
        for change in &changes {
            keys.push(change.key());
            if let Change::Place {
                place: Some((parent, _)),
                ..
            } = change
            {
                keys.push(Key::Children(*parent));
            }
        }
        keys.sort_unstable();
        keys.dedup();
        Performed {
            applied: true,
            changes,
            keys,
            reads,
        }
    }

    fn follow_cel(&mut self, author: Participant, kind: &OperationKind, changes: &mut Vec<Change>) {
        match kind {
            OperationKind::Stroke(StrokeOperation::Begin { layer, frame, .. })
            | OperationKind::Liquify(LiquifyOperation::Begin { layer, frame, .. }) => {
                let created = changes.iter().find_map(|change| match change {
                        Change::Spans {
                            layer: changed,
                            start,
                            inserted,
                            spans,
                        } if changed == layer => Some(CreatedCel {
                            layer: *layer,
                            frame: *frame,
                            start: *start,
                            inserted: *inserted,
                            lengths: spans.lengths(),
                        }),
                        _ => None,
                    });
                match created {
                    Some(created) => self.history.created.insert(author, created),
                    None => self.history.created.remove(&author),
                };
            }
            OperationKind::Liquify(LiquifyOperation::End) => {
                self.history.created.remove(&author);
            }
            OperationKind::Stroke(StrokeOperation::Cancel) | OperationKind::Liquify(LiquifyOperation::Cancel) => {
                let Some(created) = self.history.created.remove(&author) else {
                    return;
                };
                let is_empty = self
                    .layers
                    .get(&created.layer)
                    .is_some_and(|layer| match layer.kind() {
                        LayerKind::Raster(raster) => crate::with_raster!(raster, raster => raster
                            .cel_at(created.frame)
                            .is_some_and(|cel| cel.tile_points().next().is_none())),
                        _ => false,
                    });
                if !is_empty {
                    return;
                }
                let restored = self.swap(Change::Spans {
                    layer: created.layer,
                    start: created.start,
                    inserted: created.inserted,
                    spans: AnySpans::blank(self.depth, created.lengths),
                });
                changes.push(restored);
            }
            _ => {}
        }
    }

    fn keys_of(&self, author: Participant, recorded: &Recorded) -> (Vec<Key>, Vec<Key>) {
        let mut targets = Vec::new();
        let mut reads = Vec::new();
        let kind = match recorded {
            Recorded::Selection(_) => {
                targets.push(Key::Selection);
                return (targets, reads);
            }
            Recorded::StrokeEnd(_) => {
                if let Some(stroke) = self.strokes.get(&author) {
                    targets.push(Key::Content(stroke.layer()));
                }
                return (targets, reads);
            }
            Recorded::Operation(kind) => kind,
        };
        match kind {
            OperationKind::AddLayer {
                id, parent, layer, ..
            } => {
                targets.extend([Key::Place(*id), Key::Content(*id), Key::Children(*parent)]);
                if matches!(layer.kind, NewLayerKind::Group) {
                    targets.push(Key::Children(Some(*id)));
                }
                if let Some(parent) = parent {
                    self.ancestry(*parent, &mut reads);
                }
            }
            OperationKind::PasteLayer { id, parent, .. } => {
                targets.extend([Key::Place(*id), Key::Content(*id), Key::Children(*parent)]);
                reads.push(Key::Document);
                if let Some(parent) = parent {
                    self.ancestry(*parent, &mut reads);
                }
            }
            OperationKind::RemoveLayer { id } => {
                targets.push(Key::Place(*id));
                if let Some(parent) = self.parent(*id) {
                    targets.push(Key::Children(parent));
                }
                self.ancestry(*id, &mut reads);
            }
            OperationKind::MoveLayer { id, parent, .. } => {
                targets.extend([Key::Place(*id), Key::Children(*parent)]);
                if let Some(old) = self.parent(*id) {
                    targets.push(Key::Children(old));
                }
                self.ancestry(*id, &mut reads);
                if let Some(parent) = parent {
                    self.ancestry(*parent, &mut reads);
                }
            }
            OperationKind::SetLayer { id, .. } => targets.push(Key::Content(*id)),
            OperationKind::SetFrameCount(_) => targets.push(Key::Document),
            OperationKind::Stroke(StrokeOperation::Begin { layer, .. })
            | OperationKind::Liquify(LiquifyOperation::Begin { layer, .. })
            | OperationKind::MoveCel { layer, .. }
            | OperationKind::Transform(TransformOperation { layer, .. }) => {
                targets.push(Key::Content(*layer));
                reads.push(Key::Document);
                self.ancestry(*layer, &mut reads);
            }
            OperationKind::Fill(fill) => {
                targets.push(Key::Content(fill.layer));
                reads.push(Key::Document);
                self.ancestry(fill.layer, &mut reads);
                for reference in &fill.reference {
                    if *reference != fill.layer {
                        reads.push(Key::Content(*reference));
                    }
                    self.ancestry(*reference, &mut reads);
                }
                if !fill.reference.is_empty() {
                    let groups = fill.reference.iter().filter(|id| {
                        matches!(self.layers.get(id).map(Layer::kind), Some(LayerKind::Group(_)))
                    });
                    for parent in std::iter::once(None).chain(groups.map(|id| Some(*id))) {
                        reads.push(Key::Children(parent));
                        for child in self.children(parent).unwrap_or_default() {
                            if *child != fill.layer {
                                reads.push(Key::Content(*child));
                            }
                        }
                    }
                }
            }
            OperationKind::Stroke(_) => {
                if let Some(stroke) = self.strokes.get(&author) {
                    targets.push(Key::Content(stroke.layer()));
                }
            }
            OperationKind::Liquify(_) => {
                if let Some(layer) = self.liquify_layer(author) {
                    targets.push(Key::Content(layer));
                }
            }
            OperationKind::DuplicateLayer { source, id, .. } => {
                if let Some(parent) = self.parent(*source) {
                    targets.push(Key::Children(parent));
                }
                for (index, old) in self.subtree(*source).into_iter().enumerate() {
                    let copy = LayerId::new(id.participant(), id.sequence().wrapping_add(index as u32));
                    targets.extend([Key::Place(copy), Key::Content(copy)]);
                    reads.push(Key::Content(old));
                    if matches!(self.layers.get(&old).map(Layer::kind), Some(LayerKind::Group(_))) {
                        targets.push(Key::Children(Some(copy)));
                        reads.push(Key::Children(Some(old)));
                    }
                }
                self.ancestry(*source, &mut reads);
            }
            OperationKind::MergeDown { layer, below } => {
                targets.extend([Key::Content(*below), Key::Place(*layer)]);
                if let Some(parent) = self.parent(*layer) {
                    targets.push(Key::Children(parent));
                }
                reads.extend([Key::Content(*layer), Key::Document]);
                self.ancestry(*layer, &mut reads);
                self.ancestry(*below, &mut reads);
            }
            OperationKind::MergeGroup { group, id, .. } => {
                targets.extend([Key::Place(*id), Key::Content(*id), Key::Place(*group)]);
                if let Some(parent) = self.parent(*group) {
                    targets.push(Key::Children(parent));
                }
                reads.push(Key::Document);
                for old in self.subtree(*group) {
                    reads.push(Key::Content(old));
                    if matches!(self.layers.get(&old).map(Layer::kind), Some(LayerKind::Group(_))) {
                        reads.push(Key::Children(Some(old)));
                    }
                }
                self.ancestry(*group, &mut reads);
            }
            OperationKind::ResizeCanvas { .. } => {
                targets.push(Key::Document);
                targets.extend(self.layers.keys().map(|id| Key::Content(*id)));
            }
            OperationKind::InsertFrame { .. } | OperationKind::RemoveFrame { .. } => {
                targets.push(Key::Document);
                targets.extend(self.raster_ids().into_iter().map(Key::Content));
            }
            OperationKind::AddMask { layer }
            | OperationKind::RemoveMask { layer }
            | OperationKind::ApplyMask { layer } => {
                targets.push(Key::Content(*layer));
                self.ancestry(*layer, &mut reads);
            }
            OperationKind::NewCel { layer, .. }
            | OperationKind::DeleteCel { layer, .. }
            | OperationKind::SetCelLength { layer, .. } => {
                targets.push(Key::Content(*layer));
                reads.push(Key::Document);
                self.ancestry(*layer, &mut reads);
            }
            OperationKind::Undo | OperationKind::Redo => {}
        }
        targets.sort_unstable();
        targets.dedup();
        reads.sort_unstable();
        reads.dedup();
        (targets, reads)
    }

    fn ancestry(&self, mut id: LayerId, reads: &mut Vec<Key>) {
        loop {
            reads.push(Key::Place(id));
            match self.parent(id) {
                Some(parent) => {
                    reads.push(Key::Children(parent));
                    match parent {
                        Some(parent) => id = parent,
                        None => return,
                    }
                }
                None => return,
            }
        }
    }

    fn undo_target(&self, author: Participant) -> Option<ActionId> {
        self.history
            .order
            .get(&author)?
            .iter()
            .rev()
            .find(|action| {
                self.history
                    .actions
                    .get(&(author, **action))
                    .is_some_and(|record| record.state == ActionState::Done)
            })
            .copied()
    }

    fn undo(&mut self, author: Participant) -> bool {
        if self.strokes.contains_key(&author) || self.liquify_active(author) {
            return false;
        }
        let Some(action) = self.undo_target(author) else {
            return false;
        };
        if !self.rewrite((author, action), ActionState::Undone) {
            return false;
        }
        self.history.redo.entry(author).or_default().push(action);
        self.finish_rewrite(author, action, OperationKind::Undo);
        true
    }

    fn redo(&mut self, author: Participant) -> bool {
        if self.strokes.contains_key(&author) || self.liquify_active(author) {
            return false;
        }
        let Some(action) = self
            .history
            .redo
            .get(&author)
            .and_then(|redo| redo.last())
            .copied()
        else {
            return false;
        };
        if !self.rewrite((author, action), ActionState::Done) {
            return false;
        }
        if let Some(redo) = self.history.redo.get_mut(&author) {
            redo.pop();
        }
        self.finish_rewrite(author, action, OperationKind::Redo);
        true
    }

    fn finish_rewrite(&mut self, author: Participant, action: ActionId, kind: OperationKind) {
        self.history.merge = None;
        let is_local = self.history.actions.get(&(author, action)).is_some_and(|record| {
            record.seqs.iter().all(|seq| {
                matches!(
                    self.history.entries.get(seq).map(|entry| &entry.recorded),
                    Some(Recorded::Selection(_))
                )
            })
        });
        if !is_local && !self.history.room {
            self.outbox.push(Operation {
                author,
                action: ActionId::default(),
                kind,
            });
        }
        if self.current_frame >= self.frame_count {
            self.set_current_frame(self.frame_count - 1);
        }
        if self
            .active_layer
            .is_none_or(|active| !self.is_attached(active))
        {
            let chosen = self.automatic_layer(None);
            self.change_active_layer(chosen);
        }
    }

    fn rewrite(&mut self, target: (Participant, ActionId), state: ActionState) -> bool {
        let (mut keys, mut seqs) = match self.history.closure(target, BTreeSet::new()) {
            Ok(closure) => closure,
            Err(needed) => {
                if let Some(needed) = needed {
                    self.history.starve(needed);
                }
                return false;
            }
        };
        if seqs
            .iter()
            .any(|seq| self.history.is_applied(*seq) && !self.history.is_held(*seq))
        {
            self.refill(target, &seqs);
            let Ok(closure) = self.history.closure(target, BTreeSet::new()) else {
                return false;
            };
            (keys, seqs) = closure;
            if seqs
                .iter()
                .any(|seq| self.history.is_applied(*seq) && !self.history.is_held(*seq))
            {
                return false;
            }
        }
        let target_held = self
            .history
            .actions
            .get(&target)
            .is_some_and(|record| record.held);
        let fast = target_held
            && seqs.iter().all(|seq| {
                let entry = &self.history.entries[seq];
                (entry.author, entry.action) == target || !self.history.is_applied(*seq)
            });
        if fast {
            let backward = state == ActionState::Undone;
            let mut own = self.history.actions[&target].seqs.clone();
            if backward {
                own.reverse();
            }
            for seq in own {
                if self.history.entries[&seq].applied {
                    self.swap_entry(seq, backward);
                }
            }
            if let Some(record) = self.history.actions.get_mut(&target) {
                record.state = state;
            }
        } else {
            self.rewind_and_replay(target, state, keys, seqs);
        }
        true
    }

    fn rewind_and_replay(
        &mut self,
        target: (Participant, ActionId),
        state: ActionState,
        keys: BTreeSet<Key>,
        seqs: Vec<u64>,
    ) {
        let mut parked = Parked::default();
        self.replay_closure(target, state, keys, seqs, &mut parked);
        self.unpark(parked);
    }

    fn park(&mut self, seqs: &[u64], parked: &mut Parked) {
        let authors: BTreeSet<Participant> = seqs
            .iter()
            .filter_map(|seq| self.history.entries.get(seq).map(|entry| entry.author))
            .collect();
        for author in authors {
            let stroke = self.strokes.remove(&author);
            let liquify = self.liquify_state(author);
            if stroke.is_none() && liquify.is_none() {
                continue;
            }
            self.restore_liquify(author, None);
            let created = self.history.created.get(&author).cloned();
            parked.tools.entry(author).or_insert((stroke, liquify, created));
        }
    }

    fn unpark(&mut self, parked: Parked) {
        for (author, (stroke, liquify, created)) in parked.tools {
            if parked.reopened.contains(&author) {
                continue;
            }
            if !self.strokes.contains_key(&author)
                && let Some(stroke) = stroke
            {
                self.strokes.insert(author, stroke);
            }
            if !self.liquify_active(author) && liquify.is_some() {
                self.restore_liquify(author, liquify);
            }
            match created {
                Some(created) => self.history.created.insert(author, created),
                None => self.history.created.remove(&author),
            };
        }
    }

    fn replay_closure(
        &mut self,
        target: (Participant, ActionId),
        state: ActionState,
        mut keys: BTreeSet<Key>,
        mut seqs: Vec<u64>,
        parked: &mut Parked,
    ) {
        let mut rewound = BTreeSet::new();
        let mut first = true;
        loop {
            for seq in seqs.iter().rev() {
                if rewound.insert(*seq) && self.history.is_applied(*seq) {
                    self.swap_entry(*seq, true);
                }
            }
            self.park(&seqs, parked);
            if first {
                if let Some(record) = self.history.actions.get_mut(&target) {
                    record.state = state;
                    record.held = true;
                }
                first = false;
            }
            let mut outside = BTreeSet::new();
            let mut replayed = Vec::new();
            for seq in &seqs {
                let (author, action) = {
                    let entry = &self.history.entries[seq];
                    (entry.author, entry.action)
                };
                let applies = self
                    .history
                    .actions
                    .get(&(author, action))
                    .is_some_and(|record| record.state.is_applied());
                if !applies {
                    continue;
                }
                let recorded = std::mem::replace(
                    &mut self.history.entries.get_mut(seq).unwrap().recorded,
                    Recorded::Selection(None),
                );
                let reopen = self.history.open.get(&author) == Some(&action)
                    && matches!(
                        recorded,
                        Recorded::Operation(
                            OperationKind::Stroke(StrokeOperation::Begin { .. })
                                | OperationKind::Liquify(LiquifyOperation::Begin { .. })
                        )
                    );
                let performed = self.perform(author, action, &recorded, true);
                if reopen {
                    parked.reopened.insert(author);
                }
                if reopen
                    && performed.applied
                    && let Recorded::Operation(OperationKind::Stroke(_)) = &recorded
                {
                    let samples = self.history.samples.get(&author).cloned().unwrap_or_default();
                    self.add_stroke_samples(author, &samples);
                }
                outside.extend(
                    performed
                        .keys
                        .iter()
                        .chain(&performed.reads)
                        .filter(|key| !keys.contains(key))
                        .copied(),
                );
                self.history.index(*seq, &performed.keys, &performed.reads);
                let entry = self.history.entries.get_mut(seq).unwrap();
                entry.recorded = recorded;
                entry.applied = performed.applied;
                entry.changes = performed.changes;
                entry.keys = performed.keys;
                entry.reads = performed.reads;
                replayed.push(*seq);
            }
            if outside.is_empty() {
                return;
            }
            for seq in replayed.iter().rev() {
                if self.history.entries[seq].applied {
                    self.swap_entry(*seq, true);
                }
            }
            keys.extend(outside);
            let Ok(closure) = self.history.closure(target, keys.clone()) else {
                return;
            };
            (keys, seqs) = closure;
        }
    }

    fn refill(&mut self, target: (Participant, ActionId), seqs: &[u64]) {
        let (author, action) = target;
        let mut wanted: BTreeSet<(Participant, ActionId)> = BTreeSet::new();
        if let Some(order) = self.history.order.get(&author)
            && let Some(position) = order.iter().position(|id| *id == action)
        {
            let from = (position + 1).saturating_sub(REFILL_SEGMENT);
            wanted.extend(order[from..=position].iter().map(|id| (author, *id)));
        }
        for seq in seqs {
            let entry = &self.history.entries[seq];
            wanted.insert((entry.author, entry.action));
        }
        wanted.retain(|action| {
            self.history.actions.get(action).is_some_and(|record| {
                !record.held && record.state.is_applied() && self.history.unloaded(record).is_none()
            })
        });
        let Some(first) = wanted
            .iter()
            .filter_map(|action| self.history.actions[action].seqs.first().copied())
            .min()
        else {
            return;
        };
        let Some(last) = wanted
            .iter()
            .filter_map(|action| self.history.actions[action].seqs.last().copied())
            .max()
        else {
            return;
        };
        let Some(base) = self.history.archive.as_ref().and_then(|archive| {
            archive
                .bases()
                .into_iter()
                .find(|snapshot| snapshot.seq <= first && self.history.valid(snapshot))
        }) else {
            let origin = self.history.entries.get(&first).map_or(0, |entry| entry.origin);
            self.history.starve(if origin == 0 { u64::MAX } else { origin - 1 });
            return;
        };
        let mut scratch = base.restore();
        scratch.tile_store = self.tile_store.clone();
        let mut filled: HashMap<u64, Vec<Change>> = HashMap::new();
        for (seq, entry) in self.history.entries.range(base.seq..=last) {
            if !self.history.is_applied(*seq) {
                continue;
            }
            let performed = scratch.perform(entry.author, entry.action, &entry.recorded, true);
            if performed.applied && wanted.contains(&(entry.author, entry.action)) {
                filled.insert(*seq, performed.changes);
            }
        }
        for action in &wanted {
            let Some(record) = self.history.actions.get_mut(action) else {
                continue;
            };
            record.held = true;
            for seq in record.seqs.clone() {
                if let Some(changes) = filled.remove(&seq)
                    && let Some(entry) = self.history.entries.get_mut(&seq)
                {
                    entry.changes = changes;
                }
            }
        }
        self.history.tidy();
    }

    fn swap_entry(&mut self, seq: u64, backward: bool) {
        let Some(entry) = self.history.entries.get_mut(&seq) else {
            return;
        };
        let changes = std::mem::take(&mut entry.changes);
        let swapped = self.swap_all(changes, backward);
        if let Some(entry) = self.history.entries.get_mut(&seq) {
            entry.changes = swapped;
        }
    }

    fn swap_all(&mut self, changes: Vec<Change>, backward: bool) -> Vec<Change> {
        let mut swapped: Vec<Change> = if backward {
            changes.into_iter().rev().map(|change| self.swap(change)).collect()
        } else {
            changes.into_iter().map(|change| self.swap(change)).collect()
        };
        if backward {
            swapped.reverse();
        }
        swapped
    }

    fn raster_mut(&mut self, id: LayerId) -> Option<&mut AnyRaster> {
        match self.layers.get_mut(&id)?.kind_mut() {
            LayerKind::Raster(raster) => Some(raster),
            _ => None,
        }
    }

    fn swap_tiles<P: Color>(&mut self, layer: LayerId, frame: u32, tiles: CelTiles<P>) -> Change {
        let Some(cel) = self
            .raster_mut(layer)
            .and_then(P::raster_mut)
            .and_then(|raster| raster.cel_at_mut(frame))
        else {
            return Change::Tiles {
                layer,
                frame,
                tiles: tiles.into(),
            };
        };
        let offset = cel.offset();
        let previous: CelTiles<P> = tiles
            .into_iter()
            .map(|(point, tile)| {
                let old = match tile {
                    Some(tile) => cel.set_tile(point, tile),
                    None => cel.remove_tile(point),
                };
                (point, old)
            })
            .collect();
        let points: Vec<_> = previous.iter().map(|(point, _)| *point).collect();
        self.mark_raster_tiles_dirty(offset, points);
        self.push_event(DocumentEvent::CelChanged { layer, frame });
        Change::Tiles {
            layer,
            frame,
            tiles: previous.into(),
        }
    }

    fn swap_cel<P: Color>(&mut self, layer: LayerId, frame: u32, cel: RasterCel<P>) -> Change {
        let Some(target) = self
            .raster_mut(layer)
            .and_then(P::raster_mut)
            .and_then(|raster| raster.cel_at_mut(frame))
        else {
            return Change::Cel {
                layer,
                frame,
                cel: cel.into(),
            };
        };
        let old = std::mem::replace(target, cel);
        let mut tiles = HashSet::new();
        self.collect_cel_tiles(&old, &mut tiles);
        if let Some(current) = self.cel_ref::<P>(layer, frame) {
            self.collect_cel_tiles(current, &mut tiles);
        }
        self.mark_tiles_dirty(tiles);
        self.push_event(DocumentEvent::CelChanged { layer, frame });
        Change::Cel {
            layer,
            frame,
            cel: old.into(),
        }
    }

    fn place_of(&self, id: LayerId) -> Option<(Option<LayerId>, usize)> {
        let parent = self.parent(id)?;
        let index = self.children(parent)?.iter().position(|child| *child == id)?;
        Some((parent, index))
    }

    fn swap(&mut self, change: Change) -> Change {
        match change {
            Change::Tiles { layer, frame, tiles } => match tiles {
                AnyTiles::Eight(tiles) => self.swap_tiles::<Bgra8>(layer, frame, tiles),
                AnyTiles::Sixteen(tiles) => self.swap_tiles::<Bgra16>(layer, frame, tiles),
            },
            Change::Cel { layer, frame, cel } => match cel {
                AnyCel::Eight(cel) => self.swap_cel::<Bgra8>(layer, frame, cel),
                AnyCel::Sixteen(cel) => self.swap_cel::<Bgra16>(layer, frame, cel),
            },
            Change::Spans {
                layer,
                start,
                inserted,
                spans,
            } => {
                let fits = self
                    .raster_mut(layer)
                    .is_some_and(|raster| start + inserted <= raster.span_count() && raster.depth() == spans.depth());
                if !fits {
                    return Change::Spans {
                        layer,
                        start,
                        inserted,
                        spans,
                    };
                }
                self.mark_layer_dirty(layer);
                let count = spans.len();
                let Some(raster) = self.raster_mut(layer) else {
                    return Change::Spans {
                        layer,
                        start,
                        inserted,
                        spans,
                    };
                };
                let removed = match raster.splice(start, inserted, spans) {
                    Ok(removed) => removed,
                    Err(spans) => {
                        return Change::Spans {
                            layer,
                            start,
                            inserted,
                            spans,
                        };
                    }
                };
                self.mark_layer_dirty(layer);
                self.push_event(DocumentEvent::LayersChanged);
                Change::Spans {
                    layer,
                    start,
                    inserted: count,
                    spans: removed,
                }
            }
            Change::Mask { layer, mask } => match self.swap_mask(layer, mask) {
                Some(change) => change,
                None => Change::Mask { layer, mask: None },
            },
            Change::MaskTiles { layer, tiles } => {
                let Some(mask) = self.layers.get_mut(&layer).and_then(Layer::mask_mut) else {
                    return Change::MaskTiles { layer, tiles };
                };
                let offset = mask.offset();
                let cel = mask.cel_mut();
                let previous: Vec<_> = tiles
                    .into_iter()
                    .map(|(point, tile)| {
                        let old = match tile {
                            Some(tile) => cel.set_tile(point, tile),
                            None => cel.remove_tile(point),
                        };
                        (point, old)
                    })
                    .collect();
                let points: Vec<_> = previous.iter().map(|(point, _)| *point).collect();
                self.mark_raster_tiles_dirty(offset, points);
                self.push_event(DocumentEvent::LayersChanged);
                Change::MaskTiles {
                    layer,
                    tiles: previous,
                }
            }
            Change::SpanLength { layer, index, length } => {
                let fits = self
                    .raster_mut(layer)
                    .is_some_and(|raster| index < raster.span_count());
                if !fits {
                    return Change::SpanLength { layer, index, length };
                }
                self.mark_layer_dirty(layer);
                let previous = self
                    .raster_mut(layer)
                    .and_then(|raster| raster.set_span_length(index, length))
                    .unwrap_or(length);
                self.mark_layer_dirty(layer);
                self.push_event(DocumentEvent::LayersChanged);
                self.push_event(DocumentEvent::CelChanged {
                    layer,
                    frame: self.current_frame,
                });
                Change::SpanLength {
                    layer,
                    index,
                    length: previous,
                }
            }
            Change::Layer { id, change } => self
                .change_layer(id, change.clone())
                .unwrap_or(Change::Layer { id, change }),
            Change::Place { id, place } => {
                let current = self.place_of(id);
                self.mark_layer_dirty(id);
                if let Some((parent, index)) = current
                    && let Some(children) = self.children_mut(parent)
                {
                    children.remove(index);
                }
                if let Some((parent, index)) = place
                    && let Some(children) = self.children_mut(parent)
                {
                    children.insert(index.min(children.len()), id);
                }
                self.mark_layer_dirty(id);
                self.push_event(DocumentEvent::LayersChanged);
                Change::Place { id, place: current }
            }
            Change::Created { id, layer } => {
                let previous = match layer {
                    Some(layer) => {
                        self.layers.insert(id, layer);
                        None
                    }
                    None => self.layers.remove(&id),
                };
                self.push_event(DocumentEvent::LayersChanged);
                Change::Created {
                    id,
                    layer: previous,
                }
            }
            Change::Canvas { size, offset } => self.reshape(size, offset),
            Change::FrameCount(frame_count) => {
                let previous = self.frame_count;
                self.set_frame_count(frame_count);
                Change::FrameCount(previous)
            }
            Change::Selection(selection) => {
                let previous = std::mem::replace(&mut self.selection, selection);
                self.push_event(DocumentEvent::SelectionChanged);
                Change::Selection(previous)
            }
        }
    }
}
