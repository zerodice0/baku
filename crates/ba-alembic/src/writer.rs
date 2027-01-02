use crate::{
    Attribute, Curves, Error, Geometry, Mesh, Points, Result, Scope, Values, basis,
    convert_vectors,
    ogawa::DATA,
    to_abc_point, validate_counts, x_rotation,
};
use glam::DMat4;
use rustc_hash::FxHashMap;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    io::{Cursor, Seek, SeekFrom, Write},
};

/// One Alembic user property: Blender writes ID properties as array
/// properties and its own tags as scalars.
#[derive(Clone, Debug, PartialEq)]
pub struct UserProperty {
    pub name: String,
    pub value: UserValue,
    pub scalar: bool,
}
#[derive(Clone, Debug, PartialEq)]
pub enum UserValue {
    Bools(Vec<bool>),
    Ints(Vec<i32>),
    Doubles(Vec<f64>),
    Strings(Vec<String>),
}

#[derive(Clone, Debug, Default)]
pub struct ExportNode {
    pub name: String,
    pub shape_name: String,
    pub parent: Option<usize>,
    pub transforms: Vec<DMat4>,
    pub hidden: Vec<bool>,
    pub shapes: Vec<Geometry>,
    pub extra_shapes: Vec<(String, Vec<Geometry>)>,
    pub properties: Vec<UserProperty>,
    pub shape_properties: Vec<UserProperty>,
    /// Full path of an earlier shape object that this node's shape instances.
    pub instance: Option<(String, &'static str)>,
    /// Geometry already written with [`Encoder::push`]; `shapes` and
    /// `extra_shapes` are only the input of [`encode`].
    pub stream: ShapeStream,
    pub extra_streams: Vec<(String, ShapeStream)>,
}
#[derive(Clone, Debug)]
pub struct Sampling {
    pub cycle: f64,
    pub times: Vec<f64>,
}
/// One sample written to the archive.
#[derive(Clone, Copy, Debug)]
struct Stored {
    offset: u64,
    hash: [u8; 16],
    len: u64,
}
enum Data {
    Raw(Vec<u8>),
    Written(Stored),
}
#[derive(Clone, Debug)]
struct Track {
    name: String,
    meta: String,
    body: Body,
}
#[derive(Clone, Debug)]
enum Body {
    Group(Vec<Track>),
    Sample {
        pod: u8,
        extent: u8,
        array: bool,
        /// False for a property written once, without time sampling.
        sampled: bool,
        data: Vec<Stored>,
    },
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shape {
    Mesh { subd: bool },
    Curves,
    Points,
    Camera,
}
/// The samples of one shape object. Their values are already in the archive;
/// this keeps where, so the property headers can be written at the end.
#[derive(Clone, Debug, Default)]
pub struct ShapeStream {
    samples: usize,
    shape: Option<Shape>,
    tracks: Vec<Track>,
    face_sets: BTreeMap<String, Vec<Stored>>,
}

impl ShapeStream {
    fn next_index(&self) -> Result<usize> {
        if self.samples >= 1 << 19 {
            return Err(Error::Invalid("invalid number of samples"));
        }
        Ok(self.samples)
    }

