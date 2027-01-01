use std::{io::Cursor, sync::Arc};

use gpui::{App, ClipboardEntry, ClipboardItem, ClipboardKind, Entity, Global, Image, ImageFormat, actions};
use studio_core::{
    color_space::ColorSpace,
    tile_store::{TileHash, TilePixels},
    document::Document,
    layer::{
        LayerKind,
        raster::{RASTER_TILE_PIXEL_COUNT, RASTER_TILE_SIZE, RasterCel, RasterTile, RasterTilePixels},
    },
    operation::{NewLayer, NewLayerKind, OperationKind},
    pixel::{Bgra8, Bgra16, Color, Depth, Pixel as _},
    selection::{PixelRect, Selection},
    space::TileGridPoint,
};

use crate::{
    color_profile,
    documents::{DocumentManager, edit_document},
    file::report,
    panels::ActiveCanvas,
};

actions!(studio, [CopyPixels, PastePixels]);

struct Copied {
    offset: (i32, i32),
    tiles: Vec<(TileGridPoint, TilePixels)>,
    color_space: ColorSpace,
    png: Option<Vec<u8>>,
}

#[derive(Default)]
struct PixelClipboard {
    copied: Option<Copied>,
}

impl Global for PixelClipboard {}

pub fn init(cx: &mut App) {
    cx.set_global(PixelClipboard::default());
    cx.on_action(|_: &CopyPixels, cx| copy(cx));
    cx.on_action(|_: &PastePixels, cx| paste(cx));
}

fn tile_rect(point: TileGridPoint, offset: (i32, i32)) -> PixelRect {
    let size = RASTER_TILE_SIZE as i32;
    PixelRect {
        x: point.x * size + offset.0,
        y: point.y * size + offset.1,
        width: size,
        height: size,
    }
}

fn copy_tiles(document: &Document) -> Option<((i32, i32), Vec<(TileGridPoint, TilePixels)>)> {
    let layer = document.active_layer()?;
    let LayerKind::Raster(raster) = document.layer(layer)?.kind() else {
        return None;
    };
    let selection = document.selection().filter(|selection| !selection.is_empty());
    studio_core::with_raster!(raster, raster => copy_cel(raster.cel_at(document.current_frame())?, selection))
}

fn copy_cel<P: Color>(
    cel: &RasterCel<P>,
    selection: Option<&Selection>,
) -> Option<((i32, i32), Vec<(TileGridPoint, TilePixels)>)> {
    let offset = (cel.offset().x, cel.offset().y);
    let bounds = selection.and_then(|selection| selection.bounds());
    let mut points: Vec<_> = cel.tile_points().collect();
    points.sort_by_key(|point| (point.y, point.x));
    let mut tiles = Vec::new();
    for point in points {
        let mut pixels: Arc<RasterTilePixels<P>> = match cel.tile(point)? {
            RasterTile::Uniform(pixel) if pixel.is_transparent() => continue,
            RasterTile::Uniform(pixel) => Arc::new([*pixel; RASTER_TILE_PIXEL_COUNT]),
            RasterTile::Pixels(pixels) => pixels.clone(),
        };
        if let Some(selection) = selection {
            let rect = tile_rect(point, offset);
            if bounds.and_then(|bounds| bounds.intersect(&rect)).is_none() {
                continue;
            }
            let mask = selection.mask(rect);
            if !mask.iter().all(|inside| *inside) {
                let target = Arc::make_mut(&mut pixels);
                for (pixel, inside) in target.iter_mut().zip(mask) {
                    if !inside {
                        *pixel = P::TRANSPARENT;
                    }
                }
            }
        }
        if pixels.iter().all(|pixel| pixel.is_transparent()) {
            continue;
        }
        tiles.push((point, P::tile_pixels(pixels)));
    }
    (!tiles.is_empty()).then_some((offset, tiles))
}

const SYSTEM_CLIPBOARD_PIXELS: usize = 1 << 28;

fn visible_bounds(offset: (i32, i32), tiles: &[(TileGridPoint, TilePixels)]) -> Option<PixelRect> {
    let size = RASTER_TILE_SIZE as i32;
    let mut bounds: Option<PixelRect> = None;
    for (point, pixels) in tiles {
        let area = tile_rect(*point, offset);
        let (mut min, mut max) = ((size, size), (-1, -1));
        for index in 0..RASTER_TILE_PIXEL_COUNT {
            if pixels.bgra8(index).is_transparent() {
                continue;
            }
            let (x, y) = (index as i32 % size, index as i32 / size);
            min = (min.0.min(x), min.1.min(y));
            max = (max.0.max(x), max.1.max(y));
        }
        let Some(found) = PixelRect::from_corners(area.x + min.0, area.y + min.1, area.x + max.0 + 1, area.y + max.1 + 1)
        else {
            continue;
        };
        bounds = Some(bounds.map_or(found, |bounds| bounds.union(&found)));
    }
    bounds
}

