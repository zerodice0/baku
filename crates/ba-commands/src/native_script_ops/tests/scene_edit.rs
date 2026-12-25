use super::*;

#[test]
fn parity_scene_view_operators_match_stock() {
    let mut b = Bench::new();
    let result = b.result(r#"
const scene=C.scene;
const views=scene.render.views;
const protectedViews=() => Array.from(views,v=>v.name).slice(0,2);
while (views.length<2) bpy.ops.scene.render_view_add();
const initial=protectedViews();
const before=bpy.ops.scene.render_view_remove.poll();
for(let i=0;i<2;i++) bpy.ops.scene.render_view_add();
const added=Array.from(views,v=>v.name).slice(2);
bpy.ops.scene.render_view_remove();
const remaining=Array.from(views,v=>v.name);
const removedSelection=bpy.ops.scene.render_view_remove.poll();
const original=C.view_layer.name;
const col=D.collections.new('Nested');
scene.collection.children.link(col);
const obj=D.objects.new('NestedObject',null);
col.objects.link(obj);
bpy.ops.scene.view_layer_add({type:'EMPTY'});
const empty=[C.view_layer.name,C.view_layer.layer_collection.children.get(col.name).exclude,
  Array.from(C.view_layer.objects,o=>o.name).includes(obj.name)];
bpy.ops.scene.view_layer_remove();
return [before,added.length,remaining.slice(0,2),initial,remaining[2],added[0],removedSelection,
  empty, C.view_layer.name, original];
"#);
    let data = result.as_array().unwrap();
    assert_eq!(data[0], false);
    assert_eq!(data[1], 2);
    assert_eq!(data[2], data[3]);
    assert_eq!(data[4], data[5]);
    assert_eq!(data[6], false);
    assert_eq!(data[7], json!(["ViewLayer_001",true,false]));
    assert_eq!(data[8], data[9]);
}
