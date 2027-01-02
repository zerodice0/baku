//! Native Alembic Ogawa archive access. Schema samples use Blender's Z-up basis.
mod ogawa;
mod subdivision;
pub use subdivision::Subdivision;
#[cfg(test)]
mod tests;
mod writer;

pub use ogawa::{Archive, Object, Property, PropertyKind, metadata, read_file};
pub use writer::{Encoder, ExportNode, Sampling, ShapeStream, UserProperty, UserValue, encode};

use glam::{DMat4, DQuat, DVec3};

#[derive(Debug)]
pub enum Error {
    Invalid(&'static str),
    Unsupported(&'static str),
    Io(std::io::Error),
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(msg) => write!(f, "Invalid Alembic: {msg}"),
            Self::Unsupported(msg) => write!(f, "Unsupported Alembic: {msg}"),
            Self::Io(err) => err.fmt(f),
        }
    }
}
impl std::error::Error for Error {}
impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}
pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Schema {
    Xform,
    PolyMesh,
    SubD,
    Curves,
    Points,
    Camera,
    FaceSet,
}
impl Schema {
    fn from_metadata(md: &str) -> Option<Self> {
        match metadata(md, "schema")? {
            "AbcGeom_Xform_v3" => Some(Self::Xform),
            "AbcGeom_PolyMesh_v1" => Some(Self::PolyMesh),
            "AbcGeom_SubD_v1" => Some(Self::SubD),
            "AbcGeom_Curve_v2" => Some(Self::Curves),
            "AbcGeom_Points_v1" => Some(Self::Points),
            "AbcGeom_Camera_v1" => Some(Self::Camera),
            "AbcGeom_FaceSet_v1" => Some(Self::FaceSet),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Constant,
    Uniform,
    Varying,
    Vertex,
    FaceVarying,
}
impl Scope {
    fn parse(md: &str) -> Option<Self> {
        match metadata(md, "geoScope")? {
            "con" => Some(Self::Constant),
            "uni" => Some(Self::Uniform),
            "var" => Some(Self::Varying),
            "vtx" => Some(Self::Vertex),
            "fvr" => Some(Self::FaceVarying),
            _ => None,
        }
    }
}
#[derive(Clone, Debug, PartialEq)]
pub enum Values {
    Floats(Vec<f32>),
    Integers(Vec<i32>),
    Booleans(Vec<bool>),
}
impl Values {
    pub fn len(&self) -> usize {
        match self {
            Self::Floats(v) => v.len(),
            Self::Integers(v) => v.len(),
            Self::Booleans(v) => v.len(),
        }
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    fn reorder(&mut self, extent: usize, counts: &[u32]) {
        fn reverse<T>(v: &mut [T], extent: usize, counts: &[u32]) {
            if counts.iter().all(|&n| n == 3) {
                match extent {
                    1 => {
                        for face in v.as_chunks_mut::<3>().0 { face.swap(0, 2); }
                        return;
                    }
                    2 => {
                        for face in v.as_chunks_mut::<2>().0.as_chunks_mut::<3>().0 { face.swap(0, 2); }
                        return;
                    }
                    3 => {
                        for face in v.as_chunks_mut::<3>().0.as_chunks_mut::<3>().0 { face.swap(0, 2); }
                        return;
                    }
                    _ => {}
                }
            }
            let mut off = 0;
            for &n in counts {
                let n = n as usize;
                for j in 0..n / 2 {
                    for k in 0..extent {
                        v.swap(off + j * extent + k, off + (n - j - 1) * extent + k);
                    }
                }
                off += n * extent;
            }
        }
        match self {
            Self::Floats(v) => reverse(v, extent, counts),
            Self::Integers(v) => reverse(v, extent, counts),
            Self::Booleans(v) => reverse(v, extent, counts),
        }
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct Attribute {
    pub name: String,
    pub scope: Scope,
    pub interpretation: String,
    pub extent: u8,
    pub values: Values,
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Mesh {
    pub positions: Vec<[f32; 3]>,
    pub counts: Vec<u32>,
    pub indices: Vec<u32>,
    pub uv: Option<Attribute>,
    pub normals: Option<Attribute>,
    pub attributes: Vec<Attribute>,
    pub face_sets: Vec<(String, Vec<u32>)>,
    pub subd: bool,
    pub subdivision: Option<Subdivision>,
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Curves {
    pub positions: Vec<[f32; 3]>,
    pub counts: Vec<u32>,
    /// Alembic curve type, periodicity, and basis.
    pub basis: [u8; 4],
    pub widths: Option<Attribute>,
    pub weights: Vec<f32>,
    pub orders: Vec<u8>,
    pub knots: Vec<f32>,
    pub attributes: Vec<Attribute>,
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Points {
    pub positions: Vec<[f32; 3]>,
    pub ids: Vec<u64>,
    pub widths: Option<Attribute>,
    pub attributes: Vec<Attribute>,
}
#[derive(Clone, Debug, PartialEq)]
pub enum Geometry {
    Mesh(Mesh),
    Curves(Curves),
    Points(Points),
    Camera([f64; 16]),
}
#[derive(Clone, Debug)]
pub struct GeometrySample {
    pub geometry: Geometry,
    pub animated: bool,
    pub warnings: Vec<String>,
}
#[derive(Clone, Copy, Debug)]
pub struct Transform {
    pub matrix: DMat4,
    pub inherits: bool,
    pub animated: bool,
}

fn find<'a>(p: &[Property<'a>], name: &str) -> Option<Property<'a>> {
    p.iter().copied().find(|p| p.name == name)
}
fn required<'a>(p: &[Property<'a>], name: &str) -> Result<Property<'a>> {
    find(p, name).ok_or(Error::Invalid("required schema property missing"))
}
fn basis() -> DMat4 {
    DMat4::from_cols_array(&[
        1., 0., 0., 0., 0., 0., 1., 0., 0., -1., 0., 0., 0., 0., 0., 1.,
    ])
}
fn from_abc_point(p: [f32; 3]) -> [f32; 3] {
    [p[0], -p[2], p[1]]
}
fn to_abc_point(p: [f32; 3]) -> [f32; 3] {
    [p[0], p[2], -p[1]]
}
fn x_rotation(sign: f64) -> DMat4 {
    DMat4::from_rotation_x(sign * std::f64::consts::FRAC_PI_2)
}

impl<'a> Archive<'a> {
    pub fn resolved(&self, mut object: Object<'a>) -> Result<Object<'a>> {
        let mut seen = std::collections::HashSet::new();
        loop {
            if metadata(object.metadata, "isInstance") != Some("1") {
                return Ok(object);
            }
            let prop = required(&self.properties(object)?, ".instanceSource")?;
            let bytes = self.sample(prop, 0)?;
            let path = std::str::from_utf8(
                bytes
                    .strip_suffix(&[0])
                    .ok_or(Error::Invalid("invalid instance source"))?,
            )
            .map_err(|_| Error::Invalid("invalid instance path"))?;
            seen.try_reserve(1).map_err(|_| Error::Invalid("instance chain allocation failed"))?;
            if !seen.insert(path) {
                return Err(Error::Invalid("cyclic instance source"));
            }
            object = self.object(path)?;
        }
    }
    pub fn schema(&self, object: Object<'a>) -> Result<Option<Schema>> {
        Ok(Schema::from_metadata(self.resolved(object)?.metadata))
    }
    pub fn hidden(&self, object: Object<'a>, time: f64) -> Result<Option<bool>> {
        let Some(prop) = find(&self.properties(object)?, "visible") else {
            return Ok(None);
        };
        Ok(match self.discrete(prop, time)?.first() {
            Some(0) => Some(true),
            Some(1) => Some(false),
            _ => None,
        })
    }
    pub fn visibility_sample_times(&self, object: Object<'a>) -> Result<Vec<f64>> {
        match find(&self.properties(object)?, "visible") {
            Some(prop) => self.sample_times(prop),
            None => Ok(Vec::new()),
        }
    }
    fn xform(&self, object: Object<'a>, time: f64) -> Result<Transform> {
        let mut result = Transform {
            matrix: DMat4::IDENTITY,
            inherits: true,
            animated: false,
        };
        let props = self.properties(object)?;
        let Some(x) = find(&props, ".xform") else {
            return Ok(result);
        };
        let props = self.compound(x)?;
        if let Some(p) = find(&props, ".inherits") {
            result.inherits = self.discrete(p, time)?.first().copied().unwrap_or(1) != 0;
            result.animated = p.is_animated();
        }
        if let (Some(ops), Some(vals)) = (find(&props, ".ops"), find(&props, ".vals")) {
            if ops.pod != 1 || vals.pod != 11 {
                return Err(Error::Invalid("invalid Xform operation types"));
            }
            let ops = self.sample(ops, 0)?;
            let (lo, hi, t) = self.sample_bounds(vals, time)?;
            let m = decode_ops(ops, self.sample(vals, lo)?)?;
            result.matrix = if lo == hi {
                m
            } else {
                interpolate_matrix(m, decode_ops(ops, self.sample(vals, hi)?)?, t)
            };
            result.animated |= vals.is_animated();
        }
        Ok(result)
    }
    /// Read either an Xform or a shape under an Xform, as Blender cache constraints do.
    pub fn transform(
        &self,
        path: &str,
        time: f64,
        camera: bool,
        scale: f64,
    ) -> Result<Transform> {
        let object = self.object(path)?;
        let (transform, xform_path) = if self.schema(object)? == Some(Schema::Xform) {
            (Some(object), path)
        } else if let Some((parent_path, _)) = path.rsplit_once('/') {
            let parent = self.object(parent_path)?;
            ((self.schema(parent)? == Some(Schema::Xform)).then_some(parent), parent_path)
        } else {
            (None, path)
        };
        let mut v = if let Some(transform) = transform {
            self.xform(transform, time)?
        } else {
            return Ok(Transform {
                matrix: DMat4::IDENTITY,
                inherits: false,
                animated: false,
            });
        };
        v.matrix = basis() * v.matrix * basis().transpose();
        if camera {
            v.matrix *= x_rotation(1.);
        }
        // Blender scales transforms that do not inherit one: those at the top
        // of the archive or marked so. Parenting carries it to the others.
        let top = xform_path.trim_matches('/').split('/').count() == 1;
        if top || !v.inherits {
            v.matrix = DMat4::from_scale(DVec3::splat(scale)) * v.matrix;
        }
        Ok(v)
    }
    pub fn camera_sample_times(&self, object: Object<'a>) -> Result<Vec<f64>> {
        let o = self.resolved(object)?;
        let p = self.compound(required(&self.properties(o)?, ".geom")?)?;
        self.sample_times(required(&p, ".core")?)
    }
    pub fn geometry(
        &self,
        object: Object<'a>,
        time: f64,
        interpolate: bool,
        velocity: Option<(&str, f32)>,
    ) -> Result<GeometrySample> {
        self.geometry_with_mesh_layers(object, time, interpolate, velocity, true, |_| true)
    }

    /// Select the named mesh layers before reading their data samples.
    pub fn geometry_with_mesh_layers(
        &self,
        object: Object<'a>,
        time: f64,
        interpolate: bool,
        velocity: Option<(&str, f32)>,
        default_velocity: bool,
        wants_layer: impl Fn(&str) -> bool,
    ) -> Result<GeometrySample> {
        let object = self.resolved(object)?;
        let schema = self
            .schema(object)?
            .ok_or(Error::Unsupported("object geometry schema"))?;
        let props = self.compound(required(&self.properties(object)?, ".geom")?)?;
        let mut warnings = Vec::new();
        let mut animated = props.iter().any(|p| p.is_animated());
        if schema == Schema::Camera {
            let core = required(&props, ".core")?;
            let (lo, hi, t) = self.sample_bounds(core, time)?;
            let first = self.sample(core, lo)?;
            let second = self.sample(core, hi)?;
            if core.pod != 11 || first.len() != 128 || second.len() != 128 {
                return Err(Error::Invalid("invalid camera sample"));
            }
            let mut values = [0.; 16];
            for i in 0..16 {
                let a = f64::from_le_bytes(first[i * 8..][..8].try_into().unwrap());
                let b = f64::from_le_bytes(second[i * 8..][..8].try_into().unwrap());
                values[i] = a + (b - a) * t;
            }
            return Ok(GeometrySample {
                geometry: Geometry::Camera(values),
                animated,
                warnings,
            });
        }
        let p = required(&props, "P")?;
        // Blender declares the properties of a curve it could not write and
        // stores no sample; its reader makes an empty object.
        if p.samples == 0 {
            let geometry = match schema {
                Schema::PolyMesh | Schema::SubD => Geometry::Mesh(Mesh::default()),
                Schema::Curves => Geometry::Curves(Curves::default()),
                Schema::Points => Geometry::Points(Points::default()),
                _ => return Err(Error::Unsupported("object geometry schema")),
            };
            return Ok(GeometrySample { geometry, animated: false, warnings });
        }
        let (lo, hi, alpha) = self.sample_bounds(p, time)?;
        let mut positions = points(self.sample(p, lo)?, p)?;
        if interpolate && lo != hi {
            let other = self.sample(p, hi)?;
            let lo_time = self.sample_time(p, lo)?;
            let hi_time = self.sample_time(p, hi)?;
            let same_topology = match schema {
                Schema::PolyMesh | Schema::SubD => [".faceCounts", ".faceIndices"]
                    .into_iter()
                    .try_fold(true, |same, key| {
                        let attr = required(&props, key)?;
                        Ok::<_, Error>(
                            same && self.discrete(attr, lo_time)?
                                == self.discrete(attr, hi_time)?,
                        )
                    })?,
                Schema::Curves => {
                    let counts = required(&props, "nVertices")?;
                    self.discrete(counts, lo_time)? == self.discrete(counts, hi_time)?
                }
                Schema::Points => {
                    let ids = required(&props, ".pointIds")?;
                    self.discrete(ids, lo_time)? == self.discrete(ids, hi_time)?
                }
                _ => true,
            };
            if same_topology && other.len() / 12 == positions.len() {
                for (a, b) in positions.iter_mut().zip(triples(other)) {
                    let b = from_abc_point(b);
                    for axis in 0..3 {
                        a[axis] += (b[axis] - a[axis]) * alpha as f32;
                    }
                }
            }
        }
        let mut attributes = Vec::new();
        if let Some(arb) = find(&props, ".arbGeomParams") {
            for prop in self.compound(arb)? {
                if matches!(schema, Schema::PolyMesh | Schema::SubD)
                    && !wants_layer(prop.name)
                    && !velocity.is_some_and(|(name, _)| name == prop.name)
                {
                    continue;
                }
                animated |= self.attribute_animated(prop)?;
                match self.attribute(prop, time) {
                    Ok(mut value) => {
                        // Velocity is converted below, with its scale.
                        if value.extent == 3
                            && matches!(value.interpretation.as_str(), "vector" | "point" | "normal")
                            && value.name != "velocity"
                            && !velocity.is_some_and(|(name, _)| name == value.name)
                        {
                            convert_vectors(&mut value, from_abc_point);
                        }
                        attributes.push(value);
                    }
                    Err(Error::Unsupported(_)) => {
                        warnings.push(format!("unsupported geometry parameter '{}'", prop.name))
                    }
                    Err(err) => return Err(err),
                }
            }
        }
        if let Some((name, scale)) = velocity {
            let existing = attributes.iter().position(|a| a.name == name);
            let value = if let Some(i) = existing {
                Some(attributes.remove(i))
            } else if name == ".velocities" {
                find(&props, name)
                    .map(|q| self.attribute(q, time))
                    .transpose()?
            } else {
                None
            };
            if let Some(mut v) = value {
                v.name = "velocity".into();
                v.interpretation = "vector".into();
                if let Values::Floats(values) = &mut v.values {
                    for xyz in values.chunks_exact_mut(3) {
                        let [x, y, z] = from_abc_point(xyz.try_into().unwrap());
                        xyz.copy_from_slice(&[x * scale, y * scale, z * scale]);
                    }
                }
                attributes.push(v);
            }
        } else if (default_velocity || !matches!(schema, Schema::PolyMesh | Schema::SubD))
            && let Some(v) = find(&props, ".velocities")
        {
            let mut value = self.attribute(v, time)?;
            value.name = "velocity".into();
            value.interpretation = "vector".into();
            convert_vectors(&mut value, from_abc_point);
            attributes.push(value);
        }
        let geometry = match schema {
            Schema::PolyMesh | Schema::SubD => {
                let counts = self.uints(required(&props, ".faceCounts")?, time)?;
                let mut indices = self.uints(required(&props, ".faceIndices")?, time)?;
                validate_counts(&counts, indices.len(), 3)?;
                if indices.iter().any(|&i| i as usize >= positions.len()) {
                    return Err(Error::Invalid("mesh vertex index out of range"));
                }
                if counts.iter().all(|&n| n == 3) {
                    for face in indices.as_chunks_mut::<3>().0 { face.swap(0, 2); }
                } else {
                    let mut offset = 0;
                    for &n in &counts {
                        let end = offset + n as usize;
                        indices[offset..end].reverse();
                        offset = end;
                    }
                }
                let uv_prop = find(&props, "uv").filter(|_| wants_layer("UVMap") || wants_layer("uv"));
                let mut uv = uv_prop.map(|p| self.attribute(p, time))
                    .transpose()?;
                let mut normals = find(&props, "N")
                    .map(|p| self.attribute(p, time))
                    .transpose()?;
                if let Some(v) = &mut normals {
                    convert_vectors(v, from_abc_point);
                }
                for prop in [uv_prop, find(&props, "N")]
                    .into_iter()
                    .flatten()
                {
                    animated |= self.attribute_animated(prop)?;
                }
                let mut face_sets = Vec::new();
                for child in self.children(object)? {
                    if self.schema(child)? != Some(Schema::FaceSet) {
                        continue;
                    }
                    let cp = self.properties(child)?;
                    let fs = self.compound(required(&cp, ".faceset")?)?;
                    let f = required(&fs, ".faces")?;
                    animated |= f.is_animated();
                    let faces = self.uints(f, time)?;
                    if faces.iter().any(|&i| i as usize >= counts.len()) {
                        return Err(Error::Invalid("face set index out of range"));
                    }
                    face_sets.push((child.name.to_owned(), faces));
                }
                // Blender ignores velocities that do not match the vertices.
                attributes.retain(|a| a.name != "velocity" || a.values.len() == positions.len() * 3);
                for a in attributes
                    .iter_mut()
                    .chain(uv.iter_mut())
                    .chain(normals.iter_mut())
                {
                    let count = match a.scope {
                        Scope::Constant => 1,
                        Scope::Uniform => counts.len(),
                        Scope::Vertex | Scope::Varying => positions.len(),
                        Scope::FaceVarying => indices.len(),
                    };
                    if a.values.is_empty() {
                        continue;
                    }
                    if a.values.len() != count * usize::from(a.extent) {
                        return Err(Error::Invalid(
                            "mesh parameter count does not match its scope",
                        ));
                    }
                    if a.scope == Scope::FaceVarying {
                        a.values.reorder(a.extent as usize, &counts);
                    }
                }
                let subdivision = if schema == Schema::SubD {
                    let (subd, changes) =
                        self.subdivision(&props, time, positions.len(), counts.len())?;
                    animated |= changes;
                    if !subd.holes.is_empty() {
                        warnings.push(
                            "SubD hole tags are preserved but ignored by Blender subdivision"
                                .into(),
                        );
                    }
                    Some(subd)
                } else {
                    None
                };
                Geometry::Mesh(Mesh {
                    positions,
                    counts,
                    indices,
                    uv,
                    normals,
                    attributes,
                    face_sets,
                    subd: schema == Schema::SubD,
                    subdivision,
                })
            }
            Schema::Curves => {
                let counts = self.uints(required(&props, "nVertices")?, time)?;
                validate_counts(&counts, positions.len(), 1)?;
                let basis = self
                    .discrete(required(&props, "curveBasisAndType")?, time)?
                    .try_into()
                    .map_err(|_| Error::Invalid("invalid curve basis"))?;
                let widths = find(&props, "width")
                    .map(|p| self.attribute(p, time))
                    .transpose()?;
                let weights = find(&props, "w")
                    .map(|p| self.float_values(p, time))
                    .transpose()?
                    .unwrap_or_default();
                let orders = find(&props, ".orders")
                    .map(|p| self.discrete(p, time).map(<[u8]>::to_vec))
                    .transpose()?
                    .unwrap_or_default();
                let knots = find(&props, ".knots")
                    .map(|p| self.float_values(p, time))
                    .transpose()?
                    .unwrap_or_default();
                Geometry::Curves(Curves {
                    positions,
                    counts,
                    basis,
                    widths,
                    weights,
                    orders,
                    knots,
                    attributes,
                })
            }
            Schema::Points => {
                let id = required(&props, ".pointIds")?;
                if id.pod != 7 || id.extent != 1 {
                    return Err(Error::Invalid("incorrect point ID data type"));
                }
                let ids: Vec<_> = self
                    .discrete(id, time)?
                    .chunks_exact(8)
                    .map(|b| u64::from_le_bytes(b.try_into().unwrap()))
                    .collect();
                if ids.len() != positions.len() {
                    return Err(Error::Invalid("point ID count does not match point count"));
                }
                let widths = find(&props, ".widths")
                    .map(|p| self.attribute(p, time))
                    .transpose()?;
                let mut attributes = attributes;
                if let Some(p) = find(&props, ".velocities") {
                    let v = points(self.discrete(p, time)?, p)?;
                    if v.len() != positions.len() && !v.is_empty() {
                        return Err(Error::Invalid(
                            "point velocity count does not match point count",
                        ));
                    }
                    if !v.is_empty() {
                        attributes.retain(|attr| attr.name != "velocity");
                        attributes.push(Attribute {
                            name: "velocity".into(),
                            interpretation: "vector".into(),
                            scope: Scope::Vertex,
                            extent: 3,
                            values: Values::Floats(v.into_flattened()),
                        });
                    }
                }
                Geometry::Points(Points {
                    positions,
                    ids,
                    widths,
                    attributes,
                })
            }
            _ => return Err(Error::Unsupported("object geometry schema")),
        };
        Ok(GeometrySample {
            geometry,
            animated,
            warnings,
        })
    }
    fn unsigned_words(&self, p: Property<'a>, time: f64) -> Result<&'a [[u8; 4]]> {
        if !matches!(p.pod, 5 | 6) || p.extent != 1 {
            return Err(Error::Invalid("incorrect integer array type"));
        }
        let words = self.discrete(p, time)?.as_chunks::<4>().0;
        if p.pod == 6 && words.iter().any(|b| b[3] & 0x80 != 0) {
            return Err(Error::Invalid("negative index or count"));
        }
        Ok(words)
    }

    fn uints(&self, p: Property<'a>, time: f64) -> Result<Vec<u32>> {
        let words = self.unsigned_words(p, time)?;
        let mut values = geometry_buffer(words.len())?;
        values.extend(words.iter().copied().map(u32::from_le_bytes));
        Ok(values)
    }
    fn float_values(&self, p: Property<'a>, time: f64) -> Result<Vec<f32>> {
        if p.pod != 10 {
            return Err(Error::Unsupported("non-float curve parameter"));
        }
        Ok(self
            .discrete(p, time)?
            .chunks_exact(4)
            .map(|b| f32::from_le_bytes(b.try_into().unwrap()))
            .collect())
    }
    fn attribute_animated(&self, p: Property<'a>) -> Result<bool> {
        if p.kind == PropertyKind::Compound {
            Ok(self.compound(p)?.iter().any(|p| p.is_animated()))
        } else {
            Ok(p.is_animated())
        }
    }
    fn attribute(&self, p: Property<'a>, time: f64) -> Result<Attribute> {
        let (entry, indices) = if p.kind == PropertyKind::Compound {
            let children = self.compound(p)?;
            (
                find(&children, ".vals")
                    .ok_or(Error::Unsupported("non-geometry compound parameter"))?,
                find(&children, ".indices"),
            )
        } else {
            (p, None)
        };
        let scope = Scope::parse(p.metadata)
            .or_else(|| Scope::parse(entry.metadata))
            .unwrap_or(Scope::Vertex);
        if metadata(p.metadata, "arrayExtent").is_some_and(|n| n != "1") {
            return Err(Error::Unsupported("array-valued geometry parameter"));
        }
        let name = metadata(p.metadata, "sourceName")
            .filter(|s| !s.is_empty())
            .unwrap_or(p.name)
            .to_owned();
        let interpretation = metadata(p.metadata, "interpretation")
            .unwrap_or_default()
            .to_owned();
        let raw = self.discrete(entry, time)?;
        let width = match entry.pod {
            0..=2 => 1,
            3 | 4 => 2,
            5 | 6 | 10 => 4,
            7 | 8 | 11 => 8,
            _ => return Err(Error::Unsupported("geometry parameter scalar type")),
        };
        let extent = usize::from(entry.extent);
        let stride = width * extent;
        let expanded;
        let raw = if let Some(indices) = indices {
            let indices = self.unsigned_words(indices, time)?;
            let bytes = indices.len().checked_mul(stride)
                .ok_or(Error::Invalid("expanded geometry parameter size overflow"))?;
            let row = |&i: &[u8; 4]| {
                let start = (u32::from_le_bytes(i) as usize)
                    .checked_mul(stride)
                    .ok_or(Error::Invalid("geometry parameter index overflow"))?;
                raw.get(start..).and_then(|tail| tail.get(..stride))
                    .ok_or(Error::Invalid("geometry parameter index out of range"))
            };
            if entry.pod == 10 {
                let mut values = geometry_buffer(bytes / width)?;
                for i in indices {
                    values.extend(row(i)?.as_chunks::<4>().0.iter().copied().map(f32::from_le_bytes));
                }
                return Ok(Attribute { name, scope, interpretation, extent: entry.extent, values: Values::Floats(values) });
            }
            let mut out = geometry_buffer(bytes)?;
            for i in indices {
                out.extend_from_slice(row(i)?);
            }
            expanded = out;
            &expanded[..]
        } else {
            raw
        };
        let values = match entry.pod {
            0 => {
                let mut out = geometry_buffer(raw.len())?;
                out.extend(raw.iter().map(|&b| b != 0));
                Values::Booleans(out)
            }
            10 => {
                let rows = raw.as_chunks::<4>().0;
                let mut out = geometry_buffer(rows.len())?;
                out.extend(rows.iter().copied().map(f32::from_le_bytes));
                Values::Floats(out)
            }
            11 => {
                let rows = raw.as_chunks::<8>().0;
                let mut out = geometry_buffer(rows.len())?;
                out.extend(rows.iter().map(|&b| f64::from_le_bytes(b) as f32));
                Values::Floats(out)
            }
            pod => {
                let mut out = geometry_buffer(raw.len() / width)?;
                for b in raw.chunks_exact(width) {
                    let v = match pod {
                        1 => i32::from(b[0]),
                        2 => i32::from(b[0] as i8),
                        3 => i32::from(u16::from_le_bytes(b.try_into().unwrap())),
                        4 => i32::from(i16::from_le_bytes(b.try_into().unwrap())),
                        5 => i32::try_from(u32::from_le_bytes(b.try_into().unwrap())).map_err(
                            |_| Error::Unsupported("geometry integer outside Blender's range"),
                        )?,
                        6 => i32::from_le_bytes(b.try_into().unwrap()),
                        7 => i32::try_from(u64::from_le_bytes(b.try_into().unwrap())).map_err(
                            |_| Error::Unsupported("geometry integer outside Blender's range"),
                        )?,
                        8 => i32::try_from(i64::from_le_bytes(b.try_into().unwrap())).map_err(
                            |_| Error::Unsupported("geometry integer outside Blender's range"),
                        )?,
                        _ => unreachable!(),
                    };
                    out.push(v);
                }
                Values::Integers(out)
            }
        };
        Ok(Attribute {
            name,
            scope,
            interpretation,
            extent: entry.extent,
            values,
        })
    }
}

fn geometry_buffer<T>(len: usize) -> Result<Vec<T>> {
    let mut out = Vec::new();
    out.try_reserve_exact(len)
        .map_err(|_| Error::Invalid("geometry parameter allocation failed"))?;
    Ok(out)
}

fn triples(raw: &[u8]) -> impl Iterator<Item = [f32; 3]> + '_ {
    raw.chunks_exact(12)
        .map(|v| std::array::from_fn(|i| f32::from_le_bytes(v[i * 4..][..4].try_into().unwrap())))
}
fn points(raw: &[u8], p: Property<'_>) -> Result<Vec<[f32; 3]>> {
    if p.pod != 10 || p.extent != 3 || p.kind != PropertyKind::Array {
        return Err(Error::Invalid("incorrect position data type"));
    }
    Ok(triples(raw).map(from_abc_point).collect())
}
fn validate_counts(counts: &[u32], total: usize, minimum: u32) -> Result<()> {
    if counts.iter().try_fold(0usize, |sum, &n| {
        (n >= minimum)
            .then_some(())
            .and_then(|_| sum.checked_add(n as usize))
    }) != Some(total)
    {
        return Err(Error::Invalid("invalid face or curve counts"));
    }
    Ok(())
}
fn convert_vectors(a: &mut Attribute, convert: impl Fn([f32; 3]) -> [f32; 3]) {
    if a.extent == 3
        && let Values::Floats(values) = &mut a.values
    {
        for xyz in values.chunks_exact_mut(3) {
            let converted = convert([xyz[0], xyz[1], xyz[2]]);
            xyz.copy_from_slice(&converted);
        }
    }
}
fn decode_ops(ops: &[u8], values: &[u8]) -> Result<DMat4> {
    let mut data = values
        .chunks_exact(8)
        .map(|b| f64::from_le_bytes(b.try_into().unwrap()));
    let mut m = DMat4::IDENTITY;
    for &op in ops {
        let n = match op >> 4 {
            0 | 1 => 3,
            2 => 4,
            3 => 16,
            4..=6 => 1,
            _ => return Err(Error::Unsupported("Xform operation")),
        };
        let mut v = [0.; 16];
        for e in &mut v[..n] {
            *e = data
                .next()
                .filter(|v| v.is_finite())
                .ok_or(Error::Invalid("invalid Xform channel"))?;
        }
        let xyz = DVec3::new(v[0], v[1], v[2]);
        m *= match op >> 4 {
            0 => DMat4::from_scale(xyz),
            1 => DMat4::from_translation(xyz),
            2 => DMat4::from_axis_angle(xyz.try_normalize().unwrap_or(DVec3::X), v[3].to_radians()),
            3 => DMat4::from_cols_array(&v),
            4 => DMat4::from_rotation_x(v[0].to_radians()),
            5 => DMat4::from_rotation_y(v[0].to_radians()),
            6 => DMat4::from_rotation_z(v[0].to_radians()),
            _ => unreachable!(),
        };
    }
    if data.len() != 0 || !m.is_finite() {
        return Err(Error::Invalid("invalid Xform matrix"));
    }
    Ok(m)
}
fn interpolate_matrix(a: DMat4, b: DMat4, t: f64) -> DMat4 {
    if a.determinant().abs() > f64::EPSILON && b.determinant().abs() > f64::EPSILON {
        let (s0, r0, p0) = a.to_scale_rotation_translation();
        let (s1, r1, p1) = b.to_scale_rotation_translation();
        let unit = |r: DQuat| r.normalize();
        return DMat4::from_scale_rotation_translation(
            s0.lerp(s1, t),
            unit(r0).slerp(unit(r1), t),
            p0.lerp(p1, t),
        );
    }
    a * (1. - t) + b * t
}
