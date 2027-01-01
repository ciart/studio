use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::Instant,
};

use crate::{
    document::Document,
    layer::{
        Layer, LayerId, LayerKind, LayerMask,
        adjustment::{AdjustmentTable, ColorMemo},
        blend::{BlendMode, multiply_opacity},
        mask::MaskBlock,
        raster::{RASTER_TILE_PIXEL_COUNT, RASTER_TILE_SIZE, RasterCel, RasterTile},
    },
    pixel::{Bgra8, Bgra16, Color, Pixel},
    selection::PixelRect,
    space::{ProjectionTilePoint, TileGridPoint},
    stroke::StrokeBuffer,
};

mod effects;

pub const PROJECTION_TILE_SIZE: usize = 64;

pub const PROJECTION_TILE_PIXEL_COUNT: usize = PROJECTION_TILE_SIZE * PROJECTION_TILE_SIZE;

pub type ProjectionTilePixels<P> = [P; PROJECTION_TILE_PIXEL_COUNT];

pub struct ProjectionTile<P> {
    pixels: Box<ProjectionTilePixels<P>>,
}

impl<P> ProjectionTile<P> {
    pub fn pixels(&self) -> &ProjectionTilePixels<P> {
        &self.pixels
    }
}

#[cfg(target_os = "ios")]
const PROJECTION_BUDGET: usize = 128 << 20;
#[cfg(not(target_os = "ios"))]
const PROJECTION_BUDGET: usize = 512 << 20;

const LEVEL_BUDGET: usize = PROJECTION_BUDGET / 2;

type TileBounds = (ProjectionTilePoint, ProjectionTilePoint);

struct TileCache<P> {
    tiles: HashMap<ProjectionTilePoint, Option<ProjectionTile<P>>>,
    budget: usize,
    capacity: usize,
    focus: TileBounds,
    complete: bool,
}

impl<P> TileCache<P> {
    fn new(bytes: usize) -> Self {
        let budget = bytes / size_of::<ProjectionTilePixels<P>>();
        Self {
            tiles: HashMap::new(),
            budget,
            capacity: budget,
            focus: (ProjectionTilePoint::zero(), ProjectionTilePoint::zero()),
            complete: false,
        }
    }

    fn tile(&self, point: ProjectionTilePoint) -> Option<&ProjectionTile<P>> {
        self.tiles.get(&point)?.as_ref()
    }

    fn contains(&self, point: ProjectionTilePoint) -> bool {
        self.tiles.contains_key(&point)
    }

    fn clear(&mut self) {
        self.tiles.clear();
        self.complete = false;
    }

    fn remove(&mut self, point: ProjectionTilePoint) {
        if self.tiles.remove(&point).is_some() {
            self.complete = false;
        }
    }

    fn set_focus(&mut self, focus: TileBounds, holds_focus: bool) {
        if self.focus != focus {
            self.focus = focus;
            self.complete = false;
        }
        let area = bounds_area(focus);
        self.capacity = if holds_focus {
            self.budget.max(area + area / 4)
        } else {
            self.budget
        };
    }

    fn missing_in(&self, (min, max): TileBounds) -> Vec<ProjectionTilePoint> {
        let (focus_min, focus_max) = self.focus;
        if self.complete
            && min.x >= focus_min.x
            && min.y >= focus_min.y
            && max.x <= focus_max.x
            && max.y <= focus_max.y
        {
            return Vec::new();
        }
        (min.y..max.y)
            .flat_map(|y| (min.x..max.x).map(move |x| ProjectionTilePoint::new(x, y)))
            .filter(|point| !self.contains(*point))
            .collect()
    }

    fn pending(&mut self) -> Vec<ProjectionTilePoint> {
        let (min, max) = self.focus;
        let mut points = self.missing_in(self.focus);
        if points.is_empty() {
            self.complete = true;
        }
        let centre = ProjectionTilePoint::new(
            ((min.x as i64 + max.x as i64) / 2) as i32,
            ((min.y as i64 + max.y as i64) / 2) as i32,
        );
        points.sort_unstable_by_key(|point| distance(*point, (centre, centre)));
        points
    }

    fn insert(&mut self, results: Vec<(ProjectionTilePoint, Option<ProjectionTile<P>>)>) {
        self.make_room(results.len());
        self.tiles.extend(results);
    }

    fn make_room(&mut self, incoming: usize) {
        if self.tiles.len() + incoming <= self.capacity {
            return;
        }
        let keep = (self.capacity - self.capacity / 8).saturating_sub(incoming);
        let mut points: Vec<_> = self.tiles.keys().copied().collect();
        if keep >= points.len() {
            return;
        }
        let focus = self.focus;
        points.select_nth_unstable_by_key(keep, |point| distance(*point, focus));
        for point in &points[keep..] {
            self.tiles.remove(point);
        }
        self.complete = false;
    }
}

fn bounds_area((min, max): TileBounds) -> usize {
    (max.x as i64 - min.x as i64).max(0) as usize * (max.y as i64 - min.y as i64).max(0) as usize
}

fn distance(point: ProjectionTilePoint, (min, max): TileBounds) -> i64 {
    let axis = |value: i32, low: i32, high: i32| {
        (low as i64 - value as i64).max(value as i64 - high as i64).max(0)
    };
    axis(point.x, min.x, max.x - 1).max(axis(point.y, min.y, max.y - 1))
}

pub struct Projection<P> {
    cache: TileCache<P>,
}

