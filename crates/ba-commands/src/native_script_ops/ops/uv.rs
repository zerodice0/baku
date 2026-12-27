//! Headless UV operators on the authored edit mesh and its active corner layer.

use super::{Op, Rna, Targets, choice, number};
use ba_blend::mesh::Mesh;
use ba_core::{
    bmesh::uv::{
        self, Bounds, Box2, Margin, PackIsland, PackParams, Pin, Projection, Rotation, Shape,
        Topology, UnwrapMethod,
    },
    dom::{
        BA_ERR_NOT_FOUND, Handle, MeshAttributeDomain as Domain, MeshAttributeType,
        MeshAttributeValues, NativeEngine, ShimError,
    },
};
use glam::{DMat3, DMat4, DVec2, DVec3, Vec2};
use serde_json::{Map, Value, json};
use std::collections::HashSet;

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

pub(super) fn seam_attribute(e:&NativeEngine,h:Handle)->Rna<&'static str> {
    Ok(if e.mesh_attributes(h)?.iter().any(|a|a.name=="uv_seam"&&a.domain=="EDGE"&&a.data_type=="BOOLEAN") {
        "uv_seam"
    }else{
        ".uv_seam"
    })
}

pub(super) fn flags(e: &NativeEngine, h: Handle, name: &str, len: usize) -> Rna<Vec<bool>> {
    let (collection,attribute)=if name=="uv_seam" {("edges","use_seam")}else{("attributes",name)};
    match e.foreach_get_ints(h, collection, attribute, 1) {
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
    visible: Vec<bool>,
    selected_uvs: Vec<bool>,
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
    load_meshes(e,t,allow_new,uv_selection,None,false)
}

fn load_meshes(e:&NativeEngine,t:&Targets,allow_new:bool,uv_selection:bool,
    unwrap:Option<super::uv_image::UvSettings>,in_image:bool,
) -> Rna<Vec<EditMesh>> {
    let active = t.active(e);
    let synced = !uv_selection || sync(e)?;
    let mut objects = t.selected(e)?;
    if let Some(a) = active
        && !objects.contains(&a)
    {
        objects.insert(0, a);
    }
    load_objects(e,objects,active,allow_new,synced,false,unwrap,in_image)
}

// The unwrap operators test for UV selection before restricting their
// parameterization to selected faces. A synced selection may consist only of
// corners of otherwise unselected faces.
fn unwrap_preflight(e: &NativeEngine, t: &Targets, only_selected_uvs: bool) -> Rna<&'static str> {
    let selection = super::uv_image::UvSettings::read(e, t)?;
    for object in super::mesh_edit::edit_objects(e, t)? {
        let Some(mesh) = e.ptr(object, "data")? else { continue; };
        let cols = e.mesh_read_columns(mesh)?;
        let Some(map) = cols.uv_map(e.value(mesh)?.string("active_uv_map_attribute"))
            .or_else(|| cols.uv_maps.first()) else { continue; };
        let state = e.mesh_edit_selection(mesh)?;
        let corners = if only_selected_uvs { selection.unwrap_corners(e, mesh, &cols, &map.name)? } else { Vec::new() };
        for (f, range) in cols.face_offsets.windows(2).enumerate() {
            if state.hidden[2][f] == 0 && (selection.sync || state.flags[2][f] != 0)
                && (!only_selected_uvs || corners[range[0] as usize..range[1] as usize].iter().any(|&on| on))
            {
                return OK;
            }
        }
    }
    EMPTY
}

