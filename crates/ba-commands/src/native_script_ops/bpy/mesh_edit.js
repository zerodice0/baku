/* Mesh RNA members, elements and evaluated objects. */
function __meshEditMembers(p, type) {
  if (type === "Object") {
    __method(p, "evaluated_get", function (graph) {
      graph = graph?.depsgraph ?? graph ?? __C.view_layer.depsgraph;
      __adRequireGraph(graph);
      return __adEvaluated(this, graph);
    });
    __method(p, "to_mesh", function (options) {
      const opts = options || {};
      for (const k of Object.keys(opts)) if (!["preserve_all_data_layers","depsgraph"].includes(k)) {
        throw __err(TypeError, "to_mesh(): unknown argument '" + k + "'", "RNA_TYPE");
      }
      if (opts.preserve_all_data_layers && !opts.depsgraph) {
        throw __err(TypeError, "to_mesh(): preserve_all_data_layers requires a depsgraph", "RNA_TYPE");
      }
      __meshClearTemporary(this, "object.to_mesh()");
      const raw = __host.objectmeshsnapshot(this.__h, this.__eval === true);
      if (raw === null) return null;
      const temporary = __meshSnapshot(raw);
      __meshTemporaryObjects().set(this, temporary);
      return temporary.mesh;
    });
    __method(p, "to_mesh_clear", function () {
      __meshClearTemporary(this, "object.to_mesh_clear()");
    });
    __method(p, "update_from_editmode", function () { return this.mode === "EDIT"; });
  } else if (type === "Mesh") __mesh_members(p);
  else if (type === "VertexGroup") __vg_members(p);
  else if (type === "Scene") {
    __method(p, "ray_cast", function (depsgraph, origin, direction, options) {
      if (depsgraph?.depsgraph !== undefined) {
        options = depsgraph; depsgraph = options.depsgraph;
        origin = options.origin; direction = options.direction;
      }
      __adRequireGraph(depsgraph);
      const [hit, location, normal, index, object, matrix] = __host.sceneray(this.__h,
        __unwrap(origin), __unwrap(direction), __ray_options(options), __unwrap(depsgraph.view_layer));
      return [hit, __Vector(location), __Vector(normal), index, __wrap(object), __Matrix(matrix)];
    });
  }
}

function __meshEditCollection(p, info) {
  if (info.of === "Mesh") __mesh_data_install(p);
  else if (info.of === "vertex_groups") __vgs_install(p);
}