impl<P> Projection<P> {
    pub fn new() -> Self {
        Self {
            cache: TileCache::new(PROJECTION_BUDGET),
        }
    }

    pub fn tile(&self, point: ProjectionTilePoint) -> Option<&ProjectionTile<P>> {
        self.cache.tile(point)
    }

    pub(crate) fn clear(&mut self) {
        self.cache.clear();
    }

    pub(crate) fn mark_dirty(&mut self, point: ProjectionTilePoint) {
        self.cache.remove(point);
    }

    pub(crate) fn focus(&mut self, min: ProjectionTilePoint, max: ProjectionTilePoint, holds_focus: bool) {
        self.cache.set_focus((min, max), holds_focus);
    }

    pub(crate) fn pending(&mut self) -> Vec<ProjectionTilePoint> {
        self.cache.pending()
    }
}

impl<P> Projection<P> {
    pub fn is_dirty(&self, point: ProjectionTilePoint) -> bool {
        !self.cache.contains(point)
    }

    pub fn dirty_in(&self, min: ProjectionTilePoint, max: ProjectionTilePoint) -> Vec<ProjectionTilePoint> {
        self.cache.missing_in((min, max))
    }
}

impl<P: Color> Projection<P> {
    pub fn update_points(
        &mut self,
        document: &Document,
        points: &[ProjectionTilePoint],
        deadline: Option<Instant>,
    ) {
        let points: Vec<_> = points.iter().copied().filter(|point| self.is_dirty(*point)).collect();
        let results = project_tiles(document, &points, deadline, 0);
        self.cache.insert(results);
    }
}

pub fn workers() -> usize {
    thread::available_parallelism().map_or(1, |count| count.get().saturating_sub(1).max(1))
}

fn project_tiles<P: Color>(
    document: &Document,
    points: &[ProjectionTilePoint],
    deadline: Option<Instant>,
    level: u32,
) -> Vec<(ProjectionTilePoint, Option<ProjectionTile<P>>)> {
    let next = AtomicUsize::new(0);
    let results = Mutex::new(Vec::with_capacity(points.len()));
    let work = || {
        let mut local = Vec::new();
        loop {
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                break;
            }
            let index = next.fetch_add(1, Ordering::Relaxed);
            let Some(point) = points.get(index) else {
                break;
            };
            local.push((*point, project_level_tile(document, level, *point)));
        }
        results.lock().unwrap_or_else(|error| error.into_inner()).append(&mut local);
    };
    let count = workers().min(points.len());
    if count <= 1 {
        work();
    } else {
        thread::scope(|scope| {
            for _ in 1..count {
                scope.spawn(work);
            }
            work();
        });
    }
    results.into_inner().unwrap_or_else(|error| error.into_inner())
}

pub struct LevelProjection<P> {
    levels: HashMap<u32, TileCache<P>>,
}

impl<P: Color> LevelProjection<P> {
    pub fn new() -> Self {
        Self {
            levels: HashMap::new(),
        }
    }

    pub fn tile(&self, level: u32, point: ProjectionTilePoint) -> Option<&ProjectionTile<P>> {
        self.levels.get(&level)?.tile(point)
    }

    pub(crate) fn clear(&mut self) {
        self.levels.clear();
    }

    pub(crate) fn invalidate(&mut self, point: ProjectionTilePoint) {
        for (level, tiles) in &mut self.levels {
            tiles.remove(ProjectionTilePoint::new(point.x >> level, point.y >> level));
        }
    }

    fn cache(&mut self, level: u32) -> &mut TileCache<P> {
        self.levels.entry(level).or_insert_with(|| TileCache::new(LEVEL_BUDGET))
    }

    pub(crate) fn focus(&mut self, level: u32, min: ProjectionTilePoint, max: ProjectionTilePoint) {
        self.cache(level).set_focus((min, max), true);
    }

    pub(crate) fn missing_in(
        &self,
        level: u32,
        min: ProjectionTilePoint,
        max: ProjectionTilePoint,
    ) -> Vec<ProjectionTilePoint> {
        match self.levels.get(&level) {
            Some(tiles) => tiles.missing_in((min, max)),
            None => (min.y..max.y)
                .flat_map(|y| (min.x..max.x).map(move |x| ProjectionTilePoint::new(x, y)))
                .collect(),
        }
    }

    pub(crate) fn update(&mut self, document: &Document, level: u32, points: &[ProjectionTilePoint]) {
        let results = project_tiles(document, points, None, level);
        self.cache(level).insert(results);
    }

    pub(crate) fn retain(&mut self, levels: &[u32]) {
        self.levels.retain(|level, _| levels.contains(level));
    }
}

pub fn project_tile<P: Color>(document: &Document, point: ProjectionTilePoint) -> Option<ProjectionTile<P>> {
    project_level_tiles(document, 0, &[point]).pop()?.1
}

pub fn project_level_tiles<P: Color>(
    document: &Document,
    level: u32,
    points: &[ProjectionTilePoint],
) -> Vec<(ProjectionTilePoint, Option<ProjectionTile<P>>)> {
    if P::DEPTH == document.depth() {
        return project_tiles(document, points, None, level);
    }
    match document.depth() {
        crate::pixel::Depth::Eight => recast(project_tiles::<Bgra8>(document, points, None, level)),
        crate::pixel::Depth::Sixteen => recast(project_tiles::<Bgra16>(document, points, None, level)),
    }
}

