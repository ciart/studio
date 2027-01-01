use std::{
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    num::NonZeroU32,
};

use super::{ActionRecord, ActionState, CreatedCel, HistoryEntry, Key, Recorded, Snapshot};
use crate::{
    tile_store::{TileHash, TilePixels},
    document::{
        Document,
        edit::Liquify,
        revision::{
            Revision, RevisionAction, RevisionAuthor, RevisionCreated, RevisionHistory, RevisionKey, RevisionOpen,
            RevisionState,
        },
    },
    layer::{Layer, LayerId},
    operation::{ActionId, Operation, OperationKind, Participant, StrokeOperation, StrokeSample},
    stroke::StrokeBuffer,
};

pub(in crate::document) const LOCAL: Participant = Participant(u32::MAX - 1);

const VIEWER: Participant = Participant(u32::MAX - 2);

const BASE: u64 = 1 << 40;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Receive {
    Applied,
    Mismatch,
    Waiting,
}

#[derive(Default)]
pub(in crate::document) struct Stall {
    queue: VecDeque<(Operation, bool, u64)>,
    writes: BTreeSet<Key>,
    reads: BTreeSet<Key>,
    authors: BTreeSet<Participant>,
}

pub struct Backfill {
    floor: u64,
    seq: u64,
    history: RevisionHistory,
    snapshot: Snapshot,
    entries: Vec<HistoryEntry>,
    actions: BTreeMap<(Participant, ActionId), (ActionState, bool)>,
}

pub(in crate::document) struct Pending {
    pub(super) operation: Operation,
    pub(super) start: u64,
    pub(super) applied: bool,
    pub(super) saved: Option<Saved>,
    pub(super) target: Option<ActionId>,
    pub(super) starved: bool,
}

pub(in crate::document) struct Saved {
    next_action: Option<u32>,
    redo: Vec<ActionId>,
    order: usize,
    open: Option<ActionId>,
    open_state: Option<ActionState>,
    created: Option<CreatedCel>,
    merge: Option<(ActionId, LayerId)>,
    stroke: bool,
    samples: Vec<StrokeSample>,
    liquify: Option<Liquify>,
    begun: Option<OperationKind>,
}

impl Document {
    pub fn enter_room(&mut self, participant: Participant) {
        self.participant = participant;
        self.history.room = true;
    }

    pub fn has_pending(&self) -> bool {
        !self.history.pending.is_empty()
    }

    pub fn wants_history(&self) -> Option<u64> {
        self.history.starved
    }

    pub fn can_publish(&self) -> bool {
        self.history.pending.is_empty() && self.history.stall.queue.is_empty() && !self.liquifying()
    }

    pub fn is_waiting(&self) -> bool {
        !self.history.stall.queue.is_empty()
    }

    pub(in crate::document) fn confirmed_seq(&self) -> u64 {
        self.history.confirmed
    }

    pub fn receive(&mut self, operation: Operation, mine: bool, seq: u64) -> Receive {
        self.history.received = self.history.received.max(seq);
        if !self.history.stall.queue.is_empty() && self.blocked(&operation, mine) {
            if mine {
                let index = self.history.stall.queue.iter().filter(|(_, mine, _)| *mine).count();
                if self
                    .history
                    .pending
                    .get(index)
                    .is_none_or(|pending| pending.operation != operation)
                {
                    return Receive::Mismatch;
                }
            }
            self.hold(operation, mine, seq);
            return Receive::Waiting;
        }
        if mine {
            let Some(front) = self.history.pending.pop_front() else {
                return Receive::Mismatch;
            };
            if front.operation != operation {
                self.history.pending.push_front(front);
                return Receive::Mismatch;
            }
            if front.starved {
                self.history.pending.push_front(front);
                self.hold(operation, true, seq);
                return Receive::Waiting;
            }
            let end = self
                .history
                .pending
                .front()
                .map_or(self.history.next_seq, |next| next.start);
            self.stamp(front.start, end, seq, operation.author);
            if self.history.pending.is_empty() {
                self.settle();
            }
        } else if matches!(operation.kind, OperationKind::Stroke(StrokeOperation::Samples(_))) {
            self.execute(operation);
        } else if !self.confirm(operation.clone(), seq) {
            self.hold(operation, false, seq);
            return Receive::Waiting;
        }
        if self.history.stall.queue.is_empty() {
            self.history.confirmed = self.history.received;
        }
        Receive::Applied
    }

