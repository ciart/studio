use std::collections::HashMap;

use crate::{
    layer::{
        LayerId,
        blend::over_straight,
        raster::{RASTER_TILE_PIXEL_COUNT, RASTER_TILE_SIZE},
    },
    pixel::{Bgra8, Pixel},
    space::{DocumentVector, TileGridPoint},
    tool::brush::Dab,
};

pub type StrokeTile = [u16; RASTER_TILE_PIXEL_COUNT];

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum StrokeColor {
    Paint(Bgra8),
    Erase,
}

pub struct StrokeBuffer {
    layer: LayerId,
    frame: u32,
    offset: DocumentVector,
    color: StrokeColor,
    opacity: u8,
    tiles: HashMap<TileGridPoint, Box<StrokeTile>>,
    tentative: HashMap<TileGridPoint, Box<StrokeTile>>,
}

#[derive(Clone, Copy)]
pub struct StrokeCoverage<'a> {
    committed: Option<&'a StrokeTile>,
    tentative: Option<&'a StrokeTile>,
}

impl StrokeCoverage<'_> {
    pub fn get(&self, index: usize) -> u16 {
        let committed = self.committed.map_or(0, |tile| tile[index]);
        match self.tentative {
            Some(tile) => accumulate(committed, tile[index]),
            None => committed,
        }
    }
}

fn accumulate(below: u16, amount: u16) -> u16 {
    let below = below as u32;
    (below + (amount as u32 * (65535 - below) + 32767) / 65535) as u16
}

impl StrokeBuffer {
    pub(crate) fn new(
        layer: LayerId,
        frame: u32,
        offset: DocumentVector,
        color: StrokeColor,
        opacity: u8,
    ) -> Self {
        Self {
            layer,
            frame,
            offset,
            color,
            opacity,
            tiles: HashMap::new(),
            tentative: HashMap::new(),
        }
    }

    pub fn layer(&self) -> LayerId {
        self.layer
    }

    pub fn frame(&self) -> u32 {
        self.frame
    }

    pub fn offset(&self) -> DocumentVector {
        self.offset
    }

    pub fn color(&self) -> StrokeColor {
        self.color
    }

    pub fn opacity(&self) -> u8 {
        self.opacity
    }

    pub fn tile(&self, point: TileGridPoint) -> Option<&StrokeTile> {
        self.tiles.get(&point).map(|tile| &**tile)
    }

    pub fn tile_points(&self) -> impl Iterator<Item = TileGridPoint> + '_ {
        self.tiles.keys().copied()
    }

    pub fn coverage(&self, point: TileGridPoint) -> Option<StrokeCoverage<'_>> {
        let committed = self.tiles.get(&point).map(|tile| &**tile);
        let tentative = self.tentative.get(&point).map(|tile| &**tile);
        (committed.is_some() || tentative.is_some()).then_some(StrokeCoverage {
            committed,
            tentative,
        })
    }

    pub fn composite(&self, below: Bgra8, coverage: u16) -> Bgra8 {
        if coverage == 0 {
            return below;
        }
        let scale = 65535u64 * 255;
        match self.color {
            StrokeColor::Paint(color) => {
                let alpha =
                    (coverage as u64 * color.a as u64 * self.opacity as u64 + scale / 2) / scale;
                over_straight(
                    below,
                    Bgra8 {
                        a: alpha as u8,
                        ..color
                    },
                )
            }
            StrokeColor::Erase => {
                let removed =
                    (below.a as u64 * coverage as u64 * self.opacity as u64 + scale / 2) / scale;
                let alpha = below.a - removed as u8;
                if alpha == 0 {
                    Bgra8::TRANSPARENT
                } else {
                    Bgra8 { a: alpha, ..below }
                }
            }
        }
    }

    pub(crate) fn stamp(&mut self, dab: &Dab) -> Vec<TileGridPoint> {
        rasterise(&mut self.tiles, self.offset, dab)
    }

    pub(crate) fn stamp_tentative(&mut self, dab: &Dab) -> Vec<TileGridPoint> {
        rasterise(&mut self.tentative, self.offset, dab)
    }

    pub(crate) fn clear_tentative(&mut self) -> Vec<TileGridPoint> {
        self.tentative.drain().map(|(point, _)| point).collect()
    }
}

fn rasterise(
    tiles: &mut HashMap<TileGridPoint, Box<StrokeTile>>,
    offset: DocumentVector,
    dab: &Dab,
) -> Vec<TileGridPoint> {
    let reach = dab.reach();
    let min_x = (dab.center.x - reach).floor() as i32 - offset.x;
    let min_y = (dab.center.y - reach).floor() as i32 - offset.y;
    let max_x = (dab.center.x + reach).ceil() as i32 - offset.x;
    let max_y = (dab.center.y + reach).ceil() as i32 - offset.y;
    let size = RASTER_TILE_SIZE as i32;
    let centre_x = dab.center.x as f32 - offset.x as f32;
    let centre_y = dab.center.y as f32 - offset.y as f32;

    let mut touched = Vec::new();
    for tile_y in min_y.div_euclid(size)..=max_y.div_euclid(size) {
        for tile_x in min_x.div_euclid(size)..=max_x.div_euclid(size) {
            let point = TileGridPoint::new(tile_x, tile_y);
            let origin_x = tile_x * size;
            let origin_y = tile_y * size;
            let (x0, x1) = (min_x.max(origin_x), max_x.min(origin_x + size - 1));
            let (y0, y1) = (min_y.max(origin_y), max_y.min(origin_y + size - 1));
            let mut covered = (y0..=y1)
                .flat_map(|y| (x0..=x1).map(move |x| (x, y)))
                .filter_map(|(x, y)| {
                    let dx = (x as f32 + 0.5) - centre_x;
                    let dy = (y as f32 + 0.5) - centre_y;
                    let amount = dab.coverage(dx, dy);
                    (amount > 0).then_some((x, y, amount))
                });
            let Some(first) = covered.next() else {
                continue;
            };
            let tile = tiles
                .entry(point)
                .or_insert_with(|| Box::new([0; RASTER_TILE_PIXEL_COUNT]));
            for (x, y, amount) in std::iter::once(first).chain(covered) {
                let value = &mut tile[((y - origin_y) * size + (x - origin_x)) as usize];
                *value = accumulate(*value, amount);
            }
            touched.push(point);
        }
    }
    touched
}
