use std::collections::{HashMap, HashSet, VecDeque, hash_map::Entry};

use super::{Document, DocumentEvent, history::Change};
use crate::{
    brush::MAX_BRUSH_SIZE,
    layer::{
        LayerId, LayerKind,
        Layer,
        blend::BlendMode,
        raster::{AnyCel, AnyTiles, RASTER_TILE_SIZE, RasterCel, RasterTile},
    },
    operation::{FillOperation, LiquifyOperation, Participant, TransformFilter, TransformOperation},
    pixel::Color,
    projection::Compositor,
    selection::{PixelRect, Selection},
    space::{DocumentPoint, DocumentVector, TileGridPoint},
    stroke::StrokeColor,
    symmetry::{self, Symmetry},
};

const CHUNK: i32 = RASTER_TILE_SIZE as i32;

const MAX_DEST_CHUNKS: usize = 1 << 22;

type Chunk = (i32, i32);

type ChunkMap<V> = HashMap<Chunk, V, std::hash::BuildHasherDefault<ChunkHasher>>;

#[derive(Default)]
struct ChunkHasher(u64);

impl std::hash::Hasher for ChunkHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.write_u64(*byte as u64);
        }
    }

    fn write_i32(&mut self, value: i32) {
        self.write_u64(value as u32 as u64);
    }

    fn write_u64(&mut self, value: u64) {
        self.0 = (self.0.rotate_left(26) ^ value).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
}

const MAX_LIQUIFY_STEPS: u32 = 64;

#[derive(Default)]
pub(super) struct EditState {
    liquify: HashMap<Participant, Liquify>,
    preview: Option<(LayerId, u32, AnyCel)>,
}

#[derive(Clone)]
pub(super) struct Liquify {
    layer: LayerId,
    frame: u32,
    radius: f64,
    strength: f64,
    last: Option<DocumentPoint>,
    saved: AnyTiles,
    saved_points: HashSet<TileGridPoint>,
}

#[derive(Clone, PartialEq)]
pub enum CelPreview {
    Offset(i32, i32),
    Transform {
        selection: Option<Selection>,
        matrix: [f64; 6],
        filter: TransformFilter,
        symmetry: Option<Symmetry>,
    },
}

impl Document {
    pub(super) fn cel_ref<P: Color>(&self, layer: LayerId, frame: u32) -> Option<&RasterCel<P>> {
        match self.layers.get(&layer)?.kind() {
            LayerKind::Raster(raster) => P::raster(raster)?.cel_at(frame),
            _ => None,
        }
    }

    pub(super) fn cel_vector(&self, layer: LayerId, frame: u32) -> Option<DocumentVector> {
        match self.layers.get(&layer)?.kind() {
            LayerKind::Raster(raster) => crate::with_raster!(raster, raster => raster.cel_at(frame).map(RasterCel::offset)),
            _ => None,
        }
    }

    fn editable(&self, layer: LayerId, frame: u32) -> bool {
        frame < self.frame_count
            && self.layers.get(&layer).is_some_and(|layer| {
                !layer.is_locked() && matches!(layer.kind(), LayerKind::Raster(_))
            })
            && self.is_attached(layer)
    }

    fn cel_mut<P: Color>(&mut self, layer: LayerId, frame: u32) -> Option<&mut RasterCel<P>> {
        if !self.editable(layer, frame) {
            return None;
        }
        match self.layers.get_mut(&layer)?.kind_mut() {
            LayerKind::Raster(raster) => P::raster_mut(raster)?.cel_at_mut(frame),
            _ => None,
        }
    }

    fn cel_tiles<P: Color>(&self, layer: LayerId, frame: u32, tiles: &mut HashSet<crate::space::ProjectionTilePoint>) {
        if let Some(cel) = self.cel_ref::<P>(layer, frame) {
            self.collect_cel_tiles(cel, tiles);
        }
    }

    #[must_use]
    fn replace_cel<P: Color>(&mut self, layer: LayerId, frame: u32, cel: RasterCel<P>) -> Option<Change> {
        let mut tiles = HashSet::new();
        self.cel_tiles::<P>(layer, frame, &mut tiles);
        self.collect_cel_tiles(&cel, &mut tiles);
        let target = self.cel_mut::<P>(layer, frame)?;
        let previous = std::mem::replace(target, cel);
        self.mark_tiles_dirty(tiles);
        self.push_event(DocumentEvent::CelChanged { layer, frame });
        Some(Change::Cel {
            layer,
            frame,
            cel: P::wrap_cel(previous),
        })
    }

    fn finish_edit(&mut self, layer: LayerId, frame: u32, offset: DocumentVector, touched: Vec<TileGridPoint>) {
        if touched.is_empty() {
            return;
        }
        self.mark_raster_tiles_dirty(offset, touched);
        self.push_event(DocumentEvent::CelChanged { layer, frame });
    }

    #[must_use]
    pub(super) fn move_cel(&mut self, layer: LayerId, frame: u32, offset: (i32, i32)) -> Option<Vec<Change>> {
        by_depth!(self.depth, self.move_cel_as::<P>(layer, frame, offset))
    }

    fn move_cel_as<P: Color>(&mut self, layer: LayerId, frame: u32, offset: (i32, i32)) -> Option<Vec<Change>> {
        let cel = self.cel_ref::<P>(layer, frame)?;
        let mut moved = cel.duplicate();
        moved.set_offset(DocumentVector::new(offset.0, offset.1));
        self.replace_cel(layer, frame, moved).map(|change| vec![change])
    }

    #[must_use]
    pub(super) fn fill(&mut self, op: &FillOperation) -> Option<Vec<Change>> {
        by_depth!(self.depth, self.fill_as::<P>(op))
    }

