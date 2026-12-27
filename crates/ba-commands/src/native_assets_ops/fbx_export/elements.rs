//! The records under `Objects` (`fbx_data_*_elements`).

use super::document::{Exporter, ShapeData};
use super::math::{decompose, degrees, dvec, euler_xyz, matrix_array};
use super::mesh::{self, GeometryInput, custom_properties};
use super::props::{self, P, V};
use super::scene::{ARMATURE, CAMERA, LIGHT, Tag, meshlike};
use super::{ArmatureNode, NameClass};
use ba_core::dom::{Handle, Result, ShimError};
use glam::{Mat4, Vec3};
use std::collections::{HashMap, HashSet};
use ufbx_write::tree::Elem;

/// Blender's node record: id, class name and type.
fn node(id: &'static str, uuid: i64, name: &str, class: &str, kind: &str) -> Elem {
    let mut elem = Elem::new(id);
    elem.add_i64(uuid).add_str(name.name_class(class)).add_str(kind);
    elem
}

impl Exporter<'_, '_> {
    fn number(&self, owner: Handle, path: &str) -> Result<f64> {
        let value = self.engine.get_json(owner, path)?;
        value.as_f64().or_else(|| value.as_bool().map(f64::from)).ok_or_else(|| ShimError::missing(path))
    }

    fn flag(&self, owner: Handle, path: &str) -> Result<bool> {
        Ok(self.engine.get_json(owner, path)?.as_bool().unwrap_or(false))
    }

    fn color(&self, owner: Handle, path: &str) -> Result<[f32; 3]> {
        let value = self.engine.get_json(owner, path)?;
        Ok(std::array::from_fn(|i| value[i].as_f64().unwrap_or(0.0) as f32))
    }

    pub(super) fn empty_element(&mut self, objects: &mut Elem, w: usize) -> Result<()> {
        let wrapper = &self.wrappers.list[w];
        let object = &self.wrappers.objects[wrapper.object];
        let (name, ty, handle, data) = (wrapper.name.clone(), object.ty, object.handle, object.data);
        let uuid = self.uuids.get(&format!("Empty#{}", wrapper.key));
        let mut kind = "Null".to_owned();
        if ty == super::scene::EMPTY
            && let Ok(serde_json::Value::String(custom)) = self.engine.idprop_get(handle, "fbx_type")
            && !custom.is_empty()
        {
            kind = custom;
        }
        let mut elem = node("NodeAttribute", uuid, &name, "NodeAttribute", &kind);
        elem.child_str("TypeFlags", "Null");
        let mut items = self.templates.element("Null").finalize();
        // The object's own properties are on its Model; armature data has no other place.
        if ty == ARMATURE
            && let Some(data) = data
        {
            custom_properties(self.engine, data, &mut items)?;
        }
        elem.children.push(props::properties(items));
        objects.children.push(elem);
        Ok(())
    }

    pub(super) fn light_element(&mut self, objects: &mut Elem, lamp: Handle, key: &str) -> Result<()> {
        let value = self.engine.value(lamp)?;
        let name = value.id_name().to_owned();
        let kind = value.int("type");
        let fbx_type = match kind {
            0 => 0i64,
            1 => 1,
            2 => 2,
            4 => 3,
            _ => 1,
        };
        let mut elem = node("NodeAttribute", self.uuids.get(key), &name, "NodeAttribute", "Light");
        elem.child_i32("GeometryVersion", 124);
        let intensity = self.number(lamp, "energy")? * 100.0 * 2f64.powf(self.number(lamp, "exposure")?);
        let mut color = self.color(lamp, "color")?;
        if self.flag(lamp, "use_temperature")? {
            let temperature = self.color(lamp, "temperature_color")?;
            color = std::array::from_fn(|i| color[i] * temperature[i]);
        }
        let gscale = self.settings.global_scale;
        let mut element = self.templates.element("Light");
        element.set(P::Enum, "LightType", fbx_type);
        element.set(P::Bool, "CastLight", true);
        element.set(P::Color, "Color", color.map(f64::from));
        element.set(P::Number, "Intensity", intensity);
        element.set(P::Enum, "DecayType", 2i64);
        element.set(P::Double, "DecayStart", 25.0 * gscale);
        element.set(P::Bool, "CastShadows", self.flag(lamp, "use_shadow")?);
        element.set(P::Color, "ShadowColor", [0.0; 3]);
        if kind == 2 {
            let size = self.number(lamp, "spot_size")?;
            let blend = self.number(lamp, "spot_blend")? as f32;
            element.set(P::Double, "OuterAngle", size.to_degrees());
            element.set(P::Double, "InnerAngle", (size * f64::from(1.0 - blend)).to_degrees());
        }
        let mut items = element.finalize();
        if self.settings.use_custom_props {
            custom_properties(self.engine, lamp, &mut items)?;
        }
        elem.children.push(props::properties(items));
        objects.children.push(elem);
        Ok(())
    }

