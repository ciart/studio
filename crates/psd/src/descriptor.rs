use crate::bin_utils::{Error, Reader, Result};

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Descriptor(Descriptor),
    List(Vec<Value>),
    Double(f64),
    UnitFloat { unit: [u8; 4], value: f64 },
    UnitFloats { unit: [u8; 4], values: Vec<f64> },
    String(String),
    Enumerated { type_id: Vec<u8>, value: Vec<u8> },
    Integer(i32),
    LargeInteger(i64),
    Boolean(bool),
    Class { name: String, class_id: Vec<u8> },
    RawData(Vec<u8>),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Descriptor {
    pub name: String,
    pub class_id: Vec<u8>,
    pub items: Vec<(Vec<u8>, Value)>,
}

impl Descriptor {
    pub fn get(&self, key: &[u8]) -> Option<&Value> {
        self.items
            .iter()
            .find(|(item, _)| item == key)
            .map(|(_, value)| value)
    }

    pub(crate) fn read(reader: &mut Reader) -> Result<Self> {
        let name = reader.unicode_string()?;
        let class_id = read_key(reader)?;
        let count = reader.u32()?;
        let mut items = Vec::new();
        for _ in 0..count {
            let key = read_key(reader)?;
            let value = read_value(reader)?;
            items.push((key, value));
        }
        Ok(Self {
            name,
            class_id,
            items,
        })
    }
}

pub fn descriptor_block(data: &[u8]) -> Result<Descriptor> {
    let mut reader = Reader::new(data);
    let version = reader.u32()?;
    if version != 16 {
        return Err(Error::Unsupported(format!("descriptor version {version}")));
    }
    Descriptor::read(&mut reader)
}

fn read_key(reader: &mut Reader) -> Result<Vec<u8>> {
    let length = reader.u32()? as usize;
    Ok(reader.bytes(if length == 0 { 4 } else { length })?.to_vec())
}

fn read_value(reader: &mut Reader) -> Result<Value> {
    let os_type = reader.array::<4>()?;
    Ok(match &os_type {
        b"Objc" | b"GlbO" => Value::Descriptor(Descriptor::read(reader)?),
        b"VlLs" => {
            let count = reader.u32()?;
            let mut values = Vec::new();
            for _ in 0..count {
                values.push(read_value(reader)?);
            }
            Value::List(values)
        }
        b"doub" => Value::Double(reader.f64()?),
        b"UntF" => Value::UnitFloat {
            unit: reader.array()?,
            value: reader.f64()?,
        },
        b"UnFl" => {
            let unit = reader.array()?;
            let count = reader.u32()?;
            let mut values = Vec::new();
            for _ in 0..count {
                values.push(reader.f64()?);
            }
            Value::UnitFloats { unit, values }
        }
        b"TEXT" => Value::String(reader.unicode_string()?),
        b"enum" => Value::Enumerated {
            type_id: read_key(reader)?,
            value: read_key(reader)?,
        },
        b"long" => Value::Integer(reader.i32()?),
        b"comp" => Value::LargeInteger(reader.i64()?),
        b"bool" => Value::Boolean(reader.u8()? != 0),
        b"type" | b"GlbC" => Value::Class {
            name: reader.unicode_string()?,
            class_id: read_key(reader)?,
        },
        b"alis" | b"tdta" | b"Pth " => Value::RawData(reader.length_block(false, 1)?.to_vec()),
        other => {
            return Err(Error::Unsupported(format!(
                "descriptor type {}",
                String::from_utf8_lossy(other)
            )));
        }
    })
}