    fn fill_as<P: Color>(&mut self, op: &FillOperation) -> Option<Vec<Change>> {
        if !self.editable(op.layer, op.frame) {
            return None;
        }
        let rect = PixelRect {
            x: 0,
            y: 0,
            width: self.size.width as i32,
            height: self.size.height as i32,
        };
        let (x, y) = op.seed;
        if x < 0 || y < 0 || x >= rect.width || y >= rect.height {
            return None;
        }
        let region = {
            let cel = self.cel_ref::<P>(op.layer, op.frame);
            let composite = (!op.reference.is_empty()).then(|| self.composite_reference::<P>(op));
            let reference = |area: PixelRect| match &composite {
                Some(composite) => composite.sample(area),
                None => cel_sample(cel, area),
            };
            let mut region = Flood::new(rect, &reference, (x, y), op.tolerance, op.gap).region((x, y));
            if let Some(symmetry) = self.bounded_symmetry(op.symmetry) {
                for copy in symmetry.transforms().into_iter().skip(1) {
                    let (sx, sy) = symmetry::map(copy, x as f64 + 0.5, y as f64 + 0.5);
                    let (sx, sy) = (sx.floor(), sy.floor());
                    if sx < 0. || sy < 0. || sx >= rect.width as f64 || sy >= rect.height as f64 {
                        continue;
                    }
                    let (sx, sy) = (sx as i32, sy as i32);
                    if region_at(&region, sx, sy) {
                        continue;
                    }
                    let more = Flood::new(rect, &reference, (sx, sy), op.tolerance, op.gap).region((sx, sy));
                    for (chunk, bits) in more {
                        match region.entry(chunk) {
                            Entry::Vacant(entry) => {
                                entry.insert(bits);
                            }
                            Entry::Occupied(mut entry) => entry.get_mut().union(&bits),
                        }
                    }
                }
            }
            region
        };
        let mut changes: Vec<Change> = self.ensure_cel(op.layer, op.frame).into_iter().collect();
        let cel = self.cel_mut::<P>(op.layer, op.frame)?;
        let offset = cel.offset();
        let mut rows = op.selection.as_ref().map(SelectionRows::new);
        let selection_bounds = op.selection.as_ref().map(|selection| selection.bounds());
        let mut points = Vec::with_capacity(region.len());
        for (chunk, bits) in &region {
            if matches!(bits, Bits::Uniform(false)) {
                continue;
            }
            if let Some(area) = chunk_rect(*chunk, rect) {
                points.extend(tile_range(area, offset));
            }
        }
        points.sort_unstable_by_key(|point| (point.y, point.x));
        points.dedup();
        let paint = |pixel: P| match op.color {
            StrokeColor::Paint(color) => P::over_straight(pixel, P::from_bgra8(color)),
            StrokeColor::Erase => P::TRANSPARENT,
        };
        let mut touched = Vec::new();
        let mut previous = Vec::new();
        for point in points {
            let area = tile_rect(point, offset);
            let Some(inner) = area.intersect(&rect) else {
                continue;
            };
            if let Some(bounds) = selection_bounds
                && bounds.and_then(|bounds| bounds.intersect(&inner)).is_none()
            {
                continue;
            }
            let full = inner == area
                && chunks_in(inner).all(|chunk| matches!(region.get(&chunk), Some(Bits::Uniform(true))))
                && rows.as_mut().is_none_or(|rows| rows.covers(inner));
            let value = match cel.tile(point) {
                None => Some(P::TRANSPARENT),
                Some(RasterTile::Uniform(pixel)) => Some(*pixel),
                Some(RasterTile::Pixels(_)) => None,
            };
            if full && let Some(value) = value {
                let painted = paint(value);
                if painted != value {
                    previous.push((point, cel.tile(point).cloned()));
                    cel.set_tile(point, RasterTile::Uniform(painted));
                    touched.push(point);
                }
                continue;
            }
            let before = cel.tile(point).cloned();
            let mut pixels = read(cel, inner);
            let mut index = 0;
            for y in inner.y..inner.bottom() {
                for x in inner.x..inner.right() {
                    if region_at(&region, x, y) && rows.as_mut().is_none_or(|rows| rows.contains(x, y)) {
                        pixels[index] = paint(pixels[index]);
                    }
                    index += 1;
                }
            }
            if !write(cel, inner, &pixels).is_empty() {
                previous.push((point, before));
                touched.push(point);
            }
        }
        changes.push(Change::Tiles {
            layer: op.layer,
            frame: op.frame,
            tiles: P::wrap_tiles(previous),
        });
        self.finish_edit(op.layer, op.frame, offset, touched);
        Some(changes)
    }

    fn composite_reference<'a, P: Color>(&'a self, op: &'a FillOperation) -> CompositeReference<'a, P> {
        let mut rasters = Vec::new();
        let mut simple = true;
        for id in &op.reference {
            let Some(layer) = self.layers.get(id) else {
                continue;
            };
            if layer.blend_mode() == BlendMode::Dissolve {
                simple = false;
            }
            match layer.kind() {
                LayerKind::Raster(raster) => rasters.extend(P::raster(raster).and_then(|raster| raster.cel_at(op.frame))),
                _ if Layer::active_mask(layer).is_some() => simple = false,
                _ => {}
            }
        }
        CompositeReference {
            compositor: Compositor::committed(self, op.frame, Some(&op.reference)),
            rasters,
            simple,
            empty: std::cell::Cell::new(None),
        }
    }

    fn shown_order(&self, ids: &[LayerId], order: &mut Vec<LayerId>) {
        for id in ids {
            let Some(layer) = self.layers.get(id).filter(|layer| layer.is_visible()) else {
                continue;
            };
            order.push(*id);
            if let LayerKind::Group(group) = layer.kind() {
                self.shown_order(group.children(), order);
            }
        }
    }

    #[must_use]
    pub(super) fn transform(&mut self, op: &TransformOperation) -> Option<Vec<Change>> {
        by_depth!(self.depth, self.transform_as::<P>(op))
    }

    fn transform_as<P: Color>(&mut self, op: &TransformOperation) -> Option<Vec<Change>> {
        if !self.editable(op.layer, op.frame) {
            return None;
        }
        let cel = self.cel_ref::<P>(op.layer, op.frame)?;
        let symmetry = self.bounded_symmetry(op.symmetry);
        let pieces = symmetric_pieces(op.selection.as_ref(), op.matrix, symmetry.as_ref());
        let result = transform_pieces(cel, &pieces, op.filter)?;
        self.replace_cel(op.layer, op.frame, result).map(|change| vec![change])
    }

    #[must_use]
    pub(super) fn apply_liquify(
        &mut self,
        author: Participant,
        op: &LiquifyOperation,
    ) -> Option<Vec<Change>> {
        match op {
            LiquifyOperation::Begin {
                layer,
                frame,
                size,
                strength,
            } => {
                self.edits.liquify.remove(&author);
                if !(1. ..=MAX_BRUSH_SIZE).contains(size) || !strength.is_finite() {
                    return None;
                }
                if !self.editable(*layer, *frame) {
                    return None;
                }
                let changes = self.ensure_cel(*layer, *frame).into_iter().collect();
                self.edits.liquify.insert(
                    author,
                    Liquify {
                        layer: *layer,
                        frame: *frame,
                        radius: size / 2.,
                        strength: strength.clamp(0., 1.),
                        last: None,
                        saved: AnyTiles::empty(self.depth),
                        saved_points: HashSet::new(),
                    },
                );
                Some(changes)
            }
            LiquifyOperation::Samples(points) => {
                let mut state = self.edits.liquify.remove(&author)?;
                let mut changes = Vec::new();
                let points: Vec<DocumentPoint> = points.iter().filter_map(|point| self.bounded(*point)).collect();
                for point in points {
                    if let Some(last) = state.last {
                        changes.extend(self.liquify_segment(&mut state, last, point));
                    }
                    state.last = Some(point);
                }
                self.edits.liquify.insert(author, state);
                Some(changes)
            }
            LiquifyOperation::End => self.edits.liquify.remove(&author).map(|_| Vec::new()),
            LiquifyOperation::Cancel => {
                let state = self.edits.liquify.remove(&author)?;
                Some(
                    self.restore_tiles(state.layer, state.frame, state.saved)
                        .into_iter()
                        .collect(),
                )
            }
        }
    }

    #[must_use]
    fn restore_tiles(&mut self, layer: LayerId, frame: u32, saved: AnyTiles) -> Option<Change> {
        by_depth!(self.depth, self.restore_tiles_as::<P>(layer, frame, saved))
    }

    fn restore_tiles_as<P: Color>(&mut self, layer: LayerId, frame: u32, saved: AnyTiles) -> Option<Change> {
        let saved = P::take_tiles(saved)?;
        if saved.is_empty() {
            return None;
        }
        let cel = self.cel_mut::<P>(layer, frame)?;
        let offset = cel.offset();
        let mut touched = Vec::with_capacity(saved.len());
        let mut previous = Vec::with_capacity(saved.len());
        for (point, tile) in saved {
            let old = match tile {
                Some(tile) => cel.set_tile(point, tile),
                None => cel.remove_tile(point),
            };
            previous.push((point, old));
            touched.push(point);
        }
        self.finish_edit(layer, frame, offset, touched);
        Some(Change::Tiles {
            layer,
            frame,
            tiles: P::wrap_tiles(previous),
        })
    }

