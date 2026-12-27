//! Implicit shapes, points and curves.
use super::Reading;
use super::mesh::{self, Mesh};
use super::values::{self, Column};
use openusd::usd::Prim;
use std::f64::consts::{FRAC_PI_2, PI, TAU};

pub(super) fn is_shape(type_name: &str) -> bool {
    matches!(
        type_name,
        "Capsule" | "Capsule_1" | "Cylinder" | "Cylinder_1" | "Cone" | "Cube" | "Sphere" | "Plane"
    )
}

/// Segments around the axis, as USD's implicit-surface generators use.
const RADIAL: usize = 10;

#[derive(Default)]
struct Surface {
    points: Vec<[f32; 3]>,
    counts: Vec<i32>,
    indices: Vec<i32>,
    /// Axis frame: two radial directions, then the axis.
    basis: [usize; 3],
}

impl Surface {
    fn point(&mut self, u: f64, v: f64, w: f64) {
        let mut p = [0.0; 3];
        p[self.basis[0]] = u as f32;
        p[self.basis[1]] = v as f32;
        p[self.basis[2]] = w as f32;
        self.points.push(p);
    }

    fn ring(&mut self, radius: f64, w: f64) -> usize {
        let start = self.points.len();
        for j in 0..RADIAL {
            let (sin, cos) = (TAU * j as f64 / RADIAL as f64).sin_cos();
            self.point(radius * cos, radius * sin, w);
        }
        start
    }

    fn face(&mut self, corners: &[usize]) {
        self.counts.push(corners.len() as i32);
        self.indices.extend(corners.iter().map(|&i| i as i32));
    }

    fn bottom_fan(&mut self, center: usize, ring: usize) {
        for j in 0..RADIAL {
            self.face(&[ring + (j + 1) % RADIAL, ring + j, center]);
        }
    }

    fn top_fan(&mut self, ring: usize, center: usize) {
        for j in 0..RADIAL {
            self.face(&[ring + j, ring + (j + 1) % RADIAL, center]);
        }
    }

    fn band(&mut self, below: usize, above: usize) {
        for j in 0..RADIAL {
            let next = (j + 1) % RADIAL;
            self.face(&[below + j, below + next, above + next, above + j]);
        }
    }

    /// A pole, rings of `(radius, height)` and the other pole.
    fn revolve(&mut self, bottom: f64, rings: &[(f64, f64)], top: f64) {
        self.point(0.0, 0.0, bottom);
        let starts: Vec<usize> = rings.iter().map(|&(r, w)| self.ring(r, w)).collect();
        let top_index = self.points.len();
        self.point(0.0, 0.0, top);
        if let (Some(&first), Some(&last)) = (starts.first(), starts.last()) {
            self.bottom_fan(0, first);
            for pair in starts.windows(2) {
                self.band(pair[0], pair[1]);
            }
            self.top_fan(last, top_index);
        }
    }
}

struct ShapeValues<'a>(&'a Prim);

impl ShapeValues<'_> {
    fn number(&self, name: &str, default: f64) -> Result<f64, String> {
        Ok(values::number(self.0, name)?.unwrap_or(default))
    }
}

