//! Headless UV operators on the authored edit mesh and its active corner layer.

use super::{Op, Rna, Targets, choice, number};
use ba_blend::mesh::Mesh;
use ba_core::{
    bmesh::uv::{
        self, Bounds, Box2, Chart, Island, Margin, PackOptions, Projection, Rotation, Topology,
        UnwrapMethod,
    },
    dom::{
        BA_ERR_NOT_FOUND, Handle, MeshAttributeDomain as Domain, MeshAttributeType,
        MeshAttributeValues, NativeEngine, ShimError,
    },
};
use glam::{DMat3, DMat4, DVec2, DVec3};
use serde_json::{Map, Value, json};
use std::{collections::HashSet, f64::consts::FRAC_PI_2};

type Kw = Map<String, Value>;
const OK: Rna<&str> = Ok("FINISHED");
const EMPTY: Rna<&str> = Ok("CANCELLED");

pub(super) const OPS: &[Op] = &[
    Op {
        id: "uv.unwrap",
        keys: &[
            "method",
            "fill_holes",
            "correct_aspect",
            "use_subsurf_data",
            "use_original_bounds",
            "margin_method",
            "margin",
            "no_flip",
            "iterations",
            "use_weights",
            "weight_group",
            "weight_factor",
        ],
        poll: edit_mesh,
        run: unwrap,
    },
    Op {
        id: "uv.smart_project",
        keys: &[
            "angle_limit",
            "margin_method",
            "rotate_method",
            "island_margin",
            "area_weight",
            "correct_aspect",
            "scale_to_bounds",
        ],
        poll: edit_mesh,
        run: smart_project,
    },
    Op {
        id: "uv.cube_project",
        keys: &[
            "cube_size",
            "correct_aspect",
            "clip_to_bounds",
            "scale_to_bounds",
        ],
        poll: edit_mesh,
        run: cube_project,
    },
    Op {
        id: "uv.cylinder_project",
        keys: &[
            "direction",
            "align",
            "pole",
            "seam",
            "radius",
            "correct_aspect",
            "clip_to_bounds",
            "scale_to_bounds",
        ],
        poll: edit_mesh,
        run: cylinder_project,
    },
    Op {
        id: "uv.sphere_project",
        keys: &[
            "direction",
            "align",
            "pole",
            "seam",
            "correct_aspect",
            "clip_to_bounds",
            "scale_to_bounds",
        ],
        poll: edit_mesh,
        run: sphere_project,
    },
    Op {
        id: "uv.project_from_view",
        keys: &["orthographic","camera_bounds","correct_aspect","clip_to_bounds","scale_to_bounds"],
        poll: project_from_view_poll,
        run: project_from_camera,
    },
    Op {
        id: "uv.reset",
        keys: &[],
        poll: edit_mesh,
        run: reset,
    },
    Op {
        id: "uv.pack_islands",
        keys: &[
            "udim_source",
            "rotate",
            "rotate_method",
            "scale",
            "merge_overlap",
            "margin_method",
            "margin",
            "pin",
            "pin_method",
            "shape_method",
        ],
        poll: edit_uv,
        run: pack_islands,
    },
    Op {
        id: "uv.average_islands_scale",
        keys: &["scale_uv", "shear"],
        poll: edit_uv,
        run: average,
    },
    Op {
        id: "uv.minimize_stretch",
        keys: &["fill_holes", "blend", "iterations"],
        poll: edit_uv,
        run: minimize,
    },
    Op {
        id: "uv.pin",
        keys: &["clear", "invert"],
        poll: edit_uv,
        run: pin,
    },
    Op {
        id: "uv.seams_from_islands",
        keys: &["mark_seams", "mark_sharp"],
        poll: edit_uv,
        run: seams,
    },
];

fn edit_mesh(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    mode == "EDIT"
        && t.active(e)
            .is_some_and(|o| e.value(o).is_ok_and(|v| v.int("type") == 1))
}

pub(super) fn edit_uv(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    edit_mesh(e, t, mode)
        && t.active(e).is_some_and(|o| {
            e.mesh_attributes(o).is_ok_and(|attrs| {
                attrs
                    .iter()
                    .any(|a| a.domain == "CORNER" && a.data_type == "FLOAT2" && a.len != 0)
            })
        })
}

fn flag(p: &Kw, key: &str, default: bool) -> Rna<bool> {
    match p.get(key) {
        None => Ok(default),
        Some(Value::Bool(v)) => Ok(*v),
        Some(_) => Err(ShimError::value(format!("'{key}' expects a boolean"))),
    }
}

fn require_false(p: &Kw, key: &str) -> Rna<()> {
    if flag(p, key, false)? {
        return Err(ShimError::unsupported(format!(
            "'{key}=true' is not supported by the headless UV operator"
        )));
    }
    Ok(())
}

pub(super) fn setting_int(e: &NativeEngine, setting: &str, default: i64) -> Rna<i64> {
    let scene = e.active_scene()?;
    Ok(e.ptr(scene, "tool_settings")?
        .map(|h| {
            e.value(h).map(|v| {
                if v.field(setting).is_some() {
                    v.int(setting)
                } else {
                    default
                }
            })
        })
        .transpose()?
        .unwrap_or(default))
}

fn sync(e: &NativeEngine) -> Rna<bool> {
    Ok(setting_int(e, "uv_flag", 1)? & 1 != 0)
}

pub(super) fn flags(e: &NativeEngine, h: Handle, name: &str, len: usize) -> Rna<Vec<bool>> {
    match e.foreach_get_ints(h, "attributes", name, 1) {
        Ok(v) if v.len() == len => Ok(v.into_iter().map(|n| n != 0).collect()),
        Ok(_) => Err(ShimError::invalid(format!(
            "invalid UV flag attribute '{name}'"
        ))),
        Err(e) if e.code == BA_ERR_NOT_FOUND => Ok(vec![false; len]),
        Err(e) => Err(e),
    }
}