    #[must_use]
    fn liquify_segment(
        &mut self,
        state: &mut Liquify,
        from: DocumentPoint,
        to: DocumentPoint,
    ) -> Vec<Change> {
        let dx = to.x - from.x;
        let dy = to.y - from.y;
        let length = (dx * dx + dy * dy).sqrt();
        let mut changes = Vec::new();
        if !(length > 0.) {
            return changes;
        }
        let steps = ((length / (state.radius * 0.25)).ceil() as u32).clamp(1, MAX_LIQUIFY_STEPS);
        let step = (dx / steps as f64, dy / steps as f64);
        for index in 1..=steps {
            let centre = (
                from.x + dx * index as f64 / steps as f64,
                from.y + dy * index as f64 / steps as f64,
            );
            changes.extend(self.liquify_dab(state, centre, step));
        }
        changes
    }

    #[must_use]
    fn liquify_dab(&mut self, state: &mut Liquify, centre: (f64, f64), movement: (f64, f64)) -> Option<Change> {
        by_depth!(self.depth, self.liquify_dab_as::<P>(state, centre, movement))
    }

    fn liquify_dab_as<P: Color>(
        &mut self,
        state: &mut Liquify,
        centre: (f64, f64),
        movement: (f64, f64),
    ) -> Option<Change> {
        let radius = state.radius;
        let Some(dest) = PixelRect::from_corners(
            (centre.0 - radius).floor() as i32,
            (centre.1 - radius).floor() as i32,
            (centre.0 + radius).ceil() as i32 + 1,
            (centre.1 + radius).ceil() as i32 + 1,
        ) else {
            return None;
        };
        let margin = (movement.0.abs().max(movement.1.abs())).ceil() as i32 + 2;
        let source = PixelRect {
            x: dest.x - margin,
            y: dest.y - margin,
            width: dest.width + 2 * margin,
            height: dest.height + 2 * margin,
        };
        let cel = self.cel_mut::<P>(state.layer, state.frame)?;
        let old = read(cel, source);
        let mut pixels = Vec::with_capacity(dest.area());
        let radius_squared = radius * radius;
        for y in dest.y..dest.bottom() {
            for x in dest.x..dest.right() {
                let qx = x as f64 + 0.5;
                let qy = y as f64 + 0.5;
                let distance = ((qx - centre.0) * (qx - centre.0) + (qy - centre.1) * (qy - centre.1))
                    / radius_squared;
                let index = ((y - source.y) * source.width + (x - source.x)) as usize;
                if distance >= 1. {
                    pixels.push(old[index]);
                    continue;
                }
                let falloff = (1. - distance) * (1. - distance) * state.strength;
                let u = qx - falloff * movement.0 - source.x as f64;
                let v = qy - falloff * movement.1 - source.y as f64;
                pixels.push(sample(
                    &old,
                    source.width as usize,
                    source.height as usize,
                    u,
                    v,
                    TransformFilter::Bilinear,
                ));
            }
        }
        let offset = cel.offset();
        let previous: Vec<_> = tile_range(dest, offset)
            .filter(|point| !state.saved_points.contains(point))
            .map(|point| (point, cel.tile(point).cloned()))
            .collect();
        let touched = write(cel, dest, &pixels);
        let mut first = Vec::new();
        let saved = P::tiles_mut(&mut state.saved)?;
        for (point, tile) in previous {
            if touched.contains(&point) {
                state.saved_points.insert(point);
                saved.push((point, tile.clone()));
                first.push((point, tile));
            }
        }
        self.finish_edit(state.layer, state.frame, offset, touched);
        (!first.is_empty()).then(|| Change::Tiles {
            layer: state.layer,
            frame: state.frame,
            tiles: P::wrap_tiles(first),
        })
    }

    pub(super) fn liquify_state(&self, author: Participant) -> Option<Liquify> {
        self.edits.liquify.get(&author).cloned()
    }

    pub(super) fn restore_liquify(&mut self, author: Participant, state: Option<Liquify>) {
        match state {
            Some(state) => self.edits.liquify.insert(author, state),
            None => self.edits.liquify.remove(&author),
        };
    }

    pub(super) fn liquifying(&self) -> bool {
        !self.edits.liquify.is_empty()
    }

    pub(super) fn liquify_active(&self, author: Participant) -> bool {
        self.edits.liquify.contains_key(&author)
    }

    pub(super) fn liquify_layer(&self, author: Participant) -> Option<LayerId> {
        self.edits.liquify.get(&author).map(|state| state.layer)
    }

    pub fn set_preview(&mut self, layer: LayerId, frame: u32, preview: CelPreview) -> bool {
        by_depth!(self.depth, self.set_preview_as::<P>(layer, frame, preview))
    }

    fn set_preview_as<P: Color>(&mut self, layer: LayerId, frame: u32, preview: CelPreview) -> bool {
        let cel = match (self.cel_ref::<P>(layer, frame), preview) {
            (Some(cel), CelPreview::Offset(x, y)) => {
                let mut moved = cel.duplicate();
                moved.set_offset(DocumentVector::new(x, y));
                Some(moved)
            }
            (
                Some(cel),
                CelPreview::Transform {
                    selection,
                    matrix,
                    filter,
                    symmetry,
                },
            ) => transform_pieces(cel, &symmetric_pieces(selection.as_ref(), matrix, symmetry.as_ref()), filter),
            (None, _) => None,
        };
        self.clear_preview();
        let Some(cel) = cel else {
            return false;
        };
        let mut tiles = HashSet::new();
        self.cel_tiles::<P>(layer, frame, &mut tiles);
        self.collect_cel_tiles(&cel, &mut tiles);
        self.edits.preview = Some((layer, frame, P::wrap_cel(cel)));
        self.mark_tiles_dirty(tiles);
        true
    }

    pub fn clear_preview(&mut self) {
        let Some((layer, frame, cel)) = self.edits.preview.take() else {
            return;
        };
        let mut tiles = HashSet::new();
        match &cel {
            AnyCel::Eight(cel) => {
                self.cel_tiles::<crate::pixel::Bgra8>(layer, frame, &mut tiles);
                self.collect_cel_tiles(cel, &mut tiles);
            }
            AnyCel::Sixteen(cel) => {
                self.cel_tiles::<crate::pixel::Bgra16>(layer, frame, &mut tiles);
                self.collect_cel_tiles(cel, &mut tiles);
            }
        }
        self.mark_tiles_dirty(tiles);
    }

    pub(crate) fn preview_cel<P: Color>(&self, layer: LayerId, frame: u32) -> Option<&RasterCel<P>> {
        match &self.edits.preview {
            Some((id, preview_frame, cel)) if *id == layer && *preview_frame == frame => P::cel(cel),
            _ => None,
        }
    }

    pub fn cel_offset(&self, layer: LayerId, frame: u32) -> Option<(i32, i32)> {
        let offset = self.cel_vector(layer, frame)?;
        Some((offset.x, offset.y))
    }

    pub fn can_edit(&self, layer: LayerId, frame: u32) -> bool {
        self.editable(layer, frame)
    }

    pub fn content_bounds(
        &self,
        layer: LayerId,
        frame: u32,
        selection: Option<&Selection>,
    ) -> Option<PixelRect> {
        by_depth!(self.depth, self.content_bounds_as::<P>(layer, frame, selection))
    }

