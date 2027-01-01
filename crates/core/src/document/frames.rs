use std::num::NonZeroU32;

use super::{Document, DocumentEvent, history::Change};
use crate::{
    layer::{LayerId, LayerKind, raster::{AnyRaster, AnySpans}},
};

struct SpanInfo {
    length: NonZeroU32,
    filled: bool,
}

impl SpanInfo {
    fn length(&self) -> NonZeroU32 {
        self.length
    }

    fn cel(&self) -> Option<()> {
        self.filled.then_some(())
    }
}

struct SpanList(Vec<SpanInfo>);

impl SpanList {
    fn spans(&self) -> &[SpanInfo] {
        &self.0
    }

    fn span_at(&self, frame: u32) -> Option<(usize, u32)> {
        let mut start = 0u32;
        for (index, span) in self.0.iter().enumerate() {
            let end = start.saturating_add(span.length.get());
            if frame < end {
                return Some((index, start));
            }
            start = end;
        }
        None
    }
}

impl Document {
    pub(super) fn raster_ids(&self) -> Vec<LayerId> {
        let mut ids: Vec<LayerId> = self
            .layers
            .iter()
            .filter(|(_, layer)| matches!(layer.kind(), LayerKind::Raster(_)))
            .map(|(id, _)| *id)
            .collect();
        ids.sort_unstable();
        ids
    }

    fn spans_mut(&mut self, id: LayerId) -> Option<&mut AnyRaster> {
        match self.layers.get_mut(&id)?.kind_mut() {
            LayerKind::Raster(raster) => Some(raster),
            _ => None,
        }
    }

    fn spans_ref(&self, id: LayerId) -> Option<SpanList> {
        match self.layers.get(&id)?.kind() {
            LayerKind::Raster(raster) => Some(SpanList(
                raster
                    .span_lengths()
                    .into_iter()
                    .map(|(length, filled)| SpanInfo { length, filled })
                    .collect(),
            )),
            _ => None,
        }
    }

    fn set_length(&mut self, id: LayerId, index: usize, length: NonZeroU32) -> Option<Change> {
        let previous = self.spans_mut(id)?.set_span_length(index, length)?;
        Some(Change::SpanLength {
            layer: id,
            index,
            length: previous,
        })
    }

    fn splice(&mut self, id: LayerId, start: usize, count: usize, lengths: Vec<NonZeroU32>) -> Option<Change> {
        let raster = self.spans_mut(id)?;
        if start + count > raster.span_count() {
            return None;
        }
        let inserted = lengths.len();
        let spans = AnySpans::blank(raster.depth(), lengths);
        let removed = raster.splice(start, count, spans).ok()?;
        Some(Change::Spans {
            layer: id,
            start,
            inserted,
            spans: removed,
        })
    }

    pub fn cel_editable(&self, layer: LayerId, frame: u32) -> bool {
        frame < self.frame_count
            && self
                .layers
                .get(&layer)
                .is_some_and(|layer| !layer.is_locked() && matches!(layer.kind(), LayerKind::Raster(_)))
            && self.is_attached(layer)
    }

    pub fn cel_span(&self, layer: LayerId, frame: u32) -> Option<(u32, NonZeroU32, bool)> {
        let raster = self.spans_ref(layer)?;
        let (index, start) = raster.span_at(frame)?;
        let span = &raster.spans()[index];
        Some((start, span.length(), span.cel().is_some()))
    }

    pub fn cel_length_limit(&self, layer: LayerId, frame: u32) -> Option<u32> {
        let raster = self.spans_ref(layer)?;
        let (index, start) = raster.span_at(frame)?;
        raster.spans()[index].cel()?;
        let mut end = start.saturating_add(raster.spans()[index].length().get());
        let mut limit = self.frame_count;
        for span in &raster.spans()[index + 1..] {
            if span.cel().is_some() {
                limit = limit.min(end);
                break;
            }
            end = end.saturating_add(span.length().get());
        }
        Some(limit.saturating_sub(start))
    }

    #[must_use]
    pub(super) fn insert_frame(&mut self, at: u32) -> Option<Vec<Change>> {
        if at > self.frame_count || self.frame_count == u32::MAX {
            return None;
        }
        let mut changes = Vec::new();
        for id in self.raster_ids() {
            let Some(raster) = self.spans_ref(id) else {
                continue;
            };
            let Some((index, start)) = raster.span_at(at) else {
                continue;
            };
            let length = raster.spans()[index].length();
            self.mark_layer_dirty(id);
            if start == at {
                changes.extend(self.splice(id, index, 0, vec![NonZeroU32::MIN]));
            } else if let Some(longer) = length.checked_add(1) {
                changes.extend(self.set_length(id, index, longer));
            }
            self.mark_layer_dirty(id);
        }
        let previous = self.frame_count;
        self.set_frame_count(previous + 1);
        changes.push(Change::FrameCount(previous));
        self.push_event(DocumentEvent::LayersChanged);
        Some(changes)
    }

