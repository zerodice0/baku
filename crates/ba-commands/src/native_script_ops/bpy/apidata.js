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

function __xr(method, ...args) { return __host.xr(method, ...args); }
const __xrFields = ["viewer_pose_location","viewer_pose_rotation","viewer_scale","navigation_location",
  "navigation_rotation","navigation_scale","active_actionmap","selected_actionmap"];
const __xrMethods = ["is_running","reset_to_base_pose","action_set_create","action_create","action_binding_create",
  "active_action_set_set","controller_pose_actions_set","action_state_get","haptic_action_apply","haptic_action_stop",
  "controller_grip_location_get","controller_grip_rotation_get","controller_aim_location_get","controller_aim_rotation_get"];
const __xrTypes = { XrSessionState: class XrSessionState {} };
const __xrOperatorKeys={
  "wm.xr_navigation_grab":["lock_location","lock_location_z","lock_rotation","lock_rotation_z","lock_scale"],
  "wm.xr_navigation_fly":["mode","snap_turn_threshold","lock_location_z","lock_direction","speed_frame_based",
    "turn_speed_factor","fly_speed_factor","speed_interpolation0","speed_interpolation1","alt_mode","alt_lock_location_z","alt_lock_direction"],
  "wm.xr_navigation_teleport":["selectable_only","force","range","ray_line_width","destination_indicator_width","hit_color","miss_color","fallback_color"],
  "wm.xr_navigation_reset":["location","rotation","scale"],
};
const __xrSettingsFields=["base_pose_type","base_pose_location","base_pose_angle","base_scale","clip_start","clip_end","fly_speed","view_scale",
  "use_positional_tracking","use_absolute_tracking","show_annotation","show_floor","show_selection","show_controllers","show_custom_overlays",
  "show_object_extras","show_passthrough","controller_draw_style","object_type_exclude_viewport","object_type_exclude_select"];
function __xrSettings(h) {
  const settings={};
  __adRna(settings,"XrSessionSettings");
  const set = (key,value) => __xr("settings_set",h,key,value);
  const get = key => __xr("settings_get",h,key);
  for (const key of __xrSettingsFields) __member(settings,key,()=>get(key),value=>set(key,value));
  for (const {identifier:key} of settings.bl_rna.properties) {
    if (key.startsWith("show_object_viewport_") || key.startsWith("show_object_select_") || key.startsWith("viewfinder_")) {
      __member(settings,key,()=>get(key),value=>set(key,value));
    }
  }
  __member(settings,"icon_from_show_object_viewport",()=>__adVisibilityIcon(get("object_type_exclude_viewport"),null));
  __member(settings,"base_pose_object",()=>__wrap(__xr("settings_get",h,"base_pose_object")),
    value=>__xr("settings_set",h,"base_pose_object",value?.__h??null));
  let shading;
  __member(settings,"shading",()=>{
    if(shading)return shading;
    shading={};
    __adRna(shading,"View3DShading");
    for(const {identifier:name,type} of shading.bl_rna.properties){
      if (name === "rna_type" || type === "POINTER" || type === "COLLECTION" || name === "name") continue;
      const key=`shading.${name}`;
      __member(shading,name,()=>get(key),value=>set(key,__unwrap(value)));
    }
    let light;
    __member(shading,"selected_studio_light",()=>shading.studio_light==="Default" ? light??=__adStudioLight() : null);
    __adShadingProperties(shading, h, "xr.session_settings.shading");
    return shading;
  });
  return settings;
}
const __xrRecord = {
  XrActionMap:["actionmap_items"], XrActionMapItem:["bindings","user_paths"],
  XrActionMapBinding:["component_paths"], XrUserPath:[], XrComponentPath:[],
};
for(const name of Object.keys(__xrRecord)) __xrTypes[name]=class {};
for(const [name,type] of Object.entries(__xrTypes)) __member(type,"bl_rna",()=>__adMeta(name));
for(const name of __xrMethods) {
  __xrTypes.XrSessionState[name]=(_, ...args)=>__xr(name,...args.map(arg=>arg?.__xr_id??arg));
}
let __xrSession;
function __xrSessionProxy() {
  if (__xrSession) return __xrSession;
  const session = new __xrTypes.XrSessionState();
  for(const name of __xrMethods) __method(session,name,__xrTypes.XrSessionState[name]);
  for(const name of __xrFields) __member(session,name,()=>__xr("state",name),v=>__xr("state_set",name,Array.isArray(v)?Array.from(v):v));
  __member(session,"actionmaps",()=>__xrCollection(0,"actionmaps"));
  return __xrSession=session;
}

function __xrProxy(id) {
  if (id==null) return null;
  const data=__xr("map_get",id);
  if (data==null) return null;
  const type=data.type_name;
  const record=new __xrTypes[type]();
  __hidden(record,"__xr_id",id);
  for (const key of Object.keys(data)) if (key!=="type_name") __member(record,key,
    ()=>__xr("map_get",id)[key],v=>__xr("map_set",id,key,Array.isArray(v)?Array.from(v):v));
  if (type==="XrActionMapItem") {
    __member(record,"op_properties",()=>{
      const data=__xr("map_get",id);
      if (!data?.op) return null;
      const props={};
      const keys=[...(__xrOperatorKeys[data.op]??[]),...(__xr("map_operator_keys",id)??[])];
      for (const key of new Set(keys)) __member(props,key,()=>__xr("map_operator_get",id,key),
        value=>__xr("map_operator_set",id,key,Array.isArray(value)?Array.from(value):value));
      return props;
    });
  }
  for (const key of __xrRecord[type]) __member(record,key,()=>__xrCollection(id,key));
  return record;
}
function __xrCollection(parent,key) {
  const list=__adCollection((__xr("map_list",parent,key)??[]).map(__xrProxy));
  const args=values=>parent===0&&values[0]===__xrSession?values.slice(1):values;
  const call=(method,...values)=>__xr(method,parent,key,...args(values).map(v=>v?.__xr_id??v));
  __method(list,"find",(...values)=>__xrProxy(call("map_find",...values)));
  __method(list,"new",(...values)=>__xrProxy(call("map_new",...values)));
  __method(list,"remove",(...values)=>call("map_remove",...values));
  const copy={actionmaps:"actionmap",actionmap_items:"item",bindings:"binding"}[key];
  if(copy) __method(list,"new_from_"+copy,(...values)=>__xrProxy(call("map_copy",...values)));
  return list;
}
function __adCollection(rows) {
  const list=__array_collection(rows);
  for (const row of list) if (__adNameKey(row?.name) && !(row.name in list)) __hidden(list,row.name,row);
  return list;
}
function __lazyObjects(handles) {
  const n = handles.length;
  if (n <= 32) return handles.map(__wrap);
  const cache = new Array(n);
  const get = i => {
    let v = cache[i];
    if (v === undefined) v = cache[i] = __wrap(handles[i]);
    return v;
  };
  const list = {
    get length() { return n; },
    at(i) { i = i < 0 ? n + i : i; return i >= 0 && i < n ? get(i) : undefined; },
    [Symbol.iterator]: function* () { for (let i = 0; i < n; i++) yield get(i); },
    map(fn, thisArg) { const out = new Array(n); for (let i = 0; i < n; i++) out[i] = fn.call(thisArg, get(i), i, list); return out; },
    filter(fn, thisArg) { const out = []; for (let i = 0; i < n; i++) { const v = get(i); if (fn.call(thisArg, v, i, list)) out.push(v); } return out; },
    forEach(fn, thisArg) { for (let i = 0; i < n; i++) fn.call(thisArg, get(i), i, list); },
    some(fn, thisArg) { for (let i = 0; i < n; i++) if (fn.call(thisArg, get(i), i, list)) return true; return false; },
    every(fn, thisArg) { for (let i = 0; i < n; i++) if (!fn.call(thisArg, get(i), i, list)) return false; return true; },
    find(fn, thisArg) { for (let i = 0; i < n; i++) { const v = get(i); if (fn.call(thisArg, v, i, list)) return v; } return undefined; },
    findIndex(fn, thisArg) { for (let i = 0; i < n; i++) if (fn.call(thisArg, get(i), i, list)) return i; return -1; },
    slice(a, b) {
      const s = Math.max(0, a === undefined ? 0 : (a < 0 ? n + a : a));
      const e = Math.min(n, b === undefined ? n : (b < 0 ? n + b : b));
      const out = [];
      for (let i = s; i < e; i++) out.push(get(i));
      return out;
    },
    includes(x) { for (let i = 0; i < n; i++) if (get(i) === x) return true; return false; },
    indexOf(x) { for (let i = 0; i < n; i++) if (get(i) === x) return i; return -1; },
    reduce(fn, init) {
      let acc = init, start = 0;
      if (arguments.length < 2) { acc = get(0); start = 1; }
      for (let i = start; i < n; i++) acc = fn(acc, get(i), i, list);
      return acc;
    },
    join(sep) { let out = ""; sep = sep === undefined ? "," : String(sep); for (let i = 0; i < n; i++) { if (i) out += sep; out += String(get(i)); } return out; },
    values() { return list[Symbol.iterator](); },
    entries() { return (function* () { for (let i = 0; i < n; i++) yield [i, get(i)]; })(); },
    keys() { return (function* () { for (let i = 0; i < n; i++) yield i; })(); },
    toJSON() { return list.slice(); },
  };
  for (let i = 0; i < Math.min(n, 64); i++) Object.defineProperty(list, String(i), { get: () => get(i), enumerable: true });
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
  const storm = (type === "RenderSettings" || type === "Scene") && __host.apidatameta("storm","enabled");
  const cache = storm ? type + "@hydra_storm" : type;
  if (map.has(cache)) return map.get(cache);
  const keyconfig=type==="BlenderKeyConfigPreferences"?"Blender":type==="Blender27xKeyConfigPreferences"?"Blender_27x":null;
  const data=keyconfig?{
    identifier:type,name:keyconfig.replaceAll("_"," ")+" Key Configuration Preferences",base:"KeyConfigPreferences",
    properties:__host.apidata("keyconfig_preference_metadata",keyconfig),
  }:__stormRna(type) ?? __host.apidatameta(type.includes("_OT_")?"bpy_type":"type",type) ?? {identifier:type,name:type};
  if (storm && type === "Scene") {
    data.properties.hydra_storm = {identifier:"hydra_storm",name:"Hydra Storm",type:"POINTER",fixed_type:"SceneProperties",is_readonly:true};
  }
  if (storm && type === "RenderSettings") {
    const items = data.properties.engine.enum_items;
    items.HYDRA_STORM = {identifier:"HYDRA_STORM",name:"Hydra Storm",description:"",icon:"NONE",
      value:Math.max(...Object.values(items).map(item => item.value)) + 1};
  }
  const parent=data.base;
  let base;
  __member(data,"base",()=>base??=(parent?__adMeta(parent):null));
  const rows=(old,own,fn) => __adIdentifiers([...new Map([...(old??[]).map(x=>[x.identifier,x]),...Object.keys(own??{}).map(k=>[k,fn(own[k])])]).values()]);
  const prop=(p)=>{
    const e=p.enum_items??(keyconfig&&p.items
      ?Object.fromEntries(p.items.map(([identifier,name,description,value])=>[identifier,{identifier,name,description,value}]))
      :undefined);
    if (e) {
      p.enum_items=__adIdentifiers(Object.keys(e).map(k=>Object.freeze(e[k])));
      p.enum_items_static=p.enum_items_static_ui=p.enum_items;
      if (p.is_enum_flag) p.default_flag=new Set(p.default);
    }
    for (const key of ["fixed_type","srna"]) if (typeof p[key] === "string") {
      const name=p[key];
      __member(p,key,()=>__adMeta(name));
    }
    return Object.freeze(p);
  };
  const declaredProps=data.properties, declaredFuncs=data.functions, name=data.name_property;
  let props, funcs;
  __member(data,"properties",()=>props??=rows(data.base?.properties,declaredProps,prop));
  __member(data,"functions",()=>funcs??=rows(data.base?.functions,declaredFuncs,
    f=>{f.parameters=rows(null,f.parameters,prop);return Object.freeze(f);}));
  if (typeof name === "string") __member(data,"name_property",()=>data.properties.get(name));
  Object.freeze(data);map.set(cache,data);return data;
}
function __stormRna(type) {
  if (type === "SceneProperties") {
    const group = key => ({identifier:key,name:key,type:"POINTER",fixed_type:"RenderProperties",is_readonly:true});
    return {identifier:type,name:type,base:"PropertyGroup",properties:{final:group("final"),viewport:group("viewport")}};
  }
  if (type !== "RenderProperties") return undefined;
  const float = (identifier,name,description,value) => ({
    identifier,name,description,type:"FLOAT",default:value,hard_min:-3.4028234663852886e38,hard_max:3.4028234663852886e38,
    soft_min:-3.4028234663852886e38,soft_max:3.4028234663852886e38,step:3,precision:2,
  });
  return {identifier:type,name:type,base:"PropertyGroup",properties:{
    max_lights:{identifier:"max_lights",name:"Max Lights",description:"Limit maximum number of lights",type:"INT",
      default:16,hard_min:0,hard_max:16,soft_min:0,soft_max:16,step:1},
    use_tiny_prim_culling:{identifier:"use_tiny_prim_culling",name:"Tiny Prim Culling",
      description:"Hide small geometry primitives to improve performance",type:"BOOLEAN",default:false},
    volume_raymarching_step_size:float("volume_raymarching_step_size","Volume Raymarching Step Size","Step size when raymarching volume",1),
    volume_raymarching_step_size_lighting:float("volume_raymarching_step_size_lighting","Volume Raymarching Step Size Lighting","Step size when raymarching volume for lighting computation",10),
    volume_max_texture_memory_per_field:float("volume_max_texture_memory_per_field","Max Texture Memory Per Field","Maximum memory for a volume field texture in Mb (unless overridden by field prim)",128),
  }};
}
function __adRna(p,type) {
  __member(p,"__rnaTypeName",typeof type==="function" ? type : ()=>type);
  const meta=function (){return __adMeta(this.__rnaTypeName);};
  __member(p,"bl_rna",meta);
  __member(p,"rna_type",meta);
}
function __adPathResolve(root,path,visit) {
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
    if(visit!==undefined)visit(cur);
    i+=m[0].length;
    if(path[i]===".") {i++;if(i===path.length)throw __err(TypeError,"invalid RNA path '"+path+"'","RNA_VALUE");}
    else if(i<path.length&&path[i]!=="[")throw __err(TypeError,"invalid RNA path '"+path+"'","RNA_VALUE");
  }
  if(cur===undefined)throw __err(TypeError,"could not resolve RNA path '"+path+"'","RNA_VALUE");
  return cur;
}
const __AD_CHILD_LISTS={Object:["modifiers","constraints","vertex_groups","shader_effects","particle_systems"],Scene:["timeline_markers","view_layers","keying_sets"],Text:["lines"],NodeTree:["nodes","links"],Node:["inputs","outputs"],Armature:["bones","collections_all"],TextCurve:["text_boxes"],RenderSettings:["views"],AnimData:["nla_tracks","drivers"],NlaTrack:["strips"],Pose:["bones"],PoseBone:["constraints"],MetaBall:["elements"],Image:["tiles","render_slots"],Screen:["areas"],Area:["spaces","regions"],LayerCollection:["children"],GreasePencil:["layers","layer_groups"],Collection:["exporters"]};
const __AD_CHILD_PROPS={ParticleSettings:["effector_weights","force_field_1","force_field_2"],Object:["pose","light_linking","lineart","field","collision","soft_body","cycles"],Camera:["dof"],Scene:["tool_settings","cursor","display","render","eevee","world"],ViewLayer:["layer_collection","eevee","freestyle_settings"],LayerCollection:["collection"],Collection:["lineart"],Material:["lineart","grease_pencil","line_art"],World:["mist_settings","light_settings","lighting"],
  ToolSettings:["image_paint","vertex_paint","weight_paint","sculpt","gpencil_paint","gpencil_vertex_paint","gpencil_sculpt_paint","gpencil_weight_paint","curves_sculpt","gpencil_sculpt","gpencil_interpolate","particle_edit","uv_sculpt","curve_paint_settings","paint_mode","sequencer_tool_settings","statvis","unified_paint_settings"]};
const __AD_ANIMATION_CHILDREN={Action:["layers"],ActionLayer:["strips"],ActionStrip:["channelbags"],
  ActionKeyframeStrip:["channelbags"],ActionChannelBag:["fcurves"],ActionChannelbag:["fcurves"],FCurve:["modifiers","keyframe_points"]};
