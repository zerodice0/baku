//! A USD crate (0.8.0) written straight from the layer: values first, then the
//! token, string, field, field set, path and spec tables. Numeric arrays are
//! written from their slices; integer arrays are compressed in parallel.
use super::layer::{Attribute, Layer, Prim, Property, Value};
use rayon::prelude::*;
use std::collections::HashMap;
use std::io::{self, Seek, SeekFrom, Write};

/// Arrays this long are integer coded, as `Usd_CrateFile` decides.
const COMPRESS_FROM: usize = 16;
const HEADER: u64 = 88;

#[derive(Clone, Copy)]
enum Type {
    Bool = 1,
    Int = 3,
    Int64 = 5,
    Half = 7,
    Float = 8,
    Double = 9,
    String = 10,
    Token = 11,
    AssetPath = 12,
    Matrix4d = 15,
    Quatf = 17,
    Vec2d = 19,
    Vec2f = 20,
    Vec2i = 22,
    Vec3d = 23,
    Vec3f = 24,
    Vec3h = 25,
    Vec3i = 26,
    Vec4d = 27,
    Vec4f = 28,
    Vec4i = 30,
    Dictionary = 31,
    TokenListOp = 32,
    PathListOp = 34,
    ReferenceListOp = 35,
    TokenVector = 41,
    Specifier = 42,
    Variability = 44,
    TimeSamples = 46,
    DoubleVector = 48,
}

#[derive(Clone, Copy)]
enum Spec {
    Attribute = 1,
    Prim = 6,
    PseudoRoot = 7,
    Relationship = 8,
}

const PREPENDED: u8 = 1 << 5;
const EXPLICIT: u8 = 1 | 1 << 1;

fn inline(ty: Type, payload: u64) -> u64 {
    (ty as u64) << 48 | 1 << 62 | payload & ((1 << 48) - 1)
}

fn heap(ty: Type, offset: u64, array: bool) -> u64 {
    (ty as u64) << 48 | u64::from(array) << 63 | offset & ((1 << 48) - 1)
}

/// The common delta, then two code bits per value, then the other deltas.
fn code_ints(deltas: impl Iterator<Item = i64> + Clone, len: usize, wide: bool) -> Vec<u8> {
    if len == 0 {
        return Vec::new();
    }
    let mut near = (len >= 1 << 14).then(|| vec![0u32; 1 << 16]);
    let mut sparse = rustc_hash::FxHashMap::<i64, u32>::default();
    for d in deltas.clone() {
        if let (Some(near), Ok(d)) = (near.as_mut(), i16::try_from(d)) {
            near[usize::from(d as u16)] += 1;
        } else {
            *sparse.entry(d).or_default() += 1;
        }
    }
    let mut common = (0i64, 0u32);
    let candidates = near
        .as_deref()
        .unwrap_or_default()
        .iter()
        .enumerate()
        .map(|(i, &n)| (i64::from(i as u16 as i16), n))
        .chain(sparse);
    for (value, count) in candidates {
        if count > common.1 || count == common.1 && value < common.0 {
            common = (value, count);
        }
    }
    let common = common.0;
    let width = if wide { 8 } else { 4 };
    let codes = width;
    let mut out = Vec::with_capacity(width + len.div_ceil(4) + len * 2);
    out.extend_from_slice(&common.to_le_bytes()[..width]);
    out.resize(width + len.div_ceil(4), 0);
    let (small, medium) = if wide { (2, 4) } else { (1, 2) };
    let fits = |d: i64, bytes: usize| {
        let bits = bytes as u32 * 8 - 1;
        d >= -(1i64 << bits) && d < (1i64 << bits)
    };
    for (i, d) in deltas.enumerate() {
        let (code, bytes) = if d == common {
            (0u8, 0)
        } else if fits(d, small) {
            (1, small)
        } else if fits(d, medium) {
            (2, medium)
        } else {
            (3, width)
        };
        out[codes + i / 4] |= code << (2 * (i % 4));
        out.extend_from_slice(&d.to_le_bytes()[..bytes]);
    }
    out
}

