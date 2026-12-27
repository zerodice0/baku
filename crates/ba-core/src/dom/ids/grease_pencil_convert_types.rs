use super::*;
use crate::{dom::grease_pencil_splines::Spline, grease_pencil_curve_fit};
use glam::Vec3;

const HANDLES: [&str; 2] = ["handle_left", "handle_right"];
const HANDLE_TYPES: [&str; 2] = ["handle_type_left", "handle_type_right"];
#[derive(Clone)]
enum Origin {
    Direct(usize),
    Weighted(Vec<(usize, f32)>),
}
struct Point {
    position: Vec3,
    origin: Origin,
    handles: [Vec3; 2],
    handle_types: [u8; 2],
    weight: f32,
}
struct Curve {
    kind: u8,
    order: u8,
    knots: u8,
    points: Vec<Point>,
}

fn sample(
    d: Value<'_>,
    i: usize,
    keys: &[usize],
    positions: &[Vec3],
    cyclic: bool,
) -> Result<Vec<Point>> {
    let start = keys[i];
    let end = keys[i + 1];
    let mut out = Vec::new();
    let mut too_many = false;
    let used = Spline::read(d, i, keys).sample(
        end - start,
        cyclic,
        |p| positions[p + start],
        |position, weights| {
            if out.len() >= gp::MAX_POINTS {
                too_many = true;
                return;
            }
            let origin = match weights {
                [(p, 1.)] => Origin::Direct(start + p),
                _ => Origin::Weighted(weights.iter().map(|&(p, w)| (p + start, w)).collect()),
            };
            out.push(Point {
                position,
                origin,
                handles: [position; 2],
                handle_types: [0; 2],
                weight: 1.,
            });
        },
    );
    if too_many {
        return Err(ShimError::range(
            "Grease Pencil evaluated spline point budget",
        ));
    }
    if !used {
        out.extend((start..end).map(|i| base(positions[i], i)));
    }
    Ok(out)
}
fn base(p: Vec3, i: usize) -> Point {
    Point {
        position: p,
        origin: Origin::Direct(i),
        handles: [p; 2],
        handle_types: [0; 2],
        weight: 1.,
    }
}
fn catmull_handles(p: &[Vec3], i: usize, wrap: bool) -> [Vec3; 2] {
    let n = p.len();
    let at = p[i];
    let prev = p[if i == 0 {
        if wrap { n - 1 } else { 0 }
    } else {
        i - 1
    }];
    let next = p[if i + 1 == n {
        if wrap { 0 } else { n - 1 }
    } else {
        i + 1
    }];
    let delta = (next - prev) * (1. / 6.);
    [at - delta, at + delta]
}
fn rdps(points: Vec<Point>, epsilon: f32, cyclic: bool) -> Vec<Point> {
    let n = points.len();
    if n <= 2 || epsilon <= 0. {
        return points;
    }
    let distance = |a: usize, b: usize, p: usize| {
        let start = points[a].position;
        let axis = points[b].position - start;
        let delta = points[p].position - start;
        let norm = axis.length_squared();
        let scale = if norm > 0. {
            delta.dot(axis) / norm
        } else {
            0.
        };
        (delta - axis * scale).length_squared()
    };
    let mut keep = vec![true; n];
    let mut queue = vec![(0, n - 1)];
    while let Some((a, b)) = queue.pop() {
        if b <= a + 1 {
            continue;
        }
        let mut worst = (epsilon * epsilon, a);
        for i in a + 1..b {
            let error = distance(a, b, i);
            if error > worst.0 {
                worst = (error, i);
            }
        }
        if worst.1 == a {
            keep[a + 1..b].fill(false);
        } else {
            queue.push((a, worst.1));
            queue.push((worst.1, b));
        }
    }
    if cyclic && distance(n - 2, 0, n - 1) <= epsilon * epsilon {
        keep[n - 1] = false;
    }
    points
        .into_iter()
        .zip(keep)
        .filter_map(|(p, keep)| keep.then_some(p))
        .collect()
}
pub(super) fn nurbs_vector_controls(points:&[Vec3],mode:u8,cyclic:bool)->Vec<(usize,[Vec3;3])> {
    if points.is_empty() || (mode>1 && points.len()==1) { return Vec::new(); }
    nurbs_to_bezier(points,0,mode,cyclic).into_iter().map(|p| {
        let Origin::Direct(i)=p.origin else { unreachable!() };
        (i,[p.handles[0],p.position,p.handles[1]])
    }).collect()
}

