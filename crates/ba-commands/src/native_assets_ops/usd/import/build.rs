//! Writing a read [`Plan`](super::Plan) into the document.
use super::super::super::scene::id_name;
use super::material::{Image, Material, MaterialRef};
use super::mesh::Mesh;
use super::optics::{Dome, Volume};
use super::values::{Column, Props};
use super::{Data, ImportOptions, Imported, Item, Plan, geometry, skel};
use ba_core::dom::{
    Handle, Kind, MeshAttributeDomain as Domain, MeshAttributeType, MeshAttributeValues, NativeEngine, Result,
    ShimError, mesh::MeshGeometry,
};
use serde_json::json;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

/// Blender's `BEZT_IPO_LIN`.
const LINEAR: u8 = 1;

/// `(data path, array index, group, interpolation, [frame, value])`.
type Curve = (String, i32, String, u8, Vec<[f32; 2]>);

struct Builder<'a> {
    options: &'a ImportOptions,
    origin: &'a Path,
    scene_scale: f32,
    materials: Vec<Handle>,
    images: Vec<Handle>,
    cache: Option<Handle>,
    datablocks: BTreeMap<String, Vec<String>>,
    warnings: Vec<String>,
    /// Collection Info sockets waiting for the prototype collections.
    instancers: Vec<(usize, Handle)>,
}

fn flat(column: &Column) -> (MeshAttributeType, MeshAttributeValues<'_>) {
    use MeshAttributeType as T;
    use MeshAttributeValues as V;
    match column {
        Column::Float(v) => (T::Float, V::Floats(v)),
        Column::Int8(v) => (T::Int8, V::Ints(v)),
        Column::Int(v) => (T::Int, V::Ints(v)),
        Column::Bool(v) => (T::Bool, V::Ints(v)),
        Column::Float2(v) => (T::Float2, V::Floats(v.as_flattened())),
        Column::Float3(v) => (T::FloatVector, V::Floats(v.as_flattened())),
        Column::Color(v) => (T::FloatColor, V::Floats(v.as_flattened())),
        Column::Quat(v) => (T::Quaternion, V::Floats(v.as_flattened())),
        Column::Matrix(v) => (T::Float4x4, V::Floats(v.as_flattened())),
    }
}

fn missing(what: &str) -> ShimError {
    ShimError::missing(what.to_owned())
}

fn name_of(engine: &NativeEngine, handle: Handle) -> Result<String> {
    Ok(engine.value(handle)?.id_name().to_owned())
}

fn properties(engine: &mut NativeEngine, handle: Handle, properties: &Props) -> Result<()> {
    for (key, value) in properties {
        engine.idprop_set(handle, key, value.clone())?;
    }
    Ok(())
}

/// A socket of `node` by identifier.
fn socket(engine: &NativeEngine, sockets: Vec<Handle>, identifier: &str) -> Result<Handle> {
    for socket in sockets {
        if engine.value(socket)?.string("identifier") == identifier {
            return Ok(socket);
        }
    }
    Err(missing(identifier))
}

fn input(engine: &NativeEngine, node: Handle, identifier: &str) -> Result<Handle> {
    socket(engine, engine.inputs(node)?, identifier)
}

fn output(engine: &NativeEngine, node: Handle, identifier: &str) -> Result<Handle> {
    socket(engine, engine.outputs(node)?, identifier)
}

fn connect(engine: &mut NativeEngine, tree: Handle, from: (Handle, &str), to: (Handle, &str)) -> Result<()> {
    let out = output(engine, from.0, from.1)?;
    let into = input(engine, to.0, to.1)?;
    engine.create_link(tree, from.0, out, to.0, into)?;
    Ok(())
}

/// Bind a new action of linear curves to `target`.
fn action(engine: &mut NativeEngine, target: Handle, slot_kind: &str, name: &str, curves: &[Curve]) -> Result<()> {
    if curves.is_empty() {
        return Ok(());
    }
    let action = engine.create(Kind::Action, &id_name(engine, name, "Action"))?;
    let layer = engine.action_layer_new(action, "Layer")?;
    let strip = engine.action_strip_new(layer, "KEYFRAME")?;
    let target_name = name_of(engine, target)?;
    let slot = engine.action_slot_new(action, slot_kind, &target_name)?;
    let handle = engine.value(slot)?.int("handle") as i32;
    engine.animation_data_create(target)?;
    engine.bind_action(target, Some((action, handle)))?;
    let bag = engine.action_channelbag(strip, slot, true)?.ok_or_else(|| missing("channelbag"))?;
    for curve in engine.action_channelbag_fcurves_bake(bag, curves)? {
        engine.fcurve_update(curve)?;
    }
    Ok(())
}

fn keys(samples: &[(f64, f32)]) -> Vec<[f32; 2]> {
    samples.iter().map(|&(t, v)| [t as f32, v]).collect()
}

