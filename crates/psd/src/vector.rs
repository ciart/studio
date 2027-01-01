use crate::bin_utils::{Reader, Result, invalid};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Knot {
    pub preceding: Point,
    pub anchor: Point,
    pub leaving: Point,
    pub is_linked: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Subpath {
    pub is_closed: bool,
    pub operation: i16,
    pub index: u32,
    pub knots: Vec<Knot>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Path {
    pub subpaths: Vec<Subpath>,
    pub initial_fill_rule: Option<u16>,
}

impl Path {
    pub(crate) fn read(reader: &mut Reader) -> Result<Self> {
        let mut path = Self::default();
        while reader.remaining() >= 26 {
            match reader.u16()? {
                selector @ (0 | 3) => {
                    let length = reader.u16()?;
                    let operation = reader.i16()?;
                    reader.skip(2 + 4)?;
                    let index = reader.u32()?;
                    reader.skip(10)?;
                    let mut knots = Vec::with_capacity(length as usize);
                    for _ in 0..length {
                        if reader.remaining() < 26 {
                            break;
                        }
                        match reader.u16()? {
                            kind @ (1 | 2 | 4 | 5) => {
                                knots.push(read_knot(reader, matches!(kind, 1 | 4))?)
                            }
                            6..=8 => reader.skip(24)?,
                            kind => return invalid(format!("path knot record {kind}")),
                        }
                    }
                    path.subpaths.push(Subpath {
                        is_closed: selector == 0,
                        operation,
                        index,
                        knots,
                    });
                }
                1 | 2 | 4..=7 => reader.skip(24)?,
                8 => {
                    path.initial_fill_rule = Some(reader.u16()?);
                    reader.skip(22)?;
                }
                selector => return invalid(format!("path record {selector}")),
            }
        }
        Ok(path)
    }
}

fn read_knot(reader: &mut Reader, is_linked: bool) -> Result<Knot> {
    let mut point = || -> Result<Point> {
        let y = reader.i32()? as f64 / 16_777_216.;
        let x = reader.i32()? as f64 / 16_777_216.;
        Ok(Point { x, y })
    };
    Ok(Knot {
        preceding: point()?,
        anchor: point()?,
        leaving: point()?,
        is_linked,
    })
}

#[derive(Clone, Debug, PartialEq)]
pub struct VectorMaskSetting {
    pub flags: u32,
    pub path: Path,
}

impl VectorMaskSetting {
    pub fn read(data: &[u8]) -> Result<Self> {
        let mut reader = Reader::new(data);
        let version = reader.u32()?;
        if version != 3 {
            return invalid(format!("vector mask version {version}"));
        }
        let flags = reader.u32()?;
        let path = Path::read(&mut reader)?;
        Ok(Self { flags, path })
    }

    pub fn is_inverted(&self) -> bool {
        self.flags & 1 != 0
    }

    pub fn is_unlinked(&self) -> bool {
        self.flags & 2 != 0
    }

    pub fn is_disabled(&self) -> bool {
        self.flags & 4 != 0
    }
}
