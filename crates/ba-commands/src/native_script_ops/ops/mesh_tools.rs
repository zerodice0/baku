//! Background mesh edits on the authored cage.

use super::mesh_edit::{edit_objects, edit_poll, object_world_dmat4, run_edit};
use super::transform::{translate_edit_delta, unsupported, write_normals};
use super::{Handle, NativeEngine, Op, Rna, ShimError, Targets, choice, count, number};
use ba_core::{bmesh::{EditSelection, Mesh}, dom::{MeshAttributeDomain as Domain, MeshAttributeType as Ty, MeshAttributeValues as Values}};
use glam::{DVec3, Vec3};
use serde_json::{Map, Value, json};

mod loops;
mod modeling;
mod mesh_select;
mod normals;
mod primitive;
mod selection_extra;

type Kw = Map<String, Value>;
const DONE: Rna<&str> = Ok("FINISHED");
const CANCEL: Rna<&str> = Ok("CANCELLED");
const SKIN_RADIUS: &str = "skin_modifier_radius";
const FACE_STRENGTH: &str = "__mod_weightednormals_faceweight";

#[cfg(test)]
mod tests {
    use super::*;
    use ba_core::dom::Kind;

    #[test]
    fn parity_background_mesh_linked_vertex_pick_in_face_mode_does_not_select_faces() -> Rna<()> {
        let mut e = NativeEngine::new()?;
        e.mesh_upload("Patch",
            &[0.,0.,0., 1.,0.,0., 1.,1.,0., 0.,1.,0., 2.,0.,0., 2.,1.,0.],
            &[0,1,2,3, 1,4,5,2], &[4,4], false)?;
        let object = e.find(Kind::Object,"Patch")?;
        let mesh = e.ptr(object,"data")?.unwrap();
        e.set_i32(object,"mode",1)?;
        e.mesh_set_select_mode(4)?;
        let target=Targets{override_active:Some(object),..Targets::default()};
        let args=json!({"object_index":0,"index":1,"delimit":[]});
        assert_eq!(selection_extra::linked_pick(&mut e,args.as_object().unwrap(),&target,&mut Vec::new())?,"FINISHED");
        assert_eq!(e.foreach_get_ints(mesh,"vertices","select",1)?,[1;6]);
        assert_eq!(e.foreach_get_ints(mesh,"edges","select",1)?,[1;7]);
        assert_eq!(e.foreach_get_ints(mesh,"polygons","select",1)?,[0;2]);
        Ok(())
    }

    #[test]
    fn parity_background_mesh_unsubdivide_preserves_surviving_point_data() -> Rna<()> {
        use ba_core::dom::{MeshAttributeDomain,MeshAttributeType,MeshAttributeValues};
        let mut e=NativeEngine::new()?;
        let positions:Vec<_>=(0..16).flat_map(|i|[(i%4) as f32-1.,(i/4) as f32-1.,0.]).collect();
        let faces:Vec<_>=(0..3).flat_map(|y|(0..3).flat_map(move |x|{
            let i=4*y+x;[i,i+1,i+5,i+4]
        })).collect();
        e.mesh_upload("Ring",&positions,&faces,&[4;9],false)?;
        let object=e.find(Kind::Object,"Ring")?;
        let mesh=e.ptr(object,"data")?.unwrap();
        let data:Vec<_>=(0..16).map(|i|i as f32).collect();
        e.mesh_attribute_set(mesh,"Probe",MeshAttributeDomain::Point,MeshAttributeType::Float,
            MeshAttributeValues::Floats(&data))?;
        e.set_i32(object,"mode",1)?;
        e.mesh_set_select_mode(1)?;
        let target=Targets{override_active:Some(object),..Targets::default()};
        let mut selection=e.mesh_edit_selection(object)?;
        for row in &mut selection.flags {row.fill(1);}
        e.mesh_write_edit_selection(object,&selection)?;
        let args=json!({"iterations":1});
        assert_eq!(modeling::reduce(&mut e,args.as_object().unwrap(),&target,false)?,"FINISHED");
        assert_eq!(e.foreach_get_floats(mesh,"attributes","Probe",1)?,[0.,1.,3.,4.,6.,9.,11.,12.,14.,15.]);
        assert_eq!(e.foreach_get_ints(mesh,"polygons","select",1)?,[1;8]);
        Ok(())
    }

