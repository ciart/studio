use crate::{
    document::Document,
    layer::LayerKind,
    pixel::{Bgra8, Color, Pixel},
    projection::{PROJECTION_TILE_SIZE, ProjectionPixels},
    space::{DocumentPoint, LayerPoint, ProjectionTilePoint},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SampleSource {
    #[default]
    Canvas,
    Layer,
}

pub fn prepare(document: &mut Document, position: DocumentPoint) {
    let tile = PROJECTION_TILE_SIZE as f64;
    let point = ProjectionTilePoint::new((position.x / tile).floor() as i32, (position.y / tile).floor() as i32);
    document.update_projection_tiles(0, point, ProjectionTilePoint::new(point.x + 1, point.y + 1));
}

pub fn sample(document: &Document, position: DocumentPoint, source: SampleSource) -> Option<Bgra8> {
    let x = position.x.floor() as i64;
    let y = position.y.floor() as i64;
    let size = document.size();
    if x < 0 || y < 0 || x >= size.width as i64 || y >= size.height as i64 {
        return None;
    }
    let (x, y) = (x as i32, y as i32);
    let color = match source {
        SampleSource::Canvas => projection_pixel(document, x, y),
        SampleSource::Layer => layer_pixel(document, x, y)?,
    };
    (color.a > 0).then_some(color)
}

fn projection_pixel(document: &Document, x: i32, y: i32) -> Bgra8 {
    let tile = PROJECTION_TILE_SIZE as i32;
    let point = ProjectionTilePoint::new(x.div_euclid(tile), y.div_euclid(tile));
    let index = (y.rem_euclid(tile) * tile + x.rem_euclid(tile)) as usize;
    match document.projection_tile(point) {
        Some(ProjectionPixels::Eight(pixels)) => unpremultiply(pixels[index]),
        Some(pixels) => pixels.straight(index),
        None => Bgra8::TRANSPARENT,
    }
}

fn layer_pixel(document: &Document, x: i32, y: i32) -> Option<Bgra8> {
    let layer = document.layer(document.active_layer()?)?;
    match layer.kind() {
        LayerKind::Raster(raster) => crate::with_raster!(raster, raster => {
            let cel = raster.cel_at(document.current_frame())?;
            let offset = cel.offset();
            Some(cel.pixel(LayerPoint::new(x - offset.x, y - offset.y)).to_bgra8())
        }),
        LayerKind::Solid(color) => Some(*color),
        LayerKind::Group(_) | LayerKind::Adjustment(_) => None,
    }
}

fn unpremultiply(pixel: Bgra8) -> Bgra8 {
    if pixel.a == 0 || pixel.a == 255 {
        return pixel;
    }
    let alpha = pixel.a as u32;
    let channel = |value: u8| ((value as u32 * 255 + alpha / 2) / alpha).min(255) as u8;
    Bgra8 {
        b: channel(pixel.b),
        g: channel(pixel.g),
        r: channel(pixel.r),
        a: pixel.a,
    }
}
