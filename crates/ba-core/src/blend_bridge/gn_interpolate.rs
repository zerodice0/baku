use super::{gn_curves::{ArcLength, Sample}, mesh_nodes::CurveLayout, simzone_components::{Component, select_component}, simzone_splines::spline_range, *};

#[derive(Default)]
struct Group { guides: Vec<usize>, direct: Option<usize> }

struct Neighbor { guide: usize, weight: f32, rotation: Quat }

impl Interp<'_, '_> {
    pub(super) fn interpolate_curves_node(&mut self, frame: &Rc<Frame>, index: usize, out: &Socket) -> Result<Value> {
        let node = &frame.tree.nodes[index];
        let anonymous = |name: &str| format!(".anon.{}.{:x}.{name}", frame.id, node.old);
        let closest = anonymous("Closest Index");
        let weight = anonymous("Closest Weight");
        if named(out,"Closest Index") { return Ok(Value::Field(Rc::new(Field::Attribute(closest,Kind::Int)))); }
        if named(out,"Closest Weight") { return Ok(Value::Field(Rc::new(Field::Attribute(weight,Kind::Float)))); }
        let Some(guides) = self.geo(frame,index,&["Guide Curves"])? else { return Ok(Value::Geo(None)); };
        let Some(guides) = select_component(&guides,Component::Curves,self.remaining)? else { return Ok(Value::Geo(None)); };
        let Some(points) = self.geo(frame,index,&["Points"])? else { return Ok(Value::Geo(None)); };
        let points = match select_component(&points,Component::Points,self.remaining)? {
            Some(cloud) => cloud,
            None => {
                let Some(mesh) = select_component(&points,Component::Mesh,self.remaining)? else { return Ok(Value::Geo(None)); };
                mesh
            }
        };
        let max = self.int_input(frame,index,"Max Neighbors")?.max(1) as usize;
        if points.positions.is_empty() { return Ok(Value::Geo(None)); }
        let guide_groups = self.field(frame,index,&["Guide Group ID"])?;
        let guide_ups = self.field(frame,index,&["Guide Up"])?;
        let point_groups = self.field(frame,index,&["Point Group ID"])?;
        let point_ups = self.field(frame,index,&["Point Up"])?;
        let fields = |this: &mut Self, geo: &Geo, domain, group: &Rc<Field>, up: &Rc<Field>| -> Result<_> {
            let mut eval = FieldEval::new(geo,domain,this.remaining);
            Ok((eval.eval(group)?, eval.eval(up)?))
        };
        let (guide_groups, guide_ups) = fields(self,&guides,Domain::Face,&guide_groups,&guide_ups)?;
        let (point_groups, point_ups) = fields(self,&points,Domain::Point,&point_groups,&point_ups)?;
        let Data::Int(guide_groups) = &*guide_groups else { bail!("invalid guide groups"); };
        let Data::Int(point_groups) = &*point_groups else { bail!("invalid point groups"); };
        let result = interpolate(&guides,&points,guide_groups,vectors(&guide_ups)?,point_groups,vectors(&point_ups)?,max,[closest,weight],self.remaining)?;
        Ok(Value::Geo(Some(Rc::new(result))))
    }
}

