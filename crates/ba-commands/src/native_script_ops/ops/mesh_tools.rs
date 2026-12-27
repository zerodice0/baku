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
mod path_select;
mod region_match;
mod selection_extra;
mod similar;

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
    edit!("poke", |e,k,t,_| {
        // FINISHED even without a selected face.
        topology(e,k,t,poke)?;
        DONE
    }, "offset", "use_relative_offset", "center_mode"),
    edit!("circularize", loops::circularize, "factor", "fit_method", "angle", "use_custom_radius", "custom_radius", "regular", "flatten", "lock"),
    topology!("vertices_smooth", loops::smooth, "factor", "repeat", "xaxis", "yaxis", "zaxis", "wait_for_input"),
    topology!("delete_loose", delete_loose, "use_verts", "use_edges", "use_faces"),
    topology!("flip_quad_tessellation", |m,s,_| { m.flip_selected_quad_diagonals(s); Ok(true) }),
    topology!("edge_collapse", |m,s,_| m.collapse_selected_edges(s).map_err(invalid)),
    edit!("edge_split", |e,k,t,_|topology_on(e,k,t,PatchScope::CompleteCornerFans,|m,s,k| {
        let vertices = choice(k,"type","EDGE",&["EDGE","VERT"])? == "VERT";
        let changed = m.split_edit_fans(s,vertices).map_err(invalid)?;
        Ok(changed || s.domain_ids(0).next().is_some())
    }), "type"),
    edit!("edge_rotate", edge_rotate, "use_ccw"),
    edit!("vert_connect", vert_connect),
    edit!("vert_connect_path", vert_connect_path),
    topology!("vert_connect_nonplanar", |m,s,k|{m.connect_edit_nonplanar(s,number(k,"angle_limit",std::f64::consts::PI/36.,0.,std::f64::consts::PI)?) .map_err(invalid)?;Ok(true)},"angle_limit"),
    topology!("vert_connect_concave", |m,s,_|{m.connect_edit_concave(s).map_err(invalid)?;Ok(true)}),
    edit!("delete_edgeloop", |e,k,t,_| topology(e,k,t,|m,s,k|m.delete_edit_loop(s,flag(k,"use_face_split",true)?).map_err(invalid)).map(|_|"FINISHED"), "use_face_split"),
    edit!("convex_hull", |e,k,t,_| topology(e,k,t,modeling::convex_hull).map(|_|"FINISHED"), "delete_unused","use_existing_faces","make_holes","join_triangles",
        "face_threshold","shape_threshold","topology_influence","uvs","vcols","seam","sharp","materials","deselect_joined"),
    // FINISHED also with no selected face to work on.
    edit!("tris_convert_to_quads", |e,k,t,_| topology_on(e,k,t,PatchScope::CompleteCornerFans,modeling::tris_to_quads).map(|_|"FINISHED"), "face_threshold","shape_threshold","topology_influence",
        "uvs","vcols","seam","sharp","materials","deselect_joined"),
    topology!("fill_holes", modeling::fill_holes,"sides"),
    edit!("unsubdivide", |e,k,t,_|modeling::reduce(e,k,t,false),"iterations"),
    edit!("decimate", |e,k,t,_|modeling::reduce(e,k,t,true),"ratio","use_vertex_group","vertex_group_factor","invert_vertex_group","use_symmetry","symmetry_axis"),
    topology!("wireframe", modeling::wireframe,"use_boundary","use_even_offset","use_relative_offset","use_replace","thickness","offset","use_crease","crease_weight"),
    edit!("screw",modeling::screw,"steps","turns","center","axis"),
    edit!("subdivide_edgering", modeling::edge_ring,"number_cuts","interpolation","smoothness","profile_shape_factor","profile_shape"),
    edit!("face_make_planar",modeling::planar,"factor","repeat"),
    edit!("vertices_smooth_laplacian",modeling::smooth_laplacian,"repeat","lambda_factor","lambda_border","use_x","use_y","use_z","preserve_volume"),
    edit!("flatten",modeling::flatten,"factor","method","lock"),
    edit!("blend_from_shape",|e,k,t,_|modeling::shape(e,k,t,false),"shape","blend","add"),
    edit!("shape_propagate_to_all",|e,k,t,_|modeling::shape(e,k,t,true)),
    edit!("symmetry_snap",modeling::symmetry,"direction","threshold","factor","use_center","use_topology"),
    edit!("dissolve_mode", dissolve_mode, "use_verts", "angle_threshold", "use_preserve_quads", "use_face_split", "use_boundary_tear"),
    edit!("extrude_region_shrink_fatten", extrude_shrink_fatten, "MESH_OT_extrude_region", "TRANSFORM_OT_shrink_fatten"),
    edit!("extrude_manifold", extrude_manifold, "MESH_OT_extrude_region", "TRANSFORM_OT_translate"),
    edit!("offset_edge_loops", |e,k,t,_| offset_loops(e,k,t), "use_cap_endpoint"),
    edit!("offset_edge_loops_slide", offset_loops_slide, "MESH_OT_offset_edge_loops", "TRANSFORM_OT_edge_slide"),
    edit!("extrude_repeat", extrude_repeat, "steps", "offset", "scale_offset"),
    edit!("sort_elements", sort_elements, "type", "elements", "reverse", "seed"),
    edit!("uvs_rotate", |e,k,t,_| permute_uvs(e,k,t,false), "use_ccw"),
    edit!("uvs_reverse", |e,k,t,_| permute_uvs(e,k,t,true)),
    Op {
        id: "mesh.primitive_quad_sphere_add",
        keys: &["segments","method","radius","calc_uvs","enter_editmode","align","location","rotation","scale"],
        poll: |e,t,_| t.scene(e).is_ok_and(|s| e.value(s).is_ok_and(|v| v.ptr("id.lib") == 0)),
        run: |e,k,t,_| super::mesh_topology::primitive::add("mesh.primitive_quad_sphere_add",e,k,t),
    },
    Op { id: "mesh.uv_texture_add", keys: &[], poll: editable_mesh_object, run: |e,_,t,_| uv_layer(e,t,true) },
    Op { id: "mesh.uv_texture_remove", keys: &[], poll: editable_mesh_object, run: |e,_,t,_| uv_layer(e,t,false) },
    layers!("customdata_skin_add", "skin_modifier_radius", false, |e,_,t,_| skin(e,t,true)),
    layers!("customdata_skin_clear", "skin_modifier_radius", true, |e,_,t,_| skin(e,t,false)),
    Op { id: "mesh.customdata_custom_splitnormals_add", keys: &[], poll: editable_mesh_object, run: |e,_,t,_| custom_normals(e,t,true) },
    Op { id: "mesh.customdata_custom_splitnormals_clear", keys: &[], poll: mesh_object_poll, run: |e,_,t,_| custom_normals(e,t,false) },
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
    edit!("select_similar", similar::select, "type", "compare", "threshold"),
    edit!("select_similar_region", region_match::select),
    edit!("edges_select_sharp", mesh_select::sharp, "sharpness"),
    edit!("set_sharpness_by_angle", mesh_select::set_sharpness, "angle", "extend"),
    edit!("select_interior_faces", mesh_select::interior_faces),
    edit!("faces_select_linked_flat", mesh_select::flat, "sharpness"),
    edit!("select_boundary_loop_multi", mesh_select::boundary, "extend", "delimit_edge_loop"),
    edit!("loop_to_region", mesh_select::loop_region, "select_bigger"),
    Op {id:"mesh.shortest_path_pick",keys:&["edge_mode","use_face_step","use_topology_distance","use_fill","skip","nth","offset","index"],
        poll:|e,t,m|edit_poll(e,t,m)&&super::mesh_topology::view::region_data(e,t).is_some(),
        run:|e,k,t,w|path_select::shortest(e,k,t,true,w)},
    edit!("shortest_path_select", |e,k,t,w| path_select::shortest(e,k,t,false,w), "edge_mode", "use_face_step", "use_topology_distance", "use_fill", "skip", "nth", "offset"),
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

