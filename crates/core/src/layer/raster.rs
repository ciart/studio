use std::{
    collections::HashMap,
    num::NonZeroU32,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
};

use crate::{
    pixel::{Bgra8, Bgra16, Color, Depth, Pixel},
    space::{DocumentSize, DocumentVector, LayerBox, LayerPoint, ProjectionTilePoint, TileGridPoint},
};

#[cfg(target_os = "ios")]
const REDUCED_BUDGET: usize = 256 << 20;
#[cfg(not(target_os = "ios"))]
const REDUCED_BUDGET: usize = 1 << 30;

static REDUCED_BYTES: AtomicUsize = AtomicUsize::new(0);

struct ReducedTiles<P> {
    tiles: HashMap<(u32, ProjectionTilePoint), RasterTile<P>>,
    levels: u32,
    bytes: usize,
}

impl<P> ReducedTiles<P> {
    fn new() -> Self {
        Self {
            tiles: HashMap::new(),
            levels: 0,
            bytes: 0,
        }
    }

    fn size_of(tile: &RasterTile<P>) -> usize {
        match tile {
            RasterTile::Uniform(_) => 0,
            RasterTile::Pixels(_) => size_of::<RasterTilePixels<P>>(),
        }
    }

    fn insert(&mut self, level: u32, point: ProjectionTilePoint, tile: RasterTile<P>) {
        let size = Self::size_of(&tile);
        if size > 0
            && REDUCED_BYTES
                .try_update(Ordering::Relaxed, Ordering::Relaxed, |bytes| {
                    (bytes + size <= REDUCED_BUDGET).then_some(bytes + size)
                })
                .is_err()
        {
            return;
        }
        self.bytes += size;
        self.levels |= 1 << level;
        if let Some(previous) = self.tiles.insert((level, point), tile) {
            self.release(Self::size_of(&previous));
        }
    }

    fn release(&mut self, size: usize) {
        self.bytes -= size;
        REDUCED_BYTES.fetch_sub(size, Ordering::Relaxed);
    }

    fn remove_area(&mut self, min: (i32, i32), max: (i32, i32)) {
        for level in 1..32 {
            if self.levels & (1 << level) == 0 {
                continue;
            }
            let span = (RASTER_TILE_SIZE as i32) << level;
            for y in min.1.div_euclid(span)..=(max.1 - 1).div_euclid(span) {
                for x in min.0.div_euclid(span)..=(max.0 - 1).div_euclid(span) {
                    if let Some(tile) = self.tiles.remove(&(level, ProjectionTilePoint::new(x, y))) {
                        self.release(Self::size_of(&tile));
                    }
                }
            }
        }
    }

    fn retain(&mut self, levels: &[u32]) {
        if (1..32).all(|level| self.levels & (1 << level) == 0 || levels.contains(&level)) {
            return;
        }
        let mut released = 0;
        self.tiles.retain(|(level, _), tile| {
            let keep = levels.contains(level);
            if !keep {
                released += Self::size_of(tile);
            }
            keep
        });
        self.release(released);
        self.levels = levels.iter().fold(0, |mask, level| mask | (1 << level)) & self.levels;
    }

    fn clear(&mut self) {
        let released = self.bytes;
        self.tiles.clear();
        self.levels = 0;
        self.release(released);
    }
}

impl<P> Drop for ReducedTiles<P> {
    fn drop(&mut self) {
        self.clear();
    }
}

pub const RASTER_TILE_SIZE: usize = 64;

const OCCUPANCY_SHIFTS: [u32; 3] = [3, 6, 9];

pub const RASTER_TILE_PIXEL_COUNT: usize = RASTER_TILE_SIZE * RASTER_TILE_SIZE;

pub type RasterTilePixels<P> = [P; RASTER_TILE_PIXEL_COUNT];

pub const CEL_THUMBNAIL_LONG_SIDE: u32 = 64;

const CEL_THUMBNAIL_SAMPLES: u32 = 4;

pub struct CelThumbnail {
    pub width: u32,
    pub height: u32,
    pub straight_pixels: Vec<Bgra8>,
}

#[derive(Clone, PartialEq)]
pub enum RasterTile<P> {
    Uniform(P),
    Pixels(Arc<RasterTilePixels<P>>),
}

