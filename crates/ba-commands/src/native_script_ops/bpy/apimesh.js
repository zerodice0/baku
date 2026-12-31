/* Computed geometry, object, rig and animation RNA. */
function __apiMeshCall(h, op, ...args) { return typeof h === "function" ? h(op,...args) : __host.apimesh(h, op, ...args); }
function __apiArray(get, make) {
  const base = {};
  __member(base, "length", () => get().length);
  __method(base, "foreach_get", (attr, out) => {
    let at = 0;
    for (const [i, row] of get().entries()) {
      const v = __unwrap(make(row, i)[attr]);
      if (v === undefined) throw __err(TypeError, "unknown collection property " + attr, "RNA_TYPE");
      if (Array.isArray(v)) for (const n of v.flat()) { if (at >= out.length) throw new RangeError("collection buffer is too small"); out[at++] = n; }
      else { if (at >= out.length) throw new RangeError("collection buffer is too small"); out[at++] = v; }
    }
    if (at !== out.length) throw new RangeError("collection buffer length does not match");
  });
  const rows = get();
  return __indexed_view(base, () => rows.length, i => make(rows[i], i));
}
function __apiVector(value) { return __Vector(value); }
function __apiMatrixRows(m) {
  if (m === undefined || m === null) return m;
  if (typeof m.toArray === "function") return m.toArray();
  if (typeof m.toFlat === "function") {
    const a = m.toFlat(), n = Math.sqrt(a.length);
    return Array.from({length:n}, (_, i) => a.slice(i*n, (i+1)*n));
  }
  return m;
}
const __apiTangents = new Map(), __apiSnapshotTangents = new WeakMap();
function __apiTangentCache(h) { return typeof h === "function" ? __apiSnapshotTangents : __apiTangents; }
const __apiMeshColumns = new Map();
function __apiMeshColumn(h,column) {
  const epoch=__apiMeshCall(h,"epoch");
  const previous=__apiMeshColumns.get(column);
  if (previous?.h===h && previous.epoch===epoch) return previous.values;
  const values=column==="CORNER"?__apiMeshCall(h,"normals","CORNER"):__apiMeshCall(h,column);
  __apiMeshColumns.set(column,{h,epoch,values});
  return values;
}
function __apiMeshMembers(p, type) {
  if (type === "Mesh") __apiAuthoredMeshMembers(p);
  else if (type === "Action" || type === "FCurve" || type === "ShapeKey" || type === "Key") __apiAnimationMembers(p, type);
  else if (type === "Curves" || type === "Spline") __apiCurveMembers(p, type);
  else if (["Curve","SurfaceCurve","TextCurve","MetaBall","Lattice"].includes(type)) __apiLegacyMembers(p,type);
  else if (type === "MotionPath") __apiMotionPathMembers(p);
  else if (type === "Object") __apiObjectMembers(p);
  else if (type === "Armature" || type === "Bone" || type === "PoseBone") __apiRigMembers(p, type);
}
function __apiLoopTriangle([loops, vertices, polygon_index, normal, split_normals, area, material_index, use_smooth, center], index) {
  return __typedValue({
    loops: __custom_vec(3, undefined, () => loops),
    vertices: __custom_vec(3, undefined, () => vertices),
    edge_keys: __apiFaceEdgeKeys(vertices), polygon_index, normal: __apiVector(normal),
    split_normals: split_normals.map(__apiVector), center: __apiVector(center),
    area, material_index, use_smooth, index,
  }, "MeshLoopTriangle");
}
function __apiAuthoredMeshMembers(p) {
  __method(p,"validate_material_indices",function () {return __host.apimeshCurve(this.__h,"validate_material_indices");});
  __method(p, "calc_loop_triangles", function () { __apiMeshCall(this.__h, "triangulate"); });
  __member(p, "loop_triangles", function () {
    return __apiArray(() => __apiMeshCall(this.__h, "triangles"), __apiLoopTriangle);
  });
  __member(p, "loop_triangle_polygons", function () { return __apiArray(() => __apiMeshCall(this.__h, "triangle_polygons"), value => __typedValue({value}, "ReadOnlyInteger")); });
  for (const [name, domain] of [["vertex_normals", "POINT"], ["polygon_normals", "FACE"], ["corner_normals", "CORNER"]]) {
    __member(p, name, function () {
      return __apiArray(() => __apiMeshCall(this.__h, "normals", domain), v =>
        __typedValue({vector: __apiVector(v)}, "MeshNormalValue"));
    });
  }
  for (const name of ["normals_domain", "has_custom_normals"]) __member(p, name, function () { return __apiMeshCall(this.__h, name); });
  __method(p, "calc_tangents", function (uvmap) {
    const h = this.__h, cache = __apiTangentCache(h);
    cache.delete(h);
    cache.set(h, __apiMeshCall(h, "tangents", uvmap?.uvmap ?? uvmap ?? ""));
  });
  __method(p, "free_tangents", function () { __apiTangentCache(this.__h).delete(this.__h); });
  for (const [name, fromVertices] of [["normals_split_custom_set", false], ["normals_split_custom_set_from_vertices", true]]) {
    __method(p, name, function (normals) {
      const sequence = normals?.normals ?? normals;
      if (typeof sequence?.[Symbol.iterator] !== "function") {
        throw __err(TypeError, name + " expects a sequence of 3D vectors", "RNA_TYPE");
      }
      __apiMeshCall(this.__h, "set_normals", Array.from(sequence, __unwrap), fromVertices);
    });
  }
  __method(p, "set_sharp_from_angle", function (angle) { __apiMeshCall(this.__h, "sharp_from_angle", angle?.angle ?? angle ?? Math.PI); });
  for (const [name, op] of [["split_faces", "split"], ["flip_normals", "flip"], ["clear_geometry", "clear"]]) {
    __method(p, name, function () { __apiMeshCall(this.__h, op); __apiTangentCache(this.__h).delete(this.__h); });
  }
  __method(p, "transform", function (matrix, shapeKeys = false) {
    if (matrix?.matrix !== undefined) { shapeKeys = matrix.shape_keys; matrix = matrix.matrix; }
    __apiMeshCall(this.__h, "transform", __apiMatrixRows(matrix), !!(shapeKeys?.shape_keys ?? shapeKeys));
  });
  __method(p, "count_selected_items", function () { return __apiMeshCall(this.__h, "selection"); });
  for (const [i, key] of ["total_vert_sel", "total_edge_sel", "total_face_sel"].entries()) __member(p, key, function () { return this.count_selected_items()[i]; });
  __method(p, "unit_test_compare", function (mesh, threshold) {
    if (mesh?.mesh !== undefined) { threshold = mesh.threshold; mesh = mesh.mesh; }
    if (!mesh || mesh.__h === undefined) throw __err(TypeError, "expected a Mesh", "RNA_TYPE");
    threshold ??=60*2**-23;
    if (typeof this.__h==="function" || typeof mesh.__h==="function") {
      const a=typeof this.__h==="function"?this.__h("snapshot"):this.__h;
      const b=typeof mesh.__h==="function"?mesh.__h("snapshot"):mesh.__h;
      return __host.apimeshSnapshot(a,"compare",b,threshold);
    }
    return __apiMeshCall(this.__h, "compare", mesh.__h, threshold);
  });
  __member(p, "edge_keys", function () { return this.edges.map(e => e.key); });
  __method(p, "calc_smooth_groups", function (bitflags, boundary) {
    if (typeof bitflags === "object") { boundary = bitflags.use_boundary_vertices_for_bitflags; bitflags = bitflags.use_bitflags; }
    return __apiMeshCall(this.__h, "smooth_groups", !!bitflags, !!boundary);
  });
  for (const [key, name, domain] of [["edge_creases", "crease_edge", "EDGE"], ["vertex_creases", "crease_vert", "POINT"], ["edge_bevel_weights", "bevel_weight_edge", "EDGE"], ["vertex_bevel_weights", "bevel_weight_vert", "POINT"], ["vertex_paint_mask", ".sculpt_mask", "POINT"]]) {
    const get = function () { const attr = this.attributes.get(name); return attr?.domain === domain && attr?.data_type === "FLOAT" ? attr : null; };
    __member(p, key, get);
    __method(p, key + "_ensure", function () { return get.call(this) ?? this.attributes.new(name, "FLOAT", domain); });
    __method(p, key + "_remove", function () { const attr = get.call(this); if (attr) this.attributes.remove(attr); });
  }
  __member(p, "skin_vertices", function () {
    const mesh = this, layer = mesh.attributes.get("skin_modifier_radius");
    if (layer?.domain !== "POINT" || layer?.data_type !== "FLOAT2") return [];
    const data = __indexed_view({}, () => mesh.vertices.length, i => {
      const skin = {};
      __member(skin, "radius", () => layer.data[i].vector, v => { layer.data[i].vector = v; });
      for (const [key, name] of [["use_root", "skin_modifier_root"], ["use_loose", "skin_modifier_loose"]]) {
        __member(skin, key, () => !!mesh.attributes.get(name)?.data[i]?.value, v => {
          const value = __adType(v, "boolean", key);
          const attr = mesh.attributes.get(name) ?? mesh.attributes.new(name, "BOOLEAN", "POINT");
          attr.data[i].value = value;
        });
      }
      return skin;
    });
    __member(data, "length", () => mesh.vertices.length);
    return __array_collection([{ name: layer.name, data }]);
  });
  for (const field of ["auto_texspace", "texspace_location", "texspace_size"]) {
    const get = h => __apiMeshCall(h, "texspace", field);
    const set = (h, v) => __apiMeshCall(h, "texspace_set", field, field === "auto_texspace" ? [+__adType(v, "boolean", field), 0, 0] : __unwrap(v));
    __member(p, field, function () {
      const h = this.__h;
      return field === "auto_texspace" ? get(h) : __custom_vec(3, "v", () => get(h), v => set(h, v));
    }, function (v) { set(this.__h, v); });
  }
}
function __apiFaceEdgeKeys(vertices) {
  return vertices.map((a, i) => {
    const b=vertices[(i+1)%vertices.length];
    return a<b?[a,b]:[b,a];
  });
}
const __apiMeshElementTypes={vertices:"MeshVertex",edges:"MeshEdge",loops:"MeshLoop",polygons:"MeshPolygon"};
function __apiMeshElement(e, type, temporary, index) {
  const bound = temporary === undefined ? undefined : { h: temporary, i: index };
  const ref = row => bound ?? __mesh_ref.get(row);
  __adRna(e,__apiMeshElementTypes[type]);
  if (type === "vertices") {
    __member(e, "groups", function () {
      const {h,i} = ref(this);
      const groups = () => __apiMeshColumn(h, "weights")[i] ?? [];
      return __indexed_view({}, () => groups().length, index => {
        const item = {};
        __adRna(item, "VertexGroupElement");
        __member(item, "group", () => groups()[index][0]);
        __member(item, "weight", () => groups()[index][1], weight => {
          if (typeof h === "function") throw __err(TypeError, "evaluated vertex group weights are read-only", "RNA_READ_ONLY");
          __apiMeshCall(h, "weight_set", i, index, __adType(weight, "number", "weight"));
        });
        return Object.preventExtensions(item);
      });
    });
    __member(e, "undeformed_co", function () { const {h,i} = ref(this); return __apiVector(__apiMeshCall(h, "undeformed", i)); });
  } else if (type === "edges") {
    __member(e, "key", function () { const [a,b] = (bound ? e : this).vertices; return a < b ? [a,b] : [b,a]; });
    __member(e, "is_loose", function () { const {h,i} = ref(this); return __apiMeshColumn(h,"loose_edges")[i]; });
  } else if (type === "polygons") {
    __member(e, "edge_keys", function () { return __apiFaceEdgeKeys((bound ? e : this).vertices); });
    __member(e, "flip", function () {
      const row = ref(this);
      return row.flip ??= () => { __apiMeshCall(row.h, "flip", row.i); __apiTangentCache(row.h).delete(row.h); };
    });
  } else if (type === "loops") {
    const tangent = row => { const {h,i} = ref(row); return __apiTangentCache(h).get(h)?.[i]; };
    __member(e, "normal", function () { const {h,i} = ref(this); return __apiVector(__apiMeshColumn(h,"CORNER")[i]); });
    __member(e, "tangent", function () { return __apiVector(tangent(this)?.slice(0,3) ?? [0,0,0]); });
    __member(e, "bitangent_sign", function () { return tangent(this)?.[3] ?? 0; });
    __member(e, "bitangent", function () { const t = tangent(this); return t ? (bound ? e : this).normal.cross(t.slice(0,3)).mul(t[3]) : __apiVector([0,0,0]); });
  }
}
function __apiAnimationMembers(p, type) {
  if (type === "Action") {
    for (const [name, manual] of [["frame_range", true], ["curve_frame_range", false]]) {
      const get = h => __host.apimeshAnim(h, "action_range", manual);
      const set = (h, v) => __host.apimeshAnim(h, "set_range", __unwrap(v));
      __member(p, name, function () {
        const h = this.__h;
        return manual ? __custom_vec(2, "v", () => get(h), v => set(h,v)) : __apiVector(get(h));
      }, manual ? function (v) { set(this.__h, v); } : undefined);
    }
    __member(p, "is_empty", function () { return __host.apimeshAnim(this.__h, "action_empty"); });
    __member(p, "is_action_legacy", function () { return this.is_empty; });
    // Blender versions all stored actions to layered actions on load.
    __member(p, "is_action_layered", () => true);
    __method(p, "deselect_keys", function () { __host.apimeshAnim(this.__h, "deselect"); });
    __method(p, "flip_with_pose", function (object) { __host.apimeshAnim(this.__h, "flip", (object?.object ?? object)?.__h); });
  } else if (type === "FCurve") {
    __method(p, "range", function () { return __apiVector(__host.apimeshAnim(this.__h, "curve_range")); });
    __member(p, "is_empty", function () { return __host.apimeshAnim(this.__h, "curve_empty"); });
    __method(p, "update_autoflags", function (data) { __host.apimeshAnim(this.__h, "autoflags", (data?.__h === undefined ? data?.data : data)?.__h); });
    __member(p, "sampled_points", function () {
      const h = this.__h;
      return __apiArray(() => __host.apimeshAnim(h, "samples"), (_, i) => {
        const point = {};
        const get = () => __host.apimeshAnim(h, "samples")[i];
        const set = v => __host.apimeshAnim(h, "set_sample", i, __unwrap(v));
        __member(point, "co", () => __custom_vec(2, "v", get, set), set);
        return point;
      });
    });
  } else if (type === "ShapeKey") {
    __member(p, "relative_key", function () { return __wrap(__host.apimeshAnim(this.__h, "relative")); }, function (k) { if (k !== null) __host.apimeshAnim(this.__h, "relative", k.__h); });
    for (const [name, domain] of [["normals_vertex_get", "POINT"], ["normals_polygon_get", "FACE"], ["normals_split_get", "CORNER"]]) {
      __method(p, name, function () { return __host.apimeshAnim(this.__h, "shape_normals", domain); });
    }
    for (const key of ["frame", "lock_shape", "select"]) {
      __member(p, key, function () { return __host.apimeshAnim(this.__h, "shape_property", key); }, key === "frame" ? undefined : function (v) { __host.apimeshAnim(this.__h, "shape_property", key, __adType(v, "boolean", key)); });
    }
  }
}
function __apiMotionPathMembers(p) {
  __member(p,"points",function () {
    const h=this.__h, view={}, length=()=>__host.apimeshCurve(h,"motion_path_len");
    __member(view,"length",length);
    return __indexed_view(view,length,i=>{
      const p={};
      __adRna(p,"MotionPathVert");
      for(const k of ["co","select"]) {
        const get=()=>__host.apimeshCurve(h,"motion_path_point",i,k);
        const set=v=>__host.apimeshCurve(h,"motion_path_point",i,k,__unwrap(v));
        __member(p,k,k==="co"?()=>__custom_vec(3,"v",get,set):get,set);
      }
      return p;
    });
  });
}
function __apiLegacyMembers(p,type) {
  __method(p,"transform",function (matrix,options) {
    __host.apimeshCurve(this.__h,"legacy_transform",__apiMatrixRows(matrix?.matrix??matrix),
      !!(matrix?.shape_keys??options?.shape_keys??options));
  });
  if (["Curve","SurfaceCurve","TextCurve"].includes(type)) {
    __method(p,"validate_material_indices",function () {
      return __host.apimeshCurve(this.__h,"validate_material_indices");
    });
  }
  if (type!=="TextCurve") return;
  __member(p,"body",function () {return __out(this.__h,"body",__host.get(this.__h,"body"));},
    function (v) {__RS.call(this,"body",v);});
  const item=(h,collection,index)=>{
    const record={};
    __adRna(record,collection==="text_boxes" ? "TextBox" : "TextCharacterFormat");
    const keys=collection==="text_boxes" ? ["x","y","width","height"] :
      ["use_bold","use_italic","use_underline","use_small_caps","material_index","kerning"];
    for(const key of keys) __member(record,key,
      ()=>__host.apimeshCurve(h,"text_format",collection,index,key),
      v=>__host.apimeshCurve(h,"text_format",collection,index,key,__unwrap(v)));
    return record;
  };
  for(const name of ["text_boxes","body_format"]) __member(p,name,function () {
    const h=this.__h;
    const view={}, length=()=>__host.apimeshCurve(h,"text_format_len",name);
    __member(view,"length",length);
    return __indexed_view(view,length,i=>item(h,name,i));
  });
  __member(p,"edit_format",function () {return item(this.__h,"edit_format",0);});
}
function __apiCurvesColors(curves) {
  const h=curves.__h, view={};
  const call=(op,...args)=>__host.apimeshCurve(h,op,...args);
  const all=()=>call("colors"), rows=()=>all().filter(row=>row[2]==="POINT");
  const item=([name,data_type,domain,index])=>{
    const value={}, length=()=>__host.cvlen(h,domain);
    const elem=i=>{
      const p={};
      for(const [key,srgb] of [["color",false],["color_srgb",true]]) {
        const read=()=>call("color",name,i,srgb);
        const write=v=>call("color",name,i,srgb,__unwrap(v));
        __member(p,key,()=>__custom_vec(4,undefined,read,write),write);
      }
      return p;
    };
    __member(value,"length",length);
    const data=__indexed_view(value,length,elem);
    return {name,domain,data_type,index,data};
  };
  __adRna(view,"AttributeGroupCurves");
  __member(view,"length",()=>rows().length);
  __member(view,"active_index",()=>call("color_active"),v=>call("color_active",v));
  __member(view,"active",()=>{
    const index=call("color_active"), row=all().find(r=>r[3]===index);
    return row ? item(row) : null;
  },v=>call("color_active",v===null?-1:(all().find(r=>r[0]===v?.name)?.[3]??-1)));
  __method(view,"domain_size",domain=>__host.cvlen(h,domain?.domain??domain));
  __method(view,"new",(...args)=>{
    const [name,type,domain]=__attr_args("color_attributes",args,["name","type","domain"]);
    const owned=call("color_new",name,type,domain);
    return item(all().find(r=>r[0]===owned));
  });
  __method(view,"remove",v=>call("color_remove",v?.attribute?.name??v?.name));
  return __indexed_view(view,()=>rows().length,i=>item(rows()[i]));
}
function __apiCurveMembers(p, type) {
  if (type === "Spline") {
    __method(p, "valid_message", function (direction) { return __host.apimeshCurve(this.__h, "valid_message", direction?.direction ?? direction); });
    return;
  }
  __member(p,"color_attributes",function () {return __apiCurvesColors(this);});
  __method(p, "add_curves", function (sizes) { __host.apimeshCurve(this.__h,"add",__unwrap(sizes?.sizes ?? sizes)); });
  __method(p, "remove_curves", function (indices) { __host.apimeshCurve(this.__h,"remove",null,__unwrap(indices?.indices ?? indices)); });
  __method(p, "resize_curves", function (sizes, indices) { __host.apimeshCurve(this.__h,"resize",__unwrap(sizes?.sizes ?? sizes),__unwrap(sizes?.indices ?? indices?.indices ?? indices)); });
  __method(p, "reorder_curves", function (indices) { __host.apimeshCurve(this.__h,"reorder",__unwrap(indices?.new_indices ?? indices)); });
  __method(p, "set_types", function (type, indices) { __host.apimeshCurve(this.__h,"set_types",type?.type ?? type,__unwrap(type?.indices ?? indices)); });
  __member(p, "curve_offset_data", function () {
    // Offsets delimit curves, so there are none without curves.
    return __apiArray(() => { const offsets = __host.apimeshCurve(this.__h,"offsets"); return offsets.length > 1 ? offsets : []; }, value => {
      const item = __typedValue({}, "IntAttributeValue");
      __member(item, "value", () => value, () => {
        throw __err(TypeError, "Curve offsets require a topology edit; use Curves.resize_curves()", "RNA_READ_ONLY");
      });
      return item;
    });
  });
  __member(p, "normals", function () { return __apiArray(() => __host.apimeshCurve(this.__h,"normals"), v =>
    __typedValue({vector: __apiVector(v)}, "FloatVectorAttributeValue")); });
  __member(p, "position_data", function () {
    const h = this.__h;
    const base = __curves_attr_view(this, "position", "POINT", 3, "vector");
    return __indexed_view(base, () => __host.cvlen(h,"POINT"), index => {
      const item = __typedValue({}, "FloatVectorAttributeValue");
      const get = () => __host.apimeshCurve(h,"point_value",index,"position");
      const set = v => __host.apimeshCurve(h,"point_value",index,"position",__unwrap(v));
      __member(item, "vector", () => __custom_vec(3,"v",get,set),set);
      return item;
    });
  });
  const points = (h, first, length) => {
    const view = {};
    __member(view, "length", length);
    return __indexed_view(view,length,i => {
      const index = first+i, pt = {index};
      for (const [name, attr, isVector] of [["position","position",true],["radius","radius",false]]) {
        const get = () => __host.apimeshCurve(h,"point_value",index,attr);
        const set = v => __host.apimeshCurve(h,"point_value",index,attr,isVector?__unwrap(v):[v]);
        __member(pt,name,isVector ? () => __custom_vec(3,"v",get,set) : () => get()[0],set);
      }
      return pt;
    });
  };
  __member(p, "points", function () { const h=this.__h; return points(h,0,() => __host.cvlen(h,"POINT")); });
  __member(p, "curves", function () {
    const h=this.__h, offsets=__host.apimeshCurve(h,"offsets"), base={};
    __member(base,"length",() => offsets.length-1);
    return __indexed_view(base,() => offsets.length-1,index => {
      const first=offsets[index], last=offsets[index+1];
      return {index,first_point_index:first,points_length:last-first,points:points(h,first,() => last-first)};
    });
  });
}

