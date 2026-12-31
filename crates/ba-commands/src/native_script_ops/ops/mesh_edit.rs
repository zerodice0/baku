//! Native mesh editing and object mesh operators.

use super::{
    Handle, MeshGeometry, NativeEngine, Op, Placement, Rna, ShimError, Targets,
};
use super::mesh_topology::view;
use std::collections::HashSet;
use ba_core::bmesh::{EditSelection, Face, Mesh};
use glam::{DMat4, DQuat, DVec3, EulerRot, Vec2, Vec3};
use serde_json::{Map, Value, json};

macro_rules! mesh_op {
    ($name:literal $(,$key:literal)*) => {
        Op { id: concat!("mesh.",$name), keys: &[$($key),*], poll: edit_poll,
            run: |e,k,t,w| run_edit(e,$name,k,t,w) }
    }
}

pub(super) const OPS: &[Op] = &[
    mesh_op!("select_all", "action"),
    mesh_op!("select_mode", "type", "action", "use_extend", "use_expand"),
    mesh_op!(
        "select_non_manifold",
        "extend",
        "use_wire",
        "use_boundary",
        "use_multi_face",
        "use_non_contiguous",
        "use_verts"
    ),
    mesh_op!("select_linked", "delimit"),
    mesh_op!("select_more", "use_face_step"),
    mesh_op!("select_less", "use_face_step"),
    mesh_op!("select_loose", "extend"),
    mesh_op!("select_face_by_sides", "number", "type", "extend"),
    mesh_op!("region_to_loop"),
    mesh_op!("hide", "unselected"),
    mesh_op!("reveal", "select"),
    mesh_op!("faces_shade_smooth"),
    mesh_op!("faces_shade_flat"),
    mesh_op!("loop_multi_select", "ring", "edge_index"),
    mesh_op!("select_edge_loop_multi","delimit_edge_loop"),
    mesh_op!("select_edge_ring_multi","delimit_edge_ring"),
    mesh_op!("loop_select","object_index","vert_index","edge_index","face_index","extend","deselect","toggle","delimit_edge_loop","delimit_face_loop"),
    mesh_op!(
        "edgering_select",
        "object_index","vert_index","edge_index","face_index",
        "extend","deselect","toggle","delimit_edge_ring","delimit_face_loop"
    ),
    mesh_op!("select_next_item"),
    mesh_op!("select_prev_item"),
    mesh_op!("delete", "type"),
    mesh_op!("dissolve_verts", "use_face_split", "use_boundary_tear"),
    mesh_op!(
        "dissolve_edges",
        "use_verts",
        "use_face_split",
        "angle_threshold",
        "use_preserve_quads"
    ),
    mesh_op!("dissolve_faces", "use_verts"),
    mesh_op!(
        "dissolve_limited",
        "angle_limit",
        "use_dissolve_boundaries",
        "delimit"
    ),
    mesh_op!("dissolve_degenerate", "threshold"),
    mesh_op!("merge", "type", "uvs"),
    mesh_op!(
        "remove_doubles",
        "threshold",
        "use_centroid",
        "use_unselected",
        "use_sharp_edge_from_normals"
    ),
    mesh_op!(
        "bisect",
        "plane_co",
        "plane_no",
        "threshold",
        "clear_inner",
        "clear_outer",
        "use_fill",
        "xstart",
        "xend",
        "ystart",
        "yend",
        "flip",
        "cursor"
    ),
    mesh_op!(
        "bridge_edge_loops",
        "type",
        "use_merge",
        "merge_factor",
        "twist_offset",
        "number_cuts",
        "interpolation",
        "smoothness",
        "profile_shape_factor",
        "profile_shape"
    ),
    mesh_op!("fill", "use_beauty"),
    mesh_op!("edge_face_add"),
    mesh_op!("grid_fill", "span", "offset", "use_interp_simple"),
    mesh_op!("fill_grid", "span", "offset", "use_interp_simple"),
    mesh_op!(
        "extrude_region",
        "use_normal_flip",
        "use_dissolve_ortho_edges",
        "mirror"
    ),
    mesh_op!(
        "extrude_context",
        "use_normal_flip",
        "use_dissolve_ortho_edges",
        "mirror"
    ),
    mesh_op!(
        "extrude_context_move",
        "MESH_OT_extrude_context",
        "TRANSFORM_OT_translate"
    ),
    mesh_op!(
        "extrude_region_move",
        "MESH_OT_extrude_region",
        "TRANSFORM_OT_translate"
    ),
    mesh_op!(
        "extrude_faces_move",
        "MESH_OT_extrude_faces_indiv",
        "TRANSFORM_OT_shrink_fatten"
    ),
    mesh_op!(
        "extrude_edges_move",
        "MESH_OT_extrude_edges_indiv",
        "TRANSFORM_OT_translate"
    ),
    mesh_op!(
        "extrude_vertices_move",
        "MESH_OT_extrude_verts_indiv",
        "TRANSFORM_OT_translate"
    ),
    mesh_op!("extrude_faces_indiv", "mirror"),
    mesh_op!("extrude_edges_indiv", "use_normal_flip", "mirror"),
    mesh_op!("extrude_verts_indiv", "mirror"),
    mesh_op!(
        "inset",
        "thickness",
        "depth",
        "use_individual",
        "use_even_offset",
        "use_boundary",
        "use_outset",
        "use_select_inset",
        "use_relative_offset",
        "use_edge_rail",
        "use_interpolate",
        "release_confirm"
    ),
    mesh_op!(
        "subdivide",
        "number_cuts",
        "smoothness",
        "ngon",
        "quadcorner",
        "fractal",
        "fractal_along_normal",
        "seed",
        "smooth_falloff"
    ),
    mesh_op!(
        "loopcut",
        "number_cuts",
        "edge_index",
        "object_index",
        "smoothness",
        "falloff",
        "mesh_select_mode_init"
    ),
    mesh_op!(
        "loopcut_slide",
        "MESH_OT_loopcut",
        "TRANSFORM_OT_edge_slide",
        "edge_index",
        "number_cuts"
    ),
    mesh_op!(
        "bevel",
        "offset",
        "offset_type",
        "offset_pct",
        "segments",
        "profile",
        "affect",
        "clamp_overlap",
        "loop_slide",
        "mark_seam",
        "mark_sharp",
        "material",
        "harden_normals",
        "face_strength_mode",
        "miter_outer",
        "miter_inner",
        "spread",
        "vmesh_method",
        "profile_type",
        "release_confirm"
    ),
    mesh_op!(
        "spin",
        "steps",
        "angle",
        "center",
        "axis",
        "dupli",
        "use_auto_merge",
        "use_normal_flip"
    ),
    mesh_op!("solidify", "thickness"),
    mesh_op!("symmetrize", "direction", "threshold"),
    mesh_op!("mark_seam", "clear"),
    mesh_op!("mark_sharp", "clear", "use_verts"),
    mesh_op!("mark_freestyle_edge", "clear"),
    mesh_op!("mark_freestyle_face", "clear"),
    mesh_op!("normals_make_consistent", "inside"),
    mesh_op!("flip_normals","only_clnors"),
    mesh_op!("quads_convert_to_tris", "quad_method", "ngon_method"),
    Op {id:"mesh.separate",keys:&["type"],poll:|e,t,_|t.scene(e).is_ok(),
        run:|e,k,t,_|separate(e,k,t)},
    Op {
        id: "object.convert",
        keys: &[
            "target",
            "keep_original",
            "merge_customdata",
            "thickness",
            "offset",
            "faces",
        ],
        poll: |e, t, mode| {
            mode == "OBJECT" && t.scene(e).is_ok_and(|s| e.value(s).is_ok_and(|v| v.ptr("id.lib") == 0))
        },
        run: |e, k, t, w| convert_objects(e, k, t, w),
    },
    Op {
        id: "object.join",
        keys: &[],
        poll: |e, t, _| {
            t.active(e).is_some_and(|o| e.value(o).is_ok_and(|v| matches!(v.int("type"), 1 | 25 | 30)
                && v.ptr("data")!=0 && v.ptr("id.lib")==0 && v.ptr("id.override_library")==0
                && v.follow("data").is_some_and(|d|d.ptr("id.override_library")==0)))
        },
        run: |engine, _, targets, warnings| {
            let Some(ob)=targets.active(engine) else {return Ok("CANCELLED");};
            if engine.value(ob)?.int("mode")&1!=0 {
                return Err(ShimError::value("This data does not support joining in edit mode"));
            }
            match engine.value(ob)?.int("type") {
                25 => {
                    let selected=targets.member_list("selected_editable_objects")
                        .map_or_else(||targets.selected(engine),|list|Ok(list.to_vec()))?;
                    Ok(if engine.join_armature_objects(ob,&selected,warnings)? {"FINISHED"}else{"CANCELLED"})
                }
                30 => {
                    let selected = targets.selected(engine)?;
                    Ok(if engine.gp_join_objects(ob, &selected, warnings)? {"FINISHED"}else{"CANCELLED"})
                }
                _ => join_objects(engine, targets),
            }
        },
    },
    Op {
        id: "object.shade_smooth",
        keys: &["keep_sharp_edges"],
        poll: super::object_geometry::shade_poll,
        run: |engine, k, targets, _| super::object_geometry::shade(engine, k, targets, super::object_geometry::Shade::Smooth),
    },
    Op {
        id: "object.shade_flat",
        keys: &["keep_sharp_edges"],
        poll: super::object_geometry::shade_poll,
        run: |engine, k, targets, _| super::object_geometry::shade(engine, k, targets, super::object_geometry::Shade::Flat),
    },
];

pub(super) fn edit_poll(e: &NativeEngine, targets: &Targets, mode: &str) -> bool {
    mode == "EDIT"
        && targets
            .active(e)
            .is_some_and(|o| e.value(o).is_ok_and(|v| v.int("type") == 1))
}

pub(super) fn edit_objects(e: &NativeEngine, t: &Targets) -> Rna<Vec<Handle>> {
    let active = t
        .active(e)
        .ok_or_else(|| ShimError::missing("active edit mesh"))?;
    let mut seen = std::collections::HashSet::new();
    let mut meshes = Vec::new();
    for o in std::iter::once(active).chain(t.selected(e)?) {
        if e.value(o)
            .is_ok_and(|v| v.int("mode") == 1 && v.int("type") == 1)
            && let Some(data) = e.ptr(o, "data")?
            && seen.insert(data)
        {
            meshes.push(o);
        }
    }
    Ok(meshes)
}

fn boolean(k: &Map<String, Value>, name: &str, default: bool) -> Rna<bool> {
    k.get(name).map_or(Ok(default), |x| {
        x.as_bool()
            .ok_or_else(|| ShimError::value(format!("{name} expects a boolean")))
    })
}

fn index(v: &Value, param: &str) -> Rna<usize> {
    v.as_f64()
        .filter(|&f| f >= 0. && f.fract() == 0. && f < usize::MAX as f64)
        .map(|f| f as usize)
        .ok_or_else(|| ShimError::value(format!("{param} expects a non-negative integer")))
}

/// The exception Blender raises for an operator's error report.
pub(super) fn report_error(message: &str) -> ShimError {
    use ba_core::dom::{BA_ERR_BLENDER, RNA_ERROR};
    ShimError::new(BA_ERR_BLENDER, RNA_ERROR, format!("Error: {message}"))
}

pub(super) fn validate_macro_args(keys: &[&str], properties: &Map<String, Value>) -> Rna<()> {
    if let Some(key) = properties.keys().find(|key| !keys.contains(&key.as_str())) {
        return Err(ShimError::rna_type(format!("Converting py args to operator properties:: keyword \"{key}\" unrecognized")));
    }
    Ok(())
}

fn bisect(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets) -> Rna<&'static str> {
    let cursor=Vec3::from_array(e.value(t.scene(e)?)?.floats::<3>("cursor.location"));
    let mut point=json_vec(k.get("plane_co"),cursor.as_dvec3())?;
    let mut normal=json_vec(k.get("plane_no"),view::view_up(e,t).as_dvec3())?;
    if t.invoked() && (!k.contains_key("plane_no") || !k.contains_key("plane_co"))
        && let Some(region)=view::region_data(e,t)
    {
        let Some((start,end))=view::mouse(t,false).zip(view::mouse(t,true)) else {
            return Ok(if view::mouse(t,false).is_some() {"RUNNING_MODAL"} else {"CANCELLED"});
        };
        let projection=view::Projection::read(e,t)?;
        let depth=Vec3::from_array(region.floats::<3>("ofs"));
        let a=projection.at_depth(start,depth);
        let b=projection.at_depth(end,depth);
        point=a.as_dvec3();
        normal=projection.ray(start).1.cross(a-b).normalize_or_zero().as_dvec3();
        if boolean(k,"flip",false)? { normal=-normal; }
    }
    if normal==DVec3::ZERO { return Ok("CANCELLED"); }
    let mut op=json!({
        "threshold":super::number(k,"threshold",0.0001,0.,10.)?,
        "clear_inner":boolean(k,"clear_inner",false)?,
        "clear_outer":boolean(k,"clear_outer",false)?,
        "use_fill":boolean(k,"use_fill",false)?,
    });
    let mode=e.mesh_select_mode()?;
    let mut done=false;
    for o in edit_objects(e,t)? {
        let world=object_world_dmat4(e,o)?;
        let origin = world.inverse().transform_point3(point);
        let direction = world.transpose().transform_vector3(normal);
        op["plane_co"]=json!(origin.to_array());
        op["plane_no"]=json!(direction.to_array());
        if let Some(changed) = e.mesh_bisect_plane(o, origin.as_vec3(), direction.as_vec3(), &op, mode)? {
            done |= changed;
            continue;
        }
        done|=edit_selected_region(e,o,|_,mut mesh,state| {
            if state.domain_ids(1).next().is_none() {return Ok(None);}
            let after=mesh.bisect_edit(&op,&state,mode).map_err(mesh_error)?;
            Ok(Some((mesh,after)))
        })?;
    }
    Ok(if done {"FINISHED"} else {"CANCELLED"})
}

