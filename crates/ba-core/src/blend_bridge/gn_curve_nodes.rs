use super::{gn_curves::{ArcLength, frames, sample_data}, mesh_nodes::CurveLayout, simzone_components::{Component, select_component}, simzone_splines::{evaluated, spline_range}, *};

pub(in crate::blend_bridge::eval) enum CurveField {
    Local(LocalField),
    Sample { curve: Option<Rc<CurveSource>>, output: SampleOutput, parameter: Rc<Field>, index: Option<Rc<Field>>, factor: bool },
}

pub(in crate::blend_bridge::eval) enum LocalField {
    Cyclic, Resolution, Radius, Tilt, Tangent,
    SplineLength { point_count: bool },
    Parameter(u8),
    Endpoints(Rc<Field>, Rc<Field>),
    OfPoint(Rc<Field>, bool),
    PointsOf(Rc<Field>, Rc<Field>, Rc<Field>, bool),
}

#[derive(Clone, Copy)]
pub(in crate::blend_bridge::eval) enum SampleOutput { Position, Tangent, Normal, Rotation, Value(Kind) }

pub(in crate::blend_bridge::eval) struct CurveSource {
    data: Data,
    sampling: Rc<CurveSampling>,
}

struct CurveSampling {
    arcs: Vec<ArcLength>,
    ends: Vec<f32>,
}

impl CurveField {
    pub(super) fn kind(&self) -> Kind {
        use LocalField::*;
        match self {
            Self::Local(Cyclic | Endpoints(..)) => Kind::Bool,
            Self::Local(Resolution | SplineLength { point_count: true } | Parameter(2) | OfPoint(..) | PointsOf(..)) => Kind::Int,
            Self::Local(Tangent) => Kind::Vector,
            Self::Local(_) => Kind::Float,
            Self::Sample { output: SampleOutput::Value(kind), .. } => *kind,
            Self::Sample { .. } => Kind::Vector,
        }
    }

    pub(super) fn children(&self) -> Vec<&Rc<Field>> {
        self.children_on(Domain::Face).into_iter().chain(match self {
            Self::Local(LocalField::PointsOf(_, weights, _, false)) => Some(weights),
            _ => None,
        }).collect()
    }

    pub(super) fn children_on(&self, domain: Domain) -> Vec<&Rc<Field>> {
        match self {
            Self::Local(LocalField::Endpoints(a, b)) if domain == Domain::Face => vec![a, b],
            Self::Local(LocalField::OfPoint(point, _)) => vec![point],
            Self::Local(LocalField::PointsOf(index, weights, sort, total)) => {
                if *total { vec![index] }
                else if domain == Domain::Point { vec![index, weights, sort] }
                else { vec![index, sort] }
            }
            Self::Sample { parameter, index, .. } => std::iter::once(parameter).chain(index).collect(),
            _ => Vec::new(),
        }
    }
}

fn ints(data: &Data) -> Result<&[i32]> {
    let Data::Int(v) = data else { bail!("expected an integer spline field") };
    Ok(v)
}

fn data_or(geo: &Geo, name: &str, default: Data) -> Data {
    geo.attr(name).map_or(default, |attr| attr.data.clone())
}

