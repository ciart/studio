use crate::{
    bin_utils::{Error, Reader, Result, invalid},
    descriptor::{Descriptor, Value, descriptor_block},
    tagged_blocks::TaggedBlocks,
};

#[derive(Clone, Debug, PartialEq)]
pub enum AdjustmentData {
    BrightnessContrast(BrightnessContrast),
    Levels(Vec<LevelRecord>),
    Curves(Vec<CurveChannel>),
    Exposure(Exposure),
    Vibrance(Vibrance),
    HueSaturation(HueSaturation),
    BlackAndWhite(BlackAndWhite),
    PhotoFilter(PhotoFilter),
    ChannelMixer(ChannelMixer),
    Invert,
    Posterize(u16),
    Threshold(u16),
    GradientMap(GradientMap),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BrightnessContrast {
    pub brightness: i32,
    pub contrast: i32,
    pub mean: i32,
    pub lab_only: bool,
    pub use_legacy: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LevelRecord {
    pub input_floor: u16,
    pub input_ceiling: u16,
    pub output_floor: u16,
    pub output_ceiling: u16,
    pub gamma: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CurveData {
    Points(Vec<(u16, u16)>),
    Map(Vec<u8>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CurveChannel {
    pub channel: u16,
    pub data: CurveData,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Exposure {
    pub exposure: f32,
    pub offset: f32,
    pub gamma: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Vibrance {
    pub vibrance: i32,
    pub saturation: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HueSaturation {
    pub colorize: bool,
    pub colorization: [i16; 3],
    pub master: [i16; 3],
    pub ranges: [([i16; 4], [i16; 3]); 6],
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BlackAndWhite {
    pub red: i32,
    pub yellow: i32,
    pub green: i32,
    pub cyan: i32,
    pub blue: i32,
    pub magenta: i32,
    pub use_tint: bool,
    pub tint: Option<[f64; 3]>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FilterColor {
    Lab([f64; 3]),
    Space { space: u16, components: [u16; 4] },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PhotoFilter {
    pub color: FilterColor,
    pub density: u32,
    pub luminosity: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChannelMixer {
    pub monochrome: bool,
    pub rows: Vec<[i16; 5]>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ColorStop {
    pub location: u32,
    pub midpoint: u32,
    pub mode: u16,
    pub color: [u16; 4],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TransparencyStop {
    pub location: u32,
    pub midpoint: u32,
    pub opacity: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GradientMap {
    pub version: u16,
    pub is_reversed: bool,
    pub is_dithered: bool,
    pub method: [u8; 4],
    pub name: String,
    pub color_stops: Vec<ColorStop>,
    pub transparency_stops: Vec<TransparencyStop>,
}

pub mod key {
    use crate::constants::tag::Tag;

    pub const BRIGHTNESS_AND_CONTRAST: Tag = *b"brit";
    pub const CONTENT_GENERATOR_EXTRA_DATA: Tag = *b"CgEd";
    pub const LEVELS: Tag = *b"levl";
    pub const CURVES: Tag = *b"curv";
    pub const EXPOSURE: Tag = *b"expA";
    pub const VIBRANCE: Tag = *b"vibA";
    pub const HUE_SATURATION_V4: Tag = *b"hue2";
    pub const HUE_SATURATION: Tag = *b"hue ";
    pub const BLACK_AND_WHITE: Tag = *b"blwh";
    pub const PHOTO_FILTER: Tag = *b"phfl";
    pub const CHANNEL_MIXER: Tag = *b"mixr";
    pub const INVERT: Tag = *b"nvrt";
    pub const POSTERIZE: Tag = *b"post";
    pub const THRESHOLD: Tag = *b"thrs";
    pub const GRADIENT_MAP: Tag = *b"grdm";
}

pub fn adjustment(blocks: &TaggedBlocks) -> Option<Result<AdjustmentData>> {
    if let Some(data) = blocks.get(&key::CONTENT_GENERATOR_EXTRA_DATA) {
        return Some(brightness_contrast_descriptor(data));
    }
    let parsers: [(crate::constants::tag::Tag, fn(&[u8]) -> Result<AdjustmentData>); 14] = [
        (key::BRIGHTNESS_AND_CONTRAST, brightness_contrast),
        (key::LEVELS, levels),
        (key::CURVES, curves),
        (key::EXPOSURE, exposure),
        (key::VIBRANCE, vibrance),
        (key::HUE_SATURATION_V4, hue_saturation),
        (key::HUE_SATURATION, hue_saturation),
        (key::BLACK_AND_WHITE, black_and_white),
        (key::PHOTO_FILTER, photo_filter),
        (key::CHANNEL_MIXER, channel_mixer),
        (key::INVERT, |_| Ok(AdjustmentData::Invert)),
        (key::POSTERIZE, |data| Ok(AdjustmentData::Posterize(Reader::new(data).u16()?))),
        (key::THRESHOLD, |data| Ok(AdjustmentData::Threshold(Reader::new(data).u16()?))),
        (key::GRADIENT_MAP, gradient_map),
    ];
    parsers
        .iter()
        .find_map(|(key, parse)| blocks.get(key).map(|data| parse(data)))
}

fn integer(descriptor: &Descriptor, key: &[u8]) -> Option<i32> {
    match descriptor.get(key)? {
        Value::Integer(value) => Some(*value),
        Value::LargeInteger(value) => i32::try_from(*value).ok(),
        Value::Double(value) => Some(*value as i32),
        Value::UnitFloat { value, .. } => Some(*value as i32),
        _ => None,
    }
}

fn double(descriptor: &Descriptor, key: &[u8]) -> Option<f64> {
    match descriptor.get(key)? {
        Value::Double(value) => Some(*value),
        Value::UnitFloat { value, .. } => Some(*value),
        Value::Integer(value) => Some(*value as f64),
        _ => None,
    }
}

fn boolean(descriptor: &Descriptor, key: &[u8]) -> Option<bool> {
    match descriptor.get(key)? {
        Value::Boolean(value) => Some(*value),
        _ => None,
    }
}

fn brightness_contrast_descriptor(data: &[u8]) -> Result<AdjustmentData> {
    let descriptor = descriptor_block(data)?;
    Ok(AdjustmentData::BrightnessContrast(BrightnessContrast {
        brightness: integer(&descriptor, b"Brgh").unwrap_or(0),
        contrast: integer(&descriptor, b"Cntr").unwrap_or(0),
        mean: integer(&descriptor, b"means").unwrap_or(127),
        lab_only: boolean(&descriptor, b"Lab ").unwrap_or(false),
        use_legacy: boolean(&descriptor, b"useLegacy").unwrap_or(false),
    }))
}

fn brightness_contrast(data: &[u8]) -> Result<AdjustmentData> {
    let mut reader = Reader::new(data);
    let brightness = reader.i16()? as i32;
    let contrast = reader.i16()? as i32;
    let mean = reader.u16()? as i32;
    let lab_only = reader.u8()? != 0;
    Ok(AdjustmentData::BrightnessContrast(BrightnessContrast {
        brightness,
        contrast,
        mean,
        lab_only,
        use_legacy: true,
    }))
}

fn level_record(reader: &mut Reader) -> Result<LevelRecord> {
    Ok(LevelRecord {
        input_floor: reader.u16()?,
        input_ceiling: reader.u16()?,
        output_floor: reader.u16()?,
        output_ceiling: reader.u16()?,
        gamma: reader.u16()?,
    })
}

fn levels(data: &[u8]) -> Result<AdjustmentData> {
    let mut reader = Reader::new(data);
    let version = reader.u16()?;
    if version != 2 {
        return invalid(format!("levels version {version}"));
    }
    let mut records = Vec::with_capacity(29);
    for _ in 0..29 {
        records.push(level_record(&mut reader)?);
    }
    Ok(AdjustmentData::Levels(records))
}

fn curves(data: &[u8]) -> Result<AdjustmentData> {
    let mut reader = Reader::new(data);
    let is_map = reader.u8()? != 0;
    let version = reader.u16()?;
    let count_map = reader.u32()?;
    if version != 1 && version != 4 {
        return invalid(format!("curves version {version}"));
    }
    let ids: Vec<u16> = if version == 1 {
        (0..32).filter(|bit| count_map >> bit & 1 == 1).collect()
    } else {
        (0..count_map.min(32) as u16).collect()
    };
    let mut channels = Vec::with_capacity(ids.len());
    for channel in &ids {
        let data = if is_map {
            CurveData::Map(reader.bytes(256)?.to_vec())
        } else {
            CurveData::Points(points(&mut reader)?)
        };
        channels.push(CurveChannel {
            channel: *channel,
            data,
        });
    }
    if version == 1 && let Ok(extra) = curves_extra(&mut reader, is_map) {
        if !extra.is_empty() {
            return Ok(AdjustmentData::Curves(extra));
        }
    }
    Ok(AdjustmentData::Curves(channels))
}

fn points(reader: &mut Reader) -> Result<Vec<(u16, u16)>> {
    let count = reader.u16()?;
    if !(2..=19).contains(&count) {
        return invalid(format!("curves point count {count}"));
    }
    let mut points = Vec::with_capacity(count as usize);
    for _ in 0..count {
        let output = reader.u16()?;
        let input = reader.u16()?;
        points.push((input, output));
    }
    Ok(points)
}

fn curves_extra(reader: &mut Reader, is_map: bool) -> Result<Vec<CurveChannel>> {
    let signature = reader.array::<4>()?;
    if &signature != b"Crv " {
        return invalid("curves extra signature");
    }
    let _version = reader.u16()?;
    let count = reader.u32()?;
    let mut channels = Vec::new();
    for _ in 0..count.min(32) {
        let channel = reader.u16()?;
        let data = if is_map {
            CurveData::Map(reader.bytes(256)?.to_vec())
        } else {
            CurveData::Points(points(reader)?)
        };
        channels.push(CurveChannel { channel, data });
    }
    Ok(channels)
}

fn f32_value(reader: &mut Reader) -> Result<f32> {
    Ok(f32::from_bits(reader.u32()?))
}

fn exposure(data: &[u8]) -> Result<AdjustmentData> {
    let mut reader = Reader::new(data);
    let _version = reader.u16()?;
    Ok(AdjustmentData::Exposure(Exposure {
        exposure: f32_value(&mut reader)?,
        offset: f32_value(&mut reader)?,
        gamma: f32_value(&mut reader)?,
    }))
}

fn vibrance(data: &[u8]) -> Result<AdjustmentData> {
    let descriptor = descriptor_block(data)?;
    Ok(AdjustmentData::Vibrance(Vibrance {
        vibrance: integer(&descriptor, b"vibrance").unwrap_or(0),
        saturation: integer(&descriptor, b"Strt").unwrap_or(0),
    }))
}

fn triple(reader: &mut Reader) -> Result<[i16; 3]> {
    Ok([reader.i16()?, reader.i16()?, reader.i16()?])
}

fn hue_saturation(data: &[u8]) -> Result<AdjustmentData> {
    let mut reader = Reader::new(data);
    let version = reader.u16()?;
    if version != 2 {
        return invalid(format!("hue/saturation version {version}"));
    }
    let colorize = reader.u8()? != 0;
    reader.skip(1)?;
    let colorization = triple(&mut reader)?;
    let master = triple(&mut reader)?;
    let mut ranges = [([0i16; 4], [0i16; 3]); 6];
    for range in &mut ranges {
        range.0 = [reader.i16()?, reader.i16()?, reader.i16()?, reader.i16()?];
        range.1 = triple(&mut reader)?;
    }
    Ok(AdjustmentData::HueSaturation(HueSaturation {
        colorize,
        colorization,
        master,
        ranges,
    }))
}

fn black_and_white(data: &[u8]) -> Result<AdjustmentData> {
    let descriptor = descriptor_block(data)?;
    let tint = match descriptor.get(b"tintColor") {
        Some(Value::Descriptor(color)) => Some([
            double(color, b"Rd  ").unwrap_or(0.),
            double(color, b"Grn ").unwrap_or(0.),
            double(color, b"Bl  ").unwrap_or(0.),
        ]),
        _ => None,
    };
    Ok(AdjustmentData::BlackAndWhite(BlackAndWhite {
        red: integer(&descriptor, b"Rd  ").unwrap_or(40),
        yellow: integer(&descriptor, b"Yllw").unwrap_or(60),
        green: integer(&descriptor, b"Grn ").unwrap_or(40),
        cyan: integer(&descriptor, b"Cyn ").unwrap_or(60),
        blue: integer(&descriptor, b"Bl  ").unwrap_or(20),
        magenta: integer(&descriptor, b"Mgnt").unwrap_or(80),
        use_tint: boolean(&descriptor, b"useTint").unwrap_or(false),
        tint,
    }))
}

fn photo_filter(data: &[u8]) -> Result<AdjustmentData> {
    let mut reader = Reader::new(data);
    let version = reader.u16()?;
    let color = match version {
        3 => FilterColor::Lab([
            reader.i32()? as f64 / 100.,
            reader.i32()? as f64 / 100.,
            reader.i32()? as f64 / 100.,
        ]),
        2 => FilterColor::Space {
            space: reader.u16()?,
            components: [reader.u16()?, reader.u16()?, reader.u16()?, reader.u16()?],
        },
        _ => return invalid(format!("photo filter version {version}")),
    };
    let density = reader.u32()?;
    let luminosity = reader.u8()? != 0;
    Ok(AdjustmentData::PhotoFilter(PhotoFilter {
        color,
        density,
        luminosity,
    }))
}

fn channel_mixer(data: &[u8]) -> Result<AdjustmentData> {
    let mut reader = Reader::new(data);
    let version = reader.u16()?;
    if version != 1 {
        return invalid(format!("channel mixer version {version}"));
    }
    let monochrome = reader.u16()? != 0;
    let mut rows = Vec::new();
    while rows.len() < 4 && reader.remaining() >= 10 {
        rows.push([reader.i16()?, reader.i16()?, reader.i16()?, reader.i16()?, reader.i16()?]);
    }
    if rows.is_empty() {
        return Err(Error::Truncated);
    }
    Ok(AdjustmentData::ChannelMixer(ChannelMixer { monochrome, rows }))
}

fn gradient_map(data: &[u8]) -> Result<AdjustmentData> {
    let mut reader = Reader::new(data);
    let version = reader.u16()?;
    if version != 1 && version != 3 {
        return invalid(format!("gradient map version {version}"));
    }
    let is_reversed = reader.u8()? != 0;
    let is_dithered = reader.u8()? != 0;
    let method = if version == 3 { reader.array::<4>()? } else { *b"Gcls" };
    let name = reader.unicode_string()?;
    let count = reader.u16()?;
    let mut color_stops = Vec::with_capacity(count as usize);
    for _ in 0..count {
        let location = reader.u32()?;
        let midpoint = reader.u32()?;
        let mode = reader.u16()?;
        let color = [reader.u16()?, reader.u16()?, reader.u16()?, reader.u16()?];
        reader.skip(2)?;
        color_stops.push(ColorStop {
            location,
            midpoint,
            mode,
            color,
        });
    }
    let count = reader.u16()?;
    let mut transparency_stops = Vec::with_capacity(count as usize);
    for _ in 0..count {
        transparency_stops.push(TransparencyStop {
            location: reader.u32()?,
            midpoint: reader.u32()?,
            opacity: reader.u16()?,
        });
    }
    Ok(AdjustmentData::GradientMap(GradientMap {
        version,
        is_reversed,
        is_dithered,
        method,
        name,
        color_stops,
        transparency_stops,
    }))
}
