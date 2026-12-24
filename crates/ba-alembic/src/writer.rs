use crate::{
    Attribute, Curves, Error, Geometry, Mesh, Points, Result, Scope, Values, basis,
    convert_vectors,
    ogawa::{DATA, MAX_FILE_BYTES},
    to_abc_point, validate_counts, x_rotation,
};
use glam::DMat4;
use std::collections::{BTreeSet, HashMap};

#[derive(Clone, Debug)]
pub struct ExportNode {
    pub name: String,
    pub shape_name: String,
    pub parent: Option<usize>,
    pub transforms: Vec<DMat4>,
    pub hidden: Vec<bool>,
    pub shapes: Vec<Geometry>,
    pub extra_shapes: Vec<(String, Vec<Geometry>)>,
}
#[derive(Clone, Debug)]
pub struct Sampling {
    pub cycle: f64,
    pub times: Vec<f64>,
}
struct Writer {
    bytes: Vec<u8>,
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
        data: Vec<Vec<u8>>,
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
                data,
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
                data,
            },
        }
    }
}
fn u32s(values: impl IntoIterator<Item = u32>) -> Vec<u8> {
    values.into_iter().flat_map(u32::to_le_bytes).collect()
}
fn f32s(values: impl IntoIterator<Item = f32>) -> Vec<u8> {
    values.into_iter().flat_map(f32::to_le_bytes).collect()
}
fn f64s(values: impl IntoIterator<Item = f64>) -> Vec<u8> {
    values.into_iter().flat_map(f64::to_le_bytes).collect()
}
fn hash(raw: &[u8]) -> [u8; 16] {
    blake3::hash(raw).as_bytes()[..16].try_into().unwrap()
}