impl FieldEval<'_> {
    fn curve_operands(&mut self, domain: Domain, operands: &[&Rc<Field>]) -> Result<Vec<Rc<Data>>> {
        if self.domain == domain { return operands.iter().map(|field| self.eval(field)).collect(); }
        ensure!(self.domain_depth < 64, "geometry field domain nesting limit");
        let mut eval = FieldEval::new(self.geo, domain, self.budget);
        eval.domain_depth = self.domain_depth + 1;
        let result = operands.iter().map(|field| eval.eval(field)).collect::<Result<Vec<_>>>()?;
        drop(eval);
        self.hold(result.iter().map(|v| v.len()).sum())?;
        Ok(result)
    }

    pub(super) fn curve_field(&mut self, op: &CurveField) -> Result<Data> {
        use LocalField::*;
        let geo = self.geo;
        let count = geo.domain_size(self.domain);
        if let CurveField::Sample { curve, parameter, index, factor, output } = op {
            let Some(src) = curve else { return Ok(Data::zeros(op.kind(), count)); };
            let sampling = &src.sampling;
            let total = sampling.ends.last().copied().unwrap_or(0.0);
            if sampling.arcs.is_empty() { return Ok(Data::zeros(op.kind(), count)); }
            let parameter = self.eval(parameter)?;
            let params = floats(&parameter)?;
            let index = index.as_ref().map(|f| self.eval(f)).transpose()?;
            let indices = index.as_deref().map(ints).transpose()?;
            self.hold(count)?;
            let samples: Vec<_> = params.iter().enumerate().map(|(i, &t)| {
                let t = if t.is_finite() { t } else { 0.0 };
                if let Some(indices) = indices {
                    let index = usize::try_from(indices[i]).ok()?;
                    let arc = sampling.arcs.get(index)?;
                    Some(arc.at(if *factor { t * arc.length() } else { t }))
                } else {
                    let d = if *factor { t * total } else { t }.clamp(0.0, total);
                    let index = sampling.ends.partition_point(|&end| end <= d).min(sampling.arcs.len() - 1);
                    let start = if index == 0 { 0.0 } else { sampling.ends[index - 1] };
                    Some(sampling.arcs[index].at(d - start))
                }
            }).collect();
            let chosen: Vec<_> = samples.iter().flatten().copied().collect();
            let mut values = if matches!(output, SampleOutput::Rotation) {
                let values = vectors(&src.data)?;
                Data::Vector(chosen.iter().map(|s| {
                    let a = Quat::from_scaled_axis(Vec3::from_array(values[s.a]));
                    let b = Quat::from_scaled_axis(Vec3::from_array(values[s.b]));
                    gn_field_ops::rotation_angles(a.slerp(b, s.t))
                }).collect())
            } else {
                sample_data(&src.data, &chosen)
            };
            if matches!(output,SampleOutput::Tangent | SampleOutput::Normal) && let Data::Vector(data) = &mut values {
                for d in data { *d = Vec3::from_array(*d).normalize_or_zero().to_array(); }
            }
            if chosen.len() == count { return Ok(values); }
            let mut next = 0;
            let mask: Vec<_> = samples.into_iter().map(|s| s.map(|_| { let i = next; next += 1; i })).collect();
            let mut result = Data::zeros(op.kind(), count);
            result.fill_from(&values, &mask);
            return Ok(result);
        }
        let CurveField::Local(op_local) = op else { unreachable!() };
        if matches!(op_local, Radius | Tilt) {
            let name = if matches!(op_local, Radius) { "radius" } else { "tilt" };
            if let Some(attr) = geo.attr(name) {
                for work in geo.adapt_work(attr.domain, self.domain) { self.hold(work)?; }
                return Ok(geo.read_attr(attr, self.domain)?.0.convert(Kind::Float));
            }
            return Ok(Data::Float(vec![0.0; count]));
        }
        let Some(layout) = &geo.curves else { return Ok(Data::zeros(op.kind(), count)); };
        let n = layout.ends.len();
        let range = |i| spline_range(layout, i);
        let (domain, data) = match op_local {
            Cyclic => (Domain::Face, Data::Bool(layout.cyclic.clone())),
            Resolution => (Domain::Face, data_or(geo, "resolution", Data::Int(vec![12; n]))),
            SplineLength { point_count: true } => (Domain::Face, Data::Int((0..n).map(|i| range(i).len() as i32).collect())),
            SplineLength { point_count: false } => {
                let evaluated = evaluated(geo, self.budget)?;
                let layout = evaluated.curves.as_ref().unwrap();
                self.hold(evaluated.positions.len())?;
                (Domain::Face, Data::Float((0..n).map(|i| ArcLength::new(&evaluated.positions, spline_range(layout, i), layout.cyclic[i]).length()).collect()))
            }
            Tangent => {
                self.hold(geo.positions.len())?;
                let tangents = (0..n).flat_map(|i| frames(&geo.positions[range(i)], layout.cyclic[i]).0.into_iter().map(|v| v.to_array())).collect();
                (Domain::Point, Data::Vector(tangents))
            }
            Parameter(2) => (Domain::Point, Data::Int((0..n).flat_map(|i| 0..range(i).len() as i32).collect())),
            Parameter(kind) => {
                self.hold(geo.positions.len())?;
                let mut values = Vec::with_capacity(geo.positions.len());
                for i in 0..n {
                    let r = range(i);
                    let arc = ArcLength::new(&geo.positions, r.clone(), layout.cyclic[i]);
                    let length = arc.length();
                    values.extend(arc.distances[..r.len()].iter().map(|&d| if *kind == 1 { d } else { safe_divide(d, length) }));
                }
                (Domain::Point, Data::Float(values))
            }
            Endpoints(start, end) => {
                if self.domain != Domain::Point { return Ok(Data::Bool(vec![false; count])); }
                let operands = self.curve_operands(Domain::Face, &[start, end])?;
                let (s, e) = (ints(&operands[0])?, ints(&operands[1])?);
                let mut values = vec![false; geo.positions.len()];
                for i in 0..n {
                    let r = range(i);
                    let w = &mut values[r];
                    let (a, b) = ((s[i].max(0) as usize).min(w.len()), (e[i].max(0) as usize).min(w.len()));
                    let tail = w.len() - b;
                    w[..a].fill(true);
                    w[tail..].fill(true);
                }
                (Domain::Point, Data::Bool(values))
            }
            OfPoint(points, local) => {
                let points = self.eval(points)?;
                let out = ints(&points)?.iter().map(|&index| {
                    let Ok(index) = usize::try_from(index) else { return 0; };
                    let curve = layout.ends.partition_point(|&end| end <= index);
                    if curve == n { 0 } else if *local { (index - range(curve).start) as i32 } else { curve as i32 }
                }).collect();
                (self.domain, Data::Int(out))
            }
            PointsOf(curves, weights, sort, total) => {
                let curves = self.eval(curves)?;
                let curves = ints(&curves)?;
                let out = if *total {
                    curves.iter().map(|&i| usize::try_from(i).ok().filter(|&i| i < n).map_or(0, |i| range(i).len() as i32)).collect()
                } else {
                    let sort = self.eval(sort)?;
                    let sort = ints(&sort)?;
                    let fields = self.curve_operands(Domain::Point, &[weights])?;
                    let weights = floats(&fields[0])?;
                    self.hold(geo.positions.len())?;
                    let mut order: HashMap<_, Vec<_>> = HashMap::new();
                    curves.iter().zip(sort).map(|(&i, &s)| {
                        let Ok(i) = usize::try_from(i) else { return 0; };
                        if i >= n { return 0; }
                        let order = order.entry(i).or_insert_with(|| {
                            let mut indices: Vec<_> = range(i).collect();
                            indices.sort_unstable_by(|&a, &b| weights[a].total_cmp(&weights[b]).then(a.cmp(&b)));
                            indices
                        });
                        order[s.rem_euclid(order.len() as i32) as usize] as i32
                    }).collect()
                };
                (self.domain, Data::Int(out))
            }
            Radius | Tilt => unreachable!(),
        };
        if domain == self.domain { return Ok(data); }
        for work in geo.adapt_work(domain, self.domain) { self.hold(work)?; }
        self.hold(data.len())?;
        geo.adapt(&data, domain, self.domain)
    }
}