    #[test]
    fn parity_background_mesh_duplicate_poke_and_split_selection() -> Rna<()> {
        let mut e=NativeEngine::new()?;
        e.mesh_upload("Patch",&[0.,0.,0.,2.,0.,0.,2.,1.,0.,0.,1.,0.],&[0,1,2,3],&[4],false)?;
        let ob=e.find(Kind::Object,"Patch")?;
        let mesh=e.ptr(ob,"data")?.unwrap();
        e.set_i32(ob,"mode",1)?;
        e.mesh_set_select_mode(4)?;
        let target=Targets{override_active:Some(ob),..Targets::default()};
        let bm=e.bmesh_read(ob)?;
        let mut selection=e.mesh_edit_selection(ob)?;
        selection.select_element(&bm,2,0,true)?;
        e.mesh_write_edit_selection(ob,&selection)?;
        let run=|e:&mut NativeEngine,id:&str,args:Value| {
            let op=OPS.iter().find(|op|op.id==id).unwrap();
            (op.run)(e,args.as_object().unwrap(),&target,&mut Vec::new())
        };
        assert_eq!(run(&mut e,"mesh.duplicate_move",json!({"TRANSFORM_OT_translate":{"value":[0,0,2]}}))?,"FINISHED");
        assert_eq!(e.foreach_get_ints(mesh,"polygons","select",1)? ,[0,1]);
        assert_eq!(run(&mut e,"mesh.poke",json!({}))?,"FINISHED");
        let output=e.mesh_read(mesh)?;
        assert_eq!(output.face_count(),5);
        assert_eq!(output.positions.last(),Some(&[1.,0.5,2.]));
        assert_eq!(e.foreach_get_ints(mesh,"polygons","select",1)? ,[0,1,1,1,1]);
        Ok(())
    }
}

macro_rules! edit {
    ($name:literal, $run:expr $(,$key:literal)*) => {
        Op { id: concat!("mesh.", $name), keys: &[$($key),*], poll: edit_poll, run: $run }
    };
}
macro_rules! topology {
    ($name:literal, $edit:expr $(,$key:literal)*) => {
        edit!($name, |e,k,t,_| topology(e,k,t,$edit) $(,$key)*)
    };
}
macro_rules! layers {
    ($name:literal, $attr:literal, $present:literal, $run:expr) => {
        Op { id: concat!("mesh.", $name), keys: &[], poll: |e,t,m| layer_poll(e,t,m,$attr,$present), run: $run }
    };
}

