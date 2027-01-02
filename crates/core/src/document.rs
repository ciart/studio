mod canvas;
mod edit;
mod frames;
mod history;
mod masks;
mod merge;
pub mod revision;

pub use history::{Backfill, Receive, timelapse::Timelapse};

use std::{
    collections::{HashMap, HashSet},
    num::NonZeroU32,
    sync::Arc,
    time::{Duration, Instant},
};

pub use edit::{CelPreview, map_point, symmetric_pieces, transform_cel, transform_pieces};

use history::Change;

use crate::{
    color_space::ColorSpace,
    tile_store::{TileHash, TilePixels, TileStore},
    layer::{
        Layer, LayerId, LayerKind,
        adjustment::Adjustment,
        effects::{Footprint, LayerEffects},
        blend::BlendMode,
        raster::{AnyRaster, RASTER_TILE_SIZE, Raster, RasterCel, RasterSpan, RasterTile},
    },
    operation::{LayerChange, NewLayer, NewLayerKind, Operation, OperationKind, Participant, Rejected, StrokeOperation, StrokeSample},
    pixel::{Color, Depth, Pixel},
    selection::Selection,
    symmetry::Symmetry,
    projection::{self, PROJECTION_TILE_SIZE, ProjectionPixels, Projections},
    space::{DocumentPoint, DocumentSize, DocumentVector, ProjectionTilePoint, TileGridPoint},
    stroke::{StrokeBuffer, StrokeColor},
    brush::BrushSettings,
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
    SelectionChanged,
    TilesChanged(TileChange),
    CanvasShifted((i32, i32)),
}

pub const DEFAULT_PPI: f64 = 72.;

pub struct Document {
    title: String,
    size: DocumentSize,
    color_space: ColorSpace,
    ppi: f64,
    layers: HashMap<LayerId, Layer>,
    root: Vec<LayerId>,
    next_sequence: HashMap<Participant, u32>,
    participant: Participant,
    active_layer: Option<LayerId>,
    mask_editing: bool,
    frame_count: u32,
    current_frame: u32,
    depth: Depth,
    projections: Projections,
    strokes: HashMap<Participant, StrokeBuffer>,
    edits: edit::EditState,
    history: history::History,
    selection: Option<Selection>,
    symmetry: Option<Symmetry>,
    symmetry_enabled: bool,
    outbox: Vec<Operation>,
    events: Vec<DocumentEvent>,
    changed_tiles: HashSet<ProjectionTilePoint>,
    tile_store: TileStore,
}

impl Document {
    pub(crate) fn new(title: String, size: DocumentSize) -> Self {
        Self {
            title,
            size,
            color_space: ColorSpace::default(),
            ppi: DEFAULT_PPI,
            layers: HashMap::new(),
            root: Vec::new(),
            next_sequence: HashMap::new(),
            participant: Participant::default(),
            active_layer: None,
            mask_editing: false,
            frame_count: 1,
            current_frame: 0,
            depth: Depth::Eight,
            projections: Projections::new(Depth::Eight),
            strokes: HashMap::new(),
            edits: edit::EditState::default(),
            history: history::History::default(),
            selection: None,
            symmetry: None,
            symmetry_enabled: true,
            outbox: Vec::new(),
            events: Vec::new(),
            changed_tiles: HashSet::new(),
            tile_store: TileStore::default(),
        }
    }

    pub fn symmetry(&self) -> Option<Symmetry> {
        self.symmetry
    }

    pub fn set_symmetry(&mut self, symmetry: Option<Symmetry>) {
        self.symmetry = symmetry.map(Symmetry::normalized);
    }

    pub fn is_symmetry_enabled(&self) -> bool {
        self.symmetry_enabled
    }

    pub fn set_symmetry_enabled(&mut self, enabled: bool) {
        self.symmetry_enabled = enabled;
    }