impl Interp<'_, '_> {
    pub(super) fn curve_field_node(&mut self, frame: &Rc<Frame>, index: usize, out: &Socket) -> Result<Value> {
        use LocalField::*;
        let node = &frame.tree.nodes[index];
        let field = match node.idname.as_str() {
            "GeometryNodeInputCurveTilt" => Tilt,
            "GeometryNodeInputRadius" => Radius,
            "GeometryNodeInputSplineCyclic" => Cyclic,
            "GeometryNodeInputSplineResolution" => Resolution,
            "GeometryNodeInputTangent" => Tangent,
            "GeometryNodeSplineLength" => SplineLength { point_count: named(out, "Point Count") },
            "GeometryNodeSplineParameter" => Parameter(if named(out, "Index") { 2 } else if named(out, "Length") { 1 } else { 0 }),
            "GeometryNodeCurveEndpointSelection" => Endpoints(self.field(frame, index, &["Start Size"])?, self.field(frame, index, &["End Size"])?),
            "GeometryNodeCurveOfPoint" => OfPoint(self.field_or(frame, index, "Point Index", Field::Index)?, named(out,"Index in Curve")),
            "GeometryNodePointsOfCurve" => PointsOf(self.field_or(frame, index, "Curve Index", Field::Index)?, self.field(frame, index, &["Weights"])?, self.field(frame, index, &["Sort Index"])?, named(out, "Total")),
            "GeometryNodeCurveLength" => {
                let mut total = 0.0;
                if let Some(geo) = self.geo(frame, index, &["Curve"])?
                    && let Some(geo) = select_component(&geo, Component::Curves, self.remaining)? {
                    let evaluated = evaluated(&geo, self.remaining)?;
                    let layout = evaluated.curves.as_ref().unwrap();
                    charge(self.remaining, evaluated.positions.len())?;
                    for (i, &cyclic) in layout.cyclic.iter().enumerate() {
                        total += ArcLength::new(&evaluated.positions, spline_range(layout, i), cyclic).length();
                    }
                }
                return Ok(literal(Scalar::Float(total)));
            }
            "GeometryNodeSampleCurve" => return self.sample_curve_node(frame, index, out),
            _ => unreachable!("curve field dispatch"),
        };
        Ok(Value::Field(Rc::new(Field::Curve(CurveField::Local(field)))))
    }

