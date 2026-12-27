use super::super::armature_edit::{boolean, is_armature, object_and_data};
use super::*;
use glam::{Mat3, Mat4, Quat, Vec2, Vec3, Vec4};
use std::collections::HashMap;

const BONE: i64 = 1;
const HEAD: i64 = 2;
const TAIL: i64 = 4;
const CONNECTED: i64 = 1 << 4;
const HIDDEN: i64 = 1 << 10;
const UNSELECTABLE: i64 = 1 << 21;
const SELECTED: i64 = BONE | HEAD | TAIL;
const NO_CUSTOM_SHAPES: i64 = 1 << 10;
const DRAW_WIRE: i64 = 1 << 17;
const IN_FRONT: i64 = 1 << 6;

pub(super) fn edit_poll(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    mode == "EDIT" && is_armature(e, t)
}
pub(super) fn linked_poll(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    edit_poll(e, t, mode) && view(e, t)
}
pub(super) fn pose_poll(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    mode == "POSE" && is_armature(e, t) && view(e, t)
}
fn view(e: &NativeEngine, t: &Targets) -> bool {
    t.area_space(e).is_some_and(|(ty, _)| ty == 1)
}

struct Bone {
    id: Handle,
    flag: i64,
    selectable: bool,
    parent: Option<usize>,
}

fn edit_bones(e: &NativeEngine, arm: Handle) -> Rna<Vec<Bone>> {
    let ids = e.bones(arm)?;
    let index: HashMap<_, _> = ids.iter().enumerate().map(|(i, &h)| (h.old(), i)).collect();
    ids.into_iter().map(|id| {
        let v = e.value(id)?;
        let flag = v.int("flag");
        Ok(Bone { id, flag, selectable: flag & (HIDDEN | UNSELECTABLE) == 0 && e.bone_visible_in_collections(id)?,
            parent: index.get(&v.ptr("parent")).copied() })
    }).collect()
}

struct View {
    matrix: Mat4,
    size: Vec2,
    cursor: Vec2,
}

impl View {
    fn read(e: &NativeEngine, t: &Targets) -> Option<Self> {
        let event = t.member_value("event")?;
        let cursor = Vec2::new(event.get("mouse_region_x")?.as_f64()? as f32, event.get("mouse_region_y")?.as_f64()? as f32);
        let view = super::super::viewport::Viewport::from_context(e, t).ok()?;
        Some(Self { matrix: view.perspective, size: view.size, cursor })
    }

    fn project(&self, p: Vec3) -> Option<Vec3> {
        self.screen(self.matrix * p.extend(1.))
    }

    fn screen(&self, q: Vec4) -> Option<Vec3> {
        if q.w <= 0. || !q.is_finite() { return None; }
        let p = q.truncate() / q.w;
        let screen = (p.truncate() + Vec2::ONE) * self.size * 0.5;
        Some(screen.extend(p.z))
    }

    fn cursor_ray(&self) -> Option<(Vec3, Vec3)> {
        let xy = self.cursor * 2. / self.size - Vec2::ONE;
        let inverse = self.matrix.inverse();
        let near = inverse.project_point3(xy.extend(-1.));
        let far = inverse.project_point3(xy.extend(1.));
        (near.is_finite() && far.is_finite()).then_some((near, far))
    }

    fn segment(&self, mut a: Vec4, mut b: Vec4, radius: f32) -> Option<f32> {
        // Clip to both depth planes before dividing by w. An endpoint behind the eye
        // does not hide the part of the line still in the viewport.
        for side in [-1., 1.] {
            let da = a.w + side * a.z;
            let db = b.w + side * b.z;
            if da < 0. && db < 0. { return None; }
            if da < 0. { a = a.lerp(b, da / (da - db)); }
            if db < 0. { b = b.lerp(a, db / (db - da)); }
        }
        let a = self.screen(a)?;
        let b = self.screen(b)?;
        let d = (b - a).truncate();
        let t = if d.length_squared() > 0. { (self.cursor - a.truncate()).dot(d) / d.length_squared() } else { 0. };
        let p = a.lerp(b, t.clamp(0., 1.));
        (self.cursor.distance_squared(p.truncate()) <= radius * radius).then_some(p.z)
    }

