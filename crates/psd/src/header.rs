use crate::{
    bin_utils::{Reader, Result, invalid},
    constants::{ColorMode, Version},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileHeader {
    pub version: Version,
    pub channels: u16,
    pub height: u32,
    pub width: u32,
    pub depth: u16,
    pub color_mode: ColorMode,
}

impl FileHeader {
    pub(crate) fn read(reader: &mut Reader) -> Result<Self> {
        if reader.bytes(4)? != b"8BPS" {
            return invalid("This is not a PSD or PSB file");
        }
        let version = match reader.u16()? {
            1 => Version::Psd,
            2 => Version::Psb,
            other => return invalid(format!("version {other}")),
        };
        reader.skip(6)?;
        let channels = reader.u16()?;
        let height = reader.u32()?;
        let width = reader.u32()?;
        let depth = reader.u16()?;
        let mode = reader.u16()?;
        if !(1..=56).contains(&channels) {
            return invalid(format!("channels {channels}"));
        }
        if !(1..=300_000).contains(&height) || !(1..=300_000).contains(&width) {
            return invalid(format!("size {width}x{height}"));
        }
        if !matches!(depth, 1 | 8 | 16 | 32) {
            return invalid(format!("depth {depth}"));
        }
        let Some(color_mode) = ColorMode::from_value(mode) else {
            return invalid(format!("color mode {mode}"));
        };
        Ok(Self {
            version,
            channels,
            height,
            width,
            depth,
            color_mode,
        })
    }
}