    pub(super) fn camera_element(&mut self, objects: &mut Elem, w: usize, key: &str) -> Result<()> {
        let data = self.wrappers.objects[self.wrappers.list[w].object]
            .data
            .ok_or_else(|| ShimError::missing("camera data"))?;
        let name = self.engine.value(data)?.id_name().to_owned();
        let (location, _, _, rotation) = self.wrappers.transform(self.engine, self.settings, w, None)?;
        let matrix = glam::Mat3::from_quat(rotation);
        let up = matrix * Vec3::Y;
        let to = matrix * Vec3::NEG_Z;
        let render = self.render;
        let (width, height) = (render.width, render.height);
        let aspect = width as f64 / height as f64;
        let sensor_width = self.number(data, "sensor_width")?;
        let sensor_height = self.number(data, "sensor_height")?;
        let inch = |mm: f64| mm * ((1.0 / 0.0254) / 1000.0);
        let film_width = inch(sensor_width);
        let film_height = inch(sensor_height);
        let film_aspect = film_width / film_height;
        let offset_x = film_width * self.number(data, "shift_x")?;
        let offset_y = film_aspect * film_height * self.number(data, "shift_y")?;
        let lens = self.number(data, "lens")?;
        let fov = |sensor: f64| 2.0 * ((sensor as f32 / 2.0) / lens as f32).atan();
        let gscale = self.settings.global_scale;
        let clip_start = self.number(data, "clip_start")?;
        let clip_end = self.number(data, "clip_end")?;

        let mut elem = node("NodeAttribute", self.uuids.get(key), &name, "NodeAttribute", "Camera");
        let mut element = self.templates.element("Camera");
        element.set(P::Vector, "Position", dvec(location));
        element.set(P::Vector, "UpVector", dvec(up));
        element.set(P::Vector, "InterestPosition", dvec(location + to));
        element.set(P::Color, "BackgroundColor", [0.0; 3]);
        element.set(P::Bool, "DisplayTurnTableIcon", true);
        element.set(P::Enum, "AspectRatioMode", 2i64);
        element.set(P::Double, "AspectWidth", width as f64);
        element.set(P::Double, "AspectHeight", height as f64);
        element.set(P::Double, "PixelAspectRatio", f64::from(render.pixel_x / render.pixel_y));
        element.set(P::Double, "FilmWidth", film_width);
        element.set(P::Double, "FilmHeight", film_height);
        element.set(P::Double, "FilmAspectRatio", film_aspect);
        element.set(P::Double, "FilmOffsetX", offset_x);
        element.set(P::Double, "FilmOffsetY", offset_y);
        element.set(P::Enum, "ApertureMode", 3i64);
        element.set(P::Enum, "GateFit", 2i64);
        element.set(P::Fov, "FieldOfView", degrees(fov(sensor_width)));
        element.set(P::FovX, "FieldOfViewX", degrees(fov(sensor_width)));
        element.set(P::FovY, "FieldOfViewY", degrees(fov(sensor_height)));
        element.set(P::Double, "FocalLength", lens);
        element.set(P::Double, "SafeAreaAspectRatio", aspect);
        element.set(P::Bool, "UseDepthOfField", self.flag(data, "dof.use_dof")?);
        element.set(P::Double, "FocusDistance", self.number(data, "dof.focus_distance")? * gscale);
        let ortho = self.engine.get_json(data, "type")? == "ORTHO";
        element.set(P::Enum, "CameraProjectionType", i64::from(ortho));
        element.set(P::Double, "OrthoZoom", self.number(data, "ortho_scale")?);
        element.set(P::Double, "NearPlane", clip_start * gscale);
        element.set(P::Double, "FarPlane", clip_end * gscale);
        element.set(P::Enum, "BackPlaneDistanceMode", 1i64);
        element.set(P::Double, "BackPlaneDistance", clip_end * gscale);
        let mut items = element.finalize();
        if self.settings.use_custom_props {
            custom_properties(self.engine, data, &mut items)?;
        }
        elem.children.push(props::properties(items));
        elem.child_str("TypeFlags", "Camera");
        elem.child_i32("GeometryVersion", 124);
        for (id, v) in [("Position", location), ("Up", up), ("LookAt", to)] {
            let child = elem.child(id);
            for c in dvec(v) {
                child.add_f64(c);
            }
        }
        elem.child_i32("ShowInfoOnMoving", 1);
        elem.child_i32("ShowAudio", 0);
        elem.child("AudioColor").add_f64(0.0).add_f64(1.0).add_f64(0.0);
        elem.child_f64("CameraOrthoZoom", 1.0);
        objects.children.push(elem);
        Ok(())
    }