fn recast<Q: Color, P: Color>(
    tiles: Vec<(ProjectionTilePoint, Option<ProjectionTile<Q>>)>,
) -> Vec<(ProjectionTilePoint, Option<ProjectionTile<P>>)> {
    tiles
        .into_iter()
        .map(|(point, tile)| {
            let tile = tile.map(|tile| ProjectionTile {
                pixels: Box::new(tile.pixels.map(|pixel| P::from_bgra16(pixel.to_bgra16()))),
            });
            (point, tile)
        })
        .collect()
}

fn project_level_tile<P: Color>(
    document: &Document,
    level: u32,
    point: ProjectionTilePoint,
) -> Option<ProjectionTile<P>> {
    let mut pixels = Box::new([P::TRANSPARENT; PROJECTION_TILE_PIXEL_COUNT]);
    Compositor::<P>::reduced(document, level).layers(document.root(), point, &mut pixels, 255);

    if pixels.iter().all(Pixel::is_transparent) {
        return None;
    }

    Some(ProjectionTile { pixels })
}

pub(crate) struct Compositor<'a, P> {
    pixel: std::marker::PhantomData<P>,
    document: &'a Document,
    frame: u32,
    is_live: bool,
    included: Option<&'a [LayerId]>,
    level: u32,
    planes: Mutex<HashMap<(LayerId, u32, i32, i32), Arc<crate::layer::effects::Planes>>>,
}

impl<'a, P: Color> Compositor<'a, P> {
    fn reduced(document: &'a Document, level: u32) -> Self {
        Self {
            pixel: std::marker::PhantomData,
            document,
            frame: document.current_frame(),
            is_live: true,
            included: None,
            level,
            planes: Mutex::new(HashMap::new()),
        }
    }

    pub(crate) fn committed(document: &'a Document, frame: u32, included: Option<&'a [LayerId]>) -> Self {
        Self {
            pixel: std::marker::PhantomData,
            document,
            frame,
            is_live: false,
            included,
            level: 0,
            planes: Mutex::new(HashMap::new()),
        }
    }

    pub(crate) fn read(&self, rect: PixelRect) -> Vec<P> {
        let mut output = vec![P::TRANSPARENT; rect.area()];
        if rect.width <= 0 || rect.height <= 0 {
            return output;
        }
        let size = PROJECTION_TILE_SIZE as i32;
        let mut pixels = Box::new([P::TRANSPARENT; PROJECTION_TILE_PIXEL_COUNT]);
        for tile_y in rect.y.div_euclid(size)..=(rect.bottom() - 1).div_euclid(size) {
            for tile_x in rect.x.div_euclid(size)..=(rect.right() - 1).div_euclid(size) {
                pixels.fill(P::TRANSPARENT);
                self.layers(self.document.root(), ProjectionTilePoint::new(tile_x, tile_y), &mut pixels, 255);
                let x0 = (tile_x * size).max(rect.x);
                let x1 = (tile_x * size + size).min(rect.right());
                for y in (tile_y * size).max(rect.y)..(tile_y * size + size).min(rect.bottom()) {
                    let source = ((y - tile_y * size) * size - tile_x * size) as isize;
                    let target = ((y - rect.y) * rect.width - rect.x) as isize;
                    for x in x0..x1 {
                        output[(target + x as isize) as usize] = pixels[(source + x as isize) as usize].unpremultiply();
                    }
                }
            }
        }
        output
    }

    fn is_shown(&self, id: LayerId, layer: &Layer) -> bool {
        match self.included {
            Some(included) => included.contains(&id),
            None => layer.is_visible(),
        }
    }

    pub(crate) fn layers(
        &self,
        ids: &[LayerId],
        point: ProjectionTilePoint,
        pixels: &mut ProjectionTilePixels<P>,
        opacity: u8,
    ) {
        let mut index = 0;
        while index < ids.len() {
            let id = ids[index];
            index += 1;
            let Some(layer) = self.document.layer(id) else {
                continue;
            };
            let run_end = if layer.is_clipped() {
                index
            } else {
                index
                    + ids[index..]
                        .iter()
                        .take_while(|id| self.document.layer(**id).is_some_and(Layer::is_clipped))
                        .count()
            };
            let run = &ids[index..run_end];
            index = run_end;
            if !self.is_shown(id, layer) {
                continue;
            }
            let opacity = multiply_opacity(layer.opacity(), opacity);
            if opacity == 0 {
                continue;
            }
            let clipped: Vec<(LayerId, &Layer)> = run
                .iter()
                .filter_map(|id| Some((*id, self.document.layer(*id)?)))
                .filter(|(id, layer)| self.is_shown(*id, layer) && layer.opacity() > 0)
                .collect();
            if let Some(state) = layer.active_effects() {
                self.draw_styled(id, layer, state, &clipped, point, pixels, layer.blend_mode(), opacity, false);
                continue;
            }
            if clipped.is_empty() {
                self.draw_layer(id, layer, point, pixels, layer.blend_mode(), opacity, false, false);
                continue;
            }
            if let LayerKind::Adjustment(adjustment) = layer.kind() {
                self.clipped_adjustment(id, layer, adjustment.table(), &clipped, point, pixels, opacity);
                continue;
            }
            let mut buffer = Box::new([P::TRANSPARENT; PROJECTION_TILE_PIXEL_COUNT]);
            self.draw(id, layer, point, &mut buffer, BlendMode::Normal, 255, false, true);
            for (clipped_id, clipped_layer) in clipped {
                self.draw_layer(
                    clipped_id,
                    clipped_layer,
                    point,
                    &mut buffer,
                    clipped_layer.blend_mode(),
                    clipped_layer.opacity(),
                    true,
                    true,
                );
            }
            let opacity = multiply_opacity(opacity, layer.fill_opacity());
            composite_buffer(&buffer, point, pixels, layer.blend_mode(), opacity, false);
        }
    }

