use super::{
    Adjustment, BlackAndWhite, BrightnessContrast, ChannelMixer, CurvePoint, Curves, Exposure, GradientMap,
    HueSaturation, HueShift, Levels, LevelsChannel, PhotoFilter, Posterize, Threshold, Vibrance,
    spline::{NaturalSpline, interpolate},
};
use crate::pixel::{Bgra8, Bgra16};

use std::sync::OnceLock;

pub struct ColorMemo([(u32, u32); 256]);

impl ColorMemo {
    pub fn new() -> Self {
        Self([(0, 0); 256])
    }
}

pub struct AdjustmentTable {
    kind: Kind,
    source: Adjustment,
    wide: OnceLock<Wide>,
}

enum Wide {
    Identity,
    Channels(Box<[Vec<u16>; 3]>),
    Luminance(Vec<[u16; 3]>),
}

type Curve = Box<dyn Fn(f64) -> f64>;

enum Kind {
    Identity,
    Channels(Box<[[u8; 256]; 3]>),
    Luminance(Box<[[u8; 3]; 256]>),
    HueSaturation(HueTable),
    BlackAndWhite { weights: [f32; 6], tint: Option<[i32; 3]> },
    ChannelMixer { rows: [[i32; 4]; 3] },
    PhotoFilter { color: [i32; 3], density: i32, preserve: bool },
    Vibrance { vibrance: f32, saturation: f32 },
}

struct HueTable {
    colorize: Option<[f32; 3]>,
    master: [f32; 3],
    ranges: Vec<HueBand>,
    lightness: Box<[u8; 256]>,
    lightness_setting: i32,
}

struct HueBand {
    band: [f32; 4],
    shift: [f32; 3],
    exponent: f32,
}

impl AdjustmentTable {
    pub fn new(adjustment: &Adjustment) -> Self {
        let kind = match adjustment {
            Adjustment::Levels(levels) => levels_table(levels),
            Adjustment::Curves(curves) => curves_table(curves),
            Adjustment::Exposure(exposure) => exposure_table(exposure),
            Adjustment::HueSaturation(hue) => hue_table(hue),
            Adjustment::Invert => channels(|value| 255 - value),
            Adjustment::Posterize(posterize) => posterize_table(posterize),
            Adjustment::Threshold(threshold) => threshold_table(threshold),
            Adjustment::BrightnessContrast(settings) => brightness_contrast_table(settings),
            Adjustment::BlackAndWhite(settings) => black_and_white_table(settings),
            Adjustment::ChannelMixer(mixer) => channel_mixer_table(mixer),
            Adjustment::GradientMap(map) => gradient_map_table(map),
            Adjustment::PhotoFilter(filter) => photo_filter_table(filter),
            Adjustment::Vibrance(vibrance) => vibrance_table(vibrance),
        };
        Self {
            kind,
            source: adjustment.clone(),
            wide: OnceLock::new(),
        }
    }

    pub fn is_identity(&self) -> bool {
        matches!(self.kind, Kind::Identity)
    }

    pub fn apply(&self, pixel: Bgra8) -> Bgra8 {
        if pixel.a == 0 {
            return pixel;
        }
        let [r, g, b] = match &self.kind {
            Kind::Identity => return pixel,
            Kind::Channels(tables) => [
                tables[0][pixel.r as usize],
                tables[1][pixel.g as usize],
                tables[2][pixel.b as usize],
            ],
            Kind::Luminance(table) => table[luminosity([pixel.r as i32, pixel.g as i32, pixel.b as i32]) as usize],
            _ => self
                .per_pixel([pixel.r as i32, pixel.g as i32, pixel.b as i32], 255)
                .map(|value| value as u8),
        };
        Bgra8 { b, g, r, a: pixel.a }
    }

    pub fn apply16(&self, pixel: Bgra16) -> Bgra16 {
        if pixel.a == 0 {
            return pixel;
        }
        let rgb = [pixel.r as i32, pixel.g as i32, pixel.b as i32];
        let [r, g, b] = match &self.kind {
            Kind::Identity => return pixel,
            Kind::Channels(_) | Kind::Luminance(_) => match self.wide.get_or_init(|| wide(&self.source)) {
                Wide::Identity => return pixel,
                Wide::Channels(tables) => [
                    tables[0][pixel.r as usize],
                    tables[1][pixel.g as usize],
                    tables[2][pixel.b as usize],
                ],
                Wide::Luminance(table) => table[luminosity(rgb) as usize],
            },
            _ => self.per_pixel(rgb, 65535).map(|value| value as u16),
        };
        Bgra16 { b, g, r, a: pixel.a }
    }