    fn content_bounds_as<P: Color>(&self, layer: LayerId, frame: u32, selection: Option<&Selection>) -> Option<PixelRect> {
        let cel = self.cel_ref::<P>(layer, frame)?;
        match selection {
            Some(selection) => selection.bounds(),
            None => cel_content_bounds(cel),
        }
    }

    pub fn shown_layers(&self) -> Vec<LayerId> {
        let mut order = Vec::new();
        self.shown_order(&self.root, &mut order);
        order
    }
}

fn tile_range(rect: PixelRect, offset: DocumentVector) -> impl Iterator<Item = TileGridPoint> {
    let size = RASTER_TILE_SIZE as i32;
    let x0 = (rect.x - offset.x).div_euclid(size);
    let y0 = (rect.y - offset.y).div_euclid(size);
    let x1 = (rect.right() - 1 - offset.x).div_euclid(size);
    let y1 = (rect.bottom() - 1 - offset.y).div_euclid(size);
    (y0..=y1).flat_map(move |y| (x0..=x1).map(move |x| TileGridPoint::new(x, y)))
}

fn tile_rect(point: TileGridPoint, offset: DocumentVector) -> PixelRect {
    let size = RASTER_TILE_SIZE as i32;
    PixelRect {
        x: point.x * size + offset.x,
        y: point.y * size + offset.y,
        width: size,
        height: size,
    }
}

fn read<P: Color>(cel: &RasterCel<P>, rect: PixelRect) -> Vec<P> {
    let mut pixels = vec![P::TRANSPARENT; rect.area()];
    let offset = cel.offset();
    let size = RASTER_TILE_SIZE as i32;
    for point in tile_range(rect, offset) {
        let Some(tile) = cel.tile(point) else {
            continue;
        };
        let area = tile_rect(point, offset);
        let Some(overlap) = area.intersect(&rect) else {
            continue;
        };
        for y in overlap.y..overlap.bottom() {
            for x in overlap.x..overlap.right() {
                let target = ((y - rect.y) * rect.width + (x - rect.x)) as usize;
                pixels[target] = match tile {
                    RasterTile::Uniform(pixel) => *pixel,
                    RasterTile::Pixels(source) => {
                        source[((y - area.y) * size + (x - area.x)) as usize]
                    }
                };
            }
        }
    }
    pixels
}

fn write<P: Color>(cel: &mut RasterCel<P>, rect: PixelRect, pixels: &[P]) -> Vec<TileGridPoint> {
    let offset = cel.offset();
    let size = RASTER_TILE_SIZE as i32;
    let mut touched = Vec::new();
    for point in tile_range(rect, offset) {
        let area = tile_rect(point, offset);
        let Some(overlap) = area.intersect(&rect) else {
            continue;
        };
        let current = |x: i32, y: i32| match cel.tile(point) {
            Some(RasterTile::Uniform(pixel)) => *pixel,
            Some(RasterTile::Pixels(source)) => source[((y - area.y) * size + (x - area.x)) as usize],
            None => P::TRANSPARENT,
        };
        let source = |x: i32, y: i32| pixels[((y - rect.y) * rect.width + (x - rect.x)) as usize];
        let changed = (overlap.y..overlap.bottom())
            .any(|y| (overlap.x..overlap.right()).any(|x| current(x, y) != source(x, y)));
        if !changed {
            continue;
        }
        let target = cel.pixels_mut(point);
        for y in overlap.y..overlap.bottom() {
            for x in overlap.x..overlap.right() {
                target[((y - area.y) * size + (x - area.x)) as usize] = source(x, y);
            }
        }
        cel.purge_tile(point);
        touched.push(point);
    }
    touched
}

fn cel_content_bounds<P: Color>(cel: &RasterCel<P>) -> Option<PixelRect> {
    let offset = cel.offset();
    let size = RASTER_TILE_SIZE as i32;
    let mut bounds: Option<PixelRect> = None;
    for point in cel.tile_points() {
        let area = tile_rect(point, offset);
        let found = match cel.tile(point)? {
            RasterTile::Uniform(pixel) => (!pixel.is_transparent()).then_some(area),
            RasterTile::Pixels(pixels) => {
                let mut min = (size, size);
                let mut max = (-1, -1);
                for (index, pixel) in pixels.iter().enumerate() {
                    if pixel.is_transparent() {
                        continue;
                    }
                    let x = index as i32 % size;
                    let y = index as i32 / size;
                    min = (min.0.min(x), min.1.min(y));
                    max = (max.0.max(x), max.1.max(y));
                }
                PixelRect::from_corners(
                    area.x + min.0,
                    area.y + min.1,
                    area.x + max.0 + 1,
                    area.y + max.1 + 1,
                )
            }
        };
        if let Some(found) = found {
            bounds = Some(match bounds {
                Some(bounds) => bounds.union(&found),
                None => found,
            });
        }
    }
    bounds
}

pub fn map_point(matrix: [f64; 6], x: f64, y: f64) -> (f64, f64) {
    (
        matrix[0] * x + matrix[2] * y + matrix[4],
        matrix[1] * x + matrix[3] * y + matrix[5],
    )
}

pub fn transform_cel<P: Color>(
    cel: &RasterCel<P>,
    selection: Option<&Selection>,
    matrix: [f64; 6],
    filter: TransformFilter,
) -> Option<RasterCel<P>> {
    transform_pieces(cel, &[(selection.cloned(), matrix)], filter)
}

pub fn symmetric_pieces(
    selection: Option<&Selection>,
    matrix: [f64; 6],
    symmetry: Option<&Symmetry>,
) -> Vec<(Option<Selection>, [f64; 6])> {
    let (Some(selection), Some(symmetry)) = (selection, symmetry.filter(|symmetry| symmetry.is_valid())) else {
        return vec![(selection.cloned(), matrix)];
    };
    symmetry
        .transforms()
        .into_iter()
        .filter_map(|copy| {
            let inverse = symmetry::invert(copy)?;
            let shapes = selection.shapes.iter().map(|shape| symmetry::map_shape(copy, shape)).collect();
            Some((
                Some(Selection { shapes }),
                symmetry::multiply(copy, symmetry::multiply(matrix, inverse)),
            ))
        })
        .collect()
}

