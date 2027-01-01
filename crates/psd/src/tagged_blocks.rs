use crate::{
    bin_utils::{Error, Reader, Result, decode_utf16},
    constants::{
        BlendMode, SectionDivider, Version,
        tag::{BIG_KEYS, Tag},
    },
};

const SIGNATURES: [&[u8]; 2] = [b"8BIM", b"8B64"];

#[derive(Clone, Debug)]
pub struct TaggedBlock<'a> {
    pub signature: [u8; 4],
    pub key: Tag,
    pub data: &'a [u8],
}

#[derive(Clone, Debug, Default)]
pub struct TaggedBlocks<'a> {
    pub items: Vec<TaggedBlock<'a>>,
}

impl<'a> TaggedBlocks<'a> {
    pub(crate) fn read(reader: &mut Reader<'a>, version: Version, padding: usize) -> Result<Self> {
        let mut items = Vec::new();
        while reader.remaining() >= 8 {
            let Some(signature) = reader.peek(4) else {
                break;
            };
            if !SIGNATURES.contains(&signature) {
                break;
            }
            let signature = reader.array::<4>()?;
            let key = reader.array::<4>()?;
            let wide = version == Version::Psb && BIG_KEYS.contains(&key);
            let length = reader.length(wide)?;
            let data = reader.bytes(length)?;
            if reader.padding(length, padding).is_err() {
                items.push(TaggedBlock {
                    signature,
                    key,
                    data,
                });
                break;
            }
            items.push(TaggedBlock {
                signature,
                key,
                data,
            });
        }
        Ok(Self { items })
    }

    pub fn get(&self, key: &Tag) -> Option<&'a [u8]> {
        self.items
            .iter()
            .find(|item| &item.key == key)
            .map(|item| item.data)
    }

    pub fn contains(&self, key: &Tag) -> bool {
        self.items.iter().any(|item| &item.key == key)
    }
}

pub fn unicode_string(data: &[u8]) -> Option<String> {
    let mut reader = Reader::new(data);
    let count = reader.u32().ok()? as usize;
    let bytes = reader.bytes(count.checked_mul(2)?).ok()?;
    Some(decode_utf16(bytes))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SectionDividerSetting {
    pub kind: SectionDivider,
    pub blend_mode: Option<BlendMode>,
    pub sub_type: Option<u32>,
}

impl SectionDividerSetting {
    pub fn parse(data: &[u8]) -> Result<Self> {
        let mut reader = Reader::new(data);
        let kind = SectionDivider::from_value(reader.u32()?);
        let mut blend_mode = None;
        let mut sub_type = None;
        if reader.remaining() >= 8 {
            let signature = reader.array::<4>()?;
            if signature != *b"8BIM" {
                return Err(Error::Invalid("section divider signature".into()));
            }
            blend_mode = BlendMode::from_key(&reader.array::<4>()?);
            if reader.remaining() >= 4 {
                sub_type = Some(reader.u32()?);
            }
        }
        Ok(Self {
            kind,
            blend_mode,
            sub_type,
        })
    }
}

pub fn fill_opacity(data: &[u8]) -> Option<u8> {
    data.first().copied()
}

pub fn layer_id(data: &[u8]) -> Option<u32> {
    Some(u32::from_be_bytes(data.get(..4)?.try_into().ok()?))
}