fn scalar_curve(path: String, samples: &[(f64, f32)]) -> Curve {
    (path, 0, String::new(), LINEAR, keys(samples))
}

fn escape(name: &str) -> String {
    name.replace('\\', "\\\\").replace('"', "\\\"")
}

impl Builder<'_> {
    fn record(&mut self, engine: &NativeEngine, plural: &str, handle: Handle) -> Result<()> {
        let name = name_of(engine, handle)?;
        self.datablocks.entry(plural.to_owned()).or_default().push(name);
        Ok(())
    }

    fn image(&mut self, engine: &mut NativeEngine, image: &Image) -> Result<()> {
        let name = id_name(engine, &image.name, "Image");
        let handle = match &image.packed {
            Some(bytes) => engine.create_packed_image(&name, &image.filepath, bytes)?,
            None => {
                let handle = engine.create(Kind::Image, &name)?;
                engine.set_image_filepath(handle, &image.filepath)?;
                handle
            }
        };
        if let Some(source) = &image.source_path {
            engine.idprop_set(handle, "usd_source_path", json!(source))?;
        }
        if !image.colorspace.is_empty() {
            engine.set_json(handle, "colorspace_settings.name", json!(image.colorspace))?;
        }
        if let Some((&first, rest)) = image.udim_tiles.split_first() {
            engine.apidata_image_make_tiled(handle)?;
            engine.image_editor_set_tile_number(handle, 0, first)?;
            for &tile in rest {
                engine.image_editor_add_tiles(handle, tile..=tile, "", None)?;
            }
        }
        self.record(engine, "images", handle)?;
        self.images.push(handle);
        Ok(())
    }

    fn material(&mut self, engine: &mut NativeEngine, material: &Material) -> Result<()> {
        let name = id_name(engine, &material.name, "Material");
        let handle = engine.create_bare_material(&name)?;
        if let Some([r, g, b]) = material.diffuse {
            engine.set_json(handle, "diffuse_color", json!([r, g, b, 1.0]))?;
        }
        if let Some(value) = material.metallic {
            engine.set_json(handle, "metallic", json!(value))?;
        }
        if let Some(value) = material.roughness {
            engine.set_json(handle, "roughness", json!(value))?;
        }
        if material.blended {
            engine.set_json(handle, "surface_render_method", json!("BLENDED"))?;
        }
        if material.displacement_both {
            engine.set_json(handle, "displacement_method", json!("BOTH"))?;
        }
        if material.keep && !material.used {
            engine.set_json(handle, "use_fake_user", json!(true))?;
        }
        properties(engine, handle, &material.properties)?;
        if !material.nodes.is_empty() {
            let tree = engine.node_tree(handle)?.ok_or_else(|| missing("material node tree"))?;
            let mut nodes = Vec::with_capacity(material.nodes.len());
            for spec in &material.nodes {
                let node = engine.create_node_at(tree, spec.idname, spec.name, spec.location)?;
                engine.populate_stock_node_sockets(tree, node)?;
                for (key, value) in &spec.props {
                    engine.set_json(node, key, value.clone())?;
                }
                for &(id, value) in &spec.floats {
                    let socket = input(engine, node, id)?;
                    engine.set_socket_float(socket, value)?;
                }
                for &(id, value) in &spec.vectors {
                    let socket = input(engine, node, id)?;
                    engine.set_socket_vector(socket, value)?;
                }
                for &(id, value) in &spec.colors {
                    let socket = input(engine, node, id)?;
                    engine.set_socket_color(socket, value)?;
                }
                if let Some(&image) = spec.image.and_then(|i| self.images.get(i)) {
                    engine.set_ptr(node, "image", Some(image))?;
                }
                nodes.push(node);
            }
            for link in &material.links {
                connect(engine, tree, (nodes[link.from], link.output), (nodes[link.to], link.input))?;
            }
        }
        self.record(engine, "materials", handle)?;
        self.materials.push(handle);
        Ok(())
    }

    /// `dome_light_to_world_material`.
    fn world(&mut self, engine: &mut NativeEngine, dome: &Dome) -> Result<()> {
        let scene = engine.active_scene()?;
        let Some(world) = engine.ptr(scene, "world")? else { return Ok(()) };
        let Some(tree) = engine.node_tree(world)? else { return Ok(()) };
        let (mut out, mut background) = (None, None);
        for node in engine.nodes(tree)? {
            let idname = engine.value(node)?.string("idname").to_owned();
            match idname.as_str() {
                "ShaderNodeOutputWorld" => out = Some(node),
                "ShaderNodeBackground" => background = Some(node),
                _ => {
                    let [x, y] = location(engine, node)?;
                    engine.set_json(node, "location", json!([x, y + 300.0]))?;
                }
            }
        }
        let out = match out {
            Some(node) => node,
            None => stock_node(engine, tree, "ShaderNodeOutputWorld", "World Output", [300.0, 300.0])?,
        };
        let background = match background {
            Some(node) => node,
            None => {
                let [x, y] = location(engine, out)?;
                let node = stock_node(engine, tree, "ShaderNodeBackground", "Background", [x - 200.0, y])?;
                connect(engine, tree, (node, "Background"), (out, "Surface"))?;
                let value = engine.value(world)?;
                let horizon = [value.float("horr"), value.float("horg"), value.float("horb"), 1.0];
                let color = input(engine, node, "Color")?;
                engine.set_socket_color(color, horizon)?;
                node
            }
        };
        let color = input(engine, background, "Color")?;
        for link in engine.links(tree)? {
            if engine.value(link)?.ptr("tosock") == color.old() {
                engine.remove_link(tree, link)?;
            }
        }
        let strength = input(engine, background, "Strength")?;
        engine.set_socket_float(strength, dome.strength)?;
        let Some((image, rotation)) = dome.texture else {
            if let Some([r, g, b]) = dome.color {
                engine.set_socket_color(color, [r, g, b, 1.0])?;
            }
            return Ok(());
        };
        let [mut x, y] = location(engine, background)?;
        let mut target = (background, "Color");
        if let Some(tint) = dome.color {
            x -= 200.0;
            let multiply = stock_node(engine, tree, "ShaderNodeVectorMath", "Vector Math", [x, y])?;
            engine.set_json(multiply, "operation", json!("MULTIPLY"))?;
            let second = input(engine, multiply, "Vector_001")?;
            engine.set_socket_vector(second, tint)?;
            connect(engine, tree, (multiply, "Vector"), target)?;
            target = (multiply, "Vector");
        }
        x -= 400.0;
        let environment = stock_node(engine, tree, "ShaderNodeTexEnvironment", "Environment Texture", [x, y])?;
        connect(engine, tree, (environment, "Color"), target)?;
        x -= 200.0;
        let mapping = stock_node(engine, tree, "ShaderNodeMapping", "Mapping", [x, y])?;
        connect(engine, tree, (mapping, "Vector"), (environment, "Vector"))?;
        x -= 200.0;
        let coordinates = stock_node(engine, tree, "ShaderNodeTexCoord", "Texture Coordinate", [x, y])?;
        connect(engine, tree, (coordinates, "Generated"), (mapping, "Vector"))?;
        if let Some(&image) = image.and_then(|i| self.images.get(i)) {
            engine.set_ptr(environment, "image", Some(image))?;
            let socket = input(engine, mapping, "Rotation")?;
            engine.set_socket_vector(socket, rotation)?;
        }
        Ok(())
    }

    fn cache(&mut self, engine: &mut NativeEngine) -> Result<Handle> {
        if let Some(cache) = self.cache {
            return Ok(cache);
        }
        let file = self.origin.file_name().map(|n| n.to_string_lossy().into_owned());
        let name = id_name(engine, file.as_deref().unwrap_or("USD"), "USD");
        let cache = engine.create(Kind::CacheFile, &name)?;
        let document = engine.file_path();
        let base = Path::new(&document).parent().filter(|p| p.is_absolute());
        let path = match base.and_then(|base| self.origin.strip_prefix(base).ok()) {
            Some(relative) if self.options.relative_path => format!("//{}", relative.to_string_lossy()),
            _ => self.origin.to_string_lossy().into_owned(),
        };
        engine.set_json(cache, "filepath", json!(path))?;
        engine.set_json(cache, "scale", json!(self.scene_scale))?;
        self.record(engine, "cache_files", cache)?;
        self.cache = Some(cache);
        Ok(cache)
    }

    fn data(&mut self, engine: &mut NativeEngine, item: &Item) -> Result<Option<Handle>> {
        let (kind, plural) = match &item.data {
            Data::Empty | Data::Instance(_) => return Ok(None),
            Data::Mesh(_) => (Kind::Mesh, "meshes"),
            Data::Points(_) | Data::Instancer(_) => (Kind::PointCloud, "pointclouds"),
            Data::Curves(_) => (Kind::Curves, "hair_curves"),
            Data::Camera(_) => (Kind::Camera, "cameras"),
            Data::Light(_) => (Kind::Light, "lights"),
            Data::Volume(_) => (Kind::Volume, "volumes"),
            Data::Armature(_) => (Kind::Armature, "armatures"),
        };
        let name = id_name(engine, &item.name, "USD");
        let data = engine.create(kind, &name)?;
        self.record(engine, plural, data)?;
        Ok(Some(data))
    }

    /// Writes the geometry, moving its columns into the document.
    fn mesh(&mut self, engine: &mut NativeEngine, data: Handle, mesh: &mut Mesh) -> Result<()> {
        for slot in &mesh.slots {
            let material = match slot {
                MaterialRef::Planned(i) => *self.materials.get(*i).ok_or_else(|| missing("material"))?,
                MaterialRef::Existing(name) => engine.find(Kind::Material, name)?,
            };
            engine.append_material(data, material)?;
        }
        let faces = mesh.face_count();
        engine.mesh_replace_owned(
            data,
            MeshGeometry {
                positions: std::mem::take(&mut mesh.positions),
                edges: Vec::new(),
                face_offsets: if faces == 0 { Vec::new() } else { std::mem::take(&mut mesh.face_offsets) },
                corner_verts: std::mem::take(&mut mesh.corner_verts),
                uvs: Vec::new(),
                material_indices: std::mem::take(&mut mesh.material_indices),
                sharp_face: if mesh.sharp_faces { vec![true; faces] } else { Vec::new() },
                sharp_edge: Vec::new(),
            },
            true,
        )?;
        for (name, domain, column) in std::mem::take(&mut mesh.attributes) {
            use MeshAttributeType as T;
            let (ty, values) = match column {
                Column::Float(values) => (T::Float, values),
                Column::Float2(values) => (T::Float2, bytemuck::allocation::cast_vec(values)),
                Column::Float3(values) => (T::FloatVector, bytemuck::allocation::cast_vec(values)),
                Column::Color(values) => (T::FloatColor, bytemuck::allocation::cast_vec(values)),
                Column::Quat(values) => (T::Quaternion, bytemuck::allocation::cast_vec(values)),
                Column::Matrix(values) => (T::Float4x4, bytemuck::allocation::cast_vec(values)),
                column => {
                    let (ty, values) = flat(&column);
                    if let Err(error) = engine.mesh_attribute_set(data, &name, domain, ty, values) {
                        self.warnings.push(format!("Attribute '{name}' was not imported: {error}"));
                    }
                    continue;
                }
            };
            if let Err(error) = engine.mesh_attribute_set_owned_floats(data, &name, domain, ty, values) {
                self.warnings.push(format!("Attribute '{name}' was not imported: {error}"));
            }
        }
        if mesh.normals.is_some() || mesh.crease_edges.is_some() {
            let columns = engine.mesh_read_columns(data)?;
            if let Some(normals) = &mesh.normals {
                let (encoded, sharp) = columns
                    .encode_corner_normals(&normals.values, normals.from_vertices)
                    .map_err(|e| ShimError::value(e.to_string()))?;
                engine.mesh_set_packed_corner_normals(data, &encoded)?;
                if sharp.iter().any(|&s| s) {
                    let sharp: Vec<i32> = sharp.iter().map(|&s| i32::from(s)).collect();
                    engine.mesh_attribute_set(
                        data,
                        "sharp_edge",
                        Domain::Edge,
                        MeshAttributeType::Bool,
                        MeshAttributeValues::Ints(&sharp),
                    )?;
                }
            }
            if let Some(creases) = &mesh.crease_edges {
                let specified: rustc_hash::FxHashMap<[i32; 2], f32> = creases.iter()
                    .map(|&([a, b], value)| ([a.min(b), a.max(b)], value))
                    .collect();
                let values = columns.edges.iter()
                    .map(|&[a, b]| specified.get(&[a.min(b), a.max(b)]).copied().unwrap_or(0.0))
                    .collect();
                engine.mesh_attribute_set_owned_floats(
                    data,
                    "crease_edge",
                    Domain::Edge,
                    MeshAttributeType::Float,
                    values,
                )?;
            }
        }
        if let Some(creases) = mesh.crease_verts.take() {
            engine.mesh_attribute_set_owned_floats(
                data,
                "crease_vert",
                Domain::Point,
                MeshAttributeType::Float,
                creases,
            )?;
        }
        for (name, keys) in [
            (&mesh.uv_active, ["active_uv_map_attribute", "default_uv_map_attribute"]),
            (&mesh.color_active, ["active_color_attribute", "default_color_attribute"]),
        ] {
            if let Some(name) = name {
                for key in keys {
                    engine.set_json(data, key, json!(name))?;
                }
            }
        }
        Ok(())
    }

    /// The modifiers, vertex groups and shape keys that live on the object.
    fn deformers(
        &mut self,
        engine: &mut NativeEngine,
        object: Handle,
        data: Handle,
        mesh: &Mesh,
        armatures: &[Handle],
    ) -> Result<()> {
        if let Some(subdivision) = &mesh.subdivision {
            let modifier = engine.create_modifier(object, "SUBSURF", "Subdivision")?;
            engine.set_json(modifier, "uv_smooth", json!(subdivision.uv_smooth))?;
            engine.set_json(modifier, "boundary_smooth", json!(subdivision.boundary_smooth))?;
        }
        let skinning = &mesh.skinning;
        if let Some(keys) = &skinning.keys {
            let basis = engine.shape_key_add(object, "Basis", false)?;
            engine.set_json(basis, "value", json!(0.0))?;
            for (name, positions) in keys {
                let block = engine.shape_key_add(object, name, false)?;
                engine.set_json(block, "value", json!(0.0))?;
                engine.key_block_set_points_flat(block, positions.as_flattened())?;
            }
            if !skinning.key_anim.is_empty() {
                let key = engine.ptr(data, "key")?.ok_or_else(|| missing("shape keys"))?;
                let curves: Vec<Curve> = skinning
                    .key_anim
                    .iter()
                    .filter(|(_, samples)| !samples.is_empty())
                    .map(|(name, samples)| scalar_curve(format!("key_blocks[\"{}\"].value", escape(name)), samples))
                    .collect();
                let name = format!("{}Action", name_of(engine, data)?);
                action(engine, key, "KEY", &name, &curves)?;
            }
        }
        if !skinning.groups.is_empty() {
            engine.vertex_groups_assign_batch(object, &skinning.groups)?;
        }
        if skinning.armature_modifier {
            let modifier = engine.create_modifier(object, "ARMATURE", "Armature")?;
            if let Some(armature) = skinning.armature.and_then(|i| armatures.get(i)) {
                engine.set_ptr(modifier, "object", Some(*armature))?;
            }
        }
        Ok(())
    }

    fn sequence_cache(&mut self, engine: &mut NativeEngine, object: Handle, path: &str) -> Result<()> {
        let cache = self.cache(engine)?;
        let modifier = engine.create_modifier(object, "MESH_SEQUENCE_CACHE", "MeshSequenceCache")?;
        engine.set_ptr(modifier, "cache_file", Some(cache))?;
        engine.set_json(modifier, "object_path", json!(path))?;
        let mut read = vec!["VERT", "POLY"];
        for (on, flag) in [
            (self.options.read_mesh_uvs, "UV"),
            (self.options.read_mesh_colors, "COLOR"),
            (self.options.read_mesh_attributes, "ATTRIBUTES"),
        ] {
            if on {
                read.push(flag);
            }
        }
        engine.set_json(modifier, "read_data", json!(read))?;
        Ok(())
    }

    fn curves(&mut self, engine: &mut NativeEngine, data: Handle, curves: &geometry::Curves) -> Result<()> {
        if curves.sizes.is_empty() {
            return Ok(());
        }
        engine.curves_add(data, &curves.sizes)?;
        for attribute in &curves.attributes {
            let (ty, values) = flat(&attribute.column);
            engine.curves_attribute_typed(data, &attribute.name, attribute.curve, ty, values)?;
        }
        if !curves.custom_knots.is_empty() {
            engine.curves_set_custom_knots(data, &curves.custom_knots)?;
        }
        Ok(())
    }

    fn point_cloud(
        engine: &mut NativeEngine,
        data: Handle,
        count: usize,
        attributes: &[geometry::Attribute],
    ) -> Result<()> {
        let columns: Vec<_> = attributes
            .iter()
            .map(|a| {
                let (ty, values) = flat(&a.column);
                (a.name.as_str(), ty, values)
            })
            .collect();
        engine.pointcloud_set_columns(data, count, &columns)
    }

    fn armature(
        &mut self,
        engine: &mut NativeEngine,
        object: Handle,
        data: Handle,
        armature: &skel::Armature,
    ) -> Result<()> {
        let mut bones: Vec<Option<(Handle, String)>> = armature.bones.iter().map(|_| None).collect();
        // Parents may follow their children in the joint order.
        let mut pending: Vec<usize> = (0..armature.bones.len()).collect();
        while !pending.is_empty() {
            let before = pending.len();
            let mut later = Vec::new();
            for i in pending {
                let bone = &armature.bones[i];
                let parent = match bone.parent {
                    Some(p) => match &bones[p] {
                        Some((handle, _)) => Some(*handle),
                        None => {
                            later.push(i);
                            continue;
                        }
                    },
                    None => None,
                };
                let name = id_name(engine, &bone.name, "Bone");
                let handle = engine.create_bone_with_roll(data, &name, bone.head, bone.tail, parent, bone.roll)?;
                let name = engine.value(handle)?.string("name").to_owned();
                bones[i] = Some((handle, name));
            }
            if later.len() == before {
                break;
            }
            pending = later;
        }
        let Some(pose) = engine.ensure_object_pose(object)? else { return Ok(()) };
        if let Some(channels) = &armature.pose {
            let mut by_name = HashMap::new();
            for channel in engine.collection_items(pose, "bones")? {
                by_name.insert(engine.value(channel)?.string("name").to_owned(), channel);
            }
            for ((location, rotation, scale), bone) in channels.iter().zip(&bones) {
                let Some(&channel) = bone.as_ref().and_then(|(_, name)| by_name.get(name)) else { continue };
                engine.set_vec(channel, "location", location)?;
                engine.set_vec(channel, "rotation_quaternion", rotation)?;
                engine.set_vec(channel, "scale", scale)?;
            }
        }
        let Some((name, frames, channels)) = &armature.action else { return Ok(()) };
        let mut curves = Vec::new();
        for (samples, bone) in channels.iter().zip(&bones) {
            let Some((_, bone)) = bone else { continue };
            let prefix = format!("pose.bones[\"{}\"].", escape(bone));
            let mut push = |property: &str, width: usize, value: &dyn Fn(&skel::Channel, usize) -> f32| {
                for index in 0..width {
                    let keys = frames.iter().zip(samples).map(|(&t, c)| [t as f32, value(c, index)]).collect();
                    curves.push((format!("{prefix}{property}"), index as i32, bone.clone(), LINEAR, keys));
                }
            };
            push("location", 3, &|c, i| c.0[i]);
            push("rotation_quaternion", 4, &|c, i| c.1[i]);
            push("scale", 3, &|c, i| c.2[i]);
        }
        action(engine, object, "OBJECT", name, &curves)?;
        self.record_action(engine, object)
    }

    fn record_action(&mut self, engine: &NativeEngine, owner: Handle) -> Result<()> {
        match engine.bound_action(owner)? {
            Some((action, _)) => self.record(engine, "actions", action),
            None => Ok(()),
        }
    }

    fn volume(engine: &mut NativeEngine, data: Handle, volume: &Volume) -> Result<()> {
        if !volume.filepath.is_empty() {
            engine.set_volume_filepath(data, &volume.filepath)?;
        }
        if let Some([start, duration, offset]) = volume.sequence {
            engine.set_json(data, "is_sequence", json!(true))?;
            engine.set_json(data, "frame_start", json!(start))?;
            engine.set_json(data, "frame_duration", json!(duration))?;
            engine.set_json(data, "frame_offset", json!(offset))?;
        }
        Ok(())
    }

    /// The `Instances` geometry node group of a point instancer.
    fn instances(&mut self, engine: &mut NativeEngine, index: usize, object: Handle) -> Result<()> {
        let tree = engine.create_node_group("Instances", "GeometryNodeTree")?;
        engine.tree_interface_new_socket(tree, "Geometry", "OUTPUT", "NodeSocketGeometry", "")?;
        engine.tree_interface_new_socket(tree, "Geometry", "INPUT", "NodeSocketGeometry", "")?;
        let group_input = engine.create_node_at(tree, "NodeGroupInput", "Group Input", [-400.0, 0.0])?;
        engine.sync_group_node_sockets(group_input, Some(tree))?;
        let group_output = engine.create_node_at(tree, "NodeGroupOutput", "Group Output", [500.0, 0.0])?;
        engine.sync_group_node_sockets(group_output, Some(tree))?;
        let instance = engine.create_node_at(tree, "GeometryNodeInstanceOnPoints", "Instance on Points", [300.0, 0.0])?;
        let pick = input(engine, instance, "Pick Instance")?;
        engine.set_socket_bool(pick, true)?;
        let collection = engine.create_node_at(tree, "GeometryNodeCollectionInfo", "Collection Info", [100.0, -300.0])?;
        let separate = input(engine, collection, "Separate Children")?;
        engine.set_socket_bool(separate, true)?;
        self.instancers.push((index, input(engine, collection, "Collection")?));
        let points = engine.inputs(instance)?;
        let points = socket(engine, points, "Points")?;
        let geometry_in = *engine.outputs(group_input)?.first().ok_or_else(|| missing("group input"))?;
        engine.create_link(tree, group_input, geometry_in, instance, points)?;
        connect(engine, tree, (collection, "Instances"), (instance, "Instance"))?;
        let attributes = [
            ("mask", "BOOLEAN", "NodeSocketBool", "Selection", -100.0),
            ("proto_index", "INT", "NodeSocketInt", "Instance Index", -500.0),
            ("orientation", "QUATERNION", "NodeSocketRotation", "Rotation", -700.0),
            ("scale", "FLOAT_VECTOR", "NodeSocketVector", "Scale", -900.0),
        ];
        for (name, data_type, socket_type, target, y) in attributes {
            let node = engine.create_node_at(tree, "GeometryNodeInputNamedAttribute", name, [100.0, y])?;
            engine.set_json(node, "data_type", json!(data_type))?;
            let field = input(engine, node, "Name")?;
            engine.set_socket_string(field, name)?;
            let mut chosen = None;
            for candidate in engine.outputs(node)? {
                let value = engine.value(candidate)?;
                if value.string("identifier").starts_with("Attribute")
                    && (chosen.is_none() || value.string("idname").starts_with(socket_type))
                {
                    chosen = Some(candidate);
                }
            }
            let out = chosen.ok_or_else(|| missing("named attribute output"))?;
            let into = input(engine, instance, target)?;
            engine.create_link(tree, node, out, instance, into)?;
        }
        let result = output(engine, instance, "Instances")?;
        let geometry_out = *engine.inputs(group_output)?.first().ok_or_else(|| missing("group output"))?;
        engine.create_link(tree, instance, result, group_output, geometry_out)?;
        let modifier = engine.create_modifier(object, "NODES", "GeometryNodes")?;
        engine.set_ptr(modifier, "node_group", Some(tree))?;
        Ok(())
    }

    fn fill(
        &mut self,
        engine: &mut NativeEngine,
        index: usize,
        item: &mut Item,
        objects: &[Handle],
        data: Option<Handle>,
    ) -> Result<()> {
        let object = objects[index];
        engine.set_vec(object, "location", &item.location)?;
        engine.set_vec(object, "rotation_euler", &item.rotation)?;
        engine.set_vec(object, "scale", &item.scale)?;
        if let Some(parent) = item.parent {
            engine.set_ptr(object, "parent", Some(objects[parent]))?;
        }
        if matches!(item.data, Data::Empty) {
            engine.set_json(object, "empty_display_size", json!(0.1))?;
        }
        match (&mut item.data, data) {
            (Data::Mesh(mesh), Some(data)) => {
                self.mesh(engine, data, mesh)?;
                if item.sequence_cache {
                    self.sequence_cache(engine, object, &item.path)?;
                }
                self.deformers(engine, object, data, mesh, objects)?;
            }
            (Data::Points(points), Some(data)) => {
                Self::point_cloud(engine, data, points.count, &points.attributes)?;
                if item.sequence_cache {
                    self.sequence_cache(engine, object, &item.path)?;
                }
            }
            (Data::Curves(curves), Some(data)) => {
                self.curves(engine, data, curves)?;
                if item.sequence_cache {
                    self.sequence_cache(engine, object, &item.path)?;
                }
            }
            (Data::Instancer(instancer), Some(data)) => {
                Self::point_cloud(engine, data, instancer.count, &instancer.attributes)?;
                if item.sequence_cache {
                    self.sequence_cache(engine, object, &item.path)?;
                }
                self.instances(engine, index, object)?;
            }
            (Data::Camera(camera), Some(data)) => {
                for (path, value) in &camera.values {
                    engine.set_json(data, path, value.clone())?;
                }
                let curves: Vec<Curve> = camera
                    .animation
                    .iter()
                    .filter(|(_, samples)| !samples.is_empty())
                    .map(|(path, samples)| scalar_curve((*path).to_owned(), samples))
                    .collect();
                if !curves.is_empty() {
                    let name = format!("{}Action", name_of(engine, data)?);
                    action(engine, data, "CAMERA", &name, &curves)?;
                    self.record_action(engine, data)?;
                }
            }
            (Data::Light(light), Some(data)) => {
                for (path, value) in &light.values {
                    engine.set_json(data, path, value.clone())?;
                }
            }
            (Data::Volume(volume), Some(data)) => Self::volume(engine, data, volume)?,
            (Data::Armature(armature), Some(data)) => self.armature(engine, object, data, armature)?,
            _ => {}
        }
        if let Some(path) = &item.transform_cache {
            let cache = self.cache(engine)?;
            let constraint = engine.create_constraint(object, "TRANSFORM_CACHE", "Transform Cache")?;
            engine.set_ptr(constraint, "cache_file", Some(cache))?;
            engine.set_json(constraint, "object_path", json!(path))?;
        }
        properties(engine, object, &item.properties)?;
        if let Some(data) = data {
            properties(engine, data, &item.data_properties)?;
        }
        Ok(())
    }

    /// A collection under `parent`, holding `objects`.
    fn collection(
        &mut self,
        engine: &mut NativeEngine,
        parent: Handle,
        name: &str,
        objects: impl Iterator<Item = Handle>,
    ) -> Result<Handle> {
        let name = id_name(engine, name, "Collection");
        let collection = engine.create(Kind::Collection, &name)?;
        engine.link_child(parent, collection)?;
        for object in objects {
            engine.link_object(collection, object)?;
        }
        Ok(collection)
    }

    /// `create_proto_collections`: instance and instancer prototypes live in
    /// hidden collections.
    fn prototype_collections(
        &mut self,
        engine: &mut NativeEngine,
        plan: &Plan,
        parent: Handle,
        objects: &[Handle],
    ) -> Result<()> {
        if plan.prototypes.is_empty() && self.instancers.is_empty() {
            return Ok(());
        }
        let all = self.collection(engine, parent, "prototypes", std::iter::empty())?;
        engine.set_json(all, "hide_viewport", json!(true))?;
        engine.set_json(all, "hide_render", json!(true))?;
        let mut prototypes = Vec::with_capacity(plan.prototypes.len());
        for members in &plan.prototypes {
            let members = members.iter().map(|&i| objects[i]);
            prototypes.push(self.collection(engine, all, "proto", members)?);
        }
        for (index, item) in plan.items.iter().enumerate() {
            if let Data::Instance(Some(prototype)) = item.data
                && let Some(&collection) = prototypes.get(prototype)
            {
                engine.set_json(objects[index], "instance_type", json!("COLLECTION"))?;
                engine.set_ptr(objects[index], "instance_collection", Some(collection))?;
            }
        }
        for (index, socket) in std::mem::take(&mut self.instancers) {
            let Data::Instancer(instancer) = &plan.items[index].data else { continue };
            let own = self.collection(engine, all, &plan.items[index].name, std::iter::empty())?;
            let width = instancer.prototypes.len().to_string().len();
            for (i, members) in instancer.prototypes.iter().enumerate() {
                let members = members.iter().map(|&m| objects[m]);
                self.collection(engine, own, &format!("proto_{i:0width$}"), members)?;
            }
            engine.set_ptr(socket, "default_value", Some(own))?;
        }
        Ok(())
    }

    fn write(&mut self, engine: &mut NativeEngine, plan: &mut Plan) -> Result<Vec<(String, Handle, bool)>> {
        for image in &plan.images {
            self.image(engine, image)?;
        }
        if let Some(dome) = &plan.dome {
            self.world(engine, dome)?;
        }
        for material in &plan.materials {
            self.material(engine, material)?;
        }
        let scene = engine.active_scene()?;
        let destination = if self.options.create_collection {
            let parent = engine.ptr(scene, "master_collection")?.ok_or_else(|| missing("scene collection"))?;
            let stem = self.origin.file_stem().map(|n| n.to_string_lossy());
            let display = stem.as_deref().unwrap_or("USD").trim_start_matches(['_', ' ']).replace('_', " ");
            let display = if display.bytes().any(|b| b.is_ascii_uppercase()) {
                display
            } else {
                let mut after_space = true;
                display.chars().map(|ch| {
                    let out = if after_space { ch.to_ascii_uppercase() } else { ch };
                    after_space = ch.is_ascii_whitespace();
                    out
                }).collect()
            };
            Some(self.collection(engine, parent, &display, std::iter::empty())?)
        } else {
            None
        };
        let mut objects = Vec::with_capacity(plan.items.len());
        let mut datas = Vec::with_capacity(plan.items.len());
        for item in &plan.items {
            let data = self.data(engine, item)?;
            let name = id_name(engine, &item.name, "USD");
            let object = if item.prototype {
                engine.create_unlinked_object(&name, data)?
            } else if let Some(collection) = destination {
                let object = engine.create_unlinked_object(&name, data)?;
                engine.link_object(collection, object)?;
                object
            } else {
                engine.create_object(&name, data)?
            };
            objects.push(object);
            datas.push(data);
        }
        for (index, item) in plan.items.iter_mut().enumerate() {
            self.fill(engine, index, item, &objects, datas[index])?;
        }
        let parent = match destination {
            Some(collection) => collection,
            None => engine.active_collection()?,
        };
        self.prototype_collections(engine, plan, parent, &objects)?;
        let selected: Vec<Handle> = plan
            .items
            .iter()
            .zip(&objects)
            .filter(|(item, _)| !item.prototype)
            .map(|(_, &object)| object)
            .collect();
        if !selected.is_empty() {
            engine.select(&selected, selected.last().copied())?;
        }
        if self.options.set_frame_range {
            engine.set_json(scene, "frame_start", json!(plan.frames.0 as i32))?;
            engine.set_json(scene, "frame_end", json!(plan.frames.1 as i32))?;
        }
        let mut result = Vec::with_capacity(objects.len());
        for (item, &object) in plan.items.iter().zip(&objects) {
            let name = name_of(engine, object)?;
            self.datablocks.entry("objects".into()).or_default().push(name.clone());
            result.push((name, object, matches!(item.data, Data::Mesh(_))));
        }
        Ok(result)
    }
}

