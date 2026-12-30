use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use crate::{
    layer::{
        Layer, LayerId, LayerKind,
        blend::BlendMode,
        raster::{RASTER_TILE_SIZE, RasterCel},
    },
    pixel::Bgra8,
    projection::{PROJECTION_TILE_SIZE, Projection, ProjectionTilePixels, Reduction},
    space::{DocumentSize, DocumentVector, ProjectionTilePoint, TileGridPoint},
    stroke::{StrokeBuffer, StrokeColor},
    tool::brush::Dab,
};

#[derive(Clone, PartialEq, Eq)]
pub enum TileChange {
    All,
    Tiles(Arc<[ProjectionTilePoint]>),
}

#[derive(Clone, PartialEq, Eq)]
pub enum DocumentEvent {
    CelChanged { layer: LayerId, frame: u32 },
    LayersChanged,
    ActiveLayerChanged,
    FrameChanged,
    TilesChanged(TileChange),
}

pub struct Document {
    title: String,
    size: DocumentSize,
    layers: HashMap<LayerId, Layer>,
    root: Vec<LayerId>,
    next_sequence: u32,
    active_layer: Option<LayerId>,
    frame_count: u32,
    current_frame: u32,
    projection: Projection<Bgra8>,
    reduction: Reduction,
    stroke: Option<StrokeBuffer>,
    events: Vec<DocumentEvent>,
    changed_tiles: HashSet<ProjectionTilePoint>,
}

impl Document {
    pub fn new(title: String, size: DocumentSize) -> Self {
        Self {
            title,
            size,
            layers: HashMap::new(),
            root: Vec::new(),
            next_sequence: 0,
            active_layer: None,
            frame_count: 1,
            current_frame: 0,
            projection: Projection::new(),
            reduction: Reduction::new(),
            stroke: None,
            events: Vec::new(),
            changed_tiles: HashSet::new(),
        }
    }

    pub fn take_events(&mut self) -> Vec<DocumentEvent> {
        if !self.changed_tiles.is_empty() {
            let tiles = self.changed_tiles.drain().collect();
            self.events.push(DocumentEvent::TilesChanged(TileChange::Tiles(tiles)));
        }
        std::mem::take(&mut self.events)
    }

    fn mark_tiles_dirty(&mut self, tiles: impl IntoIterator<Item = ProjectionTilePoint>) {
        for point in tiles {
            self.projection.mark_dirty(point);
            self.changed_tiles.insert(point);
        }
    }

    fn push_event(&mut self, event: DocumentEvent) {
        if !self.events.contains(&event) {
            self.events.push(event);
        }
    }

    pub fn active_layer(&self) -> Option<LayerId> {
        self.active_layer
    }

    pub fn set_active_layer(&mut self, id: LayerId) -> bool {
        if !self.layers.contains_key(&id) {
            return false;
        }
        if self.active_layer != Some(id) {
            self.active_layer = Some(id);
            self.push_event(DocumentEvent::ActiveLayerChanged);
        }
        true
    }

    pub fn frame_count(&self) -> u32 {
        self.frame_count
    }

    pub fn set_frame_count(&mut self, frame_count: u32) {
        let frame_count = frame_count.max(1);
        if self.frame_count != frame_count {
            self.frame_count = frame_count;
            self.push_event(DocumentEvent::FrameChanged);
        }
        if self.current_frame >= self.frame_count {
            self.set_current_frame(self.frame_count - 1);
        }
    }

    pub fn current_frame(&self) -> u32 {
        self.current_frame
    }

    pub fn set_current_frame(&mut self, frame: u32) -> bool {
        if frame >= self.frame_count || frame == self.current_frame {
            return false;
        }
        let previous = self.current_frame;
        let mut tiles = HashSet::new();
        for layer in self.layers.values() {
            let LayerKind::Raster(raster) = layer.kind() else {
                continue;
            };
            let before = raster.span_at(previous);
            let after = raster.span_at(frame);
            if before.map(|(index, _)| index) == after.map(|(index, _)| index) {
                continue;
            }
            for cel in [raster.cel_at(previous), raster.cel_at(frame)].into_iter().flatten() {
                self.collect_cel_tiles(cel, &mut tiles);
            }
        }
        self.current_frame = frame;
        self.mark_tiles_dirty(tiles);
        self.push_event(DocumentEvent::FrameChanged);
        true
    }

    pub fn children(&self, parent: Option<LayerId>) -> Option<&[LayerId]> {
        match parent {
            None => Some(&self.root),
            Some(id) => match self.layers.get(&id)?.kind() {
                LayerKind::Group(group) => Some(group.children()),
                _ => None,
            },
        }
    }

