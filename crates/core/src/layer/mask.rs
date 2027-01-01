use crate::{
    layer::raster::{RASTER_TILE_PIXEL_COUNT, RASTER_TILE_SIZE, RasterCel, RasterTile},
    space::{DocumentVector, TileGridPoint},
};

pub type MaskBlock = [u8; RASTER_TILE_PIXEL_COUNT];

pub struct LayerMask {
    cel: RasterCel<u8>,
    outside: u8,
    is_enabled: bool,
}

impl LayerMask {
    pub fn new(outside: u8) -> Self {
        Self {
            cel: RasterCel::new(),
            outside,
            is_enabled: true,
        }
    }

    pub fn from_tiles(
        outside: u8,
        is_enabled: bool,
        offset: DocumentVector,
        tiles: impl IntoIterator<Item = (TileGridPoint, MaskBlock)>,
    ) -> Self {
        let mut mask = Self::new(outside);
        mask.is_enabled = is_enabled;
        mask.cel.set_offset(offset);
        for (point, values) in tiles {
            let encoded = values.map(|value| value.wrapping_sub(outside));
            if encoded.iter().all(|stored| *stored == 0) {
                continue;
            }
            *mask.cel.pixels_mut(point) = encoded;
        }
        mask
    }

    pub fn duplicate(&self) -> Self {
        Self {
            cel: self.cel.duplicate(),
            outside: self.outside,
            is_enabled: self.is_enabled,
        }
    }

    pub fn outside(&self) -> u8 {
        self.outside
    }

    pub fn is_enabled(&self) -> bool {
        self.is_enabled
    }

    pub(crate) fn set_enabled(&mut self, is_enabled: bool) {
        self.is_enabled = is_enabled;
    }

    pub fn offset(&self) -> DocumentVector {
        self.cel.offset()
    }

    pub(crate) fn set_offset(&mut self, offset: DocumentVector) {
        self.cel.set_offset(offset);
    }

    pub(crate) fn cel(&self) -> &RasterCel<u8> {
        &self.cel
    }

    pub(crate) fn cel_mut(&mut self) -> &mut RasterCel<u8> {
        &mut self.cel
    }

    pub fn tile_points(&self) -> impl Iterator<Item = TileGridPoint> + '_ {
        self.cel.tile_points()
    }

    pub(crate) fn decode(&self, stored: u8) -> u8 {
        stored.wrapping_add(self.outside)
    }

    pub(crate) fn encode(&self, value: u8) -> u8 {
        value.wrapping_sub(self.outside)
    }

    pub fn value(&self, x: i32, y: i32) -> u8 {
        let offset = self.cel.offset();
        self.decode(self.cel.pixel(crate::space::LayerPoint::new(x - offset.x, y - offset.y)))
    }

    pub(crate) fn tile_values(&self, point: TileGridPoint) -> MaskBlock {
        match self.cel.tile(point) {
            Some(RasterTile::Pixels(pixels)) => (**pixels).map(|stored| self.decode(stored)),
            Some(RasterTile::Uniform(stored)) => [self.decode(*stored); RASTER_TILE_PIXEL_COUNT],
            None => [self.outside; RASTER_TILE_PIXEL_COUNT],
        }
    }

    pub(crate) fn block(&self, origin: (i32, i32), block: &mut MaskBlock) {
        let size = RASTER_TILE_SIZE as i32;
        let offset = self.cel.offset();
        let min_x = origin.0 - offset.x;
        let min_y = origin.1 - offset.y;
        for tile_y in min_y.div_euclid(size)..=(min_y + size - 1).div_euclid(size) {
            for tile_x in min_x.div_euclid(size)..=(min_x + size - 1).div_euclid(size) {
                let tile = self.cel.tile(TileGridPoint::new(tile_x, tile_y));
                let x0 = min_x.max(tile_x * size);
                let x1 = (min_x + size).min(tile_x * size + size);
                for y in min_y.max(tile_y * size)..(min_y + size).min(tile_y * size + size) {
                    let row = ((y - min_y) * size - min_x) as isize;
                    let source = ((y - tile_y * size) * size - tile_x * size) as isize;
                    for x in x0..x1 {
                        let stored = match tile {
                            Some(RasterTile::Pixels(pixels)) => pixels[(source + x as isize) as usize],
                            Some(RasterTile::Uniform(stored)) => *stored,
                            None => 0,
                        };
                        block[(row + x as isize) as usize] = self.decode(stored);
                    }
                }
            }
        }
    }
}