    fn sample_curve_node(&mut self, frame: &Rc<Frame>, index: usize, out: &Socket) -> Result<Value> {
        let node = &frame.tree.nodes[index];
        let factor = self.storage_int(node, "NodeGeometryCurveSample", "mode")? == 0;
        let all = self.storage_int(node, "NodeGeometryCurveSample", "use_all_curves")? != 0;
        let output = if named(out, "Position") { SampleOutput::Position }
            else if named(out, "Tangent") { SampleOutput::Tangent }
            else if named(out, "Normal") { SampleOutput::Normal }
            else if out.type_code == 14 { SampleOutput::Rotation }
            else { SampleOutput::Value(socket_kind(out).context("unsupported sampled curve attribute")?) };
        let parameter = self.field(frame, index, &[if factor { "Factor" } else { "Length" }])?;
        let curve_index = if all { None } else { Some(self.field(frame, index, &["Curve Index"])?) };
        const VALUE: &str = ".anon.sample_curve.value";
        const ALPHA: &str = ".anon.sample_curve.alpha";
        let color = out.type_code == 2;
        let field = if color {
            let input = find_input(node, &["Value"])?;
            let (rgb, alpha) = simzone_values::color_fields(self.input(frame, index, input)?)?;
            Some((rgb, Some(alpha)))
        } else if matches!(output, SampleOutput::Rotation) {
            let input = find_input(node, &["Value"])?;
            Some((gn_field_ops::rotation_expmap_field(self.input(frame, index, input)?)?, None))
        } else if let SampleOutput::Value(kind) = output {
            Some((convert(self.field(frame, index, &["Value"])?, kind), None))
        } else { None };
        let geo = self.geo(frame, index, &["Curves", "Curve"])?;
        let (curve, alpha_curve) = if let Some(geo) = geo && let Some(geo) = select_component(&geo, Component::Curves, self.remaining)? {
            let stored = if let Some((value, alpha)) = &field {
                let mut eval = FieldEval::shared(&geo, Domain::Point, self.remaining, &mut self.normals);
                let value = eval.eval(value)?;
                let alpha = alpha.as_ref().map(|alpha| eval.eval(alpha)).transpose()?;
                drop(eval);
                let mut stored = self.copy(&geo)?;
                stored.set_attr(VALUE, Domain::Point, Rc::unwrap_or_clone(value), Storage::Array);
                if let Some(alpha) = alpha {
                    stored.set_attr(ALPHA, Domain::Point, Rc::unwrap_or_clone(alpha), Storage::Array);
                }
                Some(stored)
            } else { None };
            let evaluated = simzone_splines::evaluated_attributes(
                stored.as_ref().unwrap_or(&geo), None,
                matches!(output, SampleOutput::Rotation).then_some(VALUE), self.remaining,
            )?;
            let layout = evaluated.curves.as_ref().unwrap();
            charge(self.remaining, evaluated.positions.len().saturating_mul(2))?;
            let mut ends = Vec::with_capacity(layout.ends.len());
            let mut total = 0.0;
            let arcs = layout.cyclic.iter().enumerate().map(|(i, &cyclic)| {
                let arc = ArcLength::new(&evaluated.positions, spline_range(layout, i), cyclic);
                total += arc.length();
                ends.push(total);
                arc
            }).collect();
            let data = match output {
                SampleOutput::Position => Data::Vector(evaluated.positions.clone()),
                SampleOutput::Normal | SampleOutput::Tangent => Data::Vector(layout.cyclic.iter().enumerate().flat_map(|(i, _)| {
                    let (tangents, normals) = evaluated_frames(&geo, &evaluated, i);
                    if matches!(output, SampleOutput::Normal) { normals } else { tangents }.into_iter().map(|v| v.to_array())
                }).collect()),
                SampleOutput::Value(_) | SampleOutput::Rotation => evaluated.attr(VALUE).context("missing sample curve values")?.data.clone(),
            };
            let sampling = Rc::new(CurveSampling { arcs, ends });
            let alpha = evaluated.attr(ALPHA).map(|attr| Rc::new(CurveSource {
                data: attr.data.clone(), sampling: sampling.clone(),
            }));
            (Some(Rc::new(CurveSource { data, sampling })), alpha)
        } else { (None, None) };
        let make_field = |curve, output| Rc::new(Field::Curve(CurveField::Sample {
            curve, output, parameter: parameter.clone(), index: curve_index.clone(), factor,
        }));
        let value = make_field(curve, output);
        Ok(Value::Field(if color {
            Rc::new(Field::Color(value, make_field(alpha_curve, SampleOutput::Value(Kind::Float))))
        } else { value }))
    }

