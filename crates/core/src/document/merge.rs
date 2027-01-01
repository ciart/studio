use std::{
    collections::{BTreeSet, HashMap},
    num::NonZeroU32,
    sync::Arc,
};

use super::{Document, DocumentEvent, history::Change};
use crate::{
    layer::{
        Group, Layer, LayerId, LayerKind,
        blend::BlendMode,
        effects::LayerEffects,
        raster::{AnyRaster, AnySpans, RASTER_TILE_SIZE, Raster, RasterCel, RasterSpan, RasterTile},
    },
    operation::{LayerChange, Participant},
    pixel::{Color, Pixel},
    projection::{Compositor, PROJECTION_TILE_PIXEL_COUNT, PROJECTION_TILE_SIZE},
    space::{ProjectionTilePoint, TileGridPoint},
};

impl Document {
    pub(super) fn subtree(&self, id: LayerId) -> Vec<LayerId> {
        let mut order = Vec::new();
        let mut stack = vec![id];
        while let Some(id) = stack.pop() {
            let Some(layer) = self.layers.get(&id) else {
                continue;
            };
            order.push(id);
            if let LayerKind::Group(group) = layer.kind() {
                stack.extend(group.children().iter().rev());
            }
        }
        order
    }

    pub fn merge_down_target(&self, layer: LayerId) -> Option<LayerId> {
        let siblings = self.children(self.parent(layer)?)?;
        let index = siblings.iter().position(|child| *child == layer)?;
        let below = *siblings.get(index.checked_sub(1)?)?;
        let upper = self.layers.get(&layer)?;
        let lower = self.layers.get(&below)?;
        let is_valid = self.is_attached(layer)
            && upper.is_visible()
            && lower.is_visible()
            && !upper.is_locked()
            && !lower.is_locked()
            && matches!(lower.kind(), LayerKind::Raster(_))
            && !matches!(upper.kind(), LayerKind::Group(_))
            && !(lower.is_clipped() && !upper.is_clipped());
        is_valid.then_some(below)
    }

    pub fn can_merge_group(&self, group: LayerId) -> bool {
        self.is_attached(group)
            && self
                .layers
                .get(&group)
                .is_some_and(|layer| !layer.is_locked() && matches!(layer.kind(), LayerKind::Group(_)))
    }

    pub fn visible_layers(&self, group: LayerId) -> Vec<LayerId> {
        self.subtree(group)
            .into_iter()
            .filter(|id| self.layers.get(id).is_some_and(Layer::is_visible))
            .collect()
    }

    #[must_use]
    pub(super) fn duplicate_layer(
        &mut self,
        author: Participant,
        source: LayerId,
        id: LayerId,
        name: &str,
    ) -> Option<Vec<Change>> {
        if id.participant() != author.0 || !self.is_attached(source) {
            return None;
        }
        let parent = self.parent(source)?;
        let order = self.subtree(source);
        let ids: Vec<LayerId> = (0..order.len())
            .map(|index| {
                let sequence = id.sequence().checked_add(u32::try_from(index).ok()?)?;
                Some(LayerId::new(author.0, sequence))
            })
            .collect::<Option<_>>()?;
        if ids.iter().any(|id| self.layers.contains_key(id)) {
            return None;
        }
        let map: HashMap<LayerId, LayerId> = order.iter().copied().zip(ids.iter().copied()).collect();
        let mut copies: Vec<(LayerId, Layer)> = order
            .iter()
            .map(|old| (map[old], copy_layer(&self.layers[old], &map)))
            .collect();
        let (top, mut layer) = copies.remove(0);
        layer.set_name(name.to_string());
        let added = self.add_layer(author, top, layer, parent, Some(source))?;
        let mut changes = Vec::new();
        for (copy, layer) in copies {
            self.layers.insert(copy, layer);
            changes.push(Change::Created {
                id: copy,
                layer: None,
            });
        }
        changes.extend(added);
        if let Some(last) = ids.last() {
            let next = self.next_sequence.entry(author).or_insert(0);
            *next = (*next).max(last.sequence().saturating_add(1));
        }
        self.mark_layer_dirty(top);
        Some(changes)
    }

