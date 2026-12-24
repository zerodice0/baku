//! Flatten selected instance branches just as far as requested. Attribute
//! fallbacks retain row references until each output component is assembled.
use super::*;
use mesh_nodes::{Attr, Instances};
use simzone_components as components;
use std::collections::BTreeMap;

struct Entry<'a> {
    reference: Option<Rc<Geo>>,
    transform: Mat4,
    chain: Vec<(&'a [Attr], usize)>,
    id: u32,
}

type Rows<'a> = [Vec<Entry<'a>>; 7];

fn write_element(data: &mut Data, at: usize, value: &Data, from: usize) {
    match (data, value) {
        (Data::Bool(a), Data::Bool(b)) => a[at] = b[from],
        (Data::Int(a), Data::Int(b)) => a[at] = b[from],
        (Data::Float(a), Data::Float(b)) => a[at] = b[from],
        (Data::Vector(a), Data::Vector(b)) => a[at] = b[from],
        _ => unreachable!("attribute was converted to the target type"),
    }
}

fn materialize(
    rows: Vec<Entry<'_>>,
    keep_ids: bool,
    budget: &mut usize,
) -> Result<(Instances, Vec<u32>)> {
    let mut names = BTreeMap::new();
    for row in &rows {
        for &(attrs, _) in &row.chain {
            for a in attrs {
                if matches!(
                    a.name.as_str(),
                    "instance_transform" | ".reference_index" | "position"
                ) || (!keep_ids && a.name == "id")
                {
                    continue;
                }
                let kind = a.data.kind();
                names
                    .entry(a.name.as_str())
                    .and_modify(|k: &mut Kind| *k = (*k).max(kind))
                    .or_insert(kind);
            }
        }
    }
    let mut attrs = Vec::new();
    for (name, kind) in names {
        charge(budget, rows.len())?;
        let mut data = Data::zeros(kind, rows.len());
        for (i, row) in rows.iter().enumerate() {
            let value = row.chain.iter().rev().find_map(|(attrs, i)| {
                attrs.iter().find(|a| a.name == name).map(|a| (&a.data, *i))
            });
            if let Some((v, j)) = value {
                if v.kind() == kind {
                    write_element(&mut data, i, v, j);
                } else {
                    write_element(&mut data, i, &v.gather(&[j]).convert(kind), 0);
                }
            }
        }
        attrs.push(Attr {
            name: name.to_owned(),
            domain: Domain::Point,
            data,
            storage: Storage::Array,
        });
    }
    let mut handles = Vec::with_capacity(rows.len());
    let mut transforms = Vec::with_capacity(rows.len());
    let mut ids = Vec::with_capacity(rows.len());
    let mut references = Vec::new();
    let mut keys = HashMap::new();
    for row in rows {
        let key = row.reference.as_ref().map_or(std::ptr::null(), Rc::as_ptr);
        let handle = *keys.entry(key).or_insert_with(|| {
            let i = references.len() as i32;
            references.push(row.reference);
            i
        });
        handles.push(handle);
        transforms.push(row.transform);
        ids.push(row.id);
    }
    Ok((
        Instances {
            handles,
            references,
            transforms,
            attrs,
        },
        ids,
    ))
}

fn scatter<'a>(
    source: &'a Instances,
    index: usize,
    transform: Mat4,
    parent_id: u32,
    depth: usize,
    ancestry: &mut Vec<(&'a [Attr], usize)>,
    out: &mut Rows<'a>,
    cache: &mut HashMap<*const Geo, Rc<Geo>>,
    budget: &mut usize,
) -> Result<()> {
    ensure!(ancestry.len() < 64, "realize instance nesting limit");
    let Some(reference) = source.references.get(source.handles[index] as usize) else {
        return Ok(());
    };
    let transform = transform * source.transforms[index];
    let local_id = source
        .attrs
        .iter()
        .find_map(|a| match &a.data {
            Data::Int(v) if a.name == "id" => v.get(index).copied(),
            _ => None,
        })
        .unwrap_or(index as i32) as u32;
    let id = super::super::node_noise::hash2(parent_id, local_id);
    ancestry.push((&source.attrs, index));
    let mut add = |kind: usize, reference: Option<Rc<Geo>>, budget: &mut usize| -> Result<()> {
        charge(budget, ancestry.len().max(1))?;
        out[kind].push(Entry {
            reference,
            transform,
            id,
            chain: ancestry.clone(),
        });
        Ok(())
    };
    if depth == 0 {
        add(
            if ancestry.len() == 1 { 5 } else { 6 },
            reference.clone(),
            budget,
        )?;
    } else if let Some(geo) = reference {
        if components::has_component(geo) {
            let key = Rc::as_ptr(geo);
            let part = if let Some(g) = cache.get(&key) {
                g.clone()
            } else {
                let part = components::select_component(geo, components::kind(geo), budget)?
                    .expect("real component");
                cache.insert(key, part.clone());
                part
            };
            add(components::kind(geo) as usize, Some(part), budget)?;
        }
        for g in &geo.components {
            add(components::kind(g) as usize, Some(g.clone()), budget)?;
        }
        if let Some(child) = &geo.instances {
            for i in 0..child.handles.len() {
                scatter(
                    child,
                    i,
                    transform,
                    id,
                    depth - 1,
                    ancestry,
                    out,
                    cache,
                    budget,
                )?;
            }
        }
    }
    ancestry.pop();
    Ok(())
}

