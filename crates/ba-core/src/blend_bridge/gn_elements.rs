//! Curve primitives, Bezier handle nodes, instance inputs and element
//! reordering and splitting nodes.

use super::*;
use simzone_components::{Component, select_component};

const HANDLE_FREE: i32 = 0;
const HANDLE_AUTO: i32 = 1;
const HANDLE_VECTOR: i32 = 2;
const HANDLE_ALIGN: i32 = 3;

fn anonymous(frame: &Frame, node: &ba_blend::material::Node, name: &str) -> String {
    format!(".anon.{}.{:x}.{name}", frame.id, node.old)
}

fn geo_value(geo: Geo) -> Value {
    Value::Geo(Some(Rc::new(geo)))
}

fn field_value(field: Field) -> Value {
    Value::Field(Rc::new(field))
}

/// `angle_signed_on_axis_v3v3_v3`: the angle from `a` to `b` in `[0, 2π)`.
fn signed_angle(a: Vec3, b: Vec3, axis: Vec3) -> f32 {
    let length = axis.length_squared();
    let project = |v: Vec3| if length > 0.0 { v - axis * (v.dot(axis) / length) } else { v };
    let (a, b) = (project(a).normalize_or_zero(), project(b).normalize_or_zero());
    let asin = |x: f32| x.clamp(-1.0, 1.0).asin();
    let angle = if a.dot(b) >= 0.0 {
        2.0 * asin((a - b).length() / 2.0)
    } else {
        std::f32::consts::PI - 2.0 * asin((a + b).length() / 2.0)
    };
    if b.cross(a).dot(axis) < 0.0 { std::f32::consts::TAU - angle } else { angle }
}

fn vector_attribute(geo: &Geo, name: &str) -> Vec<[f32; 3]> {
    match geo.attr(name).map(|a| &a.data) {
        Some(Data::Vector(v)) => v.clone(),
        _ => geo.positions.clone(),
    }
}

fn int_attribute(geo: &Geo, name: &str, len: usize) -> Vec<i32> {
    match geo.attr(name).map(|a| &a.data) {
        Some(Data::Int(v)) => v.clone(),
        _ => vec![0; len],
    }
}

fn aligned_handle(position: Vec3, other: Vec3, handle: Vec3) -> Vec3 {
    let length = handle.distance(position);
    let direction = (other - position).normalize_or_zero();
    if direction == Vec3::ZERO { handle } else { position - direction * length }
}

/// `calculate_point_handles` for one Bezier control point.
fn point_handles(types: [i32; 2], position: Vec3, previous: Vec3, next: Vec3, handles: &mut [Vec3; 2]) {
    let [left_type, right_type] = types;
    if left_type == HANDLE_AUTO || right_type == HANDLE_AUTO {
        let (before, after) = (position - previous, next - position);
        let before_length = if before.length() == 0.0 { 1.0 } else { before.length() };
        let after_length = if after.length() == 0.0 { 1.0 } else { after.length() };
        let direction = after / after_length + before / before_length;
        let length = direction.length() * 2.5614;
        if length != 0.0 {
            if left_type == HANDLE_AUTO {
                handles[0] = position - direction * (before_length.min(after_length * 5.0) / length);
            }
            if right_type == HANDLE_AUTO {
                handles[1] = position + direction * (after_length.min(before_length * 5.0) / length);
            }
        }
    }
    if left_type == HANDLE_VECTOR {
        handles[0] = position.lerp(previous, 1.0 / 3.0);
    }
    if right_type == HANDLE_VECTOR {
        handles[1] = position.lerp(next, 1.0 / 3.0);
    }
    if left_type == HANDLE_ALIGN && right_type != HANDLE_ALIGN {
        handles[0] = aligned_handle(position, handles[1], handles[0]);
    } else if left_type != HANDLE_ALIGN && right_type == HANDLE_ALIGN {
        handles[1] = aligned_handle(position, handles[0], handles[1]);
    }
}

/// Recompute the derived handles of every Bezier spline.
fn calculate_auto_handles(geo: &mut Geo) {
    let Some(curves) = geo.curves.clone() else { return };
    let types = int_attribute(geo, "curve_type", curves.ends.len());
    let count = geo.positions.len();
    let (mut left, mut right) = (vector_attribute(geo, "handle_left"), vector_attribute(geo, "handle_right"));
    let left_types = int_attribute(geo, "handle_type_left", count);
    let right_types = int_attribute(geo, "handle_type_right", count);
    for spline in 0..curves.ends.len() {
        if types[spline] != 2 {
            continue;
        }
        let range = simzone_splines::spline_range(&curves, spline);
        if range.len() < 2 {
            continue;
        }
        let p = |i: usize| Vec3::from_array(geo.positions[i]);
        for i in range.clone() {
            let previous = if i > range.start { p(i - 1) }
                else if curves.cyclic[spline] { p(range.end - 1) }
                else { p(i) * 2.0 - p(i + 1) };
            let next = if i + 1 < range.end { p(i + 1) }
                else if curves.cyclic[spline] { p(range.start) }
                else { p(i) * 2.0 - p(i - 1) };
            let mut handles = [Vec3::from_array(left[i]), Vec3::from_array(right[i])];
            point_handles([left_types[i], right_types[i]], p(i), previous, next, &mut handles);
            left[i] = handles[0].to_array();
            right[i] = handles[1].to_array();
        }
    }
    geo.set_attr("handle_left", Domain::Point, Data::Vector(left), Storage::Array);
    geo.set_attr("handle_right", Domain::Point, Data::Vector(right), Storage::Array);
}

