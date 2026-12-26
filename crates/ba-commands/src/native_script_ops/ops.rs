//! `bpy.ops` operators the host runs itself, on the document engine: the mesh primitives and
//! the object operators a program builds a scene with. An operator not listed here runs in the
//! `bl_ops` module when it has a body there, and is otherwise refused by name.

use super::origin::canonical_operator;
use super::rna::{not_serving, refused, thrown};
use super::scope::{Run, with_run};
use ba_core::dom::{
    Handle, Kind, MeshAttributeDomain, MeshAttributeType, MeshAttributeValues, NativeEngine,
    ShimError, mesh::MeshGeometry,
};
use ba_protocol::{CommandError, ErrorCode};
use psychoscript::{HostError, HostValue};
use serde_json::{Map, Value, json};
use std::f32::consts::{PI, TAU};
use std::time::Instant;

mod animation;
mod animation_editor;
mod undo;
mod armature_edit;
mod blender_random;
mod curve_edit;
mod curve_draw;
mod clipboard;
mod curve_primitives;
mod font_edit;
mod grease_pencil;
mod hair_edit;
mod lattice_meta_edit;
mod grease_pencil_selection;
mod mesh_edit;
mod mesh_tools;
mod object_edit;
mod transform;
mod object_author;
mod object_material;
mod object_shapes;
mod object_transform;
mod object_selection;
mod object_geometry;
mod object_paths;
mod object_hooks;
mod object_grease;
mod object_nodes;
mod object_transfer;
mod object_weights;
mod collection_author;
mod geometry_author;
mod scene_author;
mod uv;
mod uv_edit;
mod modifiers;
mod render;
mod simzone;
pub(super) mod vse;
mod vse_timeline;
mod wm_context;
mod freestyle;
mod particles;
mod parenting;
mod pose_edit;
mod pose_animation;
mod rigid;
mod scene_edit;
mod data_blocks;
mod editor_data;
mod mask_edit;
mod paint_edit;
mod image_edit;
mod editor_extra;
mod editor_navigation;
mod node_edit;
mod markers;
mod text_edit;
mod constraint_edit;
mod keying_sets;

type Rna<T> = Result<T, ShimError>;

struct Op {
    id: &'static str,
    keys: &'static [&'static str],
    poll: fn(&NativeEngine, &Targets, &str) -> bool,
    run: fn(&mut NativeEngine, &Map<String, Value>, &Targets, &mut Vec<String>) -> Rna<&'static str>,
}

fn extension(id: &str) -> Option<&'static Op> {
    [modifiers::OPS, mesh_edit::OPS, object_edit::OPS, uv::OPS, animation::OPS, render::OPS, simzone::OPS, vse::OPS, freestyle::OPS, particles::OPS, grease_pencil::OPS, parenting::OPS, rigid::OPS, scene_edit::OPS, animation_editor::OPS, data_blocks::OPS, markers::OPS, text_edit::OPS, constraint_edit::OPS, keying_sets::OPS, node_edit::OPS, armature_edit::OPS, pose_edit::OPS, curve_edit::OPS, font_edit::OPS, hair_edit::OPS, lattice_meta_edit::OPS, mesh_tools::OPS, transform::OPS, uv_edit::OPS, vse_timeline::OPS, wm_context::OPS, grease_pencil_selection::OPS, editor_data::OPS, editor_navigation::OPS, pose_animation::OPS, editor_extra::OPS, clipboard::OPS, mask_edit::OPS, paint_edit::OPS, image_edit::OPS]
        .into_iter()
        .chain([object_author::OPS, object_material::OPS, object_shapes::OPS, object_transform::OPS, object_weights::OPS, object_selection::OPS, object_geometry::OPS, object_paths::OPS, object_hooks::OPS, object_grease::OPS, object_nodes::OPS, object_transfer::OPS, collection_author::OPS, geometry_author::OPS, scene_author::OPS, undo::OPS])
        .flatten()
        .find(|op| op.id == id)
}

/// The operators with a native body, each with the keywords it takes.
const NATIVE: &[(&str, &[&str])] = &[
    ("mesh.primitive_plane_add", &["size"]),
    ("mesh.primitive_cube_add", &["size"]),
    (
        "mesh.primitive_uv_sphere_add",
        &["segments", "ring_count", "radius"],
    ),
    (
        "mesh.primitive_cylinder_add",
        &["vertices", "radius", "depth", "end_fill_type"],
    ),
    (
        "mesh.primitive_cone_add",
        &["vertices", "radius1", "radius2", "depth", "end_fill_type"],
    ),
    (
        "mesh.primitive_grid_add",
        &["x_subdivisions", "y_subdivisions", "size"],
    ),
    (
        "mesh.primitive_circle_add",
        &["vertices", "radius", "fill_type"],
    ),
    (
        "mesh.primitive_ico_sphere_add",
        &["subdivisions", "radius"],
    ),
    (
        "mesh.primitive_torus_add",
        &[
            "major_segments",
            "minor_segments",
            "mode",
            "major_radius",
            "minor_radius",
            "abso_major_rad",
            "abso_minor_rad",
            "generate_uvs",
        ],
    ),
    ("mesh.primitive_monkey_add", &["size"]),
    ("object.empty_add", &["type", "radius"]),
    ("object.metaball_add", &["type", "radius"]),
    ("object.text_add", &["size"]),
    ("object.volume_import", &["filepath", "relative_path", "use_sequence_detection"]),
    ("object.mode_set", &["mode", "toggle"]),
    ("object.mode_set_with_submode", &["mode", "toggle", "mesh_select_mode"]),
    ("object.posemode_toggle", &[]),
    ("object.select_all", &["action"]),
    ("object.delete", &["use_global", "confirm"]),
    ("object.duplicate", &["linked"]),
    ("object.transform_apply", &["location", "rotation", "scale", "properties", "corrective_flip_normals", "isolate_users"]),
    ("image.new", &["name", "width", "height", "color", "alpha", "generated_type", "float", "use_stereo_3d", "tiled"]),
    ("cachefile.open", &["filepath", "relative_path"]),
    ("file.make_paths_relative", &[]),
    ("file.make_paths_absolute", &[]),
    ("file.pack_all", &[]),
    ("outliner.orphans_purge", &["num_deleted", "do_local_ids", "do_linked_ids", "do_recursive"]),
];

/// Shared keywords accepted by the existing primitive, empty, camera and light operators.
const PLACEMENT: &[&str] = &[
    "location",
    "rotation",
    "scale",
    "align",
    "enter_editmode",
    "calc_uvs",
];

fn accepts_placement(id: &str) -> bool {
    id.starts_with("curve.primitive_") || id.starts_with("surface.primitive_") || matches!(
        id,
        "mesh.primitive_plane_add"
            | "mesh.primitive_cube_add"
            | "mesh.primitive_uv_sphere_add"
            | "mesh.primitive_cylinder_add"
            | "mesh.primitive_cone_add"
            | "mesh.primitive_grid_add"
            | "mesh.primitive_circle_add"
            | "mesh.primitive_ico_sphere_add"
            | "mesh.primitive_torus_add"
            | "mesh.primitive_monkey_add"
            | "object.empty_add"
            | "object.metaball_add"
            | "object.text_add"
            | "object.effector_add"
            | "object.camera_add"
            | "object.light_add"
            | "object.grease_pencil_add"
    )
}

fn spec(canonical: &str) -> Option<(&'static [&'static str], Option<&'static Op>)> {
    if let Some(op) = extension(canonical) {
        return Some((op.keys, Some(op)));
    }
    NATIVE
        .iter()
        .chain(curve_primitives::OPS)
        .find(|(id, _)| *id == canonical)
        .map(|(_, keys)| (*keys, None))
}

fn name_of(args: &[HostValue]) -> Option<String> {
    match args.first() {
        Some(HostValue::String(s)) => Some(canonical_operator(&s.to_string_lossy())),
        _ => None,
    }
}

// Sorted identifiers from Blender 5.3.0's Python operator registry (02f0899d78e3).
// Search the read-only bytes by line, without loading a runtime table.
fn blender_operator(id: &str) -> bool {
    let mut names = include_bytes!("ops/blender53_operators.txt").as_slice();
    while !names.is_empty() {
        let mid = names.len() / 2;
        let start = names[..mid]
            .iter()
            .rposition(|&b| b == b'\n')
            .map_or(0, |i| i + 1);
        let end = mid + names[mid..].iter().position(|&b| b == b'\n').unwrap();
        match id.as_bytes().cmp(&names[start..end]) {
            std::cmp::Ordering::Equal => return true,
            std::cmp::Ordering::Less => names = &names[..start],
            std::cmp::Ordering::Greater => names = &names[end + 1..],
        }
    }
    false
}

pub(super) fn known(args: Vec<HostValue>) -> Result<HostValue, HostValue> {
    Ok(HostValue::Bool(name_of(&args).is_some_and(|id| blender_operator(&id))))
}

fn missing_operator(op: &str, name: &str) -> CommandError {
    if !blender_operator(op) {
        return CommandError::new(ErrorCode::NotFound, format!("Operator not found: {name} is not available"));
    }
    let hint = match op {
        "wm.save_mainfile" | "wm.save_as_mainfile" => Some("Use ba.session.save({path: ...})."),
        "wm.open_mainfile" => Some("Use ba.session.open({path: ...})."),
        "wm.read_factory_settings" => Some("Use ba.session.reset()."),
        "wm.quit_blender" => Some("Use the CLI command ba daemon stop."),
        "render.render" => Some("Use ba.render.frame() or ba.render.sequence()."),
        _ => None,
    };
    let message = if op.starts_with("fluid.") {
        format!("{name} is not available: Baku does not support Blender's Mantaflow solver")
    } else if op == "script.execute_preset" {
        format!("{name} is not available: this operator requires Blender's Python runtime, which Baku does not load")
    } else {
        format!("{name} is not available: Baku does not support this Blender operator")
    };
    let error = CommandError::new(ErrorCode::ValidationError, message);
    match hint {
        Some(hint) => error.with_hint(hint),
        None => error,
    }
}

/// `__rna.hasop(id)`: whether the host has a native body for the operator.
pub(super) fn has(args: Vec<HostValue>) -> Result<HostValue, HostValue> {
    Ok(HostValue::Bool(
        name_of(&args).is_some_and(|id| {
            spec(&id).is_some()
                || super::host_io::binding(&id).is_some_and(|binding| binding.bound.is_some())
        }),
    ))
}