fn edge_pick(e:&NativeEngine,t:&Targets,k:&Map<String,Value>) -> Rna<Option<(Handle,usize)>> {
    let nested=k.get("MESH_OT_loopcut").and_then(Value::as_object).unwrap_or(k);
    let layer=e.view_layer()?;
    let local_view=t.area_space(e).filter(|&(ty,_)| ty==1)
        .and_then(|(_,h)| e.value(h).ok()).map_or(0,|v|v.int("local_view_uid"));
    let local=if local_view!=0 {
        Some(e.value(layer)?.list("object_bases").filter(|b|b.int("local_view_bits")&local_view!=0)
            .map(|b|b.ptr("object")).collect::<std::collections::HashSet<_>>())
    } else {None};
    let objects=e.collection_items(layer,"objects")?.into_iter().filter(|&o| {
        local.as_ref().is_none_or(|set|set.contains(&o.old()))
            && e.value(o).is_ok_and(|v|v.int("mode")&1!=0 && v.int("type")==1)
    });
    let redo=nested.contains_key("object_index") && nested.contains_key("edge_index");
    if t.invoked() && !redo && let Some(mouse)=view::mouse(t,false) {
        let projection=view::Projection::read(e,t)?;
        let mut best=None;
        let mut limit=50.0f32.powi(2);
        for object in objects {
            let mesh=e.mesh_read_columns(object)?;
            let cage=e.object_edit_cage_positions(object,&mesh)?;
            let xyz=cage.as_deref().unwrap_or(&mesh.positions);
            let world=object_world_dmat4(e,object)?.as_mat4();
            let hidden=e.mesh_edit_selection(object)?;
            for (i,&[a,b]) in mesh.edges.iter().enumerate() {
                if hidden.hidden[1][i]!=0 {continue;}
                let [a,b]=[a,b].map(|v| projection.screen(world.transform_point3(Vec3::from_array(xyz[v as usize]))));
                let d=b-a;
                let t=if d.length_squared()>0. { ((mouse-a).dot(d)/d.length_squared()).clamp(0.,1.) } else {0.};
                let score=mouse.distance_squared(a+t*d);
                if score<limit {limit=score;best=Some((object,i));}
            }
        }
        return Ok(best);
    }
    let nonnegative=|key| nested.get(key).or_else(||k.get(key)).filter(|v|v.as_f64()!=Some(-1.))
        .map(|v|index(v,key)).transpose();
    let Some((base,edge))=nonnegative("object_index")?.zip(nonnegative("edge_index")?) else {return Ok(None);};
    let Some(object)=objects.into_iter().nth(base) else {return Ok(None);};
    Ok((edge<e.mesh_collection_len(object,"edges")?).then_some((object,edge)))
}

pub(super) fn loop_delimit<'a>(k:&'a Map<String,Value>,key:&str,default:&[&'a str],values:&[&str]) -> Rna<Vec<&'a str>> {
    let Some(value)=k.get(key) else {return Ok(default.to_vec());};
    value.as_array().ok_or_else(||ShimError::expected_enum_flag_set("mesh loop selection",key,value))?
        .iter().map(|v| {
            let s=v.as_str().ok_or_else(||ShimError::rna_type("expected enum flag string"))?;
            if values.contains(&s) {Ok(s)} else {Err(ShimError::invalid_enum_flag(s,values.iter().copied()))}
        }).collect()
}

pub(super) const EDGE_LOOP:&[&str]=&["SEAM","SHARP","NGONS","INNER_CORNERS","OUTER_CORNERS"];
const EDGE_RING:&[&str]=&["SEAM","SHARP","MATERIAL","NGONS"];
const FACE_LOOP:&[&str]=&["SEAM","SHARP","MATERIAL"];

/// How a loop or ring pick changes the selection it lands in.
#[derive(Clone,Copy)]
struct LoopPick {
    single:bool,
    faces:bool,
    mode:u8,
    extend:bool,
    deselect:bool,
    toggle:bool,
    /// The picked vertex and face, which join the history.
    vertex:Option<usize>,
    face:Option<usize>,
}

/// Flag the walked `members` in `state`. `full` is the walk without delimiters, taken
/// when the delimited one would change nothing.
fn flag_loop(state:&mut EditSelection,mesh:&Mesh,seed:usize,mut members:Vec<usize>,full:Option<Vec<usize>>,pick:LoopPick) {
    let LoopPick {single,faces,mode,extend,deselect,toggle,vertex,face}=pick;
    let select=extend || !deselect && (!toggle || state.flags[1][seed]==0);
    let domain=if faces {2}else{1};
    if let Some(full)=full && members.iter().all(|&i|(state.flags[domain][i]!=0)==select)
        && full.iter().any(|&i|(state.flags[domain][i]!=0)!=select)
    {
        members=full;
    }
    if single && !extend && !deselect && !toggle {state.flags.iter_mut().for_each(|a|a.fill(0));}
    for i in members {state.flags[domain][i]=i32::from(select);}
    state.reconcile(mesh,if faces {4}else{2});
    // Vertex mode flushes from the verts, which takes the edges between picked loops too.
    if !faces && mode&1!=0 {
        if !select {
            let cleared:Vec<usize>=state.flags[1].iter().zip(&mesh.edges).filter(|&(&on,_)|on==0)
                .flat_map(|(_,&e)|e).collect();
            let kept:std::collections::HashSet<usize>=state.flags[1].iter().zip(&mesh.edges).filter(|&(&on,_)|on!=0)
                .flat_map(|(_,&e)|e).collect();
            for v in cleared {if !kept.contains(&v) {state.flags[0][v]=0;}}
        }
        state.reconcile(mesh,mode);
    }
    if single && select {
        for (d,i) in [(0,vertex),(2,face)] {
            if let Some(i)=i && state.flags[d].get(i).is_some_and(|&v|v!=0) {
                if d==2 {state.active_face=Some(i);}
                state.history.retain(|pair|*pair!=[d,i]);
                state.history.push([d,i]);
                break;
            }
        }
    }
    state.validate_history();
}

fn select_loops(e:&mut NativeEngine,name:&str,k:&Map<String,Value>,t:&Targets) -> Rna<&'static str> {
    let single=matches!(name,"loop_select"|"edgering_select");
    let ring=matches!(name,"edgering_select"|"select_edge_ring_multi") || boolean(k,"ring",false)?;
    let mode=e.mesh_select_mode()?;
    let faces=single && mode&4!=0;
    let delimit=if !single && name=="loop_multi_select" {Vec::new()}
        else if faces {loop_delimit(k,"delimit_face_loop",&[],FACE_LOOP)?}
        else if ring {loop_delimit(k,"delimit_edge_ring",&["NGONS"],EDGE_RING)?}
        else {loop_delimit(k,"delimit_edge_loop",&["OUTER_CORNERS","NGONS"],EDGE_LOOP)?};
    let target=if single {
        let Some(target)=edge_pick(e,t,k)? else {return Ok("CANCELLED");};
        let mut hidden=[0];
        e.mesh_int_row(target.0,"edges","hide",target.1,&mut hidden)?;
        if hidden[0]!=0 {return Ok("CANCELLED");}
        Some(target)
    } else {None};
    let extend=boolean(k,"extend",false)?;
    let deselect=boolean(k,"deselect",false)?;
    let toggle=boolean(k,"toggle",false)?;
    let clear=single && !extend && !deselect && !toggle;
    let picked_index=|key:&str|k.get(key).and_then(Value::as_u64).and_then(|n|usize::try_from(n).ok());
    let [vertex,face]=["vert_index","face_index"].map(picked_index);
    let pick=LoopPick {single,faces,mode,extend,deselect,toggle,vertex,face};
    let objects=if let Some((target,_))=target {
        let mut all=if clear {edit_objects(e,t)?}else{Vec::new()};
        if !all.contains(&target) {all.push(target);}
        all
    } else {edit_objects(e,t)?};
    for object in objects {
        if target.is_some_and(|(picked,_)|picked!=object) {
            if let Some(mut patch)=e.mesh_patch(object,[&[],&[],&[]])? {
                let (_,mut state)=patch.take_input();
                state.flags.iter_mut().for_each(|a|a.fill(0));
                state.validate_history();
                e.mesh_patch_select(patch,state)?;
            } else {
                let mut state=e.mesh_edit_selection(object)?;
                state.flags.iter_mut().for_each(|a|a.fill(0));
                state.validate_history();
                e.mesh_write_edit_selection(object,&state)?;
            }
            continue;
        }
        let seeds:Vec<_>=if let Some((_,seed))=target {vec![seed]}
            else if name=="loop_multi_select" && let Some(i)=k.get("edge_index") {
                let i=index(i,"edge_index")?;
                if i>=e.mesh_collection_len(object,"edges")? {return Ok("CANCELLED");}
                vec![i]
            } else {e.mesh_selected_rows(object,"edges",true)?};
        if seeds.is_empty() {continue;}
        let unbounded=single && !faces && !delimit.is_empty();
        if let Some(members)=e.mesh_loop_members(object,&seeds,ring,faces,&delimit)? {
            let full=if unbounded {e.mesh_loop_members(object,&seeds,ring,false,&[])?}else{None};
            let mut edges=seeds.clone();
            edges.extend(full.iter().flatten().copied());
            let mut face_rows=Vec::new();
            if faces {face_rows.extend_from_slice(&members);} else {edges.extend_from_slice(&members);}
            let vertex=match vertex {
                Some(v) if v<e.mesh_collection_len(object,"vertices")? => Some(v),
                _ => None,
            };
            let face=match face {
                Some(f) if f<e.mesh_collection_len(object,"polygons")? => Some(f),
                _ => None,
            };
            face_rows.extend(face);
            if let Some(mut patch)=e.mesh_patch(object,[vertex.as_slice(),&edges,&face_rows])? {
                let (mesh,mut state)=patch.take_input();
                let domain=if faces {2}else{1};
                let local=|rows:Vec<usize>|rows.into_iter().filter_map(|row|patch.local(domain,row)).collect::<Vec<_>>();
                let pick=LoopPick {
                    vertex:vertex.and_then(|v|patch.local(0,v)),
                    face:face.and_then(|f|patch.local(2,f)),
                    ..pick
                };
                let (members,full)=(local(members),full.map(local));
                if let Some(seed)=patch.local(1,seeds[0]) {
                    flag_loop(&mut state,&mesh,seed,members,full,pick);
                }
                e.mesh_patch_select(patch,state)?;
                continue;
            }
        }
        let mut state=e.mesh_edit_selection(object)?;
        let mesh=e.bmesh_read(object)?;
        let members=state.loop_members(&mesh,&seeds,ring,faces,&delimit);
        let full=unbounded.then(||state.loop_members(&mesh,&seeds,ring,false,&[]));
        flag_loop(&mut state,&mesh,seeds[0],members,full,pick);
        e.mesh_write_edit_selection(object,&state)?;
    }
    Ok("FINISHED")
}

/// Run one kernel over `mesh`, the whole cage or a neighbourhood of it, with Blender's
/// selection, history and active-face rules. `None` when it has nothing to work on.
#[allow(clippy::too_many_arguments)]
fn apply_kernel(
    e:&NativeEngine,o:Handle,name:&str,props:&Map<String,Value>,mode:u8,
    mut mesh:Mesh,mut state:EditSelection,warnings:&mut Vec<String>,
) -> Rna<Option<(Mesh,EditSelection)>> {
    let ids=[0,1,2].map(|d|state.domain_ids(d).collect());
    let Some(op) = edit_kernel_with_ids(e,o,name,props,ids,&state.history,warnings)? else {
        return Ok(None);
    };
    let verts = mesh.positions.len();
    let faces = mesh.faces.len();
    let winding_only = matches!(op["op"].as_str(), Some("recalc_normals" | "flip_normals"));
    if op["op"] == "subdivide" {
        // Subdivision propagates vertex flags and derives the
        // other domains after rebuilding the topology.
        state.attach_domains(&mut mesh, 1);
    } else if !winding_only {
        state.attach(&mut mesh);
    }
    let preserve_active = matches!(
        op["op"].as_str(),
        Some(
            "dissolve_degenerate"
                | "dissolve_edges"
                | "dissolve_faces"
                | "dissolve_limited"
                | "dissolve_verts"
                | "extrude"
                | "inset"
                | "merge_by_distance"
                | "subdivide"
                | "triangulate"
        )
    );
    let marker = preserve_active
        .then_some(state.active_face)
        .flatten()
        .map(|active| {
            use ba_core::bmesh::attrs::{AttrElem, DomainAttr};
            let index = mesh.attrs.face_attrs.len();
            let mut values = vec![AttrElem::Bool(false); faces];
            values[active] = AttrElem::Bool(true);
            // Internal provenance; removed from the evaluated cage before writing.
            mesh.attrs.face_attrs.push(DomainAttr {
                name: String::new(),
                data_type: 0,
                values,
            });
            index
        });
    let history = state.capture_history(&mesh, marker.is_none());
    let mut output = mesh.apply_owned(std::slice::from_ref(&op)).map_err(mesh_error)?;
    // Blender cancels a fill that adds no face.
    if op["op"] == "triangle_fill" && output.faces.len() == faces {
        return Ok(None);
    }
    let active = marker.map(|index| output.attrs.face_attrs.remove(index).values);
    let mut after = if winding_only { std::mem::take(&mut state) } else { EditSelection::from_mesh(&output) };
    if op["op"] == "loop_cut" {
        after.flags.iter_mut().for_each(|a| a.fill(0));
        for v in &mut after.flags[0][verts..] {
            *v = 1;
        }
        after.reconcile(&output, 1);
    } else if op["op"] == "delete" {
        after.flags.iter_mut().for_each(|flags|flags.fill(0));
    } else if op["op"] == "inset" {
        after.flags[2][..faces].copy_from_slice(&state.flags[2]);
        let select_rim=boolean(props,"use_select_inset",false)?;
        if select_rim {after.flags[2][..faces].fill(0);}
        after.flags[2][faces..].fill(i32::from(select_rim));
        after.reconcile(&output, 4);
    } else if op["op"] == "dissolve_limited" {
        // Blender only adds the joined faces to what stays selected.
        let mut walls=std::collections::HashSet::new();
        let [verts_on,edges_on,faces_on]=&mut after.flags;
        for (face,_) in output.faces.iter().zip(faces_on.iter()).filter(|&(_,&on)|on!=0) {
            for (a,b) in face.pairs() {
                verts_on[a.vertex]=1;
                walls.insert([a.vertex.min(b.vertex),a.vertex.max(b.vertex)]);
            }
        }
        for (flag,&[a,b]) in edges_on.iter_mut().zip(&output.edges) {
            if walls.contains(&[a.min(b),a.max(b)]) {*flag=1;}
        }
        after.validate_history();
    } else if matches!(op["op"].as_str(), Some("dissolve_edges" | "dissolve_verts")) {
        after.flush_up(&output, mode);
    } else if op["op"] == "subdivide" {
        for v in &mut after.flags[0][verts..] {
            *v = 1;
        }
        after.reconcile_rebuilt_vertices(&output);
    } else if op["op"] == "bevel" {
        // The kernel selects the new faces; Blender flushes again only without face mode.
        if mode&4!=0 {after.validate_history();}
        else if mode&1!=0 {after.reconcile_rebuilt_vertices(&output);}
        else {after.reconcile(&output, mode);}
    } else if op["op"] == "solidify" {
        let copies = state.domain_ids(2).count();
        after.flags[2].fill(0);
        after.flags[2][faces..faces + copies].fill(1);
        after.reconcile(&output, 4);
    } else if op["op"] == "extrude" && op["selection"].get("verts").is_some() {
        // Blender deselects the source vertices, flushes, then selects the new ones.
        after.flags[0].fill(0);
        for d in [1,2] {after.flags[d][..state.flags[d].len()].copy_from_slice(&state.flags[d]);}
        after.flush_up(&output, mode);
        after.flags[0][verts..].fill(1);
    } else if op["op"] == "extrude" {
        if op["selection"].get("faces").is_some() {
            after.reconcile(&output, 4);
        } else {
            after.flags.iter_mut().for_each(|a| a.fill(0));
            for v in &mut after.flags[0][verts..] {
                *v = 1;
            }
            after.reconcile(&output, 1);
        }
    } else if mode == 1 && (winding_only || op["op"] == "merge_by_distance" || op["op"] == "triangulate") {
        after.reconcile_rebuilt_vertices(&output);
    } else {
        after.reconcile(&output, mode);
    }
    after.remap_captured_history(&output, history);
    if let Some(active) = active {
        use ba_core::bmesh::attrs::AttrElem;
        let mut candidates = active
            .iter()
            .enumerate()
            .filter_map(|(i, &item)| (item == AttrElem::Bool(true)).then_some(i));
        let original = candidates.next();
        after.active_face = if op["op"] == "extrude"
            && op["individual"] == true
            && state.active_face.is_some_and(|i| state.flags[2][i] != 0)
        {
            None
        } else if matches!(op["op"].as_str(), Some("extrude" | "inset"))
            && original.is_some_and(|i| after.flags[2][i] == 0)
        {
            candidates.find(|&i| after.flags[2][i] != 0).or(original)
        } else {
            original
        };
    }
    if op["op"] == "solidify" && output.faces.len() > faces {
        after.active_face = Some(faces);
    }
    Ok(Some((output,after)))
}

