use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

mod spline;
mod table;

pub use table::{AdjustmentTable, ColorMemo};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Adjustment {
    Levels(Levels),
    Curves(Curves),
    Exposure(Exposure),
    HueSaturation(HueSaturation),
    Invert,
    Posterize(Posterize),
    Threshold(Threshold),
    BrightnessContrast(BrightnessContrast),
    BlackAndWhite(BlackAndWhite),
    ChannelMixer(ChannelMixer),
    GradientMap(GradientMap),
    PhotoFilter(PhotoFilter),
    Vibrance(Vibrance),
}

impl Adjustment {
    pub fn defaults() -> [Adjustment; 13] {
        [
            Adjustment::BrightnessContrast(BrightnessContrast::default()),
            Adjustment::Levels(Levels::default()),
            Adjustment::Curves(Curves::default()),
            Adjustment::Exposure(Exposure::default()),
            Adjustment::Vibrance(Vibrance::default()),
            Adjustment::HueSaturation(HueSaturation::default()),
            Adjustment::BlackAndWhite(BlackAndWhite::default()),
            Adjustment::PhotoFilter(PhotoFilter::default()),
            Adjustment::ChannelMixer(ChannelMixer::default()),
            Adjustment::Invert,
            Adjustment::Posterize(Posterize::default()),
            Adjustment::Threshold(Threshold::default()),
            Adjustment::GradientMap(GradientMap::default()),
        ]
    }

    pub fn name(&self) -> &'static str {
        match self {
            Adjustment::Levels(_) => "Levels",
            Adjustment::Curves(_) => "Curves",
            Adjustment::Exposure(_) => "Exposure",
            Adjustment::HueSaturation(_) => "Hue/Saturation",
            Adjustment::Invert => "Invert",
            Adjustment::Posterize(_) => "Posterize",
            Adjustment::Threshold(_) => "Threshold",
            Adjustment::BrightnessContrast(_) => "Brightness/Contrast",
            Adjustment::BlackAndWhite(_) => "Black & White",
            Adjustment::ChannelMixer(_) => "Channel Mixer",
            Adjustment::GradientMap(_) => "Gradient Map",
            Adjustment::PhotoFilter(_) => "Photo Filter",
            Adjustment::Vibrance(_) => "Vibrance",
        }
    }

    pub fn is_same_type(&self, other: &Adjustment) -> bool {
        std::mem::discriminant(self) == std::mem::discriminant(other)
    }

    pub fn table(&self) -> AdjustmentTable {
        AdjustmentTable::new(self)
    }
}

pub struct AdjustmentLayer {
    settings: Adjustment,
    table: OnceLock<AdjustmentTable>,
}

impl AdjustmentLayer {
    pub fn new(settings: Adjustment) -> Self {
        Self {
            settings,
            table: OnceLock::new(),
        }
    }

    pub fn settings(&self) -> &Adjustment {
        &self.settings
    }

    pub fn table(&self) -> &AdjustmentTable {
        self.table.get_or_init(|| self.settings.table())
    }
}

impl Clone for AdjustmentLayer {
    fn clone(&self) -> Self {
        Self::new(self.settings.clone())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LevelsChannel {
    pub input_black: u8,
    pub input_white: u8,
    pub output_black: u8,
    pub output_white: u8,
    pub gamma: u16,
}

impl Default for LevelsChannel {
    fn default() -> Self {
        Self {
            input_black: 0,
            input_white: 255,
            output_black: 0,
            output_white: 255,
            gamma: 100,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Levels {
    pub master: LevelsChannel,
    pub red: LevelsChannel,
    pub green: LevelsChannel,
    pub blue: LevelsChannel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CurvePoint {
    pub input: u8,
    pub output: u8,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Curves {
    pub master: Vec<CurvePoint>,
    pub red: Vec<CurvePoint>,
    pub green: Vec<CurvePoint>,
    pub blue: Vec<CurvePoint>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Exposure {
    pub exposure: f32,
    pub offset: f32,
    pub gamma: f32,
}

impl Default for Exposure {
    fn default() -> Self {
        Self {
            exposure: 0.,
            offset: 0.,
            gamma: 1.,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HueShift {
    pub hue: i16,
    pub saturation: i16,
    pub lightness: i16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HueRange {
    pub band: [i16; 4],
    pub shift: HueShift,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HueSaturation {
    pub colorize: bool,
    pub colorization: HueShift,
    pub master: HueShift,
    pub ranges: Vec<HueRange>,
}

impl HueSaturation {
    pub const BANDS: [[i16; 4]; 6] = [
        [315, 345, 15, 45],
        [15, 45, 75, 105],
        [75, 105, 135, 165],
        [135, 165, 195, 225],
        [195, 225, 255, 285],
        [255, 285, 315, 345],
    ];
}

impl Default for HueSaturation {
    fn default() -> Self {
        Self {
            colorize: false,
            colorization: HueShift {
                hue: 0,
                saturation: 25,
                lightness: 0,
            },
            master: HueShift::default(),
            ranges: Self::BANDS
                .iter()
                .map(|band| HueRange {
                    band: *band,
                    shift: HueShift::default(),
                })
                .collect(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Posterize {
    pub levels: u8,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sixteen_bit: bool,
}

impl Default for Posterize {
    fn default() -> Self {
        Self {
            levels: 4,
            sixteen_bit: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Threshold {
    pub level: u8,
}

impl Default for Threshold {
    fn default() -> Self {
        Self { level: 128 }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrightnessContrast {
    pub brightness: i16,
    pub contrast: i16,
    pub legacy: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlackAndWhite {
    pub red: i16,
    pub yellow: i16,
    pub green: i16,
    pub cyan: i16,
    pub blue: i16,
    pub magenta: i16,
    pub tint: Option<[u8; 3]>,
}

impl Default for BlackAndWhite {
    fn default() -> Self {
        Self {
            red: 40,
            yellow: 60,
            green: 40,
            cyan: 60,
            blue: 20,
            magenta: 80,
            tint: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelMixer {
    pub monochrome: bool,
    pub red: [i16; 4],
    pub green: [i16; 4],
    pub blue: [i16; 4],
}

impl Default for ChannelMixer {
    fn default() -> Self {
        Self {
            monochrome: false,
            red: [100, 0, 0, 0],
            green: [0, 100, 0, 0],
            blue: [0, 0, 100, 0],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GradientStop {
    pub location: u16,
    pub midpoint: u8,
    pub color: [u8; 3],
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GradientMap {
    pub stops: Vec<GradientStop>,
    pub reversed: bool,
}

impl GradientMap {
    pub const LOCATION_MAX: u16 = 4096;
}

impl Default for GradientMap {
    fn default() -> Self {
        Self {
            stops: vec![
                GradientStop {
                    location: 0,
                    midpoint: 50,
                    color: [0, 0, 0],
                },
                GradientStop {
                    location: Self::LOCATION_MAX,
                    midpoint: 50,
                    color: [255, 255, 255],
                },
            ],
            reversed: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhotoFilter {
    pub color: [u8; 3],
    pub density: u8,
    pub preserve_luminosity: bool,
}

impl Default for PhotoFilter {
    fn default() -> Self {
        Self {
            color: [236, 138, 0],
            density: 25,
            preserve_luminosity: true,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Vibrance {
    pub vibrance: i16,
    pub saturation: i16,
}