pub(super) fn set_flags(
    e: &mut NativeEngine,
    h: Handle,
    name: &str,
    domain: Domain,
    flags: &[bool],
) -> Rna<()> {
    let ints: Vec<_> = flags.iter().map(|&b| i32::from(b)).collect();
    e.mesh_attribute_set(
        h,
        name,
        domain,
        MeshAttributeType::Bool,
        MeshAttributeValues::Ints(&ints),
    )
}

struct EditMesh {
    object: Handle,
    handle: Handle,
    mesh: Mesh,
    selected: Vec<bool>,
    seams: Vec<bool>,
    pin_name: String,
    pinned: Vec<bool>,
    layer: String,
    new: bool,
    coords: Vec<DVec2>,
}

impl EditMesh {
    fn topology(&self) -> Rna<Topology<'_>> {
        topology(&self.mesh, &self.selected, &self.seams)
    }

    fn save(&self, e: &mut NativeEngine) -> Rna<()> {
        let coords: Vec<_> = self
            .coords
            .iter()
            .flat_map(|p| [p.x as f32, p.y as f32])
            .collect();
        if self.new {
            e.mesh_attribute_set(
                self.handle,
                &self.layer,
                Domain::Corner,
                MeshAttributeType::Float2,
                MeshAttributeValues::Floats(&coords),
            )?;
            if e.value(self.handle)?.string("active_uv_map_attribute") != self.layer {
                e.set_json(self.handle, "active_uv_map_attribute", json!(self.layer))?;
            }
            Ok(())
        } else {
            e.foreach_set_floats(
                self.handle,
                "uv_layers",
                &format!("{}.uv", self.layer),
                &coords,
            )
        }
    }
}

fn topology<'a>(mesh: &'a Mesh, selected: &'a [bool], seams: &'a [bool]) -> Rna<Topology<'a>> {
    Topology::new(mesh, selected, seams).map_err(ShimError::invalid)
}

fn load(e: &NativeEngine, t: &Targets, allow_new: bool, uv_selection: bool) -> Rna<Vec<EditMesh>> {
    let active = t.active(e);
    let synced = !uv_selection || sync(e)?;
    let mut objects = t.selected(e)?;
    if let Some(a) = active
        && !objects.contains(&a)
    {
        objects.insert(0, a);
    }
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for object in objects {
        let ob = e.value(object)?;
        if ob.int("type") != 1 || (Some(object) != active && ob.int("mode") & 1 == 0) {
            continue;
        }
        let Some(handle) = e.ptr(object, "data")? else {
            continue;
        };
        if !seen.insert(handle) {
            continue;
        }
        let mv = e.value(handle)?;
        let n = mv
            .int(if mv.field("faces_num").is_some() {
                "faces_num"
            } else {
                "totpoly"
            })
            .max(0) as usize;
        let mut selected = flags(e, handle, ".select_poly", n)?;
        if !selected.iter().any(|&v| v) {
            continue;
        }
        for (i, h) in flags(e, handle, ".hide_poly", n)?.into_iter().enumerate() {
            selected[i] &= !h;
        }
        if !synced {
            for (i, yes) in flags(e, handle, ".uv_select_face", n)?
                .into_iter()
                .enumerate()
            {
                selected[i] &= yes;
            }
        }
        if !selected.iter().any(|&v| v) {
            continue;
        }
        let mesh = e.mesh_read(handle)?;
        let map = mesh
            .uv_map(mv.string("active_uv_map_attribute"))
            .or_else(|| mesh.uv_map(mv.string("default_uv_map_attribute")))
            .or_else(|| mesh.uv_maps.first());
        let new = map.is_none();
        if new && !allow_new {
            continue;
        }
        let layer = if let Some(map) = map {
            map.name.clone()
        } else {
            let attrs = e.mesh_attributes(handle)?;
            let mut name = "UVMap".to_owned();
            for i in 1..=attrs.len() {
                if !attrs.iter().any(|a| a.name == name) {
                    break;
                }
                name = format!("UVMap.{i:03}");
            }
            name
        };
        let n = mesh.corner_verts.len();
        let coords = match map {
            Some(map) => map
                .values
                .iter()
                .map(|p| DVec2::new(p[0].into(), p[1].into()))
                .collect::<Vec<_>>(),
            None => vec![DVec2::ZERO; n],
        };
        if coords.len() != n || !coords.iter().all(|v| v.is_finite()) {
            return Err(ShimError::invalid("invalid active UV layer"));
        }
        let pin_name = format!(".pn.{layer}");
        let pinned = flags(e, handle, &pin_name, n)?;
        let edge_count = mesh.edges.len();
        let seams = match e.foreach_get_ints(handle, "attributes", "uv_seam", 1) {
            Ok(v) if v.len() == edge_count => v.into_iter().map(|n| n != 0).collect(),
            Ok(_) => return Err(ShimError::invalid("invalid uv_seam attribute")),
            Err(err) if err.code == BA_ERR_NOT_FOUND => flags(e, handle, ".uv_seam", edge_count)?,
            Err(err) => return Err(err),
        };
        out.push(EditMesh {
            object,
            handle,
            mesh,
            selected,
            seams,
            pin_name,
            pinned,
            layer,
            new,
            coords,
        });
    }
    Ok(out)
}

fn rotation(p: &Kw, smart: bool) -> Rna<Rotation> {
    let items = [
        "ANY",
        "CARDINAL",
        "AXIS_ALIGNED",
        "AXIS_ALIGNED_X",
        "AXIS_ALIGNED_Y",
    ];
    let method = choice(
        p,
        "rotate_method",
        if smart { "AXIS_ALIGNED_Y" } else { "ANY" },
        if smart { &items[2..] } else { &items },
    )?;
    Ok(if !smart && !flag(p, "rotate", true)? {
        Rotation::None
    } else {
        match method {
            "ANY" => Rotation::Any,
            "CARDINAL" => Rotation::Cardinal,
            "AXIS_ALIGNED" => Rotation::AxisAligned,
            "AXIS_ALIGNED_X" => Rotation::AxisX,
            _ => Rotation::AxisY,
        }
    })
}

