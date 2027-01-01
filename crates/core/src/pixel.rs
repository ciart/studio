use crate::layer::{
    adjustment::{AdjustmentTable, ColorMemo},
    blend::BlendMode,
    raster::{AnyCel, AnyRaster, AnySpans, AnyTiles, CelTiles, Raster, RasterCel, RasterSpan, RasterTilePixels},
};
use crate::tile_store::TilePixels;
use std::sync::Arc;
use crate::layer::blend::{eight, sixteen};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Depth {
    #[default]
    Eight,
    Sixteen,
}

impl Depth {
    pub const ALL: [Self; 2] = [Self::Eight, Self::Sixteen];

    pub fn label(self) -> &'static str {
        match self {
            Self::Eight => "8-bit",
            Self::Sixteen => "16-bit",
        }
    }

    pub fn is_eight(&self) -> bool {
        *self == Self::Eight
    }
}

pub trait Pixel: Copy + PartialEq + 'static {
    const TRANSPARENT: Self;

    fn is_transparent(&self) -> bool;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, bytemuck::Pod, bytemuck::Zeroable, serde::Serialize, serde::Deserialize)]
#[repr(C)]
pub struct Bgra8 {
    pub b: u8,
    pub g: u8,
    pub r: u8,
    pub a: u8,
}

impl Bgra8 {
    pub fn as_bytes(pixels: &[Self]) -> &[u8] {
        bytemuck::cast_slice(pixels)
    }
}

impl Pixel for Bgra8 {
    const TRANSPARENT: Self = Self { b: 0, g: 0, r: 0, a: 0 };

