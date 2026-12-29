use super::{mesh_nodes::{Attr, CurveLayout, HIDDEN_LAYER, Instances}, simzone_components::{Component, select_component}, *};

pub(super) fn disjoint_root(parents: &mut [usize], mut i: usize) -> usize {
    while parents[i] != i {
        parents[i] = parents[parents[i]];
        i = parents[i];
    }
    i
}

fn join(parents: &mut [usize], a: usize, b: usize) {
    let a = disjoint_root(parents, a);
    let b = disjoint_root(parents, b);
    parents[a.max(b)] = a.min(b);
}

fn real_bounds(geo: &Geo, radius: bool, budget: &mut usize) -> Result<Option<(Vec3, Vec3)>> {
    let mut min = Vec3::splat(f32::INFINITY);
    let mut max = Vec3::splat(f32::NEG_INFINITY);
    for part in std::iter::once(geo).chain(geo.components.iter().map(Rc::as_ref)) {
        if let Some(gn_volume::VolumeComponent::Grids(volume)) = &part.volume {
            for (_, grid) in &volume.grids {
                if let Some((lo, hi)) = grid.world_bounds() { min = min.min(lo); max = max.max(hi); }
            }
            continue;
        }
        let curve = if part.curves.is_some() { Some(simzone_splines::evaluated(part, budget)?) } else { None };
        let part = curve.as_deref().unwrap_or(part);
        let radii = if radius && (part.cloud || part.curves.is_some()) {
            part.attr("radius").and_then(|a| match &a.data {
                Data::Float(values) if a.domain == Domain::Point => Some(values.as_slice()),
                _ => None,
            })
        } else { None };
        let default_radius = if radius && part.curves.is_some() { 0.01 } else { 0.0 };
        for (i, &point) in part.positions.iter().enumerate() {
            let p = Vec3::from_array(point);
            let r = Vec3::splat(radii.map_or(default_radius, |values| values[i].max(0.0)));
            min = min.min(p - r);
            max = max.max(p + r);
        }
    }
    Ok(min.is_finite().then_some((min, max)))
}

fn box_mesh(bounds: (Vec3,Vec3), budget: &mut usize) -> Result<Geo> {
    let (min, max) = bounds;
    let mut mesh = gn_primitives::cube([2; 3], (max - min).to_array(), Some(".ba_f2.uv_map"), budget)?;
    if let Some(uv) = mesh.attr(".ba_f2.uv_map") {
        mesh.set_attr("uv_map", Domain::Corner, uv.data.clone(), Storage::Array);
    }
    mesh.materials.clear();
    let center = min + (max - min) * 0.5;
    for p in &mut mesh.positions { *p = (Vec3::from_array(*p) + center).to_array(); }
    Ok(mesh)
}

fn box_references(geo: &Rc<Geo>, radius: bool, bounds: Option<(Vec3,Vec3)>, budget: &mut usize,
                  already: &mut HashMap<*const Geo, Option<Rc<Geo>>>, depth: usize) -> Result<Option<Rc<Geo>>> {
    ensure!(depth < 64, "bounding box instance nesting limit");
    let key = Rc::as_ptr(geo);
    if let Some(boxed) = already.get(&key) { return Ok(boxed.clone()); }
    let mut result = bounds.map(|b| box_mesh(b, budget)).transpose()?;
    if let Some(instances) = &geo.instances {
        charge(budget, instances.handles.len())?;
        let mut i = instances.clone();
        for reference in i.references.iter_mut().flatten() {
            let bounds = real_bounds(reference, radius, budget)?;
            *reference = box_references(reference, radius, bounds, budget, already, depth + 1)?.unwrap_or_default();
        }
        result.get_or_insert_with(Geo::default).instances = Some(i);
    }
    let result = result.map(Rc::new);
    already.insert(key, result.clone());
    Ok(result)
}

