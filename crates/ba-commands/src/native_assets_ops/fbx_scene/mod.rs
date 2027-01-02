//! `bpy.ops.wm.fbx_import` and `import_scene.fbx`: a port of Blender's FBX
//! importer (`io/fbx/importer`), which reads through the same `ufbx`.
mod anim;
mod armature;
mod material;
mod mesh;

use super::files::FileHost;
use super::gltf_scene::decompose;
use super::scene::id_name;
use ba_core::dom::{Handle, Kind, NativeEngine, Result as DomResult, ShimError};
use glam::{DMat3, DMat4, DQuat, DVec3, DVec4, Mat3, Vec3};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Colors {
    None,
    Srgb,
    Linear,
}

/// The operators' properties that change what is built.
#[derive(Clone)]
pub(crate) struct Options {
    /// `import_scene.fbx`, as opposed to the C++ `wm.fbx_import`.
    pub legacy: bool,
    pub global_scale: f64,
    /// `mtl_name_collision_mode` is `REFERENCE_EXISTING`.
    pub reuse_materials: bool,
    pub colors: Colors,
    pub custom_normals: bool,
    pub custom_props: bool,
    pub enum_as_string: bool,
    pub subdivision: bool,
    pub ignore_leaf_bones: bool,
    pub validate_meshes: bool,
    pub use_anim: bool,
    pub anim_offset: f64,
    /// `(axis_forward, axis_up)` when the file's own axes are overridden.
    pub manual_axes: Option<(DVec3, DVec3)>,
    pub bake_space_transform: bool,
    pub image_search: bool,
    pub alpha_decals: bool,
    pub decal_offset: f32,
    pub force_connect_children: bool,
    pub automatic_bone_orientation: bool,
    pub primary_bone_axis: DVec3,
    pub secondary_bone_axis: DVec3,
    pub prepost_rotation: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            legacy: false,
            global_scale: 1.,
            reuse_materials: false,
            colors: Colors::Srgb,
            custom_normals: true,
            custom_props: true,
            enum_as_string: true,
            subdivision: false,
            ignore_leaf_bones: false,
            validate_meshes: true,
            use_anim: true,
            anim_offset: 1.,
            manual_axes: None,
            bake_space_transform: false,
            image_search: false,
            alpha_decals: false,
            decal_offset: 0.,
            force_connect_children: false,
            automatic_bone_orientation: false,
            primary_bone_axis: DVec3::Y,
            secondary_bone_axis: DVec3::X,
            prepost_rotation: true,
        }
    }
}

/// An axis name of the operators' axis enums.
pub(crate) fn axis(name: &str) -> Option<DVec3> {
    Some(match name {
        "X" => DVec3::X,
        "Y" => DVec3::Y,
        "Z" => DVec3::Z,
        "-X" => DVec3::NEG_X,
        "-Y" => DVec3::NEG_Y,
        "-Z" => DVec3::NEG_Z,
        _ => return None,
    })
}

fn dmat(m: &ufbx::Matrix) -> DMat4 {
    DMat4::from_cols(
        DVec4::new(m.m00, m.m10, m.m20, 0.),
        DVec4::new(m.m01, m.m11, m.m21, 0.),
        DVec4::new(m.m02, m.m12, m.m22, 0.),
        DVec4::new(m.m03, m.m13, m.m23, 1.),
    )
}

fn inverse(m: DMat4) -> DMat4 {
    if m.determinant() != 0. { m.inverse() } else { DMat4::IDENTITY }
}

fn vector(v: ufbx::Vec3) -> DVec3 {
    DVec3::new(v.x, v.y, v.z)
}

/// Location, rotation and scale as `BKE_object_apply_mat4` decomposes them.
fn trs(m: DMat4) -> (Vec3, glam::Quat, Vec3) {
    decompose(m.as_mat4())
}

