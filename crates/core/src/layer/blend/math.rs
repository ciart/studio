const OPAQUE: Channel = MAX as Channel;

fn div_max(value: Wide) -> Wide {
    (value + HALF) / MAX
}

pub(crate) fn scale(value: Channel, amount: u8) -> Channel {
    ((value as Wide * amount as Wide + 127) / 255) as Channel
}

fn channel(mode: BlendMode) -> Option<fn(Wide, Wide) -> Wide> {
    Some(match mode {
        BlendMode::Darken => |b, s| b.min(s),
        BlendMode::Multiply => multiply,
        BlendMode::ColorBurn => color_burn,
        BlendMode::LinearBurn => |b, s| (b + s).saturating_sub(MAX),
        BlendMode::Lighten => |b, s| b.max(s),
        BlendMode::Screen => screen,
        BlendMode::ColorDodge => color_dodge,
        BlendMode::LinearDodge => |b, s| (b + s).min(MAX),
        BlendMode::Overlay => |b, s| hard_light(s, b),
        BlendMode::SoftLight => soft_light,
        BlendMode::HardLight => hard_light,
        BlendMode::VividLight => |b, s| {
            if s <= HALF {
                color_burn(b, 2 * s)
            } else {
                color_dodge(b, 2 * s - MAX)
            }
        },
        BlendMode::LinearLight => |b, s| (b + 2 * s).saturating_sub(MAX).min(MAX),
        BlendMode::PinLight => |b, s| {
            if s <= HALF {
                b.min(2 * s)
            } else {
                b.max(2 * s - MAX)
            }
        },
        BlendMode::HardMix => |b, s| if b + s >= MAX { MAX } else { 0 },
        BlendMode::Difference => |b, s| b.abs_diff(s),
        BlendMode::Exclusion => |b, s| b + s - 2 * div_max(b * s),
        BlendMode::Subtract => |b, s| b.saturating_sub(s),
        BlendMode::Divide => |b, s| match s {
            0 if b == 0 => 0,
            0 => MAX,
            _ => ((b * MAX + s / 2) / s).min(MAX),
        },
        _ => return None,
    })
}

fn multiply(b: Wide, s: Wide) -> Wide {
    div_max(b * s)
}

fn screen(b: Wide, s: Wide) -> Wide {
    b + s - div_max(b * s)
}

fn hard_light(b: Wide, s: Wide) -> Wide {
    if s <= HALF {
        multiply(b, 2 * s)
    } else {
        screen(b, 2 * s - MAX)
    }
}

fn color_dodge(b: Wide, s: Wide) -> Wide {
    if b == 0 {
        0
    } else if s >= MAX {
        MAX
    } else {
        ((b * MAX + (MAX - s) / 2) / (MAX - s)).min(MAX)
    }
}

fn color_burn(b: Wide, s: Wide) -> Wide {
    if b >= MAX {
        MAX
    } else if s == 0 {
        0
    } else {
        MAX - (((MAX - b) * MAX + s / 2) / s).min(MAX)
    }
}

fn soft_light(b: Wide, s: Wide) -> Wide {
    let max = MAX as Signed;
    let half = HALF as Signed;
    let b = b as Signed;
    let s = s as Signed;
    let result = if s <= half {
        b - ((max - 2 * s) * b * (max - b) + max * max / 2) / (max * max)
    } else {
        let d = if b <= max / 4 {
            (((16 * b - 12 * max) * b / max + 4 * max) * b + half) / max
        } else {
            ((b * max) as Wide).isqrt() as Signed
        };
        b + ((2 * s - max) * (d - b) + half) / max
    };
    result.clamp(0, max) as Wide
}

pub(crate) fn blend(
    mode: BlendMode,
    below: Pixel,
    above: Pixel,
    opacity: u8,
    clip: bool,
    position: (i32, i32),
) -> Pixel {
    match mode {
        BlendMode::Normal if !clip => normal(below, above, opacity),
        BlendMode::Normal => composite(below, above, opacity, true, |_, source| source),
        BlendMode::Dissolve => {
            let alpha = scale(above.a, opacity) as Wide;
            if alpha == 0 || (dissolve_noise(position) % MAX as u32) as Wide >= alpha {
                return below;
            }
            let solid = Pixel { a: OPAQUE, ..above };
            if clip {
                composite(below, solid, 255, true, |_, source| source)
            } else {
                normal(below, solid, 255)
            }
        }
        _ => match channel(mode) {
            Some(channel) => composite(below, above, opacity, clip, |backdrop, source| {
                [
                    channel(backdrop[0], source[0]),
                    channel(backdrop[1], source[1]),
                    channel(backdrop[2], source[2]),
                ]
            }),
            None => composite(below, above, opacity, clip, |backdrop, source| {
                non_separable(mode, backdrop, source)
            }),
        },
    }
}