const __AD_MODIFIER_CHILDREN=["domain_settings","flow_settings","effector_settings","canvas_settings","brush_settings","settings","collision_settings"];
const __AD_SPACE_CHILDREN=["overlay","shading","uv_editor","preview_overlay","timeline_overlay","cache_overlay","dopesheet","overlays","params"];
const __AD_EMPTY_CHILDREN=[];
function __adChildPath(root, target) {
  const walk=(ob,prefix,seen)=>{
    if(ob===target)return prefix;
    if(ob==null||seen.has(ob))return null;
    seen.add(ob);
    // Records below a data-block have no `__type`, only their RNA name.
    const kind=ob.__type??ob.__rnaTypeName;
    const t=kind?.endsWith("NodeTree")?"NodeTree":kind;
    const members=__AD_CHILD_PROPS[t]??(t?.endsWith("Modifier")?__AD_MODIFIER_CHILDREN:t?.startsWith("Space")?__AD_SPACE_CHILDREN:__AD_EMPTY_CHILDREN);
    // A data-block is reached by its own name, never through another one.
    for(const k of members){const value=ob[k];if(value!=null&&__AD_ID_TYPES.has(value.__type))continue;const p=walk(value,prefix+k+".",seen);if(p!==null)return p.endsWith(".")?p.slice(0,-1):p;}
    for(const k of __AD_CHILD_LISTS[t]??__AD_ANIMATION_CHILDREN[t]??__AD_EMPTY_CHILDREN) {
      const children=ob[k];
      if(!children)continue;
      const named=t!=="Node";
      let i=0;for(const el of children){
        const addr=named&&typeof el.name==="string" ? JSON.stringify(el.name) : String(i);
        const path=prefix+k+"["+addr+"]";
        if(el===target)return path;
        const p=walk(el,path+".",seen);if(p!==null)return p;
        i++;
      }
    }
    return null;
  };
  const seen=new Set(),found=walk(root,"",seen);
  if(found!==null)return found;
  // Any data-block may be animated; its `AnimData` is looked at last.
  const animated=walk(root?.animation_data,"animation_data.",seen);
  return animated?.endsWith(".")?animated.slice(0,-1):animated;
}
// DNA's ID_TYPE_USE_COPY_ON_EVAL excludes these types from evaluated copies.
const __AD_SHARED_EVAL_IDS = new Set(["Library","Screen","VectorFont","Brush","WindowManager","Palette","PaintCurve","WorkSpace","Image"]);
const __AD_EVAL_CALLBACKS = new Set(["filter","map","forEach","find","findIndex","some","every"]);
const __AD_EVAL_METHODS = new Set([
  "get","keys","items","values","filter","map","forEach","find","findIndex","some","every",
  "count","index","slice","toArray","toFlat","foreach_get","foreach_set","copy","path_resolve","path_from_id","as_pointer","rna_ancestors",
  "is_property_hidden","is_property_readonly","is_property_set","is_property_overridable_library",
  "visible_get","select_get","hide_get","holdout_get","indirect_only_get",
  "user_of_id","to_mesh","to_mesh_clear","ray_cast","closest_point_on_mesh","calc_matrix_camera",
  "bbone_segment_index","bbone_segment_matrix","compute_bbone_handles",
  "calc_loop_triangles","evaluated_geometry","instances_pointcloud","instance_references",
]);
function __adInGraph(graph, fn) {
  const active=__adInGraph.active;
  if(active===graph)return fn();
  if(active) __host.graphLeave();
  __adInGraph.active=undefined;
  let entered=false;
  try {
    if(graph){__host.graphEnter(graph.__layer.__h);entered=true;__adInGraph.active=graph;}
    return fn();
  } finally {
    if(entered)__host.graphLeave();
    if(active)__host.graphEnter(active.__layer.__h);
    __adInGraph.active=active;
  }
}
function __adEvalValue(value,graph){
  if(value!=null&&typeof value==="object"&&(Object.hasOwn(value,"__temporary_mesh")||__PARTICLE_EVALUATED_ITEMS.has(value)))return value;
  return value && value.__h!==undefined && __AD_ID_TYPES.has(value.__type)
    ? __adEvaluated(value,graph) : __adEvalView(value,graph);
}
function __adEvalView(value, graph, original, lease, frame) {
  if(value===null || typeof value!=="object" || value===graph) return value;
  if(graph && __PARTICLE_EVALUATED_ARRAYS.get(value)===graph)return value;
  const cache=graph.__views;
  if(original===undefined&&cache.has(value))return cache.get(value);
  if(Array.isArray(value) && typeof value.get!=="function"){
    const mapped=value.map(item=>__adEvalValue(item,graph));
    const foreach=__PARTICLE_FOREACH.get(value);
    if(foreach!==undefined)__particleForeach(mapped,foreach);
    return mapped;
  }
  if(ArrayBuffer.isView(value))return value.slice();
  if(value instanceof Set)return new Set(value);
  const proto={};
  if(typeof value[Symbol.iterator]==="function")__method(proto,Symbol.iterator,function(){
    const iter=__adInGraph(graph,()=>value[Symbol.iterator]());
    function next() {
      const n=__adInGraph(graph,()=>iter.next());return n.done?n:{done:false,value:__adEvalValue(n.value,graph)};
    }
    return {next: math ? __host.snapshotIteratorResult.bind([iter,next]) : next};
  });
  const isID=original!==undefined && __AD_ID_TYPES.has(original.__type);
  const math=!isID && typeof value.toArray==="function" && value.__type===undefined;
  const view = {value, graph, original, isID, math, lease, frame, isObject:false,
    packedEmitter: __PARTICLE_PACKED_EMITTERS.has(value)};
  const proxy=__host.cloneTemplate(__adEvalTemplate(),view,proto);
  if(original===undefined){cache.set(value,proxy);cache.set(proxy,proxy);}
  return proxy;
}
function __adEvalRead(proxy,view,k,computed) {
    const {original, graph, isID, math} = view;
    if(k==="then"||k==="toJSON")return undefined;
    if(k==="__eval")return true;
    if(k==="original"&&original!==undefined)return original;
    if(k==="is_evaluated"&&isID)return true;
    if(k==="is_runtime_data"&&isID)return true;
    if(k==="session_uid"&&isID)return 0;
    if(k==="evaluated_get"&&isID)return g=>{__adRequireGraph(g);return proxy;};
    // The evaluated copy of a data-block counts no users and has no preview or weak reference.
    if(isID){
      // Masks are not copied by the dependency graph.
      if(k==="users"&&original.__type!=="Mask")return 0;
      if((k==="use_fake_user"||k==="use_extra_user")&&original.__type!=="Mask")return false;
      if(k==="preview"||k==="library_weak_reference")return null;
      if(k==="material_slot"&&original.__type==="ParticleSettings")return "Default Material";
    }
    const target=view.isObject ? view.target() : view.value;
    if (view.packedEmitter &&
        (k==="length" || (Number.isSafeInteger(+k) && String(+k)===k))) {
      return target[k];
    }
    const access=fn=>__adInGraph(graph,fn);
    const socketFlag = __adEvaluatedSocketFlag(target, k, access);
    if (socketFlag !== undefined) return socketFlag;
    const type=target.__rnaTypeName??target.__type;
    const evaluatedDefault=__AD_EVAL_DEFAULTS[type]?.[k];
    if(evaluatedDefault!==undefined)return evaluatedDefault;
    // Particle snapshots hold evaluated values already. Accessors and
    // methods, including emitter queries, still use the active graph.
    if (!__adInGraph.active && (type==="Particle" || type==="ParticleHairKey")
        && typeof k==="string" && !k.startsWith("__") && k!=="rna_type" && k!=="bl_rna") {
      const value=__host.snapshotData(target,k);
      if (value!==undefined && typeof value!=="function") return __adEvalValue(value,graph);
    }
    if(k==="copy"&&isID)return ()=>{
      access(()=>undefined);
      return __adInGraph(undefined,()=>__wrap(__ad("graph_copy_id",original,graph.__layer)));
    };
    const item=access(()=>isID && !computed && __AD_ID_WRITABLE_FLAGS.has(k)
      ? __ad("idflags",target,k) : target[k]);
    if(k==="rna_type"||k==="bl_rna"||String(k).startsWith("__"))return item;
    if(typeof item!=="function")return __adEvalValue(item,graph);
    if(!math && !__AD_EVAL_METHODS.has(k)){
      return ()=>{throw __err(TypeError,"method is not available on evaluated data","RNA_READ_ONLY");};
    }
    return (...args)=>{
      if(__AD_EVAL_CALLBACKS.has(k) && typeof args[0]==="function"){
        const fn=args[0];
        args[0]=(...values)=>__adInGraph(undefined,()=>fn(...values.map(item=>__adEvalValue(item,graph))));
      }
      const result=access(()=>item.apply(target,args));
      return k==="to_mesh"||k==="copy" ? result:__adEvalValue(result,graph);
    };
}
function __adEvalWrite(view,k,v,computed) {
  const {graph,isID}=view;
  return __adInGraph(graph,()=>{
    const target=view.isObject ? view.target() : view.value;
    if(isID && computed) {
      __idprop_set(target.__h,k,v);
      return;
    }
    if(isID && k==="name") {
      throw __err(TypeError,"an evaluated data-block cannot be renamed","RNA_READ_ONLY");
    }
    if(isID && __AD_ID_WRITABLE_FLAGS.has(k)){
      __ad("idflags",target,k,__adType(v,"boolean",k));
      return;
    }
    target[k]=v;
  });
}
let __adEvalViewTemplate;
function __adEvalTemplate() {
  return __adEvalViewTemplate ??= __host.hi(null,function(k,computed,state) {
    if (k === "data" && state.isObject) return __adEvalValue(state.readData(),state.graph);
    return __adEvalRead(this,state,k,computed);
  },function(k,v,computed) {
    return __adEvalWrite(__host.itemState(this),k,v,computed);
  },function(k) {
    const state = __host.itemState(this);
    return __adInGraph(state.graph,()=>{delete (state.isObject ? state.target() : state.value)[k];});
  });
}
function __adEvaluated(o, graph, member=false) {
  if(o==null || o.__eval)return o;
  const type=o.__type;
  const isObject=type==="Object";
  if(!isObject && __AD_SHARED_EVAL_IDS.has(type))return o;
  graph ??= __adGraph(__C.view_layer);
  const h=o.__h, lease=__meshGraphLease(graph), frame=__meshEvaluationState().frame;
  const value=__host.cached(graph.__identitySpace,h);
  const entry=value===undefined?undefined:__host.itemState(value);
  if(!entry || entry.lease!==lease || entry.frame!==frame){
    if(!member && !(__adInGraph.active
      ? __adInGraph(undefined,()=>__host.graphContains(graph.__layer.__h,h))
      : __host.graphContains(graph.__layer.__h,h)))return o;
    if(entry){entry.lease=lease;entry.frame=frame;}
  }
  if(value!==undefined)return value;
  const result=isObject
    ? __host.cloneTemplate(__adEvalTemplate(),new __ObjectEvaluation(o,graph,lease,frame),{})
    : __adEvalView(o,graph,o,lease,frame);
  return __host.cached(graph.__identitySpace,h,result);
}
function __adEvaluatedSocketFlag(socket, key, access) {
  if (key !== "enabled" && key !== "is_unavailable" && key !== "is_inactive" && key !== "is_icon_visible") return;
  if (socket.__type !== "NodeSocket") return;
  return access(() => {
    // Copy-on-evaluation re-declares this input as available, without the
    // authored node's subsurface-method-dependent node update.
    if (socket.identifier !== "Subsurface IOR" || socket.node?.bl_idname !== "ShaderNodeBsdfPrincipled") return;
    if (key === "enabled") return true;
    if (key !== "is_icon_visible") return false;
    const flags = __adRaw(socket, "flag");
    return !(flags & (1 << 1)) &&
      (!!(__adRaw(socket.node, "flag") & (1 << 3)) || !(flags & (1 << 14)));
  });
}
const __AD_EVAL_DEFAULTS={ViewLayer:{depsgraph:null},ParticleSystem:{is_editable:false},CollectionChild:{sort_index:-1}};
const __AD_ID_NAMES={AC:"ACTION",AR:"ARMATURE",BR:"BRUSH",CA:"CAMERA",CF:"CACHEFILE",CU:"CURVE",CV:"CURVES",GD:"GREASEPENCIL",GP:"GREASEPENCIL",GR:"COLLECTION",IM:"IMAGE",KE:"KEY",LA:"LIGHT",LI:"LIBRARY",LP:"LIGHT_PROBE",LS:"LINESTYLE",LT:"LATTICE",MA:"MATERIAL",MB:"META",MC:"MOVIECLIP",ME:"MESH",MS:"MASK",NT:"NODETREE",OB:"OBJECT",PA:"PARTICLE",PC:"PAINTCURVE",PL:"PALETTE",PT:"POINTCLOUD",SC:"SCENE",SO:"SOUND",SK:"SPEAKER",SR:"SCREEN",TE:"TEXTURE",TX:"TEXT",VF:"FONT",VO:"VOLUME",WM:"WINDOWMANAGER",WO:"WORLD",WS:"WORKSPACE"};
const __AD_LIGHT_RNA={POINT:"PointLight",SUN:"SunLight",SPOT:"SpotLight",AREA:"AreaLight"};
const __AD_PROBE_RNA={SPHERE:"LightProbeSphere",PLANE:"LightProbePlane",VOLUME:"LightProbeVolume"};
const __AD_RNA_NAMES={
  Tex:"Texture",MetaElem:"MetaElement",ImageTile:"UDIMTile",PreviewImage:"ImagePreview",
  bGPdata:"Annotation",bSound:"Sound",bScreen:"Screen",wmWindow:"Window",wmWindowManager:"WindowManager",
  SpaceTopBar:"Space",SpaceStatusBar:"Space",
  bAnimVizSettings:"AnimViz",AnimVizSettings:"AnimViz",CameraDOFSettings:"CameraDOFSettings",ImageFormatData:"ImageFormatSettings",
  ImagePaintSettings:"ImagePaint",MTex:"BrushTextureSlot",ParticleEditSettings:"ParticleEdit",
  GP_Interpolate_Settings:"GPencilInterpolateSettings",GP_Sculpt_Guide:"GPencilSculptGuide",
  ParticleBrushData:"ParticleBrush",ViewSettings:"ColorManagedViewSettings",RenderData:"RenderSettings",
  ColorManagedColorspaceSettings:"ColorManagedInputColorspaceSettings",Editing:"SequenceEditor",
  bNodeTreeInterface:"NodeTreeInterface",bNodeTreeInterfacePanel:"NodeTreeInterfacePanel",
  bNodeTreeInterfaceSocket:"NodeTreeInterfaceSocket",bNodeTreeInterfaceItem:"NodeTreeInterfaceItem",
};
const __AD_ID_TYPES=new Set(["Action","Armature","Brush","Camera","CacheFile","Curve","Curves","SurfaceCurve","TextCurve","Annotation","GreasePencil","Collection","Image","Key","Light","Library","LightProbe","FreestyleLineStyle","Lattice","Material","MetaBall","MovieClip","Mesh","Mask","NodeTree","GeometryNodeTree","ShaderNodeTree","CompositorNodeTree","TextureNodeTree","Object","ParticleSettings","PaintCurve","Palette","PointCloud","Scene","Sound","Speaker","Screen","Texture","Text","VectorFont","Volume","WindowManager","World","WorkSpace","ID"]);
const __AD_ID_WRITABLE_FLAGS = new Set(["use_extra_user", "is_runtime_data", "tag"]);
let __pointProto;
function __adPointProto() {
  if (__pointProto) return __pointProto;
  const p={};
  __adRna(p,"Point");
  const co=(self,...args)=>__ad("geometry_attribute_io",self.__cloud,"position",self.__index,false,...args);
  __member(p,"id_data",function(){return this.__cloud;});
  __member(p,"index",function(){return this.__index;});
  __member(p,"co",function(){return __custom_vec(3,"v",()=>co(this),v=>co(this,v));},
    function(v){co(this,__unwrap(v));});
  __member(p,"radius",function(){return __ad("pointcloud_point_radius",this.__cloud,this.__index);},
    function(v){__ad("pointcloud_point_radius",this.__cloud,this.__index,__adType(v,"number","Point.radius"));});
  __method(p,"path_from_id",function(k){return `points[${this.__index}]${k?"."+k:""}`;});
  return __pointProto=p;
}
function __adID(p) {
  if(p.__type!=="GreasePencil")__member(p,"id_type",function(){return __AD_ID_NAMES[__ad("id_type",this)];});
  __member(p,"original",function(){return __wrap(this.__h);});
  __member(p,"is_evaluated",function(){return !!this.__eval;});
  for(const key of ["is_embedded_data","is_library_indirect","is_linked_packed","is_missing","name_full"])__member(p,key,function(){return __ad("idflags",this,key);});
  __member(p,"deep_hash",function(){return Uint8Array.from(__ad("idflags",this,"deep_hash"));});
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
function __adStruct(p, stored = true) {
  const property = (self, value, method) => {
    const name = String(value?.property ?? value);
    const item = self.bl_rna?.properties.get(name);
    if (item !== null && item !== undefined) return item;
    throw __err(TypeError, `${self.__rnaTypeName}.${method}(${JSON.stringify(name)}) not found`, "RNA_TYPE");
  };
  __method(p,"is_property_hidden",function(k){return !!property(this,k,"is_property_hidden").is_hidden;});
  __method(p,"is_property_readonly",function(k){return !!property(this,k,"is_property_readonly").is_readonly;});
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
  if (stored) __method(p,"is_property_set",function(k){
    k=String(k?.property??k);
    return this.bl_rna?.properties.get(k)!=null||__host.has(this.__h,k)||__host.pg(this.__h,k)!==undefined;
  });
  __method(p,"rna_ancestors",function(){
    const root=this.id_data;
    if(root==null||root===this)return [];
    let path;
    try{path=this.path_from_id();}catch(error){
      if(["RNA_ERROR","RNA_VALUE","RNA_TYPE"].includes(error.code))return [];
      throw error;
    }
    const ancestors=[root];
    return __adPathResolve(root,path,item=>{
      if(item!==this && typeof item?.path_from_id==="function" && item.id_data===root)ancestors.push(item);
    })===this?ancestors:[];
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
  if (stored) __adSystemProperties(p);
}
function __adMembers(p,t) {
  const type=__AD_RNA_NAMES[t]??t;
  __adRna(p,type==="Node" || type==="NodeSocket" ? function(){return this.bl_idname || type;} : type==="Texture" ? function(){return __AD_TEX_RNA[this.type]??"Texture";} : type==="Modifier" ? function(){return this.__rna_label??type;} : type==="Light" ? function(){return __AD_LIGHT_RNA[this.type]??type;} : type==="LightProbe" ? function(){return __AD_PROBE_RNA[this.type]??type;} : type==="Stereo3dFormat" ? function(){return this.id_data?.__type==="WindowManager"?"Stereo3dDisplay":type;} : type);
  if(__AD_ID_TYPES.has(type))__adID(p);
  if(type==="Material"||type==="World")
    __method0(p,"inline_shader_nodes",function(){return __adInlineShader(this,type);});
  if(["Curve","SurfaceCurve","TextCurve"].includes(type))
    __method0(p,"update_gpu_tag",function(){__ad("update_tag",this,[]);});
  if(type==="Scene")__member(p,"compositor_effects",function(){
    return __adCollection(__ad("scene_compositor_effects",this).map(__wrap));
  });
  if(type==="Text")__adText(p);
  else if(type==="TextLine")__member(p,"body",function(){return __ad("text_body",this);},function(v){__ad("text_body",this,__adType(v,"string","TextLine.body"));});
  else if(type==="Collection")__adCollectionMembers(p);
  else if(type==="CollectionExport")__adExporter(p);
  else if(type==="Palette")__adPalette(p);
  else if(type==="CurveProfile"){
    __method0(p,"reset_view",function(){__ad("profile_reset_view",this);});
    __method(p,"initialize",function(count){__ad("profile_initialize",this,count?.totsegments??count);});
    __method0(p,"update",function(){__ad("profile_update",this);});
    __method(p,"evaluate",function(portion){return __Vector(__ad("profile_evaluate",this,portion?.length_portion??portion));});
    __member(p,"segments",function(){
      const profile=this, handles=["FREE","AUTO","VECTOR","ALIGN"];
      const samples=__ad("profile_segments",this).map(([co,types])=>{
        const point={};
        __adRna(point,"CurveProfilePoint");
        __member(point,"id_data",()=>profile.id_data);
        __member(point,"location",()=>__Vector(co));
        __member(point,"handle_type_1",()=>handles[types[0]]);
        __member(point,"handle_type_2",()=>handles[types[1]]);
        return point;
      });
      return __array_collection(samples);
    });
  }
  else if(type==="PointCloud"){
    __method(p,"resize",function(size){__ad("pointcloud_resize",this,__adType(size?.size??size,"number","PointCloud.resize.size"));});
    __member(p,"color_attributes",function(){return __adColorAttributes(this);});
    __member(p,"attributes",function(){return __pointGeometryAttributes(this,"AttributeGroupPointCloud",["POINT"]);});
    __member(p,"points",function(){
      const cloud=this;
      return __indexed_view({},()=>__ad("pointcloud_point_count",cloud),i=>{
        const point=Object.create(__adPointProto());
        __hidden(point,"__cloud",cloud);
        __hidden(point,"__index",i);
        return point;
      });
    });
  }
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
    __member(p,"windows",function(){return __adCollection(__ad("wm_windows",this).map(__wrap));});
    __member(p,"reports",function(){return __adCollection(__ad("wm_info_reports",this));});
    __member(p,"reports_revision",function(){return __ad("wm_info_reports_revision",this);});
    __member(p,"keyconfigs",__adKeyconfigs);
    __adWindowManagerMethods(p);
    // Defined by `bl_operators` and the extensions add-on; stored once set.
    for(const [key,standard] of [["addon_search",""],["addon_filter","All"],["addon_support",["COMMUNITY","OFFICIAL"]],
      ["extension_search",""],["extension_type","ALL"],["extension_use_filter",false],["extension_show_panel_installed",true],
      ["extension_show_panel_available",true],["extension_repo_filter","_ALL_"]]){
      __member(p,key,function(){const v=__idprop_get(this.__h,key)??standard;return Array.isArray(v)?new Set(v):v;},
        function(v){__idprop_set(this.__h,key,v instanceof Set?Array.from(v):v);});
    }
    for(const key of ["addon_tags","extension_tags","operators"])__member(p,key,()=>__adCollection([]));
    __member(p,"asset_path_dummy",()=>"");
    for(const key of ["undo_stack","poselib_previous_action"])__member(p,key,()=>null);
    __member(p,"xr_session_state",()=>__xr("is_running")?__xrSessionProxy():null);
    __member(p,"xr_session_settings",function(){return __xrSettings(this.__h);});
    for(const key of ["is_interface_locked","is_event_handling_break"])__member(p,key,()=>false);
    // Unset (-2) until an update check or a script sets it.
    let updates;
    __member(p,"extensions_updates",function(){const v=__host.get(this.__h,"extensions_updates");return updates??(v===0?-2:v);},
      function(v){__host.set(this.__h,"extensions_updates",v);updates=__host.get(this.__h,"extensions_updates");});
    // `bl_operators.presets` defines it on the window manager.
    __member(p,"preset_name",function(){return __idprop_get(this.__h,"preset_name")??"New Preset";},
      function(v){__idprop_set(this.__h,"preset_name",__adType(v,"string","WindowManager.preset_name"));});
    __member(p,"clipboard",function(){return __host.clipboard();},function(v){__host.clipboard(__adType(v,"string","clipboard"));});
  }
  else if(type==="Window")__adWindow(p);
  else if(type==="Pose"){
    __method(p,"blend_pose_from_action",function(action,blend_factor=1,evaluation_time=0){
      if(action?.action!==undefined)({action,blend_factor=1,evaluation_time=0}=action);
      __ad("pose_apply_action",this,action?.__h,__adType(evaluation_time,"number","evaluation_time"),__adType(blend_factor,"number","blend_factor"));
    });
    __method(p,"backup_create",function(action){action=action?.action??action;if(action?.__type!=="Action")throw __err(TypeError,"Pose.backup_create(): expected an Action","RNA_TYPE");__ad("pose_backup_create",this,action.__h);});
    __method0(p,"backup_restore",function(){return __ad("pose_backup_restore",this);});
    __method0(p,"backup_clear",function(){__ad("pose_backup_clear",this);});
    __method(p,"apply_pose_from_action",function(action,evaluation_time=0){
    if(action?.action!==undefined){evaluation_time=action.evaluation_time??0;action=action.action;}
    const time=__adType(evaluation_time?.evaluation_time??evaluation_time,"number","evaluation_time");
    __ad("pose_apply_action",this,action?.__h,time);
  });
  }
  else if(type==="Area"){
    __member(p,"x",function(){return __adRaw(this,"x");});
    __member(p,"y",function(){return __adRaw(this,"y");});
    __member(p,"width",function(){return __adRaw(this,"winx");});
    __member(p,"height",function(){return __adRaw(this,"winy");});
    // A headless area has no onscreen view to invalidate or header to write on.
    __method0(p,"tag_redraw",function(){});
    __method(p,"header_text_set",function(text){
      text=text?.text!==undefined?text.text:text;
      if(text!==null)__adType(text,"string","Area.header_text_set.text");
    });
  }
  else if(type==="Region"){
    const types=["WINDOW","HEADER","CHANNELS","TEMPORARY","UI","TOOLS","TOOL_PROPS","PREVIEW","HUD",
      "NAVIGATION_BAR","EXECUTE","FOOTER","TOOL_HEADER","XR","ASSET_SHELF","ASSET_SHELF_HEADER","SCRUBBING"];
    __member(p,"type",function(){return types[__adRaw(this,"regiontype")];});
    __method(p,"studio_view_collapse",function(view,path,collapsed){__ad("studio_view_collapse",this,view,path,collapsed);});
    __method0(p,"tag_redraw",function(){});
    __method0(p,"tag_refresh_ui",function(){
      if (this.type !== "TEMPORARY") {
        const error = __err(Error, 'Error: Only supported for "TEMPORARY" type regions (pop-ups)\n', "RNA_CONTEXT");
        error.name = "RuntimeError";
        throw error;
      }
    });
  }
  else if(type==="SpaceNodeEditor"){
    __method(p,"studio_viewer_image",function(){return __wrap(__ad("node_editor_viewer_image",this));});
    __method(p,"studio_preview",function(node,side){return __ad("node_editor_preview",this,node.__h,side);});
    __method(p,"studio_zones",function(tree){return __ad("node_editor_zones",this,tree.__h);});
    __method(p,"studio_wire_styles",function(tree){return __ad("node_editor_wire_styles",this,tree.__h);});
    __method(p,"studio_scopes",function(){return __ad("image_editor_scopes",this);});
    __method(p,"studio_sample_line",function(from,to){return __ad("image_editor_sample_line",this,...from,...to);});
    __method(p,"studio_geometry_viewer",function(options){
      return __ad("node_editor_geometry_viewer",this,options?.start??0,options?.count??64);
    });
    const get=o=>__ad("node_editor_cursor",o);
    const set=(o,v)=>{
      const xy=__unwrap(v);
      if (!Array.isArray(xy)||xy.length!==2) throw __err(TypeError,"expected a two-component cursor position","RNA_TYPE");
      __ad("node_editor_cursor",o,xy[0],xy[1]);
    };
    __member(p,"cursor_location",function(){const space=this;return __custom_vec(2,"v",()=>get(space),v=>set(space,v));},
      function(v){set(this,v);});
    __method(p,"cursor_location_from_region",function(x,y){
      __ad("node_editor_cursor_from_region",this,x?.x??x,x?.y??y,__C.region?.__h??null);
    });
    __method(p,"studio_view_bounds",function(bounds,size){
      if (bounds===undefined) return __ad("node_editor_view_bounds",this);
      const values=__unwrap(bounds);
      if (!Array.isArray(values)||values.length!==4) throw __err(TypeError,"expected four view bounds","RNA_TYPE");
      if (size===undefined) return __ad("node_editor_view_bounds",this,...values);
      const dims=__unwrap(size);
      if (!Array.isArray(dims)||dims.length!==2) throw __err(TypeError,"expected two region dimensions","RNA_TYPE");
      return __ad("node_editor_view_bounds",this,...values,...dims);
    });
  }
  else if(type==="SpaceImageEditor"){
    __member(p,"type",()=>"IMAGE_EDITOR");
    __method(p,"studio_view_transform",function(mapping){
      if (mapping===undefined) return __ad("image_editor_view_transform",this);
      const view=__unwrap(mapping);
      if (!Array.isArray(view)||view.length!==7) throw __err(TypeError,"expected an image canvas transform","RNA_TYPE");
      return __ad("image_editor_view_transform",this,...view);
    });
    __method(p,"studio_scopes",function(){return __ad("image_editor_scopes",this);});
    __method(p,"studio_brush_assets",function(){return __ad("image_editor_brush_assets",this);});
    __member(p,"sample_overlay",function(){return __adRaw(this,"sample_overlay");});
    __method(p,"studio_sample_line",function(){return __ad("image_editor_sample_line",this);});
    __method(p,"studio_display",function(field,value){return typeof field==="string"?__ad("image_editor_display",this,field,value):__ad("image_editor_display",this,field?.__h??null);});
    const get=o=>__adRaw(o,"cursor_location"),set=(o,v)=>__adRaw(o,"cursor_location",__unwrap(v));
    __member(p,"cursor_location",function(){const o=this;return __custom_vec(2,"v",()=>get(o),v=>set(o,v));},
      function(v){set(this,v);});
  }
  else if(type==="SpaceOutliner"){
    __method(p,"studio_outliner_page",function(start,end,withLabels=false){
      const [count,rows,labels]=__ad("studio_outliner_page",this,start,end,withLabels);
      for(const row of rows)for(const child of row.closed_children??[])child.target=__wrap(child.target);
      const page=[count,__out(this.__h,"outliner_rows",rows)];
      if(withLabels)page.push(labels);
      return page;
    });
    __member(p,"studio_outliner_rows",function(){
      const space=this;
      return __indexed_view({},()=>__ad("studio_outliner_length",space),index=>{
        const row=__ad("studio_outliner_row",space,index);
        return row?__out(space.__h,"outliner_rows",[row])[0]:undefined;
      });
    });
  }
  else if(type==="SpaceProperties"){
    __member(p,"studio_context_tab",function(){
      const tabs=["RENDER","SCENE","WORLD","OBJECT","DATA","MATERIAL","TEXTURE","PARTICLES","PHYSICS","BONE","MODIFIER",
        "CONSTRAINT","BONE_CONSTRAINT","VIEW_LAYER","TOOL","SHADERFX","OUTPUT","COLLECTION","STRIP","STRIP_MODIFIER","COMPOSITOR"];
      return tabs[__adRaw(this,"mainbuser")]??this.context;
    });
    __member(p,"studio_context",function(){
      const id=this.use_pin_id?this.pin_id:null;
      if(!id)return __C;
      const ctx=Object.create(__C),type=id.id_type;
      const put=(name,value)=>__member(ctx,name,()=>value);
      if(type==="OBJECT"){
        put("object",id);put("active_object",id);
        if(id.type==="ARMATURE"){
          const bone=id.data?.bones?.active;
          put("active_bone",bone);put("active_pose_bone",id.pose?.bones?.get(bone?.name??""));
        }
      }else if(type==="SCENE"){
        put("scene",id);
        put("engine",id.render?.engine);
        const layer=id===__C.scene?__C.view_layer:id.view_layers?.[0];
        put("view_layer",layer);put("collection",layer?.active_layer_collection?.collection);
        put("active_strip",id.sequence_editor?.active_strip??null);
      }else if(type==="COLLECTION"){
        put("collection",id);
      }else if(type==="WORLD"){
        const scene=Object.create(__C.scene);
        __member(scene,"world",()=>id);
        put("scene",scene);
      }else if(type==="MATERIAL"){
        put("object",{active_material:id});
        put("material",id);
      }else if(type==="TEXTURE"){
        put("texture",id);
      }else if(type==="PARTICLE"){
        put("particle_settings",id);
      }else{
        const objectType={METABALL:"META",META:"META",FONT:"FONT"}[type]??type;
        put("object",{type:objectType,data:id});
      }
      return ctx;
    });
    // The members Blender's buttons context answers, as own keys so they can override the context.
    __member(p,"studio_panel_context",function(){
      const pin=this.use_pin_id?this.pin_id:null, ctx=this.studio_context, type=pin?.id_type;
      const scene=type==="WORLD"?__C.scene:ctx.scene, layer=ctx.view_layer;
      const object=type==="OBJECT"?pin:!pin||type==="SCENE"?layer?.objects?.active??null:null;
      const data=object?object.data:pin&&ctx.object?.data===pin?pin:null;
      const out=Object.create(__C);
      const put=(key,value)=>Object.defineProperty(out,key,{value:value??null,enumerable:true});
      put("space_data",this);put("scene",scene);put("collection",ctx.collection);put("object",object);
      put("world",type==="WORLD"?pin:scene?.world);
      const slot=object?.material_slots?.[object.active_material_index];
      put("material_slot",slot);put("material",type==="MATERIAL"?pin:object?.active_material);
      put("texture",type==="TEXTURE"?pin:!pin?ctx.texture:null);
      const armature=object?.type==="ARMATURE"?data:null;
      const bone=armature?.bones?.active;
      put("bone",bone);put("edit_bone",armature?.edit_bones?.active);
      put("pose_bone",bone?object.pose?.bones?.get(bone.name):null);
      const particles=object?.particle_systems?.active;
      put("particle_system",particles);
      put("particle_settings",type==="PARTICLE"?pin:particles?.settings);
      for(const [key,kind] of [["cloth","CLOTH"],["soft_body","SOFT_BODY"],["fluid","FLUID"],
          ["collision","COLLISION"],["dynamic_paint","DYNAMIC_PAINT"]])
        put(key,object?.modifiers?Array.from(object.modifiers).find(m=>m.type===kind):null);
      put("line_style",layer?.freestyle_settings?.linesets?.active?.linestyle);
      const kind=data?.bl_rna?.identifier;
      for(const [key,types] of Object.entries({mesh:["Mesh"],curve:["Curve","SurfaceCurve","TextCurve"],
          armature:["Armature"],camera:["Camera"],lattice:["Lattice"],volume:["Volume"],pointcloud:["PointCloud"],
          speaker:["Speaker"],curves:["Curves"],grease_pencil:["GreasePencil"],lightprobe:["LightProbe"],
          meta_ball:["MetaBall"],light:["Light","PointLight","SunLight","SpotLight","AreaLight"]}))
        put(key,types.includes(kind)?data:null);
      const strip=ctx.active_strip??scene?.sequence_editor?.active_strip;
      put("strip",strip);put("strip_modifier",strip?.modifiers?.active);
      return out;
    });
  }
  else if(type==="SceneCompositorEffect"){
    __member(p,"name",function(){return __ad("scene_compositor_effect_name",this);},
      function(name){__ad("studio_effect_rename",this,__adType(name,"string","SceneCompositorEffect.name"));});
    __member(p,"studio_inputs",function(){return __ad("studio_effect_inputs",this);});
    __member(p,"studio_input",()=>null,function(v){__ad("studio_effect_set_input",this,v);});
  }
  else if(type==="SpaceProject"){
    __member(p,"active_section",function(){return __ad("space_project_section",this);},
        function(value){__ad("space_project_section",this,__adType(value,"string","active_section"));});
  }
  else if(type==="SpaceSpreadsheet"){
    __member(p,"row_filters",function(){return __adCollection(__ad("spreadsheet_row_filters",this).map(__wrap));});
    __adRecord(p,"pinned_object","spreadsheet_pinned_object","");
    __method(p,"studio_column_layout",function(object,...write){
      return __ad("studio_spreadsheet_columns",this,object.__h,...write);
    });
    __member(p,"studio_viewer_path",function(){
      const result=__ad("spreadsheet_viewer_path",this);
      return result ? {...result[1],object:__wrap(result[0])} : null;
    });
  }
  else if(type==="SpaceFileBrowser"){
    __member(p,"type",()=>"FILE_BROWSER");
    __method(p,"activate_asset_by_id",function(id,options){
      const deferred = options?.deferred ?? options;
      if (deferred!==undefined) __adType(deferred,"boolean","deferred");
      __ad("file_activate_asset_id",this,id?.id_to_activate ?? id);
    });
    __member(p,"browse_mode",function(){return __adRaw(this,"browse_mode")===1?"ASSETS":"FILES";});
    __member(p,"studio_state",function(){return __ad("studio_file_state",this);});
    __member(p,"studio_bookmarks",function(){return __ad("studio_file_bookmarks",this);});
    __member(p,"studio_asset_catalogs",function(){return __ad("studio_asset_catalogs",this);});
    __member(p,"studio_asset_catalog",()=>null,function(v){__ad("studio_asset_catalog",this,v);});
    __member(p,"studio_settings",()=>null,function(v){__ad("studio_file_settings",this,v);});
  }
  else if(type==="Lattice"){ __adLattice(p); __adUnitTestCompare(p,"Lattice","lattice",__adCompareLattices); }
  else if(type==="MetaElement")__adMetaElement(p);
  else if(type==="Texture")__adTexture(p);
  else if(type==="Image")__adImage(p);
  else if(type==="UDIMTile")__adImageTile(p);
  else if(type==="RenderSlot")__adImageField(p,"name",true);
  else if(type==="ImagePackedFile")__adImageField(p,"filepath",true);
  else if(type==="PackedFile")__member(p,"size",function(){return __adRaw(this,"size");});
  else if(type==="Volume"||type==="CacheFile"){
    if(type==="Volume")for(const axis of ["x","y","z"])__member(p,`velocity_${axis}_grid`,function(){
      const base=this.velocity_grid, names=Array.from(this.grids).map(grid=>grid.name);
      return [`${base}_${axis}`,`${base}.${axis}`,`${base}${axis}`].find(name=>names.includes(name))??"";
    });
    if(type==="CacheFile")__member(p,"object_paths",function(){
      const stored=__out(this.__h,"object_paths",__host.get(this.__h,"object_paths"));
      if(stored.length)return stored;
      return __adCollection(__ad("cache_object_paths",this).map(path=>{
        const item={path,name:path};
        __adRna(item,"CacheObjectPath");
        return Object.freeze(item);
      }));
    });
  }
  if(type==="CacheFile"||type==="Volume"){
    __refused_members(p,type,["reload"]);
    if(type==="CacheFile")__member(p,"layers",function(){
      const cache=this, layers=__wrap(__host.get(cache.__h,"layers").__r), view=Object.create(layers);
      __member(view,"active",()=>layers[cache.active_index]??null,layer=>{
        const index=Array.prototype.indexOf.call(layers,layer);
        if(index<0)throw __err(TypeError,"Active layer must belong to this CacheFile","RNA_VALUE");
        cache.active_index=index;
      });
      return __host.hi(view,k=>layers[k]);
    });
    if(type==="Volume")__member(p,"grids",function(){
      const view=__adCollection([]);
      __refused_members(view,"VolumeGrids",["load","unload"]);
      return view;
    });
  }
  else if(type==="Sound"){ __refused_members(p,type,["reload"]); __adPacking(p,"SO"); }
  else if(type==="VectorFont")__adPacking(p,"VF");
  else if(type==="RegionView3D"){
    __method0(p,"update",function(){__ad("region_view_update",this);});
    __member(p,"view_camera_offset",function(){return __Vector([__adRaw(this,"camdx"),__adRaw(this,"camdy")]);},
      function(v){const [x,y]=__unwrap(v);__adRaw(this,"camdx",x);__adRaw(this,"camdy",y);});
    __member(p,"clip_planes",function(){const flat=__out(this.__h,"clip_planes",__host.get(this.__h,"clip_planes"));return Array.from({length:6},(_,i)=>Array.from({length:4},(_,k)=>flat[i*4+k]));});
    // Axis views set `view`; no viewport render engine here pauses.
    __member(p,"is_orthographic_side_view",function(){const view=__adRaw(this,"view");return view>=1&&view<=6;});
    __member(p,"pause_render",()=>false);
    __member(p,"support_pause_render",()=>false);
  }
  else if(type==="PointCache")__adPointCache(p);
  else if(type==="ViewLayer")for(const [key,list] of [["active_aov_index","aovs"],["active_lightgroup_index","lightgroups"]]){
    __member(p,key,function(){return this[list].length?__host.get(this.__h,key):-1;},function(v){__host.set(this.__h,key,v);});
  }
  else if(type==="ParticleSettings")__member(p,"trail_count",function(){return Math.max(1,__host.get(this.__h,"trail_count"));},function(v){__host.set(this.__h,"trail_count",v);});
  // The directions on offer depend on the paint mode; outside one there is only the default.
  else if(type==="Brush")__member(p,"direction",function(){return /^(SCULPT|PAINT_)/.test(__C.mode)?__host.get(this.__h,"direction"):"DEFAULT";},function(v){__host.set(this.__h,"direction",v);});
  else if(type==="FreestyleLineStyle"){
    __member(p,"texture_slots",function(){return __adCollection(__ad("texture_slots",this).map(slot=>slot===null?null:__wrap(slot)));});
    __member(p,"active_texture_index",function(){return __adRaw(this,"texact");},function(v){__adRaw(this,"texact",__adType(v,"number","active_texture_index"));});
    __member(p,"active_texture",function(){return this.texture_slots[this.active_texture_index]?.texture??null;});
  }
  else if(type==="Material"){
    // The paint slots of a material are the images of its image texture nodes.
    const images=material=>[...new Set(Array.from(material.node_tree?.nodes??[]).filter(n=>n.type==="TEX_IMAGE"&&n.image).map(n=>n.image))];
    __member(p,"texture_paint_images",function(){return __adCollection(images(this));});
    __member(p,"texture_paint_slots",function(){return __adCollection(images(this).map(image=>{
      const slot={name:image.name,uv_layer:"",is_valid:true};
      __adRna(slot,"TexPaintSlot");
      return slot;
    }));});
  }
  else if(type==="SpaceView3D"){
    __member(p,"icon_from_show_object_viewport",function(){
      return __adVisibilityIcon(__adRaw(this,"object_type_exclude_viewport"),__adRaw(this,"object_type_exclude_select"));
    });
    __member(p,"mirror_xr_session",function(){return __xr("mirror_get",this.__h);},
      function(value){__xr("mirror_set",this.__h,value);});
  }
  else if(type==="SequenceEditor"){
  // The sequencer keeps no image cache between renders.
  __member(p,"cache_raw_size",()=>0);
  __member(p,"cache_final_size",()=>0);
  __method(p,"display_stack",function(meta){
    meta=meta?.meta_sequence!==undefined?meta.meta_sequence:meta;
    if(meta===undefined)throw __err(TypeError,"SequenceEditor.display_stack(): expected a strip or None","RNA_TYPE");
    __ad("vse_display_stack",this,...(meta===null?[]:[meta.__h]));
  });
  }
  else if(type==="Screen"){
    __method0(p,"statusbar_info",function(){return __D.version_string;});
    // The layouts that show a screen are its users.
    __member(p,"users",function(){const screen=this.__h;return __D.workspaces.values().some(workspace=>__ad("workspace_screens",workspace).some(row=>(row.__r??row)===screen))?1:0;});
  }
  // The GPU batches these tag are rebuilt from the data whenever it is drawn.
  if(type==="Curves")__adUnitTestCompare(p,type,"curves",(a,b,threshold)=>__ad("compare_curves",a,b.__h,threshold));
  if(type==="GreasePencil"){
    __adUnitTestCompare(p,type,"grease_pencil",__adCompareGreasePencil);
    __member(p,"attributes",function(){return __pointGeometryAttributes(this,"AttributeGroupGreasePencil",["LAYER"]);});
    __member(p,"color_attributes",function(){return __adColorAttributes(this);});
  }
  if(["Mesh","Lattice","MetaBall","TextCurve"].includes(type))__method0(p,"update_gpu_tag",function(){});
  if(type==="Scene"){
    // Engines read the scene again for every render, so there is nothing to tag.
    __method0(p,"update_render_engine",function(){});
    __method(p,"uvedit_aspect",function(object){
      object=object?.object!==undefined?object.object:object;
      if(object?.__type!=="Object")throw __err(TypeError,"Scene.uvedit_aspect(): expected an Object","RNA_TYPE");
      return __Vector(__ad("uvedit_aspect",object));
    });
  }
  else if(type==="Node")__adNode(p);
  else if(type==="NodeSocket")__adSocket(p);
  else if(type==="NodeLink")__adLink(p);
  else if(type.endsWith("NodeTree"))__adTree(p);
  else if(type==="MovieClip"){
    for(const k of ["filepath","frame_duration","frame_start","size"])__member(p,k,function(){return __adRaw(this,k);},k==="filepath"||k==="frame_start"?function(v){__adRaw(this,k,v);}:undefined);
    __member(p,"fps",function(){return __ad("clip_fps",this);});
    __method(p,"_studio_frame_info",function(frame){return __ad("clip_frame_info",this,frame);});
    __method(p,"metadata",function(){return __ad("clip_metadata",this);});
    __method(p,"reload",function(){__ad("clip_reload",this);});
    __member(p,"tracking",function(){return __sub(this.__h,"tracking","MovieClip");});
    __member(p,"proxy",function(){return __sub(this.__h,"proxy","MovieClip","MovieClipProxy");});
  }
  else if(type==="SpaceClip"||type==="SpaceClipEditor"){
    __member(p,"clip_user",function(){return __sub(this.__h,"user",type,"MovieClipUser");});
    __member(p,"overlay",function(){return __sub(this.__h,"overlay",type,"SpaceClipOverlay");});
  }
  else if(type==="SpaceDopeSheetEditor")
    __member(p,"overlays",function(){return __sub(this.__h,"overlays",type,"SpaceDopeSheetOverlay");});
  else if(type==="WorkSpace"){
    __member(p,"tools",function(){return __adWorkspaceTools(this);});
    __member(p,"owner_ids",function(){return __adCollection(__host.get(this.__h,"owner_ids"));});
    __member(p,"screens",function(){
      const layouts=__ad("workspace_screens",this).map(__wrap);
      return __adCollection(layouts);
    });
    __member(p,"asset_library_reference",function(){return __adRaw(this,"asset_library_type")===1?"LOCAL":"ALL";});
    __member(p,"active_addon",function(){return __idprop_get(this.__h,"active_addon")??0;},function(v){__idprop_set(this.__h,"active_addon",__adType(v,"number","WorkSpace.active_addon"));});
    __method(p,"status_text_set_internal",function(text){
      text=text?.text!==undefined?text.text:text;
      if(text!==null)__adType(text,"string","WorkSpace.status_text_set_internal.text");
    });
  }
  else if(type==="MovieTrackingObject")
    __member(p,"reconstruction",function(){return __sub(this.__h,"reconstruction",type);});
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
    line=__adType(line,"number","Text.cursor_set.line");character=__adType(character,"number","Text.cursor_set.character");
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
    const p={};__identify(p,()=>exporter,"export_properties",defaults.identifier);
    for(const k of Object.keys(defaults.properties))__member(p,k,()=>__ad("exporter_property",exporter,k)??defaults.properties[k],v=>__ad("exporter_property",exporter,k,v));
    return p;
  });
}
function __adPalette(p){
  __member(p,"colors",function(){
    const owner=this,c=__wrap(__host.get(owner.__h,"colors").__r),p=Object.create(c);
    __method(p,"new",()=>__wrap(__ad("palette_color",owner,"new")));
    __method(p,"remove",color=>__ad("palette_color",owner,"remove",color?.__h!==undefined?color:color?.color));
    __method0(p,"clear",()=>__ad("palette_color",owner,"clear"));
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
  __method0(p,"update",function(){
    if (__ad("graph_update",this)) __meshInvalidateEvaluation("view_layer.update()", this.depsgraph);
  });
  for(const [key,list] of [["active_aov","aovs"],["active_lightgroup","lightgroups"]]){
    __member(p,key,function(){return __wrap(__ad("pass_active",this,list));},function(v){let i=v===null?-1:this[list].values().indexOf(v);if(i<0&&v!==null)throw __err(TypeError,"not a member of "+list,"RNA_VALUE");__ad("pass_active",this,list,i);});
    __member(p,key+"_index",function(){return this[list].values().indexOf(this[key]);},function(i){__ad("pass_active",this,list,i);});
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
    __member(cursor,"id_data",()=>s);
    __member(cursor,"__ui_sub",()=>[s,"cursor"]);
    __method(cursor,"path_from_id",k=>k?"cursor."+k:"cursor");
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
      __member(slot,"id_data",()=>scene);
      __member(slot,"__ui_sub",()=>[scene,"transform_orientation_slots["+i+"]"]);
      return slot;
    }));
  });
}
/* Blender's `keyingsets_builtins` and `_keyingsets_utils`: what each built-in set keys. */
const __AD_BBONE_PATHS = ["bbone_curveinx","bbone_curveinz","bbone_curveoutx","bbone_curveoutz","bbone_rollin","bbone_rollout","bbone_scalein","bbone_scaleout","bbone_easein","bbone_easeout"];
const __AD_BAD_BONE_PREFIXES = ["DEF","GEO","MCH","ORG","COR","VIS"];
function __adKsJoin(path, prop) { return path ? path + "." + prop : prop; }
function __adKsBase(data) {
  const id = data.id_data;
  return data === id || data.__h === id.__h ? [id, "", "Object Transforms"] : [id, data.path_from_id(), data.name ?? null];
}
function __adKsAdd(ks, id, path, grouping, index = -1) {
  ks.paths.add(id, path, grouping ? {index, group_method: "NAMED", group_name: grouping} : {index});
}
function __adKsIsStrip(data) { return data.bl_rna?.base?.identifier === "Strip" || data.__type === "Strip"; }
const __AD_KS_GEN = {
  location(ks, data) {
    const [id, base, grouping] = __adKsBase(data);
    for (const prop of __adKsIsStrip(data) ? ["transform.offset_x", "transform.offset_y"] : ["location"]) __adKsAdd(ks, id, __adKsJoin(base, prop), grouping);
  },
  rotation(ks, data) {
    const [id, base, grouping] = __adKsBase(data);
    const prop = __adKsIsStrip(data) ? "transform.rotation" : data.rotation_mode === "QUATERNION" ? "rotation_quaternion"
      : data.rotation_mode === "AXIS_ANGLE" ? "rotation_axis_angle" : "rotation_euler";
    __adKsAdd(ks, id, __adKsJoin(base, prop), grouping);
  },
  scaling(ks, data) {
    const [id, base, grouping] = __adKsBase(data);
    for (const prop of __adKsIsStrip(data) ? ["transform.scale_x", "transform.scale_y"] : ["scale"]) __adKsAdd(ks, id, __adKsJoin(base, prop), grouping);
  },
  custom(ks, data) {
    const [id, base, grouping] = __adKsBase(data);
    for (const name of data.keys()) {
      if (name === "_RNA_UI") continue;
      const own = data.bl_rna.properties.get(name);
      if (own != null && !own.is_animatable) continue;
      const path = own != null ? name : "[\"" + name.replaceAll("\\", "\\\\").replaceAll("\"", "\\\"") + "\"]";
      const value = data[name];
      if (value == null || typeof value === "string" || typeof value === "object" && value.__h !== undefined) continue;
      __adKsAdd(ks, id, base + path, grouping);
    }
  },
  bendy(ks, data) {
    const [id, base, grouping] = __adKsBase(data);
    for (const prop of __AD_BBONE_PATHS) __adKsAdd(ks, id, __adKsJoin(base, prop), grouping);
  },
  available(ks, data) {
    const id = data.id_data, adt = id.animation_data;
    if (adt == null || adt.action == null || adt.action_slot == null) return;
    const base = data.__h === id.__h ? null : data.path_from_id();
    for (const layer of adt.action.layers) for (const strip of layer.strips) {
      const bag = strip.channelbag(adt.action_slot);
      if (bag == null) continue;
      for (const curve of bag.fcurves) if (!base || curve.data_path.includes(base)) ks.paths.add(id, curve.data_path, {index: curve.array_index});
    }
  },
  delta(prop) {
    return function (ks, data) {
      const [id, base, grouping] = __adKsBase(data);
      let name = prop;
      if (prop === "delta_rotation") {
        if (data.rotation_mode === "AXIS_ANGLE") return;
        name = data.rotation_mode === "QUATERNION" ? "delta_rotation_quaternion" : "delta_rotation_euler";
      }
      __adKsAdd(ks, id, __adKsJoin(base, name), grouping);
    };
  },
  whole(context, ks, bone) {
    const add = (prop, index = -1) => {
      const path = bone.path_from_id();
      ks.paths.add(bone.id_data, prop.startsWith("[") ? path + prop : __adKsJoin(path, prop), {index, group_method: "NAMED", group_name: bone.name});
    };
    const unlocked = (prop, locks, offset = 0) => {
      if (!locks.some(Boolean)) add(prop);
      else locks.forEach((locked, i) => { if (!locked) add(prop, i + offset); });
    };
    if (!bone.bone.use_connect) unlocked("location", Array.from(bone.lock_location));
    const mode = bone.rotation_mode, lock = Array.from(bone.lock_rotation);
    if (mode === "QUATERNION" || mode === "AXIS_ANGLE") {
      const prop = mode === "QUATERNION" ? "rotation_quaternion" : "rotation_axis_angle";
      if (bone.lock_rotations_4d) {
        if (!lock.some(Boolean) && !bone.lock_rotation_w) add(prop);
        else {
          if (!bone.lock_rotation_w) add(prop, 0);
          lock.forEach((locked, i) => { if (!locked) add(prop, i + 1); });
        }
      } else if (!lock.some(Boolean)) add(prop);
    } else unlocked("rotation_euler", lock);
    unlocked("scale", Array.from(bone.lock_scale));
    if (bone.bone.bbone_segments > 1) __AD_KS_GEN.bendy(ks, bone);
    for (const name of bone.keys()) {
      const own = bone.bl_rna.properties.get(name);
      if (own != null) { if (own.is_animatable) add(name); continue; }
      const value = bone[name];
      if (value && (typeof value === "number" || typeof value === "boolean" || Array.isArray(value))) add("[\"" + name.replaceAll("\\", "\\\\").replaceAll("\"", "\\\"") + "\"]");
    }
  },
};
const __AD_KS_POLL = {
  objects(context) {
    if (context.area?.type === "SEQUENCE_EDITOR") return false;
    const ob = context.active_object;
    return ob ? ob.mode === "OBJECT" : !!context.selected_objects?.length;
  },
  bones(context) {
    if (context.area?.type === "SEQUENCE_EDITOR") return false;
    const ob = context.active_object;
    return !!(ob && ob.mode === "POSE" && (context.active_pose_bone || context.selected_pose_bones?.length));
  },
  items(context) { return __AD_KS_POLL.bones(context) || __AD_KS_POLL.objects(context) || !!(context.active_strip || context.selected_strips?.length); },
  either(context) { return __AD_KS_POLL.bones(context) || __AD_KS_POLL.objects(context); },
};
function __adKsIterItem(ksi, context, ks) {
  if (context.area?.type === "SEQUENCE_EDITOR") {
    for (const strip of context.selected_strips ?? []) ksi.generate(context, ks, strip);
    return;
  }
  const ob = context.active_object;
  if (ob && ob.mode === "POSE") for (const bone of context.selected_pose_bones ?? []) ksi.generate(context, ks, bone);
  else for (const selected of context.selected_objects ?? []) ksi.generate(context, ks, selected);
}
function __adKsMethods(ksi, id) {
  const name = id.replace("BUILTIN_KSI_", "");
  const gen = __AD_KS_GEN;
  let poll = __AD_KS_POLL.items, iterator = __adKsIterItem, parts = null;
  const transforms = {Location: [gen.location], Rotation: [gen.rotation], Scaling: [gen.scaling],
    LocRot: [gen.location, gen.rotation], LocScale: [gen.location, gen.scaling], RotScale: [gen.rotation, gen.scaling],
    LocRotScale: [gen.location, gen.rotation, gen.scaling], LocRotScaleCProp: [gen.location, gen.rotation, gen.scaling, gen.custom]};
  if (name.startsWith("Visual")) {
    poll = __AD_KS_POLL.either;
    const kind = name.slice(6);
    parts = transforms[{Loc: "Location", Rot: "Rotation"}[kind] ?? kind];
  } else if (name.startsWith("Delta")) {
    poll = __AD_KS_POLL.objects;
    iterator = (self, context, ks) => { for (const ob of context.selected_objects ?? []) self.generate(context, ks, ob); };
    parts = [gen.delta(name === "DeltaLocation" ? "delta_location" : name === "DeltaRotation" ? "delta_rotation" : "delta_scale")];
  } else if (name === "BendyBones") {
    poll = __AD_KS_POLL.bones;
    iterator = (self, context, ks) => { for (const bone of context.selected_pose_bones ?? []) self.generate(context, ks, bone); };
    parts = [gen.bendy];
  } else if (name === "Available") {
    poll = context => !!(context.selected_objects?.length || context.area?.type === "SEQUENCE_EDITOR" && context.selected_strips?.length);
    parts = [gen.available];
  } else if (name.startsWith("WholeCharacter")) {
    const selected = name === "WholeCharacterSelected";
    poll = context => !!(context.active_object && context.active_object.pose && context.active_object.mode === "POSE");
    iterator = (self, context, ks) => {
      const bones = selected && context.selected_pose_bones_from_active_object?.length
        ? context.selected_pose_bones_from_active_object : context.active_object.pose.bones;
      for (const bone of bones) if (!__AD_BAD_BONE_PREFIXES.some(prefix => bone.name.startsWith(prefix))) self.generate(context, ks, bone);
    };
  } else parts = transforms[name];
  __method(ksi, "poll", context => poll(context?.context ?? context));
  __method(ksi, "iterator", (context, ks) => iterator(ksi, context, ks));
  __method(ksi, "generate", (context, ks, data) => {
    if (parts === null) gen.whole(context, ks, data);
    else for (const part of parts) part(ks, data);
  });
}
function __adKeyingSets(scene,all){
  const local=()=>__wrap(__host.get(scene.__h,"keying_sets").__r);
  const builtin=__adKeyingSets.memo??=__host.apidatameta("node","$keying_sets").map(([id,label,description])=>{
    const type_info={}, paths=__adCollection([]);
    __method(paths,"add",function(id_block,data_path,opts={}){
      const index=opts.index??-1, method=opts.group_method??"KEYINGSET";
      const path={id:id_block,id_type:id_block?.id_type??"OBJECT",data_path,array_index:index<0?0:index,
        use_entire_array:index<0,group:opts.group_name??"",group_method:method};
      __adRna(path,"KeyingSetPath");
      paths.push(path);
      return path;
    });
    __method0(paths,"clear",()=>{paths.length=0;});
    let options=new Set(id.startsWith("BUILTIN_KSI_Visual")?["INSERTKEY_VISUAL"]:[]);
    const set={type_info,paths};
    __adRna(type_info,id);
    __adKsMethods(type_info,id);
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
    __method(set,"refresh",()=>{
      paths.length=0;
      const context=__C;
      if(type_info.poll(context))type_info.iterator(context,set);
    });
    return Object.freeze(set);
  });
  const p=Object.create(local());
  const vals=()=>all?[...local(),...builtin]:local().values();
  if(all)__identify(p,()=>scene,"keying_sets_all","KeyingSetsAll");
  else __adRna(p,"KeyingSets");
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
  // Stored sets are absolute: `ANIM_validate_keyingset` leaves their paths alone.
  __method0(p,"refresh",()=>{});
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
    __method0(p,"clear",()=>__ad("keying_path_remove",set));
    const get=()=>__adRaw(set,"active_path"),setIndex=i=>__adRaw(set,"active_path",i+1);
    __member(p,"active_index",()=>Math.max(0,get()-1),setIndex);
    __member(p,"active",()=>get()>0?c.get(get()-1):null,v=>setIndex(c.values().indexOf(v)));
    return __host.hi(p,k=>c[k]);
  });
}
/* Blender without a visible window: popups, cursors and progress have nothing to draw on. */
// The gizmo group types Blender registers from C.
const __AD_GIZMO_GROUPS = new Set(("IMAGE_GGT_compositor_box_mask IMAGE_GGT_compositor_corner_pin IMAGE_GGT_compositor_crop " +
  "IMAGE_GGT_compositor_ellipse_mask IMAGE_GGT_compositor_glare IMAGE_GGT_compositor_scale IMAGE_GGT_compositor_split " +
  "IMAGE_GGT_compositor_transform IMAGE_GGT_compositor_translate IMAGE_GGT_gizmo2d IMAGE_GGT_gizmo2d_resize " +
  "IMAGE_GGT_gizmo2d_rotate IMAGE_GGT_gizmo2d_translate MESH_GGT_add_bounds MESH_GGT_bisect MESH_GGT_spin " +
  "MESH_GGT_spin_redo NODE_GGT_backdrop_box_mask NODE_GGT_backdrop_corner_pin NODE_GGT_backdrop_crop " +
  "NODE_GGT_backdrop_ellipse_mask NODE_GGT_backdrop_split NODE_GGT_backdrop_transform NODE_GGT_compositor_scale " +
  "NODE_GGT_compositor_transform NODE_GGT_compositor_translate NODE_GGT_glare SEQUENCER_GGT_blade SEQUENCER_GGT_gizmo2d " +
  "SEQUENCER_GGT_gizmo2d_resize SEQUENCER_GGT_gizmo2d_rotate SEQUENCER_GGT_gizmo2d_translate VIEW3D_GGT_armature_spline " +
  "VIEW3D_GGT_camera VIEW3D_GGT_camera_view VIEW3D_GGT_empty_image VIEW3D_GGT_force_field VIEW3D_GGT_geometry_nodes " +
  "VIEW3D_GGT_light_area VIEW3D_GGT_light_point VIEW3D_GGT_light_spot VIEW3D_GGT_light_target " +
  "VIEW3D_GGT_mesh_preselect_edgering VIEW3D_GGT_mesh_preselect_elem VIEW3D_GGT_navigate VIEW3D_GGT_xform_cage " +
  "VIEW3D_GGT_xform_extrude VIEW3D_GGT_xform_gizmo VIEW3D_GGT_xform_gizmo_context VIEW3D_GGT_xform_shear").split(" "));
