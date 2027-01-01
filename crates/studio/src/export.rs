use std::{
    borrow::Cow,
    fs::File,
    io::{BufWriter, Write as _},
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result};
use gpui::{App, AppContext as _, AsyncApp, Entity, actions};
use image::{ExtendedColorType, ImageEncoder as _, RgbaImage, codecs::png::PngEncoder};
use studio_core::{
    color_space::ColorSpace,
    document::Document,
    pixel::{self, Bgra8, Bgra16, Color as _},
    projection::{PROJECTION_TILE_SIZE, project_level_tiles},
    space::{DocumentSize, ProjectionTilePoint},
};

use studio_color::{Converter, Depth, Intent, Layout, Model, Order, Profile};

use crate::{color_profile, documents::DocumentManager, file::report};

actions!(studio, [ExportPng, ExportSrgbPng]);

const THUMBNAIL_SIDE: u32 = 256;

pub fn init(cx: &mut App) {
    cx.on_action(|_: &ExportPng, cx| export_png(cx));
    cx.on_action(|_: &ExportSrgbPng, cx| export_srgb_png(cx));
}

pub fn export_png(cx: &mut App) {
    export(None, cx);
}

pub fn export_srgb_png(cx: &mut App) {
    export(Some(ColorSpace::Srgb), cx);
}

fn export(target: Option<ColorSpace>, cx: &mut App) {
    let Some(document) = cx.global::<DocumentManager>().active() else {
        return;
    };
    let color_space = document.read(cx).color_space();
    let target = target.unwrap_or(color_space);
    let directory = dirs::document_dir().unwrap_or_default();
    let name = format!("{}.png", document.read(cx).title());
    let path = cx.prompt_for_new_path(&directory, Some(&name));
    cx.spawn(async move |cx| {
        let path = match path.await {
            Ok(Ok(Some(path))) => with_png_extension(path),
            Ok(Ok(None)) | Err(_) => return,
            Ok(Err(error)) => return cx.update(|cx| report(format!("{error:#}"), cx)),
        };
        if let Err(error) = write(&document, color_space, target, &path, cx).await {
            cx.update(|cx| report(format!("{error:#}"), cx));
        }
    })
    .detach();
}

fn band(document: &Document, size: DocumentSize, row: u32) -> Vec<u8> {
    if document.depth() == pixel::Depth::Sixteen {
        return wide_band(document, size, row);
    }
    let tile = PROJECTION_TILE_SIZE;
    let width = size.width as usize;
    let height = tile.min((size.height - row * tile as u32) as usize);
    let points: Vec<_> = (0..size.width.div_ceil(tile as u32))
        .map(|column| ProjectionTilePoint::new(column as i32, row as i32))
        .collect();
    let mut bytes = vec![0; width * height * 4];
    for (point, projected) in project_level_tiles(document, 0, &points) {
        let Some(projected) = projected else {
            continue;
        };
        let left = point.x as usize * tile;
        let columns = tile.min(width - left);
        for y in 0..height {
            let target = (y * width + left) * 4;
            let pixels = &projected.pixels()[y * tile..y * tile + columns];
            for (bytes, pixel) in bytes[target..target + columns * 4].chunks_exact_mut(4).zip(pixels) {
                bytes.copy_from_slice(&straight(*pixel));
            }
        }
    }
    bytes
}

fn wide_band(document: &Document, size: DocumentSize, row: u32) -> Vec<u8> {
    let tile = PROJECTION_TILE_SIZE;
    let width = size.width as usize;
    let height = tile.min((size.height - row * tile as u32) as usize);
    let points: Vec<_> = (0..size.width.div_ceil(tile as u32))
        .map(|column| ProjectionTilePoint::new(column as i32, row as i32))
        .collect();
    let mut bytes = vec![0; width * height * 8];
    for (point, projected) in project_level_tiles::<Bgra16>(document, 0, &points) {
        let Some(projected) = projected else {
            continue;
        };
        let left = point.x as usize * tile;
        let columns = tile.min(width - left);
        for y in 0..height {
            let target = (y * width + left) * 8;
            let pixels = &projected.pixels()[y * tile..y * tile + columns];
            for (bytes, pixel) in bytes[target..target + columns * 8].chunks_exact_mut(8).zip(pixels) {
                let pixel = pixel.unpremultiply();
                for (channel, value) in bytes.chunks_exact_mut(2).zip([pixel.r, pixel.g, pixel.b, pixel.a]) {
                    channel.copy_from_slice(&value.to_ne_bytes());
                }
            }
        }
    }
    bytes
}