    fn is_transparent(&self) -> bool {
        self.a == 0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
pub struct Bgra16 {
    pub b: u16,
    pub g: u16,
    pub r: u16,
    pub a: u16,
}

impl Bgra16 {
    pub fn as_bytes(pixels: &[Self]) -> &[u8] {
        bytemuck::cast_slice(pixels)
    }
}

impl Pixel for Bgra16 {
    const TRANSPARENT: Self = Self { b: 0, g: 0, r: 0, a: 0 };

    fn is_transparent(&self) -> bool {
        self.a == 0
    }
}

pub trait Color: Pixel + Eq + Send + Sync + bytemuck::Pod + std::fmt::Debug {
    const DEPTH: Depth;

    const MAX: u32;

    fn channels(self) -> [u32; 4];

    fn from_channels(channels: [u32; 4]) -> Self;

    fn near(self, other: Self, tolerance: u8) -> bool {
        let tolerance = tolerance as u32 * (Self::MAX / 255);
        let (a, b) = (self.channels(), other.channels());
        (0..4).all(|index| a[index].abs_diff(b[index]) <= tolerance)
    }

    fn cel(cel: &AnyCel) -> Option<&RasterCel<Self>>;

    fn tiles_mut(tiles: &mut AnyTiles) -> Option<&mut CelTiles<Self>>;

    fn from_bgra8(pixel: Bgra8) -> Self;

    fn from_wide(pixel: Bgra16) -> Option<Self>;

    fn to_bgra16(self) -> Bgra16;

    fn from_bgra16(pixel: Bgra16) -> Self;

    fn to_bgra8(self) -> Bgra8;

    fn raster(raster: &AnyRaster) -> Option<&Raster<Self>>;

    fn raster_mut(raster: &mut AnyRaster) -> Option<&mut Raster<Self>>;

    fn wrap(raster: Raster<Self>) -> AnyRaster;

    fn wrap_cel(cel: RasterCel<Self>) -> AnyCel;

    fn tile_pixels(pixels: Arc<RasterTilePixels<Self>>) -> TilePixels;

    fn from_tile_pixels(pixels: &TilePixels) -> Option<Arc<RasterTilePixels<Self>>>;

    fn take_cel(cel: AnyCel) -> Option<RasterCel<Self>>;

    fn wrap_tiles(tiles: CelTiles<Self>) -> AnyTiles;

    fn take_tiles(tiles: AnyTiles) -> Option<CelTiles<Self>>;

    fn wrap_spans(spans: Vec<RasterSpan<Self>>) -> AnySpans;

    fn take_spans(spans: AnySpans) -> Option<Vec<RasterSpan<Self>>>;

    fn blend(mode: BlendMode, below: Self, above: Self, opacity: u8, clip: bool, position: (i32, i32)) -> Self;

    fn blend_buffer(mode: BlendMode, below: Self, above: Self, opacity: u8, clip: bool, position: (i32, i32)) -> Self;

    fn blend_premultiplied(below: Self, above: Self, opacity: u8) -> Self;

    fn over_straight(below: Self, above: Self) -> Self;

    fn premultiply(self) -> Self;

    fn unpremultiply(self) -> Self;

    fn mix(below: Self, above: Self, amount: u8) -> Self;

    fn average(quad: [Self; 4]) -> Self;

    fn masked(self, value: u8) -> Self;

    fn scale_alpha(self, amount: u8) -> Self;

    fn alpha8(self) -> u8;

    fn opaque(self) -> Self;

    fn paint(below: Self, color: Bgra8, coverage: u16, opacity: u8) -> Self;

    fn erase(below: Self, coverage: u16, opacity: u8) -> Self;

    fn with_alpha_of(self, other: Self) -> Self;

    fn adjust(table: &AdjustmentTable, pixel: Self, memo: Option<&mut ColorMemo>) -> Self;
}

impl Pixel for u8 {
    const TRANSPARENT: Self = 0;

    fn is_transparent(&self) -> bool {
        *self == 0
    }
}

impl Color for Bgra8 {
    const DEPTH: Depth = Depth::Eight;

    const MAX: u32 = 255;

    fn from_wide(_pixel: Bgra16) -> Option<Self> {
        None
    }

    fn to_bgra16(self) -> Bgra16 {
        Bgra16::from_bgra8(self)
    }

    fn from_bgra16(pixel: Bgra16) -> Self {
        pixel.to_bgra8()
    }

    fn channels(self) -> [u32; 4] {
        [self.b as u32, self.g as u32, self.r as u32, self.a as u32]
    }

    fn from_channels(channels: [u32; 4]) -> Self {
        Self {
            b: channels[0] as u8,
            g: channels[1] as u8,
            r: channels[2] as u8,
            a: channels[3] as u8,
        }
    }

    fn cel(cel: &AnyCel) -> Option<&RasterCel<Self>> {
        match cel {
            AnyCel::Eight(cel) => Some(cel),
            _ => None,
        }
    }

    fn tiles_mut(tiles: &mut AnyTiles) -> Option<&mut CelTiles<Self>> {
        match tiles {
            AnyTiles::Eight(tiles) => Some(tiles),
            _ => None,
        }
    }

    fn from_bgra8(pixel: Bgra8) -> Self {
        pixel
    }

    fn to_bgra8(self) -> Bgra8 {
        self
    }

    fn raster(raster: &AnyRaster) -> Option<&Raster<Self>> {
        match raster {
            AnyRaster::Eight(raster) => Some(raster),
            AnyRaster::Sixteen(_) => None,
        }
    }

    fn raster_mut(raster: &mut AnyRaster) -> Option<&mut Raster<Self>> {
        match raster {
            AnyRaster::Eight(raster) => Some(raster),
            AnyRaster::Sixteen(_) => None,
        }
    }

    fn wrap(raster: Raster<Self>) -> AnyRaster {
        AnyRaster::Eight(raster)
    }

    fn wrap_cel(cel: RasterCel<Self>) -> AnyCel {
        AnyCel::Eight(cel)
    }

    fn tile_pixels(pixels: Arc<RasterTilePixels<Self>>) -> TilePixels {
        TilePixels::Eight(pixels)
    }

    fn from_tile_pixels(pixels: &TilePixels) -> Option<Arc<RasterTilePixels<Self>>> {
        match pixels {
            TilePixels::Eight(pixels) => Some(pixels.clone()),
            TilePixels::Sixteen(pixels) => Some(Arc::new(pixels.map(Bgra16::to_bgra8))),
        }
    }

    fn take_cel(cel: AnyCel) -> Option<RasterCel<Self>> {
        match cel {
            AnyCel::Eight(cel) => Some(cel),
            AnyCel::Sixteen(_) => None,
        }
    }

    fn wrap_tiles(tiles: CelTiles<Self>) -> AnyTiles {
        AnyTiles::Eight(tiles)
    }

    fn take_tiles(tiles: AnyTiles) -> Option<CelTiles<Self>> {
        match tiles {
            AnyTiles::Eight(tiles) => Some(tiles),
            AnyTiles::Sixteen(_) => None,
        }
    }

    fn wrap_spans(spans: Vec<RasterSpan<Self>>) -> AnySpans {
        AnySpans::Eight(spans)
    }

    fn take_spans(spans: AnySpans) -> Option<Vec<RasterSpan<Self>>> {
        match spans {
            AnySpans::Eight(spans) => Some(spans),
            AnySpans::Sixteen(_) => None,
        }
    }

    fn blend(mode: BlendMode, below: Self, above: Self, opacity: u8, clip: bool, position: (i32, i32)) -> Self {
        eight::blend(mode, below, above, opacity, clip, position)
    }

    fn blend_buffer(mode: BlendMode, below: Self, above: Self, opacity: u8, clip: bool, position: (i32, i32)) -> Self {
        eight::blend_buffer(mode, below, above, opacity, clip, position)
    }

    fn blend_premultiplied(below: Self, above: Self, opacity: u8) -> Self {
        eight::blend_premultiplied(below, above, opacity)
    }

    fn over_straight(below: Self, above: Self) -> Self {
        eight::over_straight(below, above)
    }

    fn premultiply(self) -> Self {
        eight::premultiply(self)
    }

    fn unpremultiply(self) -> Self {
        eight::unpremultiply(self)
    }

    fn mix(below: Self, above: Self, amount: u8) -> Self {
        eight::mix(below, above, amount)
    }

    fn average(quad: [Self; 4]) -> Self {
        eight::average(quad)
    }

    fn masked(self, value: u8) -> Self {
        eight::mask(self, value)
    }

    fn scale_alpha(self, amount: u8) -> Self {
        Self { a: eight::scale(self.a, amount), ..self }
    }

    fn alpha8(self) -> u8 {
        self.a
    }

    fn opaque(self) -> Self {
        Self { a: 255, ..self }
    }

    fn with_alpha_of(self, other: Self) -> Self {
        Self { a: other.a, ..self }
    }

    fn paint(below: Self, color: Bgra8, coverage: u16, opacity: u8) -> Self {
        eight::paint(below, color, coverage, opacity)
    }

    fn erase(below: Self, coverage: u16, opacity: u8) -> Self {
        eight::erase(below, coverage, opacity)
    }

    fn adjust(table: &AdjustmentTable, pixel: Self, memo: Option<&mut ColorMemo>) -> Self {
        match memo {
            Some(memo) => table.apply_memo(pixel, memo),
            None => table.apply(pixel),
        }
    }
}

fn widen(value: u8) -> u16 {
    value as u16 * 257
}

fn narrow(value: u16) -> u8 {
    ((value as u32 * 255 + 32767) / 65535) as u8
}

impl Color for Bgra16 {
    const DEPTH: Depth = Depth::Sixteen;

    const MAX: u32 = 65535;

    fn from_wide(pixel: Bgra16) -> Option<Self> {
        Some(pixel)
    }

    fn to_bgra16(self) -> Bgra16 {
        self
    }

    fn from_bgra16(pixel: Bgra16) -> Self {
        pixel
    }

    fn channels(self) -> [u32; 4] {
        [self.b as u32, self.g as u32, self.r as u32, self.a as u32]
    }

    fn from_channels(channels: [u32; 4]) -> Self {
        Self {
            b: channels[0] as u16,
            g: channels[1] as u16,
            r: channels[2] as u16,
            a: channels[3] as u16,
        }
    }

    fn cel(cel: &AnyCel) -> Option<&RasterCel<Self>> {
        match cel {
            AnyCel::Sixteen(cel) => Some(cel),
            _ => None,
        }
    }

    fn tiles_mut(tiles: &mut AnyTiles) -> Option<&mut CelTiles<Self>> {
        match tiles {
            AnyTiles::Sixteen(tiles) => Some(tiles),
            _ => None,
        }
    }

    fn from_bgra8(pixel: Bgra8) -> Self {
        Self {
            b: widen(pixel.b),
            g: widen(pixel.g),
            r: widen(pixel.r),
            a: widen(pixel.a),
        }
    }

    fn to_bgra8(self) -> Bgra8 {
        Bgra8 {
            b: narrow(self.b),
            g: narrow(self.g),
            r: narrow(self.r),
            a: narrow(self.a),
        }
    }

    fn raster(raster: &AnyRaster) -> Option<&Raster<Self>> {
        match raster {
            AnyRaster::Sixteen(raster) => Some(raster),
            AnyRaster::Eight(_) => None,
        }
    }

    fn raster_mut(raster: &mut AnyRaster) -> Option<&mut Raster<Self>> {
        match raster {
            AnyRaster::Sixteen(raster) => Some(raster),
            AnyRaster::Eight(_) => None,
        }
    }

    fn wrap(raster: Raster<Self>) -> AnyRaster {
        AnyRaster::Sixteen(raster)
    }

    fn wrap_cel(cel: RasterCel<Self>) -> AnyCel {
        AnyCel::Sixteen(cel)
    }

    fn tile_pixels(pixels: Arc<RasterTilePixels<Self>>) -> TilePixels {
        TilePixels::Sixteen(pixels)
    }

    fn from_tile_pixels(pixels: &TilePixels) -> Option<Arc<RasterTilePixels<Self>>> {
        match pixels {
            TilePixels::Sixteen(pixels) => Some(pixels.clone()),
            TilePixels::Eight(pixels) => Some(Arc::new(pixels.map(Self::from_bgra8))),
        }
    }

    fn take_cel(cel: AnyCel) -> Option<RasterCel<Self>> {
        match cel {
            AnyCel::Sixteen(cel) => Some(cel),
            AnyCel::Eight(_) => None,
        }
    }

    fn wrap_tiles(tiles: CelTiles<Self>) -> AnyTiles {
        AnyTiles::Sixteen(tiles)
    }

    fn take_tiles(tiles: AnyTiles) -> Option<CelTiles<Self>> {
        match tiles {
            AnyTiles::Sixteen(tiles) => Some(tiles),
            AnyTiles::Eight(_) => None,
        }
    }

    fn wrap_spans(spans: Vec<RasterSpan<Self>>) -> AnySpans {
        AnySpans::Sixteen(spans)
    }

    fn take_spans(spans: AnySpans) -> Option<Vec<RasterSpan<Self>>> {
        match spans {
            AnySpans::Sixteen(spans) => Some(spans),
            AnySpans::Eight(_) => None,
        }
    }

    fn blend(mode: BlendMode, below: Self, above: Self, opacity: u8, clip: bool, position: (i32, i32)) -> Self {
        sixteen::blend(mode, below, above, opacity, clip, position)
    }

    fn blend_buffer(mode: BlendMode, below: Self, above: Self, opacity: u8, clip: bool, position: (i32, i32)) -> Self {
        sixteen::blend_buffer(mode, below, above, opacity, clip, position)
    }

    fn blend_premultiplied(below: Self, above: Self, opacity: u8) -> Self {
        sixteen::blend_premultiplied(below, above, opacity)
    }

    fn over_straight(below: Self, above: Self) -> Self {
        sixteen::over_straight(below, above)
    }

    fn premultiply(self) -> Self {
        sixteen::premultiply(self)
    }

    fn unpremultiply(self) -> Self {
        sixteen::unpremultiply(self)
    }

    fn mix(below: Self, above: Self, amount: u8) -> Self {
        sixteen::mix(below, above, amount)
    }

    fn average(quad: [Self; 4]) -> Self {
        sixteen::average(quad)
    }

    fn masked(self, value: u8) -> Self {
        sixteen::mask(self, value)
    }

    fn scale_alpha(self, amount: u8) -> Self {
        Self { a: sixteen::scale(self.a, amount), ..self }
    }

    fn alpha8(self) -> u8 {
        narrow(self.a)
    }

    fn opaque(self) -> Self {
        Self { a: 65535, ..self }
    }

    fn with_alpha_of(self, other: Self) -> Self {
        Self { a: other.a, ..self }
    }

    fn paint(below: Self, color: Bgra8, coverage: u16, opacity: u8) -> Self {
        sixteen::paint(below, color, coverage, opacity)
    }

    fn erase(below: Self, coverage: u16, opacity: u8) -> Self {
        sixteen::erase(below, coverage, opacity)
    }

    fn adjust(table: &AdjustmentTable, pixel: Self, _memo: Option<&mut ColorMemo>) -> Self {
        table.apply16(pixel)
    }
}
