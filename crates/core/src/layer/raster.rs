use std::{
    collections::HashMap,
    num::NonZeroU32,
    sync::{Arc, Mutex, PoisonError},
};

use crate::{
    pixel::{Bgra8, Pixel},
    space::{DocumentSize, DocumentVector, LayerBox, LayerPoint, TileGridPoint},
};

pub const RASTER_TILE_SIZE: usize = 64;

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
    thumbnail: Mutex<Option<(DocumentSize, Arc<CelThumbnail>)>>,
}

impl<P: Pixel> RasterCel<P> {
    pub fn new() -> Self {
        Self {
            offset: DocumentVector::zero(),
            bounds: LayerBox::zero(),
            tiles: HashMap::new(),
            thumbnail: Mutex::new(None),
        }
    }

    fn invalidate_thumbnail(&mut self) {
        *self
            .thumbnail
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner) = None;
    }

    pub fn offset(&self) -> DocumentVector {
        self.offset
    }

    pub fn set_offset(&mut self, offset: DocumentVector) {
        self.invalidate_thumbnail();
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
        self.tiles.insert(point, tile)
    }

    pub fn remove_tile(&mut self, point: TileGridPoint) -> Option<RasterTile<P>> {
        self.invalidate_thumbnail();
        self.tiles.remove(&point)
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

impl RasterCel<Bgra8> {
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
        let mut cached: Option<(TileGridPoint, Option<&RasterTile<Bgra8>>)> = None;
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
                        None => Bgra8::TRANSPARENT,
                    };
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