fn surface(prim: &Prim, type_name: &str) -> Result<Surface, String> {
    let value = ShapeValues(prim);
    let axis = values::token(prim, "axis")?.unwrap_or_else(|| "Z".into());
    let mut s = Surface {
        basis: match axis.as_str() {
            "X" => [1, 2, 0],
            "Y" => [2, 0, 1],
            _ => [0, 1, 2],
        },
        ..Surface::default()
    };
    match type_name {
        "Cube" => {
            let h = (value.number("size", 2.0)? / 2.0) as f32;
            s.points = [
                [1., 1., 1.], [-1., 1., 1.], [-1., -1., 1.], [1., -1., 1.],
                [-1., -1., -1.], [-1., 1., -1.], [1., 1., -1.], [1., -1., -1.],
            ]
            .map(|p: [f32; 3]| p.map(|c| c * h))
            .to_vec();
            for face in [[0, 1, 2, 3], [4, 5, 6, 7], [0, 6, 5, 1], [4, 7, 3, 2], [0, 3, 7, 6], [4, 2, 1, 5]] {
                s.face(&face);
            }
        }
        "Plane" => {
            let w = (value.number("width", 2.0)? / 2.0) as f32;
            let l = (value.number("length", 2.0)? / 2.0) as f32;
            s.points = match axis.as_str() {
                "X" => vec![[0., l, w], [0., -l, w], [0., -l, -w], [0., l, -w]],
                "Y" => vec![[-w, 0., l], [w, 0., l], [w, 0., -l], [-w, 0., -l]],
                _ => vec![[w, l, 0.], [-w, l, 0.], [-w, -l, 0.], [w, -l, 0.]],
            };
            s.face(&[0, 1, 2, 3]);
        }
        "Sphere" => {
            let r = value.number("radius", 1.0)?;
            let rings: Vec<(f64, f64)> = (1..RADIAL)
                .map(|i| {
                    let (sin, cos) = (-FRAC_PI_2 + PI * i as f64 / RADIAL as f64).sin_cos();
                    (r * cos, r * sin)
                })
                .collect();
            s.revolve(-r, &rings, r);
        }
        "Capsule" | "Capsule_1" => {
            let (bottom, top) = if type_name == "Capsule" {
                let r = value.number("radius", 0.5)?;
                (r, r)
            } else {
                (value.number("radiusBottom", 0.5)?, value.number("radiusTop", 0.5)?)
            };
            let h = value.number("height", 1.0)?;
            // Cap spheres tangent to the side, centred on the axis.
            let delta = bottom - top;
            let theta = if h > 0.0 { (delta / h).atan() } else { 0.0 };
            let stretch = if h > 0.0 { h.hypot(delta) / h } else { 1.0 };
            let lift = if h > 0.0 { delta / h } else { 0.0 };
            let (rb, rt) = (bottom * stretch, top * stretch);
            let (zb, zt) = (-h / 2.0 - bottom * lift, h / 2.0 - top * lift);
            let total = 8_usize;
            let below = ((total as f64 * (FRAC_PI_2 + theta) / PI).round() as usize).clamp(1, total - 1);
            let above = total - below;
            let mut rings = Vec::with_capacity(total);
            for k in 1..=below {
                let lat = -FRAC_PI_2 + (FRAC_PI_2 + theta) * k as f64 / below as f64;
                rings.push((rb * lat.cos(), zb + rb * lat.sin()));
            }
            for k in 0..above {
                let lat = theta + (FRAC_PI_2 - theta) * k as f64 / above as f64;
                rings.push((rt * lat.cos(), zt + rt * lat.sin()));
            }
            s.revolve(zb - rb, &rings, zt + rt);
        }
        _ => {
            let cone = type_name == "Cone";
            let (bottom, top) = match type_name {
                "Cylinder_1" => (value.number("radiusBottom", 1.0)?, value.number("radiusTop", 1.0)?),
                _ => {
                    let r = value.number("radius", 1.0)?;
                    (r, if cone { 0.0 } else { r })
                }
            };
            let h = value.number("height", 2.0)? / 2.0;
            s.point(0.0, 0.0, -h);
            let cap = s.ring(bottom, -h);
            let lower = s.ring(bottom, -h);
            let upper = s.ring(top, h);
            s.bottom_fan(0, cap);
            s.band(lower, upper);
            if !cone {
                let lid = s.ring(top, h);
                let center = s.points.len();
                s.point(0.0, 0.0, h);
                s.top_fan(lid, center);
            }
        }
    }
    Ok(s)
}

const SHAPE_ATTRIBUTES: [&str; 8] =
    ["axis", "height", "radius", "radiusTop", "radiusBottom", "size", "width", "length"];