pub fn transform_pieces<P: Color>(
    cel: &RasterCel<P>,
    pieces: &[(Option<Selection>, [f64; 6])],
    filter: TransformFilter,
) -> Option<RasterCel<P>> {
    struct Lifted<P> {
        picked: Picked<P>,
        matrix: [f64; 6],
        dest: PixelRect,
    }
    let mut result = cel.duplicate();
    let mut lifted = Vec::with_capacity(pieces.len());
    for (selection, matrix) in pieces {
        let matrix = *matrix;
        if matrix.iter().any(|value| !value.is_finite()) {
            return None;
        }
        let [a, b, c, d, _, _] = matrix;
        if a * d - b * c == 0. {
            return None;
        }
        let Some(source) = (match selection {
            Some(selection) => selection.bounds(),
            None => cel_content_bounds(cel),
        }) else {
            if pieces.len() == 1 {
                return None;
            }
            continue;
        };
        let mut rows = selection.as_ref().map(SelectionRows::new);
        let mut picked = Picked {
            source,
            chunks: HashMap::new(),
        };
        for chunk in occupied_chunks(cel, source) {
            let Some(rect) = chunk_rect(chunk, source) else {
                continue;
            };
            let mask = rows.as_mut().map(|rows| rows.mask(rect));
            let selected = |index: usize| mask.as_ref().is_none_or(|mask| mask[index]);
            let original = read(cel, rect);
            let chosen: Vec<P> = original
                .iter()
                .enumerate()
                .map(|(index, pixel)| if selected(index) { *pixel } else { P::TRANSPARENT })
                .collect();
            if chosen.iter().any(|pixel| !pixel.is_transparent()) {
                picked.chunks.insert(chunk, chosen);
            }
            let current = read(&result, rect);
            let remaining: Vec<P> = current
                .iter()
                .enumerate()
                .map(|(index, pixel)| if selected(index) { P::TRANSPARENT } else { *pixel })
                .collect();
            write(&mut result, rect, &remaining);
        }

        let corners = [
            (source.x as f64, source.y as f64),
            (source.right() as f64, source.y as f64),
            (source.x as f64, source.bottom() as f64),
            (source.right() as f64, source.bottom() as f64),
        ]
        .map(|(x, y)| map_point(matrix, x, y));
        let min_x = corners.iter().map(|p| p.0).fold(f64::INFINITY, f64::min);
        let min_y = corners.iter().map(|p| p.1).fold(f64::INFINITY, f64::min);
        let max_x = corners.iter().map(|p| p.0).fold(f64::NEG_INFINITY, f64::max);
        let max_y = corners.iter().map(|p| p.1).fold(f64::NEG_INFINITY, f64::max);
        let Some(dest) = PixelRect::from_corners(
            min_x.floor() as i32,
            min_y.floor() as i32,
            max_x.ceil() as i32,
            max_y.ceil() as i32,
        ) else {
            if pieces.len() == 1 {
                return None;
            }
            continue;
        };
        lifted.push(Lifted { picked, matrix, dest });
    }
    if lifted.is_empty() {
        return None;
    }
    let mut targets = Vec::with_capacity(lifted.len());
    for Lifted { picked, matrix, dest } in &lifted {
        targets.push(dest_chunks(picked, *matrix, *dest)?);
    }
    for (Lifted { picked, matrix, dest }, chunks) in lifted.iter().zip(targets) {
        let [a, b, c, d, e, f] = *matrix;
        let determinant = a * d - b * c;
        let source = picked.source;
        let render = |rect: PixelRect, result: &RasterCel<P>| {
            let mut below = read(result, rect);
            let mut changed = false;
            for y in rect.y..rect.bottom() {
                for x in rect.x..rect.right() {
                    let px = x as f64 + 0.5 - e;
                    let py = y as f64 + 0.5 - f;
                    let sx = (d * px - c * py) / determinant;
                    let sy = (a * py - b * px) / determinant;
                    let pixel = sample_with(
                        &|x, y| picked.at(x, y),
                        source.width as usize,
                        source.height as usize,
                        sx - source.x as f64,
                        sy - source.y as f64,
                        filter,
                    );
                    if !pixel.is_transparent() {
                        let index = ((y - rect.y) * rect.width + (x - rect.x)) as usize;
                        below[index] = P::over_straight(below[index], pixel);
                        changed = true;
                    }
                }
            }
            changed.then_some(below)
        };
        let rects: Vec<PixelRect> = chunks.iter().filter_map(|chunk| chunk_rect(*chunk, *dest)).collect();
        let batch = crate::projection::workers() * 8;
        for group in rects.chunks(batch) {
            let rendered = render_parallel(group, &result, &render);
            for (rect, below) in group.iter().zip(rendered) {
                if let Some(below) = below {
                    write(&mut result, *rect, &below);
                }
            }
        }
    }
    Some(result)
}

fn render_parallel<P: Color>(
    rects: &[PixelRect],
    result: &RasterCel<P>,
    render: &(dyn Fn(PixelRect, &RasterCel<P>) -> Option<Vec<P>> + Sync),
) -> Vec<Option<Vec<P>>> {
    let count = crate::projection::workers().min(rects.len());
    if count <= 1 {
        return rects.iter().map(|rect| render(*rect, result)).collect();
    }
    let per = rects.len().div_ceil(count);
    std::thread::scope(|scope| {
        let handles: Vec<_> = rects
            .chunks(per)
            .map(|part| scope.spawn(move || part.iter().map(|rect| render(*rect, result)).collect::<Vec<_>>()))
            .collect();
        handles
            .into_iter()
            .flat_map(|handle| handle.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic)))
            .collect()
    })
}

struct Picked<P> {
    source: PixelRect,
    chunks: HashMap<Chunk, Vec<P>>,
}

impl<P: Color> Picked<P> {
    fn at(&self, x: i64, y: i64) -> P {
        let x = x as i32 + self.source.x;
        let y = y as i32 + self.source.y;
        let chunk = (x.div_euclid(CHUNK), y.div_euclid(CHUNK));
        let Some(pixels) = self.chunks.get(&chunk) else {
            return P::TRANSPARENT;
        };
        let Some(rect) = chunk_rect(chunk, self.source) else {
            return P::TRANSPARENT;
        };
        pixels[((y - rect.y) * rect.width + (x - rect.x)) as usize]
    }
}

fn dest_chunks<P: Color>(picked: &Picked<P>, matrix: [f64; 6], dest: PixelRect) -> Option<Vec<Chunk>> {
    let mut keys: Vec<Chunk> = picked.chunks.keys().copied().collect();
    keys.sort_unstable_by_key(|chunk| (chunk.1, chunk.0));
    let mut ranges = Vec::with_capacity(keys.len());
    let mut total = 0usize;
    for chunk in keys {
        let Some(rect) = chunk_rect(chunk, picked.source) else {
            continue;
        };
        let corners = [
            (rect.x as f64 - 2., rect.y as f64 - 2.),
            (rect.right() as f64 + 2., rect.y as f64 - 2.),
            (rect.x as f64 - 2., rect.bottom() as f64 + 2.),
            (rect.right() as f64 + 2., rect.bottom() as f64 + 2.),
        ]
        .map(|(x, y)| map_point(matrix, x, y));
        let min_x = corners.iter().map(|p| p.0).fold(f64::INFINITY, f64::min);
        let min_y = corners.iter().map(|p| p.1).fold(f64::INFINITY, f64::min);
        let max_x = corners.iter().map(|p| p.0).fold(f64::NEG_INFINITY, f64::max);
        let max_y = corners.iter().map(|p| p.1).fold(f64::NEG_INFINITY, f64::max);
        let Some(area) = PixelRect::from_corners(
            (min_x.floor() as i32).saturating_sub(1),
            (min_y.floor() as i32).saturating_sub(1),
            (max_x.ceil() as i32).saturating_add(1),
            (max_y.ceil() as i32).saturating_add(1),
        )
        .and_then(|area| area.intersect(&dest)) else {
            continue;
        };
        let columns = (area.right() - 1).div_euclid(CHUNK) as i64 - area.x.div_euclid(CHUNK) as i64 + 1;
        let lines = (area.bottom() - 1).div_euclid(CHUNK) as i64 - area.y.div_euclid(CHUNK) as i64 + 1;
        total = total.saturating_add((columns * lines) as usize);
        if total > MAX_DEST_CHUNKS * 4 {
            return None;
        }
        ranges.push(area);
    }
    let mut chunks = HashSet::new();
    for area in ranges {
        chunks.extend(chunks_in(area));
        if chunks.len() > MAX_DEST_CHUNKS {
            return None;
        }
    }
    let mut chunks: Vec<Chunk> = chunks.into_iter().collect();
    chunks.sort_unstable_by_key(|chunk| (chunk.1, chunk.0));
    Some(chunks)
}

