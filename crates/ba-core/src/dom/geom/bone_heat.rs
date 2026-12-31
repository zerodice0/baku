use glam::{Mat4, Vec3};
use crate::dom::{Handle, Kind, NativeEngine, Result, ShimError, properties::{decompose_object_matrix, write_object_transform}};

type ParentPoint = (usize, Vec3);

// Use Blender's axis cycle and median partition so coincident/equidistant
// vertices pick the same indices, not the smallest original vertex index.
fn balance_parent_points(points: &mut [ParentPoint], axis: usize) {
    if points.len() < 2 { return; }
    let median = points.len() / 2;
    let (mut lo, mut hi) = (0, points.len() - 1);
    while lo < hi {
        let pivot = points[hi].1[axis];
        let (mut i, mut j) = (lo, hi);
        loop {
            while points[i].1[axis] < pivot { i += 1; }
            j -= 1;
            while j > lo && points[j].1[axis] > pivot { j -= 1; }
            if i >= j { break; }
            points.swap(i, j);
            i += 1;
        }
        points.swap(i, hi);
        if i >= median { hi = i - 1; }
        if i <= median { lo = i + 1; }
    }
    let (left, root) = points.split_at_mut(median);
    let axis = (axis + 1) % 3;
    balance_parent_points(left, axis);
    balance_parent_points(&mut root[1..], axis);
}

fn nearest_parent_points(points: &[ParentPoint], query: Vec3, axis: usize, root: bool, best: &mut [(f32, usize)]) {
    let mid = points.len() / 2;
    let (left, rest) = points.split_at(mid);
    let Some((&(index, point), right)) = rest.split_first() else { return };
    let axis_delta = point[axis] - query[axis];
    let (near, far) = if axis_delta < 0.0 || root && best.len() > 1 && axis_delta == 0.0 {
        (right, left)
    } else {
        (left, right)
    };
    let check_far = axis_delta * axis_delta < best[best.len() - 1].0;
    if check_far {
        let delta = point - query;
        let distance = delta.x * delta.x + delta.y * delta.y + delta.z * delta.z;
        if let Some(i) = best.iter().position(|&(existing, _)| distance < existing) {
            best.copy_within(i..best.len() - 1, i + 1);
            best[i] = (distance, index);
        }
    }
    let axis = (axis + 1) % 3;
    nearest_parent_points(near, query, axis, false, best);
    if check_far { nearest_parent_points(far, query, axis, false, best); }
}

impl NativeEngine {
    fn parenting_world(&self, object: Handle) -> Result<Mat4> {
        if self.doc.plain_mesh_validated
            && let Some(matrix) = crate::blend_bridge::standalone_world_matrix(
                self.document(), object.old(),
                || self.api_object_visibility_get(object, None, "visible").is_ok_and(|visible| visible),
            )
        {
            return Ok(Mat4::from_cols_array(&matrix));
        }
        self.object_world_matrix(object).map(|matrix| Mat4::from_cols_array(&matrix))
    }

    pub fn outliner_clear_parent(&mut self, child: Handle, keep_transform: bool) -> Result<()> {
        self.clear_objects_parent(&[child], keep_transform, false)
    }

    /// Clear the selected parent relations against the same evaluated scene state.
    pub fn clear_objects_parent(&mut self, children: &[Handle], keep_transform: bool, inverse_only: bool) -> Result<()> {
        let mut changes = Vec::new();
        let mut deformers = Vec::new();
        for &child in children {
            let Some(parent) = self.ptr(child, "parent")? else { continue; };
            self.writable(child)?;
            self.check_driven(child, "matrix_parent_inverse")?;
            if !inverse_only {
                for path in ["parent", "parent_type", "parent_bone"] {
                    self.check_driven(child, path)?;
                }
            }
            let transform = if keep_transform {
                self.check_driven(child, "matrix_basis")?;
                let object = self.value(child)?;
                let mode = if object.field("rotmode").is_some() { object.int("rotmode") as i32 } else { 1 };
                Some((mode, decompose_object_matrix(object, &self.parenting_world(child)?, mode)?))
            } else {
                None
            };
            if !keep_transform && !inverse_only {
                let ty = match self.value(parent)?.int("type") {
                    25 => "ArmatureModifierData", 22 => "LatticeModifierData", 2 => "CurveModifierData", _ => "",
                };
                if !ty.is_empty() {
                    for modifier in self.modifiers(child)? {
                        let row = self.value(modifier)?;
                        if row.ty() == ty && row.ptr("object") == parent.old() { deformers.push((child, modifier)); }
                    }
                }
            }
            changes.push((child, transform));
        }
        if changes.is_empty() { return Ok(()); }
        let inverse = Mat4::IDENTITY.to_cols_array();
        self.defer_edit_no_flush(|engine| {
            let rewrite = (engine.doc.plain_mesh_validated && deformers.is_empty()).then(|| engine.begin_mesh_rewrite());
            for (child, modifier) in deformers { engine.remove_object_modifier(child, modifier)?; }
            engine.edit(|edit| {
                for &(child, transform) in &changes {
                    if !inverse_only {
                        edit.ptr(child.key, "parent", 0)?;
                        edit.int(child.key, "partype", 0)?;
                        edit.string(child.key, "parsubstr", "")?;
                    }
                    edit.floats(child.key, "parentinv", &inverse)?;
                    if let Some((mode, transform)) = transform {
                        write_object_transform(edit, child.key, mode, transform)?;
                    }
                }
                Ok(())
            })?;
            if let Some(rewrite) = rewrite { engine.finish_mesh_rewrite(rewrite); }
            Ok(())
        })
    }