pub(super) fn shape_varies(prim: &Prim) -> Result<bool, String> {
    Ok(SHAPE_ATTRIBUTES.iter().any(|name| values::varies(&prim.attribute(*name)))
        || values::primvar_attributes(prim)?.iter().any(values::varies))
}

pub(super) fn shape(prim: &Prim, type_name: &str, reading: &mut Reading<'_>) -> Result<Mesh, String> {
    let surface = surface(prim, type_name)?;
    let mut mesh = Mesh {
        positions: surface.points,
        face_offsets: std::iter::once(0)
            .chain(surface.counts.iter().scan(0, |total, &n| {
                *total += n;
                Some(*total)
            }))
            .collect(),
        corner_verts: surface.indices,
        sharp_faces: type_name == "Cube",
        ..Mesh::default()
    };
    if reading.options.read_mesh_colors {
        let mut color_name: Option<String> = None;
        for primvar in values::primvars(prim, &mut reading.warnings)? {
            if values::is_color(&primvar.type_name) && (color_name.is_none() || primvar.name == "displayColor") {
                color_name = Some(primvar.name.clone());
            }
            mesh::generic_primvar(&mut mesh, primvar, false, &mut reading.warnings);
        }
        mesh.color_active = color_name;
    }
    Ok(mesh)
}

/// One attribute of a point cloud or curves; `curve` picks the curve domain.
pub(super) struct Attribute {
    pub name: String,
    pub curve: bool,
    pub column: Column,
}

impl Attribute {
    fn point(name: &str, column: Column) -> Self {
        Self { name: name.into(), curve: false, column }
    }

    fn curve(name: &str, column: Column) -> Self {
        Self { name: name.into(), curve: true, column }
    }
}

#[derive(Default)]
pub(super) struct Points {
    pub count: usize,
    pub attributes: Vec<Attribute>,
}

fn to_linear(column: &mut Column, attr: &openusd::usd::Attribute) {
    if let Column::Color(colors) = column
        && values::srgb_encoded(attr)
    {
        for c in colors {
            for v in &mut c[..3] {
                *v = values::linear(*v);
            }
        }
    }
}

/// `copy_primvar_to_blender_attribute` on a domain of `size` elements.
fn sized(primvar: values::Primvar, size: usize) -> Column {
    let values::Primvar { attr, interpolation, column, .. } = primvar;
    let mut column = match interpolation.as_str() {
        "constant" => column.gather((0..size).map(|_| 0)),
        "faceVarying" => column.gather(0..size),
        _ => column.fit(size),
    };
    to_linear(&mut column, &attr);
    column
}

fn floats(prim: &Prim, name: &str) -> Result<Vec<f32>, String> {
    Ok(values::get(prim, name)?.and_then(values::floats).unwrap_or_default())
}

fn float3s(prim: &Prim, name: &str) -> Result<Vec<[f32; 3]>, String> {
    Ok(values::get(prim, name)?.and_then(values::float3s).unwrap_or_default())
}

fn ints(prim: &Prim, name: &str) -> Result<Vec<i32>, String> {
    Ok(values::get(prim, name)?.and_then(values::ints).unwrap_or_default())
}

pub(super) fn animated(prim: &Prim, names: &[&str]) -> Result<bool, String> {
    Ok(names.iter().any(|name| values::varies(&prim.attribute(*name)))
        || values::primvar_attributes(prim)?.iter().any(values::varies))
}