pub struct RasterCel<P> {
    offset: DocumentVector,
    bounds: LayerBox,
    tiles: HashMap<TileGridPoint, RasterTile<P>>,
    occupancy: HashMap<(u32, TileGridPoint), u32>,
    thumbnail: Mutex<Option<(DocumentSize, Arc<CelThumbnail>)>>,
    reduced: Mutex<ReducedTiles<P>>,
}

impl<P: Color> RasterCel<P> {
    pub fn convert<Q: Color>(&self) -> RasterCel<Q> {
        let mut cel = RasterCel::new();
        cel.offset = self.offset;
        for (point, tile) in &self.tiles {
            let tile = match tile {
                RasterTile::Uniform(pixel) => RasterTile::Uniform(Q::from_bgra16(pixel.to_bgra16())),
                RasterTile::Pixels(pixels) => {
                    RasterTile::Pixels(Arc::new(pixels.map(|pixel| Q::from_bgra16(pixel.to_bgra16()))))
                }
            };
            cel.set_tile(*point, tile);
        }
        cel
    }
}

impl<P: Pixel> RasterCel<P> {
    pub fn new() -> Self {
        Self {
            offset: DocumentVector::zero(),
            bounds: LayerBox::zero(),
            tiles: HashMap::new(),
            occupancy: HashMap::new(),
            thumbnail: Mutex::new(None),
            reduced: Mutex::new(ReducedTiles::new()),
        }
    }

