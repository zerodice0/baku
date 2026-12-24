use super::*;

#[derive(Clone, Copy)]
pub(in crate::blend_bridge::eval) enum Builtin {
    ShadeSmooth,
    EdgeSmooth,
    MaterialIndex,
    FaceArea,
    EdgeAngle { signed: bool },
    Island { count: bool },
}

impl Builtin {
    pub(super) fn kind(self) -> Kind {
        match self {
            Self::ShadeSmooth | Self::EdgeSmooth => Kind::Bool,
            Self::MaterialIndex | Self::Island { .. } => Kind::Int,
            Self::FaceArea | Self::EdgeAngle { .. } => Kind::Float,
        }
    }
}

pub(in crate::blend_bridge::eval) enum DomainOp {
    OnDomain,
    AtIndex(Rc<Field>),
    Accumulate(Accumulation, Rc<Field>),
}

impl DomainOp {
    pub(super) fn children<'a>(&'a self, value: &'a Rc<Field>) -> Vec<&'a Rc<Field>> {
        match self {
            Self::OnDomain => vec![value],
            Self::AtIndex(index) | Self::Accumulate(_, index) => vec![value, index],
        }
    }
}

#[derive(Clone, Copy)]
pub(in crate::blend_bridge::eval) enum Accumulation {
    Leading,
    Trailing,
    Total,
}

fn accumulate<T: Copy + Default>(
    values: &[T], groups: &[i32], mode: Accumulation, add: impl Fn(T, T) -> T,
) -> Vec<T> {
    let mut sums = HashMap::<i32, T>::new();
    let rows = values.iter().zip(groups);
    if matches!(mode, Accumulation::Total) {
        for (&value, &group) in rows {
            let total = sums.entry(group).or_default();
            *total = add(*total, value);
        }
        return groups.iter().map(|group| sums[group]).collect();
    }
    rows.map(|(&value, &group)| {
        let total = sums.entry(group).or_default();
        let before = *total;
        *total = add(before, value);
        if matches!(mode, Accumulation::Trailing) { before } else { *total }
    }).collect()
}

pub(in crate::blend_bridge::eval) enum VectorRotation {
    Axis(Rc<Field>, Rc<Field>),
    Principal(Vec3, Rc<Field>),
    Euler(Rc<Field>),
}

impl VectorRotation {
    pub(super) fn children<'a>(&'a self, children: &mut Vec<&'a Rc<Field>>) {
        match self {
            Self::Axis(axis, angle) => children.extend([axis, angle]),
            Self::Principal(_, angle) | Self::Euler(angle) => children.push(angle),
        }
    }
}

fn integers(data: &Data) -> Result<&[i32]> {
    match data {
        Data::Int(v) => Ok(v),
        _ => bail!("expected integer field"),
    }
}