pub(super) const OPS: &[Op] = &[
    topology!("duplicate", duplicate, "mode"),
    edit!("duplicate_move", duplicate_move, "MESH_OT_duplicate", "TRANSFORM_OT_translate"),
    topology!("split", |m,s,_| Ok(m.duplicate_edit_selection(s,true))),
    topology!("poke", poke, "offset", "use_relative_offset", "center_mode"),
    topology!("circularize", loops::circularize, "factor", "fit_method", "angle", "use_custom_radius", "custom_radius", "regular", "flatten", "lock"),
    topology!("vertices_smooth", loops::smooth, "factor", "repeat", "xaxis", "yaxis", "zaxis", "wait_for_input"),
    topology!("delete_loose", delete_loose, "use_verts", "use_edges", "use_faces"),
    topology!("flip_quad_tessellation", |m,s,_| { m.flip_selected_quad_diagonals(s); Ok(true) }),
    topology!("edge_collapse", |m,s,_| Ok(m.collapse_selected_edges(s))),
    topology!("edge_split", |m,s,k| Ok(m.split_edit_fans(s, choice(k,"type","EDGE",&["EDGE","VERT"])?=="VERT") || s.domain_ids(0).next().is_some()), "type"),
    topology!("edge_rotate", |m,s,k| m.rotate_selected_edges(s, flag(k,"use_ccw",false)?).map_err(invalid), "use_ccw"),
    topology!("vert_connect", |m,s,_| m.connect_selected_vertices(s).map_err(invalid)),
    topology!("vert_connect_path", |m,s,_|m.connect_edit_path(s).map_err(|err|ShimError::unsupported(err.to_string()))),
    topology!("vert_connect_nonplanar", |m,s,k|{m.connect_edit_nonplanar(s,number(k,"angle_limit",std::f64::consts::PI/36.,0.,std::f64::consts::PI)?) .map_err(invalid)?;Ok(true)},"angle_limit"),
    topology!("vert_connect_concave", |m,s,_|{m.connect_edit_concave(s).map_err(invalid)?;Ok(true)}),
    topology!("delete_edgeloop", |m,s,k|m.delete_edit_loop(s,flag(k,"use_face_split",true)?).map_err(|err|ShimError::unsupported(err.to_string())), "use_face_split"),
    topology!("convex_hull", modeling::convex_hull, "delete_unused","use_existing_faces","make_holes","join_triangles",
        "face_threshold","shape_threshold","topology_influence","uvs","vcols","seam","sharp","materials","deselect_joined"),
    topology!("tris_convert_to_quads", modeling::tris_to_quads, "face_threshold","shape_threshold","topology_influence",
        "uvs","vcols","seam","sharp","materials","deselect_joined"),
    topology!("fill_holes", modeling::fill_holes,"sides"),
    edit!("unsubdivide", |e,k,t,_|modeling::reduce(e,k,t,false),"iterations"),
    edit!("decimate", |e,k,t,_|modeling::reduce(e,k,t,true),"ratio","use_vertex_group","vertex_group_factor","invert_vertex_group","use_symmetry","symmetry_axis"),
    topology!("wireframe", modeling::wireframe,"use_boundary","use_even_offset","use_relative_offset","use_replace","thickness","offset","use_crease","crease_weight"),
    edit!("screw",modeling::screw,"steps","turns","center","axis"),
    topology!("subdivide_edgering", modeling::edge_ring,"number_cuts","interpolation","smoothness","profile_shape_factor","profile_shape"),
    edit!("face_make_planar",modeling::planar,"factor","repeat"),
    edit!("vertices_smooth_laplacian",modeling::smooth_laplacian,"repeat","lambda_factor","lambda_border","use_x","use_y","use_z","preserve_volume"),
    edit!("flatten",modeling::flatten,"factor","method","lock"),
    edit!("blend_from_shape",|e,k,t,_|modeling::shape(e,k,t,false),"shape","blend","add"),
    edit!("shape_propagate_to_all",|e,k,t,_|modeling::shape(e,k,t,true)),
    edit!("symmetry_snap",modeling::symmetry,"direction","threshold","factor","use_center","use_topology"),
    edit!("dissolve_mode", dissolve_mode, "use_verts", "angle_threshold", "use_preserve_quads", "use_face_split", "use_boundary_tear"),
    edit!("extrude_region_shrink_fatten", extrude_shrink_fatten, "MESH_OT_extrude_region", "TRANSFORM_OT_shrink_fatten"),
    edit!("extrude_manifold", extrude_manifold, "MESH_OT_extrude_region", "TRANSFORM_OT_translate"),
    topology!("offset_edge_loops", |m,s,k| offset_loops(m,s,k,false), "use_cap_endpoint"),
    topology!("offset_edge_loops_slide", |m,s,k| offset_loops(m,s,k,true), "MESH_OT_offset_edge_loops", "TRANSFORM_OT_edge_slide"),
    edit!("extrude_repeat", extrude_repeat, "steps", "offset", "scale_offset"),
    edit!("sort_elements", sort_elements, "type", "elements", "reverse", "seed"),
    edit!("uvs_rotate", |e,k,t,_| permute_uvs(e,k,t,false), "use_ccw"),
    edit!("uvs_reverse", |e,k,t,_| permute_uvs(e,k,t,true)),
    Op {
        id: "mesh.primitive_quad_sphere_add",
        keys: &["segments","method","radius","calc_uvs","enter_editmode","align","location","rotation","scale"],
        poll: |e,t,m| m=="OBJECT" || edit_poll(e,t,m),
        run: primitive::quad_sphere,
    },
    Op { id: "mesh.uv_texture_add", keys: &[], poll: mesh_object_poll, run: |e,_,t,_| uv_layer(e,t,true) },
    Op { id: "mesh.uv_texture_remove", keys: &[], poll: |e,t,m| mesh_object_poll(e,t,m) && t.active(e).is_some_and(|o| uv_names(e,o).is_ok_and(|n| !n.is_empty())), run: |e,_,t,_| uv_layer(e,t,false) },
    layers!("customdata_skin_add", "skin_modifier_radius", false, |e,_,t,_| skin(e,t,true)),
    layers!("customdata_skin_clear", "skin_modifier_radius", true, |e,_,t,_| skin(e,t,false)),
    layers!("customdata_custom_splitnormals_add", "custom_normal", false, |e,_,t,_| custom_normals(e,t,true)),
    layers!("customdata_custom_splitnormals_clear", "custom_normal", true, |e,_,t,_| custom_normals(e,t,false)),
    layers!("customdata_face_sets_clear", ".sculpt_face_set", true, |e,_,t,_| clear_attribute(e,t,".sculpt_face_set")),
    layers!("customdata_mask_clear", ".sculpt_mask", true, |e,_,t,_| clear_attribute(e,t,".sculpt_mask")),
    edit!("set_normals_from_faces", normals::normal_from_faces, "keep_sharp"),
    edit!("split_normals", |e,_,t,_| normals::split_merge(e,t,true)),
    edit!("merge_normals", |e,_,t,_| normals::split_merge(e,t,false)),
    edit!("average_normals", |e,k,t,_| normals::average(e,k,t,false), "average_type", "weight", "threshold"),
    edit!("smooth_normals", |e,k,t,_| normals::average(e,k,t,true), "factor"),
    edit!("normals_tools", normals::tools, "mode", "absolute"),
    edit!("point_normals", point_normals, "mode", "invert", "align", "target_location", "spherize", "spherize_strength"),
    edit!("mod_weighted_strength", weighted_strength, "set", "face_strength"),
    edit!("select_axis", mesh_select::axes, "orientation", "sign", "axis", "threshold"),
    edit!("select_by_pole_count", mesh_select::pole_count, "pole_count", "type", "extend", "exclude_nonmanifold"),
    edit!("select_mirror", mesh_select::mirror, "axis", "extend"),
    edit!("select_nth", mesh_select::nth, "skip", "nth", "offset"),
    edit!("select_similar", mesh_select::similar, "type", "compare", "threshold"),
    edit!("select_similar_region", mesh_select::similar_region),
    edit!("edges_select_sharp", mesh_select::sharp, "sharpness"),
    edit!("set_sharpness_by_angle", mesh_select::set_sharpness, "angle", "extend"),
    edit!("select_interior_faces", mesh_select::interior_faces),
    edit!("faces_select_linked_flat", mesh_select::flat, "sharpness"),
    edit!("select_boundary_loop_multi", mesh_select::boundary, "extend", "delimit_edge_loop"),
    edit!("loop_to_region", mesh_select::loop_region, "select_bigger"),
    edit!("shortest_path_pick", |e,k,t,_| mesh_select::shortest_path_edit(e,k,t,true), "edge_mode", "use_face_step", "use_topology_distance", "use_fill", "skip", "nth", "offset", "index"),
    edit!("shortest_path_select", mesh_select::shortest_path, "edge_mode", "use_face_step", "use_topology_distance", "use_fill", "skip", "nth", "offset"),
    Op { id: "mesh.select_ungrouped", keys: &["extend"], poll: |e,t,m| edit_poll(e,t,m) && e.mesh_select_mode().is_ok_and(|m| m & 1 != 0)
        && t.active(e).is_some_and(|o| e.mesh_vertex_group_names(o).is_ok_and(|g| !g.is_empty())), run: mesh_select::ungrouped },
    edit!("select_random", selection_extra::random, "ratio", "seed", "action"),
    edit!("select_linked_pick", selection_extra::linked_pick, "deselect", "delimit", "object_index", "index"),
    Op { id: "mesh.select_by_attribute", keys: &[], poll: selection_extra::attribute_poll, run: selection_extra::by_attribute },
];

