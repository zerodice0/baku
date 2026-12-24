//! Curve topology is stored independently from interpolation attributes.
//! Evaluated samples are only constructed by nodes that need them.
use super::*;
use std::{borrow::Cow, ops::Range};

pub(in crate::blend_bridge) fn default_spline_attr(name: &str, kind: Kind, n: usize) -> Data {
    match (name, kind) {
        ("curve_type", Kind::Int) => Data::Int(vec![1; n]),
        ("resolution", Kind::Int) => Data::Int(vec![12; n]),
        ("nurbs_order", Kind::Int) => Data::Int(vec![4; n]),
        ("nurbs_weight", Kind::Float) => Data::Float(vec![1.0; n]),
        _ => Data::zeros(kind, n),
    }
}

fn int(geo: &Geo, name: &str, index: usize, default: i32) -> i32 {
    geo.attr(name)
        .and_then(|a| match &a.data {
            Data::Int(v) => v.get(index).copied(),
            _ => None,
        })
        .unwrap_or(default)
}
fn vector(geo: &Geo, name: &str, index: usize) -> Vec3 {
    Vec3::from_array(
        geo.attr(name)
            .and_then(|a| match &a.data {
                Data::Vector(v) => v.get(index).copied(),
                _ => None,
            })
            .unwrap_or(geo.positions[index]),
    )
}

pub(super) fn spline_range(layout: &mesh_nodes::CurveLayout, index: usize) -> Range<usize> {
    (if index == 0 {
        0
    } else {
        layout.ends[index - 1]
    })..layout.ends[index]
}

pub(super) fn element(geo: &Geo, index: usize, budget: &mut usize) -> Result<Geo> {
    let layout = geo.curves.as_ref().context("missing curves for foreach")?;
    let points = spline_range(layout, index);
    charge(budget, points.len())?;
    let mut result = gn_curves::poly(geo.positions[points.clone()].to_vec(), layout.cyclic[index]);
    result.materials = geo.materials.clone();
    let points: Vec<_> = points.collect();
    for attr in &geo.attrs {
        let indices = if attr.domain == Domain::Face {
            std::slice::from_ref(&index)
        } else {
            &points
        };
        result.set_attr(
            &attr.name,
            attr.domain,
            attr.data.gather(indices),
            attr.storage,
        );
    }
    Ok(result)
}

impl Interp<'_, '_> {
    pub(super) fn bezier_segment(&mut self, frame: &Rc<Frame>, index: usize) -> Result<Value> {
        let mode = self.storage_int(
            &frame.tree.nodes[index],
            "NodeGeometryCurvePrimitiveBezierSegment",
            "mode",
        )?;
        ensure!(
            matches!(mode, 0 | 1),
            "unsupported Bézier segment handle mode"
        );
        let start = self.vector_input(frame, index, "Start")?;
        let end = self.vector_input(frame, index, "End")?;
        let a = self.vector_input(frame, index, "Start Handle")?;
        let b = self.vector_input(frame, index, "End Handle")?;
        let (a, b) = if mode == 0 {
            (a, b)
        } else {
            (start + a, end + b)
        };
        let resolution = self.int_input(frame, index, "Resolution")?.max(1);
        charge(self.remaining, 2)?;
        let mut geo = gn_curves::poly(vec![start.to_array(), end.to_array()], false);
        geo.set_attr(
            "curve_type",
            Domain::Face,
            Data::Int(vec![2]),
            Storage::Single,
        );
        geo.set_attr(
            "resolution",
            Domain::Face,
            Data::Int(vec![resolution]),
            Storage::Single,
        );
        for (side, points) in [
            ("left", [start * 2.0 - a, b]),
            ("right", [a, end * 2.0 - b]),
        ] {
            geo.set_attr(
                &format!("handle_{side}"),
                Domain::Point,
                Data::Vector(points.map(|v| v.to_array()).to_vec()),
                Storage::Array,
            );
            geo.set_attr(
                &format!("handle_type_{side}"),
                Domain::Point,
                Data::Int(vec![3; 2]),
                Storage::Single,
            );
        }
        Ok(Value::Geo(Some(Rc::new(geo))))
    }

