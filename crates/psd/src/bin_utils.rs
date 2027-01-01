use std::fmt;

use crate::constants::Version;

#[derive(Debug)]
pub enum Error {
    Truncated,
    Invalid(String),
    Unsupported(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated => write!(f, "unexpected end of data"),
            Self::Invalid(message) => write!(f, "invalid data: {message}"),
            Self::Unsupported(message) => write!(f, "unsupported: {message}"),
        }
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

pub(crate) fn invalid<T>(message: impl Into<String>) -> Result<T> {
    Err(Error::Invalid(message.into()))
}

#[derive(Clone)]
pub(crate) struct Reader<'a> {
    data: &'a [u8],
    position: usize,
}

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, position: 0 }
    }

    pub fn remaining(&self) -> usize {
        self.data.len() - self.position
    }

    pub fn rest(&mut self) -> &'a [u8] {
        let rest = &self.data[self.position..];
        self.position = self.data.len();
        rest
    }

    pub fn bytes(&mut self, count: usize) -> Result<&'a [u8]> {
        let end = self.position.checked_add(count).ok_or(Error::Truncated)?;
        let bytes = self.data.get(self.position..end).ok_or(Error::Truncated)?;
        self.position = end;
        Ok(bytes)
    }

    pub fn peek(&self, count: usize) -> Option<&'a [u8]> {
        self.data
            .get(self.position..self.position.checked_add(count)?)
    }

    pub fn skip(&mut self, count: usize) -> Result<()> {
        self.bytes(count).map(|_| ())
    }

    pub fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        Ok(self.bytes(N)?.try_into().unwrap())
    }

    pub fn u8(&mut self) -> Result<u8> {
        Ok(self.array::<1>()?[0])
    }

    pub fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_be_bytes(self.array()?))
    }

    pub fn i16(&mut self) -> Result<i16> {
        Ok(i16::from_be_bytes(self.array()?))
    }

    pub fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_be_bytes(self.array()?))
    }

    pub fn i32(&mut self) -> Result<i32> {
        Ok(i32::from_be_bytes(self.array()?))
    }

    pub fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_be_bytes(self.array()?))
    }

    pub fn i64(&mut self) -> Result<i64> {
        Ok(i64::from_be_bytes(self.array()?))
    }

    pub fn f64(&mut self) -> Result<f64> {
        Ok(f64::from_be_bytes(self.array()?))
    }

    pub fn length(&mut self, wide: bool) -> Result<usize> {
        let length = if wide {
            self.u64()?
        } else {
            self.u32()? as u64
        };
        usize::try_from(length).map_err(|_| Error::Truncated)
    }

    pub fn version_length(&mut self, version: Version) -> Result<usize> {
        self.length(version == Version::Psb)
    }

    pub fn block(&mut self, length: usize) -> Result<Reader<'a>> {
        Ok(Reader::new(self.bytes(length)?))
    }

    pub fn length_block(&mut self, wide: bool, padding: usize) -> Result<&'a [u8]> {
        let length = self.length(wide)?;
        let data = self.bytes(length)?;
        self.padding(length, padding)?;
        Ok(data)
    }

    pub fn padding(&mut self, size: usize, divisor: usize) -> Result<()> {
        let remainder = size % divisor;
        if remainder != 0 {
            self.skip(divisor - remainder)?;
        }
        Ok(())
    }

    pub fn pascal_string(&mut self, padding: usize) -> Result<&'a [u8]> {
        let start = self.position;
        let length = self.u8()? as usize;
        let data = self.bytes(length)?;
        self.padding(self.position - start, padding)?;
        Ok(data)
    }

    pub fn unicode_string(&mut self) -> Result<String> {
        let count = self.u32()? as usize;
        let data = self.bytes(count.checked_mul(2).ok_or(Error::Truncated)?)?;
        Ok(decode_utf16(data))
    }
}

pub(crate) fn decode_utf16(data: &[u8]) -> String {
    let units = data
        .chunks_exact(2)
        .map(|pair| u16::from_be_bytes([pair[0], pair[1]]));
    let text: String = char::decode_utf16(units)
        .map(|unit| unit.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect();
    text.trim_end_matches('\0').to_owned()
}

pub(crate) fn decode_mac_roman(data: &[u8]) -> String {
    const HIGH: &str = "ÄÅÇÉÑÖÜáàâäãåçéèêëíìîïñóòôöõúùûü†°¢£§•¶ß®©™´¨≠ÆØ∞±≤≥¥µ∂∑∏π∫ªºΩæø¿¡¬√ƒ≈∆«»…\u{a0}ÀÃÕŒœ–—“”‘’÷◊ÿŸ⁄€‹›ﬁﬂ‡·‚„‰ÂÊÁËÈÍÎÏÌÓÔ\u{f8ff}ÒÚÛÙıˆ˜¯˘˙˚¸˝˛ˇ";
    let high: Vec<char> = HIGH.chars().collect();
    data.iter()
        .map(|&byte| {
            if byte < 0x80 {
                byte as char
            } else {
                high[(byte - 0x80) as usize]
            }
        })
        .collect()
}