/// `uv_maps_poll`: an editable active mesh, in any mode.
fn editable_mesh_object(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.active(e).is_some_and(|o| e.value(o).is_ok_and(|v| v.int("type") == 1 && v.ptr("id.lib") == 0
        && v.follow("data").is_some_and(|d| d.ptr("id.lib") == 0)))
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

/// Run an edit that reaches no further than the neighbourhood of the selection.
fn topology(e: &mut NativeEngine, k: &Kw, t: &Targets, f: impl Fn(&mut Mesh, &EditSelection, &Kw) -> Rna<bool>) -> Rna<&'static str> {
    topology_on(e,k,t,PatchScope::Selected,f)
}

enum PatchScope { Whole, Selected, CompleteCornerFans }
fn topology_on(e: &mut NativeEngine, k: &Kw, t: &Targets, scope: PatchScope, f: impl Fn(&mut Mesh, &EditSelection, &Kw) -> Rna<bool>) -> Rna<&'static str> {
    let mut any = false;
    for o in edit_objects(e,t)? {
        if !matches!(scope, PatchScope::Whole)
            && let Some(mut patch)=e.mesh_patch(o,[&[],&[],&[]])? {
            let (mut mesh,state)=patch.take_input();
            if matches!(scope, PatchScope::CompleteCornerFans) && mesh.has_packed_custom_normals() {
                e.mesh_patch_release(patch);
            } else {
                let original=(!state.history.is_empty() || state.active_face.is_some()).then(||mesh.clone());
                state.attach(&mut mesh);
                if !f(&mut mesh,&state,k)? {
                    e.mesh_patch_release(patch);
                    continue;
                }
                let mut after=EditSelection::from_mesh(&mesh);
                if let Some(original)=original {
                    after.remap_history(&original, &mesh, &state);
                }
                if e.mesh_patch_apply(patch,mesh,after)? {
                    any=true;
                    continue;
                }
            }
        }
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
    // Blender's `mode` only feeds the duplicate and move macro's transform.
    number(k,"mode",1.,0.,i32::MAX.into())?;
    Ok(m.duplicate_edit_selection(s,false))
}