/// Operators whose kernel reaches no further than the neighbourhood of the selection.
fn runs_on_neighbourhood(name:&str,k:&Map<String,Value>) -> bool {
    name.starts_with("extrude_") || matches!(name,
        "inset"|"delete"|"subdivide"|"bevel"|"merge"|"quads_convert_to_tris"|"flip_normals"
        |"dissolve_verts"|"dissolve_edges"|"dissolve_faces"|"dissolve_limited"|"dissolve_degenerate"
        |"edge_face_add"|"fill"|"spin"|"solidify")
        || name=="remove_doubles" && k.get("use_unselected")!=Some(&Value::Bool(true))
            && k.get("use_sharp_edge_from_normals")!=Some(&Value::Bool(true))
}

/// Run `edit` on the neighbourhood of the selection, or on the whole mesh when that
/// is not enough, and write what it returns. `edit` returns `None` to leave the mesh.
fn edit_selected_region(
    e:&mut NativeEngine,o:Handle,
    mut edit:impl FnMut(&NativeEngine,Mesh,EditSelection)->Rna<Option<(Mesh,EditSelection)>>,
) -> Rna<bool> {
    if let Some(mut patch)=e.mesh_patch(o,[&[],&[],&[]])? {
        let (mesh,state)=patch.take_input();
        let Some((output,after))=edit(e,mesh,state)? else {
            e.mesh_patch_release(patch);
            return Ok(false);
        };
        if e.mesh_patch_apply(patch,output,after)? {return Ok(true);}
    }
    let (mesh,state)=(e.bmesh_read(o)?,e.mesh_edit_selection(o)?);
    let Some((output,after))=edit(e,mesh,state)? else {return Ok(false);};
    e.mesh_write_edit_geometry(o,output,&after,false)?;
    Ok(true)
}

/// Run a kernel on the neighbourhood of the selection and write only that back.
/// `Some` says whether the mesh changed; `None` that the whole mesh has to be read.
fn edit_neighbourhood(
    e:&mut NativeEngine,o:Handle,name:&str,k:&Map<String,Value>,mode:u8,warnings:&mut Vec<String>,
) -> Rna<Option<bool>> {
    let Some(mut patch)=e.mesh_patch(o,[&[],&[],&[]])? else {return Ok(None);};
    let (mesh,state)=patch.take_input();
    if matches!(name, "quads_convert_to_tris" | "dissolve_edges" | "dissolve_faces"
        | "dissolve_limited" | "dissolve_verts") && mesh.has_packed_custom_normals()
    {
        e.mesh_patch_release(patch);
        return Ok(None);
    }
    if name=="inset"&&state.domain_ids(2).next().is_none() {
        let loose=state.domain_ids(0).next().is_some();
        e.mesh_patch_release(patch);
        if loose {e.mesh_clear_visible_selection(o)?;}
        return Ok(Some(loose));
    }
    if name=="edge_face_add" {
        let (output,after,changed)=edge_face_add(e,o,mode,mesh,&state)?;
        if changed {
            if !e.mesh_patch_apply(patch,output,after)? {return Ok(None);}
        } else if after!=state {
            e.mesh_patch_select(patch,after)?;
        } else {
            e.mesh_patch_release(patch);
        }
        return Ok(Some(changed));
    }
    let mut reported=Vec::new();
    let Some((output,after))=apply_kernel(e,o,name,k,mode,mesh,state,&mut reported)? else {
        e.mesh_patch_release(patch);
        return Ok(Some(false));
    };
    if !e.mesh_patch_apply(patch,output,after)? {return Ok(None);}
    warnings.append(&mut reported);
    Ok(Some(true))
}

pub(super) fn run_edit(
    e: &mut NativeEngine,
    name: &str,
    k: &Map<String, Value>,
    targets: &Targets,
    warnings: &mut Vec<String>,
) -> Rna<&'static str> {
    let transform = [
        ("TRANSFORM_OT_translate","transform.translate"),
        ("TRANSFORM_OT_shrink_fatten","transform.shrink_fatten"),
        ("TRANSFORM_OT_edge_slide","transform.edge_slide"),
    ].into_iter().find_map(|(property, op)| k.get(property).map(|value|(property,op,value)));
    if let Some((property,id,value)) = transform {
        let opts = value.as_object().ok_or_else(||ShimError::rna_type(format!("{property} expects an object")))?;
        let transform = super::transform::OPS.iter().find(|op| op.id == id).unwrap();
        validate_macro_args(transform.keys,opts)?;
        if opts.keys().any(|key| key != "value") {
            let mut topology = k.clone();
            topology.remove(property);
            let status = run_edit(e,name,&topology,targets,warnings)?;
            if status != "FINISHED" { return Ok(status); }
            return (transform.run)(e,opts,targets,warnings);
        }
    }
    if name=="bisect" { return bisect(e,k,targets); }
    if name=="flip_normals" && boolean(k,"only_clnors",false)? {
        return super::mesh_tools::flip_custom_normals(e,targets);
    }
    if name=="symmetrize" {
        let direction=super::choice(k,"direction","NEGATIVE_X",
            &["NEGATIVE_X","NEGATIVE_Y","NEGATIVE_Z","POSITIVE_X","POSITIVE_Y","POSITIVE_Z"])?;
        let threshold=super::number(k,"threshold",0.0001,0.,10.)?;
        let op=json!({"direction":direction,"threshold":threshold});
        let mode=e.mesh_select_mode()?;
        let merge_distance=e.ptr(targets.scene(e)?,"tool_settings")?
            .map(|h|e.value(h).map(|t|if t.int("automerge")&1!=0 {t.float("doublimit")}else{0.}))
            .transpose()?.unwrap_or(0.);
        for object in edit_objects(e,targets)? {
            let state=e.mesh_edit_selection(object)?;
            if state.domain_ids(0).next().is_none() {continue;}
            let mut mesh=e.bmesh_read(object)?;
            state.attach_domains(&mut mesh,0);
            let mut out=mesh.symmetrize_edit(&op,&state,mode).map_err(mesh_error)?;
            if merge_distance>0. {
                out.attach(&mut mesh);
                let visible=out.hidden[0].iter().enumerate().filter_map(|(i,&h)|(h==0).then_some(i as i32)).collect::<Vec<_>>();
                if mesh.weld_connected_keep(Some(&visible),Some(&out.flags[0]),merge_distance).map_err(mesh_error)? {
                    out=EditSelection::from_mesh(&mesh);
                    out.reconcile(&mesh,mode);
                }
            }
            e.mesh_write_edit_geometry(object,mesh,&out,false)?;
            if let Some(data)=e.ptr(object,"data")? {e.image_editor_clear_uv_sync(data);}
        }
        return Ok("FINISHED");
    }
    if name=="bridge_edge_loops" {
        let opts=json!({
            "type":super::choice(k,"type","SINGLE",&["SINGLE","CLOSED","PAIRS"])?,
            "use_merge":boolean(k,"use_merge",false)?,
            "merge_factor":super::number(k,"merge_factor",0.5,0.,1.)?,
            "twist_offset":k.get("twist_offset").cloned().unwrap_or(json!(0)),
            "number_cuts":super::count(k,"number_cuts",0,0,1000)?,
            "interpolation":super::choice(k,"interpolation","PATH",&["LINEAR","PATH","SURFACE"])?,
            "smoothness":super::number(k,"smoothness",1.,0.,1000.)?,
            "profile_shape_factor":super::number(k,"profile_shape_factor",0.,-1000.,1000.)?,
            "profile_shape":super::choice(k,"profile_shape","SMOOTH",&["SMOOTH","SPHERE","ROOT","INVERSE_SQUARE","SHARP","LINEAR"])?,
        });
        let mode=e.mesh_select_mode()?;
        for object in edit_objects(e,targets)? {
            edit_selected_region(e,object,|_,mut mesh,state| {
                if state.domain_ids(0).next().is_none() {return Ok(None);}
                state.attach(&mut mesh);
                let before=mesh.clone();
                if !mesh.bridge_edit(&opts,&state,mode).map_err(mesh_error)? {return Ok(None);}
                let mut after=EditSelection::from_mesh(&mesh);
                after.remap_history(&before,&mesh,&state);
                Ok(Some((mesh,after)))
            })?;
        }
        return Ok("FINISHED");
    }
    if matches!(name,"fill_grid"|"grid_fill") {
        let mut opts=json!({
            "offset":k.get("offset").cloned().unwrap_or(json!(0)),
            "use_interp_simple":boolean(k,"use_interp_simple",false)?,
        });
        if k.contains_key("span") {opts["span"]=json!(super::count(k,"span",1,1,1000)?);}
        for object in edit_objects(e,targets)? {
            let material=(e.value(object)?.int("actcol")-1).max(0) as u32;
            edit_selected_region(e,object,|_,mut mesh,state| {
                if state.domain_ids(1).next().is_none() {return Ok(None);}
                state.attach(&mut mesh);
                if !mesh.grid_fill_edit(&opts,&state,material).map_err(mesh_error)? {return Ok(None);}
                let after=EditSelection::from_mesh(&mesh);
                Ok(Some((mesh,after)))
            })?;
        }
        return Ok("FINISHED");
    }
    if matches!(name,"loop_multi_select"|"select_edge_loop_multi"|"select_edge_ring_multi"|"loop_select"|"edgering_select") {
        return select_loops(e,name,k,targets);
    }
    let loopcut=if matches!(name,"loopcut" | "loopcut_slide") {
        let Some((object,edge))=edge_pick(e,targets,k)? else { return Ok("CANCELLED"); };
        let mut nested=k.get("MESH_OT_loopcut").and_then(Value::as_object).unwrap_or(k).clone();
        nested.insert("edge_index".into(),json!(edge));
        if let Some(slide)=k.get("TRANSFORM_OT_edge_slide") { nested.insert("TRANSFORM_OT_edge_slide".into(),slide.clone()); }
        Some((object,nested))
    } else {None};
    if let Some(value) = k.get("delimit") {
        let items = value.as_array().ok_or_else(|| {
            ShimError::expected_enum_flag_set(&format!("MESH_OT_{name}"), "delimit", value)
        })?;
        for item in items {
            let flag = item
                .as_str()
                .ok_or_else(|| ShimError::rna_type("expected enum flag string"))?;
            if !ba_core::bmesh::MESH_DELIMIT_FLAGS.contains(&flag) {
                return Err(ShimError::invalid_enum_flag(
                    flag,
                    ba_core::bmesh::MESH_DELIMIT_FLAGS,
                ));
            }
        }
    }
    let mut mode = e.mesh_select_mode()?;
    let old_mode = mode;
    if name == "select_mode" {
        let kind = super::choice(k, "type", "VERT", &["VERT", "EDGE", "FACE"])?;
        let bit = match kind {
            "VERT" => 1,
            "EDGE" => 2,
            _ => 4,
        };
        let extend = boolean(k, "use_extend", false)?;
        let next = match super::choice(k,"action","TOGGLE",&["ENABLE","DISABLE","TOGGLE"])? {
            "ENABLE" if mode&bit==0 => mode|bit,
            "DISABLE" if mode&bit!=0 && mode!=bit => mode&!bit,
            "TOGGLE" if mode!=bit => mode^bit,
            _ => return Ok("CANCELLED"),
        };
        mode=if extend {next} else {bit};
        if mode != old_mode {
            e.mesh_set_select_mode(mode)?;
        }
    }
    if name == "select_non_manifold" && mode & 3 == 0 {
        return Err(ShimError::value(
            "select_non_manifold requires vertex or edge selection mode",
        ));
    }
    let mut opts = Value::Object(k.clone());
    if name == "select_linked" && !k.contains_key("delimit") {
        opts["delimit"] = if mode&3==0 {json!(["SEAM"])}else{json!([])};
    }
    let mut done = false;
    let mut boundary_changed = false;
    let objects=if let Some((object,_))=&loopcut {vec![*object]} else {edit_objects(e,targets)?};
    for &o in &objects {
        let mut seam_changes=Vec::new();
        if edit_flag_column(e,o,name,k,&mut seam_changes)?.is_some() {
            if !seam_changes.is_empty() {super::uv::live_unwrap(e,targets,o,&seam_changes,warnings)?;}
            done=true;
            continue;
        }
        if name=="select_all" {
            let action=super::choice(k,"action","TOGGLE",&["SELECT","DESELECT","INVERT","TOGGLE"])?;
            if action=="DESELECT" || action=="SELECT" {
                if action=="DESELECT" {e.mesh_clear_visible_selection(o)?;}
                else {e.mesh_select_all_visible(o)?;}
                done=true;
                continue;
            }
            if action=="INVERT" && e.mesh_invert_edit_selection(o,mode)? {
                done=true;
                continue;
            }
            let mut state=e.mesh_edit_selection(o)?;
            if action=="INVERT" {
                invert_selection(e,o,mode,&mut state)?;
            } else {
                let on=!state.flags.iter().flatten().any(|&v|v!=0);
                for (flags,hidden) in state.flags.iter_mut().zip(&state.hidden) {
                    for (f,&h) in flags.iter_mut().zip(hidden) {
                        if h==0 {*f=i32::from(on);}
                    }
                }
            }
            state.validate_history();
            e.mesh_write_edit_selection(o,&state)?;
            done=true;
            continue;
        }
        if name=="select_linked" && mode&3==0
            && let Some(delimit)=opts["delimit"].as_array()
            && delimit.iter().all(|v|v=="SEAM"||v=="SHARP")
            && e.mesh_linked_face_selection(o,delimit.iter().any(|v|v=="SEAM"),delimit.iter().any(|v|v=="SHARP"))?
        {
            done=true;
            continue;
        }
        // One face of one mesh leaves its flat columns directly.
        if name=="delete" && mode==4 && objects.len()==1
            && k.get("type").and_then(Value::as_str)==Some("ONLY_FACE")
            && e.mesh_delete_selected_face_flat(o)?
        {
            done=true;
            continue;
        }
        // A loop cut reaches along the ring from the picked edge.
        if let Some((_,props))=&loopcut
            && let Some(edge)=props.get("edge_index").and_then(Value::as_u64)
            && let Some(ring)=e.mesh_ring_faces(o,edge as usize)?
            && let Some(mut patch)=e.mesh_patch(o,[&[],&[edge as usize],&ring])?
            && let Some(local)=patch.local(1,edge as usize)
        {
            let mut props=props.clone();
            props.insert("edge_index".into(),json!(local));
            let (mesh,state)=patch.take_input();
            let Some((output,after))=apply_kernel(e,o,name,&props,mode,mesh,state,warnings)? else {
                e.mesh_patch_release(patch);
                continue;
            };
            if e.mesh_patch_apply(patch,output,after)? {
                done=true;
                continue;
            }
        }
        if name == "flip_normals" && e.mesh_flip_winding(o)? {
            done = true;
            continue;
        }
        if runs_on_neighbourhood(name,k)
            && let Some(changed)=edit_neighbourhood(e,o,name,k,mode,warnings)?
        {
            done|=changed;
            continue;
        }
        if name=="edge_face_add" {
            let state=e.mesh_edit_selection(o)?;
            let mesh=e.bmesh_read(o)?;
            let (output,after,changed)=edge_face_add(e,o,mode,mesh,&state)?;
            if changed {
                e.mesh_write_edit_geometry(o,output,&after,false)?;
                done=true;
            } else if after!=state {
                e.mesh_write_edit_selection(o,&after)?;
            }
            continue;
        }
        if name == "normals_make_consistent"
            && e.mesh_recalculate_winding(o, boolean(k, "inside", false)?)?
        {
            done = true;
            continue;
        }
        // These change flags only, next to what is already selected.
        let nearby=matches!(name,"select_mode"|"select_more"|"select_less"|"region_to_loop")
            || name=="hide"&&!boolean(k,"unselected",false)?;
        let mut patch=if nearby {e.mesh_patch(o,[&[],&[],&[]])?} else {None};
        let (mesh,mut state)=match &mut patch {
            Some(patch)=>patch.take_input(),
            None=>{
                let state=e.mesh_edit_selection(o)?;
                if name=="inset"&&state.domain_ids(2).next().is_none() {
                    if state.domain_ids(0).next().is_some() {
                        e.mesh_clear_visible_selection(o)?;
                        done=true;
                    }
                    continue;
                }
                (e.bmesh_read(o)?,state)
            }
        };
        match name {
            "select_mode" => {
                if boolean(k, "use_expand", false)? && !boolean(k, "use_extend", false)? {
                    // From the highest mode that was on to the one picked.
                    state.convert_mode(&mesh, 1 << old_mode.ilog2(), mode);
                }
                state.reconcile(&mesh, mode);
            }
            "select_linked" => state.linked(&mesh, &opts, mode).map_err(mesh_error)?,
            "select_more" | "select_less" => {
                let face_step = boolean(k, "use_face_step", true)?;
                state.step_region(&mesh, mode, face_step, name == "select_more");
            }
            "select_loose" => state.select_loose(&mesh, mode, boolean(k, "extend", false)?),
            "select_face_by_sides" => {
                let number = super::count(k, "number", 4, 3, i32::MAX as u32)?;
                let comparison = super::choice(k, "type", "EQUAL", &["LESS", "EQUAL", "GREATER", "NOTEQUAL"])?;
                let extend = boolean(k, "extend", true)?;
                state.select_face_sides(&mesh, mode, extend, |sides| match comparison {
                    "LESS" => sides < number,
                    "GREATER" => sides > number,
                    "NOTEQUAL" => sides != number,
                    _ => sides == number,
                });
            }
            "region_to_loop" => boundary_changed |= state.region_boundary(&mesh),
            "hide" => {
                if !state.hide_region(&mesh, mode, boolean(k, "unselected", false)?) {
                    if let Some(patch)=patch {e.mesh_patch_release(patch);}
                    continue;
                }
            }
            "reveal" => state.reveal_region(&mesh, mode, boolean(k, "select", true)?),
            "select_non_manifold" => {
                state.non_manifold(&mesh, &opts);
                state.reconcile(&mesh, mode);
            }
            "select_next_item" | "select_prev_item" => {
                if !state.step_history(&mesh, name == "select_next_item", mode) {
                    continue;
                }
            }
            _ => {
                let props=loopcut.as_ref().map_or(k,|(_,props)|props);
                let Some((output,after))=apply_kernel(e,o,name,props,mode,mesh,state,warnings)? else {
                    continue;
                };
                e.mesh_write_edit_geometry(o, output, &after, false)?;
                done = true;
                continue;
            }
        }
        match patch {
            Some(patch)=>e.mesh_patch_select(patch,state)?,
            None=>e.mesh_write_edit_selection(o, &state)?,
        }
        done = true;
    }
    if boundary_changed && mode & 4 != 0 {
        let next_mode = mode & !4;
        e.mesh_set_select_mode(if next_mode == 0 { 2 } else { next_mode })?;
    }
    let completes_without_faces=matches!(name,
        "bevel" | "dissolve_faces" | "dissolve_edges" | "dissolve_verts" | "dissolve_limited" | "extrude_faces_indiv" | "extrude_faces_move" |
        "flip_normals" | "normals_make_consistent" | "poke" | "quads_convert_to_tris" |
        "solidify" | "subdivide" | "select_next_item" | "select_prev_item");
    Ok(if done||completes_without_faces { "FINISHED" } else { "CANCELLED" })
}

