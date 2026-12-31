use super::{mesh_nodes::Attr,simzone_components::{Component, select_component}, simzone_splines::spline_range, *};
use ba_blend::mesh::{CustomNormals, MeshDomain};
use glam::{Mat3, Vec2};
use parry3d::{bounding_volume::Aabb,math::Vector as BvhVector,partitioning::{Bvh,BvhBuildStrategy}};

pub(in crate::blend_bridge::eval) const EDIT_BASIS:[&str;3]=[
    ".ba_curve_edit_basis_x",".ba_curve_edit_basis_y",".ba_curve_edit_basis_z",
];

pub(in crate::blend_bridge::eval) fn read_controls(
    data: ba_blend::Value<'_>, budget: &mut usize,
) -> Result<Geo> {
    let Some(raw) = ba_blend::strands::control_geometry(data,*budget)? else {
        return Ok(Geo { complete:true,..Geo::default() });
    };
    charge(budget,raw.positions.len()+raw.ends.len())?;
    let count = raw.ends.len();
    let mut cyclic = None;
    let mut attrs = Vec::new();
    for attr in raw.attributes {
        let domain = if attr.per_spline {Domain::Face} else {Domain::Point};
        let data = match attr.values {
            AttributeValues::Bool(v) if attr.name=="cyclic" && attr.per_spline => {
                charge(budget,v.len())?;
                cyclic = Some(v);
                continue;
            }
            AttributeValues::Bool(v) => Data::Bool(v),
            AttributeValues::Int(v) => Data::Int(v),
            AttributeValues::Float(v) => Data::Float(v),
            AttributeValues::Vector(v) => Data::Vector(v),
        };
        charge(budget,data.len())?;
        attrs.push(Attr { name:attr.name,domain,data,storage:if attr.single {Storage::Single} else {Storage::Array} });
    }
    let materials = data.pointers("mat").take(data.int("totcol").clamp(0,32767) as usize).collect();
    let mut layout=mesh_nodes::CurveLayout {ends:raw.ends,cyclic:cyclic.unwrap_or_else(||vec![false;count]),..Default::default()};
    super::simzone_layers::read_custom_knots(data,&mut layout,budget)?;
    Ok(Geo {
        positions:raw.positions,attrs,materials,complete:raw.complete,
        curves:Some(layout),
        ..Geo::default()
    })
}

pub(in crate::blend_bridge::eval) fn has_curves(geo: &Geo) -> bool {
    geo.curves.is_some() || geo.instances.as_ref().is_some_and(|i|
        i.references.iter().flatten().any(|g|has_curves(g)))
}

