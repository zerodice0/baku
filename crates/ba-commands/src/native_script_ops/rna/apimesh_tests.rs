use crate::{HandlerRegistry, SessionState};
use ba_core::dom::{NativeEngine, ResetSpec};
use ba_protocol::BaConfig;
use ba_spec::SpecRegistry;
use serde_json::{Value, json};

fn factory() -> NativeEngine {
    NativeEngine::from_bytes(
        &ResetSpec {
            factory: true,
            ..Default::default()
        }
        .encode()
        .unwrap(),
    )
    .unwrap()
}

fn js(code: &str) -> Value {
    run_js(&mut factory(), code)
}

fn roundtrip(write: &str, read: &str) -> Value {
    let mut authored = factory();
    run_js(&mut authored, write);
    let mut reopened = NativeEngine::from_bytes(authored.exact_save()).unwrap();
    run_js(&mut reopened, read)
}

fn run_js(engine: &mut NativeEngine, code: &str) -> Value {
    let result = HandlerRegistry::new()
        .dispatch(
            "script.run",
            &json!({"code":code}),
            engine,
            &mut SessionState::new("parity-apimesh"),
            &mut BaConfig::default(),
            &SpecRegistry::load_all(),
        )
        .unwrap();
    result["result"].clone()
}

#[test]
fn rna_catalog_keeps_registered_operator_classes_and_inherited_functions() {
    let result = js(r#"
const cls=bpy.types.ANIM_OT_clear_useless_actions.bl_rna;
const ui=bpy.types.ANIM_MT_keyframe_insert_pie.bl_rna;
return [bpy.types.keys().includes(cls.identifier),cls.base.identifier,
        cls.functions.get("poll").parameters.get("context").fixed_type.identifier,
        cls.properties.get("bl_idname").type,ui.base.identifier,ui.functions.get("draw").identifier,
        ["XrActionMap","XrActionMapBinding","XrActionMapItem","XrComponentPath","XrSessionState","XrUserPath"]
           .map(name => bpy.types[name].bl_rna.identifier)];
"#);
    assert_eq!(result, json!([true,"Operator","Context","STRING","Menu","draw",
        ["XrActionMap","XrActionMapBinding","XrActionMapItem","XrComponentPath","XrSessionState","XrUserPath"]
    ]));
}

#[test]
fn rna_splat_points_use_live_attributes_and_survive_reopening() {
    let result = roundtrip(r#"
const cloud=D.pointclouds.new("Splat");
cloud.use_fake_user=true;
cloud.resize(2);
cloud.type="GAUSSIAN_SPLAT";
const view=cloud.points[1], co=view.co;
cloud.points[1].co=[1.25,-2.5,3.75];
if(co[2]!==3.75) throw new Error("point coordinates are not live");
view.radius=0.75;
"#, r#"
const cloud=D.pointclouds["Splat"];
return [cloud.type,cloud.points.length,cloud.points[1].index,
        Array.from(cloud.points[1].co),cloud.points[1].radius,cloud.points[0].radius];
"#);
    compare(&result, &json!(["GAUSSIAN_SPLAT",2,1,[1.25,-2.5,3.75],0.75,0.01]), "PointCloud.points");
}

#[test]
fn rna_lighting_and_compositor_socket_declarations_match_blender() {
    let result = js(r#"
const shader=D.node_groups.new("Lighting","ShaderNodeTree");
const comp=D.node_groups.new("Composite","CompositorNodeTree");
function sockets(tree,id){const n=tree.nodes.new(id);return [n.inputs.map(s=>s.name),n.outputs.map(s=>s.name)];}
return [
  sockets(shader,"ShaderNodeLightAccumulation"),
  sockets(shader,"ShaderNodeLightEvaluation"),
  sockets(shader,"ShaderNodeShadowRaycast"),
  sockets(shader,"ShaderNodeVectorTransform"),
  sockets(comp,"CompositorNodeDenoise"),
  sockets(comp,"CompositorNodeRGBToBW"),
];
"#);
    assert_eq!(result, json!([
        [["Diffuse Light","Diffuse Color","Glossy Light","Glossy Color","Transmission Light","Transmission Color","Weight","LightIndex"],["Shader"]],
        [["Position","Normal","Roughness","LightIndex"],["Factor","Mask","Direction","Distance"]],
        [["Position","Softness","LightIndex"],["Color"]],
        [["Vector","LightIndex"],["Vector"]],
        [["Image","Albedo","Normal","HDR","Prefilter","Quality"],["Image"]],
        [["Image"],["Val"]],
    ]));
}

fn compare(actual: &Value, expected: &Value, path: &str) {
    match (actual, expected) {
        (Value::Array(a), Value::Array(b)) => {
            assert_eq!(a.len(), b.len(), "{path}");
            for (i, (x, y)) in a.iter().zip(b).enumerate() {
                compare(x, y, &format!("{path}[{i}]"));
            }
        }
        (Value::Object(a), Value::Object(b)) => {
            for (key, expected) in b {
                compare(&a[key], expected, key);
            }
        }
        (Value::Number(a), Value::Number(b)) => assert!(
            (a.as_f64().unwrap() - b.as_f64().unwrap()).abs() < 1e-5,
            "{path}: Baku {a} != Blender {b}"
        ),
        _ => assert_eq!(actual, expected, "{path}"),
    }
}

#[test]
fn rna_persistence_vertex_group_weight() {
    let actual = roundtrip(
        r#"
const cube=D.objects["Cube"], group=cube.vertex_groups.new("Bone");
group.add([0,1], .75, "REPLACE");
cube.data.vertices[0].groups[0].weight=.875;
"#,
        r#"const v=D.objects["Cube"].data.vertices; return [v[0].groups[0].weight,v[1].groups[0].weight];"#,
    );
    compare(&actual, &json!([0.875, 0.75]), "vertex group weights");
}

#[test]
fn rna_persistence_cycles_previews_and_object_settings() {
    let actual = roundtrip(
        r#"
C.scene.cycles.preview_dicing_rate=9;
D.objects["Cube"].cycles.motion_steps=3;
D.objects["Cube"].cycles.use_motion_blur=false;
D.objects["Cube"].cycles.shadow_terminator_offset=.125;
"#,
        r#"const c=D.objects["Cube"].cycles; return [C.scene.cycles.preview_dicing_rate,c.motion_steps,c.use_motion_blur,c.shadow_terminator_offset];"#,
    );
    compare(&actual, &json!([9, 3, false, 0.125]), "Cycles registry");
}

#[test]
fn rna_persistence_modifier_storage_fields() {
    let actual = roundtrip(
        r#"
const ob=D.objects["Cube"];
ob.modifiers.new("Solid","SOLIDIFY").use_flat_faces=true;
ob.modifiers.new("Skinning","ARMATURE").use_multi_modifier=true;
ob.modifiers.new("Warp","WARP").invert_vertex_group=true;
"#,
        r#"
const m=D.objects["Cube"].modifiers;
return [m.Solid.use_flat_faces,m.Solid.use_flip_normals,m.Skinning.use_multi_modifier,m.Warp.invert_vertex_group];
"#,
    );
    assert_eq!(actual, json!([true, false, true, true]));
}

#[test]
fn rna_persistence_driver_target_fallback() {
    let actual = roundtrip(
        r#"
const ob=D.objects["Cube"], fc=ob.driver_add("location",0);
const target=fc.driver.variables.new().targets[0];
target.fallback_value=.125; target.use_fallback_value=true;
"#,
        r#"
const t=D.objects["Cube"].animation_data.drivers[0].driver.variables[0].targets[0];
return [t.fallback_value,t.use_fallback_value,t.rna_type.identifier];
"#,
    );
    compare(&actual, &json!([0.125, true, "DriverTarget"]), "driver fallback");
}

#[test]
fn rna_persistence_aperture_blades_coercion() {
    let actual = roundtrip(
        r#"
const dof=D.cameras["Camera"].dof;
dof.aperture_blades=2;
if(dof.aperture_blades!==3)throw new Error("expected at least three blades");
dof.aperture_blades=2;
if(dof.aperture_blades!==0)throw new Error("expected circular aperture");
dof.aperture_blades=1;
"#,
        r#"const d=D.cameras["Camera"].dof; return [d.aperture_blades,d.rna_type.identifier];"#,
    );
    compare(&actual, &json!([3, "CameraDOFSettings"]), "camera aperture");
}

#[test]
fn rna_persistence_child_of_nested_sequence_uses_columns() {
    let actual = roundtrip(
        r#"
const c=D.objects["Cube"].constraints.new("CHILD_OF");
c.inverse_matrix=[[1,0,0,.125],[0,1,0,0],[0,0,1,0],[0,0,0,1]];
"#,
        r#"return D.objects["Cube"].constraints[0].inverse_matrix;"#,
    );
    compare(&actual, &json!([[1,0,0,0],[0,1,0,0],[0,0,1,0],[0.125,0,0,1]]), "Child Of matrix");
}

#[test]
fn rna_persistence_unknown_operator_poll_raises() {
    let actual = js(r#"
let reason=null;
try { bpy.ops.object.no_such_rna_operator.poll(); } catch(e) { reason=e.message; }
return [reason,bpy.ops.object.mode_set.poll(),bpy.ops.wm.save_mainfile.poll(),bpy.ops.fluid.bake_all.poll()];
"#);
    assert_eq!(
        actual,
        json!([
            "Polling operator \"bpy.ops.object.no_such_rna_operator\" error, could not be found",
            true,
            true,
            true
        ]),
    );
}

#[test]
fn rna_persistence_curve_mapping_point_and_settings() {
    let actual = roundtrip(
        r#"
const m=D.materials.new("Mapping");
m.use_fake_user=true; m.use_nodes=true;
const node=m.node_tree.nodes.new("ShaderNodeRGBCurve");
const map=node.mapping;
map.tone="FILMLIKE"; map.clip_max_x=1.25; map.black_level=[.125,.25,.5];
map.curves[0].points[0].select=true;
"#,
        r#"
const map=D.materials["Mapping"].node_tree.nodes["RGB Curves"].mapping;
const curve=map.curves[0], point=curve.points[0];
return [map.tone,map.clip_max_x,map.black_level.toArray(),point.select,point.rna_type.identifier,curve.rna_type.identifier];
"#,
    );
    compare(&actual, &json!(["FILMLIKE", 1.25, [0.125, 0.25, 0.5], true, "CurveMapPoint", "CurveMap"]), "curve mapping");
}

#[test]
fn rna_persistence_sequence_channel_name_and_number() {
    let actual = roundtrip(
        r#"C.scene.sequence_editor_create().channels[1].name="Dialogue";"#,
        r#"const ch=C.scene.sequence_editor.channels["Dialogue"];return [ch.name,ch.number,ch.rna_type.identifier];"#,
    );
    compare(&actual, &json!(["Dialogue", 1, "SequenceTimelineChannel"]), "timeline channel");
}

#[test]
fn rna_persistence_strip_color_and_channel_overlap() {
    let actual = roundtrip(
        r#"
const strips=C.scene.sequence_editor_create().strips;
const a=strips.new_effect("A","COLOR",{channel:1,frame_start:1,length:24});
strips.new_effect("B","COLOR",{channel:2,frame_start:1,length:24});
a.color_tag="COLOR_09";
a.channel=2;
a.left_handle=-2;
"#,
        r#"const a=C.scene.sequence_editor.strips["A"];return [a.color_tag,a.channel,a.left_handle,a.right_handle];"#,
    );
    compare(&actual, &json!(["COLOR_09", 3, -2, 25]), "strip timeline");
}

#[test]
fn rna_persistence_motion_path_adjusts_frame_range() {
    let actual = roundtrip(
        r#"
const p=D.objects["Cube"].animation_visualization.motion_path;
p.frame_end=25;
p.frame_start=30;
p.frame_before=8;
p.frame_after=12;
p.frame_step=3;
"#,
        r#"const p=D.objects["Cube"].animation_visualization.motion_path;
return [p.frame_start,p.frame_end,p.frame_before,p.frame_after,p.frame_step];"#,
    );
    compare(&actual, &json!([30, 31, 8, 12, 3]), "motion path");
}

#[test]
fn rna_persistence_collision_and_force_damping_use_distinct_fields() {
    let actual = roundtrip(
        r#"
const o=D.objects["Cube"], m=o.modifiers.new("Collider","COLLISION");
m.settings.damping=.25;
o.field.damping=.75;
"#,
        r#"const o=D.objects["Cube"], c=o.modifiers["Collider"].settings;
return [c.damping,o.collision.damping,o.field.damping,c.rna_type.identifier];"#,
    );
    compare(&actual, &json!([0.25, 0.25, 0.75, "CollisionSettings"]), "collision damping");
}

#[test]
fn rna_persistence_linked_lattice_resize_preserves_deformation() {
    let actual = roundtrip(
        r#"
const lattice=D.lattices.new("Grid"), ob=D.objects.new("Deform",lattice);
C.scene.collection.objects.link(ob);
lattice.points[0].co_deform=[-.375,-.5,-.5];
lattice.points_u=3;
"#,
        r#"const l=D.lattices["Grid"];return [l.points_u,l.points[0].co.toArray(),l.points[0].co_deform.toArray(),l.points[1].co_deform.toArray()];"#,
    );
    compare(&actual, &json!([3, [-0.5,-0.5,-0.5], [-0.375,-0.5,-0.5], [0.0625,-0.5,-0.5]]), "linked lattice");
}

#[test]
fn rna_persistence_cursor_rotation_mode_preserves_orientation() {
    let actual = roundtrip(
        r#"
const c=C.scene.cursor;
c.rotation_quaternion=[1,.125,.125,.125];
c.matrix=[[0,1,0,0],[-1,0,0,0],[0,0,1,0],[4,5,6,1]];
c.rotation_mode="QUATERNION";
"#,
        r#"const c=C.scene.cursor;return [c.rotation_mode,c.matrix[0][1],c.matrix[1][0],Array.from(c.location)];"#,
    );
    compare(&actual, &json!(["QUATERNION", -1, 1, [4, 5, 6]]), "cursor rotation mode");
}

#[test]
fn rna_persistence_cursor_matrix_and_parent_inverse() {
    let actual = roundtrip(
        r#"
const cols=[[0,1,0,0],[-1,0,0,0],[0,0,1,0],[4,5,6,1]];
C.scene.cursor.matrix=cols;
D.objects["Cube"].matrix_parent_inverse=cols;
"#,
        r#"const c=C.scene.cursor, m=c.matrix,n=D.objects["Cube"].matrix_parent_inverse;
return [m[0][1],m[1][0],Array.from(c.location),n[0][3],n[1][0]];"#,
    );
    compare(&actual, &json!([-1, 1, [4, 5, 6], 4, 1]), "matrix columns");
}

#[test]
fn rna_persistence_interface_index_and_material_blend_compatibility() {
    let actual = roundtrip(
        r#"
const t=D.node_groups.new("Active", "GeometryNodeTree");
t.interface.new_socket("First"); t.interface.new_socket("Second");
t.interface.active_index=1;
const m=D.materials.new("Blended"); m.blend_method="BLEND";
"#,
        r#"const i=D.node_groups["Active"].interface, m=D.materials["Blended"];
return [i.active_index,i.active.name,m.blend_method,m.surface_render_method];"#,
    );
    compare(&actual, &json!([1, "Second", "BLEND", "BLENDED"]), "interface/material");
}

#[test]
fn rna_persistence_disabled_socket_is_only_addressable_by_index() {
    let actual = js(r#"
const m=D.materials.new("Sockets");m.use_nodes=true;
const sockets=m.node_tree.nodes["Principled BSDF"].inputs;
const index=Array.from(sockets).findIndex(s=>s.name==="Weight");
if(index<0) throw Error("missing Weight socket");
const s=sockets[index];
return [sockets.get("Weight"),sockets["Weight"]===undefined,s.name,s.enabled,s.is_icon_visible,s.label,s.bl_label,s.rna_type.identifier,s.inferred_structure_type];
"#);
    assert_eq!(actual, json!([null, true, "Weight", false, false, "Weight", "Float", "NodeSocketFloat", "DYNAMIC"]));
}

#[test]
fn rna_persistence_keying_builtin_runtime_properties() {
    let actual = js(r#"
const k=C.scene.keying_sets_all.get("BUILTIN_KSI_VisualLoc");
const before=k.use_insertkey_visual;
k.use_insertkey_visual=false;
return [before,k.use_insertkey_visual,k.type_info.rna_type.identifier,k.name??null,k.paths.active_index];
"#);
    assert_eq!(actual,json!([true,false,"BUILTIN_KSI_VisualLoc",null,0]));
}

#[test]
fn rna_persistence_geometry_socket_structure_and_visibility() {
    let actual = js(r#"
const nt=D.node_groups.new("Structures","GeometryNodeTree");
const cube=nt.nodes.new("GeometryNodeMeshCube");
const uv=cube.outputs["UV Map"];
const before=uv.is_icon_visible;
uv.hide=true;
return [cube.inputs["Size"].inferred_structure_type,uv.inferred_structure_type,before,uv.is_icon_visible];
"#);
    assert_eq!(actual,json!(["SINGLE","FIELD",true,false]));
}

#[test]
fn rna_persistence_transform_orientation_slot_usage() {
    let actual = roundtrip(
        r#"
const slot=C.scene.transform_orientation_slots[1];
slot.type="LOCAL"; slot.use=false;
if(slot.type!=="DEFAULT")throw new Error("disabled slot did not inherit orientation");
slot.use=true;
"#,
        r#"const slot=C.scene.transform_orientation_slots[1];return [slot.use,slot.type];"#,
    );
    assert_eq!(actual,json!([true,"LOCAL"]));
}

#[test]
fn rna_persistence_unified_paint_brush_size() {
    let actual = roundtrip(
        r#"
const ups=C.scene.tool_settings.image_paint.unified_paint_settings;
ups.unprojected_size=.5;
ups.size=ups.size*2;
ups.strength=.75;
"#,
        r#"
const ups=C.scene.tool_settings.image_paint.unified_paint_settings;
return [ups.unprojected_size,ups.strength,ups.rna_type.identifier];
"#,
    );
    compare(&actual, &json!([1.0, 0.75, "UnifiedPaintSettings"]), "unified paint");
}

#[test]
fn parity_apimesh_camera_constraint_settings() {
    let actual = js(r#"
const camera=D.cameras.new("Tracking Camera"), target=D.objects.new("Camera Target",camera);
const owner=D.objects.new("Track Owner",null);
C.scene.collection.objects.link(owner); C.scene.collection.objects.link(target);
camera.sensor_fit="VERTICAL";
camera.angle=1.1;
const bg=camera.background_images.new();
bg.alpha=.3; bg.frame_method="CROP";
const follow=owner.constraints.new("FOLLOW_TRACK");
follow.camera=target; follow.frame_method="CROP"; follow.track="Marker";
return {lens:camera.lens,angleX:camera.angle_x,
        background:[bg.alpha,bg.scale,bg.frame_method],
        follow:[follow.camera.name,follow.frame_method,follow.track]};
"#);
    compare(
        &actual,
        &json!({
            "lens":19.57249641418457,"angleX":1.487140417098999,
            "background":[0.3,1.0,"CROP"],"follow":["Camera Target","CROP","Marker"]
        }),
        "camera and constraint",
    );
}

#[test]
fn parity_apimesh_pose_basis_and_selection_sets() {
    let actual = js(r#"
const arm=D.armatures.new("Bones"), rig=D.objects.new("Rig",arm);
C.scene.collection.objects.link(rig); C.view_layer.objects.active=rig;
bpy.ops.object.mode_set({mode:"EDIT"});
const root=arm.edit_bones.new("Root");root.head=[0,0,0];root.tail=[0,1,0];
bpy.ops.object.mode_set({mode:"OBJECT"});
const bone=rig.pose.bones["Root"];bone.rotation_mode="XYZ";
bone.matrix_basis=[[0,-3,0,1],[2,0,0,2],[0,0,4,3],[0,0,0,1]];
const set=rig.selection_sets.add();set.name="Primary";set.is_selected=true;
set.bone_ids.add().name="Root";rig.active_selection_set=0;
return {basis:bone.matrix_basis.toArray(), location:bone.location.toArray(),
        selected:rig.selection_sets[0].is_selected, bones:rig.selection_sets[0].bone_ids.keys(),
        active:rig.active_selection_set};
"#);
    compare(
        &actual,
        &json!({
            "basis":[[0,-3,0,1],[2,0,0,2],[0,0,4,3],[0,0,0,1]],
            "location":[1,2,3],"selected":true,"bones":["Root"],"active":0
        }),
        "pose bone and selection sets",
    );
}

#[test]
fn parity_apimesh_curve_data_authoring() {
    let actual = js(r#"
const cu=D.curves.new("Outline","CURVE");
cu.dimensions="3D";
const s=cu.splines.new("POLY");s.points.add(1);
s.points[0].co=[0,0,0,1];s.points[1].co=[4,6,0,1];
s.points[0].radius=1;s.points[1].radius=1;
const before=[cu.texspace_location,cu.texspace_size].map(v=>Array.from(v));
cu.transform([[2,0,0,1],[0,2,0,2],[0,0,2,3],[0,0,0,1]]);
const changed=cu.validate_material_indices();
const text=D.curves.new("Text","FONT");text.body="Aé";
text.text_boxes[0].width=3;text.body_format[1].use_bold=true;
return {before,point:Array.from(s.points[1].co),radius:s.points[1].radius,
        changed,material:s.material_index,text:[text.body_format.length,text.body_format[1].use_bold,text.text_boxes[0].width]};
"#);
    compare(
        &actual,
        &json!({
            "before":[[2,3,0],[3,4,1]], "point":[9,14,3,1], "radius":2.0,
            "changed":false,"material":0,"text":[2,true,3.0]
        }),
        "legacy curve and text",
    );
}

#[test]
fn parity_apimesh_color_domains_and_lattice_transform() {
    let actual = js(r#"
const h=D.hair_curves.new("Hair");h.add_curves([2]);
const colors=h.color_attributes, bytes=colors.new("Ink","BYTE_COLOR","CURVE");
const init=Array.from(bytes.data[0].color_srgb);
bytes.data[0].color_srgb=[1,.5,0,1];
colors.active=bytes;
const values=Array.from(bytes.data[0].color_srgb);
const l=D.lattices.new("Grid"), prev=Array.from(l.points[0].co_deform);
l.transform([[1,0,0,1],[0,1,0,2],[0,0,1,3],[0,0,0,1]]);
const after=Array.from(l.points[0].co_deform);
return {init, values, active:colors.active.name, offset:after.map((a,i)=>a-prev[i])};
"#);
    compare(
        &actual,
        &json!({
            "init":[1.,1.,1.,1.], "values":[1.,0.501960814,0.,1.],"active":"Ink","offset":[1.,2.,3.]
        }),
        "curves colors and lattice",
    );
}

#[test]
fn parity_apimesh_topology_normals() {
    let actual = js(r#"
const mesh=D.meshes.new('Asymmetric');
mesh.from_pydata([[0,0,0],[2,0,0],[2,1,.3],[0,1,0],[.25,-.3,1.2],[3.5,.2,.75]],[[4,5]],[[0,1,2,3],[1,0,4]]);
mesh.polygons[0].use_smooth=true;
const normals=Array.from(mesh.polygon_normals,n=>n.vector.toArray());
const triangles=Array.from(mesh.loop_triangles,t=>[t.polygon_index,t.area]);
const groups=mesh.calc_smooth_groups();
mesh.set_sharp_from_angle(.4);mesh.split_faces();
return {normals,triangles,groups,split:[mesh.vertices.length,mesh.edges.length,mesh.polygons.length]};
"#);
    compare(
        &actual,
        &json!({
            "normals":[[-0.07396705449,-0.14793410897,0.98622733355],[0.0,0.97014254332,0.24253563583]],
            "triangles":[[0,1.0440306664],[0,1.0111874342],[1,1.2369316816]],
            "groups":[[1,2],2],"split":[8,8,2]
        }),
        "mesh",
    );
}

#[test]
fn parity_apimesh_evaluated_cages_follow_edits_without_changing_acquired_meshes() {
    let actual = js(r#"
const first = D.objects.get("Cube");
const secondMesh = first.data.copy();
const second = D.objects.new("Other cube", secondMesh);
C.collection.objects.link(second);
const firstSubsurf = first.modifiers.new("Subdivision", "SUBSURF");
const secondSubsurf = second.modifiers.new("Subdivision", "SUBSURF");
firstSubsurf.levels = secondSubsurf.levels = 1;
second.keyframe_insert('modifiers["Subdivision"].levels', {frame:1});
secondSubsurf.levels = 2;
second.keyframe_insert('modifiers["Subdivision"].levels', {frame:2});
C.scene.frame_set(1);
const depsgraph = C.evaluated_depsgraph_get();
const temp = first.evaluated_get(depsgraph).to_mesh();
const other = second.evaluated_get(depsgraph).data;
const initial = [temp.vertices.length, other.vertices.length];
firstSubsurf.levels = 2;
const changed = first.evaluated_get(C.evaluated_depsgraph_get()).data.vertices.length;
C.scene.frame_set(2);
const next = second.evaluated_get(C.evaluated_depsgraph_get()).data.vertices.length;
return [initial, changed, next, temp.vertices.length];
"#);
    assert_eq!(actual, json!([[26, 26], 98, 98, 26]));
}

#[test]
fn getting_the_same_deferred_graph_keeps_evaluated_mesh_handles_live() {
    let actual = js(r#"
const object = D.objects.get("Cube");
C.evaluated_depsgraph_get();
object.data.vertices[0].co.z = 0.125;
const graph = C.evaluated_depsgraph_get();
const evaluated = object.evaluated_get(graph);
const mesh = evaluated.data;
const polygons = mesh.polygons;
const counts = [polygons.length, mesh.vertices.length];
const vertex = mesh.vertices[0];
const again = object.evaluated_get(C.evaluated_depsgraph_get());
const same = [again === evaluated, again.data === mesh, again.data.polygons === polygons,
  polygons.length === counts[0], Object.keys(evaluated).length];
const originalZ = vertex.co.z;
object.data.vertices[0].co.z = 0.25;
C.view_layer.update();
const next = object.evaluated_get(graph).data;
let removed;
try { void polygons.length; } catch (error) { removed = error.code; }
return [same, counts, next !== mesh, next.vertices.length, originalZ, next.vertices[0].co.z, removed];
"#);
    assert_eq!(actual, json!([[true, true, true, true, 0], [6, 8], true, 8, 0.125, 0.25, "RNA_REMOVED"]));
}

#[test]
fn explicit_graph_update_reads_latest_positions_without_changing_a_temporary_mesh() {
    let actual = js(r#"
const object = D.objects.get("Cube");
const graph = C.evaluated_depsgraph_get();
const before = object.evaluated_get(graph).to_mesh();
const z = before.vertices[0].co.z;
const edited = [];
for (const delta of [0.25, 0.5]) {
    object.data.vertices[0].co.z = z + delta;
    graph.update();
    const current = object.evaluated_get(graph).data;
    edited.push(current.vertices[0].co.z - z, current.vertices[1].co.z === before.vertices[1].co.z);
}
return [edited, before.vertices[0].co.z === z];
"#);
    assert_eq!(actual, json!([[0.25, true, 0.5, true], true]));
}

#[test]
fn temporary_evaluated_mesh_columns_survive_until_cleared_or_replaced() {
    let actual = js(r#"
const object = D.objects.get("Cube");
const evaluated = object.evaluated_get(C.evaluated_depsgraph_get());
const first = evaluated.to_mesh();
const second = object.evaluated_get(C.evaluated_depsgraph_get()).to_mesh();
const isRemoved = m => {
  try { m.vertices[0].co.z; return false; }
  catch (e) { return e instanceof ReferenceError; }
};
const replaced = isRemoved(first);
const count = second.vertices.length;
evaluated.to_mesh_clear();
const third = evaluated.to_mesh();
return [replaced, isRemoved(second), count, third.vertices[0].co.z === object.data.vertices[0].co.z];
"#);
    assert_eq!(actual, json!([true, true, 8, true]));
}

#[test]
fn polygon_vertex_layout_is_rebound_after_topology_replacement() {
    let actual = js(r#"
const mesh = D.meshes.new("ReplaceFaces");
const vertices = [[0,0,0],[1,0,0],[0,1,0],[0,0,1]];
mesh.from_pydata(vertices, [], [[0,1,2]]);
const before = mesh.polygons[0].vertices;
mesh.from_pydata(vertices, [], [[2,3,1],[0,3,2]]);
return [before, mesh.polygons[0].vertices, mesh.polygons[1].vertices];
"#);
    assert_eq!(actual, json!([[0,1,2],[2,3,1],[0,3,2]]));
}

#[test]
fn undeformed_mesh_reads_pin_original_position_and_uv_pages() {
    let actual = js(r#"
const object = D.objects.get("Cube"), authored = object.data;
const a = C.evaluated_depsgraph_get();
const before = object.evaluated_get(a).to_mesh();
const firstZ = authored.vertices[0].co.z;
const firstUv = authored.uv_layers.active.data[0].uv.x;
authored.vertices[0].co.z = firstZ + 0.25;
authored.uv_layers.active.data[0].uv.x = firstUv + 0.125;
const b = C.evaluated_depsgraph_get();
const current = object.evaluated_get(b).data;
return [before.vertices[0].co.z === firstZ, before.uv_layers.active.data[0].uv.x === firstUv,
  current.vertices[0].co.z === firstZ + 0.25, current.uv_layers.active.data[0].uv.x === firstUv + 0.125,
  current.polygons[0].vertices.length === authored.polygons[0].vertices.length &&
  current.polygons[0].vertices[1] === authored.polygons[0].vertices[1]];
"#);
    assert_eq!(actual, json!([true, true, true, true, true]));
}

#[test]
fn evaluated_packed_columns_fill_the_requested_view_without_mutating_the_cage() {
    let actual = js(r#"
const cube = D.objects.get("Cube");
cube.modifiers.new("Sub", "SUBSURF").levels = 1;
const evaluated = cube.evaluated_get(C.evaluated_depsgraph_get()).data;
const n = evaluated.vertices.length, m = evaluated.edges.length;
const vertices = new Float32Array(n*3+2); vertices[0]=123;vertices[vertices.length-1]=321;
const view=vertices.subarray(1,vertices.length-1);
evaluated.vertices.foreach_get("co",view);
const edges=new Int32Array(m*2);
evaluated.edges.foreach_get("vertices",edges);
const ob= cube.evaluated_get(C.evaluated_depsgraph_get());
const temporary=ob.to_mesh();
const first=temporary.vertices[0].co.x;
const written=view[0]===first;
view[0]=100;
const unchanged=temporary.vertices[0].co.x===first && evaluated.vertices[0].co.x===first;
let short=false;
try { evaluated.vertices.foreach_get("co",new Float32Array(n*3-1)); }
catch (e) { short=e instanceof RangeError; }
return [vertices[0]===123 && vertices[vertices.length-1]===321,
        n===26 && m===48, edges[0]===evaluated.edges[0].vertices[0], written, unchanged, short];
"#);
    assert_eq!(actual, json!([true, true, true, true, true, true]));
}

#[test]
fn evaluated_topology_preserves_attributes_after_lazy_edge_reads() {
    let actual = js(r#"
bpy.ops.mesh.primitive_uv_sphere_add({segments:16,ring_count:8});
const obj=C.object, mesh=obj.data;
mesh.materials.append(D.materials.new("A"));
mesh.materials.append(D.materials.new("B"));
mesh.polygons.forEach((face,i)=>{face.material_index=i%2;face.use_smooth=i%3===0;});
const modifier=obj.modifiers.new("Displace","DISPLACE");
modifier.strength=0.2;
const e=obj.evaluated_get(C.evaluated_depsgraph_get()).data;
const n=e.vertices.length;
const attr=e.attributes;
return [n,e.edges.length,attr.length];
"#);
    assert_eq!(actual, json!([114, 240, 13]));
}

#[test]
fn parity_apimesh_hair_mutation_and_normals() {
    let actual = js(r#"
const hair=D.hair_curves.new('Hair');
hair.add_curves([3,2]);hair.set_types('POLY');
hair.position_data.foreach_set('vector',new Float32Array([0,0,0,1,0,0,1,1,0,0,0,1,1,0,1]));
const normals=Array.from(hair.normals,x=>x.vector.toArray());
hair.reorder_curves([1,0]);hair.resize_curves([3],{indices:[0]});
const resized=Array.from(hair.position_data,x=>x.vector.toArray());
hair.remove_curves({indices:[0]});hair.add_curves([2]);
return {normals,resized,offsets:Array.from(hair.curve_offset_data,x=>x.value)};
"#);
    compare(
        &actual,
        &json!({
            "normals":[[0,-1,0],[0.707106769,-0.707106829,0],[1,0,0],[0,-1,0],[0,-1,0]],
            "resized":[[0,0,1],[1,0,1],[0,0,0],[0,0,0],[1,0,0],[1,1,0]],"offsets":[0,3,5],
        }),
        "curves",
    );
}

#[test]
fn edit_bone_connect_before_parent_snaps_to_parent_tail() {
    let actual = js(r#"
const arm=D.armatures.new('Rig'), rig=D.objects.new('Rig',arm);
C.scene.collection.objects.link(rig); C.view_layer.objects.active=rig;
bpy.ops.object.mode_set({mode:'EDIT'});
const root=arm.edit_bones.new('Root'); root.head=[0,0,0]; root.tail=[1,2,0];
const child=arm.edit_bones.new('Child'); child.head=[0,1,0]; child.tail=[1,3,0];
child.use_connect=true;
child.parent=root;
bpy.ops.object.mode_set({mode:'OBJECT'});
const bone=arm.bones.get('Child');
return [bone.use_connect,bone.parent.name,bone.head_local.toArray(),bone.tail_local.toArray()];
"#);
    compare(&actual, &json!([true, "Root", [1, 2, 0], [1, 3, 0]]), "connected child");
}

#[test]
fn moving_connected_edit_bone_head_preserves_the_joint() {
    let actual = js(r#"
const arm=D.armatures.new('Arm'), rig=D.objects.new('Rig',arm);
C.scene.collection.objects.link(rig); C.view_layer.objects.active=rig;
bpy.ops.object.mode_set({mode:'EDIT'});
const root=arm.edit_bones.new('Root');
const child=arm.edit_bones.new('Child'); child.tail=[0,2,0];
const sibling=arm.edit_bones.new('Sibling'); sibling.tail=[1,2,0];
for (const bone of [child,sibling]) { bone.parent=root; bone.use_connect=true; }
child.head=[1,1,0];
return [Array.from(root.tail),Array.from(child.head),Array.from(sibling.head),Array.from(child.tail)];
"#);
    assert_eq!(actual, json!([[1, 1, 0], [1, 1, 0], [1, 1, 0], [0, 2, 0]]));
}

#[test]
fn edit_bone_pose_order_and_channel_data_survive_reparenting() {
    let actual = roundtrip(r#"
const arm=D.armatures.new('Arm'), rig=D.objects.new('Rig',arm);
const shared=D.objects.new('Shared',arm);
D.scenes.new('Other').collection.objects.link(shared);
C.scene.collection.objects.link(rig); C.view_layer.objects.active=rig;
bpy.ops.object.mode_set({mode:'EDIT'});
const a=arm.edit_bones.new('A'), b=arm.edit_bones.new('B');
const c=arm.edit_bones.new('A'), d=arm.edit_bones.new('D');
b.parent=a; d.parent=b;
const channel=shared.pose.bones.get('B');
channel.location=[1,2,3];
channel.constraints.new('COPY_LOCATION').name='Kept';
c.parent=a;
b.parent=c;
try { a.parent=d; } catch (_) {}
try { b.tail=[0,1e300,0]; } catch (_) {}
if (a.parent || b.tail[1] !== 1) throw Error('invalid edit changed the rig');
if (shared.pose.bones.get('B').parent.name !== 'A.001') throw Error('stale pose');
bpy.ops.object.mode_set({mode:'OBJECT'});
"#, r#"
const rig=D.objects.get('Rig'), shared=D.objects.get('Shared');
const channel=shared.pose.bones.get('B');
const names=bones=>Array.from(bones,b=>b.name);
return [names(rig.data.bones),names(rig.pose.bones),names(shared.pose.bones),
  channel.parent.name,Array.from(channel.location),channel.constraints[0].name];
"#);
    let order = json!(["A", "A.001", "B", "D"]);
    assert_eq!(actual, json!([order, order, order, "A.001", [1, 2, 3], "Kept"]));
}

#[test]
fn pose_bone_rename_updates_shared_rigs_and_constraint_targets() {
    let actual = js(r#"
const arm=D.armatures.new('Armature'), rig=D.objects.new('Rig',arm);
const scene=C.scene.collection;
scene.objects.link(rig); C.view_layer.objects.active=rig;
bpy.ops.object.mode_set({mode:'EDIT'});
const a=arm.edit_bones.new('Original'); a.head=[0,0,0]; a.tail=[0,1,0];
const b=arm.edit_bones.new('Occupied'); b.head=[0,1,0]; b.tail=[0,2,0]; b.parent=a;
bpy.ops.object.mode_set({mode:'OBJECT'});
const duplicate=D.objects.new('Other rig',arm); scene.objects.link(duplicate);
const con=D.objects.get('Cube').constraints.new('COPY_LOCATION');
con.target=duplicate; con.subtarget='Original';
const original=rig.pose.bones.get('Original');
original.name='Occupied';
const shared=[original.name,arm.bones.get('Occupied.001')?.name,rig.pose.bones.get('Original')===null,
  duplicate.pose.bones.get('Occupied').parent.name,con.subtarget];
for (const object of C.view_layer.objects) object.select_set(object===rig);
bpy.ops.object.duplicate();
const copy=C.view_layer.objects.active;
const copied=copy.pose.bones.get('Occupied.001');
copied.name='Renamed copy';
return {shared,copied:[copy.data.bones.get('Renamed copy').name,copied.bone.name,original.name]};
"#);
    compare(&actual, &json!({
        "shared":["Occupied.001", "Occupied.001", true, "Occupied.001", "Occupied.001"],
        "copied":["Renamed copy", "Renamed copy", "Occupied.001"],
    }), "renamed bone");
}

#[test]
fn node_links_new_replaces_single_input_and_keeps_its_socket_owner() {
    let actual = js(r#"
const tree=D.node_groups.new('Graph','ShaderNodeTree');
const a=tree.nodes.new('ShaderNodeValue'); a.name='A';
const b=tree.nodes.new('ShaderNodeValue'); b.name='B';
const m=tree.nodes.new('ShaderNodeMath');
tree.links.new(a.outputs[0],m.inputs[0]);
tree.links.new(b.outputs[0],m.inputs[0]);
return [a.outputs[0].node.name,b.outputs[0].node.name,
  Array.from(tree.links,l=>[l.from_node.name,l.to_node.name]),
  a.outputs[0].is_linked,b.outputs[0].is_linked];
"#);
    compare(&actual, &json!(["A", "B", [["B", "Math"]], false, true]), "verified shader link");
}

#[test]
fn parity_apimesh_bbone_segment() {
    let actual = js(r#"
const arm=D.armatures.new('Rig'), rig=D.objects.new('Rig',arm);
C.scene.collection.objects.link(rig);C.view_layer.objects.active=rig;
bpy.ops.object.mode_set({mode:'EDIT'});
const root=arm.edit_bones.new('Root');root.head=[.2,.1,0];root.tail=[.3,1.6,.5];root.roll=.45;
root.bbone_segments=3;root.bbone_curveinx=.23;root.bbone_curveoutz=.19;
const child=arm.edit_bones.new('Child');child.head=root.tail;child.tail=[.5,2.8,1.1];child.parent=root;child.use_connect=true;child.roll=-.3;
bpy.ops.object.mode_set({mode:'OBJECT'});
const pose=rig.pose.bones.get('Root');pose.rotation_mode='XYZ';pose.rotation_euler=[.13,.25,-.27];pose.bbone_curveoutx=.3;
const t=pose.bbone_segment_matrix(1,{rest:true}).toArray();
return {tail:pose.tail.toArray(),rest:t, index:pose.bbone_segment_index([.2,.9,.2])};
"#);
    compare(
        &actual,
        &json!({
            "tail":[0.8018714786,1.49625659,0.4452171028],
            "rest":[[0.9681142569,-0.00147709996,-0.2505047321,0.1001734361],[-0.0148865655,0.9978761673,-0.06341539323,0.521884203],[0.2500663698,0.0651224926,0.9660361409,0.02255023085],[0,0,0,1]],
            "index":[1,0.55378472805],
        }),
        "pose",
    );
}

#[test]
fn parity_apimesh_playback_ranges_and_keyframe_translation() {
    let actual = js(r#"
const object=D.objects.get('Cube');const action=D.actions.new('Motion');
const empty=action.is_empty;
object.animation_data_create().action=action;
const f=action.fcurve_ensure_for_datablock(object,'location',{index:1});
const first=f.keyframe_points.insert(2.25,1.5);first.interpolation='LINEAR';f.keyframe_points.insert(6.75,3.2);
const k=f.keyframe_points[0];k.handle_left_type='FREE';k.handle_right_type='FREE';k.handle_left=[1,1.2];k.handle_right=[3.25,1.8];k.co_ui=[2.5,1.75];
const points=[k.co.toArray(),k.handle_left.toArray(),k.handle_right.toArray()];
const curve=f.range().toArray(),sample=f.evaluate(4);
action.frame_range=[1.25,10.5];
return {empty,points,curve,sample,manual:action.frame_range.toArray(),auto:action.curve_frame_range.toArray()};
"#);
    compare(
        &actual,
        &json!({
            "empty":true,"points":[[2.5,1.75],[1.25,1.45],[3.5,2.05]],"curve":[2.5,6.75],
            "sample":2.2617647648,"manual":[1.25,10.5],"auto":[2.5,6.75],
        }),
        "animation",
    );
}

#[test]
fn rna_persistence_evaluated_writes_stay_in_the_graph() {
    let actual = js(r#"
const original=C.view_layer;
const other=C.scene.view_layers.new("Other");
const graph=C.evaluated_depsgraph_get();
const ev=graph.objects.get("Cube"), originalName=ev.original.name;
let renameError=null;
try { ev.name="Mutated"; } catch(e) { renameError=e.code; }
ev["custom"]=7;
graph.scene_eval.render.resolution_x=64;
graph.view_layer_eval.name="Mutated Layer";
return [other.depsgraph===null,graph.view_layer===original,
        graph.view_layer_eval!==original,graph.view_layer_eval.name,original.name,
        graph.scene_eval.camera===graph.objects.get("Camera"),
        ev.is_evaluated,ev.original===D.objects["Cube"],ev.name===originalName,
        renameError,ev.get("custom"),ev.original.get("custom"),
        graph.scene_eval.render.resolution_x,C.scene.render.resolution_x];
"#);
    assert_eq!(actual,json!([true,true,true,"Mutated Layer","ViewLayer",true,true,true,true,
        "RNA_READ_ONLY",7,null,64,1920]));
}

#[test]
fn rna_persistence_evaluated_id_dependencies_precede_object_data() {
    let actual = js(r#"
const data=D.meshes.new("Child Data");
const child=D.objects.new("Child",data);
 const parent=D.objects.new("Dependency",null);
 const unlinked=D.objects.new("Unlinked",null);
 C.scene.collection.objects.link(child);
 child.parent=parent;
 const graph=C.evaluated_depsgraph_get();
 const direct=child.evaluated_get(graph).original===child;
 const indirect=parent.evaluated_get(graph).original===parent;
 const outside=unlinked.evaluated_get(graph)===unlinked;
 return [direct,indirect,outside,graph.ids.map(id=>id.name).filter(name=>["Child","Child Data","Dependency"].includes(name))];
"#);
    assert_eq!(actual,json!([true,true,true,["Child","Dependency","Child Data"]]));
}
