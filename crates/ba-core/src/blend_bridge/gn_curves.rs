use super::{
    super::{
        charge,
        mesh_nodes::{Attr, CurveLayout, Data, Domain, Geo, Storage},
        node_curve,
    },
    gn_primitives, vectors,
};
use anyhow::{Context, Result, bail, ensure};
use glam::{Quat, Vec3};
use std::ops::Range;

pub(super) fn text_instances(
    text: ba_blend::font::NodeTextLayout,
    pivot: i32,
    attr_names: [Option<String>; 3],
    budget: &mut usize,
) -> Result<super::super::mesh_nodes::Instances> {
    use super::super::mesh_nodes::Instances;
    use glam::Mat4;
    use std::{collections::HashMap, rc::Rc};

    let n = text.placements.len();
    charge(budget, n)?;
    let mut instances = Instances {
        references: Vec::new(),
        handles: Vec::with_capacity(n),
        transforms: Vec::with_capacity(n),
        attrs: Vec::new(),
    };
    let mut handles = HashMap::new();
    let mut empty = None;
    let [line_name, word_name, pivot_name] = attr_names;
    let mut lines = line_name.as_ref().map(|_| Vec::with_capacity(n));
    let mut words = word_name.as_ref().map(|_| Vec::with_capacity(n));
    let mut pivots = pivot_name.as_ref().map(|_| Vec::with_capacity(n));
    let scale = |[x, y]: [f32; 2]| [x * text.size, y * text.size, 0.0];
    for placement in text.placements {
        let ch = placement.character;
        let (handle, origin) = if let Some(&entry) = handles.get(&ch) {
            entry
        } else {
            let glyph = &text.glyphs[&ch];
            let point_count = glyph.contours.iter().map(Vec::len).sum::<usize>();
            let entry = if point_count == 0 {
                let handle = if let Some(handle) = empty { handle } else {
                    let handle = i32::try_from(instances.references.len())?;
                    instances.references.push(None);
                    empty = Some(handle);
                    handle
                };
                (handle, [0.0; 3])
            } else {
                charge(budget, point_count)?;
                let mut curves = CurveLayout::default();
                let mut points = Vec::with_capacity(point_count);
                let mut left = Vec::with_capacity(point_count);
                let mut right = Vec::with_capacity(point_count);
                let mut left_type = Vec::with_capacity(point_count);
                let mut right_type = Vec::with_capacity(point_count);
                for contour in &glyph.contours {
                    for i in 0..contour.len() {
                        let p = contour[i];
                        let position = Vec3::from_array(scale(p.position));
                        let prev = contour[(i + contour.len() - 1) % contour.len()].position;
                        let next = contour[(i + 1) % contour.len()].position;
                        let handle = |vector, v, adjacent| if vector {
                            position.lerp(Vec3::from_array(scale(adjacent)), 1.0 / 3.0).to_array()
                        } else { scale(v) };
                        points.push(position.to_array());
                        left.push(handle(p.vector_left, p.handle_left, prev));
                        right.push(handle(p.vector_right, p.handle_right, next));
                        left_type.push(2 * i32::from(p.vector_left));
                        right_type.push(2 * i32::from(p.vector_right));
                    }
                    curves.ends.push(points.len());
                    curves.cyclic.push(true);
                }
                let origin = if pivots.is_some() {
                    let (min, max) = points.iter().map(|&p| Vec3::from_array(p))
                        .fold((Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)),
                            |(a, b), p| (a.min(p), b.max(p)));
                    let mid = (min + max) * 0.5;
                    let x = match pivot { 1 | 4 => min.x, 3 | 6 => max.x, _ => mid.x };
                    let y = match pivot { 1..=3 => max.y, 4..=6 => min.y, _ => mid.y };
                    [x, y, 0.0]
                } else { [0.0; 3] };
                let count = curves.ends.len();
                let mut geo = Geo { positions: points, curves: Some(curves), complete: true, ..Geo::default() };
                for (name, data) in [
                    ("handle_left", Data::Vector(left)), ("handle_right", Data::Vector(right)),
                    ("handle_type_left", Data::Int(left_type)), ("handle_type_right", Data::Int(right_type)),
                ] {
                    geo.set_attr(name, Domain::Point, data, Storage::Array);
                }
                geo.set_attr("curve_type", Domain::Face, Data::Int(vec![2; count]), Storage::Single);
                geo.set_attr("resolution", Domain::Face, Data::Int(vec![12; count]), Storage::Single);
                let handle = i32::try_from(instances.references.len())?;
                instances.references.push(Some(Rc::new(geo)));
                (handle, origin)
            };
            handles.insert(ch, entry);
            entry
        };
        instances.handles.push(handle);
        let [x, y] = placement.position;
        instances.transforms.push(Mat4::from_translation(Vec3::new(x, y, 0.0)));
        if let Some(values) = &mut lines { values.push(placement.line); }
        if let Some(values) = &mut words { values.push(placement.word); }
        if let Some(values) = &mut pivots { values.push(origin); }
    }
    for (name, data) in [
        (line_name, lines.map(Data::Int)),
        (word_name, words.map(Data::Int)),
        (pivot_name, pivots.map(Data::Vector)),
    ] {
        if let (Some(name), Some(data)) = (name, data) {
            instances.attrs.push(Attr { name, domain: Domain::Point, data, storage: Storage::Array });
        }
    }
    Ok(instances)
}

