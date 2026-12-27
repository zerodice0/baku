//! `wm.usd_import`: the stage is read into an owned [`Plan`], which `build`
//! then writes to the document in one transaction.

mod build;
mod crate_columns;
mod geometry;
mod material;
mod mesh;
mod optics;
mod skel;
mod values;

use super::super::{flag, invalid};
use ba_blend::mesh::usd::{has_ops, imageable, local_transform, resets_stack, xformable};
use ba_core::dom::{Handle, Kind, NativeEngine};
use ba_protocol::CommandError;
use glam::{DMat3, DMat4, DVec3};
use openusd::{
    sdf,
    usd::{InterpolationType, Prim, PrimPredicate, PrimStatus, Stage},
    vt::Value,
};
use serde_json::Value as Json;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::f64::consts::FRAC_PI_2;
use std::path::Path;
use values::{PropertyMode, Props};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in super::super) enum MaterialPurpose {
    All,
    Preview,
    #[default]
    Full,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in super::super) enum TextureImport {
    None,
    Copy,
    #[default]
    Pack,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in super::super) enum TextureCollision {
    #[default]
    UseExisting,
    Overwrite,
}

/// The Subdivision modifier a `catmullClark` mesh asks for.
pub(super) struct SubdivisionModifier {
    pub uv_smooth: &'static str,
    pub boundary_smooth: &'static str,
}

/// `wm.usd_import`'s properties, with Blender's defaults.
#[derive(Clone, Debug)]
pub(in super::super) struct ImportOptions {
    pub import_guide: bool,
    pub import_proxy: bool,
    pub import_render: bool,
    pub import_visible_only: bool,
    pub import_defined_only: bool,
    pub set_frame_range: bool,
    pub create_collection: bool,
    pub relative_path: bool,
    pub import_subdivision: bool,
    pub support_scene_instancing: bool,
    pub import_all_materials: bool,
    pub import_materials: bool,
    pub import_usd_preview: bool,
    pub set_material_blend: bool,
    pub mtl_purpose: MaterialPurpose,
    pub mtl_name_collision_make_unique: bool,
    pub import_textures_mode: TextureImport,
    pub import_textures_dir: String,
    pub tex_name_collision_mode: TextureCollision,
    pub property_import_mode: PropertyMode,
    pub create_world_material: bool,
    pub merge_parent_xform: bool,
    pub apply_unit_conversion_scale: bool,
    pub scale: f32,
    pub light_intensity_scale: f32,
    pub import_meshes: bool,
    pub import_points: bool,
    pub import_curves: bool,
    pub import_cameras: bool,
    pub import_lights: bool,
    pub import_volumes: bool,
    pub import_shapes: bool,
    pub import_skeletons: bool,
    pub import_blendshapes: bool,
    pub read_mesh_uvs: bool,
    pub read_mesh_colors: bool,
    pub read_mesh_attributes: bool,
    pub prim_path_mask: Option<String>,
}

fn choice<'a>(params: &'a Json, key: &str, default: &'a str, items: &[&str]) -> Result<&'a str, CommandError> {
    let value = match params.get(key) {
        None => return Ok(default),
        Some(value) => value.as_str(),
    };
    value.filter(|v| items.contains(v)).ok_or_else(|| {
        invalid(format!("{key} must be one of {}", items.join(", ")), "Pass one of the listed values.")
    })
}

fn number(params: &Json, key: &str) -> Result<f32, CommandError> {
    match params.get(key) {
        None => Ok(1.0),
        Some(value) => value
            .as_f64()
            .filter(|v| v.is_finite())
            .map(|v| v as f32)
            .ok_or_else(|| invalid(format!("{key} must be a finite number"), "Pass a number.")),
    }
}