/* The layout of a popup nothing displays: every `UILayout` function, each returning what
   Blender's returns. */
function __adPopupLayout() {
  const layout = {};
  __adRna(layout, "UILayout");
  for (const [name, spec] of Object.entries(__host.apidatameta("type", "UILayout").functions)) {
    __method(layout, name, function () {
      if (name === "panel" || name === "panel_prop") return [__adPopupLayout(), __adPopupLayout()];
      if (["row", "column", "column_flow", "grid_flow", "box", "split", "menu_pie"].includes(name)) return __adPopupLayout();
      if (name.startsWith("operator") && name !== "operator_enum") return {};
      if (name === "icon" || name.startsWith("enum_item_")) return name === "icon" ? 0 : "";
    });
  }
  return layout;
}
function __adOperatorArgument(operator, method) {
  operator = operator?.operator !== undefined ? operator.operator : operator;
  if (operator === null || typeof operator !== "object" || operator.bl_idname === undefined) {
    throw __err(TypeError, `WindowManager.${method}(): expected an Operator`, "RNA_TYPE");
  }
  return operator;
}
function __adWindowManagerMethods(p) {
  for (const name of ["invoke_props_popup", "invoke_props_dialog", "invoke_popup", "invoke_confirm"]) {
    __method(p, name, function (operator) { __adOperatorArgument(operator, name); return new Set(["RUNNING_MODAL"]); });
  }
  __method(p, "invoke_search_popup", function (operator) { __adOperatorArgument(operator, "invoke_search_popup"); });
  __method(p, "modal_handler_add", function (operator) { __adOperatorArgument(operator, "modal_handler_add"); return true; });
  __method(p, "fileselect_add", function (operator) { __adOperatorArgument(operator, "fileselect_add"); });
  // There is no cursor to draw the progress on.
  __method(p, "progress_begin", function (min, max) { __adType(min?.min ?? min, "number", "WindowManager.progress_begin.min"); __adType(max ?? min?.max, "number", "WindowManager.progress_begin.max"); });
  __method(p, "progress_update", function (value) { __adType(value?.value ?? value, "number", "WindowManager.progress_update.value"); });
  __method0(p, "progress_end", function () {});
  const timers = new Set();
  __method(p, "event_timer_add", function (time_step, opts) {
    const step = __adType(time_step?.time_step ?? time_step, "number", "WindowManager.event_timer_add.time_step");
    const timer = {time_step: step, time_delta: 0, time_duration: 0, window: opts?.window ?? time_step?.window ?? null};
    __adRna(timer, "Timer");
    timers.add(timer);
    return Object.freeze(timer);
  });
  __method(p, "event_timer_remove", function (timer) {
    if (!timers.delete(timer?.timer ?? timer)) throw __err(TypeError, "WindowManager.event_timer_remove(): expected a Timer", "RNA_TYPE");
  });
  __method(p, "operator_properties_last", function (operator) {
    const idname = String(operator?.operator ?? operator);
    const type = idname.includes("_OT_") ? idname : __adOperatorType(idname);
    return type !== null && __adMeta(type)?.properties ? __adKeyMapItemProperties(type.replace("_OT_", ".").toLowerCase(), null) : null;
  });
  for (const name of ["tag_script_reload", "register_node_group_operators", "print_undo_steps"]) __method(p, name, function () {});
  // A window shows the gizmo groups it is told to; without one only the type is checked.
  for (const name of ["gizmo_group_type_ensure", "gizmo_group_type_unlink_delayed"]) __method(p, name, function (identifier) {
    identifier = identifier?.identifier ?? identifier;
    __adType(identifier, "string", `WindowManager.${name}.identifier`);
    if (!__AD_GIZMO_GROUPS.has(identifier) && typeof bpy.types[identifier] !== "function") {
      throw __err(Error, `Gizmo group type '${identifier}' not found!`, "RNA_ERROR");
    }
  });
  for (const [kind, type] of [["popmenu", "UIPopupMenu"], ["popover", "UIPopover"], ["piemenu", "UIPieMenu"]]) {
    __method(p, kind + "_begin__internal", function () {
      const menu = {layout: __adPopupLayout()};
      __adRna(menu, type);
      return menu;
    });
    __method(p, kind + "_end__internal", function (menu) {
      if (menu?.layout === undefined) throw __err(TypeError, `WindowManager.${kind}_end__internal(): expected a ${type}`, "RNA_TYPE");
    });
  }
  // Download progress the asset browser draws.
  for (const name of ["begin_loading", "ping_still_loading", "ping_finished_download_queue", "ping_loaded_new_pages",
    "ping_metafiles_in_place", "ping_loaded_new_preview", "ping_asset_file_progress", "ping_asset_file_succeeded",
    "ping_asset_file_failed", "finished_loading", "failed_loading"]) {
    __method(p, "asset_library_status_" + name, function (library_url) {
      __adType(library_url?.library_url ?? library_url, "string", `WindowManager.asset_library_status_${name}.library_url`);
    });
  }
  __method(p, "try_activate_rna_button", function (region, data, property, state, warp_cursor_at_button, index) {
    const args = region?.region !== undefined ? region : {region,data,property,state,warp_cursor_at_button,index};
    const method="WindowManager.try_activate_rna_button()";
    if (args.region?.bl_rna?.identifier !== "Region") throw __err(TypeError, `${method}: expected a Region`, "RNA_TYPE");
    if (args.data?.bl_rna == null) throw __err(TypeError, `${method}: expected RNA data`, "RNA_TYPE");
    __adType(args.property,"string",method);
    const states=__adMeta("WindowManager").functions.get("try_activate_rna_button").parameters.get("state").enum_items;
    if (!states.get(__adType(args.state,"string",method))) throw __err(TypeError, `${method}: invalid button state`, "RNA_TYPE");
    if (args.warp_cursor_at_button!==undefined) __adType(args.warp_cursor_at_button,"boolean",method);
    if (args.index!==undefined && !Number.isInteger(args.index)) throw __err(TypeError, `${method}: expected an integer index`, "RNA_TYPE");
    // A headless session has no drawn RNA buttons or cursor position to return.
    return [];
  });
}
function __adPacking(p, code) {
  const id_type = code.charCodeAt(0) | code.charCodeAt(1) << 8;
  __method0(p, "pack", function () { __ad("pack_file", this); });
  __method(p, "unpack", function (method) {
    __ops.file.unpack_item({method: method?.method ?? method ?? "USE_LOCAL", id_name: this.name, id_type});
  });
}
function __adWindow(p){
  __adRecord(p,"scene","owned","scene");
  __adRecord(p,"parent","owned","parent");
  // Without a window system there are no modal operators and no HDR output.
  __member(p,"modal_operators",()=>__adCollection([]));
  __member(p,"support_hdr_color",()=>false);
  __member(p,"global_areas",function(){return __adCollection(__ad("wm_global_areas",this).map(__wrap));});
  __member(p,"session_uid",function(){return __ad("wm_window_uid",this);});
  for(const [key, field] of [["x","posx"],["y","posy"],["width","sizex"],["height","sizey"]])
    __member(p,key,function(){return __adRaw(this,field);});
  __member(p,"workspace",function(){const hook=__wrap(__ad("owned",this,"workspace_hook"));return hook?__wrap(__ad("owned",hook,"active")):null;});
  __member(p,"screen",function(){const hook=__wrap(__ad("owned",this,"workspace_hook"));const layout=hook?__wrap(__ad("owned",hook,"act_layout")):null;return layout?__wrap(__ad("owned",layout,"screen")):null;});
  __member(p,"view_layer",function(){return this.scene?.view_layers.get(__adRaw(this,"view_layer_name"))??null;},function(v){__host.vlset(v?.__h);});
  const cursors=["DEFAULT","NONE","WAIT","CROSSHAIR","MOVE_X","MOVE_Y","KNIFE","TEXT","PAINT_BRUSH","PAINT_CROSS","DOT","ERASER","HAND","HAND_POINT","HAND_CLOSED","SCROLL_X","SCROLL_Y","SCROLL_XY","EYEDROPPER","PICK_AREA","STOP","COPY","CROSS","MUTE","ZOOM_IN","ZOOM_OUT"];
  for(const name of ["cursor_set","cursor_modal_set"])__method(p,name,function(cursor){
    if(!cursors.includes(cursor?.cursor??cursor))throw __err(TypeError,`Window.${name}(): unknown cursor ${JSON.stringify(cursor?.cursor??cursor)}`,"RNA_VALUE");
  });
  __method0(p,"cursor_modal_restore",function(){});
  __method(p,"cursor_warp",function(x,y){__adType(x?.x??x,"number","Window.cursor_warp.x");__adType(y??x?.y,"number","Window.cursor_warp.y");});
  __method0(p,"find_playing_scene",function(){return this.screen?.is_animation_playing?this.scene:null;});
  __method(p,"event_simulate",function(){throw __err(Error,"Not running with '--enable-event-simulate' enabled","RNA_ERROR");});
}
function __adSub(p,h,prefix,type,sdna) {
  if (__CYCLES_SUBS[type]?.[prefix]) return;
  if(type==="MovieClip" && prefix==="tracking")
    for(const k of ["camera","settings","stabilization","dopesheet","reconstruction"])
      __member(p,k,()=>__sub(h,"tracking."+k,type));
  if (type === "Object" && prefix === "animation_visualization") {
    __member(p, "motion_path", () => __sub(h, "animation_visualization.motion_path", type));
  }
  const names={
    Scene:{render:"RenderSettings",view_settings:"ColorManagedViewSettings",eevee:"SceneEEVEE",
      display_settings:"ColorManagedDisplaySettings",unit_settings:"UnitSettings",cursor:"View3DCursor",
      display:"SceneDisplay"},
    SceneDisplay:{shading:"View3DShading"},
    Camera:{dof:"CameraDOFSettings",stereo:"CameraStereoData"},
    Image:{colorspace_settings:"ColorManagedInputColorspaceSettings"},
    Brush:{brush_capabilities:"BrushCapabilities",sculpt_capabilities:"BrushCapabilitiesSculpt",
      image_paint_capabilities:"BrushCapabilitiesImagePaint",vertex_paint_capabilities:"BrushCapabilitiesVertexPaint",
      weight_paint_capabilities:"BrushCapabilitiesWeightPaint",texture_slot:"BrushTextureSlot",
      mask_texture_slot:"BrushTextureSlot"},
    RenderSettings:{image_settings:"ImageFormatSettings",bake:"BakeSettings"},
    ImageFormatSettings:{view_settings:"ColorManagedViewSettings",display_settings:"ColorManagedDisplaySettings",
      stereo_3d_format:"Stereo3dFormat",linear_colorspace_settings:"ColorManagedInputColorspaceSettings"},
    FieldSettings:{collision_settings:"CollisionSettings"},
    Object:{animation_visualization:"AnimViz"},
    AnimViz:{motion_path:"AnimVizMotionPaths"},
    ViewLayer:{freestyle_settings:"FreestyleSettings"},
    wmWindow:{stereo_3d_display:"Stereo3dDisplay"},
    MovieClip:{tracking:"MovieTracking"},
    MovieTracking:{camera:"MovieTrackingCamera",settings:"MovieTrackingSettings",stabilization:"MovieTrackingStabilization",
      dopesheet:"MovieTrackingDopesheet",reconstruction:"MovieTrackingReconstruction"},
    ToolSettings:{image_paint:"ImagePaint",gpencil_sculpt:"GPencilSculptSettings",gpencil_interpolate:"GPencilInterpolateSettings",particle_edit:"ParticleEdit",
      curve_paint_settings:"CurvePaintSettings",paint_mode:"PaintModeSettings",uv_sculpt:"UvSculpt"},
    GPencilSculptSettings:{guide:"GPencilSculptGuide"},
    ParticleEdit:{brush:"ParticleBrush"},
    PointCloud:{attributes:"AttributeGroupPointCloud"},
  };
  let meta=__adMeta(type);
  for(const part of prefix.split(".")){
    const name=part==="unified_paint_settings"?"UnifiedPaintSettings":names[meta.identifier]?.[part];
    meta=name===undefined?meta.properties.get(part)?.fixed_type:__adMeta(name);
    if(!meta) break;
  }
  const label=meta?.identifier??__AD_RNA_NAMES[sdna]??sdna;
  if(label) __adRna(p,label);
  if(label==="View2D"){
    __method(p,"region_to_view",(x,y)=>__host.apidata("view2d_to_view",h,x?.x??x,x?.y??y));
    __method(p,"view_to_region",(x,y,clip=true)=>__host.apidata("view2d_to_region",h,x?.x??x,x?.y??y,x?.clip??clip));
    // In addition to Blender's conversion methods, expose the saved rectangles.
    for(const rect of ["cur","tot","mask"])__member(p,rect,()=>Object.freeze(__host.apidata("view2d_bounds",h,rect)));
  }
  __adSubComputed(p,h,prefix,label);
  if(label==="ImagePaint")__method0(p,"detect_data",()=>!__host.apidata("raw",h,prefix+".missing_data"));
  if(label==="View3DShading") __adShadingProperties(p,h,prefix);
  if(prefix==="render")__method(p,"frame_path",function(opts={}){return __host.apidata("frame_path",h,typeof opts==="number"?{frame:opts}:opts);});
}
function __adSystemProperties(p, record, path = null, child = null) {
  __method(p, "bl_system_properties_get", function (options) {
    const method = `${this.__rnaTypeName}.bl_system_properties_get()`;
    if (arguments.length > 1) throw __err(TypeError, `${method}: takes at most 1 argument`, "RNA_TYPE");
    let create = false;
    if (options !== undefined) {
      if (options === null || typeof options !== "object" || Array.isArray(options)) {
        throw __err(TypeError, `${method}: required parameter "do_create" to be a keyword argument!`, "RNA_TYPE");
      }
      const extra = Object.keys(options).find(k => k !== "do_create");
      if (extra !== undefined) {
        throw __err(TypeError, `${method}: unrecognized keyword "${extra}"`, "RNA_TYPE");
      }
      const value = options.do_create;
      if (value !== undefined && typeof value !== "boolean" && value !== 0 && value !== 1) {
        throw __err(TypeError, `${method}: "do_create" expected True/False or 0/1`, "RNA_TYPE");
      }
      create = !!value;
    }
    const h = record ?? this.__h;
    const read = (ensure = false) => __host.apidata("system_properties", h, path, child, ensure);
    if (read(create) === null) return null;
    const group = {};
    __adRna(group, "PropertyGroup");
    __member(group, "name", () => read()?.name ?? "");
    __method(group, "keys", () => Object.keys(read() ?? {}));
    __method(group, "get", (key, fallback = null) => read()?.[key] ?? fallback);
    return __host.hi(group, key => read()?.[key], __fixed("system properties"));
  });
}

