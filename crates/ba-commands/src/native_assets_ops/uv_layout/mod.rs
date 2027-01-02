//! Native Blender 5.3 `uv.export_layout` (PNG, SVG, EPS) over `NativeEngine`.

mod eps;
mod fmt;
mod png;
mod svg;

#[cfg(feature = "script")]
use crate::handlers::assets::{Journal, SessionFiles};
#[cfg(feature = "script")]
use crate::native_assets_ops::files::{FileHost, Output};
#[cfg(feature = "script")]
use crate::native_script_ops::HostIoCall;
use ba_core::dom::{Handle, NativeEngine};
#[cfg(feature = "script")]
use ba_protocol::{CommandError, ErrorCode};
use serde_json::Value;
#[cfg(feature = "script")]
use serde_json::json;
use std::io::Write;
use std::path::{Path, PathBuf};

pub(super) type Result<T> = std::result::Result<T, String>;

const BLENDER_VERSION: &str = "5.3.1";
const MAX_TILE_PIXELS: u64 = 64 * 1024 * 1024;
const MAX_EXPORT_PIXELS: u64 = 256 * 1024 * 1024;
const MAX_LAYOUT_TILES: usize = 1024;
const MAX_LAYOUT_SHAPES: usize = 4_000_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tiles {
    None,
    Udim,
    Uv,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Svg,
    Eps,
    Png,
}

impl Mode {
    fn extension(self) -> &'static str {
        match self {
            Self::Svg => "svg",
            Self::Eps => "eps",
            Self::Png => "png",
        }
    }
}

pub struct Face {
    pub uvs: Vec<[f64; 2]>,
    pub color: [f64; 3],
}

pub struct Params {
    pub filepath: String,
    pub export_all: bool,
    pub export_tiles: Tiles,
    pub modified: bool,
    pub mode: Mode,
    pub width: i32,
    pub height: i32,
    pub opacity: f64,
}

impl Params {
    pub fn parse(kwargs: &serde_json::Map<String, Value>) -> Result<Self> {
        let filepath = kwargs
            .get("filepath")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let export_all = kwargs
            .get("export_all")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let export_tiles = match kwargs
            .get("export_tiles")
            .and_then(Value::as_str)
            .unwrap_or("NONE")
        {
            "NONE" => Tiles::None,
            "UDIM" => Tiles::Udim,
            "UV" => Tiles::Uv,
            other => return Err(format!("invalid export_tiles '{other}'")),
        };
        let modified = kwargs
            .get("modified")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let mode = match kwargs.get("mode").and_then(Value::as_str).unwrap_or("PNG") {
            "PNG" => Mode::Png,
            "SVG" => Mode::Svg,
            "EPS" => Mode::Eps,
            other => return Err(format!("invalid mode '{other}'")),
        };
        let (width, height) = match kwargs.get("size").and_then(Value::as_array) {
            Some(arr) if arr.len() >= 2 => (
                arr[0].as_i64().unwrap_or(1024).clamp(8, 32768) as i32,
                arr[1].as_i64().unwrap_or(1024).clamp(8, 32768) as i32,
            ),
            _ => (1024, 1024),
        };
        let opacity = kwargs
            .get("opacity")
            .and_then(Value::as_f64)
            .unwrap_or(0.25)
            .clamp(0.0, 1.0);
        Ok(Self {
            filepath,
            export_all,
            export_tiles,
            modified,
            mode,
            width,
            height,
            opacity,
        })
    }
}

pub(super) fn write_atomically(
    path: &Path,
    write: impl FnOnce(&mut std::fs::File) -> Result<()>,
) -> Result<()> {
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?;
    write(tmp.as_file_mut())?;
    tmp.as_file_mut()
        .flush()
        .map_err(|e| format!("{}: {e}", path.display()))?;
    tmp.persist(path)
        .map_err(|e| format!("{}: {}", path.display(), e.error))?;
    Ok(())
}

fn tile_path(base: &Path, mode: Mode, tiles: Tiles, tile: [i32; 2]) -> PathBuf {
    let ext = mode.extension();
    let filename = base.file_name().unwrap_or_default().to_string_lossy();
    let mut stem = filename.as_ref();
    for extension in [".svg", ".eps", ".png"] {
        if let Some(without) = stem.strip_suffix(extension) {
            stem = without;
            break;
        }
    }
    if let Some((name, suffix)) = stem.rsplit_once('.') {
        let digits = |digits: &str| !digits.is_empty() && digits.bytes().all(|c| c.is_ascii_digit());
        if (tiles == Tiles::Udim && suffix.len() == 4 && digits(suffix))
            || (tiles == Tiles::Uv && suffix.strip_prefix('u').and_then(|s| s.split_once("_v"))
                .is_some_and(|(u, v)| digits(u) && digits(v)))
        {
            stem = name;
        }
    }
    let filename = match tiles {
        Tiles::None => format!("{stem}.{ext}"),
        Tiles::Udim => format!("{stem}.{:04}.{ext}", 1001 + i64::from(tile[0]) + i64::from(tile[1]) * 10),
        Tiles::Uv => format!("{stem}.u{}_v{}.{ext}", i64::from(tile[0]) + 1, i64::from(tile[1]) + 1),
    };
    base.with_file_name(filename)
}

