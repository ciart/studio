use std::collections::HashMap;

use crate::{
    layer::{
        LayerId,
        raster::{RASTER_TILE_PIXEL_COUNT, RASTER_TILE_SIZE},
    },
    pixel::{Bgra8, Color},
    operation::StrokeSample,
    selection::{PixelRect, Selection},
    space::{DocumentPoint, DocumentVector, TileGridPoint},
    symmetry::{self, Affine, Symmetry},
    brush::{BrushSettings, Dab, Stroke},
};

pub type StrokeTile = [u16; RASTER_TILE_PIXEL_COUNT];

#[derive(Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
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
    brush: BrushSettings,
    progress: Option<Stroke>,
    clip: Option<Clip>,
    tiles: HashMap<TileGridPoint, Box<StrokeTile>>,
    tentative: HashMap<TileGridPoint, Box<StrokeTile>>,
    mask: bool,
    copies: Vec<Affine>,
}

struct Clip {
    selection: Selection,
    bounds: Option<PixelRect>,
    masks: HashMap<TileGridPoint, Option<Box<[bool]>>>,
}

impl Clip {
    fn new(selection: Selection) -> Self {
        Self {
            bounds: selection.bounds(),
            selection,
            masks: HashMap::new(),
        }
    }

    fn mask(&mut self, point: TileGridPoint, offset: DocumentVector) -> Option<&[bool]> {
        let selection = &self.selection;
        let bounds = self.bounds;
        self.masks
            .entry(point)
            .or_insert_with(|| {
                let size = RASTER_TILE_SIZE as i32;
                let rect = PixelRect {
                    x: point.x * size + offset.x,
                    y: point.y * size + offset.y,
                    width: size,
                    height: size,
                };
                bounds?.intersect(&rect)?;
                let mask = selection.mask(rect);
                mask.iter().any(|inside| *inside).then(|| mask.into_boxed_slice())
            })
            .as_deref()
    }
}

#[derive(Clone, Copy)]
pub struct StrokeCoverage<'a> {
    committed: Option<&'a StrokeTile>,
    tentative: Option<&'a StrokeTile>,
    capped: bool,
}

impl StrokeCoverage<'_> {
    pub fn get(&self, index: usize) -> u16 {
        let committed = self.committed.map_or(0, |tile| tile[index]);
        match self.tentative {
            Some(tile) if self.capped => committed.max(tile[index]),
            Some(tile) => accumulate(committed, tile[index], u16::MAX),
            None => committed,
        }
    }
}

fn accumulate(below: u16, amount: u16, ceiling: u16) -> u16 {
    if below >= ceiling {
        return below;
    }
    let below = below as u32;
    (below + (amount as u32 * (ceiling as u32 - below) + 32767) / 65535) as u16
}

impl StrokeBuffer {
    pub(crate) fn new(
        layer: LayerId,
        frame: u32,
        offset: DocumentVector,
        color: StrokeColor,
        opacity: u8,
        brush: BrushSettings,
        selection: Option<Selection>,
    ) -> Self {
        Self {
            layer,
            frame,
            offset,
            color,
            opacity,
            brush,
            progress: None,
            clip: selection.map(Clip::new),
            tiles: HashMap::new(),
            tentative: HashMap::new(),
            mask: false,
            copies: Vec::new(),
        }
    }

    pub(crate) fn with_symmetry(mut self, symmetry: Option<Symmetry>) -> Self {
        self.copies = symmetry
            .filter(Symmetry::is_valid)
            .map(|symmetry| symmetry.transforms().into_iter().skip(1).collect())
            .unwrap_or_default();
        self
    }

    pub(crate) fn on_mask(mut self) -> Self {
        self.mask = true;
        self
    }

    pub fn is_mask(&self) -> bool {
        self.mask
    }