    fn triangle(&self, a: Vec3, b: Vec3, c: Vec3) -> Option<f32> {
        let u = (b - a).truncate();
        let v = (c - a).truncate();
        let p = self.cursor - a.truncate();
        let det = u.perp_dot(v);
        if det.abs() < f32::EPSILON { return None; }
        let r = p.perp_dot(v) / det;
        let s = u.perp_dot(p) / det;
        if r < 0. || s < 0. || r + s > 1. { return None; }
        let d = a.z + r * (b.z - a.z) + s * (c.z - a.z);
        (-1. ..=1.).contains(&d).then_some(d)
    }

    fn bone(&self, frame: Mat4, length: f32, style: i64, widths: [f32; 2], radii: [f32; 2]) -> Option<f32> {
        let head = self.project(frame.transform_point3(Vec3::ZERO))?;
        let tail = self.project(frame.transform_point3(Vec3::Y * length))?;
        let v = (tail - head).truncate();
        let k = if v.length_squared() > 0. {
            ((self.cursor - head.truncate()).dot(v) / v.length_squared()).clamp(0., 1.)
        } else { 0. };
        let middle = head.lerp(tail, k);
        let distance = self.cursor.distance_squared(middle.truncate());
        let line = (distance <= 25. && (-1. ..=1.).contains(&middle.z)).then_some(middle.z);
        if style == 2 {
            let [x,z] = widths;
            let box_at = |y| [Vec3::new(x,y,z), Vec3::new(-x,y,z), Vec3::new(-x,y,-z), Vec3::new(x,y,-z)]
                .map(|p| self.project(frame.transform_point3(p)));
            let a = box_at(0.);
            let b = box_at(length);
            let mut best = line;
            for i in 0..4 {
                let j = (i + 1) % 4;
                if let (Some(a),Some(c),Some(b),Some(d)) = (a[i],a[j],b[i],b[j]) {
                    for depth in [self.triangle(a,b,c), self.triangle(b,c,d)].into_iter().flatten() {
                        best = Some(best.map_or(depth,|old| old.min(depth)));
                    }
                }
            }
            return best;
        }
        if style == 3 {
            let radius_at = |point: Vec3, y, radius| {
                [Vec3::X, Vec3::Z].into_iter().filter_map(|axis| {
                    self.project(frame.transform_point3(Vec3::Y * y + radius * axis))
                        .map(|p| p.truncate().distance(point.truncate()))
                }).fold(0., f32::max)
            };
            let r0 = radius_at(head, 0., radii[0]);
            let r1 = radius_at(tail, length, radii[1]);
            let r = r0 + (r1 - r0) * k;
            return if distance <= r * r && (-1. ..=1.).contains(&middle.z) { Some(middle.z) } else { line };
        }
        if style != 0 { return line; }
        let p = length * 0.1;
        let y = length * 0.1;
        let ring = [Vec3::new(p,y,p), Vec3::new(-p,y,p), Vec3::new(-p,y,-p), Vec3::new(p,y,-p)]
            .map(|p| self.project(frame.transform_point3(p)));
        let mut depth = line;
        for i in 0..4 {
            let (Some(a), Some(b)) = (ring[i], ring[(i + 1) % 4]) else { continue; };
            for d in [self.triangle(head,a,b), self.triangle(tail,a,b)].into_iter().flatten() {
                depth = Some(depth.map_or(d, |old| old.min(d)));
            }
        }
        depth
    }
}


fn draw_style(bone: ba_blend::Value<'_>, style: i64) -> (i64, [f32; 2], [f32; 2]) {
    let style = if bone.field("drawtype").is_some() && bone.int("drawtype") >= 0 { bone.int("drawtype") } else { style };
    (style, [bone.float("xwidth"), bone.float("zwidth")], [bone.float("rad_head"), bone.float("rad_tail")])
}