fn number(kwargs: &Map<String, Value>, key: &str, default: f64, min: f64, max: f64) -> Rna<f32> {
    match kwargs.get(key) {
        None => Ok(default as f32),
        Some(value) => match value.as_f64() {
            Some(n) if n.is_finite() && (min..=max).contains(&n) => Ok(n as f32),
            Some(_) => Err(ShimError::range(format!("'{key}' is outside {min}..{max}"))),
            None => Err(ShimError::value(format!("'{key}' expects a number"))),
        },
    }
}

fn count(kwargs: &Map<String, Value>, key: &str, default: u32, min: u32, max: u32) -> Rna<usize> {
    let n = number(
        kwargs,
        key,
        f64::from(default),
        f64::from(min),
        f64::from(max),
    )?;
    if n.fract() != 0. {
        return Err(ShimError::value(format!("'{key}' expects a whole number")));
    }
    Ok(n as usize)
}

fn choice<'a>(
    kwargs: &'a Map<String, Value>,
    key: &str,
    default: &'a str,
    items: &[&str],
) -> Rna<&'a str> {
    let value = match kwargs.get(key) {
        None => default,
        Some(Value::String(s)) => s.as_str(),
        Some(_) => return Err(ShimError::value(format!("'{key}' expects a string"))),
    };
    if !items.contains(&value) {
        return Err(ShimError::value(format!(
            "'{value}' is not an enum item of '{key}' (use {})",
            items.join(", ")
        )));
    }
    Ok(value)
}

/// Blender's own ranges for an added object's sizes and a primitive's vertex counts.
const SIZE_MAX: f64 = 1.0e12;
const VERTICES_MAX: u32 = 10_000_000;

/// A primitive's keywords multiply: its vertices and face corners must be ones a mesh's 32-bit
/// indices can address. No other bound is put on its size.
fn addressable(vertices: usize) -> Rna<()> {
    if vertices.saturating_mul(4) > i32::MAX as usize {
        return Err(ShimError::range(format!(
            "the primitive would have {vertices} vertices, more than a mesh's indices can address"
        )));
    }
    Ok(())
}

struct Shape {
    positions: Vec<[f32; 3]>,
    faces: Vec<Vec<i32>>,
    edges: Vec<[i32; 2]>,
    uvs: Vec<[f32; 2]>,
}

fn spherical_uv(point: [f32; 3]) -> [f32; 2] {
    let [x, y, z] = point;
    let length = (x * x + y * y + z * z).sqrt();
    if length <= 1e-12 {
        return [0.5, 0.5];
    }
    let u = (y.atan2(x) / TAU + 0.5).clamp(0.0, 1.0);
    let v = (0.5 + (z / length).clamp(-1.0, 1.0).asin() / PI).clamp(0.0, 1.0);
    [u, v]
}

fn planar_uvs(positions: &[[f32; 3]], faces: &[Vec<i32>]) -> Vec<[f32; 2]> {
    let mut min = [f32::INFINITY; 2];
    let mut max = [f32::NEG_INFINITY; 2];
    for point in positions {
        min[0] = min[0].min(point[0]);
        max[0] = max[0].max(point[0]);
        min[1] = min[1].min(point[1]);
        max[1] = max[1].max(point[1]);
    }
    let width = (max[0] - min[0]).max(1e-12);
    let height = (max[1] - min[1]).max(1e-12);
    faces
        .iter()
        .flat_map(|face| {
            face.iter().map(|&vertex| {
                let point = positions[vertex as usize];
                [
                    ((point[0] - min[0]) / width).clamp(0.0, 1.0),
                    ((point[1] - min[1]) / height).clamp(0.0, 1.0),
                ]
            })
        })
        .collect()
}

fn ring(count: usize, radius: f32, z: f32) -> impl Iterator<Item = [f32; 3]> {
    (0..count).map(move |i| {
        let angle = TAU * i as f32 / count as f32;
        [radius * angle.cos(), radius * angle.sin(), z]
    })
}

fn plane(size: f32) -> Shape {
    let h = size / 2.;
    Shape {
        positions: vec![[-h, -h, 0.], [h, -h, 0.], [-h, h, 0.], [h, h, 0.]],
        faces: vec![vec![0, 1, 3, 2]],
        edges: Vec::new(),
        uvs: vec![[0., 0.], [1., 0.], [1., 1.], [0., 1.]],
    }
}

fn cube(size: f32) -> Shape {
    let h = size / 2.;
    let positions = (0..8)
        .map(|i| {
            let sign = |bit: i32| if i & bit != 0 { h } else { -h };
            [sign(4), sign(2), sign(1)]
        })
        .collect();
    let faces = vec![
        vec![0, 1, 3, 2],
        vec![2, 3, 7, 6],
        vec![6, 7, 5, 4],
        vec![4, 5, 1, 0],
        vec![2, 6, 4, 0],
        vec![7, 3, 1, 5],
    ];
    // The same cross unwrap as the native stage, reordered for Blender's
    // primitive vertex order and each face's starting corner.
    let uvs = [(5, 1), (4, 1), (3, 1), (2, 1), (0, 1), (1, 2)]
        .into_iter()
        .flat_map(|(face, start)| {
            (0..4).map(move |corner| {
                ba_native_script::primitives::CUBE_UV_CROSS[face * 4 + (start + corner) % 4]
            })
        })
        .collect();
    Shape {
        positions,
        faces,
        edges: vec![
            [2, 0], [0, 1], [1, 3], [3, 2], [6, 2], [3, 7],
            [7, 6], [4, 6], [7, 5], [5, 4], [0, 4], [5, 1],
        ],
        uvs,
    }
}

fn uv_sphere(segments: usize, rings: usize, radius: f32) -> Shape {
    let mut positions = vec![[0., 0., radius]];
    for i in 1..rings {
        let polar = PI * i as f32 / rings as f32;
        positions.extend(ring(segments, radius * polar.sin(), radius * polar.cos()));
    }
    positions.push([0., 0., -radius]);
    let at = |ring: usize, segment: usize| (1 + (ring - 1) * segments + segment % segments) as i32;
    let bottom = (positions.len() - 1) as i32;
    let mut faces = Vec::with_capacity(segments * rings);
    let mut uvs = Vec::with_capacity(segments * rings * 4);
    let segments_f = segments as f32;
    let rings_f = rings as f32;
    for j in 0..segments {
        faces.push(vec![0, at(1, j), at(1, j + 1)]);
        let u0 = j as f32 / segments_f;
        let u1 = (j + 1) as f32 / segments_f;
        let pole_u = (j as f32 + 0.5) / segments_f;
        let ring_v = 1.0 - 1.0 / rings_f;
        uvs.extend([[pole_u, 1.0], [u0, ring_v], [u1, ring_v]]);
    }
    for i in 1..rings - 1 {
        let v0 = 1.0 - i as f32 / rings_f;
        let v1 = 1.0 - (i + 1) as f32 / rings_f;
        for j in 0..segments {
            faces.push(vec![at(i, j), at(i + 1, j), at(i + 1, j + 1), at(i, j + 1)]);
            let u0 = j as f32 / segments_f;
            let u1 = (j + 1) as f32 / segments_f;
            uvs.extend([[u0, v0], [u0, v1], [u1, v1], [u1, v0]]);
        }
    }
    for j in 0..segments {
        faces.push(vec![bottom, at(rings - 1, j + 1), at(rings - 1, j)]);
        let u0 = j as f32 / segments_f;
        let u1 = (j + 1) as f32 / segments_f;
        let pole_u = (j as f32 + 0.5) / segments_f;
        let ring_v = 1.0 / rings_f;
        uvs.extend([[pole_u, 0.0], [u1, ring_v], [u0, ring_v]]);
    }
    Shape {
        positions,
        faces,
        edges: Vec::new(),
        uvs,
    }
}

/// Close a ring of `n` vertices starting at `first`: one n-gon, or a fan of triangles around a
/// new centre vertex. `up` is whether the cap faces +Z.
fn cap(shape: &mut Shape, first: i32, n: i32, z: f32, up: bool, fill: &str) {
    let ring = |j: i32| first + j % n;
    let ring_uv = |j: i32| -> [f32; 2] {
        let angle = TAU * j as f32 / n as f32;
        [0.5 + 0.5 * angle.cos(), 0.5 + 0.5 * angle.sin()]
    };
    match fill {
        "NGON" => {
            let indices: Vec<i32> = (0..n).collect();
            let ordered: Vec<i32> = if up {
                indices
            } else {
                indices.into_iter().rev().collect()
            };
            let uvs: Vec<[f32; 2]> = ordered.iter().map(|&j| ring_uv(j)).collect();
            shape.faces.push(ordered.iter().map(|&j| ring(j)).collect());
            shape.uvs.extend(uvs);
        }
        "TRIFAN" => {
            let centre = shape.positions.len() as i32;
            shape.positions.push([0., 0., z]);
            for j in 0..n {
                if up {
                    shape.faces.push(vec![centre, ring(j), ring(j + 1)]);
                    shape.uvs.extend([[0.5, 0.5], ring_uv(j), ring_uv(j + 1)]);
                } else {
                    shape.faces.push(vec![centre, ring(j + 1), ring(j)]);
                    shape.uvs.extend([[0.5, 0.5], ring_uv(j + 1), ring_uv(j)]);
                }
            }
        }
        _ => {}
    }
}