    fn draw(
        &self,
        id: LayerId,
        layer: &Layer,
        point: ProjectionTilePoint,
        pixels: &mut ProjectionTilePixels<P>,
        mode: BlendMode,
        opacity: u8,
        clip: bool,
        isolated: bool,
    ) {
        let mask = match self.mask_block(id, layer, point) {
            Masked::Hidden => return,
            Masked::Open => None,
            Masked::Block(block) => Some(block),
        };
        let mask = mask.as_deref();
        match layer.kind() {
            LayerKind::Raster(raster) => {
                let Some(raster) = P::raster(raster) else {
                    return;
                };
                let preview = if self.is_live {
                    self.document.preview_cel::<P>(id, self.frame)
                } else {
                    None
                };
                if let Some(cel) = preview.or_else(|| raster.cel_at(self.frame)) {
                    let strokes = if self.is_live {
                        self.document.strokes_on(id, self.frame)
                    } else {
                        Vec::new()
                    };
                    if self.level == 0 {
                        blend_raster(cel, &strokes, mask, point, pixels, mode, opacity, clip);
                    } else {
                        let source = reduced_cel(cel, &strokes, self.level, point);
                        blend_reduced(&source, mask, point, pixels, mode, opacity, clip);
                    }
                }
            }
            LayerKind::Solid(color)
                if mask.is_none() && mode == BlendMode::Normal && !clip && opacity == 255 && color.a == 255 =>
            {
                pixels.fill(P::from_bgra8(*color));
            }
            LayerKind::Solid(color) => {
                for (index, pixel) in pixels.iter_mut().enumerate() {
                    let color = match mask {
                        Some(mask) => Bgra8 {
                            a: multiply_opacity(color.a, mask[index]),
                            ..*color
                        },
                        None => *color,
                    };
                    *pixel = P::blend(mode, *pixel, P::from_bgra8(color), opacity, clip, position(point, index));
                }
            }
            LayerKind::Group(group) if group.is_pass_through() && !isolated => match mask {
                Some(mask) => {
                    let before = pixels.clone();
                    self.layers(group.children(), point, pixels, opacity);
                    for ((pixel, below), value) in pixels.iter_mut().zip(before.iter()).zip(mask.iter()) {
                        *pixel = P::mix(*below, *pixel, *value);
                    }
                }
                None => self.layers(group.children(), point, pixels, opacity),
            },
            LayerKind::Group(group) => {
                let mut buffer = Box::new([P::TRANSPARENT; PROJECTION_TILE_PIXEL_COUNT]);
                self.layers(group.children(), point, &mut buffer, 255);
                if let Some(mask) = mask {
                    for (pixel, value) in buffer.iter_mut().zip(mask.iter()) {
                        *pixel = P::mix(P::TRANSPARENT, *pixel, *value);
                    }
                }
                composite_buffer(&buffer, point, pixels, mode, opacity, clip);
            }
            LayerKind::Adjustment(adjustment) => {
                let table = adjustment.table();
                if !table.is_identity() {
                    adjust(table, mask, point, pixels, mode, opacity);
                }
            }
        }
    }

    fn clipped_adjustment(
        &self,
        id: LayerId,
        layer: &Layer,
        table: &AdjustmentTable,
        clipped: &[(LayerId, &Layer)],
        point: ProjectionTilePoint,
        pixels: &mut ProjectionTilePixels<P>,
        opacity: u8,
    ) {
        let mask = match self.mask_block(id, layer, point) {
            Masked::Hidden => return,
            Masked::Open => None,
            Masked::Block(block) => Some(block),
        };
        let mut buffer = Box::new([P::TRANSPARENT; PROJECTION_TILE_PIXEL_COUNT]);
        for (target, pixel) in buffer.iter_mut().zip(pixels.iter()) {
            if !pixel.is_transparent() {
                *target = P::adjust(table, pixel.unpremultiply(), None).opaque();
            }
        }
        for (clipped_id, clipped_layer) in clipped {
            self.draw_layer(
                *clipped_id,
                clipped_layer,
                point,
                &mut buffer,
                clipped_layer.blend_mode(),
                clipped_layer.opacity(),
                true,
                true,
            );
        }
        let mode = layer.blend_mode();
        let direct = mode == BlendMode::Normal && opacity == 255 && mask.is_none();
        for (index, (pixel, above)) in pixels.iter_mut().zip(buffer.iter()).enumerate() {
            if pixel.is_transparent() {
                continue;
            }
            let amount = match mask.as_deref() {
                Some(mask) => multiply_opacity(opacity, mask[index]),
                None => opacity,
            };
            if amount == 0 {
                continue;
            }
            *pixel = if direct {
                above.with_alpha_of(*pixel).premultiply()
            } else {
                P::blend(mode, *pixel, *above, amount, true, position(point, index))
            };
        }
    }