pub(super) fn flip_custom_normals(e: &mut NativeEngine, t: &Targets) -> Rna<&'static str> {
    normals::flip_custom(e,t)
}

fn duplicate_move(e: &mut NativeEngine, k: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let empty=Kw::new();
    let nested=|key| k.get(key).map_or(Ok(&empty), |v| v.as_object().ok_or_else(|| ShimError::value(format!("'{key}={v}' expects an object"))));
    let dupe=nested("MESH_OT_duplicate")?;
    let movement=nested("TRANSFORM_OT_translate")?;
    super::mesh_edit::validate_macro_args(&["mode"],dupe)?;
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
    if value!=0. && opts.keys().all(|key| key == "value") {
        for o in edit_objects(e,t)? {
            let s=e.mesh_edit_selection(o)?;
            let mesh=e.bmesh_read(o)?;
            let normals=mesh_select::normals(&mesh);
            let mut selected=s.domain_ids(2);
            if selected.next().is_some_and(|first| {
                let n=normals[first].normalize_or_zero();
                selected.all(|i|normals[i].normalize_or_zero().dot(n)>=1.-1e-6)
            }) { continue; }
            let mut topology = k.clone();
            topology.remove("TRANSFORM_OT_shrink_fatten");
            let status = run_edit(e,"extrude_region_shrink_fatten",&topology,t,w)?;
            if status != "FINISHED" {return Ok(status);}
            let transform = super::transform::OPS.iter().find(|op| op.id == "transform.shrink_fatten").unwrap();
            return (transform.run)(e,opts,t,w);
        }
    }
    run_edit(e,"extrude_region_shrink_fatten",k,t,w)
}

