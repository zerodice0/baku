use crate::support::{NativeEngine, shared_engine};
use ba_commands::{HandlerRegistry, SessionState};
use ba_core::dom::Kind;
use ba_protocol::BaConfig;
use ba_spec::SpecRegistry;
use serde_json::{Value, json};

fn run(engine: &mut NativeEngine, code: &str) -> Value {
    let response = HandlerRegistry::new()
        .dispatch(
            "script.run",
            &json!({"code": code}),
            engine,
            &mut SessionState::new("rig-geometry-ops"),
            &mut BaConfig::default(),
            &SpecRegistry::load_all(),
        )
        .unwrap();
    response["result"].clone()
}

const RIG: &str = r#"
const data = D.armatures.new('Skeleton');
const rig = D.objects.new('Rig', data);
C.scene.collection.objects.link(rig);
C.view_layer.objects.active = rig;
rig.select_set(true);
const O = bpy.ops;
O.object.mode_set({mode:'EDIT'});
"#;

#[test]
fn armature_names_and_duplicate_preserve_bone_endpoints() {
    shared_engine(|engine| {
        let result = run(engine, &format!("{RIG}{}", r#"
O.armature.bone_primitive_add({name:'Root.L'});
const a = data.edit_bones.get('Root.L');
a.head = [1,0,0]; a.tail = [1,0,2];
a.select = a.select_head = a.select_tail = true;
data.edit_bones.active = a;
O.armature.duplicate_move({TRANSFORM_OT_translate:{value:[0,0,3]}});
O.armature.flip_names();
return Array.from(data.edit_bones, b=>[b.name,Array.from(b.head),Array.from(b.tail)]);
"#));
        assert_eq!(result, json!([["Root.L",[1,0,0],[1,0,2]],["Root.R.001",[1,0,3],[1,0,5]]]));
    });
}

#[test]
fn armature_symmetrize_updates_partial_parent_without_changing_active_bone() {
    shared_engine(|engine| {
        let result=run(engine,&format!("{RIG}{}",r#"
const root=data.edit_bones.new('Arm.L');
root.head=[1,0,0];root.tail=[1,0,2];root.roll=.2;
const child=data.edit_bones.new('Tip.L');
child.head=[1,0,2];child.tail=[1,0,3];child.parent=root;child.use_connect=true;
const target=data.edit_bones.new('Arm.R');
target.head=[-1,0,0];target.tail=[-1,0,2];
root.select=false;root.select_head=false;root.select_tail=true;
child.select=child.select_head=child.select_tail=true;
target.select=target.select_head=target.select_tail=false;
data.edit_bones.active=root;
O.armature.symmetrize({direction:'POSITIVE_X',copy_bone_colors:false});
const tip=data.edit_bones.get('Tip.R');
return [data.edit_bones.active.name,target.select_tail,Math.round(target.roll*1000),tip.parent.name,Array.from(tip.tail)];
"#));
        assert_eq!(result,json!(["Arm.L",true,-200,"Arm.R",[-1,0,3]]));
    });
}

#[test]
fn pose_clear_keeps_locked_location_and_scale_axes() {
    shared_engine(|engine| {
        let result = run(engine, &format!("{RIG}{}", r#"
O.armature.bone_primitive_add({name:'Root'});
O.object.mode_set({mode:'POSE'});
const bone = rig.pose.bones.get('Root');
bone.location = [2,3,4]; bone.scale = [2,3,4];
bone.lock_location = [false,true,false]; bone.lock_scale = [true,false,false];
bone.select = true;
O.pose.loc_clear(); O.pose.scale_clear();
return [Array.from(bone.location),Array.from(bone.scale)];
"#));
        assert_eq!(result, json!([[0,3,0],[2,1,1]]));
    });
}

#[test]
fn pose_clipboard_mirrors_and_blends_only_selected_bones() {
    shared_engine(|engine| {
        let result = run(engine, &format!("{RIG}{}", r#"
O.armature.bone_primitive_add({name:'Root.L'});
O.armature.bone_primitive_add({name:'Root.R'});
O.object.mode_set({mode:'POSE'});
const left=rig.pose.bones.get('Root.L'), right=rig.pose.bones.get('Root.R');
for (const b of [left,right]) {
    b.location=[.2,.4,.6]; b.rotation_quaternion=[.8,.2,.4,.6]; b.scale=[1,2,3];
}
left.select=true;right.select=false;O.pose.copy();
left.select=false;right.select=true;
O.pose.paste({flipped:true,selected_mask:true,factor:.5});
return [Array.from(left.location), Array.from(right.location), Array.from(right.rotation_quaternion)];
"#));
        for (actual, expected) in result.as_array().unwrap().iter().zip([
            &[0.2,0.4,0.6][..], &[0.,0.4,0.6], &[0.97014254,0.24253564,0.,0.],
        ]) {
            for (actual, expected) in actual.as_array().unwrap().iter().zip(expected) {
                assert!((actual.as_f64().unwrap()-expected).abs()<1e-5,"{result}");
            }
        }
    });
}

#[test]
fn pose_slide_propagate_and_paths_use_keyed_frames() {
    shared_engine(|engine| {
        let result = run(engine, &format!("{RIG}{}", r#"
O.armature.bone_primitive_add({name:'Root'});
const root=data.edit_bones.get('Root'); root.head=[0,0,0]; root.tail=[0,2,0];
O.object.mode_set({mode:'POSE'});
const bone=rig.pose.bones.get('Root'); bone.select=true;
const scene=C.scene; scene.frame_start=1; scene.frame_end=5;
bone.location=[1,2,3]; bone.keyframe_insert('location',{frame:1,group:'Root'});
bone.location=[5,10,15]; bone.keyframe_insert('location',{frame:5,group:'Root'});
const a=rig.animation_data;
const curves=a.action.layers[0].strips[0].channelbag(a.action_slot).fcurves;
for (const c of curves) for(const p of c.keyframe_points) p.interpolation='LINEAR';
scene.frame_set(3);
O.pose.breakdown({prev_frame:1,next_frame:5,channels:'LOC',axis_lock:'Y',factor:.25});
const slid=Array.from(bone.location);
O.pose.paths_calculate({bake_location:'TAILS'});
const path=bone.motion_path;
const extent=[path.frame_start,path.frame_end];
const points=Array.from(path.points, p=>Array.from(p.co));
O.pose.propagate();
const propagated=Array.from(curves,c=>c.keyframe_points[1].co[1]);
O.pose.paths_clear({only_selected:true});
return [slid,extent,points,propagated,bone.motion_path===null];
"#));
        assert_eq!(result, json!([[3,4,9],[1,6],[[1,4,3],[2,6,6],[3,8,9],[4,10,12],[5,12,15]],[3,6,9],true]));
    });
}

#[test]
fn legacy_curve_edit_keeps_unselected_radius_and_reverses_points() {
    shared_engine(|engine| {
        let result = run(engine, r#"
const O = bpy.ops;
const data = D.curves.new('Outline','CURVE');
const ob = D.objects.new('Outline',data);
C.scene.collection.objects.link(ob);C.view_layer.objects.active=ob;ob.select_set(true);
const s = data.splines.new('POLY'); s.points.add(2);
for (let i=0; i<3; ++i) {
    s.points[i].co = [i,0,0,1]; s.points[i].radius=i+1; s.points[i].select=i!==1;
}
O.object.mode_set({mode:'EDIT'});
O.curve.radius_set({radius:4}); O.curve.switch_direction();
return Array.from(s.points,p=>[p.co[0],p.radius]);
"#);
        assert_eq!(result, json!([[2,4],[1,2],[0,4]]));
    });
}

#[test]
fn legacy_curve_seeded_deselect_keeps_stock_point_mask() {
    shared_engine(|engine| {
        let result=run(engine,r#"
const d=D.curves.new('Profile','CURVE'), ob=D.objects.new('Profile',d), O=bpy.ops;
C.scene.collection.objects.link(ob); C.view_layer.objects.active=ob; ob.select_set(true);
const bez=d.splines.new('BEZIER'); bez.bezier_points.add(6);
const poly=d.splines.new('POLY'); poly.points.add(2);
O.object.mode_set({mode:'EDIT'});
for(const p of bez.bezier_points)p.select_left_handle=p.select_control_point=p.select_right_handle=true;
for(const p of poly.points)p.select=false;
O.curve.select_random({seed:11,ratio:.55,action:'DESELECT'});
return Array.from(bez.bezier_points,p=>p.select_control_point);
"#);
        assert_eq!(result,json!([false,false,false,true,false,true,false]));
    });
}

#[test]
fn legacy_draw_preserves_local_samples_and_sets_the_checker_origin() {
    shared_engine(|engine| {
        let result=run(engine,r#"
const d=D.curves.new('Ink','CURVE'), o=D.objects.new('Ink',d), O=bpy.ops;
C.scene.collection.objects.link(o); C.view_layer.objects.active=o; o.select_set(true);
o.location=[10,20,30]; d.dimensions='3D';
const paint=C.scene.tool_settings.curve_paint_settings;
paint.curve_type='POLY'; paint.use_pressure_radius=true; paint.radius_min=0; paint.radius_max=1;
O.object.mode_set({mode:'EDIT'});
O.curve.draw({stroke:[
    {location:[10,20,30],pressure:.25}, {location:[11,21,30],pressure:.5},
    {location:[12,20,31],pressure:.75}, {location:[13,21,31],pressure:1},
]});
O.curve.select_nth();
const s=d.splines[0];
return [s.type,s.use_cyclic_u,Array.from(s.points,p=>[Array.from(p.co),p.radius,p.select])];
"#);
        assert_eq!(result,json!(["POLY",false,[[[0,0,0,1],0.25,true],[[1,1,0,1],0.5,false],[[2,0,1,1],0.75,true],[[3,1,1,1],1,false]]]));
    });
}

#[test]
fn font_case_and_styles_preserve_text_box_placement() {
    shared_engine(|engine| {
        let result = run(engine, r#"
const O=bpy.ops;
O.object.text_add(); const d=C.object.data; d.body='Abc éΩ xy';
d.text_boxes[0].width=2;
O.object.mode_set({mode:'EDIT'});
O.font.select_all(); O.font.case_set({case:'UPPER'}); O.font.style_set({style:'ITALIC'});
O.font.textbox_add(); O.object.mode_set({mode:'OBJECT'});
return [d.body,Array.from(d.body_format,x=>x.use_italic),Array.from(d.text_boxes,x=>x.width),d.active_textbox];
"#);
        assert_eq!(result, json!(["ABC ÉΩ XY",[true,true,true,true,true,true,true,true,true],[2,2],2]));
    });
}

#[test]
fn font_background_cut_preserves_cancelled_paste() {
    shared_engine(|engine| {
        let result=run(engine,r#"
const O=bpy.ops;
O.object.text_add();
const d=C.object.data; d.body='Abc éΩ xy';
O.object.mode_set({mode:'EDIT'});
O.font.move({type:'TEXT_END'});
const withoutSelection=Array.from(O.font.text_cut());
O.font.select_all();
const cut=Array.from(O.font.text_cut());
const paste=Array.from(O.font.text_paste({selection:true}));
O.object.mode_set({mode:'OBJECT'});
return [withoutSelection,cut,paste,d.body];
"#);
        assert_eq!(result,json!([["CANCELLED"],["FINISHED"],["CANCELLED"],""]));
    });
}

#[test]
fn curves_attribute_fill_and_delete_keep_one_point_strand() {
    shared_engine(|engine| {
        let data=engine.create(Kind::Curves,"Hair").unwrap();
        engine.curves_add(data,&[4,3]).unwrap();
        engine.curves_attribute_set_floats(data,"position","POINT",3,&[
            0.,0.,0., 1.,1.,0., 2.,0.,0., 3.,1.,0., 4.,0.,0., 5.,1.,0., 6.,0.,0.,
        ]).unwrap();
        engine.curves_attribute_set_floats(data,"Weight","POINT",1,&[0.7;7]).unwrap();
        engine.curves_bool_attribute_set(data,".selection",false,vec![1,0,1,0,1,0,1]).unwrap();
        engine.api_curves_color_active(data,Some(1)).unwrap();
        engine.create_object("Hair",Some(data)).unwrap();
        assert_eq!(run(engine,r#"
const ob=D.objects.get('Hair'); C.view_layer.objects.active=ob; ob.select_set(true);
bpy.ops.object.mode_set({mode:'EDIT'});
return Array.from(bpy.ops.curves.attribute_set({value_float:.25}));
"#),json!(["FINISHED"]));
        assert_eq!(engine.curves_attribute_get_floats(data,"Weight",1).unwrap(),[0.25,0.7,0.25,0.7,0.25,0.7,0.25]);
        assert_eq!(run(engine,"return Array.from(bpy.ops.curves.delete());"),json!(["FINISHED"]));
        assert_eq!(engine.api_curves_offsets(data).unwrap(),[0,2,3]);
        assert_eq!(engine.curves_attribute_get_floats(data,"position",3).unwrap(),[1.,1.,0.,3.,1.,0.,5.,1.,0.]);
    });
}

#[test]
fn curves_subdivision_and_random_selection_match_stock() {
    shared_engine(|engine| {
        let data=engine.create(Kind::Curves,"Hair").unwrap();
        engine.curves_add(data,&[4,3]).unwrap();
        engine.curves_attribute_set_floats(data,"position","POINT",3,&[
            0.,0.,0., 1.,1.,0., 2.,0.,0., 3.,1.,0., 4.,0.,0., 5.,1.,0., 6.,0.,0.,
        ]).unwrap();
        engine.create_object("Hair",Some(data)).unwrap();
        run(engine,r#"
const ob=D.objects.get('Hair'); C.view_layer.objects.active=ob; ob.select_set(true);
bpy.ops.object.mode_set({mode:'EDIT'});
bpy.ops.curves.select_random({seed:0,probability:0.5});
"#);
        assert_eq!(engine.curves_int_attribute(data,".selection","POINT",1).unwrap(),[1,0,1,0,0,0,0]);
        run(engine,r#"
bpy.ops.curves.select_all({action:'SELECT'});
bpy.ops.curves.subdivide();
"#);
        let points=engine.curves_attribute_get_floats(data,"position",3).unwrap();
        assert_eq!(engine.api_curves_offsets(data).unwrap(),[0,7,12]);
        assert_eq!(&points[3..6],&[0.4375,0.5625,0.]);
    });
}

#[test]
fn curves_draw_and_convert_preserve_attached_particle_keys() {
    shared_engine(|engine| {
        let data=engine.create(Kind::Curves,"Hair").unwrap();
        engine.create_object("Hair",Some(data)).unwrap();
        run(engine,r#"
const me=D.meshes.new('Scalp'); me.from_pydata([[0,0,0],[1,0,0],[0,1,0]],[],[[0,1,2]]);
const surface=D.objects.new('Scalp',me); C.scene.collection.objects.link(surface);
"#);
        let surface=engine.find(Kind::Object,"Scalp").unwrap();
        engine.curves_set_surface(data,surface,"").unwrap();
        let result=run(engine,r#"
const O=bpy.ops, o=D.objects.get('Hair'), surface=D.objects.get('Scalp');
C.view_layer.objects.active=o; o.select_set(true);
C.scene.tool_settings.curve_paint_settings.curve_type='POLY';
O.object.mode_set({mode:'EDIT'});
O.curves.draw({use_cyclic:false,stroke:[{location:[.25,.25,0]},{location:[.25,.5,1]},{location:[.75,.5,2]}]});
O.curves.convert_to_particle_system();
O.curves.convert_to_particle_system();
return [surface.particle_systems.length,surface.particle_systems[0].name,surface.particle_systems[0].settings.type];
"#);
        assert_eq!(result,json!([1,"Hair","HAIR"]));
        let system=engine.active_particle_system(surface).unwrap().unwrap();
        let raw=engine.value(system).unwrap();
        let rows=raw.array("particles").collect::<Vec<_>>();
        assert_eq!(rows.len(),1);
        assert_eq!(rows[0].floats::<4>("fuv"),[0.5,0.25,0.25,0.]);
        assert_eq!(rows[0].array("hair").map(|key|(key.floats::<3>("co"),key.float("time"),key.float("weight"))).collect::<Vec<_>>(),
                   [([0.,0.,0.],0.,1.),([-0.25,0.,1.],50.,0.5),([-0.25,0.5,2.],100.,0.)]);
    });
}

#[test]
fn lattice_regular_grid_and_seeded_selection_match_stock() {
    shared_engine(|engine| {
        let result=run(engine,r#"
const O=bpy.ops;
const data=D.lattices.new('Grid'); const ob=D.objects.new('Grid',data);
C.scene.collection.objects.link(ob);C.view_layer.objects.active=ob;ob.select_set(true);
data.points_u=3;data.points[0].co_deform=[-0.5,-0.5,-0.2];
O.object.mode_set({mode:'EDIT'});
O.lattice.make_regular(); O.lattice.select_random({ratio:.25,seed:11});
return [Array.from(data.points[0].co_deform),Array.from(data.points,p=>p.select?'1':'0').join('')];
"#);
        assert_eq!(result,json!([[-1,-0.5,-0.5],"001001000010"]));
    });
}

#[test]
fn metaball_duplicate_move_orders_and_moves_only_copies() {
    shared_engine(|engine| {
        let result=run(engine,r#"
const O=bpy.ops; O.object.metaball_add(); const d=C.object.data;
const other=d.elements.new(); other.co=[2,1,0];
O.object.mode_set({mode:'EDIT'}); O.mball.select_all({action:'SELECT'});
O.mball.duplicate_move({TRANSFORM_OT_translate:{value:[1,2,3]}});
return Array.from(d.elements,p=>[Array.from(p.co),p.select]);
"#);
        assert_eq!(result,json!([[[0,0,0],false],[[2,1,0],false],[[3,3,3],true],[[1,2,3],true]]));
    });
}