    pub(super) fn curve_geometry_node(&mut self, frame: &Rc<Frame>, index: usize, _out: &Socket) -> Result<Value> {
        let node = &frame.tree.nodes[index];
        let done = |geo| Ok(Value::Geo(Some(Rc::new(geo))));
        let none = Ok(Value::Geo(None));
        match node.idname.as_str() {
            "GeometryNodePoints" => {
                let count = self.int_input(frame, index, "Count")?.max(0) as usize;
                if count == 0 { return none; }
                let position = self.field(frame, index, &["Position"])?;
                let radius = self.field(frame, index, &["Radius"])?;
                charge(self.remaining, count.saturating_mul(2))?;
                let mut points = Geo { positions: vec![[0.; 3]; count], cloud: true, complete: true, ..Geo::default() };
                let mut eval = FieldEval::new(&points, Domain::Point, self.remaining);
                let p = eval.eval(&position)?;
                let r = eval.eval(&radius)?;
                let storage = eval.storage(&radius);
                drop(eval);
                points.positions = match Rc::try_unwrap(p) {
                    Ok(Data::Vector(p)) => p,
                    Ok(_) => bail!("invalid point position field"),
                    Err(p) => vectors(&p)?.to_vec(),
                };
                let radius = match Rc::try_unwrap(r) { Ok(r) => r, Err(r) => (*r).clone() };
                points.set_attr("radius", Domain::Point, radius, storage);
                done(points)
            }
            "GeometryNodeCurveQuadraticBezier" => {
                let resolution = self.int_input(frame, index, "Resolution")?.max(3) as usize;
                let start = self.vector_input(frame, index, "Start")?;
                let middle = self.vector_input(frame, index, "Middle")?;
                let end = self.vector_input(frame, index, "End")?;
                charge(self.remaining, resolution + 1)?;
                let points = (0..=resolution).map(|i| {
                    let t = i as f32 / resolution as f32;
                    start.lerp(middle, t).lerp(middle.lerp(end, t), t).to_array()
                }).collect();
                done(gn_curves::poly(points, false))
            }
            "GeometryNodePointsToCurves" => {
                let Some(points) = self.geo(frame, index, &["Points"])? else { return none; };
                let Some(points) = select_component(&points, Component::Points, self.remaining)? else { return none; };
                let group = self.field(frame, index, &["Curve Group ID"])?;
                let weight = self.field(frame, index, &["Weight"])?;
                let mut eval = FieldEval::shared(&points, Domain::Point, self.remaining, &mut self.normals);
                let groups = eval.eval(&group)?;
                let weights = eval.eval(&weight)?;
                drop(eval);
                let groups = ints(&groups)?;
                let weights = floats(&weights)?;
                if groups.is_empty() { return none; }
                charge(self.remaining, groups.len().saturating_mul(2))?;
                let mut slots = HashMap::new();
                let mut tracks: Vec<Vec<usize>> = Vec::new();
                for (i, &group) in groups.iter().enumerate() {
                    let slot = *slots.entry(group).or_insert_with(|| { tracks.push(Vec::new()); tracks.len() - 1 });
                    tracks[slot].push(i);
                }
                let mut order = Vec::with_capacity(groups.len());
                let mut ends = Vec::with_capacity(tracks.len());
                for track in &mut tracks {
                    track.sort_unstable_by(|&a,&b| weights[a].total_cmp(&weights[b]).then(a.cmp(&b)));
                    order.append(track);
                    ends.push(order.len());
                }
                let mut geo = Geo {
                    positions: order.iter().map(|&i| points.positions[i]).collect(),
                    curves: Some(CurveLayout { cyclic: vec![false; ends.len()], ends, ..Default::default() }),
                    attrs: points.attrs.iter().filter(|a| a.name != "curve_type")
                        .map(|a| mesh_nodes::Attr { data: a.data.gather(&order), ..a.clone() }).collect(),
                    complete: points.complete, ..Geo::default()
                };
                gn_curves::set_poly_type(&mut geo);
                done(geo)
            }
            "GeometryNodeFillCurve" => {
                let Some(input) = self.geo(frame,index,&["Curve"])? else { return none; };
                let Some(curve) = select_component(&input,Component::Curves,self.remaining)? else {
                    return Ok(Value::Geo(Some(input)));
                };
                let mode = self.optional_mode(frame,index,"Mode",0)?;
                let rule = self.optional_mode(frame,index,"Fill Rule",0)?;
                let group = self.field(frame,index,&["Group ID"])?;
                let groups = FieldEval::new(&curve,Domain::Face,self.remaining).eval(&group)?;
                let curves = evaluated(&curve,self.remaining)?;
                let mesh = super::gn_fill::fill(&curves,ints(&groups)?,mode==1,rule==1,self.remaining)?;
                Ok(Value::Geo(super::simzone_components::replace_component(&input,Component::Curves,mesh,self.remaining)?))
            }
            _ => self.edit_curves(frame, index),
        }
    }