pub(super) fn points(prim: &Prim) -> Result<Points, String> {
    let positions = float3s(prim, "points")?;
    let count = positions.len();
    let mut points = Points {
        count,
        attributes: vec![Attribute::point("position", Column::Float3(positions))],
    };
    let widths = floats(prim, "widths")?;
    if let Some(&first) = widths.first() {
        let radii = if values::interpolation(&prim.attribute("widths"), "vertex") == "constant" {
            vec![first / 2.0; count]
        } else {
            (0..count).map(|i| widths.get(i).map_or(0.01, |w| w / 2.0)).collect()
        };
        points.attributes.push(Attribute::point("radius", Column::Float(radii)));
    }
    let ids = ints(prim, "ids")?;
    if !ids.is_empty() {
        let column = Column::Int((0..count).map(|i| ids.get(i).copied().unwrap_or(0)).collect());
        points.attributes.push(Attribute::point("id", column));
    }
    let velocities = float3s(prim, "velocities")?;
    if !velocities.is_empty() {
        points.attributes.push(Attribute::point("velocity", Column::Float3(velocities).fit(count)));
    }
    for attr in values::primvar_attributes(prim)? {
        let type_name = values::type_name(&attr);
        if !type_name.ends_with("[]") {
            continue;
        }
        // Blender stops at the first type it cannot hold.
        if !values::is_convertible(&type_name) {
            break;
        }
        let Some(value) = values::value(&attr)? else { continue };
        let interpolation = values::interpolation(&attr, "constant");
        let name = values::stripped(&attr).to_owned();
        let Some(column) = values::flattened(&attr, value)? else { continue };
        if column.len() == 0 {
            continue;
        }
        let primvar = values::Primvar { name: name.clone(), attr, type_name, interpolation, column };
        let column = sized(primvar, count);
        points.attributes.retain(|a| a.name != name);
        points.attributes.push(Attribute::point(&name, column));
    }
    Ok(points)
}

#[derive(Default)]
pub(super) struct Curves {
    pub sizes: Vec<i32>,
    pub attributes: Vec<Attribute>,
    pub custom_knots: Vec<f32>,
}

const BEZIER_ALIGN: i32 = 3;
const CURVE_POLY: i32 = 1;
const CURVE_BEZIER: i32 = 2;
const CURVE_NURBS: i32 = 3;
const CURVE_CATMULL_ROM: i32 = 0;

fn curve_primvars(prim: &Prim, curves: &mut Curves, points: usize, warnings: &mut Vec<String>) -> Result<(), String> {
    let count = curves.sizes.len();
    for primvar in values::primvars(prim, warnings)? {
        let curve = match primvar.interpolation.as_str() {
            "vertex" | "varying" => false,
            "constant" | "uniform" => true,
            other => {
                warnings.push(format!(
                    "Primvar '{}' (interpolation {other}, type {}) cannot be converted to Blender",
                    primvar.name, primvar.type_name
                ));
                continue;
            }
        };
        if primvar.column.len() == 0 {
            continue;
        }
        let name = primvar.name.clone();
        let column = sized(primvar, if curve { count } else { points });
        curves.attributes.retain(|a| a.name != name);
        curves.attributes.push(Attribute { name, curve, column });
    }
    Ok(())
}