/// `EDBM_select_swap` and the flush after it, on the flat topology columns: invert
/// the elements of the lowest select mode and derive the others from them.
fn invert_selection(e:&NativeEngine,o:Handle,mode:u8,state:&mut EditSelection) -> Rna<()> {
    let edges=e.foreach_get_ints(o,"edges","vertices",2)?;
    let corner_edges=e.foreach_get_ints(o,"loops","edge_index",1)?;
    let starts=e.foreach_get_ints(o,"polygons","loop_start",1)?;
    let face_edges=|f:usize| {
        let end=starts.get(f+1).map_or(corner_edges.len(),|&s|s as usize);
        &corner_edges[starts[f] as usize..end]
    };
    let [verts,edge_flags,faces]=&mut state.flags;
    let [hidden_verts,hidden_edges,hidden_faces]=&state.hidden;
    let domain=if mode&1!=0 {0}else if mode&2!=0 {1}else{2};
    let (flags,hidden)=match domain {0=>(&mut *verts,hidden_verts),1=>(&mut *edge_flags,hidden_edges),_=>(&mut *faces,hidden_faces)};
    for (flag,&hide) in flags.iter_mut().zip(hidden) {
        if hide==0 {*flag=i32::from(*flag==0);}
    }
    if domain==0 {
        for ((flag,ends),&hide) in edge_flags.iter_mut().zip(edges.chunks_exact(2)).zip(hidden_edges) {
            if hide==0 {*flag=i32::from(ends.iter().all(|&v|verts[v as usize]!=0));}
        }
    } else {
        // Elements nothing else is made of keep their own flag.
        let mut selected_verts=vec![0u8;verts.len()];
        if domain==2 {
            let mut used=vec![0u8;edge_flags.len()];
            for (f,&on) in faces.iter().enumerate() {
                for &edge in face_edges(f) {used[edge as usize]|=if on!=0 {3}else{1};}
            }
            for (flag,&used) in edge_flags.iter_mut().zip(&used) {
                if used!=0 {*flag=i32::from(used&2!=0);}
            }
        }
        for (&flag,ends) in edge_flags.iter().zip(edges.chunks_exact(2)) {
            for &v in ends {selected_verts[v as usize]|=if flag!=0 {3}else{1};}
        }
        for ((flag,&used),&hide) in verts.iter_mut().zip(&selected_verts).zip(hidden_verts) {
            if used!=0 {*flag=i32::from(used&2!=0&&hide==0);}
        }
    }
    if mode&3!=0 {
        for (f,(flag,&hide)) in faces.iter_mut().zip(hidden_faces).enumerate() {
            if hide==0 {*flag=i32::from(face_edges(f).iter().all(|&edge|edge_flags[edge as usize]!=0));}
        }
    }
    state.validate_history();
    Ok(())
}

fn edit_flag_column(e:&mut NativeEngine,o:Handle,name:&str,k:&Map<String,Value>,seam_changes:&mut Vec<usize>) -> Rna<Option<bool>> {
    let (collection,field,skip_hidden)=match name {
        "faces_shade_smooth"|"faces_shade_flat"=>("polygons","use_smooth",false),
        "mark_freestyle_edge"=>("edges","use_freestyle_mark",true),
        "mark_freestyle_face"=>("polygons","use_freestyle_mark",true),
        "mark_seam"=>("edges","use_seam",true),
        "mark_sharp"=>("edges","use_edge_sharp",false),
        _=>return Ok(None),
    };
    let verts=name=="mark_sharp"&&boolean(k,"use_verts",false)?;
    let on=i32::from(match name {
        "faces_shade_smooth"=>true,
        "faces_shade_flat"=>false,
        _=>!boolean(k,"clear",false)?,
    });
    if field == "use_smooth" && e.mesh_set_full_selection_shading(o, on != 0)? {
        return Ok(Some(true));
    }
    let ids=if verts {
        let selected=e.foreach_get_ints(o,"vertices","select",1)?;
        if !selected.iter().any(|&v|v!=0) {return Ok(Some(false));}
        let edges=e.foreach_get_ints(o,"edges","vertices",2)?;
        edges.chunks_exact(2).enumerate().filter_map(|(i,edge)| {
            edge.iter().any(|&v|selected[v as usize]!=0).then_some(i)
        }).collect()
    }else{
        e.mesh_selected_rows(o,collection,skip_hidden)?
    };
    if name=="mark_seam"&&!ids.is_empty() {
        seam_changes.extend(e.mesh_int_rows_unlike(o,collection,field,&ids,on)?);
    }
    if matches!(name,"mark_freestyle_edge"|"mark_freestyle_face") {
        // Blender adds no layer to a mesh with nothing selected.
        if ids.is_empty() {return Ok(Some(false));}
        let (domain,attribute)=if name=="mark_freestyle_face" {
            (ba_core::dom::MeshAttributeDomain::Face,"freestyle_face")
        }else{
            (ba_core::dom::MeshAttributeDomain::Edge,"freestyle_edge")
        };
        if !e.mesh_attributes(o)?.iter().any(|a|a.name==attribute) {
            let count=e.mesh_attribute_domain_count(o,domain)?;
            let mut values=vec![0;count];
            if on!=0 {for i in ids {values[i]=1;}}
            e.mesh_attribute_set(o,attribute,domain,ba_core::dom::MeshAttributeType::Bool,
                ba_core::dom::MeshAttributeValues::Ints(&values))?;
            return Ok(Some(true));
        }
    }
    e.mesh_set_flag_rows(o,collection,field,&ids,on!=0).map(Some)
}

/// Blender's Make Edge/Face on one mesh; the flag says whether geometry changed.
fn edge_face_add(
    e:&NativeEngine,o:Handle,mode:u8,mut mesh:Mesh,state:&EditSelection,
) -> Rna<(Mesh,EditSelection,bool)> {
    let material=(e.value(o)?.int("actcol")-1).max(0) as i32;
    let (after,changed)=mesh.edge_face_add(state,mode,material).map_err(mesh_error)?;
    Ok((mesh,after,changed))
}

fn mesh_error(error: anyhow::Error) -> ShimError {
    ShimError::value(format!("{error:#}"))
}

pub(super) fn json_vec(v: Option<&Value>, default: DVec3) -> Rna<DVec3> {
    v.map_or(Ok(default), |v| {
        serde_json::from_value::<[f64; 3]>(v.clone())
            .ok()
            .map(DVec3::from_array)
            .filter(|v| v.is_finite() && v.as_vec3().is_finite())
            .ok_or_else(|| ShimError::value("expected three finite coordinates"))
    })
}