fn pack_options(
    p: &Kw,
    margin_key: &str,
    default: f64,
    rotation: Rotation,
    scale: bool,
) -> Rna<PackOptions> {
    Ok(PackOptions {
        margin: number(p, margin_key, default, 0., 1.)?.into(),
        margin_method: match choice(p, "margin_method", "SCALED", &["SCALED", "ADD", "FRACTION"])? {
            "ADD" => Margin::Add,
            "FRACTION" => Margin::Fraction,
            _ => Margin::Scaled,
        },
        rotation,
        scale,
        region: Box2::UNIT,
    })
}

fn pack_charts(
    work: &mut [EditMesh],
    charts: &[Vec<Chart>],
    mut options: PackOptions,
    original: bool,
    shape: &str,
    warnings: &mut Vec<String>,
) -> Rna<usize> {
    let chart_count = charts.iter().map(Vec::len).sum::<usize>();
    let mut detail = shape != "AABB";
    if detail {
        let corners: usize = work
            .iter()
            .zip(charts)
            .map(|(m, cs)| {
                cs.iter()
                    .flatten()
                    .map(|&f| (m.mesh.face_offsets[f + 1] - m.mesh.face_offsets[f]) as usize)
                    .sum::<usize>()
            })
            .sum();
        if chart_count > 24 || corners > 384 {
            detail = false;
            warnings.push(format!("using AABB footprints for {chart_count} islands ({corners} corners); '{shape}' shape search is limited to 24 islands and 384 corners"));
        }
    }
    let mut fallback = 0;
    let mut islands = Vec::new();
    let mut indices = Vec::new();
    let mut region: Option<Box2> = None;
    for (i, (m, charts)) in work.iter().zip(charts).enumerate() {
        let t = m.topology()?;
        for (j, chart) in charts.iter().enumerate() {
            let points = t.corners(chart).map(|l| m.coords[l]);
            let locked = t.corners(chart).any(|l| m.pinned[l]);
            if let Some(mut island) = Island::new(points.clone(), options.rotation, locked) {
                if detail {
                    if shape == "CONVEX" {
                        island.set_hull(points.clone().collect());
                    } else {
                        let triangles = t.packing_triangles(chart, &m.coords);
                        fallback += usize::from(triangles.is_empty());
                        island.set_pieces(triangles);
                    }
                }
                islands.push(island);
                indices.push((i, j));
                if original && let Some(bounds) = Box2::of(points) {
                    region = Some(region.map_or(bounds, |r| r.union(bounds)));
                }
            }
        }
    }
    if let Some(region) = region.filter(|r| r.size().min_element() > 0.) {
        options.region = region;
    }
    if fallback > 0 {
        warnings.push(format!(
            "using AABB for {fallback} island(s) with UV polygons that could not be triangulated"
        ));
    }
    let transforms = uv::pack(&islands, options).ok_or_else(|| {
        ShimError::value(
            "UV islands do not fit at this margin with the pinned islands left in place",
        )
    })?;
    for ((i, j), transform) in indices.into_iter().zip(transforms) {
        if let Some(transform) = transform {
            let m = &mut work[i];
            for &f in &charts[i][j] {
                for l in m.mesh.face_offsets[f] as usize..m.mesh.face_offsets[f + 1] as usize {
                    m.coords[l] = transform.apply(m.coords[l]);
                }
            }
        }
    }
    Ok(islands.len())
}

