use crate::{
    bin_utils::{Error, Reader, Result},
    compression::{MAX_DIMENSION, Rows, decompress},
    constants::Compression,
    header::FileHeader,
};

#[derive(Clone, Debug)]
pub struct ImageData<'a> {
    pub compression: Compression,
    pub data: &'a [u8],
}

impl<'a> ImageData<'a> {
    pub(crate) fn read(reader: &mut Reader<'a>) -> Result<Option<Self>> {
        if reader.remaining() < 2 {
            return Ok(None);
        }
        let value = reader.u16()?;
        let compression = Compression::from_value(value)
            .ok_or_else(|| Error::Invalid(format!("compression {value}")))?;
        Ok(Some(Self {
            compression,
            data: reader.rest(),
        }))
    }

    pub fn rows(&self, header: &FileHeader, channel: usize) -> Result<Rows<'a>> {
        let channels = header.channels as usize;
        let height = header.height as usize;
        let mut rows = Rows::new(
            self.data,
            self.compression,
            header.width as usize,
            height * channels,
            header.depth,
            header.version,
            MAX_DIMENSION * channels,
        )?;
        rows.skip(height * channel)?;
        Ok(rows)
    }

    pub fn planes(&self, header: &FileHeader) -> Result<Vec<Vec<u8>>> {
        let channels = header.channels as usize;
        let data = decompress(
            self.data,
            self.compression,
            header.width as usize,
            header.height as usize * channels,
            header.depth,
            header.version,
            MAX_DIMENSION * channels,
        )?;
        let plane = data.len() / channels;
        Ok(data.chunks_exact(plane).map(<[u8]>::to_vec).collect())
    }
}