    pub fn stroke(&self) -> Option<&StrokeBuffer> {
        self.stroke.as_ref()
    }

    pub(crate) fn begin_stroke(&mut self, color: StrokeColor, opacity: u8) -> bool {
        if self.stroke.is_some() {
            self.end_stroke();
        }
        let Some(id) = self.active_layer else {
            return false;
        };
        let frame = self.current_frame;
        let Some(layer) = self.layers.get_mut(&id) else {
            return false;
        };
        if !layer.is_visible() || layer.is_locked() {
            return false;
        }
        let LayerKind::Raster(raster) = layer.kind_mut() else {
            return false;
        };
        let is_new = raster.cel_at(frame).is_none();
        let offset = raster.ensure_cel_at(frame).offset();
        if is_new {
            self.push_event(DocumentEvent::LayersChanged);
        }
        self.stroke = Some(StrokeBuffer::new(id, frame, offset, color, opacity));
        true
    }

    pub(crate) fn stamp(&mut self, dab: &Dab) {
        let Some(stroke) = self.stroke.as_mut() else {
            return;
        };
        let touched = stroke.stamp(dab);
        let offset = stroke.offset();
        self.mark_raster_tiles_dirty(offset, touched);
    }

    pub(crate) fn stamp_tentative(&mut self, dab: &Dab) {
        let Some(stroke) = self.stroke.as_mut() else {
            return;
        };
        let touched = stroke.stamp_tentative(dab);
        let offset = stroke.offset();
        self.mark_raster_tiles_dirty(offset, touched);
    }

    pub(crate) fn clear_tentative(&mut self) {
        let Some(stroke) = self.stroke.as_mut() else {
            return;
        };
        let cleared = stroke.clear_tentative();
        let offset = stroke.offset();
        self.mark_raster_tiles_dirty(offset, cleared);
    }

    pub(crate) fn end_stroke(&mut self) {
        self.clear_tentative();
        let Some(stroke) = self.stroke.take() else {
            return;
        };
        let points: Vec<_> = stroke.tile_points().collect();
        if let Some(LayerKind::Raster(raster)) =
            self.layers.get_mut(&stroke.layer()).map(Layer::kind_mut)
            && let Some(cel) = raster.cel_at_mut(stroke.frame())
        {
            for point in &points {
                let Some(tile) = stroke.tile(*point) else {
                    continue;
                };
                let pixels = cel.pixels_mut(*point);
                for (pixel, coverage) in pixels.iter_mut().zip(tile.iter()) {
                    *pixel = stroke.composite(*pixel, *coverage);
                }
                cel.purge_tile(*point);
            }
            self.push_event(DocumentEvent::CelChanged {
                layer: stroke.layer(),
                frame: stroke.frame(),
            });
        }
        self.mark_raster_tiles_dirty(stroke.offset(), points);
    }

    pub(crate) fn cancel_stroke(&mut self) {
        self.clear_tentative();
        let Some(stroke) = self.stroke.take() else {
            return;
        };
        let points: Vec<_> = stroke.tile_points().collect();
        self.mark_raster_tiles_dirty(stroke.offset(), points);
    }

    fn mark_raster_tiles_dirty(
        &mut self,
        offset: DocumentVector,
        points: impl IntoIterator<Item = TileGridPoint>,
    ) {
        let mut tiles = HashSet::new();
        self.collect_raster_tiles(offset, points, &mut tiles);
        self.mark_tiles_dirty(tiles);
    }

    pub fn projection(&self) -> &Projection<Bgra8> {
        &self.projection
    }

    pub fn update_projection(&mut self) {
        let mut projection = std::mem::replace(&mut self.projection, Projection::new());
        for point in projection.dirty_tiles() {
            self.reduction.invalidate(point);
        }
        projection.update(self);
        self.projection = projection;
    }

    pub fn reduced_tile(
        &mut self,
        level: u32,
        point: ProjectionTilePoint,
    ) -> Option<&ProjectionTilePixels<Bgra8>> {
        self.reduction.tile(&self.projection, level, point)
    }

    pub fn set_layer_name(&mut self, id: LayerId, name: String) -> bool {
        self.edit_layer(id, false, |layer| layer.set_name(name))
    }

    pub fn set_layer_locked(&mut self, id: LayerId, is_locked: bool) -> bool {
        self.edit_layer(id, false, |layer| layer.set_locked(is_locked))
    }