fn finish(e: &mut NativeEngine, work: &[EditMesh], empty: Rna<&'static str>) -> Rna<&'static str> {
    if work.is_empty() {
        return empty;
    }
    for m in work {
        m.save(e)?;
    }
    OK
}

fn aspect(e: &NativeEngine, m: &EditMesh, enabled: bool, warnings: &mut Vec<String>) -> Rna<f64> {
    if !enabled {
        return Ok(1.);
    }
    let face = e
        .mesh_active_face(m.handle)?
        .or_else(|| m.selected.iter().position(|&b| b));
    let Some(index) = face
        .and_then(|f| m.mesh.material_indices.get(f))
        .map(|&i| i as usize)
    else {
        return Ok(1.);
    };
    let slots = e.material_slots(m.object)?;
    let Some(&Some(material)) = slots.get(index) else {
        return Ok(1.);
    };
    material_aspect(e, material, warnings)
}

fn material_aspect(e: &NativeEngine, material: Handle, warnings: &mut Vec<String>) -> Rna<f64> {
    let Some(tree) = e.node_tree(material)? else {
        return Ok(1.);
    };
    let mut trees = vec![tree];
    let mut seen = HashSet::new();
    let mut first = None;
    let mut active = None;
    while let Some(tree) = trees.pop() {
        if !seen.insert(tree) {
            continue;
        }
        for node in e.nodes(tree)? {
            let value = e.value(node)?;
            if value.string("idname") == "ShaderNodeTexImage" {
                if let Some(h) = e.ptr(node, "image")? {
                    first.get_or_insert(h);
                    if value.int("flag") & (1 << 5) != 0 {
                        active = Some(h);
                        break;
                    }
                }
            } else if value.string("idname") == "ShaderNodeGroup"
                && let Some(group) = e.ptr(node, "node_tree")?
            {
                trees.push(group);
            }
        }
        if active.is_some() {
            break;
        }
    }
    if let Some(image) = active.or(first) {
        let v = e.value(image)?;
        let (w, h) = (v.int("gen_x"), v.int("gen_y"));
        let pixel = f64::from(v.float("aspx")) / f64::from(v.float("aspy"));
        let pixel = if pixel.is_finite() && pixel > 0. {
            pixel
        } else {
            1.
        };
        if v.int("source") == 4 && w > 0 && h > 0 {
            return Ok(pixel * w as f64 / h as f64);
        }
        if let Some(bytes) = e.image_packed_bytes(image)? {
            let reader = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format();
            if let Ok(reader) = reader
                && let Ok((w, h)) = reader.into_dimensions()
                && h > 0
            {
                return Ok(pixel * f64::from(w) / f64::from(h));
            }
        }
        let msg =
            "active image dimensions are unavailable to headless UV mapping; using a square image";
        if !warnings.iter().any(|w| w == msg) {
            warnings.push(msg.into());
        }
    }
    Ok(1.)
}

fn unwrap(e: &mut NativeEngine, p: &Kw, t: &Targets, w: &mut Vec<String>) -> Rna<&'static str> {
    let method = match choice(
        p,
        "method",
        "CONFORMAL",
        &["ANGLE_BASED", "CONFORMAL", "MINIMUM_STRETCH"],
    )? {
        "ANGLE_BASED" => UnwrapMethod::AngleBased,
        "MINIMUM_STRETCH" => {
            return Err(ShimError::unsupported(
                "unwrap method MINIMUM_STRETCH (SLIM) is not supported; uv.minimize_stretch works on an existing map",
            ));
        }
        _ => UnwrapMethod::Conformal,
    };
    require_false(p, "use_subsurf_data")?;
    require_false(p, "use_original_bounds")?;
    require_false(p, "use_weights")?;
    let fill_holes = flag(p, "fill_holes", false)?;
    let correct = flag(p, "correct_aspect", true)?;
    let mut options = pack_options(p, "margin", 0.001, Rotation::Any, true)?;
    let mut work = load(e, t, true, false)?;
    let mut charts = Vec::new();
    let (mut failed, mut fallback) = (0, 0);
    for m in &mut work {
        let aspect = aspect(e, m, correct, w)?;
        let top = topology(&m.mesh, &m.selected, &m.seams)?;
        let (pack, unsolved, unfitted) =
            uv::unwrap(&top, &mut m.coords, &m.pinned, method, fill_holes);
        failed += unsolved;
        fallback += unfitted;
        if aspect != 1. {
            // Correct unpinned charts before packing; absolute pin coordinates may not move.
            for l in pack.iter().flat_map(|c| top.corners(c)) {
                m.coords[l].y *= aspect;
            }
            options.rotation = Rotation::None;
            if m.pinned.iter().any(|&v| v) {
                w.push("image aspect correction is not applied to pinned unwrap charts".into());
            }
        }
        charts.push(pack);
    }
    if failed != 0 {
        w.push(format!("could not unwrap {failed} chart(s); add seams to closed charts or check for degenerate faces or conflicting pins"));
    }
    if fallback != 0 {
        w.push(format!(
            "angle fitting did not converge for {fallback} chart(s); used conformal unwrap there"
        ));
    }
    if options.rotation == Rotation::None {
        w.push("packing rotation is disabled to preserve non-square image aspect".into());
    }
    pack_charts(&mut work, &charts, options, false, "AABB", w)?;
    finish(e, &work, OK)
}

fn bounds(p: &Kw) -> Rna<Bounds> {
    let clip = flag(p, "clip_to_bounds", false)?;
    Ok(if flag(p, "scale_to_bounds", false)? {
        Bounds::Scale
    } else if clip {
        Bounds::Clip
    } else {
        Bounds::Unchanged
    })
}

fn smart_project(
    e: &mut NativeEngine,
    p: &Kw,
    t: &Targets,
    w: &mut Vec<String>,
) -> Rna<&'static str> {
    let angle = number(
        p,
        "angle_limit",
        66_f64.to_radians(),
        0.,
        std::f32::consts::FRAC_PI_2.into(),
    )?;
    let area = number(p, "area_weight", 0., 0., 1.)?;
    let mut options = pack_options(p, "island_margin", 0., rotation(p, true)?, true)?;
    let bounds = bounds(p)?;
    let correct = flag(p, "correct_aspect", true)?;
    let mut work = load(e, t, true, false)?;
    let mut charts = Vec::new();
    for m in &mut work {
        let aspect = aspect(e, m, correct, w)?;
        if aspect != 1. {
            options.rotation = Rotation::None;
        }
        let top = topology(&m.mesh, &m.selected, &m.seams)?;
        charts.push(uv::smart_project(
            &top,
            &mut m.coords,
            &m.pinned,
            angle.into(),
            area.into(),
            aspect,
        ));
    }
    if options.rotation == Rotation::None {
        w.push("packing rotation is disabled to preserve non-square image aspect".into());
    }
    pack_charts(&mut work, &charts, options, false, "AABB", w)?;
    if !matches!(bounds, Bounds::Unchanged) {
        for m in &mut work {
            let top = topology(&m.mesh, &m.selected, &m.seams)?;
            uv::bound_projection(&top, &mut m.coords, &m.pinned, bounds);
        }
    }
    finish(e, &work, OK)
}

fn project(
    e: &mut NativeEngine,
    p: &Kw,
    t: &Targets,
    w: &mut Vec<String>,
    projection: Projection,
) -> Rna<&'static str> {
    let bounds = bounds(p)?;
    let correct = flag(p, "correct_aspect", true)?;
    let mut work = load(e, t, true, false)?;
    for m in &mut work {
        let top = topology(&m.mesh, &m.selected, &m.seams)?;
        uv::project(&top, &mut m.coords, &m.pinned, projection);
        if correct {
            let slots = e.material_slots(m.object)?;
            let mut ratios = vec![None; slots.len()];
            for f in top.selected_faces() {
                let index = m.mesh.material_indices.get(f).copied().unwrap_or(0) as usize;
                let Some(&Some(material)) = slots.get(index) else {
                    continue;
                };
                let ratio = match ratios[index] {
                    Some(ratio) => ratio,
                    None => {
                        let ratio = material_aspect(e, material, w)?;
                        ratios[index] = Some(ratio);
                        ratio
                    }
                };
                uv::correct_face_aspect(&top, &mut m.coords, &m.pinned, f, ratio);
            }
        }
        uv::bound_projection(&top, &mut m.coords, &m.pinned, bounds);
    }
    finish(e, &work, OK)
}

