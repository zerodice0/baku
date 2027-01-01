use super::*;

#[test]
fn rna_geometry_attribute_matrices_write_through_and_byte_strings_are_lossless() {
    let mut bench = Bench::new();
    let result = bench.result(r#"
const mesh=D.meshes.new('Matrix mesh'), cloud=D.pointclouds.new('Matrix points'), hair=D.hair_curves.new('Matrix curves');
mesh.from_pydata([[0,0,0]], [], []);
cloud.resize(1);
if (cloud.points.length !== 1 || Array.from(cloud.points[0].co).join() !== '0,0,0') {
  throw Error('resizing an empty point cloud must create its position column');
}
hair.add_curves([1]);
const rows=[[1,2,3,4],[5,6,7,8],[9,10,11,12],[13,14,15,16]];
const out=new Float32Array(16);
const capture=data=>{
  data.foreach_get('value',out);
  return Array.from(out);
};
const attrs=[mesh,cloud,hair].map(geometry=>{
  const data=geometry.attributes.new('Transform','FLOAT4X4','POINT').data;
  data[0].value=rows;
  const sequence=capture(data);
  data[0].value=mathutils.Matrix(rows);
  const matrix=capture(data);
  data[0].value.translation=[.5,.25,.125];
  data[0].value.translation.y=2.0;
  const translation=capture(data);
  data.foreach_set('value',Float32Array.from({length:16},(_,i)=>i));
  const bulk=Array.from(data[0].value.translation);
  const strings=geometry.attributes.new('Bytes','STRING','POINT').data;
  strings[0].value=Uint8Array.of(97,255);
  let error=null;
  try { strings.foreach_get('value',[]); } catch(e) { error=e.name; }
  return [sequence,matrix,translation,bulk,Array.from(strings[0].value),error];
});
const object=D.objects.new('Matrix object',mesh);
C.scene.collection.objects.link(object);
const tree=D.node_groups.new('Stored Transform','GeometryNodeTree');
for(const in_out of ['INPUT','OUTPUT']) tree.interface.new_socket({name:'Geometry',in_out,socket_type:'NodeSocketGeometry'});
const input=tree.nodes.new('NodeGroupInput'), output=tree.nodes.new('NodeGroupOutput');
const store=tree.nodes.new('GeometryNodeStoreNamedAttribute'), combine=tree.nodes.new('FunctionNodeCombineTransform');
store.domain='POINT';
store.data_type='FLOAT4X4';
store.inputs.get('Name').default_value='Evaluated matrix';
combine.inputs.get('Translation').default_value=[3,5,7];
tree.links.new(input.outputs.get('Geometry'),store.inputs.get('Geometry'));
tree.links.new(combine.outputs.get('Transform'),store.inputs.get('Value'));
tree.links.new(store.outputs.get('Geometry'),output.inputs.get('Geometry'));
object.modifiers.new('Store transform','NODES').node_group=tree;
const evaluated=object.evaluated_get(C.evaluated_depsgraph_get()).data.attributes.get('Evaluated matrix').data;
return [attrs,capture(evaluated),Array.from(evaluated[0].value.translation)];
"#);
    let matrix = json!([
        [1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16],
        [1,5,9,13,2,6,10,14,3,7,11,15,4,8,12,16],
        [1,5,9,13,2,6,10,14,3,7,11,15,0.5,2,0.125,16],
        [12,13,14],
        [97,255],
        "RuntimeError",
    ]);
    assert_eq!(result, json!([
        [matrix.clone(), matrix.clone(), matrix],
        [1,0,0,0,0,1,0,0,0,0,1,0,3,5,7,1], [3,5,7],
    ]));
}

#[test]
fn mesh_add_grows_only_the_requested_domain_with_default_rows() {
    let mut b = Bench::new();
    assert_eq!(b.result(r#"
return [["vertices","POINT"], ["edges","EDGE"], ["loops","CORNER"], ["polygons","FACE"]].map(([name,domain])=>{
  const mesh=D.meshes.new(name);
  mesh.from_pydata([[0,0,0],[1,0,0],[0,1,0]],[],[[0,1,2]]);
  C.scene.collection.objects.link(D.objects.new(name,mesh));
  mesh.color_attributes.new("Color","BYTE_COLOR","CORNER");
  const attr=mesh.attributes.new("sample","FLOAT",domain);
  for(let i=0;i<attr.data.length;++i)attr.data[i].value=i+2;
  const rows=mesh[name];
  const before=rows.length;
  rows.add({count:1});
  rows.add(-1);
  let error;
  try { rows.add({wrong:2}); } catch(e) { error=e.name; }
  const row=rows[before];
  const last=name==="vertices"?[row.co.toArray(),row.select]:
    name==="edges"?[Array.from(row.vertices),row.select]:
    name==="loops"?[row.vertex_index,row.edge_index,mesh.polygons[0].loop_total]:
    [row.loop_start,row.loop_total,row.select];
  return [[mesh.vertices.length,mesh.edges.length,mesh.loops.length,mesh.polygons.length],
    Array.from(mesh.attributes.get("sample").data,v=>v.value),last,error];
});
"#), json!([
        [[4,3,3,1],[2,3,4,0],[[0,0,0],true],"TypeError"],
        [[3,4,3,1],[2,3,4,0],[[0,0],true],"TypeError"],
        [[3,3,4,1],[2,3,4,0],[0,0,4],"TypeError"],
        [[3,3,3,2],[2,0],[3,0,true],"TypeError"],
    ]));
}

