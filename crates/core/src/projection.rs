use std::collections::{HashMap, HashSet};

use crate::{
    document::Document,
    layer::{
        LayerId, LayerKind,
        blend::{BlendMode, blend, blend_premultiplied, multiply_opacity},
        raster::{RASTER_TILE_SIZE, RasterCel, RasterTile},
    },
    pixel::{Bgra8, Pixel},
    space::{ProjectionTilePoint, TileGridPoint},
    stroke::StrokeBuffer,
};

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

pub struct Projection<P> {
    tiles: HashMap<ProjectionTilePoint, ProjectionTile<P>>,
    dirty: HashSet<ProjectionTilePoint>,
}

impl<P> Projection<P> {
    pub fn new() -> Self {
        Self {
            tiles: HashMap::new(),
            dirty: HashSet::new(),
        }
    }

    pub fn tile(&self, point: ProjectionTilePoint) -> Option<&ProjectionTile<P>> {
        self.tiles.get(&point)
    }

    pub(crate) fn mark_dirty(&mut self, point: ProjectionTilePoint) {
        self.dirty.insert(point);
    }

    pub fn dirty_tiles(&self) -> impl Iterator<Item = ProjectionTilePoint> + '_ {
        self.dirty.iter().copied()
    }
}

impl Projection<Bgra8> {
    pub fn update(&mut self, document: &Document) {
        for point in std::mem::take(&mut self.dirty) {
            match project_tile(document, point) {
                Some(tile) => {
                    self.tiles.insert(point, tile);
                }
                None => {
                    self.tiles.remove(&point);
                }
            }
        }
    }
}

pub struct Reduction {
    tiles: HashMap<(u32, ProjectionTilePoint), Option<ProjectionTile<Bgra8>>>,
    levels: u32,
}

impl Reduction {
    pub fn new() -> Self {
        Self {
            tiles: HashMap::new(),
            levels: 0,
        }
    }

    pub fn invalidate(&mut self, point: ProjectionTilePoint) {
        for level in 1..=self.levels {
            let factor = 1 << level;
            let ancestor =
                ProjectionTilePoint::new(point.x.div_euclid(factor), point.y.div_euclid(factor));
            self.tiles.remove(&(level, ancestor));
        }
    }

    pub fn tile<'a>(
        &'a mut self,
        projection: &'a Projection<Bgra8>,
        level: u32,
        point: ProjectionTilePoint,
    ) -> Option<&'a ProjectionTilePixels<Bgra8>> {
        self.ensure(projection, level, point);
        self.get(projection, level, point)
    }

    fn get<'a>(
        &'a self,
        projection: &'a Projection<Bgra8>,
        level: u32,
        point: ProjectionTilePoint,
    ) -> Option<&'a ProjectionTilePixels<Bgra8>> {
        if level == 0 {
            return projection.tile(point).map(ProjectionTile::pixels);
        }
        self.tiles
            .get(&(level, point))
            .and_then(Option::as_ref)
            .map(ProjectionTile::pixels)
    }

    fn ensure(&mut self, projection: &Projection<Bgra8>, level: u32, point: ProjectionTilePoint) {
        if level == 0 || self.tiles.contains_key(&(level, point)) {
            return;
        }
        let children = [(0, 0), (1, 0), (0, 1), (1, 1)]
            .map(|(x, y)| ProjectionTilePoint::new(point.x * 2 + x, point.y * 2 + y));
        for child in children {
            self.ensure(projection, level - 1, child);
        }
        let tile = {
            let sources = children.map(|child| self.get(projection, level - 1, child));
            if sources.iter().all(Option::is_none) {
                None
            } else {
                Some(reduce_tile(&sources))
            }
        };
        self.levels = self.levels.max(level);
        self.tiles.insert((level, point), tile);
    }
}