    fn blocked(&self, operation: &Operation, mine: bool) -> bool {
        let stall = &self.history.stall;
        if stall.authors.contains(&operation.author) {
            return true;
        }
        let (writes, reads) = self.operation_keys(operation, mine);
        writes
            .iter()
            .any(|key| stall.writes.contains(key) || stall.reads.contains(key))
            || reads.iter().any(|key| stall.writes.contains(key))
    }

    fn hold(&mut self, operation: Operation, mine: bool, seq: u64) {
        let (writes, reads) = self.operation_keys(&operation, mine);
        let stall = &mut self.history.stall;
        stall.writes.extend(writes);
        stall.reads.extend(reads);
        stall.authors.insert(operation.author);
        stall.queue.push_back((operation, mine, seq));
    }

    fn operation_keys(&self, operation: &Operation, mine: bool) -> (Vec<Key>, Vec<Key>) {
        let author = operation.author;
        let pending = mine
            .then(|| {
                let index = self.history.stall.queue.iter().filter(|(_, mine, _)| *mine).count();
                self.history.pending.get(index)
            })
            .flatten();
        let target = match &operation.kind {
            OperationKind::Undo | OperationKind::Redo if let Some(target) = pending.and_then(|pending| pending.target) => {
                Some(target)
            }
            OperationKind::Undo => self.undo_target(author),
            OperationKind::Redo => self.history.redo.get(&author).and_then(|redo| redo.last().copied()),
            kind => {
                let (mut writes, mut reads) = self.keys_of(author, &Recorded::Operation(kind.clone()));
                if let Some(record) = self.history.actions.get(&(author, operation.action)) {
                    for seq in &record.seqs {
                        if let Some(entry) = self.history.entries.get(seq) {
                            writes.extend(entry.keys.iter().copied());
                            reads.extend(entry.reads.iter().copied());
                        }
                    }
                }
                return (writes, reads);
            }
        };
        target.map_or_else(Default::default, |action| self.history.reach((author, action)))
    }

    fn drain(&mut self) {
        let stall = std::mem::take(&mut self.history.stall);
        for (operation, mine, seq) in stall.queue {
            self.receive(operation, mine, seq);
        }
        if self.history.stall.queue.is_empty() {
            self.history.confirmed = self.history.received;
        }
    }

    fn stamp(&mut self, from: u64, to: u64, origin: u64, author: Participant) {
        let mut touched = Vec::new();
        for (_, entry) in self.history.entries.range_mut(from..to) {
            if entry.author == author && entry.origin == 0 {
                entry.origin = origin;
                touched.push((entry.author, entry.action));
            }
        }
        for action in touched {
            if let Some(record) = self.history.actions.get_mut(&action) {
                record.first = record.first.min(origin);
            }
        }
    }

    pub fn resubmit(&mut self, operation: Operation) -> bool {
        let me = self.participant;
        let operation = Operation {
            author: me,
            ..operation
        };
        let saved = Some(self.save_point(me));
        let start = self.history.next_seq;
        let (applied, target) = match &operation.kind {
            OperationKind::Undo | OperationKind::Redo => {
                self.shared_rewrite(matches!(operation.kind, OperationKind::Undo))
            }
            kind => {
                let kind = kind.clone();
                if !self.run(me, operation.action, &kind, false, true) {
                    return false;
                }
                (true, None)
            }
        };
        self.history.pending.push_back(Pending {
            operation: operation.clone(),
            start,
            applied,
            saved,
            target,
            starved: false,
        });
        self.outbox.push(operation);
        true
    }

    fn shared_rewrite(&mut self, undo: bool) -> (bool, Option<ActionId>) {
        let me = self.participant;
        let target = if undo {
            self.undo_target(me)
        } else {
            self.history.redo.get(&me).and_then(|redo| redo.last().copied())
        };
        let applied = if undo { self.undo(me) } else { self.redo(me) };
        (applied, target.filter(|_| applied))
    }

