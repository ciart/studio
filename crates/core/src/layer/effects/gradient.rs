use std::f64::consts::TAU;

use super::{GradientFill, GradientStyle, OpacityStop};
use crate::{layer::adjustment::GradientStop, pixel::Bgra8};

const STEPS: usize = 1024;

pub struct GradientTable {
    ramp: Box<[Bgra8; STEPS + 1]>,
    style: GradientStyle,
    angle: f64,
    scale: f64,
    reversed: bool,
    offset: (f64, f64),
    bounds: Option<[i32; 4]>,
}

pub struct GradientGeometry<'a> {
    table: &'a GradientTable,
    origin: (f64, f64),
    delta: (f64, f64),
    diamond: (f64, f64),
}

fn midpoint_t(t: f64, midpoint: u8) -> f64 {
    let midpoint = (midpoint as f64 / 100.).clamp(0.01, 0.99);
    if t < midpoint {
        0.5 * t / midpoint
    } else {
        0.5 + 0.5 * (t - midpoint) / (1. - midpoint)
    }
}

fn interpolate<const N: usize>(stops: &[(u16, u8, [u8; N])], position: f64, fallback: [u8; N]) -> [u8; N] {
    match stops.iter().position(|stop| stop.0 as f64 > position) {
        None => stops.last().map_or(fallback, |stop| stop.2),
        Some(0) => stops[0].2,
        Some(index) => {
            let (left, right) = (&stops[index - 1], &stops[index]);
            let width = (right.0 - left.0) as f64;
            let t = if width > 0. {
                (position - left.0 as f64) / width
            } else {
                1.
            };
            let t = midpoint_t(t, right.1);
            let mut value = [0u8; N];
            for channel in 0..N {
                let a = left.2[channel] as f64;
                let b = right.2[channel] as f64;
                value[channel] = libm::round(a + (b - a) * t).clamp(0., 255.) as u8;
            }
            value
        }
    }
}

impl GradientTable {
    pub fn new(fill: &GradientFill) -> Self {
        let mut colors: Vec<(u16, u8, [u8; 3])> = fill
            .stops
            .iter()
            .map(|GradientStop { location, midpoint, color }| {
                ((*location).min(GradientFill::LOCATION_MAX), *midpoint, *color)
            })
            .collect();
        colors.sort_by_key(|stop| stop.0);
        let mut opacities: Vec<(u16, u8, [u8; 1])> = fill
            .opacity_stops
            .iter()
            .map(|OpacityStop { location, midpoint, opacity }| {
                ((*location).min(GradientFill::LOCATION_MAX), *midpoint, [*opacity])
            })
            .collect();
        opacities.sort_by_key(|stop| stop.0);
        let mut ramp = Box::new([Bgra8 { b: 0, g: 0, r: 0, a: 0 }; STEPS + 1]);
        for (index, entry) in ramp.iter_mut().enumerate() {
            let position = index as f64 / STEPS as f64 * GradientFill::LOCATION_MAX as f64;
            let [r, g, b] = interpolate(&colors, position, [0; 3]);
            let [a] = interpolate(&opacities, position, [255]);
            *entry = Bgra8 { b, g, r, a };
        }
        Self {
            ramp,
            style: fill.style,
            angle: fill.angle as f64,
            scale: fill.scale.clamp(1, 1000) as f64 / 100.,
            reversed: fill.reversed,
            offset: (fill.offset[0] as f64 / 100., fill.offset[1] as f64 / 100.),
            bounds: fill.bounds,
        }
    }

    pub fn geometry(&self, document: [i32; 4]) -> GradientGeometry<'_> {
        let [left, top, right, bottom] = self
            .bounds
            .filter(|bounds| bounds[2] > bounds[0] && bounds[3] > bounds[1])
            .unwrap_or(document);
        let width = ((right - left) as f64).max(1.);
        let height = ((bottom - top) as f64).max(1.);
        let x = left as f64 + width * (0.5 + self.offset.0);
        let y = top as f64 + height * (0.5 + self.offset.1);
        let theta = self.angle.to_radians();
        let (mut dx, mut dy) = (libm::cos(theta), -libm::sin(theta));
        let half = 0.5 / (dx.abs() / width).max(dy.abs() / height);
        dx *= half * self.scale;
        dy *= half * self.scale;
        let centered = self.style != GradientStyle::Linear;
        let origin = if centered { (x, y) } else { (x - dx, y - dy) };
        let end = (x + dx, y + dy);
        let delta = (end.0 - origin.0, end.1 - origin.1);
        let delta = if delta.0 == 0. && delta.1 == 0. { (1., 0.) } else { delta };
        let (sx, sy) = ((delta.0 + delta.1) / 2., (delta.1 - delta.0) / 2.);
        let unit = 1. / (sx * sx + sy * sy).max(1e-12);
        GradientGeometry {
            table: self,
            origin,
            delta,
            diamond: (sx * unit, sy * unit),
        }
    }
}

impl GradientGeometry<'_> {
    pub fn color(&self, px: f64, py: f64) -> Bgra8 {
        let (x, y) = (px - self.origin.0, py - self.origin.1);
        let (dx, dy) = self.delta;
        let unit = 1. / (dx * dx + dy * dy);
        let along = (x * dx + y * dy) * unit;
        let beside = (y * dx - x * dy) * unit;
        let z = match self.table.style {
            GradientStyle::Linear => along,
            GradientStyle::Radial => (along * along + beside * beside).sqrt(),
            GradientStyle::Reflected => along.abs(),
            GradientStyle::Angle => {
                if x == 0. && y == 0. {
                    (-libm::atan2(dy, dx) / TAU).rem_euclid(1.)
                } else {
                    (libm::atan2(y * dx - x * dy, x * dx + y * dy) / TAU).rem_euclid(1.)
                }
            }
            GradientStyle::Diamond => {
                let (sx, sy) = self.diamond;
                (x * sx + y * sy).abs().max((y * sx - x * sy).abs())
            }
        };
        let z = z.clamp(0., 1.);
        let z = if self.table.reversed { 1. - z } else { z };
        self.table.ramp[libm::round(z * STEPS as f64) as usize]
    }
}