    fn per_pixel(&self, rgb: [i32; 3], max: i32) -> [i32; 3] {
        match &self.kind {
            Kind::HueSaturation(table) => table.apply(rgb, max),
            Kind::BlackAndWhite { weights, tint } => black_and_white(rgb, max, weights, *tint),
            Kind::ChannelMixer { rows } => channel_mixer(rgb, max, rows),
            Kind::PhotoFilter {
                color,
                density,
                preserve,
            } => photo_filter(rgb, max, *color, *density, *preserve),
            Kind::Vibrance {
                vibrance,
                saturation,
            } => vibrance_pixel(rgb, max, *vibrance, *saturation),
            Kind::Identity | Kind::Channels(_) | Kind::Luminance(_) => rgb,
        }
    }

    pub fn is_per_pixel(&self) -> bool {
        matches!(
            self.kind,
            Kind::HueSaturation(_)
                | Kind::BlackAndWhite { .. }
                | Kind::ChannelMixer { .. }
                | Kind::PhotoFilter { .. }
                | Kind::Vibrance { .. }
        )
    }

    pub fn apply_memo(&self, pixel: Bgra8, memo: &mut ColorMemo) -> Bgra8 {
        if pixel.a == 0 {
            return pixel;
        }
        let key = 1 << 24 | (pixel.r as u32) << 16 | (pixel.g as u32) << 8 | pixel.b as u32;
        let slot = (key.wrapping_mul(2654435761) >> 24) as usize;
        let (stored, value) = memo.0[slot];
        if stored == key {
            return Bgra8 {
                b: value as u8,
                g: (value >> 8) as u8,
                r: (value >> 16) as u8,
                a: pixel.a,
            };
        }
        let result = self.apply(pixel);
        memo.0[slot] = (key, (result.r as u32) << 16 | (result.g as u32) << 8 | result.b as u32);
        result
    }

    pub fn apply_all(&self, pixels: &mut [Bgra8]) {
        if self.is_identity() {
            return;
        }
        for pixel in pixels {
            *pixel = self.apply(*pixel);
        }
    }
}

fn to_byte(value: f64) -> u8 {
    let value = if value.is_nan() { 0. } else { value.clamp(0., 1.) };
    (value * 255. + 0.5) as u8
}

fn to_wide(value: f64) -> u16 {
    let value = if value.is_nan() { 0. } else { value.clamp(0., 1.) };
    (value * 65535. + 0.5) as u16
}

fn to_scale32(value: f32, max: i32) -> i32 {
    let value = if value.is_nan() { 0. } else { value.clamp(0., 1.) };
    (value * max as f32 + 0.5) as i32
}

fn sample(curve: &dyn Fn(f64) -> f64) -> [u8; 256] {
    let mut table = [0u8; 256];
    for (index, value) in table.iter_mut().enumerate() {
        *value = to_byte(curve(index as f64 / 255.));
    }
    table
}

fn sample_wide(curve: &dyn Fn(f64) -> f64) -> Vec<u16> {
    (0..65536).map(|index| to_wide(curve(index as f64 / 65535.))).collect()
}

fn compose_wide(master: &[u16], channel: &[u16]) -> Vec<u16> {
    channel.iter().map(|value| master[*value as usize]).collect()
}

fn wide_channels(tables: [Vec<u16>; 3]) -> Wide {
    let identity = tables
        .iter()
        .all(|table| table.iter().enumerate().all(|(index, value)| *value as usize == index));
    if identity {
        Wide::Identity
    } else {
        Wide::Channels(Box::new(tables))
    }
}

fn wide_composed(curves: [Curve; 4]) -> Wide {
    let [master, red, green, blue] = curves;
    let master = sample_wide(&master);
    wide_channels([
        compose_wide(&master, &sample_wide(&red)),
        compose_wide(&master, &sample_wide(&green)),
        compose_wide(&master, &sample_wide(&blue)),
    ])
}

fn wide_same(curve: impl Fn(u16) -> u16) -> Wide {
    let table: Vec<u16> = (0..65536).map(|index| curve(index as u16)).collect();
    wide_channels([table.clone(), table.clone(), table])
}

fn wide(adjustment: &Adjustment) -> Wide {
    match adjustment {
        Adjustment::Levels(levels) => wide_composed(levels_curves(levels)),
        Adjustment::Curves(curves) => wide_composed(curves_curves(curves)),
        Adjustment::Exposure(exposure) => {
            let curve = exposure_curve(exposure);
            let table = sample_wide(&curve);
            wide_channels([table.clone(), table.clone(), table])
        }
        Adjustment::Invert => wide_same(|value| 65535 - value),
        Adjustment::Posterize(posterize) => {
            let levels = posterize.levels.max(2) as u32;
            wide_same(|value| {
                let step = (value as u32 * levels / 65536).min(levels - 1);
                ((step * 65535 * 2 + (levels - 1)) / (2 * (levels - 1))).min(65535) as u16
            })
        }
        Adjustment::Threshold(threshold) => {
            let level = threshold.level.max(1) as i64;
            Wide::Luminance(
                (0..65536i64)
                    .map(|lum| [if lum * 256 * 255 > (255 * level - 1) * 65535 { 65535 } else { 0 }; 3])
                    .collect(),
            )
        }
        Adjustment::BrightnessContrast(settings) => match brightness_contrast_curve(settings) {
            Some(curve) => {
                let table = sample_wide(&curve);
                wide_channels([table.clone(), table.clone(), table])
            }
            None => Wide::Identity,
        },
        Adjustment::GradientMap(map) => {
            let stops = gradient_stops(map);
            Wide::Luminance(
                (0..65536)
                    .map(|lum| {
                        gradient_color(&stops, map.reversed, lum as f64 / 65535.)
                            .map_or([lum as u16; 3], |color| color.map(|value| to_wide(value / 255.)))
                    })
                    .collect(),
            )
        }
        _ => Wide::Identity,
    }
}