    fn mask_block(&self, id: LayerId, layer: &Layer, point: ProjectionTilePoint) -> Masked {
        let Some(mask) = layer.active_mask() else {
            return Masked::Open;
        };
        if self.level > 0 {
            let strokes = if self.is_live {
                self.document.mask_strokes_on(id)
            } else {
                Vec::new()
            };
            return match reduced_mask(mask, &strokes, self.level, point) {
                RasterTile::Uniform(255) => Masked::Open,
                RasterTile::Uniform(0) => Masked::Hidden,
                RasterTile::Uniform(value) => {
                    Masked::Block(Box::new([value; PROJECTION_TILE_PIXEL_COUNT]))
                }
                RasterTile::Pixels(values) => Masked::Block(Box::new(*values)),
            };
        }
        let size = PROJECTION_TILE_SIZE as i32;
        let origin = (point.x * size, point.y * size);
        let mut block = Box::new([0u8; PROJECTION_TILE_PIXEL_COUNT]);
        mask.block(origin, &mut block);
        if self.is_live {
            let strokes = self.document.mask_strokes_on(id);
            if !strokes.is_empty() {
                apply_mask_strokes(&strokes, mask.offset(), origin, &mut block);
            }
        }
        if block.iter().all(|value| *value == 255) {
            Masked::Open
        } else if block.iter().all(|value| *value == 0) {
            Masked::Hidden
        } else {
            Masked::Block(block)
        }
    }
}

enum Masked {
    Open,
    Hidden,
    Block(Box<MaskBlock>),
}

fn apply_mask_strokes(strokes: &[&StrokeBuffer], offset: crate::space::DocumentVector, origin: (i32, i32), block: &mut MaskBlock) {
    let size = RASTER_TILE_SIZE as i32;
    let min_x = origin.0 - offset.x;
    let min_y = origin.1 - offset.y;
    for tile_y in min_y.div_euclid(size)..=(min_y + size - 1).div_euclid(size) {
        for tile_x in min_x.div_euclid(size)..=(min_x + size - 1).div_euclid(size) {
            let tile_point = TileGridPoint::new(tile_x, tile_y);
            let coverages: Vec<_> = strokes
                .iter()
                .filter_map(|stroke| stroke.coverage(tile_point).map(|coverage| (*stroke, coverage)))
                .collect();
            if coverages.is_empty() {
                continue;
            }
            let x0 = min_x.max(tile_x * size);
            let x1 = (min_x + size).min(tile_x * size + size);
            for y in min_y.max(tile_y * size)..(min_y + size).min(tile_y * size + size) {
                let row = ((y - min_y) * size - min_x) as isize;
                let source = ((y - tile_y * size) * size - tile_x * size) as isize;
                for x in x0..x1 {
                    let target = (row + x as isize) as usize;
                    let source = (source + x as isize) as usize;
                    for (stroke, coverage) in &coverages {
                        block[target] = stroke.composite_mask(block[target], coverage.get(source));
                    }
                }
            }
        }
    }
}

fn position(point: ProjectionTilePoint, index: usize) -> (i32, i32) {
    let size = PROJECTION_TILE_SIZE as i32;
    (
        point.x * size + index as i32 % size,
        point.y * size + index as i32 / size,
    )
}

fn adjust<P: Color>(
    table: &AdjustmentTable,
    mask: Option<&MaskBlock>,
    point: ProjectionTilePoint,
    pixels: &mut ProjectionTilePixels<P>,
    mode: BlendMode,
    opacity: u8,
) {
    let direct = mode == BlendMode::Normal && opacity == 255 && mask.is_none();
    let mut last: Option<(P, u8, P)> = None;
    let mut memo = table.is_per_pixel().then(ColorMemo::new);
    for (index, pixel) in pixels.iter_mut().enumerate() {
        if pixel.is_transparent() {
            continue;
        }
        let amount = match mask {
            Some(mask) => multiply_opacity(opacity, mask[index]),
            None => opacity,
        };
        if amount == 0 {
            continue;
        }
        if mode != BlendMode::Dissolve
            && let Some((input, previous, output)) = last
            && input == *pixel
            && previous == amount
        {
            *pixel = output;
            continue;
        }
        let input = *pixel;
        let straight = input.unpremultiply();
        let adjusted = P::adjust(table, straight, memo.as_mut());
        *pixel = if direct {
            adjusted.premultiply()
        } else {
            P::blend(mode, input, adjusted.opaque(), amount, true, position(point, index))
        };
        last = Some((input, amount, *pixel));
    }
}

fn composite_buffer<P: Color>(
    buffer: &ProjectionTilePixels<P>,
    point: ProjectionTilePoint,
    pixels: &mut ProjectionTilePixels<P>,
    mode: BlendMode,
    opacity: u8,
    clip: bool,
) {
    for (index, (pixel, above)) in pixels.iter_mut().zip(buffer.iter()).enumerate() {
        *pixel = P::blend_buffer(mode, *pixel, *above, opacity, clip, position(point, index));
    }
}