    pub fn set_layer_visible(&mut self, id: LayerId, is_visible: bool) -> bool {
        self.edit_layer(id, true, |layer| layer.set_visible(is_visible))
    }

    pub fn set_layer_opacity(&mut self, id: LayerId, opacity: u8) -> bool {
        self.edit_layer(id, true, |layer| layer.set_opacity(opacity))
    }

    pub fn set_layer_blend_mode(&mut self, id: LayerId, blend_mode: BlendMode) -> bool {
        self.edit_layer(id, true, |layer| layer.set_blend_mode(blend_mode))
    }

    pub fn set_layer_clipped(&mut self, id: LayerId, is_clipped: bool) -> bool {
        self.edit_layer(id, true, |layer| layer.set_clipped(is_clipped))
    }

    pub fn layer_tiles(&self, id: LayerId) -> Vec<ProjectionTilePoint> {
        let mut tiles = HashSet::new();
        self.collect_layer_tiles(id, &mut tiles);
        tiles.into_iter().collect()
    }

    fn collect_layer_tiles(&self, id: LayerId, tiles: &mut HashSet<ProjectionTilePoint>) {
        let Some(layer) = self.layers.get(&id) else {
            return;
        };
        let size = PROJECTION_TILE_SIZE as u32;
        let columns = self.size.width.div_ceil(size) as i32;
        let rows = self.size.height.div_ceil(size) as i32;
        match layer.kind() {
            LayerKind::Raster(raster) => {
                if let Some(cel) = raster.cel_at(self.current_frame) {
                    self.collect_cel_tiles(cel, tiles);
                }
            }
            LayerKind::Group(group) => {
                for child in group.children() {
                    self.collect_layer_tiles(*child, tiles);
                }
            }
            LayerKind::Solid(_) => {
                for y in 0..rows {
                    for x in 0..columns {
                        tiles.insert(ProjectionTilePoint::new(x, y));
                    }
                }
            }
        }
    }

    fn collect_cel_tiles(&self, cel: &RasterCel<Bgra8>, tiles: &mut HashSet<ProjectionTilePoint>) {
        self.collect_raster_tiles(cel.offset(), cel.tile_points(), tiles);
    }

    fn collect_raster_tiles(
        &self,
        offset: DocumentVector,
        points: impl IntoIterator<Item = TileGridPoint>,
        tiles: &mut HashSet<ProjectionTilePoint>,
    ) {
        let size = PROJECTION_TILE_SIZE as u32;
        let columns = self.size.width.div_ceil(size) as i32;
        let rows = self.size.height.div_ceil(size) as i32;
        let raster_size = RASTER_TILE_SIZE as i32;
        let projection_size = PROJECTION_TILE_SIZE as i32;
        for point in points {
            let min_x = point.x * raster_size + offset.x;
            let min_y = point.y * raster_size + offset.y;
            let x0 = min_x.div_euclid(projection_size).max(0);
            let y0 = min_y.div_euclid(projection_size).max(0);
            let x1 = (min_x + raster_size - 1).div_euclid(projection_size).min(columns - 1);
            let y1 = (min_y + raster_size - 1).div_euclid(projection_size).min(rows - 1);
            for y in y0..=y1 {
                for x in x0..=x1 {
                    tiles.insert(ProjectionTilePoint::new(x, y));
                }
            }
        }
    }

    fn mark_layer_dirty(&mut self, id: LayerId) {
        let tiles = self.layer_tiles(id);
        self.mark_tiles_dirty(tiles);
    }

    fn edit_layer(&mut self, id: LayerId, affects_picture: bool, edit: impl FnOnce(&mut Layer)) -> bool {
        let Some(layer) = self.layer_mut(id) else {
            return false;
        };
        edit(layer);
        self.push_event(DocumentEvent::LayersChanged);
        if affects_picture {
            self.mark_layer_dirty(id);
        }
        true
    }

    pub fn size(&self) -> DocumentSize {
        self.size
    }

    pub fn root(&self) -> &[LayerId] {
        &self.root
    }

    pub fn layer(&self, id: LayerId) -> Option<&Layer> {
        self.layers.get(&id)
    }

    pub(crate) fn layer_mut(&mut self, id: LayerId) -> Option<&mut Layer> {
        self.layers.get_mut(&id)
    }

    pub fn parent(&self, id: LayerId) -> Option<Option<LayerId>> {
        if self.root.contains(&id) {
            return Some(None);
        }

        self.layers.iter().find_map(|(group_id, layer)| match layer.kind() {
            LayerKind::Group(group) if group.children().contains(&id) => Some(Some(*group_id)),
            _ => None,
        })
    }

