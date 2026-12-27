//! The binary FBX node tree as Blender's `encode_bin.py` writes it, for exporters
//! that must produce a node tree of their own rather than one built from
//! ufbx-write's scene model.

use rayon::prelude::*;
use std::io::Write;

const HEAD_MAGIC: &[u8] = b"Kaydara FBX Binary  \x00\x1a\x00";
/// Blender writes one fixed timestamp and file id, which the FBX CRC depends on.
pub const TIME_ID: &str = "1970-01-01 10:00:00:000";
pub const FILE_ID: [u8; 16] = [
    0x28, 0xb3, 0x2a, 0xeb, 0xb6, 0x24, 0xcc, 0xc2, 0xbf, 0xc8, 0xb0, 0x2a, 0xa9, 0x2b, 0xfc, 0xf1,
];
const FOOT_ID: [u8; 16] = [
    0xfa, 0xbc, 0xab, 0x09, 0xd0, 0xc8, 0xd4, 0x66, 0xb1, 0x76, 0xfb, 0x83, 0x1c, 0xf7, 0x26, 0x7e,
];
const FOOT_MAGIC: [u8; 16] = [
    0xf8, 0x5a, 0x8c, 0x6a, 0xde, 0xf5, 0xd9, 0x7e, 0xec, 0xe9, 0x0c, 0xe3, 0x75, 0x8f, 0x29, 0x0b,
];
/// Arrays longer than this many bytes are deflated.
const RAW_ARRAY: usize = 128;

#[derive(Debug)]
enum Prop {
    /// Type byte and encoded value.
    Raw(Vec<u8>),
    /// Type byte, element count and the element bytes; `deflated` once compressed.
    Array { kind: u8, len: u32, data: Vec<u8>, deflated: bool },
}

/// One node record: an id, its properties and its nested records.
#[derive(Debug)]
pub struct Elem {
    id: &'static str,
    props: Vec<Prop>,
    pub children: Vec<Elem>,
}

macro_rules! scalar {
    ($($name:ident($ty:ty) => $kind:literal),* $(,)?) => {$(
        pub fn $name(&mut self, value: $ty) -> &mut Self {
            let bytes = value.to_le_bytes();
            let mut data = Vec::with_capacity(bytes.len() + 1);
            data.push($kind);
            data.extend_from_slice(&bytes);
            self.props.push(Prop::Raw(data));
            self
        }
    )*};
}

macro_rules! array {
    ($($name:ident($ty:ty) => $kind:literal),* $(,)?) => {$(
        pub fn $name(&mut self, values: &[$ty]) -> &mut Self {
            let mut data = Vec::with_capacity(std::mem::size_of_val(values));
            for value in values {
                data.extend_from_slice(&value.to_le_bytes());
            }
            self.props.push(Prop::Array { kind: $kind, len: values.len() as u32, data, deflated: false });
            self
        }
    )*};
}

impl Elem {
    pub fn new(id: &'static str) -> Self {
        debug_assert!(id.len() < 256);
        Self { id, props: Vec::new(), children: Vec::new() }
    }

    scalar!(add_i16(i16) => b'Y', add_i32(i32) => b'I', add_i64(i64) => b'L', add_f32(f32) => b'F', add_f64(f64) => b'D');
    array!(add_i32_array(i32) => b'i', add_i64_array(i64) => b'l', add_f32_array(f32) => b'f', add_f64_array(f64) => b'd');

    pub fn add_bool(&mut self, value: bool) -> &mut Self {
        self.props.push(Prop::Raw(vec![b'B', u8::from(value)]));
        self
    }

    pub fn add_char(&mut self, value: u8) -> &mut Self {
        self.props.push(Prop::Raw(vec![b'C', value]));
        self
    }

    fn add_block(&mut self, kind: u8, value: &[u8]) -> &mut Self {
        let mut data = Vec::with_capacity(value.len() + 5);
        data.push(kind);
        data.extend_from_slice(&(value.len() as u32).to_le_bytes());
        data.extend_from_slice(value);
        self.props.push(Prop::Raw(data));
        self
    }

    pub fn add_bytes(&mut self, value: &[u8]) -> &mut Self {
        self.add_block(b'R', value)
    }

    pub fn add_str(&mut self, value: impl AsRef<[u8]>) -> &mut Self {
        self.add_block(b'S', value.as_ref())
    }