    /// `fbx_data_bindpose_element`: the object's world matrix and the bones'.
    fn bindpose(
        &mut self,
        objects: &mut Elem,
        object: usize,
        mesh: usize,
        armature: Option<(usize, Mat4)>,
        bones: &[usize],
    ) -> Result<(Mat4, HashMap<usize, Mat4>)> {
        let owner = armature.map_or(object, |(arm, _)| arm);
        let mesh_name = self.store.meshes[mesh].name.clone();
        let key = format!("{}|{}|BindPose", self.wrappers.list[owner].key, self.store.meshes[mesh].key());
        let mut pose = node("Pose", self.uuids.get(&key), &mesh_name, "Pose", "BindPose");
        pose.child_str("Type", "BindPose");
        pose.child_i32("Version", 100);
        pose.child_i32("NbPoseNodes", 1 + i32::from(owner != object) + bones.len() as i32);
        let world = self.wrappers.fbx_matrix(self.engine, self.settings, object, false, false, true)?;
        let entry = |pose: &mut Elem, uuid: i64, matrix: Mat4| {
            let record = pose.child("PoseNode");
            record.child_i64("Node", uuid);
            record.child("Matrix").add_f64_array(&matrix_array(matrix));
        };
        let uuid = self.uuids.get(&self.wrappers.list[object].key);
        entry(&mut pose, uuid, world);
        if let Some((arm, matrix)) = armature
            && arm != object
        {
            let uuid = self.uuids.get(&self.wrappers.list[arm].key);
            entry(&mut pose, uuid, matrix);
        }
        let mut bone_worlds = HashMap::new();
        for &bone in bones {
            let matrix = self.wrappers.fbx_matrix(self.engine, self.settings, bone, true, false, true)?;
            bone_worlds.insert(bone, matrix);
            let uuid = self.uuids.get(&self.wrappers.list[bone].key);
            entry(&mut pose, uuid, matrix);
        }
        objects.children.push(pose);
        Ok((world, bone_worlds))
    }