    /// Append references to the last sample without reading or encoding its geometry again.
    /// Returns false if the stream has no samples yet.
    pub fn repeat_last(&mut self) -> Result<bool> {
        if self.next_index()? == 0 {
            return Ok(false);
        }
        fn repeat(tracks: &mut [Track]) {
            for track in tracks {
                match &mut track.body {
                    Body::Group(children) => repeat(children),
                    Body::Sample { sampled: true, data, .. } => data.push(*data.last().unwrap()),
                    Body::Sample { .. } => {}
                }
            }
        }
        repeat(&mut self.tracks);
        for data in self.face_sets.values_mut() {
            data.push(*data.last().unwrap());
        }
        self.samples += 1;
        Ok(true)
    }
}
struct Writer<W> {
    out: W,
    pos: u64,
    data: HashMap<[u8; 16], u64>,
    meta: Vec<u8>,
    meta_ids: HashMap<String, u8>,
    maxima: [u32; 3],
    pack_uv: bool,
}
struct Property {
    name: String,
    meta: String,
    #[allow(clippy::type_complexity)]
    kind: Kind,
}
enum Kind {
    Group(Vec<Property>),
    Sample {
        pod: u8,
        extent: u8,
        array: bool,
        time: u8,
        data: Vec<Data>,
    },
}
impl Property {
    fn group(name: &str, meta: &str, children: Vec<Self>) -> Self {
        Self {
            name: name.into(),
            meta: meta.into(),
            kind: Kind::Group(children),
        }
    }
    fn s(name: &str, meta: &str, pod: u8, extent: u8, time: u8, data: Vec<Vec<u8>>) -> Self {
        Self {
            name: name.into(),
            meta: meta.into(),
            kind: Kind::Sample {
                pod,
                extent,
                array: false,
                time,
                data: data.into_iter().map(Data::Raw).collect(),
            },
        }
    }
    fn a(name: &str, meta: &str, pod: u8, extent: u8, time: u8, data: Vec<Vec<u8>>) -> Self {
        Self {
            name: name.into(),
            meta: meta.into(),
            kind: Kind::Sample {
                pod,
                extent,
                array: true,
                time,
                data: data.into_iter().map(Data::Raw).collect(),
            },
        }
    }
}
fn words(values: impl IntoIterator<Item = [u8; 4]>) -> Vec<u8> {
    let values = values.into_iter();
    let mut out = Vec::with_capacity(values.size_hint().0 * 4);
    for word in values {
        out.extend_from_slice(&word);
    }
    out
}
fn u32s(values: impl IntoIterator<Item = u32>) -> Vec<u8> {
    words(values.into_iter().map(u32::to_le_bytes))
}
fn f32s(values: impl IntoIterator<Item = f32>) -> Vec<u8> {
    words(values.into_iter().map(f32::to_le_bytes))
}
fn f64s(values: impl IntoIterator<Item = f64>) -> Vec<u8> {
    values.into_iter().flat_map(f64::to_le_bytes).collect()
}
fn hash(raw: &[u8]) -> [u8; 16] {
    blake3::hash(raw).as_bytes()[..16].try_into().unwrap()
}

impl<W: Write + Seek> Writer<W> {
    fn append(&mut self, parts: &[&[u8]]) -> Result<u64> {
        let offset = self.pos;
        for part in parts {
            self.out.write_all(part)?;
            self.pos += part.len() as u64;
        }
        Ok(offset)
    }
    fn raw(&mut self, raw: &[u8]) -> Result<u64> {
        if raw.is_empty() {
            return Ok(DATA);
        }
        Ok(self.append(&[&(raw.len() as u64).to_le_bytes(), raw])? | DATA)
    }
    /// Write one property sample, once for equal contents.
    fn sample(&mut self, raw: &[u8], array: bool) -> Result<Stored> {
        let digest = hash(raw);
        let offset = if raw.is_empty() && array {
            DATA
        } else if let Some(&offset) = self.data.get(&digest) {
            offset
        } else {
            let offset = self.append(&[&((raw.len() + 16) as u64).to_le_bytes(), &digest, raw])? | DATA;
            self.data.insert(digest, offset);
            offset
        };
        Ok(Stored { offset, hash: digest, len: raw.len() as u64 })
    }
    fn group(&mut self, children: &[u64]) -> Result<u64> {
        if children.is_empty() {
            return Ok(0);
        }
        if children.len() > 1 << 20 {
            return Err(Error::Invalid("too many group children"));
        }
        let mut block = Vec::with_capacity((children.len() + 1) * 8);
        block.extend_from_slice(&(children.len() as u64).to_le_bytes());
        for child in children {
            block.extend_from_slice(&child.to_le_bytes());
        }
        self.append(&[&block])
    }
    /// Append one time sample of a shape's properties to `tracks`.
    fn record(&mut self, tracks: &mut Vec<Track>, properties: Vec<Property>, index: usize) -> Result<()> {
        let mut at = 0;
        for Property { name, meta, kind } in properties {
            let found = tracks.iter().position(|t| t.name == name);
            match kind {
                Kind::Group(children) => {
                    let i = found.unwrap_or_else(|| {
                        tracks.insert(at, Track { name, meta, body: Body::Group(Vec::new()) });
                        at
                    });
                    let Body::Group(existing) = &mut tracks[i].body else {
                        return Err(Error::Invalid("animated geometry parameter changed type"));
                    };
                    self.record(existing, children, index)?;
                    at = i + 1;
                }
                Kind::Sample { pod, extent, array, time, mut data } => {
                    // Only the first sample writes a property without sampling.
                    if time == 0 && index > 0 {
                        continue;
                    }
                    let Some(Data::Raw(raw)) = data.pop() else {
                        return Err(Error::Invalid("invalid number of samples"));
                    };
                    let stored = self.sample(&raw, array)?;
                    let i = match found {
                        Some(i) => i,
                        None => {
                            let mut data = Vec::new();
                            for _ in 0..index {
                                data.push(self.sample(&[], array)?);
                            }
                            let body = Body::Sample { pod, extent, array, sampled: time != 0, data };
                            tracks.insert(at, Track { name, meta, body });
                            at
                        }
                    };
                    match &mut tracks[i].body {
                        Body::Sample { pod: p, extent: e, array: a, data, .. }
                            if (*p, *e, *a) == (pod, extent, array) =>
                        {
                            data.push(stored);
                        }
                        _ => return Err(Error::Invalid("animated geometry parameter changed type or extent")),
                    }
                    at = i + 1;
                }
            }
        }
        Ok(())
    }
    /// Give every sampled property that this sample lacks an empty value.
    fn pad(&mut self, tracks: &mut [Track], count: usize) -> Result<()> {
        for track in tracks {
            match &mut track.body {
                Body::Group(children) => self.pad(children, count)?,
                Body::Sample { array, sampled: true, data, .. } => {
                    while data.len() < count {
                        data.push(self.sample(&[], *array)?);
                    }
                }
                Body::Sample { .. } => {}
            }
        }
        Ok(())
    }
    fn push(&mut self, stream: &mut ShapeStream, geometry: &Geometry) -> Result<()> {
        let index = stream.next_index()?;
        let (shape, properties) = match geometry {
            Geometry::Mesh(m) => (Shape::Mesh { subd: m.subd }, mesh_props(&[m], 2, self.pack_uv)?),
            Geometry::Curves(c) => (Shape::Curves, curve_props(&[c], 2)?),
            Geometry::Points(p) => (Shape::Points, point_props(&[p], 2)?),
            Geometry::Camera(c) => (Shape::Camera, vec![Property::s(".core", "", 11, 16, 2, vec![f64s(*c)])]),
        };
        if *stream.shape.get_or_insert(shape) != shape {
            return Err(Error::Invalid("animated object changed geometry schema"));
        }
        self.record(&mut stream.tracks, properties, index)?;
        self.pad(&mut stream.tracks, index + 1)?;
        if let Geometry::Mesh(mesh) = geometry {
            for (name, faces) in &mesh.face_sets {
                if !stream.face_sets.contains_key(name) {
                    let mut data = Vec::new();
                    for _ in 0..index {
                        data.push(self.sample(&[], true)?);
                    }
                    stream.face_sets.insert(name.clone(), data);
                }
                let stored = self.sample(&u32s(faces.iter().copied()), true)?;
                if let Some(data) = stream.face_sets.get_mut(name)
                    && data.len() == index
                {
                    data.push(stored);
                }
            }
            for data in stream.face_sets.values_mut() {
                if data.len() == index {
                    data.push(self.sample(&[], true)?);
                }
            }
        }
        stream.samples += 1;
        Ok(())
    }
    fn meta_index(&mut self, meta: &str) -> u8 {
        if meta.is_empty() {
            0
        } else if let Some(&id) = self.meta_ids.get(meta) {
            id
        } else if meta.len() < 256 && self.meta_ids.len() < 254 {
            let id = (self.meta_ids.len() + 1) as u8;
            self.meta.push(meta.len() as u8);
            self.meta.extend_from_slice(meta.as_bytes());
            self.meta_ids.insert(meta.to_owned(), id);
            id
        } else {
            255
        }
    }
    fn props(&mut self, properties: Vec<Property>) -> Result<(u64, [u8; 16])> {
        if properties.is_empty() {
            return Ok((0, hash(&[])));
        }
        let mut headers = Vec::new();
        let mut handles = Vec::with_capacity(properties.len() + 1);
        let mut digest = blake3::Hasher::new();
        for Property { name, meta, kind } in properties {
            if name.is_empty() || name.len() > 4096 || meta.len() > 1 << 20 {
                return Err(Error::Invalid("invalid property name or metadata length"));
            }
            let mi = self.meta_index(&meta);
            let mut info = (u32::from(mi) << 20) | (2 << 2);
            let handle = match kind {
                Kind::Group(children) => {
                    headers.extend_from_slice(&info.to_le_bytes());
                    let (handle, sub) = self.props(children)?;
                    digest.update(&sub);
                    handle
                }
                Kind::Sample {
                    pod,
                    extent,
                    array,
                    time,
                    data,
                } => {
                    if data.is_empty() || data.len() > 1 << 19 {
                        return Err(Error::Invalid("invalid number of samples"));
                    }
                    let data = data
                        .into_iter()
                        .map(|d| match d {
                            Data::Raw(raw) => self.sample(&raw, array),
                            Data::Written(stored) => Ok(stored),
                        })
                        .collect::<Result<Vec<_>>>()?;
                    let n = data.len();
                    let first = (1..n).find(|&i| data[i].hash != data[0].hash);
                    let (first, last) = first
                        .map(|f| (f, (f..n).rfind(|&i| data[i].hash != data[i - 1].hash).unwrap_or(f)))
                        .unwrap_or((0, 0));
                    let repeated = first != 0 && (first != 1 || last != n - 1);
                    info |= if array { 2 } else { 1 };
                    info |= u32::from(pod) << 4 | u32::from(extent) << 12;
                    if time != 0 {
                        info |= 0x100;
                    }
                    if repeated {
                        info |= 0x200;
                    }
                    if data.iter().all(|d| d.len == data[0].len) {
                        info |= 0x400;
                    }
                    if first == 0 {
                        info |= 0x800;
                    }
                    headers.extend_from_slice(&info.to_le_bytes());
                    headers.extend_from_slice(&(n as u32).to_le_bytes());
                    if repeated {
                        headers.extend_from_slice(&u32s([first as u32, last as u32]));
                    }
                    if time != 0 {
                        headers.extend_from_slice(&u32::from(time).to_le_bytes());
                    }
                    self.maxima[time as usize] = self.maxima[time as usize].max(n as u32);
                    let mut children = Vec::with_capacity(
                        (if last == 0 { 1 } else { last - first + 2 }) * if array { 2 } else { 1 },
                    );
                    for (i, stored) in data.iter().enumerate() {
                        if i != 0 && !(first..=last).contains(&i) {
                            continue;
                        }
                        digest.update(&stored.hash);
                        children.push(stored.offset);
                        if array {
                            children.push(DATA);
                        }
                    }
                    self.group(&children)?
                }
            };
            handles.push(handle);
            headers.extend_from_slice(&(name.len() as u32).to_le_bytes());
            headers.extend_from_slice(name.as_bytes());
            if mi == 255 {
                headers.extend_from_slice(&(meta.len() as u32).to_le_bytes());
                headers.extend_from_slice(meta.as_bytes());
            }
        }
        digest.update(&headers);
        handles.push(self.raw(&headers)?);
        Ok((
            self.group(&handles)?,
            digest.finalize().as_bytes()[..16].try_into().unwrap(),
        ))
    }
    fn object(
        &mut self,
        properties: Vec<Property>,
        children: Vec<Child>,
    ) -> Result<(u64, [u8; 16])> {
        let (p, ph) = self.props(properties)?;
        let mut handles = Vec::with_capacity(children.len() + 2);
        handles.push(p);
        let mut headers = Vec::new();
        let mut digest = blake3::Hasher::new();
        let mut names = BTreeSet::new();
        for child in children {
            let name = unique_name(&clean(&child.name), &mut names);
            headers.extend_from_slice(&(name.len() as u32).to_le_bytes());
            headers.extend_from_slice(name.as_bytes());
            let mi = self.meta_index(&child.meta);
            headers.push(mi);
            if mi == 255 {
                headers.extend_from_slice(&(child.meta.len() as u32).to_le_bytes());
                headers.extend_from_slice(child.meta.as_bytes());
            }
            handles.push(child.handle);
            digest.update(&child.hash);
        }
        digest.update(&headers);
        let ch = digest.finalize();
        headers.extend_from_slice(&ph);
        headers.extend_from_slice(&ch.as_bytes()[..16]);
        digest.update(&ph);
        handles.push(self.raw(&headers)?);
        Ok((
            self.group(&handles)?,
            digest.finalize().as_bytes()[..16].try_into().unwrap(),
        ))
    }
}
struct Child {
    name: String,
    meta: String,
    handle: u64,
    hash: [u8; 16],
}
fn clean(s: &str) -> String {
    let text: String = s
        .chars()
        .take(1024)
        .map(|c| if c == '/' || c == '\0' { '_' } else { c })
        .collect();
    if text.is_empty() {
        "Object".into()
    } else {
        text
    }
}
fn unique_name(name: &str, names: &mut BTreeSet<String>) -> String {
    if names.insert(name.into()) {
        return name.into();
    }
    for i in 1.. {
        let n = format!("{name}_{i}");
        if names.insert(n.clone()) {
            return n;
        }
    }
    unreachable!()
}

/// Writes an archive as its samples arrive: values go straight to `out`, the
/// object hierarchy and property headers follow in [`Encoder::finish`].
pub struct Encoder<W> {
    writer: Writer<W>,
}

impl<W: Write + Seek> Encoder<W> {
    /// `out` must be empty and positioned at its start.
    pub fn new(mut out: W, pack_uv: bool) -> Result<Self> {
        // The root group offset at byte 8 is filled in by `finish`.
        let header = b"Ogawa\xff\0\x01\0\0\0\0\0\0\0\0";
        out.write_all(header)?;
        Ok(Self {
            writer: Writer {
                out,
                pos: header.len() as u64,
                data: HashMap::new(),
                meta: Vec::new(),
                meta_ids: HashMap::new(),
                maxima: [0; 3],
                pack_uv,
            },
        })
    }