impl ImportOptions {
    pub(in super::super) fn from_params(params: &Json) -> Result<Self, CommandError> {
        // `validate_meshes` has nothing to add: invalid faces are always dropped.
        flag(params, "validate_meshes", false)?;
        Ok(Self {
            import_guide: flag(params, "import_guide", false)?,
            import_proxy: flag(params, "import_proxy", false)?,
            import_render: flag(params, "import_render", true)?,
            import_visible_only: flag(params, "import_visible_only", true)?,
            import_defined_only: flag(params, "import_defined_only", true)?,
            set_frame_range: flag(params, "set_frame_range", true)?,
            create_collection: flag(params, "create_collection", false)?,
            relative_path: flag(params, "relative_path", true)?,
            import_subdivision: flag(params, "import_subdivision", false)?,
            support_scene_instancing: flag(params, "support_scene_instancing", true)?,
            import_all_materials: flag(params, "import_all_materials", false)?,
            import_materials: flag(params, "import_materials", true)?,
            import_usd_preview: flag(params, "import_usd_preview", true)?,
            set_material_blend: flag(params, "set_material_blend", true)?,
            mtl_purpose: match choice(params, "mtl_purpose", "MTL_FULL", &["MTL_ALL_PURPOSE", "MTL_PREVIEW", "MTL_FULL"])? {
                "MTL_ALL_PURPOSE" => MaterialPurpose::All,
                "MTL_PREVIEW" => MaterialPurpose::Preview,
                _ => MaterialPurpose::Full,
            },
            mtl_name_collision_make_unique: choice(
                params,
                "mtl_name_collision_mode",
                "MAKE_UNIQUE",
                &["MAKE_UNIQUE", "REFERENCE_EXISTING"],
            )? == "MAKE_UNIQUE",
            import_textures_mode: match choice(params, "import_textures_mode", "IMPORT_PACK", &["IMPORT_NONE", "IMPORT_PACK", "IMPORT_COPY"])? {
                "IMPORT_NONE" => TextureImport::None,
                "IMPORT_COPY" => TextureImport::Copy,
                _ => TextureImport::Pack,
            },
            import_textures_dir: params
                .get("import_textures_dir")
                .and_then(Json::as_str)
                .unwrap_or("//textures/")
                .to_owned(),
            tex_name_collision_mode: if choice(params, "tex_name_collision_mode", "USE_EXISTING", &["USE_EXISTING", "OVERWRITE"])? == "OVERWRITE" {
                TextureCollision::Overwrite
            } else {
                TextureCollision::UseExisting
            },
            property_import_mode: match choice(params, "property_import_mode", "ALL", &["NONE", "USER", "ALL"])? {
                "NONE" => PropertyMode::None,
                "USER" => PropertyMode::User,
                _ => PropertyMode::All,
            },
            create_world_material: flag(params, "create_world_material", true)?,
            merge_parent_xform: flag(params, "merge_parent_xform", true)?,
            apply_unit_conversion_scale: flag(params, "apply_unit_conversion_scale", true)?,
            scale: number(params, "scale")?,
            light_intensity_scale: number(params, "light_intensity_scale")?,
            import_meshes: flag(params, "import_meshes", true)?,
            import_points: flag(params, "import_points", true)?,
            import_curves: flag(params, "import_curves", true)?,
            import_cameras: flag(params, "import_cameras", true)?,
            import_lights: flag(params, "import_lights", true)?,
            import_volumes: flag(params, "import_volumes", true)?,
            import_shapes: flag(params, "import_shapes", true)?,
            import_skeletons: flag(params, "import_skeletons", true)?,
            import_blendshapes: flag(params, "import_blendshapes", true)?,
            read_mesh_uvs: flag(params, "read_mesh_uvs", true)?,
            read_mesh_colors: flag(params, "read_mesh_colors", true)?,
            read_mesh_attributes: flag(params, "read_mesh_attributes", true)?,
            prim_path_mask: params.get("prim_path_mask").and_then(Json::as_str).map(str::to_owned),
        })
    }
}

/// What reading the open stage shares between the prim readers.
struct Reading<'a> {
    pub source: material::Source<'a>,
    pub options: &'a ImportOptions,
    pub materials: material::Collector<'a>,
    pub columns: Option<crate_columns::CrateColumns>,
    pub warnings: Vec<String>,
    pub blender_before_44: bool,
    pub metres_per_unit: f64,
    pub scene_scale: f32,
    pub y_up: bool,
}

