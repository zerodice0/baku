use super::*;

/// Blender's Vector Rotate node applies a float axis-angle matrix, not a quaternion.
fn rotate_axis_angle(point: [f32; 3], center: [f32; 3], [x, y, z]: [f32; 3], angle: f32) -> [f32; 3] {
    let len_squared = x * x + y * y + z * z;
    if len_squared <= 1e-35 || len_squared.is_nan() {
        return point;
    }
    let inv_len = len_squared.sqrt().recip();
    let [x, y, z] = [x * inv_len, y * inv_len, z * inv_len];
    let (sin, cos) = (angle.sin(), angle.cos());
    let t = 1. - cos;
    let [xs, ys, zs] = [x * sin, y * sin, z * sin];
    let [xx, yy, zz, xy, xz, yz] = [(x * x) * t, (y * y) * t, (z * z) * t, (x * y) * t, (x * z) * t, (y * z) * t];
    let matrix = [[xx + cos, xy - zs, xz + ys], [xy + zs, yy + cos, yz - xs], [xz - ys, yz + xs, zz + cos]];
    let [x, y, z] = std::array::from_fn(|i| point[i] - center[i]);
    std::array::from_fn(|i| {
        let [a, b, c] = matrix[i];
        a * x + b * y + c * z + center[i]
    })
}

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

#[derive(Clone)]
pub(in crate::blend_bridge::eval) enum DomainOp {
    OnDomain,
    AtIndex(Rc<Field>),
    Accumulate(Accumulation, Rc<Field>),
    /// A per-group statistic named by the node output.
    Statistic(Rc<str>, Rc<Field>),
}

