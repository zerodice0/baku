/* Blender data and context extensions, over the same generation-checked RNA handles. */
function __ad(op, self, ...args) { return __host.apidata(op, self.__h, ...args.map(__unwrap)); }
function __adRaw(o, k, ...args) { return __ad("raw", o, k, ...args); }
function __adType(value, type, key) {
  if(typeof value!==type || type==="number" && !Number.isFinite(value))throw __err(TypeError,`${key}: expected ${type}`,"RNA_VALUE");
  return value;
}
function __adRecord(p, name, op, field) {
  __member(p, name, function () { return __wrap(__ad(op, this, field)); });
}
function __adNameKey(k) {return typeof k==="string"&&!/^(?:0|[1-9][0-9]*)$/.test(k);}
function __adCollection(rows) {
  const list=__array_collection(rows);
  for (const row of list) if (__adNameKey(row?.name) && !(row.name in list)) __hidden(list,row.name,row);
  return list;
}
function __adIdentifiers(rows) {
  const list=__array_collection(rows), index=new Map();
  for(const row of list) {
    index.set(row.identifier,row);
    if(__adNameKey(row.identifier)&&!(row.identifier in list))__hidden(list,row.identifier,row);
  }
  __method(list,"get",function(k,d=null){return typeof k==="number"?(this[k<0?this.length+k:k]??d):(index.get(k)??d);});
  __method(list,"keys",function(){return [...index.keys()];});
  __method(list,"items",function(){return [...index.entries()];});
  __method(list,"find",function(k){return typeof k==="function"?Array.prototype.find.call(this,k):this.indexOf(index.get(k));});
  return list;
}
function __adMeta(type) {
  const map=__adMeta.memo ??= new Map();
  if (map.has(type)) return map.get(type);
  const data=__host.apidatameta("type",type) ?? {identifier:type,name:type};
  const base=data.base ? __adMeta(data.base) : null;
  const rows=(old,own,fn) => __adIdentifiers([...new Map([...(old??[]).map(x=>[x.identifier,x]),...Object.keys(own??{}).map(k=>[k,fn(own[k])])]).values()]);
  const prop=(p)=>{
    const e=p.enum_items;
    if (e) p.enum_items=__adIdentifiers(Object.keys(e).map(k=>Object.freeze(e[k])));
    if (typeof p.fixed_type === "string") {
      const name=p.fixed_type;
      __member(p,"fixed_type",()=>__adMeta(name));
    }
    return Object.freeze(p);
  };
  data.properties=rows(base?.properties,data.properties,prop);
  data.functions=rows(base?.functions,data.functions, f=>{f.parameters=rows(null,f.parameters,prop);return Object.freeze(f);});
  data.base=base;
  Object.freeze(data);map.set(type,data);return data;
}
function __adRna(p,type) {
  __member(p,"__rnaTypeName",typeof type==="function" ? type : ()=>type);
  const meta=function (){return __adMeta(this.__rnaTypeName);};
  __member(p,"bl_rna",meta);
  __member(p,"rna_type",meta);
}
function __adPathResolve(root,path) {
  if (typeof path !== "string") throw __err(TypeError,"expected an RNA path","RNA_TYPE");
  let i=0, cur=root;
  while(i<path.length){
    if(cur===undefined||cur===null) throw __err(TypeError,"could not resolve RNA path '"+path+"'","RNA_VALUE");
    const rest=path.slice(i);
    const m=rest[0]==="[" ? /^\[("(?:[^"\\]|\\.)*"|[-+]?\d+)\]/.exec(rest) : /^[A-Za-z_][A-Za-z_0-9]*/.exec(rest);
    if(!m) throw __err(TypeError,"invalid RNA path '"+path+"'","RNA_VALUE");
    const key=m[1]===undefined ? m[0] : m[1][0]==='"' ? JSON.parse(m[1]) : Number(m[1]);
    if(typeof key==="string" && (key.startsWith("__")||["constructor","prototype"].includes(key))) throw __err(TypeError,"invalid RNA path '"+path+"'","RNA_VALUE");
    cur=typeof key==="number" && key<0 && typeof cur.length==="number" ? cur[cur.length+key] : cur[key];
    i+=m[0].length;
    if(path[i]===".") {i++;if(i===path.length)throw __err(TypeError,"invalid RNA path '"+path+"'","RNA_VALUE");}
    else if(i<path.length&&path[i]!=="[")throw __err(TypeError,"invalid RNA path '"+path+"'","RNA_VALUE");
  }
  if(cur===undefined)throw __err(TypeError,"could not resolve RNA path '"+path+"'","RNA_VALUE");
  return cur;
}
function __adChildPath(root, target) {
  const walk=(ob,prefix,seen)=>{
    if(ob===target)return prefix;
    if(ob==null||seen.has(ob))return null;
    seen.add(ob);
    const lists={Object:["modifiers","constraints","vertex_groups"],Scene:["timeline_markers","view_layers","keying_sets"],Text:["lines"],NodeTree:["nodes","links"],Node:["inputs","outputs"],Armature:["bones"],Pose:["bones"],PoseBone:["constraints"],MetaBall:["elements"],Image:["tiles","render_slots"]};
    const props={Object:["pose"],Camera:["dof"],Scene:["tool_settings"],ViewLayer:["layer_collection"],LayerCollection:["collection"]};
    const t=ob.__type?.endsWith("NodeTree")?"NodeTree":ob.__type;
    for(const k of props[t]??[]){const p=walk(ob[k],prefix+k+".",seen);if(p!==null)return p.endsWith(".")?p.slice(0,-1):p;}
    for(const k of lists[t]??[]) if(ob[k]) {
      let i=0;for(const el of ob[k]){
        const addr=typeof el.name==="string" ? JSON.stringify(el.name) : String(i);
        const path=prefix+k+"["+addr+"]";
        if(el===target)return path;
        const p=walk(el,path+".",seen);if(p!==null)return p;
        i++;
      }
    }
    return null;
  };
  return walk(root,"",new Set());
}
const __AD_EVAL_CALLBACKS = new Set(["filter","map","forEach","find","findIndex","some","every"]);
const __AD_EVAL_READ_METHODS = new Set([
  "get","keys","items","values","filter","map","forEach","find","findIndex","some","every",
  "count","index","slice","toArray","foreach_get","copy","path_resolve","path_from_id","as_pointer",
  "is_property_hidden","is_property_readonly","is_property_set","is_property_overridable_library",
  "evaluated_get","id_eval_get","visible_get","select_get","hide_get","holdout_get","indirect_only_get",
  "user_of_id","to_mesh","to_mesh_clear","ray_cast","closest_point_on_mesh","calc_matrix_camera",
  "calc_loop_triangles",
]);
function __adEvalView(value, graph) {
  if(value===null || typeof value!=="object" || value===graph) return value;
  const graphs=__adEvalView.graphs??=new WeakMap();
  let cache=graphs.get(graph);
  if(!cache){cache=new WeakMap();graphs.set(graph,cache);}
  if(cache.has(value))return cache.get(value);
  // RNA collections implemented as arrays still need their collection methods.
  if(Array.isArray(value) && typeof value.get!=="function")return Object.freeze(value.map(item=>__adEvalView(item,graph)));
  if(ArrayBuffer.isView(value))return value.slice();
  if(value instanceof Set)return new Set(value);
  if(typeof value.toArray==="function" && value.__type===undefined){
    return typeof value.copy==="function"?value.copy():Object.freeze(value.toArray());
  }
  const fail=()=>{throw __err(TypeError,"evaluated data is read-only","RNA_READ_ONLY");};
  const proto={};
  if(typeof value[Symbol.iterator]==="function")__method(proto,Symbol.iterator,function*(){
    for(const item of value)yield __adEvalView(item,graph);
  });
  const proxy=__host.hi(proto,k=>{
    if(k==="then"||k==="toJSON")return undefined;
    const item=value[k];
    if(k==="original"||k==="rna_type"||k==="bl_rna"||String(k).startsWith("__"))return item;
    if(typeof item!=="function"){
      if(item && item.__h!==undefined && __AD_ID_TYPES.has(item.__type))return __adEvaluated(item,graph);
      return __adEvalView(item,graph);
    }
    if(!__AD_EVAL_READ_METHODS.has(k))return fail;
    return (...args)=>{
      if(__AD_EVAL_CALLBACKS.has(k) && typeof args[0]==="function"){
        const fn=args[0];
        args[0]=(...values)=>fn(...values.map(item=>__adEvalView(item,graph)));
      }
      const result=item.apply(value,args);
      return k==="to_mesh"||k==="copy"||k==="evaluated_get"||k==="id_eval_get"
        ?result:__adEvalView(result,graph);
    };
  },fail,fail);
  cache.set(value,proxy);
  cache.set(proxy,proxy);
  return proxy;
}
function __adEvaluated(o, graph) {
  if(o.__eval)return o;
  graph ??= __adGraph(__C.view_layer);
  const graphs=__adEvaluated.graphs??=new WeakMap();
  let cache=graphs.get(graph);
  if(!cache){cache=new Map();graphs.set(graph,cache);}
  if(cache.has(o.__h))return cache.get(o.__h);
  if(o.__type==="Object"){
    const result=__adEvalView(__evaluatedObject(o.__h,graph),graph);
    cache.set(o.__h,result);
    return result;
  }
  const p=Object.create(__proto(o.__type));
  __hidden(p,"__eval",true);
  __member(p,"original",()=>o);
  if (__AD_ID_TYPES.has(o.__type)) __member(p,"is_runtime_data",()=>true);
  const evaluated=__host.hi(p,__RG);
  __hidden(evaluated,"__h",o.__h);
  const result=__adEvalView(evaluated,graph);
  cache.set(o.__h,result);
  return result;
}
const __AD_ID_NAMES={AC:"ACTION",AR:"ARMATURE",BR:"BRUSH",CA:"CAMERA",CF:"CACHEFILE",CU:"CURVE",CV:"CURVES",GD:"GREASEPENCIL_LEGACY",GP:"GREASEPENCIL",GR:"COLLECTION",IM:"IMAGE",KE:"KEY",LA:"LIGHT",LI:"LIBRARY",LP:"LIGHT_PROBE",LS:"LINESTYLE",LT:"LATTICE",MA:"MATERIAL",MB:"META",MC:"MOVIECLIP",ME:"MESH",MS:"MASK",NT:"NODETREE",OB:"OBJECT",PA:"PARTICLE",PC:"PAINTCURVE",PL:"PALETTE",PT:"POINTCLOUD",SC:"SCENE",SO:"SOUND",SK:"SPEAKER",SR:"SCREEN",TE:"TEXTURE",TX:"TEXT",VF:"FONT",VO:"VOLUME",WM:"WINDOWMANAGER",WO:"WORLD",WS:"WORKSPACE"};
const __AD_RNA_NAMES={Tex:"Texture",MetaElem:"MetaElement",ImageTile:"UDIMTile",PreviewImage:"ImagePreview",bGPdata:"Annotation",bSound:"Sound",bScreen:"Screen",wmWindow:"Window",wmWindowManager:"WindowManager"};
const __AD_ID_TYPES=new Set(["Action","Armature","Brush","Camera","CacheFile","Curve","Curves","SurfaceCurve","TextCurve","Annotation","GreasePencil","Collection","Image","Key","Light","Library","LightProbe","FreestyleLineStyle","Lattice","Material","MetaBall","MovieClip","Mesh","Mask","NodeTree","GeometryNodeTree","ShaderNodeTree","CompositorNodeTree","TextureNodeTree","Object","ParticleSettings","PaintCurve","Palette","PointCloud","Scene","Sound","Speaker","Screen","Texture","Text","VectorFont","Volume","WindowManager","World","WorkSpace","ID"]);
function __adID(p) {
  if(p.__type!=="GreasePencil")__member(p,"id_type",function(){return __AD_ID_NAMES[__ad("id_type",this)];});
  __member(p,"original",function(){return __wrap(this.__h);});
  __member(p,"is_evaluated",function(){return !!this.__eval;});
  for(const key of ["use_extra_user","is_runtime_data"])__member(p,key,function(){return __ad("idflags",this,key);},function(v){__ad("idflags",this,key,__adType(v,"boolean",key));});
  for(const key of ["is_embedded_data","is_library_indirect","is_linked_packed","is_missing","deep_hash","name_full"])__member(p,key,function(){return __ad("idflags",this,key);});
  __member(p,"preview",function(){return __wrap(__ad("preview",this));});
  __adRecord(p,"library_weak_reference","id_pointer","library_weak_reference");
  if(!Object.hasOwn(p,"evaluated_get"))__method(p,"evaluated_get",function(graph){graph=graph?.depsgraph??graph;__adRequireGraph(graph);return __adEvaluated(this,graph);});
  __method(p,"rename",function(name,opts){return __ad("rename",this,__adType(name?.name??name,"string","name"),name?.mode??opts?.mode??opts??"NEVER");});
  __method(p,"update_tag",function(opts){__ad("update_tag",this,opts?.refresh??opts??[]);});
  __method(p,"user_clear",function(){__ad("user_clear",this);});
  __method(p,"user_remap",function(item){__ad("user_remap",this,item?.new_id??item);});
  __method(p,"user_of_id",function(item){return __ad("user_of_id",this,item?.id??item);});
  __method(p,"preview_ensure",function(){return __wrap(__ad("preview_ensure",this));});
  __method(p,"asset_generate_preview",function(){__ad("asset_generate_preview",this);});
  __method(p,"animation_data_clear",function(){__ad("animation_data_clear",this);});
  __method(p,"make_local",function(opts){
    return __wrap(__host.librecord("make_local",__unwrap(this),true,
      __adType(opts?.clear_asset_data??true,"boolean","clear_asset_data"),
      __adType(opts?.clear_liboverride??false,"boolean","clear_liboverride")));
  });
}
function __adStruct(p) {
  __method(p,"path_resolve",function(path,coerce){
    const value=__adPathResolve(this,path?.path??path);
    if ((path?.coerce??coerce)!==false || value?.__mu===undefined || typeof value.toArray!=="function") return value;
    const raw={};
    const n=value.toArray().length;
    for(let i=0;i<n;i++) __member(raw,i,()=>value[i],v=>{value[i]=v;});
    __member(raw,"length",()=>n);
    __method(raw,Symbol.iterator,function*(){for(let i=0;i<n;i++)yield value[i];});
    return Object.preventExtensions(raw);
  });
  __method(p,"is_property_set",function(k){
    k=String(k?.property??k);
    return __host.has(this.__h,k)||__host.pg(this.__h,k)!==undefined;
  });
  __method(p,"path_from_id",function(property){
    if(property!==undefined)property=property?.property??property;
    const root=this.id_data;
    const base=root===this?"":__adChildPath(root,this);
    if(base===null)throw __err(TypeError,"no RNA path from the owning ID","RNA_VALUE");
    const type=this.__rna_label??this.__type;
    if(property===undefined||property===null){
      if(!base)throw __err(Error,type+".path_from_id() does not support path creation for this type","RNA_ERROR");
      return base;
    }
    try { __adPathResolve(this,property); }
    catch (e) {
      if(e.code!=="RNA_TYPE"&&e.code!=="RNA_VALUE")throw e;
      throw __err(TypeError,type+".path_from_id("+JSON.stringify(property)+") not found","RNA_TYPE");
    }
    return base?base+(String(property).startsWith("[")?"":".")+property:property;
  });
  __method(p,"bl_system_properties_get",function(){return __ad("system_properties",this);});
}
function __adMembers(p,t) {
  const type=__AD_RNA_NAMES[t]??t;
  __adRna(p,type==="Node" || type==="NodeSocket" ? function(){return this.bl_idname || type;} : type==="Texture" ? function(){return __AD_TEX_RNA[this.type]??"Texture";} : type==="Modifier" ? function(){return this.__rna_label??type;} : type);
  if(__AD_ID_TYPES.has(type))__adID(p);
  if(type==="Text")__adText(p);
  else if(type==="TextLine")__member(p,"body",function(){return __ad("text_body",this);},function(v){__ad("text_body",this,__adType(v,"string","TextLine.body"));});
  else if(type==="Collection")__adCollectionMembers(p);
  else if(type==="CollectionExport")__adExporter(p);
  else if(type==="Palette")__adPalette(p);
  else if(type==="PointCloud")__member(p,"points",function(){
    const cloud=this;
    return __adCollection(__ad("pointcloud_points",cloud).map(([co,radius],index)=>{
      const point={};__adRna(point,"Point");__member(point,"id_data",()=>cloud);
      __member(point,"index",()=>index);__member(point,"co",()=>__Vector(co));__member(point,"radius",()=>radius);
      __method(point,"path_from_id",k=>`points[${index}]${k?"."+k:""}`);return point;
    }));
  });
  else if(type==="PaletteColor"){
    __member(p,"color",function(){const o=this;return __custom_vec(3,"k",()=>__adRaw(o,"color"),v=>__adRaw(o,"color",v));},function(v){__adRaw(this,"color",v);});
    for(const k of ["strength","weight"])__member(p,k,function(){return __adRaw(this,"value");},function(v){__adRaw(this,"value",v);});
  }
  else if(type==="CollectionObject")__adRecord(p,"object","owned","ob");
  else if(type==="CollectionChild")__adRecord(p,"collection","owned","collection");
  else if(type==="LayerCollection")__adLayerCollection(p);
  else if(type==="ViewLayer")__adViewLayer(p);
  else if(type==="Scene")__adScene(p);
  else if(type==="TransformOrientation")__member(p,"matrix",function(){
    const m=__adRaw(this,"matrix");
    return __Matrix([0,1,2].map(i=>[m[i],m[i+3],m[i+6]]));
  });
  else if(type==="KeyingSet"||type==="KeyingSetPath")__adKeyingRecord(p,type);
  else if(type==="WindowManager"){
    __adRecord(p,"active_window","owned","windows.first");
    __member(p,"clipboard",function(){return __host.clipboard();},function(v){__host.clipboard(__adType(v,"string","clipboard"));});
  }
  else if(type==="Window")__adWindow(p);
  else if(type==="Pose")__method(p,"apply_pose_from_action",function(action,evaluation_time=0){
    if(action?.action!==undefined){evaluation_time=action.evaluation_time??0;action=action.action;}
    const time=__adType(evaluation_time?.evaluation_time??evaluation_time,"number","evaluation_time");
    __ad("pose_apply_action",this,action?.__h,time);
  });
  else if(type==="Area"){
    __member(p,"width",function(){return __adRaw(this,"winx");});
    __member(p,"height",function(){return __adRaw(this,"winy");});
    // A headless area has no onscreen view to invalidate.
    __method(p,"tag_redraw",function(){});
  }
  else if(type==="Region"){
    const types=["WINDOW","HEADER","CHANNELS","TEMPORARY","UI","TOOLS","TOOL_PROPS","PREVIEW","HUD",
      "NAVIGATION_BAR","EXECUTE","FOOTER","TOOL_HEADER","XR","ASSET_SHELF","ASSET_SHELF_HEADER","SCRUBBING"];
    __member(p,"type",function(){return types[__adRaw(this,"regiontype")];});
  }
  else if(type==="SpaceImageEditor"){
    __member(p,"type",()=>"IMAGE_EDITOR");
    const get=o=>__adRaw(o,"cursor_location"),set=(o,v)=>__adRaw(o,"cursor_location",__unwrap(v));
    __member(p,"cursor_location",function(){const o=this;return __custom_vec(2,"v",()=>get(o),v=>set(o,v));},
      function(v){set(this,v);});
  }
  else if(type==="SpaceFileBrowser"){
    __member(p,"type",()=>"FILE_BROWSER");
    __member(p,"browse_mode",function(){return __adRaw(this,"browse_mode")===1?"ASSETS":"FILES";});
  }
  else if(type==="Lattice")__adLattice(p);
  else if(type==="MetaElement")__adMetaElement(p);
  else if(type==="Texture")__adTexture(p);
  else if(type==="Image")__adImage(p);
  else if(type==="UDIMTile")__adImageTile(p);
  else if(type==="RenderSlot")__adImageField(p,"name",true);
  else if(type==="ImagePackedFile")__adImageField(p,"filepath",true);
  else if(type==="PackedFile")__member(p,"size",function(){return __adRaw(this,"size");});
  else if(type==="CacheFile"||type==="Volume"){
    __refused_members(p,type,["reload"]);
    if(type==="Volume")__member(p,"grids",function(){
      const view=__adCollection([]);
      __refused_members(view,"VolumeGrids",["load","unload"]);
      return view;
    });
  }
  else if(type==="Sound")__refused_members(p,type,["pack","reload"]);
  else if(type==="Node")__adNode(p);
  else if(type==="NodeSocket")__adSocket(p);
  else if(type==="NodeLink")__adLink(p);
  else if(type.endsWith("NodeTree"))__adTree(p);
  else if(type==="MovieClip"){
    for(const k of ["filepath","frame_duration","frame_start","size"])__member(p,k,function(){return __adRaw(this,k);},k==="filepath"||k==="frame_start"?function(v){__adRaw(this,k,v);}:undefined);
    __member(p,"fps",function(){return __ad("clip_fps",this);});
    __method(p,"reload",function(){__ad("clip_reload",this);});
  }
  else if(type==="ImagePreview")for(const k of ["image_size","icon_size","image_pixels","icon_pixels","image_pixels_float","icon_pixels_float","is_icon_custom","is_image_custom","icon_id"])__member(p,k,function(){return __ad("preview_field",this,k);},k==="icon_id"?undefined:function(v){__ad("preview_field",this,k,v);});
  else if(type==="LibraryWeakReference")for(const [k,field] of [["filepath","library_filepath"],["id_name","library_id_name"]])__member(p,k,function(){return __adRaw(this,field);},function(v){__adRaw(this,field,__adType(v,"string",k));});
}
function __adText(p) {
  __method(p,"from_string",function(body){const s=__adType(body?.text??body,"string","Text.from_string");__host.settext(this.__h,s);const lines=s.split("\n");const i=lines.length-1,n=Array.from(lines[i]).length;__ad("text_select",this,i,n,i,n);});
  __method(p,"write",function(body){__ad("text_write",this,__adType(body?.text??body,"string","Text.write"));});
  __method(p,"region_as_string",function(range){return __ad("text_region",this,range?.range??range??null);});
  __method(p,"region_from_string",function(body,range){__ad("text_region",this,body?.range??range?.range??range??null,__adType(body?.body??body,"string","Text.region_from_string"));});
  __method(p,"cursor_set",function(line,character=0,select=false){
    if(line&&typeof line==="object"){select=line.select??false;character=line.character??0;line=line.line;}
    if(character&&typeof character==="object"){select=character.select??false;character=character.character??0;}
    const pos=__ad("text_pos",this)[0];
    __ad("text_select",this,select?pos[0]:line,select?pos[1]:character,line,character);
  });
  __method(p,"select_set",function(a,b,c,d){if(a&&typeof a==="object"){const o=a;a=o.line_start;b=o.char_start;c=o.line_end;d=o.char_end;}__ad("text_select",this,a,b,c,d);});
  ["current_line_index","current_character","select_end_line_index","select_end_character"].forEach((key,i)=>{
    __member(p,key,function(){return __ad("text_pos",this)[i>>1][i&1];},function(v){__ad("text_pos",this,i,v);});
  });
  __member(p,"is_modified",function(){return __ad("text_modified",this);});
  __member(p,"indentation",function(){return (__adRaw(this,"flags")&1024)?"SPACES":"TABS";},function(v){if(v!=="TABS"&&v!=="SPACES")throw __err(TypeError,"expected TABS or SPACES","RNA_VALUE");__adRaw(this,"flags",(__adRaw(this,"flags")&~1024)|(v==="SPACES"?1024:0));});
  __method(p,"is_syntax_highlight_supported",function(){
    const name = this.name.split(/[\\/]/).pop();
    const dot = name.lastIndexOf(".");
    if (dot < 0) return true;
    const ext = name.slice(dot + 1).toLowerCase();
    return /^\d+$/.test(ext) || ["py", "glsl", "osl", "pov", "inc", "mcr", "mac", "ini"].includes(ext);
  });
  __refused_members(p,"Text",["as_module"]);
}
function __adCollectionMembers(p) {
  __member(p,"children_recursive",function(){const out=[],seen=new Set();const walk=c=>{for(const ch of c.children){if(!seen.has(ch)){seen.add(ch);out.push(ch);walk(ch);}}};walk(this);return out;});
  __member(p,"users_dupli_group",function(){return __D.objects.filter(ob=>ob.instance_collection===this);});
  __member(p,"active_exporter_index",function(){return __adRaw(this,"active_exporter_index");},function(v){__adRaw(this,"active_exporter_index",Math.max(0,__adType(v,"number","active_exporter_index")));});
  __member(p,"exporters",function(){
    const col=this,c=__wrap(__host.get(col.__h,"exporters").__r),p=Object.create(c);
    __method(p,"new",(type,name)=>__wrap(__ad("exporter_new",col,type?.type??type,type?.name??name??null)));
    __method(p,"remove",exporter=>__ad("exporter_remove",col,exporter?.exporter??exporter));
    __method(p,"move",(from,to)=>__ad("exporter_move",col,from?.from_index??from,from?.to_index??to));
    return __host.hi(p,k=>c[k]);
  });
}
function __adExporter(p){
  __member(p,"name",function(){return __adRaw(this,"name");},function(v){__adRaw(this,"name",__adType(v,"string","name"));});
  __member(p,"is_open",function(){return __adRaw(this,"is_open");},function(v){__adRaw(this,"is_open",__adType(v,"boolean","is_open"));});
  __member(p,"filepath",function(){return __ad("exporter_property",this,"filepath")??"";},function(v){__ad("exporter_property",this,"filepath",__adType(v,"string","filepath"));});
  __member(p,"export_properties",function(){
    const exporter=this,key=__adRaw(exporter,"fh_idname");
    const cache=__adExporter.defaults??=__host.apidatameta("node","$export_properties"),defaults=cache[key];
    if(!defaults)return null;
    const p={};__adRna(p,defaults.identifier);
    for(const k of Object.keys(defaults.properties))__member(p,k,()=>__ad("exporter_property",exporter,k)??defaults.properties[k],v=>__ad("exporter_property",exporter,k,v));
    return p;
  });
}
function __adPalette(p){
  __member(p,"colors",function(){
    const owner=this,c=__wrap(__host.get(owner.__h,"colors").__r),p=Object.create(c);
    __method(p,"new",()=>__wrap(__ad("palette_color",owner,"new")));
    __method(p,"remove",color=>__ad("palette_color",owner,"remove",color?.__h!==undefined?color:color?.color));
    __method(p,"clear",()=>__ad("palette_color",owner,"clear"));
    __member(p,"active",()=>__wrap(__ad("palette_color",owner,"active")),v=>__ad("palette_color",owner,"set_active",v));
    return __host.hi(p,k=>c[k]);
  });
}
function __adLayerCollection(p) {
  __method(p,"has_objects",function(){return __ad("layer_has_objects",this);});
  __method(p,"has_selected_objects",function(layer){return __ad("layer_has_selected",this,layer?.view_layer??layer??__C.view_layer);});
  __method(p,"visible_get",function(){return __ad("layer_visible",this);});
  __member(p,"is_visible",function(){return this.visible_get();});
}
function __adViewLayer(p) {
  __member(p,"depsgraph",function(){return __ad("graph_present",this)?__adGraph(this):null;});
  __method(p,"update",function(){
    if (__ad("graph_update",this)) __meshInvalidateEvaluation("view_layer.update()", this.depsgraph);
  });
  for(const [key,list] of [["active_aov","aovs"],["active_lightgroup","lightgroups"]]){
    __member(p,key,function(){return __wrap(__ad("pass_active",this,list));},function(v){let i=v===null?-1:this[list].values().indexOf(v);if(i<0&&v!==null)throw __err(TypeError,"not a member of "+list,"RNA_VALUE");__ad("pass_active",this,list,i);});
    __member(p,key+"_index",function(){return Math.max(0,this[list].values().indexOf(this[key]));},function(i){__ad("pass_active",this,list,i);});
  }
  __method(p,"update_render_passes",function(){__ad("refresh_passes",this);});
}
function __rnaMatrixRows(value) {
  if (value instanceof __Matrix) return value.toArray();
  // RNA sequence assignment accepts columns; mathutils.Matrix exposes rows.
  const columns = value != null && typeof value[Symbol.iterator] === "function" ? Array.from(value) : value;
  if (!Array.isArray(columns) || columns.length !== 4 ||
      !columns.every(column => column?.length === 4)) return columns;
  return [0,1,2,3].map(row => columns.map(column => column[row]));
}
function __adScene(p) {
  __member(p,"frame_float",function(){return __ad("frame_current",this,false);},function(v){__ad("frame_current",this,false,v);});
  __member(p,"frame_current_final",function(){return __ad("frame_current",this,true);});
  __method(p,"statistics",function(layer){return __ad("statistics",this,layer?.view_layer??layer??__C.view_layer);});
  __member(p,"cursor",function(){
    const cursor={},s=this;
    __adRna(cursor,"View3DCursor");
    __member(cursor,"matrix",()=>__Matrix(__host.get(s.__h,"cursor.matrix")),
      v=>__host.set(s.__h,"cursor.matrix",__rnaMatrixRows(v)));
    const get=()=>__host.get(s.__h,"cursor.location"),set=v=>__host.set(s.__h,"cursor.location",__unwrap(v));
    __member(cursor,"location",()=>__custom_vec(3,"v",get,set),set);
    __member(cursor,"rotation_mode",()=>__host.get(s.__h,"cursor.rotation_mode"),v=>__host.set(s.__h,"cursor.rotation_mode",v));
    for(const [key,len,style] of [["rotation_euler",3,"v"],["rotation_quaternion",4,"q"]]){
      const f="cursor_"+key;__member(cursor,key,()=>__custom_vec(len,style,()=>__adRaw(s,f),v=>__adRaw(s,f,v)),v=>__adRaw(s,f,v));
    }
    __member(cursor,"rotation_axis_angle",()=>[__adRaw(s,"cursor_rotation_angle"),...__adRaw(s,"cursor_rotation_axis")],v=>{const a=__unwrap(v);__adRaw(s,"cursor_rotation_angle",a[0]);__adRaw(s,"cursor_rotation_axis",a.slice(1));});
    return cursor;
  });
  __adRecord(p,"annotation","owned","gpd");
  for(const name of ["keying_sets","keying_sets_all"])__member(p,name,function(){return __adKeyingSets(this,name==="keying_sets_all");});
  __member(p,"transform_orientation_slots",function(){
    const scene=this;return __adCollection(Array.from({length:4},(_,i)=>{
      const slot={};__adRna(slot,"TransformOrientationSlot");
      __member(slot,"type",()=>__ad("orientation",scene,i)[0],v=>__ad("orientation",scene,i,v));
      __member(slot,"use",()=>__ad("orientation_use",scene,i),v=>__ad("orientation_use",scene,i,__adType(v,"boolean","TransformOrientationSlot.use")));
      __member(slot,"custom_orientation",()=>__wrap(__ad("orientation",scene,i)[1]));
      __method(slot,"path_from_id",k=>"transform_orientation_slots["+i+"]"+(k?"."+k:""));
      return slot;
    }));
  });
}
function __adKeyingSets(scene,all){
  const local=()=>__wrap(__host.get(scene.__h,"keying_sets").__r);
  const builtin=__adKeyingSets.memo??=__host.apidatameta("node","$keying_sets").map(([id,label,description])=>{
    const type_info={}, paths=__adCollection([]);
    let options=new Set(id.startsWith("BUILTIN_KSI_Visual")?["INSERTKEY_VISUAL"]:[]);
    const set={type_info,paths};
    __adRna(type_info,id);
    for(const [key,initial] of [["bl_idname",id],["bl_label",label],["bl_description",description]]){
      let value=initial;
      __member(set,key,()=>value,v=>{value=__adType(v,"string",key);});
      __member(type_info,key,()=>initial);
    }
    __member(type_info,"bl_options",()=>new Set(options),v=>{
      const allowed=__adMeta("KeyingSetInfo").properties.get("bl_options").enum_items;
      const next=new Set(v);
      for(const option of next) if(!allowed.get(option)) throw __err(TypeError,"invalid keying set option "+option,"RNA_VALUE");
      options=next;
    });
    __member(set,"is_path_absolute",()=>false);
    __member(paths,"active",()=>null);
    __member(paths,"active_index",()=>0);
    const visual=options.has("INSERTKEY_VISUAL"), needed=options.has("INSERTKEY_NEEDED");
    for(const [key,initial] of [["use_insertkey_override_needed",needed],["use_insertkey_override_visual",visual],
      ["use_insertkey_needed",needed],["use_insertkey_visual",visual]]){
      let value=initial;
      __member(set,key,()=>value,v=>{value=__adType(v,"boolean",key);});
    }
    __adRna(set,"KeyingSet");
    return Object.freeze(set);
  });
  const p=Object.create(local());
  const vals=()=>all?[...local(),...builtin]:local().values();
  __adRna(p,all?"KeyingSetsAll":"KeyingSets");
  __member(p,"length",()=>vals().length);
  __method(p,Symbol.iterator,()=>vals()[Symbol.iterator]());
  __method(p,"values",vals);
  __method(p,"keys",()=>vals().map(k=>k.bl_idname));
  __method(p,"get",(k,d=null)=>typeof k==="number"?vals().at(k)??d:vals().find(s=>s.bl_idname===k)??d);
  if(!all)__method(p,"new",function(id,name){return __wrap(__ad("keying_set_new",scene,id?.idname??id??"KeyingSet",id?.name??name??"KeyingSet"));});
  else __member(p,"new",()=>undefined);
  const index=()=>__adRaw(scene,"active_keyingset")-1;
  const setIndex=i=>__adRaw(scene,"active_keyingset",i+1);
  __member(p,"active_index",index,setIndex);
  __member(p,"active",()=>{const i=index();return i<-1?builtin[-i-2]??null:i===-1?null:local().get(i);},v=>{
    const i=local().values().indexOf(v),j=builtin.indexOf(v);setIndex(i>=0?i:j>=0?-j-2:-1);
  });
  return __host.hi(p,function(k){const i=+k;return Number.isInteger(i)&&String(i)===k?p.get(i,undefined):p.get(k,undefined);});
}
function __adKeyingRecord(p,type){
  const readWrite=(name,raw=name)=>__member(p,name,function(){return __adRaw(this,raw);},function(v){__adRaw(this,raw,v);});
  const bit=(name,field,mask,writable)=>__member(p,name,function(){return !!(__adRaw(this,field)&mask);},writable?function(v){__adRaw(this,field,(__adRaw(this,field)&~mask)|(__adType(v,"boolean",name)?mask:0));}:undefined);
  for(const [name,field,mask] of [["use_insertkey_override_needed","keyingoverride",1],["use_insertkey_override_visual","keyingoverride",2],["use_insertkey_needed","keyingflag",1],["use_insertkey_visual","keyingflag",2]])bit(name,field,mask,true);
  if(type==="KeyingSetPath"){
    __adRecord(p,"id","owned","id");__member(p,"id_type",function(){return this.id?.id_type??"OBJECT";});
    __member(p,"data_path",function(){return __ad("keying_path_text",this);});
    readWrite("array_index");readWrite("group","group");
    __member(p,"group_method",function(){return ["NAMED","NONE","KEYINGSET"][__adRaw(this,"groupmode")];},function(v){const i=["NAMED","NONE","KEYINGSET"].indexOf(v);if(i<0)throw __err(TypeError,"unknown group method","RNA_VALUE");__adRaw(this,"groupmode",i);});
    bit("use_entire_array","flag",1,true);
    return;
  }
  for(const name of ["bl_idname","bl_label","bl_description"])readWrite(name);
  __member(p,"name",function(){return this.bl_idname;});
  __member(p,"type_info",()=>null);
  bit("is_path_absolute","flag",2,false);
  __member(p,"paths",function(){
    const set=this,c=__wrap(__host.get(set.__h,"paths").__r),p=Object.create(c);
    __method(p,"add",function(id,path,opts={}){
      const o=id?.target_id!==undefined?id:opts;
      return __wrap(__ad("keying_path_new",set,o.target_id??id,o.data_path??path,o.index??-1,o.group_method??"KEYINGSET",o.group_name??""));
    });
    __method(p,"remove",item=>__ad("keying_path_remove",set,item?.path??item));
    __method(p,"clear",()=>__ad("keying_path_remove",set));
    const get=()=>__adRaw(set,"active_path"),setIndex=i=>__adRaw(set,"active_path",i+1);
    __member(p,"active_index",()=>Math.max(0,get()-1),setIndex);
    __member(p,"active",()=>get()>0?c.get(get()-1):null,v=>setIndex(c.values().indexOf(v)));
    return __host.hi(p,k=>c[k]);
  });
}
function __adWindow(p){
  __adRecord(p,"scene","owned","scene");
  __member(p,"workspace",function(){const hook=__wrap(__ad("owned",this,"workspace_hook"));return hook?__wrap(__ad("owned",hook,"active")):null;});
  __member(p,"screen",function(){const hook=__wrap(__ad("owned",this,"workspace_hook"));const layout=hook?__wrap(__ad("owned",hook,"act_layout")):null;return layout?__wrap(__ad("owned",layout,"screen")):null;});
  __member(p,"view_layer",function(){return this.scene?.view_layers.get(__adRaw(this,"view_layer_name"))??null;},function(v){__host.vlset(v?.__h);});
}
function __adSub(p,h,prefix,type) {
  if (__CYCLES_SUBS[type]?.[prefix]) return;
  if (type === "Object" && prefix === "animation_visualization") {
    __member(p, "motion_path", () => __sub(h, "animation_visualization.motion_path", type));
  }
  const names={
    Scene:{render:"RenderSettings",view_settings:"ColorManagedViewSettings",eevee:"SceneEEVEE",
      display_settings:"ColorManagedDisplaySettings",unit_settings:"UnitSettings",cursor:"View3DCursor"},
    Camera:{dof:"CameraDOFSettings",stereo:"CameraStereoData"},
    Image:{colorspace_settings:"ColorManagedInputColorspaceSettings"},
    FieldSettings:{collision_settings:"CollisionSettings"},
    ViewLayer:{freestyle_settings:"FreestyleSettings"},
    ToolSettings:{image_paint:"ImagePaint",gpencil_sculpt:"GPencilSculptSettings",
      curve_paint_settings:"CurvePaintSettings",paint_mode:"PaintModeSettings",uv_sculpt:"UvSculpt"},
  };
  let meta=__adMeta(type);
  for(const part of prefix.split(".")){
    const name=part==="unified_paint_settings"?"UnifiedPaintSettings":names[meta.identifier]?.[part];
    meta=name===undefined?meta.properties.get(part)?.fixed_type:__adMeta(name);
    if(!meta) break;
  }
  if(meta) __adRna(p,meta.identifier);
  if(prefix==="render")__method(p,"frame_path",function(opts={}){return __host.apidata("frame_path",h,typeof opts==="number"?{frame:opts}:opts);});
}
function __adLattice(p) {
  ["points_u","points_v","points_w"].forEach((k,i)=>__member(p,k,function(){return __ad("lattice_dims",this)[i];},function(v){__ad("lattice_dims",this,i,v);}));
  __member(p,"points",function(){
    const owner=this,q={};const length=()=>__ad("lattice_dims",owner).reduce((a,b)=>a*b,1);
    __member(q,"length",length);
    return __indexed_view(q,length,i=>{
      const pt={};const get=(key)=>__ad("lattice_point",owner,i,key),set=(key,v)=>__ad("lattice_point",owner,i,key,v);
      __adRna(pt,"LatticePoint");
      __member(pt,"co",()=>__Vector(get("co")));
      __member(pt,"co_deform",()=>__custom_vec(3,"v",()=>get("co_deform"),v=>set("co_deform",v)),v=>set("co_deform",v));
      for(const k of ["weight_softbody","select"])__member(pt,k,()=>get(k),v=>set(k,v));
      __member(pt,"groups",()=>{
        const view={}, length=()=>get("groups").length;
        __member(view,"length",length);
        return __indexed_view(view,length,index=>{
          const group={};
          __adRna(group,"VertexGroupElement");
          __member(group,"group",()=>get("groups")[index][0]);
          __member(group,"weight",()=>get("groups")[index][1],weight=>set("groups",{index,weight}));
          return group;
        });
      });
      return pt;
    });
  });
}
function __adMetaElement(p){
  for(const [key,len,kind] of [["co",3,"v"],["rotation",4,"q"]])__member(p,key,function(){const el=this;return __custom_vec(len,kind,()=>__ad("meta_vector",el,key),v=>__ad("meta_vector",el,key,v));},function(v){__ad("meta_vector",this,key,v);});
}
const __AD_TEX_RNA={BLEND:"BlendTexture",CLOUDS:"CloudsTexture",DISTORTED_NOISE:"DistortedNoiseTexture",IMAGE:"ImageTexture",MAGIC:"MagicTexture",MARBLE:"MarbleTexture",MUSGRAVE:"MusgraveTexture",NOISE:"NoiseTexture",STUCCI:"StucciTexture",VORONOI:"VoronoiTexture",WOOD:"WoodTexture"};
function __adTexture(p){
  __member(p,"users_material",function(){
    return __D.materials.filter(mat=>{
      if(mat.texture_slots===undefined)throw __err(TypeError,"'Material' object has no attribute 'texture_slots'","RNA_TYPE");
      return mat.texture_slots.some(slot=>slot?.texture===this);
    });
  });
  __member(p,"users_object_modifier",function(){
    return __D.objects.filter(ob=>ob.modifiers.values().some(mod=>mod.type==="DISPLACE"&&mod.texture===this));
  });
  __method(p,"evaluate",function(value){return __ad("texture_eval",this,value?.value??value);});
  __color_ramp_member(p,texture=>texture.use_color_ramp,null);
  __member(p,"use_color_ramp",function(){return __ad("texture_use_ramp",this);},function(v){__ad("texture_enable_ramp",this,__adType(v,"boolean","use_color_ramp"));});
  __member(p,"image_user",function(){
    if(this.type!=="IMAGE")return undefined;
    const u={},o=this;
    __adRna(u,"ImageUser");
    for(const [name,key] of [["frame_duration","frames"],["frame_start","start"],["frame_offset","offset"],["frame_current","current"],["use_cyclic","cyclic"]])
      __member(u,name,()=>__adRaw(o,"iuser_"+key),v=>__adRaw(o,"iuser_"+key,v));
    __member(u,"use_auto_refresh",()=>!!(__adRaw(o,"iuser_refresh")&1),v=>__adRaw(o,"iuser_refresh",(__adRaw(o,"iuser_refresh")&~1)|(__adType(v,"boolean","use_auto_refresh")?1:0)));
    return u;
  });
}
function __adImageField(p,k,writable) {
  __member(p,k,function(){return __ad("image_meta",this,k);},writable?function(v){__ad("image_meta",this,k,v);}:undefined);
}
function __adImage(p) {
  const userSettings=new WeakMap();
  for(const k of ["has_data","channels","depth","frame_duration"])__adImageField(p,k,false);
  for(const k of ["generated_width","generated_height","generated_type","generated_color","use_generated_float"])__adImageField(p,k,true);
  for(const k of ["resolution","file_format"])__member(p,k,function(){return userSettings.get(this)?.[k]??__ad("image_meta",this,k);},function(v){
    if(k==="resolution"){v=__unwrap(v);if(!Array.isArray(v)||v.length!==2||v.some(x=>typeof x!=="number"||!Number.isFinite(x)))throw __err(TypeError,"expected two resolution values","RNA_TYPE");}
    else if(!["PNG","JPEG","BMP","TARGA","TARGA_RAW","TIFF","WEBP","OPEN_EXR","HDR","IRIS","CINEON","DPX","JPEG2000","OPEN_EXR_MULTILAYER"].includes(v))throw __err(TypeError,"unknown image file format","RNA_VALUE");
    let settings=userSettings.get(this);if(!settings){settings={};userSettings.set(this,settings);}settings[k]=v;
  });
  const source={FILE:1,SEQUENCE:2,MOVIE:3,GENERATED:4,VIEWER:5,TILED:6};
  const alpha={STRAIGHT:0,PREMUL:1,CHANNEL_PACKED:2,NONE:3};
  for(const [k,table] of [["source",source],["alpha_mode",alpha]])__member(p,k,function(){const i=__adRaw(this,k);return Object.keys(table).find(key=>table[key]===i);},function(v){if(!Object.hasOwn(table,__adType(v,"string",k)))throw __err(TypeError,"unknown image "+k,"RNA_VALUE");__adRaw(this,k,table[v]);});
  __member(p,"type",function(){return ["IMAGE","MULTILAYER","UV_TEST","RENDER_RESULT","COMPOSITING"][__adRaw(this,"image_type")];});
  __member(p,"filepath_raw",function(){return this.filepath;},function(v){this.filepath=__adType(v,"string","filepath_raw");});
  __member(p,"display_aspect",function(){return [__adRaw(this,"aspx"),__adRaw(this,"aspy")];},function(v){const a=__unwrap(v);__adRaw(this,"aspx",a[0]);__adRaw(this,"aspy",a[1]);});
  __method(p,"filepath_from_user",function(opts){const u=opts?.image_user??opts??{};return __ad("image_path",this,{frame_current:u.frame_current,tile:u.tile});});
  __method(p,"buffers_free",function(){__ad("image_buffers_free",this);userSettings.delete(this);});
  __method(p,"update",function(){__ad("node_update",this);});
  __method(p,"save",function(opts){__ad("image_save",this,opts?.filepath??(typeof opts==="string"?opts:null),null,userSettings.get(this)?.file_format??null,opts?.quality??0,__adType(opts?.save_copy??false,"boolean","save_copy"));});
  __method(p,"save_render",function(path,opts){__ad("image_save_render",this,path?.filepath??path,path?.scene??opts?.scene??null,null,path?.quality??opts?.quality??0,true);});
  for(const name of ["tiles","render_slots"])__member(p,name,function(){
    const r=__host.get(this.__h,name), c=__wrap(r.__r), im=this;
    const proto=Object.create(c);
    __method(proto,"new",function(value,label){
      const tile=name==="tiles";
      return __wrap(__ad("image_item",im,name,null,tile?value?.tile_number??value:0,__adType(tile?value?.label??label??"":value?.name??value??("Slot "+(c.length+1)),"string",tile?"label":"name")));
    });
    __method(proto,"remove",function(item){__ad("image_item",im,name,item,0,"");});
    const key=name==="tiles"?"active_tile_index":"active_render_slot_index";
    const set=i=>__ad("image_meta",im,key,Math.max(0,Math.min(c.length-1,__adType(i,"number","active_index"))));
    __member(proto,"active_index",()=>__ad("image_meta",im,key),set);
    __member(proto,"active",()=>c.get(__ad("image_meta",im,key)),v=>{const i=c.values().indexOf(v);if(i>=0)set(i);});
    return __host.hi(proto,function(k){return c[k];},undefined);
  });
}
function __adImageTile(p){
  for(const k of ["number","label","generated_width","generated_height","generated_type","generated_color","use_generated_float","is_generated_tile"])__adImageField(p,k,true);
  for(const k of ["size","channels"])__adImageField(p,k,false);
  __member(p,"name",function(){return String(this.number);});
}
function __adNodeInfo(node){
  const cache=__adNodeInfo.memo??=new Map(),key=node.bl_idname;
  if(!cache.has(key))cache.set(key,__host.apidatameta("node",key));
  return cache.get(key);
}
const __adLinkTypes={
  RGBA:["BOOLEAN","INT","VALUE","RGBA"],
  VECTOR:["BOOLEAN","INT","VALUE","VECTOR"],
  VALUE:["VECTOR","RGBA","BOOLEAN","INT","VALUE"],
  INT:["VECTOR","RGBA","BOOLEAN","VALUE","INT"],
  BOOLEAN:["VECTOR","RGBA","VALUE","INT","BOOLEAN"],
  ROTATION:["VALUE","VECTOR","ROTATION"]
};
function __adInternalPriority(input,output){
  const order=__adLinkTypes[output.type];
  return order?order.indexOf(input.type):
    input.type===output.type&&(input.type!=="CUSTOM"||input.bl_idname===output.bl_idname)?0:-1;
}
function __adNode(p){
  for(const name of ["type","bl_label","bl_description","bl_icon","bl_static_type","bl_width_default","bl_width_min","bl_width_max","bl_height_default","bl_height_min","bl_height_max"])__member(p,name,function(){return __adNodeInfo(this)?.[name];});
  __method(p,"is_registered_node_type",function(){return __adNodeInfo(this)!==null;});
  __method(p,"poll",function(tree){const t=tree?.node_tree??tree;return __adNodeInfo(this)?.trees.includes(t?.bl_idname??t?.__type)??false;});
  __method(p,"poll_instance",function(tree){return this.poll(tree);});
  for(const side of ["input","output"])__method(p,side+"_template",function(i){return __adNodeInfo(this)?.[side+"_template"]?.[i?.index??i]??null;});
  __method(p,"update",function(){__ad("node_update",this);});
  __method(p,"socket_value_update",function(){__ad("node_update",this);});
  __member(p,"internal_links",function(){
    const ins=this.inputs.values().filter(s=>!s.is_unavailable),links=[];
    if(ins.length===0)return __adCollection(links);
    const linked=new Set(ins.filter(s=>s.links.length!==0));
    for(const out of this.outputs){
      if(out.is_unavailable)continue;
      let best=null,priority=-1;
      if(this.bl_idname==="GeometryNodeSwitch")best=ins[1]??null;
      else for(const input of ins){
        const score=__adInternalPriority(input,out);
        if(score<0)continue;
        if(score>priority||(linked.has(input)&&!linked.has(best))){best=input;priority=score;}
      }
      if(best!==null){
        const link={from_node:this,to_node:this,from_socket:best,to_socket:out,is_valid:true,is_muted:false,multi_input_sort_id:0,is_hidden:best.hide||out.hide};
        __adRna(link,"NodeInternalLink");links.push(link);
      }
    }
    return __adCollection(links);
  });
}
function __adSocket(p){
  __adRecord(p,"node","socket_owner");
  __member(p,"show_expanded",function(){return !(__adRaw(this,"flag")&64);},function(v){__adRaw(this,"flag",(__adRaw(this,"flag")&~64)|(__adType(v,"boolean","show_expanded")?0:64));});
  __member(p,"is_inactive",function(){return !this.is_unavailable&&this.is_linked&&this.links.values().every(l=>l.is_muted);});
  __member(p,"bl_label",function(){
    const type=this.type;
    return ({CUSTOM:"",VALUE:"Float",RGBA:"Color",INT:"Integer",INT_VECTOR:"Integer Vector"})[type] ??
      (type[0]+type.slice(1).toLowerCase());
  });
}
function __adLink(p){
  __member(p,"is_hidden",function(){
    const a=this.from_socket,b=this.to_socket;
    return !!(a?.hide||a?.is_unavailable||b?.hide||b?.is_unavailable);
  });
  __method(p,"swap_multi_input_sort_id",function(other){__ad("swap_link",this,other?.other??other);});
}
function __adTree(p){
  __member(p,"type",function(){return ["SHADER","COMPOSITING","TEXTURE","GEOMETRY"][__adRaw(this,"tree_type")];});
  __method(p,"contains_tree",function(tree){
    tree=tree?.sub_tree??tree;const seen=new Set();
    const search=t=>{if(t===tree)return true;if(seen.has(t))return false;seen.add(t);return t.nodes.values().some(n=>n.node_tree&&search(n.node_tree));};return search(this);
  });
  __method(p,"interface_update",function(){__ad("node_update",this);});
  __method(p,"get_output_node",function(target){
    const n={ALL:0,EEVEE:1,CYCLES:2}[target?.target??target??"ALL"];
    if(n===undefined)throw __err(TypeError,"unknown output target","RNA_VALUE");
    const out=this.nodes.filter(node=>["ShaderNodeOutputMaterial","ShaderNodeOutputWorld","ShaderNodeOutputLight"].includes(node.bl_idname));
    const choose=k=>{const r=out.filter(o=>__adRaw(o,"output_target")===k);return r.find(o=>(__adRaw(o,"flag")&64)!==0)??r[0];};
    return choose(n)??choose(0)??null;
  });
}
function __adCollectionInstall(p,info){
  if(info.of==="Text")__method(p,"load",function(path,opts){return __wrap(__host.apidata("text_load",path?.filepath??path,path?.internal??opts?.internal??false));});
  if(info.of==="MovieClip")__method(p,"load",function(path,opts){return __wrap(__host.apidata("movieclip_load",path?.filepath??path,path?.check_existing??opts?.check_existing??false));});
  if(!info.t.startsWith("BlendData"))return;
  const readonly=["WindowManager","Screen","WorkSpace","PaintCurve","ShapeKey","CacheFile"];
  const loadable=["Image","Text","MovieClip","Font","Sound","Library"];
  if(info.of==="Sound")__method(p,"load",function(path,opts){return __wrap(__host.apidata("sound_load",path?.filepath??path,path?.check_existing??opts?.check_existing??false));});
  if(!loadable.includes(info.of)&&!Object.hasOwn(p,"load"))__member(p,"load",()=>undefined);
  if(readonly.includes(info.of)||["MovieClip","Font","Sound","Library"].includes(info.of))__member(p,"new",()=>undefined);
  if(readonly.includes(info.of))__member(p,"remove",()=>undefined);
}
function __adData(p){
  __adRna(p,"BlendData");
  __member(p,"all_ids",()=>__adCollection(__host.apidata("all").map(__wrap)));
  __member(p,"use_autopack",()=>__host.get(__DH,"use_autopack"),v=>__host.apidata("autopack",__adType(v,"boolean","use_autopack")));
  __method(p,"batch_remove",function(ids){__host.apidata("batch_remove",Array.from(ids?.ids??ids,__unwrap));});
  __method(p,"temp_data",function(opts,callback){
    if(typeof opts==="function"){callback=opts;opts={};}
    const start=fn=>__adTempMain(opts?.filepath??null,fn);
    return callback===undefined?{run:start}:start(callback);
  });
  __method(p,"user_map",function(options={}){
    const subset=options.subset===undefined?__D.all_ids:Array.from(options.subset);
    const want=(filter,id)=>filter===undefined||(filter instanceof Set?filter.has(id.id_type):Array.from(filter).includes(id.id_type));
    const map=new Map(subset.filter(id=>want(options.key_types,id)).map(o=>[o,new Set()]));
    for(const [a,b] of __host.apidata("user_map")){
      const q=__wrap(a),k=__wrap(b);
      if(map.has(k)&&want(options.value_types,q))map.get(k).add(q);
    }
    return map;
  });
  __method(p,"file_path_map",function(options={}){
    const map=new Map();const want=o=>options.key_types===undefined||Array.from(options.key_types).includes(o.id_type);
    for(const o of options.subset??__D.all_ids){
      if(!want(o))continue;
      const paths=__ad("file_paths",o,!!options.include_libraries);
      if(paths.length)map.set(o,new Set(paths));
    }
    return map;
  });
  __method(p,"file_path_foreach",function(callback,options={}){
    const flags=new Set(options.flags??["SKIP_PACKED","SKIP_WEAK_REFERENCES"]);
    const ids=options.subset??this.all_ids;
    for(const id of ids) {
      if(!options.subset&&options.visit_types&&!Array.from(options.visit_types).includes(id.id_type))continue;
      for(const path of __ad("file_paths",id,true,flags.has("SKIP_PACKED"),!flags.has("SKIP_WEAK_REFERENCES"))) {
        const meta={is_expanded:false,is_cache:false,is_readonly:id.library!==null};
        const changed=callback(id,path,meta);
        if(typeof changed==="string"&&path!==changed&&!meta.is_readonly)__ad("file_path_change",id,path,changed);
      }
    }
  });
}
function __adTempMain(path,callback){
  if(typeof callback!=="function")throw __err(TypeError,"temp_data expects a callback","RNA_TYPE");
  const handle=__host.apidata("temp_start",path);
  let alive=true,entered=false;
  const wrapped=new WeakMap(), originals=new WeakMap();
  const enter=()=>{__host.apidata("temp_enter",handle);entered=true;};
  const leave=()=>{__host.apidata("temp_leave");entered=false;};
  const access=fn=>{
    if(!alive)throw __err(ReferenceError,"temporary Main is closed","RNA_REMOVED");
    if(entered)return fn();
    enter();try{return fn();}finally{leave();}
  };
  const close=()=>{if(alive){alive=false;__host.apidata("temp_close",handle);}};
  const arg=v=>{
    if(typeof v==="function")return function(...args){
      if(!entered)return v(...args.map(wrap));
      leave();try{return v(...args.map(wrap));}finally{enter();}
    };
    if(Array.isArray(v))return v.map(arg);
    return originals.get(v)??v;
  };
  function wrap(value){
    if(value===null||typeof value!=="object"||ArrayBuffer.isView(value))return value;
    if(Array.isArray(value))return value.map(wrap);
    if(value instanceof Map)return new Map([...value].map(([k,v])=>[wrap(k),wrap(v)]));
    if(value instanceof Set)return new Set([...value].map(wrap));
    const known=wrapped.get(value);if(known!==undefined)return known;
    const get=k=>access(()=>{
      const v=value[k];
      return typeof v==="function"?function(...args){return access(()=>wrap(v.apply(value,args.map(arg))));}:wrap(v);
    });
    const proto={};__method(proto,Symbol.iterator,function(){
      const iter=access(()=>value[Symbol.iterator]());
      return { next(){const n=access(()=>iter.next());return n.done?n:{done:false,value:wrap(n.value)};} };
    });
    const proxy=__host.hi(proto,k=>k==="then"?undefined:get(k),(k,v)=>access(()=>{value[k]=arg(v);}));
    wrapped.set(value,proxy);originals.set(proxy,value);return proxy;
  }
  let result;
  try{result=callback(wrap(__D));}catch(e){close();throw e;}
  if(result&&typeof result.then==="function")return result.then(v=>{close();return v;},e=>{close();throw e;});
  close();return result;
}
function __adRequireGraph(g){if(g?.__adGraph!==true)throw __err(TypeError,"expected the evaluated depsgraph","RNA_TYPE");}
function __adGraph(layer){
  const cache=__adGraph.memo??=new WeakMap();let graph=cache.get(layer);if(graph)return graph;
  graph={
    update(){if (__ad("graph_update",layer)) __meshInvalidateEvaluation("depsgraph.update()",graph);},
    id_eval_get(o){return __adEvaluated(o,graph);},
  };
  __hidden(graph,"__adGraph",true);__adRna(graph,"Depsgraph");
  __refused_members(graph,"Depsgraph",["debug_relations_graphviz","debug_stats_gnuplot"]);
  __member(graph,"scene",()=>layer.id_data);
  __member(graph,"scene_eval",()=>__adEvaluated(layer.id_data,graph));
  __member(graph,"view_layer",()=>layer);
  __member(graph,"view_layer_eval",()=>__adEvaluated(layer,graph));
  __member(graph,"mode",()=>"VIEWPORT");
  __member(graph,"objects",()=>__adCollection(__ad("graph_objects",layer).map(h=>__adEvaluated(__wrap(h),graph))));
  __member(graph,"ids",()=>__adCollection(__ad("graph_ids",layer).map(h=>__adEvaluated(__wrap(h),graph))));
  __member(graph,"object_instances",()=>__ad("graph_instances",layer).map(r=>{
    const original=__wrap(r.object),object=__adEvaluated(original,graph), repr={object,instance_object:r.instance?object:null,is_instance:r.instance,parent:r.instance?__adEvaluated(__wrap(r.parent),graph):null,matrix_world:__Matrix(r.matrix),persistent_id:r.persistent_id,random_id:r.random_id,show_self:r.show_self,show_particles:r.show_particles};
    __adRna(repr,"DepsgraphObjectInstance");return repr;
  }));
  __member(graph,"updates",()=>__ad("graph_updates",layer).map(r=>{
    const update={id:__adEvaluated(__wrap(r.id),graph),is_updated_transform:r.transform,is_updated_geometry:r.geometry,is_updated_shading:r.shading};
    __adRna(update,"DepsgraphUpdate");
    return Object.freeze(update);
  }));
  cache.set(layer,graph);return graph;
}
function __adCtxMembers(p){
  __adRna(p,"Context");
  const nullable=["area","region","region_data","region_popup","space_data","gizmo_group","property","ui_list","asset","active_operator","active_annotation_layer","active_bone","active_editable_fcurve","active_nla_strip","active_nla_track","editable_fcurves","selected_editable_actions","selected_editable_fcurves","selected_editable_keyframes","selected_editable_strips","selected_movieclip_tracks","selected_nla_strips","selected_visible_actions","selected_visible_fcurves","strips","visible_fcurves"];
  for(const k of nullable)__cmember(k,()=>null);
  __cmember("engine",function(){return this.scene.render.engine;});
  for(const k of ["selected_objects","selected_editable_objects","selectable_objects","visible_objects","editable_objects"]){
    __cmember(k,function(){return this.view_layer?__ad("context_objects",this.view_layer,k).map(__wrap):[];});
  }
  __cmember("active_object",function(){return this.view_layer?.objects.active??null;});
  __cmember("object",function(){return this.active_object;});
  __cmember("collection",function(){return this.layer_collection?.collection??null;});
  __cmember("tool_settings",function(){return this.scene?.tool_settings??null;});
  __cmember("layer_collection",function(){return __wrap(__ad("layer_collection",this.view_layer));});
  __cmember("markers",function(){return this.scene.timeline_markers.values();});
  __cmember("selected_markers",function(){return this.markers.filter(m=>m.select);});
  __cmember("active_action",function(){return this.object?.animation_data?.action??null;});
  __cmember("annotation_data",function(){return this.scene.annotation;});
  __cmember("annotation_data_owner",function(){return this.annotation_data?this.scene:null;});
  __cmember("grease_pencil",function(){return this.object?.type==="GREASEPENCIL"?this.object.data:null;});
  for(const [k,m] of [["edit_object","EDIT"],["pose_object","POSE"],["sculpt_object","SCULPT"],["image_paint_object","TEXTURE_PAINT"],["vertex_paint_object","VERTEX_PAINT"],["weight_paint_object","WEIGHT_PAINT"],["particle_edit_object","PARTICLE_EDIT"]])__cmember(k,function(){return this.object?.mode===m?this.object:null;});
  __cmember("objects_in_mode",function(){return this.object&&this.object.mode!=="OBJECT"?this.view_layer.objects.filter(o=>o.mode===this.object.mode):[];});
  __cmember("objects_in_mode_unique_data",function(){const seen=new Set();return this.objects_in_mode.filter(o=>{if(seen.has(o.data))return false;seen.add(o.data);return true;});});
  __cmember("active_pose_bone",function(){const p=this.pose_object;const n=p?.data.bones.active?.name;return n?p.pose.bones.get(n):null;});
  for(const [keys,mode] of [[["selected_pose_bones","selected_pose_bones_from_active_object","visible_pose_bones"],"pose_object"],[["selected_bones","selected_editable_bones","editable_bones","visible_bones"],"edit_object"]])
    for(const k of keys)__cmember(k,function(){const o=this[mode];if(!o||o.type!=="ARMATURE")return null;const bones=mode==="pose_object"?o.pose.bones:o.data.edit_bones;return bones?.filter(b=>!(b.bone??b).hide&&(!k.startsWith("selected_")||b.select))??[];});
  __cmember("screen",function(){return this.window?.screen??null;});
  __cmember("workspace",function(){return this.window?.workspace??null;});
  __cmember("window_manager",function(){return __D.window_managers.get(0);});
  __cmember("window",function(){return this.window_manager?.active_window??null;});
  __cmember("preferences",__adPreferences);
  __cmember("asset_library_reference",function(){
    if(!__adCtxMembers.assetLibrary){const ref={};__adRna(ref,"AssetLibraryReference");__adCtxMembers.assetLibrary=Object.freeze(ref);}
    return __adCtxMembers.assetLibrary;
  });
  __method(p,"copy",function(){
    const r={};
    for(const k of Object.getOwnPropertyNames(p)){
      if(k==="rna_type"||k==="bl_rna"||k==="__type")continue;
      const v=this[k];
      if(typeof v!=="function"&&v!==undefined)r[k]=v;
    }
    for(const override of __adCtxStack())for(const k of Object.keys(override))r[k]=this[k];
    return r;
  });
  __method(p,"path_resolve",function(path){return __adPathResolve(this,path?.path??path);});
  __method(p,"evaluated_depsgraph_get",function(){
    const layer=this.view_layer, graph=__adGraph(layer);
    if (__ad("graph_ensure",layer)) __meshInvalidateEvaluation("context.evaluated_depsgraph_get()",graph);
    return graph;
  });
  __method(p,"temp_override",function(opts,fn){
    if(!opts||typeof opts!=="object"||Array.isArray(opts))throw __err(TypeError,"expected a context override object","RNA_TYPE");
    const run=callback=>{
      if(typeof callback!=="function")throw __err(TypeError,"temp_override expects a callback","RNA_TYPE");
      const stack=__adCtxStack(),optsCopy={...opts};
      if(optsCopy.window){
        optsCopy.scene??=optsCopy.window.scene;
        optsCopy.view_layer??=optsCopy.window.view_layer;
        optsCopy.screen??=optsCopy.window.screen;
        optsCopy.workspace??=optsCopy.window.workspace;
      }
      if(optsCopy.scene&&!Object.hasOwn(optsCopy,"view_layer"))optsCopy.view_layer=optsCopy.scene.view_layers.get(0);
      if(optsCopy.scene&&optsCopy.view_layer&&optsCopy.view_layer.id_data!==optsCopy.scene)throw __err(TypeError,"view layer does not belong to the context scene","RNA_VALUE");
      if(Object.hasOwn(optsCopy,"active_object")&&!Object.hasOwn(optsCopy,"object"))optsCopy.object=optsCopy.active_object;
      stack.push(optsCopy);
      let result;
      try{result=callback(__C);}catch(e){stack.pop();throw e;}
      if(result&&typeof result.then==="function")return result.then(v=>{stack.pop();return v;},e=>{stack.pop();throw e;});
      stack.pop();
      return result;
    };
    return fn===undefined?{run}:run(fn);
  });
}
function __adPreferences(){
  if(__adPreferences.value)return __adPreferences.value;
  const groups=__host.apidatameta("node","$preferences");
  const deny=key=>()=>{throw __err(TypeError, "C.preferences."+key+" is read-only", "RNA_READ_ONLY");};
  const member=(p,k,v,path)=>__member(p,k,()=>v,deny(path+"."+k));
  const contents=(type,values,path)=>{
    const p={};__adRna(p,type);
    for (const k of Object.keys(values)) {
      const value=values[k];
      member(p,k,Array.isArray(value)?Object.freeze(value):value,path);
    }
    return p;
  };
  const collection=(rows,path)=>{
    const c=__adCollection(rows);
    for(const key of ["new","remove","clear","move","foreach_set"]) __method(c,key,deny(path));
    return Object.freeze(c);
  };
  const create=([type,values],path)=>contents(type,values,path);
  const p=create(groups["."],"");
  __method(p,"path_resolve",function(path){return __adPathResolve(this,path?.path??path);});
  for (const k of Object.keys(groups)) {
    if(k!==".") member(p,k,create(groups[k],k),"");
  }
  // The shipped theme and extension repositories are Blender's factory defaults,
  // not the preferences of the account running the engine.
  const gradients=contents("ThemeGradientColors",{background_type:"SINGLE_COLOR",
    high_gradient:[61/255,61/255,61/255],gradient:[48/255,48/255,48/255]},"themes[0].view_3d.space.gradients");
  const space=contents("ThemeSpaceGradient",{gradients},"themes[0].view_3d.space");
  const view_3d=contents("ThemeView3D",{space},"themes[0].view_3d");
  const theme=contents("Theme",{name:"Default",view_3d},"themes[0]");
  member(p,"themes",collection([theme],"themes"),"");
  member(p.filepaths,"asset_libraries",collection([],"filepaths.asset_libraries"),"filepaths");
  const repos=[
    ["extensions.blender.org","https://extensions.blender.org/api/v1/extensions/","USER"],
    ["User Default","","USER"], ["System","","SYSTEM"],
  ].map(([name,remote_url,source],i)=>contents("ExtensionRepo",
    {name,remote_url,source,enabled:true,use_remote_url:remote_url!==""},"extensions.repos["+i+"]"));
  member(p,"extensions",contents("PreferencesExtensions",{repos:collection(repos,"extensions.repos")},"extensions"),"");
  const cycles=contents("CyclesPreferences",{devices:collection([],"addons.cycles.preferences.devices")},"addons.cycles.preferences");
  member(p,"addons",collection([contents("Addon",{name:"cycles",module:"cycles",preferences:cycles},"addons.cycles")],"addons"),"");
  return __adPreferences.value=p;
}
function __adCtxStack(){return __adCtxStack.value??=([]);}
function __adCtxGetter(key,base){
  const stack=__adCtxStack.value;
  if(stack)for(let i=stack.length-1;i>=0;i--)if(Object.hasOwn(stack[i],key))return stack[i][key];
  return base.call(this);
}
function __adActiveOverride(override){
  const stack=__adCtxStack.value;
  if(!stack?.length)return override;
  const o=Object.assign({},...stack,override??{});return o;
}