function __apiMatrixFromAxisRoll(axis, roll) {
  return __Matrix(__host.apimeshRig(null,"from_axis",__unwrap(axis?.axis ?? axis),axis?.roll ?? roll));
}
function __apiAxisRollFromMatrix(matrix, axis) {
  const [a,r]=__host.apimeshRig(null,"axis_roll",__apiMatrixRows(matrix?.matrix ?? matrix),__unwrap(matrix?.axis ?? axis?.axis ?? axis));
  return [__apiVector(a),r];
}
function __apiBoneParameters(p,type) {
  const values=["bbone_curveinx","bbone_curveinz","bbone_curveoutx","bbone_curveoutz","bbone_rollin","bbone_rollout","bbone_easein","bbone_easeout"];
  if (type!=="PoseBone") values.push("bbone_segments","head_radius","tail_radius","envelope_distance","envelope_weight","bbone_x","bbone_z","bbone_mapping_mode","bbone_handle_type_start","bbone_handle_type_end","use_endroll_as_inroll","use_scale_easing","bbone_handle_use_scale_start","bbone_handle_use_scale_end","bbone_handle_use_ease_start","bbone_handle_use_ease_end");
  for (const k of values) __member(p,k,function () {return __host.apimeshRig(this.__h,"parameter",k);},function (v) {__host.apimeshRig(this.__h,"parameter",k,__unwrap(v),type==="EditBone");});
  for (const k of ["bbone_scalein","bbone_scaleout"]) __member(p,k,function () {
    const h=this.__h;
    return __custom_vec(3,"v",()=>__host.apimeshRig(h,"parameter",k),v=>__host.apimeshRig(h,"parameter",k,__unwrap(v)));
  },function (v) {__host.apimeshRig(this.__h,"parameter",k,__unwrap(v));});
  if (type!=="PoseBone") {
    const wrap=type==="EditBone"?__wrap_eb:__wrap;
    for (const [name,start] of [["bbone_custom_handle_start",true],["bbone_custom_handle_end",false]]) {
      __member(p,name,function () {return wrap(__host.apimeshRig(this.__h,"custom_handle",start));},function (b) {__host.apimeshRig(this.__h,"custom_handle",start,b?.__h ?? null);});
    }
  }
}
function __apiBoneHierarchy(p) {
  __member(p,"basename",function () { return this.name.split(".")[0]; });
  __member(p,"center",function () { return this.head.add(this.tail).mul(.5); });
  __member(p,"parent_recursive",function () {
    const out=[];
    for(let b=this.parent;b;b=b.parent) out.push(b);
    return out;
  });
  __member(p,"children_recursive",function () {
    const out=[...this.children];
    for(let i=0;i<out.length;i++) for(const child of out[i].children) out.push(child);
    return out;
  });
  __method(p,"parent_index",function (test) {
    const name=(test?.parent_test??test).name;
    let depth=1;
    for(let b=this.parent;b;b=b.parent,depth++) if(b.name===name) return depth;
    return 0;
  });
  for(const [name,column] of [["x_axis",0],["y_axis",1],["z_axis",2]]) {
    __member(p,name,function () {
      const m=this.matrix.toFlat(), stride=m.length===9?3:4, start=stride*column;
      return __apiVector([m[start],m[start+1],m[start+2]]);
    });
  }
}