fn code_i32(values: impl ExactSizeIterator<Item = i32> + Clone) -> Vec<u8> {
    let len = values.len();
    let deltas = values.scan(0i32, |previous, value| {
        Some(i64::from(value.wrapping_sub(std::mem::replace(previous, value))))
    });
    code_ints(deltas, len, false)
}

fn code_i64(values: &[i64]) -> Vec<u8> {
    let deltas = values.iter().copied().scan(0i64, |previous, value| {
        Some(value.wrapping_sub(std::mem::replace(previous, value)))
    });
    code_ints(deltas, values.len(), true)
}

/// `TfFastCompression` framing: a zero chunk count, then one LZ4 block.
fn lz4(input: &[u8]) -> Vec<u8> {
    let mut out = vec![0; 1 + lz4_flex::block::get_maximum_output_size(input.len())];
    let written = lz4_flex::block::compress_into(input, &mut out[1..]).unwrap_or_default();
    out.truncate(1 + written);
    out
}

fn half(v: f32) -> u16 {
    let x = v.to_bits();
    let sign = ((x >> 16) & 0x8000) as u16;
    let exponent = ((x >> 23) & 0xff) as i32;
    let mantissa = x & 0x007f_ffff;
    if exponent == 0xff {
        return sign | 0x7c00 | if mantissa != 0 { 0x200 | (mantissa >> 13) as u16 } else { 0 };
    }
    let e = exponent - 127 + 15;
    if e >= 0x1f {
        return sign | 0x7c00;
    }
    if e <= 0 {
        if e < -10 {
            return sign;
        }
        let m = mantissa | 0x0080_0000;
        let shift = (14 - e) as u32;
        let rounded = (m + (1 << (shift - 1)) - 1 + ((m >> shift) & 1)) >> shift;
        return sign | rounded as u16;
    }
    let rounded = (((e as u32) << 23 | mantissa) + 0x0fff + ((mantissa >> 13) & 1)) >> 13;
    sign | rounded as u16
}

/// The large integer arrays of the layer, by the address of their first value.
fn large_arrays<'a>(prims: &'a [Prim<'_>], out: &mut Vec<(usize, IntArray<'a>)>) {
    let mut push = |value: &'a Value<'_>| match value {
        Value::Ints(v) if v.len() >= COMPRESS_FROM => out.push((v.as_ptr() as usize, IntArray::Narrow(v))),
        Value::Int64s(v) if v.len() >= COMPRESS_FROM => out.push((v.as_ptr() as usize, IntArray::Wide(v))),
        _ => {}
    };
    for prim in prims {
        for (_, property) in &prim.props {
            if let Property::Attribute(a) = property {
                a.value.iter().for_each(&mut push);
                a.samples.iter().for_each(|(_, v)| push(v));
            }
        }
    }
    for prim in prims {
        large_arrays(&prim.children, out);
    }
}

enum IntArray<'a> {
    Narrow(&'a [i32]),
    Wide(&'a [i64]),
}

struct Writer<'w, W: Write + Seek> {
    out: &'w mut W,
    pos: u64,
    tokens: Vec<String>,
    token_ids: HashMap<String, u32>,
    strings: Vec<u32>,
    string_ids: HashMap<u32, u32>,
    fields: Vec<(u32, u64)>,
    field_ids: HashMap<(u32, u64), u32>,
    field_sets: Vec<u32>,
    specs: Vec<(u32, u32, u32)>,
    elements: Vec<i32>,
    jumps: Vec<i32>,
    paths: HashMap<String, u32>,
    compressed: HashMap<usize, Vec<u8>>,
}