fn invalid(e: anyhow::Error) -> ShimError { ShimError::value(format!("{e:#}")) }

fn mesh_object_poll(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    matches!(mode,"EDIT"|"OBJECT") && t.active(e).is_some_and(|o| e.value(o).is_ok_and(|v| v.int("type") == 1))
}

fn layer_poll(e: &NativeEngine, t: &Targets, mode: &str, attr: &str, present: bool) -> bool {
    mesh_object_poll(e,t,mode) && t.active(e).is_some_and(|o| e.mesh_attributes(o).is_ok_and(|a| a.iter().any(|a| a.name == attr) == present))
}

fn mesh_targets(e: &NativeEngine, t: &Targets) -> Rna<Vec<Handle>> {
    let Some(h) = t.active(e) else { return Ok(Vec::new()); };
    if e.value(h)?.int("mode") == 1 { edit_objects(e,t) } else { Ok(vec![h]) }
}

fn flag(k: &Kw, key: &str, default: bool) -> Rna<bool> {
    k.get(key).map_or(Ok(default), |v| v.as_bool().ok_or_else(|| ShimError::value(format!("'{key}={v}' expects a boolean"))))
}

fn topology(e: &mut NativeEngine, k: &Kw, t: &Targets, f: impl Fn(&mut Mesh, &EditSelection, &Kw) -> Rna<bool>) -> Rna<&'static str> {
    let mut any = false;
    for o in edit_objects(e,t)? {
        let mut mesh=e.bmesh_read(o)?;
        let state=e.mesh_edit_selection(o)?;
        state.attach(&mut mesh);
        if !f(&mut mesh,&state,k)? { continue; }
        let mut after=EditSelection::from_mesh(&mesh);
        if !state.history.is_empty() || state.active_face.is_some() {
            after.remap_history(&e.bmesh_read(o)?, &mesh, &state);
        }
        e.mesh_write_edit_geometry(o, mesh, &after, false)?;
        any=true;
    }
    if any { DONE } else { CANCEL }
}

fn duplicate(m: &mut Mesh, s: &EditSelection, k: &Kw) -> Rna<bool> {
    let mode = k.get("mode").and_then(Value::as_f64).unwrap_or(1.);
    if ![1.,2.,4.].contains(&mode) { return Err(ShimError::value(format!("'mode={mode}' expects a Blender selection mode"))); }
    Ok(m.duplicate_edit_selection(s,false))
}

fn duplicate_move(e: &mut NativeEngine, k: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let empty=Kw::new();
    let nested=|key| k.get(key).map_or(Ok(&empty), |v| v.as_object().ok_or_else(|| ShimError::value(format!("'{key}={v}' expects an object"))));
    let dupe=nested("MESH_OT_duplicate")?;
    let movement=nested("TRANSFORM_OT_translate")?;
    for (key, value) in dupe {
        if key != "mode" { return Err(ShimError::unsupported(format!("'MESH_OT_duplicate.{key}={value}' is not supported"))); }
    }
    let mut any=false;
    for o in edit_objects(e,t)? {
        let delta=translate_edit_delta(e,t,o,movement)?.as_vec3();
        let mut mesh=e.bmesh_read(o)?;
        let state=e.mesh_edit_selection(o)?;
        state.attach(&mut mesh);
        let start=mesh.positions.len();
        if !duplicate(&mut mesh,&state,dupe)? { continue; }
        for pos in &mut mesh.positions[start..] { *pos += delta; }
        let after=EditSelection::from_mesh(&mesh);
        e.mesh_write_edit_geometry(o,mesh,&after,false)?;
        any=true;
    }
    if any { DONE } else { CANCEL }
}