    #[must_use]
    pub(super) fn remove_frame(&mut self, at: u32) -> Option<Vec<Change>> {
        if self.frame_count <= 1 || at >= self.frame_count {
            return None;
        }
        let mut changes = Vec::new();
        for id in self.raster_ids() {
            let Some(raster) = self.spans_ref(id) else {
                continue;
            };
            let Some((index, _)) = raster.span_at(at) else {
                continue;
            };
            let length = raster.spans()[index].length();
            self.mark_layer_dirty(id);
            let change = match NonZeroU32::new(length.get() - 1) {
                Some(shorter) => self.set_length(id, index, shorter),
                None => self.splice(id, index, 1, Vec::new()),
            };
            changes.extend(change);
            self.mark_layer_dirty(id);
        }
        let previous = self.frame_count;
        self.set_frame_count(previous - 1);
        changes.push(Change::FrameCount(previous));
        self.push_event(DocumentEvent::LayersChanged);
        Some(changes)
    }

    #[must_use]
    pub(super) fn new_cel(&mut self, layer: LayerId, frame: u32) -> Option<Vec<Change>> {
        if !self.cel_editable(layer, frame) || self.cel_vector(layer, frame).is_some() {
            return None;
        }
        let change = self.ensure_cel(layer, frame)?;
        self.push_event(DocumentEvent::CelChanged { layer, frame });
        Some(vec![change])
    }

    #[must_use]
    pub(super) fn delete_cel(&mut self, layer: LayerId, frame: u32) -> Option<Vec<Change>> {
        if !self.cel_editable(layer, frame) {
            return None;
        }
        let raster = self.spans_ref(layer)?;
        let (index, _) = raster.span_at(frame)?;
        let span = &raster.spans()[index];
        span.cel()?;
        let length = span.length();
        self.mark_layer_dirty(layer);
        let change = self.splice(layer, index, 1, vec![length])?;
        self.mark_layer_dirty(layer);
        self.push_event(DocumentEvent::LayersChanged);
        self.push_event(DocumentEvent::CelChanged { layer, frame });
        Some(vec![change])
    }

    #[must_use]
    pub(super) fn set_cel_length(&mut self, layer: LayerId, frame: u32, length: NonZeroU32) -> Option<Vec<Change>> {
        if !self.cel_editable(layer, frame) {
            return None;
        }
        let raster = self.spans_ref(layer)?;
        let (index, start) = raster.span_at(frame)?;
        let span = &raster.spans()[index];
        span.cel()?;
        let old = span.length();
        if length == old || start.checked_add(length.get())? > self.frame_count {
            return None;
        }
        let count = raster.spans().len();
        let next = raster.spans().get(index + 1).map(|span| (span.length(), span.cel().is_some()));
        let mut changes = Vec::new();
        self.mark_layer_dirty(layer);
        if length < old {
            let freed = NonZeroU32::new(old.get() - length.get())?;
            match next {
                Some((next_length, false)) => {
                    changes.push(self.set_length(layer, index + 1, next_length.checked_add(freed.get())?)?)
                }
                Some((_, true)) => changes.push(self.splice(layer, index + 1, 0, vec![freed])?),
                None => {}
            }
        } else {
            let mut remaining = length.get() - old.get();
            let mut end = index + 1;
            let mut partial = None;
            while remaining > 0 && end < count {
                let list = self.spans_ref(layer)?;
                let span = &list.spans()[end];
                if span.cel().is_some() {
                    return None;
                }
                let span_length = span.length().get();
                if span_length <= remaining {
                    remaining -= span_length;
                    end += 1;
                } else {
                    partial = Some(NonZeroU32::new(span_length - remaining)?);
                    remaining = 0;
                }
            }
            if let Some(shorter) = partial {
                changes.push(self.set_length(layer, end, shorter)?);
            }
            if end > index + 1 {
                changes.push(self.splice(layer, index + 1, end - index - 1, Vec::new())?);
            }
        }
        changes.push(self.set_length(layer, index, length)?);
        self.mark_layer_dirty(layer);
        self.push_event(DocumentEvent::LayersChanged);
        Some(changes)
    }
}
