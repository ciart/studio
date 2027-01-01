use std::f64::consts::TAU;

use studio_core::{
    layer::raster::{RASTER_TILE_PIXEL_COUNT, RASTER_TILE_SIZE, RasterCel},
    pixel::Bgra8,
    space::{DocumentVector, TileGridPoint},
};
use studio_psd::descriptor::{Descriptor, Value};

use super::vector::Bounds;

pub fn color(color: &Descriptor) -> Option<[f64; 3]> {
    let number = |keys: &[&[u8]]| -> Option<f64> {
        keys.iter().find_map(|key| match color.get(key)? {
            Value::Double(value) => Some(*value),
            Value::UnitFloat { value, .. } => Some(*value),
            Value::Integer(value) => Some(*value as f64),
            _ => None,
        })
    };
    let unit = |value: f64| (value / 255.).clamp(0., 1.);
    match color.class_id.as_slice() {
        b"RGBC" => match (number(&[b"Rd  "]), number(&[b"Grn "]), number(&[b"Bl  "])) {
            (Some(r), Some(g), Some(b)) => Some([unit(r), unit(g), unit(b)]),
            _ => Some([
                number(&[b"redFloat"])?.clamp(0., 1.),
                number(&[b"greenFloat"])?.clamp(0., 1.),
                number(&[b"blueFloat"])?.clamp(0., 1.),
            ]),
        },
        b"Grsc" => {
            let value = (1. - number(&[b"Gry "])? / 100.).clamp(0., 1.);
            Some([value; 3])
        }
        b"HSBC" => {
            let hue = number(&[b"H   "])?.rem_euclid(360.) / 60.;
            let saturation = (number(&[b"Strt"])? / 100.).clamp(0., 1.);
            let brightness = (number(&[b"Brgh"])? / 100.).clamp(0., 1.);
            let chroma = brightness * saturation;
            let x = chroma * (1. - (hue % 2. - 1.).abs());
            let (r, g, b) = match hue as u32 {
                0 => (chroma, x, 0.),
                1 => (x, chroma, 0.),
                2 => (0., chroma, x),
                3 => (0., x, chroma),
                4 => (x, 0., chroma),
                _ => (chroma, 0., x),
            };
            let m = brightness - chroma;
            Some([r + m, g + m, b + m])
        }
        b"CMYC" => {
            let ink = |key: &[u8]| number(&[key]).map(|value| (value / 100.).clamp(0., 1.));
            let k = 1. - ink(b"Blck")?;
            Some([
                (1. - ink(b"Cyn ")?) * k,
                (1. - ink(b"Mgnt")?) * k,
                (1. - ink(b"Ylw ")?) * k,
            ])
        }
        _ => None,
    }
}