    pub(super) fn spline_type(&mut self, frame: &Rc<Frame>, index: usize) -> Result<Value> {
        let Some(input) = self.geo(frame, index, &["Curve"])? else {
            return Ok(Value::Geo(None));
        };
        let Some(curves) = &input.curves else {
            return Ok(Value::Geo(Some(input)));
        };
        let ty = self.storage_int(
            &frame.tree.nodes[index],
            "NodeGeometryCurveSplineType",
            "spline_type",
        )? as i32;
        ensure!(matches!(ty, 0..=3), "invalid spline type");
        let selection = self.field(frame, index, &["Selection"])?;
        let selected = FieldEval::shared(&input, Domain::Face, self.remaining, &mut self.normals)
            .bools(&selection)?;
        let mut geo = self.copy(&input)?;
        let mut types = (0..curves.ends.len())
            .map(|i| int(&input, "curve_type", i, 1))
            .collect::<Vec<_>>();
        let mut handles = Vec::new();
        let mut new_nurbs = Vec::new();
        for (i, &selected) in selected.iter().enumerate() {
            if !selected || types[i] == ty {
                continue;
            }
            ensure!(
                types[i] == 1 || ty == 1,
                "unsupported conversion from spline type {} to {ty}",
                types[i]
            );
            if ty == 2 {
                handles.extend(spline_range(curves, i));
            }
            if ty == 3 {
                new_nurbs.push(i);
            }
            types[i] = ty;
        }
        if !handles.is_empty() {
            for side in ["left", "right"] {
                let name = format!("handle_{side}");
                let mut positions = (0..geo.positions.len())
                    .map(|i| vector(&geo, &name, i).to_array())
                    .collect::<Vec<_>>();
                let kind = format!("handle_type_{side}");
                let mut types = (0..geo.positions.len())
                    .map(|i| int(&geo, &kind, i, 0))
                    .collect::<Vec<_>>();
                for &i in &handles {
                    positions[i] = geo.positions[i];
                    types[i] = 2;
                }
                geo.set_attr(
                    &name,
                    Domain::Point,
                    Data::Vector(positions),
                    Storage::Array,
                );
                geo.set_attr(&kind, Domain::Point, Data::Int(types), Storage::Array);
            }
        }
        if !new_nurbs.is_empty() {
            let mut orders: Vec<_> = (0..curves.ends.len())
                .map(|i| int(&geo, "nurbs_order", i, 4))
                .collect();
            let mut modes: Vec<_> = (0..curves.ends.len())
                .map(|i| int(&geo, "knots_mode", i, 0))
                .collect();
            for i in new_nurbs {
                orders[i] = 4;
                modes[i] = i32::from(!curves.cyclic[i]);
            }
            geo.set_attr(
                "nurbs_order",
                Domain::Face,
                Data::Int(orders),
                Storage::Array,
            );
            geo.set_attr("knots_mode", Domain::Face, Data::Int(modes), Storage::Array);
        }
        geo.set_attr("curve_type", Domain::Face, Data::Int(types), Storage::Array);
        Ok(Value::Geo(Some(Rc::new(geo))))
    }
}

#[derive(Clone, Copy)]
struct Sample {
    start: usize,
    count: usize,
}

pub(super) fn evaluated<'a>(geo: &'a Geo, budget: &mut usize) -> Result<Cow<'a, Geo>> {
    evaluated_selected(geo, None, budget)
}

