/* Grease Pencil v3's actual RNA types and Python's stroke/point convenience views. */
function __gp(op, self, ...args) {
  return Object.hasOwn(self,"__gpRead") ? self.__gpRead(op, ...args) : __host.gpencil(op, self.__h, ...args.map(__unwrap));
}
function __gpEvaluatedData(object, original, check) {
  const raw = __gp("evaluated", object, original);
  const evaluated = Object.create(original);
  __member(evaluated, "original", () => original);
  __member(evaluated, "is_evaluated", () => true);
  if (raw === null) return evaluated;
  const [order3d, rawLayers] = raw;
  if (order3d !== null) __member(evaluated, "stroke_depth_order", () => { check(); return order3d ? "3D" : "2D"; });
  const shapes = {
    BOOLEAN:[Uint8Array,1], INT8:[Int8Array,1], INT:[Int32Array,1],
    INT16_2D:[Int16Array,2], INT32_2D:[Int32Array,2], FLOAT:[Float32Array,1],
    FLOAT2:[Float32Array,2], FLOAT_VECTOR:[Float32Array,3], FLOAT4:[Float32Array,4],
    FLOAT4X4:[Float32Array,16], QUATERNION:[Float32Array,4], BYTE_COLOR:[Uint8Array,4],
    FLOAT_COLOR:[Float32Array,4],
  };
  const defaults = {
    position:[0,0,0], radius:0.01, opacity:1, rotation:0, delta_time:0, vertex_color:[0,0,0,0],
    cyclic:false, hide_stroke:false, material_index:0, fill_id:0, curve_type:0, start_cap:0, end_cap:0,
    softness:0, time_start:0, aspect_ratio:1, fill_opacity:1, fill_color:[0,0,0,0], select:true,
  };
  function drawing(rawOffsets, rawColumns) {
    const offsets = new Uint32Array(rawOffsets.buffer, rawOffsets.byteOffset, rawOffsets.byteLength / 4);
    const columns = new Map(rawColumns.map(([name, type, domain, bytes]) => {
      const [ArrayType, width] = shapes[type] ?? [null,1];
      const values = ArrayType === null ? bytes :
        new ArrayType(bytes.buffer, bytes.byteOffset, bytes.byteLength / ArrayType.BYTES_PER_ELEMENT);
      return [name, {name, domain:domain === 0 ? "POINT" : "CURVE", data_type:type, length:values.length / width, values, width}];
    }));
    const value = (col, i) => {
      const start = i * col.width;
      if (col.width === 1) return col.data_type === "BOOLEAN" ? !!col.values[start] : col.values[start];
      const row = Array.from(col.values.subarray(start,start+col.width));
      if (col.data_type === "BYTE_COLOR") return row.map(x => x / 255);
      return row;
    };
    const p = {};
    __gpMembers(p,"GreasePencilDrawing");
    __hidden(p, "__gpRead", (op, domain, property, index) => {
      check();
      if (op === "offsets") return offsets;
      if (op === "attributes") return Array.from(columns.values(), ({values,width,...info}) => info);
      if (op !== "element") throw new TypeError("Evaluated Grease Pencil drawings are read-only");
      const col = columns.get(property === "select" ? ".selection" : property === "time_start" ? "init_time" : property);
      if (!col) return defaults[property];
      if (domain < 0 || col.domain === (domain === 0 ? "POINT" : "CURVE")) return value(col,index);
      if (property === "select" && domain === 4) {
        for (let i = offsets[index]; i < offsets[index+1]; i++) if (value(col,i)) return true;
        return false;
      }
      if (property === "select") {
        let lo = 0, hi = offsets.length-1;
        while (lo+1 < hi) {
          const mid = (lo+hi) >>> 1;
          if (offsets[mid] <= index) lo = mid; else hi = mid;
        }
        return value(col,lo);
      }
      return defaults[property];
    });
    return p;
  }
  const layers = rawLayers.map(([name, handle, keys, offsets, columns]) => {
    const originalLayer = handle === null ? null : __wrap(handle);
    const layer = Object.create(originalLayer);
    const current = columns === null ? null : drawing(offsets,columns);
    let active;
    const frames = keys.map(([frame_number, keyframe_type, select, source, isCurrent]) => {
      const f = {frame_number, keyframe_type, select,
        drawing:isCurrent && current !== null ? current : (source === null ? null : __wrap(source))};
      if (isCurrent) active = f;
      return Object.freeze(f);
    });
    __member(layer,"name",() => name);
    __member(layer,"frames",() => __gpView(() => { check(); return frames; }, f => f, f => f.frame_number));
    __method(layer,"current_frame",() => { check(); return active ?? null; });
    __method(layer,"get_frame_at",n => {
      check();
      for (let i=frames.length-1;i>=0;i--) if (frames[i].frame_number<=n) return frames[i];
      return null;
    });
    return layer;
  });
  __member(evaluated,"layers",() => __gpView(() => { check(); return layers; }, l => l, l => l.name));
  return evaluated;
}
function __gpArgs(args, names) {
  const first = args[0];
  if (args.length === 1 && first && typeof first === "object" && first.__h === undefined && !Array.isArray(first) && !ArrayBuffer.isView(first)) {
    for (const k of Object.keys(first)) if (!names.includes(k)) throw __err(TypeError, "unknown Grease Pencil argument '" + k + "'", "RNA_TYPE");
    return names.map(k => first[k]);
  }
  return args;
}
function __gpProp(o,k,get,set,n) {
  __member(o,k,n ? () => __custom_vec(n,n === 3 ? "v" : undefined,get,set) : get,set ? (v) => set(__unwrap(v)) : undefined);
}
function __gpFields(p, fields, readonly = false) {
  for (const entry of fields) {
    const [k,n] = typeof entry === "string" ? [entry,0] : entry;
    __member(p,k,function () {
      if (!n) return __gp("get",this,k);
      const obj=this;
      return __custom_vec(n,n===3?"v":undefined,()=>__gp("get",obj,k),a=>__gp("set",obj,k,a));
    }, readonly ? undefined : function (v) { __gp("set",this,k,v); });
  }
}
function __gpPtr(p, k, writable) {
  __member(p,k,function () { return __wrap(__gp("ptr",this,k)); },writable ? function (v) { __gp("ptr_set",this,k,v); } : undefined);
}
function __gpView(read, make, key) {
  const p = {};
  const len = () => read().length;
  const at = (i) => make(read()[i]);
  const lookup = (k, d) => {
    const rows = read();
    const v = typeof k === "number" && !key ? rows[k < 0 ? rows.length+k : k] : rows.find(row => (key ? key(row) : make(row)?.name) === k);
    return v === undefined ? (d===undefined?null:d) : make(v);
  };
  __member(p,"length",len);
  __method(p,"get",lookup);
  __method(p,"at",i=>{const n=len(); const j=i<0?n+i:i; return j<0||j>=n?null:at(j);});
  __method(p,"values",()=>read().map(make));
  __method(p,"keys",()=>read().map((r,i)=>key?key(r):(make(r)?.name??i)));
  __method(p,"items",()=>p.values().map((v,i)=>[p.keys()[i],v]));
  __method(p,"map",f=>p.values().map(f));
  __method(p,"filter",f=>p.values().filter(f));
  __method(p,"find",f=>p.values().find(f));
  __method(p,"forEach",f=>p.values().forEach(f));
  __method(p,Symbol.iterator,()=>p.values()[Symbol.iterator]());
  return __host.hi(p,k=>{
    if (k==="then"||k==="toJSON") return undefined;
    const n=+k;
    if (Number.isInteger(n)&&String(n)===k) return p.at(n)??undefined;
    return lookup(k)??undefined;
  },__fixed("Grease Pencil collection"));
}
function __gpNodes(id, kind, group) {
  const p = __gpView(()=>__gp("nodes",id,kind,group),__wrap);
  if (kind==="roots") return p;
  const isGroup=kind==="GreasePencilLayerTreeGroup";
  __member(p,"active",()=>__wrap(__gp("active",id,isGroup)),v=>__gp("set_active",id,v));
  __method(p,"new",(...args)=>{
    const [name,second,third]=__gpArgs(args,isGroup?["name","parent_group"]:["name","set_active","layer_group"]);
    return __wrap(__gp("node_new",id,name??(isGroup?"GreasePencilLayerGroup":"GreasePencilLayer"),isGroup,isGroup?second:third,!isGroup&&(second===undefined||!!second)));
  });
  __method(p,"remove",(node,keep=false)=>__gp("node_remove",node,typeof keep==="object"?!!keep.keep_children:!!keep));
  __method(p,"move",(node,direction)=>__gp("node_move",node,direction));
  __method(p,"move_top",node=>__gp("node_move",node,"TOP"));
  __method(p,"move_bottom",node=>__gp("node_move",node,"BOTTOM"));
  __method(p,"move_to_layer_group",(node,parent)=>__gp("node_move",node,"GROUP",parent));
  return p;
}
function __gpFrame(layer,number) {
  if (number===null || number===undefined) return null;
  const p={};
  __member(p,"frame_number",()=>number);
  __member(p,"drawing",()=>__wrap(__gp("drawing",layer,number)));
  for (const k of ["keyframe_type","select"]) __gpProp(p,k,()=>__gp("frame_get",layer,number,k),v=>__gp("frame_set",layer,number,k,v));
  return p;
}
function __gpFrames(layer) {
  const p=__gpView(()=>__gp("frames",layer),n=>__gpFrame(layer,n),n=>n);
  __method(p,"new",(...args)=>{ const [n]=__gpArgs(args,["frame_number"]); __gp("frame_edit",layer,"new",n); return __gpFrame(layer,n); });
  __method(p,"remove",(...args)=>{ const [n]=__gpArgs(args,["frame_number"]); __gp("frame_edit",layer,"remove",n); });
  for (const op of ["copy","move"]) __method(p,op,(...args)=>{
    const [src,dst,instance]=__gpArgs(args,["from_frame_number","to_frame_number","instance_drawing"]);
    __gp("frame_edit",layer,op,src,dst,!!instance); return __gpFrame(layer,dst);
  });
  return p;
}
function __gpSlice(start,end,at) {
  const p={}; const len=()=>end-start;
  __member(p,"length",len);
  __method(p,"at",i=>{ i=i<0?len()+i:i; return i<0||i>=len()?undefined:at(start+i); });
  __method(p,"slice",(a=0,b=len())=>{
    a=Math.min(len(),Math.max(0,a<0?len()+a:a)); b=Math.min(len(),Math.max(a,b<0?len()+b:b));
    return __gpSlice(start+a,start+b,at);
  });
  __method(p,"values",()=>Array.from(p));
  __method(p,"map",f=>p.values().map(f));
  __method(p,"forEach",f=>p.values().forEach(f));
  return __indexed_view(p,len,i=>at(start+i));
}
function __gpElement(d,domain,i,fields,readOnly) {
  const p={};
  for (const row of fields) {
    const [name,n]=typeof row==="string"?[row,0]:row;
    __gpProp(p,name,()=>__gp("element",d,domain,name,i),name===readOnly?null:v=>__gp("element_set",d,domain,name,i,v),n);
  }
  return p;
}
function __gpStrokes(d) {
  const offsets=__gp("offsets",d);
  return __gpSlice(0,offsets.length-1,i=>{
    const stroke=__gpElement(d,4,i,["cyclic","material_index","curve_type","fill_id","hide_stroke","softness","start_cap","end_cap","aspect_ratio","fill_opacity",["fill_color",4],"time_start","select"],"curve_type");
    const points=(a,b)=>__gpSlice(a,b,p=>__gpElement(d,0,p,[["position",3],"radius","opacity","rotation",["vertex_color",4],"delta_time","select"]));
    let end=offsets[i+1];
    __member(stroke,"points",()=>points(offsets[i],end));
    __method(stroke,"add_points",n=>{const from=end; end+=n; __gp("strokes",d,"resize",[end-offsets[i]],[i]); return points(from,end);});
    __method(stroke,"remove_points",n=>{end=Math.max(offsets[i]+1,end-n); __gp("strokes",d,"resize",[end-offsets[i]],[i]);});
    return stroke;
  });
}
function __gpAttributes(d) {
  const make = row => {
    const len=()=>row.length, p={};
    __member(p,"length",len);
    const info={FLOAT2:["vector",2],FLOAT_VECTOR:["vector",3],FLOAT_COLOR:["color",4],BYTE_COLOR:["color",4],QUATERNION:["value",4],FLOAT4:["vector",4],FLOAT4X4:["value",16],INT16_2D:["value",2],INT32_2D:["value",2]}[row.data_type]??["value",0];
    const [field,n]=info;
    const get=i=>__gp("element",d,-1,row.name,i);
    const set=(i,v)=>__gp("element_set",d,-1,row.name,i,v);
    __method(p,"foreach_get",(which,out)=>{
      if (which!==field||out.length!==len()*(n||1)) throw new TypeError("invalid Grease Pencil attribute column");
      for (let i=0;i<len();i++) { const v=get(i); if (n) for(let k=0;k<n;k++) out[i*n+k]=v[k]; else out[i]=v; }
    });
    __method(p,"foreach_set",(which,src)=>{
      if (which!==field||src.length!==len()*(n||1)) throw new TypeError("invalid Grease Pencil attribute column");
      for(let i=0;i<len();i++) set(i,n?Array.from(src.slice(i*n,(i+1)*n)):row.data_type==="BOOLEAN"?!!src[i]:src[i]);
    });
    return Object.assign(row,{data:__indexed_view(p,len,i=>{const el={}; __gpProp(el,field,()=>get(i),v=>set(i,v),n); return el;})});
  };
  const p=__gpView(()=>__gp("attributes",d),make,row=>row.name);
  __method(p,"new",(...args)=>{const [name,type,domain]=__gpArgs(args,["name","type","domain"]); return p.get(__gp("attribute_new",d,name,type,domain));});
  __method(p,"remove",attr=>__gp("attribute_remove",d,attr.name));
  return p;
}
const __gpEffectFields = {
  BlurShaderFxData:[["size",2],"samples","rotation","use_dof_mode"],
  ColorizeShaderFxData:["mode","factor",["low_color",4],["high_color",4]],
  FlipShaderFxData:["use_flip_x","use_flip_y"],
  GlowShaderFxData:["mode",["glow_color",3],"opacity",["select_color",3],"threshold",["size",2],"samples","use_glow_under","rotation","blend_mode"],
  PixelShaderFxData:[["size",2],"use_antialiasing"],
  RimShaderFxData:[["offset",2],["rim_color",3],["mask_color",3],"mode",["blur",2],"samples"],
  ShadowShaderFxData:[["offset",2],["scale",2],["shadow_color",4],"orientation","amplitude","period","phase","rotation",["blur",2],"samples","use_object","use_wave"],
  SwirlShaderFxData:["radius","angle","use_transparent"],
  WaveShaderFxData:["orientation","amplitude","period","phase"],
};
function __gpMembers(p,type) {
  if(type==="Object") {
    __member(p,"shader_effects",function(){
      const ob=this, fx=__gpView(()=>__gp("effects",ob),__wrap);
      __method(fx,"new",(...args)=>{const [name,type]=__gpArgs(args,["name","type"]); return __wrap(__gp("effect_new",ob,name,type));});
      __method(fx,"remove",fx=>__gp("effect_remove",ob,fx));
      __method(fx,"clear",()=>__gp("effect_clear",ob));
      return fx;
    });
  } else if(Object.hasOwn(__gpEffectFields,type)) {
    __gpFields(p,["name","show_viewport","show_render","show_in_editmode","show_expanded",...__gpEffectFields[type]]);
    __gpFields(p,["type"],true);
    if(type==="ShadowShaderFxData"||type==="SwirlShaderFxData") __gpPtr(p,"object",true);
  } else if(type==="Material") __gpPtr(p,"grease_pencil",false);
  else if(type==="MaterialGPencilStyle") {
    __color_ramp_member(p, () => true, undefined, "gradient");
    __gpFields(p,[["color",4],["fill_color",4],["mix_color",4],"show_stroke","show_fill","mode","stroke_style","fill_style","alignment_mode","alignment_rotation","gradient_type","mix_factor","mix_stroke_factor","texture_angle",["texture_scale",2],["texture_offset",2],"pixel_size","placement_mode","placement_count","placement_radius_spacing","placement_density","pass_index","hide","lock","use_stroke_holdout","use_fill_holdout"]);
    __gpFields(p,["use_randomization","random_size_factor","random_strength_factor","random_rotation_factor","random_hue_factor","random_saturation_factor","random_value_factor","random_noise_scale"]);
    __gpFields(p,["is_stroke_visible","is_fill_visible"],true);
    __gpPtr(p,"stroke_image",true); __gpPtr(p,"fill_image",true);
  } else if(type==="GreasePencil") {
    __member(p,"id_type",()=>"GREASEPENCIL_V3");
    __gpFields(p,["stroke_depth_order"]);
    __member(p,"layers",function(){return __gpNodes(this,"GreasePencilLayer");});
    __member(p,"layer_groups",function(){return __gpNodes(this,"GreasePencilLayerTreeGroup");});
    __member(p,"root_nodes",function(){return __gpNodes(this,"roots");});
    __member(p,"materials",function(){
      const self=this; const p=__gpView(()=>__gp("materials",self),__wrap);
      __method(p,"append",m=>__gp("material_edit",self,"append",m));
      __method(p,"pop",i=>{const n=i===undefined?p.length-1:i<0?p.length+i:i; const v=p.at(n); __gp("material_edit",self,"pop",null,n); return v;});
      __method(p,"clear",()=>__gp("material_edit",self,"clear"));
      return p;
    });
  } else if(type==="GreasePencilLayer"||type==="GreasePencilLayerTreeGroup") {
    __gpFields(p,["name","hide","lock","select","use_masks","use_onion_skinning",["channel_color",3]]);
    __gpPtr(p,"parent_group",false);
    if(type==="GreasePencilLayer") {
      __gpFields(p,["opacity","blend_mode","use_lights",["tint_color",3],"tint_factor","radius_offset","pass_index","viewlayer_render","use_viewlayer_masks","parent_bone",["translation",3],["rotation",3],["scale",3]]);
      __gpPtr(p,"parent",true);
      __member(p,"frames",function(){return __gpFrames(this);});
      __method(p,"get_frame_at",function(n){return __gpFrame(this,__gp("frame_at",this,n));});
      __method(p,"current_frame",function(){return this.get_frame_at(__C.scene.frame_current);});
      __member(p,"mask_layers",function(){
        const layer=this, p=__gpView(()=>__gp("masks",layer),__wrap);
        __member(p,"active_mask_index",()=>__gp("get",layer,"active_mask_index"),i=>__gp("set",layer,"active_mask_index",i));
        __method(p,"add",(...args)=>{const [target]=__gpArgs(args,["layer"]); return __wrap(__gp("mask_new",layer,target));});
        __method(p,"remove",mask=>__gp("mask_remove",layer,mask));
        __identify(p,()=>layer,"mask_layers","GreasePencilLayerMasks"); return p;
      });
    } else {
      __gpFields(p,["is_expanded","color_tag"]);
      __member(p,"children",function(){return __gpNodes(__wrap(__gp("owner",this)),"roots",this);});
    }
  } else if(type==="GreasePencilLayerMask") { __gpFields(p,["name"],true); __gpFields(p,["invert","hide"]); }
  else if(type==="GreasePencilDrawing") {
    __member(p,"curve_offsets",function(){return Array.from(__gp("offsets",this), value=>({value}));});
    __member(p,"strokes",function(){return __gpStrokes(this);});
    __member(p,"attributes",function(){return __gpAttributes(this);});
    __method(p,"add_strokes",function(...args){const [sizes]=__gpArgs(args,["sizes"]); __gp("strokes",this,"add",sizes);});
    __method(p,"remove_strokes",function(...args){const [indices]=__gpArgs(args,["indices"]); __gp("strokes",this,"remove",null,indices);});
    __method(p,"resize_strokes",function(...args){const [sizes,indices]=__gpArgs(args,["sizes","indices"]); __gp("strokes",this,"resize",sizes,indices);});
    __method(p,"reorder_strokes",function(...args){const [indices]=__gpArgs(args,["new_indices"]); __gp("strokes",this,"reorder",null,indices);});
    __method(p,"set_types",function(...args){const [type,indices]=__gpArgs(args,["type","indices"]); __gp("set_types",this,type??"CATMULL_ROM",indices);});
  }
}
function __gpCollection(p,info) {
  if(info.of==="GreasePencil") {
    __method(p,"remove",function(g, options){const unlink=typeof options==="object"?options.do_unlink!==false:options!==false; __host.remove(this.__h,__unwrap(g),unlink);});
    return;
  }
  if(info.of!=="Material") return;
  __method(p,"create_gpencil_data",function(m){__gp("material_init",m);});
  __method(p,"remove_gpencil_data",function(m){__gp("material_remove",m);});
}