    pub(super) fn mesh_element(&mut self, objects: &mut Elem, w: usize, mesh: usize) -> Result<()> {
        let (engine, settings, store, gathered, templates) =
            (self.engine, self.settings, self.store, self.data, self.templates);
        let data = &store.meshes[mesh];
        let key = data.key();
        let mut geom = node("Geometry", self.uuids.get(&key), &data.name, "Geometry", "Mesh");
        let handle = self.wrappers.objects[self.wrappers.list[w].object].handle;
        let subsurf = if settings.use_subsurf { mesh::subsurf(engine, handle)? } else { None };
        let materials = self.materials_of(w)?;
        let shapes = gathered.shapes.iter().position(|s| s.mesh == mesh);
        let mut element = templates.element("Geometry");
        if settings.use_custom_props
            && let Some(source) = data.props
        {
            custom_properties(engine, source, &mut element.items)?;
        }
        mesh::geometry(
            settings,
            GeometryInput {
                data,
                subsurf,
                materials: &materials,
                material_slots: gathered.mesh_materials.get(&mesh).map(Vec::as_slice),
                has_shapes: shapes.is_some(),
                bake: self.wrappers.use_bake_space_transform(settings, w),
            },
            &mut geom,
            &mut self.warnings,
        )?;
        let mut shape_objects = Elem::new("");
        if let Some(at) = shapes {
            let shape_data: &ShapeData = &gathered.shapes[at];
            let vertex_groups = &data.mesh.vertex_groups;
            let weights = &data.mesh.weights;
            let mut channels = Vec::new();
            for shape in &shape_data.shapes {
                let group = vertex_groups.iter().position(|g| !shape.vgroup.is_empty() && *g == shape.vgroup);
                let full: Vec<f64> = match group {
                    Some(group) => shape
                        .indices
                        .iter()
                        .map(|&v| {
                            weights
                                .get(v as usize)
                                .and_then(|list| list.iter().find(|(g, _)| *g as usize == group))
                                .map_or(0.0, |&(_, weight)| f64::from(weight))
                                * 100.0
                        })
                        .collect(),
                    None => vec![100.0; shape.indices.len()],
                };
                channels.push((shape, full));
                let mut geometry = node("Geometry", self.uuids.get(&shape.geometry), &shape.name, "Geometry", "Shape");
                let items = templates.element("Geometry").finalize();
                geometry.children.push(props::properties(items));
                geometry.child_i32("Version", 100);
                geometry.child("Indexes").add_i32_array(&shape.indices);
                geometry.child("Vertices").add_f64_array(&shape.positions);
                // Unity recalculates shapes whose normals are all zero.
                let mut normals = shape.normals.clone();
                if normals.iter().all(|n| n.abs() < 1.1e-6)
                    && let Some(first) = normals.first_mut()
                {
                    *first = 1.1e-6;
                }
                geometry.child("Normals").add_f64_array(&normals);
                shape_objects.children.push(geometry);
            }
            self.bindpose(&mut shape_objects, w, mesh, None, &[])?;
            let mut deformer = node("Deformer", self.uuids.get(&shape_data.key), &data.name, "Deformer", "BlendShape");
            deformer.child_i32("Version", 100);
            shape_objects.children.push(deformer);
            for (shape, full) in channels {
                let mut channel = node("Deformer", self.uuids.get(&shape.channel), &shape.name, "SubDeformer", "BlendShapeChannel");
                channel.child_i32("Version", 100);
                channel.child_f64("DeformPercent", f64::from(shape.value * 100.0));
                channel.child("FullWeights").add_f64_array(&full);
                shape_objects.children.push(channel);
                element.put(P::Number, &shape.name, &V::D(f64::from(shape.value) * 100.0), true, false);
            }
        }
        let items = element.finalize();
        geom.children.insert(0, props::properties(items));
        objects.children.push(geom);
        objects.children.append(&mut shape_objects.children);
        Ok(())
    }

    /// The `Model` record of an object, instance or bone.
    pub(super) fn model_element(&mut self, objects: &mut Elem, w: usize) -> Result<()> {
        let tag = self.wrappers.list[w].tag;
        let ty = self.wrappers.ty(w);
        let kind = match ty {
            None => "LimbNode",
            Some(ARMATURE) => match self.settings.armature_node {
                ArmatureNode::Root => "Root",
                ArmatureNode::LimbNode => "LimbNode",
                ArmatureNode::Null => "Null",
            },
            Some(ty) if meshlike(ty) => "Mesh",
            Some(LIGHT) => "Light",
            Some(CAMERA) => "Camera",
            _ => "Null",
        };
        let wrapper = &self.wrappers.list[w];
        let (name, key, object) = (wrapper.name.clone(), wrapper.key.clone(), wrapper.object);
        let mut model = node("Model", self.uuids.get(&key), &name, "Model", kind);
        model.child_i32("Version", 232);
        let (location, rotation, scale, _) = self.wrappers.transform(self.engine, self.settings, w, None)?;
        let (hidden, custom_owner) = match tag {
            Tag::Bone { armature, bone } => {
                let bone = &self.wrappers.bones(self.engine, armature)?[bone];
                (bone.flag & (1 << 10) != 0, bone.pose)
            }
            _ => {
                let object = &self.wrappers.objects[object];
                (object.hide_viewport, Some(object.handle))
            }
        };
        let mut element = self.templates.element("Model");
        for (ptype, property, value) in [
            (P::LclTranslation, "Lcl Translation", dvec(location)),
            (P::LclRotation, "Lcl Rotation", rotation.map(degrees)),
            (P::LclScaling, "Lcl Scaling", dvec(scale)),
        ] {
            let animated = self.animated.contains(&(key.clone(), property));
            element.put(ptype, property, &V::D3(value), true, animated);
        }
        element.set(P::Visibility, "Visibility", f64::from(!hidden));
        element.set(P::Integer, "DefaultAttributeIndex", 0i64);
        element.set(P::Enum, "InheritType", 1i64);
        if self.settings.use_custom_props
            && let Some(owner) = custom_owner
        {
            custom_properties(self.engine, owner, &mut element.items)?;
        }
        if kind == "Camera" {
            let (width, height) = (self.render.width as f64, self.render.height as f64);
            element.set(P::Enum, "ResolutionMode", 0i64);
            element.set(P::Double, "AspectW", width);
            element.set(P::Double, "AspectH", height);
            element.set(P::Bool, "ViewFrustum", true);
            element.set(P::Enum, "BackgroundMode", 0i64);
            element.set(P::Bool, "ForegroundTransparent", true);
        }
        let items = element.finalize();
        model.children.push(props::properties(items));
        model.child_i32("MultiLayer", 0);
        model.child_i32("MultiTake", 0);
        model.child("Shading").add_char(1);
        model.child_str("Culling", "CullingOff");
        objects.children.push(model);
        Ok(())
    }

