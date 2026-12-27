use super::{view::{self, Projection}, *};
use ba_core::bmesh::EditSelection;
use glam::{Mat4, Quat, Vec2};
use std::collections::HashSet;

struct FaceSnap {
    layer: Handle,
    targets: HashSet<u64>,
    clip: view::ViewClip,
}

impl FaceSnap {
    fn read(e: &NativeEngine, t:&Targets, active: Handle, flags: i64) -> Rna<Self> {
        let layer=e.view_layer()?;
        let clip=view::ViewClip::read(e,t)?;
        let targets=e.value(layer)?.list("object_bases").filter_map(|base| {
            let object=base.follow("object")?;
            if object.old()==active.old()
                || flags&(1<<10)!=0 && base.int("flag")&(1<<2)==0
                || clip.local_view!=0 && base.int("local_view_bits")&clip.local_view==0
            { return None; }
            let include=if object.int("mode")==1 {flags&(1<<8)!=0} else {flags&(1<<9)!=0};
            include.then_some(object.old())
        }).collect();
        Ok(Self {layer,targets,clip})
    }

    fn project(
        &self,
        e: &NativeEngine,
        view: &Projection,
        mesh: &mut ba_core::bmesh::Mesh,
        world: Mat4,
        inverse: Mat4,
        vertices: impl Iterator<Item = usize>,
    ) -> Rna<()> {
        if self.targets.is_empty() { return Ok(()); }
        for i in vertices {
            let p = mesh.positions[i];
            let xy = view.screen(world.transform_point3(p));
            if !xy.is_finite() { continue; }
            let Some((origin,direction,distance))=self.clip.ray_segment(view,xy) else { continue; };
            let hit = e.scene_ray_cast_layer_filtered(
                self.layer, origin.to_array(),direction.to_array(),distance,
                |base| self.targets.contains(&base.old()),
            )?;
            if let Some(hit) = hit {
                let q = inverse.transform_point3(Vec3::from_array(hit.position));
                mesh.positions[i] = q;
                mesh.attrs.offset_untransformed_shape_keys(i, p - q);
            }
        }
        Ok(())
    }
}

pub(super) fn to_cursor(e: &mut NativeEngine, k: &Kw, t: &Targets) -> Rna<&'static str> {
    let Some(mouse) = view::mouse(t, false) else { return Ok("PASS_THROUGH"); };
    let projection = Projection::read(e, t)?;
    let rotate_source = flag(k, "rotate_source", true)?;
    let scene = e.value(t.scene(e)?)?;
    let snap = scene.follow("toolsettings").and_then(|s| {
        let flags = s.int("snap_flag");
        (flags & 1 != 0 && s.int("snap_mode") & ((1 << 5) | (1 << 10)) != 0).then_some(flags)
    });
    let active = t.active(e).ok_or_else(|| ShimError::missing("active edit mesh"))?;
    let snap = snap.map(|flags| FaceSnap::read(e,t,active,flags)).transpose()?;
    let mode = e.mesh_select_mode()?;
    let mut work = Vec::new();
    let mut center = Vec3::ZERO;
    let mut count = 0;
    for ob in edit_objects(e, t)? {
        let state = e.mesh_edit_selection(ob)?;
        if ob != active && state.domain_ids(0).next().is_none() { continue; }
        let mesh = e.bmesh_read(ob)?;
        let world = object_world_dmat4(e, ob)?.as_mat4();
        let inverse = world.inverse();
        if !inverse.is_finite() { return Err(ShimError::value("singular edit object transform")); }
        for v in state.domain_ids(0) {
            center += world.transform_point3(mesh.positions[v]);
            count += 1;
        }
        work.push((ob, mesh, state, world, inverse));
    }
    if count == 0 { center = view::cursor(e, t)?; } else { center /= count as f32; }
    let world_end = projection.at_depth(mouse, center);
    e.transaction(|e| {
        for (ob, mut mesh, state, world, inverse) in work {
            let end = inverse.transform_point3(world_end);
            let mut output = if count == 0 {
                let v = mesh.positions.len();
                mesh.positions.push(end);
                mesh.attrs.push_vert_default();
                [vec![v], Vec::new(), Vec::new()]
            } else {
                if state.domain_ids(0).next().is_none() { continue; }
                let pivot = inverse.transform_point3(center);
                let delta = end - pivot;
                let mut normal = Vec2::ZERO;
                let mut projected_edge = false;
                for i in state.domain_ids(1) {
                    let [a,b] = mesh.edges[i].map(|v| projection.screen(world.transform_point3(mesh.positions[v])));
                    if !a.is_finite() || !b.is_finite() { continue; }
                    projected_edge = true;
                    let edge = b - a;
                    let side = if edge.perp_dot(mouse - a) >= 0.0 { 1.0 } else { -1.0 };
                    normal += Vec2::new(-edge.y, edge.x) * side;
                }
                let n = inverse.transform_vector3(projection.normal);
                let eye_normal = inverse.transform_vector3(projection.view_vector(normal));
                let direction = n.cross(eye_normal.cross(n)).normalize_or_zero();
                let toward = delta.normalize_or_zero();
                let axis = direction.cross(toward).try_normalize().unwrap_or(Vec3::Z);
                let mut angle = if direction == Vec3::ZERO || toward == Vec3::ZERO { 0.0 }
                    else { direction.dot(toward).clamp(-1.0, 1.0).acos() };
                if direction.cross(toward).length_squared() == 0.0 { angle = 0.0; }
                if rotate_source {
                    angle *= 0.5;
                    let turn = Quat::from_axis_angle(axis, angle);
                    for v in state.domain_ids(0) {
                        let p = mesh.positions[v];
                        let q = pivot + turn * (p - pivot);
                        mesh.positions[v] = q;
                        mesh.attrs.offset_untransformed_shape_keys(v, p - q);
                    }
                    if projected_edge && let Some(snap) = &snap {
                        snap.project(e, &projection, &mut mesh, world, inverse, state.domain_ids(0))?;
                    }
                }
                let [mut verts, mut edges, faces] = [0, 1, 2].map(|d| state.domain_ids(d).map(|i| i as i32).collect::<Vec<_>>());
                if mode & 1 == 0 { verts.clear(); }
                if mode & 3 == 0 && faces.is_empty() { edges.clear(); }
                let turn = Quat::from_axis_angle(axis, angle);
                let result = mesh.stock_operator("spin", &serde_json::json!({
                    "cent": pivot.to_array(), "axis": axis.to_array(), "angle": angle,
                    "dvec": (turn.inverse() * delta).to_array(), "steps": 1, "flip_original_faces": true,
                    "use_normal_flip": true,
                }), [Some(&verts), Some(&edges), Some(&faces)]).map_err(|err| ShimError::invalid(err.to_string()))?;
                result.into_iter().next().map(|(_, row)| row).unwrap_or_default()
            };
            if output.iter().all(Vec::is_empty) { continue; }
            if let Some(snap) = &snap {
                snap.project(e, &projection, &mut mesh, world, inverse, output[0].iter().copied())?;
            }
            let mut after = EditSelection::from_mesh(&mesh);
            after.flags.iter_mut().for_each(|row| row.fill(0));
            for (flags, ids) in after.flags.iter_mut().zip(output.iter_mut()) {
                for i in ids.drain(..) { flags[i] = 1; }
            }
            e.mesh_write_edit_geometry(ob, mesh, &after, false)?;
        }
        Ok("FINISHED")
    })
}
