//! The options of `wm.usd_export`, with Blender's defaults.
use crate::native_assets_ops::{flag, invalid};
use ba_protocol::CommandError;
use glam::DVec3;
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Subdivide {
    Ignore,
    Tessellate,
    Match,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum XformMode {
    Trs,
    Tos,
    Matrix,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Textures {
    /// Copied to `textures/` beside the stage.
    New,
    /// Referenced where they are.
    Keep,
    /// Paths of imported USD files are kept, the rest copied.
    Preserve,
}

#[derive(Debug)]
pub(super) struct Options {
    /// `export_animation`: a frame range is sampled.
    pub animation: bool,
    pub hair: bool,
    pub uvmaps: bool,
    pub rename_uvmaps: bool,
    pub normals: bool,
    pub materials: bool,
    pub subdivision: Subdivide,
    pub armatures: bool,
    pub only_deform_bones: bool,
    pub shapekeys: bool,
    pub instancing: bool,
    /// `evaluation_mode` is `RENDER`.
    pub render: bool,
    pub preview_surface: bool,
    pub materialx: bool,
    /// Forward and up axes under `convert_orientation`.
    pub axes: Option<(DVec3, DVec3)>,
    pub up_token: &'static str,
    pub textures: Textures,
    pub overwrite_textures: bool,
    pub relative_paths: bool,
    pub xform: XformMode,
    /// Empty writes the objects at the top level.
    pub root: String,
    pub custom_properties: bool,
    pub namespace: String,
    pub label: String,
    pub description: String,
    pub blender_names: bool,
    pub convert_world: bool,
    pub unicode: bool,
    pub meshes: bool,
    pub lights: bool,
    pub cameras: bool,
    pub curves: bool,
    pub points: bool,
    pub volumes: bool,
    pub triangulate: bool,
    pub quad_method: String,
    pub ngon_method: String,
    /// Longest texture side in a `.usdz`; zero keeps the images.
    pub downscale: u32,
    pub merge_xform: bool,
    pub meters_per_unit: f64,
    pub visible_only: bool,
    pub collection: Option<String>,
}

fn choice<'a>(p: &'a Value, key: &str, default: &'a str, options: &[&str]) -> Result<&'a str, CommandError> {
    let value = match p.get(key) {
        None | Some(Value::Null) => return Ok(default),
        Some(value) => value,
    };
    value
        .as_str()
        .filter(|v| options.contains(v))
        .ok_or_else(|| invalid(format!("Invalid {key}"), format!("Use one of {}.", options.join(", "))))
}

fn string(p: &Value, key: &str, default: &str) -> Result<String, CommandError> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(default.to_owned()),
        Some(value) => value
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| invalid(format!("'{key}' must be a string"), "Pass a string.")),
    }
}

fn axis(name: &str) -> Option<DVec3> {
    Some(match name {
        "X" => DVec3::X,
        "Y" => DVec3::Y,
        "Z" => DVec3::Z,
        "NEGATIVE_X" => DVec3::NEG_X,
        "NEGATIVE_Y" => DVec3::NEG_Y,
        "NEGATIVE_Z" => DVec3::NEG_Z,
        _ => return None,
    })
}