impl Interp<'_, '_> {
    pub(super) fn bounding_box(&mut self, frame: &Rc<Frame>, index: usize, out: &Socket) -> Result<Value> {
        let geo = self.geo(frame, index, &["Geometry"])?;
        let use_radius = frame.tree.nodes[index].input("Use Radius").is_some() && self.bool_input(frame,index,"Use Radius")?;
        let Some(geo) = geo else { return default_value(out); };
        let bounds = real_bounds(&geo, use_radius, self.remaining)?;
        if !is_geometry(out) {
            let (min, max) = bounds.unwrap_or((Vec3::ZERO, Vec3::ZERO));
            return Ok(literal(Scalar::Vector(if named(out, "Min") { min } else { max }.to_array())));
        }
        Ok(Value::Geo(box_references(&geo, use_radius, bounds, self.remaining, &mut HashMap::new(), 0)?))
    }

    pub(super) fn remove_attributes(&mut self, geo: &Rc<Geo>, pattern: &str, wildcard: bool) -> Result<Geo> {
        let mut out = self.copy(geo)?;
        let matches = |name: &str| {
            !matches!(name, "position" | ".edge_verts" | ".corner_vert" | ".corner_edge")
                && if wildcard { glob_match(pattern, name) } else { pattern == name }
        };
        let keep = |a: &Attr| {
            let name = [".ba_uv.", ".ba_f2.", ".ba_col_rgb.", ".ba_col_a."].iter()
                .find_map(|prefix| a.name.strip_prefix(prefix))
                .or_else(|| a.name.strip_prefix(HIDDEN_LAYER)?.split_once('\u{1}').map(|(name, _)| name))
                .unwrap_or(&a.name);
            !matches(name)
        };
        out.attrs.retain(keep);
        if matches("custom_normal") { out.custom_normals = false; }
        out.unmodeled.retain(|name| !matches(name));
        if out.active_uv.as_ref().is_some_and(|name| matches(name)) { out.active_uv = None; }
        if !out.groups.is_empty() && out.groups.iter().any(|name| matches(name)) {
            let mut next = 0;
            let remap: Vec<_> = out.groups.iter().map(|name| {
                if matches(name) { None } else { let id = next; next += 1; Some(id) }
            }).collect();
            out.groups.retain(|name| !matches(name));
            for weights in &mut out.weights {
                weights.retain_mut(|(id, _)| {
                    if let Some(i) = remap[*id as usize] { *id = i; true } else { false }
                });
            }
        }
        if let Some(instances) = &mut out.instances { instances.attrs.retain(keep); }
        for (src, dst) in geo.components.iter().zip(&mut out.components) {
            *dst = Rc::new(self.remove_attributes(src, pattern, wildcard)?);
        }
        Ok(out)
    }

    pub(super) fn scale_elements(&mut self, frame: &Rc<Frame>, index: usize) -> Result<Value> {
        let Some(geo) = self.geo(frame, index, &["Geometry"])? else { return Ok(Value::Geo(None)); };
        let domain = attribute_domain(i64::from(frame.tree.nodes[index].custom1))?;
        ensure!(matches!(domain, Domain::Edge | Domain::Face), "scale elements requires edges or faces");
        let selected = self.field(frame, index, &["Selection"])?;
        let scale = self.field(frame, index, &["Scale"])?;
        let center = self.field_or(frame, index, "Center", Field::Position)?;
        let axis = if self.int_input(frame, index, "Scale Mode")? == 1 { Some(self.field(frame, index, &["Axis"])?) } else { None };
        let fields = (&selected, &scale, &center, axis.as_ref());
        self.scale_meshes(&geo, domain, fields, &mut HashMap::new(), 0).map(|g| Value::Geo(Some(g)))
    }