fn reduce_tile(sources: &[Option<&ProjectionTilePixels<Bgra8>>; 4]) -> ProjectionTile<Bgra8> {
    let size = PROJECTION_TILE_SIZE;
    let half = size / 2;
    let mut pixels = Box::new([Bgra8::TRANSPARENT; PROJECTION_TILE_PIXEL_COUNT]);
    for (quadrant, source) in sources.iter().enumerate() {
        let Some(source) = source else {
            continue;
        };
        let origin_x = (quadrant % 2) * half;
        let origin_y = (quadrant / 2) * half;
        for y in 0..half {
            for x in 0..half {
                let top = y * 2 * size + x * 2;
                let quad = [source[top], source[top + 1], source[top + size], source[top + size + 1]];
                let average = |channel: fn(&Bgra8) -> u8| {
                    let sum: u16 = quad.iter().map(|pixel| channel(pixel) as u16).sum();
                    ((sum + 2) / 4) as u8
                };
                pixels[(origin_y + y) * size + origin_x + x] = Bgra8 {
                    b: average(|pixel| pixel.b),
                    g: average(|pixel| pixel.g),
                    r: average(|pixel| pixel.r),
                    a: average(|pixel| pixel.a),
                };
            }
        }
    }
    ProjectionTile { pixels }
}

pub fn project_tile(document: &Document, point: ProjectionTilePoint) -> Option<ProjectionTile<Bgra8>> {
    let mut pixels = Box::new([Bgra8::TRANSPARENT; PROJECTION_TILE_PIXEL_COUNT]);
    project_layers(document, document.root(), point, &mut pixels, 255);

    if pixels.iter().all(Pixel::is_transparent) {
        return None;
    }

    Some(ProjectionTile { pixels })
}

fn project_layers(
    document: &Document,
    ids: &[LayerId],
    point: ProjectionTilePoint,
    pixels: &mut ProjectionTilePixels<Bgra8>,
    opacity: u8,
) {
    for id in ids {
        let Some(layer) = document.layer(*id) else {
            continue;
        };
        if !layer.is_visible() {
            continue;
        }
        let opacity = multiply_opacity(layer.opacity(), opacity);
        if opacity == 0 {
            continue;
        }

        match layer.kind() {
            LayerKind::Raster(raster) => {
                if let Some(cel) = raster.cel_at(document.current_frame()) {
                    let stroke = document.stroke().filter(|stroke| {
                        stroke.layer() == *id && stroke.frame() == document.current_frame()
                    });
                    blend_raster(cel, stroke, point, pixels, layer.blend_mode(), opacity);
                }
            }
            LayerKind::Solid(color) => {
                for pixel in pixels.iter_mut() {
                    *pixel = blend(layer.blend_mode(), *pixel, *color, opacity);
                }
            }
            LayerKind::Group(group) if group.is_pass_through() => {
                project_layers(document, group.children(), point, pixels, opacity);
            }
            LayerKind::Group(group) => {
                let mut buffer = Box::new([Bgra8::TRANSPARENT; PROJECTION_TILE_PIXEL_COUNT]);
                project_layers(document, group.children(), point, &mut buffer, 255);
                for (pixel, above) in pixels.iter_mut().zip(buffer.iter()) {
                    *pixel = blend_premultiplied(*pixel, *above, opacity);
                }
            }
        }
    }
}

fn blend_raster(
    raster: &RasterCel<Bgra8>,
    stroke: Option<&StrokeBuffer>,
    point: ProjectionTilePoint,
    pixels: &mut ProjectionTilePixels<Bgra8>,
    mode: BlendMode,
    opacity: u8,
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
            let stroke_tile = stroke.and_then(|stroke| stroke.coverage(tile_point).map(|coverage| (stroke, coverage)));
            if tile.is_none() && stroke_tile.is_none() {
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
                        None => Bgra8::TRANSPARENT,
                    };
                    if let Some((stroke, coverage)) = stroke_tile {
                        above = stroke.composite(above, coverage.get(source_index));
                    }
                    pixels[index] = blend(mode, pixels[index], above, opacity);
                }
            }
        }
    }
}