fn blend_raster<P: Color>(
    raster: &RasterCel<P>,
    strokes: &[&StrokeBuffer],
    mask: Option<&MaskBlock>,
    point: ProjectionTilePoint,
    pixels: &mut ProjectionTilePixels<P>,
    mode: BlendMode,
    opacity: u8,
    clip: bool,
) {
    let projection_size = PROJECTION_TILE_SIZE as i32;
    let raster_size = RASTER_TILE_SIZE as i32;
    let offset = raster.offset();

    let min_x = point.x * projection_size - offset.x;
    let min_y = point.y * projection_size - offset.y;
    let max_x = min_x + projection_size;
    let max_y = min_y + projection_size;

    for tile_y in min_y.div_euclid(raster_size)..=(max_y - 1).div_euclid(raster_size) {
        for tile_x in min_x.div_euclid(raster_size)..=(max_x - 1).div_euclid(raster_size) {
            let tile_point = TileGridPoint::new(tile_x, tile_y);
            let tile = raster.tile(tile_point);
            let stroke_tiles: Vec<_> = strokes
                .iter()
                .filter_map(|stroke| {
                    stroke
                        .coverage(tile_point)
                        .map(|coverage| (*stroke, coverage))
                })
                .collect();
            if tile.is_none() && stroke_tiles.is_empty() {
                continue;
            }

            let tile_min_x = tile_x * raster_size;
            let tile_min_y = tile_y * raster_size;
            let x0 = min_x.max(tile_min_x);
            let x1 = max_x.min(tile_min_x + raster_size);
            let y0 = min_y.max(tile_min_y);
            let y1 = max_y.min(tile_min_y + raster_size);

            for y in y0..y1 {
                let row = ((y - min_y) * projection_size - min_x) as isize;
                let source_row = ((y - tile_min_y) * raster_size - tile_min_x) as isize;
                for x in x0..x1 {
                    let index = (row + x as isize) as usize;
                    let source_index = (source_row + x as isize) as usize;
                    let mut above = match tile {
                        Some(RasterTile::Uniform(pixel)) => *pixel,
                        Some(RasterTile::Pixels(source)) => source[source_index],
                        None => P::TRANSPARENT,
                    };
                    for (stroke, coverage) in &stroke_tiles {
                        above = stroke.composite(above, coverage.get(source_index));
                    }
                    if let Some(mask) = mask {
                        above = above.scale_alpha(mask[index]);
                    }
                    pixels[index] = P::blend(
                        mode,
                        pixels[index],
                        above,
                        opacity,
                        clip,
                        (x + offset.x, y + offset.y),
                    );
                }
            }
        }
    }
}

trait Average: Pixel {
    fn average(quad: [Self; 4]) -> Self;
}

impl Average for u8 {
    fn average(quad: [Self; 4]) -> Self {
        ((quad.iter().map(|value| *value as u16).sum::<u16>() + 2) / 4) as u8
    }
}

impl<P: Color> Average for P {
    fn average(quad: [Self; 4]) -> Self {
        <Self as Color>::average(quad)
    }
}

fn reduce<P: Average>(
    level: u32,
    origin: (i32, i32),
    base: &dyn Fn((i32, i32)) -> RasterTile<P>,
    known: &dyn Fn(u32, (i32, i32)) -> Option<RasterTile<P>>,
) -> RasterTile<P> {
    if level == 0 {
        return base(origin);
    }
    if let Some(tile) = known(level, origin) {
        return tile;
    }
    let half = (PROJECTION_TILE_SIZE as i32) << (level - 1);
    let children = [(0, 0), (1, 0), (0, 1), (1, 1)]
        .map(|(x, y)| reduce(level - 1, (origin.0 + x * half, origin.1 + y * half), base, known));
    if let RasterTile::Uniform(first) = children[0]
        && children
            .iter()
            .all(|child| matches!(child, RasterTile::Uniform(value) if *value == first))
    {
        return RasterTile::Uniform(first);
    }
    let size = PROJECTION_TILE_SIZE;
    let quarter = size / 2;
    let mut pixels = Arc::new([P::TRANSPARENT; RASTER_TILE_PIXEL_COUNT]);
    let target = Arc::make_mut(&mut pixels);
    for (quadrant, child) in children.iter().enumerate() {
        let origin_x = (quadrant % 2) * quarter;
        let origin_y = (quadrant / 2) * quarter;
        for y in 0..quarter {
            let row = &mut target[(origin_y + y) * size + origin_x..][..quarter];
            match child {
                RasterTile::Uniform(value) => row.fill(*value),
                RasterTile::Pixels(source) => {
                    for (x, value) in row.iter_mut().enumerate() {
                        let top = y * 2 * size + x * 2;
                        *value = P::average([
                            source[top],
                            source[top + 1],
                            source[top + size],
                            source[top + size + 1],
                        ]);
                    }
                }
            }
        }
    }
    RasterTile::Pixels(pixels)
}

fn layer_tile_range(
    origin: (i32, i32),
    span: i32,
    offset: crate::space::DocumentVector,
) -> (TileGridPoint, TileGridPoint) {
    let size = RASTER_TILE_SIZE as i32;
    let min_x = origin.0 - offset.x;
    let min_y = origin.1 - offset.y;
    (
        TileGridPoint::new(min_x.div_euclid(size), min_y.div_euclid(size)),
        TileGridPoint::new(
            (min_x + span - 1).div_euclid(size) + 1,
            (min_y + span - 1).div_euclid(size) + 1,
        ),
    )
}