    /// Append the next geometry sample of one shape object.
    pub fn push(&mut self, stream: &mut ShapeStream, geometry: &Geometry) -> Result<()> {
        self.writer.push(stream, geometry)
    }

    /// Write the hierarchy of `nodes` and return the output with its length.
    pub fn finish(self, nodes: Vec<ExportNode>, xforms: Sampling, geometry: Sampling) -> Result<(W, u64)> {
        let mut w = self.writer;
        if nodes.len() > 1 << 19 {
            return Err(Error::Invalid("too many export objects"));
        }
        for ts in [&xforms, &geometry] {
            if ts.times.is_empty()
                || ts.times.len() > 128
                || !ts.cycle.is_finite()
                || ts.cycle <= 0.
                || !ts.times.iter().all(|t| t.is_finite())
                || !ts.times.windows(2).all(|w| w[0] < w[1])
                || ts.times[ts.times.len() - 1] - ts.times[0] >= ts.cycle
            {
                return Err(Error::Invalid("invalid export time sampling"));
            }
        }
        let cameras: Vec<_> = nodes
            .iter()
            .map(|n| n.stream.shape == Some(Shape::Camera))
            .collect();
        let mut parents = Vec::with_capacity(nodes.len());
        for (i, node) in nodes.iter().enumerate() {
            let depth = if let Some(parent) = node.parent {
                if parent >= i {
                    return Err(Error::Invalid("export parents must precede their children"));
                }
                parents[parent] + 1
            } else {
                0
            };
            if depth > 128 {
                return Err(Error::Invalid("export hierarchy too deep"));
            }
            parents.push(depth);
        }
        let mut pending: Vec<Vec<Child>> = (0..=nodes.len()).map(|_| Vec::new()).collect();
        for (i, n) in nodes.into_iter().enumerate().rev() {
            let mut children = std::mem::take(&mut pending[i]);
            children.reverse();
            for (name, stream) in n.extra_streams.into_iter().rev() {
                if stream.samples > 0 {
                    children.insert(0, encode_shape(&mut w, name, stream, Vec::new())?);
                }
            }
            if let Some((source, schema)) = n.instance {
                children.insert(0, encode_instance(&mut w, n.shape_name, &source, schema)?);
            } else if n.stream.samples > 0 {
                children.insert(0, encode_shape(&mut w, n.shape_name, n.stream, n.shape_properties)?);
            }
            let props = encode_xform(
                n.transforms,
                n.hidden,
                cameras[i],
                n.parent.is_some_and(|p| cameras[p]),
                n.properties,
            )?;
            let (handle, hash) = w.object(props, children)?;
            let schema = "AbcGeom_Xform_v3";
            let p = n.parent.unwrap_or(pending.len() - 1);
            pending[p].push(Child {
                name: n.name,
                meta: format!("schema={schema};schemaObjTitle={schema}:.xform"),
                handle,
                hash,
            });
        }
        let mut roots = pending.pop().unwrap();
        roots.reverse();
        let (top, _) = w.object(Vec::new(), roots)?;
        let version = w.raw(&0u32.to_le_bytes())?;
        let library = w.raw(&10803u32.to_le_bytes())?;
        let archive = w.raw(b"_ai_Application=Baku;_ai_AlembicVersion=Alembic 1.8.3")?;
        let mut times = Vec::new();
        for (i, ts) in [
            Sampling {
                cycle: 1.,
                times: vec![0.],
            },
            xforms,
            geometry,
        ]
        .iter()
        .enumerate()
        {
            times.extend_from_slice(&w.maxima[i].to_le_bytes());
            times.extend_from_slice(&ts.cycle.to_le_bytes());
            times.extend_from_slice(&(ts.times.len() as u32).to_le_bytes());
            times.extend_from_slice(&f64s(ts.times.iter().copied()));
        }
        let times = w.raw(&times)?;
        let meta = std::mem::take(&mut w.meta);
        let meta = w.raw(&meta)?;
        let root = w.group(&[version, library, top, archive, times, meta])?;
        w.out.seek(SeekFrom::Start(8))?;
        w.out.write_all(&root.to_le_bytes())?;
        w.out.flush()?;
        Ok((w.out, w.pos))
    }
}

#[test]
fn expanded_indexed_parameter_can_exceed_64_mib() -> Result<()> {
    let Encoder { writer: mut w } = Encoder::new(Cursor::new(Vec::new()), true)?;
    let rows = (64 << 20) / (4 * 64) + 1;
    let row = [1.25; 64];
    let values = Property::a(".vals", "", 10, 64, 0, vec![f32s(row)]);
    let indices = Property::a(".indices", "", 5, 1, 0, vec![vec![0; rows * 4]]);
    let attribute = Property::group("Wide", "geoScope=vtx", vec![values, indices]);
    let (top, _) = w.object(vec![attribute], Vec::new())?;
    let version = w.raw(&[0; 4])?;
    let mut times = Vec::new();
    times.extend_from_slice(&1_u32.to_le_bytes());
    times.extend_from_slice(&1.0_f64.to_le_bytes());
    times.extend_from_slice(&1_u32.to_le_bytes());
    times.extend_from_slice(&0.0_f64.to_le_bytes());
    let times = w.raw(&times)?;
    let metadata = std::mem::take(&mut w.meta);
    let metadata = w.raw(&metadata)?;
    let root = w.group(&[version, DATA, top, DATA, times, metadata])?;
    let mut bytes = w.out.into_inner();
    bytes[8..16].copy_from_slice(&root.to_le_bytes());
    let archive = crate::Archive::parse(&bytes)?;
    let prop = archive.properties(archive.top())?[0];
    let Values::Floats(samples) = archive.attribute(prop, 0.)?.values else {
        panic!("expected floats");
    };
    assert_eq!(samples.len(), rows * row.len());
    assert!(samples.chunks_exact(row.len()).all(|values| values == row));
    Ok(())
}

pub fn encode(
    mut nodes: Vec<ExportNode>,
    xforms: Sampling,
    geometry: Sampling,
    pack_uv: bool,
) -> Result<Vec<u8>> {
    let mut encoder = Encoder::new(Cursor::new(Vec::new()), pack_uv)?;
    for node in &mut nodes {
        for shape in std::mem::take(&mut node.shapes) {
            encoder.push(&mut node.stream, &shape)?;
        }
        for (name, shapes) in std::mem::take(&mut node.extra_shapes) {
            let mut stream = ShapeStream::default();
            for shape in shapes {
                encoder.push(&mut stream, &shape)?;
            }
            node.extra_streams.push((name, stream));
        }
    }
    Ok(encoder.finish(nodes, xforms, geometry)?.0.into_inner())
}

fn encode_xform(
    transforms: Vec<DMat4>,
    hidden: Vec<bool>,
    camera: bool,
    parent_camera: bool,
    properties: Vec<UserProperty>,
) -> Result<Vec<Property>> {
    if transforms.is_empty() {
        return Err(Error::Invalid("object has no transform sample"));
    }
    let count = transforms.len();
    let mut vals: Vec<_> = transforms
        .into_iter()
        .map(|m| {
            let mut m = basis().transpose() * m * basis();
            if parent_camera {
                m = x_rotation(1.) * m;
            }
            if camera {
                m *= x_rotation(-1.);
            }
            f64s(m.to_cols_array())
        })
        .collect();
    let animated = vals.iter().skip(1).any(|v| v != &vals[0]);
    if !animated {
        vals.truncate(1);
    }
    let n = vals.len();
    let mut channels = Vec::new();
    if animated {
        for i in 0..16 {
            if vals
                .iter()
                .skip(1)
                .any(|v| v[i * 8..][..8] != vals[0][i * 8..][..8])
            {
                channels.push(i as u32);
            }
        }
    }
    let time = u8::from(animated);
    let mut props = vec![
        Property::s(".inherits", "", 0, 1, time, vec![vec![1]; n]),
        Property::s(".ops", "", 1, 1, 0, vec![vec![0x30]]),
        Property::s(".vals", "", 11, 16, time, vals),
        Property::s("isNotConstantIdentity", "", 0, 1, 0, vec![vec![1]]),
    ];
    if animated {
        props.push(Property::a(".animChans", "", 5, 1, 1, vec![u32s(channels)]));
    }
    let mut props = props;
    if !properties.is_empty() {
        props.push(user_properties(Vec::new(), properties));
    }
    let mut props = vec![Property::group(".xform", "schema=AbcGeom_Xform_v3", props)];
    if !hidden.is_empty() {
        if hidden.len() != count {
            return Err(Error::Invalid(
                "visibility and transform sample counts differ",
            ));
        }
        let animated = hidden.iter().skip(1).any(|b| *b != hidden[0]);
        let n = if animated { count } else { 1 };
        props.push(Property::s(
            "visible",
            "",
            2,
            1,
            u8::from(animated),
            hidden
                .into_iter()
                .take(n)
                .map(|v| vec![u8::from(!v)])
                .collect(),
        ));
    }
    Ok(props)
}

fn user_properties(mut existing: Vec<Property>, properties: Vec<UserProperty>) -> Property {
    for property in properties {
        let (pod, data) = match property.value {
            UserValue::Bools(v) => (0, v.into_iter().map(u8::from).collect()),
            UserValue::Ints(v) => (6, v.into_iter().flat_map(i32::to_le_bytes).collect()),
            UserValue::Doubles(v) => (11, f64s(v)),
            UserValue::Strings(v) => {
                let mut data = Vec::new();
                for text in v {
                    data.extend_from_slice(text.as_bytes());
                    data.push(0);
                }
                (12, data)
            }
        };
        let make = if property.scalar { Property::s } else { Property::a };
        existing.push(make(&property.name, "", pod, 1, 0, vec![data]));
    }
    Property::group(".userProperties", "", existing)
}

/// An instance is an object of the source's schema whose only property names it.
fn encode_instance<W: Write + Seek>(w: &mut Writer<W>, name: String, source: &str, schema: &str) -> Result<Child> {
    let mut path = source.as_bytes().to_vec();
    path.push(0);
    let meta = format!(
        "isInstance=1;schema={schema};schemaBaseType=AbcGeom_GeomBase_v1;schemaObjTitle={schema}:.geom"
    );
    let (handle, hash) = w.object(
        vec![Property::s(".instanceSource", "", 12, 1, 0, vec![path])],
        Vec::new(),
    )?;
    Ok(Child { name, meta, handle, hash })
}

fn constant(data: &[Stored]) -> bool {
    data.iter().all(|d| d.hash == data[0].hash)
}
fn unchanging(tracks: &[Track]) -> bool {
    tracks.iter().all(|t| match &t.body {
        Body::Group(children) => unchanging(children),
        Body::Sample { data, .. } => constant(data),
    })
}
/// The headers of recorded tracks; an unchanging shape keeps one sample.
fn recorded(tracks: Vec<Track>, fast: bool) -> Vec<Property> {
    tracks
        .into_iter()
        .map(|Track { name, meta, body }| {
            let kind = match body {
                Body::Group(children) => Kind::Group(recorded(children, fast)),
                Body::Sample { pod, extent, array, sampled, mut data } => {
                    if fast {
                        data.truncate(1);
                    }
                    Kind::Sample {
                        pod,
                        extent,
                        array,
                        time: if sampled && !fast { 2 } else { 0 },
                        data: data.into_iter().map(Data::Written).collect(),
                    }
                }
            };
            Property { name, meta, kind }
        })
        .collect()
}

fn encode_shape<W: Write + Seek>(
    w: &mut Writer<W>,
    name: String,
    stream: ShapeStream,
    user: Vec<UserProperty>,
) -> Result<Child> {
    let shape = stream.shape.ok_or(Error::Invalid("shape without samples"))?;
    let fast = unchanging(&stream.tracks) && stream.face_sets.values().all(|data| constant(data));
    let (schema, base) = match shape {
        Shape::Mesh { subd: true } => ("AbcGeom_SubD_v1", true),
        Shape::Mesh { subd: false } => ("AbcGeom_PolyMesh_v1", true),
        Shape::Curves => ("AbcGeom_Curve_v2", true),
        Shape::Points => ("AbcGeom_Points_v1", true),
        Shape::Camera => ("AbcGeom_Camera_v1", false),
    };
    // A face set's bounds are its mesh's.
    let bounds = stream
        .tracks
        .iter()
        .find(|t| t.name == ".selfBnds" && !stream.face_sets.is_empty())
        .cloned();
    let mut children = Vec::new();
    for (set, faces) in stream.face_sets {
        let schema = "AbcGeom_FaceSet_v1";
        let meta = format!("schema={schema};schemaBaseType=AbcGeom_GeomBase_v1");
        let mut tracks: Vec<_> = bounds.iter().cloned().collect();
        tracks.push(Track {
            name: ".faces".into(),
            meta: String::new(),
            body: Body::Sample { pod: 6, extent: 1, array: true, sampled: true, data: faces },
        });
        let props = vec![Property::group(".faceset", &meta, recorded(tracks, fast))];
        let (handle, hash) = w.object(props, Vec::new())?;
        children.push(Child {
            name: set,
            meta: format!("{meta};schemaObjTitle={schema}:.faceset"),
            handle,
            hash,
        });
    }
    let props = recorded(stream.tracks, fast);
    let mut props = props;
    if !user.is_empty() {
        // The SubD writer already made the group that holds its levels.
        let existing = match props.iter().position(|p| p.name == ".userProperties") {
            Some(i) => match props.remove(i).kind {
                Kind::Group(children) => children,
                Kind::Sample { .. } => return Err(Error::Invalid("invalid user properties")),
            },
            None => Vec::new(),
        };
        props.push(user_properties(existing, user));
    }
    let mut meta = format!("schema={schema}");
    if base {
        meta.push_str(";schemaBaseType=AbcGeom_GeomBase_v1");
    }
    let (handle, hash) = w.object(vec![Property::group(".geom", &meta, props)], children)?;
    Ok(Child {
        name,
        meta: format!("{meta};schemaObjTitle={schema}:.geom"),
        handle,
        hash,
    })
}

fn bounds<'a>(v: impl Iterator<Item = &'a [[f32; 3]]>, time: u8) -> Property {
    let data = v
        .map(|positions| {
            let (mut lower, mut upper) = ([f64::MAX; 3], [-f64::MAX; 3]);
            for &p in positions {
                for (i, x) in to_abc_point(p).into_iter().enumerate() {
                    lower[i] = lower[i].min(x.into());
                    upper[i] = upper[i].max(x.into());
                }
            }
            if positions.is_empty() {
                lower = [0.; 3];
                upper = [0.; 3];
            }
            f64s(lower.into_iter().chain(upper))
        })
        .collect();
    Property::s(".selfBnds", "interpretation=box", 11, 6, time, data)
}
fn position<'a>(v: impl Iterator<Item = &'a [[f32; 3]]>, scope: &str, time: u8) -> Property {
    Property::a(
        "P",
        &format!("geoScope={scope};interpretation=point"),
        10,
        3,
        time,
        v.map(|points| {
            let mut out = Vec::with_capacity(std::mem::size_of_val(points));
            for &point in points {
                out.extend_from_slice(to_abc_point(point).map(f32::to_le_bytes).as_flattened());
            }
            out
        }).collect(),
    )
}
fn face_index_bytes(counts: &[u32], indices: &[u32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(std::mem::size_of_val(indices));
    if counts.iter().all(|&n| n == 3) {
        for &[a, b, c] in indices.as_chunks::<3>().0 {
            out.extend_from_slice([c, b, a].map(u32::to_le_bytes).as_flattened());
        }
        return out;
    }
    let mut start = 0;
    for &n in counts {
        let end = start + n as usize;
        for &index in indices[start..end].iter().rev() {
            out.extend_from_slice(&index.to_le_bytes());
        }
        start = end;
    }
    out
}
fn prepared_attr(a: &Attribute, mesh: Option<&Mesh>, vector: bool) -> Attribute {
    let mut a = a.clone();
    if let Some(m) = mesh
        && a.scope == Scope::FaceVarying
        && a.values.len() == m.indices.len() * usize::from(a.extent)
    {
        a.values.reorder(a.extent as usize, &m.counts);
    }
    if vector {
        convert_vectors(&mut a, to_abc_point);
    }
    a
}
fn geo_meta(a: &Attribute, pod: &str) -> Result<String> {
    let scope = match a.scope {
        Scope::Constant => "con",
        Scope::Uniform => "uni",
        Scope::Varying => "var",
        Scope::Vertex => "vtx",
        Scope::FaceVarying => "fvr",
    };
    let mut text = format!(
        "arrayExtent=1;geoScope={scope};isGeomParam=true;podExtent={};podName={pod}",
        a.extent
    );
    if !a.interpretation.is_empty() {
        if a.interpretation.contains([';', '=', '\0']) {
            return Err(Error::Invalid("invalid property interpretation"));
        }
        text.push_str(";interpretation=");
        text.push_str(&a.interpretation);
    }
    Ok(text)
}
fn param(
    name: &str,
    values: Vec<Option<Attribute>>,
    time: u8,
    uv: bool,
    pack: bool,
) -> Result<Option<Property>> {
    let Some(a) = values.iter().flatten().next() else {
        return Ok(None);
    };
    let (pod, pod_name) = match a.values {
        Values::Floats(_) => (10, "float32_t"),
        Values::Integers(_) => (6, "int32_t"),
        Values::Booleans(_) => (0, "bool_t"),
    };
    let mut meta = geo_meta(a, pod_name)?;
    let extent = a.extent;
    if extent == 0 {
        return Err(Error::Invalid("zero attribute extent"));
    }
    if uv {
        if a.name.contains([';', '=', '\0']) {
            return Err(Error::Invalid("invalid UV layer name"));
        }
        meta.push_str(";sourceName=");
        meta.push_str(&a.name);
    }
    let mut data = Vec::with_capacity(values.len());
    let mut indices = Vec::with_capacity(if uv { values.len() } else { 0 });
    for item in values {
        let Some(v) = item else {
            data.push(Vec::new());
            if uv {
                indices.push(Vec::new());
            }
            continue;
        };
        if v.extent != extent {
            return Err(Error::Invalid("animated geometry parameter changed extent"));
        }
        match v.values {
            Values::Floats(v) if pod == 10 => {
                if uv {
                    let mut map = FxHashMap::default();
                    let mut packed = Vec::new();
                    let index = v.chunks_exact(2).enumerate().map(|(i, xy)| {
                        if !pack {
                            return i as u32;
                        }
                        let loc = [xy[0].to_bits(), xy[1].to_bits()];
                        *map.entry(loc).or_insert_with(|| {
                            let i = packed.len() as u32 / 2;
                            packed.extend_from_slice(xy);
                            i
                        })
                    });
                    indices.push(u32s(index));
                    data.push(f32s(if pack { packed } else { v }));
                } else {
                    data.push(f32s(v));
                }
            }
            Values::Integers(v) if pod == 6 => {
                data.push(words(v.into_iter().map(i32::to_le_bytes)))
            }
            Values::Booleans(v) if pod == 0 => data.push(v.into_iter().map(u8::from).collect()),
            _ => return Err(Error::Invalid("animated geometry parameter changed type")),
        }
    }
    Ok(Some(if uv {
        Property::group(
            name,
            &meta,
            vec![
                Property::a(".vals", &meta, pod, extent, time, data),
                Property::a(".indices", "", 5, 1, time, indices),
            ],
        )
    } else {
        Property::a(name, &meta, pod, extent, time, data)
    }))
}
fn arbitrary<'a>(
    samples: impl Clone + Iterator<Item = (&'a [Attribute], Option<&'a Mesh>)>,
    time: u8,
    pack_uv: bool,
) -> Result<Option<Property>> {
    let names: BTreeSet<_> = samples
        .clone()
        .flat_map(|(attrs, _)| attrs.iter().map(|a| a.name.as_str()))
        .filter(|&name| name != "velocity")
        .collect();
    let mut props = Vec::new();
    for name in names {
        let values: Vec<_> = samples.clone().map(|(attrs, mesh)| {
            attrs.iter().find(|a| a.name == name).map(|a| prepared_attr(a, mesh, false))
        }).collect();
        let uv = values.iter().flatten().next().is_some_and(|a| {
            a.scope == Scope::FaceVarying && a.extent == 2 && a.interpretation == "vector"
                && matches!(a.values, Values::Floats(_))
        });
        props.extend(param(name, values, time, uv, pack_uv)?);
    }
    Ok((!props.is_empty()).then(|| Property::group(".arbGeomParams", "", props)))
}
fn velocities<'a>(
    samples: impl Iterator<Item = &'a [Attribute]>,
    time: u8,
) -> Result<Option<Property>> {
    param(
        ".velocities",
        samples
            .map(|attrs| {
                attrs
                    .iter()
                    .find(|a| {
                        a.name == "velocity"
                            && a.extent == 3
                            && matches!(a.values, Values::Floats(_))
                    })
                    .map(|a| prepared_attr(a, None, true))
            })
            .collect(),
        time,
        false,
        false,
    )
}
fn mesh_props(mesh: &[&Mesh], time: u8, pack_uv: bool) -> Result<Vec<Property>> {
    for m in mesh {
        validate_counts(&m.counts, m.indices.len(), 3)?;
        if m.indices.iter().any(|&i| i as usize >= m.positions.len()) {
            return Err(Error::Invalid("mesh index out of range"));
        }
    }
    let mut p = vec![
        bounds(mesh.iter().map(|m| m.positions.as_slice()), time),
        position(mesh.iter().map(|m| m.positions.as_slice()), "vtx", time),
        Property::a(
            ".faceIndices",
            "",
            6,
            1,
            time,
            mesh.iter()
                .map(|m| face_index_bytes(&m.counts, &m.indices))
                .collect(),
        ),
        Property::a(
            ".faceCounts",
            "",
            6,
            1,
            time,
            mesh.iter()
                .map(|m| u32s(m.counts.iter().copied()))
                .collect(),
        ),
    ];
    p.extend(param(
        "uv",
        mesh.iter()
            .map(|m| m.uv.as_ref().map(|a| prepared_attr(a, Some(m), false)))
            .collect(),
        time,
        true,
        pack_uv,
    )?);
    if mesh[0].subd {
        subd_props(&mut p, mesh, time);
    } else {
        p.extend(param(
            "N",
            mesh.iter()
                .map(|m| m.normals.as_ref().map(|a| prepared_attr(a, Some(m), true)))
                .collect(),
            time,
            false,
            false,
        )?);
    }
    p.extend(velocities(
        mesh.iter().map(|m| m.attributes.as_slice()),
        time,
    )?);
    p.extend(arbitrary(
        mesh.iter().map(|&m| (m.attributes.as_slice(), Some(m))),
        time,
        pack_uv,
    )?);
    Ok(p)
}
fn subd_props(props: &mut Vec<Property>, mesh: &[&Mesh], time: u8) {
    let empty = crate::Subdivision::default();
    let samples = || {
        mesh.iter()
            .map(|m| m.subdivision.as_ref().unwrap_or(&empty))
    };
    if let Some(subd) = samples().next() {
        for (name, value) in [
            (".interpolateBoundary", subd.boundary),
            (
                ".faceVaryingInterpolateBoundary",
                subd.face_varying_boundary,
            ),
            (".faceVaryingPropagateCorners", subd.propagate_corners),
        ] {
            if let Some(value) = value {
                props.push(Property::s(
                    name,
                    "",
                    6,
                    1,
                    0,
                    vec![value.to_le_bytes().to_vec()],
                ));
            }
        }
        if let Some([viewport, render]) = subd.levels {
            props.push(Property::group(
                ".userProperties",
                "",
                vec![
                    Property::s(
                        "subdivRenderLevels",
                        "",
                        6,
                        1,
                        0,
                        vec![render.to_le_bytes().to_vec()],
                    ),
                    Property::s(
                        "subdivViewportLevels",
                        "",
                        6,
                        1,
                        0,
                        vec![viewport.to_le_bytes().to_vec()],
                    ),
                ],
            ));
        }
    }
    if samples().any(|m| !m.edges.is_empty()) {
        props.push(Property::a(
            ".creaseIndices",
            "",
            6,
            1,
            time,
            samples()
                .map(|m| u32s(m.edges.iter().flat_map(|&(pair, _)| pair)))
                .collect(),
        ));
        props.push(Property::a(
            ".creaseLengths",
            "",
            6,
            1,
            time,
            samples()
                .map(|m| u32s(std::iter::repeat_n(2, m.edges.len())))
                .collect(),
        ));
        props.push(Property::a(
            ".creaseSharpnesses",
            "",
            10,
            1,
            time,
            samples()
                .map(|m| f32s(m.edges.iter().map(|&(_, s)| s)))
                .collect(),
        ));
    }
    if samples().any(|m| !m.holes.is_empty()) {
        props.push(Property::a(
            ".holes",
            "",
            6,
            1,
            time,
            samples().map(|m| u32s(m.holes.iter().copied())).collect(),
        ));
    }
    if samples().any(|m| !m.corners.is_empty()) {
        props.push(Property::a(
            ".cornerIndices",
            "",
            6,
            1,
            time,
            samples()
                .map(|m| u32s(m.corners.iter().map(|&(i, _)| i)))
                .collect(),
        ));
        props.push(Property::a(
            ".cornerSharpnesses",
            "",
            10,
            1,
            time,
            samples()
                .map(|m| f32s(m.corners.iter().map(|&(_, s)| s)))
                .collect(),
        ));
    }
}
fn curve_props(curves: &[&Curves], time: u8) -> Result<Vec<Property>> {
    for c in curves {
        validate_counts(&c.counts, c.positions.len(), 1)?;
    }
    let mut p = vec![
        bounds(curves.iter().map(|m| m.positions.as_slice()), time),
        position(curves.iter().map(|m| m.positions.as_slice()), "vtx", time),
        Property::a(
            "nVertices",
            "",
            6,
            1,
            time,
            curves
                .iter()
                .map(|c| u32s(c.counts.iter().copied()))
                .collect(),
        ),
        Property::s(
            "curveBasisAndType",
            "",
            1,
            4,
            time,
            curves.iter().map(|c| c.basis.to_vec()).collect(),
        ),
    ];
    p.extend(param(
        "width",
        curves.iter().map(|c| c.widths.clone()).collect(),
        time,
        false,
        false,
    )?);
    if curves.iter().any(|c| !c.weights.is_empty()) {
        p.push(Property::a(
            "w",
            "",
            10,
            1,
            time,
            curves
                .iter()
                .map(|c| f32s(c.weights.iter().copied()))
                .collect(),
        ));
    }
    if curves.iter().any(|c| !c.orders.is_empty()) {
        p.push(Property::a(
            ".orders",
            "",
            1,
            1,
            time,
            curves.iter().map(|c| c.orders.clone()).collect(),
        ));
    }
    if curves.iter().any(|c| !c.knots.is_empty()) {
        p.push(Property::a(
            ".knots",
            "",
            10,
            1,
            time,
            curves
                .iter()
                .map(|c| f32s(c.knots.iter().copied()))
                .collect(),
        ));
    }
    p.extend(velocities(curves.iter().map(|c| c.attributes.as_slice()), time)?);
    p.extend(arbitrary(
        curves.iter().map(|c| (c.attributes.as_slice(), None)),
        time,
        false,
    )?);
    Ok(p)
}
fn point_props(points: &[&Points], time: u8) -> Result<Vec<Property>> {
    if points.iter().any(|p| p.ids.len() != p.positions.len()) {
        return Err(Error::Invalid("point ID count does not match positions"));
    }
    let mut p = vec![
        bounds(points.iter().map(|m| m.positions.as_slice()), time),
        position(points.iter().map(|m| m.positions.as_slice()), "var", time),
        Property::a(
            ".pointIds",
            "geoScope=var",
            7,
            1,
            time,
            points
                .iter()
                .map(|p| p.ids.iter().flat_map(|i| i.to_le_bytes()).collect())
                .collect(),
        ),
    ];
    p.extend(param(
        ".widths",
        points.iter().map(|p| p.widths.clone()).collect(),
        time,
        false,
        false,
    )?);
    let velocity = |i: usize| {
        points[i].attributes.iter().find_map(|attr| {
            if attr.name == "velocity"
                && attr.extent == 3
                && let Values::Floats(v) = &attr.values
            {
                return Some(v.as_slice());
            }
            None
        })
    };
    if (0..points.len()).any(|i| velocity(i).is_some()) {
        let mut samples = Vec::with_capacity(points.len());
        for (i, points) in points.iter().enumerate() {
            let data = velocity(i).unwrap_or_default();
            if data.len() != points.positions.len() * 3 {
                return Err(Error::Invalid(
                    "point velocity count does not match point count",
                ));
            }
            samples.push(f32s(
                data.as_chunks::<3>()
                    .0
                    .iter()
                    .flat_map(|&v| to_abc_point(v)),
            ));
        }
        p.push(Property::a(
            ".velocities",
            "interpretation=vector",
            10,
            3,
            time,
            samples,
        ));
    }
    p.extend(arbitrary(
        points.iter().map(|p| (p.attributes.as_slice(), None)),
        time,
        false,
    )?);
    Ok(p)
}
