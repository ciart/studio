use std::collections::HashMap;

use studio_color::{Converter, Depth, Intent, Layout, Model, Order, Profile};
use studio_core::{
    color_space::ColorSpace,
    layer::{
        mask::MaskBlock,
        raster::{AnyCel, RASTER_TILE_PIXEL_COUNT, RASTER_TILE_SIZE, RasterCel},
    },
    pixel::{Bgra8, Bgra16, Color},
    space::{DocumentVector, TileGridPoint},
};
use studio_psd::compression::Rows;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mode {
    Gray,
    Rgb,
    Cmyk,
    Lab,
    Indexed,
    Bitmap,
}

impl Mode {
    pub fn channels(self) -> usize {
        match self {
            Self::Gray | Self::Indexed | Self::Bitmap => 1,
            Self::Rgb | Self::Lab => 3,
            Self::Cmyk => 4,
        }
    }
}

pub struct Plan {
    pub mode: Mode,
    pub depth: u16,
    pub wide: bool,
    pub color_space: ColorSpace,
    pub palette: Vec<[u8; 3]>,
    pub transparent: Option<u8>,
    converter: Option<Converter>,
}

impl Plan {
    pub fn new(
        mode: Mode,
        depth: u16,
        profile: Option<&[u8]>,
    ) -> Result<(Self, Option<&'static str>), studio_color::Error> {
        let wide = depth >= 16;
        let profile = match profile.map(Profile::from_icc) {
            Some(Ok(profile)) if Some(profile.model()) == model(mode) => Some(profile),
            Some(_) => None,
            None => None,
        };
        let profile = match (mode, profile) {
            (Mode::Lab, None) => Some(Profile::lab()),
            (_, profile) => profile,
        };
        let Some(profile) = profile else {
            let fallback = match mode {
                Mode::Cmyk => Some("CMYK 프로파일이 없어 단순 계산으로 바꿈"),
                _ => None,
            };
            return Ok((
                Self {
                    mode,
                    depth,
                    wide,
                    color_space: ColorSpace::Srgb,
                    palette: Vec::new(),
                    transparent: None,
                    converter: None,
                },
                fallback,
            ));
        };
        if let Some(color_space) = profile.equivalent_space() {
            return Ok((
                Self {
                    mode,
                    depth,
                    wide,
                    color_space,
                    palette: Vec::new(),
                    transparent: None,
                    converter: None,
                },
                None,
            ));
        }
        let color_space = profile.suggested_space();
        let Some(model) = model(mode) else {
            return Err(studio_color::Error::ModelMismatch);
        };
        let mut layout = Layout::new(
            model,
            if depth == 8 { Depth::U8 } else { Depth::U16Be },
            false,
        );
        if mode == Mode::Cmyk {
            layout = layout.inverted();
        }
        let converter = Converter::new(
            &profile,
            layout,
            color_space,
            if wide { Order::Bgra16 } else { Order::Bgra },
            Intent::RelativeColorimetric,
        )?;
        Ok((
            Self {
                mode,
                depth,
                wide,
                color_space,
                palette: Vec::new(),
                transparent: None,
                converter: Some(converter),
            },
            None,
        ))
    }

    fn linear(&self) -> bool {
        self.depth == 32 && self.mode != Mode::Lab && self.converter.is_none()
    }
}

fn model(mode: Mode) -> Option<Model> {
    match mode {
        Mode::Gray => Some(Model::Gray),
        Mode::Rgb => Some(Model::Rgb),
        Mode::Cmyk => Some(Model::Cmyk),
        Mode::Lab => Some(Model::Lab),
        Mode::Indexed | Mode::Bitmap => None,
    }
}

fn srgb_encode(linear: f32) -> f32 {
    if linear <= 0.003_130_8 {
        linear * 12.92
    } else {
        1.055 * linear.powf(1. / 2.4) - 0.055
    }
}

fn sample(native: &[u8], depth: u16, index: usize, linear: bool) -> u16 {
    match depth {
        1 => {
            let bit = native[index / 8] >> (7 - index % 8) & 1;
            if bit == 1 { 0 } else { 65535 }
        }
        8 => native[index] as u16 * 257,
        16 => u16::from_be_bytes([native[index * 2], native[index * 2 + 1]]),
        _ => {
            let bytes = &native[index * 4..index * 4 + 4];
            let value = f32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]).clamp(0., 1.);
            let value = if linear { srgb_encode(value) } else { value };
            (value * 65535.).round() as u16
        }
    }
}

fn narrow(value: u16) -> u8 {
    ((value as u32 * 255 + 32767) / 65535) as u8
}

pub struct Channel<'a> {
    rows: Option<Rows<'a>>,
    native: Vec<u8>,
    pub failed: bool,
}

impl<'a> Channel<'a> {
    pub fn new(rows: Option<Rows<'a>>) -> Self {
        let native = rows
            .as_ref()
            .map_or(Vec::new(), |rows| vec![0; rows.row_size()]);
        Self {
            rows,
            native,
            failed: false,
        }
    }