fn known_reduced<P: Pixel>(
    cel: &RasterCel<P>,
    strokes: &[&StrokeBuffer],
    empty: P,
    level: u32,
    origin: (i32, i32),
) -> Option<RasterTile<P>> {
    let span = (PROJECTION_TILE_SIZE as i32) << level;
    let (min, max) = layer_tile_range(origin, span, cel.offset());
    if !cel.has_tiles(min, max) && !strokes.iter().any(|stroke| stroke.touches(min, max)) {
        return Some(RasterTile::Uniform(empty));
    }
    if !strokes.is_empty() {
        return None;
    }
    cel.cached_reduced(level, ProjectionTilePoint::new(origin.0 / span, origin.1 / span))
}

fn reduced_cel<P: Color + Average>(
    cel: &RasterCel<P>,
    strokes: &[&StrokeBuffer],
    level: u32,
    point: ProjectionTilePoint,
) -> RasterTile<P> {
    let span = (PROJECTION_TILE_SIZE as i32) << level;
    let origin = (point.x * span, point.y * span);
    let (min, max) = layer_tile_range(origin, span, cel.offset());
    let touching: Vec<&StrokeBuffer> = strokes
        .iter()
        .copied()
        .filter(|stroke| stroke.touches(min, max))
        .collect();
    let known = |level, origin| known_reduced(cel, &touching, P::TRANSPARENT, level, origin);
    if touching.is_empty() {
        cel.reduced(level, point, || {
            reduce(level, origin, &|origin| cel_base(cel, &[], origin), &known)
        })
    } else {
        reduce(level, origin, &|origin| cel_base(cel, &touching, origin), &known)
    }
}

fn reduced_mask(
    mask: &LayerMask,
    strokes: &[&StrokeBuffer],
    level: u32,
    point: ProjectionTilePoint,
) -> RasterTile<u8> {
    let span = (PROJECTION_TILE_SIZE as i32) << level;
    let origin = (point.x * span, point.y * span);
    let (min, max) = layer_tile_range(origin, span, mask.offset());
    let touching: Vec<&StrokeBuffer> = strokes
        .iter()
        .copied()
        .filter(|stroke| stroke.touches(min, max))
        .collect();
    let known = |level, origin| known_reduced(mask.cel(), &touching, mask.outside(), level, origin);
    if touching.is_empty() {
        mask.cel().reduced(level, point, || {
            reduce(level, origin, &|origin| mask_base(mask, &[], origin), &known)
        })
    } else {
        reduce(level, origin, &|origin| mask_base(mask, &touching, origin), &known)
    }
}

fn mask_base(mask: &LayerMask, strokes: &[&StrokeBuffer], origin: (i32, i32)) -> RasterTile<u8> {
    let mut values = Arc::new([0u8; RASTER_TILE_PIXEL_COUNT]);
    let block = Arc::make_mut(&mut values);
    mask.block(origin, block);
    if !strokes.is_empty() {
        apply_mask_strokes(strokes, mask.offset(), origin, block);
    }
    let first = block[0];
    if block.iter().all(|value| *value == first) {
        RasterTile::Uniform(first)
    } else {
        RasterTile::Pixels(values)
    }
}

fn cel_base<P: Color>(
    cel: &RasterCel<P>,
    strokes: &[&StrokeBuffer],
    origin: (i32, i32),
) -> RasterTile<P> {
    let size = RASTER_TILE_SIZE as i32;
    let offset = cel.offset();
    let min_x = origin.0 - offset.x;
    let min_y = origin.1 - offset.y;
    if strokes.is_empty() && min_x.rem_euclid(size) == 0 && min_y.rem_euclid(size) == 0 {
        return match cel.tile(TileGridPoint::new(
            min_x.div_euclid(size),
            min_y.div_euclid(size),
        )) {
            None => RasterTile::Uniform(P::TRANSPARENT),
            Some(RasterTile::Uniform(pixel)) => RasterTile::Uniform(pixel.premultiply()),
            Some(RasterTile::Pixels(source)) => {
                RasterTile::Pixels(Arc::new(source.map(P::premultiply)))
            }
        };
    }
    let mut pixels: Option<Arc<[P; RASTER_TILE_PIXEL_COUNT]>> = None;
    for tile_y in min_y.div_euclid(size)..=(min_y + size - 1).div_euclid(size) {
        for tile_x in min_x.div_euclid(size)..=(min_x + size - 1).div_euclid(size) {
            let tile_point = TileGridPoint::new(tile_x, tile_y);
            let tile = cel.tile(tile_point);
            let coverages: Vec<_> = strokes
                .iter()
                .filter_map(|stroke| {
                    stroke
                        .coverage(tile_point)
                        .map(|coverage| (*stroke, coverage))
                })
                .collect();
            if tile.is_none() && coverages.is_empty() {
                continue;
            }
            let target =
                Arc::make_mut(pixels.get_or_insert_with(|| {
                    Arc::new([P::TRANSPARENT; RASTER_TILE_PIXEL_COUNT])
                }));
            let x0 = min_x.max(tile_x * size);
            let x1 = (min_x + size).min(tile_x * size + size);
            for y in min_y.max(tile_y * size)..(min_y + size).min(tile_y * size + size) {
                let row = ((y - min_y) * size - min_x) as isize;
                let source_row = ((y - tile_y * size) * size - tile_x * size) as isize;
                for x in x0..x1 {
                    let source_index = (source_row + x as isize) as usize;
                    let mut above = match tile {
                        Some(RasterTile::Uniform(pixel)) => *pixel,
                        Some(RasterTile::Pixels(source)) => source[source_index],
                        None => P::TRANSPARENT,
                    };
                    for (stroke, coverage) in &coverages {
                        above = stroke.composite(above, coverage.get(source_index));
                    }
                    target[(row + x as isize) as usize] = above.premultiply();
                }
            }
        }
    }
    pixels.map_or(RasterTile::Uniform(P::TRANSPARENT), RasterTile::Pixels)
}