/// A cylinder, or a cone when one radius is zero: a ring where a radius is not zero, a single
/// apex where it is.
fn frustum(vertices: usize, bottom: f32, top: f32, depth: f32, caps: &str) -> Shape {
    let n = vertices as i32;
    let h = depth / 2.;
    let next = |j: i32| (j + 1) % n;
    let mut shape = Shape {
        positions: Vec::new(),
        faces: Vec::new(),
        edges: Vec::new(),
        uvs: Vec::new(),
    };
    let nf = n as f32;
    match (bottom == 0., top == 0.) {
        // An apex below, a ring above.
        (true, _) => {
            shape.positions.push([0., 0., -h]);
            shape.positions.extend(ring(vertices, top, h));
            for j in 0..n {
                shape.faces.push(vec![0, 1 + next(j), 1 + j]);
                let u0 = j as f32 / nf;
                let u1 = (j + 1) as f32 / nf;
                shape.uvs.extend([[(j as f32 + 0.5) / nf, 0.0], [u1, 1.0], [u0, 1.0]]);
            }
            cap(&mut shape, 1, n, h, true, caps);
        }
        // A ring below, an apex above.
        (false, true) => {
            shape.positions.extend(ring(vertices, bottom, -h));
            shape.positions.push([0., 0., h]);
            for j in 0..n {
                shape.faces.push(vec![j, next(j), n]);
                let u0 = j as f32 / nf;
                let u1 = (j + 1) as f32 / nf;
                shape.uvs.extend([[u0, 0.0], [u1, 0.0], [(j as f32 + 0.5) / nf, 1.0]]);
            }
            cap(&mut shape, 0, n, -h, false, caps);
        }
        (false, false) => {
            shape.positions.extend(ring(vertices, bottom, -h));
            shape.positions.extend(ring(vertices, top, h));
            for j in 0..n {
                shape.faces.push(vec![j, next(j), n + next(j), n + j]);
                let u0 = j as f32 / nf;
                let u1 = (j + 1) as f32 / nf;
                shape.uvs.extend([[u0, 0.0], [u1, 0.0], [u1, 1.0], [u0, 1.0]]);
            }
            cap(&mut shape, 0, n, -h, false, caps);
            cap(&mut shape, n, n, h, true, caps);
        }
    }
    shape
}

fn grid(xs: usize, ys: usize, size: f32) -> Shape {
    let mut positions = Vec::with_capacity((xs + 1) * (ys + 1));
    for y in 0..=ys {
        for x in 0..=xs {
            positions.push([
                size * (x as f32 / xs as f32 - 0.5),
                size * (y as f32 / ys as f32 - 0.5),
                0.,
            ]);
        }
    }
    let at = |x: usize, y: usize| (y * (xs + 1) + x) as i32;
    let mut edges = Vec::with_capacity(xs * (ys + 1) + ys * (xs + 1));
    let mut faces = Vec::with_capacity(xs * ys);
    let mut uvs = Vec::with_capacity(xs * ys * 4);
    let xf = xs as f32;
    let yf = ys as f32;
    for y in 0..ys {
        for x in 0..xs {
            let corners = [at(x, y), at(x + 1, y), at(x + 1, y + 1), at(x, y + 1)];
            let [a, b, c, d] = corners;
            // BM_edges_from_verts_ensure visits the closing edge first.
            if x == 0 { edges.push([d, a]); }
            if y == 0 { edges.push([a, b]); }
            edges.extend([[b, c], [c, d]]);
            faces.push(corners.to_vec());
            let u0 = x as f32 / xf;
            let u1 = (x + 1) as f32 / xf;
            let v0 = y as f32 / yf;
            let v1 = (y + 1) as f32 / yf;
            uvs.extend([[u0, v0], [u1, v0], [u1, v1], [u0, v1]]);
        }
    }
    Shape { positions, faces, edges, uvs }
}

fn circle(vertices: usize, radius: f32, fill: &str) -> Shape {
    let n = vertices as i32;
    let mut shape = Shape {
        positions: ring(vertices, radius, 0.).collect(),
        faces: Vec::new(),
        edges: Vec::new(),
        uvs: Vec::new(),
    };
    if fill == "NOTHING" {
        shape.edges = (0..n).map(|j| [j, (j + 1) % n]).collect();
    } else {
        cap(&mut shape, 0, n, 0., true, fill);
    }
    shape
}

fn ico_sphere(subdivisions: usize, radius: f32) -> Shape {
    let t = (1.0_f32 + 5.0_f32.sqrt()) * 0.5;
    let norm = |p: [f32; 3]| -> [f32; 3] {
        let len = (p[0] * p[0] + p[1] * p[1] + p[2] * p[2]).sqrt();
        if len > 0.0 {
            [p[0] / len, p[1] / len, p[2] / len]
        } else {
            [0.0, 0.0, 1.0]
        }
    };
    let mut positions: Vec<[f32; 3]> = [
        [-1., t, 0.],
        [1., t, 0.],
        [-1., -t, 0.],
        [1., -t, 0.],
        [0., -1., t],
        [0., 1., t],
        [0., -1., -t],
        [0., 1., -t],
        [t, 0., -1.],
        [t, 0., 1.],
        [-t, 0., -1.],
        [-t, 0., 1.],
    ]
    .into_iter()
    .map(norm)
    .collect();
    let mut tris: Vec<[i32; 3]> = vec![
        [0, 11, 5],
        [0, 5, 1],
        [0, 1, 7],
        [0, 7, 10],
        [0, 10, 11],
        [1, 5, 9],
        [5, 11, 4],
        [11, 10, 2],
        [10, 7, 6],
        [7, 1, 8],
        [3, 9, 4],
        [3, 4, 2],
        [3, 2, 6],
        [3, 6, 8],
        [3, 8, 9],
        [4, 9, 5],
        [2, 4, 11],
        [6, 2, 10],
        [8, 6, 7],
        [9, 8, 1],
    ];
    for _ in 1..subdivisions {
        let mut cache = std::collections::HashMap::<(i32, i32), i32>::new();
        let mut mid = |a: i32, b: i32, pos: &mut Vec<[f32; 3]>| -> i32 {
            let key = (a.min(b), a.max(b));
            if let Some(&idx) = cache.get(&key) {
                return idx;
            }
            let pa = pos[a as usize];
            let pb = pos[b as usize];
            let idx = pos.len() as i32;
            pos.push(norm([
                (pa[0] + pb[0]) * 0.5,
                (pa[1] + pb[1]) * 0.5,
                (pa[2] + pb[2]) * 0.5,
            ]));
            cache.insert(key, idx);
            idx
        };
        let mut next = Vec::with_capacity(tris.len() * 4);
        for [a, b, c] in tris {
            let ab = mid(a, b, &mut positions);
            let bc = mid(b, c, &mut positions);
            let ca = mid(c, a, &mut positions);
            next.push([a, ab, ca]);
            next.push([b, bc, ab]);
            next.push([c, ca, bc]);
            next.push([ab, bc, ca]);
        }
        tris = next;
    }
    for p in &mut positions {
        p[0] *= radius;
        p[1] *= radius;
        p[2] *= radius;
    }
    let faces: Vec<Vec<i32>> = tris.into_iter().map(|t| t.to_vec()).collect();
    let uvs = faces
        .iter()
        .flat_map(|face| face.iter().map(|&v| spherical_uv(positions[v as usize])))
        .collect();
    Shape {
        positions,
        faces,
        edges: Vec::new(),
        uvs,
    }
}

fn torus(
    major_segments: usize,
    minor_segments: usize,
    major_radius: f32,
    minor_radius: f32,
) -> Shape {
    let total = major_segments * minor_segments;
    let mut positions = Vec::with_capacity(total);
    let mut faces = Vec::with_capacity(total);
    let mut uvs = Vec::with_capacity(total * 4);
    let major_f = major_segments as f32;
    let minor_f = minor_segments as f32;
    // Blender starts each axis close to the middle of the map, keeping the
    // upper edge of the face at the seam so adjacent faces do not straddle it.
    let u_step = 1.0 / major_segments as f64;
    let v_step = 1.0 / minor_segments as f64;
    let mut u0 = 0.5 + (0.5 % u_step);
    let v_start = 0.5 + (0.5 % v_step);
    for i in 0..major_segments {
        let phi = TAU * i as f32 / major_f;
        let (sp, cp) = phi.sin_cos();
        let u1 = u0 + u_step;
        let mut v_min = v_start;
        for j in 0..minor_segments {
            let theta = TAU * j as f32 / minor_f;
            let (st, ct) = theta.sin_cos();
            let r = major_radius + ct * minor_radius;
            positions.push([r * cp, r * sp, st * minor_radius]);
            let i_next = (i + 1) % major_segments;
            let j_next = (j + 1) % minor_segments;
            let v0 = (i * minor_segments + j) as i32;
            let v1 = (i_next * minor_segments + j) as i32;
            let v2 = (i_next * minor_segments + j_next) as i32;
            let v3 = (i * minor_segments + j_next) as i32;
            faces.push(vec![v0, v1, v2, v3]);
            let v_max = v_min + v_step;
            let [u0, u1, v0, v1] = [u0, u1, v_min, v_max].map(|v| v as f32);
            uvs.extend([[u0, v0], [u1, v0], [u1, v1], [u0, v1]]);
            v_min = if v_max > 1.0 - v_step / 2.0 { v_max - 1.0 } else { v_max };
        }
        u0 = if u1 > 1.0 - u_step / 2.0 { u1 - 1.0 } else { u1 };
    }
    Shape {
        positions,
        faces,
        edges: Vec::new(),
        uvs,
    }
}