#[cfg(feature = "script")]
pub(crate) fn poll(engine: &NativeEngine, active: Option<Handle>) -> bool {
    active.and_then(|object| engine.ptr(object, "data").ok().flatten())
        .is_some_and(|data| engine.value(data).is_ok_and(|value| value.ty() == "Mesh")
            && engine.mesh_attributes(data).is_ok_and(|attrs| attrs.iter().any(|attr|
                attr.domain == "CORNER" && attr.data_type == "FLOAT2")))
}

fn collect_faces(engine: &NativeEngine, params: &Params, objects: Vec<Handle>) -> Result<Vec<Face>> {
    let mut faces = Vec::new();
    for obj in objects {
        let Ok(Some(data)) = engine.ptr(obj, "data") else {
            continue;
        };
        if !engine.value(data).is_ok_and(|v| v.ty() == "Mesh") {
            continue;
        }
        let slot_colors: Vec<[f64; 3]> = engine
            .material_slots(data)
            .unwrap_or_default()
            .into_iter()
            .map(|opt| {
                opt.and_then(|mh| engine.get_json(mh, "diffuse_color").ok())
                    .and_then(|v| serde_json::from_value::<[f64; 4]>(v).ok())
                    .map(|c| [c[0], c[1], c[2]])
                    .unwrap_or([0.8, 0.8, 0.8])
            })
            .collect();
        let default_color = [0.8, 0.8, 0.8];

        let authored = engine.mesh_read(obj).map_err(|error| error.to_string())?;
        let evaluated = if params.modified && !authored.uvs.is_empty() {
            let mut warnings = Vec::new();
            Some(engine.evaluated_polygon_mesh(obj, &mut warnings).map_err(|error| error.to_string())?
                .ok_or_else(|| {
                    let name = engine.value(obj).map_or_else(|_| String::new(), |v| v.id_name().to_owned());
                    format!("cannot evaluate UV layout for '{name}': {}", warnings.join("; "))
                })?)
        } else {
            None
        };
        let mesh = evaluated.as_ref().unwrap_or(&authored);
        let uv_slice: &[[f32; 2]] = if !mesh.uvs.is_empty() {
            &mesh.uvs
        } else if let Some(first) = mesh.uv_maps.first() {
            &first.values
        } else {
            continue;
        };
        if uv_slice.len() != mesh.corner_verts.len() {
            continue;
        }
        let face_count = mesh.face_offsets.len().saturating_sub(1);
        let same_topology = evaluated.is_none()
            || (mesh.face_offsets == authored.face_offsets && mesh.corner_verts == authored.corner_verts);
        // The layout uses the actual material index, even if it points past the last slot.
        let authored_materials = same_topology.then(|| engine.foreach_get_ints(data, "polygons", "material_index", 1))
            .transpose().map_err(|e| e.to_string())?;
        let materials = authored_materials.as_deref().unwrap_or(&mesh.material_indices);
        let selection = if params.export_all {
            None
        } else {
            let flags = engine.foreach_get_ints(data, "polygons", "select", 1).map_err(|e| e.to_string())?;
            if flags.iter().all(|&flag| flag == 0) {
                continue;
            }
            same_topology.then_some(flags)
        };
        for f in 0..face_count {
            if selection.as_ref().is_some_and(|flags| flags[f] == 0) {
                continue;
            }
            let start = mesh.face_offsets[f].max(0) as usize;
            let end = mesh.face_offsets[f + 1].max(0) as usize;
            if end < start + 3 || end > uv_slice.len() {
                continue;
            }
            let uvs: Vec<[f64; 2]> = uv_slice[start..end]
                .iter()
                .map(|uv| [f64::from(uv[0]), f64::from(uv[1])])
                .collect();
            if uvs.iter().flatten().any(|v| !v.is_finite()) {
                return Err("non-finite UV coordinate".into());
            }
            let mat = materials.get(f).copied().unwrap_or(0).max(0) as usize;
            let color = slot_colors.get(mat).copied().unwrap_or(default_color);
            faces.push(Face { uvs, color });
        }
    }
    Ok(faces)
}

/// Export UV layout to disk using `engine` + `params`; returns list of written paths.
pub fn export_direct(engine: &NativeEngine, params: &Params) -> Result<Vec<PathBuf>> {
    export_objects(engine, params, engine.active_object(), None)
}

