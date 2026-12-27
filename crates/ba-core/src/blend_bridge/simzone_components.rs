//! A GeometrySet can contain one component of each kind. Keep the established
//! polygon carrier for meshes, and keep the other components in separately
//! shared carriers so a join or a realization never aliases their domains.
use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Component {
    Mesh = 0,
    Curves = 1,
    Points = 2,
    Volume = 3,
    Layers = 4,
}

pub(super) fn kind(g: &Geo) -> Component {
    if g.layers.is_some() {
        Component::Layers
    } else if g.volume.is_some() {
        Component::Volume
    } else if g.cloud {
        Component::Points
    } else if g.curves.is_some() {
        Component::Curves
    } else {
        Component::Mesh
    }
}

pub(super) fn has_component(g: &Geo) -> bool {
    !g.positions.is_empty()
        || !g.face_offsets.is_empty()
        || !g.attrs.is_empty()
        || g.curves.is_some()
        || g.cloud
        || g.volume.is_some()
        || g.layers.is_some()
}

fn drop_siblings(geo: &Rc<Geo>, budget: &mut usize) -> Result<Rc<Geo>> {
    if geo.instances.is_none() && geo.components.is_empty() {
        return Ok(geo.clone());
    }
    charge(budget, geo.size())?;
    let mut result = (**geo).clone();
    result.components.clear();
    result.instances = None;
    Ok(Rc::new(result))
}

pub(super) fn select_component(
    geo: &Rc<Geo>,
    component: Component,
    budget: &mut usize,
) -> Result<Option<Rc<Geo>>> {
    if has_component(geo) && kind(geo) == component {
        return drop_siblings(geo, budget).map(Some);
    }
    Ok(geo
        .components
        .iter()
        .find(|g| kind(g) == component)
        .cloned())
}

pub(super) fn replace_component(
    geo: &Rc<Geo>, old: Component, new: Geo, budget: &mut usize,
) -> Result<Option<Rc<Geo>>> {
    let replaced = |g: &Geo| kind(g) == old || kind(g) == kind(&new);
    let mut parts: Vec<_> = geo.components.iter().filter(|g| !replaced(g)).cloned().collect();
    if has_component(geo) && !replaced(geo) { parts.push(drop_siblings(geo,budget)?); }
    if has_component(&new) { parts.push(Rc::new(new)); }
    combine(parts,geo.instances.clone(),budget)
}

pub(super) fn join_parts(parts: &[Rc<Geo>], budget: &mut usize) -> Result<Option<Rc<Geo>>> {
    if let [only] = parts {
        return Ok(Some(only.clone()));
    }
    let mut components: [Vec<Rc<Geo>>; 5] = std::array::from_fn(|_| Vec::new());
    let mut instances = Vec::new();
    for part in parts {
        if let Some(i) = &part.instances {
            instances.push(i);
        }
        if has_component(part) {
            components[kind(part) as usize].push(drop_siblings(part, budget)?);
        }
        for component in &part.components {
            components[kind(component) as usize].push(component.clone());
        }
    }
    let mut merged = Vec::new();
    for (i, parts) in components.iter().enumerate() {
        if let [one] = parts.as_slice() {
            merged.push(one.clone());
        } else if i == Component::Volume as usize && !parts.is_empty() {
            // Blender joins only one volume component.
            merged.push(parts[0].clone());
        } else if i == Component::Layers as usize && !parts.is_empty() {
            merged.push(Rc::new(simzone_layers::join(parts, budget)?));
        } else if !parts.is_empty() {
            let refs: Vec<_> = parts.iter().map(Rc::as_ref).collect();
            let result = Geo::join(&refs, budget)?;
            merged.push(Rc::new(result));
        }
    }
    let instances = if instances.is_empty() {
        None
    } else {
        Some(super::super::gn_instances::join(&instances, budget)?)
    };
    combine(merged, instances, budget)
}

pub(super) fn combine(
    mut components: Vec<Rc<Geo>>,
    instances: Option<mesh_nodes::Instances>,
    budget: &mut usize,
) -> Result<Option<Rc<Geo>>> {
    components.sort_by_key(|g| kind(g) as usize);
    if components.is_empty() {
        if let Some(instances) = instances {
            return Ok(Some(Rc::new(Geo {
                instances: Some(instances),
                complete: true,
                ..Geo::default()
            })));
        }
        return Ok(None);
    }
    let mut primary = components.remove(0);
    if components.is_empty() && instances.is_none() {
        return Ok(Some(primary));
    }
    if Rc::strong_count(&primary) > 1 {
        charge(budget, primary.size())?;
    }
    let dst = Rc::make_mut(&mut primary);
    dst.components = components;
    dst.instances = instances;
    Ok(Some(primary))
}

