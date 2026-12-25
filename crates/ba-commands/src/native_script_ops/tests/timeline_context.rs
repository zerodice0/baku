use super::*;

#[test]
fn background_sequencer_changes_reassigned_effect_and_tags_selection() {
    let result=Bench::new().result(r#"
const scene=C.scene, ed=scene.sequence_editor_create();
const a=ed.strips.new_effect('A','COLOR',1,1,{length:20});
const b=ed.strips.new_effect('B','COLOR',2,7,{length:20});
const c=ed.strips.new_effect('C','COLOR',3,9,{length:8});
const effect=ed.strips.new_effect('Mix','CROSS',4,1,{input1:a,input2:b});
a.select=false;b.select=true;c.select=true;effect.select=true;ed.active_strip=effect;
const ctx={sequencer_scene:scene};
const assign=bpy.ops.sequencer.reassign_inputs({},ctx);
const type=bpy.ops.sequencer.change_effect_type({type:'ADD'},ctx);
bpy.ops.sequencer.strip_color_tag_set({color:'COLOR_03'},ctx);
return [assign,type,effect.type,effect.left_handle,effect.right_handle,Array.from(ed.strips,s=>s.color_tag)];
"#);
    assert_eq!(result,json!([["FINISHED"],["FINISHED"],"ADD",9,17,["NONE","COLOR_03","COLOR_03","COLOR_03"]]));
}

#[test]
fn background_grease_pencil_selection_growth_split_and_opacity() {
    let result=Bench::new().result(r#"
const data=D.grease_pencils.new('Ink');
const ob=D.objects.new('Pencil',data);C.scene.collection.objects.link(ob);
C.view_layer.objects.active=ob;ob.select_set(true);
const d=data.layers.new('Ink',{set_active:true}).frames.new(1).drawing;d.add_strokes([5]);
const stroke=d.strokes[0];
for (let i=0;i<5;i++){stroke.points[i].position=[i,0,0];stroke.points[i].select=i===2;}
bpy.ops.object.mode_set({mode:'EDIT'},{object:ob});
bpy.ops.grease_pencil.select_more({});
bpy.ops.grease_pencil.set_uniform_opacity({opacity_stroke:0.25});
bpy.ops.grease_pencil.stroke_split({});
return Array.from(d.strokes,s=>Array.from(s.points,p=>[p.position[0],p.select,p.opacity]));
"#);
    assert_eq!(result,json!([[[1,true,0.25],[2,true,0.25],[3,true,0.25]],
        [[0,false,0.25],[1,false,0.25]],[[3,false,0.25],[4,false,0.25]]]));
}


#[test]
fn background_sequencer_edits_strip_selection_and_timing() {
    let result = Bench::new().result(r#"
const scene=C.scene, editor=scene.sequence_editor_create();
const a=editor.strips.new_effect('A','COLOR',1,1,{length:10});
const b=editor.strips.new_effect('B','COLOR',2,13,{length:10});
const c=editor.strips.new_effect('C','COLOR',3,25,{length:10});
editor.strips.new_effect('D','COLOR',1,19,{length:6}).select=false;
a.select=true;b.select=false;c.select=true;editor.active_strip=c;
scene.frame_set(7);
scene.timeline_markers.new('inside',{frame:7});
const ctx={sequencer_scene:scene};
const lock=bpy.ops.sequencer.lock({},ctx);
const flags=[a.lock,b.lock,c.lock];
const unlock=bpy.ops.sequencer.unlock({},ctx);
const gap=bpy.ops.sequencer.gap_insert({frames:4},ctx);
return [lock,flags,unlock,gap,a.lock,c.lock,
    Array.from(editor.strips,s=>[s.name,s.left_handle,s.right_handle]),
    scene.timeline_markers[0].frame,scene.frame_current];
"#);
    assert_eq!(result, json!([
        ["FINISHED"], [true,false,true], ["FINISHED"], ["FINISHED"], false,false,
        [["A",1,11],["B",17,27],["C",29,39],["D",23,29]], 11,7
    ]));
}

#[test]
fn background_wm_context_edits_resolved_scene_and_object_properties() {
    let result = Bench::new().result(r#"
const object=C.object;
const set=bpy.ops.wm.context_set_value({data_path:'object.location',value:'(1.0,2.0,3.0)'});
const size=bpy.ops.wm.context_scale_int({data_path:'scene.render.resolution_percentage',value:0.5});
const hide=bpy.ops.wm.context_toggle({data_path:'object.hide_render'});
let rejected=false;
try{bpy.ops.wm.context_set_value({data_path:'object.location',value:'[9.0,8.0,7.0] + [1.0]'});}
catch(_){rejected=true;}
return [set,size,hide,rejected,Array.from(object.location),C.scene.render.resolution_percentage,object.hide_render];
"#);
    assert_eq!(result, json!([["FINISHED"],["FINISHED"],["FINISHED"],true,[1,2,3],50,true]));
}

#[test]
fn background_screen_jumps_between_scene_and_marker_boundaries() {
    let result = Bench::new().result(r#"
const s=C.scene;
s.frame_start=3;s.frame_end=60;s.frame_set(10);
s.timeline_markers.new('early',{frame:5});s.timeline_markers.new('middle',{frame:13});
const frames=[];
for(const [op,kw] of [['marker_jump',{}],['marker_jump',{next:false}],['frame_jump',{end:true}],['frame_jump',{}]]){
  frames.push([bpy.ops.screen[op](kw),s.frame_current]);
}
return frames;
"#);
    assert_eq!(result, json!([[["FINISHED"],13],[["FINISHED"],5],[["FINISHED"],60],[["FINISHED"],3]]));
}

#[test]
fn background_grease_pencil_random_selection_is_reproducible_per_drawing() {
    let result = Bench::new().result(r#"
const data=D.grease_pencils.new('Drawing');
const ob=D.objects.new('Pencil',data); C.scene.collection.objects.link(ob);
C.view_layer.objects.active=ob; ob.select_set(true);
const drawings=['Front','Back','Locked'].map(name => {
    const layer=data.layers.new(name,{set_active:true});
    const drawing=layer.frames.new(1).drawing; drawing.add_strokes([5,3]);
    for (const stroke of drawing.strokes) for (const p of stroke.points) p.select=false;
    if (name==='Locked') layer.lock=true;
    return drawing;
});
bpy.ops.object.mode_set({mode:'EDIT'},{object:ob});
const sample=()=>drawings.map(d=>Array.from(d.strokes,s=>Array.from(s.points,p=>Number(p.select))));
bpy.ops.grease_pencil.select_random({seed:0});
const points=sample();
C.scene.tool_settings.gpencil_selectmode_edit='STROKE';
bpy.ops.grease_pencil.select_random({seed:1,action:'DESELECT'});
return [points,sample()];
"#);
    assert_eq!(result, json!([
        [[[1,0,1,0,0],[0,0,1]],[[0,1,1,1,0],[1,1,0]],[[0,0,0,0,0],[0,0,0]]],
        [[[1,1,1,1,1],[1,1,1]],[[0,0,0,0,0],[1,1,1]],[[0,0,0,0,0],[0,0,0]]]
    ]));
}

#[test]
fn background_paint_creates_the_uv_map_and_links_the_active_image() {
    let mut b = Bench::new();
    let result = b.result(r#"
bpy.ops.mesh.primitive_plane_add({});
bpy.ops.object.mode_set({mode:'TEXTURE_PAINT'});
const uv=bpy.ops.paint.add_simple_uvs();
const slot=bpy.ops.paint.add_texture_paint_slot({name:'Pigment',width:8,height:16});
return [uv,slot,C.object.name];
"#);
    assert_eq!(result, json!([["FINISHED"],["FINISHED"],"Plane"]));
    let object = b.engine.find(Kind::Object, "Plane").unwrap();
    let mesh = b.engine.mesh_read(object).unwrap();
    assert_eq!(mesh.uvs[0].map(|p| (p * 10_000.).round() as i32), [1,9999]);
    let material = b.engine.material_slots(object).unwrap()[0].unwrap();
    let tree = b.engine.node_tree(material).unwrap().unwrap();
    let texture = b.engine.node_tree_active_get(tree).unwrap().unwrap();
    let image = b.engine.ptr(texture, "image").unwrap().unwrap();
    assert_eq!(b.engine.value(image).unwrap().id_name(), "Pigment");
    assert!(b.engine.links(tree).unwrap().into_iter().any(|link| {
        b.engine.value(link).unwrap().ptr("fromnode") == texture.old()
    }));
}

#[test]
fn background_grease_pencil_dissolves_selected_points_on_the_current_drawing() {
    let result = Bench::new().result(r#"
const data=D.grease_pencils.new('Drawing');
const ob=D.objects.new('Pencil',data);C.scene.collection.objects.link(ob);
C.view_layer.objects.active=ob;ob.select_set(true);
const layer=data.layers.new('Ink',{set_active:true});
const drawing=layer.frames.new(1).drawing;
drawing.add_strokes([5]);
let points=drawing.strokes[0].points;
for(let i=0;i<5;i++){points[i].position=[i,0,i%2];points[i].select=[0,2,3].includes(i);}
C.scene.frame_set(1);bpy.ops.object.mode_set({mode:'EDIT'},{object:ob});
const dissolve=bpy.ops.grease_pencil.dissolve({type:'POINTS'},{object:ob});
return [dissolve,Array.from(drawing.strokes[0].points,p=>[Array.from(p.position),p.select])];
"#);
    assert_eq!(result, json!([["FINISHED"],[[[1,0,1],false],[[4,0,0],false]]]));
}

#[test]
fn background_grease_pencil_paint_mode_retains_unselected_strokes() {
    let result = Bench::new().result(r#"
const data=D.grease_pencils.new('Drawing');
const ob=D.objects.new('Pencil',data);C.scene.collection.objects.link(ob);
C.view_layer.objects.active=ob;ob.select_set(true);
const drawing=data.layers.new('Ink',{set_active:true}).frames.new(1).drawing;
drawing.add_strokes([3,2]);
for(const [i,stroke] of Array.from(drawing.strokes).entries()){
  for(const [j,p] of Array.from(stroke.points).entries()) p.select=i===0&&j===1;
}
const toggle=bpy.ops.grease_pencil.paintmode_toggle({},{object:ob});
return [toggle,ob.mode,Array.from(drawing.strokes,s=>Array.from(s.points,p=>p.select))];
"#);
    assert_eq!(result, json!([[ "FINISHED" ], "PAINT_GREASE_PENCIL", [[true,true,true],[false,false]]]));
}

#[test]
fn background_view3d_snap_preserves_animated_edit_at_the_current_frame() {
    let mut b = Bench::new();
    b.engine = NativeEngine::from_bytes(include_bytes!("../../../../ba-blend/tests/geometry.blend")).unwrap();
    let result = b.result(r#"
const area=C.screen.areas.find(a=>['View3D','SpaceView3D'].includes(a.spaces[0]?.bl_rna.identifier));
const s=C.scene, ob=C.object;
ob.location=[1,1,1];ob.keyframe_insert('location',{frame:1});
ob.location=[3,3,3];ob.keyframe_insert('location',{frame:3});
s.frame_set(2);
s.cursor.location=[7,8,9];
const snap=bpy.ops.view3d.snap_selected_to_cursor({use_offset:false},{area,object:ob});
const now=Array.from(ob.location);
s.frame_set(3);
return [snap,now,Array.from(ob.location)];
"#);
    assert_eq!(result, json!([["FINISHED"],[7,8,9],[3,3,3]]));
}

#[test]
fn background_asset_mark_and_clear_updates_asset_and_fake_user() {
    let result = Bench::new().result(r#"
const object=C.object;
const mark=bpy.ops.asset.mark_single({},{id:object});
const marked=[!!object.asset_data,object.use_fake_user];
const clear=bpy.ops.asset.clear({set_fake_user:true},{selected_ids:[object]});
return [mark,marked,clear,!!object.asset_data,object.use_fake_user];
"#);
    assert_eq!(result, json!([["FINISHED"],[true,true],["FINISHED"],false,true]));
}

#[test]
fn background_palette_sort_clears_the_active_color() {
    let result = Bench::new().result(r#"
const p=D.palettes.new('Ink');C.scene.tool_settings.image_paint.palette=p;
for(const color of [[1,0,0],[0,0,1],[0.5,0.5,0.5]])p.colors.new().color=color;
p.colors.active=p.colors[0];
const sort=bpy.ops.palette.sort({type:'HSV'});
return [sort,Array.from(p.colors,c=>Array.from(c.color)),p.colors.active??null];
"#);
    assert_eq!(result, json!([["FINISHED"],[[0.5,0.5,0.5],[1,0,0],[0,0,1]],null]));
}

#[test]
fn stored_mode_bits_are_the_ones_blender_reads() {
    let mut b = Bench::new();
    b.result(r#"
const link=(name,data)=>{const ob=D.objects.new(name,data);C.scene.collection.objects.link(ob);return ob;};
for(const [i,mode] of ['PAINT','SCULPT','WEIGHT','VERTEX'].entries()){
  const ob=link('Pencil'+i,D.grease_pencils.new('Drawing'+i));
  C.view_layer.objects.active=ob;bpy.ops.object.mode_set({mode:mode+'_GREASE_PENCIL'});
  if(ob.mode!==mode+'_GREASE_PENCIL')throw new Error(ob.mode);
  D.brushes.new('Brush'+i,{mode:mode+'_GREASE_PENCIL'});
}
const hair=link('Hair',D.hair_curves.new('Hair'));
C.view_layer.objects.active=hair;bpy.ops.object.mode_set({mode:'SCULPT_CURVES'});
D.brushes.new('Brush4',{mode:'SCULPT_CURVES'});
return hair.mode;
"#);
    for (i, bits) in [256, 512, 1024, 2048, 4096].into_iter().enumerate() {
        let object = if i == 4 { "Hair".to_owned() } else { format!("Pencil{i}") };
        for (kind, name, field) in [(Kind::Object, object, "mode"), (Kind::Brush, format!("Brush{i}"), "ob_mode")] {
            let handle = b.engine.find(kind, &name).unwrap();
            assert_eq!(b.engine.value(handle).unwrap().int(field), bits, "{name}");
        }
    }
}