    pub fn active_symmetry(&self) -> Option<Symmetry> {
        self.symmetry.filter(|_| self.symmetry_enabled)
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn set_title(&mut self, title: String) {
        self.title = title;
    }

    pub fn builder(title: String, size: DocumentSize) -> DocumentBuilder {
        DocumentBuilder {
            document: Self::new(title, size),
        }
    }

    pub fn participant(&self) -> Participant {
        self.participant
    }

    pub fn next_layer_id(&self) -> LayerId {
        let sequence = self
            .next_sequence
            .get(&self.participant)
            .copied()
            .unwrap_or(0);
        LayerId::new(self.participant.0, sequence)
    }

    pub fn take_outbox(&mut self) -> Vec<Operation> {
        std::mem::take(&mut self.outbox)
    }

    fn apply(&mut self, op: &Operation) -> Result<Vec<Change>, Rejected> {
        let author = op.author;
        let changes = match &op.kind {
            OperationKind::AddLayer {
                id,
                parent,
                above,
                layer,
            } => self.add_layer(author, *id, layer.build(self.depth), *parent, *above),
            OperationKind::RemoveLayer { id } => self.remove_layer(*id).map(|change| vec![change]),
            OperationKind::MoveLayer { id, parent, above } => self
                .move_layer(*id, *parent, *above)
                .map(|change| vec![change]),
            OperationKind::SetLayer { id, change } => {
                self.change_layer(*id, change.clone()).map(|change| vec![change])
            }
            OperationKind::PasteLayer {
                id,
                parent,
                above,
                layer,
                frame,
                offset,
                tiles,
                ..
            } => self.paste_layer(author, *id, *parent, *above, layer, *frame, *offset, tiles),
            OperationKind::SetFrameCount(frame_count) => {
                let previous = self.frame_count;
                self.set_frame_count(*frame_count);
                Some(vec![Change::FrameCount(previous)])
            }
            OperationKind::Stroke(stroke) => self.apply_stroke(author, stroke),
            OperationKind::MoveCel {
                layer,
                frame,
                offset,
            } => self.move_cel(*layer, *frame, *offset),
            OperationKind::Fill(fill) => self.fill(fill),
            OperationKind::Transform(transform) => self.transform(transform),
            OperationKind::Liquify(liquify) => self.apply_liquify(author, liquify),
            OperationKind::DuplicateLayer { source, id, name } => {
                self.duplicate_layer(author, *source, *id, name)
            }
            OperationKind::MergeDown { layer, below } => self.merge_down(*layer, *below),
            OperationKind::MergeGroup { group, id, layers } => {
                self.merge_group(author, *group, *id, layers)
            }
            OperationKind::ResizeCanvas {
                width,
                height,
                offset,
            } => self.resize_canvas(*width, *height, *offset),
            OperationKind::InsertFrame { at } => self.insert_frame(*at),
            OperationKind::RemoveFrame { at } => self.remove_frame(*at),
            OperationKind::NewCel { layer, frame } => self.new_cel(*layer, *frame),
            OperationKind::DeleteCel { layer, frame } => self.delete_cel(*layer, *frame),
            OperationKind::SetCelLength { layer, frame, length } => {
                self.set_cel_length(*layer, *frame, *length)
            }
            OperationKind::AddMask { layer } => self.add_mask(*layer),
            OperationKind::RemoveMask { layer } => self.remove_mask(*layer),
            OperationKind::ApplyMask { layer } => self.apply_mask(*layer),
            OperationKind::Undo | OperationKind::Redo => None,
        };
        let Some(changes) = changes else {
            return Err(Rejected);
        };
        if self.current_frame >= self.frame_count {
            self.set_current_frame(self.frame_count - 1);
        }
        Ok(changes)
    }

    #[must_use]
    fn change_layer(&mut self, id: LayerId, change: LayerChange) -> Option<Change> {
        let previous = self.layer_value(id, &change)?;
        let applied = match change {
            LayerChange::Name(name) => self.set_layer_name(id, name),
            LayerChange::Visible(is_visible) => self.set_layer_visible(id, is_visible),
            LayerChange::Locked(is_locked) => self.set_layer_locked(id, is_locked),
            LayerChange::Opacity(opacity) => self.set_layer_opacity(id, opacity),
            LayerChange::Blend(blend_mode) => self.set_layer_blend_mode(id, blend_mode),
            LayerChange::Clipped(is_clipped) => self.set_layer_clipped(id, is_clipped),
            LayerChange::PassThrough(is_pass_through) => {
                self.set_group_pass_through(id, is_pass_through)
            }
            LayerChange::MaskEnabled(is_enabled) => self.set_mask_enabled(id, is_enabled),
            LayerChange::Adjustment(adjustment) => self.set_adjustment(id, adjustment),
            LayerChange::Effects(effects) => self.set_layer_effects(id, effects),
        };
        applied.then_some(Change::Layer {
            id,
            change: previous,
        })
    }

    #[must_use]
    fn apply_stroke(&mut self, author: Participant, stroke: &StrokeOperation) -> Option<Vec<Change>> {
        match stroke {
            StrokeOperation::Begin {
                layer,
                frame,
                brush,
                color,
                opacity,
                selection,
                mask,
                symmetry,
            } => {
                if !brush.is_valid() {
                    return None;
                }
                let changes = if *mask {
                    self.begin_mask_stroke(author, *layer, *brush, *color, *opacity, selection.clone())
                } else {
                    self.begin_stroke(author, *layer, *frame, *brush, *color, *opacity, selection.clone())
                }?;
                let symmetry = self.bounded_symmetry(*symmetry);
                if let Some(stroke) = self.strokes.remove(&author) {
                    self.strokes.insert(author, stroke.with_symmetry(symmetry));
                }
                Some(changes)
            }
            StrokeOperation::Samples(samples) => {
                let samples: Vec<StrokeSample> = samples
                    .iter()
                    .filter_map(|sample| {
                        Some(StrokeSample {
                            position: self.bounded(sample.position)?,
                            pressure: sample.pressure,
                        })
                    })
                    .collect();
                self.add_stroke_samples(author, &samples).then(Vec::new)
            }
            StrokeOperation::End => self.end_stroke(author),
            StrokeOperation::Cancel => self.cancel_stroke(author).then(Vec::new),
        }
    }

    pub(crate) fn bounded_symmetry(&self, symmetry: Option<Symmetry>) -> Option<Symmetry> {
        let symmetry = symmetry.filter(Symmetry::is_valid)?;
        Some(Symmetry {
            center: self.bounded(symmetry.center)?,
            ..symmetry
        })
    }

    pub(crate) fn bounded(&self, point: DocumentPoint) -> Option<DocumentPoint> {
        if !point.x.is_finite() || !point.y.is_finite() {
            return None;
        }
        let margin = self.size.width.max(self.size.height) as f64;
        Some(DocumentPoint::new(
            point.x.clamp(-margin, self.size.width as f64 + margin),
            point.y.clamp(-margin, self.size.height as f64 + margin),
        ))
    }

    pub fn take_events(&mut self) -> Vec<DocumentEvent> {
        if !self.changed_tiles.is_empty() {
            let tiles = self.changed_tiles.drain().collect();
            self.events.push(DocumentEvent::TilesChanged(TileChange::Tiles(tiles)));
        }
        std::mem::take(&mut self.events)
    }

    fn effect_footprints(&self) -> Vec<Footprint> {
        let mut footprints: Vec<Footprint> = Vec::new();
        for state in self.layers.values().filter_map(Layer::effect_state) {
            for footprint in state.footprints() {
                match footprints.iter_mut().find(|known| known.shift == footprint.shift) {
                    Some(known) => known.grow = known.grow.max(footprint.grow),
                    None => footprints.push(*footprint),
                }
            }
        }
        footprints
    }

    fn mark_tiles_dirty(&mut self, tiles: impl IntoIterator<Item = ProjectionTilePoint>) {
        let footprints = self.effect_footprints();
        if footprints.is_empty() {
            for point in tiles {
                self.projections.mark_dirty(point);
                self.changed_tiles.insert(point);
            }
            return;
        }
        let size = PROJECTION_TILE_SIZE as i32;
        let columns = self.size.width.div_ceil(size as u32) as i32;
        let rows = self.size.height.div_ceil(size as u32) as i32;
        let mut expanded = HashSet::new();
        for point in tiles {
            expanded.insert(point);
            for footprint in &footprints {
                let (left, top) = (point.x * size + footprint.shift.0, point.y * size + footprint.shift.1);
                let x0 = (left - footprint.grow).div_euclid(size).max(0);
                let y0 = (top - footprint.grow).div_euclid(size).max(0);
                let x1 = (left + size - 1 + footprint.grow).div_euclid(size).min(columns - 1);
                let y1 = (top + size - 1 + footprint.grow).div_euclid(size).min(rows - 1);
                for y in y0..=y1 {
                    for x in x0..=x1 {
                        expanded.insert(ProjectionTilePoint::new(x, y));
                    }
                }
            }
        }
        for layer in self.layers.values_mut() {
            if let Some(state) = layer.effect_state_mut() {
                state.invalidate(&expanded);
            }
        }
        for point in expanded {
            self.projections.mark_dirty(point);
            self.changed_tiles.insert(point);
        }
    }

    fn mark_all_dirty(&mut self) {
        for layer in self.layers.values_mut() {
            if let Some(state) = layer.effect_state_mut() {
                state.clear();
            }
        }
        self.projections.clear();
        self.changed_tiles.clear();
        self.push_event(DocumentEvent::TilesChanged(TileChange::All));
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
        if !self.is_attached(id) {
            return false;
        }
        if self.active_layer != Some(id) {
            self.active_layer = Some(id);
            self.mask_editing = false;
            self.push_event(DocumentEvent::ActiveLayerChanged);
        }
        true
    }

    pub fn is_editing_mask(&self) -> bool {
        self.mask_editing
            && self
                .active_layer
                .and_then(|id| self.layers.get(&id))
                .is_some_and(|layer| layer.mask().is_some())
    }

    pub fn set_editing_mask(&mut self, is_editing: bool) -> bool {
        let has_mask = self
            .active_layer
            .and_then(|id| self.layers.get(&id))
            .is_some_and(|layer| layer.mask().is_some());
        if is_editing && !has_mask {
            return false;
        }
        if self.mask_editing != is_editing {
            self.mask_editing = is_editing;
            self.push_event(DocumentEvent::ActiveLayerChanged);
        }
        true
    }

    pub fn frame_count(&self) -> u32 {
        self.frame_count
    }

    pub(crate) fn set_frame_count(&mut self, frame_count: u32) {
        let frame_count = frame_count.max(1);
        if self.frame_count != frame_count {
            self.frame_count = frame_count;
            self.push_event(DocumentEvent::FrameChanged);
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
            crate::with_raster!(raster, raster => {
                for cel in [raster.cel_at(previous), raster.cel_at(frame)].into_iter().flatten() {
                    self.collect_cel_tiles(cel, &mut tiles);
                }
            })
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

    pub(crate) fn strokes_on(&self, layer: LayerId, frame: u32) -> Vec<&StrokeBuffer> {
        let mut strokes: Vec<_> = self
            .strokes
            .iter()
            .filter(|(_, stroke)| !stroke.is_mask() && stroke.layer() == layer && stroke.frame() == frame)
            .collect();
        strokes.sort_by_key(|(author, _)| **author);
        strokes.into_iter().map(|(_, stroke)| stroke).collect()
    }

    pub(crate) fn mask_strokes_on(&self, layer: LayerId) -> Vec<&StrokeBuffer> {
        let mut strokes: Vec<_> = self
            .strokes
            .iter()
            .filter(|(_, stroke)| stroke.is_mask() && stroke.layer() == layer)
            .collect();
        strokes.sort_by_key(|(author, _)| **author);
        strokes.into_iter().map(|(_, stroke)| stroke).collect()
    }

    #[must_use]
    fn begin_mask_stroke(
        &mut self,
        author: Participant,
        id: LayerId,
        brush: BrushSettings,
        color: StrokeColor,
        opacity: u8,
        selection: Option<Selection>,
    ) -> Option<Vec<Change>> {
        if !self.is_attached(id) {
            return None;
        }
        let layer = self.layers.get(&id)?;
        if layer.is_locked() {
            return None;
        }
        let offset = layer.mask()?.offset();
        let changes = if self.strokes.contains_key(&author) {
            self.end_stroke(author).unwrap_or_default()
        } else {
            Vec::new()
        };
        self.strokes.insert(
            author,
            StrokeBuffer::new(id, 0, offset, color, opacity, brush, selection).on_mask(),
        );
        Some(changes)
    }

    fn end_mask_stroke(&mut self, stroke: StrokeBuffer) -> Vec<Change> {
        let points: Vec<_> = stroke.tile_points().collect();
        let mut changes = Vec::new();
        if let Some(mask) = self.layers.get_mut(&stroke.layer()).and_then(Layer::mask_mut) {
            let mut previous = Vec::with_capacity(points.len());
            for point in &points {
                let Some(tile) = stroke.tile(*point) else {
                    continue;
                };
                let mut values = mask.tile_values(*point);
                for (value, coverage) in values.iter_mut().zip(tile.iter()) {
                    *value = stroke.composite_mask(*value, *coverage);
                }
                let encoded = values.map(|value| mask.encode(value));
                previous.push((*point, mask.cel().tile(*point).cloned()));
                let cel = mask.cel_mut();
                *cel.pixels_mut(*point) = encoded;
                cel.purge_tile(*point);
            }
            changes.push(Change::MaskTiles {
                layer: stroke.layer(),
                tiles: previous,
            });
            self.push_event(DocumentEvent::LayersChanged);
        }
        self.mark_raster_tiles_dirty(stroke.offset(), points);
        changes
    }

    #[must_use]
    fn begin_stroke(
        &mut self,
        author: Participant,
        id: LayerId,
        frame: u32,
        brush: BrushSettings,
        color: StrokeColor,
        opacity: u8,
        selection: Option<Selection>,
    ) -> Option<Vec<Change>> {
        if frame >= self.frame_count || !self.is_attached(id) {
            return None;
        }
        let layer = self.layers.get(&id)?;
        if layer.is_locked() || !matches!(layer.kind(), LayerKind::Raster(_)) {
            return None;
        }
        let mut changes = if self.strokes.contains_key(&author) {
            self.end_stroke(author).unwrap_or_default()
        } else {
            Vec::new()
        };
        changes.extend(self.ensure_cel(id, frame));
        let offset = self.cel_vector(id, frame)?;
        self.strokes.insert(
            author,
            StrokeBuffer::new(id, frame, offset, color, opacity, brush, selection),
        );
        Some(changes)
    }

    fn add_stroke_samples(&mut self, author: Participant, samples: &[StrokeSample]) -> bool {
        let Some(stroke) = self.strokes.get_mut(&author) else {
            return false;
        };
        let touched = stroke.add_samples(samples);
        let offset = stroke.offset();
        self.mark_raster_tiles_dirty(offset, touched);
        true
    }

    pub fn preview_stroke(&mut self, samples: &[StrokeSample]) {
        let Some(stroke) = self.strokes.get_mut(&self.participant) else {
            return;
        };
        let touched = stroke.preview(samples);
        let offset = stroke.offset();
        self.mark_raster_tiles_dirty(offset, touched);
    }

    fn clear_tentative(&mut self, author: Participant) {
        let Some(stroke) = self.strokes.get_mut(&author) else {
            return;
        };
        let cleared = stroke.clear_tentative();
        let offset = stroke.offset();
        self.mark_raster_tiles_dirty(offset, cleared);
    }

    #[must_use]
    fn end_stroke(&mut self, author: Participant) -> Option<Vec<Change>> {
        self.clear_tentative(author);
        let stroke = self.strokes.remove(&author)?;
        if stroke.is_mask() {
            return Some(self.end_mask_stroke(stroke));
        }
        let points: Vec<_> = stroke.tile_points().collect();
        let mut changes = Vec::new();
        by_depth!(self.depth, self.commit_stroke::<P>(&stroke, &points, &mut changes));
        self.mark_raster_tiles_dirty(stroke.offset(), points);
        Some(changes)
    }

    fn commit_stroke<P: Color>(&mut self, stroke: &StrokeBuffer, points: &[TileGridPoint], changes: &mut Vec<Change>) {
        if let Some(cel) = self.cel_ref::<P>(stroke.layer(), stroke.frame()) {
            changes.push(Change::Tiles {
                layer: stroke.layer(),
                frame: stroke.frame(),
                tiles: P::wrap_tiles(
                    points
                        .iter()
                        .map(|point| (*point, cel.tile(*point).cloned()))
                        .collect(),
                ),
            });
        }
        if let Some(LayerKind::Raster(raster)) =
            self.layers.get_mut(&stroke.layer()).map(Layer::kind_mut)
            && let Some(cel) = P::raster_mut(raster).and_then(|raster| raster.cel_at_mut(stroke.frame()))
        {
            for point in points {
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
    }

    fn cancel_stroke(&mut self, author: Participant) -> bool {
        self.clear_tentative(author);
        let Some(stroke) = self.strokes.remove(&author) else {
            return false;
        };
        let points: Vec<_> = stroke.tile_points().collect();
        self.mark_raster_tiles_dirty(stroke.offset(), points);
        true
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

    pub fn depth(&self) -> Depth {
        self.depth
    }

    pub(crate) fn set_depth(&mut self, depth: Depth) {
        self.depth = depth;
        self.projections = Projections::new(depth);
    }

    pub fn projection_tile(&self, point: ProjectionTilePoint) -> Option<ProjectionPixels<'_>> {
        self.projections.tile(0, point)
    }

    pub fn update_projection_tiles(&mut self, level: u32, min: ProjectionTilePoint, max: ProjectionTilePoint) {
        if level > 0 {
            let points = self.projections.levels_missing(level, min, max);
            if !points.is_empty() {
                let mut projections = std::mem::replace(&mut self.projections, Projections::new(self.depth));
                projections.update_levels(self, level, &points);
                self.projections = projections;
            }
            return;
        }
        let points = self.projections.dirty_in(min, max);
        if points.is_empty() {
            return;
        }
        let mut projections = std::mem::replace(&mut self.projections, Projections::new(self.depth));
        projections.update_points(self, &points, None);
        self.projections = projections;
    }

    pub fn focus_projection(&mut self, level: u32, min: ProjectionTilePoint, max: ProjectionTilePoint) {
        let span = (PROJECTION_TILE_SIZE as u64) << level.min(32);
        let columns = (self.size.width as u64).div_ceil(span) as i32;
        let rows = (self.size.height as u64).div_ceil(span) as i32;
        let clamp = |point: ProjectionTilePoint| {
            ProjectionTilePoint::new(point.x.clamp(0, columns), point.y.clamp(0, rows))
        };
        let (min, max) = (clamp(min), clamp(max));
        if level == 0 {
            self.projections.focus(min, max, true);
            return;
        }
        self.projections.focus_level(level, min, max);
        let scale = |point: ProjectionTilePoint| {
            ProjectionTilePoint::new(
                ((point.x as i64) << level.min(32)).min(i32::MAX as i64) as i32,
                ((point.y as i64) << level.min(32)).min(i32::MAX as i64) as i32,
            )
        };
        self.projections.focus(scale(min), scale(max), false);
    }

    pub fn work_projection(&mut self, level: u32, budget: Duration) -> bool {
        if level > 0 {
            return false;
        }
        let mut points = self.projections.pending();
        if points.is_empty() {
            return false;
        }
        let deadline = Instant::now() + budget;
        let total = points.len();
        points.truncate(projection::workers() * 64);
        let mut projections = std::mem::replace(&mut self.projections, Projections::new(self.depth));
        projections.update_points(self, &points, Some(deadline));
        self.projections = projections;
        total > points.len() || points.iter().any(|point| self.projections.is_dirty(*point))
    }

    pub fn reduced_tile(&mut self, level: u32, point: ProjectionTilePoint) -> Option<ProjectionPixels<'_>> {
        self.update_projection_tiles(level, point, ProjectionTilePoint::new(point.x + 1, point.y + 1));
        self.projections.tile(level, point)
    }

    pub fn retain_levels(&mut self, levels: &[u32]) {
        self.projections.retain(levels);
        for layer in self.layers.values_mut() {
            if let LayerKind::Raster(raster) = layer.kind_mut() {
                raster.retain_reduced(levels);
            }
            if let Some(mask) = layer.mask_mut() {
                mask.cel_mut().retain_reduced(levels);
            }
            if let Some(state) = layer.effect_state_mut() {
                state.retain_levels(levels);
            }
        }
    }

    pub(crate) fn set_layer_name(&mut self, id: LayerId, name: String) -> bool {
        self.edit_layer(id, false, |layer| layer.set_name(name))
    }

    pub(crate) fn set_layer_locked(&mut self, id: LayerId, is_locked: bool) -> bool {
        self.edit_layer(id, false, |layer| layer.set_locked(is_locked))
    }

    pub(crate) fn set_layer_visible(&mut self, id: LayerId, is_visible: bool) -> bool {
        self.edit_layer(id, true, |layer| layer.set_visible(is_visible))
    }

    pub(crate) fn set_layer_opacity(&mut self, id: LayerId, opacity: u8) -> bool {
        self.edit_layer(id, true, |layer| layer.set_opacity(opacity))
    }

    pub(crate) fn set_layer_blend_mode(&mut self, id: LayerId, blend_mode: BlendMode) -> bool {
        self.edit_layer(id, true, |layer| layer.set_blend_mode(blend_mode))
    }

    pub(crate) fn set_layer_clipped(&mut self, id: LayerId, is_clipped: bool) -> bool {
        self.edit_layer(id, true, |layer| layer.set_clipped(is_clipped))
    }

    pub(crate) fn set_mask_enabled(&mut self, id: LayerId, is_enabled: bool) -> bool {
        if self.layer(id).and_then(Layer::mask).is_none() {
            return false;
        }
        self.edit_layer(id, true, |layer| {
            if let Some(mask) = layer.mask_mut() {
                mask.set_enabled(is_enabled);
            }
        })
    }

    pub(crate) fn set_adjustment(&mut self, id: LayerId, adjustment: Adjustment) -> bool {
        if !matches!(self.layers.get(&id).map(Layer::kind), Some(LayerKind::Adjustment(_))) {
            return false;
        }
        self.edit_layer(id, true, |layer| {
            if let LayerKind::Adjustment(current) = layer.kind_mut() {
                *current = crate::layer::adjustment::AdjustmentLayer::new(adjustment);
            }
        })
    }

    pub(crate) fn set_layer_effects(&mut self, id: LayerId, effects: LayerEffects) -> bool {
        if matches!(self.layers.get(&id).map(Layer::kind), None | Some(LayerKind::Adjustment(_))) {
            return false;
        }
        self.mark_layer_dirty(id);
        self.edit_layer(id, true, |layer| layer.set_effects(effects))
    }

    pub(crate) fn set_group_pass_through(&mut self, id: LayerId, is_pass_through: bool) -> bool {
        if !self.is_group(id) {
            return false;
        }
        self.edit_layer(id, true, |layer| {
            if let LayerKind::Group(group) = layer.kind_mut() {
                group.set_pass_through(is_pass_through);
            }
        })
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
                crate::with_raster!(raster, raster => {
                    if let Some(cel) = raster.cel_at(self.current_frame) {
                        self.collect_cel_tiles(cel, tiles);
                    }
                })
            }
            LayerKind::Group(group) => {
                for child in group.children() {
                    self.collect_layer_tiles(*child, tiles);
                }
            }
            LayerKind::Solid(_) | LayerKind::Adjustment(_) => {
                for y in 0..rows {
                    for x in 0..columns {
                        tiles.insert(ProjectionTilePoint::new(x, y));
                    }
                }
            }
        }
    }

    fn collect_cel_tiles<P: Pixel>(&self, cel: &RasterCel<P>, tiles: &mut HashSet<ProjectionTilePoint>) {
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

    fn fills_canvas(&self, id: LayerId) -> bool {
        match self.layers.get(&id).map(Layer::kind) {
            Some(LayerKind::Solid(_) | LayerKind::Adjustment(_)) => true,
            Some(LayerKind::Group(group)) => group.children().iter().any(|child| self.fills_canvas(*child)),
            _ => false,
        }
    }

    fn mark_layer_dirty(&mut self, id: LayerId) {
        if self.fills_canvas(id) || self.clipped_above(id).into_iter().any(|clipped| self.fills_canvas(clipped)) {
            self.mark_all_dirty();
            return;
        }
        let mut tiles = HashSet::new();
        self.collect_layer_tiles(id, &mut tiles);
        for clipped in self.clipped_above(id) {
            self.collect_layer_tiles(clipped, &mut tiles);
        }
        self.mark_tiles_dirty(tiles);
    }

    fn clipped_above(&self, id: LayerId) -> Vec<LayerId> {
        let Some(siblings) = self.parent(id).and_then(|parent| self.children(parent)) else {
            return Vec::new();
        };
        let Some(position) = siblings.iter().position(|child| *child == id) else {
            return Vec::new();
        };
        siblings[position + 1..]
            .iter()
            .take_while(|child| self.layers.get(child).is_some_and(Layer::is_clipped))
            .copied()
            .collect()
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

    pub fn color_space(&self) -> ColorSpace {
        self.color_space
    }

    pub fn ppi(&self) -> f64 {
        self.ppi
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

    #[must_use]
    fn add_layer(
        &mut self,
        author: Participant,
        id: LayerId,
        layer: Layer,
        parent: Option<LayerId>,
        above: Option<LayerId>,
    ) -> Option<Vec<Change>> {
        if id.participant() != author.0 || self.layers.contains_key(&id) {
            return None;
        }
        if parent.is_some_and(|parent| !self.is_attached(parent)) {
            return None;
        }
        let Some(children) = self.children_mut(parent) else {
            return None;
        };
        let index = position_above(children, above);
        children.insert(index, id);
        let next = self.next_sequence.entry(author).or_insert(0);
        *next = (*next).max(id.sequence().saturating_add(1));
        self.layers.insert(id, layer);
        self.mark_layer_dirty(id);
        self.push_event(DocumentEvent::LayersChanged);
        if self.active_layer.is_none() {
            let chosen = Some(id)
                .filter(|id| !self.is_group(*id))
                .or_else(|| self.automatic_layer(None));
            self.change_active_layer(chosen);
        }
        Some(vec![
            Change::Created { id, layer: None },
            Change::Place { id, place: None },
        ])
    }

    pub fn put_tile(&mut self, pixels: TilePixels) -> TileHash {
        self.tile_store.put(pixels)
    }

    #[must_use]
    fn paste_layer(
        &mut self,
        author: Participant,
        id: LayerId,
        parent: Option<LayerId>,
        above: Option<LayerId>,
        layer: &NewLayer,
        frame: u32,
        offset: (i32, i32),
        tiles: &[(TileGridPoint, TileHash)],
    ) -> Option<Vec<Change>> {
        if frame >= self.frame_count || !matches!(layer.kind, NewLayerKind::Raster { .. }) {
            return None;
        }
        let raster = by_depth!(self.depth, self.pasted_raster::<P>(frame, offset, tiles))?;
        let mut built = layer.build(self.depth);
        *built.kind_mut() = LayerKind::Raster(raster);
        self.add_layer(author, id, built, parent, above)
    }

    fn pasted_raster<P: Color>(&self, frame: u32, offset: (i32, i32), tiles: &[(TileGridPoint, TileHash)]) -> Option<AnyRaster> {
        let mut cel = RasterCel::<P>::new();
        cel.set_offset(DocumentVector::new(offset.0, offset.1));
        for (point, hash) in tiles {
            let pixels = P::from_tile_pixels(self.tile_store.get(hash)?)?;
            cel.set_tile(*point, RasterTile::Pixels(pixels));
        }
        let mut spans = Vec::new();
        if let Some(gap) = NonZeroU32::new(frame) {
            spans.push(RasterSpan::new(gap, None));
        }
        spans.push(RasterSpan::new(NonZeroU32::MIN, Some(cel)));
        Some(P::wrap(Raster::new(spans)))
    }

    fn is_group(&self, id: LayerId) -> bool {
        matches!(self.layer(id).map(Layer::kind), Some(LayerKind::Group(_)))
    }

    fn change_active_layer(&mut self, active: Option<LayerId>) {
        if self.active_layer != active {
            self.active_layer = active;
            self.mask_editing = false;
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

    #[must_use]
    fn remove_layer(&mut self, id: LayerId) -> Option<Change> {
        if !self.is_attached(id) {
            return None;
        }
        let Some(parent) = self.parent(id) else {
            return None;
        };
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
        let Some(place) = removed_at else {
            return None;
        };
        self.push_event(DocumentEvent::LayersChanged);
        if removes_active {
            let chosen = self.automatic_layer(removed_at);
            self.change_active_layer(chosen);
        }
        Some(Change::Place {
            id,
            place: Some(place),
        })
    }

    #[must_use]
    fn move_layer(
        &mut self,
        id: LayerId,
        parent: Option<LayerId>,
        above: Option<LayerId>,
    ) -> Option<Change> {
        if !self.is_attached(id) {
            return None;
        }
        let Some(old_parent) = self.parent(id) else {
            return None;
        };
        if let Some(target) = parent {
            if !self.is_attached(target) {
                return None;
            }
            if !matches!(self.layer(target).map(Layer::kind), Some(LayerKind::Group(_))) {
                return None;
            }
            if self.is_self_or_descendant(target, id) {
                return None;
            }
        }

        let Some(old_index) = self
            .children(old_parent)
            .and_then(|children| children.iter().position(|child| *child == id))
        else {
            return None;
        };
        self.mark_layer_dirty(id);
        if let Some(children) = self.children_mut(old_parent) {
            children.remove(old_index);
        }
        let Some(children) = self.children_mut(parent) else {
            return None;
        };
        let index = position_above(children, above);
        children.insert(index, id);
        self.mark_layer_dirty(id);
        self.push_event(DocumentEvent::LayersChanged);
        Some(Change::Place {
            id,
            place: Some((old_parent, old_index)),
        })
    }

    pub fn is_attached(&self, mut id: LayerId) -> bool {
        loop {
            match self.parent(id) {
                Some(None) => return true,
                Some(Some(parent)) => id = parent,
                None => return false,
            }
        }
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

pub struct DocumentBuilder {
    document: Document,
}

impl DocumentBuilder {
    pub fn set_color_space(&mut self, color_space: ColorSpace) {
        self.document.color_space = color_space;
    }

    pub fn set_ppi(&mut self, ppi: f64) {
        if ppi.is_finite() && ppi > 0. {
            self.document.ppi = ppi;
        }
    }

    pub fn set_frame_count(&mut self, frame_count: u32) {
        self.document.set_frame_count(frame_count);
    }

    pub fn set_depth(&mut self, depth: Depth) {
        if self.document.layers.is_empty() {
            self.document.set_depth(depth);
        }
    }

    pub fn add_layer(&mut self, layer: Layer, parent: Option<LayerId>, index: usize) -> Option<LayerId> {
        if let LayerKind::Raster(raster) = layer.kind()
            && raster.depth() != self.document.depth
        {
            return None;
        }
        let id = self.document.next_layer_id();
        let author = self.document.participant;
        let above = self
            .document
            .children(parent)
            .and_then(|children| children[..index.min(children.len())].last().copied());
        self.document
            .add_layer(author, id, layer, parent, above)
            .map(|_| id)
    }

    pub fn build(mut self) -> Document {
        self.document.capture_base();
        self.document
    }
}

fn position_above(children: &[LayerId], above: Option<LayerId>) -> usize {
    above
        .and_then(|above| children.iter().position(|child| *child == above))
        .map_or(0, |position| position + 1)
}
