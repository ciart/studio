use crate::{
    bin_utils::{Error, Reader, Result, decode_mac_roman, invalid},
    compression::decompress,
    constants::{BlendMode, ChannelId, Compression, Version, tag},
    tagged_blocks::{TaggedBlocks, unicode_string},
};

#[derive(Clone, Debug, Default)]
pub struct LayerAndMaskInformation<'a> {
    pub layer_info: Option<LayerInfo<'a>>,
    pub global_layer_mask_info: Option<&'a [u8]>,
    pub tagged_blocks: TaggedBlocks<'a>,
}

impl<'a> LayerAndMaskInformation<'a> {
    pub(crate) fn read(reader: &mut Reader<'a>, version: Version) -> Result<Self> {
        let length = reader.version_length(version)?;
        if length == 0 {
            return Ok(Self::default());
        }
        let mut body = reader.block(length)?;
        let mut layer_info = LayerInfo::read(&mut body, version)?;
        let mut global_layer_mask_info = None;
        if let Some(marker) = body.peek(4)
            && marker != b"8BIM"
            && marker != b"8B64"
        {
            let mut probe = body.clone();
            match probe.length_block(false, 1) {
                Ok(data) if data.len() >= 13 || data.is_empty() => {
                    global_layer_mask_info = Some(data);
                    body = probe;
                }
                _ => {}
            }
        }
        let tagged_blocks = TaggedBlocks::read(&mut body, version, 4)?;
        if layer_info
            .as_ref()
            .is_none_or(|info| info.records.is_empty())
        {
            let nested = tagged_blocks
                .get(&tag::LAYER_16)
                .or_else(|| tagged_blocks.get(&tag::LAYER_32));
            if let Some(data) = nested {
                layer_info = Some(LayerInfo::read_body(&mut Reader::new(data), version)?);
            }
        }
        Ok(Self {
            layer_info,
            global_layer_mask_info,
            tagged_blocks,
        })
    }
}

#[derive(Clone, Debug, Default)]
pub struct LayerInfo<'a> {
    pub layer_count: i16,
    pub records: Vec<LayerRecord<'a>>,
    pub channel_image_data: Vec<Vec<ChannelData<'a>>>,
}

impl<'a> LayerInfo<'a> {
    fn read(reader: &mut Reader<'a>, version: Version) -> Result<Option<Self>> {
        let length = reader.version_length(version)?;
        if length == 0 {
            return Ok(None);
        }
        let mut body = reader.block(length)?;
        Self::read_body(&mut body, version).map(Some)
    }