    /// Append a child with no properties yet and return it.
    pub fn child(&mut self, id: &'static str) -> &mut Elem {
        self.children.push(Elem::new(id));
        let last = self.children.len() - 1;
        &mut self.children[last]
    }

    pub fn child_i32(&mut self, id: &'static str, value: i32) -> &mut Elem {
        let child = self.child(id);
        child.add_i32(value);
        child
    }

    pub fn child_i64(&mut self, id: &'static str, value: i64) -> &mut Elem {
        let child = self.child(id);
        child.add_i64(value);
        child
    }

    pub fn child_f64(&mut self, id: &'static str, value: f64) -> &mut Elem {
        let child = self.child(id);
        child.add_f64(value);
        child
    }

    pub fn child_str(&mut self, id: &'static str, value: impl AsRef<[u8]>) -> &mut Elem {
        let child = self.child(id);
        child.add_str(value);
        child
    }

    fn collect_arrays<'a>(&'a mut self, out: &mut Vec<&'a mut Prop>) {
        for prop in &mut self.props {
            if matches!(prop, Prop::Array { data, deflated: false, .. } if data.len() > RAW_ARRAY) {
                out.push(prop);
            }
        }
        for child in &mut self.children {
            child.collect_arrays(out);
        }
    }
}

fn deflate(data: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::with_capacity(data.len() / 2), flate2::Compression::new(1));
    encoder.write_all(data)?;
    encoder.finish()
}

fn emit(out: &mut Vec<u8>, elem: &Elem, is_last: bool) -> std::io::Result<()> {
    let too_large = || std::io::Error::new(std::io::ErrorKind::InvalidData, "an FBX 7.4 file holds at most 4 GiB");
    let start = out.len();
    out.extend_from_slice(&[0; 12]);
    out.push(elem.id.len() as u8);
    out.extend_from_slice(elem.id.as_bytes());
    let props_start = out.len();
    for prop in &elem.props {
        match prop {
            Prop::Raw(data) => out.extend_from_slice(data),
            Prop::Array { kind, len, data, deflated } => {
                out.push(*kind);
                out.extend_from_slice(&len.to_le_bytes());
                out.extend_from_slice(&u32::from(*deflated).to_le_bytes());
                out.extend_from_slice(&u32::try_from(data.len()).map_err(|_| too_large())?.to_le_bytes());
                out.extend_from_slice(data);
            }
        }
    }
    let props_length = out.len() - props_start;
    if let Some(last) = elem.children.len().checked_sub(1) {
        for (index, child) in elem.children.iter().enumerate() {
            emit(out, child, index == last)?;
        }
        out.extend_from_slice(&[0; 13]);
    } else if (elem.props.is_empty() && !is_last) || matches!(elem.id, "AnimationStack" | "AnimationLayer") {
        out.extend_from_slice(&[0; 13]);
    }
    let end = u32::try_from(out.len()).map_err(|_| too_large())?;
    out[start..start + 4].copy_from_slice(&end.to_le_bytes());
    out[start + 4..start + 8].copy_from_slice(&(elem.props.len() as u32).to_le_bytes());
    out[start + 8..start + 12].copy_from_slice(&(props_length as u32).to_le_bytes());
    Ok(())
}

/// Serialize the top-level records as a binary FBX file of `version` below 7500.
pub fn write(mut roots: Vec<Elem>, version: u32) -> std::io::Result<Vec<u8>> {
    let mut arrays = Vec::new();
    for root in &mut roots {
        root.collect_arrays(&mut arrays);
    }
    arrays.into_par_iter().try_for_each(|prop| {
        if let Prop::Array { data, deflated, .. } = prop {
            *data = deflate(data)?;
            *deflated = true;
        }
        Ok::<_, std::io::Error>(())
    })?;
    let mut out = Vec::new();
    out.extend_from_slice(HEAD_MAGIC);
    out.extend_from_slice(&version.to_le_bytes());
    let last = roots.len().saturating_sub(1);
    for (index, root) in roots.iter().enumerate() {
        emit(&mut out, root, index == last)?;
    }
    out.extend_from_slice(&[0; 13]);
    out.extend_from_slice(&FOOT_ID);
    out.extend_from_slice(&[0; 4]);
    let pad = match (16 - out.len() % 16) % 16 {
        0 => 16,
        pad => pad,
    };
    out.resize(out.len() + pad, 0);
    out.extend_from_slice(&version.to_le_bytes());
    out.resize(out.len() + 120, 0);
    out.extend_from_slice(&FOOT_MAGIC);
    Ok(out)
}