fn shape_hit(e: &NativeEngine, view: &View, shape: Handle, frame: Mat4, solid: bool, width: f32) -> Rna<Option<f32>> {
    let Some(read) = e.object_polygon_columns(shape, true, &mut Vec::new(), None)? else { return Ok(None); };
    let mesh = &read.mesh;
    let to_clip = view.matrix * frame;
    let mut depth = None::<f32>;
    if solid && mesh.face_offsets.len() > 1 && frame.determinant() != 0. {
        if let Some((a, b)) = view.cursor_ray() {
            let inverse = frame.inverse();
            let a = inverse.transform_point3(a);
            let b = inverse.transform_point3(b);
            let (hit, point, ..) = e.object_ray_cast(shape, a.to_array(), (b - a).to_array(), a.distance(b))?;
            if hit { depth = view.screen(to_clip * Vec3::from_array(point).extend(1.)).map(|p| p.z); }
        }
    }
    let radius = 1. + 0.5 * width.max(1.);
    for &[i, j] in &mesh.edges {
        let get = |i: i32| mesh.positions.get(i as usize).map(|&p| to_clip * Vec3::from_array(p).extend(1.));
        if let (Some(a), Some(b)) = (get(i), get(j))
            && let Some(z) = view.segment(a, b, radius)
        {
            depth = Some(depth.map_or(z, |old| old.min(z)));
        }
    }
    Ok(depth)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shape_hit_uses_the_bone_display_matrix_for_faces_and_loose_edges() -> Rna<()> {
        use ba_core::dom::mesh::MeshGeometry;
        let mut e = NativeEngine::new()?;
        let mesh = e.create(Kind::Mesh, "Control Shape")?;
        e.mesh_replace_from_pydata(mesh, &MeshGeometry {
            positions: vec![[-0.5,-0.5,0.], [0.5,-0.5,0.], [0.,0.5,0.],
                [0.6,-0.5,0.], [0.6,0.5,0.]],
            edges: vec![[0,1], [1,2], [2,0], [3,4]],
            face_offsets: vec![0,3],
            corner_verts: vec![0,1,2],
            ..Default::default()
        })?;
        let shape = e.create_unlinked_object("Control Shape", Some(mesh))?;
        let mut view = View { matrix: Mat4::IDENTITY, size: Vec2::splat(100.), cursor: Vec2::new(30.,50.) };
        let frame = Mat4::from_translation(Vec3::new(-0.4, 0., -0.25));
        assert_eq!(shape_hit(&e, &view, shape, frame, true, 1.)?, Some(-0.25));
        assert_eq!(shape_hit(&e, &view, shape, frame, false, 1.)?, None);
        view.cursor.x = 60.;
        assert_eq!(shape_hit(&e, &view, shape, frame, false, 1.)?, Some(-0.25));
        Ok(())
    }
}

fn occluder_depth(e: &NativeEngine, t: &Targets, view: &View, front: bool) -> Rna<f32> {
    let Some((a,b)) = view.cursor_ray() else { return Ok(f32::INFINITY); };
    let (wire, xray, hidden_types) = t.area_space(e).and_then(|(_, space)| e.value(space).ok()).map_or(
        (false, false, 0), |v| {
            let ty = v.int("shading.type");
            let wire = ty == 2;
            let xray = ty < 4 && v.int("shading.flag") & (if wire { 1 << 8 } else { 1 << 1 }) != 0
                && v.float(if wire { "shading.xray_alpha_wire" } else { "shading.xray_alpha" }) < 1.;
            (wire, xray, v.int("object_type_exclude_viewport"))
        });
    if wire || xray { return Ok(f32::INFINITY); }
    let layer = t.member("view_layer").map_or_else(|| e.view_layer(), Ok)?;
    let hit = e.scene_ray_cast_layer_filtered(layer, a.to_array(), (b - a).to_array(), a.distance(b), |h| {
        e.value(h).is_ok_and(|v| {
            v.int("dt") >= 3 && hidden_types.checked_shr(v.int("type") as u32).unwrap_or(0) & 1 == 0
                && (v.int("dtx") & IN_FRONT != 0) == front
        })
    })?;
    Ok(hit.and_then(|h| view.project(Vec3::from_array(h.position))).map_or(f32::INFINITY, |p| p.z))
}

