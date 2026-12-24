use super::{simzone_components::{Component, select_component}, simzone_splines::spline_range, *};
use ba_blend::mesh::{CustomNormals, MeshDomain};
use glam::{Mat3, Vec2};

struct Surface<'a> {
    mesh: &'a BlendMesh,
    uv: &'a [[f32;2]],
    triangles: Vec<[usize;3]>,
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
        Ok(Self { mesh, uv, triangles, normals })
    }

    fn find(&self, uv: Vec2) -> Option<([usize;3],Vec3)> {
        for &tri in &self.triangles {
            let [a,b,c] = tri.map(|i| Vec2::from_array(self.uv[i]));
            let (x,y,p) = (b-a,c-a,uv-a);
            let det = x.perp_dot(y);
            if det.abs() <= f32::EPSILON { continue; }
            let b = p.perp_dot(y)/det;
            let c = x.perp_dot(p)/det;
            let weights = Vec3::new(1.0-b-c,b,c);
            if weights.min_element() >= -1e-5 { return Some((tri,weights)); }
        }
        None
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
        charge(budget, old.triangles.len() + new.triangles.len())?;
        let coord = Vec2::new(u,v);
        let (Some((old_tri,old_weights)),Some((new_tri,new_weights))) = (old.find(coord),new.find(coord)) else { continue; };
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
        ensure!(rest.corner_verts == current.corner_verts && rest.face_offsets == current.face_offsets,
            "curve attachment with topology-changing surfaces requires rest positions");
        let owner_obj = context.objects.iter().find(|o| o.old==self.self_object).context("missing curve attachment object")?;
        let owner_world = context.worlds.get(&self.self_object).copied().unwrap_or_else(|| Mat4::from_cols_array_2d(&owner_obj.matrix_world));
        let surface_world = context.worlds.get(&surface).copied().unwrap_or_else(|| Mat4::from_cols_array_2d(&surface_obj.matrix_world));
        let mut result = self.copy(&curves)?;
        deform(&mut result,&rest,&current,&rest.positions,[&rest_map.values,&current_map.values],owner_world.inverse()*surface_world,self.remaining)?;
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