pub(super) fn transform_geometry(geo: &Geo, transform: Mat4, budget: &mut usize) -> Result<Geo> {
    charge(budget, geo.size())?;
    let mut result = geo.clone();
    if let Some(volume) = &mut result.volume
        && transform != Mat4::IDENTITY
    {
        volume.transform(transform, budget)?;
    }
    result.source = false;
    for p in &mut result.positions {
        *p = transform.transform_point3(Vec3::from_array(*p)).to_array();
        ensure!(
            p.iter().all(|v| v.is_finite()),
            "non-finite geometry position"
        );
    }
    if geo.curves.is_some() {
        for attr in &mut result.attrs {
            let Data::Vector(points) = &mut attr.data else { continue; };
            match attr.name.as_str() {
                "handle_left" | "handle_right" => for p in points {
                    *p = transform.transform_point3(Vec3::from_array(*p)).to_array();
                },
                "custom_normal" => {
                    let normal = glam::Mat3::from_mat4(transform).inverse().transpose();
                    for p in points {
                        *p = (normal * Vec3::from_array(*p)).normalize_or_zero().to_array();
                    }
                }
                _ => {}
            }
        }
    }
    if let Some(layers) = &mut result.layers
        && transform != Mat4::IDENTITY
    {
        for layer in &mut Rc::make_mut(layers).rows {
            layer.transform = transform * layer.transform;
        }
    }
    if let Some(instances) = &mut result.instances {
        for matrix in &mut instances.transforms {
            *matrix = transform * *matrix;
        }
    }
    for (src, dst) in geo.components.iter().zip(&mut result.components) {
        *dst = Rc::new(transform_geometry(src, transform, budget)?);
    }
    Ok(result)
}

impl Interp<'_, '_> {
    pub(super) fn geometry_to_instance(
        &mut self,
        frame: &Rc<Frame>,
        index: usize,
    ) -> Result<Value> {
        let node = &frame.tree.nodes[index];
        let socket = find_input(node, &["Geometry"])?;
        let links = frame
            .tree
            .links_to
            .get(&socket.old)
            .map_or(&[][..], Vec::as_slice);
        if links.is_empty() {
            return Ok(Value::Geo(None));
        }
        charge(self.remaining, links.len())?;
        let references = links
            .iter()
            .map(|link| {
                let from = *frame
                    .tree
                    .by_old
                    .get(&link.from_node)
                    .context("dangling instance input")?;
                let Value::Geo(geo) = self.output(frame, from, link.from_socket)? else {
                    bail!("expected instance geometry");
                };
                Ok(geo)
            })
            .collect::<Result<Vec<_>>>()?;
        let handles = (0..references.len() as i32).collect();
        let transforms = vec![Mat4::IDENTITY; references.len()];
        let instances = mesh_nodes::Instances {
            handles,
            references,
            transforms,
            attrs: Vec::new(),
        };
        Ok(Value::Geo(Some(Rc::new(Geo {
            instances: Some(instances),
            complete: true,
            ..Geo::default()
        }))))
    }

    pub(super) fn capture_component_field(
        &mut self,
        geo: &Rc<Geo>,
        domain: Domain,
        field: &Rc<Field>,
        name: &str,
    ) -> Result<Rc<Geo>> {
        let present =
            geo.domain_size(domain) != 0 && (geo.curves.is_none() || domain == Domain::Point);
        if !present && geo.components.is_empty() {
            return Ok(geo.clone());
        }
        let mut output = self.copy(geo)?;
        if present {
            let data =
                FieldEval::shared(geo, domain, self.remaining, &mut self.normals).eval(field)?;
            charge(self.remaining, data.len())?;
            output.set_attr(name, domain, Rc::unwrap_or_clone(data), Storage::Array);
        }
        for (input, output) in geo.components.iter().zip(&mut output.components) {
            *output = self.capture_component_field(input, domain, field, name)?;
        }
        Ok(Rc::new(output))
    }

    pub(super) fn separate_components(
        &mut self,
        frame: &Rc<Frame>,
        index: usize,
        out: &Socket,
    ) -> Result<Value> {
        let Some(geo) = self.geo(frame, index, &["Geometry"])? else {
            return Ok(Value::Geo(None));
        };
        let value = match out.identifier.as_str() {
            "Mesh" => select_component(&geo, Component::Mesh, self.remaining)?,
            "Curve" | "Curves" => select_component(&geo, Component::Curves, self.remaining)?,
            "Point Cloud" | "PointCloud" => {
                select_component(&geo, Component::Points, self.remaining)?
            }
            "Instances" => {
                if geo.instances.is_some() && !has_component(&geo) && geo.components.is_empty() {
                    Some(geo)
                } else {
                    geo.instances.as_ref().map(|i| {
                        Rc::new(Geo {
                            instances: Some(i.clone()),
                            complete: true,
                            ..Geo::default()
                        })
                    })
                }
            }
            "Volume" => select_component(&geo, Component::Volume, self.remaining)?,
            "Grease Pencil" => select_component(&geo, Component::Layers, self.remaining)?,
            other => bail!("unsupported Separate Components output {other}"),
        };
        Ok(Value::Geo(value))
    }