fn channels(curve: impl Fn(u8) -> u8) -> Kind {
    let mut table = [0u8; 256];
    for (index, value) in table.iter_mut().enumerate() {
        *value = curve(index as u8);
    }
    channel_tables([table; 3])
}

fn channel_tables(tables: [[u8; 256]; 3]) -> Kind {
    let identity = tables
        .iter()
        .all(|table| table.iter().enumerate().all(|(index, value)| *value as usize == index));
    if identity {
        Kind::Identity
    } else {
        Kind::Channels(Box::new(tables))
    }
}

fn compose(master: &[u8; 256], channel: &[u8; 256]) -> [u8; 256] {
    let mut table = [0u8; 256];
    for (index, value) in table.iter_mut().enumerate() {
        *value = master[channel[index] as usize];
    }
    table
}

fn levels_channel(channel: &LevelsChannel) -> [u8; 256] {
    sample(&levels_curve(channel))
}

fn levels_curve(channel: &LevelsChannel) -> Curve {
    let in_black = channel.input_black as f64 / 255.;
    let in_white = channel.input_white as f64 / 255.;
    let out_black = channel.output_black as f64 / 255.;
    let out_white = channel.output_white as f64 / 255.;
    let gamma = (channel.gamma as f64 / 100.).clamp(0.01, 9.99);
    let scale = if (in_white - in_black).abs() > 1e-9 {
        in_white - in_black
    } else {
        1.
    };
    Box::new(move |t| {
        let level = ((t - in_black) / scale).clamp(0., 1.);
        let level = libm::pow(level, 1. / gamma).clamp(0., 1.);
        level * (out_white - out_black) + out_black
    })
}

fn levels_curves(levels: &Levels) -> [Curve; 4] {
    [
        levels_curve(&levels.master),
        levels_curve(&levels.red),
        levels_curve(&levels.green),
        levels_curve(&levels.blue),
    ]
}

fn levels_table(levels: &Levels) -> Kind {
    let master = levels_channel(&levels.master);
    channel_tables([
        compose(&master, &levels_channel(&levels.red)),
        compose(&master, &levels_channel(&levels.green)),
        compose(&master, &levels_channel(&levels.blue)),
    ])
}

fn curve_table(points: &[CurvePoint]) -> [u8; 256] {
    let mut table = [0u8; 256];
    for (index, value) in table.iter_mut().enumerate() {
        *value = index as u8;
    }
    if let Some(spline) = curve_spline(points) {
        for (index, value) in table.iter_mut().enumerate() {
            let t = (index as f64 / 255.).clamp(spline.first(), spline.last());
            *value = to_byte(spline.at(t));
        }
    }
    table
}

fn curve_of(points: &[CurvePoint]) -> Curve {
    match curve_spline(points) {
        Some(spline) => Box::new(move |t| spline.at(t.clamp(spline.first(), spline.last()))),
        None => Box::new(|t| t),
    }
}

fn curves_curves(curves: &Curves) -> [Curve; 4] {
    [
        curve_of(&curves.master),
        curve_of(&curves.red),
        curve_of(&curves.green),
        curve_of(&curves.blue),
    ]
}

fn curve_spline(points: &[CurvePoint]) -> Option<NaturalSpline> {
    let mut sorted: Vec<CurvePoint> = Vec::with_capacity(points.len());
    for point in points {
        match sorted.iter_mut().find(|existing| existing.input == point.input) {
            Some(existing) => *existing = *point,
            None => sorted.push(*point),
        }
    }
    sorted.sort_by_key(|point| point.input);
    let samples: Vec<(f64, f64)> = sorted
        .iter()
        .map(|point| (point.input as f64 / 255., point.output as f64 / 255.))
        .collect();
    NaturalSpline::new(&samples)
}

fn curves_table(curves: &Curves) -> Kind {
    let master = curve_table(&curves.master);
    channel_tables([
        compose(&master, &curve_table(&curves.red)),
        compose(&master, &curve_table(&curves.green)),
        compose(&master, &curve_table(&curves.blue)),
    ])
}

fn exposure_table(exposure: &Exposure) -> Kind {
    let curve = exposure_curve(exposure);
    channels(|value| to_byte(curve(value as f64 / 255.)))
}