impl DomainOp {
    pub(super) fn children<'a>(&'a self, value: &'a Rc<Field>) -> Vec<&'a Rc<Field>> {
        match self {
            Self::OnDomain => vec![value],
            Self::AtIndex(index) | Self::Accumulate(_, index) | Self::Statistic(_, index) => vec![value, index],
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

/// The statistic of each group, repeated on the group's elements. Integer
/// statistics use integer arithmetic, as Blender's templates do.
fn group_statistic(values: &Data, groups: &[i32], output: &str) -> Result<Data> {
    let mut rows = HashMap::<i32, Vec<usize>>::new();
    for (i, &group) in groups.iter().enumerate() {
        rows.entry(group).or_default().push(i);
    }
    let floats = |of: &dyn Fn(usize) -> f32| -> Result<Vec<f32>> {
        let mut out = vec![0.0; groups.len()];
        for members in rows.values() {
            let result = statistic(output, members.iter().map(|&i| of(i)).collect())?;
            for &i in members {
                out[i] = result;
            }
        }
        Ok(out)
    };
    Ok(match values {
        Data::Float(v) => Data::Float(floats(&|i| v[i])?),
        Data::Vector(v) => {
            let parts = [floats(&|i| v[i][0])?, floats(&|i| v[i][1])?, floats(&|i| v[i][2])?];
            Data::Vector((0..groups.len()).map(|i| [parts[0][i], parts[1][i], parts[2][i]]).collect())
        }
        Data::Int(v) => {
            let mut out = vec![0; groups.len()];
            for members in rows.values() {
                let mut samples: Vec<i32> = members.iter().map(|&i| v[i]).collect();
                let n = samples.len() as i32;
                let sum = samples.iter().fold(0i32, |a, &b| a.wrapping_add(b));
                let spread = || {
                    let mean = sum / n;
                    samples.iter().fold(0i32, |a, &b| a.wrapping_add((mean - b).wrapping_mul(mean - b))) / n
                };
                let result = match output {
                    "Min" => samples.iter().copied().min().unwrap_or(0),
                    "Max" => samples.iter().copied().max().unwrap_or(0),
                    "Mean" => sum / n,
                    "Variance" => spread(),
                    "Standard Deviation" => f64::from(spread()).sqrt() as i32,
                    _ => {
                        samples.sort_unstable();
                        let half = samples.len() / 2;
                        if samples.len() % 2 == 0 { (samples[half - 1] + samples[half]) / 2 } else { samples[half] }
                    }
                };
                for &i in members {
                    out[i] = result;
                }
            }
            Data::Int(out)
        }
        _ => bail!("unsupported statistic type"),
    })
}

pub(in crate::blend_bridge::eval) enum MatrixField {
    Constant(Rc<Mat4>),
    Multiply(Rc<Field>, Rc<Field>),
    Invert(Rc<Field>, bool),
    Compose([Rc<Field>; 3]),
    Part(Rc<Field>, MatrixPart),
}

#[derive(Clone, Copy)]
pub(in crate::blend_bridge::eval) enum MatrixPart { Translation, Rotation, Scale }

impl MatrixField {
    pub(super) fn kind(&self) -> Kind {
        match self {
            Self::Invert(_, true) => Kind::Bool,
            Self::Part(..) => Kind::Vector,
            _ => Kind::Matrix,
        }
    }

    pub(super) fn children(&self) -> Vec<&Rc<Field>> {
        match self {
            Self::Constant(_) => Vec::new(),
            Self::Multiply(a, b) => vec![a, b],
            Self::Invert(m, _) | Self::Part(m, _) => vec![m],
            Self::Compose(args) => args.iter().collect(),
        }
    }
}

pub(super) fn matrix_const(m: Mat4) -> Rc<Field> {
    Rc::new(Field::Matrix(MatrixField::Constant(Rc::new(m))))
}

pub(super) fn matrices(data: &Data) -> Result<&[Mat4]> {
    let Data::Matrix(m) = data else { bail!("expected matrix field values") };
    Ok(m)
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

/// Blender chooses the XYZ Euler solution with the least total rotation.
pub(in crate::blend_bridge::eval) fn rotation_angles(q: Quat) -> [f32; 3] {
    euler_of_matrix(glam::Mat3::from_quat(q))
}

/// `mat3_normalized_to_eul`: the XYZ Euler solution with the smaller angles.
pub(super) fn euler_of_matrix(m: glam::Mat3) -> [f32; 3] {
    let cy = m.x_axis.x.hypot(m.x_axis.y);
    let y = (-m.x_axis.z).atan2(cy);
    if cy <= 16.0 * f32::EPSILON {
        return [(-m.z_axis.y).atan2(m.y_axis.y), y, 0.0];
    }
    let first = [m.y_axis.z.atan2(m.z_axis.z), y, m.x_axis.y.atan2(m.x_axis.x)];
    let second = [
        (-m.y_axis.z).atan2(-m.z_axis.z),
        (-m.x_axis.z).atan2(-cy),
        (-m.x_axis.y).atan2(-m.x_axis.x),
    ];
    let magnitude = |v: [f32; 3]| v[0].abs() + v[1].abs() + v[2].abs();
    if magnitude(second) < magnitude(first) { second } else { first }
}

#[derive(Clone, Copy)]
pub(in crate::blend_bridge::eval) enum RotationMap {
    Canonical,
    ToExpMap,
    FromExpMap,
}

impl RotationMap {
    pub(super) fn apply(self, value: [f32; 3]) -> [f32; 3] {
        match self {
            Self::Canonical => rotation_angles(euler(value)),
            Self::ToExpMap => rotation_expmap(euler(value)),
            Self::FromExpMap => rotation_angles(Quat::from_scaled_axis(Vec3::from_array(value))),
        }
    }
}

pub(super) fn rotation_expmap(q: Quat) -> [f32; 3] {
    let axis = Vec3::new(q.x, q.y, q.z);
    let sin_half = axis.length();
    if sin_half < 0.0005 { return [0.0; 3]; }
    (axis / sin_half * (2.0 * sin_half.atan2(q.w))).to_array()
}

pub(super) fn rotation_expmap_field(value: Value) -> Result<Rc<Field>> {
    Ok(match value {
        Value::Rotation(q) => Rc::new(Field::Const(Scalar::Vector(rotation_expmap(q)))),
        Value::Field(field) if field.kind() == Kind::Vector => Rc::new(Field::RotationMap(RotationMap::ToExpMap, field)),
        _ => bail!("expected a rotation field"),
    })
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

    pub(super) fn field_domain(&self) -> Option<Domain> {
        (!self.geo.instance_proxy).then_some(self.domain)
    }

    pub(super) fn domain_field(&mut self, target: Option<Domain>, curves: bool, value: &Rc<Field>, op: &DomainOp) -> Result<Data> {
        if curves && self.geo.curves.is_none() {
            return Ok(Data::zeros(value.kind(), self.len()));
        }
        let same = target == self.field_domain();
        let domain = match target {
            Some(domain) if !self.geo.instance_proxy => domain,
            None if same => Domain::Point,
            _ => return Ok(Data::zeros(value.kind(), self.geo.domain_size(self.domain))),
        };
        let (values, groups) = if same {
            let values = self.eval(value)?;
            let groups = if let DomainOp::Accumulate(_, group) | DomainOp::Statistic(_, group) = op { Some(self.eval(group)?) } else { None };
            (values, groups)
        } else {
            ensure!(self.domain_depth < 64, "geometry field domain nesting limit");
            let mut src = FieldEval::new(self.geo, domain, self.budget);
            src.domain_depth = self.domain_depth + 1;
            let values = src.eval(value)?;
            let groups = if let DomainOp::Accumulate(_, group) | DomainOp::Statistic(_, group) = op { Some(src.eval(group)?) } else { None };
            drop(src);
            self.hold(values.len())?;
            if let Some(groups) = &groups { self.hold(groups.len())?; }
            (values, groups)
        };
        match op {
            DomainOp::OnDomain => self.adapt_field(&values, domain),
            DomainOp::Statistic(output, _) => {
                let groups = integers(groups.as_deref().context("missing statistic groups")?)?;
                self.hold(groups.len())?;
                let result = group_statistic(&values, groups, output)?;
                if domain == self.domain { Ok(result) } else { self.adapt_field(&result, domain) }
            }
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
                    Data::Matrix(v) => Data::Matrix(accumulate(v, groups, *mode, |a, b| a * b)),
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

    #[inline(never)]
    pub(super) fn matrix_values(&mut self, op: &MatrixField) -> Result<Data> {
        let invertible = |m: &Mat4| {
            let d = m.determinant();
            d.is_finite() && d != 0.0
        };
        Ok(match op {
            MatrixField::Constant(m) => Data::Matrix(vec![**m; self.geo.domain_size(self.domain)]),
            MatrixField::Multiply(a, b) => {
                let (a, b) = (self.eval(a)?, self.eval(b)?);
                Data::Matrix(matrices(&a)?.iter().zip(matrices(&b)?).map(|(&a, &b)| a * b).collect())
            }
            MatrixField::Invert(m, report) => {
                let m = self.eval(m)?;
                let m = matrices(&m)?;
                if *report { Data::Bool(m.iter().map(invertible).collect()) }
                else { Data::Matrix(m.iter().map(|m| if invertible(m) { m.inverse() } else { Mat4::IDENTITY }).collect()) }
            }
            MatrixField::Compose([translation, rotation, scale]) => {
                let (translation, rotation, scale) = (self.eval(translation)?, self.eval(rotation)?, self.eval(scale)?);
                Data::Matrix(vectors(&translation)?.iter().zip(vectors(&rotation)?).zip(vectors(&scale)?)
                    .map(|((&t, &q), &s)| Mat4::from_scale_rotation_translation(
                        Vec3::from_array(s), euler(q), Vec3::from_array(t),
                    )).collect())
            }
            MatrixField::Part(m, part) => {
                let m = self.eval(m)?;
                Data::Vector(matrices(&m)?.iter().map(|&m| {
                    if matches!(part, MatrixPart::Translation) { return m.w_axis.truncate().to_array(); }
                    let (scale, rotation, _) = mesh_nodes::matrix_parts(m);
                    match part {
                        MatrixPart::Scale => scale.to_array(),
                        MatrixPart::Rotation => rotation_angles(rotation),
                        MatrixPart::Translation => unreachable!(),
                    }
                }).collect())
            }
        })
    }

    #[inline(never)]
    pub(super) fn mix_rotation(&mut self, factor: &Rc<Field>, a: &Rc<Field>, b: &Rc<Field>, clamp: bool) -> Result<Data> {
        let (factor, a, b) = (self.eval(factor)?, self.eval(a)?, self.eval(b)?);
        Ok(Data::Vector(floats(&factor)?.iter().zip(vectors(&a)?).zip(vectors(&b)?)
            .map(|((&t, &a), &b)| {
                let t = if clamp { t.clamp(0.0, 1.0) } else { t };
                let (a, b) = (Quat::from_scaled_axis(Vec3::from_array(a)), Quat::from_scaled_axis(Vec3::from_array(b)));
                rotation_angles(a.slerp(b, t))
            }).collect()))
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
        let apply_axis = |i: usize, axis: [f32; 3], angle: f32| {
            let angle = if invert { -angle } else { angle };
            rotate_axis_angle(v[i], c[i], axis, angle)
        };
        let out = match rotation {
            VectorRotation::Euler(angles) => {
                let angles = self.eval(angles)?;
                vectors(&angles)?.iter().enumerate().map(|(i, &angle)| apply(i, euler(angle))).collect()
            }
            VectorRotation::Principal(axis, angles) => {
                let angles = self.eval(angles)?;
                floats(&angles)?.iter().enumerate().map(|(i, &angle)| apply_axis(i, axis.to_array(), angle)).collect()
            }
            VectorRotation::Axis(axes, angles) => {
                let axes = self.eval(axes)?;
                let angles = self.eval(angles)?;
                vectors(&axes)?.iter().zip(floats(&angles)?).enumerate().map(|(i, (&axis, &angle))| {
                    apply_axis(i, axis, angle)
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
        let statistic = matches!(node.idname.as_str(),
            "GeometryNodeFieldMinAndMax" | "GeometryNodeFieldAverage" | "GeometryNodeFieldVariance");
        let raw_domain = if accumulate { self.storage_int(node, "NodeAccumulateField", "domain")? }
            else if statistic { i64::from(node.custom2) } else { i64::from(node.custom1) };
        let curves = raw_domain == 4;
        let domain = match raw_domain {
            4 => Some(Domain::Face),
            5 | 6 => None,
            _ => Some(attribute_domain(raw_domain)?),
        };
        let op = if accumulate {
            let mode = if named(out, "Leading") { Accumulation::Leading } else if named(out, "Trailing") { Accumulation::Trailing } else { Accumulation::Total };
            DomainOp::Accumulate(mode, convert(self.field(frame, index, &["Group Index"])?, Kind::Int))
        } else if node.idname == "GeometryNodeFieldAtIndex" {
            DomainOp::AtIndex(convert(self.field(frame, index, &["Index"])?, Kind::Int))
        } else if statistic {
            DomainOp::Statistic(out.identifier.as_str().into(),
                convert(self.field(frame, index, &["Group Index", "Group ID"])?, Kind::Int))
        } else {
            DomainOp::OnDomain
        };
        if out.type_code == 2 {
            let input = find_input(node, &["Value"])?;
            let (rgb, alpha) = simzone_values::color_fields(self.input(frame, index, input)?)?;
            let rgb = Rc::new(Field::DomainField { domain, curves, value: rgb, op: op.clone() });
            let alpha = Rc::new(Field::DomainField { domain, curves, value: alpha, op });
            return Ok(Value::Field(Rc::new(Field::Color(rgb, alpha))));
        }
        if out.type_code == 14 {
            let value = rotation_expmap_field(self.input(frame, index, find_input(node, &["Value"])?)?)?;
            let field = Rc::new(Field::DomainField { domain, curves, value, op });
            return Ok(Value::Field(Rc::new(Field::RotationMap(RotationMap::FromExpMap, field))));
        }
        let kind = socket_kind(out).context("unsupported domain field type")?;
        let value = convert(self.field(frame, index, &["Value"])?, kind);
        Ok(Value::Field(Rc::new(Field::DomainField { domain, curves, value, op })))
    }

    #[inline(never)]
    pub(super) fn mix_rotation_node(&mut self, frame: &Rc<Frame>, index: usize) -> Result<Value> {
        let node = &frame.tree.nodes[index];
        let a = rotation_expmap_field(self.input(frame, index, find_input(node, &["A_Rotation"])?)?)?;
        let b = rotation_expmap_field(self.input(frame, index, find_input(node, &["B_Rotation"])?)?)?;
        let factor = self.field(frame, index, &["Factor_Float"])?;
        let clamp = self.storage_int(node, "NodeShaderMix", "clamp_factor")? != 0;
        Ok(Value::Field(Rc::new(Field::MixRotation { factor, a, b, clamp })))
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

    pub(super) fn image_info_node(&mut self, frame: &Rc<Frame>, index: usize, out: &Socket) -> Result<Value> {
        use ::image::{ImageDecoder, ImageReader};
        let input = find_input(&frame.tree.nodes[index], &["Image"])?;
        let Value::Image(old) = self.input(frame, index, input)? else { bail!("expected an image input") };
        if old == 0 { return default_value(out); }
        let image = self.file.get(old).filter(|v| v.ty() == "Image").context("missing image")?;
        let (width, height, alpha) = if image.int("source") == 4 {
            let tile = image.field("tiles").and_then(|list| list.follow("first")).unwrap_or(image);
            (tile.int("gen_x") as i32, tile.int("gen_y") as i32, tile.int("gen_depth") == 32)
        } else {
            let image = self.file.images().find(|image| image.old == old).context("missing image")?;
            let bytes = image.packed_bytes(self.file).context("image information requires generated or packed image data")?;
            let decoder = ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format()?.into_decoder()?;
            let (width, height) = decoder.dimensions();
            (i32::try_from(width)?, i32::try_from(height)?, decoder.color_type().has_alpha())
        };
        Ok(literal(if named(out, "Width") { Scalar::Int(width) }
            else if named(out, "Height") { Scalar::Int(height) }
            else if named(out, "Has Alpha") { Scalar::Bool(alpha) }
            else if named(out, "Frame Count") { Scalar::Int(1) }
            else if named(out, "FPS") { Scalar::Float(0.0) }
            else { bail!("unsupported image information output") }))
    }

    pub(super) fn matrix_input(&mut self, frame: &Rc<Frame>, index: usize, ids: &[&str]) -> Result<Mat4> {
        match self.input(frame, index, find_input(&frame.tree.nodes[index], ids)?)? {
            Value::Matrix(matrix) => Ok(matrix),
            Value::Field(field) => self.constant_matrix(&field),
            _ => bail!("expected a constant matrix input"),
        }
    }

    pub(super) fn constant_matrix(&mut self, field: &Rc<Field>) -> Result<Mat4> {
        ensure!(field.kind() == Kind::Matrix && self.is_const(field), "expected a constant matrix input");
        let geo = Geo { positions: vec![[0.0; 3]], ..Geo::default() };
        let values = FieldEval::new(&geo, Domain::Point, self.remaining).eval(field)?;
        Ok(matrices(&values)?[0])
    }

    pub(super) fn transform_value_node(&mut self, frame: &Rc<Frame>, index: usize, out: &Socket) -> Result<Value> {
        let node = &frame.tree.nodes[index];
        Ok(match node.idname.as_str() {
            "FunctionNodeMatrixMultiply" => Value::Field(Rc::new(Field::Matrix(MatrixField::Multiply(
                self.field(frame, index, &["Matrix"])?, self.field(frame, index, &["Matrix_001"])?,
            )))),
            "FunctionNodeInvertMatrix" => Value::Field(Rc::new(Field::Matrix(MatrixField::Invert(
                self.field(frame, index, &["Matrix"])?, named(out, "Invertible"),
            )))),
            "FunctionNodeTransformPoint" | "FunctionNodeTransformDirection" => {
                let matrix = self.field(frame, index, &["Transform"])?;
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
        if !geo.positions.is_empty()
            && let Some(data) = self.updated_ids(geo, selection, id)?
        {
            result.set_attr("id", Domain::Point, data, Storage::Array);
        }
        if let Some(instances) = &mut result.instances {
            let mut proxy = simzone_realize::instance_proxy(instances);
            if let Some(data) = self.updated_ids(&proxy, selection, id)? {
                proxy.set_attr("id", Domain::Point, data, Storage::Array);
                instances.attrs = proxy.attrs;
            }
        }
        for (source, target) in geo.components.iter().zip(&mut result.components) {
            *target = Rc::new(self.set_ids(source, selection, id)?);
        }
        Ok(result)
    }

    fn updated_ids(&mut self, geo: &Geo, selection: &Rc<Field>, id: &Rc<Field>) -> Result<Option<Data>> {
        let mut eval = FieldEval::new(geo, Domain::Point, self.remaining);
        let chosen = eval.bools(selection)?;
        if !chosen.contains(&true) { return Ok(None); }
        let ids = eval.eval(id)?;
        let ids = integers(&ids)?;
        let data = match geo.attr("id") {
            Some(attr) => geo.adapt(&attr.data, attr.domain, Domain::Point)?.convert(Kind::Int),
            None => Data::zeros(Kind::Int, ids.len()),
        };
        let Data::Int(mut current) = data else { unreachable!() };
        for ((dst, &src), &pick) in current.iter_mut().zip(ids).zip(&chosen) {
            if pick { *dst = src; }
        }
        Ok(Some(Data::Int(current)))
    }
}