enum Data {
    Empty,
    Mesh(Box<mesh::Mesh>),
    Points(geometry::Points),
    Curves(geometry::Curves),
    Camera(optics::Camera),
    Light(optics::Light),
    Volume(optics::Volume),
    Armature(skel::Armature),
    Instancer(optics::Instancer),
    /// An instance of the scene prototype with this index.
    Instance(Option<usize>),
}

/// One object to create.
struct Item {
    pub name: String,
    pub data: Data,
    pub parent: Option<usize>,
    pub location: [f32; 3],
    pub rotation: [f32; 3],
    pub scale: [f32; 3],
    /// The prim path a Mesh Sequence Cache reads.
    pub path: String,
    /// The prim path of an animated transform.
    pub transform_cache: Option<String>,
    pub sequence_cache: bool,
    pub properties: Props,
    pub data_properties: Props,
    /// Lives in a prototype collection only.
    pub prototype: bool,
}

struct Plan {
    /// In Blender's creation order: by name, then prim path.
    pub items: Vec<Item>,
    /// The objects of every scene prototype.
    pub prototypes: Vec<Vec<usize>>,
    pub materials: Vec<material::Material>,
    pub images: Vec<material::Image>,
    pub dome: Option<optics::Dome>,
    pub frames: (f64, f64),
    pub scene_scale: f32,
    pub warnings: Vec<String>,
}

pub(in super::super) struct Imported {
    /// Name and handle of every object, and whether it is a mesh.
    pub objects: Vec<(String, Handle, bool)>,
    pub datablocks: BTreeMap<String, Vec<String>>,
    pub warnings: Vec<String>,
}

pub(in super::super) fn import_stage(
    engine: &mut NativeEngine,
    bytes: impl Into<openusd::ar::AssetBuffer>,
    origin: &Path,
    load: &impl Fn(&str) -> Result<Vec<u8>, String>,
    options: &ImportOptions,
) -> Result<Imported, String> {
    let existing: HashSet<String> = engine
        .items(Kind::Material)
        .into_iter()
        .filter_map(|h| engine.value(h).ok().map(|v| v.id_name().to_owned()))
        .collect();
    let blend_dir = Path::new(&engine.file_path())
        .parent()
        .filter(|p| p.is_absolute())
        .map(Path::to_owned);
    let dir = origin.parent().unwrap_or(Path::new(".")).to_owned();
    let bytes = bytes.into().into_shared();
    let decode = ba_core::dom::file_phase("usd.decode");
    let plan = ba_blend::mesh::usd::with_stage(bytes.clone(), origin, load, move |stage, registry| {
        let source = material::Source { stage, registry, options, dir: &dir, blend_dir: blend_dir.as_deref() };
        let columns = crate_columns::CrateColumns::new(bytes, stage);
        read(source, material::Collector::new(&existing), columns)
    })?;
    drop(decode);
    let _install = ba_core::dom::file_phase("usd.install");
    build::build(engine, plan, origin, options).map_err(|e| e.to_string())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReaderKind {
    Instance,
    Shape,
    Instancer,
    Camera,
    BasisCurves,
    NurbsCurves,
    Mesh,
    Light,
    Volume,
    Skeleton,
    Points,
    Empty,
}

struct Reader {
    prim: Prim,
    type_name: String,
    kind: ReaderKind,
    /// Also carries the transform and properties of its parent Xform.
    merged: bool,
    parent: Option<usize>,
    prototype: bool,
}

fn type_name(prim: &Prim) -> Result<String, String> {
    Ok(prim
        .type_name()
        .map_err(|e| format!("{}: {e}", prim.path()))?
        .map(|t| t.as_str().to_owned())
        .unwrap_or_default())
}

fn is_light(type_name: &str) -> bool {
    matches!(
        type_name,
        "SphereLight" | "DiskLight" | "RectLight" | "CylinderLight" | "PortalLight" | "DistantLight" | "GeometryLight"
    )
}

fn is_dome(type_name: &str) -> bool {
    matches!(type_name, "DomeLight" | "DomeLight_1")
}

fn prim_name(prim: &Prim) -> &str {
    prim.path().name().unwrap_or_default()
}

fn default_children(prim: &Prim, predicate: PrimPredicate) -> Result<Vec<Prim>, String> {
    prim.filtered_children(predicate)
        .map_err(|e| format!("{}: {e}", prim.path()))
}

/// Active, loaded and concrete prims, defined or not.
const UNDEFINED_TOO: PrimPredicate = PrimPredicate::new(
    PrimStatus::ACTIVE.union(PrimStatus::LOADED),
    PrimStatus::ABSTRACT,
);

struct Walk<'a> {
    stage: &'a Stage,
    options: &'a ImportOptions,
    mask: Vec<sdf::Path>,
    /// Point instancer prototype roots, read separately.
    pruned: BTreeSet<sdf::Path>,
    /// The chain of prims Blender's exporter generated.
    skipped: HashSet<sdf::Path>,
    readers: Vec<Reader>,
    domes: Vec<Prim>,
    materials: Vec<sdf::Path>,
}

