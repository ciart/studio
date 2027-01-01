use studio_core::layer::adjustment::{
    Adjustment, BlackAndWhite, BrightnessContrast, ChannelMixer, CurvePoint, Curves, Exposure, GradientMap,
    GradientStop, HueRange, HueSaturation, HueShift, Levels, LevelsChannel, PhotoFilter, Posterize, Threshold,
    Vibrance,
};
use studio_psd::adjustments::{self as psd, AdjustmentData, CurveData, FilterColor};

pub fn convert(data: &AdjustmentData, depth: u16) -> Option<Adjustment> {
    Some(match data {
        AdjustmentData::BrightnessContrast(settings) => Adjustment::BrightnessContrast(BrightnessContrast {
            brightness: settings.brightness.clamp(-150, 150) as i16,
            contrast: settings.contrast.clamp(-100, 100) as i16,
            legacy: settings.use_legacy,
        }),
        AdjustmentData::Levels(records) => {
            let channel = |index: usize| records.get(index).map(levels_channel).unwrap_or_default();
            Adjustment::Levels(Levels {
                master: channel(0),
                red: channel(1),
                green: channel(2),
                blue: channel(3),
            })
        }
        AdjustmentData::Curves(channels) => {
            let mut curves = Curves::default();
            for channel in channels {
                let points = curve_points(&channel.data);
                match channel.channel {
                    0 => curves.master = points,
                    1 => curves.red = points,
                    2 => curves.green = points,
                    3 => curves.blue = points,
                    _ => {}
                }
            }
            Adjustment::Curves(curves)
        }
        AdjustmentData::Exposure(exposure) => Adjustment::Exposure(Exposure {
            exposure: exposure.exposure,
            offset: exposure.offset,
            gamma: exposure.gamma,
        }),
        AdjustmentData::Vibrance(vibrance) => Adjustment::Vibrance(Vibrance {
            vibrance: vibrance.vibrance.clamp(-100, 100) as i16,
            saturation: vibrance.saturation.clamp(-100, 100) as i16,
        }),
        AdjustmentData::HueSaturation(settings) => {
            let shift = |values: [i16; 3]| HueShift {
                hue: values[0],
                saturation: values[1],
                lightness: values[2],
            };
            Adjustment::HueSaturation(HueSaturation {
                colorize: settings.colorize,
                colorization: shift(settings.colorization),
                master: shift(settings.master),
                ranges: settings
                    .ranges
                    .iter()
                    .map(|(band, values)| HueRange {
                        band: *band,
                        shift: shift(*values),
                    })
                    .collect(),
            })
        }
        AdjustmentData::BlackAndWhite(settings) => {
            let weight = |value: i32| value.clamp(i16::MIN as i32, i16::MAX as i32) as i16;
            Adjustment::BlackAndWhite(BlackAndWhite {
                red: weight(settings.red),
                yellow: weight(settings.yellow),
                green: weight(settings.green),
                cyan: weight(settings.cyan),
                blue: weight(settings.blue),
                magenta: weight(settings.magenta),
                tint: settings
                    .tint
                    .filter(|_| settings.use_tint)
                    .map(|rgb| rgb.map(|value| value.round().clamp(0., 255.) as u8)),
            })
        }
        AdjustmentData::PhotoFilter(filter) => Adjustment::PhotoFilter(PhotoFilter {
            color: filter_color(&filter.color)?,
            density: filter.density.min(100) as u8,
            preserve_luminosity: filter.luminosity,
        }),
        AdjustmentData::ChannelMixer(mixer) => {
            let row = |index: usize, identity: [i16; 4]| {
                mixer
                    .rows
                    .get(index)
                    .map(|row| [row[0], row[1], row[2], row[4]])
                    .unwrap_or(identity)
            };
            Adjustment::ChannelMixer(ChannelMixer {
                monochrome: mixer.monochrome,
                red: row(0, [100, 0, 0, 0]),
                green: row(1, [0, 100, 0, 0]),
                blue: row(2, [0, 0, 100, 0]),
            })
        }
        AdjustmentData::Invert => Adjustment::Invert,
        AdjustmentData::Posterize(levels) => Adjustment::Posterize(Posterize {
            levels: (*levels).clamp(2, 255) as u8,
            sixteen_bit: depth == 16,
        }),
        AdjustmentData::Threshold(level) => Adjustment::Threshold(Threshold {
            level: (*level).clamp(1, 255) as u8,
        }),
        AdjustmentData::GradientMap(map) => Adjustment::GradientMap(gradient_map(map)?),
    })
}

