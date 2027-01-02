//! The binary FBX node tree as Blender's `encode_bin.py` writes it, for exporters
//! that must produce a node tree of their own rather than one built from
//! ufbx-write's scene model.

use rayon::prelude::*;
use std::io::{self, Seek, SeekFrom, Write};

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

const SENTINEL: [u8; 13] = [0; 13];

fn too_large() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "an FBX 7.4 file holds at most 4 GiB")
}

impl Prop {
    fn encoded_len(&self) -> usize {
        match self {
            Prop::Raw(data) => data.len(),
            Prop::Array { data, .. } => 13 + data.len(),
        }
    }

    fn write(&self, out: &mut impl Write) -> io::Result<()> {
        match self {
            Prop::Raw(data) => out.write_all(data),
            Prop::Array { kind, len, data, deflated } => {
                let mut header = [0; 13];
                header[0] = *kind;
                header[1..5].copy_from_slice(&len.to_le_bytes());
                header[5..9].copy_from_slice(&u32::from(*deflated).to_le_bytes());
                header[9..13].copy_from_slice(&u32::try_from(data.len()).map_err(|_| too_large())?.to_le_bytes());
                out.write_all(&header)?;
                out.write_all(data)
            }
        }
    }
}

impl Elem {
    fn sentinel(&self, is_last: bool) -> bool {
        !self.children.is_empty() || self.props.is_empty() && !is_last
            || matches!(self.id, "AnimationStack" | "AnimationLayer")
    }

    fn encoded_len(&self, is_last: bool) -> usize {
        let mut len = 13 + self.id.len() + self.props.iter().map(Prop::encoded_len).sum::<usize>();
        let last = self.children.len().saturating_sub(1);
        for (index, child) in self.children.iter().enumerate() {
            len += child.encoded_len(index == last);
        }
        len + usize::from(self.sentinel(is_last)) * SENTINEL.len()
    }

    fn write(&self, out: &mut impl Write, cursor: &mut u64, is_last: bool) -> io::Result<()> {
        let end = *cursor + self.encoded_len(is_last) as u64;
        let props_len: usize = self.props.iter().map(Prop::encoded_len).sum();
        header(out, self.id, end, self.props.len(), props_len)?;
        *cursor += (13 + self.id.len() + props_len) as u64;
        for prop in &self.props {
            prop.write(out)?;
        }
        let last = self.children.len().saturating_sub(1);
        for (index, child) in self.children.iter().enumerate() {
            child.write(out, cursor, index == last)?;
        }
        if self.sentinel(is_last) {
            out.write_all(&SENTINEL)?;
            *cursor += SENTINEL.len() as u64;
        }
        Ok(())
    }
}

fn header(out: &mut impl Write, id: &str, end: u64, count: usize, len: usize) -> io::Result<()> {
    let mut header = [0; 13];
    header[..4].copy_from_slice(&u32::try_from(end).map_err(|_| too_large())?.to_le_bytes());
    header[4..8].copy_from_slice(&u32::try_from(count).map_err(|_| too_large())?.to_le_bytes());
    header[8..12].copy_from_slice(&u32::try_from(len).map_err(|_| too_large())?.to_le_bytes());
    header[12] = id.len() as u8;
    out.write_all(&header)?;
    out.write_all(id.as_bytes())
}

fn compress(nodes: &mut [Elem]) -> io::Result<()> {
    let mut arrays = Vec::new();
    for root in nodes {
        root.collect_arrays(&mut arrays);
    }
    arrays.into_par_iter().try_for_each(|prop| {
        if let Prop::Array { data, deflated, .. } = prop {
            *data = deflate(data)?;
            *deflated = true;
        }
        Ok::<_, std::io::Error>(())
    })
}

/// Serializes root records without retaining the entire FBX tree in memory.
pub struct Encoder<W> {
    out: W,
    cursor: u64,
    version: u32,
}

impl<W: Write + Seek> Encoder<W> {
    pub fn new(mut out: W, version: u32) -> io::Result<Self> {
        out.write_all(HEAD_MAGIC)?;
        out.write_all(&version.to_le_bytes())?;
        Ok(Self { out, cursor: (HEAD_MAGIC.len() + 4) as u64, version })
    }

    pub fn roots(&mut self, mut nodes: Vec<Elem>, last: bool) -> io::Result<()> {
        compress(&mut nodes)?;
        let len = nodes.len();
        for (index, node) in nodes.into_iter().enumerate() {
            node.write(&mut self.out, &mut self.cursor, last && index + 1 == len)?;
        }
        Ok(())
    }

    pub fn group(&mut self, id: &str, build: impl FnOnce(&mut Group<'_, W>) -> io::Result<()>) -> io::Result<()> {
        let start = self.cursor;
        header(&mut self.out, id, 0, 0, 0)?;
        self.cursor += (13 + id.len()) as u64;
        let mut group = Group { encoder: self, last: None };
        build(&mut group)?;
        if let Some(node) = group.last.take() {
            node.write(&mut self.out, &mut self.cursor, true)?;
        }
        self.out.write_all(&SENTINEL)?;
        self.cursor += SENTINEL.len() as u64;
        self.out.seek(SeekFrom::Start(start))?;
        self.out.write_all(&u32::try_from(self.cursor).map_err(|_| too_large())?.to_le_bytes())?;
        self.out.seek(SeekFrom::Start(self.cursor))?;
        Ok(())
    }

    pub fn finish(mut self) -> io::Result<W> {
        self.out.write_all(&SENTINEL)?;
        self.out.write_all(&FOOT_ID)?;
        self.out.write_all(&[0; 4])?;
        let tail = (self.cursor % 16) as usize + 13 + FOOT_ID.len() + 4;
        let pad = 16 - tail % 16;
        self.out.write_all(&[0; 16][..pad])?;
        self.out.write_all(&self.version.to_le_bytes())?;
        self.out.write_all(&[0; 120])?;
        self.out.write_all(&FOOT_MAGIC)?;
        self.out.flush()?;
        Ok(self.out)
    }
}

pub struct Group<'a, W> {
    encoder: &'a mut Encoder<W>,
    last: Option<Elem>,
}

impl<W: Write> Group<'_, W> {
    pub fn append(&mut self, mut nodes: Vec<Elem>) -> io::Result<()> {
        if nodes.is_empty() {
            return Ok(());
        }
        compress(&mut nodes)?;
        let last = nodes.pop();
        for node in self.last.take().into_iter().chain(nodes) {
            node.write(&mut self.encoder.out, &mut self.encoder.cursor, false)?;
        }
        self.last = last;
        Ok(())
    }
}