    pub(super) fn set_positions(
        &mut self,
        geo: &Rc<Geo>,
        selection: &Rc<Field>,
        position: &Rc<Field>,
        offset: &Rc<Field>,
    ) -> Result<Rc<Geo>> {
        if matches!(&**selection,Field::Const(Scalar::Bool(false))) ||
            matches!(&**position,Field::Position) && matches!(&**offset,Field::Const(Scalar::Vector(v)) if *v == [0.;3])
        {
            return Ok(geo.clone());
        }
        let mut result = None;
        if !geo.positions.is_empty() {
            let direct_position = matches!(&**position,Field::Position);
            let vector_constant = |field: &Field| match field { Field::Const(Scalar::Vector(v)) => Some(*v), _ => None };
            let p_const = vector_constant(position);
            let o_const = vector_constant(offset);
            let mut eval = FieldEval::shared(geo, Domain::Point, self.remaining, &mut self.normals);
            let selected_data = if matches!(&**selection,Field::Const(Scalar::Bool(true))) { None } else { Some(eval.eval(selection)?) };
            let selected = selected_data.as_deref().map(bools).transpose()?;
            if selected.is_none_or(|mask| mask.contains(&true)) {
                let p_data = if direct_position || p_const.is_some() { None } else { Some(eval.eval(position)?) };
                let o_data = if o_const.is_some() { None } else { Some(eval.eval(offset)?) };
                drop(eval);
                let p = if direct_position { Some(geo.positions.as_slice()) } else { p_data.as_deref().map(vectors).transpose()? };
                let o = o_data.as_deref().map(vectors).transpose()?;
                charge(self.remaining, geo.size())?;
                let source = geo.positions.as_slice();
                let point = |i: usize| {
                    if selected.is_none_or(|mask| mask[i]) {
                        let base = p.map_or_else(|| p_const.unwrap_or_default(), |values| values[i]);
                        let delta = o.map_or_else(|| o_const.unwrap_or_default(), |values| values[i]);
                        mesh_nodes::add(base, delta)
                    } else {
                        source[i]
                    }
                };
                let valid = |p: &[f32; 3]| p.iter().all(|v| v.is_finite());
                let (positions, finite) = if source.len() >= 65_536 {
                    use rayon::prelude::*;
                    let positions: Vec<_> = (0..source.len()).into_par_iter().with_min_len(4096).map(point).collect();
                    let finite = positions.par_iter().with_min_len(4096).all(valid);
                    (positions, finite)
                } else {
                    let positions: Vec<_> = (0..source.len()).map(point).collect();
                    let finite = positions.iter().all(valid);
                    (positions, finite)
                };
                ensure!(finite, "non-finite position");
                let dst = result.insert(geo.with_positions(positions));
                for attr in &mut dst.attrs {
                    if matches!(attr.name.as_str(),"handle_left"|"handle_right")
                        && let Data::Vector(points) = &mut attr.data
                    {
                        for (i,point) in points.iter_mut().enumerate() {
                            if selected.is_none_or(|mask| mask[i]) {
                                *point = (Vec3::from_array(*point) + Vec3::from_array(dst.positions[i])
                                    - Vec3::from_array(geo.positions[i])).to_array();
                            }
                        }
                    }
                }
            }
        }
        for (i,input) in geo.components.iter().enumerate() {
            let updated = self.set_positions(input,selection,position,offset)?;
            if !Rc::ptr_eq(input,&updated) {
                let dst = match &mut result { Some(dst) => dst, None => result.insert(self.copy(geo)?) };
                dst.components[i] = updated;
            }
        }
        if let Some(instances) = &geo.instances {
            let points = Rc::new(simzone_realize::instance_proxy(instances));
            let updated = self.set_positions(&points,selection,position,offset)?;
            if !Rc::ptr_eq(&points,&updated) {
                let dst = match &mut result { Some(dst) => dst, None => result.insert(self.copy(geo)?) };
                for (matrix,point) in dst.instances.as_mut().expect("source instances").transforms.iter_mut().zip(&updated.positions) {
                    matrix.w_axis = Vec3::from_array(*point).extend(1.0);
                }
            }
        }
        Ok(result.map_or_else(|| geo.clone(),Rc::new))
    }
}