    pub(super) fn save_point(&self, author: Participant) -> Saved {
        Saved {
            next_action: self.history.next_action.get(&author).copied(),
            redo: self.history.redo.get(&author).cloned().unwrap_or_default(),
            order: self.history.order.get(&author).map_or(0, Vec::len),
            open: self.history.open.get(&author).copied(),
            open_state: self
                .history
                .open
                .get(&author)
                .and_then(|action| self.history.actions.get(&(author, *action)))
                .map(|record| record.state),
            created: self.history.created.get(&author).cloned(),
            merge: self.history.merge,
            stroke: self.strokes.contains_key(&author),
            samples: self.history.samples.get(&author).cloned().unwrap_or_default(),
            liquify: self.liquify_state(author),
            begun: self.history.begun.get(&author).cloned(),
        }
    }

    pub(super) fn request_rewrite(&mut self, kind: OperationKind) -> bool {
        let me = self.participant;
        let undo = match kind {
            OperationKind::Undo => true,
            OperationKind::Redo => false,
            _ => return false,
        };
        let first = |document: &Self, author: Participant, action: Option<ActionId>| {
            action.and_then(|action| document.history.actions.get(&(author, action))?.seqs.first().copied())
        };
        let top = |document: &Self, author: Participant| {
            document.history.redo.get(&author).and_then(|redo| redo.last().copied())
        };
        let (local, shared) = if undo {
            (self.undo_target(LOCAL), self.undo_target(me))
        } else {
            (top(self, LOCAL), top(self, me))
        };
        let local_first = first(self, LOCAL, local);
        let shared_first = first(self, me, shared).or_else(|| shared.map(|_| 0));
        let prefer_local = match (local_first, shared_first) {
            (Some(local), Some(shared)) => {
                if undo {
                    local > shared
                } else {
                    local < shared
                }
            }
            (Some(_), None) => true,
            _ => false,
        };
        if prefer_local {
            let linked = local.and_then(|local| self.history.links.get(&local).copied());
            if linked.is_none() || linked != shared {
                return if undo { self.undo(LOCAL) } else { self.redo(LOCAL) };
            }
        }
        let Some(target) = shared else {
            return false;
        };
        if self.strokes.contains_key(&me) || self.liquify_active(me) {
            return false;
        }
        let saved = Some(self.save_point(me));
        let start = self.history.next_seq;
        let starved = self.history.starved;
        let (applied, _) = self.shared_rewrite(undo);
        if !applied {
            if self.history.starved != starved {
                self.history.retry = Some(kind);
            }
            return false;
        }
        loop {
            let local = if undo { self.undo_target(LOCAL) } else { top(self, LOCAL) };
            if local.and_then(|local| self.history.links.get(&local)) != Some(&target) {
                break;
            }
            let done = if undo { self.undo(LOCAL) } else { self.redo(LOCAL) };
            if !done {
                break;
            }
        }
        let operation = Operation {
            author: me,
            action: ActionId::default(),
            kind,
        };
        self.history.pending.push_back(Pending {
            operation: operation.clone(),
            start,
            applied: true,
            saved,
            target: Some(target),
            starved: false,
        });
        self.outbox.push(operation);
        true
    }

    fn execute(&mut self, operation: Operation) -> bool {
        let Operation { author, action, kind } = operation;
        match kind {
            OperationKind::Undo => self.undo(author),
            OperationKind::Redo => self.redo(author),
            kind => self.run(author, action, &kind, false, false),
        }
    }

    fn confirm(&mut self, operation: Operation, seq: u64) -> bool {
        let tail: Vec<Pending> = self.history.pending.drain(..).collect();
        self.history.frozen = true;
        self.withdraw(&tail);
        let earlier = self.history.starved.take();
        let start = self.history.next_seq;
        let author = operation.author;
        self.execute(operation);
        let starved = self.history.starved.take();
        self.stamp(start, self.history.next_seq, seq, author);
        self.history.starved = earlier;
        for pending in tail {
            self.reperform(pending);
        }
        self.history.frozen = false;
        match starved {
            Some(needed) => {
                self.history.starve(needed);
                false
            }
            None => true,
        }
    }

    fn refresh(&mut self) {
        let tail: Vec<Pending> = self.history.pending.drain(..).collect();
        if tail.is_empty() {
            return;
        }
        self.history.frozen = true;
        self.withdraw(&tail);
        for pending in tail {
            self.reperform(pending);
        }
        self.history.frozen = false;
    }

    fn withdraw(&mut self, tail: &[Pending]) {
        for pending in tail.iter().rev() {
            self.withdraw_one(pending);
        }
    }