function __mesh_members(p) {
  // The last entry of the edit mesh's selection history when it is a vertex, else -1.
  __member(p, "_studio_active_vertex", function () { return __ad("active_vertex", this); });
  for (const name of ["vertices", "edges", "polygons", "loops"]) {
    __member(p, name, function () {
      const h = this.__h, collection = __elements(this, name);
      if (name === "polygons") __member(collection, "active", () => __host.meshactface(h), (i) => __host.meshactface(h, i));
      return collection;
    });
  }
  __member(p, "selection_history", function () { return __host.meshselhistory(this.__h); });
  __member(p, "active_element", function () {
    const rows = this.selection_history, row = rows[rows.length-1];
    return row ? this[["vertices","edges","polygons"][row[0]]][row[1]] : null;
  });
  // Edit Mode hides these columns from `attributes`; the bundled UV operators read them here.
  __method(p, "__uv_flags", function (name) { return Uint8Array.from(__host.uvflag(this.__h, name)); });
  __member(p, "uv_layers", function () {
    const mesh = this;
    const names = __host.uvnames(mesh.__h);
    /* An array of the maps, so it iterates, indexes and maps as one; a map is also found by its name. */
    const layers = __array_collection(names.map(function (name) {
      const coll = "uv_layers." + name;
      const p = {};
      const count = () => mesh.is_editmode ? 0 : __host.mlen(mesh.__h, "loops");
      const foreach = (attr, arr, write) => {
        if (!mesh.is_editmode) return __mesh_foreach(mesh, coll, attr, arr, write);
        if (arr.length !== 0) throw __err(TypeError, "UV loop data is empty in Edit Mode", "RNA_TYPE");
      };
      __member(p, "length", count);
      __method(p, "foreach_get", function (attr, arr) { foreach(attr, arr, false); });
      __method(p, "foreach_set", function (attr, arr) { foreach(attr, arr, true); });
      const elements = (type, view) => __indexed_view(view, count, (i) => {
        const el = __typedValue({}, type);
        const vec = () => __custom_vec(2, "v", () => __host.mget(mesh.__h, coll, "uv", i), (a) => __host.mset(mesh.__h, coll, "uv", i, a));
        __member(el, "uv", vec, function (v) { __host.mset(mesh.__h, coll, "uv", i, __unwrap(v)); });
        __member(el, "vector", vec, function (v) { __host.mset(mesh.__h, coll, "uv", i, __unwrap(v)); });
        for (const [prop, attr] of [["pin_uv",".pn."+name], ["select",".uv_select_vert"], ["select_edge",".uv_select_edge"]]) {
          __member(el, prop, () => __host.uvflag(mesh.__h, attr, i), v => __host.uvflag(mesh.__h, attr, i, !!v));
        }
        return el;
      });
      const layer = { name, data: elements("MeshUVLoop", p) };
      __identify(layer, () => mesh, "uv_layers[" + JSON.stringify(name) + "]", "MeshUVLoopLayer");
      const values = {};
      __member(values, "length", count);
      __method(values, "foreach_get", function (attr, arr) { foreach(attr, arr, false); });
      __method(values, "foreach_set", function (attr, arr) { foreach(attr, arr, true); });
      layer.uv = elements("Float2AttributeValue", values);
      const flags = {};
      // Empty until a UV is pinned.
      __member(flags, "length", () => __host.attrs(mesh.__h).some(row => row[0] === ".pn." + name) ? count() : 0);
      __member(layer, "pin", () => __indexed_view(Object.create(flags), () => flags.length, (i) => {
        const p = {};
        __member(p, "value", () => __host.uvflag(mesh.__h, ".pn."+name, i), v => __host.uvflag(mesh.__h, ".pn."+name, i, !!v));
        return p;
      }));
      __member(layer, "active", function () { const cur = __host.get(mesh.__h, "active_uv_map_attribute"); return (cur ? cur : names[0]) === name; }, function (on) { if (on) __host.set(mesh.__h, "active_uv_map_attribute", name); });
      __member(layer, "active_clone", () => __host.get(mesh.__h, "clone_uv_map_attribute") === name,
        on => { if (on) __host.set(mesh.__h, "clone_uv_map_attribute", name); });
      __method(layer, "pin_ensure", function () {
        if (!__host.attrs(mesh.__h).some(row => row[0] === ".pn." + name)) __host.attrnew(mesh.__h, ".pn." + name, "BOOLEAN", "CORNER", false);
        return this.pin;
      });
      __member(layer, "active_render", function () { const cur = __host.get(mesh.__h, "default_uv_map_attribute"); return (cur ? cur : names[0]) === name; }, function (on) { if (on) __host.set(mesh.__h, "default_uv_map_attribute", name); });
      return layer;
    }));
    const active_idx = function () { if (layers.length === 0) return -1; const cur = __host.get(mesh.__h, "active_uv_map_attribute"); const idx = cur ? names.indexOf(cur) : 0; return idx < 0 ? 0 : idx; };
    __member(layers, "active", function () { const i = active_idx(); return i < 0 ? null : layers[i]; }, function (l) { __host.set(mesh.__h, "active_uv_map_attribute", l === null ? "" : String(l.name)); });
    __member(layers, "active_index", active_idx, function (i) { const n = +i; if (Number.isInteger(n) && n >= 0 && n < names.length) __host.set(mesh.__h, "active_uv_map_attribute", names[n]); });
    for (const l of layers) { if (!(l.name in layers)) { __hidden(layers, l.name, l); } }
    __identify(layers, () => mesh, "uv_layers", "UVLoopLayers");
    __method(layers, "new", function (...args) {
      const [name, do_init] = __attr_args("uv_layers", args, ["name", "do_init"]);
      const made = __host.attrnew(mesh.__h, __attr_name("uv_layers", name, "UVMap"), "FLOAT2", "CORNER", do_init === undefined || do_init === null ? true : !!do_init);
      return mesh.uv_layers.get(made);
    });
    __method(layers, "remove", function (layer) {
      let name;
      if (typeof layer === "string") {
        name = layer;
      } else if (layer !== null && typeof layer === "object" && typeof layer.name === "string") {
        name = layer.name;
      } else {
        throw __err(TypeError, "Mesh.uv_layers.remove(layer): expected a MeshUVLoopLayer or layer name", "RNA_TYPE");
      }
      __host.attrrem(mesh.__h, name);
    });
    return layers;
  });
  for (const mode of ["clone", "stencil"]) {
    const field=mode+"_uv_map_attribute", key="uv_layer_"+mode;
    __member(p,key,function () {
      const name=__host.get(this.__h,field);
      return name ? this.uv_layers.get(name) ?? null : null;
    },function (layer) {
      if (layer !== null && typeof layer?.name !== "string") throw new TypeError("expected a UV layer or null");
      __host.set(this.__h,field,layer?.name ?? "");
    });
    __member(p,key+"_index",function () {
      return Math.max(0,__host.uvnames(this.__h).indexOf(__host.get(this.__h,field)));
    },function (index) {
      if (!Number.isSafeInteger(index)) throw new TypeError("UV layer index must be an integer");
      const names=__host.uvnames(this.__h);
      __host.set(this.__h,field,names[Math.max(0,Math.min(names.length-1,index))] ?? "");
    });
  }
  __member(p, "attributes", function () {
    const mesh = this;
    const list = __attribute_list(mesh, "attributes", () => true, function (...args) {
      const [name, type, domain] = __attr_args("attributes", args, ["name", "type", "domain"]);
      return __host.attrnew(mesh.__h, __attr_name("attributes", name, undefined), __attr_choice("attributes", "type", type, __attributeTypes), __attr_choice("attributes", "domain", domain, ["POINT", "EDGE", "FACE", "CORNER"]), false);
    });
    __member(list, "active_index", () => __host.get(mesh.__h, "attributes_active_index"),
      index => __host.set(mesh.__h, "attributes_active_index", index));
    __member(list, "active", () => list.get(list.active_index) ?? null,
      a => { list.active_index = a == null ? -1 : list.findIndex(v => v.name === a.name); });
    __identify(list, () => mesh, "attributes", "AttributeGroupMesh");
    return list;
  });
  __member(p, "color_attributes", function () {
    const mesh = this;
    const list = __color_list(mesh, "color_attributes", __is_color, function (...args) {
      const [name, type, domain] = __attr_args("color_attributes", args, ["name", "type", "domain"]);
      return __host.attrnew(mesh.__h, __attr_name("color_attributes", name, undefined), __attr_choice("color_attributes", "type", type, __COLOR_TYPES), __attr_choice("color_attributes", "domain", domain, __COLOR_DOMAINS), false);
    });
    __identify(list, () => mesh, "color_attributes", "AttributeGroupMesh");
    return list;
  });
  /* The byte colours on face corners, by their old name. */
  __member(p, "vertex_colors", function () {
    const mesh = this;
    return __color_list(mesh, "vertex_colors", (row) => row[2] === "BYTE_COLOR" && row[1] === "CORNER", function (...args) {
      const [name] = __attr_args("vertex_colors", args, ["name", "do_init"]);
      return __host.attrnew(mesh.__h, __attr_name("vertex_colors", name, "Col"), "BYTE_COLOR", "CORNER", false);
    });
  });
  __method(p, "from_pydata", function (vertices, edges, faces, shade_flat = true) {
    const verts = vertices === undefined || vertices === null ? [] : vertices;
    const edge_list = edges === undefined || edges === null ? [] : edges;
    const face_list = faces === undefined || faces === null ? [] : faces;
    if (__host.pyrows(this.__h, verts, edge_list, face_list, shade_flat, __unwrap, v => +v)) return;
    const co = new Float32Array(verts.length * 3);
    for (let i = 0; i < verts.length; i++) { const v = __unwrap(verts[i]); if (!v || v.length !== 3) { throw __pydata("vertices[" + i + "] must be [x, y, z]"); } co[i * 3] = v[0]; co[i * 3 + 1] = v[1]; co[i * 3 + 2] = v[2]; }
    const pairs = new Int32Array(edge_list.length * 2);
    for (let i = 0; i < edge_list.length; i++) { const e = edge_list[i]; if (!e || e.length !== 2) { throw __pydata("edges[" + i + "] must be [v0, v1]"); } pairs[i * 2] = e[0]; pairs[i * 2 + 1] = e[1]; }
    const sizes = new Int32Array(face_list.length); let total = 0;
    for (let i = 0; i < face_list.length; i++) { const f = face_list[i]; if (!f || f.length < 3) { throw __pydata("faces[" + i + "] needs at least three vertices"); } sizes[i] = f.length; total += f.length; }
    const corners = new Int32Array(total); let at = 0;
    for (let i = 0; i < face_list.length; i++) { const f = face_list[i]; for (let j = 0; j < f.length; j++) { corners[at++] = f[j]; } }
    __host.pydata(this.__h, co, corners, sizes, pairs, shade_flat);
  });
  __method(p, "update", function () {});
  __method(p, "validate", function () { return false; });
  __method(p, "shade_flat", function () { __host.mshade(this.__h,false); });
  __method(p, "shade_smooth", function () { __host.mshade(this.__h,true); });
}