fn project_from_view_poll(e:&NativeEngine,t:&Targets,mode:&str)->bool {
    edit_mesh(e,t,mode)
        && t.area_space(e).is_some_and(|(kind,_)|kind==1)
        && t.region.and_then(|h|e.value(h).ok()).and_then(|v|v.follow("regiondata"))
            .is_some_and(|v|v.ty()=="RegionView3D")
}

fn project_from_camera(e:&mut NativeEngine,p:&Kw,t:&Targets,w:&mut Vec<String>)->Rna<&'static str> {
    let bounds_flag=flag(p,"camera_bounds",true)?;
    let aspect_correct=flag(p,"correct_aspect",true)?;
    let bounds=bounds(p)?;
    if flag(p,"orthographic",false)? {
        return Err(ShimError::unsupported("'orthographic=true' requires the editor's orthographic view matrix"));
    }
    let scene=t.scene(e)?;
    let region=t.region.and_then(|h|e.value(h).ok()).and_then(|v|v.follow("regiondata"));
    let Some((1,space))=t.area_space(e).filter(|_|region.is_some_and(|v|v.int("persp")==2)) else {
        return Err(ShimError::unsupported(format!("'camera_bounds={bounds_flag}' requires an active camera view")));
    };
    let camera=e.ptr(space,"camera")?.or(e.ptr(scene,"camera")?)
        .ok_or_else(||ShimError::unsupported(format!("'camera_bounds={bounds_flag}' requires an active scene camera")))?;
    let lens=e.ptr(camera,"data")?.ok_or_else(||ShimError::missing("camera data"))?;
    let lens=e.value(lens)?;
    let ortho=match lens.int("type") {
        0=>false,1=>true,_=>return Err(ShimError::unsupported(format!("'camera_bounds={bounds_flag}' with nonlinear camera optics"))),
    };
    let world=super::mesh_edit::object_world_dmat4(e,camera)?;
    let rigid=DMat4::from_cols(world.x_axis.normalize(),world.y_axis.normalize(),world.z_axis.normalize(),world.w_axis).inverse();
    let factor=if ortho {f64::from(lens.float("ortho_scale")).recip()}else{f64::from(lens.float("lens")/lens.float("sensor_x"))};
    if !rigid.is_finite()||!factor.is_finite(){return Err(ShimError::value("camera transform or optics is singular"));}
    let ratio=if bounds_flag {
        let render=e.value(scene)?;
        let x=render.int("r.xsch") as f64*f64::from(render.float("r.xasp"));
        let y=render.int("r.ysch") as f64*f64::from(render.float("r.yasp"));
        x/y
    }else{1.};
    let mult=DVec2::new(1f64.max(ratio.recip()),1f64.max(ratio));
    let shift=DVec2::splat(0.5)-mult*DVec2::new(lens.float("shiftx").into(),lens.float("shifty").into());
    let mut work=load(e,t,true,false)?;
    let mut min=DVec2::splat(f64::INFINITY);
    let mut max=DVec2::splat(f64::NEG_INFINITY);
    for m in &mut work {
        let to_camera=rigid*super::mesh_edit::object_world_dmat4(e,m.object)?;
        let slots=if aspect_correct{e.material_slots(m.object)?}else{Vec::new()};
        let mut ratios=vec![None;slots.len()];
        for f in (0..m.selected.len()).filter(|&i|m.selected[i]){
            let index=m.mesh.material_indices.get(f).copied().unwrap_or(0) as usize;
            let aspect=if let Some(&Some(material))=slots.get(index){
                if let Some(v)=ratios[index]{v}else{
                    let v=material_aspect(e,material,w)?;ratios[index]=Some(v);v
                }
            }else{1.};
            let scale=if aspect>1.{DVec2::new(aspect.recip(),1.)}else{DVec2::new(1.,aspect)};
            for l in m.mesh.face_offsets[f] as usize..m.mesh.face_offsets[f+1] as usize {
                let p=to_camera.transform_point3(glam::Vec3::from(m.mesh.positions[m.mesh.corner_verts[l] as usize]).as_dvec3());
                let d=if ortho{factor}else{-factor/(if p.z==0.{0.00001}else{p.z})};
                let p=DVec2::new(p.x,p.y)*d*mult+shift;
                let p=(p-DVec2::splat(0.5))*scale+DVec2::splat(0.5);
                m.coords[l]=if matches!(bounds,Bounds::Clip){p.clamp(DVec2::ZERO,DVec2::ONE)}else{p};
                min=min.min(p);max=max.max(p);
            }
        }
    }
    if matches!(bounds,Bounds::Scale) {
        let size=max-min;
        let scale=DVec2::new(if size.x>0.{size.x.recip()}else{0.},if size.y>0.{size.y.recip()}else{0.});
        for m in &mut work {
            for f in (0..m.selected.len()).filter(|&i|m.selected[i]){
                for l in m.mesh.face_offsets[f] as usize..m.mesh.face_offsets[f+1] as usize {m.coords[l]=(m.coords[l]-min)*scale;}
            }
        }
    }
    finish(e,&work,Ok("CANCELLED"))
}

fn cube_project(
    e: &mut NativeEngine,
    p: &Kw,
    t: &Targets,
    w: &mut Vec<String>,
) -> Rna<&'static str> {
    let v = number(p, "cube_size", 1., 0., f32::MAX.into())?;
    let size = p.contains_key("cube_size").then_some(f64::from(v));
    project(e, p, t, w, Projection::Cube { size })
}