    pub(super) fn armature_elements(&mut self, objects: &mut Elem, arm: usize) -> Result<()> {
        let arm_world = self.wrappers.fbx_matrix(self.engine, self.settings, arm, false, false, true)?;
        let arm_object = self.wrappers.list[arm].object;
        let exported: HashSet<usize> = self.wrappers.exported.iter().copied().collect();
        let mut bones = Vec::new();
        for index in 0..self.wrappers.bones(self.engine, arm_object)?.len() {
            let w = self.wrappers.wrap_bone(self.engine, arm_object, index)?;
            if exported.contains(&w) {
                bones.push((w, index));
            }
        }
        for &(w, index) in &bones {
            let bone = &self.wrappers.armatures[&arm_object][index];
            let (name, radius, handle) = (bone.name.clone(), bone.head_radius, bone.handle);
            let uuid = self.uuids.get(&format!("Data#{}", self.wrappers.list[w].key));
            let mut elem = node("NodeAttribute", uuid, &name, "NodeAttribute", "LimbNode");
            elem.child_str("TypeFlags", "Skeleton");
            let mut element = self.templates.element("Bone");
            element.set(P::Double, "Size", f64::from(radius) * 33.0);
            let mut items = element.finalize();
            if self.settings.use_custom_props {
                custom_properties(self.engine, handle, &mut items)?;
            }
            elem.children.push(props::properties(items));
            objects.children.push(elem);
        }
        let (gathered, store) = (self.data, self.store);
        let Some(skin) = gathered.skins.iter().find(|s| s.armature == arm) else { return Ok(()) };
        let bone_list: Vec<usize> = bones.iter().map(|&(w, _)| w).collect();
        let arm_name = self.wrappers.list[arm].name.clone();
        for entry in &skin.meshes {
            let (mat_obj, bone_worlds) = self.bindpose(objects, entry.object, entry.mesh, Some((arm, arm_world)), &bone_list)?;
            let mut deformer = node("Deformer", self.uuids.get(&entry.key), &arm_name, "Deformer", "Skin");
            deformer.child_i32("Version", 101);
            deformer.child_f64("Link_DeformAcuracy", 50.0);
            objects.children.push(deformer);
            let data = &store.meshes[entry.mesh];
            // Each vertex group's nonzero weights in vertex order.
            let mut groups: Vec<(Vec<i32>, Vec<f64>)> = vec![Default::default(); data.mesh.vertex_groups.len()];
            for (v, list) in data.mesh.weights.iter().enumerate() {
                for &(group, weight) in list {
                    if weight != 0.0
                        && let Some(slot) = groups.get_mut(group as usize)
                    {
                        slot.0.push(v as i32);
                        slot.1.push(f64::from(weight));
                    }
                }
            }
            for (bone, key) in &entry.clusters {
                let name = self.wrappers.list[*bone].name.clone();
                let group = data.mesh.vertex_groups.iter().position(|g| *g == name);
                let mut cluster = node("Deformer", self.uuids.get(key), &name, "SubDeformer", "Cluster");
                cluster.child_i32("Version", 100);
                cluster.child_str("UserData", "").add_str("");
                if let Some((indices, weights)) = group.map(|g| &groups[g])
                    && !indices.is_empty()
                {
                    cluster.child("Indexes").add_i32_array(indices);
                    cluster.child("Weights").add_f64_array(weights);
                }
                let link = bone_worlds.get(bone).copied().unwrap_or(Mat4::IDENTITY);
                cluster
                    .child("Transform")
                    .add_f64_array(&matrix_array(super::math::inverted_safe(link) * mat_obj));
                cluster.child("TransformLink").add_f64_array(&matrix_array(link));
                cluster.child("TransformAssociateModel").add_f64_array(&matrix_array(arm_world));
                objects.children.push(cluster);
            }
        }
        Ok(())
    }