function __mesh_data_install(meshes) {
  __method(meshes, "new_from_object", function (object, preserve, depsgraph) {
    let target = object, keep = false, dep = depsgraph;
    if (target !== null && typeof target === "object" && target.__h === undefined) {
      const opts = target;
      if (opts.object === undefined || opts.object === null || opts.object.__h === undefined) {
        throw __err(TypeError, "D.meshes.new_from_object(object, ...): expected an Object", "RNA_TYPE");
      }
      for (const key of Object.keys(opts)) {
        if (!["object", "preserve_all_data_layers", "depsgraph"].includes(key)) {
          throw __err(TypeError, "D.meshes.new_from_object(): unknown argument '" + key + "'", "RNA_TYPE");
        }
      }
      target = opts.object;
      if (opts.preserve_all_data_layers !== undefined) keep = !!opts.preserve_all_data_layers;
      if (opts.depsgraph !== undefined) dep = opts.depsgraph;
    } else if (preserve !== undefined && preserve !== null && typeof preserve === "object" && !Array.isArray(preserve) && preserve.__h === undefined && preserve.constructor === Object) {
      const opts = preserve;
      if (opts.preserve_all_data_layers !== undefined) keep = !!opts.preserve_all_data_layers;
      if (opts.depsgraph !== undefined) dep = opts.depsgraph;
    } else {
      keep = !!preserve;
    }
    if (target === null || target === undefined || target.__h === undefined) {
      throw __err(TypeError, "D.meshes.new_from_object(object, ...): expected an Object", "RNA_TYPE");
    }
    const deps = dep !== null && typeof dep === "object" && dep.__h !== undefined ? dep.__h : undefined;
    if (keep && !dep) throw __err(TypeError, "D.meshes.new_from_object(): preserve_all_data_layers requires a depsgraph", "RNA_TYPE");
    return __wrap(__host.meshnewfromobject(target.__h, target.__eval === true, deps));
  });
}

function __vg_members(p) {
  __member(p, "index", function () { return __host.vgidx(this.__h); });
  __method(p, "add", function (index, weight, type) {
    let idx = index, w = weight, t = type;
    if (index !== null && typeof index === "object" && !Array.isArray(index) && !ArrayBuffer.isView(index)) { idx = index.index; w = index.weight; t = index.type; }
    __host.vgadd(this.__h, __unwrap(idx), w === undefined ? 1.0 : w, t === undefined ? "REPLACE" : String(t));
  });
  __method(p, "remove", function (index) {
    const idx = index !== null && typeof index === "object" && !Array.isArray(index) && !ArrayBuffer.isView(index) ? index.index : index;
    __host.vgrem(this.__h, __unwrap(idx));
  });
  __method(p, "weight", function (index) {
    const idx = index !== null && typeof index === "object" ? index.index : index;
    return __host.vgw(this.__h, idx);
  });
}

function __vgs_install(coll) {
  __member(coll, "active_index", function () { return __host.vgact(this.__h); }, function (i) { __host.vgact(this.__h, i); });
  __member(coll, "active", function () { const i = __host.vgact(this.__h); return i < 0 ? null : this.get(i); }, function (vg) { if (vg && vg.__h !== undefined) __host.vgact(this.__h, vg.index); });
}

function __meshEvaluationState() {
  return __meshEvaluationState.state ??= {frame: {}, graphs: new WeakMap(), order: 0, lastGraph: null, lastLease: null};
}
function __meshGraphLease(graph) {
  const state = __meshEvaluationState();
  if (state.lastGraph === graph) return state.lastLease;
  let lease = state.graphs.get(graph);
  if (!lease) { lease = {}; state.graphs.set(graph, lease); }
  state.lastGraph = graph;
  state.lastLease = lease;
  return lease;
}
function __meshInvalidateEvaluation(call, graph) {
  const state = __meshEvaluationState();
  const lease = graph ? state.graphs.get(graph) : state.frame;
  if (!lease) return;
  lease.removed = {call, order: state.order++};
  if (graph) {
    state.graphs.delete(graph);
    if (state.lastGraph === graph) { state.lastGraph = null; state.lastLease = null; }
  } else state.frame = {};
}

class __ObjectEvaluation {
  constructor(original, graph, lease, frame) {
    this.original = original; this.graph = graph; this.lease = lease; this.frame = frame;
  }
  get isID() { return true; }
  get isObject() { return true; }
  readData() {
    const base = this.original, graph = this.graph;
    const frame = this.frame.removed ? __meshEvaluationState().frame : this.frame;
    const lease = this.lease.removed ? __meshGraphLease(graph) : this.lease;
    if (this.evaluatedFrame === frame && this.evaluatedGraph === lease) {
      return this.evaluatedGrease ?? this.evaluated?.mesh ?? null;
    }
    // A first read of a regular Object can borrow the graph copy instead of
    // activating it. Honor JS-defined type properties and enclosing graphs.
    let needsSnapshot = false;
    if (!__adInGraph.active && this.evaluated === undefined && this.evaluatedGrease === undefined
        && !("type" in base)) {
      const counts = __host.objectmeshcounts(base.__h,graph.__layer.__h);
      if (counts) return this.countedMesh(frame,lease,counts);
      needsSnapshot = counts === false;
    }
    return __adInGraph(graph, () => {
      const type = needsSnapshot ? "MESH" : base.type;
      if (type !== "MESH" && type !== "GREASEPENCIL") return base.data;
      if (type === "GREASEPENCIL") {
        const check = () => {
          if (frame.removed || lease.removed) throw new ReferenceError("Evaluated Grease Pencil data has been removed");
        };
        this.evaluated?.release();
        this.evaluated = undefined;
        this.evaluatedGrease = __gpEvaluatedData(base, __adInGraph(undefined, () => base.data), check);
        this.evaluatedFrame = frame;
        this.evaluatedGraph = lease;
        return this.evaluatedGrease;
      }
      this.evaluated?.release();
      this.evaluatedGrease = undefined;
      const counts = needsSnapshot ? undefined : __host.objectmeshcounts(base.__h);
      if (counts) return this.countedMesh(frame,lease,counts);
      const raw = __host.objectmeshsnapshot(base.__h, true);
      const evaluated = this.evaluated = raw === null ? null : __meshSnapshot(raw, frame, lease);
      if (evaluated) {
        __member(evaluated.mesh, "original", () => __adInGraph(undefined, () => base.data));
        __member(evaluated.mesh, "is_evaluated", () => true);
        __member(evaluated.mesh, "is_runtime_data", () => true);
        __member(evaluated.mesh, "session_uid", () => 0);
        __member(evaluated.mesh, "shape_keys", () => __adInGraph(undefined, () => base.data.shape_keys));
      }
      this.evaluatedFrame = frame;
      this.evaluatedGraph = lease;
      return this.evaluated?.mesh ?? null;
    });
  }
  countedMesh(frame,lease,counts) {
    const state = this.evaluated = __meshCountedSnapshot(this.original,this.graph,frame,lease,counts);
    this.evaluatedFrame = frame;
    this.evaluatedGraph = lease;
    return state.mesh;
  }
  target() {
    if (this.eo) return this.eo;
    const base = this.original;
    const target = Object.create(Object.getPrototypeOf(base));
    __hidden(target, "__h", base.__h);
    __hidden(target, "__eval", true);
    __member(target, "original", () => base);
    __member(target, "is_evaluated", () => true);
    __member(target, "data", () => this.readData(), data => {
      base.data=data;
      this.evaluated?.release();
      this.evaluated=undefined;
      this.evaluatedGrease=undefined;
      this.evaluatedGraph=undefined;
    });
    __member(target, "dimensions", function () { return __dimensions_view(this); },
      function (value) { __set_dimensions(this, __unwrap(value), true); });
    return this.eo = __host.hi(target, __RG, __RS, __RD);
  }
}
Object.assign(__ObjectEvaluation.prototype,{
  eo:undefined, evaluated:undefined, evaluatedGrease:undefined, evaluatedFrame:undefined, evaluatedGraph:undefined,
});

