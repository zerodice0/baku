use super::*;

#[test]
fn background_node_operators_copy_and_reconnect_selected_subgraph() {
    let mut b = Bench::new();
    let actual = b.result(r#"
const tree=D.node_groups.new('Probe','GeometryNodeTree');
const ctx={node_tree:tree};
tree.interface.new_socket({name:'Geometry',in_out:'INPUT',socket_type:'NodeSocketGeometry'});
tree.interface.new_socket({name:'Geometry',in_out:'OUTPUT',socket_type:'NodeSocketGeometry'});
const a=tree.nodes.new('NodeGroupInput');
const z=tree.nodes.new('NodeGroupOutput');
const add=bpy.ops.node.add_node({type:'GeometryNodeTransform'},ctx);
const n=tree.nodes.active;
tree.links.new(a.outputs.get('Geometry'),n.inputs.get('Geometry'));
tree.links.new(n.outputs.get('Geometry'),z.inputs.get('Geometry'));
const duplicate=bpy.ops.node.duplicate({keep_inputs:true},ctx);
const nn=tree.nodes.active;
const copy=[nn.name,nn!==n,n.select,tree.links.map(l=>[l.from_node.name,l.to_node.name])];
const remove=bpy.ops.node.delete({},ctx);
n.select=true;
const reconnect=bpy.ops.node.delete_reconnect({},ctx);
const before=tree.nodes.keys();
let rejected=false;
try { bpy.ops.node.add_node({type:'ShaderNodeMath',settings:[{name:'operation',value:'invalid()'}]},ctx); }
catch(err){ rejected=err.message.includes('operation'); }
return [add,duplicate,copy,remove,reconnect,
        tree.links.map(l=>[l.from_node.name,l.to_node.name]),before,tree.nodes.keys(),rejected];
"#);
    assert_eq!(actual, json!([
        ["FINISHED"], ["FINISHED"],
        ["Transform Geometry.001", true, false,
         [["Group Input","Transform Geometry"],["Transform Geometry","Group Output"],["Group Input","Transform Geometry.001"]]],
        ["FINISHED"], ["FINISHED"], [["Group Input","Group Output"]],
        ["Group Input","Group Output"], ["Group Input","Group Output"], true
    ]));
}

#[test]
fn background_node_operators_initialize_bundle_zone_and_group() {
    let mut b = Bench::new();
    let actual = b.result(r#"
const tree=D.node_groups.new('Probe','GeometryNodeTree');
const ctx={node_tree:tree};
bpy.ops.node.add_typed_bundle({settings:[{name:'label',value:"'Ignored'"}]},ctx);
const bundle=tree.nodes.active;
const initial=[bundle.label,bundle.bundle_items.map(i=>[i.name,i.socket_type])];
bpy.ops.node.add_simulation_zone({offset:[100,25],settings:[{name:'location',value:'(15, 30)'}]},ctx);
const input=tree.nodes.get('Simulation Input'), output=tree.nodes.get('Simulation Output');
const zone=[Array.from(input.location),Array.from(output.location),input.paired_output.name];
const group=bpy.ops.node.add_empty_group({settings:[{name:'label',value:"'Kept'"}]},ctx);
const node=tree.nodes.active;
return [initial,zone,group,node.label,node.node_tree.nodes.keys()];
"#);
    assert_eq!(actual, json!([
        ["",[["Type","STRING"]]],
        [[-85,5],[115,55],"Simulation Output"],
        ["FINISHED"],"Kept",["Group Input","Group Output"]
    ]));
}

#[test]
fn background_data_operators_edit_only_selected_unlocked_keys() {
    let mut b = Bench::new();
    b.engine = NativeEngine::from_bytes(include_bytes!("../../../../ba-blend/tests/geometry.blend")).unwrap();
    let actual = b.result(r#"
const area=C.screen.areas.find(a=>a.spaces[0].bl_rna.identifier==='SpaceDopeSheetEditor');
const override={area,region:area.regions.find(r=>r.type==='WINDOW')};
const object=C.object;
const light=D.objects.new('Unanimated light',D.lights.new('Unanimated light','POINT'));
C.scene.collection.objects.link(light);
light.select_set(true);
object.select_set(true);
for (const frame of [2,5,8]) object.keyframe_insert('location',{frame});
const curves=object.animation_data.action.fcurves;
curves[1].lock=true;
for (const curve of curves) for (const [i,key] of Array.from(curve.keyframe_points).entries()) {
    key.interpolation='BEZIER';
    key.select_control_point=i!==1;
}
const set=bpy.ops.action.interpolation_type({type:'LINEAR'},override);
const preview=bpy.ops.action.previewrange_set({},override);
const jump=bpy.ops.action.frame_jump({},override);
const select=bpy.ops.action.select_all({action:'INVERT'},override);
const selected=curves.map(f=>f.keyframe_points.map(k=>[k.select_left_handle,k.select_control_point,k.select_right_handle]));
return [set,preview,jump,curves.map(f=>f.keyframe_points.map(k=>k.interpolation)),
        C.scene.frame_current,C.scene.use_preview_range,C.scene.frame_preview_start,C.scene.frame_preview_end,
        select,selected];
"#);
    assert_eq!(actual, json!([
        ["FINISHED"], ["FINISHED"], ["FINISHED"],
        [["LINEAR", "BEZIER", "LINEAR"], ["BEZIER", "BEZIER", "BEZIER"], ["LINEAR", "BEZIER", "LINEAR"]],
        5, true, 2, 8, ["FINISHED"],
        vec![[[false, false, false], [true, true, true], [false, false, false]]; 3]
    ]));
}

#[test]
fn background_animation_operators_merge_and_copy_selected_keys() {
    let mut b = Bench::new();
    b.engine = NativeEngine::from_bytes(include_bytes!("../../../../ba-blend/tests/geometry.blend")).unwrap();
    let actual = b.result(r#"
const area=C.screen.areas.find(a=>a.spaces[0].bl_rna.identifier==='SpaceDopeSheetEditor');
const ctx={area,region:area.regions.find(r=>r.type==='WINDOW')};
const ob=C.object;
ob.select_set(true);
for(const [frame,x] of [[2,2],[5,5],[8,4]]){
 ob.location=[x,x*2,0];
 ob.keyframe_insert('location',{frame});
}
const curves=ob.animation_data.action.fcurves;
curves[1].lock=true;
curves[2].lock=true;
for(const curve of curves)for(let i=0;i<curve.keyframe_points.length;i++){
 const k=curve.keyframe_points[i];
 k.handle_left_type=k.handle_right_type='FREE';
 k.select_left_handle=k.select_control_point=k.select_right_handle=i!==1;
}
C.scene.frame_set(3);
const snap=bpy.ops.action.snap({},ctx);
const points=()=>curves[0].keyframe_points.map(k=>[Array.from(k.co),k.select_control_point]);
const snapped=points();
const duplicate=bpy.ops.action.duplicate({},ctx);
const duplicated=points();
const deleted=bpy.ops.action.delete({confirm:false},ctx);
return [snap,snapped,duplicate,duplicated,deleted,points(),
 curves[1].keyframe_points.map(k=>Array.from(k.co))];
"#);
    assert_eq!(actual, json!([
        ["FINISHED"], [[[3,3],true],[[5,5],false]],
        ["FINISHED"], [[[3,3],false],[[3,3],true],[[5,5],false]],
        ["FINISHED"], [[[3,3],false],[[5,5],false]], [[2,4],[5,10],[8,8]]
    ]));
}

#[test]
fn background_animation_operators_insert_and_select_key_columns() {
    let mut b = Bench::new();
    b.engine = NativeEngine::from_bytes(include_bytes!("../../../../ba-blend/tests/geometry.blend")).unwrap();
    let actual = b.result(r#"
const area=C.screen.areas.find(a=>a.spaces[0].bl_rna.identifier==='SpaceDopeSheetEditor');
const ctx={area,region:area.regions.find(r=>r.type==='WINDOW')};
const ob=C.object;
ob.select_set(true);
for(const [frame,x] of [[2,2],[5,5],[8,3]]){
 ob.location=[x,x*2,0];
 ob.keyframe_insert('location',{frame});
}
const curves=ob.animation_data.action.fcurves;
for(let i=0;i<curves.length;i++){
 const f=curves[i]; f.lock=i!==0;
 for(const k of f.keyframe_points){
  k.handle_left_type=k.handle_right_type='FREE';
  k.handle_left=[k.co[0]-1,k.co[1]];
  k.handle_right=[k.co[0]+1,k.co[1]];
 }
}
C.scene.frame_set(3);
const insert=bpy.ops.action.keyframe_insert({},ctx);
const points=curves[0].keyframe_points;
const rounded=x=>Math.round(x*100000);
const before=[rounded(points[0].handle_right[0]),rounded(points[1].co[1]),points[1].handle_left_type];
const column=bpy.ops.action.select_column({mode:'CFRA'},ctx);
const selected=curves.map(c=>c.keyframe_points.filter(k=>k.select_control_point).map(k=>k.co[0]));
const less=bpy.ops.action.select_less({},ctx);
return [insert,before,column,selected,less,points.filter(k=>k.select_control_point).length];
"#);
    assert_eq!(actual, json!([
        ["FINISHED"], [233333,277778,"ALIGNED"], ["FINISHED"], [[3],[],[]],
        ["FINISHED"], 0,
    ]));
}

#[test]
fn background_animation_operators_move_slots_convert_and_insert_keys() {
    let mut b = Bench::new();
    b.engine = NativeEngine::from_bytes(include_bytes!("../../../../ba-blend/tests/geometry.blend")).unwrap();
    let actual = b.result(r#"
const area=C.screen.areas.find(a=>a.spaces[0].bl_rna.identifier==='SpaceDopeSheetEditor');
const ctx={area,region:area.regions.find(r=>r.type==='WINDOW')};
const object=C.object;
object.select_set(true);
object.rotation_mode='XYZ';
object.rotation_euler=[0,0,Math.PI/2];
object.keyframe_insert('rotation_euler',{frame:3});
const other=D.objects.new('Other motion',null);
C.scene.collection.objects.link(other);
other.select_set(true);
other.location=[9,4,0];
other.keyframe_insert('location',{frame:2});
const source=other.animation_data.action;
bpy.ops.anim.merge_animation({},ctx);
const action=object.animation_data.action;
const merged=[other.animation_data.action===action,source.slots.length,
 action.layers[0].strips[0].channelbag(other.animation_data.action_slot).fcurves[0].keyframe_points[0].co[1]];
bpy.ops.anim.rotation_mode_convert({mode:'QUATERNION'},ctx);
const bag=action.layers[0].strips[0].channelbag(object.animation_data.action_slot);
const rotation=bag.fcurves.map(f=>[f.data_path,f.array_index,Math.round(f.keyframe_points[0].co[1]*100000)]);
other.select_set(false);
C.scene.frame_set(6);
object.location=[7,8,9];
bpy.ops.anim.keyframe_insert_by_name({type:'Location'},ctx);
const location=bag.fcurves.filter(f=>f.data_path==='location').map(f=>[...f.keyframe_points[0].co]);
return {merged,rotation,location,mode:object.rotation_mode};
"#);
    assert_eq!(actual, json!({
        "merged": [true,0,9],
        "rotation": [["rotation_quaternion",0,70711],["rotation_quaternion",1,0],
                     ["rotation_quaternion",2,0],["rotation_quaternion",3,70711]],
        "location": [[6,7],[6,8],[6,9]],
        "mode": "QUATERNION",
    }));
}

#[test]
fn background_data_operators_create_datablocks() {
    let mut b = Bench::new();
    let actual = b.result(r#"
const world = C.scene.world;
const node = bpy.ops.node.new_node_tree;
const r = [node(), node({type:'GeometryNodeTree',name:'Audit'}), node({type:'CompositorNodeTree'}),
           bpy.ops.world.new(), bpy.ops.palette.new(), bpy.ops.text.new()];
const groups = [D.node_groups.Audit,D.node_groups.Compositor].map(g=>[g.name,g.bl_idname,g.users,g.nodes.length]);
bpy.ops.node.new_compositing_node_group({name:'Pass Through'});
const tree=D.node_groups['Pass Through'];
const compositor = [tree.nodes.active.name, tree.links.map(l=>[l.from_node.name,l.from_socket.name,l.to_node.name,l.to_socket.name])];
const other = D.worlds['World.001'];
return [r,groups,world===C.scene.world,
        [other.name,other.users,other.node_tree.nodes.map(n=>n.bl_idname),other.node_tree.links.length],
        [D.palettes.Palette.use_fake_user,D.palettes.Palette.colors.length,D.texts.Text.use_fake_user,D.texts.Text.as_string()],
        compositor];
"#);
    assert_eq!(actual, json!([
        [["CANCELLED"], ["FINISHED"], ["FINISHED"], ["FINISHED"], ["FINISHED"], ["FINISHED"]],
        [["Audit", "GeometryNodeTree", 1, 0], ["Compositor", "CompositorNodeTree", 1, 0]],
        true,
        ["World.001", 1, ["ShaderNodeBackground", "ShaderNodeOutputWorld"], 1],
        [true, 0, true, ""],
        ["Group Input", [["Group Input", "Image", "Group Output", "Image"]]]
    ]));
}

#[test]
fn background_data_keeps_unlinked_brush_palette_and_loaded_text() {
    let mut b = Bench::new();
    let root = b.scratch.path().to_path_buf();
    let source = root.join("notes.txt");
    std::fs::write(&source, "persisted text").unwrap();
    let source = json!(source);
    let loaded = b.request(json!({"root": root, "code": format!(r#"
D.brushes.new('Loose Brush',{{mode:'SCULPT'}});
D.palettes.new('Loose Palette');
return bpy.ops.text.open({{filepath:{source}}});
"#)})).unwrap();
    assert_eq!(loaded["result"], json!(["FINISHED"]));
    let scene = b.scratch.path().join("unlinked.blend");
    b.engine.file_save(&scene, false, false).unwrap();
    b.engine.file_open(&scene).unwrap();
    assert_eq!(b.result(r#"
return [D.brushes['Loose Brush'].use_fake_user,
        D.palettes['Loose Palette'].use_fake_user,
        D.texts['notes.txt'].as_string()];
"#), json!([true, true, "persisted text"]));
}

#[test]
fn background_data_operators_duplicate_selected_markers_and_reset_preview() {
    let mut b = Bench::new();
    b.engine = NativeEngine::from_bytes(include_bytes!("../../../../ba-blend/tests/geometry.blend")).unwrap();
    let actual = b.result(r#"
const scene=C.scene;
scene.timeline_markers.clear();
const area=Array.from(C.screen.areas).find(a=>a.spaces[0]?.bl_rna.identifier==='SpaceDopeSheetEditor');
const region=Array.from(area.regions).find(r=>r.type==='WINDOW');
const ctx={area,region};
const noArea=bpy.ops.marker.add.poll();
const rows=()=>scene.timeline_markers.map(m=>[m.name,m.frame,m.select]);
scene.frame_set(7);
return C.temp_override(ctx,()=>{
  const m=bpy.ops.marker, a=bpy.ops.anim;
  const none=m.delete.poll();
  const first=m.add(), repeat=m.add();
  scene.frame_set(9);
  m.add();m.rename({name:'Cut'});m.duplicate({frames:3});
  const afterDuplicate=rows();
  m.select_leftright({mode:'LEFT'});m.delete({confirm:false});
  const afterDelete=rows();
  scene.use_preview_range=true;scene.frame_preview_start=1;scene.frame_preview_end=20;
  a.start_frame_set();a.end_frame_set();
  const range=[scene.frame_preview_start,scene.frame_preview_end];
  a.previewrange_clear();
  return [noArea,none,first,repeat,afterDuplicate,afterDelete,range,
          [scene.use_preview_range,scene.frame_preview_start,scene.frame_preview_end]];
});
"#);
    assert_eq!(actual, json!([
        false, false, ["FINISHED"], ["CANCELLED"],
        [["Cut",12,true], ["F_07",7,false], ["Cut",9,false]], [["Cut",12,false]],
        [9,9],[false,0,0]
    ]));
}

#[test]
fn background_data_operators_edit_constraints_and_keying_sets() {
    let mut b = Bench::new();
    let actual = b.result(r#"
const c=C.object, ops=bpy.ops.constraint, anim=bpy.ops.anim;
c.constraints.new('COPY_LOCATION').name='Copy';
c.constraints.new('LIMIT_DISTANCE').name='Limit';
c.constraints.new('STRETCH_TO').name='Stretch';
ops.move_to_index({constraint:'Stretch',index:0});
const ordered=c.constraints.map(x=>x.name);
const atEdge=ops.move_up({constraint:'Stretch'}), removed=ops.delete({constraint:'Copy'});
const remaining=c.constraints.map(x=>x.name);
c.constraints.Limit.distance=5;
ops.limitdistance_reset({constraint:'Limit'});
const sets=C.scene.keying_sets;
const empty=anim.keying_set_remove.poll();
anim.keying_set_add();anim.keying_set_add();anim.keying_set_path_add();anim.keying_set_path_add();
const setup=[sets.active.bl_idname,sets.active.bl_label,sets.active.paths.length,sets.active.paths.active_index];
anim.keying_set_path_remove();
const next=[sets.active.paths.length,sets.active.paths.active_index];
anim.keying_set_remove();
return [ordered,atEdge,removed,remaining,c.constraints.Limit.distance,empty,setup,next,sets.active.bl_label];
"#);
    assert_eq!(actual, json!([
        ["Stretch","Copy","Limit"],["CANCELLED"],["FINISHED"],["Stretch","Limit"],0,false,
        ["KeyingSet.001","Keying Set.001",2,1],[1,0],"Keying Set"
    ]));
}

#[test]
fn background_cache_file_selector_keeps_the_original_pointer() {
    let mut b = Bench::new();
    b.engine.set_screen_editor_attached(true);
    let archive = b.scratch.path().join("main.usda");
    let overlay = b.scratch.path().join("layer.usda");
    for path in [&archive, &overlay] {
        std::fs::write(path, "#usda 1.0\ndef Xform \"Root\" {}\n").unwrap();
    }
    let archive = json!(archive);
    let overlay = json!(overlay);
    assert_eq!(b.result(r#"
const c=D.objects.get('Cube').constraints.new('TRANSFORM_CACHE');
return bpy.ops.cachefile.open('INVOKE_DEFAULT',{}, {button_pointer:c,button_prop:'cache_file'});
"#), json!(["RUNNING_MODAL"]));
    let request = b.engine.take_file_editor_request().unwrap();
    assert_eq!((request.operator,request.mode), ("cachefile.open","open"));
    assert_eq!(b.result(&format!(r#"
const done=bpy.ops.cachefile.open({{filepath:{archive}}});
const cache=D.objects.get('Cube').constraints[0].cache_file;
const start=bpy.ops.cachefile.layer_add('INVOKE_DEFAULT',{{}},{{edit_cachefile:cache}});
return [done,cache.name,start];
"#)), json!([["FINISHED"],"main.usda",["RUNNING_MODAL"]]));
    let request = b.engine.take_file_editor_request().unwrap();
    assert_eq!((request.operator,request.mode), ("cachefile.layer_add","open"));
    let root = b.scratch.path().to_owned();
    let result = b.request(json!({"root":root,"code":format!(r#"
const added=bpy.ops.cachefile.layer_add({{filepath:{overlay},relative_path:false}});
const c=D.objects.get('Cube').constraints[0].cache_file;
return [added,c.layers.map(layer=>layer.filepath),c.layers.active.filepath];
"#)})).unwrap();
    assert_eq!(result["result"], json!([["FINISHED"],[overlay.clone()],overlay]));
    assert_eq!(b.result(r#"
const c=D.objects.get('Cube').constraints[0].cache_file;
return bpy.ops.cachefile.layer_add('INVOKE_DEFAULT',{}, {edit_cachefile:c});
"#), json!(["RUNNING_MODAL"]));
    b.engine.take_file_editor_request().unwrap();
    b.engine.cancel_file_editor_request("cachefile.layer_add");
    assert_eq!(b.result(&format!(r#"
const c=D.objects.get('Cube').constraints[0].cache_file;
return [bpy.ops.cachefile.layer_add({{filepath:{archive}}}),c.layers.length];
"#)), json!([["CANCELLED"],1]));
}

#[test]
fn background_data_operators_select_text_and_pack_file_flag() {
    let mut b = Bench::new();
    let actual = b.result(r#"
const t=D.texts.new('Unicode');t.from_string('x\né猫\nabc');
const text=bpy.ops.text;
const before=text.jump.poll();
const selected=C.temp_override({edit_text:t},()=>{
    text.jump({line:2});text.select_line();
    const line=t.region_as_string();
    text.select_all();
    return [line,t.region_as_string()];
});
const f=bpy.ops.file;const first=f.autopack_toggle(), enable=D.use_autopack;
const second=f.autopack_toggle();
const c=D.objects.Cube;c.asset_mark();
const asset=C.temp_override({id:c},()=>{
    const a=bpy.ops.asset.clear_single;
    const result=a({set_fake_user:true});
    return [result,c.asset_data,c.use_fake_user,a.poll()];
});
return [before,selected,[first,enable,second,D.use_autopack],asset];
"#);
    assert_eq!(actual, json!([
        false, ["é猫", "x\né猫\nabc"], [["FINISHED"],true,["FINISHED"],false],
        [["FINISHED"],null,true,false]
    ]));
}

#[test]
fn background_data_operators_edit_selected_text_lines() {
    let mut b = Bench::new();
    let actual = b.result(r#"
const t=D.texts.new('Color.osl');t.indentation='SPACES';t.from_string('first\néclair\n\nlast');
t.select_set(2,0,1,0);
return C.temp_override({edit_text:t},()=>{
    const op=bpy.ops.text;
    const snapshot=()=>[t.as_string(),t.current_line_index,t.current_character,t.select_end_line_index,t.select_end_character];
    op.comment_toggle();
    const commented=snapshot();
    op.move_lines();
    const moved=snapshot();
    op.comment_toggle({type:'UNCOMMENT'});
    op.indent();
    const indented=snapshot();
    op.unindent();
    return [commented,moved,indented,snapshot()];
});
"#);
    assert_eq!(actual, json!([
        ["first\n//éclair\n\nlast",1,0,2,0],
        ["first\nlast\n//éclair\n",2,0,3,0],
        ["first\nlast\n    éclair\n",2,0,3,0],
        ["first\nlast\néclair\n",2,0,3,0]
    ]));
}