pub fn bgra(rgb: [f64; 3], alpha: f64) -> Bgra8 {
    let byte = |value: f64| (value.clamp(0., 1.) * 255.).round() as u8;
    Bgra8 {
        b: byte(rgb[2]),
        g: byte(rgb[1]),
        r: byte(rgb[0]),
        a: byte(alpha),
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Linear,
    Radial,
    Angle,
    Reflected,
    Diamond,
}

#[derive(Clone, Copy)]
enum Space {
    Srgb,
    Linear,
    Oklab,
}

struct Ramp<const N: usize> {
    locations: Vec<f64>,
    values: Vec<[f64; N]>,
    bend: f64,
}

impl<const N: usize> Ramp<N> {
    fn new(mut stops: Vec<(f64, [f64; N])>, bend: f64) -> Option<Self> {
        if stops.is_empty() {
            return None;
        }
        if stops.len() == 1 {
            let value = stops[0].1;
            stops = vec![(0., value), (1., value)];
        }
        stops.sort_by(|a, b| a.0.total_cmp(&b.0));
        Some(Self {
            locations: stops.iter().map(|stop| stop.0).collect(),
            values: stops.iter().map(|stop| stop.1).collect(),
            bend,
        })
    }

    fn sample(&self, z: f64) -> [f64; N] {
        let (xs, ys) = (&self.locations, &self.values);
        let count = xs.len();
        let index = xs
            .partition_point(|location| *location <= z)
            .saturating_sub(1)
            .min(count - 2);
        let span = xs[index + 1] - xs[index];
        let u = if span > 0. {
            ((z - xs[index]) / span).clamp(0., 1.)
        } else if z >= xs[index] {
            1.
        } else {
            0.
        };
        let rise = |segment: usize, channel: usize| ys[segment + 1][channel] - ys[segment][channel];
        let mut result = [0.; N];
        for (channel, value) in result.iter_mut().enumerate() {
            let here = rise(index, channel);
            let before = if index == 0 {
                0.
            } else {
                rise(index - 1, channel)
            };
            let after = if index + 2 >= count {
                0.
            } else {
                rise(index + 1, channel)
            };
            let enter = self.bend * (before - here);
            let leave = self.bend * (after - here);
            let mixed = (1. - u) * enter - u * leave;
            let (start, end) = (ys[index][channel], ys[index + 1][channel]);
            *value = (start + u * (here + (1. - u) * mixed)).clamp(start.min(end), start.max(end));
        }
        result
    }
}

pub struct Gradient {
    kind: Kind,
    reverse: bool,
    origin: (f64, f64),
    delta: (f64, f64),
    space: Space,
    color: Ramp<3>,
    alpha: Option<Ramp<1>>,
}

fn number(descriptor: &Descriptor, key: &[u8]) -> Option<f64> {
    match descriptor.get(key)? {
        Value::Double(value) => Some(*value),
        Value::UnitFloat { value, .. } => Some(*value),
        Value::Integer(value) => Some(*value as f64),
        _ => None,
    }
}

fn enumerated<'d>(descriptor: &'d Descriptor, key: &[u8]) -> Option<&'d [u8]> {
    match descriptor.get(key)? {
        Value::Enumerated { value, .. } => Some(value),
        _ => None,
    }
}

fn whole(value: f64) -> f64 {
    (value + 1e-3).floor()
}