    fn withdraw_one(&mut self, first: &Pending) {
        let me = self.participant;
        let Some(saved) = &first.saved else {
            return;
        };
        if first.applied
            && let Some(target) = first.target
        {
            match first.operation.kind {
                OperationKind::Undo => {
                    self.rewrite((me, target), ActionState::Done);
                }
                OperationKind::Redo => {
                    self.rewrite((me, target), ActionState::Undone);
                }
                _ => {}
            }
        }
        let seqs: Vec<u64> = self
            .history
            .entries
            .range(first.start..)
            .filter(|(_, entry)| entry.author == me)
            .map(|(seq, _)| *seq)
            .collect();
        for seq in seqs.iter().rev() {
            if self.history.entries[seq].applied {
                self.swap_entry(*seq, true);
            }
        }
        let removed: BTreeSet<u64> = seqs.iter().copied().collect();
        let mut touched = BTreeSet::new();
        for seq in &seqs {
            if let Some(entry) = self.history.entries.remove(seq) {
                touched.insert(entry.action);
            }
        }
        for map in [&mut self.history.keys, &mut self.history.readers] {
            for list in map.values_mut() {
                let from = list.partition_point(|seq| *seq < first.start);
                if from < list.len() {
                    let kept: Vec<u64> = list[from..]
                        .iter()
                        .copied()
                        .filter(|seq| !removed.contains(seq))
                        .collect();
                    list.truncate(from);
                    list.extend(kept);
                }
            }
        }
        for action in touched {
            let empty = self.history.actions.get_mut(&(me, action)).is_some_and(|record| {
                record.seqs.retain(|seq| !removed.contains(seq));
                record.seqs.is_empty() && record.first == u64::MAX
            });
            if empty {
                self.history.actions.remove(&(me, action));
            }
        }
        match saved.next_action {
            Some(next) => self.history.next_action.insert(me, next),
            None => self.history.next_action.remove(&me),
        };
        for action in &saved.redo {
            if let Some(record) = self.history.actions.get_mut(&(me, *action))
                && record.state == ActionState::Gone
            {
                record.state = ActionState::Undone;
            }
        }
        self.history
            .gone
            .retain(|(author, action)| *author != me || !saved.redo.contains(action));
        if saved.redo.is_empty() {
            self.history.redo.remove(&me);
        } else {
            self.history.redo.insert(me, saved.redo.clone());
        }
        if let Some(order) = self.history.order.get_mut(&me) {
            order.truncate(saved.order);
        }
        match saved.open {
            Some(open) => self.history.open.insert(me, open),
            None => self.history.open.remove(&me),
        };
        if let (Some(open), Some(state)) = (saved.open, saved.open_state)
            && let Some(record) = self.history.actions.get_mut(&(me, open))
        {
            record.state = state;
        }
        match saved.created.clone() {
            Some(created) => self.history.created.insert(me, created),
            None => self.history.created.remove(&me),
        };
        self.history.merge = saved.merge;
        match saved.begun.clone() {
            Some(begun) => self.history.begun.insert(me, begun),
            None => self.history.begun.remove(&me),
        };
        self.restore_liquify(me, saved.liquify.clone());
        match saved.open.filter(|_| saved.stroke) {
            Some(open) => self.reopen_stroke(me, open, saved.samples.clone()),
            None => {
                self.cancel_stroke(me);
                if saved.samples.is_empty() {
                    self.history.samples.remove(&me);
                } else {
                    self.history.samples.insert(me, saved.samples.clone());
                }
            }
        }
    }

    pub(in crate::document) fn begin_of(&self, author: Participant, action: ActionId) -> Option<OperationKind> {
        let recorded = self
            .history
            .actions
            .get(&(author, action))
            .and_then(|record| record.seqs.first())
            .and_then(|seq| self.history.entries.get(seq))
            .map(|entry| &entry.recorded);
        match recorded {
            Some(Recorded::Operation(kind @ OperationKind::Stroke(StrokeOperation::Begin { .. }))) => Some(kind.clone()),
            _ if self.history.open.get(&author) == Some(&action) => self.history.begun.get(&author).cloned(),
            _ => None,
        }
    }