fn monkey(size: f32) -> Shape {
    // Closed orientable 2-manifold head mesh: 3x3x3 subdivided cube surface with
    // sculpted cranium/brow/sockets plus clean quad extrusions for snout and ears.
    let mut idx_map = std::collections::HashMap::<(usize, usize, usize), i32>::new();
    let mut positions = Vec::new();
    for iz in 0..=3 {
        for iy in 0..=3 {
            for ix in 0..=3 {
                if ix == 0 || ix == 3 || iy == 0 || iy == 3 || iz == 0 || iz == 3 {
                    let x = (ix as f32 / 1.5) - 1.0;
                    let y = (iy as f32 / 1.5) - 1.0;
                    let z = (iz as f32 / 1.5) - 1.0;
                    let len = (x * x + y * y + z * z).sqrt().max(1e-6);
                    let sx = x / len;
                    let sy = y / len;
                    let sz = z / len;
                    // Blend cube and sphere for a rounded cranium, tapered chin, and brow ridge.
                    let mut px = 0.45 * x + 0.55 * sx;
                    let mut py = 0.45 * y + 0.55 * sy;
                    let pz = 0.45 * z + 0.55 * sz;
                    if iz == 0 {
                        px *= 0.72;
                        py *= 0.80;
                    }
                    if iy == 0 && iz == 2 && (ix == 1 || ix == 2) {
                        py += 0.14; // recessed eye sockets
                    }
                    if iy == 0 && iz == 3 && (ix == 1 || ix == 2) {
                        py -= 0.12; // brow ridge
                    }
                    let id = positions.len() as i32;
                    positions.push([px * 0.72, py * 0.68, pz * 0.75]);
                    idx_map.insert((ix, iy, iz), id);
                }
            }
        }
    }
    let at = |ix: usize, iy: usize, iz: usize| idx_map[&(ix, iy, iz)];
    let mut faces = Vec::with_capacity(66);
    let mut snout_face = 0usize;
    let mut left_ear_face = 0usize;
    let mut right_ear_face = 0usize;
    // -Y front face (outward normal -Y)
    for iz in 0..3 {
        for ix in 0..3 {
            if ix == 1 && iz == 0 {
                snout_face = faces.len();
            }
            faces.push(vec![at(ix, 0, iz), at(ix + 1, 0, iz), at(ix + 1, 0, iz + 1), at(ix, 0, iz + 1)]);
        }
    }
    // +Y back face (outward normal +Y)
    for iz in 0..3 {
        for ix in 0..3 {
            faces.push(vec![at(ix + 1, 3, iz), at(ix, 3, iz), at(ix, 3, iz + 1), at(ix + 1, 3, iz + 1)]);
        }
    }
    // -X left face (outward normal -X)
    for iz in 0..3 {
        for iy in 0..3 {
            if iy == 1 && iz == 1 {
                left_ear_face = faces.len();
            }
            faces.push(vec![at(0, iy + 1, iz), at(0, iy, iz), at(0, iy, iz + 1), at(0, iy + 1, iz + 1)]);
        }
    }
    // +X right face (outward normal +X)
    for iz in 0..3 {
        for iy in 0..3 {
            if iy == 1 && iz == 1 {
                right_ear_face = faces.len();
            }
            faces.push(vec![at(3, iy, iz), at(3, iy + 1, iz), at(3, iy + 1, iz + 1), at(3, iy, iz + 1)]);
        }
    }
    // -Z bottom face (outward normal -Z)
    for iy in 0..3 {
        for ix in 0..3 {
            faces.push(vec![at(ix, iy + 1, 0), at(ix + 1, iy + 1, 0), at(ix + 1, iy, 0), at(ix, iy, 0)]);
        }
    }
    // +Z top face (outward normal +Z)
    for iy in 0..3 {
        for ix in 0..3 {
            faces.push(vec![at(ix, iy, 3), at(ix + 1, iy, 3), at(ix + 1, iy + 1, 3), at(ix, iy + 1, 3)]);
        }
    }
    let mut extrude = |fi: usize, offset: [f32; 3], taper: f32| {
        let q = faces[fi].clone();
        let mut center = [0.0_f32; 3];
        for &v in &q {
            for k in 0..3 {
                center[k] += positions[v as usize][k] * 0.25;
            }
        }
        let mut nq = Vec::with_capacity(4);
        for &v in &q {
            let p = positions[v as usize];
            let id = positions.len() as i32;
            positions.push([
                center[0] + (p[0] - center[0]) * taper + offset[0],
                center[1] + (p[1] - center[1]) * taper + offset[1],
                center[2] + (p[2] - center[2]) * taper + offset[2],
            ]);
            nq.push(id);
        }
        faces[fi] = nq.clone();
        for k in 0..4 {
            let k1 = (k + 1) % 4;
            faces.push(vec![q[k], q[k1], nq[k1], nq[k]]);
        }
    };
    extrude(snout_face, [0.0, -0.34, -0.06], 0.78);
    extrude(left_ear_face, [-0.28, 0.04, 0.05], 0.82);
    extrude(right_ear_face, [0.28, 0.04, 0.05], 0.82);
    let scale = size * 0.5;
    for p in &mut positions {
        p[0] *= scale;
        p[1] *= scale;
        p[2] *= scale;
    }
    let uvs = planar_uvs(&positions, &faces);
    Shape {
        positions,
        faces,
        edges: Vec::new(),
        uvs,
    }
}

fn vector3(kwargs: &Map<String, Value>, key: &str) -> Rna<Option<Value>> {
    match kwargs.get(key) {
        None => Ok(None),
        Some(Value::Array(items))
            if items.len() == 3 && items.iter().all(|v| v.as_f64().is_some_and(f64::is_finite)) =>
        {
            Ok(Some(Value::Array(items.clone())))
        }
        Some(_) => Err(ShimError::value(format!("'{key}' expects 3 numbers"))),
    }
}

/// Where an operator that adds an object puts it, checked before anything is made.
struct Placement {
    location: Option<Value>,
    rotation: Option<Value>,
    scale: Option<Value>,
    matrix: Option<[f64; 16]>,
    enter_editmode: bool,
}

impl Placement {
    fn of(kwargs: &Map<String, Value>) -> Rna<Self> {
        Self::with_cursor(kwargs, None)
    }

    fn with_cursor(kwargs: &Map<String, Value>, cursor: Option<(&NativeEngine, Handle)>) -> Rna<Self> {
        let align = kwargs.get("align");
        if align.is_some_and(|v| v != "WORLD" && !(v == "CURSOR" && cursor.is_some())) {
            return Err(ShimError::unsupported(
                "align: this engine places a new object in world space only",
            ));
        }
        let mut location = vector3(kwargs, "location")?;
        let mut rotation = vector3(kwargs, "rotation")?;
        let mut matrix = None;
        if let Some((engine, scene)) = cursor {
            if align.is_some_and(|v| v == "CURSOR") {
                let mut transform: [f64; 16] = serde_json::from_value(engine.get_json(scene, "cursor.matrix")?)
                    .map_err(|e| ShimError::invalid(e.to_string()))?;
                if let Some(xyz) = location.take() {
                    let xyz: [f64; 3] = serde_json::from_value(xyz)
                        .map_err(|e| ShimError::invalid(e.to_string()))?;
                    transform[12..15].copy_from_slice(&xyz);
                }
                matrix = Some(transform);
                rotation = None;
            } else if location.is_none() {
                location = Some(engine.get_json(scene, "cursor.location")?);
            }
        }
        Ok(Self {
            location,
            rotation,
            scale: vector3(kwargs, "scale")?,
            matrix,
            enter_editmode: match kwargs.get("enter_editmode") {
                None => false,
                Some(Value::Bool(enter)) => *enter,
                Some(_) => return Err(ShimError::value("'enter_editmode' expects a boolean")),
            },
        })
    }
}

/// A new object of `data`, placed, selected and active alone.
fn add_object(
    engine: &mut NativeEngine,
    name: &str,
    data: Option<Handle>,
    placement: &Placement,
) -> Rna<Handle> {
    let object = engine.create_object(name, data)?;
    if let Some(matrix) = &placement.matrix {
        engine.set_json(object, "matrix_world", json!(matrix))?;
    }
    for (value, property) in [
        (&placement.location, "location"),
        (&placement.rotation, "rotation_euler"),
        (&placement.scale, "scale"),
    ] {
        if let Some(value) = value {
            engine.set_json(object, property, value.clone())?;
        }
    }
    engine.select(&[object], Some(object))?;
    // Meshes and armatures have an edit mode here; Blender ignores the option for the rest.
    if placement.enter_editmode && matches!(engine.value(object)?.int("type"), 1 | 25) {
        engine.set_i32(object, "mode", 1)?;
    }
    Ok(object)
}

fn add_mesh(
    engine: &mut NativeEngine,
    name: &str,
    shape: Shape,
    placement: &Placement,
    calc_uvs: bool,
    bmesh_primitive: bool,
    active_face: Option<usize>,
) -> Rna<()> {
    let mesh = engine.create(Kind::Mesh, name)?;
    let mut face_offsets = Vec::with_capacity(shape.faces.len() + 1);
    let mut corner_verts = Vec::new();
    if !shape.faces.is_empty() {
        face_offsets.push(0);
        for face in &shape.faces {
            corner_verts.extend_from_slice(face);
            face_offsets.push(corner_verts.len() as i32);
        }
    }
    let geometry = MeshGeometry {
        positions: shape.positions,
        edges: shape.edges,
        sharp_face: vec![true; shape.faces.len()],
        face_offsets,
        corner_verts,
        uvs: if calc_uvs {
            shape.uvs
        } else {
            Vec::new()
        },
        ..MeshGeometry::default()
    };
    engine.mesh_replace(mesh, &geometry)?;
    if bmesh_primitive && !geometry.uvs.is_empty() {
        use MeshAttributeDomain::{Corner, Face};
        let zeros = vec![0; geometry.corner_verts.len()];
        for (name, domain, count) in [
            (".uv_select_vert", Corner, zeros.len()),
            (".uv_select_edge", Corner, zeros.len()),
            (".uv_select_face", Face, geometry.face_offsets.len() - 1),
        ] {
            engine.mesh_attribute_set(
                mesh, name, domain, MeshAttributeType::Bool, MeshAttributeValues::Ints(&zeros[..count]),
            )?;
        }
    }
    mesh_edit::select_primitive(engine, mesh, active_face)?;
    add_object(engine, name, Some(mesh), placement)?;
    Ok(())
}

/// The objects an operator works on: the context override's when it names them, else the view
/// layer's selection.
#[derive(Default)]
struct Targets {
    selected: Option<Vec<Handle>>,
    explicit_selected: bool,
    override_active: Option<Handle>,
    constraint: Option<Handle>,
    active_pose_bone: Option<Handle>,
    light: Option<Handle>,
    node_tree: Option<Handle>,
    active_node: Option<Handle>,
    freestyle_module: Option<Handle>,
    freestyle_modifier: Option<Handle>,
    point_cache: Option<Handle>,
    particle_system: Option<Handle>,
    scene: Option<Handle>,
    sequencer_scene: Option<Handle>,
    area: Option<Handle>,
    region: Option<Handle>,
    edit_text: Option<Option<Handle>>,
    world: Option<Handle>,
    material: Option<Option<Handle>>,
    id: Option<Handle>,
    selected_ids: Option<Vec<Handle>>,
    collection: Option<Handle>,
    image: Option<Handle>,
    mask: Option<Handle>,
}

