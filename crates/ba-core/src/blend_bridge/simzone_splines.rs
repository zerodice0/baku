//! Curve topology is stored independently from interpolation attributes.
//! Evaluated samples are only constructed by nodes that need them.
use super::*;
use std::{borrow::Cow, ops::Range};

pub(in crate::blend_bridge) fn default_spline_attr(name: &str, kind: Kind, n: usize) -> Data {
    match (name, kind) {
        ("curve_type", Kind::Int) => Data::Int(vec![0; n]),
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
            .map(|i| int(&input, "curve_type", i, 0))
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
        if types.iter().all(|&ty| ty == 0) {
            geo.attrs.retain(|attr| attr.name != "curve_type");
        } else {
            geo.set_attr("curve_type", Domain::Face, Data::Int(types), Storage::Array);
        }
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
    evaluated_attributes(geo, selected, None, budget)
}

pub(super) fn evaluated_attributes<'a>(
    geo: &'a Geo, selected: Option<&[bool]>, rotation: Option<&str>, budget: &mut usize,
) -> Result<Cow<'a, Geo>> {
    let curves = geo.curves.as_ref().context("expected curves")?;
    let selected_at = |i| selected.is_none_or(|s| s[i]);
    if !(0..curves.ends.len()).any(|i| selected_at(i) && int(geo, "curve_type", i, 0) != 1)
    {
        return Ok(Cow::Borrowed(geo));
    }
    let mut out = Geo {
        complete: geo.complete,
        materials: geo.materials.clone(),
        groups: geo.groups.clone(),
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
        let ty = if selected_at(spline) { int(geo, "curve_type", spline, 0) } else { 1 };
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
                let order = int(geo, "nurbs_order", spline, 4).clamp(0, i8::MAX as i32) as usize;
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
                    curves.knots.get(&spline).map(Rc::as_ref),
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
        knots:curves.knots.iter().filter(|&(i,_)|!selected_at(*i)).map(|(&i,k)|(i,k.clone())).collect(),
    });
    if !geo.weights.is_empty() {
        let mut sums = vec![0.; geo.groups.len()];
        let mut used = vec![false; geo.groups.len()];
        let mut touched = Vec::new();
        out.weights.reserve(samples.len());
        for sample in &samples {
            let row = &weights[sample.start..sample.start + sample.count];
            if let [(i, _)] = row {
                out.weights.push(geo.weights[*i].clone());
                continue;
            }
            for &(point, factor) in row {
                for &(group, weight) in &geo.weights[point] {
                    let g = group as usize;
                    if !used[g] {
                        used[g] = true;
                        touched.push(group);
                    }
                    sums[g] += factor * weight;
                }
            }
            touched.sort_unstable();
            out.weights.push(touched.drain(..).filter_map(|group| {
                let g = group as usize;
                used[g] = false;
                let weight = std::mem::take(&mut sums[g]).clamp(0., 1.);
                (weight > 0.).then_some((group, weight))
            }).collect());
        }
    }
    let keep = |ty| (0..curves.ends.len()).any(|i| !selected_at(i) && int(geo, "curve_type", i, 0) == ty);
    for attr in &geo.attrs {
        let type_specific = match attr.name.as_str() {
            "knots_mode" | "nurbs_order" | "nurbs_weight" => Some(3),
            "handle_left" | "handle_right" | "handle_type_left" | "handle_type_right" => Some(2),
            _ => None,
        };
        if type_specific.is_some_and(|ty| !keep(ty)) { continue; }
        if attr.domain == Domain::Face {
            if attr.name == "curve_type" && let Data::Int(mut types) = attr.data.clone() {
                for (i, ty) in types.iter_mut().enumerate() { if selected_at(i) { *ty = 1; } }
                out.set_attr("curve_type", Domain::Face, Data::Int(types), Storage::Array);
            } else {
                out.attrs.push(attr.clone());
            }
        } else {
            let mut values = if rotation == Some(&attr.name) {
                let values = vectors(&attr.data)?;
                Data::Vector(samples.iter().map(|s| {
                    let row = &weights[s.start..s.start + s.count];
                    let quat = |i: usize| Quat::from_scaled_axis(Vec3::from_array(values[i]));
                    match *row {
                        [(i, _)] => values[i],
                        [(a, _), (b, t)] => gn_field_ops::rotation_expmap(quat(a).slerp(quat(b), t)),
                        _ => row.iter().map(|&(i, w)| Vec3::from_array(values[i]) * w)
                            .sum::<Vec3>().to_array(),
                    }
                }).collect())
            } else {
                interpolate_samples(&attr.data, &samples, &weights)
            };
            if type_specific.is_some() {
                let layout = out.curves.as_ref().unwrap();
                for i in (0..layout.ends.len()).filter(|&i| selected_at(i)) {
                    let r = spline_range(layout, i);
                    match &mut values {
                        Data::Int(v) => v[r].fill(0),
                        Data::Float(v) => v[r].fill(0.),
                        Data::Vector(v) => v[r].fill([0.; 3]),
                        Data::Bool(v) => v[r].fill(false),
                        Data::Matrix(v) => v[r].fill(Mat4::IDENTITY),
                    }
                }
            }
            out.set_attr(&attr.name, Domain::Point, values, attr.storage);
        }
    }
    if out.attr("curve_type").is_none() {
        let types: Vec<_> = (0..curves.ends.len()).map(|i| i32::from(selected_at(i))).collect();
        let storage = if types.iter().all(|&t| t == 1) { Storage::Single } else { Storage::Array };
        out.set_attr("curve_type", Domain::Face, Data::Int(types), storage);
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
        Data::Matrix(v) => Data::Matrix(rows().map(|r| {
            if let [(i, _)] = r { v[*i] }
            else { mesh_nodes::mix_matrices(r.iter().map(|&(i,w)| (v[i],w))) }
        }).collect()),
    }
}