    pub(super) fn rebuild_curves(&mut self, frame: &Rc<Frame>, index: usize, out: &Socket) -> Result<Value> {
        use gn_curves::Rebuild;
        let node = &frame.tree.nodes[index];
        let to_points = node.idname == "GeometryNodeCurveToPoints";
        let anonymous = |name: &str| format!(".anon.{}.{:x}.{name}", frame.id,node.old);
        if to_points && !is_geometry(out) {
            return Ok(Value::Field(Rc::new(Field::Attribute(anonymous(&out.identifier), Kind::Vector))));
        }
        let Some(geometry) = self.geo(frame,index,&["Curve"])? else { return Ok(Value::Geo(None)); };
        let Some(curves) = select_component(&geometry,Component::Curves,self.remaining)? else {
            return Ok(Value::Geo(Some(geometry)));
        };
        let selection = node.input("Selection").map(|_| self.field(frame,index,&["Selection"])).transpose()?;
        let fields = match node.idname.as_str() {
            "GeometryNodeFilletCurve" => {
                ensure!(self.int_input(frame,index,"Mode")? == 1, "unsupported Bézier fillet mode");
                let limit = self.bool_input(frame,index,"Limit Radius")?;
                let radius = self.field(frame,index,&["Radius"])?;
                let count = self.field(frame,index,&["Count"])?;
                CurveRebuildFields::Fillet(radius,count,limit)
            }
            "GeometryNodeTrimCurve" => {
                let factor = self.storage_int(node,"NodeGeometryCurveTrim","mode")? == 0;
                CurveRebuildFields::Trim(
                    self.field(frame,index,&[if factor {"Start"} else {"Start_001"}])?,
                    self.field(frame,index,&[if factor {"End"} else {"End_001"}])?, factor)
            }
            _ => {
                let mode = if to_points { self.storage_int(node,"NodeGeometryCurveToPoints","mode")? }
                    else { i64::from(self.int_input(frame,index,"Mode")?) };
                match mode {
                    0 => CurveRebuildFields::Count(self.field(frame,index,&["Count"])?),
                    1 => {
                        let keep = !to_points && self.storage_int(node,"NodeGeometryCurveResample","keep_last_segment").unwrap_or(0) != 0;
                        CurveRebuildFields::Length(self.field(frame,index,&["Length"])?,keep)
                    }
                    2 => CurveRebuildFields::Evaluated,
                    _ => bail!("unsupported resampling mode"),
                }
            }
        };
        let mut eval = FieldEval::shared(&curves,Domain::Face,self.remaining,&mut self.normals);
        let selection = selection.as_ref().map(|field| eval.bools(field)).transpose()?;
        if selection.as_ref().is_some_and(|s| !s.contains(&true)) {
            return Ok(Value::Geo(Some(geometry)));
        }
        let chosen = |i| selection.as_ref().is_none_or(|s|s[i]);
        if let CurveRebuildFields::Trim(a,b,factor) = &fields {
            let (a,b) = (eval.eval(a)?, eval.eval(b)?);
            drop(eval);
            let trimmed = simzone_splines::trim(&curves,selection.as_deref(),floats(&a)?,floats(&b)?,*factor,self.remaining)?;
            return Ok(Value::Geo(simzone_components::replace_component(&geometry,Component::Curves,trimmed,self.remaining)?));
        }
        let modes = match fields {
            CurveRebuildFields::Evaluated => None,
            CurveRebuildFields::Count(n) => Some(ints(eval.eval(&n)?.as_ref())?.iter().copied().map(Rebuild::Count).collect::<Vec<_>>()),
            CurveRebuildFields::Length(v,keep_last) => Some(floats(eval.eval(&v)?.as_ref())?.iter().map(|&length|Rebuild::Length { length,keep_last }).collect()),
            CurveRebuildFields::Trim(..) => unreachable!("trim retains spline controls"),
            CurveRebuildFields::Fillet(r,c,limit) => {
                let (r,c) = (eval.eval(&r)?,eval.eval(&c)?);
                Some(floats(&r)?.iter().zip(ints(&c)?).map(|(&radius,&count)|Rebuild::Fillet {radius,count,limit}).collect())
            }
        };
        drop(eval);
        let mut evaluated = simzone_splines::evaluated_selected(&curves,selection.as_deref(),self.remaining)?;
        let frame_names = [anonymous("Tangent"), anonymous("Normal"), anonymous("Rotation")];
        if to_points {
            let geo = evaluated.to_mut();
            let count = geo.positions.len();
            charge(self.remaining, count.saturating_mul(2))?;
            let mut tangents = Vec::with_capacity(count);
            let mut normals = Vec::with_capacity(count);
            for i in 0..geo.curves.as_ref().unwrap().ends.len() {
                let (t, n) = evaluated_frames(&curves, geo, i);
                tangents.extend(t.into_iter().map(|v| v.to_array()));
                normals.extend(n.into_iter().map(|v| v.to_array()));
            }
            geo.set_attr(&frame_names[0], Domain::Point, Data::Vector(tangents), Storage::Array);
            geo.set_attr(&frame_names[1], Domain::Point, Data::Vector(normals), Storage::Array);
        }
        let mut result = match modes {
            Some(modes) => gn_curves::rebuild(&evaluated,|i| chosen(i).then_some(modes[i]),self.remaining)?,
            None => match evaluated {
                std::borrow::Cow::Borrowed(_) if !to_points => return Ok(Value::Geo(Some(geometry))),
                std::borrow::Cow::Borrowed(g) => self.copy(g)?,
                std::borrow::Cow::Owned(g) => g,
            },
        };
        if node.idname == "GeometryNodeResampleCurve" {
            for name in ["knots_mode", "nurbs_order"] {
                if result.attr(name).is_none() && let Some(attr) = curves.attr(name) {
                    charge(self.remaining, attr.data.len())?;
                    result.attrs.push(attr.clone());
                }
            }
        }
        let result = if to_points {
            gn_curves::to_points(result, frame_names.each_ref().map(String::as_str))?
        } else { result };
        Ok(Value::Geo(simzone_components::replace_component(&geometry,Component::Curves,result,self.remaining)?))
    }

