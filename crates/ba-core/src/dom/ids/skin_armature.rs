use super::{Handle, Kind, NativeEngine, Result, ShimError, view_layers::unique_name};
use crate::dom::MeshAttributeDomain;
use std::collections::HashSet;

impl NativeEngine {
    pub fn skin_armature_create(&mut self, object: Handle, modifier: Option<Handle>, collection: Handle) -> Result<bool> {
        self.writable(object)?;
        let mesh_id = self.ptr(object, "data")?.ok_or_else(|| ShimError::missing("Skin needs mesh data"))?;
        self.writable(mesh_id)?;
        let mesh = self.value(mesh_id)?;
        let stack = self.modifiers(object)?;
        let skin = modifier.filter(|&modifier| self.modifier_kind(modifier).is_ok_and(|kind| kind == "SKIN"));
        let cage_count = self.mesh_attribute_domain_count(mesh_id, MeshAttributeDomain::Point)?;
        let attributes = self.mesh_attributes(mesh_id)?;
        let roots = if attributes.iter().any(|attr| attr.name == "skin_modifier_radius") {
            if attributes.iter().any(|attr| attr.name == "skin_modifier_root") {
                self.foreach_get_ints(mesh_id,"attributes","skin_modifier_root",1)?.into_iter().map(|flag| flag != 0).collect::<Vec<_>>()
            } else { vec![false; cage_count] }
        } else {
            let Some(layer) = mesh.array("vert_data.layers").chain(mesh.array("vdata.layers")).find(|layer| layer.int("type") == 36) else { return Ok(false); };
            let roots: Vec<_> = layer.array("data").map(|row| row.int("flag") & 1 != 0).collect();
            if roots.len() != cage_count { return Err(ShimError::invalid("Skin vertex data length differs from the mesh")); }
            roots
        };
        let cage = self.mesh_read(mesh_id)?;
        let original = self.value(object)?;
        let first_modifier = stack.first().copied();
        let evaluation_stop = stack.iter().copied().find(|&modifier| {
            self.modifier_kind(modifier).is_ok_and(|kind| {
                !matches!(kind, "ARMATURE" | "CAST" | "CURVE" | "DISPLACE" | "HOOK" | "LATTICE" | "SIMPLE_DEFORM" | "SMOOTH" | "WAVE" | "CORRECTIVE_SMOOTH" | "MESH_DEFORM" | "LAPLACIAN_SMOOTH" | "LAPLACIAN_DEFORM" | "SHRINKWRAP" | "SURFACE_DEFORM" | "WARP")
            })
        });
        if (evaluation_stop != first_modifier || mesh.ptr("key") != 0) && roots.iter().any(|&root| root) {
            return Err(ShimError::unsupported("modifier: generating a Skin armature from shape keys or a deformed input cage is not supported"));
        }
        let positions = &cage.positions;
        let scale_field = if original.field("scale").is_some() { "scale" } else { "size" };
        let (loc, rot, quat, axis, angle, mode, scale) = (
            original.floats::<3>("loc"), original.floats::<3>("rot"), original.floats::<4>("quat"),
            original.floats::<3>("rotAxis"), original.float("rotAngle"), original.int("rotmode"), original.floats::<3>(scale_field),
        );
        let name = "Armature";
        let armature = self.create(Kind::Armature, name)?;
        let rig = self.create_unlinked_object(name, Some(armature))?;
        self.link_object(collection, rig)?;
        self.edit(|e| {
            e.int(armature.key,"drawtype",1)?;
            let draw = e.value(rig.key)?.int("dtx") | (1 << 6);
            e.int(rig.key,"dtx",draw)?;
            e.int(rig.key,"rotmode",mode)?;
            for (field, value) in [("loc",loc.as_slice()),("rot",&rot),("quat",&quat),("rotAxis",&axis),("rotAngle",&[angle]),(scale_field,&scale)] {
                e.floats(rig.key,field,value)?;
            }
            Ok(())
        })?;
        self.select(&[rig],Some(rig))?;

        let mut adjacency = vec![Vec::new(); cage_count];
        for (index,&[a,b]) in cage.edges.iter().enumerate() {
            adjacency[a as usize].push((index,b as usize));
            adjacency[b as usize].push((index,a as usize));
        }
        let mut seen = vec![false;cage.edges.len()];
        let mut pending = Vec::new();
        let mut bones = Vec::new();
        let existing = self.mesh_vertex_group_names(object)?;
        let original_group_count = existing.len();
        let mut group_names: HashSet<_> = existing.into_iter().collect();
        let mut weights = Vec::new();
        for (root, on) in roots.into_iter().enumerate() {
            if !on || adjacency[root].is_empty() { continue; }
            let root_bone = if adjacency[root].len() > 1 {
                let tail = cage.positions[root];
                let head = [tail[0],1.0,tail[2]];
                skin_bone(self, armature, "Bone", head, tail, None, &mut bones)?
            } else { None };
            pending.push((root,0,root_bone));
            while let Some((origin,index,parent)) = pending.pop() {
                let Some(&(edge,next)) = adjacency[origin].get(index) else { continue; };
                pending.push((origin,index+1,parent));
                if std::mem::replace(&mut seen[edge], true) { continue; }
                let name = format!("Bone.{edge:02}");
                let bone = skin_bone(self, armature, &name, positions[origin], positions[next], parent, &mut bones)?;
                let group = if group_names.insert(name.clone()) { name } else {
                    let names = group_names.iter().map(String::as_str).collect();
                    let unique = unique_name(&names,&name).into_owned();
                    group_names.insert(unique.clone());
                    unique
                };
                weights.push((group,vec![origin as i32,next as i32],vec![1.0;2]));
                pending.push((next,0,bone.or(parent)));
            }
        }
        self.edit(|edit| {
            for &(bone, connected) in &bones {
                edit.floats(bone.key,"rad_head",&[0.25])?;
                edit.floats(bone.key,"rad_tail",&[0.25])?;
                edit.int(bone.key,"flag",(1 << 2) | if connected { 1 << 4 } else { 0 })?;
                edit.int(bone.key,"drawtype",-1)?;
                for color in ["color.custom.solid","color.custom.select","color.custom.active"] {
                    if let Some(alpha) = edit.field(bone.key,color)?.get_mut(3) { *alpha=255; }
                }
            }
            Ok(())
        })?;
        self.ensure_object_pose(rig)?;
        self.vertex_groups_assign_batch(object,&weights)?;
        if !weights.is_empty() {
            self.set_vertex_group_active_index(object,(original_group_count + weights.len() - 1) as i32)?;
        }
        let before = self.active_modifier(object)?;
        let modifier = self.add_object_modifier(object,"ARMATURE",None)?;
        self.set_ptr(modifier,"object",Some(rig))?;
        self.set_bool(modifier,"use_vertex_groups",true)?;
        self.set_bool(modifier,"use_bone_envelopes",false)?;
        self.set_bool(modifier,"use_deform_preserve_volume",true)?;
        let stack = self.modifiers(object)?;
        let index = stack.iter().position(|&h| h == modifier).ok_or_else(|| ShimError::missing("Armature modifier"))?;
        let target = skin.and_then(|skin| stack.iter().position(|&handle| handle == skin))
            .map_or(0,|skin_index| skin_index + usize::from(index > skin_index));
        self.move_modifier(object,index,target)?;
        self.set_active_modifier(object,before)?;
        Ok(true)
    }
}

fn skin_bone(
    engine: &mut NativeEngine, armature: Handle, name: &str, head: [f32;3], tail: [f32;3],
    parent: Option<Handle>, created: &mut Vec<(Handle,bool)>,
) -> Result<Option<Handle>> {
    let length = glam::Vec3::from_array(tail).distance_squared(glam::Vec3::from_array(head));
    if length <= 1e-12 { return Ok(None); }
    let bone = engine.create_bone_with_roll(armature,name,head,tail,parent,0.0)?;
    created.push((bone,parent.is_some()));
    Ok(Some(bone))
}