fn realize(
    input: &Rc<Geo>,
    depth_at: impl Fn(usize) -> i32,
    budget: &mut usize,
) -> Result<Option<Rc<Geo>>> {
    let source = input.instances.as_ref().expect("instance geometry");
    if !(0..source.handles.len()).any(|i| depth_at(i) > 0) {
        return Ok(Some(input.clone()));
    }
    let mut buckets: Rows = std::array::from_fn(|_| Vec::new());
    let mut stack = Vec::new();
    let mut cache = HashMap::new();
    let mut parts = Vec::new();
    let mut insert_root = |part: Rc<Geo>| {
        let kind = components::kind(&part) as usize;
        if kind < 3 {
            buckets[kind].push(Entry {
                reference: Some(part),
                transform: Mat4::IDENTITY,
                id: 0,
                chain: Vec::new(),
            });
        } else {
            parts.push(part);
        }
    };
    if components::has_component(input) {
        insert_root(
            components::select_component(input, components::kind(input), budget)?
                .expect("real component"),
        );
    }
    input.components.iter().cloned().for_each(insert_root);
    for i in 0..source.handles.len() {
        scatter(
            source,
            i,
            Mat4::IDENTITY,
            0,
            depth_at(i).max(0) as usize,
            &mut stack,
            &mut buckets,
            &mut cache,
            budget,
        )?;
    }
    let [
        meshes,
        curves,
        clouds,
        volumes,
        layers,
        mut residual,
        peeled,
    ] = buckets;
    residual.extend(peeled);
    for rows in [meshes, curves, clouds] {
        if rows.is_empty() {
            continue;
        }
        let (instances, ids) = materialize(rows, true, budget)?;
        let g = super::super::gn_instances::realize_with_ids(&instances, budget, Some(&ids))?;
        parts.push(Rc::new(g));
    }
    if !parts.iter().any(|g| g.volume.is_some())
        && let Some(volume) = volumes.into_iter().next().and_then(|row| row.reference)
    {
        // Blender's Realize Instances keeps the first volume as an opaque component.
        parts.push(volume);
    }
    if !layers.is_empty() {
        let (instances, _) = materialize(layers, false, budget)?;
        for (i, &handle) in instances.handles.iter().enumerate() {
            if let Some(g) = &instances.references[handle as usize] {
                let mut g = components::transform_geometry(g, instances.transforms[i], budget)?;
                let target = Rc::make_mut(g.layers.as_mut().expect("Grease Pencil component"));
                for attr in &instances.attrs {
                    if !target.attrs.iter().any(|a| a.name == attr.name) {
                        target.set(
                            &attr.name,
                            attr.data.gather(&vec![i; target.rows.len()]),
                            Storage::Single,
                        );
                    }
                }
                parts.push(Rc::new(g));
            }
        }
    }
    if !residual.is_empty() {
        // A realized residual component does not transfer the `id` layer.
        // References keep their separate attributes when used by another node.
        let (instances, _) = materialize(residual, false, budget)?;
        parts.push(Rc::new(Geo {
            instances: Some(instances),
            complete: true,
            ..Geo::default()
        }));
    }
    components::join_parts(&parts, budget)
}

pub(super) fn instance_proxy(instances: &Instances) -> Geo {
    Geo {
        positions: instances
            .transforms
            .iter()
            .map(|m| m.w_axis.truncate().to_array())
            .collect(),
        attrs: instances.attrs.clone(),
        complete: true,
        instance_proxy: true,
        ..Geo::default()
    }
}

impl Interp<'_, '_> {
    pub(super) fn realize_node(&mut self, frame: &Rc<Frame>, index: usize) -> Result<Value> {
        let Some(geo) = self.geo(frame, index, &["Geometry"])? else {
            return Ok(Value::Geo(None));
        };
        let Some(instances) = &geo.instances else {
            return Ok(Value::Geo(Some(geo)));
        };
        let selection = self.field(frame, index, &["Selection"])?;
        let all = self.bool_input(frame, index, "Realize All")?;
        let depth = if all {
            Rc::new(Field::Const(Scalar::Int(i32::MAX)))
        } else {
            self.field(frame, index, &["Depth"])?
        };
        let preserve = self.bool_input(frame, index, "Preserve Normals")?;
        ensure!(!preserve, "unsupported preserve normals");
        let count = instances.handles.len();
        if self.is_const(&selection) && self.is_const(&depth) {
            let (Scalar::Bool(selection), Scalar::Int(depth)) =
                (self.constant(&selection)?, self.constant(&depth)?)
            else {
                bail!("invalid realize fields");
            };
            if !selection || depth <= 0 {
                return Ok(Value::Geo(Some(geo)));
            }
            if !components::has_component(&geo) && geo.components.is_empty() {
                let mut kind = None;
                let simple = instances.handles.iter().all(|&handle| {
                    let Some(part) = instances
                        .references
                        .get(handle as usize)
                        .and_then(Option::as_ref)
                    else {
                        return true;
                    };
                    part.instances.is_none()
                        && part.components.is_empty()
                        && part.volume.is_none()
                        && part.layers.is_none()
                        && *kind.get_or_insert(components::kind(part)) == components::kind(part)
                });
                if simple {
                    let mesh =
                        super::super::gn_instances::realize_instances(instances, self.remaining)?;
                    return Ok(Value::Geo(Some(Rc::new(mesh))));
                }
            }
            return Ok(Value::Geo(realize(&geo, |_| depth, self.remaining)?));
        }
        charge(self.remaining, count)?;
        let proxy = Rc::new(instance_proxy(instances));
        let mut eval = FieldEval::shared(&proxy, Domain::Point, self.remaining, &mut self.normals);
        let selected = eval.bools(&selection)?;
        let depth = eval.eval(&depth)?;
        let Data::Int(depth) = &*depth else {
            bail!("invalid realization depth field");
        };
        drop(eval);
        Ok(Value::Geo(realize(
            &geo,
            |i| if selected[i] { depth[i] } else { 0 },
            self.remaining,
        )?))
    }
}