impl Gradient {
    pub fn new(descriptor: &Descriptor, anchor: Bounds) -> Option<Self> {
        let kind = match enumerated(descriptor, b"Type")? {
            b"Lnr " => Kind::Linear,
            b"Rdl " => Kind::Radial,
            b"Angl" => Kind::Angle,
            b"Rflc" => Kind::Reflected,
            b"Dmnd" => Kind::Diamond,
            _ => return None,
        };
        let Value::Descriptor(gradient) = descriptor.get(b"Grad")? else {
            return None;
        };
        if enumerated(gradient, b"GrdF")? != b"CstS" {
            return None;
        }
        let method = enumerated(descriptor, b"gradientsInterpolationMethod");
        let smoothness = (number(gradient, b"Intr").unwrap_or(4096.) / 4096.).clamp(0., 1.);
        let (space, bend) = match method {
            None | Some(b"Gcls") => (Space::Srgb, smoothness / 2.),
            Some(b"Perc") => (Space::Oklab, smoothness / 2.),
            Some(b"Lnr ") => (Space::Linear, smoothness / 2.),
            Some(b"Smoo") => (Space::Oklab, 0.5),
            Some(_) => (Space::Srgb, 0.),
        };
        let stops = |key: &[u8]| -> Vec<&Descriptor> {
            match gradient.get(key) {
                Some(Value::List(items)) => items
                    .iter()
                    .filter_map(|item| match item {
                        Value::Descriptor(stop) => Some(stop),
                        _ => None,
                    })
                    .collect(),
                _ => Vec::new(),
            }
        };
        let location = |stop: &Descriptor| number(stop, b"Lctn").unwrap_or(0.) / 4096.;
        let colors = stops(b"Clrs")
            .into_iter()
            .map(|stop| {
                let rgb = match stop.get(b"Clr ") {
                    Some(Value::Descriptor(value)) => color(value),
                    _ => None,
                };
                let rgb = rgb.unwrap_or(match enumerated(stop, b"Type") {
                    Some(b"BckC") => [1.; 3],
                    _ => [0.; 3],
                });
                (location(stop), into(space, rgb))
            })
            .collect();
        let color = Ramp::new(colors, bend)?;
        let opacities: Vec<(f64, [f64; 1])> = stops(b"Trns")
            .into_iter()
            .map(|stop| {
                (
                    location(stop),
                    [number(stop, b"Opct").unwrap_or(100.) / 100.],
                )
            })
            .collect();
        let alpha_bend = if matches!(space, Space::Srgb) {
            bend
        } else {
            0.
        };
        let alpha = Ramp::new(opacities, alpha_bend);
        let angle = number(descriptor, b"Angl").unwrap_or(0.);
        let scale = number(descriptor, b"Scl ").unwrap_or(100.) / 100.;
        let (right, down) = match descriptor.get(b"Ofst") {
            Some(Value::Descriptor(offset)) => (
                number(offset, b"Hrzn").unwrap_or(0.) / 100.,
                number(offset, b"Vrtc").unwrap_or(0.) / 100.,
            ),
            _ => (0., 0.),
        };
        if ![angle, scale, right, down]
            .iter()
            .all(|value| value.is_finite())
        {
            return None;
        }
        let width = (anchor.width() as f64).max(1.);
        let height = (anchor.height() as f64).max(1.);
        let x = anchor.left as f64 + width * (0.5 + right);
        let y = anchor.top as f64 + height * (0.5 + down);
        let (mut dx, mut dy) = (angle.to_radians().cos(), -angle.to_radians().sin());
        let half = 0.5 / (dx.abs() / width).max(dy.abs() / height);
        dx *= half;
        dy *= half;
        let middle = (whole(x), whole(y));
        let (mut start, mut end) = (
            (whole(x - dx), whole(y - dy)),
            (whole(x + dx), whole(y + dy)),
        );
        if scale != 1. {
            let across = (dx * scale + 1e-3f64.copysign(dx)).trunc();
            let along = (dy * scale + 1e-3f64.copysign(dy)).trunc();
            start = (middle.0 - across, middle.1 - along);
            end = (middle.0 + across, middle.1 + along);
        }
        let centered = kind != Kind::Linear;
        let mut origin = if centered { middle } else { start };
        if origin == end {
            let (sx, sy) = (dx * scale, dy * scale);
            origin = if centered { (x, y) } else { (x - sx, y - sy) };
            end = (x + sx, y + sy);
        }
        Some(Self {
            kind,
            reverse: matches!(descriptor.get(b"Rvrs"), Some(Value::Boolean(true))),
            origin,
            delta: (end.0 - origin.0, end.1 - origin.1),
            space,
            color,
            alpha,
        })
    }

    fn position(&self, px: f64, py: f64) -> f64 {
        let (x, y) = (px - self.origin.0, py - self.origin.1);
        let (dx, dy) = self.delta;
        let unit = 1. / (dx * dx + dy * dy);
        let along = x * dx * unit + y * dy * unit;
        let beside = y * dx * unit - x * dy * unit;
        let z = match self.kind {
            Kind::Linear => along,
            Kind::Radial => along.hypot(beside),
            Kind::Reflected => along.abs(),
            Kind::Angle => {
                if x == 0. && y == 0. {
                    (-dy.atan2(dx) / TAU).rem_euclid(1.)
                } else {
                    ((y * dx - x * dy).atan2(x * dx + y * dy) / TAU).rem_euclid(1.)
                }
            }
            Kind::Diamond => {
                let (mut sx, mut sy) = ((dx + dy) / 2., (dy - dx) / 2.);
                let (wx, wy) = (sx.ceil(), sy.ceil());
                if wx != 0. || wy != 0. {
                    sx = wx;
                    sy = wy;
                }
                let unit = 1. / (sx * sx + sy * sy);
                let (sx, sy) = (sx * unit, sy * unit);
                (x * sx + y * sy).abs().max((y * sx - x * sy).abs())
            }
        };
        let z = z.clamp(0., 1.);
        if self.reverse { 1. - z } else { z }
    }