fn layout(geo: &Geo) -> Result<&CurveLayout> {
    geo.curves.as_ref().context("expected curves")
}

fn splines(curves: &CurveLayout) -> impl Iterator<Item = (Range<usize>, bool)> + '_ {
    curves
        .ends
        .iter()
        .copied()
        .zip(curves.cyclic.iter().copied())
        .scan(0, |start, (end, cyclic)| {
            let range = *start..end;
            *start = end;
            Some((range, cyclic))
        })
}

pub(super) fn set_poly_type(geo: &mut Geo) {
    let count = geo.curves.as_ref().expect("curve layout").ends.len();
    if count > 0 {
        geo.set_attr("curve_type", Domain::Face, Data::Int(vec![1; count]), Storage::Single);
    }
}

pub(super) fn poly(points: Vec<[f32; 3]>, cyclic: bool) -> Geo {
    let n = points.len();
    let mut geo = Geo {
        positions: points,
        curves: Some(CurveLayout {
            ends: vec![n],
            cyclic: vec![cyclic],
            ..Default::default()
        }),
        complete: true,
        ..Geo::default()
    };
    set_poly_type(&mut geo);
    geo
}

pub(super) fn mesh_to_curve(
    geo: &Geo,
    selection: &[bool],
    faces: bool,
    budget: &mut usize,
) -> Result<Geo> {
    let mut curves = CurveLayout::default();
    let mut vertices = Vec::new();
    if faces {
        for (f, &selected) in selection.iter().enumerate() {
            if !selected {
                continue;
            }
            let range = geo.face(f);
            vertices.extend(geo.corner_verts[range].iter().map(|&v| v as usize));
            curves.ends.push(vertices.len());
            curves.cyclic.push(true);
        }
    } else {
        let mut adj = vec![Vec::new(); geo.positions.len()];
        for (i, &[a, b]) in geo.edges.iter().enumerate() {
            if selection[i] {
                adj[a as usize].push(i);
                adj[b as usize].push(i);
            }
        }
        let mut seen = vec![false; geo.edges.len()];
        let mut path = |start: usize, mut edge: usize| {
            if seen[edge] {
                return;
            }
            let mut current = start;
            vertices.push(start);
            let cyclic = loop {
                seen[edge] = true;
                let [a, b] = geo.edges[edge].map(|v| v as usize);
                current = if a == current { b } else { a };
                if current == start {
                    break true;
                }
                vertices.push(current);
                if adj[current].len() != 2 {
                    break false;
                }
                let Some(next) = adj[current].iter().find(|&&i| !seen[i]) else {
                    break false;
                };
                edge = *next;
            };
            curves.ends.push(vertices.len());
            curves.cyclic.push(cyclic);
        };
        for (v, edges) in adj.iter().enumerate() {
            if edges.len() != 2 {
                for &i in edges {
                    path(v, i);
                }
            }
        }
        // Cyclic components have no endpoints. Use edge order as the tie-break.
        drop(path);
        for (i, &[a, b]) in geo.edges.iter().enumerate() {
            if !selection[i] || seen[i] {
                continue;
            }
            let start = a as usize;
            let mut current = b as usize;
            seen[i] = true;
            vertices.push(start);
            while current != start {
                vertices.push(current);
                let Some(&next) = adj[current].iter().find(|&&e| !seen[e]) else {
                    break;
                };
                seen[next] = true;
                let [u, v] = geo.edges[next].map(|v| v as usize);
                current = if u == current { v } else { u };
            }
            curves.ends.push(vertices.len());
            curves.cyclic.push(current == start);
        }
    }
    charge(budget, vertices.len())?;
    curves_from_vertices(geo, curves, &vertices)
}