function __meshTemporaryObjects() {
  /* The VM installs only functions before it initializes the bpy module. */
  if (!__meshTemporaryObjects.map) __hidden(__meshTemporaryObjects, "map", new WeakMap());
  return __meshTemporaryObjects.map;
}

function __meshClearTemporary(object, call) {
  const map = __meshTemporaryObjects(), temporary = map.get(object);
  if (temporary) { temporary.clear(call); map.delete(object); }
}

const __meshSnapshotWidths = {positions:3, normals:3, edges:2, offsets:1, corners:1, cornerEdges:1,
  materialIndices:1, sharpFaces:0, sharpEdges:0, customNormals:3, restPosition:3};
const __meshSnapshotKeys = Object.keys(__meshSnapshotWidths);
const __meshAttributeWidths = {FLOAT_VECTOR:3,FLOAT2:2,FLOAT_COLOR:4,BYTE_COLOR:4,
  INT32_2D:2,INT16_2D:2,QUATERNION:4,FLOAT4:4,FLOAT4X4:16};

let __meshCountedTemplate;
const __meshCountedCollections = ["vertices", "edges", "polygons", "loops", "loop_triangles"];
const __meshCountedViewTemplates = [];
function __snapshotLeaseError(frame, graph, type) {
  const a = frame?.removed, b = graph?.removed;
  const invalidated = a && (!b || a.order < b.order) ? a : b;
  if (!invalidated) return;
  const message = type
    ? `${invalidated.call} invalidated the evaluated mesh this ${type} belongs to; reacquire it via ob.evaluated_get(depsgraph).data or read D.meshes[...]`
    : `${invalidated.call} invalidated this evaluated mesh; reacquire it via ob.evaluated_get(depsgraph) or read D.meshes[...]`;
  return __err(ReferenceError, message, "RNA_REMOVED");
}
class __MeshCountedState {
  constructor(base, graph, frame, lease, counts) {
    this.base = base; this.graph = graph; this.frame = frame; this.lease = lease;
    this.counts = counts;
  }
  release() { this.snapshot?.release(); this.snapshot = undefined; }
  check() {
    if (this.frame.removed || this.lease.removed) {
      const error = __snapshotLeaseError(this.frame, this.lease);
      this.release();
      throw error;
    }
  }
  materialize() {
    if (!this.snapshot) {
      const raw = __adInGraph(this.graph, () => __host.objectmeshsnapshot(this.base.__h, true, this.counts[4]));
      if (raw === null) throw __err(ReferenceError, "the evaluated object has no mesh", "RNA_REMOVED");
      this.snapshot = __meshSnapshot(raw, this.frame, this.lease);
    }
    return this.snapshot.mesh;
  }
  view(index) {
    const name = __meshCountedCollections[index];
    const cached = this[name];
    if (cached) return cached;
    const template = __meshCountedViewTemplates[index] ??= __meshCountedViewTemplate(index);
    const view = __host.cloneTemplate(template,this);
    if (index < 4) this[name] = view;
    return view;
  }
}
Object.assign(__MeshCountedState.prototype,{
  snapshot:undefined, vertices:undefined, edges:undefined, polygons:undefined, loops:undefined, loop_triangles:undefined,
});
function __meshCountedViewTemplate(index) {
  const name = __meshCountedCollections[index], triangleRows = index === 4 ? new WeakMap() : undefined;
  const inner = self => {
    const state = __host.itemState(self);
    state.check();
    if (!triangleRows) return state.materialize()[name];
    let view = triangleRows.get(self);
    if (!view) { view = state.materialize()[name]; triangleRows.set(self, view); }
    return view;
  };
  const length = self => {
    const state = __host.itemState(self);
    state.check();
    if (state.snapshot || (index === 4 && state.counts[5] === undefined)) return inner(self).length;
    return index === 4 ? state.counts[5] : index === 2 ? Math.max(state.counts[2] - 1, 0) : state.counts[index];
  };
  const p = {}, bulk = new WeakMap(), iterators = new WeakMap();
  __member(p, "length", function () { return length(this); });
  __member(p, "foreach_get", function () {
    let f = bulk.get(this);
    if (!f) { f = (key, values) => inner(this).foreach_get(key, values); bulk.set(this, f); }
    return f;
  });
  __member(p, Symbol.iterator, function () {
    let f = iterators.get(this);
    if (!f) { f = () => __iter(length(this), i => inner(this)[i]); iterators.set(this, f); }
    return f;
  });
  __collection_protocol(p);
  return __host.hi(p, function (key) {
    if (key === "then" || key === "toJSON") return undefined;
    const i = __index_of(key, length(this));
    return i < 0 ? undefined : inner(this)[i];
  }, function () { throw __err(TypeError, "element collection is read-only; mutate element properties or use foreach_set", "RNA_READ_ONLY"); });
}
function __meshCountedSnapshot(base, graph, frame, lease, counts) {
  if (!__meshCountedTemplate) {
    const p = {};
    __adRna(p, "Mesh");
    function contents(self) {
      const state = __host.itemState(self);
      state.check();
      return state.materialize();
    }
    for (let i = 0; i < __meshCountedCollections.length; i++) {
      __member(p, __meshCountedCollections[i], function () {
        const state = __host.itemState(this);
        state.check();
        return state.view(i);
      });
    }
    __member(p, "original", function () { return __adInGraph(undefined, () => __host.itemState(this).base.data); });
    __member(p, "is_evaluated", () => true);
    __member(p, "is_runtime_data", () => true);
    __member(p, "session_uid", () => 0);
    __member(p, "shape_keys", function () { return __adInGraph(undefined, () => __host.itemState(this).base.data.shape_keys); });
    // Counts come without geometry. Every other mesh member belongs to the same snapshot as to_mesh().
    const template = __host.hi(p, function (key) {
      if (key === "then" || key === "toJSON" || key.startsWith("__")) return undefined;
      const mesh = contents(this), value = mesh[key];
      return typeof value === "function" ? value.bind(mesh) : value;
    }, function (key, value) {
      contents(this)[key] = value;
    });
    __meshCountedTemplate = __hidden(template, "__temporary_mesh", true);
  }
  const state = new __MeshCountedState(base, graph, frame, lease, counts);
  state.mesh = __host.cloneTemplate(__meshCountedTemplate,state);
  return state;
}

