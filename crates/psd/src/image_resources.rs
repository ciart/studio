use crate::bin_utils::{Reader, Result};

pub const RESOLUTION_INFO: u16 = 1005;
pub const ICC_PROFILE: u16 = 1039;
pub const TRANSPARENCY_INDEX: u16 = 1047;

#[derive(Clone, Debug)]
pub struct ImageResource<'a> {
    pub signature: [u8; 4],
    pub id: u16,
    pub name: &'a [u8],
    pub data: &'a [u8],
}

#[derive(Clone, Debug, Default)]
pub struct ImageResources<'a> {
    pub items: Vec<ImageResource<'a>>,
}

impl<'a> ImageResources<'a> {
    pub(crate) fn read(reader: &mut Reader<'a>) -> Result<Self> {
        let length = reader.u32()? as usize;
        let mut body = reader.block(length)?;
        let mut items = Vec::new();
        while body.remaining() >= 4 {
            let signature = body.array::<4>()?;
            let id = body.u16()?;
            let name = body.pascal_string(2)?;
            let data = body.length_block(false, 2)?;
            items.push(ImageResource {
                signature,
                id,
                name,
                data,
            });
        }
        Ok(Self { items })
    }

    pub fn get(&self, id: u16) -> Option<&'a [u8]> {
        self.items
            .iter()
            .find(|item| item.id == id)
            .map(|item| item.data)
    }
}