pub(in crate::native_script_ops::ops) fn pick(e: &NativeEngine, t: &Targets, pose: bool, select: bool) -> Rna<Option<Handle>> {
    let provided = if pose { t.member("pose_bone") } else { t.member("edit_bone").or_else(|| t.member("bone")) };
    if provided.is_some() { return Ok(provided); }
    Ok(bone_hits(e,t,pose,Some(select))?.into_iter().next())
}

pub(in crate::native_script_ops::ops) fn bone_menu_hits(e:&NativeEngine,t:&Targets,pose:bool)->Rna<Vec<Handle>> {
    bone_hits(e,t,pose,None)
}

fn bone_hits(e:&NativeEngine,t:&Targets,pose:bool,select:Option<bool>)->Rna<Vec<Handle>> {
    let Some(view) = View::read(e, t) else { return Ok(Vec::new()); };
    let mut objects = t.member_list("objects_in_mode").map_or_else(|| t.selected(e), |list| Ok(list.to_vec()))?;
    if let Some(active) = t.active(e) && !objects.contains(&active) { objects.push(active); }
    let mut hits = Vec::new();
    for object in objects {
        let raw = e.value(object)?;
        if raw.int("mode") & (if pose { 64 } else { 1 }) == 0 || raw.int("type") != 25 { continue; }
        let Some(arm) = e.ptr(object, "data")? else { continue; };
        let armature = e.value(arm)?;
        let style = armature.int("drawtype");
        let front = raw.int("dtx") & IN_FRONT != 0;
        let mut consider = |id, depth, selected| {
            if let Some(depth) = depth { hits.push((front, depth, selected, id)); }
        };
        if pose {
            let channels = super::super::pose_edit::pose(e, object, arm)?;
            let evaluated = e.evaluated_bone_matrices(object)?;
            let matrices: HashMap<_, _> = evaluated.bones.iter().map(|b| (b.name.as_str(), b.matrix)).collect();
            for b in channels.into_iter().filter(|b| b.visible) {
                let v = e.value(b.bone)?;
                if v.int("flag") & UNSELECTABLE != 0 { continue; }
                if let Some(matrix) = matrices.get(b.name.as_str()) {
                    let channel = e.value(b.channel)?;
                    let shape = (armature.int("flag") & NO_CUSTOM_SHAPES == 0)
                        .then(|| e.ptr(b.channel, "custom")).transpose()?.flatten();
                    let depth = if let Some(shape) = shape {
                        let values = e.evaluated_value(b.channel)?;
                        let basis = channel.follow("custom_tx").and_then(|tx| matrices.get(tx.string("name"))).unwrap_or(matrix);
                        let [x,y,z] = values.floats("custom_rotation_euler");
                        let scale = Vec3::from_array(values.floats("custom_scale_xyz"));
                        let length = if values.int("drawflag") & 1 != 0 { 1. } else { v.float("length") };
                        let rotation = Quat::from_rotation_z(z) * Quat::from_rotation_y(y) * Quat::from_rotation_x(x);
                        let frame = evaluated.world * *basis * Mat4::from_scale_rotation_translation(
                            scale * length, rotation, Vec3::from_array(values.floats("custom_translation")));
                        shape_hit(e, &view, shape, frame, v.int("flag") & DRAW_WIRE == 0, values.float("custom_shape_wire_width"))?
                    } else {
                        let (style,widths,radii) = draw_style(v,style);
                        view.bone(evaluated.world * *matrix, v.float("length"), style, widths, radii)
                    };
                    consider(b.channel, depth, b.selected);
                }
            }
        } else {
            let world = Mat4::from_cols_array(&e.object_world_matrix(object)?);
            for b in edit_bones(e, arm)?.into_iter().filter(|b| b.selectable) {
                let v = e.value(b.id)?;
                let head = Vec3::from_array(v.floats("arm_head"));
                let delta = Vec3::from_array(v.floats("arm_tail")) - head;
                let rest = Mat4::from_mat3(Mat3::from_cols_array(&NativeEngine::bone_rest_matrix(delta.to_array(), v.float("arm_roll"))));
                let matrix = world * Mat4::from_translation(head) * rest;
                let (style,widths,radii) = draw_style(v,style);
                consider(b.id, view.bone(matrix, delta.length(), style, widths, radii), b.flag & BONE != 0);
            }
        }
    }
    // The in-front pass has its own depth buffer. For a single cursor ray,
    // a nearer fragment hides a farther fragment before selection priority
    // is considered. Preserve draw order for otherwise identical hits.
    hits.sort_by(|a,b| b.0.cmp(&a.0).then_with(|| a.1.total_cmp(&b.1))
        .then_with(|| select.map_or(std::cmp::Ordering::Equal,|sel|(a.2 == sel).cmp(&(b.2 == sel)))));
    let mut depth = [None, None];
    let mut result=Vec::new();
    for (front, distance, _, handle) in hits {
        let limit = &mut depth[usize::from(front)];
        let blocked = match *limit {
            Some(blocked) => blocked,
            None => *limit.insert(occluder_depth(e, t, &view, front)?),
        };
        if distance <= blocked {
            if !result.contains(&handle){result.push(handle);}
            if select.is_some(){break;}
        }
    }
    Ok(result)
}