fn poke(m: &mut Mesh, s: &EditSelection, k: &Kw) -> Rna<bool> {
    let offset=number(k,"offset",0.,f32::MIN.into(),f32::MAX.into())?;
    let center=choice(k,"center_mode","MEDIAN_WEIGHTED",&["MEDIAN_WEIGHTED","MEDIAN","BOUNDS"])?;
    Ok(m.poke_selected_faces(s,center,offset,flag(k,"use_relative_offset",false)?))
}

fn delete_loose(m: &mut Mesh, s: &EditSelection, k: &Kw) -> Rna<bool> {
    m.delete_selected_loose(s,flag(k,"use_verts",true)?,flag(k,"use_edges",true)?,flag(k,"use_faces",false)?);
    Ok(true)
}

fn dissolve_mode(e: &mut NativeEngine, k: &Kw, t: &Targets, warnings: &mut Vec<String>) -> Rna<&'static str> {
    let mode=e.mesh_select_mode()?;
    let (name, keys): (_, &[_]) = if mode & 1 != 0 { ("dissolve_verts", &["use_face_split","use_boundary_tear"]) }
        else if mode & 2 != 0 { ("dissolve_edges", &["use_verts","angle_threshold","use_preserve_quads","use_face_split"]) }
        else { ("dissolve_faces", &["use_verts"]) };
    let options=keys.iter().filter_map(|&key|k.get(key).map(|v|(key.into(),v.clone()))).collect();
    run_edit(e,name,&options,t,warnings)
}

fn extrude_shrink_fatten(e: &mut NativeEngine, k: &Kw, t: &Targets, w: &mut Vec<String>) -> Rna<&'static str> {
    let empty=Kw::new();
    let opts=nested(k,"TRANSFORM_OT_shrink_fatten",&empty)?;
    let value=number(opts,"value",0.,f32::MIN.into(),f32::MAX.into())?;
    for (key,arg) in opts {
        if key!="value"{
            return Err(ShimError::unsupported(format!("'TRANSFORM_OT_shrink_fatten.{key}={arg}' is not supported")));
        }
    }
    if value!=0. {
        for o in edit_objects(e,t)? {
            let s=e.mesh_edit_selection(o)?;
            let Some(first)=s.domain_ids(2).next() else{
                return Err(ShimError::unsupported(format!("'TRANSFORM_OT_shrink_fatten.value={value}' needs selected faces")));
            };
            let mesh=e.bmesh_read(o)?;
            let normals=mesh_select::normals(&mesh);
            let n=normals[first].normalize_or_zero();
            if s.domain_ids(2).any(|i|normals[i].normalize_or_zero().dot(n)<1.-1e-6) {
                return Err(ShimError::unsupported(format!("'TRANSFORM_OT_shrink_fatten.value={value}' needs parallel selected face normals")));
            }
        }
    }
    run_edit(e,"extrude_region_shrink_fatten",k,t,w)
}

fn nested<'a>(k: &'a Kw, name: &str, empty: &'a Kw) -> Rna<&'a Kw> {
    k.get(name).map_or(Ok(empty), |v| v.as_object().ok_or_else(|| {
        ShimError::value(format!("'{name}={v}' expects an object"))
    }))
}

fn offset_loops(m: &mut Mesh, s: &EditSelection, k: &Kw, macro_op: bool) -> Rna<bool> {
    let empty=Kw::new();
    let (options,slide)=if macro_op {
        (nested(k,"MESH_OT_offset_edge_loops",&empty)?,nested(k,"TRANSFORM_OT_edge_slide",&empty)?)
    }else{(k,&empty)};
    for (key, value) in options {
        if key!="use_cap_endpoint"{return Err(ShimError::unsupported(format!("'MESH_OT_offset_edge_loops.{key}={value}' is not supported")));}
    }
    for (key,value) in slide {
        let expected=match key.as_str() {
            "value"|"correct_uv"=>continue,
            "use_clamp"=>true,
            "single_side"|"use_even"|"flipped"|"mirror"|"snap"|"release_confirm"|"use_accurate"=>false,
            _=>return Err(ShimError::unsupported(format!("'TRANSFORM_OT_edge_slide.{key}={value}' is not supported"))),
        };
        if value.as_bool()!=Some(expected){return Err(ShimError::unsupported(format!("'TRANSFORM_OT_edge_slide.{key}={value}' is not supported")));}
    }
    if slide.get("value").and_then(Value::as_f64).is_some_and(|v|v<0.) {
        return Err(ShimError::unsupported(format!("'TRANSFORM_OT_edge_slide.value={}' toward a collapsed band",slide["value"])));
    }
    let amount=number(slide,"value",0.,0.,1.)?;
    m.offset_edit_loops(s,amount,flag(slide,"correct_uv",true)?,flag(options,"use_cap_endpoint",false)?).map_err(invalid)
}