    /// Bind ordinary object parents against one evaluated scene state.
    pub fn set_objects_parent(&mut self, children: &[Handle], parent: Handle, keep_transform: bool) -> Result<()> {
        if children.is_empty() { return Ok(()); }
        let record = self.value(parent)?;
        if record.int("type") == 2 && record.follow("data").is_some_and(|curve| curve.int("flag") & 8 != 0) {
            for &child in children { self.set_object_parent(child, parent, keep_transform)?; }
            return Ok(());
        }
        let mut ancestors = std::collections::HashSet::new();
        let mut cursor = Some(parent);
        while let Some(ancestor) = cursor {
            if !ancestors.insert(ancestor) { return Err(ShimError::value("pointer would create a parent cycle")); }
            cursor = self.ptr(ancestor, "parent")?;
        }
        let inverse = self.parenting_world(parent)?.inverse();
        if !inverse.is_finite() { return Err(ShimError::value("parent matrix is singular")); }
        let inverse = inverse.to_cols_array();
        // Plain-mesh validation rules out geometry and constraint dependencies.
        // Changing these objects' parent does not invalidate their mesh columns.
        let rewrite = self.doc.plain_mesh_validated.then(|| self.begin_mesh_rewrite());
        let mut transforms = Vec::new();
        for &child in children {
            self.writable(child)?;
            self.check_driven(child, "parent")?;
            if ancestors.contains(&child) { return Err(ShimError::value("pointer would create a parent cycle")); }
            if keep_transform {
                self.check_driven(child, "matrix_basis")?;
                let object = self.value(child)?;
                let mode = if object.field("rotmode").is_some() { object.int("rotmode") as i32 } else { 1 };
                transforms.push((mode, decompose_object_matrix(object, &self.parenting_world(child)?, mode)?));
            }
        }
        self.edit(|edit| {
            for (i, child) in children.iter().enumerate() {
                if let Some(&(mode, transform)) = transforms.get(i) {
                    write_object_transform(edit, child.key, mode, transform)?;
                }
                edit.ptr(child.key, "parent", parent.old())?;
                edit.int(child.key, "partype", 0)?;
                edit.string(child.key, "parsubstr", "")?;
                edit.floats(child.key, "parentinv", &inverse)?;
            }
            Ok(())
        })?;
        if let Some(rewrite) = rewrite { self.finish_mesh_rewrite(rewrite); }
        Ok(())
    }

    pub fn set_object_parent(&mut self, child: Handle, parent: Handle, keep_transform: bool) -> Result<()> {
        let mut bind = self.parenting_world(parent)?;
        let par = self.value(parent)?;
        if par.int("type") == 2 && let Some(curve) = par.follow("data").filter(|c| c.int("flag") & 8 != 0) {
            let ob = self.value(child)?;
            if let Ok(path) = ba_anim::constraints::rig_constraints::CurvePath::read(par) {
                let path_matrix = path.parent_transform(self.frame() as f32 + self.subframe(), curve.int("flag"), ob.int("trackflag"), ob.int("upflag"))
                    .map_err(ShimError::invalid)?;
                bind *= path_matrix;
            }
        }
        self.bind_object_parent(child, parent, 0, "", &[], bind, keep_transform)
    }