/// Blender's XYZ Euler angles of a rotation: of the two solutions, the one
/// with the smaller sum.
fn euler_xyz(rotation: glam::Quat) -> [f32; 3] {
    let m = Mat3::from_quat(rotation);
    let at = |column: usize, row: usize| m.col(column)[row];
    let cy = at(0, 0).hypot(at(0, 1));
    if cy > 16. * f32::EPSILON {
        let first = [at(1, 2).atan2(at(2, 2)), (-at(0, 2)).atan2(cy), at(0, 1).atan2(at(0, 0))];
        let second = [(-at(1, 2)).atan2(-at(2, 2)), (-at(0, 2)).atan2(-cy), (-at(0, 1)).atan2(-at(0, 0))];
        let size = |e: [f32; 3]| e.iter().map(|v| v.abs()).sum::<f32>();
        if size(first) > size(second) { second } else { first }
    } else {
        [(-at(2, 1)).atan2(at(1, 1)), (-at(0, 2)).atan2(cy), 0.]
    }
}

fn id_of(node: &ufbx::Node) -> u32 {
    node.element.element_id
}

fn name_or<'a>(name: &'a str, fallback: &'a str) -> &'a str {
    if name.is_empty() { fallback } else { name }
}

/// Everything the import has created, keyed by FBX element.
#[derive(Default)]
struct Mapping {
    /// The object of each node element, and the nodes in creation order.
    objects: HashMap<u32, Handle>,
    object_nodes: Vec<u32>,
    imported: Vec<Handle>,
    hidden: HashSet<Handle>,
    parented: HashSet<Handle>,
    shape_keys: HashMap<u32, Handle>,
    materials: HashMap<u32, Handle>,
    bone_armature: HashMap<u32, Handle>,
    /// World to the armature's root, posed and as the node has it.
    armature_pose: HashMap<Handle, DMat4>,
    armature_node: HashMap<Handle, DMat4>,
    blender_bones: HashSet<u32>,
    names: HashMap<u32, String>,
    bind: HashMap<u32, DMat4>,
    lengths: HashMap<u32, f64>,
    /// The rotation each re-oriented bone was turned by.
    corrections: HashMap<u32, DMat4>,
    skinned: HashSet<u32>,
    armature_meshes: HashSet<Handle>,
    /// One image per texture file.
    images: HashMap<PathBuf, Handle>,
}

struct Import<'a> {
    engine: &'a mut NativeEngine,
    files: &'a dyn FileHost,
    dir: PathBuf,
    options: Options,
    scene: &'a ufbx::Scene,
    /// Turns the converted scene when the file's axes are overridden.
    correction: DMat4,
    /// Node matrices without pre- and post-rotations, when those are unused.
    worlds: HashMap<u32, DMat4>,
    map: Mapping,
    written_meshes: Vec<ba_core::dom::WrittenMesh>,
    warnings: Vec<String>,
}

/// Import the file at `path` (already resolved by the host) as Blender does.
pub(crate) fn import(
    engine: &mut NativeEngine,
    files: &dyn FileHost,
    path: &Path,
    options: Options,
) -> Result<Vec<String>, String> {
    if options.legacy && !options.automatic_bone_orientation
        && options.primary_bone_axis.dot(options.secondary_bone_axis).abs() == 1.
    {
        return Err("Invalid axis arguments passed, cannot use up/forward on the same axis".into());
    }
    let io = ba_core::dom::file_phase("fbx.read");
    let bytes = files.read_input(path).map_err(|e| e.message)?;
    drop(io);
    let decode = ba_core::dom::file_phase("fbx.decode");
    let camera_axes = ufbx::CoordinateAxes {
        right: ufbx::CoordinateAxis::PositiveX,
        up: ufbx::CoordinateAxis::PositiveY,
        front: ufbx::CoordinateAxis::PositiveZ,
    };
    let load = ufbx::LoadOpts {
        evaluate_skinning: false,
        evaluate_caches: false,
        load_external_files: false,
        clean_skin_weights: true,
        use_blender_pbr_material: true,
        geometry_transform_handling: ufbx::GeometryTransformHandling::ModifyGeometry,
        pivot_handling: ufbx::PivotHandling::AdjustToRotationPivot,
        space_conversion: if options.bake_space_transform {
            ufbx::SpaceConversion::ModifyGeometry
        } else {
            ufbx::SpaceConversion::AdjustTransforms
        },
        target_axes: ufbx::CoordinateAxes::right_handed_z_up(),
        target_unit_meters: 1. / options.global_scale,
        target_camera_axes: camera_axes,
        target_light_axes: camera_axes,
        ..Default::default()
    };
    let scene = ufbx::load_memory(&bytes, load)
        .map_err(|e| format!("cannot read FBX: {}", e.description.as_ref() as &str))?;
    drop(decode);
    let _install = ba_core::dom::file_phase("fbx.install");
    let correction = options.manual_axes.map_or(DMat4::IDENTITY, |(forward, up)| {
        // `axis_conversion` of the given axes to Blender's (forward Y, up Z),
        // in place of the conversion `ufbx` took from the file.
        let from = DMat3::from_cols(forward.cross(up), forward, up);
        let root = scene.metadata.root_rotation;
        let file = DQuat::from_xyzw(root.x, root.y, root.z, root.w);
        DMat4::from_mat3(from.transpose()) * DMat4::from_quat(file).inverse()
    });
    let dir = path.parent().map_or_else(PathBuf::new, Path::to_owned);
    engine
        .transaction(|engine| {
            engine.defer_edit_no_flush(|engine| {
                let mut import = Import {
                    engine,
                    files,
                    dir,
                    options,
                    scene: &scene,
                    correction,
                    worlds: HashMap::new(),
                    map: Mapping::default(),
                    written_meshes: Vec::new(),
                    warnings: Vec::new(),
                };
                import.run()?;
                import.engine.record_imported_meshes(import.written_meshes);
                Ok::<_, ShimError>(import.warnings)
            })
        })
        .map_err(|e| e.to_string())
}