impl Walk<'_> {
    fn purpose_and_visibility(&self, prim: &Prim, type_name: &str) -> Result<bool, String> {
        let options = self.options;
        if !(options.import_skeletons && type_name == "Skeleton") {
            let allowed = match values::token(prim, "purpose")?.as_deref() {
                Some("guide") => options.import_guide,
                Some("proxy") => options.import_proxy,
                Some("render") => options.import_render,
                _ => true,
            };
            if !allowed {
                return Ok(false);
            }
        }
        if !options.import_visible_only || values::varies(&prim.attribute("visibility")) {
            return Ok(true);
        }
        Ok(values::token(prim, "visibility")?.as_deref() != Some("invisible"))
    }

    fn masked(&self, path: &sdf::Path) -> bool {
        !self.mask.is_empty()
            && !self.mask.iter().any(|m| path.has_prefix(m) || m.has_prefix(path))
    }

    fn instancer_prototypes(&mut self, prim: &Prim) -> Result<(), String> {
        for child in default_children(prim, UNDEFINED_TOO)? {
            let kind = type_name(&child)?;
            if child.is_defined().map_err(|e| e.to_string())?
                && !(imageable(&kind) && self.purpose_and_visibility(&child, &kind)?)
            {
                continue;
            }
            if !self.options.support_scene_instancing && child.path().as_str().starts_with("/__Prototype_") {
                continue;
            }
            if kind == "PointInstancer" {
                let targets = child.relationship("prototypes").targets().map_err(|e| e.to_string())?;
                self.pruned.extend(targets);
            }
            self.instancer_prototypes(&child)?;
        }
        Ok(())
    }

    /// Only a single chain of prims marked as generated by Blender is skipped.
    fn find_generated_prefix(&mut self) -> Result<(), String> {
        let mut prim = self.stage.prim(sdf::Path::abs_root()).map_err(|e| e.to_string())?;
        loop {
            let mut children = default_children(&prim, PrimPredicate::DEFAULT)?;
            if children.len() != 1 {
                return Ok(());
            }
            let Some(child) = children.pop() else { return Ok(()) };
            prim = child;
            let generated = matches!(
                prim.metadata::<Value>("customData").map_err(|e| e.to_string())?,
                Some(Value::Dictionary(data)) if data.get_at("Blender:generated").is_some()
            );
            if !generated {
                return Ok(());
            }
            self.skipped.insert(prim.path().clone());
        }
    }

    fn reader_kind(&self, prim: &Prim, type_name: &str) -> Result<Option<ReaderKind>, String> {
        let options = self.options;
        let kind = if options.support_scene_instancing && prim.is_instance().map_err(|e| e.to_string())? {
            ReaderKind::Instance
        } else if options.import_shapes && geometry::is_shape(type_name) {
            ReaderKind::Shape
        } else {
            match type_name {
                "PointInstancer" => ReaderKind::Instancer,
                "Camera" if options.import_cameras => ReaderKind::Camera,
                "BasisCurves" if options.import_curves => ReaderKind::BasisCurves,
                "NurbsCurves" if options.import_curves => ReaderKind::NurbsCurves,
                "Mesh" if options.import_meshes => ReaderKind::Mesh,
                _ if options.import_lights && is_dome(type_name) => return Ok(None),
                _ if options.import_lights && is_light(type_name) => ReaderKind::Light,
                "Volume" if options.import_volumes => ReaderKind::Volume,
                "Skeleton" if options.import_skeletons => ReaderKind::Skeleton,
                "Points" if options.import_points => ReaderKind::Points,
                _ if imageable(type_name) => ReaderKind::Empty,
                _ => return Ok(None),
            }
        };
        Ok(Some(kind))
    }

    fn merge_with_parent(&mut self, child: usize) -> Result<bool, String> {
        if !self.options.merge_parent_xform {
            return Ok(false);
        }
        let reader = &self.readers[child];
        if reader.merged || matches!(reader.type_name.as_str(), "Xform" | "Scope") {
            return Ok(false);
        }
        let Some(parent) = reader.prim.parent() else { return Ok(false) };
        if type_name(&parent)? != "Xform" || has_ops(&reader.prim, values::now())? {
            return Ok(false);
        }
        self.readers[child].merged = true;
        Ok(true)
    }

    fn collect(&mut self, prim: &Prim, defined_only: bool) -> Result<Option<usize>, String> {
        let root = prim.path().is_abs_root();
        let kind = if root { String::new() } else { type_name(prim)? };
        if imageable(&kind) && !self.purpose_and_visibility(prim, &kind)? {
            return Ok(None);
        }
        if is_dome(&kind) {
            self.domes.push(prim.clone());
        }
        let predicate = if defined_only { PrimPredicate::DEFAULT } else { UNDEFINED_TOO }
            .with_instance_proxies(!self.options.support_scene_instancing);
        let mut children = Vec::new();
        for child in default_children(prim, predicate)? {
            if self.pruned.contains(child.path()) || self.masked(child.path()) {
                continue;
            }
            if let Some(index) = self.collect(&child, defined_only)? {
                children.push(index);
            }
        }
        if root || self.skipped.contains(prim.path()) {
            return Ok(None);
        }
        if let [child] = children[..]
            && self.merge_with_parent(child)?
        {
            return Ok(Some(child));
        }
        if kind == "Material" {
            self.materials.push(prim.path().clone());
            return Ok(None);
        }
        let Some(reader_kind) = self.reader_kind(prim, &kind)? else {
            return Ok(None);
        };
        let index = self.readers.len();
        self.readers.push(Reader {
            prim: prim.clone(),
            type_name: kind,
            kind: reader_kind,
            merged: false,
            parent: None,
            prototype: false,
        });
        for child in children {
            self.readers[child].parent = Some(index);
        }
        Ok(Some(index))
    }
}