fn levels_channel(record: &psd::LevelRecord) -> LevelsChannel {
    let byte = |value: u16| value.min(255) as u8;
    LevelsChannel {
        input_black: byte(record.input_floor),
        input_white: byte(record.input_ceiling),
        output_black: byte(record.output_floor),
        output_white: byte(record.output_ceiling),
        gamma: record.gamma.clamp(10, 999),
    }
}

fn curve_points(data: &CurveData) -> Vec<CurvePoint> {
    match data {
        CurveData::Points(points) => points
            .iter()
            .map(|(input, output)| CurvePoint {
                input: (*input).min(255) as u8,
                output: (*output).min(255) as u8,
            })
            .collect(),
        CurveData::Map(map) => map
            .iter()
            .enumerate()
            .map(|(input, output)| CurvePoint {
                input: input as u8,
                output: *output,
            })
            .collect(),
    }
}

fn gradient_map(map: &psd::GradientMap) -> Option<GradientMap> {
    let stops: Vec<GradientStop> = map
        .color_stops
        .iter()
        .filter_map(|stop| {
            Some(GradientStop {
                location: stop.location.min(GradientMap::LOCATION_MAX as u32) as u16,
                midpoint: stop.midpoint.min(100) as u8,
                color: space_color(stop.mode, stop.color)?,
            })
        })
        .collect();
    if stops.is_empty() {
        return None;
    }
    Some(GradientMap {
        stops,
        reversed: map.is_reversed,
    })
}

fn filter_color(color: &FilterColor) -> Option<[u8; 3]> {
    match color {
        FilterColor::Lab(lab) => Some(lab_to_srgb(*lab)),
        FilterColor::Space { space, components } => space_color(*space, *components),
    }
}

fn space_color(space: u16, components: [u16; 4]) -> Option<[u8; 3]> {
    let byte = |value: u16| ((value as u32 * 255 + 32767) / 65535) as u8;
    match space {
        0 => Some([byte(components[0]), byte(components[1]), byte(components[2])]),
        8 => {
            let grey = 255 - ((components[0] as u32).min(10000) * 255 / 10000) as u8;
            Some([grey; 3])
        }
        7 => Some(lab_to_srgb([
            components[0] as f64 / 100.,
            components[1] as i16 as f64 / 100.,
            components[2] as i16 as f64 / 100.,
        ])),
        _ => None,
    }
}

fn lab_to_srgb([l, a, b]: [f64; 3]) -> [u8; 3] {
    let fy = (l + 16.) / 116.;
    let fx = fy + a / 500.;
    let fz = fy - b / 200.;
    let inverse = |t: f64| {
        if t > 6. / 29. {
            t * t * t
        } else {
            3. * (6. / 29.) * (6. / 29.) * (t - 4. / 29.)
        }
    };
    let (x, y, z) = (0.96422 * inverse(fx), inverse(fy), 0.82521 * inverse(fz));
    let linear = [
        3.1338561 * x - 1.6168667 * y - 0.4906146 * z,
        -0.9787684 * x + 1.9161415 * y + 0.0334540 * z,
        0.0719453 * x - 0.2289914 * y + 1.4052427 * z,
    ];
    linear.map(|value| {
        let value = value.clamp(0., 1.);
        let encoded = if value <= 0.0031308 {
            12.92 * value
        } else {
            1.055 * value.powf(1. / 2.4) - 0.055
        };
        (encoded * 255.).round().clamp(0., 255.) as u8
    })
}