impl Targets {
    /// The override an operator call may carry: `selected_objects`, `active_object` and
    /// `object`, each the object itself (the program's own reference to it) or a local
    /// object's name, plus `constraint` and `active_pose_bone` by reference. Any other member is
    /// refused rather than ignored.
    fn of(run: &Run<'_>, overrides: &Map<String, Value>) -> Rna<Self> {
        let not_object = || ShimError::value("a context override names objects");
        let named = |value: &Value| -> Rna<Handle> {
            let handle = match value {
                Value::String(name) => run.engine.find(Kind::Object, name)?,
                Value::Object(fields) => {
                    let id = fields.get("__r").and_then(Value::as_f64);
                    run.refs.record(id.ok_or_else(not_object)?)?
                }
                _ => return Err(not_object()),
            };
            // A reference to an object that is gone fails as any other use of it does.
            run.engine.value(handle)?;
            if run.engine.kind(handle)? != Kind::Object {
                return Err(not_object());
            }
            Ok(handle)
        };
        let record = |key: &str, value: &Value, ty: &str| -> Rna<Handle> {
            let wrong = || ShimError::value(format!("context override '{key}': expected a {ty} reference"));
            let id = value.get("__r").and_then(Value::as_f64).ok_or_else(wrong)?;
            let handle = run.refs.record(id)?;
            if run.engine.value(handle)?.ty() != ty {
                return Err(wrong());
            }
            Ok(handle)
        };
        let datablock = |key: &str, value: &Value| -> Rna<Handle> {
            let wrong = || ShimError::value(format!("context override '{key}': expected an ID reference"));
            let id = value.get("__r").and_then(Value::as_f64).ok_or_else(wrong)?;
            let handle = run.refs.record(id)?;
            if handle.old() != handle.owner() || run.engine.value(handle)?.field("id.name").is_none() {
                return Err(wrong());
            }
            Ok(handle)
        };
        let mut selected: Option<Vec<Handle>> = None;
        let mut active = None;
        let mut constraint = None;
        let mut active_pose_bone = None;
        let mut light = None;
        let mut node_tree = None;
        let mut active_node = None;
        let mut freestyle_module = None;
        let mut freestyle_modifier = None;
        let mut point_cache = None;
        let mut particle_system = None;
        let mut particle_name = None;
        let mut context = Self::default();
        for (key, value) in overrides {
            match key.as_str() {
                "selected_objects" | "selected_editable_objects" => {
                    let list = value.as_array().ok_or_else(|| {
                        ShimError::value("selected_objects: expected a list of objects")
                    })?;
                    let mut objects = Vec::new();
                    for object in list.iter().map(named) {
                        let object = object?;
                        if !objects.contains(&object) {
                            objects.push(object);
                        }
                    }
                    selected = Some(objects);
                }
                "active_object" | "object" => active = Some(named(value)?),
                "constraint" => constraint = Some(record(key, value, "bConstraint")?),
                "active_pose_bone" => active_pose_bone = Some(record(key, value, "bPoseChannel")?),
                "light" if !value.is_null() => light = Some(record(key, value, "Lamp")?),
                "light" => light = None,
                "node_tree" => node_tree = Some(record(key, value, "bNodeTree")?),
                "active_node" => active_node = Some(record(key, value, "bNode")?),
                "freestyle_module" => freestyle_module = Some(record(key,value,"FreestyleModuleConfig")?),
                "modifier" => {
                    let id=value.get("__r").and_then(Value::as_f64).ok_or_else(||ShimError::value("expected a Freestyle modifier reference"))?;
                    let handle=run.refs.record(id)?;
                    if !run.engine.value(handle)?.ty().starts_with("LineStyle") {
                        return Err(ShimError::value("expected a Freestyle modifier reference"));
                    }
                    freestyle_modifier=Some(handle);
                }
                "point_cache" => point_cache = Some(record(key, value, "PointCache")?),
                "particle_system" => match value.as_str() {
                    Some(name) => particle_name = Some(name),
                    None => particle_system = Some(record(key, value, "ParticleSystem")?),
                },
                "scene" => context.scene = Some(record(key, value, "Scene")?),
                "sequencer_scene" => context.sequencer_scene = Some(record(key, value, "Scene")?),
                "area" if !value.is_null() => context.area = Some(record(key, value, "ScrArea")?),
                "region" if !value.is_null() => context.region = Some(record(key, value, "ARegion")?),
                "world" if !value.is_null() => context.world = Some(record(key, value, "World")?),
                "material" => context.material = Some(if value.is_null() { None } else { Some(record(key, value, "Material")?) }),
                "edit_text" => {
                    context.edit_text = Some(if value.is_null() { None } else {
                        Some(record(key, value, "Text")?)
                    });
                }
                "id" if !value.is_null() => context.id = Some(datablock(key, value)?),
                "selected_ids" => {
                    let values = value.as_array().ok_or_else(|| ShimError::value("selected_ids expects a list of ID references"))?;
                    context.selected_ids = Some(values.iter().map(|v| datablock(key, v)).collect::<Rna<_>>()?);
                }
                "collection" if !value.is_null() => context.collection = Some(record(key, value, "Collection")?),
                "image" if !value.is_null() => context.image = Some(record(key, value, "Image")?),
                "mask" if !value.is_null() => context.mask = Some(record(key, value, "Mask")?),
                "area" | "region" | "world" | "id" | "collection" | "image" | "mask" => {}
                "view_layer" if context.scene.is_some() || overrides.contains_key("scene") => {
                    // temp_override supplies a view layer for a scene; scene-data operators
                    // below use only the scene and explicit object references.
                    let _ = record(key, value, "ViewLayer")?;
                }
                other => {
                    return Err(ShimError::unsupported(format!(
                        "context override '{other}': expected scene, sequencer_scene, view_layer, area, region, world, material, selected_objects, selected_editable_objects, active_object, object, constraint, active_pose_bone, light, collection, image, mask, edit_text, id, selected_ids, node_tree, active_node, freestyle_module, modifier, point_cache or particle_system"
                    )));
                }
            }
        }
        if let Some(name) = particle_name {
            let object = active.or_else(|| run.engine.active_object())
                .ok_or_else(|| ShimError::missing("particle_system override requires an active object"))?;
            particle_system = run.engine.collection_items(object, "particle_systems")?.into_iter()
                .find(|&system| run.engine.value(system).is_ok_and(|v| v.string("name") == name));
            if particle_system.is_none() {
                return Err(ShimError::missing(format!("particle system '{name}' on the active object")));
            }
        }
        let explicit_selected = selected.is_some();
        // An override of the active object alone is the object the operator works on.
        if selected.is_none() {
            selected = active.map(|object| vec![object]);
        }
        Ok(Self {
            selected,
            explicit_selected,
            override_active: active,
            constraint,
            active_pose_bone,
            light,
            node_tree,
            active_node,
            freestyle_module,
            freestyle_modifier,
            point_cache,
            particle_system,
            ..context
        })
    }

    fn area_space(&self, engine: &NativeEngine) -> Option<(i64, Handle)> {
        let area = self.area?;
        let area_type = engine.value(area).ok()?.int("spacetype");
        let space = engine.ptr(area, "spacedata.first").ok().flatten()?;
        Some((area_type, space))
    }

    fn scene(&self, engine: &NativeEngine) -> Rna<Handle> {
        if self.area_space(engine).is_some_and(|(ty, _)| ty == 8) {
            if let Some(scene) = self.sequencer_scene {
                return Ok(scene);
            }
        }
        self.scene.map_or_else(|| engine.active_scene(), Ok)
    }

    fn active(&self, engine: &NativeEngine) -> Option<Handle> {
        self.override_active.or_else(|| engine.active_object())
    }

    fn selected(&self, engine: &NativeEngine) -> Rna<Vec<Handle>> {
        match &self.selected {
            Some(selected) => Ok(selected.clone()),
            None => engine.selected_objects(),
        }
    }
}

fn scene_objects(engine: &NativeEngine) -> Rna<Vec<Handle>> {
    let scene = engine.active_scene()?;
    engine.collection_items(scene, "objects")
}

/// Remove objects as Blender's delete does: what pointed at one (a scene's camera, a child's
/// parent, a constraint's target, a modifier's object, a driver's variable) lets go of it.
fn delete(engine: &mut NativeEngine, doomed: &[Handle]) -> Rna<()> {
    for object in doomed {
        engine.remove_object_unlinking(*object)?;
    }
    Ok(())
}

fn duplicate(
    engine: &mut NativeEngine,
    linked: bool,
    targets: &Targets,
    result: Option<&mut Vec<Handle>>,
) -> Rna<&'static str> {
    let objects = targets.selected(engine)?;
    if objects.is_empty() {
        return Ok("CANCELLED");
    }
    let previous = if targets.explicit_selected || targets.override_active.is_some() {
        Some((engine.selected_objects()?, engine.active_object()))
    } else {
        None
    };
    let master = engine.ptr(engine.active_scene()?, "collection")?;
    let memberships = master
        .into_iter()
        .chain(engine.items(Kind::Collection))
        .filter(|&collection| engine.value(collection).is_ok_and(|value| value.ptr("id.lib") == 0))
        .map(|collection| Ok((collection, engine.collection_items(collection, "objects")?)))
        .collect::<Rna<Vec<_>>>()?;
    let mut copies = std::collections::HashMap::new();
    let mut data_copies = std::collections::HashMap::new();
    for &object in &objects {
        let copy = engine.copy_id(object)?;
        if !linked && let Some(data) = engine.ptr(object, "data")? {
            let new_data = match data_copies.entry(data.old()) {
                std::collections::hash_map::Entry::Occupied(entry) => *entry.get(),
                std::collections::hash_map::Entry::Vacant(entry) => *entry.insert(engine.copy_id(data)?),
            };
            engine.set_ptr(copy, "data", Some(new_data))?;
        }
        for (collection, members) in &memberships {
            if members.contains(&object) {
                engine.link_object(*collection, copy)?;
            }
        }
        copies.insert(object.old(), copy);
    }
    for &object in &objects {
        if let Some(parent) = engine.ptr(object, "parent")?
            && let Some(&parent) = copies.get(&parent.old())
        {
            engine.set_ptr(copies[&object.old()], "parent", Some(parent))?;
        }
    }
    if let Some((selected, active)) = previous {
        engine.select(&selected, active)?;
    } else {
        let active = targets.active(engine).and_then(|object| copies.get(&object.old())).copied();
        let selected: Vec<_> = objects.iter().map(|object| copies[&object.old()]).collect();
        engine.select(&selected, active)?;
    }
    if let Some(result) = result {
        result.extend(objects.iter().map(|ob| copies[&ob.old()]));
    }
    Ok("FINISHED")
}

fn extension_poll(op: &Op, run: &Run<'_>, targets: &Targets) -> bool {
    let mode = targets.active(run.engine).map_or("OBJECT", |active| run.object_mode(active));
    (op.poll)(run.engine, targets, mode)
}