fn exposure_curve(exposure: &Exposure) -> Curve {
    let gain = if exposure.exposure.is_finite() {
        libm::exp2(exposure.exposure.clamp(-20., 20.) as f64)
    } else {
        1.
    };
    let offset = if exposure.offset.is_finite() {
        exposure.offset.clamp(-1., 1.) as f64
    } else {
        0.
    };
    let gamma = if exposure.gamma.is_finite() {
        (exposure.gamma as f64).clamp(0.01, 9.99)
    } else {
        1.
    };
    const COLOR_GAMMA: f64 = 2.2;
    Box::new(move |t| {
        let linear = libm::pow(t, COLOR_GAMMA);
        let linear = (linear * gain + offset).clamp(0., 1.);
        let corrected = libm::pow(linear, 1. / gamma);
        libm::pow(corrected, 1. / COLOR_GAMMA)
    })
}

fn posterize_table(posterize: &Posterize) -> Kind {
    let levels = posterize.levels.max(2) as u32;
    if posterize.sixteen_bit {
        return channels(|value| {
            let step = (value as u32 * 257 * levels / 65536).min(levels - 1);
            let wide = ((step * 65535 * 2 + (levels - 1)) / (2 * (levels - 1))).min(65535);
            ((wide * 255 + 32767) / 65535) as u8
        });
    }
    channels(|value| {
        let step = (value as u32 * levels / 256).min(levels - 1);
        (step * 255 / (levels - 1)).min(255) as u8
    })
}

fn threshold_table(threshold: &Threshold) -> Kind {
    let level = threshold.level.max(1) as i32;
    let mut table = [[0u8; 3]; 256];
    for (lum, entry) in table.iter_mut().enumerate() {
        let value = if (lum as i32) * 256 > 255 * level - 1 { 255 } else { 0 };
        *entry = [value; 3];
    }
    Kind::Luminance(Box::new(table))
}

fn brightness_contrast_table(settings: &BrightnessContrast) -> Kind {
    match brightness_contrast_curve(settings) {
        Some(curve) => channels(|value| to_byte(curve(value as f64 / 255.))),
        None => Kind::Identity,
    }
}

fn brightness_contrast_curve(settings: &BrightnessContrast) -> Option<Curve> {
    let brightness = settings.brightness.clamp(-150, 150) as f64;
    let contrast = settings.contrast.clamp(-100, 100) as f64;
    if settings.legacy {
        let shift = brightness / 255.;
        let pivot = 127. / 255.;
        return Some(Box::new(move |t| {
            if contrast > 0. {
                let slope = 100. / (100. - contrast).max(1e-9);
                (t + shift - pivot) * slope + pivot
            } else {
                let slope = (100. + contrast) / 100.;
                (t - pivot) * slope + pivot + shift
            }
        }));
    }
    let b = brightness / 150.;
    let c = contrast / 100.;
    let control = [0., 63. / 255., 191. / 255., 1.];
    let delta = 25. / 255.;
    let Some(contrast_spline) = NaturalSpline::new(&[
        (control[0], 0.),
        (control[1], control[1] - c * delta),
        (control[2], control[2] + c * delta),
        (control[3], 1.),
    ]) else {
        return None;
    };
    let polynomial = |a: f64, t: f64, r: f64| a * libm::pow(t, r);
    let magnitude = b.abs();
    let mut xs = [0f64; 256];
    let mut ys = [0f64; 256];
    for index in 0..256 {
        let t = index as f64 / 255.;
        let h = 0.5
            * (magnitude * (polynomial(1.65, t, 0.35) + polynomial(-1., t, 10.))
                + (1. - magnitude) * (polynomial(1.96, t, 0.4) + polynomial(1., t, 4.))
                + polynomial(1., t, 1.25));
        let lift = b * t * (1. - t) * h;
        xs[index] = t - lift;
        ys[index] = contrast_spline.at(t) + lift;
    }
    Some(Box::new(move |t| interpolate(t, &xs, &ys)))
}

fn hue_table(settings: &HueSaturation) -> Kind {
    let normalize = |shift: &HueShift| {
        [
            shift.hue.clamp(-360, 360) as f32 / 360.,
            shift.saturation.clamp(-100, 100) as f32 / 100.,
            shift.lightness.clamp(-100, 100) as f32 / 100.,
        ]
    };
    if settings.colorize {
        let colorization = normalize(&settings.colorization);
        return Kind::HueSaturation(HueTable {
            colorize: Some([
                colorization[0].rem_euclid(1.),
                colorization[1].clamp(0., 1.),
                colorization[2],
            ]),
            master: [0.; 3],
            ranges: Vec::new(),
            lightness: lightness_table(0),
            lightness_setting: 0,
        });
    }
    let master = normalize(&settings.master);
    let ranges: Vec<HueBand> = settings
        .ranges
        .iter()
        .filter(|range| range.shift != HueShift::default())
        .map(|range| {
            let shift = normalize(&range.shift);
            let saturation = shift[1];
            let fourth = saturation * saturation * saturation * saturation;
            HueBand {
                band: range.band.map(|value| value as f32 / 360.),
                shift,
                exponent: 1.5 / (1. - fourth + 0.05),
            }
        })
        .collect();
    if ranges.is_empty() && master == [0.; 3] {
        return Kind::Identity;
    }
    Kind::HueSaturation(HueTable {
        colorize: None,
        master,
        ranges,
        lightness: lightness_table(settings.master.lightness),
        lightness_setting: settings.master.lightness.clamp(-100, 100) as i32,
    })
}