pub(super) fn evaluated_selected<'a>(
    geo: &'a Geo, selected: Option<&[bool]>, budget: &mut usize,
) -> Result<Cow<'a, Geo>> {
    let curves = geo.curves.as_ref().context("expected curves")?;
    let selected_at = |i| selected.is_none_or(|s| s[i]);
    if !(0..curves.ends.len()).any(|i| selected_at(i) && int(geo, "curve_type", i, 1) != 1)
    {
        return Ok(Cow::Borrowed(geo));
    }
    let mut out = Geo {
        complete: geo.complete,
        materials: geo.materials.clone(),
        ..Geo::default()
    };
    let mut offsets = Vec::with_capacity(curves.ends.len());
    let mut samples = Vec::<Sample>::new();
    let mut weights = Vec::<(usize, f32)>::new();
    let pos = |i| Vec3::from_array(geo.positions[i]);
    for (spline, &cyclic) in curves.cyclic.iter().enumerate() {
        let mut push = |position: Vec3, row: &[(usize, f32)]| -> Result<()> {
            charge(budget, row.len() + 1)?;
            samples.push(Sample {
                start: weights.len(),
                count: row.len(),
            });
            weights.extend_from_slice(row);
            out.positions.push(position.to_array());
            Ok(())
        };
        let r = spline_range(curves, spline);
        let n = r.len();
        let ty = if selected_at(spline) { int(geo, "curve_type", spline, 1) } else { 1 };
        let resolution = int(geo, "resolution", spline, 12).max(1) as usize;
        match ty {
            0 | 2 if n > 1 => {
                let at = |i: isize| {
                    r.start
                        + if cyclic {
                            i.rem_euclid(n as isize) as usize
                        } else {
                            i.clamp(0, n as isize - 1) as usize
                        }
                };
                for i in 0..(n - 1 + usize::from(cyclic)) {
                    let (a, b, c, d) = (
                        at(i as isize - 1),
                        at(i as isize),
                        at(i as isize + 1),
                        at(i as isize + 2),
                    );
                    let pb = pos(b);
                    let pc = pos(c);
                    let vector_handles = ty == 2
                        && int(geo, "handle_type_right", b, 0) == 2
                        && int(geo, "handle_type_left", c, 0) == 2;
                    let steps = if vector_handles { 1 } else { resolution };
                    for j in 0..steps {
                        let t = j as f32 / steps as f32;
                        let u = 1.0 - t;
                        if ty == 2 {
                            let p0 = vector(geo, "handle_right", b);
                            let p1 = vector(geo, "handle_left", c);
                            let p = pb * (u * u * u)
                                + p0 * (3.0 * u * u * t)
                                + p1 * (3.0 * u * t * t)
                                + pc * (t * t * t);
                            push(p, &[(b, u), (c, t)])?;
                        } else {
                            let row = catmull_weights([a,b,c,d], t);
                            push(row.iter().map(|&(i, w)| pos(i) * w).sum(), &row)?;
                        }
                    }
                }
                if !cyclic {
                    push(pos(r.end - 1), &[(r.end - 1, 1.0)])?;
                }
            }
            3 => {
                let order = int(geo, "nurbs_order", spline, 4).clamp(0, 16) as usize;
                let mode = int(geo, "knots_mode", spline, 0);
                let nurbs_weights = geo.attr("nurbs_weight").and_then(|a| match &a.data {
                    Data::Float(v) => Some(v),
                    _ => None,
                });
                if !nurbs(
                    &r,
                    order,
                    cyclic,
                    mode,
                    resolution,
                    nurbs_weights.map(Vec::as_slice),
                    |row| push(row.iter().map(|&(i, w)| pos(i) * w).sum(), row),
                )? {
                    for i in r {
                        push(pos(i), &[(i, 1.0)])?;
                    }
                }
            }
            0..=2 => {
                for i in r {
                    push(pos(i), &[(i, 1.0)])?;
                }
            }
            _ => bail!("unsupported spline type {ty}"),
        }
        offsets.push(samples.len());
    }
    out.curves = Some(mesh_nodes::CurveLayout {
        ends: offsets,
        cyclic: curves.cyclic.clone(),
    });
    let keep_control = selected.is_some_and(|selection| selection.contains(&false));
    for attr in &geo.attrs {
        if !keep_control && matches!(attr.name.as_str(), "curve_type" | "resolution" | "knots_mode"
            | "nurbs_order" | "nurbs_weight" | "handle_left" | "handle_right" | "handle_type_left" | "handle_type_right")
        {
            continue;
        }
        if attr.domain == Domain::Face {
            if attr.name == "curve_type" && let Data::Int(mut types) = attr.data.clone() {
                for (i, ty) in types.iter_mut().enumerate() { if selected_at(i) { *ty = 1; } }
                out.set_attr("curve_type", Domain::Face, Data::Int(types), Storage::Array);
            } else {
                out.attrs.push(attr.clone());
            }
        } else {
            out.set_attr(&attr.name, Domain::Point, interpolate_samples(&attr.data, &samples, &weights), attr.storage);
        }
    }
    Ok(Cow::Owned(out))
}

fn catmull_weights([a,b,c,d]: [usize; 4], t: f32) -> [(usize, f32); 4] {
    let tt = t*t;
    let ttt = tt*t;
    [(a, (-t+2.*tt-ttt)*0.5), (b, 1.-2.5*tt+1.5*ttt),
     (c, (t+4.*tt-3.*ttt)*0.5), (d, (-tt+ttt)*0.5)]
}