    fn invalidate_thumbnail(&mut self) {
        *self
            .thumbnail
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner) = None;
    }

    fn reduced_mut(&mut self) -> &mut ReducedTiles<P> {
        self.reduced.get_mut().unwrap_or_else(PoisonError::into_inner)
    }

    fn invalidate_reduced(&mut self, point: TileGridPoint) {
        let size = RASTER_TILE_SIZE as i32;
        let min = (point.x * size + self.offset.x, point.y * size + self.offset.y);
        self.reduced_mut().remove_area(min, (min.0 + size, min.1 + size));
    }

    pub(crate) fn reduced(
        &self,
        level: u32,
        point: ProjectionTilePoint,
        build: impl FnOnce() -> RasterTile<P>,
    ) -> RasterTile<P> {
        let lock = || self.reduced.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(tile) = lock().tiles.get(&(level, point)) {
            return tile.clone();
        }
        let tile = build();
        lock().insert(level, point, tile.clone());
        tile
    }

    pub(crate) fn cached_reduced(&self, level: u32, point: ProjectionTilePoint) -> Option<RasterTile<P>> {
        self.reduced
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .tiles
            .get(&(level, point))
            .cloned()
    }

    pub(crate) fn retain_reduced(&mut self, levels: &[u32]) {
        self.reduced_mut().retain(levels);
    }

    fn occupy(&mut self, point: TileGridPoint) {
        for shift in OCCUPANCY_SHIFTS {
            let cell = TileGridPoint::new(point.x >> shift, point.y >> shift);
            *self.occupancy.entry((shift, cell)).or_insert(0) += 1;
        }
    }

    fn vacate(&mut self, point: TileGridPoint) {
        for shift in OCCUPANCY_SHIFTS {
            let key = (shift, TileGridPoint::new(point.x >> shift, point.y >> shift));
            if let Some(count) = self.occupancy.get_mut(&key) {
                *count -= 1;
                if *count == 0 {
                    self.occupancy.remove(&key);
                }
            }
        }
    }

    pub fn tile_count(&self) -> usize {
        self.tiles.len()
    }

    pub fn has_tiles(&self, min: TileGridPoint, max: TileGridPoint) -> bool {
        self.occupied(OCCUPANCY_SHIFTS.len(), min, max)
    }

    fn occupied(&self, depth: usize, min: TileGridPoint, max: TileGridPoint) -> bool {
        if min.x >= max.x || min.y >= max.y || self.tiles.is_empty() {
            return false;
        }
        let Some(depth) = depth.checked_sub(1) else {
            return (min.y..max.y)
                .any(|y| (min.x..max.x).any(|x| self.tiles.contains_key(&TileGridPoint::new(x, y))));
        };
        let shift = OCCUPANCY_SHIFTS[depth];
        for y in (min.y >> shift)..=((max.y - 1) >> shift) {
            for x in (min.x >> shift)..=((max.x - 1) >> shift) {
                if !self.occupancy.contains_key(&(shift, TileGridPoint::new(x, y))) {
                    continue;
                }
                let cell_min = TileGridPoint::new(x << shift, y << shift);
                let cell_max = TileGridPoint::new((x + 1) << shift, (y + 1) << shift);
                let inner_min = TileGridPoint::new(min.x.max(cell_min.x), min.y.max(cell_min.y));
                let inner_max = TileGridPoint::new(max.x.min(cell_max.x), max.y.min(cell_max.y));
                if (inner_min == cell_min && inner_max == cell_max) || self.occupied(depth, inner_min, inner_max) {
                    return true;
                }
            }
        }
        false
    }

    pub fn offset(&self) -> DocumentVector {
        self.offset
    }

    pub fn duplicate(&self) -> Self {
        Self {
            offset: self.offset,
            bounds: self.bounds,
            tiles: self.tiles.clone(),
            occupancy: self.occupancy.clone(),
            thumbnail: Mutex::new(None),
            reduced: Mutex::new(ReducedTiles::new()),
        }
    }

    pub fn set_offset(&mut self, offset: DocumentVector) {
        self.invalidate_thumbnail();
        self.reduced_mut().clear();
        self.offset = offset;
    }

    pub fn tile(&self, point: TileGridPoint) -> Option<&RasterTile<P>> {
        self.tiles.get(&point)
    }

    pub fn tile_points(&self) -> impl Iterator<Item = TileGridPoint> + '_ {
        self.tiles.keys().copied()
    }

    pub fn set_tile(&mut self, point: TileGridPoint, tile: RasterTile<P>) -> Option<RasterTile<P>> {
        if matches!(tile, RasterTile::Uniform(pixel) if pixel.is_transparent()) {
            return self.remove_tile(point);
        }

        self.invalidate_thumbnail();
        self.invalidate_reduced(point);
        let previous = self.tiles.insert(point, tile);
        if previous.is_none() {
            self.occupy(point);
        }
        previous
    }

    pub fn remove_tile(&mut self, point: TileGridPoint) -> Option<RasterTile<P>> {
        self.invalidate_thumbnail();
        self.invalidate_reduced(point);
        let removed = self.tiles.remove(&point);
        if removed.is_some() {
            self.vacate(point);
        }
        removed
    }

    fn locate_pixel(point: LayerPoint) -> (TileGridPoint, usize) {
        let size = RASTER_TILE_SIZE as i32;
        let tile = TileGridPoint::new(point.x.div_euclid(size), point.y.div_euclid(size));
        let x = point.x.rem_euclid(size) as usize;
        let y = point.y.rem_euclid(size) as usize;
        (tile, y * RASTER_TILE_SIZE + x)
    }

    pub fn pixel(&self, point: LayerPoint) -> P {
        let (tile_point, pixel_point) = Self::locate_pixel(point);

        match self.tile(tile_point) {
            Some(RasterTile::Uniform(pixel)) => *pixel,
            Some(RasterTile::Pixels(pixels)) => pixels[pixel_point],
            None => P::TRANSPARENT,
        }
    }

    pub fn pixels_mut(&mut self, point: TileGridPoint) -> &mut RasterTilePixels<P> {
        self.invalidate_thumbnail();
        self.invalidate_reduced(point);
        if !self.tiles.contains_key(&point) {
            self.occupy(point);
        }
        let tile = self
            .tiles
            .entry(point)
            .or_insert(RasterTile::Uniform(P::TRANSPARENT));

        if let RasterTile::Uniform(pixel) = *tile {
            *tile = RasterTile::Pixels(Arc::new([pixel; RASTER_TILE_PIXEL_COUNT]));
        }

        let RasterTile::Pixels(pixels) = tile else {
            unreachable!()
        };

        Arc::make_mut(pixels)
    }

    pub fn purge_tile(&mut self, point: TileGridPoint) {
        let pixel = match self.tiles.get(&point) {
            Some(RasterTile::Pixels(pixels)) => Self::uniform_pixel(pixels),
            _ => return,
        };
        if let Some(pixel) = pixel {
            self.set_tile(point, RasterTile::Uniform(pixel));
        }
    }

    pub fn purge_tiles(&mut self, points: impl IntoIterator<Item = TileGridPoint>) {
        for point in points {
            self.purge_tile(point);
        }
    }

    fn uniform_pixel(pixels: &RasterTilePixels<P>) -> Option<P> {
        let first = pixels[0];
        pixels.iter().all(|pixel| *pixel == first).then_some(first)
    }
}