    fn bind_object_parent(
        &mut self, child: Handle, parent: Handle, kind: i64, bone: &str, vertices: &[usize],
        bind: Mat4, keep_transform: bool,
    ) -> Result<()> {
        let inverse = bind.inverse();
        if !inverse.is_finite() { return Err(ShimError::value("parent matrix is singular")); }
        if keep_transform {
            let world = self.parenting_world(child)?;
            self.set_vec(child, "matrix_basis", &world.to_cols_array())?;
        }
        self.set_ptr(child, "parent", Some(parent))?;
        self.edit(|e| {
            e.int(child.key, "partype", kind)?;
            e.string(child.key, "parsubstr", bone)?;
            for (&field, &index) in ["par1", "par2", "par3"].iter().zip(vertices) {
                e.int(child.key, field, index as i64)?;
            }
            e.floats(child.key, "parentinv", &inverse.to_cols_array())
        })
    }

    pub fn set_object_bone_parent(
        &mut self, child: Handle, parent: Handle, relative: bool, keep_transform: bool,
    ) -> Result<()> {
        let bone = self.ptr(parent, "data").ok().flatten()
            .filter(|&arm| self.value(arm).is_ok_and(|v| v.ty() == "bArmature"))
            .and_then(|arm| self.armature_active_bone(arm).ok().flatten())
            .filter(|&bone| self.bone_visible_in_collections(bone).unwrap_or(false))
            .ok_or_else(|| ShimError::value("No active bone"))?;
        let rest = self.value(bone)?;
        let name = rest.string("name").to_owned();
        let flags = rest.int("flag");
        let evaluated = self.evaluated_bone_matrices(parent)?;
        let selected = evaluated.bones.iter().find(|b| b.name == name)
            .ok_or_else(|| ShimError::value("No active bone"))?;
        let bind = evaluated.world * selected.matrix * if relative {
            Mat4::from_cols_array(&rest.floats::<16>("arm_mat")).inverse()
        } else {
            let object = self.value(child)?;
            let factor = if object.field("parent_bone_head_tail_factor").is_some() {
                object.float("parent_bone_head_tail_factor")
            } else { 1. };
            Mat4::from_translation(Vec3::Y * rest.float("length") * factor)
        };
        self.set_armature_bone_flags(&[(bone, (flags & !(1 << 23)) | if relative { 1 << 23 } else { 0 })])?;
        self.bind_object_parent(child, parent, 7, &name, &[], bind, keep_transform)
    }

    pub fn restore_rest_pose_child_worlds(
        &mut self, parent: Handle, armature: Handle, children: &[(Handle,[f32;16])],
    ) -> Result<()> {
        if children.is_empty() { return Ok(()); }
        let eval=self.evaluated_bone_matrices(parent)?;
        let bones=self.bones(armature)?;
        let mut updates=Vec::with_capacity(children.len());
        for &(child,world) in children {
            let ob=self.value(child)?;
            let name=ob.string("parsubstr");
            let rest=bones.iter().find_map(|&bone|{
                self.value(bone).ok().filter(|v|v.string("name")==name)
            });
            let bind=if let (Some(rest),Some(pose))=(rest,eval.bones.iter().find(|b|b.name==name)){
                let local=if rest.int("flag")&(1<<23)!=0{
                    Mat4::from_cols_array(&rest.floats::<16>("arm_mat")).inverse()
                }else{
                    let f=if ob.field("parent_bone_head_tail_factor").is_some(){
                        ob.float("parent_bone_head_tail_factor")
                    }else{1.};
                    Mat4::from_translation(Vec3::Y*rest.float("length")*f)
                };
                eval.world*pose.matrix*local
            }else{eval.world};
            let inverse=bind.inverse();
            if !inverse.is_finite(){return Err(ShimError::value("parent matrix is singular"));}
            updates.push((child,world,inverse.to_cols_array()));
        }
        for (child,world,inverse) in updates {
            self.set_vec(child,"matrix_basis",&world)?;
            self.set_vec(child,"matrix_parent_inverse",&inverse)?;
        }
        Ok(())
    }

    pub fn object_parent_vertices(&self, object: Handle, evaluated: bool) -> Result<Vec<[f32; 3]>> {
        let ob = self.value(object)?;
        if ob.int("type") == 1 {
            if evaluated && ob.int("mode") == 1 {
                return Ok(Vec::new());
            }
            return Ok(self.object_polygon_mesh(object, evaluated, &mut Vec::new())?
                .map_or_else(Vec::new, |mesh| mesh.positions.into_vec()))
        }
        Ok(crate::blend_bridge::nonmesh_vertex_parent_points(ob).unwrap_or_default())
    }