fn occupied_chunks<P: Color>(cel: &RasterCel<P>, source: PixelRect) -> Vec<Chunk> {
    let offset = cel.offset();
    let columns = (source.right() - 1).div_euclid(CHUNK) as i64 - source.x.div_euclid(CHUNK) as i64 + 1;
    let lines = (source.bottom() - 1).div_euclid(CHUNK) as i64 - source.y.div_euclid(CHUNK) as i64 + 1;
    let mut chunks: Vec<Chunk> = if (cel.tile_count() as i64) < columns * lines {
        let mut found = HashSet::new();
        for point in cel.tile_points() {
            if let Some(area) = tile_rect(point, offset).intersect(&source) {
                found.extend(chunks_in(area));
            }
        }
        found.into_iter().collect()
    } else {
        chunks_in(source)
            .filter(|chunk| {
                chunk_rect(*chunk, source).is_some_and(|rect| {
                    let (min, max) = tile_bounds(rect, offset);
                    cel.has_tiles(min, max)
                })
            })
            .collect()
    };
    chunks.sort_unstable_by_key(|chunk| (chunk.1, chunk.0));
    chunks
}

fn tile_bounds(rect: PixelRect, offset: DocumentVector) -> (TileGridPoint, TileGridPoint) {
    (
        TileGridPoint::new((rect.x - offset.x).div_euclid(CHUNK), (rect.y - offset.y).div_euclid(CHUNK)),
        TileGridPoint::new(
            (rect.right() - 1 - offset.x).div_euclid(CHUNK) + 1,
            (rect.bottom() - 1 - offset.y).div_euclid(CHUNK) + 1,
        ),
    )
}

fn chunk_rect(chunk: Chunk, bounds: PixelRect) -> Option<PixelRect> {
    PixelRect {
        x: chunk.0 * CHUNK,
        y: chunk.1 * CHUNK,
        width: CHUNK,
        height: CHUNK,
    }
    .intersect(&bounds)
}

fn chunks_in(rect: PixelRect) -> impl Iterator<Item = Chunk> {
    let (x0, x1) = (rect.x.div_euclid(CHUNK), (rect.right() - 1).div_euclid(CHUNK));
    let (y0, y1) = (rect.y.div_euclid(CHUNK), (rect.bottom() - 1).div_euclid(CHUNK));
    (y0..=y1).flat_map(move |y| (x0..=x1).map(move |x| (x, y)))
}

fn sample<P: Color>(pixels: &[P], width: usize, height: usize, u: f64, v: f64, filter: TransformFilter) -> P {
    sample_with(&|x, y| pixels[y as usize * width + x as usize], width, height, u, v, filter)
}

fn sample_with<P: Color>(
    pixel_at: &dyn Fn(i64, i64) -> P,
    width: usize,
    height: usize,
    u: f64,
    v: f64,
    filter: TransformFilter,
) -> P {
    let at = |x: i64, y: i64| {
        if x < 0 || y < 0 || x >= width as i64 || y >= height as i64 {
            P::TRANSPARENT
        } else {
            pixel_at(x, y)
        }
    };
    match filter {
        TransformFilter::Nearest => at(u.floor() as i64, v.floor() as i64),
        TransformFilter::Bilinear => {
            let u = u - 0.5;
            let v = v - 0.5;
            let x0 = u.floor();
            let y0 = v.floor();
            let fx = u - x0;
            let fy = v - y0;
            let (x0, y0) = (x0 as i64, y0 as i64);
            let mut sum = [0f64; 4];
            for (dx, dy, weight) in [
                (0, 0, (1. - fx) * (1. - fy)),
                (1, 0, fx * (1. - fy)),
                (0, 1, (1. - fx) * fy),
                (1, 1, fx * fy),
            ] {
                if weight <= 0. {
                    continue;
                }
                let [b, g, r, a] = at(x0 + dx, y0 + dy).channels();
                let alpha = a as f64 * weight;
                sum[0] += b as f64 * alpha;
                sum[1] += g as f64 * alpha;
                sum[2] += r as f64 * alpha;
                sum[3] += alpha;
            }
            if sum[3] <= 0. {
                return P::TRANSPARENT;
            }
            let max = P::MAX as f64;
            let channel = |value: f64| (value / sum[3]).round().clamp(0., max) as u32;
            P::from_channels([
                channel(sum[0]),
                channel(sum[1]),
                channel(sum[2]),
                sum[3].round().clamp(0., max) as u32,
            ])
        }
    }
}

enum Sample<P> {
    Uniform(P),
    Pixels(Vec<P>),
}

fn cel_sample<P: Color>(cel: Option<&RasterCel<P>>, rect: PixelRect) -> Sample<P> {
    let Some(cel) = cel else {
        return Sample::Uniform(P::TRANSPARENT);
    };
    let mut value = None;
    for point in tile_range(rect, cel.offset()) {
        let pixel = match cel.tile(point) {
            None => P::TRANSPARENT,
            Some(RasterTile::Uniform(pixel)) => *pixel,
            Some(RasterTile::Pixels(_)) => return Sample::Pixels(read(cel, rect)),
        };
        match value {
            None => value = Some(pixel),
            Some(found) if found != pixel => return Sample::Pixels(read(cel, rect)),
            Some(_) => {}
        }
    }
    Sample::Uniform(value.unwrap_or(P::TRANSPARENT))
}

struct CompositeReference<'a, P> {
    compositor: Compositor<'a, P>,
    rasters: Vec<&'a RasterCel<P>>,
    simple: bool,
    empty: std::cell::Cell<Option<Option<P>>>,
}

impl<P: Color> CompositeReference<'_, P> {
    fn sample(&self, rect: PixelRect) -> Sample<P> {
        let blank = self.simple
            && self.rasters.iter().all(|cel| {
                let (min, max) = tile_bounds(rect, cel.offset());
                !cel.has_tiles(min, max)
            });
        if blank && let Some(Some(value)) = self.empty.get() {
            return Sample::Uniform(value);
        }
        let pixels = self.compositor.read(rect);
        let first = pixels[0];
        let uniform = pixels.iter().all(|pixel| *pixel == first);
        if blank && self.empty.get().is_none() {
            self.empty.set(Some(uniform.then_some(first)));
        }
        if uniform {
            Sample::Uniform(first)
        } else {
            Sample::Pixels(pixels)
        }
    }
}

#[derive(Clone)]
enum Bits {
    Uniform(bool),
    Rows(Box<[u64; CHUNK as usize]>),
}

impl Bits {
    fn build(width: i32, height: i32, value: impl Fn(i32, i32) -> bool) -> Self {
        let mut rows = Box::new([0u64; CHUNK as usize]);
        let mut count = 0;
        for y in 0..height {
            let mut row = 0u64;
            for x in 0..width {
                if value(x, y) {
                    row |= 1 << x;
                    count += 1;
                }
            }
            rows[y as usize] = row;
        }
        if count == 0 {
            Bits::Uniform(false)
        } else if count == width * height {
            Bits::Uniform(true)
        } else {
            Bits::Rows(rows)
        }
    }

    fn get(&self, x: i32, y: i32) -> bool {
        match self {
            Bits::Uniform(value) => *value,
            Bits::Rows(rows) => rows[y as usize] >> x & 1 == 1,
        }
    }