impl Import<'_> {
    fn run(&mut self) -> DomResult<()> {
        let scene = self.engine.active_scene()?;
        // `import_globals`: the scene takes the file's frame rate.
        let fps = self.scene.settings.frames_per_second;
        if fps > 0. {
            let base = fps.round().max(1.);
            self.engine.set_json(scene, "render.fps", json!(base as i64))?;
            self.engine.set_json(scene, "render.fps_base", json!(base / fps))?;
        }
        self.materials()?;
        armature::import(self)?;
        mesh::import(self)?;
        self.cameras()?;
        self.lights()?;
        self.empties()?;
        if self.options.use_anim {
            let number = |engine: &NativeEngine, path: &str| {
                engine.get_json(scene, path).ok().and_then(|v| v.as_f64())
            };
            let frames = number(self.engine, "render.fps").unwrap_or(24.)
                / number(self.engine, "render.fps_base").unwrap_or(1.);
            anim::import(self, frames)?;
        }
        self.setup_hierarchy()?;
        let collection = self.engine.active_collection()?;
        for &object in &self.map.imported {
            self.engine.link_object(collection, object)?;
        }
        let selected: Vec<Handle> = self.map.imported.iter().copied()
            .filter(|object| !self.map.hidden.contains(object))
            .collect();
        let active = selected.last().copied();
        self.engine.select(&selected, active)?;
        Ok(())
    }

    fn check_budget(&self) -> DomResult<()> {
        #[cfg(feature = "script")]
        if crate::native_script_ops::budget_expired() {
            return Err(ShimError::invalid("import timed out (timeout_ms budget exceeded)"));
        }
        Ok(())
    }

    fn warn(&mut self, message: String) {
        if !self.warnings.contains(&message) {
            self.warnings.push(message);
        }
    }

    /// The node's parent-relative matrix.
    fn local(&mut self, node: &ufbx::Node) -> DMat4 {
        let parent = node.parent.as_ref().map(|p| &**p);
        if self.options.prepost_rotation {
            let local = dmat(&node.node_to_parent);
            return if node.node_depth == 1 { self.correction * local } else { local };
        }
        match parent {
            Some(parent) => inverse(self.world(parent)) * self.world(node),
            None => self.world(node),
        }
    }

    fn world(&mut self, node: &ufbx::Node) -> DMat4 {
        if node.is_root {
            return dmat(&node.node_to_world);
        }
        if self.options.prepost_rotation {
            return self.correction * dmat(&node.node_to_world);
        }
        if let Some(&world) = self.worlds.get(&id_of(node)) {
            return world;
        }
        let (parent_world, parent_is_root) = match node.parent.as_ref() {
            Some(parent) => (self.world(parent), parent.is_root),
            None => (DMat4::IDENTITY, true),
        };
        let mut local = dmat(&node.node_to_parent);
        if let Some(rotation) = local_rotation_without_prepost(node) {
            let translation = local.w_axis.truncate();
            let (scale, _, _) = local.to_scale_rotation_translation();
            local = DMat4::from_scale_rotation_translation(scale, rotation, translation);
        }
        let mut world = parent_world * local;
        if parent_is_root {
            world = self.correction * world;
        }
        self.worlds.insert(id_of(node), world);
        world
    }

    fn geometry_world(&mut self, node: &ufbx::Node) -> DMat4 {
        self.world(node) * dmat(&node.geometry_to_node)
    }

    fn bind_matrix(&mut self, node: &ufbx::Node) -> DMat4 {
        match self.map.bind.get(&id_of(node)) {
            Some(&bind) => bind,
            None => self.geometry_world(node),
        }
    }

    fn legacy_bake_unit(&self) -> f64 {
        if self.options.legacy && self.options.bake_space_transform {
            self.scene.metadata.geometry_scale
        } else {
            1.
        }
    }

    fn unbaked_world(&self, matrix: DMat4) -> DMat4 {
        let unit = self.legacy_bake_unit();
        if unit == 1. { matrix } else { matrix * DMat4::from_scale(DVec3::splat(unit)) }
    }

    fn bone_bind_matrix(&mut self, node: &ufbx::Node) -> DMat4 {
        let bind = self.bind_matrix(node);
        self.unbaked_world(bind)
    }

    fn bone_local(&self, matrix: DMat4) -> DMat4 {
        let unit = self.legacy_bake_unit();
        if unit == 1. { matrix } else {
            DMat4::from_scale(DVec3::splat(unit.recip())) * self.unbaked_world(matrix)
        }
    }

    /// The bind matrix relative to the parent's.
    fn local_bind_matrix(&mut self, node: &ufbx::Node, world_to_armature: DMat4) -> DMat4 {
        let own = self.bone_bind_matrix(node);
        let parent = match node.parent.as_ref() {
            Some(parent) if !parent.is_root => inverse(self.bone_bind_matrix(parent)),
            _ => world_to_armature,
        };
        parent * own
    }

    /// The axis part of the legacy importer's `global_matrix`, which
    /// `bake_space_transform` moves from object transforms into mesh data.
    fn bake_turn(&self) -> Option<DMat4> {
        (self.options.legacy && self.options.bake_space_transform).then(|| {
            let root = self.scene.metadata.root_rotation;
            self.correction * DMat4::from_quat(DQuat::from_xyzw(root.x, root.y, root.z, root.w))
        })
    }

    /// Blender bakes mesh and empty data, but keeps the unit conversion on
    /// lights, cameras and armatures. Adjust both sides of a local transform.
    fn object_bake_basis(&self, node: &ufbx::Node, matrix: DMat4, world: bool) -> DMat4 {
        let Some(turn) = self.bake_turn() else { return matrix };
        let unit = self.legacy_bake_unit();
        let unbaked = |node: &ufbx::Node| {
            !node.is_root && (node.camera.is_some() || node.light.is_some()
                || node.bone.is_some() || armature::needs_armature(node)
                || self.map.blender_bones.contains(&id_of(node)))
        };
        let matrix = if unbaked(node) { self.unbaked_world(matrix) } else { matrix * turn.transpose() };
        // A root child's conversion is already part of its world matrix.
        match node.parent.as_ref() {
            Some(parent) if !world && unbaked(parent) => {
                DMat4::from_scale(DVec3::splat(unit.recip())) * matrix
            }
            Some(parent) if !world && !parent.is_root => turn * matrix,
            _ => matrix,
        }
    }

    /// A bone's pose relative to its rest, `calc_bone_pose_matrix`.
    fn pose_matrix(&self, node: &ufbx::Node, local: DMat4, inverse_bind: DMat4) -> DMat4 {
        // Bones ignoring the parent scale come back with the global scale applied.
        let unscaled = local * DMat4::from_scale(DVec3::splat(1. / node.adjust_post_scale));
        let basis = inverse_bind * unscaled;
        match self.map.corrections.get(&id_of(node)) {
            Some(&turn) => turn.transpose() * basis * turn,
            None => basis,
        }
    }

    fn apply_matrix(&mut self, object: Handle, matrix: DMat4) -> DomResult<()> {
        let (location, rotation, scale) = trs(matrix);
        self.engine.set_vec(object, "location", &location.to_array())?;
        self.engine.set_vec(object, "rotation_euler", &euler_xyz(rotation))?;
        self.engine.set_vec(object, "scale", &scale.to_array())
    }

    /// `node_matrix_to_obj`, parenting objects below a bone to its tail.
    fn place(&mut self, node: &ufbx::Node, object: Handle) -> DomResult<()> {
        let world = node.node_depth < 2;
        let base = if world { self.world(node) } else { self.local(node) };
        let mut matrix = self.object_bake_basis(node, base * dmat(&node.geometry_to_node), world);
        if !self.map.parented.contains(&object)
            && let Some(parent) = node.parent.as_ref()
            && self.map.blender_bones.contains(&id_of(parent))
            && let Some(&armature) = self.map.bone_armature.get(&id_of(parent))
        {
            let mut bone = id_of(parent);
            let length = self.map.lengths.get(&bone).copied().unwrap_or(0.);
            let offset = DMat4::from_translation(DVec3::new(0., -length, 0.));
            if self.map.blender_bones.contains(&id_of(node)) {
                // A node that is itself a bone carries its object at the tail.
                bone = id_of(node);
                matrix = offset;
            } else {
                if let Some(&turn) = self.map.corrections.get(&bone) {
                    matrix = turn.transpose() * matrix;
                }
                matrix = offset * matrix;
            }
            self.engine.set_ptr(object, "parent", Some(armature))?;
            self.engine.set_str(object, "parent_type", "BONE")?;
            let name = self.map.names.get(&bone).cloned().unwrap_or_default();
            self.engine.set_str(object, "parent_bone", &name)?;
            self.map.parented.insert(object);
        }
        self.apply_matrix(object, matrix)
    }

    /// Register a node's object, hidden as the node is.
    fn add_object(&mut self, node: &ufbx::Node, object: Handle) -> DomResult<()> {
        if !node.visible {
            self.engine.set_json(object, "hide_viewport", json!(true))?;
            self.map.hidden.insert(object);
        }
        self.map.objects.insert(id_of(node), object);
        self.map.object_nodes.push(id_of(node));
        self.map.imported.push(object);
        Ok(())
    }

    fn new_object(&mut self, name: &str, fallback: &str, data: Option<Handle>) -> DomResult<Handle> {
        let unique = id_name(self.engine, name_or(name, fallback), fallback);
        self.engine.create_unlinked_object(&unique, data)
    }

    fn new_data(&mut self, kind: Kind, name: &str, fallback: &str) -> DomResult<Handle> {
        let unique = id_name(self.engine, name_or(name, fallback), fallback);
        self.engine.create(kind, &unique)
    }

    /// The user-defined properties of an element as custom properties.
    fn custom_properties(&mut self, handle: Handle, props: &ufbx::Props) -> DomResult<()> {
        if self.options.custom_props {
            self.user_properties(handle, props)?;
        }
        Ok(())
    }

    fn user_properties(&mut self, handle: Handle, props: &ufbx::Props) -> DomResult<()> {
        for prop in &props.props {
            if !prop.flags.has_any(ufbx::PropFlags::USER_DEFINED) {
                continue;
            }
            let name: &str = &prop.name;
            let text: &str = &prop.value_str;
            let real = prop.value_vec4;
            let value = match prop.type_ {
                ufbx::PropType::Boolean => json!(prop.value_int != 0),
                ufbx::PropType::Integer => {
                    // An "enum" holds its names as a `~` separated string.
                    let label = (self.options.enum_as_string
                        && prop.flags.has_any(ufbx::PropFlags::VALUE_STR)
                        && !text.is_empty())
                    .then(|| {
                        text.split('~').take_while(|s| !s.is_empty())
                            .nth(usize::try_from(prop.value_int).ok()?)
                            .map(|s| s.trim().to_owned())
                    })
                    .flatten();
                    label.map_or_else(|| json!(prop.value_int), Value::String)
                }
                ufbx::PropType::Number => json!(real.x),
                ufbx::PropType::String if name == "UDP3DSMAX" => {
                    // 3ds Max packs its user properties as `name=value` lines.
                    for (key, value) in text.lines().take_while(|l| !l.is_empty()).filter_map(|l| l.split_once('=')) {
                        self.set_property(handle, key.trim(), json!(value.trim()))?;
                    }
                    continue;
                }
                ufbx::PropType::String => json!(text),
                ufbx::PropType::Vector | ufbx::PropType::Color => json!([real.x, real.y, real.z]),
                // Blender writes the third component twice.
                ufbx::PropType::ColorWithAlpha => json!([real.x, real.y, real.z, real.z]),
                _ => continue,
            };
            self.set_property(handle, name, value)?;
        }
        Ok(())
    }

    fn set_property(&mut self, handle: Handle, name: &str, value: Value) -> DomResult<()> {
        if let Err(error) = self.engine.idprop_set(handle, name, value) {
            self.warn(format!("custom property '{name}' was not set: {error}"));
        }
        Ok(())
    }

    fn materials(&mut self) -> DomResult<()> {
        let scene = self.scene;
        for source in &scene.materials {
            self.check_budget()?;
            let name: &str = &source.element.name;
            let existing = if self.options.reuse_materials {
                self.engine.find(Kind::Material, name).ok()
            } else {
                None
            };
            let handle = match existing {
                Some(handle) => handle,
                None => {
                    let handle = material::create(self, source)?;
                    self.custom_properties(handle, &source.element.props)?;
                    handle
                }
            };
            self.map.materials.insert(source.element.element_id, handle);
        }
        Ok(())
    }

    fn cameras(&mut self) -> DomResult<()> {
        let scene = self.scene;
        for camera in &scene.cameras {
            let Some(node) = camera.element.instances.first() else { continue };
            let node: &ufbx::Node = node;
            let name: &str = &camera.element.name;
            let node_name: &str = &node.element.name;
            // MotionBuilder's viewport cameras are not objects.
            if node.node_depth == 1
                && node.children.is_empty()
                && &*scene.metadata.original_application.name == "MotionBuilder"
                && node_name == name
                && matches!(node_name, "Producer Perspective" | "Producer Front" | "Producer Back"
                    | "Producer Right" | "Producer Left" | "Producer Top" | "Producer Bottom")
            {
                continue;
            }
            let data = self.new_data(Kind::Camera, name, "Camera")?;
            self.custom_properties(data, &camera.element.props)?;
            let real = |key: &str, default: f64| {
                ufbx::find_prop(&camera.element.props, key).map_or(default, |p| p.value_vec4.x)
            };
            let orthographic = camera.projection_mode == ufbx::ProjectionMode::Orthographic;
            self.engine.set_json(data, "type", json!(if orthographic { "ORTHO" } else { "PERSP" }))?;
            let scale = scene.metadata.root_scale;
            self.engine.set_json(data, "dof.focus_distance",
                json!(real("FocusDistance", 10.) * scene.metadata.geometry_scale * scale))?;
            if ufbx::find_prop(&camera.element.props, "UseDepthOfField").is_some_and(|p| p.value_int != 0) {
                self.engine.set_json(data, "dof.use_dof", json!(true))?;
            }
            const M_TO_IN: f64 = 0.039_370_078_7;
            let width = camera.film_size_inch.x / M_TO_IN;
            self.engine.set_json(data, "lens", json!(camera.focal_length_mm))?;
            self.engine.set_json(data, "sensor_width", json!(width))?;
            self.engine.set_json(data, "sensor_height", json!(camera.film_size_inch.y / M_TO_IN))?;
            self.engine.set_json(data, "ortho_scale", json!(real("OrthoZoom", 1.)))?;
            self.engine.set_json(data, "shift_x", json!(real("FilmOffsetX", 0.) / (M_TO_IN * width)))?;
            self.engine.set_json(data, "shift_y", json!(real("FilmOffsetY", 0.) / (M_TO_IN * width)))?;
            self.engine.set_json(data, "clip_start", json!(camera.near_plane * scale))?;
            self.engine.set_json(data, "clip_end", json!(camera.far_plane * scale))?;
            let object = self.new_object(node_name, "Camera", Some(data))?;
            self.add_object(node, object)?;
            self.custom_properties(object, &node.element.props)?;
            self.place(node, object)?;
        }
        Ok(())
    }

    fn lights(&mut self) -> DomResult<()> {
        let scene = self.scene;
        for light in &scene.lights {
            let Some(node) = light.element.instances.first() else { continue };
            let node: &ufbx::Node = node;
            let data = self.new_data(Kind::Light, &light.element.name, "Light")?;
            self.custom_properties(data, &light.element.props)?;
            match light.type_ {
                ufbx::LightType::Directional => self.engine.set_json(data, "type", json!("SUN"))?,
                ufbx::LightType::Spot => {
                    self.engine.set_json(data, "type", json!("SPOT"))?;
                    self.engine.set_json(data, "spot_size", json!(light.outer_angle.to_radians()))?;
                    self.engine.set_json(data, "spot_blend", json!(1. - light.inner_angle / light.outer_angle))?;
                }
                // Area and volume lights stay point lights.
                _ => self.engine.set_json(data, "type", json!("POINT"))?,
            }
            let color = light.color;
            self.engine.set_json(data, "color", json!([color.x, color.y, color.z]))?;
            self.engine.set_json(data, "energy", json!(light.intensity))?;
            let exposure = ufbx::find_prop(&light.element.props, "Exposure").map_or(0., |p| p.value_vec4.x);
            self.engine.set_json(data, "exposure", json!(exposure))?;
            self.engine.set_json(data, "use_shadow", json!(light.cast_shadows))?;
            let object = self.new_object(&node.element.name, "Light", Some(data))?;
            self.add_object(node, object)?;
            self.custom_properties(object, &node.element.props)?;
            self.place(node, object)?;
        }
        Ok(())
    }

    fn empties(&mut self) -> DomResult<()> {
        let scene = self.scene;
        for node in &scene.nodes {
            if node.is_root
                || self.map.blender_bones.contains(&id_of(node))
                || self.map.objects.contains_key(&id_of(node))
            {
                continue;
            }
            if matches!(node.attrib_type, ufbx::ElementType::Camera | ufbx::ElementType::CameraSwitcher)
                && node.node_depth == 1
                && node.children.is_empty()
            {
                continue;
            }
            self.check_budget()?;
            let object = self.new_object(&node.element.name, "Empty", None)?;
            self.add_object(node, object)?;
            self.custom_properties(object, &node.element.props)?;
            self.place(node, object)?;
        }
        Ok(())
    }

    fn setup_hierarchy(&mut self) -> DomResult<()> {
        let scene = self.scene;
        let mut nodes = HashMap::new();
        for node in &scene.nodes {
            nodes.insert(id_of(node), node);
        }
        for id in std::mem::take(&mut self.map.object_nodes) {
            let object = self.map.objects[&id];
            if self.map.parented.contains(&object) {
                continue;
            }
            let parent = nodes.get(&id)
                .and_then(|node| node.parent.as_ref())
                .and_then(|parent| self.map.objects.get(&id_of(parent)).copied());
            if let Some(parent) = parent.filter(|&parent| parent != object) {
                self.engine.set_ptr(object, "parent", Some(parent))?;
                self.map.parented.insert(object);
            }
        }
        Ok(())
    }
}