pub(super) fn basis_curves(prim: &Prim, reading: &mut Reading<'_>) -> Result<Curves, String> {
    let counts = ints(prim, "curveVertexCounts")?;
    let usd_points = float3s(prim, "points")?;
    let widths = floats(prim, "widths")?;
    let kind = values::token(prim, "type")?.unwrap_or_else(|| "cubic".into());
    let basis = values::token(prim, "basis")?.unwrap_or_else(|| "bezier".into());
    let cyclic = values::token(prim, "wrap")?.as_deref() == Some("periodic");
    let curve_type = match (kind.as_str(), basis.as_str()) {
        ("cubic", "bezier") => CURVE_BEZIER,
        ("cubic", "bspline") => CURVE_NURBS,
        ("cubic", "catmullRom") => CURVE_CATMULL_ROM,
        _ => CURVE_POLY,
    };
    let bezier = curve_type == CURVE_BEZIER;
    let mut curves = Curves::default();
    let minimum = if bezier { 3 } else { 1 };
    if counts.is_empty() || counts.iter().any(|&c| c < minimum) {
        return Ok(curves);
    }
    let control = |n: i32| if bezier { if cyclic { n / 3 } else { n / 3 + 1 } } else { n };
    curves.sizes = counts.iter().map(|&n| control(n)).collect();
    let total: usize = curves.sizes.iter().map(|&n| n as usize).sum();
    let n = counts.len();
    let fill = |value: i32, len: usize| Column::Int8(vec![value; len]);
    if curve_type != CURVE_CATMULL_ROM {
        curves.attributes.push(Attribute::curve("curve_type", fill(curve_type, n)));
    }
    if cyclic {
        curves.attributes.push(Attribute::curve("cyclic", Column::Bool(vec![1; n])));
    }
    if curve_type == CURVE_NURBS {
        curves.attributes.push(Attribute::curve("nurbs_order", fill(if kind == "cubic" { 4 } else { 2 }, n)));
    }
    let mut positions = vec![[0.0; 3]; total];
    let mut left = Vec::new();
    let mut right = Vec::new();
    if bezier {
        left = vec![[0.0; 3]; total];
        right = vec![[0.0; 3]; total];
        let mirror = |p: [f32; 3], q: [f32; 3]| std::array::from_fn(|k| 2.0 * p[k] - q[k]);
        let (mut usd_start, mut start) = (0_usize, 0_usize);
        for (&usd_count, &count) in counts.iter().zip(&curves.sizes) {
            let end = (usd_start + usd_count as usize).min(usd_points.len());
            let span = &usd_points[usd_start.min(end)..end];
            for cp in 0..count as usize {
                let offset = cp * 3;
                let at = start + cp;
                if span.is_empty() {
                    continue;
                }
                if offset == 0 {
                    positions[at] = span[0];
                    right[at] = span.get(1).copied().unwrap_or(span[0]);
                    left[at] = mirror(positions[at], right[at]);
                } else if offset >= span.len() - 1 {
                    positions[at] = span[span.len() - 1];
                    left[at] = span[span.len().saturating_sub(2)];
                    right[at] = mirror(positions[at], left[at]);
                } else {
                    positions[at] = span[offset];
                    left[at] = span[offset - 1];
                    right[at] = span[offset + 1];
                }
            }
            start += count as usize;
            usd_start += usd_count as usize;
        }
    } else {
        for (slot, p) in positions.iter_mut().zip(&usd_points) {
            *slot = *p;
        }
    }
    curves.attributes.insert(0, Attribute::point("position", Column::Float3(positions)));
    if bezier && !usd_points.is_empty() {
        curves.attributes.extend([
            Attribute::point("handle_type_left", fill(BEZIER_ALIGN, total)),
            Attribute::point("handle_type_right", fill(BEZIER_ALIGN, total)),
            Attribute::point("handle_right", Column::Float3(right)),
            Attribute::point("handle_left", Column::Float3(left)),
        ]);
    }
    if usd_points.is_empty() {
        return Ok(curves);
    }
    if !widths.is_empty() {
        let interpolation = values::interpolation(&prim.attribute("widths"), "vertex");
        let radii = if interpolation == "constant" || widths.len() == 1 {
            vec![widths[0] / 2.0; total]
        } else {
            let mut radii = vec![0.01; total];
            if bezier && interpolation == "vertex" {
                let (mut usd_start, mut start) = (0_usize, 0_usize);
                for (&usd_count, &count) in counts.iter().zip(&curves.sizes) {
                    for cp in 0..count as usize {
                        radii[start + cp] = widths[(usd_start + cp * 3).min(widths.len() - 1)] / 2.0;
                    }
                    start += count as usize;
                    usd_start += usd_count as usize;
                }
            } else if !cyclic && interpolation == "varying" && matches!(curve_type, CURVE_NURBS | CURVE_CATMULL_ROM) {
                // Blender has no cubic varying widths: repeat the ends.
                let (mut start, mut width_start) = (0_usize, 0_usize);
                for &count in &counts {
                    let count = count as usize;
                    let width_count = count.saturating_sub(2).max(2);
                    let (Some(source), Some(target)) = (
                        widths.get(width_start..width_start + width_count),
                        radii.get_mut(start..start + count),
                    ) else {
                        break;
                    };
                    if let [first, .., last] = *source {
                        if let Some(slot) = target.first_mut() {
                            *slot = first / 2.0;
                        }
                        if let Some(slot) = target.last_mut() {
                            *slot = last / 2.0;
                        }
                    }
                    for (i, &w) in source.iter().enumerate() {
                        if let Some(slot) = target.get_mut(i + 1) {
                            *slot = w / 2.0;
                        }
                    }
                    start += count;
                    width_start += width_count;
                }
            } else {
                for (slot, &w) in radii.iter_mut().zip(&widths) {
                    *slot = w / 2.0;
                }
            }
            radii
        };
        curves.attributes.push(Attribute::point("radius", Column::Float(radii)));
    }
    let velocities = float3s(prim, "velocities")?;
    if !velocities.is_empty() {
        curves.attributes.push(Attribute::point("velocity", Column::Float3(velocities).fit(total)));
    }
    curve_primvars(prim, &mut curves, total, &mut reading.warnings)?;
    Ok(curves)
}