fn edit_kernel_with_ids(
    e: &NativeEngine, o: Handle, name: &str, k: &Map<String, Value>,
    [v, edges, f]: [Vec<usize>; 3], history: &[[usize; 2]], warnings: &mut Vec<String>,
) -> Rna<Option<Value>> {
    let mut domain = "faces";
    let mut op = Value::Object(k.clone());
    if matches!(name, "dissolve_edges" | "dissolve_faces" | "dissolve_limited" | "dissolve_verts") {
        op["edit_dissolve"] = true.into();
    }
    let kernel = match name {
        "delete" => {
            let t = super::choice(
                k,
                "type",
                "VERT",
                &[
                    "VERT",
                    "EDGE",
                    "FACE",
                    "EDGE_FACE",
                    "ONLY_FACE",
                ],
            )?;
            domain = match t {
                "VERT" => "verts",
                "EDGE" | "EDGE_FACE" => "edges",
                _ => "faces",
            };
            "delete"
        }
        "dissolve_verts" => {
            domain = "verts";
            for key in ["use_face_split","use_boundary_tear"] {op[key]=json!(boolean(k,key,false)?);}
            name
        }
        "dissolve_edges" => {
            domain = "edges";
            op["use_verts"]=json!(boolean(k,"use_verts",true)?);
            op["use_face_split"]=json!(boolean(k,"use_face_split",false)?);
            op["use_preserve_quads"]=json!(boolean(k,"use_preserve_quads",true)?);
            op["angle_threshold"]=json!(super::number(k,"angle_threshold",std::f64::consts::PI,0.,std::f64::consts::PI)?);
            name
        }
        "dissolve_faces" => {
            op["use_verts"]=json!(boolean(k,"use_verts",false)?);
            op["select_region"]=json!(true);
            name
        }
        "dissolve_limited" => {
            domain = "verts";
            op["edit_mode"] = json!(e.mesh_select_mode()?);
            if !k.contains_key("delimit") {
                op["delimit"] = json!(["NORMAL"]);
            }
            name
        }
        "dissolve_degenerate" | "remove_doubles" => {
            domain = "verts";
            op["distance"] = k.get("threshold").cloned().unwrap_or(json!(0.0001));
            if name == "remove_doubles" {
                // Only custom normals can turn into sharp edges.
                op["sharp_from_normals"] = json!(boolean(k, "use_sharp_edge_from_normals", false)?);
                op["use_unselected"] = json!(boolean(k, "use_unselected", false)?);
                op["use_centroid"] = json!(boolean(k, "use_centroid", true)?);
                "merge_by_distance"
            } else {
                name
            }
        }
        "merge" => {
            domain = "verts";
            let kind = super::choice(
                k,
                "type",
                "CENTER",
                &["CENTER", "CURSOR", "FIRST", "LAST", "COLLAPSE"],
            )?;
            let uvs = boolean(k, "uvs", false)?;
            if kind == "COLLAPSE" {
                op["edges"] = json!(edges);
            }
            op["uvs"] = json!(uvs);
            if matches!(kind, "FIRST" | "LAST") {
                // Blender lists these only when that end of the selection history is a vert.
                let vert = |pair: Option<&[usize; 2]>| pair.filter(|p| p[0] == 0 && v.contains(&p[1])).map(|p| p[1]);
                let [first, last] = [vert(history.first()), vert(history.last())];
                let Some(i) = (if kind == "FIRST" { first } else { last }) else {
                    let mut items = vec!["'CENTER'", "'CURSOR'", "'COLLAPSE'"];
                    if first.is_some() {items.push("'FIRST'");}
                    if last.is_some() {items.push("'LAST'");}
                    return Err(ShimError::value(format!(
                        "Converting py args to operator properties: enum \"{kind}\" not found in ({})", items.join(", "))));
                };
                op["target"] = json!(i);
            } else if kind == "CURSOR" {
                let cursor = e.value(e.active_scene()?)?;
                let at = object_world_dmat4(e, o)?.inverse().transform_point3(
                    Vec3::from_array(cursor.floats::<3>("cursor.location")).as_dvec3(),
                );
                op["cursor"] = json!(at.to_array());
            }
            name
        }
        "fill" => {
            domain = "edges";
            if edges.is_empty() {
                return Err(ShimError::value("Error: No edges selected"));
            }
            op["use_beauty"] = json!(boolean(k, "use_beauty", true)?);
            "triangle_fill"
        }
        "extrude_region"
        | "extrude_region_move"
        | "extrude_region_shrink_fatten"
        | "extrude_region_repeat_step"
        | "extrude_context"
        | "extrude_context_move"
        | "extrude_faces_move"
        | "extrude_edges_move"
        | "extrude_vertices_move"
        | "extrude_faces_indiv"
        | "extrude_edges_indiv"
        | "extrude_verts_indiv" => {
            let face_only = name.starts_with("extrude_faces");
            let edge_only = name.starts_with("extrude_edges");
            let vert_only = name.starts_with("extrude_vert");
            domain = if vert_only {
                "verts"
            } else if edge_only {
                "edges"
            } else if face_only || !f.is_empty() {
                "faces"
            } else if !edges.is_empty() {
                "edges"
            } else {
                "verts"
            };
            op["use_normal_flip"] = json!(boolean(k, "use_normal_flip", false)?);
            op["use_dissolve_ortho_edges"] = json!(boolean(k, "use_dissolve_ortho_edges", false)?);
            // Blender's `mirror` is a dummy property without effect in exec.
            boolean(k, "mirror", false)?;
            op["individual"] = json!(face_only);
            if matches!(name, "extrude_region_shrink_fatten" | "extrude_region_repeat_step") {
                op["blender_side_uv"] = json!(true);
            }
            if let Some(translate) = k.get("TRANSFORM_OT_translate") {
                let opts = translate
                    .as_object()
                    .ok_or_else(|| ShimError::value("TRANSFORM_OT_translate expects an object"))?;
                if let Some(value) = opts.get("value") {
                    let offset = object_world_dmat4(e, o)?
                        .inverse()
                        .transform_vector3(json_vec(Some(value), DVec3::ZERO)?);
                    op["offset"] = json!(offset.to_array());
                }
            }
            if let Some(shrink) = k.get("TRANSFORM_OT_shrink_fatten") {
                let opts = shrink.as_object().ok_or_else(|| {
                    ShimError::value("TRANSFORM_OT_shrink_fatten expects an object")
                })?;
                op["normal_offset"] = json!(super::number(opts,"value",0.,f32::MIN.into(),f32::MAX.into())?);
            }
            for key in [
                "MESH_OT_extrude_region",
                "MESH_OT_extrude_context",
                "MESH_OT_extrude_faces_indiv",
                "MESH_OT_extrude_edges_indiv",
                "MESH_OT_extrude_verts_indiv",
            ] {
                if let Some(value) = k.get(key) {
                    let opts = value.as_object().ok_or_else(||ShimError::rna_type(format!("{key} expects an object")))?;
                    let keys: &[_] = match key {
                        "MESH_OT_extrude_faces_indiv" | "MESH_OT_extrude_verts_indiv" => &["mirror"],
                        "MESH_OT_extrude_edges_indiv" => &["use_normal_flip","mirror"],
                        _ => &["use_normal_flip","use_dissolve_ortho_edges","mirror"],
                    };
                    validate_macro_args(keys,opts)?;
                    for &key in keys {
                        if let Some(value) = opts.get(key) {
                            if !value.is_boolean() {
                                return Err(ShimError::rna_type(format!("{key} expects a boolean")));
                            }
                            if key != "mirror" { op[key] = value.clone(); }
                        }
                    }
                }
            }
            "extrude"
        }
        "inset" => {
            for (key,default) in [("use_boundary",true),("use_even_offset",true),("use_outset",false),
                ("use_relative_offset",false),("use_edge_rail",false),("use_select_inset",false),("use_interpolate",true)]
            {op[key]=json!(boolean(k,key,default)?);}
            op["thickness"]=json!(super::number(k,"thickness",0.,0.,1e12)?);
            op["depth"]=json!(super::number(k,"depth",0.,-1e12,1e12)?);
            op["individual"] = json!(boolean(k, "use_individual", false)?);
            op["edit_inset"]=json!(true);
            name
        }
        "subdivide" => {
            domain = "edges";
            let ngon=boolean(k,"ngon",true)?;
            let corner=super::choice(k,"quadcorner","STRAIGHT_CUT",&["STRAIGHT_CUT","INNERVERT","FAN","PATH"])?;
            op["quadcorner"]=json!(if !ngon&&corner=="STRAIGHT_CUT" {"INNERVERT"}else{corner});
            op["edit_subdivide"]=json!(true);
            op["fractal"]=json!(super::number(k,"fractal",0.,0.,1e6)?/2.5);
            op["fractal_along_normal"]=json!(super::number(k,"fractal_along_normal",0.,0.,1.)?);
            op["cuts"] = k.get("number_cuts").cloned().unwrap_or(json!(1));
            op["ring_only"] = json!(ngon);
            name
        }
        "loopcut" | "loopcut_slide" => {
            let i=index(&k["edge_index"],"edge_index")?;
            let falloff=super::choice(k,"falloff","INVERSE_SQUARE",
                &["SMOOTH","SPHERE","ROOT","SHARP","LINEAR","CONSTANT","INVERSE_SQUARE"])?;
            let slide =
                if let Some(slide) = k.get("TRANSFORM_OT_edge_slide").and_then(Value::as_object) {
                    super::number(slide, "value", 0., -1., 1.)?
                } else {
                    0.
                };
            return Ok(Some(
                json!({"op":"loop_cut","selection":{"edges":[i]},"cuts":super::count(k,"number_cuts",1,1,1_000_000)?,"smoothness":super::number(k,"smoothness",0.,-1e3,1e3)?,"smooth_falloff":falloff,"use_smooth_even":true,"slide":slide}),
            ));
        }
        "bevel" => {
            let affect=super::choice(k,"affect","EDGES",&["VERTICES","EDGES"])?;
            domain=if affect=="VERTICES" {"verts"}else{"edges"};
            let offset_type=super::choice(k,"offset_type","OFFSET",&["OFFSET","WIDTH","DEPTH","PERCENT","ABSOLUTE"])?;
            let offset=if offset_type=="PERCENT" {super::number(k,"offset_pct",0.,0.,100.)?}
                else {super::number(k,"offset",0.,0.,f64::from(f32::MAX))?};
            if offset==0. {return Ok(None);}
            for key in ["mark_seam","mark_sharp","harden_normals"] {op[key]=json!(boolean(k,key,false)?);}
            op["vmesh_method"]=json!(super::choice(k,"vmesh_method","ADJ",&["ADJ","CUTOFF"])?);
            op["profile_type"]=json!(super::choice(k,"profile_type","SUPERELLIPSE",&["SUPERELLIPSE","CUSTOM"])?);
            let slots=e.material_slots(o)?.len() as i64;
            let material=k.get("material").map(|raw|index(raw,"material").map(|i|i as i64))
                .filter(|_|k["material"].as_f64()!=Some(-1.)).transpose()?.unwrap_or(-1).clamp(-1,slots-1);
            op["offset_type"]=json!(offset_type);
            op["offset"]=json!(offset);
            op["material"]=json!(material);
            op["affect"]=json!(affect);
            op["edit_bevel"]=json!(true);
            op["segments"] = k.get("segments").cloned().unwrap_or(json!(1));
            op["clamp_overlap"] = k.get("clamp_overlap").cloned().unwrap_or(json!(false));
            op["loop_slide"] = k.get("loop_slide").cloned().unwrap_or(json!(true));
            name
        }
        "normals_make_consistent" => {
            op["bmesh"] = true.into();
            "recalc_normals"
        }
        "quads_convert_to_tris" => {
            op["edit_triangulate"] = true.into();
            if op["quad_method"] == "FIXED_ALTERNATE" {
                op["quad_method"] = "ALTERNATE".into();
            }
            if op["ngon_method"] == "CLIP" {
                op["ngon_method"] = "EAR_CLIP".into();
            }
            "triangulate"
        }
        "spin" => {
            domain = "verts";
            // The Edit Mode operator negates its angle before calling BMesh spin.
            op["angle"] = json!(-super::number(
                k,
                "angle",
                std::f64::consts::FRAC_PI_2,
                -f64::from(f32::MAX),
                f64::from(f32::MAX),
            )?);
            op["use_duplicate"] = json!(boolean(k, "dupli", false)?);
            op["edit_selection"] = json!(true);
            let world = object_world_dmat4(e, o)?;
            op["space"] = json!(world.transpose().to_cols_array_2d());
            op["center"] = json!(json_vec(k.get("center"), DVec3::ZERO)?.to_array());
            op["axis"] = json!(json_vec(k.get("axis"), DVec3::Z)?.to_array());
            name
        }
        "solidify" => {
            op["thickness"] = k.get("thickness").cloned().unwrap_or(json!(0.01));
            name
        }
        "flip_normals" => name,
        _ => {
            return Err(ShimError::unsupported(format!(
                "edit mesh operator '{name}'"
            )));
        }
    };
    let ids = match domain {
        "verts" => v,
        "edges" => edges,
        _ => f,
    };
    if ids.is_empty() {
        return Ok(None);
    }
    op["op"] = kernel.into();
    op["selection"] = json!({(domain):ids});
    Ok(Some(op))
}

pub(super) fn add_edit_primitive(
    e: &mut NativeEngine,
    t: &Targets,
    shape: crate::primitive_mesh::Shape,
    placement: &Placement,
    calc_uvs: bool,
) -> Rna<&'static str> {
    let target = t
        .active(e)
        .ok_or_else(|| ShimError::missing("active edit mesh"))?;
    let world = object_world_dmat4(e, target)?;
    if world.determinant().abs() < 1e-30 {
        return Err(ShimError::value("edit object matrix is singular"));
    }
    let scale = json_vec(placement.scale.as_ref(), DVec3::ONE)?;
    let placed = if let Some(cursor) = &placement.matrix {
        DMat4::from_cols_array(cursor) * DMat4::from_scale(scale)
    } else {
        let rot = json_vec(placement.rotation.as_ref(), DVec3::ZERO)?;
        DMat4::from_scale_rotation_translation(
            scale,
            DQuat::from_euler(EulerRot::ZYX, rot.z, rot.y, rot.x),
            json_vec(placement.location.as_ref(), DVec3::ZERO)?,
        )
    };
    let matrix = world.inverse() * placed;
    let mut mesh = e.bmesh_read(target)?;
    let starts = [mesh.positions.len(), mesh.edges.len(), mesh.faces.len()];
    let mut uv = shape.uvs.into_iter();
    let positions = shape
        .positions
        .into_iter()
        .map(|p| {
            matrix
                .transform_point3(Vec3::from_array(p).as_dvec3())
                .as_vec3()
        })
        .collect();
    let mut faces = Vec::with_capacity(shape.faces.len());
    for face in shape.faces {
        let mut f = Face::new(face.into_iter().map(|i| i as usize));
        if calc_uvs {
            for c in &mut f.corners {
                c.uv = uv.next().map_or(Vec2::ZERO, Vec2::from_array);
            }
        }
        faces.push(f);
    }
    mesh.append_geometry(Mesh {
        positions,
        edges: shape
            .edges
            .into_iter()
            .map(|[a, b]| [a as usize, b as usize])
            .collect(),
        faces,
        attrs: Default::default(),
    })
    .map_err(mesh_error)?;
    // BMesh initializes new primitive vertices' inactive shape layers to zero
    // coordinates, while the active basis uses the actual generated positions.
    for (v, &p) in mesh.positions.iter().enumerate().skip(starts[0]) {
        mesh.attrs.offset_untransformed_shape_keys(v, -p);
    }
    let mut selection = EditSelection::from_mesh(&mesh);
    for (flags, start) in selection.flags.iter_mut().zip(starts) {
        flags[..start].fill(0);
        flags[start..].fill(1);
    }
    e.mesh_write_edit_geometry(target, mesh, &selection, calc_uvs)?;
    Ok("FINISHED")
}