/// Run one operator on a staged document: an operator that fails leaves nothing of itself.
fn execute(
    engine: &mut NativeEngine,
    op: &str,
    extension: Option<&Op>,
    kwargs: &Map<String, Value>,
    targets: &Targets,
    warnings: &mut Vec<String>,
) -> Rna<&'static str> {
    if let Some(extension) = extension {
        return (extension.run)(engine, kwargs, targets, warnings);
    }
    if op.starts_with("curve.primitive_") || op.starts_with("surface.primitive_") {
        return curve_primitives::add(op, engine, kwargs, targets);
    }
    const FILL: &[&str] = &["NOTHING", "NGON", "TRIFAN"];
    if op.starts_with("mesh.primitive_") {
        let placement = if op == "mesh.primitive_torus_add" {
            Placement::with_cursor(kwargs, Some((engine, engine.active_scene()?)))?
        } else {
            Placement::of(kwargs)?
        };
        let (name, shape) = match op {
            "mesh.primitive_plane_add" => {
                ("Plane", plane(number(kwargs, "size", 2., 0., SIZE_MAX)?))
            }
            "mesh.primitive_cube_add" => ("Cube", cube(number(kwargs, "size", 2., 0., SIZE_MAX)?)),
            "mesh.primitive_uv_sphere_add" => {
                let segments = count(kwargs, "segments", 32, 3, 100_000)?;
                let rings = count(kwargs, "ring_count", 16, 3, 100_000)?;
                addressable(segments.saturating_mul(rings))?;
                (
                    "Sphere",
                    uv_sphere(segments, rings, number(kwargs, "radius", 1., 0., SIZE_MAX)?),
                )
            }
            "mesh.primitive_cylinder_add" => {
                let radius = number(kwargs, "radius", 1., 0., SIZE_MAX)?;
                (
                    "Cylinder",
                    frustum(
                        count(kwargs, "vertices", 32, 3, VERTICES_MAX)?,
                        radius,
                        radius,
                        number(kwargs, "depth", 2., 0., SIZE_MAX)?,
                        choice(kwargs, "end_fill_type", "NGON", FILL)?,
                    ),
                )
            }
            "mesh.primitive_cone_add" => {
                let bottom = number(kwargs, "radius1", 1., 0., SIZE_MAX)?;
                let top = number(kwargs, "radius2", 0., 0., SIZE_MAX)?;
                if bottom == 0. && top == 0. {
                    return Err(ShimError::value(
                        "radius1 and radius2 are both 0: the cone has no surface",
                    ));
                }
                (
                    "Cone",
                    frustum(
                        count(kwargs, "vertices", 32, 3, VERTICES_MAX)?,
                        bottom,
                        top,
                        number(kwargs, "depth", 2., 0., SIZE_MAX)?,
                        choice(kwargs, "end_fill_type", "NGON", FILL)?,
                    ),
                )
            }
            "mesh.primitive_grid_add" => {
                let xs = count(kwargs, "x_subdivisions", 10, 1, VERTICES_MAX)?;
                let ys = count(kwargs, "y_subdivisions", 10, 1, VERTICES_MAX)?;
                addressable((xs + 1).saturating_mul(ys + 1))?;
                (
                    "Grid",
                    grid(xs, ys, number(kwargs, "size", 2., 0., SIZE_MAX)?),
                )
            }
            "mesh.primitive_circle_add" => (
                "Circle",
                circle(
                    count(kwargs, "vertices", 32, 3, VERTICES_MAX)?,
                    number(kwargs, "radius", 1., 0., SIZE_MAX)?,
                    choice(kwargs, "fill_type", "NOTHING", FILL)?,
                ),
            ),
            "mesh.primitive_ico_sphere_add" => {
                let subs = count(kwargs, "subdivisions", 2, 1, 10)?;
                let radius = number(kwargs, "radius", 1., 0., SIZE_MAX)?;
                ("Icosphere", ico_sphere(subs, radius))
            }
            "mesh.primitive_torus_add" => {
                let major_seg = count(kwargs, "major_segments", 48, 3, 10_000)?;
                let minor_seg = count(kwargs, "minor_segments", 12, 3, 10_000)?;
                addressable(major_seg.saturating_mul(minor_seg))?;
                let mode = choice(kwargs, "mode", "MAJOR_MINOR", &["MAJOR_MINOR", "EXT_INT"])?;
                let (major_rad, minor_rad) = if mode == "EXT_INT" {
                    let ext = number(kwargs, "abso_major_rad", 1.25, 0., SIZE_MAX)?;
                    let int = number(kwargs, "abso_minor_rad", 0.75, 0., SIZE_MAX)?;
                    let minor = (ext - int) * 0.5;
                    (int + minor, minor)
                } else {
                    (
                        number(kwargs, "major_radius", 1., 0., SIZE_MAX)?,
                        number(kwargs, "minor_radius", 0.25, 0., SIZE_MAX)?,
                    )
                };
                ("Torus", torus(major_seg, minor_seg, major_rad, minor_rad))
            }
            "mesh.primitive_monkey_add" => {
                let size = number(kwargs, "size", 2., 0., SIZE_MAX)?;
                ("Suzanne", monkey(size))
            }
            other => {
                return Err(ShimError::unsupported(format!(
                    "bpy.ops.{other} has no native body"
                )));
            }
        };
        let calc_uvs = kwargs.get("calc_uvs") != Some(&Value::Bool(false))
            && kwargs.get("generate_uvs") != Some(&Value::Bool(false));
        if !calc_uvs {
            warnings.push("the new mesh has no UV map (calc_uvs is false)".into());
        }
        // In edit mode the shape joins the edited mesh instead of making an object.
        let editing = targets.active(engine).is_some_and(|object| {
            engine.value(object).is_ok_and(|v| v.int("type") == 1 && v.int("mode") == 1)
        });
        if editing {
            return mesh_edit::add_edit_primitive(engine, targets, shape, &placement, calc_uvs);
        }
        let bmesh_primitive = op != "mesh.primitive_torus_add";
        let active_face = (!bmesh_primitive).then_some(0);
        add_mesh(engine, name, shape, &placement, calc_uvs, bmesh_primitive, active_face)?;
        return Ok("FINISHED");
    }
    match op {
        "object.text_add" => {
            let placement = Placement::of(kwargs)?;
            let size = number(kwargs, "size", 1., 0., SIZE_MAX)?;
            let curve = engine.legacy_curve_new("Text", "FONT")?;
            engine.set_json(curve, "size", json!(size))?;
            let object = add_object(engine, "Text", Some(curve), &placement)?;
            if placement.enter_editmode {
                engine.set_i32(object, "mode", 1)?;
            }
        }
        "object.empty_add" => {
            let placement = Placement::of(kwargs)?;
            let kind = choice(kwargs, "type", "PLAIN_AXES", &[
                "PLAIN_AXES", "ARROWS", "SINGLE_ARROW", "CIRCLE", "CUBE", "CONE", "SPHERE", "IMAGE",
            ])?;
            let size = number(kwargs, "radius", 1., 0.0001, 1000.)?;
            let object = add_object(engine, "Empty", None, &placement)?;
            engine.set_json(object, "empty_display_type", json!(kind))?;
            engine.set_json(object, "empty_display_size", json!(size))?;
        }
        "object.metaball_add" => {
            let mut placement = Placement::of(kwargs)?;
            placement.scale = None;
            let kind = choice(kwargs, "type", "BALL", &["BALL", "CAPSULE", "PLANE", "ELLIPSOID", "CUBE"])?;
            let radius = number(kwargs, "radius", 2., 0., 5000.)?;
            let data = engine.create(Kind::MetaBall, "Mball")?;
            let element = engine.apidata_mball_element(data, if kind == "CAPSULE" { "TUBE" } else { kind })?;
            engine.set_json(element, "radius", json!(radius))?;
            let sizes = if kind == "ELLIPSOID" { [1.2, 0.8, 1.] } else { [1.; 3] };
            for (property, size) in ["size_x", "size_y", "size_z"].into_iter().zip(sizes) {
                engine.set_json(element, property, json!(radius * 0.5 * size))?;
            }
            let object = add_object(engine, "Mball", Some(data), &placement)?;
            if placement.enter_editmode {
                engine.set_i32(object, "mode", 1)?;
            }
        }
        "object.volume_import" => {
            let placement = Placement::of(kwargs)?;
            let raw = kwargs
                .get("filepath")
                .and_then(Value::as_str)
                .ok_or_else(|| ShimError::value("filepath expects a string"))?;
            if raw.is_empty() {
                return Err(ShimError::value("filepath cannot be empty"));
            }
            let resolved = super::rna::resolve_operator_media_path(engine, raw, "object.volume_import")?;
            let stem = resolved
                .file_stem()
                .and_then(|s| s.to_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("Volume");
            let vol = engine.create(Kind::Volume, stem)?;
            let stored = if kwargs.get("relative_path") == Some(&Value::Bool(true))
                && !engine.file_path().is_empty()
            {
                raw.to_owned()
            } else {
                resolved.to_string_lossy().into_owned()
            };
            engine.set_volume_filepath(vol, &stored)?;
            add_object(engine, stem, Some(vol), &placement)?;
        }
        "image.new" => {
            let name = kwargs
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("Untitled");
            let w = count(kwargs, "width", 1024, 1, 32768)? as u32;
            let h = count(kwargs, "height", 1024, 1, 32768)? as u32;
            let alpha = kwargs.get("alpha").and_then(Value::as_bool).unwrap_or(true);
            let float_buf = kwargs.get("float").and_then(Value::as_bool).unwrap_or(false);
            let tiled = kwargs.get("tiled").and_then(Value::as_bool).unwrap_or(false);
            let mut color = [0.0_f32, 0.0, 0.0, 1.0];
            if let Some(arr) = kwargs.get("color").and_then(Value::as_array) {
                if arr.len() != 3 && arr.len() != 4 {
                    return Err(ShimError::value("color expects 3 or 4 numbers"));
                }
                for (i, item) in arr.iter().enumerate() {
                    color[i] = item
                        .as_f64()
                        .filter(|n| n.is_finite())
                        .ok_or_else(|| ShimError::value("color expects finite numbers"))?
                        as f32;
                }
            }
            let img = engine.create(Kind::Image, name)?;
            engine.set_image_generated_meta(img, w, h, color, float_buf, alpha)?;
            if tiled {
                engine.set_str(img, "source", "TILED")?;
            }
        }
        "cachefile.open" => {
            let path = kwargs.get("filepath").and_then(Value::as_str)
                .filter(|path| !path.is_empty())
                .ok_or_else(|| ShimError::value("No filepath given"))?;
            let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
            engine.transaction(|engine| {
                let handle = engine.create(Kind::CacheFile, name)?;
                engine.set_json(handle, "filepath", json!(path))
            })?;
        }
        "file.make_paths_relative" => {
            let blend_path = engine.file_path();
            if !blend_path.is_empty()
                && let Some(base) = std::path::Path::new(&blend_path).parent()
                && let Ok(canon_base) = std::fs::canonicalize(base)
            {
                let to_rel = |raw: &str| -> Option<String> {
                    if raw.is_empty() || raw.starts_with("//") {
                        return None;
                    }
                    let p = std::path::Path::new(raw);
                    let canon = std::fs::canonicalize(p).unwrap_or_else(|_| {
                        if p.is_absolute() {
                            p.to_path_buf()
                        } else {
                            canon_base.join(p)
                        }
                    });
                    let base_comps: Vec<_> = canon_base.components().collect();
                    let tgt_comps: Vec<_> = canon.components().collect();
                    if base_comps.first() != tgt_comps.first() {
                        return None;
                    }
                    let mut common = 0;
                    while common < base_comps.len()
                        && common < tgt_comps.len()
                        && base_comps[common] == tgt_comps[common]
                    {
                        common += 1;
                    }
                    let mut rel = String::from("//");
                    let mut first = true;
                    for _ in common..base_comps.len() {
                        if !first {
                            rel.push('/');
                        }
                        rel.push_str("..");
                        first = false;
                    }
                    for comp in &tgt_comps[common..] {
                        if !first {
                            rel.push('/');
                        }
                        rel.push_str(&comp.as_os_str().to_string_lossy());
                        first = false;
                    }
                    Some(rel)
                };
                for img in engine.items(Kind::Image) {
                    if engine.value(img).is_ok_and(|v| v.ptr("id.lib") == 0)
                        && let Ok(fp) = engine.image_filepath(img)
                        && let Some(rel) = to_rel(&fp)
                    {
                        let _ = engine.set_image_filepath(img, &rel);
                    }
                }
                for vol in engine.items(Kind::Volume) {
                    if engine.value(vol).is_ok_and(|v| v.ptr("id.lib") == 0)
                        && let Ok(fp) = engine.volume_filepath(vol)
                        && let Some(rel) = to_rel(&fp)
                    {
                        let _ = engine.set_volume_filepath(vol, &rel);
                    }
                }
            }
        }
        "file.make_paths_absolute" => {
            let blend_path = engine.file_path();
            if !blend_path.is_empty() {
                for img in engine.items(Kind::Image) {
                    if engine.value(img).is_ok_and(|v| v.ptr("id.lib") == 0)
                        && let Ok(fp) = engine.image_filepath(img)
                        && fp.starts_with("//")
                        && let Ok(exp) = crate::expand_path(&fp, &blend_path)
                    {
                        let _ = engine.set_image_filepath(img, &exp);
                    }
                }
                for vol in engine.items(Kind::Volume) {
                    if engine.value(vol).is_ok_and(|v| v.ptr("id.lib") == 0)
                        && let Ok(fp) = engine.volume_filepath(vol)
                        && fp.starts_with("//")
                        && let Ok(exp) = crate::expand_path(&fp, &blend_path)
                    {
                        let _ = engine.set_volume_filepath(vol, &exp);
                    }
                }
            }
        }
        "file.pack_all" => {
            for img in engine.items(Kind::Image) {
                if engine.value(img).is_ok_and(|v| v.ptr("id.lib") == 0)
                    && engine.image_packed_bytes(img).ok().flatten().is_none()
                {
                    if let Ok(px) = engine.image_pixels(img) {
                        let is_float = engine.value(img).is_ok_and(|v| v.int("gen_flag") & 1 != 0);
                        let _ = engine.set_image_pixels_as(img, &px, if is_float { "OPEN_EXR" } else { "PNG" });
                        engine.image_clear_dirty(img, true);
                    } else if let Ok(raw) = engine.image_filepath(img)
                        && !raw.is_empty()
                        && let Ok(resolved) = super::rna::resolve_operator_media_path(engine, &raw, "file.pack_all")
                        && let Ok(bytes) = std::fs::read(&resolved)
                    {
                        let _ = engine.set_image_packed_bytes(img, &bytes);
                        engine.image_clear_dirty(img, true);
                    }
                }
            }
        }
        "outliner.orphans_purge" => {
            let do_local = kwargs.get("do_local_ids").and_then(Value::as_bool).unwrap_or(true);
            let do_linked = kwargs.get("do_linked_ids").and_then(Value::as_bool).unwrap_or(true);
            let do_rec = kwargs.get("do_recursive").and_then(Value::as_bool).unwrap_or(false);
            engine.orphans_purge(do_local, do_linked, do_rec)?;
        }
        "object.select_all" => {
            let action = choice(
                kwargs,
                "action",
                "TOGGLE",
                &["TOGGLE", "SELECT", "DESELECT", "INVERT"],
            )?;
            let all = scene_objects(engine)?;
            let selected = engine.selected_objects()?;
            let next: Vec<Handle> = match action {
                "SELECT" => all,
                "DESELECT" => Vec::new(),
                "INVERT" => all
                    .into_iter()
                    .filter(|object| !selected.contains(object))
                    .collect(),
                _ if selected.is_empty() => all,
                _ => Vec::new(),
            };
            let active = engine.active_object();
            engine.select(&next, active)?;
        }
        "object.transform_apply" => {
            let flag = |key, default| match kwargs.get(key) {
                None => Ok(default),
                Some(Value::Bool(value)) => Ok(*value),
                _ => Err(ShimError::value(format!("'{key}' expects a boolean"))),
            };
            let (location, rotation, scale) = (flag("location", true)?, flag("rotation", true)?, flag("scale", true)?);
            let _ = flag("properties", true)?;
            let flip = flag("corrective_flip_normals", true)?;
            let isolate = flag("isolate_users", false)?;
            if !location && !rotation && !scale { return Ok("CANCELLED"); }
            let mut changed = false;
            for object in targets.selected(engine)? {
                let kind = engine.value(object)?.int("type");
                if kind == 0 { continue; }
                if kind != 1 { return Err(ShimError::unsupported("transform_apply is implemented for mesh objects")); }
                engine.apply_mesh_object_transform(object, location, rotation, scale, flip, isolate)?;
                changed = true;
            }
            if !changed { return Ok("CANCELLED"); }
        }
        "object.duplicate" => return duplicate(engine, object_author::flag(kwargs, "linked", false)?, targets, None),
        "object.delete" => {
            let doomed = targets.selected(engine)?;
            if doomed.is_empty() {
                return Ok("CANCELLED");
            }
            delete(engine, &doomed)?;
        }
        other => {
            return Err(ShimError::unsupported(format!(
                "bpy.ops.{other} has no native body"
            )));
        }
    }
    Ok("FINISHED")
}

