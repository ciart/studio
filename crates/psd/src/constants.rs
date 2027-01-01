#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Version {
    Psd,
    Psb,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorMode {
    Bitmap,
    Grayscale,
    Indexed,
    Rgb,
    Cmyk,
    Multichannel,
    Duotone,
    Lab,
}

impl ColorMode {
    pub fn from_value(value: u16) -> Option<Self> {
        Some(match value {
            0 => Self::Bitmap,
            1 => Self::Grayscale,
            2 => Self::Indexed,
            3 => Self::Rgb,
            4 => Self::Cmyk,
            7 => Self::Multichannel,
            8 => Self::Duotone,
            9 => Self::Lab,
            _ => return None,
        })
    }

    pub fn expected_channels(self) -> Option<u16> {
        match self {
            Self::Bitmap | Self::Grayscale | Self::Indexed | Self::Duotone => Some(1),
            Self::Rgb | Self::Lab => Some(3),
            Self::Cmyk => Some(4),
            Self::Multichannel => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Compression {
    Raw,
    Rle,
    Zip,
    ZipWithPrediction,
}

impl Compression {
    pub fn from_value(value: u16) -> Option<Self> {
        Some(match value {
            0 => Self::Raw,
            1 => Self::Rle,
            2 => Self::Zip,
            3 => Self::ZipWithPrediction,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ChannelId {
    Color(u16),
    TransparencyMask,
    UserLayerMask,
    RealUserLayerMask,
}

impl ChannelId {
    pub fn from_value(value: i16) -> Option<Self> {
        Some(match value {
            -1 => Self::TransparencyMask,
            -2 => Self::UserLayerMask,
            -3 => Self::RealUserLayerMask,
            0.. => Self::Color(value as u16),
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SectionDivider {
    Other,
    OpenFolder,
    ClosedFolder,
    BoundingSectionDivider,
}

impl SectionDivider {
    pub fn from_value(value: u32) -> Self {
        match value {
            1 => Self::OpenFolder,
            2 => Self::ClosedFolder,
            3 => Self::BoundingSectionDivider,
            _ => Self::Other,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlendMode {
    PassThrough,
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
    pub fn from_key(key: &[u8; 4]) -> Option<Self> {
        Some(match key {
            b"pass" => Self::PassThrough,
            b"norm" => Self::Normal,
            b"diss" => Self::Dissolve,
            b"dark" => Self::Darken,
            b"mul " => Self::Multiply,
            b"idiv" => Self::ColorBurn,
            b"lbrn" => Self::LinearBurn,
            b"dkCl" => Self::DarkerColor,
            b"lite" => Self::Lighten,
            b"scrn" => Self::Screen,
            b"div " => Self::ColorDodge,
            b"lddg" => Self::LinearDodge,
            b"lgCl" => Self::LighterColor,
            b"over" => Self::Overlay,
            b"sLit" => Self::SoftLight,
            b"hLit" => Self::HardLight,
            b"vLit" => Self::VividLight,
            b"lLit" => Self::LinearLight,
            b"pLit" => Self::PinLight,
            b"hMix" => Self::HardMix,
            b"diff" => Self::Difference,
            b"smud" => Self::Exclusion,
            b"fsub" => Self::Subtract,
            b"fdiv" => Self::Divide,
            b"hue " => Self::Hue,
            b"sat " => Self::Saturation,
            b"colr" => Self::Color,
            b"lum " => Self::Luminosity,
            _ => return None,
        })
    }
}

pub mod tag {
    pub type Tag = [u8; 4];

    pub const UNICODE_LAYER_NAME: Tag = *b"luni";
    pub const SECTION_DIVIDER_SETTING: Tag = *b"lsct";
    pub const NESTED_SECTION_DIVIDER_SETTING: Tag = *b"lsdk";
    pub const BLEND_FILL_OPACITY: Tag = *b"iOpa";
    pub const LAYER_ID: Tag = *b"lyid";
    pub const PROTECTED_SETTING: Tag = *b"lspf";
    pub const BLEND_CLIPPING_ELEMENTS: Tag = *b"clbl";
    pub const BLEND_INTERIOR_ELEMENTS: Tag = *b"infx";
    pub const KNOCKOUT_SETTING: Tag = *b"knko";
    pub const TRANSPARENCY_SHAPES_LAYER: Tag = *b"tsly";
    pub const ARTBOARD_DATA1: Tag = *b"artb";
    pub const ARTBOARD_DATA3: Tag = *b"abdd";
    pub const LAYER: Tag = *b"Layr";
    pub const LAYER_16: Tag = *b"Lr16";
    pub const LAYER_32: Tag = *b"Lr32";
    pub const USER_MASK: Tag = *b"LMsk";
    pub const SAVING_MERGED_TRANSPARENCY: Tag = *b"Mtrn";
    pub const SAVING_MERGED_TRANSPARENCY16: Tag = *b"Mt16";
    pub const SAVING_MERGED_TRANSPARENCY32: Tag = *b"Mt32";
    pub const ALPHA: Tag = *b"Alph";
    pub const FILTER_MASK: Tag = *b"FMsk";
    pub const LINKED_LAYER2: Tag = *b"lnk2";
    pub const LINKED_LAYER3: Tag = *b"lnk3";
    pub const LINKED_LAYER_EXTERNAL: Tag = *b"lnkE";
    pub const FILTER_EFFECTS1: Tag = *b"FXid";
    pub const FILTER_EFFECTS2: Tag = *b"FEid";
    pub const FILTER_EFFECTS3: Tag = *b"FELS";
    pub const PIXEL_SOURCE_DATA2: Tag = *b"PxSD";
    pub const UNICODE_PATH_NAME: Tag = *b"pths";
    pub const EXPORT_SETTING1: Tag = *b"extd";
    pub const EXPORT_SETTING2: Tag = *b"extn";
    pub const COMPOSITOR_INFO: Tag = *b"cinf";
    pub const ARTBOARD_DATA2: Tag = *b"artd";

    pub const TYPE_TOOL_OBJECT_SETTING: Tag = *b"TySh";
    pub const TYPE_TOOL_INFO: Tag = *b"tySh";
    pub const SMART_OBJECT_LAYER_DATA1: Tag = *b"SoLd";
    pub const SMART_OBJECT_LAYER_DATA2: Tag = *b"SoLE";
    pub const PLACED_LAYER1: Tag = *b"plLd";
    pub const PLACED_LAYER2: Tag = *b"PlLd";
    pub const VECTOR_ORIGINATION_DATA: Tag = *b"vogk";
    pub const VECTOR_MASK_SETTING1: Tag = *b"vmsk";
    pub const VECTOR_MASK_SETTING2: Tag = *b"vsms";
    pub const VECTOR_STROKE_DATA: Tag = *b"vstk";
    pub const VECTOR_STROKE_CONTENT_DATA: Tag = *b"vscg";
    pub const OBJECT_BASED_EFFECTS_LAYER_INFO: Tag = *b"lfx2";
    pub const OBJECT_BASED_EFFECTS_LAYER_INFO_V0: Tag = *b"lmfx";
    pub const OBJECT_BASED_EFFECTS_LAYER_INFO_V1: Tag = *b"lfxs";
    pub const EFFECTS_LAYER: Tag = *b"lrFX";

    pub const SOLID_COLOR_SHEET_SETTING: Tag = *b"SoCo";
    pub const GRADIENT_FILL_SETTING: Tag = *b"GdFl";
    pub const PATTERN_FILL_SETTING: Tag = *b"PtFl";

    pub const ADJUSTMENTS: [Tag; 18] = [
        *b"brit", *b"curv", *b"expA", *b"levl", *b"vibA", *b"hue2", *b"hue ", *b"blnc", *b"blwh",
        *b"phfl", *b"mixr", *b"clrL", *b"nvrt", *b"post", *b"thrs", *b"selc", *b"grdm", *b"CgEd",
    ];

    pub(crate) const BIG_KEYS: [Tag; 21] = [
        USER_MASK,
        LAYER_16,
        LAYER_32,
        LAYER,
        SAVING_MERGED_TRANSPARENCY,
        SAVING_MERGED_TRANSPARENCY16,
        SAVING_MERGED_TRANSPARENCY32,
        ALPHA,
        FILTER_MASK,
        LINKED_LAYER2,
        LINKED_LAYER3,
        LINKED_LAYER_EXTERNAL,
        FILTER_EFFECTS1,
        FILTER_EFFECTS2,
        FILTER_EFFECTS3,
        PIXEL_SOURCE_DATA2,
        UNICODE_PATH_NAME,
        EXPORT_SETTING1,
        EXPORT_SETTING2,
        COMPOSITOR_INFO,
        ARTBOARD_DATA2,
    ];
}