fn arc_from_points(
    resolution: usize, [a, b, c]: [Vec3; 3], offset: f32, connect: bool, invert: bool,
) -> (Option<Geo>, Vec3, Vec3, f32) {
    let steps = (resolution - 1) as f32;
    let mut positions = vec![[0.0f32; 3]; resolution + usize::from(connect)];
    let mid = (a + c) / 2.0;
    let mut normal = (a - c).cross(c - b).normalize_or_zero();
    let colinear = (b - a).cross(c - a).length_squared() <= 1e-10;
    let (center, radius) = if colinear || a == c || a == b || b == c || resolution == 2 {
        let (ab, ac, bc) = (a.distance_squared(b), a.distance_squared(c), b.distance_squared(c));
        let (p, q) = if ab > ac && ab > bc { (a, b) } else if bc > ab && bc > ac { (b, c) } else { (a, c) };
        for (i, position) in positions.iter_mut().take(resolution).enumerate() {
            *position = p.lerp(q, i as f32 / steps).to_array();
        }
        (mid, 0.0)
    } else {
        let first = (b - a).normalize_or_zero();
        let second = (c - b).normalize_or_zero();
        let plane = first.cross(second).normalize_or_zero();
        let middle_ab = (a + b) / 2.0;
        let middle_bc = (c + b) / 2.0;
        let matrix = glam::Mat3::from_cols(plane, first, second).transpose();
        if matrix.determinant().abs() <= f32::EPSILON {
            return (None, mid, normal, 0.0);
        }
        let center = matrix.inverse()
            * Vec3::new(plane.dot(middle_ab), first.dot(middle_ab), second.dot(middle_bc));
        let (ra, rb, rc) = ((a - center).normalize_or_zero(), (b - center).normalize_or_zero(), (c - center).normalize_or_zero());
        let radius = center.distance(b);
        let ab = signed_angle(ra, rb, normal) + std::f32::consts::TAU;
        let ac = signed_angle(ra, rc, normal) + std::f32::consts::TAU;
        let mut angle = ac.max(ab) - std::f32::consts::TAU;
        if invert {
            angle = -(std::f32::consts::TAU - angle);
        }
        let step = angle / steps;
        for (i, position) in positions.iter_mut().take(resolution).enumerate() {
            let turn = glam::Mat3::from_axis_angle((-normal).normalize_or_zero(), step * i as f32 + offset);
            *position = (turn * ra * radius + center).to_array();
        }
        (center, radius)
    };
    if connect {
        positions[resolution] = center.to_array();
    }
    if Vec3::Z.dot(normal) < 0.0 {
        normal = -normal;
    }
    (Some(gn_curves::poly(positions, connect)), center, normal, radius)
}