fn reduced(document: &Document) -> RgbaImage {
    let size = document.size();
    let level = (size.width.max(size.height) / THUMBNAIL_SIDE).max(1).ilog2();
    let width = (size.width >> level).max(1);
    let height = (size.height >> level).max(1);
    let tile = PROJECTION_TILE_SIZE as u32;
    let points: Vec<_> = (0..height.div_ceil(tile))
        .flat_map(|y| (0..width.div_ceil(tile)).map(move |x| ProjectionTilePoint::new(x as i32, y as i32)))
        .collect();
    let mut image = RgbaImage::new(width, height);
    for (point, projected) in project_level_tiles(document, level, &points) {
        let Some(projected) = projected else {
            continue;
        };
        let (left, top) = (point.x as u32 * tile, point.y as u32 * tile);
        for y in top..(top + tile).min(height) {
            for x in left..(left + tile).min(width) {
                let pixel = projected.pixels()[((y - top) * tile + x - left) as usize];
                image.put_pixel(x, y, image::Rgba(straight(pixel)));
            }
        }
    }
    image
}

pub fn thumbnail_png(document: &Document) -> Result<Vec<u8>> {
    let image = reduced(document);
    let scale = THUMBNAIL_SIDE as f32 / image.width().max(image.height()).max(1) as f32;
    let image = if scale < 1. {
        let width = ((image.width() as f32 * scale).round() as u32).max(1);
        let height = ((image.height() as f32 * scale).round() as u32).max(1);
        image::imageops::thumbnail(&image, width, height)
    } else {
        image
    };
    let mut bytes = Vec::new();
    PngEncoder::new(&mut bytes).write_image(
        image.as_raw(),
        image.width(),
        image.height(),
        ExtendedColorType::Rgba8,
    )?;
    Ok(bytes)
}

fn straight(pixel: Bgra8) -> [u8; 4] {
    let alpha = pixel.a as u32;
    if alpha == 0 {
        return [0; 4];
    }
    let channel = |value: u8| ((value as u32 * 255 + alpha / 2) / alpha).min(255) as u8;
    [channel(pixel.r), channel(pixel.g), channel(pixel.b), pixel.a]
}

fn with_png_extension(path: PathBuf) -> PathBuf {
    if path
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("png"))
    {
        path
    } else {
        path.with_extension("png")
    }
}

type PngStream = png::StreamWriter<'static, BufWriter<File>>;

fn start(path: &Path, size: DocumentSize, color_space: ColorSpace, ppi: f64, wide: bool) -> Result<PngStream> {
    let mut info = png::Info::with_size(size.width, size.height);
    info.icc_profile = color_profile::icc(color_space).map(Cow::Owned);
    info.pixel_dims = Some(crate::unit::png_pixel_dims(ppi));
    let mut encoder = png::Encoder::with_info(BufWriter::new(File::create(path)?), info)?;
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(if wide { png::BitDepth::Sixteen } else { png::BitDepth::Eight });
    encoder.set_compression(png::Compression::Balanced);
    encoder.set_filter(png::Filter::Adaptive);
    Ok(encoder.write_header()?.into_stream_writer()?)
}

async fn write(
    document: &Entity<Document>,
    color_space: ColorSpace,
    target: ColorSpace,
    path: &Path,
    cx: &mut AsyncApp,
) -> Result<()> {
    let encode = async {
        let (size, ppi) = cx.update(|cx| (document.read(cx).size(), document.read(cx).ppi()));
        let wide = cx.update(|cx| document.read(cx).depth() == pixel::Depth::Sixteen);
        let file = path.to_owned();
        let mut pending = cx.background_spawn(async move {
            let (depth, order) = if wide { (Depth::U16, Order::Rgba16) } else { (Depth::U8, Order::Rgba) };
            let converter = (color_space != target)
                .then(|| {
                    Converter::new(
                        &Profile::document(color_space),
                        Layout::new(Model::Rgb, depth, true),
                        target,
                        order,
                        Intent::RelativeColorimetric,
                    )
                })
                .transpose()?;
            anyhow::Ok((start(&file, size, target, ppi, wide)?, converter))
        });
        for row in 0..size.height.div_ceil(PROJECTION_TILE_SIZE as u32) {
            let band = cx.update(|cx| band(document.read(cx), size, row));
            let (mut stream, converter) = pending.await?;
            pending = cx.background_spawn(async move {
                let mut band = match &converter {
                    Some(converter) => {
                        let mut converted = vec![0; band.len()];
                        converter.convert_rows(&band, &mut converted, size.width as usize)?;
                        converted
                    }
                    None => band,
                };
                if wide {
                    for pair in band.chunks_exact_mut(2) {
                        let value = u16::from_ne_bytes([pair[0], pair[1]]);
                        pair.copy_from_slice(&value.to_be_bytes());
                    }
                }
                stream.write_all(&band)?;
                Ok((stream, converter))
            });
        }
        pending.await?.0.finish()?;
        anyhow::Ok(())
    };
    encode.await.with_context(|| format!("{} 내보내기 실패", path.display()))
}