    pub fn add_layer(&mut self, layer: Layer, parent: Option<LayerId>, index: usize) -> Option<LayerId> {
        let id = LayerId::new(0, self.next_sequence);
        let children = self.children_mut(parent)?;
        children.insert(index.min(children.len()), id);
        self.next_sequence += 1;
        self.layers.insert(id, layer);
        self.mark_layer_dirty(id);
        self.push_event(DocumentEvent::LayersChanged);
        if self.active_layer.is_none() {
            let chosen = Some(id)
                .filter(|id| !self.is_group(*id))
                .or_else(|| self.automatic_layer(None));
            self.change_active_layer(chosen);
        }
        Some(id)
    }

    fn is_group(&self, id: LayerId) -> bool {
        matches!(self.layer(id).map(Layer::kind), Some(LayerKind::Group(_)))
    }

    fn change_active_layer(&mut self, active: Option<LayerId>) {
        if self.active_layer != active {
            self.active_layer = active;
            self.push_event(DocumentEvent::ActiveLayerChanged);
        }
    }

    fn automatic_layer(&self, removed_at: Option<(Option<LayerId>, usize)>) -> Option<LayerId> {
        if let Some((parent, position)) = removed_at {
            if let Some(siblings) = self.children(parent) {
                let position = position.min(siblings.len());
                let below = siblings[..position].iter().rev();
                let above = siblings[position..].iter();
                if let Some(&id) = below.chain(above).find(|id| !self.is_group(**id)) {
                    return Some(id);
                }
            }
        }

        let mut first = None;
        let mut stack: Vec<LayerId> = self.root.clone();
        while let Some(id) = stack.pop() {
            match self.layer(id).map(Layer::kind) {
                Some(LayerKind::Group(group)) => {
                    first.get_or_insert(id);
                    stack.extend_from_slice(group.children());
                }
                Some(_) => return Some(id),
                None => {}
            }
        }
        first
    }

    pub fn remove_layer(&mut self, id: LayerId) -> Option<Layer> {
        let parent = self.parent(id)?;
        let removes_active = self
            .active_layer
            .is_some_and(|active| self.is_self_or_descendant(active, id));
        self.mark_layer_dirty(id);
        let mut removed_at = None;
        if let Some(children) = self.children_mut(parent) {
            if let Some(position) = children.iter().position(|child| *child == id) {
                children.remove(position);
                removed_at = Some((parent, position));
            }
        }

        let layer = self.layers.remove(&id)?;
        if let LayerKind::Group(group) = layer.kind() {
            let mut stack = group.children().to_vec();
            while let Some(child) = stack.pop() {
                if let Some(removed) = self.layers.remove(&child) {
                    if let LayerKind::Group(group) = removed.kind() {
                        stack.extend_from_slice(group.children());
                    }
                }
            }
        }
        self.push_event(DocumentEvent::LayersChanged);
        if removes_active {
            let chosen = self.automatic_layer(removed_at);
            self.change_active_layer(chosen);
        }

        Some(layer)
    }

    pub fn move_layer(&mut self, id: LayerId, parent: Option<LayerId>, index: usize) -> bool {
        let Some(old_parent) = self.parent(id) else {
            return false;
        };
        if let Some(target) = parent {
            if !matches!(self.layer(target).map(Layer::kind), Some(LayerKind::Group(_))) {
                return false;
            }
            if self.is_self_or_descendant(target, id) {
                return false;
            }
        }

        if let Some(children) = self.children_mut(old_parent) {
            children.retain(|child| *child != id);
        }
        let Some(children) = self.children_mut(parent) else {
            return false;
        };
        children.insert(index.min(children.len()), id);
        self.mark_layer_dirty(id);
        self.push_event(DocumentEvent::LayersChanged);
        true
    }

    pub fn is_self_or_descendant(&self, mut id: LayerId, ancestor: LayerId) -> bool {
        loop {
            if id == ancestor {
                return true;
            }
            match self.parent(id) {
                Some(Some(parent)) => id = parent,
                _ => return false,
            }
        }
    }

    fn children_mut(&mut self, parent: Option<LayerId>) -> Option<&mut Vec<LayerId>> {
        match parent {
            None => Some(&mut self.root),
            Some(id) => match self.layers.get_mut(&id)?.kind_mut() {
                LayerKind::Group(group) => Some(group.children_mut()),
                _ => None,
            },
        }
    }
}