pub(super) fn curves_from_vertices(geo: &Geo, curves: CurveLayout, vertices: &[usize]) -> Result<Geo> {
    let mut out = Geo {
        positions: vertices.iter().map(|&v| geo.positions[v]).collect(),
        curves: Some(curves),
        complete: geo.complete,
        ..Geo::default()
    };
    set_poly_type(&mut out);
    for a in &geo.attrs {
        if matches!(
            a.name.as_str(),
            "curve_type" | "sharp_edge" | "sharp_face" | "material_index"
        ) || a.name.starts_with(".ba_")
        {
            continue;
        }
        let data = if a.domain == Domain::Point {
            a.data.gather(vertices)
        } else {
            geo.read_attr(a, Domain::Point)?.0.gather(vertices)
        };
        out.set_attr(&a.name, Domain::Point, data, Storage::Array);
    }
    Ok(out)
}

#[derive(Clone, Copy)]
pub(super) struct Sample {
    pub a: usize,
    pub b: usize,
    pub t: f32,
}

impl Sample {
    pub(super) fn point(i: usize) -> Self {
        Self { a: i, b: i, t: 0.0 }
    }
    pub(super) fn vector(self, values: &[[f32; 3]]) -> [f32; 3] {
        let Self { a, b, t } = self;
        Vec3::from_array(values[a])
            .lerp(Vec3::from_array(values[b]), t)
            .to_array()
    }
}

pub(super) struct ArcLength {
    pub distances: Vec<f32>,
    range: Range<usize>,
    cyclic: bool,
}