    pub fn set_nearest_vertex_parent(
        &mut self, parent: Handle, children: &[Handle], count: usize, keep_transform: bool,
    ) -> Result<()> {
        let ob = self.value(parent)?;
        let world = self.parenting_world(parent)?;
        let vertices = self.object_parent_vertices(parent, true)?;
        let cage = if ob.int("type") == 1 {
            Self::deferred_subsurf(ob).map(|modifier| {
                crate::blend_bridge::mesh_before_modifier(self.document(), ob.old(), modifier).map(|mesh| mesh.positions)
            }).transpose()?
        } else { None };
        let candidates = cage.as_deref().unwrap_or(&vertices);
        if candidates.len() < count { return Err(ShimError::value("Not enough vertices for vertex-parent")); }
        let mut points: Vec<_> = candidates.iter().enumerate().map(|(i, co)| {
            (i, world.transform_point3((*co).into()))
        }).collect();
        balance_parent_points(&mut points, 0);
        for &child in children {
            let position = self.parenting_world(child)?.w_axis.truncate();
            let mut nearest = [(f32::INFINITY, usize::MAX); 3];
            nearest_parent_points(&points, position, 0, true, &mut nearest[..count]);
            let [i,j,k] = nearest.map(|(_, i)| i);
            let vertex = |i| Vec3::from(vertices.get(i).copied().unwrap_or_default());
            let (bind, kind, indices) = if count == 1 {
                (Mat4::from_translation(world.transform_point3(vertex(i))), 5, [i, 0, 0])
            } else {
                (crate::blend_bridge::triangle_parent_matrix(world, [vertex(i), vertex(j), vertex(k)]), 6, [i,j,k])
            };
            self.bind_object_parent(child, parent, kind, "", &indices[..count], bind, keep_transform)?;
        }
        Ok(())
    }

    pub fn enable_curve_parent_path(&mut self, parent: Handle, follow: bool) -> Result<Handle> {
        let curve = self.ptr(parent, "data")?.ok_or_else(|| ShimError::missing("curve"))?;
        let flags = self.value(curve)?.int("flag");
        let next = flags | 8 | if follow { 16 } else { 0 };
        if next != flags { self.edit(|e| e.int(curve.key, "flag", next))?; }
        Ok(curve)
    }

    pub fn set_path_parent(&mut self, child: Handle, parent: Handle, constraint: bool, keep_transform: bool) -> Result<()> {
        use ba_anim::constraints::rig_constraints::{CurveConstraint, CurvePath};
        let curve = self.enable_curve_parent_path(parent, true)?;
        if !constraint {
            let adt = self.animation_data_create(curve)?;
            let action = if let Some(action) = self.action_binding_get(adt, false)? { action } else {
                let name = format!("{}Action", self.value(curve)?.id_name());
                let action = self.create(crate::dom::Kind::Action, &name)?;
                self.action_binding_set(adt, Some(action), false)?;
                action
            };
            let fcurve = self.action_fcurve_ensure_for_datablock(action, curve, "eval_time", 0)?;
            let v = self.value(fcurve)?;
            if v.ptr("bezt") == 0 && v.ptr("fpt") == 0 && v.ptr("modifiers.first") == 0 {
                self.fmodifier_new(fcurve, "GENERATOR")?;
            }
            return self.set_object_parent(child, parent, keep_transform);
        }
        let world = self.parenting_world(child)?;
        if keep_transform { self.set_vec(child, "matrix_basis", &world.to_cols_array())?; }
        let c = self.create_constraint(child, "FOLLOW_PATH", "AutoPath")?;
        self.set_ptr(c, "target", Some(parent))?;
        let path = CurvePath::read(self.value(parent)?).map_err(ShimError::invalid)?;
        let raw = self.value(c)?;
        let follow = CurveConstraint::read(raw.int("type") as i32, raw)
            .map_err(ShimError::invalid)?.ok_or_else(|| ShimError::invalid("invalid path constraint"))?;
        let bind = follow.evaluate(&path, self.frame() as f32 + self.subframe(), Mat4::IDENTITY, self.parenting_world(parent)?)
            .map_err(ShimError::invalid)?;
        self.set_str(child, "parent_bone", "")?;
        self.set_vec(child, "location", &(world.w_axis - bind.w_axis).truncate().to_array())
    }