    #[must_use]
    pub(super) fn merge_down(&mut self, layer: LayerId, below: LayerId) -> Option<Vec<Change>> {
        if !self.is_attached(layer) {
            return None;
        }
        let siblings = self.children(self.parent(layer)?)?;
        let index = siblings.iter().position(|child| *child == layer)?;
        if index == 0 || siblings[index - 1] != below {
            return None;
        }
        let upper = self.layers.get(&layer)?;
        let lower = self.layers.get(&below)?;
        if upper.is_locked()
            || lower.is_locked()
            || !matches!(lower.kind(), LayerKind::Raster(_))
            || matches!(upper.kind(), LayerKind::Group(_))
            || (lower.is_clipped() && !upper.is_clipped())
        {
            return None;
        }
        let pair = [below, layer];
        let spans = by_depth!(self.depth, self.flatten_any::<P>(&pair, &pair));
        let removes_active = self.active_layer == Some(layer);
        let mut changes = vec![self.replace_spans(below, spans)?];
        changes.push(self.change_layer(below, LayerChange::Opacity(255))?);
        if self.layers.get(&below).and_then(Layer::effects).is_some() {
            changes.push(self.change_layer(below, LayerChange::Effects(LayerEffects::default()))?);
        }
        if self.layers.get(&below).and_then(Layer::active_mask).is_some() {
            changes.push(self.swap_mask(below, None)?);
        }
        changes.push(self.remove_layer(layer)?);
        if removes_active {
            self.change_active_layer(Some(below));
        }
        Some(changes)
    }

    #[must_use]
    pub(super) fn merge_group(
        &mut self,
        author: Participant,
        group: LayerId,
        id: LayerId,
        included: &[LayerId],
    ) -> Option<Vec<Change>> {
        if id.participant() != author.0 || self.layers.contains_key(&id) || !self.is_attached(group) {
            return None;
        }
        let parent = self.parent(group)?;
        let source = self.layers.get(&group)?;
        let LayerKind::Group(inner) = source.kind() else {
            return None;
        };
        if source.is_locked() {
            return None;
        }
        let blend_mode = if inner.is_pass_through() {
            BlendMode::Normal
        } else {
            source.blend_mode()
        };
        let mut merged = Layer::new(
            source.name().to_string(),
            LayerKind::Raster(match by_depth!(self.depth, self.flatten_any::<P>(inner.children(), included)) {
                AnySpans::Eight(spans) => AnyRaster::Eight(Raster::new(spans)),
                AnySpans::Sixteen(spans) => AnyRaster::Sixteen(Raster::new(spans)),
            }),
        );
        merged.set_visible(source.is_visible());
        merged.set_opacity(source.opacity());
        merged.set_blend_mode(blend_mode);
        merged.set_clipped(source.is_clipped());
        merged.replace_mask(source.mask().map(crate::layer::LayerMask::duplicate));
        if let Some(effects) = source.effects() {
            merged.set_effects(effects.clone());
        }
        let removes_active = self
            .active_layer
            .is_some_and(|active| self.is_self_or_descendant(active, group));
        let mut changes = self.add_layer(author, id, merged, parent, Some(group))?;
        changes.push(self.remove_layer(group)?);
        if removes_active {
            self.change_active_layer(Some(id));
        }
        Some(changes)
    }

    #[must_use]
    fn replace_spans(&mut self, id: LayerId, spans: AnySpans) -> Option<Change> {
        self.mark_layer_dirty(id);
        let LayerKind::Raster(raster) = self.layers.get_mut(&id)?.kind_mut() else {
            return None;
        };
        let inserted = spans.len();
        let count = raster.span_count();
        let previous = raster.splice(0, count, spans).ok()?;
        self.mark_layer_dirty(id);
        self.push_event(DocumentEvent::LayersChanged);
        self.push_event(DocumentEvent::CelChanged {
            layer: id,
            frame: self.current_frame,
        });
        Some(Change::Spans {
            layer: id,
            start: 0,
            inserted,
            spans: previous,
        })
    }

    fn flatten_any<P: Color>(&self, ids: &[LayerId], included: &[LayerId]) -> AnySpans {
        P::wrap_spans(self.flatten::<P>(ids, included))
    }

    fn flatten<P: Color>(&self, ids: &[LayerId], included: &[LayerId]) -> Vec<RasterSpan<P>> {
        let mut rasters = Vec::new();
        let mut has_solid = false;
        for id in ids.iter().flat_map(|id| self.subtree(*id)) {
            if !included.contains(&id) {
                continue;
            }
            match self.layers.get(&id).map(Layer::kind) {
                Some(LayerKind::Raster(raster)) => rasters.extend(P::raster(raster)),
                Some(LayerKind::Solid(_)) => has_solid = true,
                _ => {}
            }
        }
        let mut end = self.frame_count;
        let mut cuts = BTreeSet::from([0u32]);
        for raster in &rasters {
            let mut start = 0u32;
            for span in raster.spans() {
                start = start.saturating_add(span.length().get());
                cuts.insert(start);
            }
            end = end.max(start);
        }
        cuts.insert(end);
        let cuts: Vec<u32> = cuts.into_iter().filter(|cut| *cut <= end).collect();
        cuts.windows(2)
            .filter_map(|window| {
                let length = NonZeroU32::new(window[1] - window[0])?;
                let frame = window[0];
                let has_content =
                    has_solid || rasters.iter().any(|raster| raster.cel_at(frame).is_some());
                let cel = has_content.then(|| self.render_cel(ids, included, &rasters, has_solid, frame));
                Some(RasterSpan::new(length, cel))
            })
            .collect()
    }