fn extrude_manifold(e: &mut NativeEngine, k: &Kw, t: &Targets, w: &mut Vec<String>) -> Rna<&'static str> {
    let empty=Kw::new();
    let options=nested(k,"MESH_OT_extrude_region",&empty)?;
    for (key,value) in options {
        if !matches!((key.as_str(),value.as_bool()),("use_normal_flip"|"mirror",Some(false))|("use_dissolve_ortho_edges",Some(true))){
            return Err(ShimError::unsupported(format!("'MESH_OT_extrude_region.{key}={value}' is not supported")));
        }
    }
    let movement=nested(k,"TRANSFORM_OT_translate",&empty)?;
    let mut nonzero=false;
    for o in edit_objects(e,t)? {
        let delta=translate_edit_delta(e,t,o,movement)?.as_vec3();
        let state=e.mesh_edit_selection(o)?;
        if state.domain_ids(2).next().is_none() {
            return Err(ShimError::unsupported("mesh.extrude_manifold needs selected faces in the background"));
        }
        if delta!=Vec3::ZERO {
            let mesh=e.bmesh_read(o)?;
            let normals=mesh_select::normals(&mesh);
            let first=state.domain_ids(2).next().unwrap();
            let normal=normals[first].normalize_or_zero();
            if delta.dot(normal)<=1e-6 || state.domain_ids(2).any(|i| {
                normals[i].normalize_or_zero().dot(normal)<1.-1e-6
            }) {
                return Err(ShimError::unsupported(format!("'TRANSFORM_OT_translate.value={delta}' requires outward extrusion of parallel faces")));
            }
            nonzero=true;
        }
    }
    if nonzero {
        let args=movement.get("value").map_or_else(Kw::new,|v| {
            json!({"TRANSFORM_OT_translate":{"value":v}}).as_object().unwrap().clone()
        });
        for (key, value) in movement {
            if key!="value" {
                return Err(ShimError::unsupported(format!("'TRANSFORM_OT_translate.{key}={value}' is not supported by manifold extrusion")));
            }
        }
        return run_edit(e,"extrude_region_repeat_step",&args,t,w);
    }
    topology(e,k,t,|m,s,_| {
        let order=|d:usize| {
            let mut ids:Vec<_>=(0..s.flags[d].len()).collect();
            ids.sort_by_key(|&i|s.flags[d][i]!=0 && s.hidden[d][i]==0);
            ids
        };
        m.reorder_edit_elements(&order(0),&order(1),&order(2));
        Ok(true)
    })
}

fn extrude_repeat(e: &mut NativeEngine, k: &Kw, t: &Targets, w: &mut Vec<String>) -> Rna<&'static str> {
    let steps=count(k,"steps",10,0,i32::MAX as u32)?;
    let offset=super::mesh_edit::json_vec(k.get("offset"),DVec3::Z)?;
    let scale=number(k,"scale_offset",1.,0.,f32::MAX.into())?;
    if steps==0 { return DONE; }
    let nested=json!({"TRANSFORM_OT_translate":{"value":(offset*f64::from(scale)).to_array()}});
    for _ in 0..steps {
        if run_edit(e,"extrude_region_repeat_step",nested.as_object().unwrap(),t,w)?=="CANCELLED" { return CANCEL; }
    }
    DONE
}

fn uv_names(e: &NativeEngine, o: Handle) -> Rna<Vec<String>> {
    Ok(e.mesh_attributes(o)?.into_iter().filter(|a| a.domain=="CORNER" && a.data_type=="FLOAT2").map(|a| a.name).collect())
}

fn active_uv(e: &NativeEngine, h: Handle, names: &[String]) -> Rna<Option<String>> {
    let active=e.value(h)?.string("active_uv_map_attribute");
    Ok(names.iter().find(|n|n.as_str()==active).or_else(||names.first()).cloned())
}

fn uv_layer(e: &mut NativeEngine, t: &Targets, add: bool) -> Rna<&'static str> {
    for object in mesh_targets(e,t)? {
        let Some(h)=e.ptr(object,"data")? else {continue};
        let names=uv_names(e,h)?;
        let active=active_uv(e,h,&names)?;
        if add {
            let mut name="UVMap".to_owned();
            let mut i=1;
            while names.contains(&name) {
                name=format!("UVMap.{i:03}"); i+=1;
            }
            let uv=if let Some(layer)=&active {
                e.foreach_get_floats(h,"uv_layers",&format!("{layer}.uv"),2)?
            } else {
                let mesh=e.mesh_read(h)?;
                let mut uv=vec![0.;2*mesh.corner_verts.len()];
                let in_edit=e.value(object)?.int("mode")==1;
                let faces=if in_edit { e.foreach_get_ints(h,"polygons","select",1)? } else { Vec::new() };
                for (f, range) in mesh.face_offsets.windows(2).enumerate() {
                    if in_edit && faces[f]==0 {continue}
                    let n=(range[1]-range[0]) as usize;
                    for (i, p) in uv[range[0] as usize*2..range[1] as usize*2].chunks_exact_mut(2).enumerate() {
                        let a=if n<=4 { [[0.,0.],[1.,0.],[1.,1.],[0.,1.]][i] } else {
                            let theta=std::f32::consts::TAU*i as f32/n as f32;
                            let (s,c)=theta.sin_cos(); [0.5-0.5*s, 0.5+0.5*c]
                        };
                        p.copy_from_slice(&a);
                    }
                }
                uv
            };
            e.mesh_attribute_set(h,&name,Domain::Corner,Ty::Float2,Values::Floats(&uv))?;
            e.set_json(h,"active_uv_map_attribute",json!(name))?;
        } else if let Some(layer)=active {
            e.mesh_attribute_remove(h,&layer)?;
        }
    }
    DONE
}