function __apiRigMembers(p,type) {
  if (type === "Armature") {
    __method(p,"transform",function (matrix) { __host.apimeshRig(this.__h,"arm_transform",__apiMatrixRows(matrix?.matrix ?? matrix)); });
    return;
  }
  const pose=type==="PoseBone", op=pose?"pose":"bone";
  __apiBoneParameters(p,type);
  __apiBoneHierarchy(p);
  const matrix = key => function () { return __Matrix(__host.apimeshRig(this.__h,op,key)); };
  const vectors=pose?["head","tail","vector"]:["head","tail","vector","head_local","tail_local"];
  for (const key of vectors) __member(p,key,function () { return __apiVector(__host.apimeshRig(this.__h,op,key)); });
  __member(p,"matrix",matrix("matrix"),pose?function (m) { __host.apimeshRig(this.__h,"pose_matrix_set",__apiMatrixRows(m)); }:undefined);
  __member(p,"parent",function () { return __wrap(__host.apimeshRig(this.__h,"bones","parent")); });
  if (pose) __member(p,"children",function () { return __host.apimeshRig(this.__h,"bones","children").map(__wrap); });
  __method(p,"evaluate_envelope",function (point) { return __host.apimeshRig(this.__h,"envelope",__unwrap(point?.point ?? point)); });
  if (!pose) {
    __member(p,"matrix_local",matrix("matrix_local"));
    __method(p,"AxisRollFromMatrix",__apiAxisRollFromMatrix);
    __method(p,"MatrixFromAxisRoll",__apiMatrixFromAxisRoll);
    __method(p,"convert_local_to_pose",function (matrix, matrix_local, options) {
      const o=matrix?.matrix !== undefined ? matrix : options;
      return __Matrix(__host.apimeshRig(this.__h,"convert",__apiMatrixRows(o?.matrix ?? matrix),__apiMatrixRows(o?.matrix_local ?? matrix_local),__apiMatrixRows(o?.parent_matrix),__apiMatrixRows(o?.parent_matrix_local),!!o?.invert));
    });
  } else {
    __member(p,"matrix_channel",matrix("matrix_channel"));
    __method(p,"convert_rotation_mode",function (mode,options) {
      __host.apimeshObject(this.__h,"rotation_mode",mode?.rotation_mode??mode,!!(mode?.bake??options?.bake??options));
    });
    __member(p,"matrix_basis",matrix("matrix_basis"),function (m) {
      __host.apimeshRig(this.__h,"pose_basis_set",__apiMatrixRows(m));
    });
    for (const key of ["length","is_in_ik_chain"]) __member(p,key,function () { return __host.apimeshRig(this.__h,op,key); });
    __member(p,"bone",function () { return __wrap(__host.apimeshRig(this.__h,"bones","bone")); });
    __method(p,"bbone_segment_matrix",function (index, opts) { return __Matrix(__host.apimeshRig(this.__h,"segment_matrix",index?.index ?? index,!!(index?.rest ?? opts?.rest ?? opts))); });
    __method(p,"bbone_segment_index",function (point) { return __host.apimeshRig(this.__h,"segment_index",__unwrap(point?.point ?? point)); });
    __method(p,"compute_bbone_handles",function (opts) {
      const [a,r,b,s]=__host.apimeshRig(this.__h,"handles",!!opts?.rest,!!opts?.ease,!!opts?.offsets);
      return [__apiVector(a),r,__apiVector(b),s];
    });
  }
}
function __apiEditBoneMembers(p) {
  __apiBoneParameters(p,"EditBone");
  __apiBoneHierarchy(p);
  __method(p,"translate",function (value) {
    const delta=__apiVector(__unwrap(value?.vec??value));
    const head=this.head.add(delta), tail=this.tail.add(delta);
    this.head=head; this.tail=tail;
  });
  __method(p,"align_orientation",function (value) {
    const other=value?.other??value;
    this.tail=this.head.add(other.vector.normalized().mul(this.length));
    this.roll=other.roll;
  });
  __member(p,"matrix",function () {return __Matrix(__host.apimeshRig(this.__h,"edit_matrix"));},function (m) {__host.apimeshRig(this.__h,"edit_matrix",__apiMatrixRows(m));});
  __member(p,"vector",function () {
    const a=this.head.toArray(),b=this.tail.toArray();return __apiVector(b.map((v,i)=>v-a[i]));
  });
  __member(p,"children",function () {return __host.apimeshRig(this.__h,"bones","children").map(__wrap_eb);});
  __method(p,"align_roll",function (axis) {__host.apimeshRig(this.__h,"edit_align",__unwrap(axis?.vector ?? axis));});
  __method(p,"transform",function (m,options) {
    const o=m?.matrix !== undefined ? m : options;
    __host.apimeshRig(this.__h,"edit_transform",__apiMatrixRows(o?.matrix ?? m),o?.scale !== false,o?.roll !== false);
  });
}
const __apiCrazyspace = new WeakMap();
function __apiSelectionSets(h) {
  const read=()=>__host.apimeshObject(h,"selection_sets");
  const write=rows=>__host.apimeshObject(h,"selection_sets",rows);
  function collection(parent) {
    const select=rows=>parent===undefined ? rows : (rows[parent].bone_ids ??= []);
    const length=()=>select(read()).length;
    const proto={};
    __member(proto,"length",length);
    const item=i=>{
      const record={};
      const access=(key,v)=>{
        const rows=read(), entry=select(rows)[i];
        if (!entry) throw __err(TypeError,"selection entry was removed","RNA_REMOVED");
        if(v===undefined) return entry[key];
        entry[key]=v;write(rows);
      };
      __member(record,"name",()=>access("name")??"",v=>access("name",__adType(v,"string","name")));
      if (parent===undefined) {
        __member(record,"is_selected",()=>!!access("is_selected"),v=>access("is_selected",__adType(v,"boolean","is_selected")));
        __member(record,"bone_ids",()=>collection(i));
      }
      return record;
    };
    __method(proto,"add",()=>{
      const rows=read(), list=select(rows), i=list.length;
      list.push(parent===undefined?{name:"",is_selected:false,bone_ids:[]}:{name:""});
      write(rows);return item(i);
    });
    __method(proto,"remove",index=>{
      const rows=read(), list=select(rows);
      if(!Number.isInteger(index)||index<0||index>=list.length)throw new RangeError("selection index out of bounds");
      list.splice(index,1);write(rows);
    });
    __method(proto,"clear",()=>{
      const rows=read(), list=select(rows);
      if (list.length) {list.length=0;write(rows);}
    });
    __method(proto,"move",(from,to)=>{
      const rows=read(), list=select(rows);
      if(![from,to].every(i=>Number.isInteger(i)&&i>=0&&i<list.length))throw new RangeError("selection index out of bounds");
      if(from!==to){list.splice(to,0,list.splice(from,1)[0]);write(rows);}
    });
    return __indexed_view(proto,length,item);
  }
  return collection();
}
function __apiObjectMembers(p) {
  __member(p,"selection_sets",function () {return __apiSelectionSets(this.__h);});
  __member(p,"active_selection_set",function () {return __host.apimeshObject(this.__h,"active_selection_set");},
    function (value) {__host.apimeshObject(this.__h,"active_selection_set",value);});
  __method(p, "shape_keys_selected", function () {
    return (this.data?.shape_keys?.key_blocks?.values() ?? []).filter(key => key.select);
  });
  const call=(ob,op,...args)=>__host.apimeshObject(ob.__h,op,...args);
  __method(p,"cache_release",function () {call(this,"cache_release");});
  __method(p,"crazyspace_eval",function () {
    if (!__apiCrazyspace.has(this)) __apiCrazyspace.set(this,call(this,"crazyspace"));
  });
  __method(p,"crazyspace_eval_clear",function () {__apiCrazyspace.delete(this);});
  for (const [name,invert] of [["crazyspace_displacement_to_original",true],["crazyspace_displacement_to_deformed",false]]) {
    __method(p,name,function (vertex_index,displacement) {
      const index=vertex_index?.vertex_index ?? vertex_index;
      const d=__apiVector(__unwrap(vertex_index?.displacement ?? displacement));
      const m=__apiCrazyspace.get(this)?.[index];
      if (m===undefined || !Number.isInteger(index)) throw new RangeError("Invalid crazyspace vertex index");
      let matrix=__Matrix(m).transposed();
      if (invert) {
        if (matrix.determinant()===0) return d;
        matrix=matrix.inverted();
      }
      return matrix.matmul(d);
    });
  }
  for (const [name,deform] of [["is_modified",false],["is_deform_modified",true]]) {
    __method(p,name,function (scene,settings) {return call(this,"modified",scene?.settings ?? settings,deform);});
  }
  __method(p,"find_armature",function () {return __wrap(call(this,"armature"));});
  __method(p,"convert_space",function (o) {
    return __Matrix(call(this,"convert_space",o?.pose_bone?.__h,__apiMatrixRows(o?.matrix ?? __Matrix.Identity(4)),o?.from_space ?? "WORLD",o?.to_space ?? "WORLD"));
  });
  __method(p,"convert_rotation_mode",function (mode,opts) {call(this,"rotation_mode",mode?.rotation_mode ?? mode,!!(mode?.bake ?? opts?.bake ?? opts));});
  __method(p,"calc_matrix_camera",function (depsgraph,opts) {
    const o=opts ?? depsgraph ?? {};
    return __Matrix(call(this,"camera_matrix",o.x ?? 1,o.y ?? 1,o.scale_x ?? 1,o.scale_y ?? 1));
  });
  __method(p,"camera_fit_coords",function (depsgraph,coordinates) {
    const co=Array.from(depsgraph?.coordinates ?? coordinates,__unwrap).flat();
    const [x,s]=call(this,"camera_fit",co);return [__apiVector(x),s];
  });
  for (const [name,key] of [["visible_get","visible"],["visible_in_viewport_get","visible"],["holdout_get","holdout"],["indirect_only_get","indirect"],["hide_get","hide"]]) {
    __method(p,name,function (o) {return call(this,"visibility",key,o?.view_layer?.__h ?? (o?.__type==="ViewLayer"?o.__h:undefined));});
  }
  __method(p,"hide_set",function (state,opts) {call(this,"visibility","hide",(state?.view_layer ?? opts?.view_layer)?.__h,!!(state?.state ?? state));});
  const fields=["add_rest_position_attribute","lock_rotation_w","lock_rotations_4d"];
  for (const name of fields) __member(p,name,function () {return call(this,"property",name);},function (v) {call(this,"property",name,__adType(v,"boolean",name));});
  for (const name of ["lock_location","lock_rotation","lock_scale"]) {
    const write=function (v) {
      const values=__unwrap(v);
      if(!Array.isArray(values)||values.length!==3)throw __err(TypeError,name+" expects three booleans","RNA_VALUE");
      call(this,"property",name,values.map(value=>__adType(value,"boolean",name)));
    };
    __member(p,name,function () {
      const ob=this;
      return __custom_vec(3,undefined,()=>call(ob,"property",name),v=>write.call(ob,v));
    },write);
  }
  for (const [name,kind] of [["delta_rotation_quaternion","q"],["rotation_axis_angle","v"]]) {
    __member(p,name,function () {
      const ob=this;return __custom_vec(4,kind,()=>call(ob,"property",name),v=>call(ob,"property",name,__unwrap(v)));
    },function (v) {call(this,"property",name,__unwrap(v));});
  }
  __method(p,"evaluated_viewer_geometry",function (modifier,groups,viewer,item=null,page={}) {
    return JSON.parse(__host.geometryviewer(this.__h, JSON.stringify({modifier,groups,viewer,item,page})));
  });
  __method(p,"evaluated_geometry",function () {
    if (!this.__eval) throw new TypeError("Expected an evaluated object");
    const geometry={name:"",mesh:null,mesh_base:null,curves:null,pointcloud:null,volume:null,grease_pencil:null};
    let refs=[], instances=null;
    __method(geometry,"instance_references",()=>refs.slice());
    __method(geometry,"instances_pointcloud",()=>instances);
    const type=this.type;
    if (type==="MESH") {
      call(this,"geometry_report");
      const raw=__host.objectmeshsnapshot(this.__h,true);
      geometry.mesh=geometry.mesh_base=raw===null?null:__meshSnapshot(raw).mesh;
    } else if (type==="CURVES"||type==="POINTCLOUD"||type==="VOLUME"||type==="GREASEPENCIL") {
      call(this,"geometry_report");
      geometry[type==="GREASEPENCIL"?"grease_pencil":type.toLowerCase()]=this.data;
    } else if (type==="CURVE"||type==="FONT"||type==="SURFACE") {
      call(this,"geometry_report");
      const curve=this.data;
      if (type==="SURFACE" || curve.extrude!==0 || curve.bevel_depth!==0 || curve.bevel_object ||
          (curve.dimensions==="2D" && curve.fill_mode!=="NONE")) {
        const raw=__host.objectmeshsnapshot(this.__h,true);
        geometry.mesh=geometry.mesh_base=raw===null?null:__meshSnapshot(raw).mesh;
      } else {
        const temp=this.to_curve({apply_modifiers:true});
        geometry.curves=__apiLegacyGeometryCurves(temp);
        this.to_curve_clear();
      }
    } else if (type==="EMPTY" && this.instance_collection) {
      refs=[this.instance_collection];
      const attributes=__array_collection([
        {name:"position",domain:"POINT",data_type:"FLOAT_VECTOR",data:[{vector:__apiVector([0,0,0])}]},
        {name:".reference_index",domain:"POINT",data_type:"INT",data:[{value:0}]},
        {name:"instance_transform",domain:"POINT",data_type:"FLOAT4X4",data:[{value:__Matrix.Identity(4)}]},
      ]);
      instances={name:"PointCloud",points:[{co:attributes[0].data[0].vector}],attributes};
    } else throw new TypeError("Expected a geometry object, not "+type);
    if (type!=="EMPTY") {
      const raw=__host.geometryset(this.__h);
      if (raw!==null) {
        const set=JSON.parse(raw.layout);
        if (set.curves) geometry.curves=__apiGeometryColumns("Curves",set.curves);
        if (set.pointcloud) {
          geometry.pointcloud=__apiGeometryColumns("PointCloud",set.pointcloud);
          geometry.pointcloud.type=set.pointcloud.type;
        }
        if (set.instances) {
          instances=__apiGeometryColumns("PointCloud",set.instances,raw);
          refs=Array.from({length:set.instances.references},()=>null);
        }
        if (set.volume) geometry.volume={grids:__array_collection(set.volume.map(([name,data_type])=>({name,data_type})))};
      }
    }
    return geometry;
  });
  __method(p,"to_curve",function (depsgraph,opts) {
    const o=opts ?? depsgraph;this.to_curve_clear();
    const curve=__wrap(call(this,"to_curve"));
    if (curve===null) return null;
    const text=this.type==="FONT"?call(this,"text_splines"):undefined;
    const controls=text===undefined&&o?.apply_modifiers?call(this,"curve_controls"):null;
    const temp=__apiTemporaryCurve(curve,this.name,text,controls);
    __meshTemporaryCurves().set(this,temp);
    return temp.curve;
  });
  __method(p,"to_curve_clear",function () {
    const curves=__meshTemporaryCurves(),temp=curves.get(this);
    if (temp!==undefined) {temp.invalidate();curves.delete(this);}
  });
}
function __apiGeometryColumns(name, component, native) {
  const item=(type,value)=>
    type==="FLOAT_VECTOR"||type==="FLOAT2"||type==="FLOAT4" ? {vector:__apiVector(value)}
    : type==="FLOAT_COLOR" ? {color:__apiVector(value)}
    : {value};
  const attributes=__array_collection(component.attributes.map(a=>({
    name:a.name,domain:a.domain,data_type:a.data_type,
    data:a.data===null
      ? __indexed_view({
          foreach_get(key,out) {
            if(key!==(a.data_type==="FLOAT_VECTOR"?"vector":"value"))
              throw __err(TypeError,"unknown collection property "+key,"RNA_TYPE");
            const width=a.data_type==="FLOAT_VECTOR"?3:a.data_type==="FLOAT4X4"?16:1;
            if(out.length!==native.count*width) throw new RangeError("collection buffer length does not match");
            const values=native.columns(a.name);
            if(ArrayBuffer.isView(out)) out.set(values);
            else for(let i=0;i<values.length;++i) out[i]=values[i];
          }
        },()=>native.count,i=>item(a.data_type,native.columns(a.name,i)))
      : __apiArray(()=>a.data,value=>item(a.data_type,value)),
  })));
  return {name,attributes};
}
function __apiLegacyGeometryCurves(curve) {
  if (curve===null || curve.splines.length===0) return null;
  const offsets=[0],positions=[],attributes={radius:[],tilt:[]};
  const splines=Array.from(curve.splines,(spline,index)=>{
    const bezier=spline.type==="BEZIER";
    const input=bezier?spline.bezier_points:spline.points;
    const start=positions.length;
    for (const point of input) {
      positions.push(__unwrap(point.co).slice(0,3));
      attributes.radius.push(point.radius);
      attributes.tilt.push(point.tilt);
    }
    offsets.push(positions.length);
    return {index,first_point_index:start,points_length:input.length};
  });
  const position_data=__apiArray(()=>positions,co=>({vector:__apiVector(co)}));
  const curve_offset_data=__apiArray(()=>offsets.length>1?offsets:[],value=>({value}));
  const attrs=__array_collection([
    {name:"position",data_type:"FLOAT_VECTOR",domain:"POINT",data:position_data},
    ...Object.entries(attributes).map(([name,arr])=>({name,data_type:"FLOAT",domain:"POINT",data:__apiArray(()=>arr,value=>({value}))})),
  ]);
  return {name:"Curves",curves:__apiArray(()=>splines,s=>s),points:__apiArray(()=>positions,(co,index)=>({index,position:__apiVector(co)})),position_data,curve_offset_data,attributes:attrs};
}