fn interpolate_samples(data: &Data, samples: &[Sample], weights: &[(usize, f32)]) -> Data {
    let rows = || samples.iter().map(|s| &weights[s.start..s.start + s.count]);
    match data {
        Data::Bool(v) => Data::Bool(rows().map(|r| r.iter().filter(|&&(i,_)| v[i]).map(|&(_,w)| w).sum::<f32>() >= 0.5).collect()),
        Data::Int(v) => Data::Int(rows().map(|r| r.iter().map(|&(i,w)| f64::from(v[i])*f64::from(w)).sum::<f64>().round() as i32).collect()),
        Data::Float(v) => Data::Float(rows().map(|r| r.iter().map(|&(i,w)| v[i]*w).sum()).collect()),
        Data::Vector(v) => Data::Vector(rows().map(|r| r.iter().map(|&(i,w)| Vec3::from_array(v[i])*w).sum::<Vec3>().to_array()).collect()),
    }
}

pub(super) fn subdivide(geo: &Geo, cuts: &[i32], budget: &mut usize) -> Result<Geo> {
    let curves = geo.curves.as_ref().context("expected curves")?;
    let mut out = Geo { complete: geo.complete, materials: geo.materials.clone(), ..Geo::default() };
    let mut ends = Vec::with_capacity(curves.ends.len());
    let mut samples = Vec::new();
    let mut weights = Vec::new();
    let mut segments = Vec::new();
    let pos = |i| Vec3::from_array(geo.positions[i]);

    for (i, &cyclic) in curves.cyclic.iter().enumerate() {
        let r = spline_range(curves, i);
        let ty = int(geo, "curve_type", i, 1);
        let wrap = |j| if j == r.end { r.start } else { j };
        for a in r.clone() {
            let b = wrap(a + 1);
            let steps = if (!cyclic && b == r.start) || r.len() == 1 { 1 } else { cuts[a].max(0) as usize + 1 };
            let count = if ty == 0 && steps > 1 { 4 } else { 2 };
            charge(budget, steps.saturating_mul(count + 1))?;
            if ty == 2 && r.len() > 1 && (cyclic || b != r.start) {
                let next = if b == r.start { ends.last().copied().unwrap_or(0) } else { samples.len() + steps };
                segments.push((a,b,samples.len(),steps,next));
            }
            for k in 0..steps {
                let t = k as f32 / steps as f32;
                let start = weights.len();
                if k == 0 {
                    weights.push((a, 1.0));
                } else if ty == 0 {
                    let prev = if a == r.start { if cyclic {r.end-1} else {a} } else { a-1 };
                    let next = if b+1 == r.end && !cyclic { b } else { wrap(b+1) };
                    weights.extend(catmull_weights([prev,a,b,next],t));
                } else {
                    weights.extend([(a,1.0-t),(b,t)]);
                }
                let row = &weights[start..];
                out.positions.push(row.iter().map(|&(i,w)|pos(i)*w).sum::<Vec3>().to_array());
                samples.push(Sample { start, count: row.len() });
            }
        }
        ends.push(samples.len());
    }
    out.curves = Some(mesh_nodes::CurveLayout { ends, cyclic: curves.cyclic.clone() });
    for attr in &geo.attrs {
        let data = if attr.domain == Domain::Face { attr.data.clone() } else { interpolate_samples(&attr.data, &samples, &weights) };
        out.set_attr(&attr.name,attr.domain,data,attr.storage);
    }
    if segments.is_empty() { return Ok(out); }
    let mut left: Vec<_> = samples.iter().map(|s| vector(geo,"handle_left",weights[s.start].0).to_array()).collect();
    let mut right: Vec<_> = samples.iter().map(|s| vector(geo,"handle_right",weights[s.start].0).to_array()).collect();
    let mut lt: Vec<_> = samples.iter().map(|s| int(geo,"handle_type_left",weights[s.start].0,0)).collect();
    let mut rt: Vec<_> = samples.iter().map(|s| int(geo,"handle_type_right",weights[s.start].0,0)).collect();
    for (a,b,start,steps,next) in segments {
        let (mut p, mut h1, mut h2, q) = (pos(a), vector(geo,"handle_right",a), vector(geo,"handle_left",b),pos(b));
        if rt[start] == 2 && lt[next] == 2 {
            // Vector segments use one evaluated edge per new control segment.
            for i in start..start+steps {
                let j = if i+1 == start+steps { next } else { i+1 };
                let pi = Vec3::from_array(out.positions[i]);
                let pj = Vec3::from_array(out.positions[j]);
                right[i] = pi.lerp(pj,1./3.).to_array();
                left[j] = pj.lerp(pi,1./3.).to_array();
                rt[i] = 2;
                lt[j] = 2;
            }
        } else {
            for i in start..start+steps-1 {
                let t = 1.0 / (start+steps-i) as f32;
                let (x,y,z) = (p.lerp(h1,t),h1.lerp(h2,t),h2.lerp(q,t));
                let (l,r) = (x.lerp(y,t),y.lerp(z,t));
                let split = l.lerp(r,t);
                right[i] = x.to_array();
                left[i+1] = l.to_array();
                out.positions[i+1] = split.to_array();
                rt[i] = if i == start && matches!(rt[i],0|2) { 0 } else { 3 };
                lt[i+1] = 3;
                (p,h1,h2) = (split,r,z);
            }
            right[start+steps-1] = h1.to_array();
            left[next] = h2.to_array();
            rt[start+steps-1] = if matches!(rt[start+steps-1],0|2) && steps == 1 {0} else {3};
            lt[next] = if matches!(lt[next],0|2) {0} else {3};
        }
    }
    for (name,data) in [("handle_left",Data::Vector(left)),("handle_right",Data::Vector(right)),
        ("handle_type_left",Data::Int(lt)),("handle_type_right",Data::Int(rt))] {
        out.set_attr(name,Domain::Point,data,Storage::Array);
    }
    Ok(out)
}