impl Interp<'_, '_> {
    #[inline(never)]
    pub(super) fn element_node(&mut self, frame: &Rc<Frame>, index: usize, out: &Socket) -> Result<Value> {
        let tree = frame.tree.clone();
        let node = &tree.nodes[index];
        match node.idname.as_str() {
            "GeometryNodeCurveArc" => {
                let mode = self.storage_int(node, "NodeGeometryCurvePrimitiveArc", "mode")?;
                let resolution = self.int_input(frame, index, "Resolution")?.max(2) as usize;
                charge(self.remaining, resolution)?;
                let connect = self.bool_input(frame, index, "Connect Center")?;
                let invert = self.bool_input(frame, index, "Invert Arc")?;
                if mode == 0 {
                    let points = [
                        self.vector_input(frame, index, "Start")?,
                        self.vector_input(frame, index, "Middle")?,
                        self.vector_input(frame, index, "End")?,
                    ];
                    let offset = self.float_input(frame, index, "Offset Angle")?;
                    let (curve, center, normal, radius) = arc_from_points(resolution, points, offset, connect, invert);
                    Ok(match out.identifier.as_str() {
                        "Center" => literal(Scalar::Vector(center.to_array())),
                        "Normal" => literal(Scalar::Vector(normal.to_array())),
                        "Radius" => literal(Scalar::Float(radius)),
                        _ => Value::Geo(curve.map(Rc::new)),
                    })
                } else {
                    if !is_geometry(out) {
                        return default_value(out);
                    }
                    let radius = self.float_input(frame, index, "Radius")?;
                    let start = self.float_input(frame, index, "Start Angle")?;
                    let mut sweep = self.float_input(frame, index, "Sweep Angle")?;
                    if invert {
                        sweep = -(std::f32::consts::TAU - sweep);
                    }
                    let step = sweep / (resolution - 1) as f32;
                    let mut positions: Vec<[f32; 3]> = (0..resolution).map(|i| {
                        let theta = step * i as f32 + start;
                        [radius * theta.cos(), radius * theta.sin(), 0.0]
                    }).collect();
                    if connect {
                        positions.push([0.0; 3]);
                    }
                    Ok(geo_value(gn_curves::poly(positions, connect)))
                }
            }
            "GeometryNodeCurvePrimitiveQuadrilateral" => {
                let mode = self.storage_int(node, "NodeGeometryCurvePrimitiveQuad", "mode")?;
                let size = |this: &mut Self, id: &str| -> Result<f32> { Ok(this.float_input(frame, index, id)?.max(0.0)) };
                let positions = match mode {
                    0 => {
                        let (h, w) = (size(self, "Height")? / 2.0, size(self, "Width")? / 2.0);
                        [[w, h, 0.0], [-w, h, 0.0], [-w, -h, 0.0], [w, -h, 0.0]]
                    }
                    1 => {
                        let (h, w) = (size(self, "Height")? / 2.0, size(self, "Width")? / 2.0);
                        let o = self.float_input(frame, index, "Offset")? / 2.0;
                        [[w + o, h, 0.0], [-w + o, h, 0.0], [-w - o, -h, 0.0], [w - o, -h, 0.0]]
                    }
                    2 => {
                        let bottom = size(self, "Bottom Width")? / 2.0;
                        let top = size(self, "Top Width")? / 2.0;
                        let o = self.float_input(frame, index, "Offset")?;
                        let h = size(self, "Height")? / 2.0;
                        [[top + o, h, 0.0], [-top + o, h, 0.0], [-bottom, -h, 0.0], [bottom, -h, 0.0]]
                    }
                    3 => {
                        let w = size(self, "Width")? / 2.0;
                        let bottom = size(self, "Bottom Height")?;
                        let top = self.float_input(frame, index, "Top Height")?;
                        [[0.0, -bottom, 0.0], [w, 0.0, 0.0], [0.0, top, 0.0], [-w, 0.0, 0.0]]
                    }
                    _ => [
                        self.vector_input(frame, index, "Point 1")?.to_array(),
                        self.vector_input(frame, index, "Point 2")?.to_array(),
                        self.vector_input(frame, index, "Point 3")?.to_array(),
                        self.vector_input(frame, index, "Point 4")?.to_array(),
                    ],
                };
                charge(self.remaining, 4)?;
                Ok(geo_value(gn_curves::poly(positions.to_vec(), true)))
            }
            "GeometryNodeCurveStar" => {
                if !is_geometry(out) {
                    return Ok(field_value(Field::Attribute(anonymous(frame, node, &out.identifier), Kind::Bool)));
                }
                let inner = self.float_input(frame, index, "Inner Radius")?.max(0.0);
                let outer = self.float_input(frame, index, "Outer Radius")?.max(0.0);
                let twist = self.float_input(frame, index, "Twist")?;
                let points = self.int_input(frame, index, "Points")?.max(3) as usize;
                charge(self.remaining, points.saturating_mul(2))?;
                let step = std::f32::consts::TAU / points as f32;
                let positions = (0..points * 2).map(|i| {
                    let (radius, theta) = if i % 2 == 0 {
                        (outer, step * (i / 2) as f32)
                    } else {
                        (inner, step * (i / 2) as f32 + step * 0.5 + twist)
                    };
                    [radius * theta.cos(), radius * theta.sin(), 0.0]
                }).collect();
                let mut geo = gn_curves::poly(positions, true);
                if let Some(socket) = node.outputs.iter().find(|s| s.identifier == "Outer Points") {
                    geo.set_attr(&anonymous(frame, node, &socket.identifier), Domain::Point,
                        Data::Bool((0..points * 2).map(|i| i % 2 == 0).collect()), Storage::Array);
                }
                Ok(geo_value(geo))
            }
            "GeometryNodeCurveSpiral" => {
                let rotations = self.float_input(frame, index, "Rotations")?.max(0.0);
                if rotations == 0.0 {
                    return Ok(Value::Geo(None));
                }
                let resolution = self.int_input(frame, index, "Resolution")?.max(1);
                let total = ((resolution as f32 * rotations) as usize).max(1);
                charge(self.remaining, total)?;
                let start = self.float_input(frame, index, "Start Radius")?;
                let end = self.float_input(frame, index, "End Radius")?;
                let height = self.float_input(frame, index, "Height")?;
                let reverse = self.bool_input(frame, index, "Reverse")?;
                let turn = std::f32::consts::TAU * rotations / total as f32 * if reverse { 1.0 } else { -1.0 };
                let positions = (0..=total).map(|i| {
                    let theta = i as f32 * turn;
                    let radius = start + i as f32 * (end - start) / total as f32;
                    [radius * theta.cos(), radius * theta.sin(), height / total as f32 * i as f32]
                }).collect();
                Ok(geo_value(gn_curves::poly(positions, false)))
            }
            "GeometryNodeCurveSetHandles" => {
                let Some(geo) = self.geo(frame, index, &["Curve"])? else { return Ok(Value::Geo(None)) };
                // `GeometryNodeCurveHandleType` is free, auto, vector, align.
                let kind = self.storage_int(node, "NodeGeometryCurveSetHandles", "handle_type")? as i32;
                let mode = self.storage_int(node, "NodeGeometryCurveSetHandles", "mode")?;
                let selection = self.field(frame, index, &["Selection"])?;
                if geo.curves.is_none() || geo.attr("handle_type_left").is_none() || geo.attr("handle_type_right").is_none() {
                    return Ok(Value::Geo(Some(geo)));
                }
                let selected = FieldEval::shared(&geo, Domain::Point, self.remaining, &mut self.normals).bools(&selection)?;
                let mut result = self.copy(&geo)?;
                for (bit, name) in [(1, "handle_type_left"), (2, "handle_type_right")] {
                    if mode & bit == 0 {
                        continue;
                    }
                    let mut types = int_attribute(&result, name, result.positions.len());
                    for (ty, &keep) in types.iter_mut().zip(&selected) {
                        if keep {
                            *ty = kind;
                        }
                    }
                    result.set_attr(name, Domain::Point, Data::Int(types), Storage::Array);
                }
                if kind != HANDLE_FREE {
                    calculate_auto_handles(&mut result);
                }
                Ok(geo_value(result))
            }
            "GeometryNodeCurveHandleTypeSelection" => {
                let ty = "NodeGeometryCurveSelectHandles";
                let kind = self.storage_int(node, ty, "handle_type")? as i32;
                let mode = self.storage_int(node, ty, "mode")?;
                Ok(Value::Field(gn_math::map_field(Kind::Bool, vec![
                    Rc::new(Field::Attribute("handle_type_left".into(), Kind::Int)),
                    Rc::new(Field::Attribute("handle_type_right".into(), Kind::Int)),
                    Rc::new(Field::AttributeExists("handle_type_left".into())),
                ], move |c, n| {
                    let (left, right) = (gn_math::ints(&c[0])?, gn_math::ints(&c[1])?);
                    let exists = bools(&c[2])?;
                    Ok(Data::Bool((0..n).map(|i| {
                        exists[i] && (mode & 1 != 0 && left[i] == kind || mode & 2 != 0 && right[i] == kind)
                    }).collect()))
                })))
            }
            "GeometryNodeSetCurveHandlePositions" => {
                let Some(geo) = self.geo(frame, index, &["Curve"])? else { return Ok(Value::Geo(None)) };
                let left = self.storage_int(node, "NodeGeometrySetCurveHandlePositions", "mode")? == 1;
                let selection = self.field(frame, index, &["Selection"])?;
                let name = if left { "handle_left" } else { "handle_right" };
                let position = self.field_or(frame, index, "Position", Field::Attribute(name.into(), Kind::Vector))?;
                let offset = self.field(frame, index, &["Offset"])?;
                if geo.curves.is_none() || geo.attr("handle_left").is_none() || geo.attr("handle_right").is_none() {
                    return Ok(Value::Geo(Some(geo)));
                }
                let mut eval = FieldEval::shared(&geo, Domain::Point, self.remaining, &mut self.normals);
                let selected = eval.bools(&selection)?;
                let positions = eval.eval(&position)?;
                let offsets = eval.eval(&offset)?;
                drop(eval);
                let (positions, offsets) = (vectors(&positions)?, vectors(&offsets)?);
                let mut result = self.copy(&geo)?;
                let count = result.positions.len();
                let (this, other) = if left { ("left", "right") } else { ("right", "left") };
                let mut types = int_attribute(&result, &format!("handle_type_{this}"), count);
                let mut other_types = int_attribute(&result, &format!("handle_type_{other}"), count);
                let mut handles = vector_attribute(&result, &format!("handle_{this}"));
                let mut other_handles = vector_attribute(&result, &format!("handle_{other}"));
                for i in (0..count).filter(|&i| selected[i]) {
                    // `update_handle_types_for_movement`.
                    match types[i] {
                        HANDLE_AUTO if other_types[i] == HANDLE_AUTO => {
                            types[i] = HANDLE_ALIGN;
                            other_types[i] = HANDLE_ALIGN;
                        }
                        HANDLE_AUTO | HANDLE_VECTOR => types[i] = HANDLE_FREE,
                        HANDLE_ALIGN if other_types[i] != HANDLE_ALIGN => types[i] = HANDLE_FREE,
                        _ => (),
                    }
                    if types[i] == HANDLE_AUTO || types[i] == HANDLE_VECTOR {
                        continue;
                    }
                    handles[i] = mesh_nodes::add(positions[i], offsets[i]);
                    if other_types[i] == HANDLE_ALIGN {
                        other_handles[i] = aligned_handle(Vec3::from_array(result.positions[i]),
                            Vec3::from_array(handles[i]), Vec3::from_array(other_handles[i])).to_array();
                    }
                }
                for (side, types, handles) in [(this, types, handles), (other, other_types, other_handles)] {
                    result.set_attr(&format!("handle_type_{side}"), Domain::Point, Data::Int(types), Storage::Array);
                    result.set_attr(&format!("handle_{side}"), Domain::Point, Data::Vector(handles), Storage::Array);
                }
                calculate_auto_handles(&mut result);
                Ok(geo_value(result))
            }
            "GeometryNodeInputCurveHandlePositions" => {
                let relative = self.field(frame, index, &["Relative"])?;
                let name = if out.identifier == "Left" { "handle_left" } else { "handle_right" };
                Ok(Value::Field(gn_math::map_field(Kind::Vector, vec![
                    Rc::new(Field::Attribute(name.into(), Kind::Vector)),
                    Rc::new(Field::AttributeExists(name.into())),
                    Rc::new(Field::Position),
                    relative,
                ], |c, n| {
                    let (handles, exists) = (vectors(&c[0])?, bools(&c[1])?);
                    let (positions, relative) = (vectors(&c[2])?, bools(&c[3])?);
                    Ok(Data::Vector((0..n).map(|i| match (exists[i], relative[i]) {
                        (false, _) => [0.0; 3],
                        (true, true) => mesh_nodes::sub(handles[i], positions[i]),
                        (true, false) => handles[i],
                    }).collect()))
                })))
            }
            "GeometryNodeInputInstanceScale" | "GeometryNodeInputInstanceRotation" | "GeometryNodeInstanceTransform" => {
                let transform = Rc::new(Field::Attribute("instance_transform".into(), Kind::Matrix));
                Ok(match node.idname.as_str() {
                    "GeometryNodeInstanceTransform" => Value::Field(transform),
                    "GeometryNodeInputInstanceScale" => Value::Field(gn_math::map_field(Kind::Vector, vec![transform], |c, _| {
                        Ok(Data::Vector(gn_field_ops::matrices(&c[0])?.iter()
                            .map(|&m| mesh_nodes::matrix_parts(m).0.to_array()).collect()))
                    })),
                    _ => Value::Field(gn_math::map_field(Kind::Vector, vec![transform], |c, _| {
                        Ok(Data::Vector(gn_field_ops::matrices(&c[0])?.iter()
                            .map(|&m| gn_field_ops::rotation_angles(mesh_nodes::matrix_parts(m).1)).collect()))
                    })),
                })
            }
            "GeometryNodeSetInstanceTransform" => {
                let Some(geo) = self.geo(frame, index, &["Instances"])? else { return Ok(Value::Geo(None)) };
                let selection = self.field(frame, index, &["Selection"])?;
                let transform = self.field(frame, index, &["Transform"])?;
                let Some(instances) = &geo.instances else { return Ok(Value::Geo(Some(geo))) };
                let proxy = Rc::new(instance_fields(instances));
                let mut eval = FieldEval::shared(&proxy, Domain::Point, self.remaining, &mut self.normals);
                let selected = eval.bools(&selection)?;
                let values = eval.eval(&transform)?;
                drop(eval);
                let values = gn_field_ops::matrices(&values)?;
                let mut result = self.copy(&geo)?;
                let transforms = &mut result.instances.as_mut().context("missing instances")?.transforms;
                for (i, transform) in transforms.iter_mut().enumerate() {
                    if selected[i] {
                        *transform = values[i];
                    }
                }
                Ok(geo_value(result))
            }
            "GeometryNodeInstancesToPoints" => {
                let Some(geo) = self.geo(frame, index, &["Instances"])? else { return Ok(Value::Geo(None)) };
                let selection = self.field(frame, index, &["Selection"])?;
                let position = self.field_or(frame, index, "Position", Field::Position)?;
                let radius = self.field(frame, index, &["Radius"])?;
                let Some(instances) = &geo.instances else { return Ok(Value::Geo(None)) };
                let proxy = Rc::new(instance_fields(instances));
                let mut eval = FieldEval::shared(&proxy, Domain::Point, self.remaining, &mut self.normals);
                let selected = eval.bools(&selection)?;
                let positions = eval.eval(&position)?;
                let radii = eval.eval(&radius)?;
                drop(eval);
                let rows: Vec<usize> = (0..selected.len()).filter(|&i| selected[i]).collect();
                if rows.is_empty() {
                    return Ok(Value::Geo(None));
                }
                charge(self.remaining, rows.len())?;
                let positions = vectors(&positions)?;
                let mut points = Geo {
                    positions: rows.iter().map(|&i| positions[i]).collect(),
                    cloud: true,
                    complete: true,
                    ..Geo::default()
                };
                points.set_attr("radius", Domain::Point, radii.gather(&rows), Storage::Array);
                for attr in &instances.attrs {
                    if !matches!(attr.name.as_str(), "position" | "radius" | "instance_transform")
                        && !attr.name.starts_with('.')
                    {
                        points.set_attr(&attr.name, Domain::Point, attr.data.gather(&rows), attr.storage);
                    }
                }
                Ok(geo_value(points))
            }
            "GeometryNodeInputInstanceBounds" => {
                let Some(socket) = node.outputs.iter().find(|s| s.old == out.old) else { bail!("missing output") };
                let maximum = socket.identifier == "Max";
                let radius = self.bool_input(frame, index, "Use Radius")?;
                Ok(field_value(Field::Attribute(
                    format!(".ba_bounds.{}{}", u8::from(maximum), u8::from(radius)), Kind::Vector)))
            }
            "GeometryNodeSetPointRadius" => {
                let Some(geo) = self.geo(frame, index, &["Points"])? else { return Ok(Value::Geo(None)) };
                let selection = self.field(frame, index, &["Selection"])?;
                let radius = self.field(frame, index, &["Radius"])?;
                let mut result = self.copy(&geo)?;
                if result.cloud {
                    self.set_radius(&mut result, &selection, &radius)?;
                }
                for component in &mut result.components {
                    if component.cloud {
                        let mut changed = self.copy(component)?;
                        self.set_radius(&mut changed, &selection, &radius)?;
                        *component = Rc::new(changed);
                    }
                }
                Ok(geo_value(result))
            }
            "GeometryNodeSplitToInstances" => {
                if !is_geometry(out) {
                    return Ok(field_value(Field::Attribute(anonymous(frame, node, &out.identifier), Kind::Int)));
                }
                self.split_to_instances(frame, index)
            }
            "GeometryNodeReplaceMaterial" => {
                let Some(geo) = self.geo(frame, index, &["Geometry"])? else { return Ok(Value::Geo(None)) };
                let material = |this: &mut Self, id: &str| -> Result<u64> {
                    match this.input(frame, index, find_input(node, &[id])?)? {
                        Value::Material(m) => Ok(m),
                        _ => bail!("expected a material input"),
                    }
                };
                let (old, new) = (material(self, "Old")?, material(self, "New")?);
                Ok(Value::Geo(Some(self.replace_material(&geo, old, new, 0)?)))
            }
            "GeometryNodeRenameAttribute" => {
                let Some(geo) = self.geo(frame, index, &["Geometry"])? else { return Ok(Value::Geo(None)) };
                let prefix = self.int_input(frame, index, "Mode")? == 1;
                let old = self.text(frame, index, "Old")?;
                let new = self.text(frame, index, "New")?;
                let overwrite = self.bool_input(frame, index, "Overwrite")?;
                if old.is_empty() || old == new {
                    return Ok(Value::Geo(Some(geo)));
                }
                Ok(Value::Geo(Some(self.rename_attribute(&geo, &old, &new, prefix, overwrite, 0)?)))
            }
            "GeometryNodeGizmoDial" | "GeometryNodeGizmoLinear" | "GeometryNodeGizmoTransform" => Ok(Value::Geo(None)),
            "GeometryNodeInputVoxelIndex" => {
                let (name, kind) = match out.name.as_str() {
                    "X" => (".voxel_x", Kind::Int),
                    "Y" => (".voxel_y", Kind::Int),
                    "Z" => (".voxel_z", Kind::Int),
                    "Is Tile" => (".voxel_tile", Kind::Bool),
                    _ => (".voxel_extent", Kind::Int),
                };
                Ok(Value::Field(Rc::new(Field::Attribute(name.to_owned(), kind))))
            }
            other => bail!("unsupported element node {other}"),
        }
    }