fn nested<'a>(k: &'a Kw, name: &str, empty: &'a Kw) -> Rna<&'a Kw> {
    k.get(name).map_or(Ok(empty), |v| v.as_object().ok_or_else(|| {
        ShimError::value(format!("'{name}={v}' expects an object"))
    }))
}

fn offset_loops(e: &mut NativeEngine, k: &Kw, t: &Targets) -> Rna<&'static str> {
    let cap=flag(k,"use_cap_endpoint",false)?;
    let done=topology(e,k,t,|m,s,_|m.offset_edit_loops(s,cap).map_err(invalid))?;
    // Only edges stay selected, which face selection mode cannot express.
    if done=="FINISHED" && e.mesh_select_mode()?==4 {
        e.mesh_set_select_mode(2)?;
    }
    Ok(done)
}

fn offset_loops_slide(e: &mut NativeEngine, k: &Kw, t: &Targets, w: &mut Vec<String>) -> Rna<&'static str> {
    let empty=Kw::new();
    let offset=nested(k,"MESH_OT_offset_edge_loops",&empty)?;
    let slide=nested(k,"TRANSFORM_OT_edge_slide",&empty)?;
    if offset_loops(e,offset,t)?!="FINISHED" { return CANCEL; }
    let op=super::extension("transform.edge_slide").ok_or_else(|| ShimError::missing("edge slide operator"))?;
    (op.run)(e,slide,t,w)?;
    DONE
}

fn edge_rotate(e: &mut NativeEngine, k: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let ccw=flag(k,"use_ccw",false)?;
    let mode=e.mesh_select_mode()?;
    let mut selected=false;
    for o in edit_objects(e,t)? {selected|=!e.mesh_selected_rows(o,"edges",true)?.is_empty();}
    if !selected {return Err(ShimError::value("Error: Select edges or face pairs for edge loops to rotate about"));}
    // FINISHED even when every rotation is refused.
    match topology(e,k,t,|m,s,_|m.rotate_selected_edges(s,ccw,mode).map_err(invalid))? {
        "FINISHED" => DONE,
        _ => Err(ShimError::value("Error: Could not find any selected edges that can be rotated")),
    }
}

fn vert_connect_path(e: &mut NativeEngine, k: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let mode=e.mesh_select_mode()?;
    // The path search walks faces far from the selection.
    topology_on(e,k,t,PatchScope::Whole,|m,s,_| {
        if s.domain_ids(0).next().is_none() {return Ok(false);}
        match m.connect_edit_vertices(s,mode,true).map_err(invalid)? {
            Some(why) => Err(ShimError::value(format!("Error: {why}"))),
            None => Ok(true),
        }
    })
}

fn vert_connect(e: &mut NativeEngine, k: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let mode=e.mesh_select_mode()?;
    topology_on(e,k,t,PatchScope::Whole,|m,s,_| {
        if s.domain_ids(0).next().is_none() {return Ok(false);}
        Ok(m.connect_edit_vertices(s,mode,false).map_err(invalid)?.is_none())
    })
}

