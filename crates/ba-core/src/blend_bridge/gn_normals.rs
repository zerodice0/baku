use super::{simzone_components::{Component, kind}, *};
use ba_blend::mesh::{CustomNormals, MeshDomain};

fn normal_topology(geo: &Geo) -> BlendMesh {
    let sharp = |name| geo.attr(name).and_then(|a| match &a.data {
        Data::Bool(v) => Some(v.clone()),
        _ => None,
    }).unwrap_or_default();
    BlendMesh {
        positions: geo.positions.clone().into(),
        edges: geo.edges.to_vec().into(),
        corner_verts: geo.corner_verts.to_vec().into(),
        corner_edges: geo.corner_edges.to_vec().into(),
        face_offsets: geo.face_offsets.to_vec().into(),
        sharp_edge: sharp("sharp_edge").into(), sharp_face: sharp("sharp_face").into(),
        ..BlendMesh::default()
    }
}

pub(in crate::blend_bridge::eval) fn custom_values(geo: &Geo, domain: Domain) -> Result<Vec<[f32; 3]>> {
    let attr = geo.attr("custom_normal").context("custom-normal layer is missing its values")?;
    if domain == attr.domain && let Data::Vector(v) = &attr.data {
        return Ok(v.clone());
    }
    let custom = match &attr.data {
        Data::Vector(values) => {
            let native = match attr.domain {
                Domain::Point => MeshDomain::Point, Domain::Face => MeshDomain::Face,
                Domain::Corner => MeshDomain::Corner, _ => bail!("invalid custom-normal domain"),
            };
            if domain == Domain::Point {
                return Ok(ba_blend::mesh::vertex_normals(&geo.positions, &geo.corner_verts,
                    &geo.face_offsets, Some(&CustomNormals::Float(native, values.clone())))?);
            }
            let adapted = geo.adapt(&attr.data, attr.domain, domain)?;
            return Ok(vectors(&adapted)?.iter().copied().map(mesh_nodes::normalize).collect());
        }
        Data::Int(_) => {
            let mut mesh = normal_topology(geo);
            mesh.custom_normals = geo.custom_normal_layer();
            mesh.decode_corner_normals()?;
            match mesh.custom_normals.take() {
                Some(layer @ CustomNormals::Float(..)) => layer,
                _ => CustomNormals::Float(MeshDomain::Corner, mesh.auto_corner_normals()?),
            }
        }
        _ => bail!("invalid custom-normal layer"),
    };
    if matches!(domain, Domain::Corner | Domain::Face) {
        let CustomNormals::Float(_, values) = custom else { unreachable!("decoded corner normals") };
        if domain == Domain::Corner { return Ok(values); }
        let adapted = geo.adapt(&Data::Vector(values), Domain::Corner, Domain::Face)?;
        return Ok(vectors(&adapted)?.iter().copied().map(mesh_nodes::normalize).collect());
    }
    let points = ba_blend::mesh::vertex_normals(&geo.positions, &geo.corner_verts, &geo.face_offsets, Some(&custom))?;
    if domain == Domain::Point { return Ok(points); }
    let adapted = geo.adapt(&Data::Vector(points), Domain::Point, domain)?;
    Ok(vectors(&adapted)?.iter().copied().map(mesh_nodes::normalize).collect())
}

pub(in crate::blend_bridge::eval) fn auto_corners(geo: &Geo) -> Result<Vec<[f32; 3]>> {
    Ok(normal_topology(geo).auto_corner_normals()?)
}

enum NormalEdit {
    Sharpness { remove: bool, edge: Rc<Field>, face: Rc<Field> },
    Free { domain: Domain, field: Rc<Field> },
    Tangent { field: Rc<Field> },
}

impl Interp<'_, '_> {
    pub(super) fn set_mesh_normal(&mut self, frame: &Rc<Frame>, index: usize) -> Result<Value> {
        let Some(geo) = self.geo(frame,index,&["Mesh"])? else {return Ok(Value::Geo(None));};
        let node = &frame.tree.nodes[index];
        let edit = match node.custom1 {
            0 => NormalEdit::Sharpness {
                remove: self.bool_input(frame,index,"Remove Custom")?,
                edge: self.field(frame,index,&["Edge Sharpness"])?,
                face: self.field(frame,index,&["Face Sharpness"])?,
            },
            1 => NormalEdit::Free { domain: attribute_domain(node.custom2.into())?, field: self.field_or(frame,index,"Custom Normal", Field::Normal)? },
            2 => NormalEdit::Tangent { field: self.field_or(frame,index,"Custom Normal", Field::Normal)? },
            _ => bail!("unsupported Set Mesh Normal mode"),
        };
        Ok(Value::Geo(Some(self.edit_normals(&geo, &edit, &mut HashMap::new(), 0)?)))
    }

    fn edit_normals(&mut self, geo: &Rc<Geo>, edit: &NormalEdit, cache: &mut HashMap<*const Geo, Rc<Geo>>, depth: usize) -> Result<Rc<Geo>> {
        ensure!(depth < 64, "normal instance nesting limit");
        let key = Rc::as_ptr(geo);
        if let Some(result) = cache.get(&key) { return Ok(result.clone()); }
        let mut out = self.copy(geo)?;
        if kind(geo) == Component::Mesh && !geo.positions.is_empty() {
            let eval = |this: &mut Self, domain, field: &Rc<Field>| FieldEval::shared(geo, domain, this.remaining, &mut this.normals).eval(field);
            match edit {
                NormalEdit::Sharpness { remove, edge, face } => {
                    let edge = eval(self, Domain::Edge, edge)?;
                    let face = eval(self, Domain::Face, face)?;
                    for (name, domain, data) in [("sharp_edge",Domain::Edge,edge),("sharp_face",Domain::Face,face)] {
                        let values = bools(&data)?;
                        if !values.contains(&true) { out.attrs.retain(|a| a.name != name); }
                        else {
                            let storage = if values.iter().all(|&v| v) { Storage::Single } else { Storage::Array };
                            out.set_attr(name,domain,Data::Bool(values.to_vec()),storage);
                        }
                    }
                    if *remove { out.attrs.retain(|a| a.name != "custom_normal"); out.custom_normals = false; }
                }
                NormalEdit::Free { domain, field } => {
                    ensure!(*domain != Domain::Edge, "unsupported custom normal domain");
                    let value = eval(self,*domain,field)?;
                    out.set_attr("custom_normal",*domain,Data::Vector(vectors(&value)?.to_vec()),Storage::Array);
                    out.custom_normals = true;
                }
                NormalEdit::Tangent { field } => {
                    let value = eval(self,Domain::Corner,field)?;
                    charge(self.remaining, geo.size())?;
                    let (pairs, sharp) = normal_topology(geo).encode_corner_normals(vectors(&value)?, false)?;
                    out.set_attr("custom_normal",Domain::Corner,Data::Int(pairs.into_iter().map(|[a,b]|
                        i32::from(a as u16) | (i32::from(b as u16) << 16)).collect()),Storage::Array);
                    out.set_attr("sharp_edge", Domain::Edge, Data::Bool(sharp), Storage::Array);
                    out.custom_normals = true;
                }
            }
        }
        for (source, target) in geo.components.iter().zip(&mut out.components) { *target = self.edit_normals(source,edit,cache,depth+1)?; }
        if let Some(instances) = &mut out.instances {
            for reference in instances.references.iter_mut().flatten() { *reference = self.edit_normals(reference,edit,cache,depth+1)?; }
        }
        let out = Rc::new(out);
        cache.insert(key,out.clone());
        Ok(out)
    }
}