function __adShadingProperties(p, h, prefix) {
  let cycles;
  __adSystemProperties(p, h, prefix);
  __member(p, "cycles", () => cycles ??= __adShadingCycles(h, prefix));
}

/* Cycles keeps a viewport's shading settings in a group among the shading's own properties. */
function __adShadingCycles(h, prefix) {
  const p = {};
  __adRna(p, "CyclesView3DShadingSettings");
  const read = key => __host.apidata("embedded_group", h, prefix, "cycles", key);
  const write = (key, value) => __host.apidata("embedded_group", h, prefix, "cycles", key, value);
  __member(p, "name", () => read("name") ?? "", v => write("name", __adType(v, "string", "CyclesView3DShadingSettings.name")));
  const passes = () => __adMeta("CyclesView3DShadingSettings").properties.get("render_pass").enum_items;
  __member(p, "render_pass", () => {
    const code = read("render_pass") ?? 1;
    return passes().values().find(item => item.value === code)?.identifier;
  }, v => {
    const item = passes().get(__adType(v, "string", "CyclesView3DShadingSettings.render_pass"));
    if (!item) throw __err(TypeError, `enum ${JSON.stringify(v)} not found`, "RNA_VALUE");
    write("render_pass", item.value);
  });
  __member(p, "show_active_pixels", () => !!read("show_active_pixels"),
    v => write("show_active_pixels", +__adType(v, "boolean", "CyclesView3DShadingSettings.show_active_pixels")));
  __adSystemProperties(p, h, prefix, "cycles");
  return p;
}
/* `compare_lattices`. */
function __adCompareLattices(a, b, threshold) {
  if (["points_u", "points_v", "points_w"].some(key => a[key] !== b[key])) return "The number of points is different";
  const first = a.points, second = b.points;
  for (let i = 0; i < first.length; i++) {
    const x = first[i].co_deform, y = second[i].co_deform;
    for (let k = 0; k < 3; k++) {
      const scale = Math.abs(y[k]) < 1 ? 1 : Math.max(Math.abs(x[k]), Math.abs(y[k]));
      if (Math.abs(x[k] - y[k]) > threshold * scale) return "Some values of the point attributes are different";
    }
  }
  return "Same";
}
/* `compare_grease_pencil`: layers in order, then their frames and drawings. */
function __adCompareGreasePencil(a, b, threshold) {
  const first = Array.from(a.layers), second = Array.from(b.layers);
  if (first.length !== second.length) return "The number of Grease Pencil layers is different";
  const names = layers => layers.map(layer => layer.name);
  if (names(first).join("\0") !== names(second).join("\0")) {
    return names(first).sort().join("\0") === names(second).sort().join("\0")
      ? "The Grease Pencil layer order is different" : "Some values of the layer attributes are different";
  }
  for (let i = 0; i < first.length; i++) {
    const x = Array.from(first[i].frames), y = Array.from(second[i].frames);
    if (x.length !== y.length) return "The number of Grease Pencil frames on some layer is different";
    if (x.some((frame, k) => frame.frame_number !== y[k].frame_number)) return "The Grease Pencil keyframes on some layer are different";
    for (let k = 0; k < x.length; k++) {
      const result = __host.apidata("compare_curves", x[k].drawing.__h, y[k].drawing.__h, threshold);
      if (result !== "Same") return result;
    }
  }
  return "Same";
}
/* `unit_test_compare`, on the geometry types Blender gives it besides Mesh. */
function __adUnitTestCompare(p, type, argument, compare) {
  __method(p, "unit_test_compare", function (other, threshold) {
    if (other?.[argument] !== undefined) ({[argument]: other, threshold} = other);
    if (other?.__type !== type) throw __err(TypeError, `${type}.unit_test_compare(): expected a ${type}`, "RNA_TYPE");
    return compare(this, other, threshold ?? 60 * 2 ** -23);
  });
}
/* `planck_locus` of `math::whitepoint_from_temp_tint`: mired, CIE 1960 uv, isotherm slope. */
const __AD_PLANCK = [[0,0.18006,0.26352,-0.24341],[10,0.18066,0.26589,-0.25479],[20,0.18133,0.26846,-0.26876],[30,0.18208,0.27119,-0.28539],
  [40,0.18293,0.27407,-0.3047],[50,0.18388,0.27709,-0.32675],[60,0.18494,0.28021,-0.35156],[70,0.18611,0.28342,-0.37915],[80,0.1874,0.28668,-0.40955],
  [90,0.1888,0.28997,-0.44278],[100,0.19032,0.29326,-0.47888],[125,0.19462,0.30141,-0.58204],[150,0.19962,0.30921,-0.70471],[175,0.20525,0.31647,-0.84901],
  [200,0.21142,0.32312,-1.0182],[225,0.21807,0.32909,-1.2168],[250,0.22511,0.33439,-1.4512],[275,0.23247,0.33904,-1.7298],[300,0.2401,0.34308,-2.0637],
  [325,0.24792,0.34655,-2.4681],[350,0.25591,0.34951,-2.9641],[375,0.264,0.352,-3.5814],[400,0.27218,0.35407,-4.3633],[425,0.28039,0.35577,-5.3762],
  [450,0.28863,0.35714,-6.7262],[475,0.29685,0.35823,-8.5955],[500,0.30505,0.35907,-11.324],[525,0.3132,0.35968,-15.628],[550,0.32129,0.36011,-23.325],
  [575,0.32931,0.36038,-40.77],[600,0.33724,0.36051,-116.45]].map(row => row.map(Math.fround));