fn extrude_manifold(e: &mut NativeEngine, k: &Kw, t: &Targets, w: &mut Vec<String>) -> Rna<&'static str> {
    let empty=Kw::new();
    let options=nested(k,"MESH_OT_extrude_region",&empty)?;
    super::mesh_edit::validate_macro_args(&["use_normal_flip","use_dissolve_ortho_edges","mirror"],options)?;
    let movement=nested(k,"TRANSFORM_OT_translate",&empty)?;
    let transform=super::transform::OPS.iter().find(|op|op.id=="transform.translate").unwrap();
    super::mesh_edit::validate_macro_args(transform.keys,movement)?;
    let full = |e:&mut NativeEngine,w:&mut Vec<String>| {
        let mut region=options.clone();
        region.entry("use_dissolve_ortho_edges").or_insert(json!(true));
        let kwargs=json!({"MESH_OT_extrude_region":region});
        let status=run_edit(e,"extrude_region_repeat_step",kwargs.as_object().unwrap(),t,w)?;
        if status!="FINISHED" {return Ok(status);}
        let mut movement=movement.clone();
        movement.entry("use_automerge_and_split").or_insert(json!(true));
        (transform.run)(e,&movement,t,w)
    };
    if flag(options,"use_normal_flip",false)? || !flag(options,"use_dissolve_ortho_edges",true)?
        || flag(options,"mirror",false)? || movement.keys().any(|key|key!="value") {
        return full(e,w);
    }
    let mut nonzero=false;
    for o in edit_objects(e,t)? {
        let delta=translate_edit_delta(e,t,o,movement)?.as_vec3();
        let state=e.mesh_edit_selection(o)?;
        if delta!=Vec3::ZERO {
            let Some(first)=state.domain_ids(2).next() else {
                nonzero=true;
                continue;
            };
            let mesh=e.bmesh_read(o)?;
            let normals=mesh_select::normals(&mesh);
            let normal=normals[first].normalize_or_zero();
            if delta.dot(normal)<=1e-6 || state.domain_ids(2).any(|i| {
                normals[i].normalize_or_zero().dot(normal)<1.-1e-6
            }) {
                return full(e,w);
            }
            nonzero=true;
        }
    }
    if nonzero {
        let args=movement.get("value").map_or_else(Kw::new,|v| {
            json!({"TRANSFORM_OT_translate":{"value":v}}).as_object().unwrap().clone()
        });
        return run_edit(e,"extrude_region_repeat_step",&args,t,w);
    }
    topology(e,k,t,|m,s,_| {
        let on=|d:usize,i:usize|s.flags[d][i]!=0 && s.hidden[d][i]==0;
        let order=|d:usize| {
            let mut ids:Vec<_>=(0..s.flags[d].len()).collect();
            ids.sort_by_key(|&i|on(d,i));
            ids
        };
        let mut edges=order(1);
        // Without faces the zero length extrusion welds back, which recreates the
        // edges at the moved verts after the extruded ones.
        if s.domain_ids(2).next().is_none() {
            edges=(0..s.flags[1].len()).collect();
            edges.sort_by_key(|&i| {
                if on(1,i) {1} else if m.edges[i].iter().any(|&v|on(0,v)) {2} else {0}
            });
        }
        m.reorder_edit_elements(&order(0),&edges,&order(2));
        Ok(true)
    })
}

fn extrude_repeat(e: &mut NativeEngine, k: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let steps=count(k,"steps",10,0,1_000_000)?;
    let default=if k.contains_key("offset") {Vec3::Z} else {
        super::mesh_topology::view::region_data(e,t).map_or(Vec3::Z,|r| {
            let p=r.floats::<12>("persinv");
            Vec3::new(p[8],p[9],p[10]).try_normalize()
                .or_else(||super::viewport::Viewport::from_context(e,t).ok()
                    .and_then(|v|v.inverse_perspective.z_axis.truncate().try_normalize()))
                .unwrap_or(Vec3::Z)
        })
    };
    let offset=super::mesh_edit::json_vec(k.get("offset"),default.as_dvec3())?;
    let scale=number(k,"scale_offset",1.,0.,1e12)?;
    if steps==0 { return DONE; }
    let objects=edit_objects(e,t)?;
    e.transaction(|e| {
        for object in objects {
            let state=e.mesh_edit_selection(object)?;
            if state.domain_ids(0).next().is_none() {continue;}
            let local=object_world_dmat4(e,object)?.inverse().transform_vector3(offset*f64::from(scale));
            if !local.is_finite() {return Err(ShimError::value("singular edit object transform"));}
            let mut mesh=e.bmesh_read(object)?;
            if let Some(state)=mesh.extrude_repeat_edit(state,local.as_vec3(),steps)
                .map_err(|err|ShimError::invalid(err.to_string()))?
            {
                e.mesh_write_edit_geometry(object,mesh,&state,false)?;
            }
        }
        DONE
    })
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
    let mut changed=false;
    for o in mesh_targets(e,t)? {
        let Some(h)=e.ptr(o,"data")? else {continue};
        let source=e.mesh_read(h)?;
        if add && source.custom_normals.is_none() {
            write_normals(e,o,&source,&vec![[0.;3];source.corner_verts.len()])?;
            changed=true;
        } else if !add && source.custom_normals.is_some() {
            e.mesh_attribute_remove(h,"custom_normal")?;
            changed=true;
        }
    }
    if changed {DONE} else {CANCEL}
}

