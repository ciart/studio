use std::{
    io::{BufRead, Seek, SeekFrom},
    sync::Arc,
};

use anyhow::{Result, bail};
use image::{DynamicImage, ImageBuffer, ImageFormat, ImageReader, Luma, LumaA, Rgb, Rgba};
use studio_color::{Order, Profile};
use studio_core::{
    color_space::ColorSpace,
    layer::raster::{RASTER_TILE_PIXEL_COUNT, RASTER_TILE_SIZE},
    pixel::{Bgra8, Bgra16, Depth, Pixel as _},
    space::TileGridPoint,
    tile_store::TilePixels,
};

use crate::color_profile;

pub type Tile = (TileGridPoint, TilePixels);

pub struct Decoded {
    pub width: u32,
    pub height: u32,
    pub color_space: ColorSpace,
    pub depth: Depth,
    pub tiles: Vec<Tile>,
}

const TILE_BYTES: u64 = (RASTER_TILE_PIXEL_COUNT * 4 + 64) as u64;

pub fn memory_budget() -> Option<u64> {
    #[cfg(target_os = "ios")]
    {
        unsafe extern "C" {
            fn os_proc_available_memory() -> usize;
        }
        let available = unsafe { os_proc_available_memory() } as u64;
        (available > 0).then_some(available)
    }
    #[cfg(target_os = "macos")]
    {
        unsafe extern "C" {
            fn sysctlbyname(
                name: *const std::ffi::c_char,
                old: *mut std::ffi::c_void,
                length: *mut usize,
                new: *mut std::ffi::c_void,
                new_length: usize,
            ) -> std::ffi::c_int;
        }
        let mut bytes = 0u64;
        let mut length = size_of::<u64>();
        let status = unsafe {
            sysctlbyname(
                c"hw.memsize".as_ptr(),
                (&raw mut bytes).cast(),
                &mut length,
                std::ptr::null_mut(),
                0,
            )
        };
        (status == 0 && bytes > 0).then_some(bytes)
    }
    #[cfg(not(any(target_os = "ios", target_os = "macos")))]
    {
        None
    }
}

fn gigabytes(bytes: u64) -> f64 {
    bytes as f64 / (1u64 << 30) as f64
}

pub fn decode<R: BufRead + Seek>(
    mut source: R,
    format: Option<ImageFormat>,
    keep_hidden: bool,
    wide: bool,
    target: Option<ColorSpace>,
) -> Result<Decoded> {
    let start = source.stream_position()?;
    let mut header = [0u8; 29];
    let read = source.read(&mut header)?;
    source.seek(SeekFrom::Start(start))?;
    let png = read == header.len() && header[..8] == *b"\x89PNG\r\n\x1a\n" && header[12..16] == *b"IHDR";
    if png && header[28] == 0 {
        return decode_png(source, keep_hidden, wide, target);
    }
    let mut probe = ImageReader::new(&mut source);
    if let Some(format) = format {
        probe.set_format(format);
    }
    let (width, height) = probe.with_guessed_format()?.into_dimensions()?;
    source.seek(SeekFrom::Start(start))?;
    let needed = width as u64 * height as u64 * 4 * 3;
    if let Some(budget) = memory_budget()
        && needed > budget
    {
        bail!(
            "{width}×{height} 이미지는 메모리가 부족해 읽을 수 없음 (약 {:.1} GB 필요, 이 기기 {:.1} GB)",
            gigabytes(needed),
            gigabytes(budget)
        );
    }
    let mut reader = ImageReader::new(source);
    if let Some(format) = format {
        reader.set_format(format);
    }
    let (mut image, color_space) = color_profile::decode(reader)?;
    if let Some(target) = target {
        color_profile::convert(&mut image, color_space, target);
    }
    let mut tiles = Vec::new();
    let size = RASTER_TILE_SIZE as u32;
    for tile_y in 0..height.div_ceil(size) {
        let top = tile_y * size;
        let rows = size.min(height - top);
        let row = width as usize * 4;
        let raw = &image.as_raw()[top as usize * row..(top + rows) as usize * row];
        push_band(raw, width, rows, tile_y as i32, keep_hidden, false, &mut tiles);
    }
    Ok(Decoded {
        width,
        height,
        color_space,
        depth: Depth::Eight,
        tiles,
    })
}

enum Plan {
    Plain,
    Transform(Profile, ColorSpace),
}