    pub fn composite_mask(&self, below: u8, coverage: u16) -> u8 {
        if coverage == 0 {
            return below;
        }
        let scale = 65535u64 * 255;
        let (target, strength) = match self.color {
            StrokeColor::Paint(color) => {
                let grey = (77 * color.r as u32 + 151 * color.g as u32 + 28 * color.b as u32 + 128) >> 8;
                (grey as u64, coverage as u64 * color.a as u64 * self.opacity as u64)
            }
            StrokeColor::Erase => (0, coverage as u64 * 255 * self.opacity as u64),
        };
        let below = below as u64;
        let mixed = below * (scale * 255 - strength) + target * strength;
        ((mixed + scale * 255 / 2) / (scale * 255)) as u8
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
            capped: self.brush.opacity_pressure.enabled,
        })
    }

    pub(crate) fn touches(&self, min: TileGridPoint, max: TileGridPoint) -> bool {
        let inside = |point: &TileGridPoint| {
            point.x >= min.x && point.x < max.x && point.y >= min.y && point.y < max.y
        };
        let area = (max.x - min.x).max(0) as usize * (max.y - min.y).max(0) as usize;
        if self.tiles.len() + self.tentative.len() <= area {
            return self.tiles.keys().chain(self.tentative.keys()).any(inside);
        }
        (min.y..max.y).any(|y| {
            (min.x..max.x).any(|x| {
                let point = TileGridPoint::new(x, y);
                self.tiles.contains_key(&point) || self.tentative.contains_key(&point)
            })
        })
    }

    pub fn composite<P: Color>(&self, below: P, coverage: u16) -> P {
        if coverage == 0 {
            return below;
        }
        match self.color {
            StrokeColor::Paint(color) => P::paint(below, color, coverage, self.opacity),
            StrokeColor::Erase => P::erase(below, coverage, self.opacity),
        }
    }

    pub(crate) fn add_samples(&mut self, samples: &[StrokeSample]) -> Vec<TileGridPoint> {
        let mut touched = Vec::new();
        let mut progress = self.progress;
        for sample in samples {
            let pressure = sample.pressure.clamp(0., 1.);
            match progress.as_mut() {
                Some(stroke) => self.brush.advance(stroke, sample.position, pressure, |dab| {
                    stamp(&mut self.tiles, self.clip.as_mut(), self.offset, &self.copies, dab, &mut touched)
                }),
                None => {
                    let dab = self.brush.dab(sample.position, pressure);
                    stamp(&mut self.tiles, self.clip.as_mut(), self.offset, &self.copies, &dab, &mut touched);
                    progress = Some(Stroke {
                        last: sample.position,
                        pressure,
                        until_next: self.brush.step(pressure),
                    });
                }
            }
        }
        self.progress = progress;
        touched
    }

    pub(crate) fn preview(&mut self, samples: &[StrokeSample]) -> Vec<TileGridPoint> {
        let mut touched = self.clear_tentative();
        let Some(mut stroke) = self.progress else {
            return touched;
        };
        for sample in samples {
            let pressure = sample.pressure.clamp(0., 1.);
            self.brush.advance(&mut stroke, sample.position, pressure, |dab| {
                stamp(&mut self.tentative, self.clip.as_mut(), self.offset, &self.copies, dab, &mut touched)
            });
        }
        touched
    }

    pub(crate) fn clear_tentative(&mut self) -> Vec<TileGridPoint> {
        self.tentative.drain().map(|(point, _)| point).collect()
    }
}

fn stamp(
    tiles: &mut HashMap<TileGridPoint, Box<StrokeTile>>,
    mut clip: Option<&mut Clip>,
    offset: DocumentVector,
    copies: &[Affine],
    dab: &Dab,
    touched: &mut Vec<TileGridPoint>,
) {
    touched.extend(rasterise(tiles, clip.as_deref_mut(), offset, dab));
    for copy in copies {
        let (x, y) = symmetry::map(*copy, dab.center.x, dab.center.y);
        let mirrored = Dab {
            center: DocumentPoint::new(x, y),
            ..*dab
        };
        touched.extend(rasterise(tiles, clip.as_deref_mut(), offset, &mirrored));
    }
}

fn rasterise(
    tiles: &mut HashMap<TileGridPoint, Box<StrokeTile>>,
    mut clip: Option<&mut Clip>,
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
            let mask = match clip.as_deref_mut() {
                Some(clip) => match clip.mask(point, offset) {
                    Some(mask) => Some(mask),
                    None => continue,
                },
                None => None,
            };
            let (x0, x1) = (min_x.max(origin_x), max_x.min(origin_x + size - 1));
            let (y0, y1) = (min_y.max(origin_y), max_y.min(origin_y + size - 1));
            let mut covered = (y0..=y1)
                .flat_map(|y| (x0..=x1).map(move |x| (x, y)))
                .filter_map(|(x, y)| {
                    let dx = (x as f32 + 0.5) - centre_x;
                    let dy = (y as f32 + 0.5) - centre_y;
                    let inside = mask.is_none_or(|mask| {
                        mask[((y - origin_y) * size + (x - origin_x)) as usize]
                    });
                    let amount = if inside { dab.coverage(dx, dy) } else { 0 };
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
                *value = accumulate(*value, amount, dab.ceiling);
            }
            touched.push(point);
        }
    }
    touched
}