    pub fn is_present(&self) -> bool {
        self.rows.is_some()
    }

    fn next(&mut self) -> Option<&[u8]> {
        let rows = self.rows.as_mut()?;
        match rows.read(&mut self.native) {
            Ok(()) => Some(&self.native),
            Err(error) => {
                eprintln!("PSD 채널 읽기 실패: {error}");
                self.rows = None;
                self.failed = true;
                None
            }
        }
    }
}

pub struct Pixels<'a, 'p> {
    pub plan: &'p Plan,
    pub width: usize,
    pub height: usize,
    pub color: Vec<Channel<'a>>,
    pub alpha: Channel<'a>,
    pub unmatte: bool,
}

impl Pixels<'_, '_> {
    pub fn failed(&self) -> bool {
        self.alpha.failed || self.color.iter().any(|channel| channel.failed)
    }

    pub fn decode(&mut self, offset: DocumentVector) -> Option<AnyCel> {
        if self.plan.wide {
            self.decode_as::<Bgra16>(offset).map(AnyCel::from)
        } else {
            self.decode_as::<Bgra8>(offset).map(AnyCel::from)
        }
    }

    fn decode_as<P: PsdPixel>(&mut self, offset: DocumentVector) -> Option<RasterCel<P>> {
        let size = RASTER_TILE_SIZE;
        let (width, height) = (self.width, self.height);
        let depth = self.plan.depth;
        let linear = self.plan.linear();
        let channels = self.plan.mode.channels();
        let columns = width.div_ceil(size);
        let mut cel = RasterCel::new();
        cel.set_offset(offset);
        let mut any = false;
        let mut row = vec![P::TRANSPARENT; width];
        let mut alpha = vec![65535u16; width];
        let mut interleaved = vec![0u8; width * channels * if depth == 8 { 1 } else { 2 }];
        let mut samples = vec![0u16; width * channels];
        let mut band: Vec<Option<Box<[P; RASTER_TILE_PIXEL_COUNT]>>> = vec![None; columns];
        for y in 0..height {
            let local = y % size;
            for (index, channel) in self.color.iter_mut().enumerate() {
                match channel.next() {
                    Some(native) => {
                        for x in 0..width {
                            samples[x * channels + index] = sample(native, depth, x, linear);
                        }
                    }
                    None => {
                        for x in 0..width {
                            samples[x * channels + index] = 0;
                        }
                    }
                }
            }
            match self.alpha.next() {
                Some(native) => {
                    for (x, value) in alpha.iter_mut().enumerate() {
                        *value = sample(native, depth, x, false);
                    }
                }
                None => alpha.fill(65535),
            }
            self.convert(&samples, &mut interleaved, &mut row);
            for (pixel, alpha) in row.iter_mut().zip(&alpha) {
                pixel.apply_alpha(*alpha);
                if self.unmatte {
                    pixel.unmatte();
                }
            }
            for (column, tile) in band.iter_mut().enumerate() {
                let (left, right) = (column * size, ((column + 1) * size).min(width));
                let segment = &row[left..right];
                if tile.is_none() && segment.iter().all(|pixel| pixel.is_transparent()) {
                    continue;
                }
                let tile = tile.get_or_insert_with(|| Box::new([P::TRANSPARENT; RASTER_TILE_PIXEL_COUNT]));
                tile[local * size..local * size + segment.len()].copy_from_slice(segment);
            }
            if local == size - 1 || y == height - 1 {
                let tile_y = (y / size) as i32;
                for (column, tile) in band.iter_mut().enumerate() {
                    if let Some(tile) = tile.take() {
                        any = true;
                        *cel.pixels_mut(TileGridPoint::new(column as i32, tile_y)) = *tile;
                    }
                }
            }
        }
        any.then_some(cel)
    }

    fn convert<P: PsdPixel>(&self, samples: &[u16], interleaved: &mut [u8], row: &mut [P]) {
        let channels = self.plan.mode.channels();
        if let Some(converter) = &self.plan.converter {
            if self.plan.depth == 8 {
                for (byte, value) in interleaved.iter_mut().zip(samples) {
                    *byte = narrow(*value);
                }
            } else {
                for (bytes, value) in interleaved.chunks_exact_mut(2).zip(samples) {
                    bytes.copy_from_slice(&value.to_be_bytes());
                }
            }
            if converter
                .convert(interleaved, bytemuck::cast_slice_mut(row))
                .is_ok()
            {
                return;
            }
        }
        for (pixel, values) in row.iter_mut().zip(samples.chunks_exact(channels)) {
            let (r, g, b) = match self.plan.mode {
                Mode::Gray | Mode::Bitmap => (values[0], values[0], values[0]),
                Mode::Indexed => {
                    let index = narrow(values[0]);
                    let [r, g, b] = self
                        .plan
                        .palette
                        .get(index as usize)
                        .copied()
                        .unwrap_or([0; 3]);
                    *pixel = P::from_bgra8(Bgra8 {
                        b,
                        g,
                        r,
                        a: if self.plan.transparent == Some(index) {
                            0
                        } else {
                            255
                        },
                    });
                    continue;
                }
                Mode::Rgb => (values[0], values[1], values[2]),
                Mode::Cmyk => {
                    let k = values[3] as u32;
                    let ink = |value: u16| (value as u32 * k / 65535) as u16;
                    (ink(values[0]), ink(values[1]), ink(values[2]))
                }
                Mode::Lab => lab_to_srgb(values),
            };
            *pixel = P::opaque_wide(r, g, b);
        }
    }
}