fn permute_uvs(e: &mut NativeEngine, k: &Kw, t: &Targets, reverse: bool) -> Rna<&'static str> {
    let ccw=flag(k,"use_ccw",false)?;
    for object in edit_objects(e,t)? {
        let Some(h)=e.ptr(object,"data")? else {continue};
        // BMesh rotate/reverse visits every float2 corner layer, without rotating UV selection/pins.
        let names=uv_names(e,h)?;
        if names.is_empty() { continue; }
        let state=e.mesh_edit_selection(h)?;
        let mesh=e.mesh_read(h)?;
        for name in names {
            let path=format!("{name}.uv");
            let uv=e.foreach_get_floats(h,"uv_layers",&path,2)?;
            let mut out=uv.clone();
            for i in state.domain_ids(2) {
                let start=mesh.face_offsets[i] as usize;
                let n=mesh.face_offsets[i+1] as usize-start;
                for j in 0..n {
                    let src=start+if reverse { n-1-j } else if ccw { (j+1)%n } else { (j+n-1)%n };
                    let dst=start+j;
                    out[2*dst..2*dst+2].copy_from_slice(&uv[2*src..2*src+2]);
                }
            }
            e.foreach_set_floats(h,"uv_layers",&path,&out)?;
        }
    }
    DONE
}

fn skin(e: &mut NativeEngine, t: &Targets, add: bool) -> Rna<&'static str> {
    for o in mesh_targets(e,t)? {
        let Some(h)=e.ptr(o,"data")? else {continue};
        let names=e.mesh_attributes(h)?;
        if add && !names.iter().any(|a|a.name==SKIN_RADIUS) {
            let n=e.foreach_get_ints(h,"vertices","index",1)?.len();
            if n==0 {continue}
            let mut root=vec![0;n]; root[0]=1;
            e.mesh_attribute_set(h,SKIN_RADIUS,Domain::Point,Ty::Float2,Values::Floats(&vec![0.25;2*n]))?;
            e.mesh_attribute_set(h,"skin_modifier_root",Domain::Point,Ty::Bool,Values::Ints(&root))?;
        } else if !add {
            for key in [SKIN_RADIUS,"skin_modifier_root","skin_modifier_loose"] {
                if names.iter().any(|a|a.name==key) {e.mesh_attribute_remove(h,key)?;}
            }
        }
    }
    DONE
}

fn clear_attribute(e: &mut NativeEngine, t: &Targets, name: &str) -> Rna<&'static str> {
    for o in mesh_targets(e,t)? {
        if e.mesh_attributes(o)?.iter().any(|a| a.name == name) {
            e.mesh_attribute_remove(o,name)?;
        }
    }
    DONE
}

fn custom_normals(e: &mut NativeEngine, t: &Targets, add: bool) -> Rna<&'static str> {
    for o in mesh_targets(e,t)? {
        let Some(h)=e.ptr(o,"data")? else {continue};
        let source=e.mesh_read(h)?;
        if add && source.custom_normals.is_none() {
            write_normals(e,o,&source,&vec![[0.;3];source.corner_verts.len()])?;
        } else if !add && source.custom_normals.is_some() {
            e.mesh_attribute_remove(h,"custom_normal")?;
        }
    }
    DONE
}

fn weighted_strength(e: &mut NativeEngine, k: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let set=flag(k,"set",false)?;
    let which=match choice(k,"face_strength","MEDIUM",&["WEAK","MEDIUM","STRONG"])? {
        "WEAK"=>-16384, "STRONG"=>16384, _=>0
    };
    for o in edit_objects(e,t)? {
        let Some(h)=e.ptr(o,"data")? else {continue};
        let mut s=e.mesh_edit_selection(o)?;
        let mut column=if e.mesh_attributes(h)?.iter().any(|a|a.name==FACE_STRENGTH) {
            e.foreach_get_ints(h,"attributes",FACE_STRENGTH,1)?
        } else { vec![0;s.flags[2].len()] };
        if set {
            for i in s.domain_ids(2) {column[i]=which;}
        }
        e.mesh_attribute_set(h,FACE_STRENGTH,Domain::Face,Ty::Int,Values::Ints(&column))?;
        if !set {
            let mesh=e.bmesh_read(o)?;
            for (i,v) in column.into_iter().enumerate() {if v==which && s.hidden[2][i]==0 {s.flags[2][i]=1;}}
            s.reconcile(&mesh,e.mesh_select_mode()? | 4);
            e.mesh_write_edit_selection(o,&s)?;
        }
    }
    DONE
}