pub(in crate::native_script_ops::ops) fn select_bone_menu(
    e:&mut NativeEngine,t:&Targets,picked:Handle,extend:bool,deselect:bool,toggle:bool,
)->Rna<&'static str> {
    let kind=e.value(picked)?.ty();
    let replace=!extend&&!deselect&&!toggle;
    let pose=kind=="bPoseChannel";
    let objects=t.member_list("objects_in_mode").map_or_else(||t.selected(e),|items|Ok(items.to_vec()))?;
    let object=if pose {
        let Some(owner)=e.document().get(picked.owner())else{return Ok("CANCELLED");};
        e.find(Kind::Object,owner.id_name())?
    }else{
        let Some(object)=objects.iter().copied().chain(t.active(e)).find(|&o|e.value(o)
            .is_ok_and(|v|v.int("mode")&1!=0 && v.ptr("data")==picked.owner())) else {return Ok("CANCELLED");};
        object
    };
    let arm=e.ptr(object,"data")?.ok_or_else(||ShimError::missing("armature"))?;
    if pose {
        let channels=super::super::pose_edit::pose(e,object,arm)?;
        let Some(b)=channels.iter().find(|b|b.channel==picked&&b.visible)else{return Ok("CANCELLED");};
        if e.value(b.bone)?.int("flag")&UNSELECTABLE!=0{return Ok("CANCELLED");}
        let select=extend||(!deselect&&(!toggle||!b.selected||e.armature_active_bone(arm)?!=Some(b.bone)));
        if replace {
            for other in objects.iter().copied().filter(|&o|o!=object) {
                if e.value(other)?.int("mode")&64==0{continue;}
                let Some(other_arm)=e.ptr(other,"data")?else{continue;};
                for channel in super::super::pose_edit::pose(e,other,other_arm)? {
                    if channel.visible&&channel.selected{e.set_bool(channel.channel,"select",false)?;}
                }
            }
            for other in &channels{
                if other.channel!=picked&&other.visible&&other.selected{e.set_bool(other.channel,"select",false)?;}
            }
        }
        e.set_bool(picked,"select",select)?;
        if select{e.set_armature_bone_focus(arm,Some(b.bone))?;}
    }else{
        let bones=edit_bones(e,arm)?;
        let Some(index)=bones.iter().position(|b|b.id==picked&&b.selectable)else{return Ok("CANCELLED");};
        let select=extend||(!deselect&&(!toggle||bones[index].flag&BONE==0||e.armature_active_bone(arm)?!=Some(picked)));
        if replace{
            for o in objects.iter().copied().chain(std::iter::once(object)){
                if e.value(o)?.int("mode")&1==0||e.value(o)?.int("type")!=25{continue;}
                let Some(a)=e.ptr(o,"data")?else{continue;};
                let other;
                let b=if a==arm{&bones}else{other=edit_bones(e,a)?;&other};
                let changes:Vec<_>=b.iter().filter(|b|b.selectable&&b.flag&SELECTED!=0)
                    .map(|b|(b.id,b.flag&!SELECTED)).collect();
                if !changes.is_empty(){e.set_armature_bone_flags(&changes)?;}
            }
        }
        let refreshed;
        let bones=if replace{refreshed=edit_bones(e,arm)?;&refreshed}else{&bones};
        set_edit_selection(e,bones,&[index],select)?;
        if select{e.set_armature_bone_focus(arm,Some(picked))?;}
    }
    let active=t.active(e);
    let activation=if pose&&active.is_some_and(|o|e.value(o).is_ok_and(|v|v.int("mode")&8==0)){Some(object)}else{active};
    let mut selected=e.selected_objects()?;
    if !selected.contains(&object) {
        selected.push(object);
        e.select(&selected,activation)?;
    }else if activation!=active{
        e.select(&selected,activation)?;
    }
    Ok("FINISHED")
}