    fn set_radius(&mut self, geo: &mut Geo, selection: &Rc<Field>, radius: &Rc<Field>) -> Result<()> {
        let mut eval = FieldEval::new(geo, Domain::Point, self.remaining);
        let selected = eval.bools(selection)?;
        let values = eval.eval(radius)?;
        drop(eval);
        let mut data = floats(&values)?.to_vec();
        if selected.contains(&false) {
            let old = match geo.attr("radius").map(|a| &a.data) {
                Some(Data::Float(v)) => v.clone(),
                _ => vec![0.0; data.len()],
            };
            for i in 0..data.len() {
                if !selected[i] {
                    data[i] = old[i];
                }
            }
        }
        geo.set_attr("radius", Domain::Point, Data::Float(data), Storage::Array);
        Ok(())
    }

    fn replace_material(&mut self, geo: &Rc<Geo>, old: u64, new: u64, depth: usize) -> Result<Rc<Geo>> {
        ensure!(depth < 64, "instance nesting limit");
        let mut result = self.copy(geo)?;
        for slot in &mut result.materials {
            if *slot == old {
                *slot = new;
            }
        }
        for component in &mut result.components {
            *component = self.replace_material(component, old, new, depth + 1)?;
        }
        if let Some(instances) = &mut result.instances {
            for reference in instances.references.iter_mut().flatten() {
                *reference = self.replace_material(reference, old, new, depth + 1)?;
            }
        }
        Ok(Rc::new(result))
    }