// Default OCIO ACES2065-1 -> scene linear, composed with inverse OCIO_matrix.hh ACES_TO_XYZ.
const __AD_XYZ_TO_LINEAR = [[3.2409703731536865, -1.5373846292495728, -0.4986114501953125],
  [-0.9692435264587402, 1.875967025756836, 0.04155469685792923],
  [0.055629879236221313, -0.20397649705410004, 1.0569711923599243]];
function __adWhitepoint(temperature, tint) {
  const f = Math.fround;
  const mired = Math.min(600, Math.max(0, f(1e6 / temperature)));
  const i = Math.max(1, __AD_PLANCK.findIndex(entry => entry[0] >= mired));
  const low = __AD_PLANCK[i - 1], high = __AD_PLANCK[i];
  const t = f(f(mired - low[0]) / (high[0] - low[0]));
  const mix = (a, b) => f(f(a * f(1 - t)) + f(b * t));
  const unit = (u, v) => {
    const inv = f(1 / f(Math.sqrt(f(f(u * u) + f(v * v)))));
    return [f(u * inv), f(v * inv)];
  };
  const a = unit(1, low[3]), b = unit(1, high[3]);
  const [iu, iv] = unit(mix(a[0], b[0]), mix(a[1], b[1]));
  const u = f(mix(low[1], high[1]) - f(f(iu * tint) / 3000));
  const v = f(mix(low[2], high[2]) - f(f(iv * tint) / 3000));
  const denom = f(f(f(2 * u) - f(8 * v)) + 4);
  const x = f(f(3 * u) / denom), y = f(f(2 * v) / denom);
  const X = f(x / y), Z = f(f(f(1 - x) - y) / y);
  return __AD_XYZ_TO_LINEAR.map(row => f(f(f(row[0] * X) + row[1]) + f(row[2] * Z)));
}
// The interop id each color space of Blender's configuration declares.
const __AD_INTEROP_IDS = {"sRGB":"srgb_rec709_display","Display P3":"srgb_p3d65_display","Rec.1886":"g24_rec709_display",
  "Rec.2020":"blender:g24_rec2020_display","Rec.2100-PQ":"pq_rec2020_display","Rec.2100-HLG":"hlg_rec2020_display",
  "Linear CIE-XYZ D65":"lin_ciexyzd65_scene","Linear CIE-XYZ E":"blender:lin_ciexyze_scene","Linear Rec.709":"lin_rec709_scene",
  "Linear DCI-P3 D65":"lin_p3d65_scene","Linear Rec.2020":"lin_rec2020_scene","ACEScg":"lin_ap1_scene","ACES2065-1":"lin_ap0_scene",
  "Non-Color":"data","AgX Log":"blender:agxlog_rec2020_scene","Filmic Log":"blender:filmiclog_rec709_scene"};