    pub(in crate::document) fn open_stroke(
        &mut self,
        author: Participant,
        begin: &OperationKind,
        samples: &[StrokeSample],
    ) -> bool {
        let OperationKind::Stroke(StrokeOperation::Begin {
            layer,
            frame,
            brush,
            color,
            opacity,
            selection,
            mask,
            symmetry,
        }) = begin
        else {
            return false;
        };
        let offset = if *mask {
            self.layers.get(layer).and_then(Layer::mask).map(|mask| mask.offset())
        } else {
            self.cel_vector(*layer, *frame)
        };
        let Some(offset) = offset else {
            return false;
        };
        self.cancel_stroke(author);
        let buffer = StrokeBuffer::new(
            *layer,
            if *mask { 0 } else { *frame },
            offset,
            *color,
            *opacity,
            *brush,
            selection.clone(),
        );
        let buffer = buffer.with_symmetry(self.bounded_symmetry(*symmetry));
        self.strokes.insert(author, if *mask { buffer.on_mask() } else { buffer });
        self.add_stroke_samples(author, samples);
        true
    }

    fn reopen_stroke(&mut self, author: Participant, action: ActionId, samples: Vec<StrokeSample>) {
        let Some(begin) = self.begin_of(author, action) else {
            return self.drop_stroke(author);
        };
        if !self.open_stroke(author, &begin, &samples) {
            return self.drop_stroke(author);
        }
        self.history.samples.insert(author, samples);
    }

    fn drop_stroke(&mut self, author: Participant) {
        self.cancel_stroke(author);
        self.history.open.remove(&author);
        self.history.samples.remove(&author);
    }

    fn reperform(&mut self, mut pending: Pending) {
        let me = self.participant;
        let action = pending.operation.action;
        pending.saved = Some(self.save_point(me));
        pending.start = self.history.next_seq;
        pending.target = None;
        pending.starved = false;
        match &pending.operation.kind {
            OperationKind::Undo | OperationKind::Redo => {
                let undo = matches!(pending.operation.kind, OperationKind::Undo);
                let earlier = self.history.starved.take();
                (pending.applied, pending.target) = self.shared_rewrite(undo);
                pending.starved = self.history.starved.is_some();
                if let Some(needed) = earlier {
                    self.history.starve(needed);
                }
            }
            kind => {
                let kind = kind.clone();
                pending.applied = self.run(me, action, &kind, false, true);
                if !pending.applied {
                    let next = self.history.next_action.entry(me).or_insert(1);
                    *next = (*next).max(action.0 + 1);
                }
            }
        }
        self.history.pending.push_back(pending);
    }

    fn settle(&mut self) {
        for (author, action) in std::mem::take(&mut self.history.gone) {
            if self
                .history
                .actions
                .get(&(author, action))
                .is_some_and(|record| record.state == ActionState::Gone)
            {
                self.history.release((author, action));
            }
        }
        self.history.trim();
    }
}

impl Document {
    pub(in crate::document) fn export_history(&self) -> RevisionHistory {
        if !self.history.room {
            return RevisionHistory::default();
        }
        let mut authors: BTreeSet<Participant> = self.history.order.keys().copied().collect();
        authors.extend(self.history.next_action.keys().copied());
        authors.extend(self.history.open.keys().copied());
        authors.remove(&LOCAL);
        let authors = authors
            .into_iter()
            .map(|author| RevisionAuthor {
                participant: author.0,
                next_action: self.history.next_action.get(&author).copied().unwrap_or(1),
                actions: self
                    .history
                    .order
                    .get(&author)
                    .into_iter()
                    .flatten()
                    .filter_map(|id| {
                        let record = self.history.actions.get(&(author, *id))?;
                        (record.first != u64::MAX).then(|| RevisionAction {
                            id: id.0,
                            first: record.first,
                            state: match record.state {
                                ActionState::Done => RevisionState::Done,
                                ActionState::Undone => RevisionState::Undone,
                                ActionState::Gone => RevisionState::Gone,
                                ActionState::Cancelled => RevisionState::Cancelled,
                            },
                            keys: self.action_keys(record),
                        })
                    })
                    .collect(),
                redo: self
                    .history
                    .redo
                    .get(&author)
                    .into_iter()
                    .flatten()
                    .map(|id| id.0)
                    .collect(),
                open: self.history.open.get(&author).map(|action| RevisionOpen {
                    action: action.0,
                    begin: self
                        .strokes
                        .contains_key(&author)
                        .then(|| self.begin_of(author, *action))
                        .flatten(),
                    samples: self.history.samples.get(&author).cloned().unwrap_or_default(),
                    created: self.history.created.get(&author).map(|created| RevisionCreated {
                        layer: created.layer.0,
                        frame: created.frame,
                        start: created.start as u32,
                        inserted: created.inserted as u32,
                        lengths: created.lengths.iter().map(|length| length.get()).collect(),
                    }),
                }),
            })
            .collect();
        RevisionHistory { authors }
    }