    fn scale_meshes(&mut self, geo: &Rc<Geo>, domain: Domain,
                    fields: (&Rc<Field>, &Rc<Field>, &Rc<Field>, Option<&Rc<Field>>),
                    cache: &mut HashMap<*const Geo, Rc<Geo>>, depth: usize) -> Result<Rc<Geo>> {
        ensure!(depth < 64, "scale elements instance nesting limit");
        let key = Rc::as_ptr(geo);
        if let Some(found) = cache.get(&key) { return Ok(found.clone()); }
        let mut result = self.copy(geo)?;
        if simzone_components::kind(geo) == Component::Mesh && geo.domain_size(domain) != 0 {
            let mut eval = FieldEval::shared(geo, domain, self.remaining, &mut self.normals);
            let selected = eval.eval(fields.0)?;
            let scale = eval.eval(fields.1)?;
            let center = eval.eval(fields.2)?;
            let axis = fields.3.map(|f| eval.eval(f)).transpose()?;
            drop(eval);
            let selection = bools(&selected)?;
            let (scale, center, axis) = (floats(&scale)?, vectors(&center)?, axis.as_deref().map(vectors).transpose()?);
            let vertices = |i: usize| match domain {
                Domain::Face => &geo.corner_verts[geo.face(i)],
                Domain::Edge => geo.edges[i].as_slice(),
                _ => unreachable!(),
            };
            charge(self.remaining, geo.positions.len().saturating_mul(2).saturating_add(selection.len()))?;
            let mut parents: Vec<_> = (0..geo.positions.len()).collect();
            let selected = || selection.iter().enumerate().filter_map(|(i, &selected)| selected.then_some(i));
            for i in selected() {
                let [first, rest @ ..] = vertices(i) else { continue; };
                for &v in rest { join(&mut parents, *first as usize, v as usize); }
            }
            let mut aggregates = vec![(0., Vec3::ZERO, Vec3::ZERO, 0usize); parents.len()];
            for i in selected() {
                let root = disjoint_root(&mut parents, vertices(i)[0] as usize);
                let entry = &mut aggregates[root];
                entry.0 += scale[i];
                entry.1 += Vec3::from_array(center[i]);
                if let Some(axis) = axis { entry.2 += Vec3::from_array(axis[i]); }
                entry.3 += 1;
            }
            for entry in &mut aggregates {
                if entry.3 > 0 {
                    entry.0 /= entry.3 as f32;
                    entry.1 /= entry.3 as f32;
                    if axis.is_some() { entry.2 = entry.2.try_normalize().unwrap_or(Vec3::X); }
                }
            }
            for (index, point) in result.positions.iter_mut().enumerate() {
                let (scale, center, axis_dir, n) = aggregates[disjoint_root(&mut parents, index)];
                if n == 0 { continue; }
                let p = Vec3::from_array(*point);
                let difference = p - center;
                *point = if axis.is_some() { p + axis_dir * (axis_dir.dot(difference) * (scale - 1.0)) }
                    else { center + difference * scale }.to_array();
            }
        }
        for (src, dst) in geo.components.iter().zip(&mut result.components) {
            *dst = self.scale_meshes(src, domain, fields, cache, depth + 1)?;
        }
        if let Some(instances) = &mut result.instances {
            for reference in instances.references.iter_mut().flatten() {
                *reference = self.scale_meshes(reference, domain, fields, cache, depth + 1)?;
            }
        }
        let result = Rc::new(result);
        cache.insert(key, result.clone());
        Ok(result)
    }