function __meshSnapshot(raw, frame, graph) {
  let columns = raw, data, freedBy;
  const rows = raw.lengths;
  const lengths = {positions:rows[0], edges:rows[1], offsets:rows[2], corners:rows[3]};
  const column = key => columns[key] === undefined
    ? (columns[key] = columns.column(key)) : columns[key];
  const unfold = (column, width) => {
    if (column === null) return null;
    if (width <= 1) return width ? Array.from(column) : Array.from(column, Boolean);
    return Array.from({length:column.length / width}, (_,i) => {
      const at = i * width;
      return width === 2 ? [column[at],column[at+1]]
        : width === 3 ? [column[at],column[at+1],column[at+2]]
        : width === 4 ? [column[at],column[at+1],column[at+2],column[at+3]]
        : Array.from(column.subarray(at,at+width));
    });
  };
  const expanded = {};
  const flat = key => expanded[key] ? undefined : column(key);
  const packed = (key,out) => {
    if (expanded[key]) return undefined;
    if (columns[key] === undefined &&
        (out instanceof Float32Array || out instanceof Int32Array || out instanceof Uint32Array) &&
        columns.column(key,out)) return out;
    return column(key);
  };
  const span = (key, start, width) => {
    const cached=columns[key];
    return cached===undefined ? columns.column(key,start,width) : cached?.subarray(start,start+width)??null;
  };
  const scalarAt = (d,key,i) => expanded[key] ? d[key][i] : span(key,i,1)[0];
  const store = (key,value) => {
    expanded[key] = true;
    delete lengths[key];
    delete columns[key];
    Object.defineProperty(data,key,{value,writable:true,enumerable:true,configurable:true});
  };
  const count = (d,key) => {
    if (key === "edges" && lengths.edges === null) lengths.edges=column("edgeCount");
    return lengths[key] ?? d[key].length;
  };
  const release = () => {
    columns?.column();
    data = columns = null;
    attrs?.clear();
  };
  const dense = () => {
    const d=live();
    for (const key of __meshSnapshotKeys) void d[key];
    return d;
  };
  const check = (type) => {
    if (freedBy) throw __err(ReferenceError,
      `${freedBy} freed this mesh from ob.to_mesh(); call ob.to_mesh() again or read D.meshes[...]`, "RNA_REMOVED");
    const error = __snapshotLeaseError(frame, graph, type);
    if (error) { release(); throw error; }
  };
  const live = (type) => {
    check(type);
    if (!data) {
      data = {name:columns.name, materials:columns.materials};
      for (const key of [...__meshSnapshotKeys,"weights","activeUV"]) Object.defineProperty(data,key,{
        enumerable:true,configurable:true,
        get(){
          const width = __meshSnapshotWidths[key];
          const value = width===undefined ? column(key) : unfold(column(key),width);
          store(key,value);
          return value;
        },
        set(value){store(key,value);}
      });
    }
    return data;
  };
  const elem = (props, writable = {}, type) => {
    const p = {};
    for (const [key, get] of Object.entries(props)) __member(p, key, () => { live(type); return get(); }, writable[key]);
    return p;
  };
  const vector = (at, width, onWrite, type, put) => {
    const get = () => at(live(type));
    const set = (value) => {
      const v = __unwrap(value);
      if (!Array.isArray(v) || v.length !== width || !v.every(Number.isFinite)) {
        throw __err(TypeError, "expected a finite vector of length " + width, "RNA_TYPE");
      }
      const d = live(type);
      const components = v.map(Math.fround);
      if (!components.every(Number.isFinite)) throw __err(RangeError, "mesh coordinate is outside float32 range", "RNA_RANGE");
      if (put) put(d,components);
      else {
        const target = at(d);
        for (let i = 0; i < width; i++) target[i] = components[i];
      }
      if (onWrite) onWrite();
    };
    return [() => __custom_vec(width, "v", get, set), set];
  };
  let pointNormals, faceNormals, epoch=0;
  const invalidateNormals=()=>{pointNormals=faceNormals=undefined;epoch++;};
  const list = (count, entry, bulk, width=1) => {
    const p = {};
    const length = () => { check(); return count(data); };
    __member(p, "length", length);
    __method(p, "foreach_get", function (attribute, out) {
      check();
      const values=bulk?.(attribute,out);
      if (values !== undefined) {
        if (values === out) return;
        if (width>1 && Array.isArray(values[0])) {
          if (out.length !== values.length*width) throw new RangeError("mesh column buffer length does not match");
          let at=0;
          for (const row of values) for (let j=0;j<width;j++) out[at++]=row[j];
        } else if (out.length === values.length && ArrayBuffer.isView(out)) out.set(values);
        else {
          for (let i=0;i<values.length;i++) {
            if (i >= out.length) throw new RangeError("mesh column buffer is too small");
            out[i]=values[i];
          }
          if (out.length !== values.length) throw new RangeError("mesh column buffer length does not match");
        }
        return;
      }
      const n = count(data);
      let at = 0;
      for (let i = 0; i < n; i++) {
        const value = entry(i)[attribute];
        if (value === undefined) throw __err(TypeError,"unsupported mesh column '" + attribute + "'","RNA_TYPE");
        if (typeof value === "object") {
          for (const v of __unwrap(value)) {
            if (at >= out.length) throw new RangeError("mesh column buffer is too small");
            out[at++] = v;
          }
        } else {
          if (at >= out.length) throw new RangeError("mesh column buffer is too small");
          out[at++] = value;
        }
      }
      if (at !== out.length) throw new RangeError("mesh column buffer length does not match");
    });
    return __indexed_view(p, length, entry);
  };
  const mesh = {};
  __hidden(mesh, "__temporary_mesh", true);
  __adRna(mesh, "Mesh");
  let attrs, attrStorage, activeAttributeIndex;
  const domainCount={POINT:d=>count(d,"positions"),EDGE:d=>count(d,"edges"),FACE:d=>Math.max(0,count(d,"offsets")-1),CORNER:d=>count(d,"corners")};
  function attr(name,type,domain,backing,values) {
    const width=__meshAttributeWidths[type]??1, bool=type==="BOOLEAN", matrix=type==="FLOAT4X4";
    const field=type.endsWith("_COLOR")?"color":
      type==="FLOAT_VECTOR"||type==="FLOAT2"||type==="FLOAT4"?"vector":"value";
    const key="attribute:"+name;
    const source=()=>{
      const value=column(key);
      if (value===null) throw __err(TypeError, "unsupported mesh attribute '"+name+"'","RNA_TYPE");
      return value;
    };
    const buffer=()=>backing?flat(backing):values===undefined?source():undefined;
    const writeBuffer=()=>{
      const d=live();
      if (backing) return d[backing];
      if (values===undefined) {
        values=unfold(source(),bool?0:width);
        delete columns[key];
      }
      return values;
    };
    const get=(i)=>{
      const columnKey=backing||key;
      if (backing ? expanded[backing] : values!==undefined) {
        const row=(backing?live()[backing]:values)[i];
        return bool?!!row:row;
      }
      const row=span(columnKey,i*width,width);
      if (row===null) throw __err(TypeError, "unsupported mesh attribute '"+name+"'","RNA_TYPE");
      if (width>1) return Array.from(row);
      return bool?!!row[0]:row[0];
    };
    const set=(i,v)=>{
      check();
      v=__unwrap(v);
      if (matrix && Array.isArray(v[0])) v=Array.from({length:16},(_,j)=>v[j%4][j>>2]);
      const raw=buffer();
      if (raw===undefined) writeBuffer()[i]=bool?!!v:v;
      else if (width>1) raw.set(v,i*width);
      else raw[i]=bool?!!v:v;
      if (backing==="positions") invalidateNormals();
    };
    let view;
    const attributeData=()=>{
      if (view) return view;
      view=list(d=>domainCount[domain](d),i=>{
        const matrix=type==="FLOAT4X4";
        const item=elem({[field]:matrix?()=>__Matrix.__owned(()=>get(i),a=>set(i,Array.from(a)),4)
          :width>1?()=>__custom_vec(width,"v",()=>get(i),v=>set(i,v)):()=>get(i)},
          {[field]:v=>set(i,matrix?__matrix_column(v):v)});
        return __typedValue(item,__rnaAttributeValue[type]);
      },(property,out)=>{
        if (property!==field) return;
        const count=domainCount[domain](data);
        const raw=buffer();
        if (raw!==undefined) {
          return (!bool || ArrayBuffer.isView(out)) && raw.length===count*width?raw:undefined;
        }
        const rows=backing?data[backing]:values;
        return rows.length===count?rows:undefined;
      },width);
      __method(view,"foreach_set",(property,input)=>__collection_column(view,property,input,true));
      return view;
    };
    const layer=__typedValue(elem({name:()=>name,data_type:()=>type,domain:()=>domain,data:attributeData,storage_type:()=>"ARRAY",
      is_internal:()=>name.startsWith("."),is_required:()=>__requiredAttributes.has(name)}),__rnaAttribute[type]);
    attrStorage.set(layer,{backing,writeBuffer,get});
    return layer;
  }
  function attributeDirectory() {
    check();
    if (!attrs) {
      attrs=new Map();
      attrStorage=new WeakMap();
      if (activeAttributeIndex===undefined) {
        const [index,rows]=column("attributeLayout");
        activeAttributeIndex=index;
        for (const row of rows) attrs.set(row[0],attr(...row));
        delete columns.attributeLayout;
      }
    }
    return attrs;
  }
  const customLayers=()=>Array.from(attributeDirectory().values()).filter(a=>!attrStorage.get(a).backing);
  const uvNames=()=>data?.uvs?.map(([name])=>name)??column("uvNames");
  function loadLayers(d) {
    if (d.uvs !== undefined) return;
    attributeDirectory();
    d.uvs=uvNames().flatMap(name=>{
      const layer=attrs.get(name);
      return layer?[[name,attrStorage.get(layer).writeBuffer()]]:[];
    });
  }
  const selectionNames = [".select_vert", ".select_edge", ".select_poly"];
  const hiddenNames = [".hide_vert", ".hide_edge", ".hide_poly"];
  const flagAt = (name,i) => {
    const attr = attributeDirectory().get(name);
    return !!attrStorage.get(attr)?.get(i);
  };
  function geometry(op,...args) {
    const d=live();
    if (op==="selection") return selectionNames.map(name=>{
      const layer=attributeDirectory().get(name);
      if (!layer) return 0;
      const get=attrStorage.get(layer).get;
      const len=domainCount[layer.domain](d);
      let n=0;
      for (let i=0;i<len;i++) n+=get(i)?1:0;
      return n;
    });
    if (op==="snapshot") {
      loadLayers(d);
      return {...dense(),attrs:customLayers()
        .filter(a=>!d.uvs.some(([n])=>a.name===n))
        .map(a=>[a.name,a.data_type,a.domain,attrStorage.get(a).writeBuffer()])};
    }
    if (op==="epoch") return epoch;
    if (op==="weights") return d.weights;
    if (op==="undeformed") return d.restPosition?.[args[0]] ?? d.positions[args[0]];
    if (op==="loose_edges") {
      const loose=d.edges.map(()=>true);
      for (const edge of d.cornerEdges) loose[edge]=false;
      return loose;
    }
    if (op==="clear") {
      d.positions=[];d.edges=[];d.corners=[];d.cornerEdges=[];d.offsets=[0];d.sharpEdges=[];d.sharpFaces=[];
      d.materialIndices=[];d.normals=[];d.uvs=[];d.customNormals=null;d.weights=[];d.restPosition=null;
      attrs?.clear();activeAttributeIndex=-1;invalidateNormals();return;
    }
    if (op==="flip") {
      loadLayers(d);
      const reversed=[d.corners,d.customNormals,...customLayers().filter(a=>a.domain==="CORNER").map(a=>attrStorage.get(a).writeBuffer())];
      for (let i=0;i+1<d.offsets.length;i++) {
        if (args[0]!==undefined && args[0]!==i) continue;
        const a=d.offsets[i],b=d.offsets[i+1];
        for (const xs of reversed) {
          if (!xs) continue;
          for (let j=a+1,k=b-1;j<k;j++,k--) [xs[j],xs[k]]=[xs[k],xs[j]];
        }
        for (let j=a,k=b-1;j<k;j++,k--) [d.cornerEdges[j],d.cornerEdges[k]]=[d.cornerEdges[k],d.cornerEdges[j]];
      }
      invalidateNormals();return;
    }
    if (op==="transform") {
      const m=__Matrix(args[0]);
      for (const p of d.positions) {
        const a=m.matmul(__Vector(p)).toArray();for (let i=0;i<3;i++)p[i]=Math.fround(a[i]);
      }
      invalidateNormals();return;
    }
    if (op==="sharp_from_angle") {
      [d.sharpEdges,d.sharpFaces]=__host.apimeshSnapshot(dense(),op,...args);
      invalidateNormals();return;
    }
    if (op==="split") {
      const result=__host.apimeshSnapshot(dense(),op);
      if (!result) return;
      const [vertices,edges,sources,corners,cornerEdges]=result;
      for (const values of [d.positions,d.restPosition,d.weights]) {
        if (!values?.length) continue;
        for (const i of vertices) values.push(values[i].slice());
      }
      for (const layer of customLayers()) {
        if (layer.domain!=="POINT" && layer.domain!=="EDGE") continue;
        const values=attrStorage.get(layer).writeBuffer();
        if (layer.domain==="POINT") {
          for (const i of vertices) values.push(Array.isArray(values[i])?values[i].slice():values[i]);
        } else if (layer.domain==="EDGE") {
          const remapped=sources.map(i=>Array.isArray(values[i])?values[i].slice():values[i]);
          values.length=remapped.length;
          for (let i=0;i<remapped.length;i++) values[i]=remapped[i];
        }
      }
      d.edges=edges;d.corners=corners;d.cornerEdges=cornerEdges;
      if (d.sharpEdges.length) d.sharpEdges=sources.map(i=>d.sharpEdges[i]);
      invalidateNormals();return;
    }
    if (op==="set_normals") {
      [d.customNormals,d.sharpEdges]=__host.apimeshSnapshot(dense(),op,...args);invalidateNormals();return;
    }
    if (op==="texspace" || op==="texspace_set") {
      if (!d.texspace) d.texspace={auto_texspace:true,texspace_location:[0,0,0],texspace_size:[1,1,1]};
      if (op==="texspace_set") {d.texspace[args[0]]=args[0]==="auto_texspace"?!!args[1][0]:args[1];return;}
      if (d.texspace.auto_texspace && args[0]!=="auto_texspace") {
        if (d.positions.length===0) return args[0]==="texspace_location"?[0,0,0]:[1,1,1];
        const min=d.positions[0].slice(),max=min.slice();
        for (const point of d.positions) for (let i=0;i<3;i++) {min[i]=Math.min(min[i],point[i]);max[i]=Math.max(max[i],point[i]);}
        return min.map((v,i)=>args[0]==="texspace_location"?(v+max[i])/2:(max[i]-v)/2||1);
      }
      return d.texspace[args[0]];
    }
    if (op==="tangents") loadLayers(d);
    return __host.apimeshSnapshot(dense(),op,...args);
  }
  __hidden(mesh,"__h",geometry);
  __apiAuthoredMeshMembers(mesh);
  __method(mesh,"copy",()=>{
    const snapshot=geometry("snapshot");
    return __adInGraph(undefined,()=>__wrap(__host.apimeshSnapshot(snapshot,"copy")));
  });
  __member(mesh,"attributes",()=>{
    const items=__array_collection(Array.from(attributeDirectory().values()));
    for (const layer of items) if (!(layer.name in items)) __hidden(items,layer.name,layer);
    __member(items,"active_index",()=>{check();return activeAttributeIndex;},i=>{check();activeAttributeIndex=i;});
    __member(items,"active",()=>{check();return activeAttributeIndex<0?null:items.get(activeAttributeIndex)??null;},
      entry=>{check();activeAttributeIndex=entry==null?-1:items.findIndex(a=>a.name===entry.name);});
    __method(items,"new",(name,type,domain)=>{
      const width=__meshAttributeWidths[type];
      const values=Array.from({length:domainCount[domain](live())},()=>width?Array(width).fill(0):type==="BOOLEAN"?false:0);
      const layer=attr(name,type,domain,"",values);attrs.set(name,layer);return layer;
    });
    __method(items,"remove",entry=>{
      check();
      const layer=attrs.get(typeof entry==="string"?entry:entry.name);
      if (layer && attrStorage.get(layer).backing) throw __err(TypeError,"cannot remove a built-in mesh attribute","RNA_READ_ONLY");
      if (layer) attrs.delete(layer.name);
    });
    return items;
  });
  __member(mesh, "name", () => live().name);
  const views = {
    vertices: () => list(d => count(d,"positions"), i => {
      const at=i*3;
      const [get, set] = vector(d => expanded.positions ? d.positions[i]
        : Array.from(span("positions",at,3)), 3, invalidateNormals, "MeshVertex", (d,values)=>{
        const target=flat("positions");
        if (target===undefined) {
          for (let j=0;j<3;j++) d.positions[i][j]=values[j];
        } else target.set(values,at);
      });
      const pt=elem({ index:()=>i, co:get,
        normal:()=>__Vector((pointNormals ??= geometry("normals","POINT"))[i] || [0,0,0]),
        select:()=>flagAt(selectionNames[0],i),hide:()=>flagAt(hiddenNames[0],i) }, {co:set}, "MeshVertex");
      __apiMeshElement(pt,"vertices",geometry,i);return pt;
    }, (attr,out)=>attr==="co"?packed("positions",out):undefined),
    edges: () => list(d => count(d,"edges"), i => {
      const edge=elem({ index:()=>i, vertices:()=>{
        const d=live();
        return __meshIndexArray(expanded.edges?d.edges[i].slice():Array.from(span("edges",2*i,2)));
      },use_edge_sharp:()=>!!scalarAt(live(),"sharpEdges",i),use_seam:()=>flagAt("uv_seam",i),
        select:()=>flagAt(selectionNames[1],i),hide:()=>flagAt(hiddenNames[1],i) }, {}, "MeshEdge");
      __apiMeshElement(edge,"edges",(...args)=>{live("MeshEdge");return geometry(...args);},i);return edge;
    }, (attr,out)=>attr==="vertices"?packed("edges",out):undefined),
    polygons: () => list(d => Math.max(count(d,"offsets") - 1,0), i => {
      const offsets=d=>expanded.offsets ? d.offsets.slice(i,i+2) : span("offsets",i,2);
      const face=elem({index:()=>i,vertices:()=>{
        const d=live(), [start,end]=offsets(d);
        const values=expanded.corners?d.corners.slice(start,end):span("corners",start,end-start);
        return __meshIndexArray(Array.from(values));
      },
        loop_start:()=>offsets(live())[0],loop_total:()=>{const [s,e]=offsets(live());return e-s;},
        normal:()=>{live("MeshPolygon");return __Vector((faceNormals ??= geometry("face_geometry_normals"))[i]);},
        material_index:()=>scalarAt(live(),"materialIndices",i) || 0,use_smooth:()=>!scalarAt(live(),"sharpFaces",i),
        select:()=>flagAt(selectionNames[2],i),hide:()=>flagAt(hiddenNames[2],i)}, {}, "MeshPolygon");
      __apiMeshElement(face,"polygons",(...args)=>{live("MeshPolygon");return geometry(...args);},i);return face;
    }, (attr,out)=>{
      if (attr==="vertices") return packed("corners",out);
      if (attr!=="loop_start" && attr!=="loop_total") return undefined;
      const offsets=flat("offsets") ?? live().offsets;
      if (attr==="loop_start") {
        return ArrayBuffer.isView(offsets) ? offsets.subarray(0,-1) : offsets.slice(0,-1);
      }
      if (out.length!==Math.max(offsets.length-1,0)) throw new RangeError("mesh column buffer length does not match");
      for (let i=0;i<out.length;i++) out[i]=offsets[i+1]-offsets[i];
      return out;
    }),
    loops: () => list(d => count(d,"corners"), i => {
      const loop=elem({index:()=>i,vertex_index:()=>scalarAt(live(),"corners",i),edge_index:()=>scalarAt(live(),"cornerEdges",i)}, {}, "MeshLoop");
      __apiMeshElement(loop,"loops",(...args)=>{live("MeshLoop");return geometry(...args);},i);return loop;
    }, (attr,out)=>attr==="vertex_index"?packed("corners",out):attr==="edge_index"?packed("cornerEdges",out):undefined),
  };
  for (const [key,makeView] of Object.entries(views)) {
    let view;
    __member(mesh,key,()=>{check();return view??=makeView();});
  }
  __method(mesh, "calc_loop_triangles", () => geometry("triangulate"));
  __member(mesh, "loop_triangles", () => {
    check();
    const get = () => geometry("triangles");
    return __apiArray(get, __apiLoopTriangle);
  });
  __member(mesh,"materials",()=>live().materials.map(h=>h===null?null:__wrap(h)));
  __member(mesh,"uv_layers",()=>{
    check();
    const layers = __array_collection(uvNames().filter(name=>!attrs||attrs.has(name)).map(name=>{
      const layer=()=>attributeDirectory().get(name).data;
      const field=property=>property==="uv"?"vector":property;
      const view=list(d=>count(d,"corners"),i=>{
        const get=()=>layer()[i].vector, set=v=>{layer()[i].vector=v;};
        return elem({uv:get,vector:get},{uv:set,vector:set});
      });
      __method(view,"foreach_get",(property,out)=>layer().foreach_get(field(property),out));
      __method(view,"foreach_set",(property,input)=>layer().foreach_set(field(property),input));
      return {name,data:view,uv:view};
    }));
    __member(layers,"active",()=>layers.get(live().activeUV)??layers[0]??null);
    return layers;
  });
  return {mesh,release,clear(call){freedBy=call;release();__apiTangentCache(geometry).delete(geometry);}};
}