impl ArcLength {
    pub(super) fn new(positions: &[[f32; 3]], range: Range<usize>, cyclic: bool) -> Self {
        let mut distances = Vec::with_capacity(range.len() + usize::from(cyclic));
        distances.push(0.0);
        let mut total = 0.0;
        let n = range.len();
        for i in 1..n + usize::from(cyclic) {
            let a = Vec3::from_array(positions[range.start + i - 1]);
            let b = Vec3::from_array(positions[range.start + i % n]);
            total += a.distance(b);
            distances.push(total);
        }
        Self {
            distances,
            range,
            cyclic,
        }
    }
    pub(super) fn length(&self) -> f32 {
        self.distances.last().copied().unwrap_or(0.0)
    }
    pub(super) fn at(&self, d: f32) -> Sample {
        if d <= 0.0 || self.range.len() == 1 {
            return Sample::point(self.range.start);
        }
        if d >= self.length() {
            return Sample::point(if self.cyclic {
                self.range.start
            } else {
                self.range.end - 1
            });
        }
        let b = self
            .distances
            .partition_point(|&v| v <= d)
            .clamp(1, self.distances.len() - 1);
        let (d1, d2) = (self.distances[b - 1], self.distances[b]);
        Sample {
            a: self.range.start + b - 1,
            b: self.range.start + b % self.range.len(),
            t: (d - d1) / (d2 - d1),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Rebuild {
    Count(i32),
    Length { length: f32, keep_last: bool },
    Fillet {
        radius: f32,
        count: i32,
        limit: bool,
    },
}

pub(super) fn rebuild(
    geo: &Geo,
    operation: impl Fn(usize) -> Option<Rebuild>,
    budget: &mut usize,
) -> Result<Geo> {
    let mut result = Geo {
        complete: geo.complete,
        materials: geo.materials.clone(),
        ..Geo::default()
    };
    let mut curves = CurveLayout::default();
    let mut samples = Vec::new();
    let mut resampled = Vec::with_capacity(layout(geo)?.ends.len());
    for (i, (range, cyclic)) in splines(layout(geo)?).enumerate() {
        let first_sample = samples.len();
        let mode = operation(i);
        resampled.push(matches!(mode, Some(Rebuild::Count(_) | Rebuild::Length { .. })));
        if let Some(mode) = mode {
            match mode {
                Rebuild::Count(_) | Rebuild::Length { .. } => {
                    let arc = ArcLength::new(&geo.positions, range.clone(), cyclic);
                    let n = match mode {
                        Rebuild::Count(n) => n.max(1) as usize,
                        Rebuild::Length { length, keep_last } => {
                            if length <= 0.0 { 1 } else {
                                ((arc.length() / length) as usize).saturating_add(1).max(if keep_last {2} else {1})
                            }
                        },
                        _ => unreachable!(),
                    };
                    charge(budget, n)?;
                    let delta = arc.length() / (n - usize::from(!cyclic && n > 1)).max(1) as f32;
                    samples.extend((0..n).map(|j| arc.at(j as f32 * delta)));
                }
                Rebuild::Fillet {
                    radius,
                    count,
                    limit,
                } => {
                    let count = count.max(1) as usize;
                    charge(
                        budget,
                        range
                            .len()
                            .checked_mul(count + 1)
                            .context("curve fillet size overflow")?,
                    )?;
                    for j in range.clone() {
                        let p = Vec3::from_array(geo.positions[j]);
                        let endpoint = !cyclic && (j == range.start || j + 1 == range.end);
                        let len = range.len();
                        if endpoint || len < 3 || radius <= 0.0 {
                            samples.push(Sample::point(j));
                            result.positions.push(p.to_array());
                            continue;
                        }
                        let prev = range.start + (j - range.start + len - 1) % len;
                        let next = range.start + (j - range.start + 1) % len;
                        let left = Vec3::from_array(geo.positions[prev]) - p;
                        let right = Vec3::from_array(geo.positions[next]) - p;
                        let (a, b) = (left.normalize_or_zero(), right.normalize_or_zero());
                        let dot = a.dot(b).clamp(-1.0, 1.0);
                        if a == Vec3::ZERO || b == Vec3::ZERO || dot.abs() >= 1.0 - 1e-6 {
                            samples.push(Sample::point(j));
                            result.positions.push(p.to_array());
                            continue;
                        }
                        let half = 0.5 * dot.acos();
                        let mut offset = radius / half.tan();
                        if limit {
                            offset = offset.min(left.length().min(right.length()) * 0.5);
                        }
                        let center = p + (a + b).normalize_or_zero() * (offset / half.cos());
                        let first = (p + a * offset) - center;
                        let last = (p + b * offset) - center;
                        let axis = first.cross(last).normalize_or_zero();
                        let angle = first.angle_between(last);
                        for k in 0..=count {
                            let q = center
                                + Quat::from_axis_angle(axis, angle * (k as f32 / count as f32))
                                    * first;
                            samples.push(Sample::point(j));
                            result.positions.push(q.to_array());
                        }
                    }
                }
            }
        } else {
            charge(budget, range.len())?;
            samples.extend(range.map(Sample::point));
        }
        if !matches!(mode, Some(Rebuild::Fillet { .. })) {
            result.positions.extend(samples[first_sample..].iter().map(|s| s.vector(&geo.positions)));
        }
        if mode.is_none() && let Some(knots)=layout(geo)?.knots.get(&i) {
            curves.knots.insert(i,knots.clone());
        }
        curves.ends.push(samples.len());
        curves.cyclic.push(cyclic);
    }
    result.curves = Some(curves);
    for a in &geo.attrs {
        if a.domain == Domain::Face {
            result.attrs.push(a.clone());
        } else {
            let mut data = sample_data(&a.data, &samples);
            if matches!(a.name.as_str(), "handle_left" | "handle_right" | "handle_type_left" | "handle_type_right" | "nurbs_weight")
                && resampled.contains(&true)
            {
                let layout = result.curves.as_ref().unwrap();
                for (range, _) in splines(layout).zip(&resampled).filter_map(|(s,&selected)| selected.then_some(s)) {
                    match &mut data {
                        Data::Vector(v) => v[range].fill([0.; 3]),
                        Data::Int(v) => v[range].fill(0),
                        Data::Float(v) => v[range].fill(0.),
                        Data::Bool(v) => v[range].fill(false),
                        Data::Matrix(v) => v[range].fill(glam::Mat4::IDENTITY),
                    }
                }
            }
            result.set_attr(&a.name, Domain::Point, data, Storage::Array);
        }
    }
    Ok(result)
}

pub(super) fn sample_data(data: &Data, samples: &[Sample]) -> Data {
    match data {
        Data::Bool(v) => Data::Bool(samples.iter().map(|s| v[if s.t < 0.5 { s.a } else { s.b }]).collect()),
        Data::Int(v) => Data::Int(samples.iter().map(|s| {
            (v[s.a] as f64 * (1.0 - f64::from(s.t)) + v[s.b] as f64 * f64::from(s.t)).round() as i32
        }).collect()),
        Data::Float(v) => Data::Float(samples.iter().map(|s| v[s.a] * (1.0 - s.t) + v[s.b] * s.t).collect()),
        Data::Vector(v) => Data::Vector(samples.iter().map(|s| s.vector(v)).collect()),
        Data::Matrix(v) => Data::Matrix(samples.iter().map(|s| {
            if s.a == s.b || s.t == 0.0 { v[s.a] }
            else if s.t == 1.0 { v[s.b] }
            else { super::mesh_nodes::mix_matrices([(v[s.a], 1.0 - s.t), (v[s.b], s.t)]) }
        }).collect()),
    }
}

pub(super) fn tangents(positions: &[[f32; 3]], cyclic: bool) -> Vec<Vec3> {
    let points: Vec<_> = positions.iter().copied().map(Vec3::from_array).collect();
    if cyclic && points.len() >= 3 {
        (0..points.len())
            .map(|i| {
                let p = points[i];
                let previous =
                    (p - points[(i + points.len() - 1) % points.len()]).normalize_or_zero();
                let next = (points[(i + 1) % points.len()] - p).normalize_or_zero();
                let t = (previous + next).normalize_or_zero();
                if t == Vec3::ZERO { Vec3::Z } else { t }
            })
            .collect()
    } else {
        node_curve::open_tangents(&points).unwrap_or_else(|| vec![Vec3::Z; points.len()])
    }
}

pub(super) fn frames(positions: &[[f32; 3]], cyclic: bool) -> (Vec<Vec3>, Vec<Vec3>) {
    let tangents = tangents(positions, cyclic);
    let normals = node_curve::open_normals_minimum(&tangents);
    (tangents, normals)
}

pub(super) fn to_points(mut geo: Geo, [tangent, normal, rotation]: [&str; 3]) -> Result<Geo> {
    for name in [tangent, normal] {
        let attr = geo.attrs.iter_mut().find(|a| a.name == name).context("missing evaluated curve frame")?;
        let Data::Vector(values) = &mut attr.data else { bail!("invalid curve frame attribute"); };
        for value in values { *value = Vec3::from_array(*value).normalize_or_zero().to_array(); }
    }
    let tangents = vectors(&geo.attr(tangent).unwrap().data)?;
    let normals = vectors(&geo.attr(normal).unwrap().data)?;
    let angles = tangents.iter().zip(normals).map(|(&t,&n)| {
        let (t,n) = (Vec3::from_array(t),Vec3::from_array(n));
        let b = t.cross(n).normalize_or_zero();
        let basis = glam::Mat3::from_cols(b.cross(t),b,t);
        super::gn_field_ops::rotation_angles(Quat::from_mat3(&basis))
    }).collect();
    let curves = geo.curves.take().context("expected curves")?;
    geo.attrs.retain(|a| {
        !matches!(
            a.name.as_str(),
            "curve_type" | "resolution" | "knots_mode" | "nurbs_order" | "nurbs_weight"
            | "handle_left" | "handle_right" | "handle_type_left" | "handle_type_right"
            | "normal_mode" | "custom_normal" | "tilt"
        )
    });
    if geo.attrs.iter().any(|a| a.domain == Domain::Face) {
        let rows = curves
            .ends
            .iter()
            .enumerate()
            .flat_map(|(i, &end)| {
                std::iter::repeat_n(i, end - if i == 0 { 0 } else { curves.ends[i - 1] })
            })
            .collect::<Vec<_>>();
        for attr in geo.attrs.iter_mut().filter(|a| a.domain == Domain::Face) {
            attr.data = attr.data.gather(&rows);
            attr.domain = Domain::Point;
        }
    }
    geo.cloud = true;
    geo.set_attr(rotation, Domain::Point, Data::Vector(angles), Storage::Array);
    Ok(geo)
}

fn curve_internal(name: &str) -> bool {
    matches!(name, SWEEP_SCALE | "radius" | "tilt" | "curve_type" | "normal_mode" | "resolution" | "knots_mode"
        | "nurbs_order" | "nurbs_weight" | "custom_normal" | "handle_left" | "handle_right"
        | "handle_type_left" | "handle_type_right")
}

pub(super) const SWEEP_SCALE: &str = ".anon.curve_to_mesh.scale";

pub(super) fn wire(source: &Geo, budget: &mut usize) -> Result<Geo> {
    let mut out = super::simzone_splines::evaluated(source, budget)?.into_owned();
    let curves = out.curves.take().context("expected curves")?;
    let point_to_curve = out.attrs.iter().any(|a| !curve_internal(&a.name) && a.domain == Domain::Face)
        .then(|| splines(&curves).enumerate().flat_map(|(i, (range, _))| std::iter::repeat_n(i, range.len())).collect::<Vec<_>>());
    out.attrs.retain_mut(|a| {
        if curve_internal(&a.name) { return false; }
        if a.domain == Domain::Face {
            a.data = a.data.gather(point_to_curve.as_ref().expect("face attribute gather map"));
            a.domain = Domain::Point;
        }
        true
    });
    for (range, cyclic) in splines(&curves) {
        if range.len() < 2 { continue; }
        out.edges.extend((range.start..range.end - 1).map(|i| [i as i32, (i + 1) as i32]));
        if cyclic {
            out.edges.push([(range.end - 1) as i32, range.start as i32]);
        }
    }
    charge(budget, out.size())?;
    Ok(out)
}

pub(super) fn sweep(
    source: &Geo,
    curve: &Geo,
    profile: &Geo,
    scales: &[f32],
    caps: bool,
    budget: &mut usize,
) -> Result<Geo> {
    let curves = layout(curve)?;
    let profiles = layout(profile)?;
    let mut out = Geo {
        complete: curve.complete && profile.complete,
        materials: curve.materials.clone(),
        ..Geo::default()
    };
    let (mut path_map, mut profile_map) = (Vec::new(), Vec::new());
    let mut sharp_caps = Vec::new();
    let mut sharp_rims = Vec::new();
    for (path_index, (path, closed)) in splines(curves).enumerate() {
        let (tangents, normals) = super::gn_curve_nodes::evaluated_frames(source, curve, path_index);
        let np = path.len();
        let segments = np.saturating_sub(usize::from(!closed));
        for (section, cyclic) in splines(profiles) {
            let n = section.len();
            let ns = n.saturating_sub(usize::from(!cyclic));
            let caps = caps && !closed && cyclic && n >= 3 && np > 1;
            let work = np
                .checked_mul(n)
                .and_then(|v| v.checked_mul(4))
                .context("curve sweep size overflow")?;
            charge(budget, work)?;
            let v0 = out.positions.len();
            for (i, p) in path.clone().enumerate() {
                let tangent = tangents[i];
                let x = normals[i];
                let y = tangent.cross(x).normalize_or_zero();
                let origin = Vec3::from_array(curve.positions[p]);
                for j in section.clone() {
                    let [px, py, pz] = profile.positions[j].map(|v| v * scales[p]);
                    out.positions
                        .push((origin + x * px + y * py + tangent * pz).to_array());
                    path_map.push(p);
                    profile_map.push(j);
                }
            }
            let point = |row, col| (v0 + row * n + col) as i32;
            let length_start = out.edges.len();
            for j in 0..n {
                for i in 0..segments {
                    out.edges.push([point(i, j), point((i + 1) % np, j)]);
                }
            }
            let section_start = out.edges.len();
            for i in 0..np {
                for j in 0..ns {
                    out.edges.push([point(i, j), point(i, (j + 1) % n)]);
                }
            }
            let length_edge = |i, j| (length_start + j * segments + i) as i32;
            let section_edge = |i, j| (section_start + i * ns + j) as i32;
            for i in 0..segments {
                let inext = (i + 1) % np;
                for j in 0..ns {
                    let jnext = (j + 1) % n;
                    gn_primitives::face(
                        &mut out,
                        &[
                            point(i, j),
                            point(i, jnext),
                            point(inext, jnext),
                            point(inext, j),
                        ],
                        &[
                            section_edge(i, j),
                            length_edge(i, jnext),
                            section_edge(inext, j),
                            length_edge(i, j),
                        ],
                    );
                }
            }
            if caps {
                sharp_caps.push(out.face_count());
                let verts: Vec<_> = (0..n).rev().map(|j| point(0, j)).collect();
                let edges: Vec<_> = (0..n)
                    .rev()
                    .map(|j| section_edge(0, (j + n - 1) % n))
                    .collect();
                gn_primitives::face(&mut out, &verts, &edges);
                sharp_caps.push(out.face_count());
                gn_primitives::face(
                    &mut out,
                    &(0..n).map(|j| point(np - 1, j)).collect::<Vec<_>>(),
                    &(0..n).map(|j| section_edge(np - 1, j)).collect::<Vec<_>>(),
                );
                sharp_rims.extend(section_start..section_start + n);
                sharp_rims.extend(section_start + (np - 1) * n..section_start + np * n);
            }
        }
    }
    for (source, map) in [(curve, &path_map), (profile, &profile_map)] {
        for a in &source.attrs {
            if curve_internal(&a.name) || out.attr(&a.name).is_some() {
                continue;
            }
            let (data, storage) = if a.domain == Domain::Point {
                (a.data.gather(map), a.storage)
            } else {
                let (data, storage) = source.read_attr(a,Domain::Point)?;
                (data.gather(map), storage)
            };
            out.attrs.push(Attr { name: a.name.clone(), domain: Domain::Point, data, storage });
        }
    }
    if !sharp_caps.is_empty() {
        let mut faces = vec![false; out.face_count()];
        for f in sharp_caps {
            faces[f] = true;
        }
        out.set_attr(
            "sharp_face",
            Domain::Face,
            Data::Bool(faces),
            Storage::Array,
        );
        let mut edges = vec![false; out.edges.len()];
        for e in sharp_rims {
            edges[e] = true;
        }
        out.set_attr(
            "sharp_edge",
            Domain::Edge,
            Data::Bool(edges),
            Storage::Array,
        );
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parity_geometry_builtin_string_to_curves_realizes_wire() {
        let budget = &mut 10_000;
        let layout = ba_blend::font::node_text_layout("AB O", None, None, false,
            ba_blend::font::NodeTextSettings {
                size: 1.0, alignment: [0, 0], spacing: [1.0; 3], text_box: [0.0; 2], overflow: 0,
            }).unwrap();
        let text = Geo { instances: Some(text_instances(layout, 0, [None, None, None], budget).unwrap()),
            complete: true, ..Geo::default() };
        let curves = super::super::super::gn_instances::realize_instances(text.instances.as_ref().unwrap(), budget).unwrap();
        let wire = wire(&curves, budget).unwrap();
        assert_eq!(
            (wire.positions.len(), wire.edges.len(), wire.face_count()),
            (213, 213, 0)
        );
        let head = Vec3::from_array(wire.positions[0]);
        assert!(head.distance(Vec3::new(0.362, 0.686, 0.0)) < 1e-4);
        let tail = Vec3::from_array(*wire.positions.last().unwrap());
        assert!(tail.distance(Vec3::new(1.6563114, 0.304584, 0.0)) < 1e-4, "{tail}");
    }
    #[test]
    fn parity_geometry_sweep_two_points_and_closed_profile() {
        let path = poly(vec![[0.0; 3], [0.0, 0.0, 1.0]], false);
        let profile = poly(
            vec![
                [1.0, 0.0, 0.0],
                [0.0, 1.0, 0.0],
                [-1.0, 0.0, 0.0],
                [0.0, -1.0, 0.0],
            ],
            true,
        );
        let mesh = sweep(&path, &path, &profile, &[1.0; 2], false, &mut 1000).unwrap();
        assert_eq!(
            (mesh.positions.len(), mesh.edges.len(), mesh.face_count()),
            (8, 12, 4)
        );
        assert_eq!(mesh.positions[4], [1.0, 0.0, 1.0]);
        assert_eq!(&mesh.corner_verts[mesh.face(0)], &[0, 1, 5, 4]);
    }
}