fn weighted_strength(e: &mut NativeEngine, k: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    use ba_core::bmesh::attrs::AttrElem;
    let set=flag(k,"set",false)?;
    let which=match choice(k,"face_strength","MEDIUM",&["WEAK","MEDIUM","STRONG"])? {
        "WEAK"=>-16384, "STRONG"=>16384, _=>0
    };
    let mode=e.mesh_select_mode()?;
    for o in edit_objects(e,t)? {
        let Some(h)=e.ptr(o,"data")? else {continue};
        let mut s=e.mesh_edit_selection(o)?;
        let mesh=e.bmesh_read(o)?;
        s.history.clear();
        let layer=mesh.attrs.face_attrs.iter().find(|a|a.name==FACE_STRENGTH);
        let mut column=layer.map_or_else(||vec![0;mesh.faces.len()],|a|a.values.iter()
            .map(|v|if let AttrElem::Int(n)=*v {n}else{0}).collect());
        if set {
            for i in s.domain_ids(2) {column[i]=which;}
        }else{
            let edge_ids:std::collections::HashMap<_,_>=mesh.edges.iter().enumerate().map(|(i,&[a,b])|(edge(a,b),i)).collect();
            let mut edge_selection=vec![0i32;mesh.positions.len()];
            for (&[a,b],&flag) in mesh.edges.iter().zip(&s.flags[1]) {
                edge_selection[a]+=flag;edge_selection[b]+=flag;
            }
            let mut face_selection=if mode&3==0 {vec![0i32;mesh.edges.len()]}else{Vec::new()};
            if mode&3==0 {
                for i in s.domain_ids(2) {
                    for (a,b) in mesh.faces[i].pairs() {face_selection[edge_ids[&edge(a.vertex,b.vertex)]]+=1;}
                }
            }
            for (i,&v) in column.iter().enumerate() {
                if s.hidden[2][i]!=0 {continue;}
                let on=i32::from(v==which);
                let delta=on-s.flags[2][i];
                s.flags[2][i]=on;
                for (a,b) in mesh.faces[i].pairs() {
                    let j=edge_ids[&edge(a.vertex,b.vertex)];
                    if mode&3==0 {face_selection[j]+=delta;}
                    if s.hidden[1][j]==0 && (on!=0 || mode&3!=0 || face_selection[j]==0) {
                        let delta=on-s.flags[1][j];
                        s.flags[1][j]=on;
                        edge_selection[a.vertex]+=delta;edge_selection[b.vertex]+=delta;
                    }
                }
                for (a,b) in mesh.faces[i].pairs() {
                    let j=edge_ids[&edge(a.vertex,b.vertex)];
                    if s.hidden[0][a.vertex]==0 && (on!=0 || mode&1!=0 || edge_selection[a.vertex]<=s.flags[1][j]) {
                        s.flags[0][a.vertex]=on;
                    }
                }
            }
        }
        e.transaction(|e| {
            if set||layer.is_none() {e.mesh_attribute_set(h,FACE_STRENGTH,Domain::Face,Ty::Int,Values::Ints(&column))?;}
            e.mesh_write_edit_selection(o,&s)
        })?;
    }
    DONE
}