impl FieldEval<'_> {
    fn adapt_field(&mut self, data: &Data, from: Domain) -> Result<Data> {
        for work in self.geo.adapt_work(from, self.domain) {
            self.hold(work)?;
        }
        self.geo.adapt(data, from, self.domain)
    }

    pub(super) fn domain_field(&mut self, domain: Domain, value: &Rc<Field>, op: &DomainOp) -> Result<Data> {
        let (values, groups) = if domain == self.domain {
            let values = self.eval(value)?;
            let groups = if let DomainOp::Accumulate(_, group) = op { Some(self.eval(group)?) } else { None };
            (values, groups)
        } else {
            ensure!(self.domain_depth < 64, "geometry field domain nesting limit");
            let mut src = FieldEval::new(self.geo, domain, self.budget);
            src.domain_depth = self.domain_depth + 1;
            let values = src.eval(value)?;
            let groups = if let DomainOp::Accumulate(_, group) = op { Some(src.eval(group)?) } else { None };
            drop(src);
            self.hold(values.len())?;
            if let Some(groups) = &groups { self.hold(groups.len())?; }
            (values, groups)
        };
        match op {
            DomainOp::OnDomain => self.adapt_field(&values, domain),
            DomainOp::AtIndex(index) => {
                let indices = self.eval(index)?;
                let indices = integers(&indices)?;
                self.hold(indices.len())?;
                let from = indices.iter().map(|&i| usize::try_from(i).ok().filter(|&i| i < values.len())).collect::<Vec<_>>();
                let mut output = Data::zeros(values.kind(), indices.len());
                output.fill_from(&values, &from);
                Ok(output)
            }
            DomainOp::Accumulate(mode, _) => {
                let groups = integers(groups.as_deref().context("missing accumulation groups")?)?;
                self.hold(groups.len())?;
                if domain != self.domain { self.hold(values.len())?; }
                let sum = match &*values {
                    Data::Int(v) => Data::Int(accumulate(v, groups, *mode, i32::wrapping_add)),
                    Data::Float(v) => Data::Float(accumulate(v, groups, *mode, |a, b| a + b)),
                    Data::Vector(v) => Data::Vector(accumulate(v, groups, *mode, mesh_nodes::add)),
                    Data::Bool(_) => bail!("unsupported accumulation type"),
                };
                if domain == self.domain { Ok(sum) } else { self.adapt_field(&sum, domain) }
            }
        }
    }

    pub(super) fn builtin(&mut self, builtin: Builtin) -> Result<Data> {
        use Builtin::*;
        let geo = self.geo;
        let count = geo.domain_size(self.domain);
        if geo.cloud || geo.curves.is_some() {
            return Ok(Data::zeros(builtin.kind(), count));
        }
        let (domain, data) = match builtin {
            ShadeSmooth | EdgeSmooth => {
                let (name, domain) = if matches!(builtin, ShadeSmooth) {
                    ("sharp_face", Domain::Face)
                } else {
                    ("sharp_edge", Domain::Edge)
                };
                let raw = match geo.attr(name) {
                    Some(attr) => geo.adapt(&attr.data, attr.domain, domain)?.convert(Kind::Bool),
                    None => Data::Bool(vec![false; geo.domain_size(domain)]),
                };
                let Data::Bool(mut sharp) = raw else { unreachable!() };
                sharp.iter_mut().for_each(|v| *v = !*v);
                (domain, Data::Bool(sharp))
            }
            MaterialIndex => {
                let data = geo.attr("material_index").map_or_else(
                    || Ok(Data::zeros(Kind::Int, geo.face_count())),
                    |attr| geo.adapt(&attr.data, attr.domain, Domain::Face),
                )?;
                (Domain::Face, data)
            }
            FaceArea => {
                self.hold(geo.corner_verts.len())?;
                let areas = (0..geo.face_count()).map(|face| {
                    let mut corners = geo.face(face).map(|corner| Vec3::from_array(geo.positions[geo.corner_verts[corner] as usize]));
                    let first = corners.next().unwrap();
                    let mut prev = corners.next().unwrap() - first;
                    let mut sum = Vec3::ZERO;
                    for point in corners {
                        let next = point - first;
                        sum += prev.cross(next);
                        prev = next;
                    }
                    0.5 * sum.length()
                }).collect();
                (Domain::Face, Data::Float(areas))
            }
            EdgeAngle { signed } => {
                self.hold(geo.edges.len().saturating_add(geo.corner_verts.len()))?;
                let normals = geo.face_normals();
                // Keep the first edge direction as it occurs on the first face.
                let mut adjacent = vec![([0, 0], 0u8, 0); geo.edges.len()];
                for face in 0..geo.face_count() {
                    for corner in geo.face(face) {
                        let (faces, count, start) = &mut adjacent[geo.corner_edges[corner] as usize];
                        if *count == 0 { *start = geo.corner_verts[corner]; }
                        if *count < 2 { faces[*count as usize] = face; }
                        *count = count.saturating_add(1);
                    }
                }
                let angles = adjacent.into_iter().zip(&geo.edges).map(|(([f0, f1], count, start), &[a, b])| {
                    if count != 2 { return 0.0; }
                    let n0 = Vec3::from_array(normals[f0]);
                    let n1 = Vec3::from_array(normals[f1]);
                    if n0 == Vec3::ZERO || n1 == Vec3::ZERO { return 0.0; }
                    let angle = n0.angle_between(n1);
                    let end = if start == a { b } else { a };
                    let edge = Vec3::from_array(geo.positions[end as usize]) - Vec3::from_array(geo.positions[start as usize]);
                    if signed && n0.cross(n1).dot(edge) < 0.0 { -angle } else { angle }
                }).collect();
                (Domain::Edge, Data::Float(angles))
            }
            Island { count: count_only } => {
                let n = geo.positions.len();
                self.hold(n.saturating_mul(2).saturating_add(geo.edges.len()))?;
                let mut parents: Vec<_> = (0..n).collect();
                use super::gn_element_ops::disjoint_root as root;
                for &[a, b] in &geo.edges {
                    let a = root(&mut parents, a as usize);
                    let b = root(&mut parents, b as usize);
                    parents[a.max(b)] = a.min(b);
                }
                let mut next = 0;
                let mut labels = vec![-1; n];
                let mut islands = if count_only { Vec::new() } else { Vec::with_capacity(n) };
                for i in 0..n {
                    let root = root(&mut parents, i);
                    if labels[root] == -1 { labels[root] = next; next += 1; }
                    if !count_only { islands.push(labels[root]); }
                }
                if count_only { return Ok(Data::Int(vec![next; count])); }
                (Domain::Point, Data::Int(islands))
            }
        };
        if domain == self.domain { Ok(data) } else {
            self.hold(data.len())?;
            self.adapt_field(&data, domain)
        }
    }

    pub(super) fn vector_rotate(&mut self, center: &Rc<Field>, vector: &Rc<Field>, rotation: &VectorRotation, invert: bool) -> Result<Data> {
        let c = self.eval(center)?;
        let v = self.eval(vector)?;
        let (c, v) = (vectors(&c)?, vectors(&v)?);
        let apply = |i: usize, q: Quat| {
            let center = Vec3::from_array(c[i]);
            let q = if invert { q.conjugate() } else { q };
            (center + q * (Vec3::from_array(v[i]) - center)).to_array()
        };
        let out = match rotation {
            VectorRotation::Euler(angles) => {
                let angles = self.eval(angles)?;
                vectors(&angles)?.iter().enumerate().map(|(i, &angle)| apply(i, euler(angle))).collect()
            }
            VectorRotation::Principal(axis, angles) => {
                let angles = self.eval(angles)?;
                floats(&angles)?.iter().enumerate().map(|(i, &angle)| apply(i, Quat::from_axis_angle(*axis, angle))).collect()
            }
            VectorRotation::Axis(axes, angles) => {
                let axes = self.eval(axes)?;
                let angles = self.eval(angles)?;
                vectors(&axes)?.iter().zip(floats(&angles)?).enumerate().map(|(i, (&axis, &angle))| {
                    apply(i, Vec3::from_array(axis).try_normalize().map_or(Quat::IDENTITY, |axis| Quat::from_axis_angle(axis, angle)))
                }).collect()
            }
        };
        Ok(Data::Vector(out))
    }
}