fn point_normals(e: &mut NativeEngine, k: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    unsupported(k,"mode",json!("COORDINATES"))?;
    let invert=if flag(k,"invert",false)? {-1.} else {1.};
    let target=super::mesh_edit::json_vec(k.get("target_location"),DVec3::ZERO)?;
    unsupported(k,"align",json!(false))?;
    unsupported(k,"spherize",json!(false))?;
    let mode=e.mesh_select_mode()?;
    for o in edit_objects(e,t)? {
        let Some(h)=e.ptr(o,"data")? else {continue};
        let src=e.mesh_read(h)?;
        let s=e.mesh_edit_selection(o)?;
        let inv=object_world_dmat4(e,o)?.inverse();
        let at=inv.transform_point3(target).as_vec3();
        let mut normals=ba_core::dom::api_mesh_normals(&src,"CORNER")?;
        for (f, p) in src.face_offsets.windows(2).enumerate() {
            for l in p[0] as usize..p[1] as usize {
                if super::transform::selected_normal_corner(&src,&s,mode,f,l) {
                    let i=src.corner_verts[l] as usize;
                    normals[l]=((at-Vec3::from_array(src.positions[i])).normalize_or_zero()*invert).to_array();
                }
            }
        }
        write_normals(e,o,&src,&normals)?;
    }
    DONE
}

fn edge(a: usize,b: usize) -> [usize;2] { [a.min(b),a.max(b)] }

fn sort_elements(e: &mut NativeEngine, k: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let kind=choice(k,"type","VIEW_ZAXIS",&["VIEW_ZAXIS","VIEW_XAXIS","CURSOR_DISTANCE","MATERIAL","SELECTED","RANDOMIZE","REVERSE"])?;
    if matches!(kind,"VIEW_ZAXIS"|"VIEW_XAXIS"|"RANDOMIZE") {
        return Err(ShimError::unsupported(format!("'type={kind}' requires a view region or Blender's exact shuffle")));
    }
    let mut domains=[true,false,false];
    if let Some(v)=k.get("elements") {
        domains=[false;3];
        for key in v.as_array().ok_or_else(||ShimError::value(format!("'elements={v}' expects an enum flag set")))? {
            let i=match key.as_str() {Some("VERT")=>0,Some("EDGE")=>1,Some("FACE")=>2,_=>return Err(ShimError::value(format!("'elements={key}' is not a mesh domain")))};
            domains[i]=true;
        }
    }
    let reverse=flag(k,"reverse",false)?;
    let cursor=DVec3::from_array(e.value(e.active_scene()?)?.floats::<3>("cursor.location").map(f64::from));
    for o in edit_objects(e,t)? {
        let mut mesh=e.bmesh_read(o)?;
        let state=e.mesh_edit_selection(o)?;
        let world=object_world_dmat4(e,o)?;
        state.attach(&mut mesh);
        let mut orders=std::array::from_fn::<Vec<usize>,3,_>(|_|Vec::new());
        for (domain,on) in domains.into_iter().enumerate() {
            if !on || kind=="MATERIAL" && domain!=2 {continue}
            let selected: Vec<_>=state.domain_ids(domain).collect();
            if kind=="SELECTED" {
                let mut order: Vec<_>=(0..state.flags[domain].len()).collect();
                order.sort_by_key(|&i| (state.flags[domain][i]!=0)==reverse);
                orders[domain]=order;
            } else {
                let mut sorted=selected.clone();
                match kind {
                    "MATERIAL"=>sorted.sort_by_key(|&i|mesh.faces[i].material),
                    "CURSOR_DISTANCE"=> {
                        let mut distances=vec![0.;state.flags[domain].len()];
                        for &i in &selected {
                            let p=match domain {
                                0=>mesh.positions[i],
                                1=>{let [a,b]=mesh.edges[i];(mesh.positions[a]+mesh.positions[b])*0.5},
                                _=>mesh.faces[i].corners.iter().map(|c|mesh.positions[c.vertex]).sum::<Vec3>()/mesh.faces[i].corners.len() as f32,
                            };
                            distances[i]=world.transform_point3(p.as_dvec3()).distance_squared(cursor);
                        }
                        sorted.sort_by(|&a,&b|distances[a].total_cmp(&distances[b]));
                    }
                    "REVERSE"=>sorted.reverse(),
                    _=>unreachable!(),
                }
                if reverse {sorted.reverse();}
                let mut order: Vec<_>=(0..state.flags[domain].len()).collect();
                for (i, old) in selected.into_iter().zip(sorted) {order[i]=old;}
                orders[domain]=order;
            }
        }
        let [v,edges,f]=&orders;
        mesh.reorder_edit_elements(v,edges,f);
        let mut after=EditSelection::from_mesh(&mesh);
        let remap=|d:usize,i| if orders[d].is_empty(){Some(i)}else{orders[d].iter().position(|&x|x==i)};
        after.history=state.history.iter().filter_map(|&[d,i]|Some([d,remap(d,i)?])).collect();
        after.active_face=state.active_face.and_then(|i|remap(2,i));
        e.mesh_write_edit_geometry(o,mesh,&after,false)?;
    }
    DONE
}