fn object_of(name: &str, value: Option<&HostValue>) -> Result<Map<String, Value>, HostValue> {
    match value {
        Some(HostValue::String(text)) => serde_json::from_str::<Value>(&text.to_string_lossy())
            .ok()
            .and_then(|value| value.as_object().cloned())
            .ok_or_else(|| {
                thrown(&ShimError::invalid(format!(
                    "{name}: its arguments are not a JSON object"
                )))
            }),
        _ => Ok(Map::new()),
    }
}

/// `__rna.op(id, kwargs_json | null, override_json | null)`: poll (null kwargs) or run a native
/// operator.
pub(super) fn call(args: Vec<HostValue>) -> Result<HostValue, HostValue> {
    let Some(op) = name_of(&args) else {
        return Err(thrown(&ShimError::invalid(
            "bpy.ops: expected an operator id",
        )));
    };
    let name = format!("bpy.ops.{op}");
    let poll = !matches!(args.get(1), Some(HostValue::String(_)));
    let kwargs = object_of(&name, args.get(1))?;
    let overrides = object_of(&name, args.get(2))?;
    let outcome = with_run(|run| {
        if run.cancelled() {
            return Err(HostValue::Interrupt);
        }
        let local_edit = !poll && mesh_edit::local_edit_candidate(&op, &kwargs);
        use super::host::{Boundary, publish};
        // Operator probes and a following cage edit can keep the current batch.
        let boundary = if local_edit || poll { Boundary::EditOperator } else { Boundary::Document };
        publish(run, boundary).map_err(|error| thrown(&error))?;
        let refusal = run.policy.operator_arguments_refusal(&op, &kwargs);
        let registered = spec(&op);
        let host_io = super::host_io::binding(&op);
        let library_targets = (op == "object.make_override_library").then(|| {
            let targets = Targets::of(run, &overrides).ok()?;
            let active = targets.active(run.engine)?;
            let selected = targets.selected(run.engine).ok()?;
            (run.object_mode(active) == "OBJECT" && selected.contains(&active)
                && crate::handlers::asset_operators::object_make_override_poll(run.engine, Some(active)))
                .then_some((active, selected))
        }).flatten();
        let export_targets = matches!(op.as_str(), "uv.export_layout" | "export_anim.bvh"
            | "object.multires_external_save" | "object.multires_external_pack")
            .then(|| Targets::of(run, &overrides).ok()).flatten();
        let export_active = export_targets.as_ref().and_then(|t| t.active(run.engine));
        let host_context_available = match op.as_str() {
            "object.make_override_library" => library_targets.is_some(),
            "object.posemode_toggle" => Targets::of(run, &overrides).ok().and_then(|t| t.active(run.engine))
                .is_some_and(|h| run.engine.value(h).is_ok_and(|v| v.int("type") == 25 && v.ptr("id.lib") == 0)),
            "uv.export_layout" => crate::native_assets_ops::uv_layout::poll(run.engine, export_active),
            "export_anim.bvh" => crate::native_assets_ops::bvh::poll(run.engine, export_active),
            "object.multires_external_save" | "object.multires_external_pack" => {
                export_active.is_some_and(|object| run.object_mode(object) != "EDIT"
                    && run.engine.value(object).is_ok_and(|v| v.int("type") == 1 && v.ptr("id.lib") == 0))
            }
            _ => true,
        };
        // A poll answers; it does not throw for an operator this run cannot call.
        if poll {
            let served = refusal.is_none()
                && host_context_available
                && match registered {
                    Some((_, extension)) => Targets::of(run, &overrides).is_ok_and(|targets| {
                        extension.is_none_or(|entry| extension_poll(entry, run, &targets))
                    }),
                    None => host_io.is_some_and(|binding| binding.bound.is_some()),
                };
            return Ok(HostValue::Bool(served));
        }
        if let Some(error) = refusal {
            return Err(refused(run, error));
        }
        // An operator whose body is the session's file reader or writer.
        if let Some(binding) = host_io {
            if !host_context_available {
                return Err(thrown(&ShimError::invalid(format!("{name}: poll() failed, context is incorrect"))));
            }
            let Some(entry) = binding.bound else {
                return Err(thrown(&ShimError::unsupported(binding.unavailable())));
            };
            let started = Instant::now();
            let jail = std::sync::Arc::clone(&run.jail);
            fn resolve_override_value(run: &super::scope::Run<'_>, v: &Value) -> Value {
                match v {
                    Value::Object(map) if map.len() == 1 && map.contains_key("__r") => map["__r"]
                        .as_f64()
                        .and_then(|id| run.refs.record(id).ok())
                        .and_then(|h| run.engine.value(h).ok())
                        .map(|rec| Value::String(rec.id_name().to_owned()))
                        .unwrap_or_else(|| v.clone()),
                    Value::Array(items) => Value::Array(
                        items
                            .iter()
                            .map(|item| resolve_override_value(run, item))
                            .collect(),
                    ),
                    _ => v.clone(),
                }
            }
            let resolved_overrides = if let Some((active, selected)) = library_targets {
                json!({
                    "active": active.old().to_string(),
                    "selected": selected.into_iter().map(|object| object.old().to_string()).collect::<Vec<_>>(),
                })
            } else if overrides.is_empty() {
                Value::Null
            } else {
                Value::Object(
                    overrides
                        .iter()
                        .map(|(k, v)| (k.clone(), resolve_override_value(run, v)))
                        .collect(),
                )
            };
            let result = entry(&mut super::host_io::HostIoCall {
                engine: &mut *run.engine,
                jail: &jail,
                files: run.commands.files(),
                kwargs: &kwargs,
                overrides: resolved_overrides,
                active_object: export_active,
                selected_objects: export_targets.and_then(|t| t.selected),
            });
            run.stats.record(&name, &result, None, started);
            if run.cancelled() {
                return Err(HostValue::Interrupt);
            }
            return match result {
                Ok(value) => {
                    run.touched = true;
                    let status = value["status"].as_str().unwrap_or("FINISHED").to_owned();
                    Ok(HostValue::array([HostValue::from(status)]))
                }
                Err(error) => Err(super::rna::command_thrown(&name, &error)),
            };
        }
        let Some((keys, extension)) = registered else {
            return Err(refused(run, missing_operator(&op, &name)));
        };
        let adds = accepts_placement(&op);
        if let Some(unknown) = kwargs.keys().find(|key| {
            !keys.contains(&key.as_str()) && !(adds && PLACEMENT.contains(&key.as_str()))
        }) {
            let message = format!(
                "{name}: Unknown operator argument '{unknown}' (unexpected keyword argument)"
            );
            return Err(HostValue::Error(Box::new(
                HostError::named("TypeError", message).with_field("code", ba_core::dom::RNA_TYPE),
            )));
        }
        let targets = match Targets::of(run, &overrides) {
            Ok(targets) => targets,
            Err(error) => {
                let message = error.message
                    .strip_prefix("context override '")
                    .and_then(|s| s.split_once("': "))
                    .map_or_else(|| error.message.clone(), |(key, why)| format!("context_override.{key}: {why}"));
                return Err(refused(run, CommandError::new(ErrorCode::ValidationError, format!("{name}: {message}"))));
            }
        };
        if op == "object.posemode_toggle" && !host_context_available
            || extension.is_some_and(|entry| !extension_poll(entry, run, &targets))
        {
            return Err(thrown(&ShimError::invalid(format!(
                "{name}: poll() failed, context is incorrect"
            ))));
        }
        if matches!(op.as_str(), "object.mode_set" | "object.mode_set_with_submode" | "object.editmode_toggle" | "object.posemode_toggle") {
            let started = Instant::now();
            let step = (|| -> Rna<&'static str> {
                let target = targets
                    .active(run.engine)
                    .ok_or_else(|| ShimError::invalid("context has no active object"))?;
                let requested = if op == "object.editmode_toggle" { "EDIT" } else if op == "object.posemode_toggle" { "POSE" } else { choice(
                    &kwargs,
                    "mode",
                    "OBJECT",
                    &[
                        "OBJECT",
                        "EDIT",
                        "POSE",
                        "SCULPT",
                        "VERTEX_PAINT",
                        "WEIGHT_PAINT",
                        "TEXTURE_PAINT",
                        "SCULPT_CURVES",
                        "PAINT_GREASE_PENCIL",
                        "SCULPT_GREASE_PENCIL",
                        "WEIGHT_GREASE_PENCIL",
                        "VERTEX_GREASE_PENCIL",
                    ],
                )? };
                let toggle = matches!(op.as_str(), "object.editmode_toggle" | "object.posemode_toggle") || object_author::flag(&kwargs, "toggle", false)?;
                let next = if toggle && run.object_mode(target) == requested {
                    "OBJECT"
                } else {
                    requested
                };
                let ob_type = run.engine.value(target)?.int("type");
                let mesh_select_mode = kwargs.get("mesh_select_mode").map(object_author::mesh_submode).transpose()?.unwrap_or(0);
                let ok = match next {
                    "OBJECT" => true,
                    "POSE" => ob_type == 25,
                    "EDIT" => matches!(ob_type, 1 | 2 | 3 | 4 | 5 | 22 | 25 | 27 | 30),
                    "SCULPT_CURVES" => ob_type == 27,
                    "SCULPT" | "VERTEX_PAINT" | "WEIGHT_PAINT" | "TEXTURE_PAINT" => ob_type == 1,
                    "PAINT_GREASE_PENCIL" | "SCULPT_GREASE_PENCIL" | "WEIGHT_GREASE_PENCIL" | "VERTEX_GREASE_PENCIL" => ob_type == 30,
                    _ => false,
                };
                if !ok {
                    return Err(ShimError::value(format!(
                        "object cannot enter mode '{next}'"
                    )));
                }
                if ob_type == 25 && run.engine.value(target)?.ptr("id.lib") == 0 {
                    let _ = run.engine.ensure_object_pose(target)?;
                }
                let mode_bits: i32 = match next {
                    "OBJECT" => 0,
                    "EDIT" => 1,
                    "SCULPT" => 2,
                    "VERTEX_PAINT" => 4,
                    "WEIGHT_PAINT" => 8,
                    "TEXTURE_PAINT" => 16,
                    "POSE" => 64,
                    "SCULPT_CURVES" => 1 << 12,
                    "PAINT_GREASE_PENCIL" => 1 << 8,
                    "SCULPT_GREASE_PENCIL" => 1 << 9,
                    "WEIGHT_GREASE_PENCIL" => 1 << 10,
                    "VERTEX_GREASE_PENCIL" => 1 << 11,
                    _ => 0,
                };
                let mut affected = vec![target];
                if next == "EDIT" {
                    for sel in targets.selected(run.engine).unwrap_or_default() {
                        if sel != target
                            && run.engine.value(sel).is_ok_and(|v| v.int("type") == ob_type)
                        {
                            affected.push(sel);
                        }
                    }
                } else if next == "OBJECT" {
                    for sel in run.engine.items(Kind::Object) {
                        if sel != target && run.object_mode(sel) == "EDIT" {
                            affected.push(sel);
                        }
                    }
                }
                for ob in affected {
                    if run.engine.value(ob).is_ok_and(|v| v.ptr("id.lib") == 0) {
                        if next != "EDIT" && run.object_mode(ob) == "EDIT"
                            && run.engine.value(ob).is_ok_and(|v| v.int("type") == 1)
                        {
                            run.engine.mesh_finish_edit_uv_selection(ob)?;
                        }
                        if matches!(mode_bits, 0 | 1) && run.engine.value(ob).is_ok_and(|v| v.int("type") == 1) {
                            let _ = run.engine.mesh_set_edit_mode(ob, mode_bits);
                        } else {
                            let _ = run.engine.set_i32(ob, "mode", mode_bits);
                        }
                    }
                    if next == "OBJECT" {
                        run.modes.remove(&ob.old());
                    } else {
                        run.modes.insert(ob.old(), next.to_owned());
                    }
                }
                if next == "EDIT" && ob_type == 1 && mesh_select_mode != 0 {
                    run.engine.mesh_set_select_mode(mesh_select_mode)?;
                }
                Ok("FINISHED")
            })()
            .map_err(|mut error| {
                error.message = format!("{name}: {}", error.message);
                error
            });
            let recorded: Result<(), CommandError> = match &step {
                Ok(_) => Ok(()),
                Err(error) => Err(super::rna::shim_command_error(error.clone())),
            };
            run.stats.record(&name, &recorded, None, started);
            return match step {
                Ok(status) => Ok(HostValue::array([HostValue::from(status)])),
                Err(error) => Err(thrown(&error)),
            };
        }
        let started = Instant::now();
        let mut warnings = Vec::new();
        let result = (|| {
            if local_edit {
                if let Some(status) = mesh_edit::run_local_edit(run, &op, &kwargs, &targets)? {
                    return Ok(status);
                }
                run.flush_edit_cage()?;
            }
            run.engine.transaction(|engine| {
                execute(engine, &op, extension, &kwargs, &targets, &mut warnings)
            })
        })()
            .map_err(|mut error| {
                error.message = format!("{name}: {}", error.message);
                error
            });
        let recorded: Result<(), CommandError> = match &result {
            Ok(_) => Ok(()),
            Err(error) => Err(super::rna::shim_command_error(error.clone())),
        };
        run.stats.record(&name, &recorded, None, started);
        match result {
            Ok(status) => {
                run.touched = true;
                if matches!(op.as_str(), "ed.undo" | "ed.redo") && status == "FINISHED" {
                    run.modes.clear();
                    run.held.clear();
                    run.held_values.clear();
                    run.pending_actions.clear();
                }
                for warning in warnings {
                    let line = format!("{name}: {warning}");
                    if run.warnings.len() < 20 && !run.warnings.contains(&line) {
                        run.warnings.push(line);
                    }
                }
                Ok(HostValue::array(status.split('|').map(HostValue::from)))
            }
            Err(error) => Err(thrown(&error)),
        }
    });
    outcome.unwrap_or_else(|| Err(not_serving(&name)))
}