    pub(super) fn leaf_bone_elements(&mut self, objects: &mut Elem) -> Result<()> {
        for leaf in &self.data.leaf_bones {
            let mut elem = node("NodeAttribute", self.uuids.get(&leaf.attr_key), &leaf.name, "NodeAttribute", "LimbNode");
            elem.child_str("TypeFlags", "Skeleton");
            let mut element = self.templates.element("Bone");
            element.set(P::Double, "Size", leaf.size);
            elem.children.push(props::properties(element.finalize()));
            objects.children.push(elem);

            let mut model = node("Model", self.uuids.get(&leaf.node_key), &leaf.name, "Model", "LimbNode");
            model.child_i32("Version", 232);
            let (location, rotation, scale) = decompose(leaf.matrix);
            let rotation = euler_xyz(rotation, None);
            let mut element = self.templates.element("Model");
            element.set(P::LclTranslation, "Lcl Translation", dvec(location));
            element.set(P::LclRotation, "Lcl Rotation", rotation.map(degrees));
            element.set(P::LclScaling, "Lcl Scaling", dvec(scale));
            element.set(P::Visibility, "Visibility", f64::from(!leaf.hide));
            element.set(P::Integer, "DefaultAttributeIndex", 0i64);
            element.set(P::Enum, "InheritType", 1i64);
            model.child_i32("MultiLayer", 0);
            model.child_i32("MultiTake", 0);
            model.child("Shading").add_char(1);
            model.child_str("Culling", "CullingOff");
            model.children.insert(1, props::properties(element.finalize()));
            objects.children.push(model);
        }
        Ok(())
    }

    pub(super) fn material_element(&mut self, objects: &mut Elem, at: usize) -> Result<()> {
        let (handle, ref wrap) = self.data.materials[at];
        let name = self.engine.value(handle)?.id_name().to_owned();
        let uuid = self.uuids.get(&super::document::material_key(&name));
        let mut elem = node("Material", uuid, &name, "Material", "");
        elem.child_i32("Version", 102);
        elem.child_str("ShadingModel", "Phong");
        elem.child_i32("MultiLayer", 0);
        let ambient = self.render.ambient.map(f64::from);
        let base = wrap.base_color.map(f64::from);
        let alpha = f64::from(wrap.alpha);
        let mut element = self.templates.element("Material");
        element.set(P::KString, "ShadingModel", "Phong");
        element.set(P::Color, "DiffuseColor", base);
        element.set(P::Number, "DiffuseFactor", 1.0);
        element.set(P::Color, "EmissiveColor", wrap.emission_color.map(f64::from));
        element.set(P::Number, "EmissiveFactor", f64::from(wrap.emission_strength));
        element.set(P::Color, "AmbientColor", ambient);
        element.set(P::Number, "AmbientFactor", 0.0);
        let transparent = if alpha < 1.0e-5 || alpha > 1.0 - 1.0e-5 { [1.0 - alpha; 3] } else { base };
        element.set(P::Color, "TransparentColor", transparent);
        element.set(P::Number, "TransparencyFactor", 1.0 - alpha);
        element.set(P::Number, "Opacity", alpha);
        element.set(P::Vector3D, "NormalMap", [0.0; 3]);
        element.set(P::Double, "BumpFactor", f64::from(wrap.normalmap_strength));
        element.set(P::Color, "SpecularColor", base);
        element.set(P::Number, "SpecularFactor", f64::from(wrap.specular) / 2.0);
        let shininess = (1.0 - f64::from(wrap.roughness)) * 10.0;
        let shininess = shininess * shininess;
        element.set(P::Number, "Shininess", shininess);
        element.set(P::Number, "ShininessExponent", shininess);
        element.set(P::Color, "ReflectionColor", base);
        element.set(P::Number, "ReflectionFactor", f64::from(wrap.metallic));
        let mut items = element.finalize();
        if self.settings.use_custom_props {
            custom_properties(self.engine, handle, &mut items)?;
        }
        elem.children.push(props::properties(items));
        objects.children.push(elem);
        Ok(())
    }