    fn action_keys(&self, record: &ActionRecord) -> Vec<RevisionKey> {
        let mut keys: BTreeSet<Key> = record.keys.iter().copied().collect();
        for seq in &record.seqs {
            if let Some(entry) = self.history.entries.get(seq) {
                keys.extend(entry.keys.iter().copied());
            }
        }
        keys.into_iter()
            .filter_map(|key| match key {
                Key::Document => Some(RevisionKey::Document),
                Key::Selection => None,
                Key::Place(id) => Some(RevisionKey::Place(id.0)),
                Key::Children(id) => Some(RevisionKey::Children(id.map(|id| id.0))),
                Key::Content(id) => Some(RevisionKey::Content(id.0)),
            })
            .collect()
    }

    pub(in crate::document) fn import_history(&mut self, history: &RevisionHistory, seq: u64) {
        self.history.floor = seq;
        self.history.confirmed = seq;
        self.history.next_seq = BASE;
        self.history.lowest = BASE;
        for author in &history.authors {
            let participant = Participant(author.participant);
            self.history.next_action.insert(participant, author.next_action);
            let order = self.history.order.entry(participant).or_default();
            for action in &author.actions {
                order.push(ActionId(action.id));
                self.history.actions.insert(
                    (participant, ActionId(action.id)),
                    ActionRecord {
                        seqs: Vec::new(),
                        state: match action.state {
                            RevisionState::Done => ActionState::Done,
                            RevisionState::Undone => ActionState::Undone,
                            RevisionState::Gone => ActionState::Gone,
                            RevisionState::Cancelled => ActionState::Cancelled,
                        },
                        held: false,
                        first: action.first,
                        keys: action.keys.iter().map(|key| match *key {
                            RevisionKey::Document => Key::Document,
                            RevisionKey::Place(id) => Key::Place(LayerId(id)),
                            RevisionKey::Children(id) => Key::Children(id.map(LayerId)),
                            RevisionKey::Content(id) => Key::Content(LayerId(id)),
                        }).collect(),
                    },
                );
            }
            if !author.redo.is_empty() {
                self.history
                    .redo
                    .insert(participant, author.redo.iter().map(|id| ActionId(*id)).collect());
            }
            if let Some(open) = &author.open {
                self.history.open.insert(participant, ActionId(open.action));
                if let Some(begin) = &open.begin {
                    self.history.begun.insert(participant, begin.clone());
                    if self.open_stroke(participant, begin, &open.samples) {
                        self.history.samples.insert(participant, open.samples.clone());
                    }
                }
                if let Some(created) = &open.created {
                    self.history.created.insert(
                        participant,
                        CreatedCel {
                            layer: LayerId(created.layer),
                            frame: created.frame,
                            start: created.start as usize,
                            inserted: created.inserted as usize,
                            lengths: created.lengths.iter().filter_map(|length| NonZeroU32::new(*length)).collect(),
                        },
                    );
                }
            }
        }
    }

    pub fn accepts_revision(&self, revision: &Revision) -> bool {
        self.accepts(&revision.history)
    }

    fn accepts(&self, history: &RevisionHistory) -> bool {
        history.authors.iter().all(|author| {
            author.actions.iter().all(|action| {
                self.history
                    .actions
                    .get(&(Participant(author.participant), ActionId(action.id)))
                    .is_some_and(|record| record.state.is_applied() == action.state.is_applied())
            })
        })
    }

    pub fn history_floor(&self) -> u64 {
        self.history.floor
    }

    pub fn load_history(
        &mut self,
        revision: &Revision,
        tiles: &HashMap<TileHash, TilePixels>,
        operations: &[(u64, Operation)],
    ) -> Result<(), u64> {
        if !self.accepts_revision(revision) {
            return Err(revision.seq.saturating_sub(1));
        }
        let backfill = Self::backfill(revision, tiles, operations, self.history.floor)?;
        self.install_history(backfill)
    }