fn encode_png(
    offset: (i32, i32),
    tiles: &[(TileGridPoint, TilePixels)],
    bounds: PixelRect,
    color_space: ColorSpace,
) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    match write_png(&mut bytes, offset, tiles, bounds, color_space) {
        Ok(()) => Some(bytes),
        Err(error) => {
            eprintln!("clipboard png: {error}");
            None
        }
    }
}

fn write_png(
    bytes: &mut Vec<u8>,
    offset: (i32, i32),
    tiles: &[(TileGridPoint, TilePixels)],
    bounds: PixelRect,
    color_space: ColorSpace,
) -> Result<(), png::EncodingError> {
    let size = RASTER_TILE_SIZE as i32;
    let mut info = png::Info::with_size(bounds.width as u32, bounds.height as u32);
    info.icc_profile = color_profile::icc(color_space).map(std::borrow::Cow::Owned);
    let mut encoder = png::Encoder::with_info(bytes, info)?;
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header()?;
    let mut stream = writer.stream_writer()?;
    let width = bounds.width as usize;
    let mut band = Vec::new();
    let mut index = 0;
    let mut row = bounds.y;
    while row < bounds.bottom() {
        let tile_y = (row - offset.1).div_euclid(size);
        let bottom = (offset.1 + (tile_y + 1) * size).min(bounds.bottom());
        band.clear();
        band.resize(width * (bottom - row) as usize * 4, 0u8);
        while index < tiles.len() && tiles[index].0.y < tile_y {
            index += 1;
        }
        let mut next = index;
        while next < tiles.len() && tiles[next].0.y == tile_y {
            let (point, pixels) = &tiles[next];
            next += 1;
            let area = tile_rect(*point, offset);
            let Some(overlap) = area.intersect(&bounds) else {
                continue;
            };
            for y in overlap.y..overlap.bottom() {
                for x in overlap.x..overlap.right() {
                    let pixel = pixels.bgra8(((y - area.y) * size + (x - area.x)) as usize);
                    let target = ((y - row) as usize * width + (x - bounds.x) as usize) * 4;
                    band[target..target + 4].copy_from_slice(&[pixel.r, pixel.g, pixel.b, pixel.a]);
                }
            }
        }
        std::io::Write::write_all(&mut stream, &band)?;
        row = bottom;
    }
    stream.finish()?;
    writer.finish()
}

fn copy(cx: &mut App) {
    let Some(document) = cx.global::<DocumentManager>().active() else {
        return;
    };
    let color_space = document.read(cx).color_space();
    let Some((offset, tiles)) = copy_tiles(document.read(cx)) else {
        return;
    };
    let Some(bounds) = visible_bounds(offset, &tiles) else {
        return;
    };
    let budget = crate::image_tiles::memory_budget().unwrap_or(u64::MAX);
    let fits = bounds.area() <= SYSTEM_CLIPBOARD_PIXELS && (bounds.area() as u64) * 4 <= budget / 4;
    let png = fits.then(|| encode_png(offset, &tiles, bounds, color_space)).flatten();
    match &png {
        Some(png) => {
            let image = Image::from_bytes(ImageFormat::PNG, png.clone());
            cx.write_clipboard(ClipboardKind::Standard, ClipboardItem::new_image(&image));
        }
        None => {
            cx.write_clipboard(ClipboardKind::Standard, ClipboardItem::new_string(String::new()));
            if !fits {
                crate::file::warn(
                    format!(
                        "복사한 그림({}×{})이 너무 커서 다른 앱용 클립보드에는 넣지 않았습니다. 이 앱 안에서는 붙여넣을 수 있습니다.",
                        bounds.width, bounds.height
                    ),
                    cx,
                );
            }
        }
    }
    cx.global_mut::<PixelClipboard>().copied = Some(Copied {
        offset,
        tiles,
        color_space,
        png,
    });
}

fn decode_tiles(
    bytes: &[u8],
    centre: (f64, f64),
    color_space: ColorSpace,
    depth: Depth,
) -> anyhow::Result<Option<((i32, i32), Vec<(TileGridPoint, TilePixels)>)>> {
    let decoded = crate::image_tiles::decode(Cursor::new(bytes), None, false, depth == Depth::Sixteen, Some(color_space))?;
    let offset = (
        (centre.0 - decoded.width as f64 / 2.).round() as i32,
        (centre.1 - decoded.height as f64 / 2.).round() as i32,
    );
    let tiles = decoded.tiles;
    Ok((!tiles.is_empty()).then_some((offset, tiles)))
}