fn radial_projection(e: &NativeEngine, p: &Kw, t: &Targets, sphere: bool) -> Rna<Projection> {
    let direction = choice(
        p,
        "direction",
        "VIEW_ON_EQUATOR",
        &["VIEW_ON_EQUATOR", "VIEW_ON_POLES", "ALIGN_TO_OBJECT"],
    )?;
    let zy = choice(p, "align", "POLAR_ZX", &["POLAR_ZX", "POLAR_ZY"])? == "POLAR_ZY";
    let fan = choice(p, "pole", "PINCH", &["PINCH", "FAN"])? == "FAN";
    let seams = flag(p, "seam", false)?;
    let radius: f64 = if sphere {
        1.
    } else {
        number(p, "radius", 1., 0., f32::MAX.into())?.into()
    };
    let matrix = if direction == "ALIGN_TO_OBJECT" {
        if zy {
            DMat3::from_cols(DVec3::Y, -DVec3::X, DVec3::Z)
        } else {
            DMat3::IDENTITY
        }
    } else {
        if radius == 0. {
            return Err(ShimError::value(
                "view-aligned cylinder projection requires a positive radius",
            ));
        }
        let ob = t
            .active(e)
            .ok_or_else(|| ShimError::invalid("context has no active object"))?;
        let matrix = e.get_json(ob, "matrix_world")?;
        // RNA returns the object transform in column-major order.
        let xyz = |i: usize| {
            DVec3::new(
                matrix[i].as_f64().unwrap_or_default(),
                matrix[i + 1].as_f64().unwrap_or_default(),
                matrix[i + 2].as_f64().unwrap_or_default(),
            )
        };
        let world = DMat3::from_cols(xyz(0), xyz(4), xyz(8));
        let equator = direction == "VIEW_ON_EQUATOR";
        let side = if zy == equator {
            3. * FRAC_PI_2
        } else {
            2. * FRAC_PI_2
        };
        DMat3::from_rotation_x(if equator { -FRAC_PI_2 } else { 0. })
            * DMat3::from_rotation_z(-side)
            * world
            * (1. / radius)
    };
    Ok(Projection::Radial {
        sphere,
        matrix,
        fan,
        seams,
    })
}

fn cylinder_project(
    e: &mut NativeEngine,
    p: &Kw,
    t: &Targets,
    w: &mut Vec<String>,
) -> Rna<&'static str> {
    let projection = radial_projection(e, p, t, false)?;
    project(e, p, t, w, projection)
}

fn sphere_project(
    e: &mut NativeEngine,
    p: &Kw,
    t: &Targets,
    w: &mut Vec<String>,
) -> Rna<&'static str> {
    let projection = radial_projection(e, p, t, true)?;
    project(e, p, t, w, projection)
}

fn reset(e: &mut NativeEngine, _: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let mut work = load(e, t, true, false)?;
    for m in &mut work {
        let top = topology(&m.mesh, &m.selected, &m.seams)?;
        uv::reset(&top, &mut m.coords, &m.pinned);
    }
    finish(e, &work, OK)
}

fn pack_islands(
    e: &mut NativeEngine,
    p: &Kw,
    t: &Targets,
    w: &mut Vec<String>,
) -> Rna<&'static str> {
    require_false(p, "merge_overlap")?;
    let lock = flag(p, "pin", false)?;
    let pin_method = choice(
        p,
        "pin_method",
        "LOCKED",
        &["SCALE", "ROTATION", "ROTATION_SCALE", "LOCKED"],
    )?;
    if lock && pin_method != "LOCKED" {
        return Err(ShimError::unsupported(
            "headless packing only supports pin_method='LOCKED'",
        ));
    }
    let shape = choice(p, "shape_method", "CONCAVE", &["AABB", "CONVEX", "CONCAVE"])?;
    let region = choice(
        p,
        "udim_source",
        "CLOSEST_UDIM",
        &[
            "CLOSEST_UDIM",
            "ACTIVE_UDIM",
            "ORIGINAL_AABB",
            "CUSTOM_REGION",
        ],
    )?;
    let mut options = pack_options(
        p,
        "margin",
        0.001,
        rotation(p, false)?,
        flag(p, "scale", true)?,
    )?;
    if region == "CUSTOM_REGION" && setting_int(e, "uv_flag", 1)? & (1 << 3) != 0 {
        return Err(ShimError::unsupported(
            "packing to a custom UV region is not supported",
        ));
    }
    if !p.contains_key("margin") {
        let scene = e.active_scene()?;
        if let Some(ts) = e.ptr(scene, "tool_settings")? {
            let v = e.value(ts)?;
            if v.field("uvcalc_margin").is_some() {
                options.margin = v.float("uvcalc_margin").into();
            }
        }
    }
    let mut work = load(e, t, false, true)?;
    let charts = work
        .iter()
        .map(|m| Ok(m.topology()?.charts(&m.coords)))
        .collect::<Rna<Vec<_>>>()?;
    if pack_charts(
        &mut work,
        &charts,
        options,
        region == "ORIGINAL_AABB",
        shape,
        w,
    )? == 0
    {
        return EMPTY;
    }
    finish(e, &work, EMPTY)
}

fn average(e: &mut NativeEngine, p: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    require_false(p, "scale_uv")?;
    require_false(p, "shear")?;
    let mut work = load(e, t, false, true)?;
    let mut charts = Vec::new();
    let (mut area, mut mapped) = (0., 0.);
    for m in &work {
        let top = m.topology()?;
        let mut entries = Vec::new();
        for c in top.charts(&m.coords) {
            if top.corners(&c).any(|l| m.pinned[l]) {
                continue;
            }
            let (a, b) = top.areas(&c, &m.coords);
            if a == 0. || b == 0. {
                continue;
            }
            area += a;
            mapped += b;
            entries.push((c, a, b));
        }
        charts.push(entries);
    }
    if area > 0. {
        for (m, charts) in work.iter_mut().zip(charts) {
            let top = topology(&m.mesh, &m.selected, &m.seams)?;
            for (c, a, b) in charts {
                let factor = (a / b * mapped / area).sqrt();
                let bounds = Box2::of(top.corners(&c).map(|l| m.coords[l])).unwrap();
                let center = (bounds.min + bounds.max) * 0.5;
                for l in top.corners(&c) {
                    m.coords[l] = center + (m.coords[l] - center) * factor;
                }
            }
        }
    }
    finish(e, &work, EMPTY)
}