/// The node's local rotation from `Lcl Rotation` alone, for nodes carrying a
/// pre- or post-rotation.
fn local_rotation_without_prepost(node: &ufbx::Node) -> Option<DQuat> {
    let props = &node.element.props;
    let carries = ["PreRotation", "PostRotation"].iter().any(|name| {
        ufbx::find_prop(props, name)
            .is_some_and(|p| p.value_vec4.x != 0. || p.value_vec4.y != 0. || p.value_vec4.z != 0.)
    });
    if !carries {
        return None;
    }
    let quat = |name: &str, order: ufbx::RotationOrder| {
        let v = ufbx::find_prop(props, name).map_or(DVec3::ZERO, |p| {
            DVec3::new(p.value_vec4.x, p.value_vec4.y, p.value_vec4.z)
        });
        let q = ufbx::euler_to_quat(ufbx::Vec3 { x: v.x, y: v.y, z: v.z }, order);
        DQuat::from_xyzw(q.x, q.y, q.z, q.w)
    };
    let pre = quat("PreRotation", ufbx::RotationOrder::Xyz);
    let post = quat("PostRotation", ufbx::RotationOrder::Xyz);
    let rotation = node.local_transform.rotation;
    let full = DQuat::from_xyzw(rotation.x, rotation.y, rotation.z, rotation.w);
    Some(pre.inverse() * full * post)
}
