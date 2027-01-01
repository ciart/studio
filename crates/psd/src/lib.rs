pub mod adjustments;
mod bin_utils;
pub mod compression;
pub mod constants;
pub mod descriptor;
pub mod header;
pub mod image_data;
pub mod image_resources;
pub mod layer_and_mask;
pub mod tagged_blocks;
pub mod vector;

pub use bin_utils::{Error, Result};

use bin_utils::Reader;
use constants::tag;
use header::FileHeader;
use image_data::ImageData;
use image_resources::ImageResources;
use layer_and_mask::{LayerAndMaskInformation, LayerInfo};

#[derive(Clone, Debug)]
pub struct Psd<'a> {
    pub header: FileHeader,
    pub color_mode_data: &'a [u8],
    pub image_resources: ImageResources<'a>,
    pub layer_and_mask_information: LayerAndMaskInformation<'a>,
    pub image_data: Option<ImageData<'a>>,
}

impl<'a> Psd<'a> {
    pub fn read(data: &'a [u8]) -> Result<Self> {
        let mut reader = Reader::new(data);
        let header = FileHeader::read(&mut reader)?;
        let length = reader.u32()? as usize;
        let color_mode_data = reader.bytes(length)?;
        let image_resources = ImageResources::read(&mut reader)?;
        let layer_and_mask_information =
            LayerAndMaskInformation::read(&mut reader, header.version)?;
        let image_data = ImageData::read(&mut reader)?;
        Ok(Self {
            header,
            color_mode_data,
            image_resources,
            layer_and_mask_information,
            image_data,
        })
    }

    pub fn layer_info(&self) -> Option<&LayerInfo<'a>> {
        self.layer_and_mask_information.layer_info.as_ref()
    }

    pub fn icc_profile(&self) -> Option<&'a [u8]> {
        self.image_resources.get(image_resources::ICC_PROFILE)
    }

    pub fn transparency_color_index(&self) -> Option<u8> {
        let data = self
            .image_resources
            .get(image_resources::TRANSPARENCY_INDEX)?;
        let index = u16::from_be_bytes(data.get(..2)?.try_into().ok()?);
        u8::try_from(index).ok()
    }

    pub fn resolution(&self) -> Option<f64> {
        let data = self.image_resources.get(image_resources::RESOLUTION_INFO)?;
        let fixed = u32::from_be_bytes(data.get(..4)?.try_into().ok()?);
        Some(fixed as f64 / 65536.).filter(|ppi| *ppi > 0.)
    }

    pub fn transparency_index(&self) -> Option<usize> {
        let expected = self.header.color_mode.expected_channels()?;
        if self.header.channels <= expected {
            return None;
        }
        let blocks = &self.layer_and_mask_information.tagged_blocks;
        let merged = [
            tag::SAVING_MERGED_TRANSPARENCY,
            tag::SAVING_MERGED_TRANSPARENCY16,
            tag::SAVING_MERGED_TRANSPARENCY32,
        ]
        .iter()
        .any(|key| blocks.contains(key));
        let negative = self.layer_info().is_some_and(|info| info.layer_count < 0);
        (merged || negative).then_some(expected as usize)
    }
}