fn nurbs(
    r: &Range<usize>,
    order: usize,
    cyclic: bool,
    mode: i32,
    resolution: usize,
    weights: Option<&[f32]>,
    mut sample: impl FnMut(&[(usize, f32)]) -> Result<()>,
) -> Result<bool> {
    ensure!(
        (0..=3).contains(&mode),
        "unsupported NURBS knot mode {mode}"
    );
    let n = r.len();
    let bezier = matches!(mode, 2 | 3);
    let endpoint = matches!(mode, 1 | 3);
    if order < 2 || n < order || mode == 2 && n <= order || bezier && cyclic && n % (order - 1) != 0
    {
        return Ok(false);
    }
    let degree = order - 1;
    let repeat = if bezier { degree } else { 1 };
    let total = n + order + if cyclic { degree } else { 0 };
    let mut knots = vec![0.0; total];
    let tail = if cyclic {
        2 * order - 1
    } else if endpoint {
        order
    } else {
        0
    };
    let offset = usize::from(endpoint && cyclic);
    let mut current = offset as f32;
    let mut left = if endpoint {
        order - usize::from(cyclic)
    } else {
        repeat.min(2)
    };
    for v in &mut knots[offset..total - tail] {
        *v = current;
        left -= 1;
        if left == 0 {
            current += 1.0;
            left = repeat;
        }
    }
    for i in 0..tail {
        knots[total - tail + i] = current + knots[i] - knots[0];
    }
    let mut emit = |span: usize, t: f32| -> Result<()> {
        let mut left = [0.0; 16];
        let mut right = [0.0; 16];
        let mut w = [0.0; 16];
        let mut row = [(0, 0.0); 16];
        w[0] = 1.0;
        for j in 1..=degree {
            left[j] = t - knots[span + 1 - j];
            right[j] = knots[span + j] - t;
            let mut carry = 0.0;
            for i in 0..j {
                let base = right[i + 1] + left[j - i];
                let f = if base != 0.0 { w[i] / base } else { 0.0 };
                w[i] = carry + right[i + 1] * f;
                carry = left[j - i] * f;
            }
            w[j] = carry;
        }
        let mut total = 0.0;
        for i in 0..order {
            let p = r.start + (span - degree + i) % n;
            let w = w[i] * weights.map_or(1.0, |v| v[p]);
            row[i] = (p, w);
            total += w;
        }
        if total != 0.0 {
            for (_, v) in &mut row[..order] {
                *v /= total;
            }
        }
        sample(&row[..order])
    };
    let end = n + if cyclic { degree } else { 0 };
    let mut last = None;
    for i in degree..end {
        if knots[i + 1] <= knots[i] {
            continue;
        }
        last = Some(i);
        let step = (knots[i + 1] - knots[i]) / resolution as f32;
        for j in 0..resolution {
            emit(i, knots[i] + step * j as f32)?;
        }
    }
    if !cyclic && let Some(i) = last {
        emit(i, knots[end])?;
    }
    Ok(last.is_some())
}