fn lightness_table(lightness: i16) -> Box<[u8; 256]> {
    let lightness = lightness.clamp(-100, 100) as i32;
    let mut table = Box::new([0u8; 256]);
    for (index, value) in table.iter_mut().enumerate() {
        *value = lightness_at(index as i32, lightness, 255) as u8;
    }
    table
}

fn lightness_at(index: i32, lightness: i32, max: i32) -> i32 {
    let (index, lightness, max) = (index as i64, lightness as i64, max as i64);
    (if lightness < 0 {
        let scale = (max * (100 + lightness) + 50) / 100;
        (index * scale + max / 2) / max
    } else {
        let scale = (max * lightness + 50) / 100;
        index + ((max - index) * scale + max / 2) / max
    }) as i32
}

const SATURATION_GRID: [[i8; 21]; 21] = [
    [100, 100, 100, 100, 100, 100, 100, 100, 100, 100, 100, 100, 100, 100, 100, 100, 100, 100, 100, 100, 100],
    [100, 94, 92, 91, 91, 90, 90, 90, 90, 90, 90, 89, 89, 89, 89, 89, 89, 89, 88, 88, 88],
    [100, 92, 89, 86, 84, 83, 82, 81, 81, 80, 80, 79, 79, 78, 78, 77, 77, 76, 76, 75, 74],
    [100, 91, 86, 82, 79, 77, 74, 73, 71, 70, 70, 68, 67, 66, 65, 64, 62, 61, 59, 58, 56],
    [100, 91, 84, 79, 75, 71, 68, 65, 63, 61, 60, 58, 56, 54, 52, 49, 47, 44, 41, 36, 32],
    [100, 90, 83, 77, 71, 66, 62, 59, 55, 52, 50, 47, 44, 41, 37, 33, 28, 22, 17, 9, -1],
    [100, 90, 82, 74, 68, 62, 57, 52, 47, 43, 40, 36, 31, 26, 21, 13, 5, -5, -15, -25, -35],
    [100, 90, 81, 73, 65, 59, 52, 46, 39, 35, 30, 24, 19, 11, 2, -8, -18, -28, -38, -48, -58],
    [100, 90, 81, 71, 63, 55, 47, 39, 33, 26, 20, 13, 4, -6, -16, -26, -36, -46, -56, -66, -76],
    [100, 90, 80, 70, 61, 52, 43, 35, 26, 17, 10, 1, -9, -19, -29, -39, -49, -59, -69, -79, -89],
    [100, 90, 80, 70, 60, 50, 40, 30, 20, 10, 0, -10, -20, -30, -40, -49, -60, -70, -80, -90, -100],
    [100, 89, 79, 68, 58, 47, 36, 24, 13, 1, -10, -19, -30, -40, -50, -60, -70, -79, -89, -99, -100],
    [100, 89, 79, 67, 56, 44, 31, 19, 4, -9, -20, -30, -40, -50, -60, -70, -79, -90, -99, -100, -100],
    [100, 89, 78, 66, 54, 41, 26, 11, -6, -19, -30, -40, -50, -59, -70, -79, -89, -99, -100, -100, -100],
    [100, 89, 78, 65, 52, 37, 21, 2, -16, -29, -40, -50, -60, -70, -79, -90, -99, -100, -100, -100, -100],
    [100, 89, 77, 64, 49, 33, 13, -8, -26, -39, -49, -60, -70, -79, -90, -99, -100, -100, -100, -100, -100],
    [100, 89, 77, 62, 47, 28, 5, -18, -36, -49, -60, -70, -79, -89, -99, -100, -100, -100, -100, -100, -100],
    [100, 89, 76, 61, 44, 22, -5, -28, -46, -59, -70, -79, -90, -99, -100, -100, -100, -100, -100, -100, -100],
    [100, 88, 76, 59, 41, 17, -15, -38, -56, -69, -80, -89, -99, -100, -100, -100, -100, -100, -100, -100, -100],
    [100, 88, 75, 58, 36, 9, -25, -48, -66, -79, -90, -99, -100, -100, -100, -100, -100, -100, -100, -100, -100],
    [100, 88, 74, 56, 32, -1, -35, -58, -76, -89, -100, -100, -100, -100, -100, -100, -100, -100, -100, -100, -100],
];