    pub fn backfill(
        revision: &Revision,
        tiles: &HashMap<TileHash, TilePixels>,
        operations: &[(u64, Operation)],
        floor: u64,
    ) -> Result<Backfill, u64> {
        let earlier = revision.seq.saturating_sub(1);
        let mut scratch = Self::from_revision(revision, tiles, VIEWER).ok_or(earlier)?;
        for (hash, pixels) in tiles {
            scratch.tile_store.insert(*hash, pixels.clone());
        }
        scratch.enter_room(VIEWER);
        let snapshot = Snapshot::capture(&scratch, scratch.history.next_seq);
        if revision.seq < floor {
            for (seq, operation) in operations {
                if *seq <= revision.seq || *seq > floor {
                    continue;
                }
                scratch.receive(operation.clone(), false, *seq);
            }
            if scratch.is_waiting() || scratch.history.starved.is_some() {
                return Err(scratch.history.starved.unwrap_or(earlier).min(earlier));
            }
        }
        let actions = scratch
            .history
            .actions
            .iter()
            .map(|(action, record)| (*action, (record.state, record.held)))
            .collect();
        Ok(Backfill {
            floor,
            seq: revision.seq,
            history: revision.history.clone(),
            snapshot,
            entries: std::mem::take(&mut scratch.history.entries).into_values().collect(),
            actions,
        })
    }

    pub fn install_history(&mut self, backfill: Backfill) -> Result<(), u64> {
        let Backfill {
            floor,
            seq: revision,
            history,
            mut snapshot,
            entries,
            actions,
        } = backfill;
        let earlier = revision.saturating_sub(1);
        if floor != self.history.floor {
            return Err(self.history.starved.unwrap_or(earlier));
        }
        if !self.accepts(&history) {
            return Err(earlier);
        }
        if revision >= floor {
            let later = |entry: &HistoryEntry| entry.author != LOCAL && (entry.origin == 0 || entry.origin > revision);
            let position = self
                .history
                .entries
                .iter()
                .find(|(_, entry)| later(entry))
                .map_or(self.history.next_seq, |(seq, _)| *seq);
            if self
                .history
                .entries
                .range(position..)
                .any(|(_, entry)| entry.author != LOCAL && !later(entry))
            {
                return Err(earlier);
            }
            snapshot.seq = position;
            if let Some(archive) = self.history.archive.as_mut() {
                archive.add(snapshot);
            }
            self.history.starved = None;
            self.refresh();
            self.drain();
            self.retry();
            return Ok(());
        }
        let count = entries.len() as u64;
        let base = self.history.lowest - count;
        let mut added: BTreeMap<(Participant, ActionId), Vec<u64>> = BTreeMap::new();
        for (index, entry) in entries.into_iter().enumerate() {
            let seq = base + index as u64;
            self.history.index(seq, &entry.keys, &entry.reads);
            let action = (entry.author, entry.action);
            added.entry(action).or_default().push(seq);
            let origin = entry.origin;
            let state = actions.get(&action).map_or(ActionState::Done, |(state, _)| *state);
            let record = self.history.actions.entry(action).or_insert_with(|| ActionRecord {
                seqs: Vec::new(),
                state,
                held: false,
                first: u64::MAX,
                keys: Vec::new(),
            });
            if origin != 0 {
                record.first = record.first.min(origin);
            }
            self.history.entries.insert(seq, entry);
        }
        for (action, seqs) in added {
            let Some(record) = self.history.actions.get_mut(&action) else {
                continue;
            };
            let whole = record.seqs.is_empty();
            let existing = std::mem::replace(&mut record.seqs, seqs);
            record.seqs.extend(existing);
            record.held = whole && actions.get(&action).is_some_and(|(_, held)| *held);
            if !record.held {
                for seq in record.seqs.clone() {
                    if seq < self.history.lowest
                        && let Some(entry) = self.history.entries.get_mut(&seq)
                    {
                        entry.changes = Vec::new();
                    }
                }
            }
        }
        self.history.lowest = base;
        self.history.floor = revision;
        snapshot.seq = base;
        if let Some(archive) = self.history.archive.as_mut() {
            archive.add(snapshot);
        }
        self.history.starved = None;
        self.refresh();
        self.drain();
        self.retry();
        Ok(())
    }

    fn retry(&mut self) {
        if self.history.starved.is_none()
            && let Some(kind) = self.history.retry.take()
        {
            self.request_rewrite(kind);
        }
    }
}