    pub(super) fn duplicate_elements(&mut self, frame: &Rc<Frame>, index: usize, out: &Socket) -> Result<Value> {
        let node = &frame.tree.nodes[index];
        let name = format!(".anon.{}.{:x}.Duplicate Index", frame.id, node.old);
        if named(out, "Duplicate Index") { return Ok(Value::Field(Rc::new(Field::Attribute(name, Kind::Int)))); }
        let Some(geo) = self.geo(frame, index, &["Geometry"])? else { return Ok(Value::Geo(None)); };
        let domain = self.storage_int(node, "NodeGeometryDuplicateElements", "domain")?;
        let sel = self.field(frame, index, &["Selection"])?;
        let amt = self.field(frame, index, &["Amount"])?;
        let mut output = Vec::new();
        let mut instances = None;
        match domain {
            0 => for component in [Component::Mesh, Component::Curves, Component::Points] {
                if let Some(part) = select_component(&geo, component, self.remaining)?
                    && let Some(part) = self.duplicate_component(&part, Domain::Point, &sel, &amt, &name)? { output.push(Rc::new(part)); }
            },
            1 | 2 | 4 => {
                let component = if domain == 4 { Component::Curves } else { Component::Mesh };
                let domain = if domain == 1 { Domain::Edge } else { Domain::Face };
                if let Some(part) = select_component(&geo, component, self.remaining)?
                    && let Some(part) = self.duplicate_component(&part, domain, &sel, &amt, &name)? { output.push(Rc::new(part)); }
            }
            5 => if let Some(src) = &geo.instances {
                charge(self.remaining, src.handles.len())?;
                let proxy = Geo { positions: src.transforms.iter().map(|m| m.w_axis.truncate().to_array()).collect(), attrs: src.attrs.clone(), cloud: true, complete: true, ..Geo::default() };
                let (source, ordinals) = self.duplicate_indices(&proxy, Domain::Point, &sel, &amt, |_| 1)?;
                instances = Some(Instances {
                    references: src.references.clone(), handles: source.iter().map(|&i| src.handles[i]).collect(),
                    transforms: source.iter().map(|&i| src.transforms[i]).collect(),
                    attrs: src.attrs.iter().map(|a| {
                        let mut out = gathered(a, &source);
                        if out.name == "id" && let Data::Int(ids) = &mut out.data {
                            for (id, &ordinal) in ids.iter_mut().zip(&ordinals) { duplicate_id(id, ordinal); }
                        }
                        out
                    }).collect(),
                });
                instances.as_mut().unwrap().attrs.push(Attr {
                    name, domain: Domain::Point, data: Data::Int(ordinals), storage: Storage::Array,
                });
            },
            _ => bail!("unsupported duplicate elements domain"),
        }
        Ok(Value::Geo(simzone_components::combine(output, instances, self.remaining)?))
    }

    fn duplicate_indices(&mut self, geo: &Geo, domain: Domain, selection: &Rc<Field>, amount: &Rc<Field>,
                         cost: impl Fn(usize) -> usize) -> Result<(Vec<usize>, Vec<i32>)> {
        let mut eval = FieldEval::new(geo, domain, self.remaining);
        let selected = eval.eval(selection)?;
        let counts = eval.eval(amount)?;
        drop(eval);
        let Data::Int(counts) = &*counts else { bail!("invalid duplicate count"); };
        let mut from = Vec::new();
        let mut ordinal = Vec::new();
        for (i, (&selected, &amount)) in bools(&selected)?.iter().zip(counts).enumerate() {
            if !selected || amount <= 0 { continue; }
            charge(self.remaining, (amount as usize).saturating_mul(cost(i)))?;
            from.extend(std::iter::repeat_n(i, amount as usize));
            ordinal.extend(0..amount);
        }
        Ok((from, ordinal))
    }