fn decode_png<R: BufRead + Seek>(
    source: R,
    keep_hidden: bool,
    wide: bool,
    target: Option<ColorSpace>,
) -> Result<Decoded> {
    let mut decoder = png::Decoder::new_with_limits(source, png::Limits { bytes: usize::MAX });
    decoder.set_transformations(png::Transformations::EXPAND);
    let mut reader = decoder.read_info()?;
    let (width, height) = (reader.info().width, reader.info().height);
    let (mut plan, mut color_space) = match reader.info().icc_profile.as_deref().map(Profile::from_icc) {
        None => (Plan::Plain, ColorSpace::Srgb),
        Some(Err(error)) => {
            eprintln!("ICC 프로파일 무시: {error}");
            (Plan::Plain, ColorSpace::Srgb)
        }
        Some(Ok(profile)) => match profile.equivalent_space() {
            Some(color_space) => (Plan::Plain, color_space),
            None => {
                let color_space = profile.suggested_space();
                (Plan::Transform(profile, color_space), color_space)
            }
        },
    };
    let (color, depth) = reader.output_color_type();
    let wide = wide && depth == png::BitDepth::Sixteen;
    let order = if wide { Order::Rgba16 } else { Order::Rgba };
    let plain = |band: DynamicImage| -> Vec<u8> {
        if wide {
            bytemuck::cast_slice(band.into_rgba16().as_raw()).to_vec()
        } else {
            band.into_rgba8().into_raw()
        }
    };
    let line = reader
        .output_line_size(width)
        .ok_or_else(|| anyhow::anyhow!("PNG 줄 크기 계산 실패"))?;
    let budget = memory_budget();
    let size = RASTER_TILE_SIZE as u32;
    let mut tiles = Vec::new();
    let mut raw = Vec::with_capacity(line * size as usize);
    for tile_y in 0..height.div_ceil(size) {
        let rows = size.min(height - tile_y * size);
        raw.clear();
        for _ in 0..rows {
            let Some(row) = reader.next_row()? else {
                bail!("PNG 데이터가 중간에 끝남");
            };
            raw.extend_from_slice(row.data());
        }
        let band = band_image(&raw, width, rows, color, depth)?;
        let mut rgba = match &plan {
            Plan::Plain => plain(band),
            Plan::Transform(profile, space) => match color_profile::transform_pixels(&band, profile, *space, order) {
                Ok(converted) => converted,
                Err(error) if tile_y == 0 => {
                    eprintln!("ICC 변환 실패: {error}");
                    plan = Plan::Plain;
                    color_space = ColorSpace::Srgb;
                    plain(band)
                }
                Err(error) => bail!("ICC 변환 실패: {error}"),
            },
        };
        if let Some(target) = target {
            color_profile::convert_pixels(&mut rgba, width.max(1) as usize, wide, color_space, target);
        }
        push_band(&rgba, width, rows, tile_y as i32, keep_hidden, wide, &mut tiles);
        if let Some(budget) = budget
            && tiles.len() as u64 * TILE_BYTES * (1 + wide as u64) > budget
        {
            bail!(
                "{width}×{height} 이미지는 메모리가 부족해 다 읽지 못함 (이 기기 {:.1} GB)",
                gigabytes(budget)
            );
        }
    }
    Ok(Decoded {
        width,
        height,
        color_space,
        depth: if wide { Depth::Sixteen } else { Depth::Eight },
        tiles,
    })
}

fn band_image(raw: &[u8], width: u32, rows: u32, color: png::ColorType, depth: png::BitDepth) -> Result<DynamicImage> {
    let wide = || -> Vec<u16> { raw.chunks_exact(2).map(|pair| u16::from_be_bytes([pair[0], pair[1]])).collect() };
    let image = match (color, depth) {
        (png::ColorType::Grayscale, png::BitDepth::Sixteen) => {
            ImageBuffer::<Luma<u16>, _>::from_raw(width, rows, wide()).map(DynamicImage::ImageLuma16)
        }
        (png::ColorType::GrayscaleAlpha, png::BitDepth::Sixteen) => {
            ImageBuffer::<LumaA<u16>, _>::from_raw(width, rows, wide()).map(DynamicImage::ImageLumaA16)
        }
        (png::ColorType::Rgb, png::BitDepth::Sixteen) => {
            ImageBuffer::<Rgb<u16>, _>::from_raw(width, rows, wide()).map(DynamicImage::ImageRgb16)
        }
        (png::ColorType::Rgba, png::BitDepth::Sixteen) => {
            ImageBuffer::<Rgba<u16>, _>::from_raw(width, rows, wide()).map(DynamicImage::ImageRgba16)
        }
        (png::ColorType::Grayscale, png::BitDepth::Eight) => {
            ImageBuffer::<Luma<u8>, _>::from_raw(width, rows, raw.to_vec()).map(DynamicImage::ImageLuma8)
        }
        (png::ColorType::GrayscaleAlpha, png::BitDepth::Eight) => {
            ImageBuffer::<LumaA<u8>, _>::from_raw(width, rows, raw.to_vec()).map(DynamicImage::ImageLumaA8)
        }
        (png::ColorType::Rgb, png::BitDepth::Eight) => {
            ImageBuffer::<Rgb<u8>, _>::from_raw(width, rows, raw.to_vec()).map(DynamicImage::ImageRgb8)
        }
        (png::ColorType::Rgba, png::BitDepth::Eight) => {
            ImageBuffer::<Rgba<u8>, _>::from_raw(width, rows, raw.to_vec()).map(DynamicImage::ImageRgba8)
        }
        _ => None,
    };
    image.ok_or_else(|| anyhow::anyhow!("지원하지 않는 PNG 형식: {color:?} {depth:?}"))
}