fn separate(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets)->Rna<&'static str> {
    if t.invoked() {return Ok("INTERFACE");}
    let kind=super::choice(k,"type","SELECTED",&["SELECTED","MATERIAL","LOOSE"])?;
    let edit=edit_poll(e,t,"EDIT")&&t.active(e).is_some_and(|o|e.value(o).is_ok_and(|v|v.int("mode")==1));
    if !edit&&kind=="SELECTED" {return Err(ShimError::invalid("Selection not supported in object mode"));}
    let objects=if edit {edit_objects(e,t)?}else{t.selected(e)?};
    let mut changed=false;
    for object in objects {
        if e.value(object)?.int("type")!=1 {continue;}
        if kind=="SELECTED" {
            changed|=e.mesh_separate_selected(object)?;
            continue;
        }
        let mesh=e.bmesh_read(object)?;
        let active=e.mesh_edit_selection(object)?.active_face;
        changed|=separate_object(e,object,kind,mesh,active)?;
    }
    if kind=="SELECTED" && !changed {
        return Err(ShimError::invalid("Nothing selected"));
    }
    Ok(if changed {"FINISHED"}else{"CANCELLED"})
}

fn separate_material_slots(e:&mut NativeEngine,o:Handle,slot:usize)->Rna<()> {
    let count=e.material_slots(o)?.len();
    if count==0 {return Ok(());}
    if slot>=count {
        e.clear_materials(o)?;
        e.append_empty_material_slot(o)?;
    }else{
        for i in (0..count).rev() {
            if i!=slot {e.remove_material_slot(o,i)?;}
        }
    }
    Ok(())
}

fn separate_object(
    e: &mut NativeEngine,
    o: Handle,
    kind: &str,
    mut mesh: Mesh,
    active: Option<usize>,
) -> Rna<bool> {
    let mut materials=Vec::new();
    let mut groups = Vec::<[Vec<usize>; 3]>::new();
    if kind == "MATERIAL" {
        let mut used = std::collections::BTreeSet::new();
        let mut verts = std::collections::BTreeSet::new();
        let mut slots=std::collections::HashMap::new();
        for (i, f) in mesh.faces.iter().enumerate() {
            let slot=f.material as usize;
            let group=*slots.entry(slot).or_insert_with(||{
                materials.push(slot);
                groups.push(Default::default());
                groups.len()-1
            });
            groups[group][2].push(i);
            for (a, b) in f.pairs() {
                used.insert([a.vertex.min(b.vertex), a.vertex.max(b.vertex)]);
                verts.insert(a.vertex);
            }
        }
        if let Some(loose)=groups.last_mut() {
            loose[1].extend(
                mesh.edges.iter().enumerate().filter_map(|(i, &[a, b])| {
                    (!used.contains(&[a.min(b), a.max(b)])).then_some(i)
                }),
            );
            loose[0].extend((0..mesh.positions.len()).filter(|v| !verts.contains(v)));
        }
    } else {
        groups = mesh.loose_separate_groups();
    }
    if groups.len() < 2 {
        if let Some(&slot)=materials.first() {
            separate_material_slots(e,o,slot)?;
            e.mesh_prune_separate_material(o)?;
        }
        return Ok(false);
    }
    let packed=NativeEngine::mesh_separate_normals_to_vectors(&mut mesh)?;
    let packed=if kind=="LOOSE" {packed}else{None};
    let data = e
        .ptr(o, "data")?
        .ok_or_else(|| ShimError::missing("Object.data"))?;
    let mut parts=groups.into_iter().enumerate();
    let (retained_group,[v,ed,mut f])=if kind=="MATERIAL" {parts.next_back().unwrap()}else{parts.next().unwrap()};
    for (group,[v,ed,f]) in parts {
        let mut part = if kind=="LOOSE" {mesh.extract_geometry_ordered(&v,&ed,&f)}else{mesh.extract_geometry(&v,&ed,&f)};
        NativeEngine::mesh_separate_normals_from_vectors(&mut part)?;
        let mut state = EditSelection::from_mesh(&part);
        state.flags.iter_mut().for_each(|a|a.fill(0));
        let object=e.mesh_write_separated_part(o,data,part,&state)?;
        if let Some(&slot)=materials.get(group) {separate_material_slots(e,object,slot)?;}
        e.mesh_prune_separate_material(object)?;
    }
    f.sort_unstable();
    // Loose islands did not share a corner fan with the retained mesh.
    if kind=="LOOSE" {NativeEngine::mesh_loose_keep_packed_normals(&mut mesh,packed);}
    let mut retained = mesh.retain_geometry(&v, &ed, &f);
    if kind!="LOOSE" {NativeEngine::mesh_separate_normals_from_vectors(&mut retained)?;}
    let mut state = EditSelection::from_mesh(&retained);
    state.flags.iter_mut().for_each(|a|a.fill(0));
    state.active_face = active.and_then(|i| f.binary_search(&i).ok());
    e.mesh_write_edit_geometry(o, retained, &state, false)?;
    if let Some(&slot)=materials.get(retained_group) {separate_material_slots(e,o,slot)?;}
    e.mesh_prune_separate_material(o)?;
    Ok(true)
}

fn convert_objects(
    e: &mut NativeEngine,
    k: &Map<String, Value>,
    targets: &Targets,
    warnings: &mut Vec<String>,
) -> Rna<&'static str> {
    // Replacing geometry on each selected object must not publish a partial
    // scene and re-evaluate all the other objects.
    e.defer_edit_no_flush(|e| convert_geometry(e, k, targets, warnings))
}

fn convert_geometry(
    e: &mut NativeEngine,
    k: &Map<String, Value>,
    targets: &Targets,
    warnings: &mut Vec<String>,
) -> Rna<&'static str> {
    let kind = super::choice(
        k,
        "target",
        "MESH",
        &["MESH", "CURVE", "CURVES", "POINTCLOUD", "GREASEPENCIL"],
    )?;
    let keep = boolean(k, "keep_original", false)?;
    let merge = boolean(k, "merge_customdata", true)?;
    let active = targets.active(e);
    let selected = targets.selected(e)?;
    // Edit Mode data would not survive, so one such object cancels the whole conversion.
    if selected.is_empty() || selected.iter().any(|&o| e.value(o).is_ok_and(|v| v.int("mode") & 1 != 0)) {
        return Ok("CANCELLED");
    }
    // Blender tags the data the object has after conversion. Replacing a mesh
    // with a different type must not skip the other users of the original.
    let mut converted = HashSet::new();
    let mut made = Vec::new();
    let mut new_active = None;
    for o in selected {
        let value = e.value(o)?;
        let ty = value.int("type");
        let source = e.ptr(o, "data")?;
        if !keep && source.is_some_and(|data| converted.contains(&data)) {
            if ty == 1 { remove_modifiers(e, o)?; }
            if !matches!((ty, kind), (1, "MESH") | (2, "CURVE") | (27, "CURVES") | (28, "POINTCLOUD") | (30, "GREASEPENCIL")) {
                e.set_object_selected(o, false)?;
            }
            continue;
        }
        let gp_conversion = match (ty, kind) {
            (30, "MESH" | "CURVES") => Some(e.gp_convert_to(o, kind, warnings)?),
            (1 | 27, "GREASEPENCIL") => {
                let faces = boolean(k, "faces", true)?;
                let thickness = k
                    .get("thickness")
                    .and_then(Value::as_f64)
                    .unwrap_or(5.)
                    .clamp(1., 100.) as f32;
                let offset = k
                    .get("offset")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.01)
                    .max(0.) as f32;
                Some(e.gp_convert_from(o, faces, thickness, offset, warnings)?)
            }
            _ => None,
        };
        if let Some(data) = gp_conversion {
            if !keep { converted.insert(data); }
            let target = if keep { e.object_copy_linked(o)? } else { o };
            if keep { e.set_object_selected(o, false)?; }
            e.object_replace_geometry(target, data)?;
            e.reset_object_slots(target, kind == "GREASEPENCIL")?;
            remove_modifiers(e, target)?;
            if keep { made.push(target); }
            if Some(o) == active { new_active = Some(target); }
            continue;
        }
        // A plain mesh has no curves component, so `CURVES` leaves it alone.
        if kind == "GREASEPENCIL" || kind == "CURVES" || !matches!(ty, 1..=5) {
            continue;
        }
        if matches!((ty, kind), (2 | 3, "CURVE" | "POINTCLOUD") | (4, "POINTCLOUD")) { continue; }
        let Some(mut polygon) = e.object_polygon_mesh_in(o, true, warnings, None)? else {
            let name = e.value(o)?.id_name();
            return Err(ShimError::unsupported(format!("{name}: no evaluated polygon mesh")));
        };
        if merge && kind == "MESH" {
            NativeEngine::merge_polygon_uvs(std::sync::Arc::make_mut(&mut polygon.mesh));
        }
        let mesh = &polygon.mesh;
        let undeformed = ty == 1 && e.modifiers(o)?.into_iter()
            .all(|m| e.value(m).is_ok_and(|v| v.ty() == "ParticleSystemModifierData"));
        let materials = if kind == "CURVE" || matches!(ty, 2 | 3) && mesh.face_count() == 0 {
            Vec::new()
        } else {
            e.object_conversion_materials(o)?
        };
        let target = if keep { e.object_copy_linked(o)? } else { o };
        if keep {
            e.set_object_selected(o, false)?;
            made.push(target);
        }
        if Some(o) == active { new_active = Some(target); }
        let object_name = e.value(target)?.id_name().to_owned();
        match (ty, kind) {
            (1, "MESH") => {
                let mut data = source.ok_or_else(|| ShimError::missing("mesh data"))?;
                if keep {
                    data = e.copy_id(data)?;
                    e.object_replace_geometry(target, data)?;
                }
                e.mesh_assign_polygon_result(data, mesh, &materials)?;
            }
            (_, "MESH") => {
                let data = e.mesh_from_polygon_result(&object_name, mesh, polygon.source_old, &materials)?;
                e.object_replace_geometry(target, data)?;
            }
            (_, "POINTCLOUD") => {
                let authored = undeformed.then_some(o);
                let data = e.pointcloud_from_mesh_points(&object_name, mesh, authored, &materials)?;
                e.object_replace_geometry(target, data)?;
                e.reset_object_slots(target, false)?;
            }
            _ => {
                let Some(data) = e.curve_from_polygon_result(&object_name, mesh)? else {
                    // Without wire or boundary edges the object stays a mesh with its modifiers.
                    if keep && let Some(source) = source {
                        let data = e.copy_id(source)?;
                        e.object_replace_geometry(target, data)?;
                    }
                    if !keep && let Some(source) = source { converted.insert(source); }
                    continue;
                };
                e.object_replace_geometry(target, data)?;
                e.reset_object_slots(target, false)?;
            }
        }
        remove_modifiers(e, target)?;
        if !keep && let Some(data) = e.ptr(target, "data")? { converted.insert(data); }
    }
    if !made.is_empty() {
        for &object in &made { e.set_object_selected(object, true)?; }
        let active = new_active.or(active);
        let mut all = e.selected_objects()?;
        for object in made {
            if !all.contains(&object) { all.push(object); }
        }
        e.select(&all, active)?;
    }
    Ok("FINISHED")
}

fn remove_modifiers(e: &mut NativeEngine, object: Handle) -> Rna<()> {
    for modifier in e.modifiers(object)? {
        e.remove_modifier(object, modifier)?;
    }
    Ok(())
}

pub(super) fn object_world_dmat4(engine: &NativeEngine, handle: Handle) -> Rna<glam::DMat4> {
    let cols = engine.edit_object_world_matrix(handle)?;
    if cols.iter().any(|value| !value.is_finite()) {
        return Err(ShimError::invalid("non-finite object matrix_world"));
    }
    Ok(glam::DMat4::from_cols_array(&cols.map(f64::from)))
}