fn saturation_grid(first: f32, second: f32) -> f32 {
    let value = |i: usize, j: usize| SATURATION_GRID[20 - i][20 - j] as f32 / 100.;
    let u = (first.clamp(-1., 1.) + 1.) * 10.;
    let v = (second.clamp(-1., 1.) + 1.) * 10.;
    let i = (u as usize).min(19);
    let j = (v as usize).min(19);
    let fu = u - i as f32;
    let fv = v - j as f32;
    let top = value(i, j) * (1. - fv) + value(i, j + 1) * fv;
    let bottom = value(i + 1, j) * (1. - fv) + value(i + 1, j + 1) * fv;
    top * (1. - fu) + bottom * fu
}

fn band_mask(hue: f32, band: &[f32; 4]) -> f32 {
    let [bl, tl, tr, br] = *band;
    let centered = (hue - bl).rem_euclid(1.);
    let left = (tl - bl).rem_euclid(1.);
    let center = (tr - bl).rem_euclid(1.);
    let right = (br - bl).rem_euclid(1.);
    if centered >= left && centered <= center {
        1.
    } else if centered < left {
        if left > 1e-9 { centered / left } else { 0. }
    } else if centered > center && centered <= right {
        if right - center > 1e-9 {
            (right - centered) / (right - center)
        } else {
            0.
        }
    } else {
        0.
    }
}

fn apply_lightness(value: f32, lightness: f32) -> f32 {
    if lightness > 0. {
        (value * (1. - lightness) + lightness).clamp(0., 1.)
    } else if lightness < 0. {
        (value * (1. + lightness)).clamp(0., 1.)
    } else {
        value
    }
}

fn apply_saturation(value: f32, saturation: f32) -> f32 {
    let result = if saturation > 0. {
        value / (1. - saturation + 0.01)
    } else {
        value * (1. + saturation)
    };
    result.clamp(0., 1.)
}

fn rgb_to_hsl([r, g, b]: [f32; 3]) -> [f32; 3] {
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let lightness = (max + min) / 2.;
    let delta = max - min;
    if delta <= 0. {
        return [0., 0., lightness];
    }
    let denominator = 1. - (2. * lightness - 1.).abs();
    let saturation = if denominator > 0. { (delta / denominator).min(1.) } else { 0. };
    let hue = if max == r {
        ((g - b) / delta).rem_euclid(6.)
    } else if max == g {
        (b - r) / delta + 2.
    } else {
        (r - g) / delta + 4.
    };
    [hue / 6., saturation, lightness]
}

fn hsl_to_rgb([hue, saturation, lightness]: [f32; 3]) -> [f32; 3] {
    let chroma = (1. - (2. * lightness - 1.).abs()) * saturation;
    let sector = hue.rem_euclid(1.) * 6.;
    let x = chroma * (1. - ((sector.rem_euclid(2.)) - 1.).abs());
    let m = lightness - chroma / 2.;
    let [r, g, b] = match sector as u32 {
        0 => [chroma, x, 0.],
        1 => [x, chroma, 0.],
        2 => [0., chroma, x],
        3 => [0., x, chroma],
        4 => [x, 0., chroma],
        _ => [chroma, 0., x],
    };
    [r + m, g + m, b + m]
}

fn hsl_to_hsv([hue, saturation, lightness]: [f32; 3]) -> [f32; 3] {
    let value = lightness + saturation * lightness.min(1. - lightness);
    let saturation = if value > 0. { 2. * (1. - lightness / value) } else { 0. };
    [hue, saturation, value]
}

fn hsv_to_hsl([hue, saturation, value]: [f32; 3]) -> [f32; 3] {
    let lightness = value * (1. - saturation / 2.);
    let denominator = lightness.min(1. - lightness);
    let saturation = if denominator > 0. { (value - lightness) / denominator } else { 0. };
    [hue, saturation, lightness]
}

impl HueTable {
    fn apply(&self, source: [i32; 3], max: i32) -> [i32; 3] {
        let scale = max as f32;
        let to_scale = |value: f32| to_scale32(value, max);
        let rgb = source.map(|value| value as f32 / scale);
        if let Some([hue, saturation, lightness]) = self.colorize {
            let hsl = rgb_to_hsl(rgb);
            return hsl_to_rgb([hue, saturation, apply_lightness(hsl[2], lightness)]).map(to_scale);
        }
        let [master_hue, master_saturation, _] = self.master;
        let rgb = source.map(|value| {
            let lightened = if max == 255 {
                self.lightness[value as usize] as i32
            } else {
                lightness_at(value, self.lightness_setting, max)
            };
            lightened as f32 / scale
        });
        let hsl = rgb_to_hsl(rgb);
        let mut range_hue = 0f32;
        let mut range_saturation = 0f32;
        let mut range_lightness = 0f32;
        for band in &self.ranges {
            let mask = band_mask(hsl[0], &band.band);
            let [hue, saturation, lightness] = band.shift;
            range_hue += hue * mask;
            range_lightness = (range_lightness + lightness * mask).clamp(-1., 1.);
            let contribution = if saturation > 0. && mask <= 0. {
                0.
            } else if saturation > 0. && mask >= 1. {
                saturation
            } else if saturation > 0. {
                saturation * (1. - libm::powf(1. - mask, band.exponent))
            } else {
                saturation * mask
            };
            range_saturation = saturation_grid(range_saturation, contribution);
        }
        let [hue, hsv_saturation, value] = hsl_to_hsv(hsl);
        let value = if range_lightness >= 0. {
            value
        } else {
            (value * (1. + range_lightness * hsv_saturation)).clamp(0., 1.)
        };
        let hsv_saturation = if range_lightness >= 0. {
            hsv_saturation * (1. - range_lightness)
        } else {
            let inverse = 1. / (hsv_saturation + 1e-3);
            1. + (inverse - 1.) / (range_lightness.abs() - inverse + 1e-3)
        }
        .clamp(0., 1.);
        let [_, saturation, lightness] = hsv_to_hsl([hue, hsv_saturation, value]);
        let hue = (hue + range_hue + master_hue).rem_euclid(1.);
        let saturation = apply_saturation(apply_saturation(saturation, master_saturation), range_saturation);
        hsl_to_rgb([hue, saturation, lightness]).map(to_scale)
    }
}