function __meshIndexArray(values) {
  Object.defineProperty(values, "toArray", { value: Array.prototype.slice });
  return values;
}

let __VERTEX_COORDINATE;
function __vertexCoordinate(row) {
  if (__VERTEX_COORDINATE === undefined) {
    const p = Object.create(__vec_proto(3, "v"));
    __hidden(p, "toArray", function () { return __host.vco(this.__o, this.__k); });
    __hidden(p, "__set", function (values) { __host.mset(this.__o, "vertices", "co", this.__k, values); });
    for (const [key, index] of [[0, 0], [1, 1], [2, 2], ["x", 0], ["y", 1], ["z", 2], ["r", 0], ["g", 1], ["b", 2]]) {
      Object.defineProperty(p, key, {
        get() { return __host.vco(this.__o, this.__k, index); },
        set(value) { __host.vco(this.__o, this.__k, index, value); },
      });
    }
    __VERTEX_COORDINATE = p;
  }
  return __live_vector(row.h, row.i, __VERTEX_COORDINATE);
}

function __meshEditElement(e, name) {
  const read = (row, key) => __host.mget(row.h, name, key, row.i);
  const write = (row, key, v) => __host.mset(row.h, name, key, row.i, v);
  const elementType = { vertices: "MeshVertex", edges: "MeshEdge", loops: "MeshLoop", polygons: "MeshPolygon" }[name] ?? "Struct";
  const scalar = (key, coerce) => __member(e, key, function () {
    return read(__mesh_ref.get(this), key);
  }, coerce === undefined ? function () { throw __readOnly(elementType, key); } : function (v) { write(__mesh_ref.get(this), key, coerce(v)); });
  if (name !== "loops") for (const flag of ["select", "hide"]) scalar(flag, Boolean);
  const vector = (key, writable) => {
    const set = (row, v) => {
      if (!writable) throw __readOnly(elementType, key);
      write(row, key, v);
    };
    __member(e, key, function () {
      const row = __mesh_ref.get(this);
      return __custom_vec(3, "v", () => read(row, key), v => set(row, v));
    }, writable ? function (v) { set(__mesh_ref.get(this), __unwrap(v)); } : undefined);
  };
  if (name === "vertices") {
    __member(e, "co", function () {
      return __vertexCoordinate(__mesh_ref.get(this));
    }, function (v) { write(__mesh_ref.get(this), "co", __unwrap(v)); });
    vector("normal", false);
  } else if (name === "polygons" || name === "edges") {
    __member(e, "vertices", function () { return __meshIndexArray(read(__mesh_ref.get(this), "vertices")); });
    scalar("use_freestyle_mark", Boolean);
    if (name === "polygons") {
      scalar("material_index", v => v);
      scalar("use_smooth", Boolean);
      scalar("loop_start");
      scalar("loop_total");
      __member(e, "loop_indices", function () {
        const row = __mesh_ref.get(this), s = read(row, "loop_start"), n = read(row, "loop_total"), out = [];
        for (let k = 0; k < n; k++) out.push(s + k);
        return out;
      });
      vector("normal", false);
      vector("center", false);
      scalar("area");
    } else {
      scalar("use_seam", Boolean);
      scalar("use_edge_sharp", Boolean);
      // Compatibility aliases; Blender 5.3 stores these as named edge attributes.
      for (const prop of ["crease", "bevel_weight"]) scalar(prop, Number);
    }
  } else {
    scalar("vertex_index");
    scalar("edge_index");
  }
}