/// Whether no ancestor from `prim` up is Xformable.
fn no_xformable_ancestor(prim: Option<Prim>) -> Result<bool, String> {
    let mut current = prim;
    while let Some(p) = current.filter(|p| !p.path().is_abs_root()) {
        if xformable(&type_name(&p)?) {
            return Ok(false);
        }
        current = p.parent();
    }
    Ok(true)
}

/// Both XYZ Euler solutions of a rotation (`mat3_normalized_to_eulo2`); the
/// first has its Y angle within a quarter turn.
pub(super) fn euler_xyz(rotation: DMat3) -> [DVec3; 2] {
    let at = |c: usize, r: usize| rotation.col(c)[r];
    let cy = at(0, 0).hypot(at(0, 1));
    if cy > 16.0 * f64::from(f32::EPSILON) {
        let first = DVec3::new(at(1, 2).atan2(at(2, 2)), (-at(0, 2)).atan2(cy), at(0, 1).atan2(at(0, 0)));
        let second = DVec3::new(
            (-at(1, 2)).atan2(-at(2, 2)),
            (-at(0, 2)).atan2(-cy),
            (-at(0, 1)).atan2(-at(0, 0)),
        );
        [first, second]
    } else {
        [DVec3::new((-at(2, 1)).atan2(at(1, 1)), (-at(0, 2)).atan2(cy), 0.0); 2]
    }
}

