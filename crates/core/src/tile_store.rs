use std::{collections::HashMap, sync::Arc};

use crate::{
    layer::raster::RasterTilePixels,
    pixel::{Bgra8, Bgra16, Color, Depth, Pixel},
};

#[derive(Clone, PartialEq)]
pub enum TilePixels {
    Eight(Arc<RasterTilePixels<Bgra8>>),
    Sixteen(Arc<RasterTilePixels<Bgra16>>),
}

impl TilePixels {
    pub fn bytes(&self) -> &[u8] {
        match self {
            Self::Eight(pixels) => Bgra8::as_bytes(&pixels[..]),
            Self::Sixteen(pixels) => Bgra16::as_bytes(&pixels[..]),
        }
    }

    pub fn depth(&self) -> Depth {
        match self {
            Self::Eight(_) => Depth::Eight,
            Self::Sixteen(_) => Depth::Sixteen,
        }
    }

    pub fn bgra8(&self, index: usize) -> Bgra8 {
        match self {
            Self::Eight(pixels) => pixels[index],
            Self::Sixteen(pixels) => pixels[index].to_bgra8(),
        }
    }

    pub fn narrow(&self) -> Arc<RasterTilePixels<Bgra8>> {
        match self {
            Self::Eight(pixels) => pixels.clone(),
            Self::Sixteen(pixels) => Arc::new(pixels.map(Bgra16::to_bgra8)),
        }
    }

    pub fn is_transparent(&self) -> bool {
        match self {
            Self::Eight(pixels) => pixels.iter().all(Pixel::is_transparent),
            Self::Sixteen(pixels) => pixels.iter().all(Pixel::is_transparent),
        }
    }
}

impl From<Arc<RasterTilePixels<Bgra8>>> for TilePixels {
    fn from(pixels: Arc<RasterTilePixels<Bgra8>>) -> Self {
        Self::Eight(pixels)
    }
}

impl From<Arc<RasterTilePixels<Bgra16>>> for TilePixels {
    fn from(pixels: Arc<RasterTilePixels<Bgra16>>) -> Self {
        Self::Sixteen(pixels)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub struct TileHash(pub [u8; 32]);

impl TileHash {
    pub fn of(pixels: &TilePixels) -> Self {
        Self(*blake3::hash(pixels.bytes()).as_bytes())
    }
}

#[derive(Clone, Default)]
pub struct TileStore {
    tiles: HashMap<TileHash, TilePixels>,
}

impl TileStore {
    pub fn put(&mut self, pixels: TilePixels) -> TileHash {
        let hash = TileHash::of(&pixels);
        self.tiles.entry(hash).or_insert(pixels);
        hash
    }

    pub(crate) fn insert(&mut self, hash: TileHash, pixels: TilePixels) {
        self.tiles.entry(hash).or_insert(pixels);
    }

    pub fn get(&self, hash: &TileHash) -> Option<&TilePixels> {
        self.tiles.get(hash)
    }
}