pub(super) fn edit_linked(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let select = !boolean(a, "deselect", false)?;
    let forks = boolean(a, "all_forks", false)?;
    if !t.invoked() { return Ok("PASS_THROUGH"); }
    let Some(picked) = pick(e, t, false, true)? else { return Ok("CANCELLED"); };
    let arm = e.find(Kind::Armature, e.document().get(picked.owner()).ok_or_else(|| ShimError::missing("armature"))?.id_name())?;
    let bones = edit_bones(e, arm)?;
    let Some(seed) = bones.iter().position(|b| b.id == picked && b.selectable) else { return Ok("CANCELLED"); };
    let mut path = vec![seed];
    let mut at = seed;
    while let Some(p) = connected_parent(&bones, at).filter(|&p| bones[p].selectable) {
        path.push(p);
        at = p;
    }
    if forks { path = descendants(&bones, at); }
    else { path.extend(descendants(&bones, seed).into_iter().skip(1)); }
    set_edit_selection(e, &bones, &path, select)?;
    Ok("FINISHED")
}

pub(super) fn shortest(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, warnings: &mut Vec<String>) -> Rna<&'static str> {
    if !t.invoked() { return Ok("PASS_THROUGH"); }
    let (_, arm) = object_and_data(e, t)?;
    let (Some(source), Some(target)) = (e.armature_active_bone(arm)?, pick(e, t, false, false)?) else { return Ok("PASS_THROUGH"); };
    if source == target { return Ok("PASS_THROUGH"); }
    if target.owner() != arm.old() { return Ok("CANCELLED"); }
    let bones = edit_bones(e, arm)?;
    let (Some(from), Some(to)) = (bones.iter().position(|b| b.id == source), bones.iter().position(|b| b.id == target)) else { return Ok("PASS_THROUGH"); };
    let mut from_path = Vec::new();
    let mut depth = vec![None; bones.len()];
    let mut at = Some(from);
    while let Some(i) = at {
        depth[i] = Some(from_path.len());
        from_path.push(i);
        at = bones[i].parent;
    }
    let mut path = Vec::new();
    let mut at = Some(to);
    let Some(fork) = (loop {
        let Some(i) = at else { break None; };
        if let Some(fork) = depth[i] { break Some(fork); }
        path.push(i);
        at = bones[i].parent;
    }) else { return Ok("CANCELLED"); };
    if path.is_empty() || fork == 0 { path.push(from_path[fork]); }
    path.extend_from_slice(&from_path[..fork]);
    if path.iter().any(|&i| !bones[i].selectable) {
        warnings.push("Unselectable bone in chain".into());
        return Ok("CANCELLED");
    }
    set_edit_selection(e, &bones, &path, true)?;
    e.set_armature_bone_focus(arm, Some(target))?;
    Ok("FINISHED")
}