    fn set(&mut self, x: i32, y: i32) {
        match self {
            Bits::Uniform(true) => {}
            Bits::Uniform(false) => {
                let mut rows = Box::new([0u64; CHUNK as usize]);
                rows[y as usize] |= 1 << x;
                *self = Bits::Rows(rows);
            }
            Bits::Rows(rows) => rows[y as usize] |= 1 << x,
        }
    }

    fn union(&mut self, other: &Bits) {
        match (&mut *self, other) {
            (Bits::Uniform(true), _) | (_, Bits::Uniform(false)) => {}
            (_, Bits::Uniform(true)) => *self = Bits::Uniform(true),
            (Bits::Uniform(false), other) => *self = other.clone(),
            (Bits::Rows(rows), Bits::Rows(more)) => {
                for (row, extra) in rows.iter_mut().zip(more.iter()) {
                    *row |= extra;
                }
            }
        }
    }
}

fn region_at(region: &ChunkMap<Bits>, x: i32, y: i32) -> bool {
    region
        .get(&(x.div_euclid(CHUNK), y.div_euclid(CHUNK)))
        .is_some_and(|bits| bits.get(x.rem_euclid(CHUNK), y.rem_euclid(CHUNK)))
}

struct SelectionRows<'a> {
    selection: &'a Selection,
    rows: HashMap<i32, Vec<(i64, i64)>>,
}

impl<'a> SelectionRows<'a> {
    fn new(selection: &'a Selection) -> Self {
        Self {
            selection,
            rows: HashMap::new(),
        }
    }

    fn row(&mut self, y: i32) -> &[(i64, i64)] {
        let selection = self.selection;
        self.rows.entry(y).or_insert_with(|| selection.row_intervals(y))
    }

    fn contains(&mut self, x: i32, y: i32) -> bool {
        let x = x as i64;
        let row = self.row(y);
        let index = row.partition_point(|interval| interval.1 <= x);
        row.get(index).is_some_and(|interval| interval.0 <= x)
    }

    fn covers(&mut self, rect: PixelRect) -> bool {
        (rect.y..rect.bottom()).all(|y| {
            let (start, end) = (rect.x as i64, rect.right() as i64);
            let row = self.row(y);
            let index = row.partition_point(|interval| interval.1 <= start);
            row.get(index).is_some_and(|interval| interval.0 <= start && interval.1 >= end)
        })
    }

    fn mask(&mut self, rect: PixelRect) -> Vec<bool> {
        let mut mask = vec![false; rect.area()];
        let width = rect.width as i64;
        for (index, line) in mask.chunks_mut(rect.width.max(1) as usize).enumerate() {
            for &(start, end) in self.row(rect.y + index as i32) {
                let start = (start - rect.x as i64).clamp(0, width);
                let end = (end - rect.x as i64).clamp(0, width);
                line[start as usize..end as usize].fill(true);
            }
        }
        mask
    }
}

struct Flood<'a, P> {
    bounds: PixelRect,
    reference: &'a dyn Fn(PixelRect) -> Sample<P>,
    target: P,
    tolerance: u8,
    gap: u8,
    open: ChunkMap<Bits>,
    walls: ChunkMap<Bits>,
    through_walls: bool,
}

impl<'a, P: Color> Flood<'a, P> {
    fn new(
        bounds: PixelRect,
        reference: &'a dyn Fn(PixelRect) -> Sample<P>,
        seed: (i32, i32),
        tolerance: u8,
        gap: u8,
    ) -> Self {
        let chunk = (seed.0.div_euclid(CHUNK), seed.1.div_euclid(CHUNK));
        let rect = chunk_rect(chunk, bounds).unwrap_or(bounds);
        let target = match reference(rect) {
            Sample::Uniform(pixel) => pixel,
            Sample::Pixels(pixels) => pixels[((seed.1 - rect.y) * rect.width + (seed.0 - rect.x)) as usize],
        };
        let mut flood = Self {
            bounds,
            reference,
            target,
            tolerance,
            gap,
            open: ChunkMap::default(),
            walls: ChunkMap::default(),
            through_walls: false,
        };
        flood.through_walls = gap > 0 && flood.wall_at(seed.0, seed.1);
        flood
    }

    fn inside(&self, chunk: Chunk) -> bool {
        chunk.0 >= 0
            && chunk.1 >= 0
            && chunk.0 < (self.bounds.width + CHUNK - 1) / CHUNK
            && chunk.1 < (self.bounds.height + CHUNK - 1) / CHUNK
    }

    fn open_chunk(&mut self, chunk: Chunk) -> &Bits {
        if !self.open.contains_key(&chunk) {
            let bits = match chunk_rect(chunk, self.bounds) {
                None => Bits::Uniform(false),
                Some(rect) => {
                    let target = self.target;
                    let tolerance = self.tolerance;
                    let close = |pixel: P| pixel.near(target, tolerance);
                    match (self.reference)(rect) {
                        Sample::Uniform(pixel) => Bits::Uniform(close(pixel)),
                        Sample::Pixels(pixels) => Bits::build(rect.width, rect.height, |x, y| {
                            close(pixels[(y * rect.width + x) as usize])
                        }),
                    }
                }
            };
            self.open.insert(chunk, bits);
        }
        &self.open[&chunk]
    }

    fn open_at(&mut self, x: i32, y: i32) -> bool {
        self.open_chunk((x.div_euclid(CHUNK), y.div_euclid(CHUNK)))
            .get(x.rem_euclid(CHUNK), y.rem_euclid(CHUNK))
    }

    fn walls_chunk(&mut self, chunk: Chunk) -> &Bits {
        if !self.walls.contains_key(&chunk) {
            let bits = self.compute_walls(chunk);
            if matches!(bits, Bits::Uniform(false)) {
                return &Bits::Uniform(false);
            }
            self.walls.insert(chunk, bits);
        }
        &self.walls[&chunk]
    }