fn minimize(e: &mut NativeEngine, p: &Kw, t: &Targets, w: &mut Vec<String>) -> Rna<&'static str> {
    let iterations = p.get("iterations").map_or(Ok(0), |v| {
        v.as_f64()
            .filter(|n| n.fract() == 0. && (0. ..=i32::MAX as f64).contains(n))
            .map(|n| n as usize)
            .ok_or_else(|| ShimError::range("'iterations' expects a nonnegative 32-bit integer"))
    })?;
    let blend = number(p, "blend", 0., 0., 1.)?;
    let fill = flag(p, "fill_holes", true)?;
    let mut work = load(e, t, false, true)?;
    if iterations == 0 || blend == 1. {
        return if work.is_empty() { EMPTY } else { OK };
    }
    let mut failed = 0;
    for m in &mut work {
        let top = topology(&m.mesh, &m.selected, &m.seams)?;
        failed += uv::minimize_stretch(
            &top,
            &mut m.coords,
            &m.pinned,
            iterations,
            blend.into(),
            fill,
        );
    }
    if failed > 0 {
        w.push(format!(
            "could not relax {failed} degenerate or inconsistently pinned chart(s)"
        ));
    }
    finish(e, &work, EMPTY)
}

fn pin(e: &mut NativeEngine, p: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let clear = flag(p, "clear", false)?;
    let invert = flag(p, "invert", false)?;
    let synced = sync(e)?;
    for mut m in load(e, t, false, false)? {
        let (name, len) = if synced {
            (".select_vert", m.mesh.positions.len())
        } else {
            (".uv_select_vert", m.mesh.corner_verts.len())
        };
        let selected = flags(e, m.handle, name, len)?;
        let top = topology(&m.mesh, &m.selected, &m.seams)?;
        let mut changed = false;
        for l in top.selected_faces().flat_map(|f| top.face(f)) {
            if selected[if synced {
                m.mesh.corner_verts[l] as usize
            } else {
                l
            }] {
                let new = if invert { !m.pinned[l] } else { !clear };
                changed |= m.pinned[l] != new;
                m.pinned[l] = new;
            }
        }
        if changed {
            set_flags(e, m.handle, &m.pin_name, Domain::Corner, &m.pinned)?;
        }
    }
    OK
}