/* `BKE_studiolight_init`'s default studio light, the only one this engine has. */
function __adStudioLight() {
  const light = {name: "Default", path: "", index: 1, type: "STUDIO", is_user_defined: false, has_specular_highlight_pass: true,
    light_ambient: __Vector([0, 0, 0])};
  __adRna(light, "StudioLight");
  const solid = [[0.52662, [0.033103, 0.033103, 0.033103], [0.266761, 0.266761, 0.266761], [-0.352546, 0.170931, -0.920051]],
    [0, [0.521083, 0.538226, 0.538226], [0.59903, 0.59903, 0.59903], [-0.408163, 0.346939, 0.844415]],
    [0.478261, [0.038403, 0.034357, 0.04953], [0.106102, 0.125981, 0.158523], [0.521739, 0.826087, 0.212999]],
    [0.2, [0.090838, 0.08208, 0.072255], [0.106535, 0.084771, 0.06608], [0.624519, -0.562067, -0.542269]]];
  light.solid_lights = __adCollection(solid.map(([smooth, diffuse, specular, direction]) => {
    const item = {use: true, smooth: Math.fround(smooth), diffuse_color: __Color(diffuse.map(Math.fround)),
      specular_color: __Color(specular.map(Math.fround)), direction: __Vector(direction.map(Math.fround))};
    __adRna(item, "UserSolidLight");
    return Object.freeze(item);
  }));
  return Object.freeze(light);
}
// `ED_view3d_icon_from_show_object_viewport`: ICON_HIDE_*, or ICON_VIS_SEL_* with selection.
function __adVisibilityIcon(viewport, select) {
  if (select === null) return viewport ? 15 : 16;
  return 43 + ((viewport !== 0) << 1) + ((select & ~viewport) !== 0);
}
/* Properties of embedded structs that Blender computes rather than stores. */
function __adSubComputed(p, h, prefix, label) {
  const get = key => __host.get(h, prefix + "." + key);
  const raw = (key, value) => __host.apidata("raw", h, prefix + "." + key, ...(value === undefined ? [] : [value]));
  if (label === "ColorManagedViewSettings") {
    __member(p, "white_balance_whitepoint", () => __Color(__adWhitepoint(get("white_balance_temperature"), get("white_balance_tint"))));
    // Only a scene's view settings have a display to be HDR or emulated on.
    const view = () => prefix === "view_settings" && __host.info(h).t === "Scene" ? get("view_transform") : null;
    __member(p, "is_hdr", () => {
      const name = view(), display = __host.get(h, "display_settings.display_device");
      return name !== null && name !== "Raw" && (display === "Rec.2100-PQ" || display === "Rec.2100-HLG");
    });
    __member(p, "support_emulation", () => { const name = view(); return name !== null && name !== "Raw" && name !== "Filmic Log"; });
  } else if (label === "ColorManagedInputColorspaceSettings" || label === "ColorManagedSequencerColorspaceSettings") {
    __member(p, "interop_id", () => __AD_INTEROP_IDS[get("name")] ?? "NONE");
    __member(p, "is_data", () => get("name") === "Non-Color");
  } else if (label === "ImageFormatSettings") {
    __member(p, "has_linear_colorspace", () => ["CINEON", "DPX", "HDR", "OPEN_EXR", "OPEN_EXR_MULTILAYER"].includes(get("file_format")));
  } else if (label === "View3DShading") {
    // `rna_View3DShading_studio_light_get`: the light for the shading type, else its default.
    const kind = () => ["SOLID", "WIREFRAME"].includes(get("type")) ? get("light") === "MATCAP" ? ["matcap", "basic_1.exr"] : ["studio_light", "Default"] : ["lookdev_light", "forest.exr"];
    __member(p, "studio_light", () => { const [field, standard] = kind(); return raw(field) || standard; },
      value => raw(kind()[0], __adType(value, "string", "View3DShading.studio_light")));
    let light;
    __member(p, "selected_studio_light", () => p.studio_light === "Default" ? light ??= __adStudioLight() : null);
    __member(p, "studio_light", () => { const [field, standard] = kind(); return raw(field) || standard; },
      value => raw(kind()[0], __adType(value, "string", "View3DShading.studio_light")));
  } else if (label === "BrushTextureSlot") {
    const mode = () => get("map_mode");
    __member(p, "color", () => __Color(["r", "g", "b"].map(k => raw(k))), v => __unwrap(v).forEach((x, i) => raw(["r", "g", "b"][i], x)));
    __member(p, "has_texture_angle", () => mode() !== "3D");
    for (const key of ["has_random_texture_angle", "has_texture_angle_source"]) __member(p, key, () => ["VIEW_PLANE", "AREA_PLANE", "RANDOM"].includes(mode()));
    // Outputs are named by a texture node tree; without one there is nothing to choose.
    __member(p, "output_node", () => "", () => {});
  } else if (label === "View3DOverlay") {
    __member(p, "grid_scale_unit", () => {
      const scene = __host.info(h).t === "Scene" ? __wrap(h) : __C.scene;
      const units = scene.unit_settings;
      return get("grid_scale") / (units.system === "NONE" ? 1 : units.scale_length);
    });
  } else if (label === "XrSessionSettings") {
    __member(p, "icon_from_show_object_viewport", () => __adVisibilityIcon(raw("object_type_exclude_viewport"), null));
  }
}
// `PointCache` flag bits.
const __AD_PTCACHE = {is_baked: 1, is_outdated: 2, is_baking: 8, use_disk_cache: 64, is_frame_skip: 256, use_external: 512};
/* The one cache of its simulation, seen as `PointCache` and as its `PointCacheItem`. */
function __adPointCacheMembers(p, cache) {
  for (const key of ["is_baking", "is_frame_skip"]) __member(p, key, function () { return !!(__adRaw(cache(this), "flag") & __AD_PTCACHE[key]); });
  __member(p, "info", function () { return __ad("point_cache_info", cache(this)); });
  // `PTCACHE_IGNORE_LIBPATH`, inverted.
  __member(p, "use_library_path", function () { return !(__adRaw(cache(this), "flag") & 2048); }, function (v) {
    const flag = __adRaw(cache(this), "flag");
    __adRaw(cache(this), "flag", __adType(v, "boolean", "use_library_path") ? flag & ~2048 : flag | 2048);
  });
}
function __adPointCache(p) {
  __adPointCacheMembers(p, self => self);
  __member(p, "point_caches", function () {
    const cache = this, item = {};
    __adRna(item, "PointCacheItem");
    __adPointCacheMembers(item, () => cache);
    for (const key of ["is_baked", "is_outdated", "use_disk_cache", "use_external"]) __member(item, key, () => !!(__adRaw(cache, "flag") & __AD_PTCACHE[key]));
    for (const [key, field] of [["frame_start", "startframe"], ["frame_end", "endframe"], ["frame_step", "step"], ["index", "index"], ["name", "name"], ["filepath", "path"]]) {
      __member(item, key, () => __adRaw(cache, field));
    }
    return __adCollection([item]);
  });
}
function __adColorAttributes(owner) {
  const rows = __pointGeometryAttributeRows(owner).filter(row => row[2] === "FLOAT_COLOR" || row[2] === "BYTE_COLOR");
  return __adCollection(rows.map(row => __pointGeometryAttribute(owner, row)));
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
  // Textures are uploaded from the pixel cache when drawn; loading one reads that cache.
  const loaded=function(){
    try{this.channels;if(!this.has_data)void this.pixels.length;}
    catch(error){throw __err(Error,`Failed to load image texture '${this.name}'`,"RNA_ERROR");}
  };
  __method(p,"gl_load",loaded);
  __method(p,"gl_touch",loaded);
  __method0(p,"gl_free",function(){});
  __method(p,"filepath_from_user",function(opts){const u=opts?.image_user??opts??{};return __ad("image_path",this,{frame_current:u.frame_current,tile:u.tile});});
  __method(p,"buffers_free",function(){__ad("image_buffers_free",this);userSettings.delete(this);});
  __method0(p,"update",function(){__ad("node_update",this);});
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
function __adNodeDraw(context, layout) {
  if (context?.layout !== undefined) layout = context.layout;
  const base = __adMeta("Node").properties;
  for (const property of this.bl_rna.properties) {
    if (base.get(property.identifier) || property.is_readonly || property.is_hidden || property.type === "COLLECTION") continue;
    layout.prop(this, property.identifier);
  }
}
/* The evaluation graph of a geometry node tree in DOT, for `debug_*_lazy_function_graph`. */
function __adDotGraph(tree, keep) {
  const quote = name => JSON.stringify(name);
  const lines = Array.from(tree.nodes).filter(keep).map(node => quote(node.name));
  for (const link of tree.links) {
    if (keep(link.from_node) && keep(link.to_node)) lines.push(`${quote(link.from_node.name)} -> ${quote(link.to_node.name)}`);
  }
  return `digraph {\n${lines.join("\n")}\n}\n`;
}
/* The nodes of the zone whose input or output `node` is, or null for any other node. */
function __adZoneGraph(node, bodyOnly) {
  const tree = node.id_data;
  if (tree.type !== "GEOMETRY") return null;
  const nodes = Array.from(tree.nodes);
  const output = node.paired_output ?? (nodes.some(n => n.paired_output?.name === node.name) ? node : null);
  if (!output) return null;
  const input = nodes.find(n => n.paired_output?.name === output.name);
  if (!input) return null;
  const inside = new Set([input.name]);
  const pending = [input];
  while (pending.length) {
    const from = pending.pop();
    for (const link of tree.links) {
      if (link.from_node.name === from.name && !inside.has(link.to_node.name)) {
        inside.add(link.to_node.name);
        if (link.to_node.name !== output.name) pending.push(link.to_node);
      }
    }
  }
  inside.add(output.name);
  if (bodyOnly) { inside.delete(input.name); inside.delete(output.name); }
  return __adDotGraph(tree, n => inside.has(n.name));
}
function __adNode(p){
  // Node.copy is a callback implemented by registered Python node types, not by built-in nodes.
  __member(p, "copy", () => undefined);
  for (const name of ["draw_buttons", "draw_buttons_ext"]) __method(p, name, __adNodeDraw);
  __method0(p, "debug_zone_body_lazy_function_graph", function () { return __adZoneGraph(this, true); });
  __method0(p, "debug_zone_lazy_function_graph", function () { return __adZoneGraph(this, false); });
  for(const name of ["type","bl_label","bl_description","bl_icon","bl_static_type","bl_width_default","bl_width_min","bl_width_max","bl_height_default","bl_height_min","bl_height_max"])__member(p,name,function(){return __adNodeInfo(this)?.[name];});
  __member(p,"execution_time",function(){return __ad("node_execution_time",this);});
  __member(p,"warnings",function(){return __ad("node_warnings",this);});
  __member(p,"is_active_viewer",function(){return __ad("node_is_active_viewer",this);});
  __method(p,"studio_set_panel_state",function(id,closed){return __ad("node_ensure_panel_state",this,id,closed);});
  __member(p,"paired_output",function(){return __wrap(__ad("node_paired_output",this));});
  __method(p,"is_registered_node_type",function(){return __adNodeInfo(this)!==null;});
  __method(p,"poll",function(tree){const t=tree?.node_tree??tree;return __adNodeInfo(this)?.trees.includes(t?.bl_idname??t?.__type)??false;});
  __method(p,"poll_instance",function(tree){return this.poll(tree);});
  for(const side of ["input","output"])__method(p,side+"_template",function(i){return __adNodeInfo(this)?.[side+"_template"]?.[i?.index??i]??null;});
  __method0(p,"update",function(){__ad("node_update",this);});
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
// `std_node_socket_colors`, by socket type.
const __AD_SOCKET_COLORS={VALUE:[0.63,0.63,0.63,1],VECTOR:[0.39,0.39,0.78,1],RGBA:[0.78,0.78,0.16,1],SHADER:[0.39,0.78,0.39,1],
  BOOLEAN:[0.80,0.65,0.84,1],INT:[0.35,0.55,0.36,1],STRING:[0.44,0.70,1,1],OBJECT:[0.93,0.62,0.36,1],IMAGE:[0.39,0.22,0.39,1],
  GEOMETRY:[0,0.84,0.64,1],COLLECTION:[0.96,0.96,0.96,1],TEXTURE:[0.62,0.31,0.64,1],MATERIAL:[0.92,0.46,0.51,1],
  ROTATION:[0.65,0.39,0.78,1],MENU:[0.40,0.40,0.40,1],MATRIX:[0.72,0.20,0.52,1],BUNDLE:[0.30,0.50,0.50,1],CLOSURE:[0.49,0.49,0.23,1],
  FONT:[0.39,0.34,0.26,1],SCENE:[0,0,0,1],TEXT_ID:[0,0,0,1],MASK:[0,0,0,1],SOUND:[0.39,0.34,0.26,1],INT_VECTOR:[0.36,0.47,0.61,1]};
function __adSocket(p){
  __method(p,"draw_color_simple",function(){return Object.freeze((__AD_SOCKET_COLORS[this.type]??[0,0,0,0]).map(Math.fround));});
  __method(p,"draw_color",function(){return this.draw_color_simple();});
  __method(p,"draw",function(context,layout,node,text){
    if(context?.layout!==undefined){({layout,node,text}=context);}
    if(this.is_output||this.hide_value||this.is_linked||this.default_value===undefined)layout.label({text:text??this.name});
    else layout.prop(this,"default_value",{text:text??this.name});
  });
  __adRecord(p,"node","socket_owner");
  __member(p,"show_expanded",function(){return !(__adRaw(this,"flag")&64);},function(v){__adRaw(this,"flag",(__adRaw(this,"flag")&~64)|(__adType(v,"boolean","show_expanded")?0:64));});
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
  __method0(p,"debug_lazy_function_graph",function(){return this.type==="GEOMETRY"?__adDotGraph(this,()=>true):null;});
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
  const {owner,of,parent}=info;
  if(owner==="CurveProfile" && of==="points"){
    __adRna(p,"CurveProfilePoints");
    __method(p,"add",function(x,y){return __wrap(__host.apidata("profile_point_add",parent,x?.x??x,x?.y??y));});
    __method(p,"remove",function(point){__host.apidata("profile_point_remove",parent,__unwrap(point?.point??point));});
  }
  const call=(op,...args)=>__host.apidata(op,parent,...args.map(__unwrap));
  const active=()=>{
    const key=of+".active";
    __member(p,"active",()=>__out(parent,key,__host.get(parent,key)),v=>__host.set(parent,key,__unwrap(v)));
  };
  if(owner==="MovieClip" && of==="tracking.objects"){
    active();
    __method(p,"new",name=>__wrap(call("tracking_object_new",name?.name??name??"")));
    __method(p,"remove",object=>call("tracking_object_remove",object?.object??object));
  }
  if(owner==="MovieClip" && ["tracking.tracks","tracking.plane_tracks"].includes(of) ||
     owner==="MovieTrackingObject" && ["tracks","plane_tracks"].includes(of)){
    active();
    if(of.endsWith("tracks")&&!of.endsWith("plane_tracks"))
      __method(p,"new",(name,frame)=>__wrap(call("tracking_track_new",name?.name??(typeof name==="string"?name:""),name?.frame??frame??1)));
  }
  if(["MovieTrackingTrack","MovieTrackingPlaneTrack"].includes(owner) && of==="markers"){
    __method(p,"find_frame",(frame,exact)=>__wrap(call("tracking_marker_find",frame?.frame??frame,frame?.exact??exact??true)));
    if(owner==="MovieTrackingPlaneTrack")
      __method(p,"insert_frame",frame=>__wrap(call("tracking_marker_insert",frame?.frame??frame)));
    else
      __method(p,"insert_frame",(frame,co)=>__wrap(call("tracking_marker_insert",frame?.frame??frame,frame?.co??co)));
    __method(p,"delete_frame",frame=>call("tracking_marker_delete",frame?.frame??frame));
  }
  if(of.endsWith("reconstruction.cameras")){
    __method(p,"find_frame",function(frame){return this.values().find(c=>c.frame===(frame?.frame??frame))??null;});
    __method(p,"matrix_from_frame",frame=>{
      const rows=call("tracking_reconstruction_matrix",frame?.frame??frame);
      return rows===null?__Matrix.Identity(4):__Matrix(rows);
    });
  }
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
const __AD_MOUSE_EVENTS = new Set(["LEFTMOUSE","MIDDLEMOUSE","RIGHTMOUSE","BUTTON4MOUSE","BUTTON5MOUSE","BUTTON6MOUSE","BUTTON7MOUSE","PEN","ERASER","MOUSEMOVE","INBETWEEN_MOUSEMOVE","TRACKPADPAN","TRACKPADZOOM","MOUSEROTATE","MOUSESMARTZOOM","WHEELUPMOUSE","WHEELDOWNMOUSE","WHEELINMOUSE","WHEELOUTMOUSE","WHEELLEFTMOUSE","WHEELRIGHTMOUSE"]);
// `WM_key_event_string(type, compact)` where it differs from the enum's short name.
const __AD_COMPACT_EVENTS = {LEFT_CTRL:"Ctrl",RIGHT_CTRL:"Ctrl",LEFT_ALT:"Alt",RIGHT_ALT:"Alt",LEFT_SHIFT:"Shift",RIGHT_SHIFT:"Shift",OSKEY:"OS",RET:"\u23ce",SPACE:"\u2423",BACK_SPACE:"\u232b"};
const __AD_MODIFIERS = ["shift","ctrl","alt","oskey","hyper"];
function __adEventString(type, compact) {
  if (compact && __AD_COMPACT_EVENTS[type] !== undefined) return __AD_COMPACT_EVENTS[type];
  const item = __adMeta("KeyMapItem").properties.get("type").enum_items.get(type);
  if (!item) return "";
  return compact && item.description ? item.description : item.name;
}
function __adKeyMapItemString(kmi, compact) {
  const words = [];
  for (const [modifier, event] of [["shift","LEFT_SHIFT"],["ctrl","LEFT_CTRL"],["alt","LEFT_ALT"],["oskey","OSKEY"],["hyper","HYPER"]]) {
    if (kmi[modifier] === 1) words.push(__adEventString(event, true));
  }
  if (kmi.key_modifier !== "NONE") words.push(__adEventString(kmi.key_modifier, compact));
  if (kmi.type !== "NONE") {
    const prefix = kmi.value === "DOUBLE_CLICK" ? "dbl-" : kmi.value === "CLICK_DRAG" ? "drag-" : "";
    words.push(prefix + __adEventString(kmi.type, compact));
  }
  return words.join(" ");
}
// `WM_keymap_item_compare`: whether two items would take the same event.
function __adKeyMapItemCompare(a, b) {
  if (!a.active || !b.active || a.type !== b.type) return false;
  if (a.value !== "ANY" && b.value !== "ANY") {
    const click = ["PRESS","RELEASE","CLICK"];
    if (a.value === "CLICK" && !click.includes(b.value)) return false;
    if (b.value === "CLICK" && !click.includes(a.value)) return false;
    if (a.value !== b.value) return false;
    if (a.value === "CLICK_DRAG" && a.direction !== b.direction) return false;
  }
  return __AD_MODIFIERS.every(m => a[m] === -1 || b[m] === -1 || a[m] === b[m]) && a.key_modifier === b.key_modifier;
}
function __adOperatorType(idname) {
  const at = idname.indexOf(".");
  return at < 0 ? null : idname.slice(0, at).toUpperCase() + "_OT_" + idname.slice(at + 1);
}
// `KeyMapItem.properties`: the operator's properties, the item's own over the defaults.
function __adKeyMapItemProperties(idname, own) {
  const type = __adOperatorType(idname);
  const meta = type === null ? null : __adMeta(type);
  if (!meta?.properties) return own ? Object.fromEntries(own) : null;
  const values = new Map(own ?? []);
  const properties = {};
  __adRna(properties, type);
  let system = null;
  __method(properties, "bl_system_properties_get", function (do_create = false) {
    if (__adType(do_create?.do_create ?? do_create, "boolean", "bl_system_properties_get.do_create")) {
      system ??= {};
    }
    return system;
  });
  for (const prop of meta.properties) {
    const name = prop.identifier;
    if (name === "rna_type") continue;
    __member(properties, name, () => {
      if (values.has(name)) return prop.is_enum_flag ? new Set(values.get(name)) : values.get(name);
      if (prop.type === "POINTER" || prop.type === "COLLECTION") return prop.type === "POINTER" ? null : __adCollection([]);
      if (prop.is_enum_flag) return new Set(prop.default);
      return prop.array_length ? prop.default_array.slice() : prop.default;
    });
  }
  return properties;
}
function __adEnumItem(identifier, name, description, value, icon) {
  const item = {identifier, name, description, value, icon};
  __adRna(item, "EnumPropertyItem");
  return Object.freeze(item);
}
function __adKeyMap(mode, name, ctx, attrs, modal_values, modified) {
  const map = {name, space_type: ctx.space_type, region_type: ctx.region_type, is_modal: !!ctx.modal,
    bl_owner_id: mode === "addon" ? "pose_library" : "", show_expanded_items: false, show_expanded_children: false};
  __adRna(map, "KeyMap");
  const is_modified = mode === "user" && modified.some(k => k[0] === name && k[1] === ctx.space_type && k[2] === ctx.region_type);
  __member(map, "is_user_modified", () => is_modified);
  __member(map, "modal_event_values", () => __adCollection(
    (modal_values[name] ?? [["NONE", "", "", 0, "NONE"]]).map(row => __adEnumItem(...row))));
  const items = () => __adCollection(attrs.items.map(([label, event, data], index) => {
    let row = [label, event, data];
    const item = {id: index + 1, idname: ctx.modal ? "" : label, propvalue: ctx.modal ? label : "NONE",
      show_expanded: false};
    const defaults = {any: false, key_modifier: "NONE", direction: "ANY", repeat: false, shift: 0, ctrl: 0, alt: 0, oskey: 0, hyper: 0};
    for (const key of ["type", "value", "active", ...Object.keys(defaults)]) {
      const modifier = __AD_MODIFIERS.includes(key);
      __member(item, key, () => key === "active" ? row[2]?.active !== false : modifier && row[1].any ? -1
        : modifier ? Number(row[1][key] ?? 0) : row[1][key] ?? defaults[key],
        mode === "user" ? value => { row = __host.apidata("keyconfig_item_set", name, ctx.space_type, ctx.region_type, index, row, key, value); } : undefined);
    }
    for (const modifier of __AD_MODIFIERS) __member(item, modifier + "_ui", () => item[modifier] !== 0);
    __member(item, "name", () => item.idname === "" ? "" : __adMeta(__adOperatorType(item.idname) ?? item.idname).name ?? item.idname);
    __member(item, "map_type", () => {
      const type = item.type;
      return type.startsWith("TIMER") ? "TIMER" : __AD_MOUSE_EVENTS.has(type) ? "MOUSE"
        : type.startsWith("NDOF") ? "NDOF" : type === "TEXTINPUT" ? "TEXTINPUT" : "KEYBOARD";
    });
    __member(item, "is_user_modified", () => is_modified);
    __member(item, "is_user_defined", () => row[2]?.user_defined === true);
    let properties;
    __member(item, "properties", () => ctx.modal ? null : properties ??= __adKeyMapItemProperties(item.idname, row[2]?.properties));
    __adRna(item, "KeyMapItem");
    __method(item, "compare", other => __adKeyMapItemCompare(item, other?.item ?? other));
    __method(item, "to_string", compact => __adKeyMapItemString(item, !!(compact?.compact ?? compact)));
    return item;
  }));
  __member(map, "keymap_items", items);
  __method0(map, "active", () => map);
  const restore = id => __host.apidata("keyconfig_restore", name, ctx.space_type, ctx.region_type, id);
  __method0(map, "restore_to_default", () => restore(null));
  __method(map, "restore_item_to_default", item => restore((item?.item ?? item).id));
  return map;
}
function __adKeyconfigs(){
  const manager=this;
  const active=__host.apidata("keyconfigs","active");
  if(active===undefined)return null;
  const config=(name,mode,user=false)=>{
    const c={name,is_user_defined:user};
    __adRna(c,"KeyConfig");
    __member(c,"preferences",()=>{
      const legacy=name==="Blender_27x";
      if(bpy.app.background || (!legacy&&name!=="Blender"))return null;
      const prefs={};
      __adRna(prefs,legacy?"Blender27xKeyConfigPreferences":"BlenderKeyConfigPreferences");
      __member(prefs,"__ui_sub",()=>[manager,legacy?"keyconfigs.active.preferences":"keyconfigs.default.preferences"]);
      for(const {identifier:key,type} of prefs.bl_rna.properties){
        if(type!=="ENUM"&&type!=="BOOLEAN")continue;
        __member(prefs,key,()=>__host.apidata("keyconfig_preference",name,key),v=>__host.apidata("keyconfig_preference",name,key,v));
      }
      __method(prefs,"draw",layout=>legacy
        ? layout.__drawLegacyBlenderKeyConfig(prefs)
        : layout.__drawBlenderKeyConfig(prefs,__C.preferences.inputs));
      return prefs;
    });
    __member(c,"keymaps",()=>{
      const modal_values=__host.apidata("keyconfigs","modal_values"), modified=__host.apidata("keyconfigs","modified");
      return __adCollection(__host.apidata("keyconfigs",mode).map(([name,ctx,attrs])=>__adKeyMap(mode,name,ctx,attrs,modal_values,modified)));
    });
    return c;
  };
  const base=config("Blender","default"), addon=config("Blender addon","addon"), user=config("Blender user","user");
  const selected=active==="Blender"?base:config(active,"custom",true);
  const list=__adCollection(active==="Blender"?[base,addon,user]:[base,addon,user,selected]);
  __adRna(list,"KeyConfigs");
  __member(list,"_studio_overrides",()=>__host.apidata("keyconfigs","studio_overrides"));
  for(const [key,value] of [["default",base],["addon",addon],["user",user],["active",selected]])__hidden(list,key,value);
  return list;
}

function __adProject(){
  const root=__host.apidata("project_root"); if(root==null)return null;
  const p={}; __adRna(p,"BlenderProject");
  __member(p,"__ui_sub",()=>[__D,"project"]);
  const call=(op,key,...args)=>__host.apidata("project_"+op,root,key,...args);
  for(const key of ["name","is_dirty","ocio_config","ocio_config_path","splash_image_path","active_variable_index","active_asset_library"])
    __member(p,key,()=>call("get",key),v=>call("set",key,v));
  __member(p,"root_path",()=>root);
  __method(p,"resolve_path_template",s=>call("resolve_path",s));
  __method(p,"_studio_splash_preview",(stamp="")=>call("splash_preview",stamp));
  for(const kind of ["variables","asset_libraries"]){
    const isVariable=kind==="variables";
    const variableType={STRING:"ProjectVariableString",INTEGER:"ProjectVariableInteger",FLOAT:"ProjectVariableFloat"};
    const keys=isVariable?["description","value"]:["enabled","import_method","path","remote_url","use_relative_path"];
    const entry=name=>{
      const item={};
      __member(item,"__ui_sub",()=>[p,kind+"["+JSON.stringify(name)+"]"]);
      const get=k=>call("entry",kind,name,k);
      const set=(k,v)=>call("entry_set",kind,name,k,v);
      __adRna(item,()=>isVariable?(variableType[get("type")]??"ProjectVariable"):"ProjectAssetLibrary");
      __member(item,"name",()=>get("name"),v=>{set("name",v);name=v;});
      if(isVariable){
        __member(item,"type",()=>get("type"));
        if(get("type")==="STRING")__member(item,"subtype",()=>get("subtype"),v=>set("subtype",v));
      }else{
        for(const key of ["uuid","use_remote_url","_studio_uuid_valid","_studio_asset_path"])
          __member(item,key,()=>get(key));
        __member(item,"is_project_defined",()=>true);
      }
      for(const key of keys)__member(item,key,()=>get(key),v=>set(key,v));
      return item;
    };
    __member(p,kind,()=>{
      const list=__adCollection(call("get",kind).map(entry));
      __adRna(list,isVariable?"ProjectVariables":"ProjectAssetLibraryCollection");
      __method(list,"remove",item=>call("remove",kind,item.name));
      if(isVariable){
        __method(list,"new",(name,type="STRING")=>{
          if(typeof name==="object"){type=name.type??"STRING";name=name.name;}
          return entry(call("new_variable",name,type));
        });
        __method(list,"move",(from,to)=>call("move",kind,from,to));
      }else{
        __method(list,"new",(options={})=>{
          const opts=typeof options==="string"?{name:options}:options;
          return entry(call("new_library",opts.name??"",opts.directory??"",opts.uuid??"",opts.remote_url??""));
        });
      }
      return list;
    });
  }
  return p;
}

function __adData(p){
  __adRna(p,"BlendData");
  __member(p,"project",__adProject);
  const colorspace={};
  __adRna(colorspace,"BlendFileColorspace");
  __member(colorspace,"id_data",()=>null);
  for(const key of ["working_space","working_space_interop_id","ocio_config_source","ocio_config_path",
    "is_failed_opencolorio_config","is_missing_opencolorio_config"])
    __member(colorspace,key,()=>__host.get(__DH,"colorspace."+key));
  __member(p,"colorspace",()=>colorspace);
  __member(p,"all_ids",()=>__adCollection(__host.apidata("all").map(__wrap)));
  __member(p,"remote_asset_listing",()=>__host.get(__DH,"remote_asset_listing"));
  __member(p,"remote_asset_jobs",()=>__host.get(__DH,"remote_asset_jobs"));
  __member(p,"use_autopack",()=>__host.get(__DH,"use_autopack"),v=>__host.apidata("autopack",__adType(v,"boolean","use_autopack")));
  __method(p,"batch_remove",function(ids){__host.apidata("batch_remove",Array.from(ids?.ids??ids,__unwrap));});
  __method(p,"pack_linked_ids_hierarchy",function(root_id){
    const id=root_id?.root_id??root_id;
    if(id?.__h===undefined||!__AD_ID_TYPES.has(id.__type))
      throw __err(TypeError,"BlendData.pack_linked_ids_hierarchy(): expected an ID","RNA_TYPE");
    return __wrap(__host.librecord("pack_linked_ids_hierarchy",__unwrap(id)));
  });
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
function __adTempView(handle){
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
    const flag = k => __AD_ID_WRITABLE_FLAGS.has(k) && __AD_ID_TYPES.has(value.__type);
    const get=(k,computed)=>access(()=>{
      const v=!computed && flag(k) ? __ad("idflags",value,k) : value[k];
      return typeof v==="function"?function(...args){return access(()=>wrap(v.apply(value,args.map(arg))));}:wrap(v);
    });
    const proto={};__method(proto,Symbol.iterator,function(){
      const iter=access(()=>value[Symbol.iterator]());
      return { next(){const n=access(()=>iter.next());return n.done?n:{done:false,value:wrap(n.value)};} };
    });
    const proxy=__host.hi(proto,(k,computed)=>k==="then"?undefined:get(k,computed),
      (k,v,computed)=>access(()=>{
        if (!computed && flag(k)) __ad("idflags",value,k,__adType(v,"boolean",k));
        else value[k]=arg(v);
      }));
    wrapped.set(value,proxy);originals.set(proxy,value);return proxy;
  }
  return {wrap,access,close};
}
function __adInlineShader(owner,type){
  if(owner?.__type!==type)throw __err(TypeError,`InlineShaderNodes: expected a ${type}`,"RNA_TYPE");
  const [handle,tree]=__ad("inline_shader_nodes",owner);
  const view=__adTempView(handle);
  const node_tree=view.access(()=>view.wrap(__wrap(tree)));
  return {
    node_tree,
    from_material:material=>__adInlineShader(material?.material??material,"Material"),
    from_world:world=>__adInlineShader(world?.world??world,"World"),
    from_light:light=>__adInlineShader(light?.light??light,"Light"),
  };
}
function __adTempMain(path,callback){
  if(typeof callback!=="function")throw __err(TypeError,"temp_data expects a callback","RNA_TYPE");
  const {wrap,close}=__adTempView(__host.apidata("temp_start",path));
  let result;
  try{result=callback(wrap(__D));}catch(e){close();throw e;}
  if(result&&typeof result.then==="function")return result.then(v=>{close();return v;},e=>{close();throw e;});
  close();return result;
}
function __adRequireGraph(g){if(g?.__adGraph!==true)throw __err(TypeError,"expected the evaluated depsgraph","RNA_TYPE");}
function __adGraph(layer){
  const cache=__adGraph.memo??=new WeakMap();let graph=cache.get(layer);if(graph)return graph;
  graph={
    id_eval_get(o){return __adEvaluated(o?.__h===undefined?o?.id:o,graph);},
    id_type_updated(type){
      const name=type?.id_type??type;
      const code=Object.keys(__AD_ID_NAMES).find(key=>__AD_ID_NAMES[key]===name);
      if(code===undefined)throw __err(TypeError,"invalid dependency graph ID type","RNA_VALUE");
      return __adInGraph(undefined,()=>__ad("graph_id_type_updated",layer,code));
    },
    debug_tag_update(){__adInGraph(undefined,()=>__ad("graph_debug_tag_update",layer));},
    debug_stats(){return __adInGraph(undefined,()=>__ad("graph_debug_stats",layer));},
    debug_relations_graphviz(path){return __adInGraph(undefined,()=>__ad("graph_debug_relations",layer,path?.filepath??path));},
    debug_stats_gnuplot(path,output){return __adInGraph(undefined,()=>__ad("graph_debug_gnuplot",layer,path?.filepath??path,path?.output_filepath??output));},
  };
  __hidden(graph,"__adGraph",true);__adRna(graph,"Depsgraph");
  __method0(graph,"update",()=>{
    if (__adInGraph(undefined,()=>__ad("graph_update",layer))) __meshInvalidateEvaluation("depsgraph.update()",graph);
  });
  __hidden(graph,"__layer",layer);__hidden(graph,"__views",new WeakMap());
  __hidden(graph,"__identitySpace",__newIdentitySpace());
  __member(graph,"scene",()=>layer.id_data);
  __member(graph,"scene_eval",()=>__adEvaluated(layer.id_data,graph,true));
  __member(graph,"view_layer",()=>layer);
  __member(graph,"view_layer_eval",()=>__adEvaluated(layer,graph,true));
  __member(graph,"mode",()=>"VIEWPORT");
  __member(graph,"objects",()=>__adCollection(__ad("graph_objects",layer).map(h=>__adEvaluated(__wrap(h),graph,true))));
  __member(graph,"ids",()=>__adCollection(__ad("graph_ids",layer).map(h=>__adEvaluated(__wrap(h),graph,true))));
  __member(graph,"object_instances",()=>__ad("graph_instances",layer).map(r=>{
    const original=__wrap(r.object),object=__adEvaluated(original,graph), repr={object,orco:__Vector([0,0,0]),uv:__Vector([0,0]),particle_system:null,instance_object:r.instance?object:null,is_instance:r.instance,parent:r.instance?__adEvaluated(__wrap(r.parent),graph):null,matrix_world:__Matrix(r.matrix),persistent_id:r.persistent_id,random_id:r.random_id,show_self:r.show_self,show_particles:r.show_particles};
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
  const nullable=["area","region","region_data","region_popup","gizmo_group","property","ui_list","asset","active_operator","active_annotation_layer","active_bone","active_editable_fcurve","active_nla_strip","active_nla_track","editable_fcurves","selected_editable_actions","selected_editable_fcurves","selected_editable_keyframes","selected_editable_strips","selected_movieclip_tracks","selected_nla_strips","selected_visible_actions","selected_visible_fcurves","strips","visible_fcurves"];
  for(const k of nullable)__cmember(k,()=>null);
  __cmember("space_data",function(){return this.area?.spaces?.[0]??null;});
  __cmember("engine",function(){return this.scene.render.engine;});
  __method(p,"_studio_animation_context",function(area,member){return __ad("animation_context",area,member).map(__wrap);});
  for(const k of ["selected_objects","selected_editable_objects","selectable_objects","visible_objects","editable_objects"]){
    __cmember(k,function(){return this.view_layer?__lazyObjects(__ad("context_objects",this.view_layer,k)):[];});
  }
  __cmember("active_object",function(){return this.view_layer?.objects.active??null;});
  __cmember("object",function(){return this.active_object;});
  __cmember("collection",function(){return this.layer_collection?.collection??null;});
  __cmember("tool_settings",function(){return this.scene?.tool_settings??null;});
  __cmember("edit_movieclip",function(){
    const space=this.space_data??this.area?.spaces.active;
    return this.area?.type==="CLIP_EDITOR" || space?.__type==="SpaceClipEditor" ? space?.clip??null : null;
  });
  __cmember("edit_mask",function(){
    const space=this.space_data??this.area?.spaces.active;
    return space?.mode==="MASK"?space.mask??null:null;
  });
  __cmember("layer_collection",function(){return __wrap(__ad("layer_collection",this.view_layer));});
  __cmember("markers",function(){return this.scene.timeline_markers.values();});
  __cmember("selected_markers",function(){return this.markers.filter(m=>m.select);});
  __cmember("active_action",function(){return this.object?.animation_data?.action??null;});
  __cmember("annotation_data",function(){return this.annotation_data_owner?.annotation??null;});
  __cmember("annotation_data_owner",function(){
    const space=this.space_data;
    switch(this.area?.type) {
      case "VIEW_3D":case "PROPERTIES":case "TOPBAR":return this.scene;
      case "NODE_EDITOR":return space?.node_tree??null;
      case "SEQUENCE_EDITOR":case "IMAGE_EDITOR":return space??null;
      case "CLIP_EDITOR":{
        const clip=space?.clip;
        return space?.annotation_source==="TRACK"?clip?.tracking.objects.active?.tracks.active??null:clip??null;
      }
      default:return null;
    }
  });
  __cmember("active_annotation_layer",function(){return this.annotation_data?.layers.active??null;});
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
  const record=type=>{const p={};__adRna(p,type);return p;};
  const constant=(p,k,v)=>__member(p,k,()=>v,deny(k));
  // Preference records have no data-block: interface code names them as `owner.key`.
  const under=(record,owner,key)=>{__member(record,"__ui_sub",()=>[owner,key]);return record;};
  const collection=rows=>{
    const c=__adCollection(rows);
    for(const key of ["new","remove","clear","move","foreach_set"]) __method(c,key,deny(key));
    return Object.freeze(c);
  };
  const create=([type,values],path)=>{
    const p=record(type);
    for (const k of Object.keys(values)) {
      const name=path?path+"."+k:k;
      const fallback=Array.isArray(values[k])?Object.freeze(values[k]):values[k];
      __member(p,k,()=>__host.apidata("pref_get",name)??fallback,
        value=>__host.apidata("pref_set",name,type,k,__unwrap(value)));
    }
    return p;
  };
  const item=(p,key,addr,field,writable=false)=>__member(p,key,
    ()=>__host.apidata("pref_item",field,addr),
    writable?value=>__host.apidata("pref_item_set",field,addr,__unwrap(value)):deny(field));
  const list=(p,key,kind,wrap)=>__member(p,key,
    ()=>collection(__host.apidata("pref_list",kind).map(([addr,name],i)=>wrap(addr,name,i))),deny(key));
  const p=create(groups["."],"");
  __member(p,"_studio_preferences_revision",()=>__host.apidata("pref_get","_studio_preferences_revision"));
  __member(p,"_studio_appearance",()=>__host.apidata("pref_get","_studio_appearance"));
  __method(p,"path_resolve",function(path){return __adPathResolve(this,path?.path??path);});
  for (const k of Object.keys(groups)) if(k!==".") constant(p,k,under(create(groups[k],k),p,k));
  const walk=create(["WalkNavigation",{
    mouse_speed:1,walk_speed:2.5,walk_speed_factor:5,view_height:1.6,jump_height:0.4,teleport_time:0.2,
    use_gravity:false,use_mouse_reverse:false,
  }],"inputs.walk_navigation");
  constant(p.inputs,"walk_navigation",under(walk,p.inputs,"walk_navigation"));
  if (p.view && !("language" in p.view)) __member(p.view,"language",()=>__host.apidata("pref_get","view.language")??"en_US",
    value=>__host.apidata("pref_set","view.language","PreferencesView","language",value));
  for (const k of ["_studio_translation","_studio_translation_revision"])
    __member(p,k,()=>__host.apidata("pref_get",k),deny(k));
  if (!("is_dirty" in p)) __member(p,"is_dirty",()=>__host.apidata("pref_get","is_dirty")??false,
    value=>__host.apidata("pref_set","is_dirty","Preferences","is_dirty",value));
  // Theme and text-style records read their SDNA fields through the generated table.
  const schemas=new Map();
  const styled=(type,addr,base,path,owner,name)=>{
    const out=under(record(type),owner,name);
    let schema=schemas.get(type);
    if(!schema) schemas.set(type,schema=__host.apidata("pref_theme_schema",type));
    for(const [key,kind,argument] of schema) {
      const at=path?path+"."+key:key;
      let cached;
      if(kind==="group") __member(out,key,()=>cached??=styled(argument,addr,base,at,out,key),deny(at));
      else if(kind==="list") {
        const [of,length]=argument.split(":");
        __member(out,key,()=>cached??=collection(Array.from({length:Number(length)},(_,i)=>styled(of,addr,base,at+"["+i+"]",out,key+"["+i+"]"))),deny(at));
      } else item(out,key,addr,base+"."+at,true);
    }
    return out;
  };
  list(p,"themes","themes",(addr,_name,i)=>styled("Theme",addr,"bTheme","",p,"themes["+i+"]"));
  list(p,"ui_styles","uistyles",(addr,_name,i)=>styled("ThemeStyle",addr,"uiStyle","",p,"ui_styles["+i+"]"));
  list(p.filepaths,"asset_libraries","asset_libraries",(addr,_name,i)=>{
    const lib=under(record("UserAssetLibrary"),p.filepaths,"asset_libraries["+i+"]");
    item(lib,"name",addr,"bUserAssetLibrary.name",true); item(lib,"path",addr,"bUserAssetLibrary.dirpath",true);
    for(const k of ["use_relative_path","use_remote_url","enabled","import_method"])
      item(lib,k,addr,"bUserAssetLibrary."+k,k!=="use_remote_url");
    return lib;
  });
  __member(p.filepaths,"_studio_asset_libraries",()=>{
    const user=p.filepaths.asset_libraries, project=__D.project?.asset_libraries;
    return project?.length ? Array.from(user).concat(Array.from(project)) : user;
  });
  list(p.filepaths,"script_directories","script_directories",(addr,_name,i)=>{
    const entry=under(record("ScriptDirectory"),p.filepaths,"script_directories["+i+"]");
    item(entry,"name",addr,"bUserScriptDirectory.name",true);
    item(entry,"directory",addr,"bUserScriptDirectory.dir_path",true);
    return entry;
  });
  __member(p,"studio_lights",()=>collection(__host.apidata("pref_list","studio_lights").map((values,i)=>{
    const light=under(record("StudioLight"),p,"studio_lights["+i+"]");
    for(const k of Object.keys(values))constant(light,k,values[k]);
    return light;
  })),deny("studio_lights"));
  const extensions=under(record("PreferencesExtensions"),p,"extensions");
  __member(extensions,"active_repo",()=>__host.apidata("pref_get","extensions.active_repo")??0,
    value=>__host.apidata("pref_set","extensions.active_repo","PreferencesExtensions","active_repo",__unwrap(value)));
  list(extensions,"repos","extension_repos",(addr,_name,i)=>{
    const repo=under(record("ExtensionRepo"),extensions,"repos["+i+"]");
    for(const k of ["name","remote_url","module","source","enabled","use_remote_url","use_sync_on_startup","use_cache","use_custom_directory","custom_directory"])
      item(repo,k,addr,"bUserExtensionRepo."+k,k!=="module"&&k!=="source");
    return repo;
  });
  __member(extensions,"studio_packages",()=>__host.apidata("pref_extension_packages","packages"));
  constant(p,"extensions",extensions);
  list(p,"addons","addons",(_addr,name)=>{
    const addon=under(record("Addon"),p,"addons["+JSON.stringify(name)+"]");
    constant(addon,"name",name); constant(addon,"module",name);
    const prefs=under(record(name==="cycles"?"CyclesPreferences":name==="io_scene_gltf2"?"GLTF_AddonPreferences":"AddonPreferences"),addon,"preferences");
    if(name==="cycles"){
      constant(prefs,"devices",collection([]));
      // Every render picks its own device (`cycles_device`), so there is no list to choose from.
      constant(prefs,"draw_impl",layout=>layout.label("The device is chosen for each render"));
    }
    if(name==="io_scene_gltf2") for(const key of ["settings_node_ui","KHR_materials_variants_ui","animation_ui"])
      __member(prefs,key,()=>__host.apidata("pref_addon",name,key),
        value=>__host.apidata("pref_addon",name,key,value));
    constant(addon,"preferences",prefs);
    return addon;
  });
  return __adPreferences.value=p;
}
// `WorkSpace.tools`: the tool of each editor and mode, as `ToolSystem` keeps it. The mode
// order is `eContextObjectMode`'s, which `bToolRef.mode` stores.
const __AD_TOOL_MODES=["EDIT_MESH","EDIT_CURVE","EDIT_SURFACE","EDIT_TEXT","EDIT_ARMATURE","EDIT_METABALL","EDIT_LATTICE","EDIT_CURVES","EDIT_GREASE_PENCIL","EDIT_POINTCLOUD","POSE","SCULPT","PAINT_WEIGHT","PAINT_VERTEX","PAINT_TEXTURE","PARTICLE","OBJECT","","","","","","SCULPT_CURVES","PAINT_GREASE_PENCIL","SCULPT_GREASE_PENCIL","WEIGHT_GREASE_PENCIL","VERTEX_GREASE_PENCIL"];
function __adWorkspaceTools(workspace){
  const find=(space,spaceId,mode,modeId)=>{
    const row=modeId<0?null:__ad("workspace_tool",workspace,spaceId,modeId);
    if(row===null) return null;
    const [idname,idname_fallback,use_brushes,use_paint_canvas,brush_type]=row;
    return {idname,idname_fallback,use_brushes,use_paint_canvas,brush_type,space_type:space,mode,widget:""};
  };
  return Object.freeze({
    from_space_view3d_mode:mode=>find("VIEW_3D",1,mode,__AD_TOOL_MODES.indexOf(mode)),
    from_space_image_mode:mode=>find("IMAGE_EDITOR",6,mode,["VIEW","PAINT","MASK","UV"].indexOf(mode)),
    from_space_sequencer:mode=>find("SEQUENCE_EDITOR",8,mode,{SEQUENCER:1,PREVIEW:2,SEQUENCER_PREVIEW:3}[mode]??-1),
    from_space_node:()=>find("NODE_EDITOR",16,null,0),
  });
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
