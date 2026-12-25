use crate::{HandlerRegistry, SessionState};
use ba_core::dom::{NativeEngine, ResetSpec};
use ba_protocol::BaConfig;
use ba_spec::SpecRegistry;
use serde_json::{Value, json};

fn js(code: &str) -> Value {
    let mut engine = NativeEngine::from_bytes(
        &ResetSpec {
            factory: true,
            ..Default::default()
        }
        .encode()
        .unwrap(),
    )
    .unwrap();
    let result = HandlerRegistry::new()
        .dispatch(
            "script.run",
            &json!({"code":code}),
            &mut engine,
            &mut SessionState::new("parity-apimesh"),
            &mut BaConfig::default(),
            &SpecRegistry::load_all(),
        )
        .unwrap();
    result["result"].clone()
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
fn rna_persistence_evaluated_view_layer_and_read_only_records() {
    let actual = js(r#"
const original=C.view_layer;
const other=C.scene.view_layers.new("Other");
const graph=C.evaluated_depsgraph_get();
const ev=graph.objects.get("Cube"), originalName=ev.original.name;
const refusals=[];
for(const write of [
  ()=>{ev.name="Mutated";},
  ()=>{ev["custom"]=7;},
  ()=>{graph.scene_eval.render.resolution_x=3;},
  ()=>{graph.view_layer_eval.name="Mutated Layer";},
]){
  try{write();refusals.push(null);}catch(e){refusals.push(e.code);}
}
return [other.depsgraph===null,graph.view_layer===original,
        graph.view_layer_eval!==original,graph.view_layer_eval.name,
        graph.scene_eval.camera===graph.objects.get("Camera"),
        ev.is_evaluated,ev.original===D.objects["Cube"],
        ev.original.name===originalName,refusals];
"#);
    assert_eq!(actual,json!([true,true,true,"ViewLayer",true,true,true,true,
        ["RNA_READ_ONLY","RNA_READ_ONLY","RNA_READ_ONLY","RNA_READ_ONLY"]]));
}

#[test]
fn rna_persistence_evaluated_id_dependencies_precede_object_data() {
    let actual = js(r#"
const data=D.meshes.new("Child Data");
const child=D.objects.new("Child",data);
const parent=D.objects.new("Dependency",null);
C.scene.collection.objects.link(child);
child.parent=parent;
const graph=C.evaluated_depsgraph_get();
return graph.ids.map(id=>id.name).filter(name=>["Child","Child Data","Dependency"].includes(name));
"#);
    assert_eq!(actual,json!(["Child","Dependency","Child Data"]));
}