pub(in crate::blend_bridge::eval) fn render_output(
    geo: &Geo, source: &BlendMesh, budget: &mut usize,
) -> Result<(BlendMesh,Option<super::super::super::surface::shader_hair::EvaluatedHair>)> {
    use super::super::super::surface::shader_hair;
    let geometry;
    let geo = if let Some(instances) = &geo.instances {
        let realized = super::super::gn_instances::realize_instances(instances,budget)?;
        geometry = if geo.curves.is_some() {
            charge(budget,geo.size())?;
            let mut direct = geo.clone();
            direct.instances = None;
            direct.components.clear();
            Geo::join(&[&direct,&realized],budget)?
        } else { realized };
        &geometry
    } else { geo };
    ensure!(geo.curves.is_some() && !geo.cloud && geo.layers.is_none(),
        "cannot render a mixed non-curve instance as strands");
    let layout = geo.curves.as_ref().unwrap();
    let material = geo.materials.first().copied();
    let count = geo.positions.len();
    let defaults;
    let radii = if let Some(attr) = geo.attr("radius") {
        ensure!(attr.domain == Domain::Point,"strand radius must be on points");
        floats(&attr.data)?
    } else {
        charge(budget,count)?;
        defaults = vec![0.01;count];
        &defaults
    };
    let lengths=|| layout.ends.iter().copied().scan(0,|start,end| {
        let range=*start..end;
        *start=end;
        Some(range)
    });
    let mut compact_ends=Vec::new();
    let mut compact_cyclic=Vec::new();
    let mut compact_points=Vec::new();
    let mut compact_radii=Vec::new();
    let compact=lengths().any(|r|r.len()<2);
    if compact {
        charge(budget,count+layout.ends.len())?;
        for (i,r) in lengths().enumerate().filter(|(_,r)|r.len()>=2) {
            compact_points.extend_from_slice(&geo.positions[r.clone()]);
            compact_radii.extend_from_slice(&radii[r]);
            compact_ends.push(compact_points.len());
            compact_cyclic.push(layout.cyclic[i]);
        }
    }
    let (positions,radii,ends,cyclic)=if compact {
        (&compact_points[..],&compact_radii[..],&compact_ends[..],&compact_cyclic[..])
    }else{(&geo.positions[..],radii,&layout.ends[..],&layout.cyclic[..])};
    let Some(mut proxy) = ba_blend::strands::control_proxy(positions,radii,ends,cyclic,*budget)?
    else { return Ok((BlendMesh {old:source.old,name:source.name.clone(),..BlendMesh::default()},None)); };
    charge(budget,proxy.corner_verts.len())?;
    let keys = shader_hair::encode_keys(&proxy,positions.len(),ends.len(),ends.iter().copied(),
        positions.iter().flatten().copied(),radii.iter().copied())?;
    charge(budget,keys.len().div_ceil(12))?;
    let mut attributes = Vec::new();
    for attr in &geo.attrs {
        if attr.name.starts_with('.') && !attr.name.starts_with(".ba_f2.")
            || matches!(attr.name.as_str(),"position"|"radius"|"cyclic"|"curve_type"|"resolution")
            || !matches!(attr.domain,Domain::Face|Domain::Point) { continue; }
        let name = attr.name.strip_prefix(".ba_f2.").unwrap_or(&attr.name);
        let (width, mut values):(_,Vec<f32>) = match &attr.data {
            Data::Bool(v) => (1,v.iter().map(|&b|f32::from(u8::from(b))).collect()),
            Data::Int(v) => (1,v.iter().map(|&i|i as f32).collect()),
            Data::Float(v) => (1,v.clone()),
            Data::Vector(v) if name=="surface_uv_coordinate" || attr.name.starts_with(".ba_f2.") =>
                (2,v.iter().flat_map(|&[x,y,_]|[x,y]).collect()),
            Data::Vector(v) => (3,v.iter().flatten().copied().collect()),
            Data::Matrix(_) => continue, // Matrices are not shader strand attributes.
        };
        charge(budget,attr.data.len())?;
        if compact {
            let mut dest=0;
            for (i,r) in lengths().enumerate().filter(|(_,r)|r.len()>=2) {
                let range=if attr.domain==Domain::Face {i..i+1}else{r};
                let n=range.len()*width;
                values.copy_within(range.start*width..range.end*width,dest);
                dest+=n;
            }
            values.truncate(dest);
        }
        attributes.push(ba_blend::strands::StrandAttribute {
            name:name.into(),per_strand:attr.domain==Domain::Face,width:width as u8,values,
        });
    }
    proxy.old = source.old;
    proxy.name = source.name.clone();
    Ok((proxy,Some(shader_hair::EvaluatedHair {keys,attributes,points:positions.len(),strands:ends.len(),material})))
}

struct Surface<'a> {
    mesh: &'a BlendMesh,
    uv: &'a [[f32;2]],
    triangles: Vec<[usize;3]>,
    bounds: Bvh,
    margin: Vec2,
    normals: Vec<[f32;3]>,
}

impl<'a> Surface<'a> {
    fn new(mesh: &'a BlendMesh, uv: &'a [[f32;2]], budget: &mut usize) -> Result<Self> {
        ensure!(uv.len() == mesh.corner_verts.len(), "curve attachment needs corner UVs");
        charge(budget, mesh.corner_verts.len().saturating_mul(2))?;
        let mut triangles = Vec::new();
        let mut local = Vec::new();
        for face in mesh.face_offsets.windows(2) {
            let start = face[0] as usize;
            crate::triangulate::triangles(face[1] as usize - start, |i| mesh.positions[mesh.corner_verts[start+i] as usize], &mut local)?;
            triangles.extend(local.iter().map(|tri| tri.map(|i| start+i)));
        }
        let normals = match &mesh.custom_normals {
            Some(CustomNormals::Float(MeshDomain::Corner, v)) => v.clone(),
            Some(CustomNormals::Float(MeshDomain::Point, v)) => mesh.corner_verts.iter().map(|&vert| v[vert as usize]).collect(),
            Some(CustomNormals::Float(MeshDomain::Face, v)) => mesh.face_offsets.windows(2).enumerate()
                .flat_map(|(i,off)| std::iter::repeat_n(v[i],(off[1]-off[0]) as usize)).collect(),
            _ => mesh.auto_corner_normals()?,
        };
        let mut margin = Vec2::ZERO;
        let leaves: Vec<_> = triangles.iter().map(|&tri| {
            let [a,b,c] = tri.map(|i| Vec2::from_array(uv[i]));
            let lo = a.min(b).min(c);
            let hi = a.max(b).max(c);
            margin = margin.max((hi-lo)*3e-5);
            Aabb::new(BvhVector::new(lo.x,lo.y,0.0),BvhVector::new(hi.x,hi.y,1.0))
        }).collect();
        let bounds = Bvh::from_leaves(BvhBuildStrategy::Binned, &leaves);
        Ok(Self { mesh,uv,triangles,bounds,margin,normals })
    }