pub(crate) fn blend_buffer(
    mode: BlendMode,
    below: Pixel,
    above: Pixel,
    opacity: u8,
    clip: bool,
    position: (i32, i32),
) -> Pixel {
    if mode == BlendMode::Normal && !clip {
        return blend_premultiplied(below, above, opacity);
    }
    blend(mode, below, unpremultiply(above), opacity, clip, position)
}

pub(crate) fn unpremultiply(pixel: Pixel) -> Pixel {
    let alpha = pixel.a as Wide;
    if alpha == 0 {
        return Pixel { b: 0, g: 0, r: 0, a: 0 };
    }
    let channel = |value: Channel| ((value as Wide * MAX + alpha / 2) / alpha).min(MAX) as Channel;
    Pixel {
        b: channel(pixel.b),
        g: channel(pixel.g),
        r: channel(pixel.r),
        a: pixel.a,
    }
}

pub(crate) fn premultiply(pixel: Pixel) -> Pixel {
    if pixel.a == OPAQUE {
        return pixel;
    }
    let channel = |value: Channel| div_max(value as Wide * pixel.a as Wide) as Channel;
    Pixel {
        b: channel(pixel.b),
        g: channel(pixel.g),
        r: channel(pixel.r),
        a: pixel.a,
    }
}

fn composite(
    below: Pixel,
    above: Pixel,
    opacity: u8,
    clip: bool,
    mix: impl Fn([Wide; 3], [Wide; 3]) -> [Wide; 3],
) -> Pixel {
    let alpha = scale(above.a, opacity) as Wide;
    if alpha == 0 {
        return below;
    }
    let backdrop_alpha = below.a as Wide;
    let straight = |premultiplied: Channel| match backdrop_alpha {
        0 => 0,
        _ => ((premultiplied as Wide * MAX + backdrop_alpha / 2) / backdrop_alpha).min(MAX),
    };
    let backdrop = [straight(below.b), straight(below.g), straight(below.r)];
    let source = [above.b as Wide, above.g as Wide, above.r as Wide];
    let mixed = mix(backdrop, source);
    let uncovered = if clip { 0 } else { MAX - backdrop_alpha };
    let channel = |index: usize, premultiplied: Channel| {
        let value = alpha * source[index] * uncovered
            + premultiplied as Wide * (MAX - alpha) * MAX
            + alpha * backdrop_alpha * mixed[index];
        ((value + MAX * MAX / 2) / (MAX * MAX)).min(MAX) as Channel
    };
    Pixel {
        b: channel(0, below.b),
        g: channel(1, below.g),
        r: channel(2, below.r),
        a: if clip {
            below.a
        } else {
            (alpha + div_max(backdrop_alpha * (MAX - alpha))) as Channel
        },
    }
}

fn non_separable(mode: BlendMode, backdrop: [Wide; 3], source: [Wide; 3]) -> [Wide; 3] {
    let backdrop = backdrop.map(|value| value as Signed);
    let source = source.map(|value| value as Signed);
    let result = match mode {
        BlendMode::DarkerColor => {
            if source.iter().sum::<Signed>() < backdrop.iter().sum::<Signed>() {
                source
            } else {
                backdrop
            }
        }
        BlendMode::LighterColor => {
            if source.iter().sum::<Signed>() > backdrop.iter().sum::<Signed>() {
                source
            } else {
                backdrop
            }
        }
        BlendMode::Hue => set_luminosity(
            set_saturation(source, saturation(backdrop)),
            luminosity(backdrop),
        ),
        BlendMode::Saturation => set_luminosity(
            set_saturation(backdrop, saturation(source)),
            luminosity(backdrop),
        ),
        BlendMode::Color => set_luminosity(source, luminosity(backdrop)),
        BlendMode::Luminosity => set_luminosity(backdrop, luminosity(source)),
        _ => source,
    };
    result.map(|value| value.clamp(0, MAX as Signed) as Wide)
}

fn luminosity([b, g, r]: [Signed; 3]) -> Signed {
    (77 * r + 151 * g + 28 * b + 128) >> 8
}

fn saturation(color: [Signed; 3]) -> Signed {
    color.iter().max().copied().unwrap_or(0) - color.iter().min().copied().unwrap_or(0)
}

fn set_luminosity(color: [Signed; 3], target: Signed) -> [Signed; 3] {
    let delta = target - luminosity(color);
    let mut color = color.map(|value| value + delta);
    let lum = luminosity(color) as i64;
    let scale = |value: Signed, numerator: i64, denominator: i64| {
        (lum + divide_rounded((value as i64 - lum) * numerator, denominator)) as Signed
    };
    let min = color.iter().min().copied().unwrap_or(0) as i64;
    if min < 0 && lum > min {
        color = color.map(|value| scale(value, lum, lum - min));
    }
    let max = color.iter().max().copied().unwrap_or(0) as i64;
    if max > MAX as i64 && max > lum {
        color = color.map(|value| scale(value, MAX as i64 - lum, max - lum));
    }
    color
}