    fn rename_attribute(
        &mut self, geo: &Rc<Geo>, old: &str, new: &str, prefix: bool, overwrite: bool, depth: usize,
    ) -> Result<Rc<Geo>> {
        ensure!(depth < 64, "instance nesting limit");
        let renamed = |attrs: &mut Vec<mesh_nodes::Attr>| {
            let pairs: Vec<(String, String)> = attrs.iter().filter_map(|a| {
                let matches = if prefix { a.name.starts_with(old) && !a.name.starts_with('.') } else { a.name == old };
                matches.then(|| (a.name.clone(), if prefix { format!("{new}{}", &a.name[old.len()..]) } else { new.to_owned() }))
            }).collect();
            for (from, to) in pairs {
                if from == "position" || to.is_empty() || attrs.iter().any(|a| a.name == to) && !overwrite {
                    continue;
                }
                let Some(at) = attrs.iter().position(|a| a.name == from) else { continue };
                let mut attr = attrs.remove(at);
                attrs.retain(|a| a.name != to);
                attr.name = to;
                attrs.push(attr);
            }
        };
        let mut result = self.copy(geo)?;
        renamed(&mut result.attrs);
        for component in &mut result.components {
            *component = self.rename_attribute(component, old, new, prefix, overwrite, depth + 1)?;
        }
        if let Some(instances) = &mut result.instances {
            renamed(&mut instances.attrs);
            for reference in instances.references.iter_mut().flatten() {
                *reference = self.rename_attribute(reference, old, new, prefix, overwrite, depth + 1)?;
            }
        }
        Ok(Rc::new(result))
    }

