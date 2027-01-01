use crate::pixel::Bgra8;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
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

impl BlendMode {
    pub const ALL: [BlendMode; 27] = [
        BlendMode::Normal,
        BlendMode::Dissolve,
        BlendMode::Darken,
        BlendMode::Multiply,
        BlendMode::ColorBurn,
        BlendMode::LinearBurn,
        BlendMode::DarkerColor,
        BlendMode::Lighten,
        BlendMode::Screen,
        BlendMode::ColorDodge,
        BlendMode::LinearDodge,
        BlendMode::LighterColor,
        BlendMode::Overlay,
        BlendMode::SoftLight,
        BlendMode::HardLight,
        BlendMode::VividLight,
        BlendMode::LinearLight,
        BlendMode::PinLight,
        BlendMode::HardMix,
        BlendMode::Difference,
        BlendMode::Exclusion,
        BlendMode::Subtract,
        BlendMode::Divide,
        BlendMode::Hue,
        BlendMode::Saturation,
        BlendMode::Color,
        BlendMode::Luminosity,
    ];

    pub fn is_composited(self) -> bool {
        true
    }
}

pub(crate) fn multiply_opacity(a: u8, b: u8) -> u8 {
    eight::scale(a, b)
}

fn dissolve_noise((x, y): (i32, i32)) -> u32 {
    let mut hash = (x as u32).wrapping_mul(0x9E37_79B1) ^ (y as u32).wrapping_mul(0x85EB_CA77);
    hash ^= hash >> 15;
    hash = hash.wrapping_mul(0x2C1B_3C6D);
    hash ^= hash >> 12;
    hash = hash.wrapping_mul(0x297A_2D39);
    hash ^= hash >> 15;
    hash
}

fn divide_rounded(numerator: i64, denominator: i64) -> i64 {
    (2 * numerator + denominator).div_euclid(2 * denominator)
}

pub(crate) mod eight {
    use super::{BlendMode, divide_rounded, dissolve_noise};

    type Pixel = crate::pixel::Bgra8;
    type Channel = u8;
    type Wide = u32;
    type Signed = i32;
    const MAX: Wide = 255;
    const HALF: Wide = MAX / 2;

    include!("blend/math.rs");
}

pub(crate) mod sixteen {
    use super::{BlendMode, divide_rounded, dissolve_noise};

    type Pixel = crate::pixel::Bgra16;
    type Channel = u16;
    type Wide = u64;
    type Signed = i64;
    const MAX: Wide = 65535;
    const HALF: Wide = MAX / 2;

    include!("blend/math.rs");
}

pub fn blend(mode: BlendMode, below: Bgra8, above: Bgra8, opacity: u8, clip: bool, position: (i32, i32)) -> Bgra8 {
    eight::blend(mode, below, above, opacity, clip, position)
}