fn set_saturation(color: [Signed; 3], target: Signed) -> [Signed; 3] {
    let mut order = [0usize, 1, 2];
    order.sort_by_key(|index| color[*index]);
    let [low, middle, high] = order;
    let range = (color[high] - color[low]) as i64;
    let mut result = [0; 3];
    if range > 0 {
        result[middle] =
            divide_rounded((color[middle] - color[low]) as i64 * target as i64, range) as Signed;
        result[high] = target;
    }
    result
}

fn normal(below: Pixel, above: Pixel, opacity: u8) -> Pixel {
    let alpha = scale(above.a, opacity) as Wide;
    if alpha == 0 {
        return below;
    }
    if alpha == MAX {
        return Pixel { a: OPAQUE, ..above };
    }
    let inverse = MAX - alpha;
    let channel = |b: Channel, a: Channel| (div_max(a as Wide * alpha) + div_max(b as Wide * inverse)) as Channel;
    Pixel {
        b: channel(below.b, above.b),
        g: channel(below.g, above.g),
        r: channel(below.r, above.r),
        a: (alpha + div_max(below.a as Wide * inverse)) as Channel,
    }
}

pub(crate) fn blend_premultiplied(below: Pixel, above: Pixel, opacity: u8) -> Pixel {
    let alpha = scale(above.a, opacity) as Wide;
    if alpha == 0 {
        return below;
    }
    let inverse = MAX - alpha;
    let channel = |b: Channel, a: Channel| (scale(a, opacity) as Wide + div_max(b as Wide * inverse)) as Channel;
    Pixel {
        b: channel(below.b, above.b),
        g: channel(below.g, above.g),
        r: channel(below.r, above.r),
        a: (alpha + div_max(below.a as Wide * inverse)) as Channel,
    }
}

pub(crate) fn over_straight(below: Pixel, above: Pixel) -> Pixel {
    let alpha = above.a as Wide;
    if alpha == 0 {
        return below;
    }
    let below_alpha = div_max(below.a as Wide * (MAX - alpha));
    let total = alpha + below_alpha;
    let channel = |b: Channel, a: Channel| ((a as Wide * alpha + b as Wide * below_alpha + total / 2) / total) as Channel;
    Pixel {
        b: channel(below.b, above.b),
        g: channel(below.g, above.g),
        r: channel(below.r, above.r),
        a: total as Channel,
    }
}

pub(crate) fn mix(below: Pixel, above: Pixel, amount: u8) -> Pixel {
    let amount = amount as Wide;
    let channel = |b: Channel, a: Channel| ((a as Wide * amount + b as Wide * (255 - amount) + 127) / 255) as Channel;
    Pixel {
        b: channel(below.b, above.b),
        g: channel(below.g, above.g),
        r: channel(below.r, above.r),
        a: channel(below.a, above.a),
    }
}

pub(crate) fn average(quad: [Pixel; 4]) -> Pixel {
    let channel = |pick: fn(&Pixel) -> Channel| {
        ((quad.iter().map(|pixel| pick(pixel) as Wide).sum::<Wide>() + 2) / 4) as Channel
    };
    Pixel {
        b: channel(|pixel| pixel.b),
        g: channel(|pixel| pixel.g),
        r: channel(|pixel| pixel.r),
        a: channel(|pixel| pixel.a),
    }
}

pub(crate) fn mask(pixel: Pixel, value: u8) -> Pixel {
    Pixel {
        b: scale(pixel.b, value),
        g: scale(pixel.g, value),
        r: scale(pixel.r, value),
        a: scale(pixel.a, value),
    }
}

pub(crate) fn paint(below: Pixel, color: crate::pixel::Bgra8, coverage: u16, opacity: u8) -> Pixel {
    let unit = (MAX / 255) as u64;
    let scale = 65535u64 * 255;
    let alpha = (coverage as u64 * color.a as u64 * opacity as u64 * unit + scale / 2) / scale;
    let widen = |value: u8| (value as u64 * unit) as Channel;
    over_straight(
        below,
        Pixel {
            b: widen(color.b),
            g: widen(color.g),
            r: widen(color.r),
            a: alpha as Channel,
        },
    )
}

pub(crate) fn erase(below: Pixel, coverage: u16, opacity: u8) -> Pixel {
    let scale = 65535u64 * 255;
    let removed = (below.a as u64 * coverage as u64 * opacity as u64 + scale / 2) / scale;
    let alpha = below.a - removed as Channel;
    if alpha == 0 {
        Pixel { b: 0, g: 0, r: 0, a: 0 }
    } else {
        Pixel { a: alpha, ..below }
    }
}