fn convert_tiles(
    tiles: &[(TileGridPoint, TilePixels)],
    from: ColorSpace,
    to: ColorSpace,
) -> Vec<(TileGridPoint, TilePixels)> {
    if from == to {
        return tiles.to_vec();
    }
    let width = RASTER_TILE_SIZE as usize;
    tiles
        .iter()
        .map(|(point, pixels)| {
            let pixels = match pixels {
                TilePixels::Eight(pixels) => {
                    let mut bytes: Vec<u8> = pixels.iter().flat_map(|pixel| [pixel.r, pixel.g, pixel.b, pixel.a]).collect();
                    color_profile::convert_pixels(&mut bytes, width, false, from, to);
                    let mut converted = [Bgra8::TRANSPARENT; RASTER_TILE_PIXEL_COUNT];
                    for (target, source) in converted.iter_mut().zip(bytes.chunks_exact(4)) {
                        *target = Bgra8 { b: source[2], g: source[1], r: source[0], a: source[3] };
                    }
                    TilePixels::from(Arc::new(converted))
                }
                TilePixels::Sixteen(pixels) => {
                    let mut bytes: Vec<u8> = pixels
                        .iter()
                        .flat_map(|pixel| [pixel.r, pixel.g, pixel.b, pixel.a])
                        .flat_map(u16::to_ne_bytes)
                        .collect();
                    color_profile::convert_pixels(&mut bytes, width, true, from, to);
                    let mut converted = [Bgra16::TRANSPARENT; RASTER_TILE_PIXEL_COUNT];
                    for (target, source) in converted.iter_mut().zip(bytes.chunks_exact(8)) {
                        let channel = |index: usize| u16::from_ne_bytes([source[index * 2], source[index * 2 + 1]]);
                        *target = Bgra16 { b: channel(2), g: channel(1), r: channel(0), a: channel(3) };
                    }
                    TilePixels::from(Arc::new(converted))
                }
            };
            (*point, pixels)
        })
        .collect()
}

fn system_image(cx: &App) -> Option<Image> {
    let item = cx.read_clipboard(ClipboardKind::Standard)?;
    item.into_entries().find_map(|entry| match entry {
        ClipboardEntry::Image(image) => Some(image),
        _ => None,
    })
}

fn paste(cx: &mut App) {
    let Some(document) = cx.global::<DocumentManager>().active() else {
        return;
    };
    let own_png = cx
        .global::<PixelClipboard>()
        .copied
        .as_ref()
        .and_then(|copied| copied.png.clone());
    let external = system_image(cx).filter(|image| own_png.as_deref() != Some(image.bytes()));
    let pasted = match external {
        Some(image) => {
            let size = document.read(cx).size();
            let mut centre = (size.width as f64 / 2., size.height as f64 / 2.);
            ActiveCanvas::update(cx, |canvas, _| {
                if let Some(point) = canvas.view_centre() {
                    centre = (point.x, point.y);
                }
            });
            match decode_tiles(image.bytes(), centre, document.read(cx).color_space(), document.read(cx).depth()) {
                Ok(pasted) => pasted,
                Err(error) => return report(format!("클립보드 그림을 붙여넣지 못함: {error:#}"), cx),
            }
        }
        None => None,
    };
    let target = document.read(cx).color_space();
    let Some((offset, tiles)) = pasted.or_else(|| {
        let copied = cx.global::<PixelClipboard>().copied.as_ref()?;
        Some((copied.offset, convert_tiles(&copied.tiles, copied.color_space, target)))
    }) else {
        return;
    };
    let Some(id) = crate::room::cloud_id(&document, cx) else {
        submit_paste(&document, offset, tiles, Vec::new(), cx);
        return;
    };
    let upload: Vec<(TileHash, TilePixels)> = tiles
        .iter()
        .map(|(_, pixels)| (TileHash::of(pixels), pixels.clone()))
        .collect();
    let saved: Vec<_> = upload.clone();
    cx.spawn(async move |cx| match crate::cloud::upload_paste(cx, &id, upload).await {
        Ok(packs) => cx.update(|cx| {
            crate::local::save_tiles(&id, saved);
            submit_paste(&document, offset, tiles, packs, cx)
        }),
        Err(error) => cx.update(|cx| report(format!("붙여넣은 그림을 서버에 올리지 못함: {error:#}"), cx)),
    })
    .detach();
}

fn submit_paste(
    document: &Entity<Document>,
    offset: (i32, i32),
    tiles: Vec<(TileGridPoint, TilePixels)>,
    packs: Vec<String>,
    cx: &mut App,
) {
    edit_document(document, cx, |document| {
        let (parent, above) = match document.active_layer() {
            Some(active) => (document.parent(active).flatten(), Some(active)),
            None => (None, document.root().last().copied()),
        };
        let tiles = tiles
            .into_iter()
            .map(|(point, pixels)| (point, document.put_tile(pixels)))
            .collect();
        let id = document.next_layer_id();
        let layer = NewLayer::new(
            "Pasted".into(),
            NewLayerKind::Raster {
                length: std::num::NonZeroU32::MIN,
            },
        );
        if document.submit(OperationKind::PasteLayer {
            id,
            parent,
            above,
            layer,
            frame: document.current_frame(),
            offset,
            tiles,
            packs,
        }) {
            document.set_active_layer(id);
        }
    });
}