impl<W: Write + Seek> Writer<'_, W> {
    fn bytes(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.out.write_all(bytes)?;
        self.pos += bytes.len() as u64;
        Ok(())
    }

    fn u64(&mut self, v: u64) -> io::Result<()> {
        self.bytes(&v.to_le_bytes())
    }

    fn align(&mut self) -> io::Result<()> {
        let pad = self.pos.next_multiple_of(8) - self.pos;
        self.bytes(&[0; 8][..pad as usize])
    }

    fn token(&mut self, text: &str) -> u32 {
        if let Some(&id) = self.token_ids.get(text) {
            return id;
        }
        let id = self.tokens.len() as u32;
        self.tokens.push(text.to_owned());
        self.token_ids.insert(text.to_owned(), id);
        id
    }

    fn string(&mut self, text: &str) -> u32 {
        let token = self.token(text);
        *self.string_ids.entry(token).or_insert_with(|| {
            self.strings.push(token);
            self.strings.len() as u32 - 1
        })
    }

    fn path(&self, path: &str) -> io::Result<u32> {
        self.paths
            .get(path)
            .copied()
            .ok_or_else(|| io::Error::other(format!("USD path <{path}> is not in the layer")))
    }

    /// A value of fixed size written once, aligned.
    fn pod(&mut self, ty: Type, bytes: &[u8]) -> io::Result<u64> {
        self.align()?;
        let offset = self.pos;
        self.bytes(bytes)?;
        Ok(heap(ty, offset, false))
    }

    fn array(&mut self, ty: Type, count: usize, bytes: &[u8]) -> io::Result<u64> {
        self.align()?;
        let offset = self.pos;
        self.u64(count as u64)?;
        self.bytes(bytes)?;
        Ok(heap(ty, offset, true))
    }

    fn indices(&mut self, ty: Type, array: bool, ids: &[u32]) -> io::Result<u64> {
        self.align()?;
        let offset = self.pos;
        self.u64(ids.len() as u64)?;
        self.bytes(bytemuck::cast_slice(ids))?;
        Ok(heap(ty, offset, array))
    }

    fn coded(&mut self, ty: Type, count: usize, key: usize) -> io::Result<u64> {
        let data = self
            .compressed
            .remove(&key)
            .ok_or_else(|| io::Error::other("an integer array was not coded"))?;
        self.align()?;
        let offset = self.pos;
        self.u64(count as u64)?;
        self.u64(data.len() as u64)?;
        self.bytes(&data)?;
        // The same slice may be written again for another property.
        self.compressed.insert(key, data);
        Ok(heap(ty, offset, true) | 1 << 61)
    }

    fn value(&mut self, value: &Value<'_>) -> io::Result<u64> {
        use bytemuck::{bytes_of, cast_slice};
        Ok(match value {
            Value::Bool(v) => inline(Type::Bool, u64::from(*v)),
            Value::Int(v) => inline(Type::Int, u64::from(*v as u32)),
            Value::Float(v) => inline(Type::Float, u64::from(v.to_bits())),
            Value::Double(v) => self.pod(Type::Double, &v.to_le_bytes())?,
            Value::Token(v) => {
                let id = self.token(v);
                inline(Type::Token, u64::from(id))
            }
            Value::String(v) => {
                let id = self.string(v);
                inline(Type::String, u64::from(id))
            }
            Value::Asset(v) => {
                let id = self.token(v);
                inline(Type::AssetPath, u64::from(id))
            }
            Value::Float2(v) => self.pod(Type::Vec2f, cast_slice(v))?,
            Value::Float3(v) => self.pod(Type::Vec3f, cast_slice(v))?,
            Value::Float4(v) => self.pod(Type::Vec4f, cast_slice(v))?,
            Value::Double2(v) => self.pod(Type::Vec2d, cast_slice(v))?,
            Value::Double3(v) => self.pod(Type::Vec3d, cast_slice(v))?,
            Value::Double4(v) => self.pod(Type::Vec4d, cast_slice(v))?,
            Value::Int2(v) => self.pod(Type::Vec2i, cast_slice(v))?,
            Value::Int3(v) => self.pod(Type::Vec3i, cast_slice(v))?,
            Value::Int4(v) => self.pod(Type::Vec4i, cast_slice(v))?,
            Value::Quatf([w, x, y, z]) => self.pod(Type::Quatf, bytes_of(&[*x, *y, *z, *w]))?,
            Value::Matrix(m) => self.pod(Type::Matrix4d, cast_slice(m.as_slice()))?,
            Value::Bools(v) => {
                let bytes: Vec<u8> = v.iter().map(|&b| u8::from(b)).collect();
                self.array(Type::Bool, v.len(), &bytes)?
            }
            Value::Ints(v) if v.len() >= COMPRESS_FROM => self.coded(Type::Int, v.len(), v.as_ptr() as usize)?,
            Value::Ints(v) => self.array(Type::Int, v.len(), cast_slice(v))?,
            Value::Int64s(v) if v.len() >= COMPRESS_FROM => self.coded(Type::Int64, v.len(), v.as_ptr() as usize)?,
            Value::Int64s(v) => self.array(Type::Int64, v.len(), cast_slice(v))?,
            Value::Floats(v) => self.array(Type::Float, v.len(), cast_slice(v))?,
            Value::Doubles(v) => self.array(Type::Double, v.len(), cast_slice(v))?,
            Value::Float2s(v) => self.array(Type::Vec2f, v.len(), cast_slice(v.as_flattened()))?,
            Value::Float3s(v) => self.array(Type::Vec3f, v.len(), cast_slice(v.as_flattened()))?,
            Value::Float4s(v) => self.array(Type::Vec4f, v.len(), cast_slice(v.as_flattened()))?,
            Value::Quatfs(v) => {
                let rows: Vec<f32> = v.iter().flat_map(|&[w, x, y, z]| [x, y, z, w]).collect();
                self.array(Type::Quatf, v.len(), cast_slice(&rows))?
            }
            Value::Half3s(v) => {
                let rows: Vec<u16> = v.iter().flat_map(|r| r.map(half)).collect();
                self.array(Type::Vec3h, v.len(), cast_slice(&rows))?
            }
            Value::Matrices(v) => self.array(Type::Matrix4d, v.len(), cast_slice(v.as_flattened()))?,
            Value::Tokens(v) => {
                let ids: Vec<u32> = v.iter().map(|t| self.token(t)).collect();
                self.indices(Type::Token, true, &ids)?
            }
            Value::Strings(v) => {
                let ids: Vec<u32> = v.iter().map(|t| self.string(t)).collect();
                self.indices(Type::String, true, &ids)?
            }
        })
    }

    fn time_samples(&mut self, samples: &[(f64, Value<'_>)]) -> io::Result<u64> {
        let reps = samples
            .iter()
            .map(|(_, v)| self.value(v))
            .collect::<io::Result<Vec<_>>>()?;
        self.align()?;
        let times_at = self.pos;
        self.u64(samples.len() as u64)?;
        for (time, _) in samples {
            self.bytes(&time.to_le_bytes())?;
        }
        let offset = self.pos;
        self.u64(8)?;
        self.u64(heap(Type::DoubleVector, times_at, false))?;
        self.u64(8)?;
        self.u64(reps.len() as u64)?;
        self.bytes(bytemuck::cast_slice(&reps))?;
        Ok(heap(Type::TimeSamples, offset, false))
    }

    fn path_list(&mut self, header: u8, targets: &[String]) -> io::Result<u64> {
        let ids = targets
            .iter()
            .map(|t| self.path(t))
            .collect::<io::Result<Vec<_>>>()?;
        let offset = self.pos;
        self.bytes(&[header])?;
        self.u64(ids.len() as u64)?;
        self.bytes(bytemuck::cast_slice(&ids))?;
        Ok(heap(Type::PathListOp, offset, false))
    }

    fn field(&mut self, name: &str, rep: u64) {
        let token = self.token(name);
        let next = self.fields.len() as u32;
        let index = *self.field_ids.entry((token, rep)).or_insert(next);
        if index == next {
            self.fields.push((token, rep));
        }
        self.field_sets.push(index);
    }

    fn spec(&mut self, path: u32, ty: Spec, fields: Vec<(&str, u64)>) {
        let set = self.field_sets.len() as u32;
        for (name, rep) in fields {
            self.field(name, rep);
        }
        self.field_sets.push(u32::MAX);
        self.specs.push((path, set, ty as u32));
    }

    fn token_vector(&mut self, names: &[&str]) -> io::Result<u64> {
        let ids: Vec<u32> = names.iter().map(|n| self.token(n)).collect();
        self.indices(Type::TokenVector, false, &ids)
    }

    /// Number every path in depth-first order: a prim, its properties, its
    /// children. `jumps` leads to the next sibling.
    fn number(&mut self, prim: &Prim<'_>, parent: &str, sibling: bool) {
        let path = format!("{parent}/{}", prim.name);
        let at = self.elements.len();
        self.paths.insert(path.clone(), at as u32);
        let element = self.token(&prim.name) as i32;
        self.elements.push(element);
        self.jumps.push(0);
        for (i, (name, _)) in prim.props.iter().enumerate() {
            self.paths.insert(format!("{path}.{name}"), self.elements.len() as u32);
            let element = self.token(name) as i32;
            self.elements.push(-element);
            let more = i + 1 < prim.props.len() || !prim.children.is_empty();
            self.jumps.push(if more { 0 } else { -2 });
        }
        for (i, child) in prim.children.iter().enumerate() {
            self.number(child, &path, i + 1 < prim.children.len());
        }
        let size = (self.elements.len() - at) as i32;
        self.jumps[at] = match (size > 1, sibling) {
            (true, true) => size,
            (true, false) => -1,
            (false, true) => 0,
            (false, false) => -2,
        };
    }

    fn attribute(&mut self, path: u32, a: &Attribute<'_>) -> io::Result<()> {
        let mut fields = Vec::new();
        let ty = self.token(a.type_name);
        fields.push(("typeName", inline(Type::Token, u64::from(ty))));
        if a.custom {
            fields.push(("custom", inline(Type::Bool, 1)));
        }
        if a.uniform {
            fields.push(("variability", inline(Type::Variability, 1)));
        }
        if let Some(value) = &a.value {
            let rep = self.value(value)?;
            fields.push(("default", rep));
        }
        if !a.samples.is_empty() {
            let rep = self.time_samples(&a.samples)?;
            fields.push(("timeSamples", rep));
        }
        if let Some(source) = &a.connect {
            let rep = self.path_list(EXPLICIT, std::slice::from_ref(source))?;
            fields.push(("connectionPaths", rep));
        }
        if let Some(mode) = a.interpolation {
            let id = self.token(mode);
            fields.push(("interpolation", inline(Type::Token, u64::from(id))));
        }
        if let Some(size) = a.element_size {
            fields.push(("elementSize", inline(Type::Int, u64::from(size as u32))));
        }
        if let Some(space) = a.color_space {
            let id = self.token(space);
            fields.push(("colorSpace", inline(Type::Token, u64::from(id))));
        }
        self.spec(path, Spec::Attribute, fields);
        Ok(())
    }

    fn custom_data(&mut self) -> io::Result<u64> {
        // `{ Blender: { generated: true } }`, nested values addressed forward.
        let generated = self.string("generated");
        self.align()?;
        let inner = self.pos;
        self.u64(1)?;
        self.bytes(&generated.to_le_bytes())?;
        self.u64(8)?;
        self.u64(inline(Type::Bool, 1))?;
        let blender = self.string("Blender");
        self.align()?;
        let outer = self.pos;
        self.u64(1)?;
        self.bytes(&blender.to_le_bytes())?;
        self.u64(8)?;
        self.u64(heap(Type::Dictionary, inner, false))?;
        Ok(heap(Type::Dictionary, outer, false))
    }

    fn prim(&mut self, prim: &Prim<'_>, parent: &str) -> io::Result<()> {
        let path = format!("{parent}/{}", prim.name);
        let id = self.path(&path)?;
        let mut fields = vec![("specifier", inline(Type::Specifier, 0))];
        if !prim.type_name.is_empty() {
            let token = self.token(prim.type_name);
            fields.push(("typeName", inline(Type::Token, u64::from(token))));
        }
        if !prim.apis.is_empty() {
            let ids: Vec<u32> = prim.apis.iter().map(|a| self.token(a)).collect();
            let offset = self.pos;
            self.bytes(&[PREPENDED])?;
            self.u64(ids.len() as u64)?;
            self.bytes(bytemuck::cast_slice(&ids))?;
            fields.push(("apiSchemas", heap(Type::TokenListOp, offset, false)));
        }
        if let Some(active) = prim.active {
            fields.push(("active", inline(Type::Bool, u64::from(active))));
        }
        if prim.instanceable {
            fields.push(("instanceable", inline(Type::Bool, 1)));
        }
        if !prim.references.is_empty() {
            let asset = self.string("");
            let targets = prim
                .references
                .iter()
                .map(|t| self.path(t))
                .collect::<io::Result<Vec<_>>>()?;
            let offset = self.pos;
            self.bytes(&[PREPENDED])?;
            self.u64(targets.len() as u64)?;
            for target in targets {
                self.bytes(&asset.to_le_bytes())?;
                self.bytes(&target.to_le_bytes())?;
                // Layer offset 0, scale 1, and no custom data.
                self.bytes(&0f64.to_le_bytes())?;
                self.bytes(&1f64.to_le_bytes())?;
                self.u64(0)?;
            }
            fields.push(("references", heap(Type::ReferenceListOp, offset, false)));
        }
        if prim.generated {
            let rep = self.custom_data()?;
            fields.push(("customData", rep));
        }
        if let Some(name) = &prim.display_name {
            let id = self.string(name);
            fields.push(("displayName", inline(Type::String, u64::from(id))));
        }
        if !prim.children.is_empty() {
            let names: Vec<&str> = prim.children.iter().map(|c| c.name.as_str()).collect();
            let rep = self.token_vector(&names)?;
            fields.push(("primChildren", rep));
        }
        if !prim.props.is_empty() {
            let names: Vec<&str> = prim.props.iter().map(|(n, _)| n.as_str()).collect();
            let rep = self.token_vector(&names)?;
            fields.push(("properties", rep));
        }
        self.spec(id, Spec::Prim, fields);
        for (name, property) in &prim.props {
            let id = self.path(&format!("{path}.{name}"))?;
            match property {
                Property::Attribute(a) => self.attribute(id, a)?,
                Property::Relationship { targets, prepend } => {
                    let header = if *prepend { PREPENDED } else { EXPLICIT };
                    let rep = self.path_list(header, targets)?;
                    let fields = vec![("targetPaths", rep), ("variability", inline(Type::Variability, 1))];
                    self.spec(id, Spec::Relationship, fields);
                }
            }
        }
        for child in &prim.children {
            self.prim(child, &path)?;
        }
        Ok(())
    }

    fn block(&mut self, data: &[u8]) -> io::Result<()> {
        self.u64(data.len() as u64)?;
        self.bytes(data)
    }

    fn ints(&mut self, values: impl ExactSizeIterator<Item = i32> + Clone) -> io::Result<()> {
        let data = lz4(&code_i32(values));
        self.block(&data)
    }

    fn tables(&mut self) -> io::Result<()> {
        let mut sections = Vec::new();
        let mut start = self.pos;
        let mut end = |w: &mut Self, name: &'static str| {
            sections.push((name, start, w.pos - start));
            start = w.pos;
        };
        let mut text = Vec::new();
        for token in &self.tokens {
            text.extend_from_slice(token.as_bytes());
            text.push(0);
        }
        self.u64(self.tokens.len() as u64)?;
        self.u64(text.len() as u64)?;
        let data = lz4(&text);
        self.block(&data)?;
        end(self, "TOKENS");
        let strings = std::mem::take(&mut self.strings);
        self.u64(strings.len() as u64)?;
        self.bytes(bytemuck::cast_slice(&strings))?;
        end(self, "STRINGS");
        let fields = std::mem::take(&mut self.fields);
        self.u64(fields.len() as u64)?;
        self.ints(fields.iter().map(|&(t, _)| t as i32))?;
        let reps: Vec<u64> = fields.iter().map(|&(_, r)| r).collect();
        let data = lz4(bytemuck::cast_slice(&reps));
        self.block(&data)?;
        end(self, "FIELDS");
        let sets = std::mem::take(&mut self.field_sets);
        self.u64(sets.len() as u64)?;
        self.ints(sets.iter().map(|&i| i as i32))?;
        end(self, "FIELDSETS");
        let elements = std::mem::take(&mut self.elements);
        let jumps = std::mem::take(&mut self.jumps);
        self.u64(elements.len() as u64)?;
        self.u64(elements.len() as u64)?;
        self.ints(0..elements.len() as i32)?;
        self.ints(elements.iter().copied())?;
        self.ints(jumps.iter().copied())?;
        end(self, "PATHS");
        let specs = std::mem::take(&mut self.specs);
        self.u64(specs.len() as u64)?;
        self.ints(specs.iter().map(|s| s.0 as i32))?;
        self.ints(specs.iter().map(|s| s.1 as i32))?;
        self.ints(specs.iter().map(|s| s.2 as i32))?;
        end(self, "SPECS");
        let toc = self.pos;
        self.u64(sections.len() as u64)?;
        for (name, start, size) in sections {
            let mut row = [0u8; 16];
            row[..name.len()].copy_from_slice(name.as_bytes());
            self.bytes(&row)?;
            self.u64(start)?;
            self.u64(size)?;
        }
        let end_of_file = self.pos;
        self.out.seek(SeekFrom::Start(0))?;
        let mut header = [0u8; HEADER as usize];
        header[..8].copy_from_slice(b"PXR-USDC");
        header[9] = 8;
        header[16..24].copy_from_slice(&toc.to_le_bytes());
        self.out.write_all(&header)?;
        self.out.seek(SeekFrom::Start(end_of_file))?;
        Ok(())
    }
}