fn luminosity([r, g, b]: [i32; 3]) -> i32 {
    (77 * r + 151 * g + 28 * b + 128) >> 8
}

fn divide_rounded(numerator: i64, denominator: i64) -> i64 {
    (2 * numerator + denominator).div_euclid(2 * denominator)
}

fn set_luminosity(color: [i32; 3], target: i32, max: i32) -> [i32; 3] {
    let delta = target - luminosity(color);
    let mut color = color.map(|value| value + delta);
    let lum = luminosity(color) as i64;
    let scale = |value: i32, numerator: i64, denominator: i64| {
        (lum + divide_rounded((value as i64 - lum) * numerator, denominator)) as i32
    };
    let min = color.iter().min().copied().unwrap_or(0) as i64;
    if min < 0 && lum > min {
        color = color.map(|value| scale(value, lum, lum - min));
    }
    let limit = max as i64;
    let top = color.iter().max().copied().unwrap_or(0) as i64;
    if top > limit && top > lum {
        color = color.map(|value| scale(value, limit - lum, top - lum));
    }
    color.map(|value| value.clamp(0, max))
}

fn black_and_white_table(settings: &BlackAndWhite) -> Kind {
    let weight = |value: i16| value as f32 / 100.;
    Kind::BlackAndWhite {
        weights: [
            weight(settings.red),
            weight(settings.yellow),
            weight(settings.green),
            weight(settings.cyan),
            weight(settings.blue),
            weight(settings.magenta),
        ],
        tint: settings.tint.map(|tint| tint.map(i32::from)),
    }
}

fn black_and_white([r, g, b]: [i32; 3], max: i32, weights: &[f32; 6], tint: Option<[i32; 3]>) -> [i32; 3] {
    let r = r as f32 / max as f32;
    let g = g as f32 / max as f32;
    let b = b as f32 / max as f32;
    let top = r.max(g).max(b);
    let bottom = r.min(g).min(b);
    let span = top - bottom;
    let grey = if span > 0. {
        let hue = if top == r {
            ((g - b) / span).rem_euclid(6.)
        } else if top == g {
            (b - r) / span + 2.
        } else {
            (r - g) / span + 4.
        };
        let sextant = (hue as usize).min(5);
        let fraction = hue - sextant as f32;
        let weight = weights[sextant] * (1. - fraction) + weights[(sextant + 1) % 6] * fraction;
        bottom + span * weight
    } else {
        bottom
    };
    let grey = to_scale32(grey, max);
    match tint {
        Some(tint) => set_luminosity(tint.map(|value| value * (max / 255)), grey, max),
        None => [grey; 3],
    }
}

fn channel_mixer_table(mixer: &ChannelMixer) -> Kind {
    let row = |row: [i16; 4]| row.map(|value| value.clamp(-200, 200) as i32);
    let rows = if mixer.monochrome {
        [row(mixer.red); 3]
    } else {
        [row(mixer.red), row(mixer.green), row(mixer.blue)]
    };
    if rows == [[100, 0, 0, 0], [0, 100, 0, 0], [0, 0, 100, 0]] {
        return Kind::Identity;
    }
    Kind::ChannelMixer { rows }
}

fn channel_mixer(rgb: [i32; 3], max: i32, rows: &[[i32; 4]; 3]) -> [i32; 3] {
    let source = rgb.map(|value| value as i64);
    rows.map(|row| {
        let sum = source[0] * row[0] as i64 + source[1] * row[1] as i64 + source[2] * row[2] as i64 + max as i64 * row[3] as i64;
        divide_rounded(sum, 100).clamp(0, max as i64) as i32
    })
}