/// `determine_knots_mode`.
fn knots_mode(knots: &[f32], order: usize, cyclic: bool) -> i32 {
    const NORMAL: i32 = 0;
    const ENDPOINT: i32 = 1;
    const BEZIER: i32 = 2;
    const ENDPOINT_BEZIER: i32 = 3;
    const CUSTOM: i32 = 4;
    let mut multiplicity = Vec::new();
    let mut m = 1;
    for pair in knots.windows(2) {
        if pair[0] == pair[1] {
            m += 1;
        } else {
            multiplicity.push(m);
            m = 1;
        }
    }
    multiplicity.push(m);
    if knots.is_empty() || multiplicity.len() < 2 {
        return NORMAL;
    }
    let head = multiplicity[0];
    let tail = multiplicity[multiplicity.len() - 1];
    let inner = &multiplicity[1..multiplicity.len() - 1];
    let degree = order.saturating_sub(1);
    let endpoint = if cyclic { tail >= degree } else { head == order && tail >= order };
    if degree > 1 && inner.iter().all(|&v| v == degree) {
        return if endpoint { ENDPOINT_BEZIER } else { BEZIER };
    }
    if endpoint {
        return ENDPOINT;
    }
    let values = &knots[head.min(knots.len())..knots.len().saturating_sub(tail).max(head.min(knots.len()))];
    if values.len() > 2 {
        let delta = values[1] - values[0];
        if delta < 0.0 {
            return NORMAL;
        }
        if (2..inner.len().min(values.len())).any(|i| values[i] - values[i - 1] != delta) {
            return CUSTOM;
        }
    }
    NORMAL
}