    pub(super) fn texture_element(&mut self, objects: &mut Elem, at: usize) -> Result<()> {
        let gathered = self.data;
        let texture = &gathered.textures[at];
        let tex = &gathered.materials[texture.material].1.textures[texture.slot].2;
        let image = tex.image;
        let value = self.engine.value(image)?;
        let image_name = value.id_name().to_owned();
        let alpha_mode = value.int("alpha_mode");
        let (absolute, relative) = self.media_path(image)?;
        let uuid = self.uuids.get(&texture.key);
        let mut elem = node("Texture", uuid, texture.property, "Texture", "");
        elem.child_str("Type", "TextureVideoClip");
        elem.child_i32("Version", 202);
        elem.child_str("TextureName", texture.property.name_class("Texture"));
        elem.child_str("Media", image_name.as_str().name_class("Video"));
        elem.child_str("FileName", &absolute);
        elem.child_str("RelativeFilename", &relative);
        let mapping = if tex.texcoords == "ORCO" {
            match tex.projection.as_str() {
                "FLAT" => 1i64,
                "CUBE" | "BOX" => 4,
                "TUBE" => 3,
                "SPHERE" => 2,
                _ => 0,
            }
        } else {
            0
        };
        let wrap_mode = i64::from(tex.extension != "REPEAT");
        let mut element = self.templates.element("TextureFile");
        element.set(P::Enum, "AlphaSource", if alpha_mode == 3 { 0i64 } else { 2 });
        element.set(P::Bool, "PremultiplyAlpha", alpha_mode == 0);
        element.set(P::Enum, "CurrentMappingType", mapping);
        element.set(P::Enum, "WrapModeU", wrap_mode);
        element.set(P::Enum, "WrapModeV", wrap_mode);
        element.set(P::Vector3D, "Translation", tex.translation.map(f64::from));
        element.set(P::Vector3D, "Rotation", tex.rotation.map(|r| -f64::from(r)));
        element.set(P::Vector3D, "Scaling", tex.scale.map(|s| if s != 0.0 { 1.0 / f64::from(s) } else { 1.0 }));
        element.set(P::Bool, "UseMaterial", true);
        element.set(P::Bool, "UseMipMap", false);
        elem.children.push(props::properties(element.finalize()));
        objects.children.push(elem);
        Ok(())
    }

    pub(super) fn video_element(&mut self, objects: &mut Elem, at: usize) -> Result<()> {
        let image = self.data.videos[at].image;
        let name = self.engine.value(image)?.id_name().to_owned();
        let (absolute, relative) = self.media_path(image)?;
        let uuid = self.uuids.get(&super::document::video_key(&name));
        let mut elem = node("Video", uuid, &name, "Video", "Clip");
        elem.child_str("Type", "Clip");
        let mut element = self.templates.element("Video");
        element.set(P::Url, "Path", absolute.as_str());
        let mut items = element.finalize();
        elem.child_i32("UseMipMap", 0);
        elem.child_str("Filename", &absolute);
        elem.child_str("RelativeFilename", &relative);
        if self.settings.embed_textures
            && let Some(content) = self.embedded_content(image, &absolute)?
        {
            elem.child("Content").add_bytes(&content);
        }
        if self.settings.use_custom_props {
            custom_properties(self.engine, image, &mut items)?;
        }
        elem.children.insert(1, props::properties(items));
        objects.children.push(elem);
        Ok(())
    }
}
