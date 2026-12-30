use crate::pixel::Bgra8;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum BlendMode {
    #[default]
    Normal,
    Dissolve,
    Darken,
    Multiply,
    ColorBurn,
    LinearBurn,
    DarkerColor,
    Lighten,
    Screen,
    ColorDodge,
    LinearDodge,
    LighterColor,
    Overlay,
    SoftLight,
    HardLight,
    VividLight,
    LinearLight,
    PinLight,
    HardMix,
    Difference,
    Exclusion,
    Subtract,
    Divide,
    Hue,
    Saturation,
    Color,
    Luminosity,
}

fn div255(value: u32) -> u32 {
    (value + 127) / 255
}

pub(crate) fn multiply_opacity(a: u8, b: u8) -> u8 {
    div255(a as u32 * b as u32) as u8
}

pub fn blend(mode: BlendMode, below: Bgra8, above: Bgra8, opacity: u8) -> Bgra8 {
    match mode {
        BlendMode::Normal => normal(below, above, opacity),
        _ => normal(below, above, opacity),
    }
}

fn normal(below: Bgra8, above: Bgra8, opacity: u8) -> Bgra8 {
    let alpha = div255(above.a as u32 * opacity as u32);
    if alpha == 0 {
        return below;
    }
    let inverse = 255 - alpha;
    let channel = |b: u8, a: u8| (div255(a as u32 * alpha) + div255(b as u32 * inverse)) as u8;
    Bgra8 {
        b: channel(below.b, above.b),
        g: channel(below.g, above.g),
        r: channel(below.r, above.r),
        a: (alpha + div255(below.a as u32 * inverse)) as u8,
    }
}

pub(crate) fn blend_premultiplied(below: Bgra8, above: Bgra8, opacity: u8) -> Bgra8 {
    let alpha = div255(above.a as u32 * opacity as u32);
    if alpha == 0 {
        return below;
    }
    let inverse = 255 - alpha;
    let channel = |b: u8, a: u8| (div255(a as u32 * opacity as u32) + div255(b as u32 * inverse)) as u8;
    Bgra8 {
        b: channel(below.b, above.b),
        g: channel(below.g, above.g),
        r: channel(below.r, above.r),
        a: (alpha + div255(below.a as u32 * inverse)) as u8,
    }
}

pub(crate) fn over_straight(below: Bgra8, above: Bgra8) -> Bgra8 {
    let alpha = above.a as u32;
    if alpha == 0 {
        return below;
    }
    let below_alpha = div255(below.a as u32 * (255 - alpha));
    let total = alpha + below_alpha;
    let channel = |b: u8, a: u8| ((a as u32 * alpha + b as u32 * below_alpha + total / 2) / total) as u8;
    Bgra8 {
        b: channel(below.b, above.b),
        g: channel(below.g, above.g),
        r: channel(below.r, above.r),
        a: total as u8,
    }
}