    fn split_to_instances(&mut self, frame: &Rc<Frame>, index: usize) -> Result<Value> {
        let node = &frame.tree.nodes[index];
        let raw_domain = i64::from(node.custom1);
        let group_socket = node.outputs.iter().find(|s| s.identifier == "Group ID").map(|s| anonymous(frame, node, &s.identifier));
        let Some(geo) = self.geo(frame, index, &["Geometry"])? else { return Ok(Value::Geo(None)) };
        let selection = self.field(frame, index, &["Selection"])?;
        let group_id = convert(self.field(frame, index, &["Group ID"])?, Kind::Int);
        // Blender splits every component that has the domain.
        let components: &[Component] = match raw_domain {
            0 => &[Component::Mesh, Component::Points, Component::Curves],
            1 | 2 => &[Component::Mesh],
            4 => &[Component::Curves],
            _ => &[],
        };
        let mut groups = std::collections::BTreeMap::<i32, Vec<Rc<Geo>>>::new();
        if raw_domain == 5 {
            if let Some(instances) = &geo.instances {
                let proxy = Rc::new(instance_fields(instances));
                let mut eval = FieldEval::shared(&proxy, Domain::Point, self.remaining, &mut self.normals);
                let selected = eval.bools(&selection)?;
                let ids = eval.eval(&group_id)?;
                drop(eval);
                let ids = gn_math::ints(&ids)?;
                let mut rows = std::collections::BTreeMap::<i32, Vec<usize>>::new();
                for i in (0..selected.len()).filter(|&i| selected[i]) {
                    rows.entry(ids[i]).or_default().push(i);
                }
                for (id, rows) in rows {
                    charge(self.remaining, rows.len())?;
                    let part = reorder_instances(instances, &rows);
                    groups.entry(id).or_default().push(Rc::new(Geo { instances: Some(part), complete: true, ..Geo::default() }));
                }
            }
        }
        for &component in components {
            let Some(part) = select_component(&geo, component, self.remaining)? else { continue };
            let domain = match raw_domain {
                0 => Domain::Point,
                1 => Domain::Edge,
                _ => Domain::Face,
            };
            let size = part.domain_size(domain);
            if size == 0 {
                continue;
            }
            let mut eval = FieldEval::shared(&part, domain, self.remaining, &mut self.normals);
            let selected = eval.bools(&selection)?;
            let ids = eval.eval(&group_id)?;
            drop(eval);
            let ids = gn_math::ints(&ids)?;
            let mut masks = std::collections::BTreeMap::<i32, Vec<bool>>::new();
            for i in (0..size).filter(|&i| selected[i]) {
                masks.entry(ids[i]).or_insert_with(|| vec![false; size])[i] = true;
            }
            for (id, mask) in masks {
                let split = match component {
                    Component::Curves if raw_domain == 4 => simzone_layers::select_curves(part.clone(), &mask, self.remaining)?,
                    Component::Curves => {
                        let rows: Vec<usize> = (0..size).filter(|&i| mask[i]).collect();
                        Some(Rc::new(select_curve_points(&part, &rows)?))
                    }
                    _ => match part.copy_selection(&mask, domain, self.remaining)? {
                        mesh_nodes::Kept::Part(kept) => Some(Rc::new(*kept)),
                        mesh_nodes::Kept::Everything => Some(part.clone()),
                        mesh_nodes::Kept::Nothing => None,
                    },
                };
                groups.entry(id).or_default().extend(split);
            }
        }
        if groups.is_empty() {
            return Ok(Value::Geo(None));
        }
        let mut instances = mesh_nodes::Instances {
            references: Vec::with_capacity(groups.len()),
            handles: Vec::with_capacity(groups.len()),
            transforms: vec![Mat4::IDENTITY; groups.len()],
            attrs: Vec::new(),
        };
        let ids: Vec<i32> = groups.keys().copied().collect();
        for parts in groups.into_values() {
            instances.handles.push(instances.references.len() as i32);
            let joined = simzone_components::join_parts(&parts, self.remaining)?;
            instances.references.push(joined);
        }
        if let Some(name) = group_socket {
            instances.attrs.push(mesh_nodes::Attr { name, domain: Domain::Point, data: Data::Int(ids), storage: Storage::Array });
        }
        Ok(geo_value(Geo { instances: Some(instances), complete: true, ..Geo::default() }))
    }