    fn edit_curves(&mut self, frame: &Rc<Frame>, index: usize) -> Result<Value> {
        let node = &frame.tree.nodes[index];
        let Some(geo) = self.geo(frame, index, &["Curve", "Geometry"])? else { return Ok(Value::Geo(None)); };
        let Some(curves) = select_component(&geo, Component::Curves, self.remaining)? else { return Ok(Value::Geo(Some(geo))); };
        let mode = node.idname.as_str();
        let (selection, value, custom_normal) = if mode == "GeometryNodeSubdivideCurve" {
            (None, Some(self.field(frame, index, &["Cuts"])?), None)
        } else {
            let sel = self.field(frame, index, &["Selection"])?;
            let (value, custom) = match mode {
                "GeometryNodeSetSplineCyclic" => (Some(self.field(frame, index, &["Cyclic"])?), None),
                "GeometryNodeSetSplineResolution" => (Some(self.field(frame, index, &["Resolution"])?), None),
                "GeometryNodeSetCurveNormal" => {
                    let normal = self.int_input(frame, index, "Mode")?;
                    let custom = if normal == 2 { Some(self.field(frame, index, &["Normal"])?) } else { None };
                    (Some(Rc::new(Field::Const(Scalar::Int(normal)))), custom)
                }
                _ => (None, None),
            };
            (Some(sel), value, custom)
        };
        let mut result = self.copy(&curves)?;
        let layout = curves.curves.as_ref().unwrap();
        if mode == "GeometryNodeSubdivideCurve" {
            let cuts = value.unwrap();
            let cuts = FieldEval::shared(&curves, Domain::Point, self.remaining, &mut self.normals).eval(&cuts)?;
            result = simzone_splines::subdivide(&curves,ints(&cuts)?,self.remaining)?;
        } else {
            let mut eval = FieldEval::shared(&curves, Domain::Face, self.remaining, &mut self.normals);
            let selection = eval.bools(&selection.unwrap())?;
            let value = value.as_ref().map(|v| eval.eval(v)).transpose()?;
            drop(eval);
            match mode {
                "GeometryNodeSetSplineCyclic" => {
                    let cyclic = bools(value.as_deref().unwrap())?;
                    for ((out, &value), &selected) in result.curves.as_mut().unwrap().cyclic.iter_mut().zip(cyclic).zip(&selection) {
                        if selected { *out = value; }
                    }
                }
                "GeometryNodeSetSplineResolution" | "GeometryNodeSetCurveNormal" => {
                    let value = ints(value.as_deref().unwrap())?;
                    let (key, default) = if mode == "GeometryNodeSetCurveNormal" { ("normal_mode", 0) } else { ("resolution", 12) };
                    let Data::Int(mut old) = data_or(&curves, key, Data::Int(vec![default; selection.len()])) else { bail!("invalid spline control attribute") };
                    for ((out, &value), &selected) in old.iter_mut().zip(value).zip(&selection) {
                        if selected { *out = if mode == "GeometryNodeSetSplineResolution" { value.max(1) } else { value }; }
                    }
                    result.set_attr(key, Domain::Face, Data::Int(old), Storage::Array);
                    if let Some(custom) = custom_normal {
                        let normal = FieldEval::shared(&curves, Domain::Point, self.remaining, &mut self.normals).eval(&custom)?;
                        let normal = vectors(&normal)?;
                        let Data::Vector(mut old) = data_or(&curves, "custom_normal", Data::Vector(vec![[0.;3]; curves.positions.len()])) else { bail!("invalid curve normal attribute") };
                        for (i, &selected) in selection.iter().enumerate() {
                            if selected { let r = spline_range(layout, i); old[r.clone()].copy_from_slice(&normal[r]); }
                        }
                        result.set_attr("custom_normal", Domain::Point, Data::Vector(old), Storage::Array);
                    }
                }
                "GeometryNodeReverseCurve" => {
                    let mut points: Vec<_> = (0..curves.positions.len()).collect();
                    for (i, &selected) in selection.iter().enumerate() {
                        if selected {
                            let r=spline_range(layout,i);
                            points[r.clone()].reverse();
                            result.positions[r].reverse();
                            if let Some(knots)=result.curves.as_mut().unwrap().knots.get_mut(&i) {
                                let knots=Rc::make_mut(knots);
                                let last=*knots.last().unwrap();
                                knots.reverse();
                                for k in knots {*k=last-*k;}
                            }
                        }
                    }
                    for attr in &mut result.attrs {
                        if attr.domain != Domain::Point { continue; }
                        let other = match attr.name.as_str() {
                            "handle_left" => "handle_right", "handle_right" => "handle_left",
                            "handle_type_left" => "handle_type_right", "handle_type_right" => "handle_type_left", _ => "",
                        };
                        let mut data = attr.data.gather(&points);
                        if let Some(other) = curves.attr(other) {
                            let from: Vec<_> = points.iter().enumerate().map(|(i, &src)| {
                                selection[layout.ends.partition_point(|&end| end <= i)].then_some(src)
                            }).collect();
                            data.fill_from(&other.data, &from);
                        }
                        attr.data = data;
                    }
                }
                _ => unreachable!("curve edit dispatch"),
            }
        }
        // These nodes modify curves without flattening or discarding the other components.
        let assembled = if geo.curves.is_some() {
            result.components = geo.components.clone();
            result.instances = geo.instances.clone();
            result
        } else {
            let mut original = self.copy(&geo)?;
            if let Some(component) = original.components.iter_mut().find(|c| c.curves.is_some()) { *component = Rc::new(result); }
            original
        };
        Ok(Value::Geo(Some(Rc::new(assembled))))
    }
}