fn join_objects(engine: &mut NativeEngine, targets: &Targets) -> Rna<&'static str> {
    use ba_core::dom::{MeshAttributeDomain, MeshAttributeType, MeshAttributeValues};
    use std::collections::{HashMap, HashSet};

    let active = targets
        .active(engine)
        .ok_or_else(|| ShimError::invalid("object.join: no active mesh object to join into"))?;
    let active_val = engine.value(active)?;
    if active_val.int("type") != 1 {
        return Err(ShimError::invalid(
            "object.join: active object is not a mesh",
        ));
    }
    let active_mesh_handle = engine
        .ptr(active, "data")?
        .ok_or_else(|| ShimError::invalid("object.join: active object has no mesh data"))?;

    // If selected_objects was explicitly provided in context override, use it;
    // otherwise use the scene's current selected objects (even if only `object` /
    // `active_object` was overridden, matching Blender's temp_override).
    let selected_raw = if targets.explicit_selected {
        targets.selected(engine)?
    } else {
        engine.selected_objects()?
    };

    let mut mesh_objects: Vec<Handle> = Vec::new();
    let mut seen_objs: HashSet<Handle> = HashSet::new();
    // Ensure active is first if it is in the selected set or if selected_objects was overridden
    // without active, matching Blender: active must be selected (or explicit active_object).
    let mut selected_meshes: Vec<Handle> = Vec::new();
    for obj in selected_raw {
        if seen_objs.insert(obj)
            && engine.value(obj).is_ok_and(|v| v.int("type") == 1)
            && engine.ptr(obj, "data")?.is_some()
        {
            selected_meshes.push(obj);
        }
    }
    if selected_meshes.is_empty() {
        return Ok("CANCELLED");
    }
    if !selected_meshes.contains(&active) {
        if targets.override_active.is_some() {
            mesh_objects.push(active);
        } else {
            return Ok("CANCELLED");
        }
    } else {
        mesh_objects.push(active);
    }
    for obj in selected_meshes {
        if obj != active {
            mesh_objects.push(obj);
        }
    }
    // "No mesh data to join": the others contribute no vertex.
    let mut others = false;
    for &obj in &mesh_objects[1..] {
        let mesh = engine.ptr(obj, "data")?.ok_or_else(|| ShimError::invalid("object.join: mesh object without data"))?;
        let mesh = engine.value(mesh)?;
        others |= mesh.int("verts_num").max(mesh.int("totvert")) > 0;
    }
    if !others {
        return Ok("CANCELLED");
    }

    let active_world = object_world_dmat4(engine, active)?;
    let det = active_world.determinant();
    if !det.is_finite() || det.abs() <= 1e-30 {
        return Err(ShimError::value(
            "object.join: active object transform is not invertible",
        ));
    }
    let active_inv = active_world.inverse();

    #[derive(Clone)]
    enum AttrData {
        Floats(Vec<f32>),
        Ints(Vec<i32>),
    }

    struct SourceAttr {
        name: String,
        domain: MeshAttributeDomain,
        ty: MeshAttributeType,
        data: AttrData,
    }

    struct SourceSnapshot {
        rel: glam::DMat4,
        mesh: ba_blend::mesh::Mesh,
        materials: Vec<Option<Handle>>,
        attrs: Vec<SourceAttr>,
        keys: Vec<(String, Handle)>,
    }

    let active_mesh_val = engine.value(active_mesh_handle)?;
    let active_uv_attr = active_mesh_val.string("active_uv_map_attribute").to_owned();
    let default_uv_attr = active_mesh_val
        .string("default_uv_map_attribute")
        .to_owned();
    let active_color_attr = active_mesh_val.string("active_color_attribute").to_owned();
    let default_color_attr = active_mesh_val.string("default_color_attribute").to_owned();

    // Consumed objects which nothing references leave evaluation unchanged.
    let mut rewrite = engine.objects_only_listed_in_scene(&mesh_objects[1..])
        .then(|| engine.begin_mesh_rewrite());

    let mut snapshots: Vec<SourceSnapshot> = Vec::with_capacity(mesh_objects.len());
    for &obj in &mesh_objects {
        let rel = if obj == active { glam::DMat4::IDENTITY }
            else { active_inv * object_world_dmat4(engine, obj)? };
        let mut mesh = engine.mesh_read_columns(obj)?;
        if mesh.vertex_groups.is_empty() {
            mesh.vertex_groups = engine.mesh_vertex_group_names(obj)?;
        }
        let materials = engine.material_slots(obj)?;
        let data = engine.ptr(obj, "data")?.ok_or_else(|| ShimError::missing("mesh data"))?;
        let mut keys = Vec::new();
        if let Some(key) = engine.ptr(data, "shape_keys")? {
            for block in engine.collection_items(key, "key_blocks")? {
                keys.push((engine.value(block)?.string("name").to_owned(), block));
            }
        }
        let uv_names: HashSet<&str> = mesh.uv_maps.iter().map(|layer| layer.name.as_str()).collect();
        let mut attrs = Vec::new();
        let mut has_sharp_edge = false;
        let mut has_sharp_face = false;
        for info in engine.mesh_attributes(obj)? {
            let name = info.name.as_str();
            has_sharp_edge |= name == "sharp_edge";
            has_sharp_face |= name == "sharp_face";
            if name.starts_with(".ba_")
                || matches!(name, "position" | "material_index" | "sharp_face" | "sharp_edge"
                    | ".edge_verts" | ".corner_vert" | ".corner_edge" | "custom_normal" | ".sculpt_face_set")
                || uv_names.contains(name)
            {
                continue;
            }
            let Some(domain) = MeshAttributeDomain::from_name(info.domain) else {
                continue;
            };
            let Some(ty) = MeshAttributeType::from_name(info.data_type) else {
                continue;
            };
            let coll = format!("attributes.{name}");
            let data = match ty {
                MeshAttributeType::Int | MeshAttributeType::Bool | MeshAttributeType::Int8
                | MeshAttributeType::Int16_2D | MeshAttributeType::Int32_2D => {
                    AttrData::Ints(engine.foreach_get_ints(obj, &coll, "value", ty.width())?)
                }
                MeshAttributeType::Float => {
                    AttrData::Floats(engine.foreach_get_floats(obj, &coll, "value", 1)?)
                }
                MeshAttributeType::Float2 => {
                    AttrData::Floats(engine.foreach_get_floats(obj, &coll, "vector", 2)?)
                }
                MeshAttributeType::FloatVector => {
                    AttrData::Floats(engine.foreach_get_floats(obj, &coll, "vector", 3)?)
                }
                MeshAttributeType::Quaternion | MeshAttributeType::Float4x4 => {
                    AttrData::Floats(engine.foreach_get_floats(obj, &coll, "value", ty.width())?)
                }
                MeshAttributeType::FloatColor | MeshAttributeType::ByteColor => {
                    AttrData::Floats(engine.foreach_get_floats(obj, &coll, "color", 4)?)
                }
            };
            attrs.push(SourceAttr {
                name: info.name,
                domain,
                ty,
                data,
            });
        }
        // The editable columns synthesize false flags for missing attributes.
        // Only an authored layer participates in Blender's attribute union.
        if !has_sharp_edge { mesh.sharp_edge.clear(); }
        if !has_sharp_face { mesh.sharp_face.clear(); }
        snapshots.push(SourceSnapshot {
            rel,
            mesh,
            materials,
            attrs,
            keys,
        });
    }

    // Merge materials (preserve active's slots first, deduplicate joined materials).
    let mut merged_materials: Vec<Option<Handle>> = snapshots[0].materials.clone();
    let mut slot_remaps: Vec<Vec<i32>> = Vec::with_capacity(snapshots.len());
    for (idx, snap) in snapshots.iter().enumerate() {
        if idx == 0 {
            slot_remaps.push((0..snap.materials.len() as i32).collect());
            continue;
        }
        let mut remap = Vec::with_capacity(snap.materials.len());
        for &mat_opt in &snap.materials {
            if let Some(existing) = merged_materials.iter().position(|&m| m == mat_opt) {
                remap.push(existing as i32);
            } else {
                let slot = merged_materials.len() as i32;
                merged_materials.push(mat_opt);
                remap.push(slot);
            }
        }
        slot_remaps.push(remap);
    }

    // Geometry rows remain in selection order, including across parallel
    // transform batches. Offsets are independent of the transformed values.
    let vertex_count = snapshots.iter().map(|snap| snap.mesh.positions.len()).sum::<usize>();
    i32::try_from(vertex_count).map_err(|_| ShimError::range("object.join: too many vertices"))?;
    let point = |rel: glam::DMat4, co: [f32; 3]| {
        rel.transform_point3(glam::Vec3::from_array(co).as_dvec3()).as_vec3().to_array()
    };
    let positions = if vertex_count >= 32_768 && snapshots.len() > 1 {
        use rayon::prelude::*;
        snapshots.par_iter().flat_map(|snap| {
            snap.mesh.positions.par_iter().map(|&co| point(snap.rel, co))
        }).collect::<Vec<_>>()
    } else {
        let mut positions = Vec::with_capacity(vertex_count);
        for snap in &snapshots {
            positions.extend(snap.mesh.positions.iter().map(|&co| point(snap.rel, co)));
        }
        positions
    };
    let mut edges: Vec<[i32; 2]> = Vec::new();
    let mut sharp_edge: Vec<bool> = Vec::new();
    let mut corner_verts: Vec<i32> = Vec::new();
    let mut corner_edges: Vec<i32> = Vec::new();
    let mut face_offsets: Vec<i32> = Vec::new();
    let mut material_indices: Vec<i32> = Vec::new();
    let mut sharp_face: Vec<bool> = Vec::new();
    let any_sharp_edge = snapshots.iter().any(|s| !s.mesh.sharp_edge.is_empty());
    let any_sharp_face = snapshots.iter().any(|s| !s.mesh.sharp_face.is_empty());
    let any_materials = !merged_materials.is_empty();

    let mut v_offset = 0i32;
    for (snap_idx, snap) in snapshots.iter().enumerate() {
        let e_offset = i32::try_from(edges.len())
            .map_err(|_| ShimError::range("object.join: too many edges"))?;
        corner_edges.extend(snap.mesh.corner_edges.iter().map(|&edge| edge + e_offset));
        for &[a, b] in &snap.mesh.edges {
            edges.push([a + v_offset, b + v_offset]);
        }
        if any_sharp_edge {
            if snap.mesh.sharp_edge.len() == snap.mesh.edges.len() {
                sharp_edge.extend_from_slice(&snap.mesh.sharp_edge);
            } else {
                sharp_edge.resize(sharp_edge.len() + snap.mesh.edges.len(), false);
            }
        }
        let nfaces = snap.mesh.face_count();
        for face in 0..nfaces {
            if face_offsets.is_empty() {
                face_offsets.push(0);
            }
            let start = snap.mesh.face_offsets[face] as usize;
            let end = snap.mesh.face_offsets[face + 1] as usize;
            for &v in &snap.mesh.corner_verts[start..end] {
                corner_verts.push(v + v_offset);
            }
            face_offsets.push(
                i32::try_from(corner_verts.len())
                    .map_err(|_| ShimError::range("object.join: too many corners"))?,
            );
            if any_materials {
                let raw_mat = snap.mesh.material_indices.get(face).copied().unwrap_or(0);
                let remapped = slot_remaps[snap_idx]
                    .get(raw_mat.max(0) as usize)
                    .copied()
                    .unwrap_or(0);
                material_indices.push(remapped);
            }
            if any_sharp_face {
                sharp_face.push(snap.mesh.sharp_face.get(face).copied().unwrap_or(false));
            }
        }
        v_offset += snap.mesh.positions.len() as i32;
    }

    // Collect union of UV layer names in order (active's first).
    let mut uv_order: Vec<String> = Vec::new();
    let mut uv_seen = HashSet::new();
    for snap in &snapshots {
        for layer in &snap.mesh.uv_maps {
            if uv_seen.insert(layer.name.as_str()) {
                uv_order.push(layer.name.clone());
            }
        }
    }
    let merged_uvs: Vec<(String, Vec<f32>)> = uv_order
        .iter()
        .map(|name| {
            let mut flat = Vec::with_capacity(corner_verts.len() * 2);
            for snap in &snapshots {
                let ncorners = snap.mesh.corner_verts.len();
                if let Some(layer) = snap.mesh.uv_maps.iter().find(|layer| &layer.name == name)
                    && layer.values.len() == ncorners
                {
                    for &[u, v] in layer.values.iter() {
                        flat.push(u);
                        flat.push(v);
                    }
                } else {
                    flat.resize(flat.len() + ncorners * 2, 0.0);
                }
            }
            (name.clone(), flat)
        })
        .collect();

    // Collect union of custom & color attributes by name (active's first).
    let mut attr_order: Vec<(String, MeshAttributeDomain, MeshAttributeType)> = Vec::new();
    let mut attr_index: HashMap<String, usize> = HashMap::new();
    for snap in &snapshots {
        for a in &snap.attrs {
            if !attr_index.contains_key(&a.name) {
                attr_index.insert(a.name.clone(), attr_order.len());
                attr_order.push((a.name.clone(), a.domain, a.ty));
            }
        }
    }

    // Apply merged materials to active mesh BEFORE mesh_replace so material_indices validate cleanly.
    if any_materials {
        engine.clear_materials(active_mesh_handle)?;
        for mat in merged_materials.iter().flatten() {
            engine.append_material(active_mesh_handle, *mat)?;
        }
    }

    // The snapshots own the old group order and weights. Unlink the old
    // vertex-sized deform layer before installing the combined geometry.
    engine.mesh_clear_vertex_groups(active_mesh_handle)?;
    let geometry = MeshGeometry {
        positions,
        edges,
        corner_verts,
        face_offsets,
        uvs: Vec::new(),
        material_indices,
        sharp_face,
        sharp_edge,
    };
    if snapshots.iter().any(|source| !source.keys.is_empty()) {
        let original_active = engine.get_json(active, "active_shape_key_index")?;
        let mut names: Vec<&str> = snapshots[0].keys.iter().map(|(name, _)| name.as_str()).collect();
        for source in &snapshots[1..] {
            for (name, block) in &source.keys {
                if names.contains(&name.as_str()) { continue; }
                names.push(name);
                let relative = source.keys.get(engine.value(*block)?.int("relative") as usize)
                    .and_then(|(relative, _)| names.iter().position(|&name| name == relative))
                    .unwrap_or(0);
                let target = engine.shape_key_add(active, name, false)?;
                engine.key_block_copy_join_settings(*block, target, relative)?;
            }
        }
        let mut key_positions = Vec::with_capacity(names.len());
        for name in names {
            let mut positions = Vec::with_capacity(geometry.positions.len());
            for source in &snapshots {
                let coords = source.keys.iter().find(|(key, _)| key == name)
                    .map(|(_, key)| engine.key_block_points(*key)).transpose()?;
                let count = source.mesh.positions.len();
                let coords = coords.as_deref().filter(|coords| coords.len() == count)
                    .unwrap_or(&source.mesh.positions);
                positions.extend(coords.iter().map(|&p| {
                    source.rel.transform_point3(glam::Vec3::from(p).as_dvec3()).as_vec3().to_array()
                }));
            }
            key_positions.push(positions);
        }
        engine.mesh_replace_dropping_attrs_with_key_positions(active_mesh_handle, &geometry, &key_positions)?;
        engine.set_json(active, "active_shape_key_index", original_active)?;
        rewrite = None;
    } else {
        match &mut rewrite {
            Some(rewrite) => engine.mesh_replace_within(rewrite, active_mesh_handle, &geometry, &corner_edges)?,
            None => engine.mesh_replace_dropping_attrs(active_mesh_handle, &geometry)?,
        }
    }

    // Write merged UV layers.
    for (name, flat) in &merged_uvs {
        engine.mesh_attribute_set(
            active_mesh_handle,
            name,
            MeshAttributeDomain::Corner,
            MeshAttributeType::Float2,
            MeshAttributeValues::Floats(flat),
        )?;
    }
    if !active_uv_attr.is_empty() && uv_seen.contains(active_uv_attr.as_str()) {
        let _ = engine.set_json(
            active_mesh_handle,
            "active_uv_map_attribute",
            json!(active_uv_attr),
        );
    }
    if !default_uv_attr.is_empty() && uv_seen.contains(default_uv_attr.as_str()) {
        let _ = engine.set_json(
            active_mesh_handle,
            "default_uv_map_attribute",
            json!(default_uv_attr),
        );
    }

    // Write merged color & custom attributes across all domains.
    for (name, domain, ty) in &attr_order {
        let width = ty.width();
        let count_of = |snap: &SourceSnapshot| match domain {
            MeshAttributeDomain::Point => snap.mesh.positions.len(),
            MeshAttributeDomain::Edge => snap.mesh.edges.len(),
            MeshAttributeDomain::Face => snap.mesh.face_count(),
            MeshAttributeDomain::Corner => snap.mesh.corner_verts.len(),
        };
        match ty {
            MeshAttributeType::Int | MeshAttributeType::Bool | MeshAttributeType::Int8
            | MeshAttributeType::Int16_2D | MeshAttributeType::Int32_2D => {
                let mut merged = Vec::new();
                for snap in &snapshots {
                    let n = count_of(snap) * width;
                    if let Some(src) = snap
                        .attrs
                        .iter()
                        .find(|a| a.name == *name && a.domain == *domain)
                    {
                        match &src.data {
                            AttrData::Ints(vals) if vals.len() == n => {
                                merged.extend_from_slice(vals)
                            }
                            AttrData::Floats(vals) if vals.len() == n => {
                                merged.extend(vals.iter().map(|&f| f as i32));
                            }
                            _ => merged.resize(merged.len() + n, 0),
                        }
                    } else {
                        merged.resize(merged.len() + n, 0);
                    }
                }
                engine.mesh_attribute_set(
                    active_mesh_handle,
                    name,
                    *domain,
                    *ty,
                    MeshAttributeValues::Ints(&merged),
                )?;
            }
            _ => {
                let mut merged = Vec::new();
                for snap in &snapshots {
                    let n = count_of(snap) * width;
                    if let Some(src) = snap
                        .attrs
                        .iter()
                        .find(|a| a.name == *name && a.domain == *domain)
                    {
                        match &src.data {
                            AttrData::Floats(vals) if vals.len() == n => {
                                merged.extend_from_slice(vals);
                            }
                            AttrData::Ints(vals) if vals.len() == n => {
                                merged.extend(vals.iter().map(|&v| v as f32));
                            }
                            _ => merged.resize(merged.len() + n, 0.0),
                        }
                    } else {
                        merged.resize(merged.len() + n, 0.0);
                    }
                }
                engine.mesh_attribute_set(
                    active_mesh_handle,
                    name,
                    *domain,
                    *ty,
                    MeshAttributeValues::Floats(&merged),
                )?;
            }
        }
    }
    if !active_color_attr.is_empty() && attr_index.contains_key(&active_color_attr) {
        let _ = engine.set_json(
            active_mesh_handle,
            "active_color_attribute",
            json!(active_color_attr),
        );
    }
    if !default_color_attr.is_empty() && attr_index.contains_key(&default_color_attr) {
        let _ = engine.set_json(
            active_mesh_handle,
            "default_color_attribute",
            json!(default_color_attr),
        );
    }

    // Group indices are local to each source mesh. Preserve the active mesh's
    // order and append new names before assigning the merged sparse weights.
    let mut groups = Vec::<(String, Vec<i32>, Vec<f32>)>::new();
    let mut indices = HashMap::<&str, usize>::new();
    let mut start = 0;
    for snapshot in &snapshots {
        let remap: Vec<_> = snapshot.mesh.vertex_groups.iter().map(|name| {
            *indices.entry(name).or_insert_with(|| {
                let index = groups.len();
                groups.push((name.clone(), Vec::new(), Vec::new()));
                index
            })
        }).collect();
        for (vertex, row) in snapshot.mesh.weights.iter().enumerate() {
            for &(group, weight) in row {
                if let Some(&mapped) = remap.get(group as usize) {
                    groups[mapped].1.push((start + vertex) as i32);
                    groups[mapped].2.push(weight);
                }
            }
        }
        start += snapshot.mesh.positions.len();
    }
    engine.vertex_groups_assign_batch(active, &groups)?;

    // Remove the consumed objects as one edit, so shared links and bases are
    // visited only once.
    engine.remove_objects_unlinking(&mesh_objects[1..])?;
    engine.select(&[active], Some(active))?;
    if let Some(mut rewrite) = rewrite {
        if !attr_order.is_empty() || !groups.is_empty() {
            engine.note_unchecked_columns(&mut rewrite, active_mesh_handle);
        }
        engine.finish_mesh_rewrite(rewrite);
    }
    Ok("FINISHED")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seeded_join_matches_fresh_evaluation_through_undo() -> Rna<()> {
        use ba_core::dom::Kind;
        for seed in [11_u32, 47] {
            let mut e = NativeEngine::new()?;
            let positions = &[0., 0., 0., 1., 0., 0., 0., 1., 0.];
            for name in ["Join Active", "Join Source"] {
                e.mesh_upload(name, positions, &[0, 1, 2], &[3], false)?;
            }
            let active = e.find(Kind::Object, "Join Active")?;
            let source = e.find(Kind::Object, "Join Source")?;
            let node = e.create_object("Join Parent", None)?;
            let targets = Targets {
                selected: Some(vec![active, source]),
                explicit_selected: true,
                override_active: Some(active),
                ..Default::default()
            };
            e.editor_undo_push()?;
            let mut state = seed;
            let mut next = || {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                state
            };
            let mut order = [0, 1, 2, 3, 4, 5];
            for i in (1..order.len()).rev() {
                order.swap(i, next() as usize % (i + 1));
            }
            for step in order {
                let cp = e.checkpoint();
                if step >= 4 {
                    let collection = e.object_collections(source)?[0];
                    let shared = e.ptr(source, "data")?.unwrap();
                    let (copy, child, constraint) = e.defer_edit_no_flush(|e| {
                        let copy = e.copy_id(source)?;
                        if step == 5 {
                            let mesh = e.copy_id(shared)?;
                            e.set_ptr(copy, "data", Some(mesh))?;
                        }
                        e.link_object(collection, copy)?;
                        assert!(e.collection_contains_object(collection, copy)?);
                        assert!(e.link_object(collection, copy).is_err());
                        let child = e.create_object("Duplicate Child", None)?;
                        e.set_ptr(child, "parent", Some(copy))?;
                        let constraint = if step == 5 {
                            let forward = e.create_constraint(copy, "COPY_LOCATION", "Track child")?;
                            e.set_ptr(forward, "target", Some(child))?;
                            let backward = e.create_constraint(child, "COPY_LOCATION", "Track copy")?;
                            e.set_ptr(backward, "target", Some(copy))?;
                            Some(backward)
                        } else {
                            None
                        };
                        Ok((copy, child, constraint))
                    })?;
                    e.validate_command_edits(&cp)?;
                    e.check_incremental_evaluation_for_test()?;
                    e.editor_undo_push()?;
                    let cp = e.checkpoint();
                    e.defer_edit_no_flush(|e| e.remove_objects_unlinking(&[copy]).map(drop))?;
                    e.validate_command_edits(&cp)?;
                    assert_eq!(e.ptr(child, "parent")?, None);
                    if let Some(constraint) = constraint {
                        assert_eq!(e.ptr(constraint, "target")?, None);
                    }
                    e.check_incremental_evaluation_for_test()?;
                    e.editor_undo_push()?;
                    assert!(e.editor_undo_step(false)?);
                    assert_eq!(e.ptr(child, "parent")?, Some(copy));
                    e.check_incremental_evaluation_for_test()?;
                    assert!(e.editor_undo_step(true)?);
                    assert_eq!(e.ptr(child, "parent")?, None);
                    e.check_incremental_evaluation_for_test()?;
                    e.remove_objects_unlinking(&[child])?;
                    e.editor_undo_push()?;
                    continue;
                }
                e.defer_edit_no_flush(|e| match step {
                    0 => e.set_vec(source, "location", &[(next() % 8) as f32 + 1., 0., 0.]),
                    1 => e.set_ptr(source, "parent", Some(node)),
                    2 => e.set_json(active, "hide_render", true.into()),
                    3 => {
                        let layer = e.view_layer()?;
                        e.object_select_all_view(layer, None, "INVERT")?;
                        Ok(())
                    }
                    _ => unreachable!()
                })?;
                e.validate_command_edits(&cp)?;
                e.check_incremental_evaluation_for_test()?;
                e.editor_undo_push()?;
            }
            let cp = e.checkpoint();
            e.defer_edit_no_flush(|e| {
                assert_eq!(join_objects(e, &targets)?, "FINISHED");
                Ok(())
            })?;
            e.validate_command_edits(&cp)?;
            e.check_incremental_evaluation_for_test()?;
            assert!(e.find(Kind::Object, "Join Source").is_err());
            e.editor_undo_push()?;
            assert!(e.editor_undo_step(false)?);
            assert!(e.find(Kind::Object, "Join Source").is_ok());
            e.check_incremental_evaluation_for_test()?;
            assert!(e.editor_undo_step(true)?);
            assert!(e.find(Kind::Object, "Join Source").is_err());
            e.check_incremental_evaluation_for_test()?;
        }
        Ok(())
    }

    #[test]
    fn parity_mesh_edit_join_remaps_vertex_group_indices() -> Rna<()> {
        use ba_core::dom::Kind;
        let mut e = NativeEngine::new()?;
        let positions = &[0., 0., 0., 1., 0., 0., 0., 1., 0.];
        for name in ["Active", "Source"] {
            e.mesh_upload(name, positions, &[0, 1, 2], &[3], false)?;
        }
        let active = e.find(Kind::Object, "Active")?;
        let source = e.find(Kind::Object, "Source")?;
        e.vertex_groups_assign_batch(active, &[("Shared".into(), vec![1], vec![0.25])])?;
        e.vertex_groups_assign_batch(source, &[
            ("Only Source".into(), vec![0], vec![0.5]),
            ("Shared".into(), vec![2], vec![0.75]),
        ])?;
        let targets = Targets {
            selected: Some(vec![active, source]),
            explicit_selected: true,
            override_active: Some(active),
            ..Default::default()
        };
        assert_eq!(join_objects(&mut e, &targets)?, "FINISHED");
        let mesh = e.mesh_read(active)?;
        assert_eq!(mesh.vertex_groups, ["Shared", "Only Source"]);
        assert_eq!(mesh.weights.to_rows(), [vec![], vec![(0, 0.25)], vec![], vec![(1, 0.5)], vec![], vec![(0, 0.75)]]);
        assert!(e.find(Kind::Object, "Source").is_err());
        Ok(())
    }

    #[test]
    fn parity_mesh_edit_convert_keep_original_preserves_slot_links() -> Rna<()> {
        use ba_core::dom::Kind;
        let mut e = NativeEngine::new()?;
        e.mesh_upload(
            "Panel",
            &[0., 0., 0., 1., 0., 0., 1., 1., 0., 0., 1., 0.],
            &[0, 1, 2, 3],
            &[4],
            false,
        )?;
        let object = e.find(Kind::Object, "Panel")?;
        let mesh = e.ptr(object, "data")?.unwrap();
        let data_material = e.create(Kind::Material, "Data paint")?;
        let object_material = e.create(Kind::Material, "Override paint")?;
        e.append_material(mesh, data_material)?;
        e.set_material_slot_link(object, 0, "OBJECT")?;
        e.set_material_slot(object, 0, Some(object_material))?;
        e.create_modifier(object, "ARRAY", "Array")?;
        let previous_users = e.value(object_material)?.int("id.us");
        let targets = Targets {
            selected: Some(vec![object]),
            explicit_selected: true,
            override_active: Some(object),
            ..Default::default()
        };
        let opts = Map::from_iter([("keep_original".into(), Value::Bool(true))]);
        assert_eq!(
            convert_objects(&mut e, &opts, &targets, &mut Vec::new())?,
            "FINISHED"
        );
        let applied = e.active_object().unwrap();
        let data = e.ptr(applied, "data")?.unwrap();
        assert_eq!(e.mesh_read(object)?.positions.len(), 4);
        assert_eq!(e.mesh_read(applied)?.positions.len(), 8);
        assert_eq!(e.material_slots(data)?, [Some(data_material)]);
        assert_eq!(e.material_slots(applied)?, [Some(object_material)]);
        assert_eq!(e.material_slot_link(applied, 0)?, "OBJECT");
        assert_eq!(e.value(mesh)?.int("id.us"), 1);
        assert_eq!(e.value(data)?.int("id.us"), 1);
        assert_eq!(e.value(object_material)?.int("id.us"), previous_users + 1);
        Ok(())
    }

    #[test]
    fn parity_mesh_edit_script_evaluated_array_and_temporary_lifetime() {
        use crate::{HandlerRegistry, SessionState};
        use ba_core::dom::ResetSpec;
        use ba_protocol::BaConfig;
        use ba_spec::SpecRegistry;

        let bytes = ResetSpec {
            factory: true,
            ..Default::default()
        }
        .encode()
        .unwrap();
        let mut engine = NativeEngine::from_bytes(&bytes).unwrap();
        let value = HandlerRegistry::new().dispatch(
            "script.run",
            &json!({"code": r#"
const object = D.objects.get("Cube");
object.modifiers.new("Array", "ARRAY");
const depsgraph = C.evaluated_depsgraph_get();
const evalOb = object.evaluated_get(depsgraph);
const temp = evalOb.to_mesh();
const result = {
    authored: object.data.vertices.length,
    evaluated: evalOb.data.vertices.length,
    quads: Array.from(evalOb.data.polygons).filter(p=>p.loop_total===4).length,
    temp: temp.vertices.length,
    idsDuring: D.meshes.length,
};
const authoredX = object.data.vertices[0].co.x;
const snapshotPositions = new Float32Array(temp.vertices.length * 3);
object.data.vertices[0].co.x += 7;
C.scene.frame_set(2);
temp.vertices.foreach_get("co", snapshotPositions);
if (snapshotPositions[0] !== authoredX || temp.vertices[0].co.x !== authoredX)
    throw new Error("temporary mesh read changed after frame and authored edits");
object.data.vertices[0].co.x = authoredX;
const vertex = temp.vertices[0];
vertex.co.x = authoredX + 3;
result.snapshotWrite = vertex.co.x - authoredX;
result.sourceUnchanged = object.data.vertices[0].co.x === authoredX;
const replacement = evalOb.to_mesh();
try { void vertex.co.x; result.replaced = false; } catch (error) {
    result.replaced = error.code === "RNA_REMOVED";
}
evalOb.to_mesh_clear();
result.cleared = false;
try { void replacement.vertices.length; } catch (error) { result.cleared = error.code === "RNA_REMOVED"; }
result.idsAfter = D.meshes.length;
const saved = D.meshes.new_from_object(evalOb);
result.permanent = saved.vertices.length;
result.idsPermanent = D.meshes.length;
return result;
"#}),
            &mut engine,
            &mut SessionState::new("parity-mesh-edit-temp"),
            &mut BaConfig::default(),
            &SpecRegistry::load_all(),
        ).unwrap();
        assert_eq!(
            value["result"],
            json!({
                "authored":8,"evaluated":16,"quads":12,"temp":16,"cleared":true,
                "idsDuring":1,"idsAfter":1,"permanent":16,"idsPermanent":2,
                "snapshotWrite":3,"sourceUnchanged":true,"replaced":true
            })
        );
    }
}