fn nurbs_to_bezier(given: &[Vec3], start: usize, mode: u8, cyclic: bool) -> Vec<Point> {
    let count = given.len();
    let direct = mode <= 1;
    let n = if direct {
        if cyclic {
            count
        } else {
            count.saturating_sub(2).max(1)
        }
    } else {
        (count + 1) / 3
    };
    if n <= 1 {
        let source = match mode {
            1 => count - 1,
            _ => usize::from(count > 1),
        };
        let mut point = base(given[0], start + source);
        point.handle_types = [3; 2];
        return vec![point];
    }
    let hull = if direct && cyclic {
        given
            .iter()
            .copied()
            .chain(given[..2].iter().copied())
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    let p = if hull.is_empty() { given } else { &hull };
    let periodic = mode == 0 || cyclic;
    let mut handles = Vec::new();
    if direct {
        if periodic {
            handles.push(p[1] + (p[0] - p[1]) / 3.);
        } else {
            handles.extend([2. * p[0] - p[1], p[1]]);
        }
        let segments = p.len() - 1;
        if periodic || segments != 3 {
            let mid = (segments - 1) as f32 / 2.;
            for i in 1..segments - 1 {
                let div = if periodic {
                    3
                } else {
                    ((-(i as f32 - mid).abs() + mid + 1.) as usize).min(3)
                };
                let delta = (p[i + 1] - p[i]) / div as f32;
                handles.push(p[i] + delta);
                if div == 3 {
                    handles.push(p[i] + delta * 2.);
                }
            }
        }
        let last = p.len() - 1;
        if periodic {
            handles.push(p[last - 1] + (p[last] - p[last - 1]) / 3.);
        } else {
            handles.extend([p[last - 1], 2. * p[last] - p[last - 1]]);
        }
    } else {
        handles.extend(
            p.iter()
                .enumerate()
                .filter_map(|(i, &v)| (i % 3 != 1).then_some(v)),
        );
        match p.len() % 3 {
            1 => {
                handles.pop();
            }
            2 => handles.push(2. * p[p.len() - 1] - p[p.len() - 2]),
            _ => {}
        }
    }
    (0..n)
        .map(|i| {
            let h = [handles[2 * i], handles[2 * i + 1]];
            let (co, source) = match mode {
                0 => (h[0].lerp(h[1], 0.5), (i + 1) % count),
                1 => (
                    h[0].lerp(h[1], 0.5),
                    if i == 0 {
                        0
                    } else if i + 1 == n {
                        count - 1
                    } else {
                        i + 1
                    },
                ),
                _ => (p[i * 3 + 1], i * 3 + 1),
            };
            Point {
                position: co,
                origin: Origin::Direct(start + source),
                handles: h,
                handle_types: [3; 2],
                weight: 1.,
            }
        })
        .collect()
}

impl NativeEngine {
    pub(super) fn gp_change_curve_type(
        &mut self,
        drawing: Handle,
        k: &serde_json::Map<String, Json>,
        fit: bool,
    ) -> Result<()> {
        self.gp_change_curve_type_at(drawing,k,fit,None)
    }

    pub(super) fn gp_change_curve_type_at(
        &mut self,
        drawing:Handle,
        k:&serde_json::Map<String,Json>,
        fit:bool,
        curve:Option<usize>,
    )->Result<()>{
        let indices=curve.as_ref().map(std::slice::from_ref);
        self.gp_change_curve_types(drawing,k,fit,indices)
    }

    pub fn gp_resample_cut_curves(&mut self,drawing:Handle,curves:&[usize])->Result<()>{
        if curves.is_empty(){return Ok(());}
        self.gp_change_curve_types(drawing,&serde_json::Map::new(),true,Some(curves))
    }

    fn gp_change_curve_types(
        &mut self,
        drawing:Handle,
        k:&serde_json::Map<String,Json>,
        fit:bool,
        selected_curves:Option<&[usize]>,
    )->Result<()>{
        let d = self.value(drawing)?;
        let offsets = gp::offsets(d).ok_or_else(|| ShimError::range("invalid drawing offsets"))?;
        let dest = enum_in(
            k.get("type").unwrap_or(&json!("POLY")),
            &["CATMULL_ROM", "POLY", "BEZIER", "NURBS"],
        )? as u8;
        let use_handles = k
            .get("use_handles")
            .and_then(Json::as_bool)
            .unwrap_or(false);
        let epsilon = k
            .get("threshold")
            .and_then(Json::as_f64)
            .unwrap_or(0.01)
            .clamp(0., 100.) as f32;
        let attr = |name| gp::attr(d, gp::GEOMETRY, name);
        let int = |name, i, default| attr(name).and_then(|a| a.int(i)).unwrap_or(default);
        let positions_attr =
            attr("position").ok_or_else(|| ShimError::missing("Grease Pencil position"))?;
        let positions = (0..*offsets.last().unwrap())
            .map(|i| {
                positions_attr
                    .float(i)
                    .map(Vec3::from_array)
                    .ok_or_else(|| ShimError::range("truncated Grease Pencil positions"))
            })
            .collect::<Result<Vec<_>>>()?;
        let mut curves = Vec::with_capacity(offsets.len() - 1);
        let mut sizes = vec![0];
        let mut custom = Vec::new();
        let mut knot_offset = 0;
        let mut changed = false;
        for (i, &[a, b]) in offsets
            .as_slice()
            .windows(2)
            .map(|s| s.first_chunk::<2>().unwrap())
            .enumerate()
        {
            let src = int("curve_type", i, 0) as u8;
            let order = int("nurbs_order", i, 4).clamp(2, 127) as u8;
            let knot_mode = int("knots_mode", i, 0).clamp(0, 4) as u8;
            let cyclic = int("cyclic", i, 0) != 0;
            let sel = attr(".selection");
            let selected = selected_curves.map_or_else(||(a..b).any(|p| gp_point_selection(sel, i, p)),|curves|curves.binary_search(&i).is_ok());
            let target = if selected { dest } else { src };
            changed |= target != src;
            let coords = &positions[a..b];
            let mut curve = Curve {
                kind: target,
                order,
                knots: knot_mode,
                points: Vec::new(),
            };
            if target == src || !fit || !matches!(target, 0 | 1) {
                let mut ctl = (a..b)
                    .map(|p| {
                        let mut point = base(positions[p], p);
                        if src == 2 {
                            point.handles = HANDLES.map(|field| {
                                attr(field)
                                    .and_then(|a| a.float(p))
                                    .map_or(point.position, Vec3::from_array)
                            });
                            point.handle_types = HANDLE_TYPES.map(|field| int(field, p, 0) as u8);
                        }
                        if src == 3 {
                            point.weight = attr("nurbs_weight")
                                .and_then(|x| x.float::<1>(p))
                                .map_or(1., |w| w[0]);
                        }
                        point
                    })
                    .collect::<Vec<_>>();
                let mut ty = src;
                if target != src && fit && src == 1 && coords.len() >= 2 && matches!(target, 2 | 3)
                {
                    let input = coords.iter().map(|p| p.to_array()).collect::<Vec<_>>();
                    ctl = grease_pencil_curve_fit::refit(&input, epsilon, cyclic)?
                        .into_iter()
                        .map(|f| {
                            let [left, co, right] = f.controls.map(Vec3::from_array);
                            Point {
                                position: co,
                                origin: Origin::Direct(a + f.source),
                                handles: [left, right],
                                handle_types: [if f.corner { 0 } else { 3 }; 2],
                                weight: 1.,
                            }
                        })
                        .collect();
                    ty = 2;
                }
                if target == 2 && ty != 2 {
                    if ty == 3 {
                        ctl = nurbs_to_bezier(coords, a, knot_mode, cyclic);
                    } else {
                        for (j, p) in ctl.iter_mut().enumerate() {
                            if ty == 0 {
                                p.handles = catmull_handles(coords, j, cyclic);
                                p.handle_types = [3; 2];
                            } else {
                                let prev = coords[if j == 0 {
                                    if cyclic { coords.len() - 1 } else { 0 }
                                } else {
                                    j - 1
                                }];
                                let next = coords[if j + 1 == coords.len() {
                                    if cyclic { 0 } else { j }
                                } else {
                                    j + 1
                                }];
                                p.handles = [
                                    p.position.lerp(prev, 1. / 3.),
                                    p.position.lerp(next, 1. / 3.),
                                ];
                                p.handle_types = [2; 2];
                            }
                        }
                    }
                }
                if target == 3 && src != 3 {
                    curve.order = 4;
                    let preserve = (fit || use_handles) && matches!(ty, 0 | 2);
                    curve.knots = if preserve { 2 } else { u8::from(!cyclic) };
                    if preserve {
                        ctl = ctl
                            .into_iter()
                            .enumerate()
                            .flat_map(|(p, c)| {
                                let h = if ty == 0 {
                                    catmull_handles(coords, p, cyclic)
                                } else {
                                    c.handles
                                };
                                [h[0], c.position, h[1]].map(|position| Point {
                                    position,
                                    origin: c.origin.clone(),
                                    handles: [position; 2],
                                    handle_types: [0; 2],
                                    weight: 1.,
                                })
                            })
                            .collect();
                    }
                } else if target != src && matches!(target, 0 | 1) && src == 2 && use_handles {
                    ctl = ctl
                        .into_iter()
                        .flat_map(|c| {
                            [c.handles[0], c.position, c.handles[1]].map(|position| Point {
                                position,
                                origin: c.origin.clone(),
                                handles: [position; 2],
                                handle_types: [0; 2],
                                weight: 1.,
                            })
                        })
                        .collect();
                }
                curve.points = ctl;
            } else {
                let sampled = sample(d, i, &offsets, &positions, cyclic)?;
                curve.points = if target == 0 {
                    rdps(sampled, epsilon, cyclic)
                } else {
                    sampled
                };
            }
            if src == 3 && knot_mode == 4 {
                let size = (b - a + usize::from(order)) * 4;
                if target == 3 {
                    let raw = d
                        .data("geometry.custom_knots")
                        .and_then(|r| r.get(knot_offset..knot_offset + size))
                        .ok_or_else(|| ShimError::range("truncated Grease Pencil custom knots"))?;
                    custom.extend_from_slice(raw);
                }
                knot_offset += size;
            }
            let next = sizes.last().unwrap() + curve.points.len();
            if next > gp::MAX_POINTS {
                return Err(ShimError::range("Grease Pencil converted point budget"));
            }
            sizes.push(next);
            curves.push(curve);
        }
        if !changed {
            return Ok(());
        }
        self.edit(|e| write(e, drawing.key, &curves, &sizes, &custom))
    }
}

fn write(
    e: &mut Edit<'_>,
    id: Key,
    curves: &[Curve],
    sizes: &[usize],
    custom: &[u8],
) -> Result<()> {
    let d = e.value(id)?;
    let n = *sizes.last().unwrap();
    let has_bezier = curves.iter().any(|c| c.kind == 2);
    let has_nurbs = curves.iter().any(|c| c.kind == 3);
    let points = || curves.iter().flat_map(|c| c.points.iter());
    let vectors = |field: fn(&Point) -> Vec3| {
        points()
            .flat_map(|p| field(p).to_array().into_iter().flat_map(f32::to_le_bytes))
            .collect::<Vec<_>>()
    };
    let keep = |name: &str| {
        !matches!(
            name,
            "position"
                | "curve_type"
                | "nurbs_order"
                | "knots_mode"
                | "nurbs_weight"
                | "handle_left"
                | "handle_right"
                | "handle_type_left"
                | "handle_type_right"
        )
    };
    for a in gp::attributes(d, gp::GEOMETRY).filter(|a| a.domain == 0 && keep(a.name)) {
        let width = a.kind.size().ok_or_else(|| {
            ShimError::unsupported(format!("curve conversion attribute {}", a.name))
        })?;
        let mut bytes = Vec::with_capacity(n * width);
        for p in points() {
            let src = |i| {
                a.element(i)
                    .ok_or_else(|| ShimError::range("truncated curve conversion attribute"))
            };
            match &p.origin {
                Origin::Direct(i) => bytes.extend_from_slice(src(*i)?),
                Origin::Weighted(w) => {
                    let strongest = || {
                        w.iter()
                            .max_by(|a, b| a.1.total_cmp(&b.1))
                            .map_or(0, |&(i, _)| i)
                    };
                    if a.kind.floats() && a.kind.0 != 11 {
                        let mut f = [0f32; 16];
                        for &(i, weight) in w {
                            for (dst, &b) in f.iter_mut().zip(src(i)?.as_chunks::<4>().0) {
                                *dst += weight * f32::from_le_bytes(b);
                            }
                        }
                        for &v in &f[..width / 4] {
                            bytes.extend_from_slice(&v.to_le_bytes());
                        }
                    } else {
                        bytes.extend_from_slice(src(strongest())?);
                    }
                }
            }
        }
        attrs::store(e, id, gp::GEOMETRY, a.name, a.kind, a.domain, n, &bytes)?;
    }
    attrs::remove_matching(e, id, gp::GEOMETRY, |name| {
        (!has_bezier
            && matches!(
                name,
                "handle_left" | "handle_right" | "handle_type_left" | "handle_type_right"
            ))
            || (!has_nurbs && matches!(name, "nurbs_order" | "knots_mode" | "nurbs_weight"))
    })?;
    attrs::store(
        e,
        id,
        gp::GEOMETRY,
        "position",
        AttrType(7),
        0,
        n,
        &vectors(|p| p.position),
    )?;
    attrs::store(
        e,
        id,
        gp::GEOMETRY,
        "curve_type",
        AttrType(1),
        4,
        curves.len(),
        &curves.iter().map(|c| c.kind).collect::<Vec<_>>(),
    )?;
    if has_bezier {
        for (name, get) in [
            (HANDLES[0], (|p: &Point| p.handles[0]) as fn(&Point) -> Vec3),
            (HANDLES[1], |p: &Point| p.handles[1]),
        ] {
            attrs::store(e, id, gp::GEOMETRY, name, AttrType(7), 0, n, &vectors(get))?;
        }
        for (i, name) in HANDLE_TYPES.iter().enumerate() {
            attrs::store(
                e,
                id,
                gp::GEOMETRY,
                name,
                AttrType(1),
                0,
                n,
                &points().map(|p| p.handle_types[i]).collect::<Vec<_>>(),
            )?;
        }
    }
    if has_nurbs {
        for (name, get) in [
            ("nurbs_order", (|c: &Curve| c.order) as fn(&Curve) -> u8),
            ("knots_mode", |c: &Curve| c.knots),
        ] {
            attrs::store(
                e,
                id,
                gp::GEOMETRY,
                name,
                AttrType(1),
                4,
                curves.len(),
                &curves.iter().map(get).collect::<Vec<_>>(),
            )?;
        }
        if gp::attr(d, gp::GEOMETRY, "nurbs_weight").is_some() {
            attrs::store(
                e,
                id,
                gp::GEOMETRY,
                "nurbs_weight",
                AttrType(5),
                0,
                n,
                &points()
                    .flat_map(|p| p.weight.to_le_bytes())
                    .collect::<Vec<_>>(),
            )?;
        }
    }
    let groups = grease_pencil_weights::names(d, false);
    if !groups.is_empty() {
        let count = gp::counts(d).map_or(0, |(n, _)| n);
        let old = grease_pencil_weights::read(d, false, count, groups.len());
        let rows = points()
            .map(|p| match &p.origin {
                Origin::Direct(i) => old[*i].clone(),
                Origin::Weighted(w) => {
                    let mut sum = std::collections::BTreeMap::<usize, f32>::new();
                    for &(i, c) in w {
                        for &(group, weight) in &old[i] {
                            *sum.entry(group).or_default() += weight * c;
                        }
                    }
                    sum.into_iter().filter(|(_, v)| *v > 0.).collect()
                }
            })
            .collect::<Vec<_>>();
        grease_pencil_weights::store(e, id, false, &groups, &rows)?;
    }
    if d.field("geometry.custom_knots").is_some() {
        let address = if custom.is_empty() {
            0
        } else {
            e.raw(id.owner, custom)?.old
        };
        e.ptr(id, "geometry.custom_knots", address)?;
    }
    write_offsets(e, id, sizes)
}