enum CurveRebuildFields {
    Evaluated,
    Count(Rc<Field>),
    Length(Rc<Field>,bool),
    Trim(Rc<Field>,Rc<Field>,bool),
    Fillet(Rc<Field>,Rc<Field>,bool),
}

pub(super) fn curve_frames(geo: &Geo, index: usize) -> (Vec<Vec3>, Vec<Vec3>) {
    evaluated_frames(geo, geo, index)
}

pub(super) fn evaluated_frames(source: &Geo, geo: &Geo, index: usize) -> (Vec<Vec3>, Vec<Vec3>) {
    let layout = geo.curves.as_ref().unwrap();
    let range = spline_range(layout, index);
    let cyclic = layout.cyclic[index];
    let mut tangents = gn_curves::tangents(&geo.positions[range.clone()], cyclic);
    if !cyclic && !tangents.is_empty()
        && let Some(layout) = &source.curves
        && let Some(mesh_nodes::Attr { data: Data::Int(types), .. }) = source.attr("curve_type")
        && types[index] == 2
        && let (Some(left), Some(right)) = (source.attr("handle_left"), source.attr("handle_right"))
        && let (Data::Vector(left), Data::Vector(right)) = (&left.data, &right.data)
    {
        let original = spline_range(layout, index);
        let first = original.start;
        let last = original.end - 1;
        let incoming = Vec3::from_array(right[first]) - Vec3::from_array(source.positions[first]);
        let outgoing = Vec3::from_array(source.positions[last]) - Vec3::from_array(left[last]);
        if incoming.length_squared() > 1e-12 { tangents[0] = incoming.normalize(); }
        if outgoing.length_squared() > 1e-12 { *tangents.last_mut().unwrap() = outgoing.normalize(); }
    }
    let mut normals = super::super::node_curve::open_normals_minimum(&tangents);
    let mode = geo.attr("normal_mode").and_then(|a| match &a.data { Data::Int(v) => Some(v[index]), _ => None }).unwrap_or(0);
    let custom = geo.attr("custom_normal").and_then(|a| match &a.data { Data::Vector(v) => Some(v.as_slice()), _ => None });
    let tilt = geo.attr("tilt").and_then(|a| match &a.data { Data::Float(v) => Some(v.as_slice()), _ => None });
    for (local, i) in range.enumerate() {
        let tangent = tangents[local];
        let normal = match mode {
            1 => up_normal(tangent),
            2 => custom.map_or_else(|| up_normal(tangent), |v| Vec3::from_array(v[i]).normalize_or_zero()),
            _ => normals[local],
        };
        normals[local] = if let Some(tilt) = tilt { Quat::from_axis_angle(tangent, tilt[i]) * normal } else { normal };
    }
    (tangents, normals)
}

fn up_normal(tangent: Vec3) -> Vec3 {
    if tangent.x.abs() + tangent.y.abs() < 1e-4 { Vec3::X }
    else { Vec3::new(tangent.y, -tangent.x, 0.0).normalize() }
}