function __meshTemporaryCurves() {
  if (!__meshTemporaryCurves.map) __hidden(__meshTemporaryCurves,"map",new WeakMap());
  return __meshTemporaryCurves.map;
}
function __apiTemporaryCurve(source,objectName,text,controls) {
  let valid=true;
  const ensure=()=>{if (!valid) throw __err(ReferenceError,"temporary curve has been cleared","RNA_REMOVED");};
  const fields=["name","dimensions","resolution_u","resolution_v","render_resolution_u","render_resolution_v","bevel_resolution","bevel_depth","extrude","use_fill_caps","twist_mode","use_path","path_duration","eval_time"];
  const data=Object.fromEntries(fields.map(k=>[k,source[k]]));
  let index=0;
  const makePoint=(point,isBezier)=>{
    const out={};
    let positions;
    if (controls!==null) {
      if (isBezier) positions={handle_left:controls[index++],co:controls[index++],handle_right:controls[index++]};
      else positions={co:controls[index++].concat(point.co[3])};
    }
    for (const k of isBezier?["co","handle_left","handle_right","handle_left_type","handle_right_type","radius","tilt","weight_softbody","select_control_point","select_left_handle","select_right_handle"]:["co","radius","tilt","weight","weight_softbody","select"]) {
      let value=positions?.[k] ?? __unwrap(point[k]);
      if (Array.isArray(value)) __member(out,k,()=>{ensure();return __custom_vec(value.length,"v",()=>{ensure();return value;},v=>{ensure();value=__unwrap(v);});},v=>{ensure();value=__unwrap(v);});
      else __member(out,k,()=>{ensure();return value;},v=>{ensure();value=v;});
    }
    return out;
  };
  const pointsView=arr=>{const p={};__member(p,"length",()=>{ensure();return arr.length;});return __indexed_view(p,()=>{ensure();return arr.length;},i=>arr[i]);};
  const sourceSplines=text===undefined?source.splines:text.map(rows=>({
    type:"BEZIER",point_count_u:rows.length,point_count_v:0,resolution_u:source.resolution_u,resolution_v:0,
    use_cyclic_u:true,use_cyclic_v:false,material_index:0,
    order_u:0,order_v:0,use_smooth:false,use_endpoint_u:false,use_endpoint_v:false,use_bezier_u:false,use_bezier_v:false,
    points:[],bezier_points:rows.map(([[handle_left,co,handle_right],l,r])=>({
      co,handle_left,handle_right,handle_left_type:l?"VECTOR":r?"FREE":"ALIGNED",handle_right_type:r?"VECTOR":l?"FREE":"ALIGNED",
      radius:1,tilt:0,weight_softbody:0,select_control_point:false,select_left_handle:false,select_right_handle:false
    }))
  }));
  if (text!==undefined) data.dimensions="2D";
  const records=Array.from(sourceSplines,sourceSpline=>{
    const spline={};
    for (const k of ["type","point_count_u","point_count_v","material_index","resolution_u","resolution_v","order_u","order_v","use_smooth","use_cyclic_u","use_cyclic_v","use_endpoint_u","use_endpoint_v","use_bezier_u","use_bezier_v"]) {
      let value=sourceSpline[k];__member(spline,k,()=>{ensure();return value;},v=>{ensure();value=v;});
    }
    for (const [k,b] of [["points",false],["bezier_points",true]]) {
      const arr=Array.from(sourceSpline[k],point=>makePoint(point,b));
      const collection=pointsView(arr);
      __member(spline,k,()=>{ensure();return collection;});
    }
    return spline;
  });
  const cv={};const splines=pointsView(records);
  __member(cv,"splines",()=>{ensure();return splines;});
  for (const k of fields) __member(cv,k,()=>{ensure();return data[k] ?? (k==="name"?objectName:undefined);},v=>{ensure();data[k]=v;});
  return {curve:cv,invalidate:()=>{valid=false;}};
}

function __apiKeyframeMembers(pt, h, i) {
  __adRna(pt,"Keyframe");
  const get = () => __host.fcpoint(h, i, "co");
  const set = v => __host.fcpoint(h, i, "co_ui", __unwrap(v));
  __member(pt, "co_ui", () => __custom_vec(2, "v", get, set), set);
}