pub(super) fn interpolate(guides: &Geo, points: &Geo, guide_groups: &[i32], guide_up: &[[f32;3]], point_groups: &[i32], point_up: &[[f32;3]], max: usize, names: [String;2], budget: &mut usize) -> Result<Geo> {
    let layout = guides.curves.as_ref().context("missing guide spline layout")?;
    charge(budget, guides.positions.len() + points.positions.len())?;
    let ranges: Vec<_> = (0..layout.ends.len()).map(|i| spline_range(layout,i)).collect();
    let mut groups = HashMap::<_,Group>::new();
    let mut arcs = Vec::with_capacity(ranges.len());
    for (i, range) in ranges.iter().enumerate() {
        let group = groups.entry(guide_groups[i]).or_default();
        if group.guides.is_empty() { group.direct = Some(range.len()); }
        else if group.direct != Some(range.len()) { group.direct = None; }
        group.guides.push(i);
        arcs.push(ArcLength::new(&guides.positions,range.clone(),false));
    }
    let mut result = Geo { complete: guides.complete && points.complete, materials: guides.materials.clone(), ..Geo::default() };
    let mut ends = Vec::with_capacity(points.positions.len());
    let mut closest = Vec::with_capacity(points.positions.len());
    let mut weights = Vec::with_capacity(points.positions.len());
    let mut near = Vec::<(f32, usize)>::new();
    let mut neighbors = Vec::<Neighbor>::new();
    let mut attrs: Vec<_> = guides.attrs.iter().filter(|a| !matches!(a.name.as_str(),
        "curve_type" | "position" | "handle_left" | "handle_right" | "handle_type_left" | "handle_type_right" | "nurbs_weight" | "nurbs_order" | "nurbs_knots_mode" | ".normal_mode" | "custom_normal")
        && matches!(a.domain,Domain::Point|Domain::Face)).map(|a| (a,Data::zeros(a.data.kind(),0))).collect();
    for (i,&root) in points.positions.iter().enumerate() {
        let root = Vec3::from_array(root);
        near.clear();
        neighbors.clear();
        let group = groups.get(&point_groups[i]);
        if let Some(group) = group {
            charge(budget,group.guides.len())?;
            near.extend(group.guides.iter().map(|&g| ((Vec3::from_array(guides.positions[ranges[g].start])-root).length_squared(),g)));
            let sort = |a: &(f32,usize),b: &(f32,usize)| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1));
            let extra = near.len() > max;
            if extra { near.select_nth_unstable_by(max,sort); near.truncate(max+1); }
            near.sort_unstable_by(sort);
            let outer = if extra { near.pop().map(|row| row.0.sqrt()) } else { None };
            let to = Vec3::from_array(point_up[i]).normalize_or_zero();
            let mut sum = 0.0;
            for &(dist2,g) in &near {
                let dist = dist2.sqrt();
                let w = outer.map_or(1.0, |limit| limit - dist) / dist.max(1e-6);
                if w <= 0.0 { continue; }
                let from = Vec3::from_array(guide_up[g]).normalize_or_zero();
                let rotation = if from == Vec3::ZERO || to == Vec3::ZERO || from == to { Quat::IDENTITY } else { Quat::from_rotation_arc(from,to) };
                neighbors.push(Neighbor {guide:g,weight:w,rotation});
                sum += w;
            }
            if outer == Some(0.0) { neighbors.push(Neighbor {guide:near[0].1,weight:1.,rotation:Quat::IDENTITY}); sum=1.; }
            if sum > 0.0 { for n in &mut neighbors { n.weight /= sum; } }
        }
        closest.push(neighbors.first().map_or(0,|n| n.guide as i32));
        weights.push(neighbors.first().map_or(0.0,|n| n.weight));
        let direct = group.and_then(|g| g.direct);
        let count = if neighbors.is_empty() { 1 } else { direct.unwrap_or_else(|| neighbors.iter().map(|n| ranges[n.guide].len() as f32*n.weight).sum::<f32>().round().max(1.) as usize) };
        charge(budget,count.saturating_mul(1 + attrs.len()).saturating_mul(neighbors.len().max(1)))?;
        let mut samples = Vec::with_capacity(neighbors.len());
        for j in 0..count {
            let mut position = root;
            samples.clear();
            let factor = if count > 1 { j as f32 / (count-1) as f32 } else { 0.0 };
            for n in &neighbors {
                let range = &ranges[n.guide];
                let arc = &arcs[n.guide];
                let sample = if direct.is_some() { Sample::point(range.start+j) } else { arc.at(factor*arc.length()) };
                let p = Vec3::from_array(sample.vector(&guides.positions));
                let offset = if direct.is_none() && range.len() == 1 { p } else { p-Vec3::from_array(guides.positions[range.start]) };
                position += n.rotation * offset * n.weight;
                samples.push((sample,n.weight));
            }
            result.positions.push(position.to_array());
            for (attr,dst) in &mut attrs {
                if attr.domain == Domain::Point { mix(dst,&attr.data,&samples); }
            }
        }
        ends.push(result.positions.len());
        samples.clear();
        samples.extend(neighbors.iter().map(|n| (Sample::point(n.guide),n.weight)));
        for (attr,dst) in &mut attrs {
            if attr.domain == Domain::Face { mix(dst,&attr.data,&samples); }
        }
    }
    let count = ends.len();
    result.curves = Some(CurveLayout { ends, cyclic: vec![false;count] });
    for (attr,data) in attrs {
        if attr.name == "cyclic" && let Data::Bool(values) = data {
            result.curves.as_mut().unwrap().cyclic = values;
            continue;
        }
        result.set_attr(&attr.name,attr.domain,data,Storage::Array);
    }
    for attr in &points.attrs {
        if attr.domain == Domain::Point && !matches!(attr.name.as_str(),"position"|"radius"|"id"|"curve_type") && guides.attr(&attr.name).is_none() {
            result.set_attr(&attr.name,Domain::Face,attr.data.clone(),attr.storage);
        }
    }
    result.set_attr("curve_type",Domain::Face,Data::Int(vec![0;count]),Storage::Single);
    result.set_attr(&names[0],Domain::Face,Data::Int(closest),Storage::Array);
    result.set_attr(&names[1],Domain::Face,Data::Float(weights),Storage::Array);
    Ok(result)
}

fn mix(dst: &mut Data, src: &Data, samples: &[(Sample,f32)]) {
    let sum = |f: &dyn Fn(usize) -> f32| -> f32 { samples.iter().map(|(s,w)| (f(s.a)*(1.-s.t)+f(s.b)*s.t)*w).sum() };
    match (dst,src) {
        (Data::Int(d),Data::Int(s)) => d.push(sum(&|i| s[i] as f32).round() as i32),
        (Data::Bool(d),Data::Bool(s)) => d.push(sum(&|i| u8::from(s[i]) as f32) >= 0.5),
        (Data::Float(d),Data::Float(s)) => d.push(sum(&|i| s[i])),
        (Data::Vector(d),Data::Vector(s)) => d.push(std::array::from_fn(|axis| sum(&|i| s[i][axis]))),
        _ => unreachable!("guide attribute type"),
    }
}