impl<P: Color> RasterCel<P> {
    pub fn thumbnail(&self, document_size: DocumentSize) -> Option<Arc<CelThumbnail>> {
        let mut slot = self
            .thumbnail
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some((size, thumbnail)) = &*slot
            && *size == document_size
        {
            return Some(thumbnail.clone());
        }
        let thumbnail = Arc::new(self.render_thumbnail(document_size)?);
        *slot = Some((document_size, thumbnail.clone()));
        Some(thumbnail)
    }

    fn render_thumbnail(&self, size: DocumentSize) -> Option<CelThumbnail> {
        let long_side = size.width.max(size.height);
        if long_side == 0 {
            return None;
        }
        let scale = CEL_THUMBNAIL_LONG_SIDE as f32 / long_side as f32;
        let width = ((size.width as f32 * scale).round() as u32).max(1);
        let height = ((size.height as f32 * scale).round() as u32).max(1);
        let columns = width * CEL_THUMBNAIL_SAMPLES;
        let step_x = size.width as f32 / columns as f32;
        let step_y = size.height as f32 / (height * CEL_THUMBNAIL_SAMPLES) as f32;
        let tile_size = RASTER_TILE_SIZE as i32;
        let count = CEL_THUMBNAIL_SAMPLES * CEL_THUMBNAIL_SAMPLES;
        let mut straight_pixels = Vec::with_capacity((width * height) as usize);
        let mut sums = vec![[0u32; 4]; width as usize];
        let mut cached: Option<(TileGridPoint, Option<&RasterTile<P>>)> = None;
        for y in 0..height {
            sums.fill([0; 4]);
            for sample_y in 0..CEL_THUMBNAIL_SAMPLES {
                let row = ((y * CEL_THUMBNAIL_SAMPLES + sample_y) as f32 + 0.5) * step_y;
                let layer_y = row as i32 - self.offset.y;
                for column in 0..columns {
                    let layer_x = ((column as f32 + 0.5) * step_x) as i32 - self.offset.x;
                    let point = TileGridPoint::new(
                        layer_x.div_euclid(tile_size),
                        layer_y.div_euclid(tile_size),
                    );
                    let (_, tile) = match cached {
                        Some(entry) if entry.0 == point => entry,
                        _ => {
                            let entry = (point, self.tile(point));
                            cached = Some(entry);
                            entry
                        }
                    };
                    let index = (layer_y.rem_euclid(tile_size) * tile_size
                        + layer_x.rem_euclid(tile_size)) as usize;
                    let pixel = match tile {
                        Some(RasterTile::Uniform(pixel)) => *pixel,
                        Some(RasterTile::Pixels(pixels)) => pixels[index],
                        None => P::TRANSPARENT,
                    }
                    .to_bgra8();
                    let alpha = pixel.a as u32;
                    let sum = &mut sums[(column / CEL_THUMBNAIL_SAMPLES) as usize];
                    sum[0] += pixel.b as u32 * alpha;
                    sum[1] += pixel.g as u32 * alpha;
                    sum[2] += pixel.r as u32 * alpha;
                    sum[3] += alpha;
                }
            }
            for sum in &sums {
                let alpha = sum[3];
                if alpha == 0 {
                    straight_pixels.push(Bgra8::TRANSPARENT);
                    continue;
                }
                let channel = |value: u32| ((value + alpha / 2) / alpha) as u8;
                straight_pixels.push(Bgra8 {
                    b: channel(sum[0]),
                    g: channel(sum[1]),
                    r: channel(sum[2]),
                    a: ((alpha + count / 2) / count) as u8,
                });
            }
        }
        Some(CelThumbnail {
            width,
            height,
            straight_pixels,
        })
    }
}

pub struct RasterSpan<P> {
    length: NonZeroU32,
    cel: Option<RasterCel<P>>,
}

impl<P> RasterSpan<P> {
    pub fn new(length: NonZeroU32, cel: Option<RasterCel<P>>) -> Self {
        Self { length, cel }
    }

    pub fn length(&self) -> NonZeroU32 {
        self.length
    }

    pub fn cel(&self) -> Option<&RasterCel<P>> {
        self.cel.as_ref()
    }
}

pub struct Raster<P> {
    spans: Vec<RasterSpan<P>>,
}

impl<P> Raster<P> {
    pub fn new(spans: Vec<RasterSpan<P>>) -> Self {
        Self { spans }
    }

    pub fn spans(&self) -> &[RasterSpan<P>] {
        &self.spans
    }

    pub fn push_span(&mut self, span: RasterSpan<P>) {
        self.spans.push(span);
    }