fn export_objects(
    engine: &NativeEngine,
    params: &Params,
    active: Option<Handle>,
    selection: Option<Vec<Handle>>,
) -> Result<Vec<PathBuf>> {
    let mut objects = selection.unwrap_or_else(|| engine.selected_objects().unwrap_or_default());
    if let Some(active) = active && !objects.contains(&active) {
        objects.push(active);
    }
    let faces = collect_faces(engine, params, objects)?;
    let mut tiles = std::collections::BTreeSet::new();
    match params.export_tiles {
        Tiles::None => {
            tiles.insert([0, 0]);
        }
        Tiles::Udim | Tiles::Uv => {
            for face in &faces {
                for &[u, v] in &face.uvs {
                    let tile = |v: f64| {
                        let i = v.floor() as i32;
                        if i > 0 && v < f64::from(i) + 1e-6 { i - 1 } else { i }
                    };
                    let (tx, ty) = (tile(u), tile(v));
                    if params.export_tiles == Tiles::Udim && tx >= 10 && ty >= 0 {
                        return Err(format!("UDIM tile column u={} exceeds the 10-column range", i64::from(tx) + 1));
                    }
                    if tx >= 0 && ty >= 0 {
                        tiles.insert([tx, ty]);
                    }
                }
            }
        }
    }
    if tiles.len() > MAX_LAYOUT_TILES {
        return Err(format!(
            "uv.export_layout exceeds {MAX_LAYOUT_TILES} tile limit"
        ));
    }
    let tile_pixels = u64::from(params.width.max(1) as u32)
        .saturating_mul(u64::from(params.height.max(1) as u32));
    if params.mode == Mode::Png
        && (tile_pixels > MAX_TILE_PIXELS
            || tile_pixels.saturating_mul(tiles.len() as u64) > MAX_EXPORT_PIXELS)
    {
        return Err("uv.export_layout PNG pixel budget exceeded".into());
    }
    // The UVs determine which tiles are written, not which polygons each file contains.
    // Each writer receives the full layout and translates its origin to the requested tile.
    let total_shapes = faces.len().saturating_mul(tiles.len());
    if params.mode != Mode::Png && total_shapes > MAX_LAYOUT_SHAPES {
        return Err("uv.export_layout shape budget exceeded".into());
    }
    let base = PathBuf::from(&params.filepath);
    let blend_path = engine.file_path();
    let mut written = Vec::with_capacity(tiles.len());
    let colors = if params.mode == Mode::Eps { fmt::distinct_colors(&faces) } else { Vec::new() };
    for tile in tiles {
        let out_path = tile_path(&base, params.mode, params.export_tiles, tile);
        match params.mode {
            Mode::Png => png::write(
                &out_path,
                tile,
                &faces,
                params.width,
                params.height,
                params.opacity,
            )?,
            Mode::Svg => svg::write(
                &out_path,
                tile,
                &faces,
                params.width,
                params.height,
                params.opacity,
                &blend_path,
            )?,
            Mode::Eps => {
                eps::write(
                    &out_path,
                    tile,
                    &faces,
                    &colors,
                    params.width,
                    params.height,
                    params.opacity,
                )?;
            }
        }
        written.push(out_path);
    }
    Ok(written)
}

/// Host I/O binding for `bpy.ops.uv.export_layout`.
#[cfg(feature = "script")]
pub fn export(call: &mut HostIoCall<'_>) -> std::result::Result<Value, CommandError> {
    if call.overrides["operator_context"].as_str().is_some_and(|s|s.starts_with("INVOKE")) {
        return Ok(json!({"status":"INTERFACE"}));
    }
    let mut params = Params::parse(call.kwargs).map_err(|msg| {
        CommandError::new(ErrorCode::ValidationError, format!("Operator 'uv.export_layout': {msg}"))
    })?;
    let expanded=if params.filepath.is_empty() {
        format!(".{}",params.mode.extension())
    } else {
        crate::expand_path(&params.filepath,&call.engine.file_path())?
    };
    let mut files = SessionFiles::new(Journal::Run(&mut *call.files), Some(call.jail));
    let dest = files.destination(Path::new(&expanded))?;
    // Stage into a temp dir and publish through SessionFiles so jail & file journal stay authoritative.
    let stage_dir = tempfile::tempdir()
        .map_err(|e| CommandError::new(ErrorCode::InternalError, format!("uv.export_layout: {e}")))?;
    let stage_base = stage_dir.path().join(
        dest.file_name()
            .unwrap_or_else(|| std::ffi::OsStr::new("uv.png")),
    );
    params.filepath = stage_base.to_string_lossy().into_owned();
    let staged_files = export_objects(call.engine, &params, call.active_object, call.selected_objects.take())
        .map_err(|e| CommandError::new(ErrorCode::BlenderError, format!("Operator 'uv.export_layout': {e}")))?;
    let dest_dir = dest.parent().unwrap_or(Path::new("."));
    let mut outputs = Vec::with_capacity(staged_files.len());
    let mut final_paths = Vec::with_capacity(staged_files.len());
    for sf in staged_files {
        let fname = sf.file_name().unwrap_or_else(|| std::ffi::OsStr::new("uv.png"));
        let target = files.destination(&dest_dir.join(fname))?;
        let bytes = std::fs::read(&sf)
            .map_err(|e| CommandError::new(ErrorCode::InternalError, format!("uv.export_layout: {e}")))?;
        final_paths.push(target.to_string_lossy().into_owned());
        outputs.push(Output::bytes(target, bytes));
    }
    files.publish(outputs)?;
    Ok(json!({
        "status": "FINISHED",
        "files": final_paths,
        "path": final_paths.first().cloned().unwrap_or_default(),
    }))
}