    fn find(&self, uv: Vec2, budget: &mut usize) -> Result<Option<([usize;3],Vec3)>> {
        let (lo,hi) = (uv-self.margin,uv+self.margin);
        let bounds = Aabb::new(BvhVector::new(lo.x,lo.y,0.0),BvhVector::new(hi.x,hi.y,1.0));
        let mut best: Option<(f32,u32,Vec3)> = None;
        let mut inside = false;
        for i in self.bounds.intersect_aabb(&bounds) {
            charge(budget,1)?;
            let tri = self.triangles[i as usize];
            let [a,b,c] = tri.map(|i| Vec2::from_array(self.uv[i]));
            let (x,y,p) = (b-a,c-a,uv-a);
            let det = x.perp_dot(y);
            if det == 0.0 { continue; }
            let b = p.perp_dot(y)/det;
            let c = x.perp_dot(p)/det;
            let weights = Vec3::new(1.0-b-c,b,c);
            let distance = (-weights).max(weights-Vec3::ONE).max_element();
            if !distance.is_finite() || distance >= 1e-5 { continue; }
            if distance < -1e-5 && det.abs()*0.5 > 1e-5 {
                if inside { return Ok(None); }
                inside = true;
            }
            if best.is_none_or(|(d,j,_)| distance < d || distance == d && i < j) {
                best = Some((distance,i,weights));
            }
        }
        Ok(best.map(|(_,i,w)| (self.triangles[i as usize],w.clamp(Vec3::ZERO,Vec3::ONE))))
    }

    fn position(&self, tri: [usize;3], weights: Vec3) -> Vec3 {
        let [a,b,c] = tri.map(|i| Vec3::from_array(self.mesh.positions[self.mesh.corner_verts[i] as usize]));
        a*weights.x + b*weights.y + c*weights.z
    }

    fn frame(&self, tri: [usize;3], w: Vec3, direction: Vec3) -> Option<Mat3> {
        let [a,b,c] = tri.map(|i| Vec3::from_array(self.normals[i]));
        let n = (a*w.x+b*w.y+c*w.z).try_normalize()?;
        let t = n.cross(direction).try_normalize()?;
        Some(Mat3::from_cols(t,n.cross(t),n))
    }
}

pub(super) fn deform(curves: &mut Geo, rest: &BlendMesh, deformed: &BlendMesh, rest_coords: &[[f32;3]], uv: [&[[f32;2]];2], surface_to_curves: Mat4, budget: &mut usize) -> Result<()> {
    let Some(layout) = &curves.curves else { return Ok(()); };
    let Some(coords) = curves.attr("surface_uv_coordinate") else { return Ok(()); };
    ensure!(coords.domain == Domain::Face, "curve attachments must be on the spline domain");
    let coords = vectors(&coords.data)?.to_vec();
    ensure!(rest_coords.len() == deformed.positions.len(), "surface rest position count");
    let old = Surface::new(rest,uv[0],budget)?;
    let new = Surface::new(deformed,uv[1],budget)?;
    let curves_to_surface = surface_to_curves.inverse();
    ensure!(curves_to_surface.is_finite(), "singular curve surface transform");
    for (i, &[u,v,_]) in coords.iter().enumerate() {
        charge(budget,1)?;
        let coord = Vec2::new(u,v);
        let (Some((old_tri,old_weights)),Some((new_tri,new_weights))) = (old.find(coord,budget)?,new.find(coord,budget)?) else { continue; };
        let [a,b,_] = new_tri.map(|corner| new.mesh.corner_verts[corner] as usize);
        let old_direction = Vec3::from_array(rest_coords[b])-Vec3::from_array(rest_coords[a]);
        let new_direction = Vec3::from_array(deformed.positions[b])-Vec3::from_array(deformed.positions[a]);
        let (Some(old_basis),Some(new_basis)) = (old.frame(old_tri,old_weights,old_direction),new.frame(new_tri,new_weights,new_direction)) else { continue; };
        let matrix = surface_to_curves * Mat4::from_translation(new.position(new_tri,new_weights))
            * Mat4::from_mat3(new_basis*old_basis.transpose()) * Mat4::from_translation(-old.position(old_tri,old_weights)) * curves_to_surface;
        let range = spline_range(layout,i);
        for p in &mut curves.positions[range.clone()] { *p = matrix.transform_point3(Vec3::from_array(*p)).to_array(); }
        for attr in &mut curves.attrs {
            if let Data::Vector(values) = &mut attr.data {
                if matches!(attr.name.as_str(),"handle_left"|"handle_right") {
                    for p in &mut values[range.clone()] { *p = matrix.transform_point3(Vec3::from_array(*p)).to_array(); }
                } else if EDIT_BASIS.contains(&attr.name.as_str()) {
                    for v in &mut values[range.clone()] { *v=matrix.transform_vector3(Vec3::from_array(*v)).to_array(); }
                } else if attr.name == "custom_normal" {
                    for n in &mut values[range.clone()] { *n = matrix.transform_vector3(Vec3::from_array(*n)).normalize_or_zero().to_array(); }
                }
            }
        }
    }
    Ok(())
}