fn location(engine: &NativeEngine, node: Handle) -> Result<[f32; 2]> {
    let value = engine.get_json(node, "location")?;
    let at = |i: usize| value.get(i).and_then(serde_json::Value::as_f64).unwrap_or(0.0) as f32;
    Ok([at(0), at(1)])
}

fn stock_node(engine: &mut NativeEngine, tree: Handle, idname: &str, name: &str, at: [f32; 2]) -> Result<Handle> {
    let node = engine.create_node_at(tree, idname, name, at)?;
    engine.populate_stock_node_sockets(tree, node)?;
    Ok(node)
}

pub(super) fn build(
    engine: &mut NativeEngine,
    mut plan: Plan,
    origin: &Path,
    options: &ImportOptions,
) -> Result<Imported> {
    let mut builder = Builder {
        options,
        origin,
        scene_scale: plan.scene_scale,
        materials: Vec::with_capacity(plan.materials.len()),
        images: Vec::with_capacity(plan.images.len()),
        cache: None,
        datablocks: BTreeMap::new(),
        warnings: std::mem::take(&mut plan.warnings),
        instancers: Vec::new(),
    };
    let objects = engine.transaction(|engine| engine.defer_edit_no_flush(|engine| builder.write(engine, &mut plan)))?;
    Ok(Imported { objects, datablocks: builder.datablocks, warnings: builder.warnings })
}