    pub fn pixel(&self, x: i32, y: i32) -> Bgra8 {
        let z = self.position(x as f64, y as f64);
        let rgb = out_of(self.space, self.color.sample(z));
        let alpha = self.alpha.as_ref().map_or(1., |ramp| ramp.sample(z)[0]);
        bgra(rgb, alpha)
    }

    pub fn render(&self, bounds: Bounds) -> Option<RasterCel<Bgra8>> {
        let size = RASTER_TILE_SIZE as i32;
        let mut cel = RasterCel::new();
        cel.set_offset(DocumentVector::new(bounds.left, bounds.top));
        let mut any = false;
        for tile_y in 0..bounds.height().div_ceil(RASTER_TILE_SIZE) as i32 {
            for tile_x in 0..bounds.width().div_ceil(RASTER_TILE_SIZE) as i32 {
                let mut tile = [Bgra8 {
                    b: 0,
                    g: 0,
                    r: 0,
                    a: 0,
                }; RASTER_TILE_PIXEL_COUNT];
                let mut visible = false;
                for y in 0..size.min(bounds.height() as i32 - tile_y * size) {
                    for x in 0..size.min(bounds.width() as i32 - tile_x * size) {
                        let pixel = self.pixel(
                            bounds.left + tile_x * size + x,
                            bounds.top + tile_y * size + y,
                        );
                        visible |= pixel.a != 0;
                        tile[(y * size + x) as usize] = pixel;
                    }
                }
                if visible {
                    any = true;
                    *cel.pixels_mut(TileGridPoint::new(tile_x, tile_y)) = tile;
                }
            }
        }
        any.then_some(cel)
    }
}

fn to_linear(value: f64) -> f64 {
    if value <= 0.040_45 {
        value / 12.92
    } else {
        ((value + 0.055) / 1.055).powf(2.4)
    }
}

fn to_srgb(value: f64) -> f64 {
    if value <= 0.003_130_8 {
        value * 12.92
    } else {
        1.055 * value.powf(1. / 2.4) - 0.055
    }
}

fn into(space: Space, rgb: [f64; 3]) -> [f64; 3] {
    match space {
        Space::Srgb => rgb,
        Space::Linear => rgb.map(to_linear),
        Space::Oklab => {
            let [r, g, b] = rgb.map(to_linear);
            let l = (0.412_221_470_8 * r + 0.536_332_536_3 * g + 0.051_445_992_9 * b).cbrt();
            let m = (0.211_903_498_2 * r + 0.680_699_545_1 * g + 0.107_396_956_6 * b).cbrt();
            let s = (0.088_302_461_9 * r + 0.281_718_837_6 * g + 0.629_978_700_5 * b).cbrt();
            [
                0.210_454_255_3 * l + 0.793_617_785 * m - 0.004_072_046_8 * s,
                1.977_998_495_1 * l - 2.428_592_205 * m + 0.450_593_709_9 * s,
                0.025_904_037_1 * l + 0.782_771_766_2 * m - 0.808_675_766 * s,
            ]
        }
    }
}

fn out_of(space: Space, value: [f64; 3]) -> [f64; 3] {
    match space {
        Space::Srgb => value,
        Space::Linear => value.map(|channel| to_srgb(channel.clamp(0., 1.))),
        Space::Oklab => {
            let [l, a, b] = value;
            let l_ = (l + 0.396_337_777_4 * a + 0.215_803_757_3 * b).powi(3);
            let m_ = (l - 0.105_561_345_8 * a - 0.063_854_172_8 * b).powi(3);
            let s_ = (l - 0.089_484_177_5 * a - 1.291_485_548 * b).powi(3);
            [
                4.076_741_662_1 * l_ - 3.307_711_591_3 * m_ + 0.230_969_929_2 * s_,
                -1.268_438_004_6 * l_ + 2.609_757_401_1 * m_ - 0.341_319_396_5 * s_,
                -0.004_196_086_3 * l_ - 0.703_418_614_7 * m_ + 1.707_614_701 * s_,
            ]
            .map(|channel| to_srgb(channel.clamp(0., 1.)))
        }
    }
}