    fn duplicate_component(&mut self, src: &Geo, domain: Domain, sel: &Rc<Field>, amt: &Rc<Field>, name: &str) -> Result<Option<Geo>> {
        let (from, ordinal) = self.duplicate_indices(src, domain, sel, amt, |i| {
            match domain {
                Domain::Face => src.curves.as_ref().map_or_else(|| src.face(i).len() * 3, |layout| simzone_splines::spline_range(layout, i).len() + 1),
                Domain::Edge => 3,
                _ => 1,
            }
        })?;
        if from.is_empty() && !(domain == Domain::Face && src.curves.is_none()) { return Ok(None); }
        let mut out = Geo { materials: src.materials.clone(), active_uv: src.active_uv.clone(), cloud: src.cloud, gaussian: src.gaussian, groups: src.groups.clone(), complete: src.complete, ..Geo::default() };
        let (mut points, mut edges, mut faces, mut corners) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        match (domain, &src.curves) {
            (Domain::Point, None) => points = from,
            (Domain::Point, Some(layout)) => {
                let mut ends = Vec::new();
                for i in from {
                    points.push(i);
                    faces.push(layout.ends.partition_point(|&end| end <= i));
                    ends.push(points.len());
                }
                out.curves = Some(CurveLayout { cyclic: vec![false; ends.len()], ends, ..Default::default() });
            }
            (Domain::Edge, _) => {
                for e in from {
                    let id = points.len() as i32;
                    points.extend(src.edges[e].map(|v| v as usize));
                    edges.push(e);
                    out.edges.push([id, id + 1]);
                }
            }
            (Domain::Face, Some(layout)) => {
                let mut ends = Vec::with_capacity(from.len());
                let mut cyclic = Vec::with_capacity(from.len());
                for i in from {
                    points.extend(simzone_splines::spline_range(layout, i));
                    faces.push(i);
                    ends.push(points.len());
                    cyclic.push(layout.cyclic[i]);
                }
                let knots=faces.iter().enumerate().filter_map(|(dst,src)|Some((dst,layout.knots.get(src)?.clone()))).collect();
                out.curves = Some(CurveLayout { ends, cyclic, knots });
            }
            (Domain::Face, None) => {
                out.face_offsets.push(0);
                for f in from {
                    let r = src.face(f);
                    let start = points.len();
                    faces.push(f);
                    for (i, corner) in r.clone().enumerate() {
                        let a = (start + i) as i32;
                        let b = (start + (i + 1) % r.len()) as i32;
                        points.push(src.corner_verts[corner] as usize);
                        edges.push(src.corner_edges[corner] as usize);
                        corners.push(corner);
                        out.corner_verts.push(a);
                        out.corner_edges.push(out.edges.len() as i32);
                        out.edges.push([a, b]);
                    }
                    out.face_offsets.push(out.corner_verts.len() as i32);
                }
            }
            (Domain::Corner, _) => unreachable!(),
        }
        out.positions = points.iter().map(|&i| src.positions[i]).collect();
        if !src.weights.is_empty() { out.weights = points.iter().map(|&i| src.weights[i].clone()).collect(); }
        out.attrs = src.attrs.iter().filter_map(|a| {
            let rows = match a.domain { Domain::Point => &points, Domain::Edge => &edges, Domain::Face => &faces, Domain::Corner => &corners };
            (!rows.is_empty() || (out.positions.is_empty() && a.name == "sharp_face"))
                .then(|| gathered(a, rows))
        }).collect();
        if let Some(a) = out.attrs.iter_mut().find(|a| a.name == "id" && a.domain == Domain::Point)
            && let Data::Int(ids) = &mut a.data
        {
            let mut start = 0;
            for (i, &index) in ordinal.iter().enumerate() {
                let end = match domain {
                    Domain::Point => i + 1,
                    Domain::Edge => (i + 1) * 2,
                    Domain::Face => out.curves.as_ref().map_or_else(|| out.face_offsets[i + 1] as usize, |c| c.ends[i]),
                    Domain::Corner => unreachable!(),
                };
                for id in &mut ids[start..end] { duplicate_id(id, index); }
                start = end;
            }
        }
        out.custom_normals = out.curves.is_none() && out.attr("custom_normal").is_some();
        out.set_attr(name, domain, Data::Int(ordinal), Storage::Array);
        out.check()?;
        Ok(Some(out))
    }
}

fn duplicate_id(id: &mut i32, ordinal: i32) {
    if ordinal != 0 {
        *id = super::super::node_noise::hash2(*id as u32, ordinal as u32) as i32;
    }
}

fn gathered(attr: &Attr, indices: &[usize]) -> Attr {
    Attr { name: attr.name.clone(), domain: attr.domain, storage: attr.storage, data: attr.data.gather(indices) }
}

fn glob_match(mut pattern: &str, mut text: &str) -> bool {
    let mut retry = None;
    while let Some(c) = text.chars().next() {
        let next = &text[c.len_utf8()..];
        match pattern.chars().next() {
            Some('*') => { pattern = &pattern[1..]; retry = Some((pattern, text)); }
            Some('?') => { pattern = &pattern[1..]; text = next; }
            Some(p) if p == c => { pattern = &pattern[p.len_utf8()..]; text = next; }
            _ => {
                let Some((rest, old)) = retry else { return false; };
                let Some(old_c) = old.chars().next() else { return false; };
                pattern = rest;
                text = &old[old_c.len_utf8()..];
                retry = Some((rest, text));
            }
        }
    }
    pattern.bytes().all(|c| c == b'*')
}