impl Interp<'_, '_> {
    pub(super) fn deform_surface_curves(&mut self, frame: &Rc<Frame>, index: usize) -> Result<Value> {
        let Some(geometry) = self.geo(frame,index,&["Curves"])? else { return Ok(Value::Geo(None)); };
        let keep = || Ok(Value::Geo(Some(geometry.clone())));
        let Some(owner) = self.file.get(self.self_object) else { return keep(); };
        let Some(data) = owner.follow("data").filter(|d| d.ty() == "Curves") else { return keep(); };
        let surface = data.ptr("surface");
        let map = data.data("surface_uv_map")
            .and_then(|bytes| std::str::from_utf8(bytes.split(|&b| b==0).next()?).ok())
            .unwrap_or("");
        if surface == 0 || map.is_empty() { return keep(); }
        let Some(curves) = select_component(&geometry,Component::Curves,self.remaining)? else { return keep(); };
        let Some(context) = self.context else { return keep(); };
        let surface_obj = context.objects.iter().find(|o| o.old==surface).context("missing curve attachment surface")?;
        let rest = self.file.mesh(surface_obj.data)?;
        let current = super::super::target_mesh(self.file,surface,self.remaining,context)?;
        let rest_map = rest.uv_map(map).context("curve attachment UV missing from original surface")?;
        let current_map = current.uv_map(map).context("curve attachment UV missing from evaluated surface")?;
        let stored_rest;
        let rest_positions: &[[f32; 3]] = if let Some(attr) = current.colors.iter().find(|a|
            a.name == ".ba_pv.rest_position" && a.domain == MeshDomain::Point)
        {
            stored_rest = attr.values.iter().map(|&[x,y,z,_]|[x,y,z]).collect::<Vec<_>>();
            &stored_rest
        } else if rest.corner_verts == current.corner_verts && rest.face_offsets == current.face_offsets
            && rest.positions.len() == current.positions.len()
            && self.file.get(surface).is_some_and(|object| object.int("modifier_flag") & 1 != 0)
        {
            rest.positions.as_slice()
        } else {
            return keep();
        };
        let owner_obj = context.objects.iter().find(|o| o.old==self.self_object).context("missing curve attachment object")?;
        let owner_world = context.worlds.get(&self.self_object).copied().unwrap_or_else(|| Mat4::from_cols_array_2d(&owner_obj.matrix_world));
        let surface_world = context.worlds.get(&surface).copied().unwrap_or_else(|| Mat4::from_cols_array_2d(&surface_obj.matrix_world));
        let mut result = self.copy(&curves)?;
        deform(&mut result,&rest,&current,rest_positions,[&rest_map.values,&current_map.values],owner_world.inverse()*surface_world,self.remaining)?;
        if Rc::ptr_eq(&curves,&geometry) { return Ok(Value::Geo(Some(Rc::new(result)))); }
        let mut out = self.copy(&geometry)?;
        if geometry.curves.is_some() {
            result.components = std::mem::take(&mut out.components);
            result.instances = out.instances;
            return Ok(Value::Geo(Some(Rc::new(result))));
        }
        let slot = out.components.iter_mut().find(|c| c.curves.is_some()).context("missing curve component")?;
        *slot = Rc::new(result);
        Ok(Value::Geo(Some(Rc::new(out))))
    }
}