/// Location, XYZ Euler rotation and scale as `BKE_object_apply_mat4` finds
/// them.
fn apply_matrix(m: DMat4) -> ([f32; 3], [f32; 3], [f32; 3]) {
    let (location, rotation, size) = skel::decompose(m);
    let [first, second] = euler_xyz(rotation);
    let euler = if first.abs().element_sum() > second.abs().element_sum() { second } else { first };
    (location.as_vec3().to_array(), euler.as_vec3().to_array(), size.as_vec3().to_array())
}

struct Placement {
    matrix: DMat4,
    /// The prim whose animated transform a Transform Cache reads.
    animated: Option<String>,
}

fn placement(reader: &Reader, reading: &Reading<'_>) -> Result<Placement, String> {
    let prim = &reader.prim;
    let parent = if reader.merged { prim.parent() } else { None };
    let moved = parent.as_ref().unwrap_or(prim);
    let skinned = reader.kind == ReaderKind::Mesh
        && reading.options.import_skeletons
        && skel::bound_skeleton(reading.source.stage, prim)?.is_some();
    let (mut matrix, animated) = if skinned {
        let bind = match values::get(prim, "primvars:skel:geomBindTransform")? {
            Some(Value::Matrix4d(m)) => DMat4::from_cols_array(&m.0),
            _ => DMat4::IDENTITY,
        };
        (bind, None)
    } else if !reader.merged && !xformable(&reader.type_name) {
        (DMat4::IDENTITY, None)
    } else {
        let (local, varying) = local_transform(moved, values::now())?;
        (local, varying.then(|| moved.path().as_str().to_owned()))
    };
    let root = !reader.prototype
        && !skinned
        && xformable(&reader.type_name)
        && no_xformable_ancestor(moved.parent())?;
    if root {
        matrix = DMat4::from_scale(DVec3::splat(f64::from(reading.scene_scale))) * matrix;
        if reading.y_up {
            matrix = DMat4::from_rotation_x(FRAC_PI_2) * matrix;
        }
    }
    Ok(Placement { matrix, animated })
}

fn read_data(reader: &Reader, reading: &mut Reading<'_>) -> Result<(Data, bool), String> {
    let prim = &reader.prim;
    Ok(match reader.kind {
        ReaderKind::Mesh => {
            let mesh = mesh::read(prim, reading)?;
            (Data::Mesh(Box::new(mesh)), mesh::time_varying(prim)?)
        }
        ReaderKind::Shape => {
            let mesh = geometry::shape(prim, &reader.type_name, reading)?;
            (Data::Mesh(Box::new(mesh)), geometry::shape_varies(prim)?)
        }
        ReaderKind::Points => (
            Data::Points(geometry::points(prim)?),
            geometry::animated(prim, &["points", "velocities", "widths"])?,
        ),
        ReaderKind::BasisCurves => (
            Data::Curves(geometry::basis_curves(prim, reading)?),
            geometry::animated(prim, &["points", "widths", "velocities"])?,
        ),
        ReaderKind::NurbsCurves => (
            Data::Curves(geometry::nurbs_curves(prim, reading)?),
            geometry::animated(prim, &["points", "widths", "velocities", "pointWeights"])?,
        ),
        ReaderKind::Camera => (Data::Camera(optics::camera(prim, reading)?), false),
        ReaderKind::Light => (Data::Light(optics::light(prim, &reader.type_name, reading)?), false),
        ReaderKind::Volume => (Data::Volume(optics::volume(prim, reading)?), false),
        ReaderKind::Skeleton => (Data::Armature(skel::skeleton(prim, reading)?), false),
        ReaderKind::Instancer => {
            let instancer = optics::instancer(prim)?;
            let varies = instancer.varies;
            (Data::Instancer(instancer), varies)
        }
        ReaderKind::Instance => (Data::Instance(None), false),
        ReaderKind::Empty => (Data::Empty, false),
    })
}