trait PsdPixel: Color + bytemuck::Pod {
    fn opaque_wide(r: u16, g: u16, b: u16) -> Self;

    fn apply_alpha(&mut self, alpha: u16);

    fn unmatte(&mut self);
}

impl PsdPixel for Bgra8 {
    fn opaque_wide(r: u16, g: u16, b: u16) -> Self {
        Bgra8 {
            b: narrow(b),
            g: narrow(g),
            r: narrow(r),
            a: 255,
        }
    }

    fn apply_alpha(&mut self, alpha: u16) {
        self.a = (self.a as u32 * narrow(alpha) as u32 / 255) as u8;
    }

    fn unmatte(&mut self) {
        unmatte(self);
    }
}

impl PsdPixel for Bgra16 {
    fn opaque_wide(r: u16, g: u16, b: u16) -> Self {
        Bgra16 { b, g, r, a: 65535 }
    }

    fn apply_alpha(&mut self, alpha: u16) {
        self.a = ((self.a as u64 * alpha as u64 + 32767) / 65535) as u16;
    }

    fn unmatte(&mut self) {
        let alpha = self.a as i64;
        let channel = |value: u16| match alpha {
            0 => 0,
            65535 => value,
            _ => ((value as i64 - (65535 - alpha)) * 65535 / alpha).clamp(0, 65535) as u16,
        };
        *self = Bgra16 {
            b: channel(self.b),
            g: channel(self.g),
            r: channel(self.r),
            a: self.a,
        };
    }
}

fn lab_to_srgb(values: &[u16]) -> (u16, u16, u16) {
    let l = values[0] as f32 / 65535. * 100.;
    let a = values[1] as f32 / 257. - 128.;
    let b = values[2] as f32 / 257. - 128.;
    let fy = (l + 16.) / 116.;
    let (fx, fz) = (fy + a / 500., fy - b / 200.);
    let inverse = |t: f32| {
        if t > 6. / 29. {
            t * t * t
        } else {
            3. * (6f32 / 29.).powi(2) * (t - 4. / 29.)
        }
    };
    let (x, y, z) = (0.9642 * inverse(fx), inverse(fy), 0.8249 * inverse(fz));
    let r = 3.1339 * x - 1.6169 * y - 0.4906 * z;
    let g = -0.9788 * x + 1.9161 * y + 0.0335 * z;
    let bl = 0.0719 * x - 0.2290 * y + 1.4052 * z;
    let encode = |value: f32| (srgb_encode(value.clamp(0., 1.)) * 65535.).round() as u16;
    (encode(r), encode(g), encode(bl))
}

fn unmatte(pixel: &mut Bgra8) {
    let alpha = pixel.a as i32;
    let channel = |value: u8| match alpha {
        0 => 0,
        255 => value,
        _ => ((value as i32 - (255 - alpha)) * 255 / alpha).clamp(0, 255) as u8,
    };
    *pixel = Bgra8 {
        b: channel(pixel.b),
        g: channel(pixel.g),
        r: channel(pixel.r),
        a: pixel.a,
    };
}

pub struct SparseMask {
    pub blocks: HashMap<(i32, i32), Box<MaskBlock>>,
}

impl SparseMask {
    pub fn decode(
        channel: &mut Channel,
        width: usize,
        height: usize,
        depth: u16,
        outside: u8,
        density: impl Fn(u8) -> u8,
    ) -> Self {
        let size = RASTER_TILE_SIZE;
        let mut blocks = HashMap::new();
        let mut row = vec![0u8; width];
        for y in 0..height {
            match channel.next() {
                Some(native) => {
                    for (x, value) in row.iter_mut().enumerate() {
                        *value = density(narrow(sample(native, depth, x, false)));
                    }
                }
                None => break,
            }
            let (tile_y, local) = ((y / size) as i32, y % size);
            for (column, segment) in row.chunks(size).enumerate() {
                let key = (column as i32, tile_y);
                if !blocks.contains_key(&key) && segment.iter().all(|value| *value == outside) {
                    continue;
                }
                let block = blocks
                    .entry(key)
                    .or_insert_with(|| Box::new([outside; RASTER_TILE_PIXEL_COUNT]));
                block[local * size..local * size + segment.len()].copy_from_slice(segment);
            }
        }
        Self { blocks }
    }

    pub fn get(&self, x: usize, y: usize) -> Option<u8> {
        let size = RASTER_TILE_SIZE;
        let block = self.blocks.get(&((x / size) as i32, (y / size) as i32))?;
        Some(block[(y % size) * size + x % size])
    }
}