fn point_normals(e: &mut NativeEngine, k: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let input=choice(k,"mode","COORDINATES",&["COORDINATES","MOUSE"])?;
    let invert=if flag(k,"invert",false)? {-1.}else{1.};
    let align=flag(k,"align",false)?;
    let spherize=flag(k,"spherize",false)?;
    let strength=number(k,"spherize_strength",0.1,0.,1.)?;
    let Some(o)=t.active(e) else {return CANCEL;};
    let src=e.mesh_read(o)?;
    let s=e.mesh_edit_selection(o)?;
    let mode=e.mesh_select_mode()?;
    let mut selected=vec![false;src.corner_verts.len()];
    for (f,row) in src.face_offsets.windows(2).enumerate() {
        for l in row[0] as usize..row[1] as usize {
            selected[l]=super::transform::selected_normal_corner(&src,&s,mode,f,l);
        }
    }
    if !selected.iter().any(|&on|on) {return CANCEL;}
    let mouse=(input=="MOUSE"&&t.invoked()).then(||super::mesh_topology::view::mouse(t,false)).flatten();
    let center=if align||mouse.is_some() {
        let (sum,n)=s.domain_ids(0).fold((Vec3::ZERO,0),|(sum,n),i|(sum+Vec3::from_array(src.positions[i]),n+1));
        sum/n as f32
    }else{Vec3::ZERO};
    let target=if let Some(pixel)=mouse {
        super::viewport::Viewport::from_context(e,t)?.world_at(pixel,center)
    } else {
        super::mesh_edit::json_vec(k.get("target_location"),DVec3::ZERO)?.as_vec3()
    }-Vec3::from_array(e.value(o)?.floats::<3>("loc"));
    normals::write_fans(e,o,&src,|fan,old| {
        let &corner=fan.iter().find(|&&l|selected[l])?;
        let at=Vec3::from_array(src.positions[src.corner_verts[corner] as usize]);
        let n=if spherize {
            Vec3::from_array(old).lerp((target-at).normalize_or_zero(),strength)
        }else{target-if align {center}else{at}};
        (n.length_squared()>=1e-8).then(||(n.normalize()*invert).to_array())
    })?;
    DONE
}

fn edge(a: usize,b: usize) -> [usize;2] { [a.min(b),a.max(b)] }

fn index_sort_order(state: &EditSelection, domain: usize, kind: &str, reverse: bool, seed: u32) -> Vec<usize> {
    let flags = &state.flags[domain];
    let order: Vec<_> = match kind {
        "SELECTED" => [!reverse, reverse].into_iter().flat_map(|on| flags.iter().enumerate()
            .filter_map(move |(i, &flag)| ((flag != 0) == on).then_some(i))).collect(),
        "REVERSE" => {
            let selected: Vec<_> = state.domain_ids(domain).collect();
            let mut order: Vec<_> = (0..flags.len()).collect();
            for (&i, &old) in selected.iter().zip(selected.iter().rev()) { order[i] = old; }
            order
        }
        "RANDOMIZE" => {
            let mut rng = super::blender_random::BlenderRandom::hashed(seed);
            let mut keyed: Vec<_> = state.domain_ids(domain).map(|i| (i, rng.probability())).collect();
            keyed.sort_by(|a,b|a.1.total_cmp(&b.1));
            let mut order: Vec<_> = (0..flags.len()).collect();
            for (i, (old, _)) in state.domain_ids(domain).zip(keyed) { order[i] = old; }
            order
        }
        _ => unreachable!(),
    };
    if order.iter().copied().eq(0..flags.len()) { Vec::new() } else { order }
}