fn split_cubic([a,b,c,d]: [Vec3; 4], t: f32) -> ([Vec3; 4], [Vec3; 4]) {
    let (ab,bc,cd) = (a.lerp(b,t),b.lerp(c,t),c.lerp(d,t));
    let (abc,bcd) = (ab.lerp(bc,t),bc.lerp(cd,t));
    let p = abc.lerp(bcd,t);
    ([a,ab,abc,p],[p,bcd,cd,d])
}

pub(super) fn trim(
    original: &Geo, selection: Option<&[bool]>, start: &[f32], end: &[f32], factor: bool,
    budget: &mut usize,
) -> Result<Geo> {
    use super::gn_curves::ArcLength;
    let selected = |i| selection.is_none_or(|mask| mask[i]);
    let layout = original.curves.as_ref().context("missing curve controls")?;
    let nurbs: Vec<_> = (0..layout.ends.len()).map(|i| selected(i) && int(original,"curve_type",i,0)==3).collect();
    // Only NURBS become poly splines; Bézier and Catmull–Rom use evaluated
    // lengths to locate endpoints, but retain their control-point topology.
    let geo = evaluated_selected(original, Some(&nurbs), budget)?;
    let eval = evaluated_selected(&geo, selection, budget)?;
    let layout = geo.curves.as_ref().unwrap();
    let eval_layout = eval.curves.as_ref().unwrap();
    let mut out = Geo { complete: geo.complete, materials: geo.materials.clone(), ..Geo::default() };
    let mut ends = Vec::with_capacity(layout.ends.len());
    let mut cyclic_out = Vec::with_capacity(layout.ends.len());
    let mut samples = Vec::new();
    let mut weights = Vec::new();
    let mut bezier_edits = Vec::new();
    for (i, &cyclic) in layout.cyclic.iter().enumerate() {
        let controls = spline_range(layout, i);
        let ty = int(&geo,"curve_type",i,0);
        let first = samples.len();
        let mut add = |row: &[(usize, f32)]| {
            samples.push(Sample { start: weights.len(), count: row.len() });
            weights.extend_from_slice(row);
        };
        if !selected(i) || controls.len() < 2 {
            charge(budget, controls.len())?;
            for j in controls.clone() { add(&[(j,1.)]); }
        } else {
            let r = spline_range(eval_layout, i);
            let arc = ArcLength::new(&eval.positions, r.clone(), cyclic);
            let length = arc.length();
            let clamp = |v: f32| (if factor { v * length } else { v }).clamp(0., length);
            let lo = clamp(start[i]);
            let mut hi = clamp(end[i]);
            if !cyclic { hi = hi.max(lo); }
            let n = controls.len();
            let num_segments = n - usize::from(!cyclic);
            let resolution = int(&geo,"resolution",i,12).max(1) as usize;
            let wrap = |local: usize| controls.start + local % n;
            let mut offsets = Vec::with_capacity(num_segments + 1);
            offsets.push(0);
            for j in 0..num_segments {
                let steps = match ty {
                    0 => resolution,
                    2 if int(&geo,"handle_type_right",wrap(j),0) != 2
                      || int(&geo,"handle_type_left",wrap(j+1),0) != 2 => resolution,
                    _ => 1,
                };
                offsets.push(offsets[j] + steps);
            }
            let parameter = |d: f32| {
                if d <= 0.0 { return 0.0; }
                if d >= length { return num_segments as f32; }
                let p = arc.at(d);
                let row = p.a - r.start;
                let k = offsets.partition_point(|&at| at <= row) - 1;
                k as f32 + ((row-offsets[k]) as f32 + p.t) / (offsets[k+1]-offsets[k]) as f32
            };
            let l = parameter(lo);
            let mut h = parameter(hi);
            if cyclic && h < l && !(lo == length && hi == 0.) { h += num_segments as f32; }
            let push_count = if h > l { (h.ceil() as usize).saturating_sub(l.floor() as usize) + 1 } else { 1 };
            charge(budget, push_count.saturating_mul(5))?;
            let mut values = Vec::with_capacity(push_count);
            values.push(l);
            if h > l {
                values.extend(((l.floor() as usize + 1)..h.ceil() as usize).map(|x| x as f32));
                values.push(h);
            }
            for (j,&u) in values.iter().enumerate() {
                let k = u.floor() as usize;
                let t = u.fract();
                let a = wrap(k);
                if t == 0. {
                    add(&[(a,1.)]);
                } else if ty == 0 {
                    let b = wrap(k+1);
                    let prev = if !cyclic && k==0 {a} else {wrap(k+n-1)};
                    let next = if !cyclic && k+2>=n {b} else {wrap(k+2)};
                    add(&catmull_weights([prev,a,b,next],t));
                } else {
                    let b = wrap(k+1);
                    add(&[(a,1.-t),(b,t)]);
                    if ty == 2 {
                        let curve = [Vec3::from_array(geo.positions[a]), vector(&geo,"handle_right",a),
                                     vector(&geo,"handle_left",b), Vec3::from_array(geo.positions[b])];
                        let (left,right) = split_cubic(curve,t);
                        let dst = first+j;
                        if j == 0 {
                            bezier_edits.push((dst,left[3],left[2],right[1],a,a));
                            if let Some(&next) = values.get(1) {
                                if next.fract() == 0. {
                                    bezier_edits.push((dst+1,right[3],right[2],vector(&geo,"handle_right",b),b,b));
                                } else if next.floor() == u.floor() {
                                    let (lower,upper) = split_cubic(right,(next-u)/(1.-t));
                                    bezier_edits.push((dst,lower[0],left[2],lower[1],a,a));
                                    bezier_edits.push((dst+1,lower[3],lower[2],upper[1],b,b));
                                    break;
                                }
                            }
                        } else {
                            let prev = wrap(values[j-1].floor() as usize);
                            bezier_edits.push((dst-1,left[0],vector(&geo,"handle_left",prev),left[1],prev,a));
                            bezier_edits.push((dst,left[3],left[2],right[1],b,b));
                        }
                    }
                }
            }
            // A curve entirely inside one Bézier segment still has two
            // attribute samples, even though both handles were planned at once.
            if samples.len() == first + 1 && values.len() == 2 {
                let u = values[1];
                let k = u.floor() as usize;
                if u.fract() != 0. {
                    samples.push(Sample { start: weights.len(), count: 2 });
                    weights.extend([(wrap(k),1.-u.fract()),(wrap(k+1),u.fract())]);
                }
            }
        }
        ends.push(samples.len());
        cyclic_out.push(cyclic && !selected(i));
    }
    let positions = interpolate_samples(&Data::Vector(geo.positions.clone()), &samples, &weights);
    let Data::Vector(positions) = positions else { unreachable!() };
    out.positions = positions;
    let knots=layout.knots.iter().filter(|&(i,_)|!selected(*i)).map(|(&i,k)|(i,k.clone())).collect();
    out.curves = Some(mesh_nodes::CurveLayout { ends, cyclic: cyclic_out, knots });
    for attr in &geo.attrs {
        let data = if attr.domain == Domain::Face {
            attr.data.clone()
        } else {
            interpolate_samples(&attr.data, &samples, &weights)
        };
        out.set_attr(&attr.name, attr.domain, data, attr.storage);
    }
    let layout = out.curves.as_ref().unwrap();
    let remaining_nurbs = |i| !selected(i) && int(&geo, "curve_type", i, 0) == 3;
    if out.attr("nurbs_weight").is_none() && (0..layout.ends.len()).any(remaining_nurbs) {
        charge(budget, out.positions.len())?;
        let mut weights = vec![0.0; out.positions.len()];
        for i in (0..layout.ends.len()).filter(|&i| remaining_nurbs(i)) {
            weights[spline_range(layout, i)].fill(1.0);
        }
        out.set_attr("nurbs_weight", Domain::Point, Data::Float(weights), Storage::Array);
    }
    if !bezier_edits.is_empty() {
        let mut left = vec![[0.;3];out.positions.len()];
        let mut right = left.clone();
        let mut lt = vec![0;out.positions.len()];
        let mut rt = lt.clone();
        for (i,s) in samples.iter().enumerate() {
            let j = weights[s.start].0;
            left[i] = vector(&geo,"handle_left",j).to_array();
            right[i] = vector(&geo,"handle_right",j).to_array();
            lt[i] = int(&geo,"handle_type_left",j,0);
            rt[i] = int(&geo,"handle_type_right",j,0);
        }
        for (i,p,l,r,li,ri) in bezier_edits {
            out.positions[i] = p.to_array();
            left[i] = l.to_array();
            right[i] = r.to_array();
            lt[i] = int(&geo,"handle_type_left",li,0);
            rt[i] = int(&geo,"handle_type_right",ri,0);
        }
        for (name,data) in [("handle_left",Data::Vector(left)),("handle_right",Data::Vector(right)),
                            ("handle_type_left",Data::Int(lt)),("handle_type_right",Data::Int(rt))] {
            out.set_attr(name,Domain::Point,data,Storage::Array);
        }
    }
    Ok(out)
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
        let ty = int(geo, "curve_type", i, 0);
        ensure!(!curves.knots.contains_key(&i) || cuts[r.clone()].iter().all(|&c|c<=0),
            "subdivision of custom-knot NURBS");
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
    out.curves = Some(mesh_nodes::CurveLayout { ends, cyclic: curves.cyclic.clone(), knots:curves.knots.clone() });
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
    custom:Option<&[f32]>,
    mut sample: impl FnMut(&[(usize, f32)]) -> Result<()>,
) -> Result<bool> {
    ensure!((0..=4).contains(&mode),"unsupported NURBS knot mode {mode}");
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
    let mut knots=if mode==4 {
        let values=custom.filter(|k|k.len()==n+order).context("missing custom NURBS knots")?;
        let mut values=values.to_vec();
        if cyclic {ba_blend::grease_pencil::extend_cyclic_knots(&mut values,order);}
        values
    }else{vec![0.;total]};
    if mode!=4 {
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
    }
    let mut left = [0.0; i8::MAX as usize];
    let mut right = [0.0; i8::MAX as usize];
    let mut w = [0.0; i8::MAX as usize];
    let mut row = [(0, 0.0); i8::MAX as usize];
    let mut emit = |span: usize, t: f32| -> Result<()> {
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