fn connected_parent(bones: &[Bone], i: usize) -> Option<usize> {
    (bones[i].flag & CONNECTED != 0).then_some(bones[i].parent).flatten()
}

fn descendants(bones: &[Bone], seed: usize) -> Vec<usize> {
    let mut heads = vec![None; bones.len()];
    let mut next = vec![None; bones.len()];
    for i in (0..bones.len()).rev() {
        if let Some(p) = connected_parent(bones, i).filter(|_| bones[i].selectable) {
            next[i] = heads[p];
            heads[p] = Some(i);
        }
    }
    let mut result = vec![seed];
    let mut at = 0;
    while at != result.len() {
        let mut child = heads[result[at]];
        while let Some(i) = child { result.push(i); child = next[i]; }
        at += 1;
    }
    result
}

fn set_edit_selection(e: &mut NativeEngine, bones: &[Bone], path: &[usize], select: bool) -> Rna<()> {
    let mut flags: Vec<_> = bones.iter().map(|b| b.flag).collect();
    for &i in path {
        flags[i] = (flags[i] & !SELECTED) | if select { SELECTED } else { 0 };
        if let Some(p) = connected_parent(bones, i) {
            flags[p] = (flags[p] & !TAIL) | if select { TAIL } else { 0 };
        }
    }
    for (i, b) in bones.iter().enumerate() {
        if b.flag & UNSELECTABLE != 0 { continue; }
        if let Some(p) = connected_parent(bones, i) {
            flags[i] = (flags[i] & !HEAD) | if flags[p] & TAIL != 0 { HEAD } else { 0 };
        }
        flags[i] = (flags[i] & !BONE) | if flags[i] & (HEAD | TAIL) == (HEAD | TAIL) { BONE } else { 0 };
    }
    let changes: Vec<_> = bones.iter().zip(flags).filter_map(|(b, f)| (b.flag != f).then_some((b.id, f))).collect();
    e.set_armature_bone_flags(&changes)
}

pub(super) fn pose_linked(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let select = !boolean(a, "extend", false)?;
    if !t.invoked() { return Ok("PASS_THROUGH"); }
    let Some(picked) = pick(e, t, true, select)? else { return Ok("CANCELLED"); };
    let object = e.find(Kind::Object, e.document().get(picked.owner()).ok_or_else(|| ShimError::missing("pose owner"))?.id_name())?;
    let arm = e.ptr(object, "data")?.ok_or_else(|| ShimError::missing("armature"))?;
    let channels = super::super::pose_edit::pose(e, object, arm)?;
    let Some(seed) = channels.iter().position(|b| b.channel == picked && b.visible) else { return Ok("CANCELLED"); };
    let index: HashMap<_, _> = channels.iter().enumerate().map(|(i, b)| (b.channel.old(), i)).collect();
    let bones = channels.iter().map(|b| {
        let flag = e.value(b.bone)?.int("flag");
        Ok(Bone { id: b.channel, flag, selectable: flag & UNSELECTABLE == 0,
            parent: index.get(&e.value(b.channel)?.ptr("parent")).copied() })
    }).collect::<Rna<Vec<_>>>()?;
    if !bones[seed].selectable { return Ok("CANCELLED"); }
    let mut selection = descendants(&bones, seed);
    let mut at = seed;
    while let Some(p) = connected_parent(&bones, at).filter(|&p| bones[p].selectable) {
        selection.push(p);
        at = p;
    }
    for i in selection {
        if channels[i].selected != select { e.set_bool(bones[i].id, "select", select)?; }
    }
    Ok("FINISHED")
}