impl Options {
    pub fn read(p: &Value) -> Result<Self, CommandError> {
        const AXES: &[&str] = &["X", "Y", "Z", "NEGATIVE_X", "NEGATIVE_Y", "NEGATIVE_Z"];
        let b = |key, default| flag(p, key, default);
        let subdivision = match choice(p, "export_subdivision", "BEST_MATCH", &["IGNORE", "TESSELLATE", "BEST_MATCH"])? {
            "IGNORE" => Subdivide::Ignore,
            "TESSELLATE" => Subdivide::Tessellate,
            _ => Subdivide::Match,
        };
        let xform = match choice(p, "xform_op_mode", "TRS", &["TRS", "TOS", "MAT"])? {
            "TOS" => XformMode::Tos,
            "MAT" => XformMode::Matrix,
            _ => XformMode::Trs,
        };
        let textures = match choice(p, "export_textures_mode", "NEW", &["KEEP", "PRESERVE", "NEW"])? {
            "KEEP" => Textures::Keep,
            "PRESERVE" => Textures::Preserve,
            _ => Textures::New,
        };
        // Blender's old `export_textures` switch.
        let textures = if b("export_textures", true)? { textures } else { Textures::Keep };
        let forward = choice(p, "export_global_forward_selection", "NEGATIVE_Z", AXES)?;
        let up = choice(p, "export_global_up_selection", "Y", AXES)?;
        let mut axes = None;
        let mut up_token = "Z";
        if b("convert_orientation", false)? {
            let (Some(f), Some(u)) = (axis(forward), axis(up)) else {
                return Err(invalid("invalid USD orientation axis", "Use X, Y, Z or a NEGATIVE_ axis."));
            };
            if f.cross(u).length_squared() == 0. {
                return Err(invalid("USD forward and up axes must differ", "Pick perpendicular axes."));
            }
            axes = Some((f, u));
            up_token = match up {
                "X" => "X",
                "Y" => "Y",
                _ => "Z",
            };
        }
        let units = choice(
            p,
            "convert_scene_units",
            "METERS",
            &["METERS", "KILOMETERS", "CENTIMETERS", "MILLIMETERS", "INCHES", "FEET", "YARDS", "CUSTOM"],
        )?;
        let meters_per_unit = match units {
            "KILOMETERS" => 1000.,
            "CENTIMETERS" => 0.01,
            "MILLIMETERS" => 0.001,
            "INCHES" => 0.0254,
            "FEET" => 0.3048,
            "YARDS" => 0.9144,
            "CUSTOM" => p.get("meters_per_unit").and_then(Value::as_f64).filter(|m| *m > 0.).unwrap_or(1.),
            _ => 1.,
        };
        let downscale = match choice(p, "usdz_downscale_size", "KEEP", &["KEEP", "256", "512", "1024", "2048", "4096", "CUSTOM"])? {
            "KEEP" => 0,
            "CUSTOM" => p
                .get("usdz_downscale_custom_size")
                .and_then(Value::as_u64)
                .map_or(128, |v| v.clamp(64, 16384) as u32),
            size => size.parse().unwrap_or(0),
        };
        let root = string(p, "root_prim_path", "/root")?;
        let root = root.trim_end_matches('/');
        if !root.is_empty() && !root.starts_with('/') {
            return Err(invalid("root_prim_path must be an absolute prim path", "Use e.g. \"/root\", or \"\" for none."));
        }
        let unicode = b("allow_unicode", true)?;
        let root = root
            .split('/')
            .filter(|part| !part.is_empty())
            .fold(String::new(), |mut path, part| {
                path.push('/');
                path.push_str(&super::names::safe(part, unicode));
                path
            });
        // Blender still accepts this property, but exports colors as generic attributes.
        b("export_mesh_colors", true)?;
        // `incremental_frames` saves the layer during the frame loop; the file
        // written at the end is the same.
        Ok(Self {
            animation: false,
            hair: b("export_hair", false)?,
            uvmaps: b("export_uvmaps", true)?,
            rename_uvmaps: b("rename_uvmaps", true)?,
            normals: b("export_normals", true)?,
            materials: b("export_materials", true)?,
            subdivision,
            armatures: b("export_armatures", true)?,
            only_deform_bones: b("only_deform_bones", false)?,
            shapekeys: b("export_shapekeys", true)?,
            instancing: b("use_instancing", false)?,
            render: choice(p, "evaluation_mode", "RENDER", &["RENDER", "VIEWPORT"])? == "RENDER",
            preview_surface: b("generate_preview_surface", true)?,
            materialx: b("generate_materialx_network", false)?,
            axes,
            up_token,
            textures,
            overwrite_textures: b("overwrite_textures", false)?,
            relative_paths: b("relative_paths", true)?,
            xform,
            root,
            custom_properties: b("export_custom_properties", true)?,
            namespace: string(p, "custom_properties_namespace", "userProperties")?,
            label: string(p, "accessibility_label", "")?,
            description: string(p, "accessibility_description", "")?,
            blender_names: b("author_blender_name", true)?,
            convert_world: b("convert_world_material", true)?,
            unicode,
            meshes: b("export_meshes", true)?,
            lights: b("export_lights", true)?,
            cameras: b("export_cameras", true)?,
            curves: b("export_curves", true)?,
            points: b("export_points", true)?,
            volumes: b("export_volumes", true)?,
            triangulate: b("triangulate_meshes", false)?,
            quad_method: string(p, "quad_method", "SHORTEST_DIAGONAL")?,
            ngon_method: string(p, "ngon_method", "BEAUTY")?,
            downscale,
            merge_xform: b("merge_parent_xform", false)?,
            meters_per_unit,
            visible_only: b("visible_only", false)?,
            collection: Some(string(p, "collection", "")?).filter(|c| !c.is_empty()),
        })
    }
}