fn sort_elements(e: &mut NativeEngine, k: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let kind=choice(k,"type","VIEW_ZAXIS",&["VIEW_ZAXIS","VIEW_XAXIS","CURSOR_DISTANCE","MATERIAL","SELECTED","RANDOMIZE","REVERSE"])?;
    let view=if matches!(kind,"VIEW_ZAXIS"|"VIEW_XAXIS") {
        let Some(data)=super::mesh_topology::view::region_data(e,t) else {return CANCEL;};
        let m=glam::Mat4::from_cols_array(&data.floats::<16>("viewmat"));
        Some(if m.determinant()!=0. {m} else {
            let [w,x,y,z]=data.floats::<4>("viewquat");
            let q=glam::Quat::from_xyzw(x,y,z,w);
            if q.length_squared()>0. {glam::Mat4::from_quat(q.normalize())} else {glam::Mat4::IDENTITY}
        })
    } else {None};
    let mode=e.mesh_select_mode()?;
    let mut domains=[mode&1!=0,mode&2!=0,mode&4!=0];
    if let Some(v)=k.get("elements") {
        domains=[false;3];
        for key in v.as_array().ok_or_else(||ShimError::value(format!("'elements={v}' expects an enum flag set")))? {
            let i=match key.as_str() {Some("VERT")=>0,Some("EDGE")=>1,Some("FACE")=>2,_=>return Err(ShimError::value(format!("'elements={key}' is not a mesh domain")))};
            domains[i]=true;
        }
    }
    let reverse=flag(k,"reverse",false)?;
    let cursor=if kind=="CURSOR_DISTANCE" {Vec3::from_array(e.value(t.scene(e)?)?.floats::<3>("cursor.location"))} else {Vec3::ZERO};
    let seed=super::blender_random::seed(k)?;
    for (index,o) in edit_objects(e,t)?.into_iter().enumerate() {
        let state=e.mesh_edit_selection(o)?;
        let world=if matches!(kind,"CURSOR_DISTANCE"|"VIEW_ZAXIS"|"VIEW_XAXIS") {object_world_dmat4(e,o)?.as_mat4()} else {glam::Mat4::IDENTITY};
        let cursor=if kind=="CURSOR_DISTANCE" {world.inverse().transform_point3(cursor)} else {cursor};
        let view=view.map(|v|v*world);
        let seed=if kind=="RANDOMIZE" && index!=0 {
            let name=e.value(o)?.id_name();
            seed.wrapping_add(b"OB".iter().chain(name.as_bytes()).fold(5381u32,|h,&b| {
                h.wrapping_mul(33).wrapping_add((b as i8) as u32)
            }))
        } else {seed};
        let indices_only = matches!(kind, "SELECTED" | "REVERSE" | "RANDOMIZE");
        let mut orders = std::array::from_fn::<Vec<usize>, 3, _>(|d| {
            if indices_only && domains[d] { index_sort_order(&state,d,kind,reverse,seed) } else { Vec::new() }
        });
        if indices_only && e.mesh_reorder_rows(o,&orders,&state)? { continue; }
        let mut mesh=e.bmesh_read(o)?;
        state.attach(&mut mesh);
        if !indices_only {
            for (domain,on) in domains.into_iter().enumerate() {
                if !on || kind=="MATERIAL" && domain!=2 {continue}
                let selected: Vec<_>=state.domain_ids(domain).collect();
                let mut sorted=selected.clone();
                match kind {
                    "MATERIAL"=>sorted.sort_by(|&a,&b| {
                        let order=mesh.faces[a].material.cmp(&mesh.faces[b].material);
                        if reverse {order.reverse()} else {order}
                    }),
                    "CURSOR_DISTANCE"|"VIEW_ZAXIS"|"VIEW_XAXIS"=> {
                        let mut keys=Vec::with_capacity(selected.len());
                        for &i in &selected {
                            let p=match domain {
                                0=>mesh.positions[i],
                                1=>{let [a,b]=mesh.edges[i];(mesh.positions[a]+mesh.positions[b])*0.5},
                                _=>mesh.faces[i].corners.iter().map(|c|mesh.positions[c.vertex]).sum::<Vec3>()/mesh.faces[i].corners.len() as f32,
                            };
                            let key=view.map_or_else(||p.distance_squared(cursor),|v| {
                                v.transform_point3(p)[if kind=="VIEW_ZAXIS" {2} else {0}]
                            });
                            keys.push((i,if reverse {-key} else {key}));
                        }
                        keys.sort_by(|a,b|a.1.total_cmp(&b.1));
                        sorted=keys.into_iter().map(|(i,_)|i).collect();
                    }
                    _=>unreachable!(),
                }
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