    /// `geometry::sort_indices_by_weights` for every component with the domain.
    pub(super) fn sort_elements(&mut self, frame: &Rc<Frame>, index: usize) -> Result<Value> {
        let node = &frame.tree.nodes[index];
        let raw_domain = i64::from(node.custom1);
        let Some(geo) = self.geo(frame, index, &["Geometry"])? else { return Ok(Value::Geo(None)) };
        let selection = self.field(frame, index, &["Selection"])?;
        let group_id = convert(self.field(frame, index, &["Group ID"])?, Kind::Int);
        let weight = convert(self.field(frame, index, &["Sort Weight"])?, Kind::Float);
        let order = |this: &mut Self, part: &Rc<Geo>, domain: Domain| -> Result<Option<Vec<usize>>> {
            let size = part.domain_size(domain);
            if size == 0 {
                return Ok(None);
            }
            let mut eval = FieldEval::shared(part, domain, this.remaining, &mut this.normals);
            let selected = eval.bools(&selection)?;
            let ids = eval.eval(&group_id)?;
            let weights = eval.eval(&weight)?;
            drop(eval);
            let (ids, weights) = (gn_math::ints(&ids)?, floats(&weights)?);
            let mut order: Vec<usize> = (0..size).collect();
            let mut groups = std::collections::BTreeMap::<i32, Vec<usize>>::new();
            for i in (0..size).filter(|&i| selected[i]) {
                groups.entry(ids[i]).or_default().push(i);
            }
            for members in groups.values() {
                let mut sorted = members.clone();
                sorted.sort_by(|&a, &b| weights[a].partial_cmp(&weights[b]).unwrap_or(std::cmp::Ordering::Equal));
                for (&slot, &source) in members.iter().zip(&sorted) {
                    order[slot] = source;
                }
            }
            Ok(Some(order))
        };
        if raw_domain == 5 {
            let Some(instances) = &geo.instances else { return Ok(Value::Geo(Some(geo))) };
            let proxy = Rc::new(instance_fields(instances));
            let Some(rows) = order(self, &proxy, Domain::Point)? else { return Ok(Value::Geo(Some(geo))) };
            let mut result = self.copy(&geo)?;
            result.instances = Some(reorder_instances(instances, &rows));
            return Ok(geo_value(result));
        }
        let domain = match raw_domain {
            0 => Domain::Point,
            1 => Domain::Edge,
            3 => Domain::Corner,
            _ => Domain::Face,
        };
        ensure!(geo.components.is_empty() && geo.instances.is_none(),
            "sorting a geometry set with several components");
        let supported = if geo.curves.is_some() { matches!(raw_domain, 0 | 4) }
            else if geo.cloud { raw_domain == 0 }
            else { matches!(raw_domain, 0..=2) };
        if !supported {
            return Ok(Value::Geo(Some(geo)));
        }
        let Some(order) = order(self, &geo, domain)? else { return Ok(Value::Geo(Some(geo))) };
        if order.iter().enumerate().all(|(i, &j)| i == j) {
            return Ok(Value::Geo(Some(geo)));
        }
        let mut result = self.copy(&geo)?;
        for attr in &mut result.attrs {
            if attr.domain == domain {
                attr.data = attr.data.gather(&order);
            }
        }
        let mut inverse = vec![0usize; order.len()];
        for (new, &old) in order.iter().enumerate() {
            inverse[old] = new;
        }
        if result.curves.is_some() {
            if domain == Domain::Point {
                result.positions = order.iter().map(|&i| geo.positions[i]).collect();
            } else {
                let layout = geo.curves.as_ref().context("curve layout")?;
                let mut positions = Vec::with_capacity(geo.positions.len());
                let mut points = Vec::with_capacity(geo.positions.len());
                let mut next = mesh_nodes::CurveLayout::default();
                for &spline in &order {
                    let range = simzone_splines::spline_range(layout, spline);
                    positions.extend_from_slice(&geo.positions[range.clone()]);
                    points.extend(range);
                    next.ends.push(positions.len());
                    next.cyclic.push(layout.cyclic[spline]);
                }
                for attr in &mut result.attrs {
                    if attr.domain == Domain::Point {
                        attr.data = attr.data.gather(&points);
                    }
                }
                result.positions = positions;
                result.curves = Some(next);
            }
            return Ok(geo_value(result));
        }
        match domain {
            Domain::Point => {
                result.positions = order.iter().map(|&i| geo.positions[i]).collect();
                for v in result.edges.iter_mut().flatten() {
                    *v = inverse[*v as usize] as i32;
                }
                for v in &mut result.corner_verts {
                    *v = inverse[*v as usize] as i32;
                }
                if result.weights.len() == order.len() {
                    result.weights = order.iter().map(|&i| geo.weights[i].clone()).collect();
                }
            }
            Domain::Edge => {
                result.edges = order.iter().map(|&i| geo.edges[i]).collect();
                for e in &mut result.corner_edges {
                    *e = inverse[*e as usize] as i32;
                }
            }
            _ => {
                let mut corners = Vec::with_capacity(geo.corner_verts.len());
                let mut offsets = Vec::with_capacity(order.len() + 1);
                offsets.push(0);
                for &face in &order {
                    corners.extend(geo.face(face));
                    offsets.push(corners.len() as i32);
                }
                result.corner_verts = corners.iter().map(|&c| geo.corner_verts[c]).collect();
                result.corner_edges = corners.iter().map(|&c| geo.corner_edges[c]).collect();
                result.face_offsets = offsets.into();
                for attr in &mut result.attrs {
                    if attr.domain == Domain::Corner {
                        attr.data = attr.data.gather(&corners);
                    }
                }
            }
        }
        result.source = false;
        Ok(geo_value(result))
    }
}