impl Writer {
    fn offset(&self, additional: usize) -> Result<u64> {
        if self.bytes.len().saturating_add(additional) as u64 > MAX_FILE_BYTES {
            return Err(Error::Invalid("encoded archive exceeds size limit"));
        }
        Ok(self.bytes.len() as u64)
    }
    fn raw(&mut self, raw: &[u8]) -> Result<u64> {
        if raw.is_empty() {
            return Ok(DATA);
        }
        let offset = self.offset(raw.len().saturating_add(8))?;
        self.bytes
            .extend_from_slice(&(raw.len() as u64).to_le_bytes());
        self.bytes.extend_from_slice(raw);
        Ok(offset | DATA)
    }
    fn sample(&mut self, raw: &[u8], array: bool) -> Result<u64> {
        if raw.is_empty() && array {
            return Ok(DATA);
        }
        let digest = hash(raw);
        if let Some(&offset) = self.data.get(&digest) {
            return Ok(offset);
        }
        let offset = self.offset(raw.len().saturating_add(24))?;
        self.bytes
            .extend_from_slice(&((raw.len() + 16) as u64).to_le_bytes());
        self.bytes.extend_from_slice(&digest);
        self.bytes.extend_from_slice(raw);
        let offset = offset | DATA;
        self.data.insert(digest, offset);
        Ok(offset)
    }
    fn group(&mut self, children: &[u64]) -> Result<u64> {
        if children.is_empty() {
            return Ok(0);
        }
        if children.len() > 1 << 20 {
            return Err(Error::Invalid("too many group children"));
        }
        let offset = self.offset((children.len() + 1) * 8)?;
        self.bytes
            .extend_from_slice(&(children.len() as u64).to_le_bytes());
        for child in children {
            self.bytes.extend_from_slice(&child.to_le_bytes());
        }
        Ok(offset)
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
                    let n = data.len();
                    let first = (1..n).find(|&i| data[i] != data[0]);
                    let (first, last) = first
                        .map(|f| (f, (f..n).rfind(|&i| data[i] != data[i - 1]).unwrap()))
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
                    if data.iter().all(|d| d.len() == data[0].len()) {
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
                    for (i, raw) in data.iter().enumerate() {
                        if i != 0 && !(first..=last).contains(&i) {
                            continue;
                        }
                        let offset = self.sample(raw, array)?;
                        digest.update(&hash(raw));
                        children.push(offset);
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

pub fn encode(
    nodes: Vec<ExportNode>,
    xforms: Sampling,
    geometry: Sampling,
    pack_uv: bool,
) -> Result<Vec<u8>> {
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
    let mut w = Writer {
        bytes: b"Ogawa\xff\0\x01\0\0\0\0\0\0\0\0".to_vec(),
        data: HashMap::new(),
        meta: Vec::new(),
        meta_ids: HashMap::new(),
        maxima: [0; 3],
        pack_uv,
    };
    let cameras: Vec<_> = nodes
        .iter()
        .map(|n| matches!(n.shapes.first(), Some(Geometry::Camera(_))))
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
        for (name, shapes) in n.extra_shapes.into_iter().rev() {
            if !shapes.is_empty() {
                children.insert(0, encode_shape(&mut w, name, shapes)?);
            }
        }
        if !n.shapes.is_empty() {
            children.insert(0, encode_shape(&mut w, n.shape_name, n.shapes)?);
        }
        let props = encode_xform(
            n.transforms,
            n.hidden,
            cameras[i],
            n.parent.is_some_and(|p| cameras[p]),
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
    w.bytes[8..16].copy_from_slice(&root.to_le_bytes());
    Ok(w.bytes)
}

fn encode_xform(
    transforms: Vec<DMat4>,
    hidden: Vec<bool>,
    camera: bool,
    parent_camera: bool,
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

fn encode_shape(w: &mut Writer, name: String, mut shapes: Vec<Geometry>) -> Result<Child> {
    let mut fast = false;
    if shapes.iter().skip(1).all(|s| s == &shapes[0]) {
        shapes.truncate(1);
        fast = true;
    }
    let time = if fast { 0 } else { 2 };
    let (schema, base, props, children) = match &shapes[0] {
        Geometry::Mesh(first) => {
            let schema = if first.subd {
                "AbcGeom_SubD_v1"
            } else {
                "AbcGeom_PolyMesh_v1"
            };
            let mesh: Vec<_> = shapes
                .iter()
                .map(|s| {
                    if let Geometry::Mesh(m) = s {
                        Ok(m)
                    } else {
                        Err(Error::Invalid("animated object changed geometry schema"))
                    }
                })
                .collect::<Result<_>>()?;
            let props = mesh_props(&mesh, time, w.pack_uv)?;
            let sets: BTreeSet<_> = mesh
                .iter()
                .flat_map(|m| m.face_sets.iter().map(|(name, _)| name.as_str()))
                .collect();
            let mut children = Vec::new();
            for set in sets {
                let faces = mesh
                    .iter()
                    .map(|m| {
                        u32s(
                            m.face_sets
                                .iter()
                                .find(|(n, _)| n == set)
                                .into_iter()
                                .flat_map(|(_, faces)| faces.iter().copied()),
                        )
                    })
                    .collect();
                let schema = "AbcGeom_FaceSet_v1";
                let meta = format!("schema={schema};schemaBaseType=AbcGeom_GeomBase_v1");
                let props = vec![Property::group(
                    ".faceset",
                    &meta,
                    vec![
                        bounds(mesh.iter().map(|m| m.positions.as_slice()), time),
                        Property::a(".faces", "", 6, 1, time, faces),
                    ],
                )];
                let (handle, hash) = w.object(props, Vec::new())?;
                children.push(Child {
                    name: set.into(),
                    meta: format!("{meta};schemaObjTitle={schema}:.faceset"),
                    handle,
                    hash,
                });
            }
            (schema, true, props, children)
        }
        Geometry::Curves(_) => {
            let curves: Vec<_> = shapes
                .iter()
                .map(|s| {
                    if let Geometry::Curves(c) = s {
                        Ok(c)
                    } else {
                        Err(Error::Invalid("animated object changed geometry schema"))
                    }
                })
                .collect::<Result<_>>()?;
            (
                "AbcGeom_Curve_v2",
                true,
                curve_props(&curves, time)?,
                Vec::new(),
            )
        }
        Geometry::Points(_) => {
            let points: Vec<_> = shapes
                .iter()
                .map(|s| {
                    if let Geometry::Points(p) = s {
                        Ok(p)
                    } else {
                        Err(Error::Invalid("animated object changed geometry schema"))
                    }
                })
                .collect::<Result<_>>()?;
            (
                "AbcGeom_Points_v1",
                true,
                point_props(&points, time)?,
                Vec::new(),
            )
        }
        Geometry::Camera(_) => {
            let core = shapes
                .iter()
                .map(|s| {
                    if let Geometry::Camera(c) = s {
                        Ok(f64s(*c))
                    } else {
                        Err(Error::Invalid("animated object changed geometry schema"))
                    }
                })
                .collect::<Result<_>>()?;
            (
                "AbcGeom_Camera_v1",
                false,
                vec![Property::s(".core", "", 11, 16, time, core)],
                Vec::new(),
            )
        }
    };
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
        v.map(|p| f32s(p.iter().copied().flat_map(to_abc_point)))
            .collect(),
    )
}
fn corner_map(counts: &[u32], indices: &[u32]) -> Vec<u32> {
    let mut start = 0;
    let mut out = Vec::with_capacity(indices.len());
    for &n in counts {
        let end = start + n as usize;
        out.extend(indices[start..end].iter().rev());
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
                    let mut map = HashMap::new();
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
                data.push(v.into_iter().flat_map(i32::to_le_bytes).collect())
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
) -> Result<Option<Property>> {
    let names: BTreeSet<_> = samples
        .clone()
        .flat_map(|(attrs, _)| attrs.iter().map(|a| a.name.as_str()))
        .filter(|&name| name != "velocity")
        .collect();
    let mut props = Vec::new();
    for name in names {
        let values = samples
            .clone()
            .map(|(attrs, mesh)| {
                attrs
                    .iter()
                    .find(|a| a.name == name)
                    .map(|a| prepared_attr(a, mesh, a.name == "velocity"))
            })
            .collect();
        props.extend(param(name, values, time, false, false)?);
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
                .map(|m| u32s(corner_map(&m.counts, &m.indices)))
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
    p.extend(arbitrary(
        curves.iter().map(|c| (c.attributes.as_slice(), None)),
        time,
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
    )?);
    Ok(p)
}