#[test]
fn evaluated_polygon_normals_follow_each_polygon_winding() {
    assert_eq!(Bench::new().result(r#"
const mesh=D.meshes.new("Facing");
mesh.from_pydata([[0,0,0],[1,0,0],[0,1,0],[0,0,1]],[],[[0,1,2],[0,1,3]]);
const object=D.objects.new("Facing",mesh);
C.scene.collection.objects.link(object);
const copy=object.modifiers.new("Copy","ARRAY");
copy.count=2;
const evaluated=object.evaluated_get(C.evaluated_depsgraph_get()).data;
return Array.from(evaluated.polygons,p=>Array.from(p.normal));
"#), json!([[0,0,1],[0,-1,0],[0,0,1],[0,-1,0]]));
}

#[test]
fn node_tree_interface_clear_removes_panels_and_sockets() {
    assert_eq!(Bench::new().result(r#"
const iface=D.node_groups.new("Interface", "GeometryNodeTree").interface;
const panel=iface.new_panel("Panel");
iface.new_socket({name:"Nested",parent:panel});
iface.new_socket("Root");
let invalid;
try { iface.clear(1); } catch(e) { invalid=e.name; }
const before=iface.items_tree.length;
iface.clear();
return [invalid,before,iface.items_tree.length,iface.active];
"#), json!(["TypeError",3,0,null]));
}

#[test]
fn no_argument_rna_methods_do_not_mutate_when_given_an_argument() {
    let mut b = Bench::new();
    assert_eq!(b.result(r#"
const text=D.texts.new("Argument check");
text.from_string("original");
const errors=[];
for(const fn of [
  ()=>text.clear(1),()=>C.view_layer.update(1),()=>C.evaluated_depsgraph_get().update(1),
  ()=>text.cursor_set("invalid"),()=>C.scene.collection.objects.unlink(123)
]) {
  try { fn(); } catch(e) { errors.push(e.name); }
}
const kept=text.as_string();
text.clear();
return [errors,kept,text.as_string()];
"#), json!([["TypeError","TypeError","TypeError","TypeError","TypeError"],"original",""]));
}

#[test]
fn system_property_groups_are_created_in_their_own_record_only() {
    let mut b = Bench::new();
    assert_eq!(b.result(r#"
const mesh=D.meshes.new("System group");
const before=mesh.bl_system_properties_get();
let wrong;
try { mesh.bl_system_properties_get({do_create:[]}); } catch(e) { wrong=e.name; }
const afterBad=mesh.bl_system_properties_get();
const root=mesh.bl_system_properties_get({do_create:true});
const shading=C.window_manager.xr_session_settings.shading;
const cycle=shading.cycles;
cycle.show_active_pixels=true;
const shadingRoot=shading.bl_system_properties_get({do_create:true});
const cycleRoot=cycle.bl_system_properties_get({do_create:true});
return [before,wrong,afterBad,root.bl_rna.identifier,root.keys(),
  mesh.bl_system_properties_get().bl_rna.identifier,
  shadingRoot.keys().includes("cycles"),cycleRoot.get("show_active_pixels"),
  cycle.bl_rna.identifier,cycle.show_active_pixels];
"#), json!([null,"TypeError",null,"PropertyGroup",[],"PropertyGroup",
        true,1,"CyclesView3DShadingSettings",true]));
}

#[test]
fn image_tile_grid_clamps_both_axes_without_touching_custom_subdivisions() {
    assert_eq!(Bench::new().result(r#"
const area=Array.from(D.screens.get("Layout").areas).find(a=>a.type==="VIEW_3D");
area.type="IMAGE_EDITOR";
const editor=area.spaces.active.uv_editor;
editor.custom_grid_subdivisions=[7,19];
editor.tile_grid_shape=[52,-4];
const first=Array.from(editor.tile_grid_shape);
editor.tile_grid_shape=[3,400];
return [first,Array.from(editor.tile_grid_shape),Array.from(editor.custom_grid_subdivisions)];
"#), json!([[10,1],[3,100],[7,19]]));
}

#[test]
fn grease_view_layer_masks_change_only_the_target_layer() {
    assert_eq!(Bench::new().result(r#"
const layers=D.grease_pencils.new("Mask drawing").layers;
const a=layers.new("A"), b=layers.new("B");
const before=[a.use_viewlayer_masks,b.use_viewlayer_masks];
a.use_viewlayer_masks=false;
return [before,a.use_viewlayer_masks,b.use_viewlayer_masks];
"#), json!([[true,true],false,true]));
}

#[test]
fn scalar_attribute_pages_publish_before_bulk_reads_and_preserve_rollback() {
    let mut bench = Bench::new();
    let preload = r#"
const mesh=D.meshes.get('Float edits');
const a=mesh.attributes.get('a').data, b=mesh.attributes.get('b').data;
"#;
    let setup = bench.result(r#"
const mesh=D.meshes.new('Float edits');
mesh.from_pydata([[0,0,0],[1,0,0]], [], []);
const a=mesh.attributes.new('a','FLOAT','POINT').data;
const b=mesh.attributes.new('b','FLOAT','POINT').data;
a[0].value=1;
b[0].value=2;
return [a[0].value,b[0].value];
"#);
    assert_eq!(setup, json!([1, 2]));
    let result = bench.result(&format!(r#"{preload}
const x=a[0], y=a[1], other=b[0], buf=new Float32Array(2);
x.value=3;
x.value=4;
y.value=5;
const scalar=x.value;
other.value=6;
a.foreach_get('value',buf);
a.foreach_set('value',Float32Array.of(7,8));
return [scalar,Array.from(buf),x.value,y.value,other.value];
"#));
    assert_eq!(result, json!([4, [4, 5], 7, 8, 6]));
    assert!(bench.run(&format!(r#"{preload}
const x=a[0];x.value=20;throw Error('rollback');
"#)).is_err());
    assert_eq!(bench.result(&format!("{preload}\nreturn a[0].value;")), json!(7));
    assert_eq!(bench.result(&format!(r#"{preload}
const co=mesh.vertices[0].co, read=new Float32Array(6);
co.x=6;
co.y=7;
const x=co.x;
a[0].value=8;
co.z=9;
mesh.vertices.foreach_get('co',read);
const before=co.x;
mesh.vertices.foreach_set('co',Float32Array.of(11,12,13,1,0,0));
return [x,Array.from(read),before,co.toArray(),a[0].value];
"#)), json!([6, [6, 7, 9, 1, 0, 0], 6, [11, 12, 13], 8]));
}

#[test]
fn scalar_custom_property_writes_keep_rna_and_custom_names_separate() {
    let mut b = Bench::new();
    let init = r#"const ob=D.objects.get('Cube');"#;
    assert_eq!(b.result(&format!(r#"{init}
ob.empty_display_size=2;
ob.empty_display_size=3;
const size=ob.empty_display_size;
ob['empty_display_size']=13;
ob['empty_display_size']=14;
const value=ob['empty_display_size'];
ob['empty_display_size']=15;
const after=ob.get('empty_display_size');
return [size,value,after,ob.empty_display_size,ob['empty_display_size']];
"#)), json!([3, 14, 15, 3, 15]));
    assert!(b.run(&format!("{init}ob['empty_display_size']=16;throw Error('rollback');")).is_err());
    assert_eq!(b.result(&format!("{init}return ob['empty_display_size'];")), json!(15));
}

#[test]
fn object_iteration_preserves_identity_and_live_transform_access() {
    let mut b = Bench::new();
    assert_eq!(b.result(r#"
const cube = D.objects.get("Cube");
const vector = cube.location;
const graph = C.evaluated_depsgraph_get();
const evaluated = cube.evaluated_get(graph);
cube["location"] = 9;
for (const object of D.objects) {
  if (object.name === "Cube") {
    object.location.x = 4;
    return [object === cube, vector.x, object["location"], object.evaluated_get(graph) === evaluated];
  }
}
"#), json!([true, 4, 9, true]));
    assert_eq!(b.result(r#"return D.objects.get("Cube").location.x;"#), json!(4));
}

#[test]
fn evaluated_mesh_attributes_read_the_same_streams_as_mesh_elements() {
    let mut b = Bench::new();
    let result = b.result(r#"
const eq=(a,b,label)=>{
  if(JSON.stringify(a)!==JSON.stringify(b)) throw Error(label+': '+JSON.stringify([a,b]));
};
const check=mesh=>{
  const attrs=mesh.attributes, keys=Array.from(attrs.keys());
  eq(attrs.length,keys.length,'attribute count');
  eq(Array.from(attrs,a=>a.name),keys,'keys order');
  eq(attrs.active?.name??null,keys[attrs.active_index]??null,'active');
  const fields=[
    ['position','POINT','FLOAT_VECTOR','vector',3,mesh.vertices,v=>Array.from(v.co)],
    ['.edge_verts','EDGE','INT32_2D','value',2,mesh.edges,v=>Array.from(v.vertices)],
    ['.corner_vert','CORNER','INT','value',1,mesh.loops,v=>v.vertex_index],
    ['.corner_edge','CORNER','INT','value',1,mesh.loops,v=>v.edge_index],
    ['material_index','FACE','INT','value',1,mesh.polygons,v=>v.material_index],
    ['sharp_face','FACE','BOOLEAN','value',1,mesh.polygons,v=>!v.use_smooth],
    ['sharp_edge','EDGE','BOOLEAN','value',1,mesh.edges,v=>v.use_edge_sharp],
  ];
  for(const [name,domain,type,prop,width,elements,read] of fields) {
    const a=attrs.get(name);
    eq([a.name,a.domain,a.data_type,a.data.length],[name,domain,type,elements.length],name);
    const out=new Array(width*elements.length);
    a.data.foreach_get(prop,out);
    eq(out,Array.from(elements,read).flat(),name+' foreach_get');
    const typed=type==='FLOAT_VECTOR'?new Float32Array(out.length):new Int32Array(out.length);
    a.data.foreach_get(prop,typed);
    eq(Array.from(typed),out.map(Number),name+' typed foreach_get');
  }
  const uv=attrs.get('UVMap'), map=mesh.uv_layers.get('UVMap');
  const a=new Float32Array(uv.data.length*2), b=new Array(a.length);
  uv.data.foreach_get('vector',a);
  const normals=new Float32Array(mesh.loops.length*3);
  mesh.corner_normals.foreach_get('vector',normals);
  map.data.foreach_get('uv',b);
  eq(Array.from(a),b,'shared UV column after reading normals');
  return keys;
};
bpy.ops.mesh.primitive_cube_add();
const o=C.object,m=o.data;
m.materials.append(D.materials.new('One'));
m.materials.append(D.materials.new('Two'));
m.polygons.forEach((p,i)=>{p.material_index=i%2;p.use_smooth=i%2===0;});
m.edges[0].use_edge_sharp=true;
const named=[['sample','FLOAT','POINT',2.5],['wide','INT','FACE',16777217],['selected','BOOLEAN','EDGE',true]];
let out=[];
for(const kind of ['NONE','SUBSURF','BEVEL','ARRAY','NODES']) {
   const mod=kind==='NONE'?null:o.modifiers.new(kind,kind);
   if(kind==='SUBSURF') mod.levels=1;
   if(kind==='BEVEL') {mod.width=.1;mod.segments=1;}
   if(kind==='ARRAY') mod.count=2;
   if(kind==='NODES') {
     const t=D.node_groups.new('Named Attribute','GeometryNodeTree');
     for(const in_out of ['INPUT','OUTPUT']) t.interface.new_socket({name:'Geometry',in_out,socket_type:'NodeSocketGeometry'});
     const i=t.nodes.new('NodeGroupInput'), z=t.nodes.new('NodeGroupOutput');
     let socket=i.outputs.get('Geometry');
     for(const [name,type,domain,value] of named) {
       const store=t.nodes.new('GeometryNodeStoreNamedAttribute');
       store.data_type=type;store.domain=domain;
       store.inputs.get('Name').default_value=name;
       store.inputs.get('Value').default_value=value;
       t.links.new(socket,store.inputs.get('Geometry'));
       socket=store.outputs.get('Geometry');
     }
     t.links.new(socket,z.inputs.get('Geometry'));
     mod.node_group=t;
   }
   if(kind==='NONE'||kind==='NODES') m.attributes.active=m.attributes.get('UVMap');
   else m.attributes.active_index=0;
   const e=o.evaluated_get(C.evaluated_depsgraph_get()), d=e.data, temp=e.to_mesh();
   eq(check(d),check(temp),kind+' data/to_mesh');
   eq(d.attributes.active.name,['SUBSURF','ARRAY'].includes(kind)?'position':'UVMap',kind+' active attribute');
   if(kind==='NONE') {
      eq(Array.from(d.attributes.keys()),Array.from(m.attributes.keys()),'source order');
      eq(d.attributes.active.name,'UVMap','source active');
      const v=temp.attributes.get('position').data[0];
      v.vector=[5,6,7];
      eq(Array.from(temp.vertices[0].co),[5,6,7],'shared position column');
      if(Array.from(d.vertices[0].co).join()==='5,6,7') throw Error('temporary copy changed evaluated mesh');
      const sourcePosition=Array.from(m.vertices[0].co), sourceActive=m.attributes.active_index;
      const a=d.attributes;
      a.active_index=1;
      eq(d.attributes.active_index,1,'evaluated active index');
      a.get('position').data[0].vector=[0,0,0];
      eq(Array.from(d.vertices[0].co),[0,0,0],'evaluated element write');
      a.get('position').data.foreach_set('vector',new Float32Array(d.vertices.length*3).fill(2));
      eq(Array.from(d.vertices[0].co),[2,2,2],'evaluated bulk write');
      a.new('evaluated_only','FLOAT','POINT').data[0].value=9;
      eq(d.attributes.get('evaluated_only').data[0].value,9,'evaluated attribute creation');
      eq(Array.from(m.vertices[0].co),sourcePosition,'source position');
      eq(m.attributes.active_index,sourceActive,'source active index');
      eq(m.attributes.get('evaluated_only'),null,'source attribute directory');
   }
   if(kind==='NODES') {
      for(const mesh of [d,temp]) {
        for(const [name,type,domain,value] of named) {
          const a=mesh.attributes.get(name);
          const count={POINT:mesh.vertices.length,FACE:mesh.polygons.length,EDGE:mesh.edges.length}[domain];
          const buf=new (type==='FLOAT'?Float32Array:Int32Array)(count);
          a.data.foreach_get('value',buf);
          eq([a.domain,a.data_type,a.data.length],[domain,type,count],name+' node attribute');
          eq(Array.from(buf),Array(count).fill(Number(value)),name+' node values');
        }
        eq(Array.from(mesh.attributes.keys()).filter(name=>name.startsWith('.ba_')),[],'internal node aliases');
      }
   }
   out.push([kind,d.vertices.length,d.edges.length,d.polygons.length,d.loops.length]);
   e.to_mesh_clear();
   if(mod) o.modifiers.remove(mod);
 }
 for(const points of [[],[[1,2,3]]]) {
   const m=D.meshes.new('No faces'), o=D.objects.new('No faces',m);
   C.scene.collection.objects.link(o);
   m.from_pydata(points,[],[],false);
   m.attributes.active=null;
   const a=o.evaluated_get(C.evaluated_depsgraph_get()).data.attributes;
   for(const name of ['.edge_verts','.corner_vert','.corner_edge']) eq(a.get(name),null,name);
   eq(a.active,null,'no active attribute');
   if(points.length) eq(Array.from(a.get('position').data[0].vector),points[0],'point only');
   else eq(a.get('position'),null,'no points');
 }
 return out;
"#);
    assert_eq!(result, json!([
        ["NONE",8,12,6,24], ["SUBSURF",26,48,24,96], ["BEVEL",24,48,26,96],
        ["ARRAY",16,24,12,48], ["NODES",8,12,6,24],
    ]));
}

#[test]
fn pack_linked_ids_hierarchy_leaves_existing_references_linked() {
    let mut b = Bench::new();
    let (_lib_dir, lib) = library();
    let script = r#"
D.libraries.load(PATH, {objects: ['Cube'], link: true});
const linked=D.objects.values().find(o=>o.name==="Cube" && o.library!==null);
C.scene.collection.objects.link(linked);
const packed=D.pack_linked_ids_hierarchy(linked);
return [linked!==packed, linked.is_linked_packed, packed.is_linked_packed,
        C.scene.collection.objects.values().includes(linked),
        !C.scene.collection.objects.values().includes(packed),
        D.pack_linked_ids_hierarchy(packed)===packed];
"#.replace("PATH", &json!(lib).to_string());
    assert_eq!(b.result(&script), json!([true,false,true,true,true,true]));
}

#[test]
fn a_blend_text_cannot_use_file_rna() {
    let mut b = Bench::new();
    let (_lib_dir, lib) = library();
    b.result(&format!(
        "D.libraries.load({}, {{objects: ['Cube'], link: true}});",
        json!(lib)
    ));
    let path = b.scratch.path().join("fixture.txt");
    std::fs::write(&path, "fixture").unwrap();
    let fixture = slashes(&path);
    let text = b.engine.create(Kind::Text, "ExternalText").unwrap();
    b.engine.set_text_filepath(text, &fixture).unwrap();
    b.engine.apidata_movieclip("Clip", &fixture).unwrap();
    b.engine.create(Kind::CacheFile, "Cache").unwrap();
    b.engine.create(Kind::Volume, "Volume").unwrap();
    let scene = b.engine.active_scene().unwrap();
    let editor = b.engine.vse_editor_create(scene).unwrap();
    b.engine
        .vse_new_strip(
            editor,
            ba_core::dom::vse::NewStrip {
                name: "FixtureSound",
                kind: "SOUND",
                channel: 1,
                start: 1,
                length: 1,
                path: &fixture,
                ..Default::default()
            },
        )
        .unwrap();

    let source = format!(
        "const fixture = {}, libraryPath = {};\n{}",
        json!(fixture),
        json!(lib),
        r#"
const im = D.images.get('FileImage'), clip = D.movieclips.get('Clip');
const tx = D.texts.get('ExternalText'), lib = D.libraries[0], snd = D.sounds[0];
const linked = D.objects.values().find(o => o.library === lib);
const strips = C.scene.sequence_editor.strips;
const cases = {
  'BlendDataFonts.load': () => D.fonts.load(fixture),
  'BlendDataImages.load': () => D.images.load(fixture),
  'BlendDataImages.load_ex': () => D.images.load_ex(fixture),
  'BlendDataLibraries.load': () => D.libraries.load(libraryPath),
  'BlendDataLibraries.write': () => D.libraries.write(fixture + '.blend', [C.scene]),
  'BlendDataMovieClips.load': () => D.movieclips.load(fixture),
  'BlendDataSounds.load': () => D.sounds.load(fixture),
  'BlendDataTexts.load': () => D.texts.load(fixture),
  'CacheFile.reload': () => D.cache_files.get('Cache').reload(),
  'ID.asset_generate_preview': () => im.asset_generate_preview(),
  'ID.make_local': () => linked.make_local(),
  'Text.is_modified': () => tx.is_modified,
  'Image.frame_duration': () => im.frame_duration,
  'Image.pack': () => im.pack(),
  'Image.reload': () => im.reload(),
  'Image.save': () => im.save({filepath: fixture + '.png'}),
  'Image.save_render': () => im.save_render(fixture + '.png'),
  'Image.unpack': () => im.unpack(),
  'Library.reload': () => lib.reload(),
  'Library.unpack': () => lib.unpack(),
  'MovieClip.fps': () => clip.fps,
  'MovieClip.reload': () => clip.reload(),
  'Sound.pack': () => snd.pack(),
  'Sound.reload': () => snd.reload(),
  'Strips.new_image': () => strips.new_image('Image', fixture, 2, 1),
  'Strips.new_movie': () => strips.new_movie('Movie', fixture, 2, 1),
  'Strips.new_sound': () => strips.new_sound('Sound', fixture, 2, 1),
  'Text.write': () => tx.write('appended'),
  'Volume.reload': () => D.volumes.get('Volume').reload()
};
const check = call => {
  try { call(); return 'ran'; }
  catch (e) { return String(e.message).includes('PERMISSION_DENIED') ? 'denied' : String(e); }
};
return {
  rna: Object.fromEntries(Object.entries(cases).map(([name, call]) => [name, check(call)])),
  pack_all: check(() => bpy.ops.file.pack_all()),
  volume_import: check(() => bpy.ops.object.volume_import({filepath: fixture}))
};
"#
    );
    b.result(&format!(
        "const im = D.images.new('FileImage', 1, 1); im.filepath = {}; im.source = 'MOVIE'; \
         D.texts.new('file-policy').from_string({});",
        json!(fixture),
        json!(source),
    ));
    let blend = b.scratch.path().join("file-policy.blend");
    b.engine.save(&blend).unwrap();
    b.engine = NativeEngine::open(&blend).unwrap();

    let policy = super::super::origin::FILE_RNA_FUNCTIONS;
    for rollback in [false, true] {
        let result = b
            .request(json!({"text": "file-policy", "rollback": rollback}))
            .unwrap();
        let observed = result["result"]["rna"].as_object().unwrap();
        assert_eq!(observed.len(), policy.len());
        for (owner, member) in policy {
            let name = format!("{owner}.{member}");
            assert_eq!(observed[&name], "denied", "{name} (rollback={rollback})");
        }
        if !rollback {
            assert_eq!(result["result"]["pack_all"], "denied");
            assert_eq!(result["result"]["volume_import"], "denied");
        }
    }
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "fixture");
    assert!(!b.scratch.path().join("fixture.txt.blend").exists());
    assert!(!b.scratch.path().join("fixture.txt.png").exists());
}

#[test]
fn parity_apidata_text_and_image_stock() {
    let mut b = Bench::new();
    let actual=b.result(r#"
const t=D.texts.new('ParityText'); t.from_string('ab\né猫c\nz');
const before=[t.current_line_index,t.current_character,t.select_end_line_index,t.select_end_character,t.is_dirty,t.is_modified,t.is_in_memory];
t.select_set(1,1,0,1);
const region=[t.region_as_string(),t.region_as_string({range:[[1,0],[1,-1]]})];
t.region_from_string('XY\nzz');
const replaced=[t.as_string(),t.current_line_index,t.current_character,t.select_end_line_index,t.select_end_character];
t.cursor_set(0,{character:1});t.write('Δ');
const written=[t.as_string(),t.lines.map(l=>l.body),t.current_line_index,t.current_character];
const im=D.images.new('ParityImage',3,2,{alpha:true});
const img=[...im.size,...im.resolution,im.channels,im.depth,im.has_data,im.file_format,im.frame_duration,im.pixels.slice(0,4),im.render_slots.length,im.tiles.length];
im.generated_type='COLOR_GRID';im.generated_width=4;
const gen=[...im.size,...im.pixels.slice(0,4)];
im.asset_generate_preview();
const p=im.preview, previewSize=p.image_pixels.length;
p.image_size=[1,1];p.image_pixels_float=[1,.5,0,1];
const preview=[previewSize,p.image_pixels[0],p.is_image_custom];
im.source='TILED';im.tiles.new(1012,'Second');
const tiles=im.tiles.values().map(t=>[t.number,t.label,t.size,t.channels,t.is_generated_tile]);
return {before,region,replaced,written,img,gen,tiles,preview};
"#);
    assert_eq!(actual["before"], json!([2, 1, 2, 1, true, false, true]));
    assert_eq!(actual["region"], json!(["b\né", "é猫c"]));
    assert_eq!(actual["replaced"], json!(["ab\nXY\nzz\nz", 2, 2, 2, 2]));
    assert_eq!(
        actual["written"],
        json!(["aΔb\nXY\nzz\nz", ["aΔb", "XY", "zz", "z"], 3, 1])
    );
    assert_eq!(
        actual["img"].as_array().unwrap()[4..],
        json!([4, 32, true, "PNG", 1, [0, 0, 0, 1], 0, 1])
            .as_array()
            .unwrap()[..]
    );
    assert!((actual["img"][2].as_f64().unwrap() - 2834.645751953125).abs() < 1e-5);
    assert_eq!(actual["preview"], json!([16384, -16744193, true]));
    let grid = actual["gen"].as_array().unwrap();
    for (a, e) in grid
        .iter()
        .zip([4., 2., 162. / 255., 137. / 255., 137. / 255., 1.])
    {
        assert!((a.as_f64().unwrap() - e).abs() < 1e-6, "{actual}");
    }
    assert_eq!(
        actual["tiles"],
        json!([
            [1001, "1001", [4, 2], 4, true],
            [1012, "Second", [0, 0], 0, false]
        ])
    );
}

#[test]
fn parity_mesh_region_selection_and_visibility_match_stock() {
    let mut b = Bench::new();
    let result = b.result(r#"
const m = D.meshes.new('Region');
m.from_pydata([[0,0,0],[1,0,0],[2,0,0],[0,1,0],[1,1,0],[2,1,0],[3,0,0]], [],
  [[0,1,4,3],[1,2,5,4]]);
const o = D.objects.new('Region', m);
C.scene.collection.objects.link(o);
C.view_layer.objects.active = o;
bpy.ops.object.mode_set({mode:"EDIT"});
bpy.ops.mesh.select_all({action:"DESELECT"});
m.vertices[0].select = true;
const points = () => Array.from(m.vertices).filter(v => v.select).map(v => v.index);
const hidden = () => Array.from(m.vertices).filter(v => v.hide).map(v => v.index);
bpy.ops.mesh.select_more({use_face_step:false});
const edgesOnly = points();
bpy.ops.mesh.select_less({use_face_step:false});
const contracted = points();
bpy.ops.mesh.select_loose();
const isolated = points();
bpy.ops.mesh.select_mode({type:"FACE",action:"ENABLE"});
bpy.ops.mesh.select_all({action:"DESELECT"});
m.polygons[0].select = true;
bpy.ops.mesh.hide();
const hiddenFace = [hidden(), Array.from(m.polygons, f => f.hide)];
bpy.ops.mesh.reveal();
bpy.ops.mesh.faces_shade_smooth();
const smooth = Array.from(m.polygons,f => f.use_smooth);
bpy.ops.mesh.region_to_loop();
return [edgesOnly,contracted,isolated,hiddenFace,smooth,Array.from(C.tool_settings.mesh_select_mode),
        Array.from(m.edges).filter(e => e.select).length, Array.from(m.polygons).filter(f => f.select).length];
"#);
    assert_eq!(result, json!([
        [0,1,3], [0], [6], [[0,3],[true,false]], [true,false], [false,true,false], 4,0
    ]));
}

#[test]
fn mesh_edit_batches_face_edits_before_evaluation_and_mode_exit() {
    let mut b = Bench::new();
    let actual = b.result(r#"
const m = D.meshes.new("Edit Repeat");
m.from_pydata([[0,0,0],[1,0,0],[2,0,0],[0,1,0],[1,1,0],[2,1,0]], [], [[0,1,4,3],[1,2,5,4]]);
const o = D.objects.new("Edit Repeat",m);
C.scene.collection.objects.link(o);
for (const item of D.objects) item.select_set(false);
C.view_layer.objects.active = o;
o.select_set(true);
for (const a of [m.vertices,m.edges,m.polygons]) a.foreach_set('select',new Uint8Array(a.length));
m.polygons[0].select = true;
C.scene.tool_settings.mesh_select_mode = [false,false,true];
bpy.ops.object.mode_set({mode:"EDIT"});
const extrude = bpy.ops.mesh.extrude_region_move;
for (let i=0; i<4; i++) {
  if (![...extrude({TRANSFORM_OT_translate:{value:[0,0,0.125]}})].includes("FINISHED")) throw Error("extrude");
}
const evaluated = o.evaluated_get(C.evaluated_depsgraph_get()).data;
const before = [evaluated.vertices.length,evaluated.polygons.length,Array.from(m.polygons[0].vertices,v=>m.vertices[v].co.z)];
bpy.ops.mesh.delete({type:"ONLY_FACE"});
bpy.ops.object.mode_set({mode:"OBJECT"});
return [before,m.vertices.length,m.polygons.length,Array.from(m.polygons[0].vertices)];
"#);
    assert_eq!(actual, json!([ [22,18,[0.5,0.5,0.5,0.5]],22,17,[1,2,5,4] ]));
}

#[test]
fn bulk_reads_and_replaces_a_mesh_in_edit_mode() {
    let mut b = Bench::new();
    b.result(r#"
const m = D.meshes.new("Cage");
m.from_pydata([[0,0,0],[1,0,0],[2,0,0],[0,1,0],[1,1,0],[2,1,0]], [], [[0,1,4,3],[1,2,5,4]]);
const o = D.objects.new("Cage", m);
C.scene.collection.objects.link(o);
for (const item of D.objects) item.select_set(false);
C.view_layer.objects.active = o;
o.select_set(true);
m.polygons.foreach_set("select", new Uint8Array([1,0]));
C.scene.tool_settings.mesh_select_mode = [false,false,true];
bpy.ops.object.mode_set({mode:"EDIT"});
return true;
"#);
    let start = b.engine.checkpoint();
    let extrude = r#"
const op = () => bpy.ops.mesh.extrude_region_move({TRANSFORM_OT_translate:{value:[0,0,0.125]}});
op(); op();
"#;
    let read = b.result(&format!("{extrude}\n{}", r#"
const r = await bulk.mesh_read({object:"Cage", normals:false});
return [r.positions.length / 3, D.meshes.get("Cage").vertices.length];
"#));
    assert_eq!(read, json!([14, 14]));
    b.engine.restore(&start).unwrap();
    b.result(&format!("{extrude}\n{}", r#"
await bulk.mesh_upload({object:"Cage", positions:new Float32Array([0,0,0, 1,0,0, 0,1,0]),
  face_vertices:new Int32Array([0,1,2]), face_sizes:new Int32Array([3])});
return true;
"#));
    assert_eq!(b.result(r#"return D.meshes.get("Cage").vertices.length;"#), json!(3));
}

#[test]
fn shape_instances_link_to_the_active_collection_with_or_without_name_collisions() {
    let mut b = Bench::new();
    let collections = b.result(r#"
const c = D.collections.new("Props");
C.scene.collection.children.link(c);
for (const layer of C.view_layer.layer_collection.children)
  if (layer.name === "Props") C.view_layer.active_layer_collection = layer;
ba.shape.box(1).put("Proto");
ba.shape.inst("Proto", [[1,0,0]], {prefix:"A"});
D.objects.new("B_1", D.objects.get("Proto").data);
ba.shape.inst("Proto", [[1,0,0],[2,0,0]], {prefix:"B"});
return ["A_0","B_0"].map(name => Array.from(D.objects.get(name).users_collection, c => c.name));
"#);
    assert_eq!(collections, json!([["Props"], ["Props"]]));
}

#[test]
fn mesh_edits_match_reload_across_script_calls_and_authored_changes() {
    let mut b = Bench::new();
    b.result(r#"
const m = D.meshes.new("Cage");
m.from_pydata([[0,0,0],[1,0,0],[2,0,0],[0,1,0],[1,1,0],[2,1,0]], [], [[0,1,4,3],[1,2,5,4]]);
m.attributes.new("Region provenance", "FLOAT", "FACE");
const o = D.objects.new("Cage", m);
C.scene.collection.objects.link(o);
for (const item of D.objects) item.select_set(false);
C.view_layer.objects.active = o;
o.select_set(true);
m.polygons.foreach_set("select", new Uint8Array([1,0]));
C.scene.tool_settings.mesh_select_mode = [false,false,true];
bpy.ops.object.mode_set({mode:"EDIT"});
return true;
"#);
    let extrude = r#"
const op = () => [...bpy.ops.mesh.extrude_region_move({TRANSFORM_OT_translate:{value:[0,0,0.125]}})];
op();
const status = op();
const m = D.meshes.get("Cage");
const cap = Array.from(m.vertices).slice(-4).map(v => Array.from(v.co));
return [status, m.vertices.length, m.polygons.length, cap];
"#;
    assert_eq!(b.result(extrude), json!([["FINISHED"], 14, 10, [
        [0,0,0.25], [0,1,0.25], [1,0,0.25], [1,1,0.25]
    ]]));
    let object = b.engine.find(Kind::Object, "Cage").unwrap();
    assert!(b.engine.mesh_has_live_edit(object));
    let after_one = b.engine.checkpoint();
    let twice = b.result(extrude);
    assert_eq!(twice, json!([["FINISHED"], 22, 18, [
        [0,0,0.5], [0,1,0.5], [1,0,0.5], [1,1,0.5]
    ]]));
    assert!(b.engine.mesh_has_live_edit(object));
    b.engine.restore(&after_one).unwrap();
    assert!(!b.engine.mesh_has_live_edit(object));
    assert_eq!(b.result(extrude), twice);

    b.result(r#"D.meshes.get("Cage").vertices[0].co = [0,0,5]; return true;"#);
    b.result(extrude);
    assert_eq!(b.result(r#"return Array.from(D.meshes.get("Cage").vertices[0].co);"#), json!([0,0,5]));
}

#[test]
fn bmesh_connected_weld_keeps_disconnected_coincident_vertices_and_first_target() {
    let mut b = Bench::new();
    let actual = b.result(r#"
import bmesh from "bmesh";
const me = D.meshes.new("Connected");
me.from_pydata([[0,0,0],[0.125,0,0],[0,0,0],[0.25,0,0]], [[0,1],[1,3]], []);
const bm = bmesh.new();
bm.from_mesh(me);
bmesh.ops.remove_doubles(bm, {verts:[bm.verts[1],bm.verts[0],bm.verts[2],bm.verts[3]],dist:0.2,use_connected:true});
return Array.from(bm.verts, v => v.co.x);
"#);
    assert_eq!(actual, json!([0.125, 0]));
}

#[test]
fn bmesh_extrude_single_vertex_returns_the_duplicate_not_the_connection() {
    let mut b = Bench::new();
    let actual = b.result(r#"
import bmesh from "bmesh";
const me = D.meshes.new("Wire");
me.from_pydata([[1,2,3]], [], []);
const bm = bmesh.new();
bm.from_mesh(me);
const {geom} = bmesh.ops.extrude_face_region(bm, {geom: [bm.verts[0]]});
bmesh.ops.translate(bm, {verts: geom, vec: [0,0,2]});
return [geom.map(v=>Array.from(v.co)), Array.from(bm.edges[0].verts, v=>Array.from(v.co))];
"#);
    assert_eq!(actual, json!([[[1,2,5]], [[1,2,3],[1,2,5]]]));
}

#[test]
fn bmesh_extrude_region_keeps_originals_until_an_input_edge_touches_an_outside_face() {
    let mut b = Bench::new();
    let actual = b.result(r#"
import bmesh from "bmesh";
const me = D.meshes.new("Strip and Island");
me.from_pydata(
  [[0,0,0],[1,0,0],[2,0,0],[0,1,0],[1,1,0],[2,1,0],[4,0,0],[5,0,0],[5,1,0],[4,1,0]],
  [], [[0,1,4,3],[1,2,5,4],[6,7,8,9]]
);
return [
  [[0],0,false,false], [[0],0,false,true], [[0],1,false,false], [[0],2,false,false],
  [[0],2,true,false], [[0],2,true,true], [[0,2],2,false,false], [[0,1],2,false,false],
].map(([ids, include, use_keep_orig, skip_input_flip]) => {
  const bm = bmesh.new();
  bm.from_mesh(me);
  const input = ids.map(i => bm.faces[i]);
  const edges = include === 2 ? [...new Set(input.flatMap(f => Array.from(f.edges)))]
    : include === 1 ? [input[0].edges[0]] : [];
  const {geom} = bmesh.ops.extrude_face_region(bm, {geom:[...edges,...input], use_keep_orig, skip_input_flip});
  const newVerts = geom.filter(e => e.co !== undefined);
  bmesh.ops.translate(bm, {verts:newVerts, vec:[0,0,1]});
  const original = ids.map(i => {
    const signature = Array.from(me.polygons[i].vertices).slice().sort((a,b)=>a-b).join();
    const face = Array.from(bm.faces).find(f => Array.from(f.verts, v=>v.index).sort((a,b)=>a-b).join() === signature);
    return face ? Array.from(face.verts, v=>v.index) : null;
  });
  return [bm.faces.length, geom.length, original];
});
"#);
    assert_eq!(actual, json!([
        [8,9,[[0,3,4,1]]], [8,9,[[0,1,4,3]]], [8,9,[[0,3,4,1]]], [7,9,[null]],
        [8,9,[[0,3,4,1]]], [8,9,[[0,1,4,3]]], [11,18,[null,null]], [11,15,[[0,3,4,1],[1,4,5,2]]],
    ]));
}

#[test]
fn pydata_row_forms_keep_coordinates_edge_order_and_wrapping_indices() {
    let mut b = Bench::new();
    let actual = b.result(r#"
import {Vector} from "mathutils";
const custom = [9,9,9]; custom.toArray = () => [0,1,0];
const rows = [Vector([0,0,0]), ["1",0,0], new Float64Array([0,1,0])];
return [rows, {0:rows[0],1:rows[1],2:rows[2],length:3}, [rows[0],rows[1],custom]].map((verts, i) => {
  const m = D.meshes.new("Triangle"+i);
  m.from_pydata(verts, [[4294967296,1]], [[0,1,2]]);
  return [Array.from(m.vertices, v=>v.co.toArray()), Array.from(m.edges, e=>Array.from(e.vertices))];
});
"#);
    let triangle = json!([[[0,0,0], [1,0,0], [0,1,0]], [[0,1], [0,2], [1,2]]]);
    assert_eq!(actual, json!([triangle, triangle, triangle]));
    assert_eq!(b.result(r#"
const me = D.meshes.new("Invalid");
return [[[0,1]], [[0,1,NaN]]].map(rows => {
  try { me.from_pydata(rows, [], []); } catch (error) { return [error.name, error.code]; }
});
"#), json!([["TypeError","RNA_VALUE"],["Error","RNA_VALUE"]]));
}

#[test]
fn parity_bmesh_stock_operators_expose_blender_output_slots() {
    let mut b = Bench::new();
    let actual = b.result(r#"
import bmesh from 'bmesh';
const source = D.meshes.new("Two Quads");
source.from_pydata([[0,0,0],[1,0,0],[2,0,0],[0,1,0],[1,1,0],[2,1,0]], [], [[0,1,4,3],[1,2,5,4]]);
const count = bm => [bm.verts.length, bm.edges.length, bm.faces.length];
const kinds = items => [
  items.filter(e => e.co !== undefined).length,
  items.filter(e => e.co === undefined && e.edges === undefined).length,
  items.filter(e => e.edges !== undefined).length,
];
const cases = [
  bm => {
    const f = bm.faces[0];
    if (f.verts[0] !== bm.verts[0] || !f.edges[0].verts.includes(bm.verts[0])) throw Error("link identity");
    const out = bmesh.ops.extrude_face_region(bm, {geom:[...f.edges, f]});
    const verts = out.geom.filter(v => v.co !== undefined);
    bmesh.ops.translate(bm, {verts, vec:[0,0,0.125]});
    return [kinds(out.geom), verts[0].co.z];
  },
  bm => [bmesh.ops.inset_individual(bm, {faces:[bm.faces[0]], thickness:0.1}).faces.length],
  bm => {
    const out = bmesh.ops.subdivide_edges(bm, {edges:bm.edges, cuts:1, use_grid_fill:true});
    return [kinds(out.geom_inner), kinds(out.geom_split), kinds(out.geom)];
  },
  bm => [bmesh.ops.dissolve_faces(bm, {faces:bm.faces}).region.length],
  bm => {
    const out = bmesh.ops.bisect_plane(bm, {geom:[...bm.verts,...bm.edges,...bm.faces],
      dist:0.001, plane_co:[0.5,0,0], plane_no:[1,0,0], clear_inner:true});
    return [kinds(out.geom_cut), kinds(out.geom)];
  },
  bm => [bmesh.ops.recalc_face_normals(bm, {faces:bm.faces}) === undefined],
  bm => [bmesh.ops.remove_doubles(bm, {verts:bm.verts, dist:0.1}) === undefined],
];
return cases.map(op => {
  const bm = bmesh.new(); bm.from_mesh(source);
  const result = [op(bm), count(bm)];
  bm.free();
  return result;
});
"#);
    assert_eq!(actual, json!([
        [[[4,4,1],0.125],[10,15,6]], [[4],[10,15,6]],
        [[[9,8,6],[7,14,0],[9,22,8]],[15,22,8]],
        [[1],[6,6,1]], [[[2,1,0],[6,7,2]],[6,7,2]],
        [[true],[6,7,2]], [[true],[6,7,2]],
    ]));
}

#[test]
fn parity_bmesh_bevel_default_profile_matches_stock() {
    let mut b = Bench::new();
    let actual = b.result(r#"
import bmesh from 'bmesh';
const cube = D.objects.Cube.data;
const results = [];
for (const profile of [undefined, 0.5]) {
  const bm = bmesh.new();
  bm.from_mesh(cube);
  const opts = {geom: bm.edges, affect: "EDGES", offset: 0.2, segments: 2};
  if (profile !== undefined) opts.profile = profile;
  const bevel = bmesh.ops.bevel(bm, opts);
  const output = D.meshes.new("Bevel");
  bm.to_mesh(output);
  const corner = Array.from(output.vertices).find(v => Math.abs(Math.abs(v.co.x) - Math.abs(v.co.y)) < 1e-6
    && Math.abs(Math.abs(v.co.y) - Math.abs(v.co.z)) < 1e-6);
  results.push([output.vertices.length, output.edges.length, output.polygons.length, bevel.faces.length,
    Math.abs(corner.co.x)]);
  bm.free();
}
return [cube.vertices.length, results];
"#);
    assert_eq!(actual[0], 8);
    for (row, (counts, corner)) in actual[1].as_array().unwrap().iter().zip([
        ([32, 60, 30, 24], 0.8),
        ([56, 108, 54, 48], 0.91547005),
    ]) {
        assert_eq!(&row.as_array().unwrap()[..4], json!(counts).as_array().unwrap());
        assert!((row[4].as_f64().unwrap() - corner).abs() < 2e-6, "{row}");
    }
}

#[test]
fn parity_edit_mesh_bevel_inner_square_profile_merges_corner_boundaries() {
    let mut b = Bench::new();
    let result = b.result(r#"
const cube = D.objects.Cube;
C.view_layer.objects.active = cube;
cube.select_set(true);
bpy.ops.object.mode_set({mode:"EDIT"});
bpy.ops.mesh.select_mode({type:"EDGE", action:"ENABLE"});
bpy.ops.mesh.select_all({action:"SELECT"});
bpy.ops.mesh.bevel({affect:"EDGES", offset:0.2, segments:2, profile:0});
bpy.ops.object.mode_set({mode:"OBJECT"});
const m = cube.data;
const corner = Array.from(m.vertices).find(v => Math.abs(Math.abs(v.co.x) - Math.abs(v.co.y)) < 1e-6
  && Math.abs(Math.abs(v.co.y) - Math.abs(v.co.z)) < 1e-6);
return [m.vertices.length, m.edges.length, m.polygons.length, Math.abs(corner.co.x)];
"#);
    assert_eq!(&result.as_array().unwrap()[..3], &[json!(32), json!(60), json!(30)]);
    assert!((result[3].as_f64().unwrap() - 0.8).abs() < 2e-6);
}

#[test]
fn parity_spin_editor_angle_has_the_opposite_sign_of_bmesh() {
    let mut b = Bench::new();
    let result = b.result(r#"
import bmesh from 'bmesh';
const m = D.meshes.new("Spin");
m.from_pydata([[1,0,0]], [], []);
const bm = bmesh.new();
bm.from_mesh(m);
const angle = Math.PI / 2;
const raw = bmesh.ops.spin(bm, {geom: bm.verts, cent:[0,0,0], axis:[0,0,1], angle, steps:1});
const last = raw.geom_last.length;
const rawOut = D.meshes.new("Raw spin");
bm.to_mesh(rawOut);
bm.free();
const ob = D.objects.new("Spin", m);
C.scene.collection.objects.link(ob);
bpy.ops.object.select_all({action:"DESELECT"});
ob.select_set(true);
C.view_layer.objects.active = ob;
bpy.ops.object.mode_set({mode:"EDIT"});
bpy.ops.mesh.select_all({action:"SELECT"});
bpy.ops.mesh.spin({center:[0,0,0],axis:[0,0,1],angle,steps:1});
bpy.ops.object.mode_set({mode:"OBJECT"});
return [m.vertices.length, m.edges.length, m.polygons.length,
        Array.from(m.vertices[1].co), Boolean(m.vertices[1].select),
        last, Array.from(rawOut.vertices[1].co)];
"#);
    assert_eq!(&result.as_array().unwrap()[..3], &[json!(2), json!(1), json!(0)]);
    assert_eq!(result[4], json!(true));
    assert_eq!(result[5], json!(1));
    for (point, y) in [(&result[3], -1.0), (&result[6], 1.0)] {
        for (axis, expected) in [0.0, y, 0.0].into_iter().enumerate() {
            assert!((point[axis].as_f64().unwrap() - expected).abs() < 1e-6);
        }
    }
}

#[test]
fn parity_curve_primitives_and_edited_nurbs_surface_match_stock() {
    let mut b = Bench::new();
    let actual = b.result(r#"
bpy.ops.curve.primitive_bezier_circle_add({radius: 2});
const circle = C.object;
const spl = circle.data.splines[0];
const bez = [circle.type, spl.type, spl.use_cyclic_u, spl.bezier_points.length,
             Array.from(spl.bezier_points[0].co), spl.bezier_points[0].handle_right.y];
bpy.ops.surface.primitive_nurbs_surface_surface_add({});
const o = C.object, s = o.data.splines[0];
s.points[0].co = [-1.5, -1.5, 2, 1];
const m = o.evaluated_get(C.evaluated_depsgraph_get()).to_mesh();
const grid = [o.type, s.point_count_u, s.point_count_v, m.vertices.length, m.edges.length,
              m.polygons.length, Array.from(m.polygons[0].vertices),
              [0, 2, 255].map(i => Array.from(m.vertices[i].co))];
bpy.ops.object.metaball_add({type:'ELLIPSOID'});
const e = C.object.data.elements[0];
const meta = [C.object.type, e.type, e.radius, e.size_x, e.size_y];
bpy.ops.object.empty_add({type:'CIRCLE', radius:0.5});
return [bez, grid, meta, [C.object.type, C.object.empty_display_type, C.object.empty_display_size]];
"#);
    assert_eq!(&actual[0].as_array().unwrap()[..5], &json!(["CURVE", "BEZIER", true, 4, [-2,0,0]]).as_array().unwrap()[..]);
    assert!((actual[0][5].as_f64().unwrap() - 1.104_250_43).abs() < 1e-6);
    assert_eq!(&actual[1].as_array().unwrap()[..7], &json!(["SURFACE", 4, 4, 256, 480, 225, [1,17,16,0]]).as_array().unwrap()[..]);
    for (point, stock) in actual[1][7].as_array().unwrap().iter().zip([
        [-0.5, -0.500_000_06, 0.750_000_06],
        [-0.366_666_8, -0.499_999_97, 0.778_757_21],
        [0.499_999_08, 0.499_999_08, 0.694_445_25],
    ]) {
        for (coord, reference) in point.as_array().unwrap().iter().zip(stock) {
            assert!((coord.as_f64().unwrap() - reference).abs() < 1e-5, "{point} ≠ {stock:?}");
        }
    }
    assert_eq!(&actual[2].as_array().unwrap()[..3], &json!(["META", "ELLIPSOID", 2]).as_array().unwrap()[..]);
    assert!((actual[2][3].as_f64().unwrap() - 1.2).abs() < 1e-6);
    assert!((actual[2][4].as_f64().unwrap() - 0.8).abs() < 1e-6);
    assert_eq!(actual[3], json!(["EMPTY", "CIRCLE", 0.5]));
}

#[test]
fn parity_armature_auto_solves_stock_bone_heat_weights() {
    let mut b = Bench::new();
    let value = b.result(r#"
const rig = D.objects.new("Rig", D.armatures.new("Rig"));
C.scene.collection.objects.link(rig);
C.view_layer.objects.active = rig;
rig.select_set(true);
bpy.ops.object.mode_set({mode:"EDIT"});
const a = rig.data.edit_bones.new("A");
a.head = [0,0,0]; a.tail = [0,1,0];
const b = rig.data.edit_bones.new("B");
b.head = [0,1,0]; b.tail = [0,2,0]; b.parent = a; b.use_connect = true;
bpy.ops.object.mode_set({mode:"OBJECT"});
const mesh = D.meshes.new("Skin");
mesh.from_pydata([[-1,-1,-1],[1,-1,-1],[1,1,-1],[-1,1,-1],[-1,-1,1],[1,-1,1],[1,1,1],[-1,1,1]], [],
  [[3,2,1,0],[4,5,6,7],[0,1,5,4],[1,2,6,5],[2,3,7,6],[3,0,4,7]]);
const skin = D.objects.new("Skin", mesh);
C.scene.collection.objects.link(skin);
skin.scale = [0.2,1,0.2]; skin.location.y = 0.75; skin.select_set(true);
bpy.ops.object.parent_set({type:"ARMATURE_AUTO"});
return [skin.parent.name, skin.modifiers[0].object.name,
  Array.from(mesh.vertices, v => Array.from(v.groups, g => [skin.vertex_groups.get(g.group).name, g.weight]))];
"#);
    assert_eq!(value[0], "Rig");
    assert_eq!(value[1], "Rig");
    let vertices = value[2].as_array().unwrap();
    assert_eq!(vertices.len(), 8);
    for (row, (bone, weight)) in vertices.iter().zip([
        ("A", 0.983643949), ("A", 0.983283281), ("B", 0.987052262), ("B", 0.989829361),
        ("A", 0.983283281), ("A", 0.983643949), ("B", 0.989829361), ("B", 0.987052262),
    ]) {
        assert_eq!(row.as_array().unwrap().len(), 1);
        assert_eq!(row[0][0], bone);
        assert!((row[0][1].as_f64().unwrap() - weight).abs() < 2e-5, "{row} ≠ {weight}");
    }
}

#[test]
fn parity_legacy_hair_exposes_unresampled_stock_keys() {
    let mut b = Bench::new();
    let actual = b.result(r#"
const mesh = D.meshes.new("HairMesh");
mesh.from_pydata([[-1,-1,-1],[1,-1,-1],[1,1,-1],[-1,1,-1],[-1,-1,1],[1,-1,1],[1,1,1],[-1,1,1]], [],
  [[3,2,1,0],[4,5,6,7],[0,1,5,4],[1,2,6,5],[2,3,7,6],[3,0,4,7]]);
const o = D.objects.new("Hair", mesh);
C.scene.collection.objects.link(o);
C.view_layer.objects.active = o;
bpy.ops.object.particle_system_add();
const settings = o.particle_systems[0].settings;
settings.type = "HAIR"; settings.count = 8; settings.hair_length = 0.4;
C.scene.frame_set(6);
const particles = o.evaluated_get(C.evaluated_depsgraph_get()).particle_systems[0].particles;
return [
  particles.length, particles.reduce((n,p) => n + p.hair_keys.length, 0),
  particles.filter(p => p.alive_state === "ALIVE").length,
  particles[0].hair_keys.map(k => [k.time, k.weight, k.co_local.z, k.co.z])
];
"#);
    assert_eq!(&actual.as_array().unwrap()[..3], &json!([8,48,0]).as_array().unwrap()[..]);
    for (row, stock) in actual[3].as_array().unwrap().iter().zip([
        [0.,1.,0.,-1.], [20.,0.8,0.08,-1.08], [40.,0.6,0.16,-1.16],
        [60.,0.4,0.24,-1.24], [80.,0.2,0.32,-1.32], [100.,0.,0.4,-1.4],
    ]) {
        for (value, expected) in row.as_array().unwrap().iter().zip(stock) {
            assert!((value.as_f64().unwrap() - expected).abs() < 2e-5, "{row} ≠ {stock:?}");
        }
    }
}

#[test]
fn parity_free_soft_body_falls_with_stock_cpu_integrator() {
    let mut b = Bench::new();
    let actual = b.result(r#"
const o = D.objects.Cube;
const modifier = o.modifiers.new("Soft Body", "SOFT_BODY");
modifier.settings.use_goal = false;
return [1,2,3,4,5,6].map(frame => {
  C.scene.frame_set(frame);
  const m = o.evaluated_get(C.evaluated_depsgraph_get()).to_mesh();
  return Math.min(...m.vertices.map(v => v.co.z));
});
"#);
    for (actual, stock) in actual.as_array().unwrap().iter().zip([
        -1.0, -1.005_386_233, -1.020_531_058, -1.045_385_957, -1.079_902_291, -1.124_031_901,
    ]) {
        assert!((actual.as_f64().unwrap() - stock).abs() < 1e-5, "{actual} ≠ {stock}");
    }
}

#[test]
fn parity_lattice_modifier_moves_the_mesh_with_stock_default_strength() {
    let mut b = Bench::new();
    let actual = b.result(r#"
const cage = D.lattices.new("Cage");
const target = D.meshes.new("Target");
target.from_pydata([[-1,-1,-1], [1,1,1]], [], []);
const o = D.objects.new("Target", target), l = D.objects.new("Cage", cage);
C.scene.collection.objects.link(o); C.scene.collection.objects.link(l);
cage.points[7].co_deform = [0.5, 0.5, 1];
const mod = o.modifiers.new("Cage", "LATTICE");
mod.object = l;
const e = o.evaluated_get(C.evaluated_depsgraph_get());
return [mod.strength, e.to_mesh().vertices.map(v => v.co.z)];
"#);
    assert_eq!(actual[0], 1.0);
    for (actual, stock) in actual[1].as_array().unwrap().iter().zip([-0.999_995_47, 1.469_396_83]) {
        assert!((actual.as_f64().unwrap() - stock).abs() < 1e-6, "{actual} ≠ {stock}");
    }
}

#[test]
fn parity_apidata_defaults_data_and_context_stock() {
    let mut b = Bench::new();
    let actual=b.result(r#"
const sc=C.scene;
sc.frame_float=12.25;
const frames=[sc.frame_current,sc.frame_subframe,sc.frame_float,sc.frame_current_final];
sc.render.filepath='//show/shot##_test';
const paths=[sc.render.frame_path({frame:12}),sc.render.file_extension,sc.render.is_movie_format,sc.render.has_multiple_engines];
const la=D.lattices.new('ParityLattice'),mb=D.metaballs.new('ParityMetaball'),el=mb.elements.new();
const laOut=[la.points_u,la.points_v,la.points_w,la.interpolation_type_u,la.points.map(p=>Array.from(p.co))];
const mbOut=[mb.resolution,mb.render_resolution,mb.threshold,el.type,el.radius,el.stiffness,el.size_x,el.size_y,el.size_z];
el.co=[1,2,3];la.points[0].co_deform=[0,1,2];
const sp=D.speakers.new('ParitySpeaker'),lp=D.lightprobes.new('ParityProbe','SPHERE');
const simple=[sp.volume,sp.pitch,sp.distance_reference,lp.type,lp.influence_distance,lp.clip_start,lp.clip_end];
const col=D.collections.new('ParityCollection'), sub=D.collections.new('ParityChild');sc.collection.children.link(col);col.children.link(sub);
const e=D.objects.new('ParityEmpty',null);sub.objects.link(e);sub.objects.link(D.objects.Cube);D.objects.Cube.select_set(true);
const lc=C.view_layer.layer_collection.children.get(col.name);
const collections=[col.children_recursive.map(x=>x.name),col.all_objects.map(x=>x.name),lc.has_objects(),lc.visible_get(),lc.has_selected_objects(C.view_layer),col.collection_objects.length,col.collection_children.length];
const original=C.object;
const context=C.temp_override({active_object:e},()=>[C.object===e,C.copy().active_object===e,C.path_resolve('active_object.name')]);
const graph=C.evaluated_depsgraph_get();
return {frames,paths,laOut,mbOut,simple,collections,context,restored:C.object===original,graph:graph.object_instances.some(i=>i.object.original===e),blocks:D.all_ids.get('ParityMetaball')===mb};
"#);
    assert_eq!(actual["frames"], json!([12, 0.25, 12.25, 12.25]));
    assert_eq!(
        actual["paths"],
        json!(["show/shot12_test.png", ".png", false, true])
    );
    let p = (-1..=1)
        .step_by(2)
        .flat_map(|z| {
            (-1..=1).step_by(2).flat_map(move |y| {
                (-1..=1)
                    .step_by(2)
                    .map(move |x| [f64::from(x) / 2., f64::from(y) / 2., f64::from(z) / 2.])
            })
        })
        .collect::<Vec<_>>();
    assert_eq!(actual["laOut"], json!([2, 2, 2, "KEY_BSPLINE", p]));
    assert_eq!(
        actual["mbOut"].as_array().unwrap()[3..],
        json!(["BALL", 2, 2, 1, 1, 1]).as_array().unwrap()[..]
    );
    for (a, e) in actual["mbOut"]
        .as_array()
        .unwrap()
        .iter()
        .zip([0.4, 0.2, 0.6])
    {
        assert!((a.as_f64().unwrap() - e).abs() < 1e-6);
    }
    assert_eq!(
        actual["simple"],
        json!([1, 1, 1, "SPHERE", 2.5, 0.800000011920929, 20])
    );
    assert_eq!(
        actual["collections"],
        json!([
            ["ParityChild"],
            ["ParityEmpty", "Cube"],
            false,
            true,
            true,
            0,
            1
        ])
    );
    assert_eq!(actual["context"], json!([true, true, "ParityEmpty"]));
    for k in ["graph", "blocks", "restored"] {
        assert_eq!(actual[k], true, "{actual}");
    }
    let reopen = NativeEngine::from_bytes(b.engine.exact_save()).unwrap();
    assert_eq!(
        reopen
            .apidata_lattice_dims(reopen.find(Kind::Lattice, "ParityLattice").unwrap())
            .unwrap(),
        [2; 3]
    );
    assert_eq!(
        reopen
            .collection_items(
                reopen.find(Kind::MetaBall, "ParityMetaball").unwrap(),
                "elements"
            )
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn parity_apidata_temp_data_keying_and_orientation() {
    let mut b = Bench::new();
    let actual=b.result(r#"
const s=C.scene,o=D.objects.Cube;
let escaped;
const isolated=D.temp_data({filepath:'/isolated.blend'},tmp=>{
  const empty=[tmp.filepath,tmp.all_ids.length,tmp.scenes.length,tmp.objects.length,D.objects.length,C.scene.name];
  const me=tmp.meshes.new('Scratch'),ob=tmp.objects.new('Cube',me);
  escaped=ob;
  return [empty,tmp.objects.get('Cube')===ob,ob.data===me,D.objects.Cube===o];
});
let freed=false;try{escaped.name;}catch(err){freed=err.code==='RNA_REMOVED';}
const set=s.keying_sets.new({idname:'P',name:'Position'});
const path=set.paths.add({target_id:o,data_path:'location'});
const result=[s.keying_sets.active===set,s.keying_sets.active_index,set.bl_idname,set.bl_label,set.is_path_absolute,set.paths.active===path,path.id===o,path.id_type,path.data_path,path.array_index,path.use_entire_array,path.group_method,s.keying_sets_all.get('Location').bl_label];
set.paths.remove(path);
const slots=s.transform_orientation_slots;
const defaults=slots.map(x=>x.type);slots[1].type='LOCAL';
return {isolated,freed,result,defaults,newType:slots[1].type,pathCount:set.paths.length,pref:C.preferences.filepaths.save_version};
"#);
    assert_eq!(
        actual["isolated"],
        json!([["/isolated.blend", 0, 0, 0, 3, "Scene"], true, true, true])
    );
    assert_eq!(actual["freed"], true);
    assert_eq!(
        actual["result"],
        json!([
            true,
            0,
            "P",
            "Position",
            true,
            true,
            true,
            "OBJECT",
            "location",
            0,
            true,
            "KEYINGSET",
            "Location"
        ])
    );
    assert_eq!(
        actual["defaults"],
        json!(["GLOBAL", "DEFAULT", "DEFAULT", "DEFAULT"])
    );
    assert_eq!(actual["newType"], "LOCAL");
    assert_eq!(actual["pathCount"], 0);
    assert_eq!(actual["pref"], 1);
}

#[test]
fn parity_apidata_lifecycle_nodes_and_textures_stock() {
    let mut b = Bench::new();
    let actual=b.result(r#"
const me=D.meshes.new('ParityMesh'),ob=D.objects.new('ParityObject',me);C.scene.collection.objects.link(ob);
const id=[me.name_full,me.original===me,me.is_embedded_data,me.is_evaluated,me.is_runtime_data,me.use_extra_user,ob.user_of_id(me),me.users,me.bl_rna.identifier];
me.use_extra_user=true;const extra=[me.users,me.use_extra_user];me.use_extra_user=false;
const other=D.meshes.new('Other');const rename=[other.rename('ParityMesh'),other.name,me.rename('Other'),me.rename(me.name)];
me.user_remap(other);const remap=[ob.data.name,me.users,other.users,D.user_map({subset:[other]}).get(other).has(ob)];
const nt=D.node_groups.new('ParityNodes','ShaderNodeTree'),n=nt.nodes.new('ShaderNodeValue'),o=nt.nodes.new('ShaderNodeOutputMaterial');
const l=nt.links.new(n.outputs[0],o.inputs.get('Displacement'));
const node=[nt.type,n.type,n.bl_label,n.bl_static_type,n.poll(nt),n.internal_links.length,n.outputs[0].node===n,l.is_valid,l.is_muted,l.is_hidden,nt.contains_tree(nt),nt.get_output_node('ALL').name];
const tex={};for(const type of ['NONE','BLEND','CLOUDS','WOOD','MARBLE','MAGIC','STUCCI','MUSGRAVE','VORONOI','DISTORTED_NOISE']){
 const t=D.textures.new(type,type);tex[type]=t.evaluate([.25,.75,.1]);
}
return {id,extra,rename,remap,node,tex};
"#);
    assert_eq!(
        actual["id"],
        json!(["ParityMesh", true, false, false, false, false, 1, 1, "Mesh"])
    );
    assert_eq!(actual["extra"], json!([1, true]));
    assert_eq!(
        actual["rename"],
        json!([
            "RENAMED_COLLISION_ADJUSTED",
            "ParityMesh.001",
            "RENAMED_NO_COLLISION",
            "UNCHANGED"
        ])
    );
    assert_eq!(actual["remap"], json!(["ParityMesh.001", 0, 1, true]));
    assert_eq!(
        actual["node"],
        json!([
            "SHADER",
            "VALUE",
            "Value",
            "VALUE",
            true,
            0,
            true,
            true,
            false,
            false,
            true,
            "Material Output"
        ])
    );
    for (name, value) in [
        ("NONE", 0.),
        ("BLEND", 0.625),
        ("CLOUDS", 0.40937626361846924),
        ("WOOD", 0.000004887580871582031),
        ("MARBLE", 0.976607084274292),
        ("MAGIC", 0.4648935794830322),
        ("STUCCI", 0.3826979994773865),
        ("MUSGRAVE", 0.559226393699646),
        ("VORONOI", 0.3646494150161743),
        ("DISTORTED_NOISE", 0.47412896156311035),
    ] {
        let got = actual["tex"][name][3].as_f64().unwrap_or(f64::NAN);
        assert!((got - value).abs() < 1e-5, "{name} {got} != {value}");
    }
}