fn push_band(raw: &[u8], width: u32, rows: u32, tile_y: i32, keep_hidden: bool, wide: bool, tiles: &mut Vec<Tile>) {
    let size = RASTER_TILE_SIZE as u32;
    let channel = |index: usize| -> u16 {
        if wide {
            u16::from_ne_bytes([raw[index * 2], raw[index * 2 + 1]])
        } else {
            raw[index] as u16
        }
    };
    for tile_x in 0..width.div_ceil(size) {
        let (left, right) = (tile_x * size, ((tile_x + 1) * size).min(width));
        let offset = |x: u32, y: u32| (y as usize * width as usize + x as usize) * 4;
        let visible = (0..rows).any(|y| (left..right).any(|x| channel(offset(x, y) + 3) != 0));
        if !visible {
            continue;
        }
        let pixel = |x: u32, y: u32| {
            let index = offset(x, y);
            [channel(index), channel(index + 1), channel(index + 2), channel(index + 3)]
        };
        let place = |x: u32, y: u32| (y * size + x - left) as usize;
        let pixels = if wide {
            let mut pixels = Arc::new([Bgra16::TRANSPARENT; RASTER_TILE_PIXEL_COUNT]);
            let target = Arc::make_mut(&mut pixels);
            for y in 0..rows {
                for x in left..right {
                    let [r, g, b, a] = pixel(x, y);
                    if a != 0 || keep_hidden {
                        target[place(x, y)] = Bgra16 { b, g, r, a };
                    }
                }
            }
            TilePixels::from(pixels)
        } else {
            let mut pixels = Arc::new([Bgra8::TRANSPARENT; RASTER_TILE_PIXEL_COUNT]);
            let target = Arc::make_mut(&mut pixels);
            for y in 0..rows {
                for x in left..right {
                    let [r, g, b, a] = pixel(x, y).map(|value| value as u8);
                    if a != 0 || keep_hidden {
                        target[place(x, y)] = Bgra8 { b, g, r, a };
                    }
                }
            }
            TilePixels::from(pixels)
        };
        tiles.push((TileGridPoint::new(tile_x as i32, tile_y), pixels));
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use image::{ImageBuffer, Rgba};
    use studio_core::{color_space::ColorSpace, pixel::Depth, tile_store::TilePixels};

    fn wide_png() -> Vec<u8> {
        let image = ImageBuffer::<Rgba<u16>, _>::from_fn(300, 70, |x, y| Rgba([x as u16 * 211, y as u16 * 937, 40_001, 65535]));
        let mut bytes = Vec::new();
        image.write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Png).unwrap();
        bytes
    }

    #[test]
    fn sixteen_bit_png_keeps_depth() {
        let decoded = super::decode(Cursor::new(wide_png()), None, true, true, None).unwrap();
        assert_eq!(decoded.depth, Depth::Sixteen);
        let (_, TilePixels::Sixteen(pixels)) = &decoded.tiles[1] else { panic!() };
        let pixel = pixels[5 * 64 + 7];
        assert_eq!([pixel.r, pixel.g, pixel.b, pixel.a], [(64 + 7) * 211, 5 * 937, 40_001, 65535]);
        let narrow = super::decode(Cursor::new(wide_png()), None, true, false, None).unwrap();
        assert_eq!(narrow.depth, Depth::Eight);
        let converted = super::decode(Cursor::new(wide_png()), None, true, true, Some(ColorSpace::DisplayP3)).unwrap();
        let (_, TilePixels::Sixteen(pixels)) = &converted.tiles[0] else { panic!() };
        assert_ne!(pixels[3].r, 3 * 211);
    }
}