impl Interp<'_, '_> {
    pub(super) fn domain_node(&mut self, frame: &Rc<Frame>, index: usize, out: &Socket) -> Result<Value> {
        let node = &frame.tree.nodes[index];
        let accumulate = node.idname == "GeometryNodeAccumulateField";
        let raw_domain = if accumulate { self.storage_int(node, "NodeAccumulateField", "domain")? } else { i64::from(node.custom1) };
        let domain = if raw_domain == 4 { Domain::Face } else { attribute_domain(raw_domain)? };
        let kind = socket_kind(out).context("unsupported domain field type")?;
        let value = convert(self.field(frame, index, &["Value"])?, kind);
        let op = if accumulate {
            let mode = if named(out, "Leading") { Accumulation::Leading } else if named(out, "Trailing") { Accumulation::Trailing } else { Accumulation::Total };
            DomainOp::Accumulate(mode, convert(self.field(frame, index, &["Group Index"])?, Kind::Int))
        } else if node.idname == "GeometryNodeFieldAtIndex" {
            DomainOp::AtIndex(convert(self.field(frame, index, &["Index"])?, Kind::Int))
        } else {
            DomainOp::OnDomain
        };
        Ok(Value::Field(Rc::new(Field::DomainField { domain, value, op })))
    }

    pub(super) fn vector_rotate_node(&mut self, frame: &Rc<Frame>, index: usize) -> Result<Value> {
        let node = &frame.tree.nodes[index];
        let vector = self.field(frame, index, &["Vector"])?;
        let center = self.field(frame, index, &["Center"])?;
        let rotation = match node.custom1 {
            0 => VectorRotation::Axis(self.field(frame, index, &["Axis"])?, self.field(frame, index, &["Angle"])?),
            1..=3 => VectorRotation::Principal([Vec3::X, Vec3::Y, Vec3::Z][node.custom1 as usize - 1], self.field(frame, index, &["Angle"])?),
            4 => VectorRotation::Euler(self.field(frame, index, &["Rotation"])?),
            _ => bail!("unsupported vector rotation type"),
        };
        Ok(Value::Field(Rc::new(Field::VectorRotate { center, vector, rotation, invert: node.custom2 != 0 })))
    }

