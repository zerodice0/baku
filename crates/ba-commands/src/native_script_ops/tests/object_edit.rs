use super::*;

#[test]
fn parity_object_clear_transform_and_select_type_match_stock() {
    let mut b = Bench::new();
    let result = b.result(r#"
const cube = D.objects.get('Cube');
bpy.ops.object.select_all({action:'DESELECT'});
cube.select_set(true);
C.view_layer.objects.active = cube;
cube.location = [1,2,3];
cube.delta_location = [4,5,6];
cube.lock_location = [false,true,false];
cube.scale = [2,3,4];
cube.delta_scale = [5,6,7];
cube.lock_scale = [true,false,false];
cube.rotation_mode = 'QUATERNION';
cube.rotation_quaternion = [0.5,0.5,0.5,0.5];
cube.lock_rotation = [false,false,true];
cube.lock_rotations_4d = true;
cube.modifiers.new('Example','SUBSURF');
bpy.ops.object.location_clear({clear_delta:true});
bpy.ops.object.scale_clear();
bpy.ops.object.rotation_clear();
bpy.ops.object.modifiers_clear();
const empty = D.objects.new('Probe', null);
C.scene.collection.objects.link(empty);
bpy.ops.object.select_by_type({type:'EMPTY'});
return [Array.from(cube.location),Array.from(cube.delta_location),Array.from(cube.scale),
  Array.from(cube.delta_scale),Array.from(cube.rotation_quaternion),cube.modifiers.length,
  C.selected_objects.map(o => o.name),C.object.name];
"#);
    assert_eq!(result, json!([[0,2,0],[0,5,0],[2,1,1],[5,6,7],[1,0,0,0.5],0,["Probe"],"Cube"]));
}