/// The dome light's transform in stage space.
fn stage_transform(prim: &Prim) -> Result<DMat4, String> {
    let mut world = DMat4::IDENTITY;
    let mut current = Some(prim.clone());
    while let Some(p) = current.filter(|p| !p.path().is_abs_root()) {
        if xformable(&type_name(&p)?) {
            world = local_transform(&p, values::now())?.0 * world;
            if resets_stack(&p, values::now())? {
                break;
            }
        }
        current = p.parent();
    }
    Ok(world)
}

fn read(
    source: material::Source<'_>,
    materials: material::Collector<'_>,
    columns: Option<crate_columns::CrateColumns>,
) -> Result<Plan, String> {
    let (stage, options) = (source.stage, source.options);
    stage.set_interpolation(InterpolationType::Held);
    let metadata = |name: &str| stage.stage_metadata(name).map_err(|e| e.to_string());
    let metres_per_unit = metadata("metersPerUnit")?.as_ref().and_then(values::scalar).unwrap_or(0.01);
    let y_up = metadata("upAxis")?.as_ref().and_then(values::text).is_none_or(|axis| axis != "Z");
    let blender_before_44 = metadata("documentation")?
        .as_ref()
        .and_then(values::text)
        .is_some_and(|doc| doc.starts_with("Blender v") && doc.as_str() < "Blender v4.4");
    let mut scene_scale = options.scale;
    if options.apply_unit_conversion_scale {
        scene_scale = (f64::from(scene_scale) * metres_per_unit) as f32;
    }
    let frames = (stage.start_time_code(), stage.end_time_code());
    let mask = options
        .prim_path_mask
        .as_deref()
        .unwrap_or_default()
        .split([',', ';'])
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .filter_map(|p| sdf::Path::try_from(p).ok())
        .collect();
    let mut walk = Walk {
        stage,
        options,
        mask,
        pruned: BTreeSet::new(),
        skipped: HashSet::new(),
        readers: Vec::new(),
        domes: Vec::new(),
        materials: Vec::new(),
    };
    walk.find_generated_prefix()?;
    let pseudo_root = stage.prim(sdf::Path::abs_root()).map_err(|e| e.to_string())?;
    let prototypes = stage.prototypes().map_err(|e| e.to_string())?;
    walk.instancer_prototypes(&pseudo_root)?;
    for path in &prototypes {
        let prim = stage.prim(path.clone()).map_err(|e| e.to_string())?;
        walk.instancer_prototypes(&prim)?;
    }
    walk.collect(&pseudo_root, options.import_defined_only)?;
    // Reader ranges of the scene prototypes.
    let mut scene_prototypes = Vec::new();
    if options.support_scene_instancing {
        for path in &prototypes {
            let prim = stage.prim(path.clone()).map_err(|e| e.to_string())?;
            let start = walk.readers.len();
            walk.collect(&prim, true)?;
            for reader in &mut walk.readers[start..] {
                reader.prototype = true;
            }
            scene_prototypes.push((path.clone(), start..walk.readers.len()));
        }
    }
    let mut instancer_prototypes = HashMap::new();
    for path in walk.pruned.clone() {
        let prim = stage.prim(path.clone()).map_err(|e| e.to_string())?;
        let start = walk.readers.len();
        walk.collect(&prim, false)?;
        for reader in &mut walk.readers[start..] {
            reader.prototype = true;
        }
        instancer_prototypes.insert(path, start..walk.readers.len());
    }

    let mut reading = Reading {
        source,
        options,
        materials,
        columns,
        warnings: Vec::new(),
        blender_before_44,
        metres_per_unit,
        scene_scale,
        y_up,
    };
    let dome = match walk.domes.first() {
        Some(prim) if options.import_lights && options.create_world_material => {
            let world = stage_transform(prim)?;
            Some(optics::dome(prim, &type_name(prim)?, world, &mut reading)?)
        }
        _ => None,
    };
    if options.import_materials && options.import_all_materials {
        for path in &walk.materials {
            reading.materials.add_unbound(&reading.source, path, &mut reading.warnings)?;
        }
    }

    let readers = walk.readers;
    let mut order: Vec<usize> = (0..readers.len()).collect();
    order.sort_by_cached_key(|&i| {
        let prim = &readers[i].prim;
        (prim_name(prim).to_ascii_lowercase(), prim.path().clone())
    });
    let mut position = vec![0; readers.len()];
    for (new, &old) in order.iter().enumerate() {
        position[old] = new;
    }
    let mut items = Vec::with_capacity(readers.len());
    for &old in &order {
        let reader = &readers[old];
        let prim = &reader.prim;
        let (mut data, sequence_cache) = read_data(reader, &mut reading)?;
        if let Data::Instance(slot) = &mut data
            && let Some(path) = prim.prototype().map_err(|e| e.to_string())?
        {
            *slot = scene_prototypes.iter().position(|(p, _)| *p == path);
        }
        if let Data::Instancer(instancer) = &mut data {
            let targets = prim.relationship("prototypes").targets().map_err(|e| e.to_string())?;
            instancer.prototypes = targets
                .iter()
                .map(|path| {
                    instancer_prototypes
                        .get(path)
                        .map(|range| range.clone().map(|i| position[i]).collect())
                        .unwrap_or_default()
                })
                .collect();
        }
        let placed = placement(reader, &reading)?;
        let (location, rotation, scale) = apply_matrix(placed.matrix);
        let mode = options.property_import_mode;
        let mut properties = Vec::new();
        let mut data_properties = Vec::new();
        if reader.merged
            && let Some(parent) = prim.parent()
        {
            properties = values::properties(&parent, mode)?;
        }
        if matches!(data, Data::Empty | Data::Instance(_)) {
            properties.extend(values::properties(prim, mode)?);
        } else {
            data_properties = values::properties(prim, mode)?;
        }
        items.push(Item {
            name: prim_name(prim).to_owned(),
            data,
            parent: reader.parent.map(|p| position[p]),
            location,
            rotation,
            scale,
            path: prim.path().as_str().to_owned(),
            transform_cache: placed.animated,
            sequence_cache,
            properties,
            data_properties,
            prototype: reader.prototype,
        });
    }
    let prototypes = scene_prototypes
        .into_iter()
        .map(|(_, range)| range.map(|i| position[i]).collect())
        .collect();
    reparent_skinned(&mut items, &order, &readers);
    reading
        .warnings
        .extend(stage.composition_errors().into_iter().map(|e| format!("USD composition: {e:?}")));
    let material::Collector { materials, images, .. } = reading.materials;
    Ok(Plan {
        items,
        prototypes,
        materials,
        images,
        dome,
        frames,
        scene_scale,
        warnings: reading.warnings,
    })
}

/// `process_armature_modifiers`: a skinned mesh follows its armature.
fn reparent_skinned(items: &mut [Item], order: &[usize], readers: &[Reader]) {
    let armatures: HashMap<&sdf::Path, usize> = order
        .iter()
        .enumerate()
        .filter(|&(_, &old)| readers[old].kind == ReaderKind::Skeleton)
        .map(|(new, &old)| (readers[old].prim.path(), new))
        .collect();
    for index in 0..items.len() {
        let Data::Mesh(mesh) = &mut items[index].data else { continue };
        if !mesh.skinning.armature_modifier {
            continue;
        }
        let Some(&armature) = mesh.skinning.skeleton.as_ref().and_then(|p| armatures.get(p)) else {
            continue;
        };
        mesh.skinning.armature = Some(armature);
        let mut ancestor = items[armature].parent;
        while ancestor.is_some_and(|a| a != index) {
            ancestor = ancestor.and_then(|a| items[a].parent);
        }
        if ancestor.is_none() && armature != index {
            items[index].parent = Some(armature);
        }
    }
}