    fn compute_walls(&mut self, chunk: Chunk) -> Bits {
        let Some(rect) = chunk_rect(chunk, self.bounds) else {
            return Bits::Uniform(true);
        };
        if matches!(self.open_chunk(chunk), Bits::Uniform(false)) {
            return Bits::Uniform(true);
        }
        let gap = self.gap as i32;
        let halo = (gap + CHUNK - 1) / CHUNK;
        let mut clear = true;
        'scan: for dy in -halo..=halo {
            for dx in -halo..=halo {
                let near = (chunk.0 + dx, chunk.1 + dy);
                if self.inside(near) && !matches!(self.open_chunk(near), Bits::Uniform(true)) {
                    clear = false;
                    break 'scan;
                }
            }
        }
        if clear {
            return Bits::Uniform(false);
        }
        let Some(window) = (PixelRect {
            x: rect.x - gap,
            y: rect.y - gap,
            width: rect.width + 2 * gap,
            height: rect.height + 2 * gap,
        })
        .intersect(&self.bounds) else {
            return Bits::Uniform(false);
        };
        let (width, height) = (window.width as usize, window.height as usize);
        let mut walls = Vec::with_capacity(width * height);
        for y in window.y..window.bottom() {
            for x in window.x..window.right() {
                walls.push(!self.open_at(x, y));
            }
        }
        for step in 0..self.gap {
            let mut grown = walls.clone();
            for y in 0..height {
                for x in 0..width {
                    if !walls[y * width + x] {
                        continue;
                    }
                    for (dx, dy) in neighbours(step % 2 == 1) {
                        let nx = x as i64 + dx;
                        let ny = y as i64 + dy;
                        if nx >= 0 && ny >= 0 && (nx as usize) < width && (ny as usize) < height {
                            grown[ny as usize * width + nx as usize] = true;
                        }
                    }
                }
            }
            walls = grown;
        }
        Bits::build(rect.width, rect.height, |x, y| {
            walls[((y + rect.y - window.y) as usize) * width + (x + rect.x - window.x) as usize]
        })
    }

    fn wall_at(&mut self, x: i32, y: i32) -> bool {
        self.walls_chunk((x.div_euclid(CHUNK), y.div_euclid(CHUNK)))
            .get(x.rem_euclid(CHUNK), y.rem_euclid(CHUNK))
    }

    fn passable_full(&mut self, chunk: Chunk) -> bool {
        if self.gap == 0 || self.through_walls {
            matches!(self.open_chunk(chunk), Bits::Uniform(true))
        } else {
            matches!(self.walls_chunk(chunk), Bits::Uniform(false))
        }
    }

    fn passable_at(&mut self, x: i32, y: i32) -> bool {
        if self.gap == 0 || self.through_walls {
            self.open_at(x, y)
        } else {
            !self.wall_at(x, y)
        }
    }

    fn in_bounds(&self, x: i32, y: i32) -> bool {
        x >= 0 && y >= 0 && x < self.bounds.width && y < self.bounds.height
    }

    fn region(mut self, seed: (i32, i32)) -> ChunkMap<Bits> {
        let mut region: ChunkMap<Bits> = ChunkMap::default();
        let mut chunks = VecDeque::new();
        let mut pixels = VecDeque::new();
        let visit = |flood: &mut Self,
                         region: &mut ChunkMap<Bits>,
                         chunks: &mut VecDeque<Chunk>,
                         pixels: &mut VecDeque<(i32, i32)>,
                         x: i32,
                         y: i32| {
            let chunk = (x.div_euclid(CHUNK), y.div_euclid(CHUNK));
            if matches!(region.get(&chunk), Some(Bits::Uniform(true))) {
                return;
            }
            if !region.contains_key(&chunk) && flood.passable_full(chunk) {
                region.insert(chunk, Bits::Uniform(true));
                chunks.push_back(chunk);
                return;
            }
            if !flood.passable_at(x, y) {
                return;
            }
            let bits = region.entry(chunk).or_insert(Bits::Uniform(false));
            let (local_x, local_y) = (x.rem_euclid(CHUNK), y.rem_euclid(CHUNK));
            if bits.get(local_x, local_y) {
                return;
            }
            bits.set(local_x, local_y);
            pixels.push_back((x, y));
        };
        visit(&mut self, &mut region, &mut chunks, &mut pixels, seed.0, seed.1);
        loop {
            if let Some((x, y)) = pixels.pop_front() {
                for (nx, ny) in [(x - 1, y), (x + 1, y), (x, y - 1), (x, y + 1)] {
                    if self.in_bounds(nx, ny) {
                        visit(&mut self, &mut region, &mut chunks, &mut pixels, nx, ny);
                    }
                }
                continue;
            }
            let Some(chunk) = chunks.pop_front() else {
                break;
            };
            let Some(rect) = chunk_rect(chunk, self.bounds) else {
                continue;
            };
            for (dx, dy) in [(-1, 0), (1, 0), (0, -1), (0, 1)] {
                let next = (chunk.0 + dx, chunk.1 + dy);
                if !self.inside(next) || matches!(region.get(&next), Some(Bits::Uniform(true))) {
                    continue;
                }
                if !region.contains_key(&next) && self.passable_full(next) {
                    region.insert(next, Bits::Uniform(true));
                    chunks.push_back(next);
                    continue;
                }
                for (x, y) in edge(rect, dx, dy) {
                    visit(&mut self, &mut region, &mut chunks, &mut pixels, x, y);
                }
            }
        }
        if self.gap > 0 {
            self.grow(&mut region);
        }
        region
    }

    fn grow(&mut self, region: &mut ChunkMap<Bits>) {
        let mut queue = VecDeque::new();
        let keys: Vec<Chunk> = region.keys().copied().collect();
        for chunk in keys {
            let Some(rect) = chunk_rect(chunk, self.bounds) else {
                continue;
            };
            match &region[&chunk] {
                Bits::Uniform(false) => {}
                Bits::Uniform(true) => {
                    for (dx, dy) in [(-1, 0), (1, 0), (0, -1), (0, 1)] {
                        let next = (chunk.0 + dx, chunk.1 + dy);
                        if self.inside(next) && !matches!(region.get(&next), Some(Bits::Uniform(true))) {
                            let (sx, sy) = match (dx, dy) {
                                (-1, 0) => (rect.x, rect.y),
                                (1, 0) => (rect.right() - 1, rect.y),
                                (0, -1) => (rect.x, rect.y),
                                _ => (rect.x, rect.bottom() - 1),
                            };
                            let horizontal = dy != 0;
                            let count = if horizontal { rect.width } else { rect.height };
                            for index in 0..count {
                                let point = if horizontal { (sx + index, sy) } else { (sx, sy + index) };
                                queue.push_back((point, 0u8));
                            }
                        }
                    }
                }
                Bits::Rows(_) => {
                    for y in rect.y..rect.bottom() {
                        for x in rect.x..rect.right() {
                            if !region_at(region, x, y) {
                                continue;
                            }
                            let outer = [(x - 1, y), (x + 1, y), (x, y - 1), (x, y + 1)]
                                .into_iter()
                                .any(|(nx, ny)| self.in_bounds(nx, ny) && !region_at(region, nx, ny));
                            if outer {
                                queue.push_back(((x, y), 0u8));
                            }
                        }
                    }
                }
            }
        }
        while let Some(((x, y), distance)) = queue.pop_front() {
            if distance >= self.gap {
                continue;
            }
            for (nx, ny) in [(x - 1, y), (x + 1, y), (x, y - 1), (x, y + 1)] {
                if !self.in_bounds(nx, ny) || region_at(region, nx, ny) || !self.open_at(nx, ny) {
                    continue;
                }
                region
                    .entry((nx.div_euclid(CHUNK), ny.div_euclid(CHUNK)))
                    .or_insert(Bits::Uniform(false))
                    .set(nx.rem_euclid(CHUNK), ny.rem_euclid(CHUNK));
                queue.push_back(((nx, ny), distance + 1));
            }
        }
    }
}

fn edge(rect: PixelRect, dx: i32, dy: i32) -> Vec<(i32, i32)> {
    match (dx, dy) {
        (-1, 0) => (rect.y..rect.bottom()).map(|y| (rect.x - 1, y)).collect(),
        (1, 0) => (rect.y..rect.bottom()).map(|y| (rect.right(), y)).collect(),
        (0, -1) => (rect.x..rect.right()).map(|x| (x, rect.y - 1)).collect(),
        _ => (rect.x..rect.right()).map(|x| (x, rect.bottom())).collect(),
    }
}

fn neighbours(diagonal: bool) -> &'static [(i64, i64)] {
    if diagonal {
        &[(-1, -1), (0, -1), (1, -1), (-1, 0), (1, 0), (-1, 1), (0, 1), (1, 1)]
    } else {
        &[(0, -1), (-1, 0), (1, 0), (0, 1)]
    }
}