/// Write `layer` to `out`, which must be empty and positioned at its start.
pub(in super::super) fn write(layer: &Layer<'_>, out: &mut (impl Write + Seek)) -> io::Result<()> {
    let mut arrays = Vec::new();
    large_arrays(&layer.prims, &mut arrays);
    let compressed: HashMap<usize, Vec<u8>> = arrays
        .into_par_iter()
        .map(|(key, array)| {
            let coded = match array {
                IntArray::Narrow(v) => code_i32(v.iter().copied()),
                IntArray::Wide(v) => code_i64(v),
            };
            (key, lz4(&coded))
        })
        .collect();
    let mut w = Writer {
        out,
        pos: 0,
        tokens: Vec::new(),
        token_ids: HashMap::new(),
        strings: Vec::new(),
        string_ids: HashMap::new(),
        fields: Vec::new(),
        field_ids: HashMap::new(),
        field_sets: Vec::new(),
        specs: Vec::new(),
        elements: Vec::new(),
        jumps: Vec::new(),
        paths: HashMap::new(),
        compressed,
    };
    // Index 0 is a token no property may name: a property element is negated.
    w.token(";-)");
    w.bytes(&[0; HEADER as usize])?;
    let empty = w.token("") as i32;
    w.elements.push(empty);
    w.jumps.push(if layer.prims.is_empty() { -2 } else { -1 });
    for (i, prim) in layer.prims.iter().enumerate() {
        w.number(prim, "", i + 1 < layer.prims.len());
    }
    let mut fields = Vec::new();
    let names: Vec<&str> = layer.prims.iter().map(|p| p.name.as_str()).collect();
    let rep = w.token_vector(&names)?;
    fields.push(("primChildren", rep));
    if !layer.default_prim.is_empty() {
        let id = w.token(&layer.default_prim);
        fields.push(("defaultPrim", inline(Type::Token, u64::from(id))));
    }
    if !layer.documentation.is_empty() {
        let id = w.string(&layer.documentation);
        fields.push(("documentation", inline(Type::String, u64::from(id))));
    }
    let rep = w.pod(Type::Double, &layer.meters_per_unit.to_le_bytes())?;
    fields.push(("metersPerUnit", rep));
    let id = w.token(layer.up_axis);
    fields.push(("upAxis", inline(Type::Token, u64::from(id))));
    if let Some((rate, start, end)) = layer.timing {
        for (name, value) in [("timeCodesPerSecond", rate), ("framesPerSecond", rate), ("startTimeCode", start), ("endTimeCode", end)] {
            let rep = w.pod(Type::Double, &value.to_le_bytes())?;
            fields.push((name, rep));
        }
    }
    w.spec(0, Spec::PseudoRoot, fields);
    for prim in &layer.prims {
        w.prim(prim, "")?;
    }
    w.tables()
}