fn load_objects(
    e:&NativeEngine,objects:Vec<Handle>,active:Option<Handle>,allow_new:bool,synced:bool,all_faces:bool,
    unwrap:Option<super::uv_image::UvSettings>,in_image:bool,
) -> Rna<Vec<EditMesh>> {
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
        let mut selected=if all_faces {vec![true;n]}else{flags(e,handle,".select_poly",n)?};
        let hidden=flags(e,handle,".hide_poly",n)?;
        let sync_uvs=unwrap.is_some_and(|s|s.sync);
        let visible=if unwrap.is_some() {
            selected.iter().zip(&hidden).map(|(&on,&hide)|!hide&&(sync_uvs||on)).collect()
        }else{Vec::new()};
        for (s,h) in selected.iter_mut().zip(hidden) {*s=(*s||(in_image&&sync_uvs))&&!h;}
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
        let mut mesh = e.mesh_read_columns(handle)?;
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
        let selected_uvs=unwrap.map(|opts|opts.unwrap_corners(e,handle,&mesh,&layer)).transpose()?.unwrap_or_default();
        if in_image {
            for (f,v) in selected.iter_mut().enumerate() {
                *v&=selected_uvs[mesh.face_offsets[f] as usize..mesh.face_offsets[f+1] as usize].iter().any(|&s|s);
            }
            if !selected.iter().any(|&s|s) {continue;}
        }
        let pin_name = format!(".pn.{layer}");
        let pinned = flags(e, handle, &pin_name, n)?;
        let edge_count = mesh.edges.len();
        let seams=flags(e,handle,"uv_seam",edge_count)?;
        // Subsequent operations read and update the active corner buffer above.
        mesh.uvs = Default::default();
        mesh.uv_maps = Vec::new();
        mesh.float2_attributes = Vec::new();
        out.push(EditMesh {
            object,
            handle,
            mesh,
            selected,
            visible,
            selected_uvs,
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

fn pack_params(
    p: &Kw,
    margin_key: &str,
    default: f64,
    rotation: Rotation,
    scale: bool,
) -> Rna<PackParams> {
    Ok(PackParams {
        margin: number(p, margin_key, default, 0., 1.)? as f32,
        margin_method: match choice(p, "margin_method", "SCALED", &["SCALED", "ADD", "FRACTION"])? {
            "ADD" => Margin::Add,
            "FRACTION" => Margin::Fraction,
            _ => Margin::Scaled,
        },
        rotation,
        scale_to_fit: scale,
        ..PackParams::default()
    })
}

/// How `uvedit_pack_islands_multi` gathers islands and places the result.
struct PackSource<'a> {
    use_seams: bool,
    /// Unselected UVs count as pins.
    pin_unselected: bool,
    correct_aspect: bool,
    region: PackRegion<'a>,
}

enum PackRegion<'a> {
    /// The unit square at the parameters' UDIM offset.
    Unit,
    /// The box the islands cover now.
    Original,
    Custom(Box2),
    /// The offset of the tile nearest the selection's center.
    Closest(&'a dyn Fn(Vec2) -> Vec2),
}

/// Pack the UV islands of all meshes together; returns how many took part.
fn pack_islands_multi(
    e: &NativeEngine,
    work: &mut [EditMesh],
    mut params: PackParams,
    source: PackSource<'_>,
    warnings: &mut Vec<String>,
) -> Rna<usize> {
    let ignore = params.pin == Pin::Ignore;
    let mut islands = Vec::new();
    let mut owners = Vec::new();
    let mut lo = Vec2::splat(f32::MAX);
    let mut hi = Vec2::splat(-f32::MAX);
    let mut face_uvs = Vec::new();
    for (index, m) in work.iter().enumerate() {
        let aspect = aspect(e, m, source.correct_aspect, warnings)? as f32;
        // Unwrapping in the UV editor gathers every visible face, then drops
        // the islands reaching outside the UV selection.
        let visible;
        let faces = if ignore && source.pin_unselected {
            visible = flags(e, m.handle, ".hide_poly", m.selected.len())?
                .into_iter()
                .map(|hidden| !hidden)
                .collect::<Vec<_>>();
            &visible
        } else {
            &m.selected
        };
        let top = topology(&m.mesh, faces, &m.seams)?;
        for chart in top.uv_islands(&m.coords, source.use_seams) {
            let pinned = top
                .corners(&chart)
                .any(|l| m.pinned[l] || (source.pin_unselected && !m.selected_uvs[l]));
            if ignore && pinned {
                continue;
            }
            let mut island = PackIsland::new(aspect, pinned);
            for &f in &chart {
                face_uvs.clear();
                face_uvs.extend(top.face(f).map(|l| m.coords[l].as_vec2()));
                for &uv in &face_uvs {
                    lo = lo.min(uv);
                    hi = hi.max(uv);
                }
                island.add_polygon(&face_uvs, &params);
            }
            islands.push(island);
            owners.push((index, chart, pinned));
        }
    }
    if islands.is_empty() {
        return Ok(0);
    }
    let target = match source.region {
        PackRegion::Original => {
            let size = hi - lo;
            (size.x * size.y > 1e-40).then_some((lo, size))
        }
        PackRegion::Custom(region) => {
            let (min, max) = (region.min.as_vec2(), region.max.as_vec2());
            (min.x < max.x && min.y < max.y).then_some((min, max - min))
        }
        PackRegion::Unit | PackRegion::Closest(_) => None,
    };
    if let Some((min, size)) = target {
        params.udim_base_offset = min;
        params.target_extent = size.y;
        params.target_aspect_y = size.x / size.y;
    }
    let scale = uv::pack_islands(&mut islands, &params);
    let offset = match source.region {
        PackRegion::Closest(nearest) => nearest((lo + hi) * 0.5),
        _ => params.udim_base_offset,
    };
    for ((index, chart, pinned), island) in owners.into_iter().zip(&islands) {
        if pinned && params.pin == Pin::LockAll {
            continue;
        }
        let transform = island.transform(scale, &params, offset);
        let m = &mut work[index];
        for f in chart {
            for l in m.mesh.face_offsets[f] as usize..m.mesh.face_offsets[f + 1] as usize {
                m.coords[l] = transform.apply(m.coords[l].as_vec2()).as_dvec2();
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
    let face = e.mesh_active_face(m.handle)?.or_else(|| m.selected.iter().position(|&b| b));
    unwrap_aspect(e,m.object,face.and_then(|f|m.mesh.material_indices.get(f).copied()),warnings)
}

pub(super) fn unwrap_aspect(e:&NativeEngine,object:Handle,material_index:Option<i32>,warnings:&mut Vec<String>)->Rna<f64> {
    let Some(index) = material_index.map(|i|i as usize)
    else {
        return Ok(1.);
    };
    let slots = e.material_slots(object)?;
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

fn unwrap_subdivided(
    m:&mut EditMesh, modifier:ba_blend::Value<'_>, method:UnwrapMethod, aspect:f64,
    settings:uv::UnwrapOptions<'_>, selected_faces_only:bool,
) -> Rna<(usize,usize)> {
    let surface=ba_core::blend_bridge::unwrap_surface(&m.mesh,&m.seams,settings.weights,
        modifier.int("levels") as u32,modifier.int("quality").max(2) as u32,modifier.int("subdivType")==1)
        .map_err(ShimError::invalid)?;
    let faces=if selected_faces_only {&m.selected}else{&m.visible};
    let selected=surface.face_owner.iter().map(|&i|faces[i as usize]).collect::<Vec<_>>();
    let pinned=surface.corner_owner.iter().map(|i|i.is_some_and(|j|m.pinned[j])).collect::<Vec<_>>();
    let refined_selection=surface.corner_owner.iter().map(|i|i.is_none_or(|j|m.selected_uvs[j])).collect::<Vec<_>>();
    let mut coords=surface.corner_owner.iter().map(|i|i.map_or(DVec2::ZERO,|j|m.coords[j]*DVec2::new(aspect,1.))).collect::<Vec<_>>();
    let refined=topology(&surface.mesh,&selected,&surface.seams)?;
    let (_,failed,fallback)=uv::unwrap_with_options(&refined,&mut coords,&pinned,method,
        uv::UnwrapOptions {weights:&surface.weights,selected:&refined_selection,..settings});
    for (i,source) in surface.corner_owner.into_iter().enumerate() {
        if let Some(source)=source {
            m.coords[source]=DVec2::new(coords[i].x/aspect,coords[i].y);
        }
    }
    Ok((failed,fallback))
}

pub(super) struct LiveUvEdit {
    solver: uv::LiveUnwrap,
    metric: DVec2,
    owners: Option<Vec<Option<usize>>>,
    buffer: Vec<DVec2>,
}

impl LiveUvEdit {
    pub(super) fn new(
        e: &NativeEngine,
        object: Handle,
        mesh_id: Handle,
        ts: ba_blend::Value<'_>,
        mesh: &Mesh,
        visible: &[bool],
        seams: &[bool],
        pinned: &[bool],
        selected: &[bool],
        coords: &[DVec2],
        reports: &mut Vec<String>,
    ) -> Rna<Self> {
        let flags = ts.int("uvcalc_flag");
        let method = match ts.int("unwrapper") {
            0 => UnwrapMethod::AngleBased,
            2 => UnwrapMethod::MinimumStretch,
            _ => UnwrapMethod::Conformal,
        };
        let slim = matches!(method, UnwrapMethod::MinimumStretch);
        let group = ts.string("uvcalc_weight_group");
        let weight_factor = f64::from(ts.float("uvcalc_weight_factor"));
        let weights = if slim && flags & 128 != 0 && weight_factor > 0. && !group.is_empty()
            && e.collection_items(object, "vertex_groups")?.iter()
                .any(|&h| e.value(h).is_ok_and(|v| v.string("name") == group))
        {
            e.mesh_vertex_group_weights(object, group)?
        } else {
            Vec::new()
        };
        let aspect = if flags & 2 == 0 {
            let slot = e.mesh_active_face(mesh_id)?.or_else(|| visible.iter().position(|&b| b))
                .and_then(|i| mesh.material_indices.get(i).copied());
            unwrap_aspect(e, object, slot, reports)?
        } else { 1. };
        let metric = DVec2::new(aspect, 1.);
        let options = uv::UnwrapOptions {
            fill_holes: slim || flags & 1 != 0, original_bounds: false, preserve_pins: false,
            selected, iterations: 1, no_flip: false, weights: &weights, weight_factor,
        };
        if flags & 8 != 0
            && let Some(&modifier) = e.modifiers(object)?.first()
            && e.modifier_kind(modifier)? == "SUBSURF"
            && let modifier = e.value(modifier)?
            && modifier.int("levels") > 0
        {
            let surface = ba_core::blend_bridge::unwrap_surface(mesh, seams, &weights, modifier.int("levels") as u32,
                modifier.int("quality").max(2) as u32, modifier.int("subdivType") == 1).map_err(ShimError::invalid)?;
            let faces = surface.face_owner.iter().map(|&i| visible[i as usize]).collect::<Vec<_>>();
            let pins = surface.corner_owner.iter().map(|i| i.is_some_and(|l| pinned[l])).collect::<Vec<_>>();
            let selection = surface.corner_owner.iter().map(|i| i.is_some_and(|l| selected[l])).collect::<Vec<_>>();
            let buffer = surface.corner_owner.iter().map(|i| i.map_or(DVec2::ZERO, |l| coords[l] * metric)).collect::<Vec<_>>();
            let topo = topology(&surface.mesh, &faces, &surface.seams)?;
            let solver = uv::LiveUnwrap::new(&topo, &buffer, &pins, method,
                uv::UnwrapOptions { selected: &selection, weights: &surface.weights, ..options });
            return Ok(Self { solver, metric, owners: Some(surface.corner_owner), buffer });
        }
        let topo = topology(mesh, visible, seams)?;
        let buffer = if aspect == 1. { Vec::new() } else { coords.iter().map(|&p| p * metric).collect() };
        let initial = if aspect == 1. { coords } else { &buffer };
        let solver = uv::LiveUnwrap::new(&topo, initial, pinned, method, options);
        Ok(Self { solver, metric, owners: None, buffer })
    }

    pub(super) fn is_empty(&self) -> bool { self.solver.is_empty() }

    pub(super) fn solve(&mut self, uv: &mut [DVec2]) {
        if let Some(owners) = &self.owners {
            for (p, &source) in self.buffer.iter_mut().zip(owners) {
                if let Some(l) = source { *p = uv[l] * self.metric; }
            }
            self.solver.solve(&mut self.buffer);
            for (&p, &source) in self.buffer.iter().zip(owners) {
                if let Some(l) = source { uv[l] = p / self.metric; }
            }
        } else if self.metric.x != 1. {
            for (p, &source) in self.buffer.iter_mut().zip(uv.iter()) { *p = source * self.metric; }
            self.solver.solve(&mut self.buffer);
            for (p, &result) in uv.iter_mut().zip(&self.buffer) { *p = result / self.metric; }
        } else {
            self.solver.solve(uv);
        }
    }
}

pub(super) fn live_unwrap(
    e:&mut NativeEngine,t:&Targets,object:Handle,edges:&[usize],warnings:&mut Vec<String>,
) -> Rna<()> {
    if edges.is_empty() {return Ok(());}
    let Some(tool)=e.ptr(t.scene(e)?,"tool_settings")? else{return Ok(());};
    let ts=e.value(tool)?;
    if ts.int("edge_mode_live_unwrap")==0 {return Ok(());}
    let method=match ts.int("unwrapper") {
        0=>UnwrapMethod::AngleBased,
        2=>UnwrapMethod::MinimumStretch,
        _=>UnwrapMethod::Conformal,
    };
    let flags=ts.int("uvcalc_flag");
    let group=ts.string("uvcalc_weight_group");
    let weight_factor=f64::from(ts.float("uvcalc_weight_factor"));
    let iterations=ts.int("uvcalc_iterations").max(0) as usize;
    let Some(mut m)=load_objects(e,vec![object],None,true,true,true,None,false)?.pop() else{return Ok(());};
    let modifier=if flags&(1<<3)!=0 {
        e.modifiers(m.object)?.first().and_then(|&h| {
            (e.modifier_kind(h).ok()?=="SUBSURF").then_some(e.value(h).ok()?)
        }).filter(|v|v.int("levels")>0)
    }else{None};
    let weights=if flags&(1<<7)!=0&&matches!(method,UnwrapMethod::MinimumStretch)&&weight_factor>0.
        && !group.is_empty() && e.collection_items(m.object,"vertex_groups")?.iter()
            .any(|&h|e.value(h).is_ok_and(|v|v.string("name")==group))
    {
        e.mesh_vertex_group_weights(m.object,group)?
    }else{Vec::new()};
    let settings=uv::UnwrapOptions {
        fill_holes:flags&1!=0||matches!(method,UnwrapMethod::MinimumStretch),
        original_bounds:true,preserve_pins:true,selected:&[],iterations,no_flip:flags&(1<<6)!=0,weights:&weights,weight_factor,
    };
    let top=topology(&m.mesh,&m.selected,&m.seams)?;
    let charts=top.unwrap_charts_near(edges,&[],&m.coords,&m.pinned);
    if charts.is_empty() {return Ok(());}
    let before:Vec<_>=charts.iter().flat_map(|c|top.corners(c)).map(|i|(i,m.coords[i].as_vec2())).collect();
    let ratio=aspect(e,&m,flags&2==0,warnings)?;
    let metric=DVec2::new(ratio,1.);
    let failed=if let Some(modifier)=modifier {
        m.selected.fill(false);
        for &f in charts.iter().flatten() {m.selected[f]=true;}
        unwrap_subdivided(&mut m,modifier,method,ratio,settings,true)?.0
    }else{
        for &(i,_) in &before {m.coords[i]*=metric;}
        let result=uv::unwrap_charts_with_options(&top,&mut m.coords,&m.pinned,method,settings,charts);
        for &(i,_) in &before {m.coords[i]/=metric;}
        result.1
    };
    if failed!=0 {warnings.push(format!("Could not unwrap {failed} UV chart(s) after changing seams"));}
    if m.new {return m.save(e);}
    let rows:Vec<_>=before.into_iter().filter_map(|(i,old)| {
        let value=m.coords[i].as_vec2();
        (old!=value).then_some((i,value.to_array()))
    }).collect();
    e.mesh_set_uv_rows(m.handle,&m.layer,&rows)
}

fn unwrap(e: &mut NativeEngine, p: &Kw, t: &Targets, w: &mut Vec<String>) -> Rna<&'static str> {
    let method = match choice(
        p,
        "method",
        "CONFORMAL",
        &["ANGLE_BASED", "CONFORMAL", "MINIMUM_STRETCH"],
    )? {
        "ANGLE_BASED" => UnwrapMethod::AngleBased,
        "MINIMUM_STRETCH"=>UnwrapMethod::MinimumStretch,
        _ => UnwrapMethod::Conformal,
    };
    let use_subsurf=flag(p,"use_subsurf_data",false)?;
    let mut original_bounds=flag(p,"use_original_bounds",false)?;
    let use_weights=flag(p,"use_weights",false)?;
    let no_flip=flag(p,"no_flip",false)?;
    let iterations=super::data_blocks::operator_int(p,"iterations",10)?.clamp(0,10000) as usize;
    let weight_group=super::data_blocks::operator_string(p,"weight_group","uv_importance")?;
    let weight_factor=number(p,"weight_factor",1.,-10000.,10000.)?;
    let fill_holes = flag(p, "fill_holes", false)?;
    let correct = flag(p, "correct_aspect", true)?;
    let params = PackParams {
        pin: Pin::Ignore,
        ..pack_params(p, "margin", 0.001, Rotation::Any, true)?
    };
    let editor=super::uv_image::space(e,t).is_some();
    let selection=if editor||original_bounds||use_subsurf {Some(super::uv_image::UvSettings::read(e,t)?)}else{None};
    let mut work=load_meshes(e,t,true,false,selection,editor)?;
    if work.is_empty() { return unwrap_preflight(e, t, editor); }
    if original_bounds {
        // Stitch needs the UV layer even when this is the first unwrap.
        let mut created=false;
        for m in &mut work {
            if m.new {
                m.save(e)?;
                created=true;
            }
        }
        if !super::uv_image::stitch_original_bounds(e,t)? {
            w.push("Original Bounds could not stitch islands, ignoring".into());
            original_bounds=false;
        } else {created=true;}
        if created {work=load_meshes(e,t,true,false,selection,editor)?;}
    }
    let (mut failed, mut fallback) = (0, 0);
    let mut used_subsurf=false;
    for m in &mut work {
        let aspect = aspect(e, m, correct, w)?;
        let modifier=if use_subsurf {
            if let Some(&first)=e.modifiers(m.object)?.first() && e.modifier_kind(first)?=="SUBSURF" {
                Some(e.value(first)?).filter(|v|v.int("levels")>0)
            }else{None}
        }else{None};
        let weights=if matches!(method,UnwrapMethod::MinimumStretch)&&use_weights&&!weight_group.is_empty()&&weight_factor>0.
            && e.collection_items(m.object,"vertex_groups")?.into_iter()
                .any(|h|e.value(h).is_ok_and(|v|v.string("name")==weight_group))
        {
            e.mesh_vertex_group_weights(m.object,weight_group)?
        }else{Vec::new()};
        let settings=uv::UnwrapOptions {fill_holes,original_bounds,preserve_pins:false,iterations,no_flip,weights:&weights,weight_factor:f64::from(weight_factor),
            selected:&[]};
        let (unsolved,unfitted)=if let Some(modifier)=modifier {
            used_subsurf=true;
            unwrap_subdivided(m,modifier,method,aspect,settings,false)?
        }else{
            let top=topology(&m.mesh,&m.selected,&m.seams)?;
            if aspect!=1. {for p in &mut m.coords {p.x*=aspect;}}
            let temporary=editor.then(||m.pinned.iter().zip(&m.selected_uvs).map(|(&pin,&sel)|pin||!sel).collect::<Vec<_>>());
            let pins=temporary.as_deref().unwrap_or(&m.pinned);
            let result=uv::unwrap_with_options(&top,&mut m.coords,pins,method,
                uv::UnwrapOptions {selected:&m.selected_uvs,..settings});
            if aspect!=1. {for p in &mut m.coords {p.x/=aspect;}}
            (result.1, result.2)
        };
        failed += unsolved;
        fallback += unfitted;
    }
    if failed != 0 {
        w.push(format!("could not unwrap {failed} chart(s); add seams to closed charts or check for degenerate faces or conflicting pins"));
    }
    if fallback != 0 {
        w.push(format!(
            "angle fitting did not converge for {fallback} chart(s); used conformal unwrap there"
        ));
    }
    if use_subsurf&&!used_subsurf {
        w.push("Subdivision Surface modifier needs to be first to work with unwrap".into());
    }
    if !original_bounds {
        let source = PackSource {
            use_seams: true,
            pin_unselected: editor,
            correct_aspect: correct,
            region: PackRegion::Unit,
        };
        pack_islands_multi(e, &mut work, params, source, w)?;
    }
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
    let params = pack_params(p, "island_margin", 0., rotation(p, true)?, true)?;
    let bounds = bounds(p)?;
    let correct = flag(p, "correct_aspect", true)?;
    let mut work = load(e, t, true, super::uv_image::space(e, t).is_some())?;
    for m in &mut work {
        let top = topology(&m.mesh, &m.selected, &m.seams)?;
        uv::smart_project(&top, &mut m.coords, angle, area);
    }
    let source = PackSource {
        use_seams: true,
        pin_unselected: false,
        correct_aspect: correct,
        region: PackRegion::Unit,
    };
    pack_islands_multi(e, &mut work, params, source, w)?;
    for m in &mut work {
        let ratio = aspect(e, m, correct, w)? as f32;
        if ratio != 1. || !matches!(bounds, Bounds::Unchanged) {
            let top = topology(&m.mesh, &m.selected, &m.seams)?;
            m.pinned.fill(false);
            if ratio != 1. {
                for f in top.selected_faces() {
                    for l in top.face(f) {
                        let p = &mut m.coords[l];
                        if ratio > 1. {
                            p.x = f64::from(p.x as f32 / ratio + (0.5 - 0.5 / ratio));
                        } else {
                            p.y = f64::from(p.y as f32 * ratio + (0.5 - 0.5 * ratio));
                        }
                    }
                }
            }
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
        let mut projection = projection;
        if let Projection::Radial { origin, .. } = &mut projection {
            *origin = radial_origin(e, t, m, &top)?;
        }
        m.pinned.fill(false);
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
    edit_mesh(e,t,mode) && super::viewport::region_data(e,t).is_some()
}

fn project_from_camera(e:&mut NativeEngine,p:&Kw,t:&Targets,w:&mut Vec<String>)->Rna<&'static str> {
    let view=super::viewport::Viewport::from_context(e,t)?;
    let camera=view.camera
        .and_then(|h| e.evaluated_value(h).ok().and_then(|v|v.follow("data")).filter(|v|v.ty()=="Camera").map(|data|(h,data)));
    let bounds_flag=flag(p,"camera_bounds",!t.invoked() || camera.is_some())?;
    let aspect_correct=flag(p,"correct_aspect",!t.invoked() || camera.is_none())?;
    let bounds=bounds(p)?;
    let orthographic=flag(p,"orthographic",false)?;
    let camera=if orthographic {None} else if let Some((object,lens))=camera {
        let to_camera=super::viewport::camera_transform(e,object,0.,false)?.as_dmat4();
        let mode=lens.int("type");
        let factor=if matches!(mode,1|2) {f64::from(lens.float("ortho_scale")).recip()} else {
            f64::from(lens.float("lens")/lens.float("sensor_x"))
        };
        let ratio=if bounds_flag {
            let render=e.value(t.scene(e)?)?;
            let x=render.int("r.xsch") as f64*f64::from(render.float("r.xasp"));
            let y=render.int("r.ysch") as f64*f64::from(render.float("r.yasp"));
            x/y
        } else {1.};
        let mult=DVec2::new(1f64.max(ratio.recip()),1f64.max(ratio));
        let shift=DVec2::splat(0.5)-mult*DVec2::new(lens.float("shiftx").into(),lens.float("shifty").into());
        if !to_camera.is_finite() || !factor.is_finite() {return Err(ShimError::value("camera transform or optics is singular"));}
        Some((to_camera,mode,factor,mult,shift))
    } else {None};
    let mut work=load(e,t,true,false)?;
    let worlds=work.iter().map(|m| super::mesh_edit::object_world_dmat4(e,m.object)).collect::<Rna<Vec<_>>>()?;
    let center=if orthographic && !worlds.is_empty() {
        worlds.iter().map(|m|m.w_axis.truncate()).sum::<DVec3>()/worlds.len() as f64
    } else {DVec3::ZERO};
    let view_rotation=view.view.as_dmat4();
    let square= view.size.as_dvec2() / f64::from(view.size.max_element());
    let mut min=DVec2::splat(f64::INFINITY);
    let mut max=DVec2::splat(f64::NEG_INFINITY);
    for (m,world) in work.iter_mut().zip(worlds) {
        let camera=camera.map(|(to_camera,mode,factor,mult,shift)|(to_camera*world,mode,factor,mult,shift));
        let to_screen=view.perspective.as_dmat4()*world;
        let evaluated=e.object_polygon_columns(m.object,true,w,None)?
            .filter(|read|read.mesh.corner_verts==m.mesh.corner_verts && read.mesh.face_offsets==m.mesh.face_offsets);
        let positions=evaluated.as_ref().map_or(m.mesh.positions.as_slice(),|read|read.mesh.positions.as_slice());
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
                let local=glam::Vec3::from(positions[m.mesh.corner_verts[l] as usize]).as_dvec3();
                let p=if orthographic {
                    view_rotation.transform_vector3(world.transform_point3(local)-center).truncate()
                } else if let Some((to_camera,mode,factor,mult,shift))=camera {
                    let p=to_camera.transform_point3(local);
                    let uv=match mode {
                        1=>p.truncate()*factor,
                        2=>DVec2::new(p.x.atan2(-p.z)/std::f64::consts::TAU,p.y*factor),
                        _=>p.truncate()*(-factor/if p.z==0. {0.00001} else {p.z}),
                    };
                    uv*mult+shift
                } else {
                    let p=to_screen*local.extend(1.);
                    let xy=p.truncate().truncate()/if p.w.abs()>0.00001 {p.w} else {1.};
                    (DVec2::ONE+xy*square)*0.5
                };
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

pub(super) fn paint_simple_uvs(
    e: &mut NativeEngine,
    object: Handle,
    warnings: &mut Vec<String>,
) -> Rna<&'static str> {
    let mut work = load_objects(e, vec![object], Some(object), true, true, true, None, false)?;
    for item in &mut work {
        let top = topology(&item.mesh, &item.selected, &item.seams)?;
        item.pinned.fill(false);
        uv::project(&top, &mut item.coords, &item.pinned, Projection::Cube { size: Some(2.) });
    }
    let params = PackParams {
        margin: 0.001,
        margin_method: Margin::Scaled,
        rotation: Rotation::Any,
        ..PackParams::default()
    };
    let source = PackSource {
        use_seams: true, pin_unselected: false, correct_aspect: false, region: PackRegion::Unit,
    };
    pack_islands_multi(e, &mut work, params, source, warnings)?;
    finish(e, &work, OK)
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

fn radial_origin(e: &NativeEngine, t: &Targets, m: &EditMesh, top: &Topology<'_>) -> Rna<Option<DVec3>> {
    if !t.area_space(e).is_some_and(|(kind, _)| kind == 1) {
        return Ok(None);
    }
    let scene = t.scene(e)?;
    let point = |i| m.mesh.positions.get(i).copied().map(|co: [f32; 3]| DVec3::from_array(co.map(f64::from)));
    let face_center = |f| {
        let r = top.face(f);
        let count = r.len();
        (count != 0).then(|| r.map(|l| point(m.mesh.corner_verts[l] as usize).unwrap()).sum::<DVec3>() / count as f64)
    };
    let pivot = e.value(scene)?.follow("toolsettings").map_or(3, |ts| ts.int("transform_pivot_point"));
    Ok(match pivot {
        0 => None,
        1 => {
            let cursor = DVec3::from_array(e.value(scene)?.floats::<3>("cursor.location").map(f64::from));
            let matrix = e.get_json(m.object, "matrix_world")?;
            let world = DMat4::from_cols_array(&std::array::from_fn(|i| matrix[i].as_f64().unwrap_or_default()));
            Some(world.inverse().transform_point3(cursor))
        }
        3 => {
            let (sum, n) = top.selected_faces().filter_map(face_center)
                .fold((DVec3::ZERO, 0), |(sum, n), co| (sum + co, n + 1));
            (n > 0).then(|| sum / f64::from(n))
        }
        4 => {
            let state = e.mesh_edit_selection(m.handle)?;
            let center = state.history.last().and_then(|&[domain, index]| match domain {
                0 => point(index),
                1 => {
                    let &[a, b] = m.mesh.edges.get(index)?;
                    Some((point(a as usize)? + point(b as usize)?) * 0.5)
                }
                2 if index < top.selected.len() => face_center(index),
                _ => None,
            });
            Some(center.unwrap_or(DVec3::ZERO))
        }
        _ => Some(DVec3::ZERO),
    })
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
        let view = if super::viewport::region_data(e, t).is_some() {
            let view = super::viewport::Viewport::from_context(e, t)?.view;
            glam::Mat3::from_mat4(view).as_dmat3()
        } else {
            DMat3::IDENTITY
        };
        let equator = direction == "VIEW_ON_EQUATOR";
        let side = std::f32::consts::PI * if zy == equator { 270. } else { 180. } / 180.;
        let up = if equator { std::f32::consts::FRAC_PI_2 } else { 0. };
        DMat3::from_rotation_x(f64::from(-up))
            * DMat3::from_rotation_z(f64::from(-side))
            * view * world * (1. / radius)
    };
    Ok(Projection::Radial {
        sphere,
        matrix,
        origin: None,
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
    let mut work=load(e,t,false,true)?;
    if work.is_empty() {
        if sync(e)? {
            let mode=e.mesh_select_mode()?;
            for object in super::mesh_edit::edit_objects(e,t)? {
                let Some(mesh)=e.ptr(object,"data")? else {continue;};
                let state=e.mesh_edit_selection(mesh)?;
                for d in 0..2 {
                    if mode & (1<<d)!=0 && state.flags[d].iter().zip(&state.hidden[d]).any(|(&sel,&hide)|sel!=0 && hide==0) {
                        return OK;
                    }
                }
            }
        }
        return EMPTY;
    }
    let merge = flag(p, "merge_overlap", false)?;
    let lock = flag(p, "pin", false)?;
    let pin_method = match choice(
        p,
        "pin_method",
        "LOCKED",
        &["SCALE", "ROTATION", "ROTATION_SCALE", "LOCKED"],
    )? {
        "SCALE" => Pin::LockScale,
        "ROTATION" => Pin::LockRotation,
        "ROTATION_SCALE" => Pin::LockRotationScale,
        _ => Pin::LockAll,
    };
    let shape = match choice(p, "shape_method", "CONCAVE", &["AABB", "CONVEX", "CONCAVE"])? {
        "AABB" => Shape::Aabb,
        "CONVEX" => Shape::Convex,
        _ => Shape::Concave,
    };
    let udim = choice(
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
    let mut params = PackParams {
        merge_overlap: merge,
        pin: if lock { pin_method } else { Pin::None },
        shape,
        ..pack_params(p, "margin", 0.001, rotation(p, false)?, flag(p, "scale", true)?)?
    };
    let tool = e.ptr(t.scene(e)?, "tool_settings")?;
    if let Some(tool) = tool {
        if p.contains_key("margin") {
            e.uv_editor_pack_margin(tool, params.margin)?;
        } else {
            let v = e.value(tool)?;
            if v.field("uvcalc_margin").is_some() {
                params.margin = v.float("uvcalc_margin");
            }
        }
    }
    let mut custom = Box2::UNIT;
    if udim == "CUSTOM_REGION" && let Some(tool) = e.value(t.scene(e)?)?.follow("tool_settings")
        && tool.int("uv_flag") & (1 << 3) != 0
    {
        custom = Box2 {
            min: DVec2::new(tool.float("uv_custom_region.xmin").into(), tool.float("uv_custom_region.ymin").into()),
            max: DVec2::new(tool.float("uv_custom_region.xmax").into(), tool.float("uv_custom_region.ymax").into()),
        };
    }
    let editor = match super::uv_image::space(e, t) {
        Some(space) if matches!(udim, "ACTIVE_UDIM" | "CLOSEST_UDIM") => Some(e.value(space)?),
        _ => None,
    };
    let image = editor.and_then(|v| v.follow("image"));
    let tiled = image.filter(|v| v.int("source") == 6);
    let grid = editor
        .and_then(|v| v.field("tile_grid_shape"))
        .map_or([1, 1], |v| [0, 1].map(|i| v.at(i).map_or(1, |n| n.int("").max(1))));
    let grid = Vec2::new(grid[0] as f32, grid[1] as f32);
    let tile_offset = |tile: ba_blend::Value<'_>| {
        let n = tile.int("tile_number") - 1001;
        Vec2::new((n % 10) as f32, (n / 10) as f32)
    };
    // `uv_coords_isect_udim`: whether a point lies on the grid or a tile.
    let on_udim = |at: Vec2| {
        (at.cmpgt(Vec2::ZERO).all() && at.cmplt(grid).all())
            || tiled.map_or(image.is_some() && at.floor() == Vec2::ZERO, |v| {
                v.list("tiles").map(tile_offset).any(|p| p == at.floor())
            })
    };
    if udim == "ACTIVE_UDIM" && let Some(editor) = editor {
        if let Some(image) = tiled {
            let active = usize::try_from(image.int("active_tile_index")).ok();
            if let Some(tile) = active.and_then(|i| image.list("tiles").nth(i)) {
                params.udim_base_offset = tile_offset(tile);
            }
        } else {
            let cursor = Vec2::from_array(editor.floats("cursor"));
            if on_udim(cursor) {
                params.udim_base_offset = cursor.floor();
            }
        }
    }
    let nearest = |center: Vec2| {
        if on_udim(center) {
            return center.floor();
        }
        let distance = |p: Vec2| center.distance_squared(p + Vec2::splat(0.5));
        let grid_tile = Vec2::from_array([0, 1].map(|i| {
            if center[i] > grid[i] {
                grid[i] - 1.
            } else {
                center[i].floor().max(0.)
            }
        }));
        // `BKE_image_find_nearest_tile_with_offset`.
        let outside = |p: Vec2| center.distance_squared(center.clamp(p, p + Vec2::ONE));
        let image_tile = tiled
            .into_iter()
            .flat_map(|v| v.list("tiles"))
            .map(tile_offset)
            .min_by(|&a, &b| {
                outside(a)
                    .total_cmp(&outside(b))
                    .then_with(|| b.x.total_cmp(&a.x))
                    .then_with(|| b.y.total_cmp(&a.y))
            })
            .or_else(|| image.map(|_| Vec2::ZERO));
        image_tile.filter(|&p| distance(p) < distance(grid_tile)).unwrap_or(grid_tile)
    };
    let region = match udim {
        "ORIGINAL_AABB" => PackRegion::Original,
        "CUSTOM_REGION" => PackRegion::Custom(custom),
        "CLOSEST_UDIM" if editor.is_some() => PackRegion::Closest(&nearest),
        _ => PackRegion::Unit,
    };
    let source = PackSource {
        use_seams: false,
        pin_unselected: false,
        correct_aspect: true,
        region,
    };
    if pack_islands_multi(e, &mut work, params, source, w)? == 0 {
        return EMPTY;
    }
    finish(e,&work,EMPTY)
}

fn average(e: &mut NativeEngine, p: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let scale_uv=flag(p,"scale_uv",false)?;
    let shear=flag(p,"shear",false)?;
    let mut work = load(e, t, false, true)?;
    if work.is_empty() { return unwrap_preflight(e, t, true); }
    let mut charts = Vec::new();
    let (mut area, mut mapped) = (0., 0.);
    for m in &mut work {
        let top=topology(&m.mesh,&m.selected,&m.seams)?;
        let mut entries=Vec::new();
        for c in top.charts(&m.coords) {
            let (a,b)=top.areas(&c,&m.coords);
            area+=a;
            mapped+=b;
            if a==0.||b==0. {continue;}
            let bounds=Box2::of(top.corners(&c).map(|l|m.coords[l])).unwrap();
            let center=(bounds.min+bounds.max)*0.5;
            if scale_uv||shear {
                let transform=top.average_scale_transform(&c,&m.coords,scale_uv,shear);
                for l in top.corners(&c) {m.coords[l]=transform*(m.coords[l]-center);}
            }
            entries.push((c,a,b,center));
        }
        charts.push(entries);
    }
    if area > 0. {
        for (m, charts) in work.iter_mut().zip(charts) {
            let top = topology(&m.mesh, &m.selected, &m.seams)?;
            for (c,a,b,center) in charts {
                let factor=(a/b*mapped/area).sqrt();
                let bounds=Box2::of(top.corners(&c).map(|l|m.coords[l])).unwrap();
                let midpoint=(bounds.min+bounds.max)*0.5;
                for l in top.corners(&c) {
                    m.coords[l]=center+(m.coords[l]-midpoint)*factor;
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
    if work.is_empty() { return unwrap_preflight(e, t, true); }
    if iterations == 0 || blend == 1. { return OK; }
    let mut failed = 0;
    for m in &mut work {
        let aspect = aspect(e, m, true, w)?;
        if aspect != 1. { for uv in &mut m.coords { uv.x *= aspect; } }
        let top = topology(&m.mesh, &m.selected, &m.seams)?;
        failed += uv::minimize_stretch(
            &top,
            &mut m.coords,
            &m.pinned,
            &m.selected_uvs,
            iterations,
            blend.into(),
            fill,
        );
        if aspect != 1. { for uv in &mut m.coords { uv.x /= aspect; } }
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
            let seam_attr=seam_attribute(e,m.handle)?;
            set_flags(e,m.handle,seam_attr,Domain::Edge,&values)?;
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