    pub(crate) fn splice_spans(
        &mut self,
        start: usize,
        count: usize,
        spans: Vec<RasterSpan<P>>,
    ) -> Vec<RasterSpan<P>> {
        self.spans.splice(start..start + count, spans).collect()
    }

    pub(crate) fn set_span_length(&mut self, index: usize, length: NonZeroU32) -> Option<NonZeroU32> {
        let span = self.spans.get_mut(index)?;
        Some(std::mem::replace(&mut span.length, length))
    }

    pub fn span_at(&self, frame: u32) -> Option<(usize, u32)> {
        let mut start = 0u32;
        for (index, span) in self.spans.iter().enumerate() {
            let end = start.saturating_add(span.length.get());
            if frame < end {
                return Some((index, start));
            }
            start = end;
        }
        None
    }

    pub fn cel_at(&self, frame: u32) -> Option<&RasterCel<P>> {
        let (index, _) = self.span_at(frame)?;
        self.spans[index].cel.as_ref()
    }

    pub fn cel_at_mut(&mut self, frame: u32) -> Option<&mut RasterCel<P>> {
        let (index, _) = self.span_at(frame)?;
        self.spans[index].cel.as_mut()
    }
}

impl<P: Pixel> Raster<P> {
    pub(crate) fn retain_reduced(&mut self, levels: &[u32]) {
        for span in &mut self.spans {
            if let Some(cel) = &mut span.cel {
                cel.retain_reduced(levels);
            }
        }
    }

    pub fn ensure_cel_at(&mut self, frame: u32) -> &mut RasterCel<P> {
        let index = match self.span_at(frame) {
            Some((index, _)) if self.spans[index].cel.is_some() => index,
            Some((index, start)) => {
                let before = frame - start;
                let after = self.spans[index].length.get() - before - 1;
                let mut spans = Vec::new();
                if let Some(before) = NonZeroU32::new(before) {
                    spans.push(RasterSpan::new(before, None));
                }
                spans.push(RasterSpan::new(NonZeroU32::MIN, None));
                if let Some(after) = NonZeroU32::new(after) {
                    spans.push(RasterSpan::new(after, None));
                }
                self.spans.splice(index..=index, spans);
                index + usize::from(before > 0)
            }
            None => {
                let end: u32 = self.spans.iter().map(|span| span.length.get()).sum();
                if let Some(gap) = NonZeroU32::new(frame - end) {
                    self.spans.push(RasterSpan::new(gap, None));
                }
                self.spans.push(RasterSpan::new(NonZeroU32::MIN, None));
                self.spans.len() - 1
            }
        };
        self.spans[index].cel.get_or_insert_with(RasterCel::new)
    }
}

pub enum AnyRaster {
    Eight(Raster<Bgra8>),
    Sixteen(Raster<Bgra16>),
}

#[macro_export]
macro_rules! with_raster {
    ($raster:expr, $name:ident => $body:expr) => {
        match $raster {
            $crate::layer::raster::AnyRaster::Eight($name) => $body,
            $crate::layer::raster::AnyRaster::Sixteen($name) => $body,
        }
    };
}

impl AnyRaster {
    pub fn empty(depth: Depth, length: NonZeroU32) -> Self {
        match depth {
            Depth::Eight => Self::Eight(Raster::new(vec![RasterSpan::new(length, Some(RasterCel::new()))])),
            Depth::Sixteen => Self::Sixteen(Raster::new(vec![RasterSpan::new(length, Some(RasterCel::new()))])),
        }
    }

    pub fn depth(&self) -> Depth {
        match self {
            Self::Eight(_) => Depth::Eight,
            Self::Sixteen(_) => Depth::Sixteen,
        }
    }

    pub fn span_lengths(&self) -> Vec<(NonZeroU32, bool)> {
        with_raster!(self, raster => raster.spans().iter().map(|span| (span.length(), span.cel().is_some())).collect())
    }

    pub fn span_at(&self, frame: u32) -> Option<(usize, u32)> {
        with_raster!(self, raster => raster.span_at(frame))
    }

    pub fn has_cel_at(&self, frame: u32) -> bool {
        with_raster!(self, raster => raster.cel_at(frame).is_some())
    }

    pub fn thumbnail(&self, frame: u32, size: DocumentSize) -> Option<Arc<CelThumbnail>> {
        with_raster!(self, raster => raster.cel_at(frame)?.thumbnail(size))
    }