fn gradient_stops(map: &GradientMap) -> Vec<super::GradientStop> {
    let mut stops = map.stops.clone();
    for stop in &mut stops {
        stop.location = stop.location.min(GradientMap::LOCATION_MAX);
    }
    stops.sort_by_key(|stop| stop.location);
    stops
}

fn gradient_color(stops: &[super::GradientStop], reversed: bool, position: f64) -> Option<[f64; 3]> {
    let position = if reversed { 1. - position } else { position };
    let position = position * GradientMap::LOCATION_MAX as f64;
    let solid = |color: [u8; 3]| color.map(|value| value as f64);
    match stops.iter().position(|stop| stop.location as f64 > position) {
        None => stops.last().map(|stop| solid(stop.color)),
        Some(0) => Some(solid(stops[0].color)),
        Some(index) => {
            let (left, right) = (&stops[index - 1], &stops[index]);
            let width = (right.location - left.location) as f64;
            let t = if width > 0. { (position - left.location as f64) / width } else { 1. };
            let midpoint = (right.midpoint as f64 / 100.).clamp(0.01, 0.99);
            let t = if t < midpoint {
                0.5 * t / midpoint
            } else {
                0.5 + 0.5 * (t - midpoint) / (1. - midpoint)
            };
            let mut color = [0f64; 3];
            for channel in 0..3 {
                let a = left.color[channel] as f64;
                let b = right.color[channel] as f64;
                color[channel] = a + (b - a) * t;
            }
            Some(color)
        }
    }
}

fn gradient_map_table(map: &GradientMap) -> Kind {
    let mut stops = map.stops.clone();
    for stop in &mut stops {
        stop.location = stop.location.min(GradientMap::LOCATION_MAX);
    }
    stops.sort_by_key(|stop| stop.location);
    let mut table = [[0u8; 3]; 256];
    for (lum, entry) in table.iter_mut().enumerate() {
        let mut position = lum as f64 / 255.;
        if map.reversed {
            position = 1. - position;
        }
        let position = position * GradientMap::LOCATION_MAX as f64;
        *entry = match stops.iter().position(|stop| stop.location as f64 > position) {
            None => stops.last().map(|stop| stop.color).unwrap_or([lum as u8; 3]),
            Some(0) => stops[0].color,
            Some(index) => {
                let (left, right) = (&stops[index - 1], &stops[index]);
                let width = (right.location - left.location) as f64;
                let t = if width > 0. { (position - left.location as f64) / width } else { 1. };
                let midpoint = (right.midpoint as f64 / 100.).clamp(0.01, 0.99);
                let t = if t < midpoint {
                    0.5 * t / midpoint
                } else {
                    0.5 + 0.5 * (t - midpoint) / (1. - midpoint)
                };
                let mut color = [0u8; 3];
                for channel in 0..3 {
                    let a = left.color[channel] as f64;
                    let b = right.color[channel] as f64;
                    color[channel] = to_byte((a + (b - a) * t) / 255.);
                }
                color
            }
        };
    }
    Kind::Luminance(Box::new(table))
}

fn photo_filter_table(filter: &PhotoFilter) -> Kind {
    let density = filter.density.min(100) as i32;
    if density == 0 {
        return Kind::Identity;
    }
    Kind::PhotoFilter {
        color: filter.color.map(i32::from),
        density,
        preserve: filter.preserve_luminosity,
    }
}

fn photo_filter(source: [i32; 3], max: i32, color: [i32; 3], density: i32, preserve: bool) -> [i32; 3] {
    let unit = (max / 255) as i64;
    let mut mixed = [0i32; 3];
    for channel in 0..3 {
        let filtered = divide_rounded(source[channel] as i64 * color[channel] as i64 * unit, max as i64);
        let value = source[channel] as i64 + divide_rounded((filtered - source[channel] as i64) * density as i64, 100);
        mixed[channel] = value as i32;
    }
    if preserve {
        set_luminosity(mixed, luminosity(source), max)
    } else {
        mixed.map(|value| value.clamp(0, max))
    }
}

fn vibrance_table(settings: &Vibrance) -> Kind {
    if settings.vibrance == 0 && settings.saturation == 0 {
        return Kind::Identity;
    }
    Kind::Vibrance {
        vibrance: settings.vibrance.clamp(-100, 100) as f32 / 100.,
        saturation: settings.saturation.clamp(-100, 100) as f32 / 100.,
    }
}

fn vibrance_pixel(rgb: [i32; 3], limit: i32, vibrance: f32, saturation: f32) -> [i32; 3] {
    let scale = limit as f32;
    let source = rgb.map(|value| value as f32);
    let max = source[0].max(source[1]).max(source[2]);
    let min = source[0].min(source[1]).min(source[2]);
    let grey = luminosity(rgb) as f32;
    let chroma = (max - min) / scale;
    let mut factor = if vibrance > 0. { 1. + vibrance * (1. - chroma) } else { 1. + vibrance };
    factor *= 1. + saturation;
    source.map(|value| to_scale32((grey + (value - grey) * factor) / scale, limit))
}