    fn render_cel<P: Color>(
        &self,
        ids: &[LayerId],
        included: &[LayerId],
        rasters: &[&Raster<P>],
        has_solid: bool,
        frame: u32,
    ) -> RasterCel<P> {
        let size = PROJECTION_TILE_SIZE as i32;
        let raster_size = RASTER_TILE_SIZE as i32;
        let mut region = BTreeSet::new();
        for cel in rasters.iter().filter_map(|raster| raster.cel_at(frame)) {
            let offset = cel.offset();
            for point in cel.tile_points() {
                let min_x = point.x * raster_size + offset.x;
                let min_y = point.y * raster_size + offset.y;
                for y in min_y.div_euclid(size)..=(min_y + raster_size - 1).div_euclid(size) {
                    for x in min_x.div_euclid(size)..=(min_x + raster_size - 1).div_euclid(size) {
                        region.insert((y, x));
                    }
                }
            }
        }
        if has_solid {
            for y in 0..self.size.height.div_ceil(size as u32) as i32 {
                for x in 0..self.size.width.div_ceil(size as u32) as i32 {
                    region.insert((y, x));
                }
            }
        }
        let footprints: Vec<_> = included
            .iter()
            .filter_map(|id| self.layers.get(id))
            .filter_map(Layer::active_effects)
            .flat_map(|state| state.footprints().iter().copied())
            .collect();
        if !footprints.is_empty() {
            let columns = self.size.width.div_ceil(size as u32) as i32;
            let rows = self.size.height.div_ceil(size as u32) as i32;
            let mut grown = BTreeSet::new();
            for (y, x) in &region {
                for footprint in &footprints {
                    let (left, top) = (x * size + footprint.shift.0, y * size + footprint.shift.1);
                    let x0 = (left - footprint.grow).div_euclid(size).max(0);
                    let y0 = (top - footprint.grow).div_euclid(size).max(0);
                    let x1 = (left + size - 1 + footprint.grow).div_euclid(size).min(columns - 1);
                    let y1 = (top + size - 1 + footprint.grow).div_euclid(size).min(rows - 1);
                    for gy in y0..=y1 {
                        for gx in x0..=x1 {
                            grown.insert((gy, gx));
                        }
                    }
                }
            }
            region.extend(grown);
        }
        let compositor = Compositor::<P>::committed(self, frame, Some(included));
        let mut cel = RasterCel::new();
        for (y, x) in region {
            let mut pixels = Box::new([P::TRANSPARENT; PROJECTION_TILE_PIXEL_COUNT]);
            compositor.layers(ids, ProjectionTilePoint::new(x, y), &mut pixels, 255);
            if pixels.iter().all(Pixel::is_transparent) {
                continue;
            }
            for pixel in pixels.iter_mut() {
                *pixel = pixel.unpremultiply();
            }
            let point = TileGridPoint::new(x, y);
            cel.set_tile(point, RasterTile::Pixels(Arc::from(pixels)));
            cel.purge_tile(point);
        }
        cel
    }
}

fn copy_layer(layer: &Layer, map: &HashMap<LayerId, LayerId>) -> Layer {
    let kind = match layer.kind() {
        LayerKind::Raster(raster) => LayerKind::Raster(raster.duplicate()),
        LayerKind::Group(group) => {
            let mut copy = Group::new();
            copy.set_pass_through(group.is_pass_through());
            copy.children_mut()
                .extend(group.children().iter().filter_map(|child| map.get(child).copied()));
            LayerKind::Group(copy)
        }
        LayerKind::Solid(color) => LayerKind::Solid(*color),
        LayerKind::Adjustment(adjustment) => LayerKind::Adjustment(adjustment.clone()),
    };
    let mut copy = Layer::new(layer.name().to_string(), kind);
    copy.replace_mask(layer.mask().map(crate::layer::LayerMask::duplicate));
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
