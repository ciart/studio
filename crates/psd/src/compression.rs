use std::io::Read as _;

use crate::{
    bin_utils::{Error, Reader, Result, invalid},
    constants::{Compression, Version},
};

pub const MAX_DIMENSION: usize = 300_000;
pub const MAX_DEGRADED_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_DEGRADED_RATIO: usize = 1000;

pub fn row_size(width: usize, depth: u16) -> usize {
    (width * depth as usize).div_ceil(8)
}

pub fn channel_length(width: usize, height: usize, depth: u16) -> Result<usize> {
    height
        .checked_mul(row_size(width, depth))
        .ok_or(Error::Truncated)
}

fn check_expansion(length: usize, input_length: usize) -> Result<()> {
    if length > MAX_DEGRADED_BYTES && length / MAX_DEGRADED_RATIO > input_length {
        return invalid(format!(
            "refusing to expand {input_length} bytes to {length} bytes"
        ));
    }
    Ok(())
}

pub fn decompress(
    data: &[u8],
    compression: Compression,
    width: usize,
    height: usize,
    depth: u16,
    version: Version,
    max_height: usize,
) -> Result<Vec<u8>> {
    let mut rows = Rows::new(data, compression, width, height, depth, version, max_height)?;
    let size = rows.row_size();
    let mut output = vec![0u8; channel_length(width, height, depth)?];
    for row in output.chunks_exact_mut(size) {
        rows.read(row)?;
    }
    Ok(output)
}

enum Source<'a> {
    Raw(Reader<'a>),
    Rle {
        counts: Vec<u32>,
        data: Reader<'a>,
    },
    Zip {
        decoder: flate2::read::ZlibDecoder<&'a [u8]>,
        prediction: bool,
    },
}

pub struct Rows<'a> {
    source: Source<'a>,
    width: usize,
    depth: u16,
    row: usize,
    height: usize,
    scratch: Vec<u8>,
}

impl<'a> Rows<'a> {
    pub fn new(
        data: &'a [u8],
        compression: Compression,
        width: usize,
        height: usize,
        depth: u16,
        version: Version,
        max_height: usize,
    ) -> Result<Self> {
        if width == 0 || width > MAX_DIMENSION || height == 0 || height > max_height {
            return invalid(format!("size {width}x{height} out of range"));
        }
        if !matches!(depth, 1 | 8 | 16 | 32) {
            return invalid(format!("depth {depth}"));
        }
        let length = channel_length(width, height, depth)?;
        let source = match compression {
            Compression::Raw => {
                if data.len() < length {
                    return Err(Error::Truncated);
                }
                Source::Raw(Reader::new(data))
            }
            Compression::Rle => {
                check_expansion(length, data.len())?;
                let mut reader = Reader::new(data);
                let mut counts = Vec::with_capacity(height);
                for _ in 0..height {
                    counts.push(match version {
                        Version::Psd => reader.u16()? as u32,
                        Version::Psb => reader.u32()?,
                    });
                }
                Source::Rle {
                    counts,
                    data: reader,
                }
            }
            Compression::Zip | Compression::ZipWithPrediction => {
                check_expansion(length, data.len())?;
                if compression == Compression::ZipWithPrediction && !matches!(depth, 8 | 16 | 32) {
                    return invalid(format!("prediction depth {depth}"));
                }
                Source::Zip {
                    decoder: flate2::read::ZlibDecoder::new(data),
                    prediction: compression == Compression::ZipWithPrediction,
                }
            }
        };
        Ok(Self {
            source,
            width,
            depth,
            row: 0,
            height,
            scratch: Vec::new(),
        })
    }

    pub fn row_size(&self) -> usize {
        row_size(self.width, self.depth)
    }

    pub fn skip(&mut self, count: usize) -> Result<()> {
        let size = self.row_size();
        let count = count.min(self.height - self.row);
        match &mut self.source {
            Source::Raw(reader) => reader.skip(size * count)?,
            Source::Rle { counts, data } => {
                for index in self.row..self.row + count {
                    data.skip(counts[index] as usize)?;
                }
            }
            Source::Zip { decoder, .. } => {
                let skipped = std::io::copy(
                    &mut decoder.take((size * count) as u64),
                    &mut std::io::sink(),
                )
                .map_err(|error| Error::Invalid(format!("zip: {error}")))?;
                if skipped != (size * count) as u64 {
                    return Err(Error::Truncated);
                }
            }
        }
        self.row += count;
        Ok(())
    }

    pub fn read(&mut self, output: &mut [u8]) -> Result<()> {
        let size = self.row_size();
        if self.row >= self.height || output.len() != size {
            return invalid("row out of range");
        }
        match &mut self.source {
            Source::Raw(reader) => output.copy_from_slice(reader.bytes(size)?),
            Source::Rle { counts, data } => {
                output.fill(0);
                decode_rle_row(data.bytes(counts[self.row] as usize)?, output);
            }
            Source::Zip {
                decoder,
                prediction,
            } => {
                decoder
                    .read_exact(output)
                    .map_err(|error| match error.kind() {
                        std::io::ErrorKind::UnexpectedEof => Error::Truncated,
                        _ => Error::Invalid(format!("zip: {error}")),
                    })?;
                if *prediction {
                    predict_row(output, self.width, self.depth, &mut self.scratch);
                }
            }
        }
        self.row += 1;
        Ok(())
    }
}

fn decode_rle_row(data: &[u8], output: &mut [u8]) {
    let (mut i, mut j) = (0, 0);
    let size = output.len();
    while i < data.len() && j < size {
        let bit = data[i] as usize;
        i += 1;
        if bit > 128 {
            let count = 256 - bit;
            if i >= data.len() {
                break;
            }
            let actual = (1 + count).min(size - j);
            output[j..j + actual].fill(data[i]);
            j += actual;
            i += 1;
        } else if bit < 128 {
            let copy = 1 + bit;
            let available = data.len() - i;
            let actual = copy.min(available).min(size - j);
            output[j..j + actual].copy_from_slice(&data[i..i + actual]);
            j += actual;
            i += copy.min(available);
        }
    }
}

fn predict_row(row: &mut [u8], width: usize, depth: u16, scratch: &mut Vec<u8>) {
    match depth {
        8 => {
            for x in 1..row.len() {
                row[x] = row[x].wrapping_add(row[x - 1]);
            }
        }
        16 => {
            for x in 1..width {
                let previous = u16::from_be_bytes([row[x * 2 - 2], row[x * 2 - 1]]);
                let current = u16::from_be_bytes([row[x * 2], row[x * 2 + 1]]);
                row[x * 2..x * 2 + 2]
                    .copy_from_slice(&current.wrapping_add(previous).to_be_bytes());
            }
        }
        _ => {
            for x in 1..row.len() {
                row[x] = row[x].wrapping_add(row[x - 1]);
            }
            scratch.clear();
            scratch.extend_from_slice(row);
            for x in 0..width {
                for plane in 0..4 {
                    row[x * 4 + plane] = scratch[plane * width + x];
                }
            }
        }
    }
}