    fn read_body(reader: &mut Reader<'a>, version: Version) -> Result<Self> {
        let layer_count = reader.i16()?;
        let mut records = Vec::with_capacity(layer_count.unsigned_abs() as usize);
        for _ in 0..layer_count.unsigned_abs() {
            records.push(LayerRecord::read(reader, version)?);
        }
        let mut channel_image_data = Vec::with_capacity(records.len());
        for record in &records {
            let mut channels = Vec::with_capacity(record.channel_info.len());
            for info in &record.channel_info {
                channels.push(match info.length {
                    0 => ChannelData::empty(),
                    1 => {
                        reader.skip(1)?;
                        ChannelData::empty()
                    }
                    length => ChannelData::read(reader, length - 2)?,
                });
            }
            channel_image_data.push(channels);
        }
        Ok(Self {
            layer_count,
            records,
            channel_image_data,
        })
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ChannelInfo {
    pub id: ChannelId,
    pub length: usize,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct LayerFlags {
    pub transparency_protected: bool,
    pub visible: bool,
    pub pixel_data_irrelevant: bool,
}

impl LayerFlags {
    fn from_bits(flags: u8) -> Self {
        Self {
            transparency_protected: flags & 1 != 0,
            visible: flags & 2 == 0,
            pixel_data_irrelevant: flags & 16 != 0,
        }
    }
}

#[derive(Clone, Debug)]
pub struct LayerRecord<'a> {
    pub top: i32,
    pub left: i32,
    pub bottom: i32,
    pub right: i32,
    pub channel_info: Vec<ChannelInfo>,
    pub blend_key: [u8; 4],
    pub blend_mode: Option<BlendMode>,
    pub opacity: u8,
    pub clipping: bool,
    pub flags: LayerFlags,
    pub mask_data: Option<MaskData>,
    pub blending_ranges: &'a [u8],
    pub name: String,
    pub tagged_blocks: TaggedBlocks<'a>,
}

impl<'a> LayerRecord<'a> {
    fn read(reader: &mut Reader<'a>, version: Version) -> Result<Self> {
        let top = reader.i32()?;
        let left = reader.i32()?;
        let bottom = reader.i32()?;
        let right = reader.i32()?;
        let count = reader.u16()?;
        if count > 56 {
            return invalid(format!("{count} channels in a layer"));
        }
        let mut channel_info = Vec::with_capacity(count as usize);
        for _ in 0..count {
            let raw = reader.i16()?;
            let id = ChannelId::from_value(raw)
                .ok_or_else(|| Error::Invalid(format!("channel id {raw}")))?;
            let length = reader.version_length(version)?;
            channel_info.push(ChannelInfo { id, length });
        }
        if reader.bytes(4)? != b"8BIM" {
            return invalid("layer record signature");
        }
        let blend_key = reader.array::<4>()?;
        let opacity = reader.u8()?;
        let clipping = reader.u8()? != 0;
        let flags = LayerFlags::from_bits(reader.u8()?);
        reader.skip(1)?;
        let length = reader.u32()? as usize;
        let mut extra = reader.block(length)?;
        let has_real_mask = channel_info
            .iter()
            .any(|channel| channel.id == ChannelId::RealUserLayerMask);
        let mask_data = MaskData::read(&mut extra, has_real_mask)?;
        let blending_ranges = extra.length_block(false, 1)?;
        let name = decode_mac_roman(extra.pascal_string(4)?);
        let tagged_blocks = TaggedBlocks::read(&mut extra, version, 1)?;
        let name = tagged_blocks
            .get(&tag::UNICODE_LAYER_NAME)
            .and_then(unicode_string)
            .unwrap_or(name);
        Ok(Self {
            top,
            left,
            bottom,
            right,
            channel_info,
            blend_key,
            blend_mode: BlendMode::from_key(&blend_key),
            opacity,
            clipping,
            flags,
            mask_data,
            blending_ranges,
            name,
            tagged_blocks,
        })
    }

    pub fn width(&self) -> usize {
        (self.right as i64 - self.left as i64).max(0) as usize
    }

    pub fn height(&self) -> usize {
        (self.bottom as i64 - self.top as i64).max(0) as usize
    }

    pub fn channel_size(&self, id: ChannelId) -> (usize, usize) {
        match (id, &self.mask_data) {
            (ChannelId::UserLayerMask, Some(mask)) => (mask.width(), mask.height()),
            (ChannelId::RealUserLayerMask, Some(mask)) => mask
                .real
                .as_ref()
                .map_or((0, 0), |real| (real.width(), real.height())),
            (ChannelId::UserLayerMask | ChannelId::RealUserLayerMask, None) => (0, 0),
            _ => (self.width(), self.height()),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MaskFlags {
    pub pos_relative_to_layer: bool,
    pub mask_disabled: bool,
    pub invert_mask: bool,
    pub user_mask_from_render: bool,
    pub parameters_applied: bool,
}

impl MaskFlags {
    fn from_bits(flags: u8) -> Self {
        Self {
            pos_relative_to_layer: flags & 1 != 0,
            mask_disabled: flags & 2 != 0,
            invert_mask: flags & 4 != 0,
            user_mask_from_render: flags & 8 != 0,
            parameters_applied: flags & 16 != 0,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MaskParameters {
    pub user_mask_density: Option<u8>,
    pub user_mask_feather: Option<f64>,
    pub vector_mask_density: Option<u8>,
    pub vector_mask_feather: Option<f64>,
}

impl MaskParameters {
    fn read(reader: &mut Reader) -> Self {
        let mut parameters = Self::default();
        let Ok(bits) = reader.u8() else {
            return parameters;
        };
        if bits & 1 != 0 {
            parameters.user_mask_density = reader.u8().ok();
        }
        if bits & 2 != 0 {
            parameters.user_mask_feather = reader.f64().ok();
        }
        if bits & 4 != 0 {
            parameters.vector_mask_density = reader.u8().ok();
        }
        if bits & 8 != 0 {
            parameters.vector_mask_feather = reader.f64().ok();
        }
        parameters
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MaskRect {
    pub top: i32,
    pub left: i32,
    pub bottom: i32,
    pub right: i32,
    pub background_color: u8,
    pub flags: MaskFlags,
}

impl MaskRect {
    pub fn width(&self) -> usize {
        (self.right as i64 - self.left as i64).max(0) as usize
    }

    pub fn height(&self) -> usize {
        (self.bottom as i64 - self.top as i64).max(0) as usize
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MaskData {
    pub user: MaskRect,
    pub parameters: Option<MaskParameters>,
    pub real: Option<MaskRect>,
}

impl MaskData {
    pub fn width(&self) -> usize {
        self.user.width()
    }

    pub fn height(&self) -> usize {
        self.user.height()
    }

    fn read(reader: &mut Reader, has_real_mask: bool) -> Result<Option<Self>> {
        let data = reader.length_block(false, 1)?;
        if data.is_empty() {
            return Ok(None);
        }
        let mut body = Reader::new(data);
        let top = body.i32()?;
        let left = body.i32()?;
        let bottom = body.i32()?;
        let right = body.i32()?;
        let background_color = body.u8()?;
        let flags = MaskFlags::from_bits(body.u8()?);
        let user = MaskRect {
            top,
            left,
            bottom,
            right,
            background_color,
            flags,
        };
        let mut real = None;
        if has_real_mask && data.len() >= 36 {
            let flags = MaskFlags::from_bits(body.u8()?);
            let background_color = body.u8()?;
            real = Some(MaskRect {
                top: body.i32()?,
                left: body.i32()?,
                bottom: body.i32()?,
                right: body.i32()?,
                background_color,
                flags,
            });
        }
        let parameters = flags
            .parameters_applied
            .then(|| MaskParameters::read(&mut body));
        Ok(Some(Self {
            user,
            parameters,
            real,
        }))
    }
}

#[derive(Clone, Debug)]
pub struct ChannelData<'a> {
    pub compression: Compression,
    pub data: &'a [u8],
}

impl<'a> ChannelData<'a> {
    fn empty() -> Self {
        Self {
            compression: Compression::Raw,
            data: &[],
        }
    }

    fn read(reader: &mut Reader<'a>, length: usize) -> Result<Self> {
        let value = reader.u16()?;
        let compression = Compression::from_value(value)
            .ok_or_else(|| Error::Invalid(format!("compression {value}")))?;
        Ok(Self {
            compression,
            data: reader.bytes(length)?,
        })
    }

    pub fn is_empty(&self) -> bool {
        self.data.is_empty() && self.compression == Compression::Raw
    }

    pub fn rows(
        &self,
        width: usize,
        height: usize,
        depth: u16,
        version: Version,
    ) -> Result<crate::compression::Rows<'a>> {
        crate::compression::Rows::new(
            self.data,
            self.compression,
            width,
            height,
            depth,
            version,
            crate::compression::MAX_DIMENSION,
        )
    }

    pub fn get_data(
        &self,
        width: usize,
        height: usize,
        depth: u16,
        version: Version,
    ) -> Result<Vec<u8>> {
        decompress(
            self.data,
            self.compression,
            width,
            height,
            depth,
            version,
            crate::compression::MAX_DIMENSION,
        )
    }
}