fn blend_reduced<P: Color>(
    source: &RasterTile<P>,
    mask: Option<&MaskBlock>,
    point: ProjectionTilePoint,
    pixels: &mut ProjectionTilePixels<P>,
    mode: BlendMode,
    opacity: u8,
    clip: bool,
) {
    if matches!(source, RasterTile::Uniform(pixel) if pixel.is_transparent()) {
        return;
    }
    for (index, pixel) in pixels.iter_mut().enumerate() {
        let mut above = match source {
            RasterTile::Uniform(above) => *above,
            RasterTile::Pixels(source) => source[index],
        };
        if above.is_transparent() {
            continue;
        }
        if let Some(mask) = mask {
            above = above.masked(mask[index]);
        }
        *pixel = P::blend_buffer(mode, *pixel, above, opacity, clip, position(point, index));
    }
}

pub enum ProjectionPixels<'a> {
    Eight(&'a ProjectionTilePixels<Bgra8>),
    Sixteen(&'a ProjectionTilePixels<Bgra16>),
}

impl ProjectionPixels<'_> {
    pub fn bytes(&self) -> &[u8] {
        match self {
            Self::Eight(pixels) => Bgra8::as_bytes(&pixels[..]),
            Self::Sixteen(pixels) => Bgra16::as_bytes(&pixels[..]),
        }
    }

    pub fn straight(&self, index: usize) -> Bgra8 {
        match self {
            Self::Eight(pixels) => pixels[index].unpremultiply(),
            Self::Sixteen(pixels) => pixels[index].unpremultiply().to_bgra8(),
        }
    }
}

pub(crate) enum Projections {
    Eight(Projection<Bgra8>, LevelProjection<Bgra8>),
    Sixteen(Projection<Bgra16>, LevelProjection<Bgra16>),
}

macro_rules! with_projection {
    ($projections:expr, $projection:ident, $levels:ident => $body:expr) => {
        match $projections {
            Projections::Eight($projection, $levels) => $body,
            Projections::Sixteen($projection, $levels) => $body,
        }
    };
}

impl Projections {
    pub(crate) fn new(depth: crate::pixel::Depth) -> Self {
        match depth {
            crate::pixel::Depth::Eight => Self::Eight(Projection::new(), LevelProjection::new()),
            crate::pixel::Depth::Sixteen => Self::Sixteen(Projection::new(), LevelProjection::new()),
        }
    }

    pub(crate) fn mark_dirty(&mut self, point: ProjectionTilePoint) {
        with_projection!(self, projection, levels => {
            projection.mark_dirty(point);
            levels.invalidate(point);
        })
    }

    pub(crate) fn clear(&mut self) {
        with_projection!(self, projection, levels => {
            projection.clear();
            levels.clear();
        })
    }

    pub(crate) fn levels_missing(&self, level: u32, min: ProjectionTilePoint, max: ProjectionTilePoint) -> Vec<ProjectionTilePoint> {
        with_projection!(self, _projection, levels => levels.missing_in(level, min, max))
    }

    pub(crate) fn update_levels(&mut self, document: &Document, level: u32, points: &[ProjectionTilePoint]) {
        with_projection!(self, _projection, levels => levels.update(document, level, points))
    }

    pub(crate) fn dirty_in(&self, min: ProjectionTilePoint, max: ProjectionTilePoint) -> Vec<ProjectionTilePoint> {
        with_projection!(self, projection, _levels => projection.dirty_in(min, max))
    }

    pub(crate) fn update_points(&mut self, document: &Document, points: &[ProjectionTilePoint], deadline: Option<Instant>) {
        with_projection!(self, projection, _levels => projection.update_points(document, points, deadline))
    }

    pub(crate) fn focus(&mut self, min: ProjectionTilePoint, max: ProjectionTilePoint, holds_focus: bool) {
        with_projection!(self, projection, _levels => projection.focus(min, max, holds_focus))
    }

    pub(crate) fn focus_level(&mut self, level: u32, min: ProjectionTilePoint, max: ProjectionTilePoint) {
        with_projection!(self, _projection, levels => levels.focus(level, min, max))
    }

    pub(crate) fn pending(&mut self) -> Vec<ProjectionTilePoint> {
        with_projection!(self, projection, _levels => projection.pending())
    }

    pub(crate) fn is_dirty(&self, point: ProjectionTilePoint) -> bool {
        with_projection!(self, projection, _levels => projection.is_dirty(point))
    }

    pub(crate) fn retain(&mut self, keep: &[u32]) {
        with_projection!(self, _projection, levels => levels.retain(keep))
    }

    pub(crate) fn tile(&self, level: u32, point: ProjectionTilePoint) -> Option<ProjectionPixels<'_>> {
        match self {
            Self::Eight(projection, levels) => {
                let tile = if level == 0 { projection.tile(point) } else { levels.tile(level, point) };
                tile.map(|tile| ProjectionPixels::Eight(tile.pixels()))
            }
            Self::Sixteen(projection, levels) => {
                let tile = if level == 0 { projection.tile(point) } else { levels.tile(level, point) };
                tile.map(|tile| ProjectionPixels::Sixteen(tile.pixels()))
            }
        }
    }
}