    pub fn vertex_parent_selection(&self, parent: Handle, handles_visible: bool) -> Result<Vec<usize>> {
        let object = self.value(parent)?;
        if object.int("type") == 1 {
            return Ok(self.mesh_edit_selection(parent)?.domain_ids(0).take(4).collect());
        }
        let mut selected = Vec::new();
        let mut index = 0;
        crate::blend_bridge::visit_nonmesh_parent_points(object, |point, bezier| {
            let bits = if bezier {
                point.int("f2") | if handles_visible { point.int("f1") | point.int("f3") } else { 0 }
            } else {
                point.int("f1")
            };
            if bits & 1 != 0 && selected.len() < 4 { selected.push(index); }
            index += 1;
        });
        Ok(selected)
    }

    pub fn set_selected_vertex_parent(&mut self, parent: Handle, children: &[Handle], indices: &[usize]) -> Result<()> {
        let world = self.parenting_world(parent)?;
        let vertices = self.object_parent_vertices(parent, true)?;
        let vertex = |i: usize| Vec3::from(vertices.get(i).copied().unwrap_or_default());
        let bind = match indices {
            &[i] => Mat4::from_translation(world.transform_point3(vertex(i))),
            &[i,j,k] => crate::blend_bridge::triangle_parent_matrix(world, [vertex(i), vertex(j), vertex(k)]),
            _ => return Err(ShimError::value("Select either 1 or 3 vertices to parent to")),
        };
        let inverse = bind.inverse();
        if !inverse.is_finite() { return Err(ShimError::value("vertex parent matrix is singular")); }
        for &child in children {
            self.set_ptr(child, "parent", Some(parent))?;
        }
        self.edit(|e| {
            for &child in children {
                e.int(child.key, "partype", if indices.len() == 1 { 5 } else { 6 })?;
                for (&field, i) in ["par1", "par2", "par3"].iter().zip(indices) {
                    e.int(child.key, field, *i as i64)?;
                }
                e.floats(child.key, "parentinv", &inverse.to_cols_array())?;
            }
            Ok(())
        })
    }

    pub fn parent_mesh_armature(
        &mut self, child: Handle, parent: Handle, kind: &str, mirror: bool,
        keep_transform: bool, warnings: &mut Vec<String>,
    ) -> Result<()> {
        let child_type = self.value(child)?.int("type");
        let mesh = child_type == 1;
        let grease = child_type == 30;
        let armature = self.value(parent)?.int("type") == 25;
        let needs_weights = armature && matches!(kind, "ARMATURE_AUTO" | "ARMATURE_ENVELOPE");
        let weighted = mesh && needs_weights;
        let child_world = weighted.then(|| self.parenting_world(child)).transpose()?;
        if grease && needs_weights {
            self.gp_bind_armature_weights(child, parent, self.active_scene()?, kind == "ARMATURE_AUTO")?;
        }
        self.set_object_parent(child, parent, keep_transform)?;
        // Blender adds the deform modifier even when the parent is not an armature; only the
        // vertex groups need one.
        let modifier_kind = if grease { "GREASE_PENCIL_ARMATURE" } else { "ARMATURE" };
        if !self.modifiers(child)?.into_iter().any(|modifier| {
            self.modifier_kind(modifier).is_ok_and(|kind| kind == modifier_kind)
                && self.value(modifier).is_ok_and(|m| m.ptr("object") == parent.old())
        }) {
            let modifier = self.create_modifier(child, modifier_kind, "Armature")?;
            self.set_ptr(modifier, "object", Some(parent))?;
        }
        if let Some(world) = child_world {
            return self.assign_armature_weights(child, parent, world, kind == "ARMATURE_AUTO", mirror, false, warnings);
        }
        if kind == "ARMATURE_NAME" && armature && matches!(child_type,1|22|30) {
            let arm = self.value(parent)?.ptr("data");
            let armature = self.document().armature(arm)
                .ok_or_else(|| ShimError::missing("armature"))?;
            let names = self.collection_items(child,"vertex_groups")?.into_iter()
                .map(|group| self.value(group).map(|v| v.string("name").to_owned())).collect::<Result<Vec<_>>>()?;
            for bone in armature.bones {
                if bone.flag & (1 << 12) == 0 && !names.contains(&bone.name) {
                    self.vertex_group_new(child, &bone.name)?;
                }
            }
        }
        Ok(())
    }
}
