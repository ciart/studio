use super::{Document, DocumentEvent, history::Change};
use crate::{
    layer::{
        Layer, LayerId, LayerKind, LayerMask,
        mask::MaskBlock,
        raster::{RASTER_TILE_PIXEL_COUNT, RASTER_TILE_SIZE, RasterTile},
    },
    pixel::{Bgra8, Bgra16, Color, Depth},
    space::TileGridPoint,
};

impl Document {
    fn mask_target(&self, id: LayerId) -> Option<&Layer> {
        if !self.is_attached(id) {
            return None;
        }
        self.layers.get(&id).filter(|layer| !layer.is_locked())
    }

    #[must_use]
    pub(super) fn swap_mask(&mut self, id: LayerId, mask: Option<LayerMask>) -> Option<Change> {
        self.mark_layer_dirty(id);
        let previous = self.layers.get_mut(&id)?.replace_mask(mask);
        self.mark_layer_dirty(id);
        self.push_event(DocumentEvent::LayersChanged);
        Some(Change::Mask { layer: id, mask: previous })
    }

    #[must_use]
    pub(super) fn add_mask(&mut self, id: LayerId) -> Option<Vec<Change>> {
        if self.mask_target(id)?.mask().is_some() {
            return None;
        }
        self.swap_mask(id, Some(LayerMask::new(255))).map(|change| vec![change])
    }

    #[must_use]
    pub(super) fn remove_mask(&mut self, id: LayerId) -> Option<Vec<Change>> {
        self.mask_target(id)?.mask()?;
        self.swap_mask(id, None).map(|change| vec![change])
    }

    #[must_use]
    pub(super) fn apply_mask(&mut self, id: LayerId) -> Option<Vec<Change>> {
        match self.depth() {
            Depth::Eight => self.apply_mask_as::<Bgra8>(id),
            Depth::Sixteen => self.apply_mask_as::<Bgra16>(id),
        }
    }

    fn apply_mask_as<P: Color>(&mut self, id: LayerId) -> Option<Vec<Change>> {
        let layer = self.mask_target(id)?;
        let mask = layer.active_mask()?;
        let LayerKind::Raster(raster) = layer.kind() else {
            return None;
        };
        let raster = P::raster(raster)?;
        let size = RASTER_TILE_SIZE as i32;
        let mut baked = Vec::new();
        let mut start = 0u32;
        for span in raster.spans() {
            if let Some(cel) = span.cel() {
                let offset = cel.offset();
                let mut result = cel.duplicate();
                let points: Vec<TileGridPoint> = cel.tile_points().collect();
                for point in points {
                    let mut block: MaskBlock = [0; RASTER_TILE_PIXEL_COUNT];
                    mask.block((point.x * size + offset.x, point.y * size + offset.y), &mut block);
                    if block.iter().all(|value| *value == 255) {
                        continue;
                    }
                    let pixels = result.pixels_mut(point);
                    for (pixel, value) in pixels.iter_mut().zip(block.iter()) {
                        *pixel = pixel.scale_alpha(*value);
                        if pixel.is_transparent() {
                            *pixel = P::TRANSPARENT;
                        }
                    }
                    if matches!(result.tile(point), Some(RasterTile::Pixels(_))) {
                        result.purge_tile(point);
                    }
                }
                baked.push((start, result));
            }
            start = start.saturating_add(span.length().get());
        }
        let mut changes = Vec::new();
        for (frame, cel) in baked {
            let Some(LayerKind::Raster(raster)) = self.layers.get_mut(&id).map(Layer::kind_mut) else {
                return None;
            };
            let target = P::raster_mut(raster)?.cel_at_mut(frame)?;
            let previous = std::mem::replace(target, cel);
            changes.push(Change::Cel {
                layer: id,
                frame,
                cel: P::wrap_cel(previous),
            });
            self.push_event(DocumentEvent::CelChanged { layer: id, frame });
        }
        changes.push(self.swap_mask(id, None)?);
        Some(changes)
    }
}