/// The instance rows as field points, with the columns instance inputs read.
fn instance_fields(instances: &mesh_nodes::Instances) -> Geo {
    let mut proxy = simzone_realize::instance_proxy(instances);
    proxy.set_attr("instance_transform", Domain::Point, Data::Matrix(instances.transforms.clone()), Storage::Array);
    proxy
}

fn reorder_instances(instances: &mesh_nodes::Instances, rows: &[usize]) -> mesh_nodes::Instances {
    mesh_nodes::Instances {
        references: instances.references.clone(),
        handles: rows.iter().map(|&i| instances.handles[i]).collect(),
        transforms: rows.iter().map(|&i| instances.transforms[i]).collect(),
        attrs: instances.attrs.iter().map(|a| mesh_nodes::Attr {
            name: a.name.clone(), domain: a.domain, data: a.data.gather(rows), storage: a.storage,
        }).collect(),
    }
}

/// Keep the control points `rows` of each spline, dropping emptied splines.
fn select_curve_points(geo: &Geo, rows: &[usize]) -> Result<Geo> {
    let layout = geo.curves.as_ref().context("expected curves")?;
    let mut next = mesh_nodes::CurveLayout::default();
    let mut splines = Vec::new();
    let mut at = 0;
    for spline in 0..layout.ends.len() {
        let end = layout.ends[spline];
        let start = at;
        while at < rows.len() && rows[at] < end {
            at += 1;
        }
        if at > start {
            next.ends.push(at);
            next.cyclic.push(layout.cyclic[spline]);
            splines.push(spline);
        }
    }
    let mut result = Geo {
        positions: rows.iter().map(|&i| geo.positions[i]).collect(),
        curves: Some(next),
        materials: geo.materials.clone(),
        complete: geo.complete,
        ..Geo::default()
    };
    for attr in &geo.attrs {
        let data = if attr.domain == Domain::Face { attr.data.gather(&splines) } else { attr.data.gather(rows) };
        result.set_attr(&attr.name, attr.domain, data, attr.storage);
    }
    Ok(result)
}