    pub(super) fn matrix_input(&mut self, frame: &Rc<Frame>, index: usize, ids: &[&str]) -> Result<Mat4> {
        match self.input(frame, index, find_input(&frame.tree.nodes[index], ids)?)? {
            Value::Matrix(matrix) => Ok(matrix),
            _ => bail!("expected matrix input"),
        }
    }

    pub(super) fn transform_value_node(&mut self, frame: &Rc<Frame>, index: usize, out: &Socket) -> Result<Value> {
        let node = &frame.tree.nodes[index];
        Ok(match node.idname.as_str() {
            "FunctionNodeMatrixMultiply" => Value::Matrix(self.matrix_input(frame, index, &["Matrix"])? * self.matrix_input(frame, index, &["Matrix_001"])?),
            "FunctionNodeInvertMatrix" => {
                let matrix = self.matrix_input(frame, index, &["Matrix"])?;
                let determinant = matrix.determinant();
                let invertible = determinant.is_finite() && determinant != 0.0;
                if named(out, "Invertible") { literal(Scalar::Bool(invertible)) }
                else { Value::Matrix(if invertible { matrix.inverse() } else { Mat4::IDENTITY }) }
            }
            "FunctionNodeTransformPoint" | "FunctionNodeTransformDirection" => {
                let matrix = self.matrix_input(frame, index, &["Transform"])?;
                let direction = node.idname == "FunctionNodeTransformDirection";
                let value = self.field(frame, index, &[if direction { "Direction" } else { "Vector" }])?;
                Value::Field(Rc::new(Field::TransformVector(matrix, direction, value)))
            }
            "FunctionNodeRotateRotation" => {
                let q = self.rotation_input(frame, index, "Rotation")?;
                let by = self.rotation_input(frame, index, "Rotate By")?;
                Value::Rotation(if node.custom1 == 1 { q * by } else { by * q })
            }
            "FunctionNodeAlignRotationToVector" => {
                let q = self.rotation_input(frame, index, "Rotation")?;
                let factor = self.float_input(frame, index, "Factor")?;
                let target = self.vector_input(frame, index, "Vector")?;
                let Some(target) = target.try_normalize() else { return Ok(Value::Rotation(q)); };
                let axes = [Vec3::X, Vec3::Y, Vec3::Z];
                let axis = *axes.get(node.custom1 as usize).context("invalid alignment axis")?;
                let from = q * axis;
                let delta = if let Some(&pivot) = axes.get((node.custom2 as usize).wrapping_sub(1)) {
                    if pivot == axis { return Ok(Value::Rotation(q)); }
                    let pivot = q * pivot;
                    let projected = target - target.dot(pivot) * pivot;
                    let angle = pivot.dot(from.cross(projected)).atan2(from.dot(projected));
                    Quat::from_axis_angle(pivot, angle * factor)
                } else {
                    Quat::IDENTITY.slerp(Quat::from_rotation_arc(from, target), factor)
                };
                Value::Rotation(delta * q)
            }
            _ => unreachable!("transform value node dispatch"),
        })
    }

    pub(super) fn set_ids(&mut self, geo: &Rc<Geo>, selection: &Rc<Field>, id: &Rc<Field>) -> Result<Geo> {
        let mut result = self.copy(geo)?;
        if !geo.positions.is_empty() {
            let mut eval = FieldEval::shared(geo, Domain::Point, self.remaining, &mut self.normals);
            let selection = eval.eval(selection)?;
            let chosen = bools(&selection)?;
            if chosen.contains(&true) {
                let ids = eval.eval(id)?;
                let ids = integers(&ids)?;
                let current = match geo.attr("id") {
                    Some(attr) => geo.adapt(&attr.data, attr.domain, Domain::Point)?.convert(Kind::Int),
                    None => Data::Int((0..ids.len() as i32).collect()),
                };
                let Data::Int(mut current) = current else { unreachable!() };
                for ((dst, &src), &pick) in current.iter_mut().zip(ids).zip(chosen) {
                    if pick { *dst = src; }
                }
                result.set_attr("id", Domain::Point, Data::Int(current), Storage::Array);
            }
        }
        for (source, target) in geo.components.iter().zip(&mut result.components) {
            *target = Rc::new(self.set_ids(source, selection, id)?);
        }
        Ok(result)
    }
}