pub(super) fn nurbs_curves(prim: &Prim, reading: &mut Reading<'_>) -> Result<Curves, String> {
    let counts = ints(prim, "curveVertexCounts")?;
    let orders = ints(prim, "order")?;
    let mut curves = Curves::default();
    if counts.len() != orders.len() || counts.iter().chain(&orders).any(|&v| v < 0) {
        reading.warnings.push(format!("Invalid curve vertex counts or orders for NURBS prim {}", prim.path()));
        return Ok(curves);
    }
    if counts.is_empty() || counts.iter().any(|&c| c < 2) {
        return Ok(curves);
    }
    let points = float3s(prim, "points")?;
    let knots: Vec<f32> = floats(prim, "knots")?;
    let widths = floats(prim, "widths")?;
    let mut weights = floats(prim, "pointWeights")?;
    if !weights.is_empty() && weights.len() != points.len() {
        reading.warnings.push(format!("Invalid curve weights count for NURBS prim {}", prim.path()));
        weights.clear();
    }
    let mut velocities = float3s(prim, "velocities")?;
    if !velocities.is_empty() && velocities.len() != points.len() {
        reading.warnings.push(format!("Invalid curve velocity count for NURBS prim {}", prim.path()));
        velocities.clear();
    }
    // Per curve: USD points, Blender points and knots.
    struct Span {
        usd_start: usize,
        start: usize,
        count: usize,
        knot_start: usize,
        knot_count: usize,
        cyclic: bool,
    }
    let mut spans = Vec::with_capacity(counts.len());
    let (mut usd_start, mut start, mut knot_start) = (0_usize, 0_usize, 0_usize);
    for (&n, &order) in counts.iter().zip(&orders) {
        let (n, order) = (n as usize, order as usize);
        let knot_count = n + order;
        let degree = order.saturating_sub(1);
        let current = points.get(usd_start..usd_start + n);
        let cyclic = knot_count >= 4
            && knot_start + knot_count <= knots.len()
            && current.is_some_and(|p| degree <= p.len() && p[..degree] == p[p.len() - degree..]);
        let count = if cyclic { n.saturating_sub(degree) } else { n };
        spans.push(Span { usd_start, start, count, knot_start, knot_count, cyclic });
        usd_start += n;
        start += count;
        knot_start += knot_count;
    }
    curves.sizes = spans.iter().map(|s| s.count as i32).collect();
    let total = start;
    let gather = |source_len: usize| {
        let mut indices = vec![usize::MAX; total];
        for span in &spans {
            for i in 0..span.count {
                if span.usd_start + i < source_len {
                    indices[span.start + i] = span.usd_start + i;
                }
            }
        }
        indices
    };
    let position_column = Column::Float3(points.clone()).gather(gather(points.len()).into_iter());
    curves.attributes.push(Attribute::point("position", position_column));
    curves.attributes.push(Attribute::curve("curve_type", Column::Int8(vec![CURVE_NURBS; counts.len()])));
    if points.is_empty() {
        return Ok(curves);
    }
    curves.attributes.push(Attribute::curve(
        "cyclic",
        Column::Bool(spans.iter().map(|s| i32::from(s.cyclic)).collect()),
    ));
    curves.attributes.push(Attribute::curve(
        "nurbs_order",
        Column::Int8(orders.iter().map(|&o| o.clamp(2, 127)).collect()),
    ));
    let modes: Vec<i32> = spans
        .iter()
        .zip(&orders)
        .map(|(span, &order)| {
            let end = (span.knot_start + span.knot_count).min(knots.len());
            knots_mode(&knots[span.knot_start.min(end)..end], order as usize, span.cyclic)
        })
        .collect();
    for (span, &mode) in spans.iter().zip(&modes) {
        if mode == 4 {
            curves.custom_knots.extend(
                (span.knot_start..span.knot_start + span.knot_count)
                    .map(|i| knots.get(i).copied().unwrap_or(0.0).max(0.0)),
            );
        }
    }
    curves.attributes.push(Attribute::curve("knots_mode", Column::Int8(modes)));
    if !weights.is_empty() {
        let column = Column::Float(weights).gather(gather(points.len()).into_iter());
        curves.attributes.push(Attribute::point("nurbs_weight", column));
    }
    if !velocities.is_empty() {
        let column = Column::Float3(velocities).gather(gather(points.len()).into_iter());
        curves.attributes.push(Attribute::point("velocity", column));
    }
    if !widths.is_empty() {
        let interpolation = values::interpolation(&prim.attribute("widths"), "vertex");
        let mut radii = vec![0.01; total];
        if interpolation == "constant" || widths.len() == 1 {
            radii.fill(widths[0] / 2.0);
        } else if interpolation == "varying" {
            for (curve, span) in spans.iter().enumerate() {
                let radius = widths.get(curve).map_or(0.01, |w| w / 2.0);
                radii[span.start..span.start + span.count].fill(radius);
            }
        } else if interpolation == "vertex" {
            for (slot, i) in radii.iter_mut().zip(gather(widths.len())) {
                if let Some(w) = widths.get(i) {
                    *slot = w / 2.0;
                }
            }
        }
        curves.attributes.push(Attribute::point("radius", Column::Float(radii)));
    }
    if spans.iter().all(|s| !s.cyclic) {
        curve_primvars(prim, &mut curves, total, &mut reading.warnings)?;
    }
    Ok(curves)
}