    pub(crate) fn retain_reduced(&mut self, levels: &[u32]) {
        with_raster!(self, raster => raster.retain_reduced(levels))
    }

    pub fn span_count(&self) -> usize {
        with_raster!(self, raster => raster.spans().len())
    }

    pub fn cel_offset_at(&self, frame: u32) -> Option<DocumentVector> {
        with_raster!(self, raster => raster.cel_at(frame).map(RasterCel::offset))
    }

    pub fn duplicate(&self) -> Self {
        match self {
            Self::Eight(raster) => Self::Eight(raster.duplicate()),
            Self::Sixteen(raster) => Self::Sixteen(raster.duplicate()),
        }
    }

    pub(crate) fn ensure_cel_at(&mut self, frame: u32) {
        with_raster!(self, raster => {
            raster.ensure_cel_at(frame);
        })
    }

    pub(crate) fn set_span_length(&mut self, index: usize, length: NonZeroU32) -> Option<NonZeroU32> {
        with_raster!(self, raster => raster.set_span_length(index, length))
    }

    pub(crate) fn splice(&mut self, start: usize, count: usize, spans: AnySpans) -> Result<AnySpans, AnySpans> {
        match (self, spans) {
            (Self::Eight(raster), AnySpans::Eight(spans)) => Ok(AnySpans::Eight(raster.splice_spans(start, count, spans))),
            (Self::Sixteen(raster), AnySpans::Sixteen(spans)) => {
                Ok(AnySpans::Sixteen(raster.splice_spans(start, count, spans)))
            }
            (_, spans) => Err(spans),
        }
    }
}

impl<P: Pixel> Raster<P> {
    pub fn duplicate(&self) -> Self {
        Self::new(
            self.spans
                .iter()
                .map(|span| RasterSpan::new(span.length(), span.cel().map(RasterCel::duplicate)))
                .collect(),
        )
    }
}

impl<P: Color> From<Raster<P>> for AnyRaster {
    fn from(raster: Raster<P>) -> Self {
        P::wrap(raster)
    }
}

impl<P: Color> From<RasterCel<P>> for AnyCel {
    fn from(cel: RasterCel<P>) -> Self {
        P::wrap_cel(cel)
    }
}

impl<P: Color> From<CelTiles<P>> for AnyTiles {
    fn from(tiles: CelTiles<P>) -> Self {
        P::wrap_tiles(tiles)
    }
}

impl<P: Color> From<Vec<RasterSpan<P>>> for AnySpans {
    fn from(spans: Vec<RasterSpan<P>>) -> Self {
        P::wrap_spans(spans)
    }
}

pub enum AnyCel {
    Eight(RasterCel<Bgra8>),
    Sixteen(RasterCel<Bgra16>),
}

pub type CelTiles<P> = Vec<(TileGridPoint, Option<RasterTile<P>>)>;

#[derive(Clone)]
pub enum AnyTiles {
    Eight(CelTiles<Bgra8>),
    Sixteen(CelTiles<Bgra16>),
}

pub enum AnySpans {
    Eight(Vec<RasterSpan<Bgra8>>),
    Sixteen(Vec<RasterSpan<Bgra16>>),
}

impl AnyTiles {
    pub fn empty(depth: Depth) -> Self {
        match depth {
            Depth::Eight => Self::Eight(Vec::new()),
            Depth::Sixteen => Self::Sixteen(Vec::new()),
        }
    }
}

impl AnySpans {
    pub(crate) fn blank(depth: Depth, lengths: impl IntoIterator<Item = NonZeroU32>) -> Self {
        match depth {
            Depth::Eight => Self::Eight(lengths.into_iter().map(|length| RasterSpan::new(length, None)).collect()),
            Depth::Sixteen => Self::Sixteen(lengths.into_iter().map(|length| RasterSpan::new(length, None)).collect()),
        }
    }

    pub(crate) fn depth(&self) -> Depth {
        match self {
            Self::Eight(_) => Depth::Eight,
            Self::Sixteen(_) => Depth::Sixteen,
        }
    }

    pub(crate) fn lengths(&self) -> Vec<NonZeroU32> {
        match self {
            Self::Eight(spans) => spans.iter().map(RasterSpan::length).collect(),
            Self::Sixteen(spans) => spans.iter().map(RasterSpan::length).collect(),
        }
    }

    pub(crate) fn len(&self) -> usize {
        match self {
            Self::Eight(spans) => spans.len(),
            Self::Sixteen(spans) => spans.len(),
        }
    }
}
