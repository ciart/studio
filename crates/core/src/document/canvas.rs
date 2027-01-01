use super::{Document, DocumentEvent, history::Change};
use crate::{
    layer::LayerKind,
    space::{DocumentSize, DocumentVector},
};

const MAX_SIDE: u32 = 300_000;

impl Document {
    #[must_use]
    pub(super) fn resize_canvas(&mut self, width: u32, height: u32, offset: (i32, i32)) -> Option<Vec<Change>> {
        if !(1..=MAX_SIDE).contains(&width)
            || !(1..=MAX_SIDE).contains(&height)
            || offset.0 == i32::MIN
            || offset.1 == i32::MIN
        {
            return None;
        }
        let fits = self.layers.values().all(|layer| match layer.kind() {
            LayerKind::Raster(raster) => crate::with_raster!(raster, raster => raster.spans().iter().filter_map(|span| span.cel()).all(|cel| {
                let current = cel.offset();
                current.x.checked_add(offset.0).is_some() && current.y.checked_add(offset.1).is_some()
            })),
            _ => true,
        });
        if !fits {
            return None;
        }
        Some(vec![self.reshape(DocumentSize::new(width, height), offset)])
    }

    pub(super) fn reshape(&mut self, size: DocumentSize, offset: (i32, i32)) -> Change {
        let previous = self.size;
        self.size = size;
        if offset != (0, 0) {
            for layer in self.layers.values_mut() {
                if let Some(mask) = layer.mask_mut() {
                    let current = mask.offset();
                    mask.set_offset(DocumentVector::new(
                        current.x.wrapping_add(offset.0),
                        current.y.wrapping_add(offset.1),
                    ));
                }
                let LayerKind::Raster(raster) = layer.kind_mut() else {
                    continue;
                };
                crate::with_raster!(raster, raster => {
                let mut start = 0u32;
                let starts: Vec<u32> = raster
                    .spans()
                    .iter()
                    .map(|span| {
                        let first = start;
                        start = start.saturating_add(span.length().get());
                        first
                    })
                    .collect();
                for start in starts {
                    if let Some(cel) = raster.cel_at_mut(start) {
                        let current = cel.offset();
                        cel.set_offset(DocumentVector::new(
                            current.x.wrapping_add(offset.0),
                            current.y.wrapping_add(offset.1),
                        ));
                    }
                }
                })
            }
        }
        self.mark_all_dirty();
        self.push_event(DocumentEvent::LayersChanged);
        if offset != (0, 0) {
            let shifted = self.events.iter_mut().find_map(|event| match event {
                DocumentEvent::CanvasShifted(total) => Some(total),
                _ => None,
            });
            match shifted {
                Some(total) => *total = (total.0.wrapping_add(offset.0), total.1.wrapping_add(offset.1)),
                None => self.events.push(DocumentEvent::CanvasShifted(offset)),
            }
        }
        Change::Canvas {
            size: previous,
            offset: (offset.0.wrapping_neg(), offset.1.wrapping_neg()),
        }
    }
}