fn seams(e: &mut NativeEngine, p: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let mark_seams = flag(p, "mark_seams", true)?;
    let mark_sharp = flag(p, "mark_sharp", false)?;
    let synced = sync(e)?;
    let mut changed = false;
    for m in load(e, t, false, false)? {
        let n = m.mesh.edges.len();
        let (name, len) = if synced {
            (".select_edge", n)
        } else {
            (".uv_select_edge", m.mesh.corner_edges.len())
        };
        let selected = flags(e, m.handle, name, len)?;
        let top = m.topology()?;
        let boundaries =
            top.island_boundaries(&m.coords, |l, e| selected[if synced { e } else { l }]);
        if !boundaries.iter().any(|&b| b) {
            continue;
        }
        if mark_seams {
            let values: Vec<_> = boundaries
                .iter()
                .zip(m.seams)
                .map(|(&new, old)| new || old)
                .collect();
            set_flags(e, m.handle, "uv_seam", Domain::Edge, &values)?;
        }
        if mark_sharp {
            let values: Vec<_> = boundaries
                .into_iter()
                .zip(
                    m.mesh
                        .sharp_edge
                        .iter()
                        .copied()
                        .chain(std::iter::repeat(false)),
                )
                .map(|(new, old)| new || old)
                .collect();
            set_flags(e, m.handle, "sharp_edge", Domain::Edge, &values)?;
        }
        changed = true;
    }
    if changed { OK } else { EMPTY }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ba_core::dom::Kind;

    #[test]
    fn parity_uv_cylinder_rotated_object_and_polar_zy_match_blender() -> Rna<()> {
        let mut e = NativeEngine::new()?;
        let mut points = Vec::new();
        for z in [-0.8, 0.8] {
            for i in 0..8 {
                let angle = (f64::from(i) + 0.13) * std::f64::consts::TAU / 8.;
                points.extend([angle.cos() as f32, angle.sin() as f32, z]);
            }
        }
        let corners: Vec<_> = (0..8)
            .flat_map(|i| [i, (i + 1) % 8, (i + 1) % 8 + 8, i + 8])
            .collect();
        e.mesh_upload("Cylinder", &points, &corners, &[4; 8], false)?;
        let object = e.find(Kind::Object, "Cylinder")?;
        let mesh = e.ptr(object, "data")?.unwrap();
        let target = Targets {
            override_active: Some(object),
            ..Default::default()
        };
        set_flags(&mut e, mesh, ".select_poly", Domain::Face, &[true; 8])?;
        e.set_json(object, "rotation_euler", json!([0.23, 0.41, -0.67]))?;
        e.depsgraph_update()?;
        let opts = [
            ("direction".into(), json!("VIEW_ON_POLES")),
            ("radius".into(), json!(2.)),
            ("scale_to_bounds".into(), json!(true)),
        ]
        .into_iter()
        .collect();
        assert_eq!(
            cylinder_project(&mut e, &opts, &target, &mut Vec::new())?,
            "FINISHED"
        );
        let check = |got: &[f32], expected: &[f32]| {
            for (&a, &b) in got.iter().zip(expected) {
                assert!((a - b).abs() < 1e-5, "{a} != {b}");
            }
        };
        let got = e.foreach_get_floats(mesh, "uv_layers", "uv", 2)?;
        check(
            &got[..8],
            &[
                0.343165, 0.028517, 0.457581, 0.152144, 0.358487, 0.770383, 0.271045, 0.646756,
            ],
        );

        let opts = [
            ("direction".into(), json!("ALIGN_TO_OBJECT")),
            ("align".into(), json!("POLAR_ZY")),
        ]
        .into_iter()
        .collect();
        assert_eq!(
            cylinder_project(&mut e, &opts, &target, &mut Vec::new())?,
            "FINISHED"
        );
        let got = e.foreach_get_floats(mesh, "uv_layers", "uv", 2)?;
        check(
            &got[..8],
            &[0.51625, 0.1, 0.64125, 0.1, 0.64125, 0.9, 0.51625, 0.9],
        );
        Ok(())
    }

    #[test]
    fn parity_uv_average_preserves_total_uv_area_and_equalizes_texel_density() -> Rna<()> {
        let mut e = NativeEngine::new()?;
        e.mesh_upload(
            "UV ratio",
            &[
                0., 0., 0., 2., 0., 0., 2., 1., 0., 0., 1., 0., 5., 0., 0., 6., 0., 0., 6., 1., 0.,
                5., 1., 0.,
            ],
            &[0, 1, 2, 3, 4, 5, 6, 7],
            &[4, 4],
            false,
        )?;
        let object = e.find(Kind::Object, "UV ratio")?;
        let mesh = e.ptr(object, "data")?.unwrap();
        let target = Targets {
            selected: None,
            explicit_selected: false,
            override_active: Some(object),
            ..Default::default()
        };
        set_flags(&mut e, mesh, ".select_poly", Domain::Face, &[true, true])?;
        set_flags(&mut e, mesh, ".uv_select_face", Domain::Face, &[true, true])?;
        e.foreach_set_floats(
            mesh,
            "uv_layers",
            "uv",
            &[
                0., 0., 0.3, 0., 0.3, 0.3, 0., 0.3, 0.5, 0., 0.7, 0., 0.7, 0.2, 0.5, 0.2,
            ],
        )?;
        assert_eq!(
            average(&mut e, &Kw::new(), &target, &mut Vec::new())?,
            "FINISHED"
        );
        let got = e.foreach_get_floats(mesh, "uv_layers", "uv", 2)?;
        let area = |i: usize| (got[i + 2] - got[i]) * (got[i + 5] - got[i + 1]);
        // Blender 5.3.1 preserves 0.13 square UV units and apportions them 2:1.
        assert!((area(0) - 0.08666667).abs() < 1e-7);
        assert!((area(8) - 0.04333333).abs() < 1e-7);
        Ok(())
    }

    #[test]
    fn parity_uv_active_layer_survives_roundtrip_without_touching_other_faces() -> Rna<()> {
        let mut e = NativeEngine::new()?;
        e.mesh_upload(
            "UV test",
            &[
                0., 0., 0., 2., 0., 0., 2., 1., 0., 0., 1., 0., 4., 0., 0., 4., 1., 0.,
            ],
            &[0, 1, 2, 3, 1, 4, 5, 2],
            &[4, 4],
            false,
        )?;
        let object = e.find(Kind::Object, "UV test")?;
        let mesh = e.ptr(object, "data")?.unwrap();
        let target = Targets {
            selected: None,
            explicit_selected: false,
            override_active: Some(object),
            ..Default::default()
        };
        assert!(!edit_mesh(&e, &target, "OBJECT"));
        assert!(edit_mesh(&e, &target, "EDIT"));
        assert!(!edit_uv(&e, &target, "EDIT"));
        set_flags(&mut e, mesh, ".select_poly", Domain::Face, &[true, false])?;
        assert_eq!(
            reset(&mut e, &Kw::new(), &target, &mut Vec::new())?,
            "FINISHED"
        );
        let render_uv = [
            0., 0., 1., 0., 1., 1., 0., 1., 0., 0., 0., 0., 0., 0., 0., 0.,
        ];
        assert_eq!(
            e.foreach_get_floats(mesh, "uv_layers", "UVMap.uv", 2)?,
            render_uv
        );

        let atlas = [
            0.2, 0.3, 0.8, 0.3, 0.7, 0.5, 0.4, 0.7, 0.1, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8,
        ];
        e.mesh_attribute_set(
            mesh,
            "Atlas",
            Domain::Corner,
            MeshAttributeType::Float2,
            MeshAttributeValues::Floats(&atlas),
        )?;
        e.set_json(mesh, "active_uv_map_attribute", json!("Atlas"))?;
        set_flags(
            &mut e,
            mesh,
            ".pn.Atlas",
            Domain::Corner,
            &[true, true, false, false, false, false, false, false],
        )?;
        assert_eq!(
            unwrap(&mut e, &Kw::new(), &target, &mut Vec::new())?,
            "FINISHED"
        );
        let reopened = NativeEngine::from_bytes(&e.exact_save())?;
        let mesh = reopened.find(Kind::Mesh, "UV test")?;
        let actual = reopened.foreach_get_floats(mesh, "uv_layers", "Atlas.uv", 2)?;
        assert_eq!(&actual[..4], &atlas[..4]);
        assert_eq!(&actual[8..], &atlas[8..]);
        for (&uv, expected) in actual[4..8].iter().zip([0.8, 0.6, 0.2, 0.6]) {
            assert!((uv - expected).abs() < 2e-7);
        }
        assert_eq!(
            reopened.foreach_get_floats(mesh, "uv_layers", "UVMap.uv", 2)?,
            render_uv
        );
        assert_eq!(
            reopened.value(mesh)?.string("active_uv_map_attribute"),
            "Atlas"
        );
        assert_eq!(
            reopened.value(mesh)?.string("default_uv_map_attribute"),
            "UVMap"
        );
        Ok(())
    }
}
