/* bpy on the document engine: D (bpy.data), C (bpy.context), bpy.ops and bpy.path over the
 * __rna host functions. A data-block or record is one object for the run (ob === D.objects.get(ob.name));
 * its properties are read from the document at each read and written through the engine, which
 * refuses a bad write with a code (RNA_LINKED, RNA_DRIVEN, RNA_RANGE, RNA_VALUE, RNA_READ_ONLY,
 * RNA_REMOVED) before the document changes. */
import { Vector as __Vector, Matrix as __Matrix, Euler as __Euler, Quaternion as __Quaternion, Color as __Color } from "mathutils";
import { bind as __blops_bind, has as __blops_has, poll as __blops_poll, call as __blops_call, warnings as __blops_take_warnings, report_warning as __blops_report_warning } from "bl_ops";

function __err(Type, message, code) { const e = new Type(message); e.code = code; return e; }
function __readOnly(type, name) { const e = new Error('bpy_struct: attribute "' + name + '" from "' + type + '" is read-only'); e.name = "AttributeError"; e.code = "RNA_READ_ONLY"; return e; }
function __fixed(name) { return function () { throw new TypeError("cannot overwrite member '" + name + "'"); }; }
function __method(p, name, fn) { Object.defineProperty(p, name, { configurable: true, get() { return fn; }, set: __fixed(name) }); }
function __method0(p, name, fn) {
  __method(p, name, function () {
    if (arguments.length !== 0) {
      const type = this?.__rnaTypeName ?? this?.__type ?? "Struct";
      throw __err(TypeError, `${type}.${name}(): takes at most 0 arguments, got ${arguments.length}`, "RNA_TYPE");
    }
    return fn.call(this);
  });
}
function __member(p, name, get, set) { Object.defineProperty(p, name, { configurable: true, get, set: set === undefined ? __fixed(name) : set }); }
function __hidden(o, name, value) { Object.defineProperty(o, name, { value }); return o; }

/* What the engine takes for a value: a data-block as its handle, a mathutils value or a live
   vector as its numbers. */
function __unwrap(v) {
  if (v !== null && typeof v === "object") {
    if (v.__h !== undefined) return { __r: v.__h };
    if (v instanceof Set) return Array.from(v, __unwrap);
    if (typeof v.toFlat === "function") return v.toFlat();
    if (typeof v.toArray === "function") return v.toArray();
    if (ArrayBuffer.isView(v)) return Array.from(v);
  }
  return v;
}
function __idpropInvalidType(name) { throw __err(TypeError, "invalid id-property type " + name + " not supported", "RNA_TYPE"); }
function __idpropNoLength(v) {
  const type = v?.__rnaTypeName ?? v?.__rna_label ?? v?.__type ?? "object";
  throw __err(TypeError, "object of type '" + type + "' has no len()", "RNA_TYPE");
}
function __idpropCheck(v) {
  if (v === null || v === undefined) return v;
  const kind = typeof v;
  if (kind === "number" || kind === "boolean" || kind === "string") return v;
  if (kind === "function") return __idpropInvalidType("builtin_function_or_method");
  if (kind !== "object") return __idpropInvalidType(kind);
  if (v instanceof Set) return __idpropInvalidType("set");
  if (v instanceof Map) { const out = {}; for (const [k, item] of v) out[String(k)] = __idpropCheck(item); return out; }
  if (v.__temporary_mesh || v.__eval) {
    throw __err(TypeError, "an ID property cannot refer to a temporary or evaluated data-block", "RNA_TYPE");
  }
  if (v.__h !== undefined) {
    if (__AD_ID_TYPES.has(v.__type)) return v;
    if (v.__rnaTypeName !== undefined || v.__rna_label !== undefined) __idpropNoLength(v);
    return v;
  }
  if (v.__rnaTypeName !== undefined) __idpropNoLength(v);
  if (ArrayBuffer.isView(v)) return __idpropCheck(Array.from(v));
  if (typeof v.toFlat === "function") return __idpropCheck(v.toFlat());
  if (typeof v.toArray === "function") return __idpropCheck(v.toArray());
  if (Array.isArray(v)) {
    const items = v.map(__idpropCheck);
    if (items.length === 0) return items;
    let bools = true, numbers = true, strings = true, objects = true, pointers = true;
    for (const item of items) {
      if (item === null || item === undefined) { bools = numbers = strings = objects = pointers = false; }
      else if (typeof item === "boolean") { numbers = strings = objects = pointers = false; }
      else if (typeof item === "number") { bools = strings = objects = pointers = false; }
      else if (typeof item === "string") { bools = numbers = objects = pointers = false; }
      else if (item.__h === undefined) { bools = numbers = strings = pointers = false; }
      else { bools = numbers = strings = objects = false; }
    }
    if (bools || numbers || strings) return items;
    if (!(objects || pointers)) {
      throw __err(TypeError, "only floats, ints, booleans and dicts are allowed in ID property arrays", "RNA_TYPE");
    }
    return items;
  }
  const proto = Object.getPrototypeOf(v);
  if (proto !== Object.prototype && proto !== null) {
    return __idpropInvalidType((v.constructor?.name ?? "object").toLowerCase());
  }
  const out = {};
  for (const k of Object.keys(v)) out[k] = __idpropCheck(v[k]);
  return out;
}
function __idprop_set(h, key, v) {
  if (typeof v === "number" && __host.intProperty(h, key, v) !== undefined) return;
  if (v?.__temporary_mesh || v?.__eval) {
    throw __err(TypeError, "an ID property cannot refer to a temporary or evaluated data-block", "RNA_TYPE");
  }
  const checked = __idpropCheck(v);
  const target = v !== null && typeof v === "object" ? v.__h : undefined;
  if (typeof target === "number" && __host.cached(0, target) === v) {
    __host.ps(h, key, undefined, target);
  } else {
    __host.ps(h, key, checked);
  }
}
function __idprop_get(h, key) {
  const result = __host.pg(h, key);
  return result?.[0] ? __wrap(result[1]) : result?.[1];
}

/* ---- live vectors: ob.location.x = 1 writes the document ---- */
let __host, __identitySpace = 0;
function __newIdentitySpace() { return ++__identitySpace; }
const __KINDS = { location: "v", scale: "v", translation: "v", rotation: "v", relative_offset_displace: "v", constant_offset_displace: "v", delta_location: "v", delta_scale: "v", head: "v", tail: "v", instance_offset: "v", rotation_euler: "u", delta_rotation_euler: "u", rotation_quaternion: "q", view_location: "v", view_rotation: "q", color: "k", diffuse_color: "k" };
function __leaf(key) { const i = key.lastIndexOf("."); return i < 0 ? key : key.slice(i + 1); }
function __seti(self, n, value) { if (self.__set !== undefined) { const a = self.toArray(); a[n] = value; self.__set(a); return; } __host.seti(self.__o, self.__k, n, value); }
const __VB = {
  toArray() { return this.__get !== undefined ? this.__get() : __host.get(this.__o, this.__k); },
  [Symbol.iterator]() { return this.toArray()[Symbol.iterator](); },
  toJSON() { return this.toArray(); },
  toString() { return "[" + this.toArray().join(", ") + "]"; },
  slice(a, b) { return this.toArray().slice(a, b); },
  map(f) { return this.toArray().map(f); },
  forEach(f) { this.toArray().forEach(f); },
  join(s) { return this.toArray().join(s); },
  indexOf(v) { return this.toArray().indexOf(v); },
};
const __EORDERS = ["XYZ", "XZY", "YXZ", "YZX", "ZXY", "ZYX"];
const __EULER_ORDERS = new WeakMap();
function __vmath(p, len, sub) {
  const def = (name, fn) => Object.defineProperty(p, name, { configurable: true, value: fn });
  const write = function (self, v, count) { const a = []; for (let i = 0; i < count; i++) { a.push(v[i]); } if (self.__set !== undefined) { self.__set(a); return; } __host.set(self.__o, self.__k, a); };
  const M = sub === "v" ? __Vector : sub === "u" ? __Euler : sub === "q" ? __Quaternion : __Color;
  Object.defineProperty(p, "__mu", { value: M.prototype.__mu });
  def(Symbol.toPrimitive, M.prototype[Symbol.toPrimitive]);
  def("toString", function () { return (sub === "u" ? M(this.toArray(), this.order) : M(this.toArray())).toString(); });
  if (sub === "v") {
    const V = function (self) { return __Vector(self.toArray()); };
    def("copy", function () { return V(this); });
    for (const name of ["add", "sub", "mul", "div", "dot", "cross", "project", "reflect", "rotation_difference"]) { def(name, function (o) { return V(this)[name](o); }); }
    def("neg", function () { return V(this).neg(); });
    def("normalized", function () { return V(this).normalized(); });
    def("normalize", function () { write(this, V(this).normalized(), len); return this; });
    def("lerp", function (o, t) { return V(this).lerp(o, t); });
    def("slerp", function (o, t) { return V(this).slerp(o, t); });
    def("angle", function (o, fallback) { return V(this).angle(o, fallback); });
    def("to_track_quat", function (t, u) { return V(this).to_track_quat(t, u); });
    const magnitude = { configurable: true, get() { const a = this.toArray(); let s = 0; for (let i = 0; i < a.length; i++) { s += a[i] * a[i]; } return Math.fround(Math.sqrt(s)); } };
    Object.defineProperty(p, "magnitude", magnitude);
    Object.defineProperty(p, "length", magnitude);
    Object.defineProperty(p, "length_squared", { configurable: true, get() { const a = this.toArray(); let s = 0; for (let i = 0; i < a.length; i++) { s += a[i] * a[i]; } return Math.fround(s); } });
  }
  if (sub === "u") {
    const followsMode = self => self.__o !== undefined &&
      __EORDERS.includes(__host.get(self.__o, "rotation_mode"));
    Object.defineProperty(p, "order", { configurable: true, get() {
      const mode = this.__o === undefined ? undefined : __host.get(this.__o, "rotation_mode");
      if (__EORDERS.includes(mode)) {
        __EULER_ORDERS.set(this, mode);
        return mode;
      }
      return __EULER_ORDERS.get(this) ?? "XYZ";
    }, set(o) {
      if (!__EORDERS.includes(o)) throw new Error("euler.order: invalid euler order '" + o + "'");
      if (followsMode(this)) __host.set(this.__o, "rotation_mode", o);
      __EULER_ORDERS.set(this, o);
    } });
    def("copy", function () { return __Euler(this.toArray(), this.order); });
    def("to_matrix", function () { return __Euler(this.toArray(), this.order).to_matrix(); });
    def("to_quaternion", function () { return __Euler(this.toArray(), this.order).to_quaternion(); });
    def("rotate", function (o) { const e = __Euler(this.toArray(), this.order); e.rotate(o); write(this, e, 3); return this; });
    def("rotate_axis", function (a, g) { const e = __Euler(this.toArray(), this.order); e.rotate_axis(a, g); write(this, e, 3); return this; });
  }
  if (sub === "q") {
    const Q = function (self) { return __Quaternion(self.toArray()); };
    [["w", 0], ["x", 1], ["y", 2], ["z", 3]].forEach(([k, n]) => Object.defineProperty(p, k, { configurable: true, get() { return this.toArray()[n]; }, set(v) { __seti(this, n, v); } }));
    def("copy", function () { return Q(this); });
    for (const name of ["normalized", "conjugated", "inverted", "to_matrix", "to_axis_angle"]) { def(name, function () { return Q(this)[name](); }); }
    for (const name of ["mul", "matmul", "dot", "to_euler"]) { def(name, function (o) { return Q(this)[name](o); }); }
    def("normalize", function () { write(this, Q(this).normalized(), 4); return this; });
    def("slerp", function (o, t) { return Q(this).slerp(o, t); });
    Object.defineProperty(p, "magnitude", { configurable: true, get() { const a = this.toArray(); return Math.fround(Math.sqrt(a[0] * a[0] + a[1] * a[1] + a[2] * a[2] + a[3] * a[3])); } });
  }
  if (sub === "k") {
    def("copy", function () { return __Color(this.toArray()); });
    for (const c of ["h", "s", "v"]) { Object.defineProperty(p, c, { configurable: true, get() { return __Color(this.toArray())[c]; }, set(x) { const col = __Color(this.toArray()); col[c] = x; write(this, col, 3); } }); }
  }
}
const __VP = new Map();
function __vec_proto(len, sub) {
  const id = len + ":" + sub; let p = __VP.get(id); if (p !== undefined) return p;
  p = Object.create(__VB);
  for (let n = 0; n < len; n++) { Object.defineProperty(p, n, { get() { return this.toArray()[n]; }, set(v) { __seti(this, n, v); } }); }
  if (sub !== "q") { [["x", 0], ["y", 1], ["z", 2], ["w", 3], ["r", 0], ["g", 1], ["b", 2], ["a", 3]].forEach(([k, n]) => { if (n < len) Object.defineProperty(p, k, { configurable: true, get() { return this.toArray()[n]; }, set(v) { __seti(this, n, v); } }); }); }
  if (sub !== "v") { Object.defineProperty(p, "length", { value: len }); }
  if (sub !== undefined) { __vmath(p, len, sub); }
  __VP.set(id, p); return p;
}
function __live(h, key, len) {
  const leaf = __leaf(key);
  let sub = Object.hasOwn(__KINDS, leaf) ? __KINDS[leaf] : undefined;
  /* mathutils' Color is three channels: an RGBA property is a plain live array. */
  if ((sub === "k" || sub === "u") && len !== 3) sub = undefined;
  if (sub === "q" && len !== 4) sub = undefined;
  return __live_vector(h, key, __vec_proto(len, sub));
}
function __live_vector(h, key, proto) {
  const v = Object.create(proto);
  __hidden(v, "__o", h); __hidden(v, "__k", key);
  return Object.preventExtensions(v);
}
let __LOCATION;
function __location_template() {
  const p = Object.create(__vec_proto(3, "v"));
  __hidden(p, "__k", "location");
  __hidden(p, "toArray", function () { return __host.obloc(this.__o); });
  const component = [__host.locx, __host.locy, __host.locz];
  for (const [key, i] of [[0, 0], [1, 1], [2, 2], ["x", 0], ["y", 1], ["z", 2], ["r", 0], ["g", 1], ["b", 2]]) {
    Object.defineProperty(p, key, { get: component[i], set(v) { __seti(this, i, v); } });
  }
  return Object.preventExtensions(__hidden(Object.create(p), "__o", 0));
}
function __object_location(h) {
  return __host.obloc(h, -2, __LOCATION ??= __location_template());
}
function __custom_vec(len, sub, get, set) {
  const v = Object.create(__vec_proto(len, sub));
  __hidden(v, "__get", get);
  if (set !== undefined) __hidden(v, "__set", set);
  return Object.preventExtensions(v);
}
/* Records without an RNA path of their own are named by where they were read: handle ->
   [owner handle, key, is a property]. Interface code asks for this while it draws. */
let __origins = null;
function __noted(item, owner, key, member) {
  if (__origins !== null && item !== null && !__origins.has(item.__h)) __origins.set(item.__h, [owner, key, member]);
  return item;
}
function __track_origins() { return (__origins = new Map()); }
function __out(h, key, r) {
  if (r === null || r === undefined || typeof r !== "object") return r;
  if (key === "studio_animation_rows") return r.map(([record,depth,curve,...fields]) =>
    [__wrap(record.__r),depth,curve ? __wrap(curve.__r) : null,...fields]);
  if (key === "studio_graph_curves") return r.map(([curve,transform,evaluator]) =>
    [__wrap(curve.__r),transform,evaluator]);
  if (r.__r !== undefined) {
    const item=__noted(__wrap(r.__r), h, key, true);
    if (item?.__type === "FieldSettings" && (key === "collision" || key === "settings")) {
      return __sub(r.__r, "collision_settings", "FieldSettings");
    }
    return item?.__type === "CurveMapping" ? __curveMapping(r.__r) : item;
  }
  if (typeof r.__rna_subrecord === "string") return __sub(h, key, __host.info(h).t, r.__rna_subrecord);
  if (key === "outliner_rows" && Array.isArray(r)) {
    for (const row of r) for (const field of ["target", "collection", "layer", "owner"]) row[field] = __wrap(row[field]);
    return r;
  }
  if (Array.isArray(r) && r.length > 0 && (typeof r[0] === "number" || typeof r[0] === "boolean")) {
    if (r.length === 16 && /^matrix|_matrix$/.test(__leaf(key))) { return __Matrix.__owned(() => __Matrix(__host.get(h, key)).m, (a) => __host.set(h, key, Array.from(a)), 4); }
    return __live(h, key, r.length);
  }
  return r;
}

/* ---- records: a data-block, or a record it owns ---- */
const __SUBS = {
  Scene: ["render", "eevee", "view_settings", "cycles", "cycles_curves", "display_settings", "unit_settings", "cursor"],
  Image: ["colorspace_settings"], Node: ["texture_mapping"], Material: ["cycles"], Camera: ["dof"],
  ViewLayer: ["freestyle_settings"], CollectionObject: ["light_linking"], CollectionChild: ["light_linking"],
  Bone: ["color"], PoseBone: ["color"],
  ToolSettings: ["particle_edit"],
  Brush: ["brush_capabilities", "sculpt_capabilities", "image_paint_capabilities", "vertex_paint_capabilities", "weight_paint_capabilities"],
  PointCloud: ["attributes"],
};
const __CYCLES_SUBS = {
  Scene:{cycles:"CyclesRenderSettings",cycles_curves:"CyclesCurveRenderSettings"},
  Object:{cycles:"CyclesObjectSettings"}, Mesh:{cycles:"CyclesMeshSettings"},
  Curve:{cycles:"CyclesMeshSettings"}, SurfaceCurve:{cycles:"CyclesMeshSettings"},
  TextCurve:{cycles:"CyclesMeshSettings"}, MetaBall:{cycles:"CyclesMeshSettings"},
  Material:{cycles:"CyclesMaterialSettings"}, Light:{cycles:"CyclesLightSettings"},
  Camera:{cycles_custom:"CyclesCustomCameraSettings"},
  World:{cycles:"CyclesWorldSettings",cycles_visibility:"CyclesVisibilitySettings"},
  ViewLayer:{cycles:"CyclesRenderLayerSettings"},
};
const __SC = new Map(), __imageFormatScenes = new WeakMap();
function __sub(h, prefix, type, sdna) {
  let space = __SC.get(prefix);
  if (space === undefined) { space = __newIdentitySpace(); __SC.set(prefix, space); }
  const known = __host.cached(space, h); if (known !== undefined) return known;
  const sub_proto = {}, cycle = __CYCLES_SUBS[type]?.[prefix];
  __adStruct(sub_proto, false);
  __adSub(sub_proto, h, prefix, type, sdna);
  __member(sub_proto, "id_data", () => __wrap(__host.iddata(h)));
  __member(sub_proto, "__ui_sub", () => [__wrap(h), prefix]);
  if (prefix === "interface.root_panel") {
    __adRna(sub_proto, "NodeTreeInterfacePanel");
    __member(sub_proto, "parent", () => null);
  }
  if (cycle !== undefined) {
    __adRna(sub_proto, cycle);
    __method(sub_proto, "toString", () => "<" + cycle + ">");
    __method(sub_proto, "get", function (key, fallback = null) {
      return __host.acycles(h, prefix, String(key), undefined, "raw") ?? fallback;
    });
  }
  if (cycle !== undefined) __adSystemProperties(sub_proto, h, null, prefix);
  __method(sub_proto, "path_from_id", function (k) {
    // The owner may itself be a record below the data-block (tool settings, a view layer).
    const owner = __wrap(h), base = owner === __wrap(__host.iddata(h)) ? "" : owner.path_from_id() + ".";
    if (k === undefined || k === null) return base + prefix;
    const key = prefix + "." + String(k?.property ?? k);
    if (!__host.has(h, key)) throw __err(TypeError, key + " not found", "RNA_TYPE");
    return base + key;
  });
  __method(sub_proto, "is_property_set", function (k) {
    const key = String(k);
    if (cycle !== undefined) return __host.acycles(h, prefix, key, undefined, true);
    if (this.bl_rna?.properties.get(key) != null || __host.has(h, prefix + "." + key)) return true;
    throw __err(TypeError, `${this.__rnaTypeName}.is_property_set(${JSON.stringify(key)}) not found`, "RNA_TYPE");
  });
  {
    const propertyPath = (p) => { p = String(p); return p.startsWith(prefix + ".") ? p : prefix + "." + p; };
    __method(sub_proto, "keyframe_insert", function (data_path, index, frame) {
      if (data_path !== null && typeof data_path === "object") { const o = data_path; data_path = o.data_path; index = o.index; frame = o.frame; }
      if (index !== null && typeof index === "object") { frame = index.frame; index = index.index; }
      return __host.kf(h, propertyPath(data_path), index === undefined || index === null ? -1 : index, frame === undefined ? null : frame);
    });
    __method(sub_proto, "keyframe_delete", function (data_path, opts, frame) {
      if (data_path !== null && typeof data_path === "object") { const o = data_path; data_path = o.data_path; opts = o; }
      let index = -1;
      if (opts !== undefined && opts !== null && typeof opts === "object") { index = opts.index === undefined ? -1 : opts.index; frame = opts.frame; } else if (typeof opts === "number") { index = opts; }
      return __host.kfd(h, propertyPath(data_path), index, frame === undefined ? null : frame);
    });
    __method(sub_proto, "driver_add", function (data_path, index) { const r = __host.drvadd(h, propertyPath(data_path), index === undefined ? -1 : index).map(__wrap); return index === undefined || index < 0 ? (r.length === 1 ? r[0] : r) : r[0]; });
    __method(sub_proto, "driver_remove", function (data_path, index) { return __host.drvrem(h, propertyPath(data_path), index === undefined ? -1 : index); });
  }
  const o = __host.hi(sub_proto, function (k) {
    if (k === "then" || k === "toJSON") return undefined;
    if (prefix === "render" && k === "image_settings") return __sub(h, "render.image_settings", type);
    if (prefix === "render.image_settings" && k === "stereo_3d_format") return __sub(h, prefix + ".stereo_3d_format", type);
    if (prefix === "render" && k === "motion_blur_shutter_curve") return __curveMapping(h, "AUTO", "render.motion_blur_shutter_curve");
    if (prefix === "render" && k === "bake") return __sub(h, "render.bake", type);
    if (prefix === "hydra_storm" && (k === "final" || k === "viewport")) return __sub(h, prefix + "." + k, type, "RenderProperties");
    if (prefix === "color" && k === "custom") return __sub(h, "color.custom", type);
    if (prefix === "particle_edit" && k === "brush") return __sub(h, "particle_edit.brush", type, "ParticleBrushData");
    const path = prefix + "." + k;
    const r = __host.get(h, path);
    if (typeof r?.__rna_subrecord === "string") return __sub(h, path, type, r.__rna_subrecord);
    return r === undefined && cycle !== undefined ? __host.acycles(h, prefix, k) : __out(h, prefix + "." + k, r);
  }, function (k, v) {
    const path = prefix + "." + k;
    if (__host.has(h, path)) { __host.set(h, path, __unwrap(v)); return; }
    if (cycle !== undefined) { __host.acycles(h, prefix, k, __unwrap(v)); return; }
    throw __err(TypeError, "'" + type + "." + path + "' is not a property this engine writes", "RNA_TYPE");
  });
  if (prefix === "render.image_settings") __imageFormatScenes.set(o, h);
  return __host.cached(space, h, o);
}
const __LIGHT_SUBTYPE_PROPERTIES = {
  angle: ["SUN"],
  shape: ["AREA"], size: ["AREA"], size_y: ["AREA"], spread: ["AREA"],
  spot_size: ["SPOT"], spot_blend: ["SPOT"], show_cone: ["SPOT"], use_square: ["SPOT"],
  use_soft_falloff: ["POINT", "SPOT"],
};
function __light_supports(h, key) {
  const subtypes = Object.hasOwn(__LIGHT_SUBTYPE_PROPERTIES, key) ? __LIGHT_SUBTYPE_PROPERTIES[key] : undefined;
  return subtypes === undefined || subtypes.includes(__host.get(h, "type"));
}
const __RG = function (k, computed) {
  if (k === "then" || k === "toJSON" || (!computed && (k === "__eval" || k === "__temporary_mesh"))) {
    return undefined;
  }
  const type = this.__type;
  if (__AD_ID_WRITABLE_FLAGS.has(k) && __AD_ID_TYPES.has(type)) {
    return computed ? __idprop_get(this.__h, k) : __ad("idflags", this, k);
  }
  if (computed && __AD_ID_TYPES.has(type)) {
    const value = __host.intProperty(this.__h, k);
    if (value !== undefined) return value;
  }
  if (type === "Scene" && k === "hydra_storm") {
    return __host.has(this.__h, "hydra_storm.final.max_lights") ? __sub(this.__h, k, type, "SceneProperties") : undefined;
  }
  if (type === "Object") {
    if (k === "type") return __host.obtype(this.__h);
    if (k === "location") return __object_location(this.__h);
    if (k === "data") return __wrap(__host.obdata(this.__h));
    if (k === "empty_display_size") {
      const value = __host.plainFloat(this.__h, k);
      if (value !== undefined) return value;
    }
  } else if (type === "Mesh" && k === "name") {
    return __host.obname(this.__h);
  } else if (type === "Light" && !__light_supports(this.__h, k)) {
    return undefined;
  }
  const subs = this.__subs, cycles = __CYCLES_SUBS[type];
  if (subs?.includes(k) || (cycles !== undefined && Object.hasOwn(cycles, k))) return __sub(this.__h, k, type);
  if ((k === "studio_animation_expand" || k === "studio_animation_shift") && type === "Area") {
    return (...args) => __host.apidata(k,this.__h,...args);
  }
  if (k === "studio_clip_pixels" && type === "SpaceClipEditor") {
    return (frame,width,height) => __host.apidata(k,this.__h,frame,width,height);
  }
  const r = __host.get(this.__h, k);
  if (r !== undefined) return __out(this.__h, k, r);
  return __idprop_get(this.__h, k);
};
/* ID subscriptions write custom properties even if RNA knows the same name. */
function __one_edit(a, b) {
  if (Math.abs(a.length - b.length) > 1) return false;
  if (a.length > b.length) return __one_edit(b, a);
  let i = 0;
  while (i < a.length && a[i] === b[i]) i++;
  if (a.length < b.length) return a.slice(i) === b.slice(i + 1);
  return i < a.length && (a.slice(i + 1) === b.slice(i + 1) ||
    (a[i] === b[i+1] && a[i+1] === b[i] && a.slice(i + 2) === b.slice(i + 2)));
}
const __RS = function (k, v, computed) {
  if (computed && __AD_ID_TYPES.has(this.__type)) {
    if (this.__eval) throw __err(TypeError, "an evaluated data-block is read-only", "RNA_READ_ONLY");
    __idprop_set(this.__h, k, v);
    return;
  }
  if (__AD_ID_WRITABLE_FLAGS.has(k) && __AD_ID_TYPES.has(this.__type)) {
    __ad("idflags", this, k, __adType(v, "boolean", k));
    return;
  }
  if (computed && this.__type.endsWith("Modifier") && this.type === "NODES") {
    throw __err(TypeError, "Nodes modifiers do not support custom properties. To set an interface input, use mod.properties.inputs[id].value.", "RNA_TYPE");
  }
  if (this.__type === "Object" && k === "empty_display_size" && typeof v === "number"
      && __host.plainFloat(this.__h, k, v) !== undefined) return;
  if ((this.__type !== "Light" || __light_supports(this.__h, k)) && __host.has(this.__h, k)) {
    if (k === "matrix_parent_inverse" || (k === "inverse_matrix" && this.__type === "ChildOfConstraint")) {
      __host.set(this.__h, k, __rnaMatrixRows(v));
    } else {
      __host.set(this.__h, k, __unwrap(v));
    }
    return;
  }
  if (computed) {
    if (this.__eval) throw __err(TypeError, "an evaluated data-block is read-only", "RNA_READ_ONLY");
    __idprop_set(this.__h, k, v);
    return;
  }
  const type = k.length > 2 ? this.__rnaTypeName : undefined;
  const close = type === undefined ? null : __host.apidatameta("property_names", type).filter(p => __one_edit(k, p));
  if (close?.length === 1) {
    throw __err(TypeError, "'" + this.__type + "' object has no attribute '" + k +
      "' (did you mean '" + close[0] + "'? A new name this close to a property name is refused: it would silently become an ID property)", "RNA_TYPE");
  }
  throw __err(TypeError, "'" + this.__type + "' object has no property '" + k + "' this engine writes; ob['" + k + "'] = value sets a custom property", "RNA_TYPE");
};
const __RD = function (k) { if (__host.pg(this.__h, k) === undefined) { throw __err(Error, "KeyError: '" + k + "'", "RNA_TYPE"); } __host.pdel(this.__h, k); return true; };
const __SB = {};
/* Read inside the property hook: a missing one would be the hook's own key. */
__hidden(__SB, "__subs", undefined);
__hidden(__SB, "__type", "Struct");
__adStruct(__SB);
__method(__SB, "get", function (k, d) { const v = __idprop_get(this.__h, String(k)); return v === undefined ? (d === undefined ? null : d) : v; });
__method(__SB, "keys", function () { return __host.pk(this.__h); });
__method(__SB, "values", function () { return this.keys().map((k) => __idprop_get(this.__h, k)); });
__method(__SB, "items", function () { return this.keys().map((k) => [k, __idprop_get(this.__h, k)]); });
__method(__SB, "pop", function (k, d) { const v = __idprop_get(this.__h, String(k)); if (v === undefined) { if (d === undefined) { throw __err(Error, "KeyError: '" + k + "'", "RNA_TYPE"); } return d; } __host.pdel(this.__h, String(k)); return v; });
__method(__SB, "keyframe_insert", function (data_path, index, frame) { if (data_path !== null && typeof data_path === "object") { const o = data_path; data_path = o.data_path; index = o.index; frame = o.frame; } if (index !== null && typeof index === "object") { frame = index.frame; index = index.index; } return __host.kf(this.__h, data_path, index === undefined || index === null ? -1 : index, frame === undefined ? null : frame); });
__method(__SB, "keyframe_delete", function (data_path, opts, frame) { if (data_path !== null && typeof data_path === "object") { const o = data_path; data_path = o.data_path; opts = o; } let index = -1; if (opts !== undefined && opts !== null && typeof opts === "object") { index = opts.index === undefined ? -1 : opts.index; frame = opts.frame; } else if (typeof opts === "number") { index = opts; } return __host.kfd(this.__h, data_path, index, frame === undefined ? null : frame); });
__method(__SB, "driver_add", function (data_path, index) { const r = __host.drvadd(this.__h, data_path, index === undefined ? -1 : index).map(__wrap); return index === undefined || index < 0 ? (r.length === 1 ? r[0] : r) : r[0]; });
__method(__SB, "driver_remove", function (data_path, index) { return __host.drvrem(this.__h, data_path, index === undefined ? -1 : index); });
__method(__SB, "animation_data_create", function () { return __wrap(__host.adtmake(this.__h)); });
__method(__SB, "is_property_overridable_library", function (name) { return __host.librecord("is_property_overridable_library", __unwrap(this), name); });
__method(__SB, "property_overridable_library_set", function (name, value) { return __host.librecord("property_overridable_library_set", __unwrap(this), name, value); });
__method(__SB, "id_properties_ui", function (k) {
  const self = this, key = String(k);
  if (__host.pg(self.__h, key) === undefined) { throw __err(Error, "KeyError: '" + key + "'", "RNA_TYPE"); }
  return {
    update(opts) {
      if (opts === undefined || opts === null || typeof opts !== "object" || Array.isArray(opts)) {
        throw __err(TypeError, "id_properties_ui.update(): expected an object of options", "RNA_TYPE");
      }
      __host.idpui(self.__h, key, JSON.stringify(opts));
    },
    as_dict() { return __host.idpui(self.__h, key); },
    clear() { __host.idpui(self.__h, key, null); },
  };
});
__method0(__SB, "copy", function () { return __wrap(__host.copyid(this.__h)); });
__method(__SB, "toString", function () { return "<" + (this.__rna_label ?? this.__type) + ">"; });
__member(__SB, "id_data", function () { return __wrap(__host.iddata(this.__h)); });
__member(__SB, "session_uid", function () { return __host.uid(this.__h); });
const __ID_TYPES = { Object: "OBJECT", Mesh: "MESH", Material: "MATERIAL", Scene: "SCENE", Collection: "COLLECTION", Camera: "CAMERA", Light: "LIGHT", Armature: "ARMATURE", Action: "ACTION", World: "WORLD", Image: "IMAGE", Text: "TEXT", VectorFont: "FONT", Volume: "VOLUME", Curves: "CURVES", Key: "KEY", Library: "LIBRARY", NodeTree: "NODETREE", ShaderNodeTree: "NODETREE" };
__member(__SB, "id_type", function () { return __ID_TYPES[this.__type]; });
__member(__SB, "is_editable", function () { const library = this.library; return library === null || library === undefined; });
__method(__SB, "asset_mark", function () { __host.assetmark(this.__h); });
__method(__SB, "asset_clear", function () { __host.assetclear(this.__h); });

/* A mesh's element collections: their length, per-element views, and whole columns by foreach_get/foreach_set. */
const __RAW = ["Float32Array", "Int32Array", "Uint32Array", "Uint8Array", "Uint8ClampedArray"];
function __column(name, arr) { const n = arr && arr.constructor ? arr.constructor.name : ""; if (!__RAW.includes(n)) { throw new TypeError(name + " takes a Float32Array, Int32Array, Uint32Array or Uint8Array, got " + (n || typeof arr)); } return n; }
function __float_foreach(arr, write, call) {
  if (arr instanceof Float32Array) { call(arr); return; }
  if (!Array.isArray(arr)) throw new TypeError("foreach_" + (write ? "set" : "get") + " takes an Array or Float32Array");
  const data = new Float32Array(arr.length);
  if (write) for (let i = 0; i < arr.length; ++i) {
    if (!Number.isFinite(arr[i])) throw __err(TypeError, "foreach_set expects finite numbers", "RNA_VALUE");
    data[i] = arr[i];
  }
  call(data);
  if (!write) for (let i = 0; i < data.length; ++i) arr[i] = data[i];
}
function __index_of(k, len) { const n = +k; if (!Number.isInteger(n) || String(n) !== String(k)) return -1; const idx = n < 0 ? len + n : n; return idx >= 0 && idx < len ? idx : -1; }
function __iter(len, item) {
  let i = 0;
  return { [Symbol.iterator]() { return this; }, next() {
    return i < len ? { value: item(i++), done: false } : { value: undefined, done: true };
  } };
}
function __collection_keys() {
  const out = [];
  for (const item of this) {
    const name = item?.name;
    if (typeof name === "string") out.push(name);
  }
  return out;
}
function __collection_protocol(p) {
  const add = (name, f) => { if (!(name in p)) __method(p, name, f); };
  add("get", function (k, d = null) {
    const i = typeof k === "number" ? __index_of(k, this.length) : this.find(String(k));
    return i < 0 ? d : this[i];
  });
  add("at", function (i) { return this.get(i); });
  add("values", function () { return Array.from(this); });
  add("keys", __collection_keys);
  add("items", function () { return Array.from(this, (item, i) => [item?.name ?? i, item]); });
  add("slice", function (start, end) {
    const len = this.length;
    const bound = (n) => { n = Math.trunc(Number(n)) || 0; return n < 0 ? Math.max(0, len + n) : Math.min(len, n); };
    const result = [];
    const stop = end === undefined ? len : bound(end);
    for (let i = bound(start); i < stop; i++) result.push(this[i]);
    return result;
  });
  add("find", function (key) {
    let i = 0;
    for (const item of this) {
      if (typeof key === "function" ? key(item, i, this) : item?.name === key) return typeof key === "function" ? item : i;
      i++;
    }
    return typeof key === "function" ? undefined : -1;
  });
  add("map", function (callback) { return this.values().map(callback); });
  add("filter", function (callback) { return this.values().filter(callback); });
  add("forEach", function (callback) { this.values().forEach(callback); });
  add("foreach_get", function (attr, buffer) { __collection_column(this, attr, buffer, false); });
  add("foreach_set", function (attr, buffer) { __collection_column(this, attr, buffer, true); });
}
function __array_collection(items) {
  __method(items, "keys", function () { return Array.from(this, (o) => o?.name).filter((k) => typeof k === "string"); });
  __method(items, "values", function () { return this.slice(); });
  __method(items, "find", function (k) { return typeof k === "function" ? Array.prototype.find.call(this, k) : this.findIndex((o) => o?.name === k); });
  __collection_protocol(items);
  return items;
}
function __collection_column(collection, attr, buffer, write) {
  if (!Array.isArray(buffer) && (!ArrayBuffer.isView(buffer) || typeof buffer.length !== "number")) {
    throw __err(TypeError, "collection column requires an array or typed array", "RNA_TYPE");
  }
  const rows = [];
  let length = 0;
  for (const item of collection) {
    const value = __unwrap(item?.[attr]);
    const numeric = (v) => typeof v === "boolean" || typeof v === "number";
    if (!numeric(value) && (!Array.isArray(value) || !value.every(numeric))) {
      throw __err(TypeError, "unsupported collection column '" + attr + "'", "RNA_TYPE");
    }
    rows.push([item, value]);
    length += Array.isArray(value) ? value.length : 1;
  }
  if (length !== buffer.length) throw __err(RangeError, "collection column buffer must have length " + length, "RNA_RANGE");
  let offset = 0;
  const coerce = (value, input) => typeof value === "boolean" ? !!input : Number(input);
  for (const [item, value] of rows) {
    if (write) {
      const next = Array.isArray(value)
        ? value.map(v => coerce(v, buffer[offset++])) : coerce(value, buffer[offset++]);
      // A column names an RNA member, not an ID property subscription.
      if (__AD_ID_TYPES.has(item.__type)) __RS.call(item, attr, next, false);
      else item[attr] = next;
    } else if (Array.isArray(value)) {
      for (const v of value) buffer[offset++] = v;
    } else buffer[offset++] = value;
  }
}
function __indexed_view(proto, get_len, make_item, by_name) {
  if (!("length" in proto)) __member(proto, "length", get_len);
  __method(proto, Symbol.iterator, function () { return __iter(get_len(), make_item); });
  __collection_protocol(proto);
  return __host.hi(proto, function (k) {
    if (k === "then" || k === "toJSON") return undefined;
    const idx = __index_of(k, get_len());
    return idx < 0 ? by_name?.(k) : make_item(idx);
  }, function () { throw __err(TypeError, "element collection is read-only; mutate element properties or use foreach_set", "RNA_READ_ONLY"); });
}
const __MESH_ROWS = new Map();
const __mesh_ref = new WeakMap();
function __mesh_elem(h, name, i) {
  let proto = __MESH_ROWS.get(name);
  if (proto === undefined) {
    proto = {};
    __meshEditElement(proto, name);
    __apiMeshElement(proto, name);
    __MESH_ROWS.set(name, proto);
  }
  if (!Object.hasOwn(proto, "index")) {
    const type = proto.__rnaTypeName;
    __member(proto, "index", function () { return __mesh_ref.get(this).i; }, function () { throw __readOnly(type, "index"); });
  }
  const row = Object.create(proto);
  __mesh_ref.set(row, { h, i });
  return row;
}
function __mesh_foreach(mesh, collection, attr, arr, write) {
  // Polygon.vertices is the concatenation of each polygon's corner vertices.
  if (collection === "polygons" && attr === "vertices") {
    collection = "loops";
    attr = "vertex_index";
  }
  if (!Array.isArray(arr)) {
    __host.foreach(mesh.__h, collection, attr, arr, write, __column(write ? "foreach_set" : "foreach_get", arr));
    return;
  }
  const integral = __host.meshcolint(mesh.__h, collection, attr, write);
  const data = integral ? new Int32Array(arr.length) : new Float32Array(arr.length);
  const kind = data.constructor.name;
  const boolean = !write && __bool_column.has(attr);
  if (__host.foreach(mesh.__h, collection, attr, data, write, kind, arr, boolean, __mesh_column_number)) return;
  if (write) for (let i = 0; i < arr.length; ++i) {
    const v = typeof arr[i] === "boolean" ? +arr[i] : arr[i];
    if (!Number.isFinite(v) || (integral && (v < -2147483648 || v > 2147483647 || !Number.isInteger(v)))) {
      throw __err(TypeError, "foreach_set expects finite values of the column's type", "RNA_VALUE");
    }
    data[i] = v;
  }
  __host.foreach(mesh.__h, collection, attr, data, write, kind);
  if (!write) for (let i = 0; i < data.length; ++i) arr[i] = boolean ? data[i] !== 0 : data[i];
}
const __bool_column = new Set(["use_smooth","select","hide","use_seam","use_edge_sharp"]);
function __mesh_column_number(value) { return +value; }
const __MESH_ADD = {
  vertices: ["MeshVertices", "POINT"], edges: ["MeshEdges", "EDGE"],
  loops: ["MeshLoops", "CORNER"], polygons: ["MeshPolygons", "FACE"],
};
function __elements(mesh, name) {
  const p = {}, h = mesh.__h;
  const len = () => __host.mlen(h, name);
  __member(p, "length", len);
  const addition = __MESH_ADD[name];
  if (addition !== undefined) {
    const [type, domain] = addition;
    __adRna(p, type);
    __method(p, "add", function (arg) {
      if (arguments.length !== 1) {
        const error = arguments.length === 0 ? 'missing required argument "count"' : `takes at most 1 argument, got ${arguments.length}`;
        throw __err(TypeError, `${type}.add(): ${error}`, "RNA_TYPE");
      }
      const count = typeof arg === "boolean" ? +arg : arg?.count ?? arg;
      if (!Number.isInteger(count)) {
        const kind = count === null ? "NoneType" : typeof count === "object" ? (Array.isArray(count) ? "list" : "dict") :
          typeof count === "number" ? "float" : typeof count === "string" ? "str" : typeof count;
        throw __err(TypeError, `${type}.add(): error with argument 1, "count" -  Function.count expected an int type, not ${kind}`, "RNA_TYPE");
      }
      __apiMeshCall(h, "add_rows", domain, Math.max(0, count));
    });
  }
  __method(p, "foreach_get", function (attr, arr) { __mesh_foreach(mesh, name, attr, arr, false); });
  __method(p, "foreach_set", function (attr, arr) { __mesh_foreach(mesh, name, attr, arr, true); });
  __method(p, "toString", function () { return "<Mesh " + name + ">"; });
  return __indexed_view(p, len, (i) => __mesh_elem(h, name, i));
}
/* A mesh's attributes: all of them (attributes) and the colours among them (color_attributes,
   vertex_colors) are views of one list, each an array of the attributes with bpy's lookups. */
const __rnaAttributeValue = {
  FLOAT:"FloatAttributeValue", FLOAT2:"Float2AttributeValue", FLOAT_VECTOR:"FloatVectorAttributeValue",
  FLOAT_COLOR:"FloatColorAttributeValue", BYTE_COLOR:"ByteColorAttributeValue", INT:"IntAttributeValue",
  INT8:"ByteIntAttributeValue", INT32_2D:"Int2AttributeValue", INT16_2D:"Short2AttributeValue",
  BOOLEAN:"BoolAttributeValue", STRING:"StringAttributeValue", QUATERNION:"QuaternionAttributeValue",
  FLOAT4X4:"Float4x4AttributeValue", FLOAT4:"Float4AttributeValue",
};
const __rnaAttribute = {FLOAT:"FloatAttribute", INT:"IntAttribute", BOOLEAN:"BoolAttribute", FLOAT_VECTOR:"FloatVectorAttribute",
  FLOAT_COLOR:"FloatColorAttribute", BYTE_COLOR:"ByteColorAttribute", STRING:"StringAttribute", INT8:"ByteIntAttribute",
  INT16_2D:"Short2Attribute", INT32_2D:"Int2Attribute", FLOAT2:"Float2Attribute", QUATERNION:"QuaternionAttribute",
  FLOAT4X4:"Float4x4Attribute", FLOAT4:"Float4Attribute"};
const __attributeTypes = Object.keys(__rnaAttribute);
const __requiredAttributes = new Set(["position", ".edge_verts", ".corner_vert", ".corner_edge"]);
/* The members every `Attribute` has, whatever stores its values. */
/* An attribute as its collections list it: Blender's typed struct at `attributes["name"]`. */
function __attributeRecord(p, owner, name, data_type) {
  __identify(p, () => owner, "attributes[" + JSON.stringify(name) + "]", __rnaAttribute[data_type]);
  __member(p, "storage_type", () => "ARRAY");
  __member(p, "is_internal", () => name.startsWith("."));
  __member(p, "is_required", () => __requiredAttributes.has(name));
  return p;
}
function __typedValue(value, type) {
  if (type) __adRna(value, type);
  return value;
}
const __FLOAT_ATTRIBUTE_VALUE = {};
__adRna(__FLOAT_ATTRIBUTE_VALUE, "FloatAttributeValue");
__member(__FLOAT_ATTRIBUTE_VALUE, "value", function () {
  return __host.meshFloatValue(this.__column, this.__row);
}, function (value) {
  __host.meshFloatValue(this.__column, this.__row, value);
});
function __attribute(mesh, row) {
  const [name, domain, data_type] = row;
  const elements = { POINT: "vertices", EDGE: "edges", FACE: "polygons", CORNER: "loops" }[domain];
  const coll = "attributes." + name;
  const p = {};
  __member(p, "length", function () { return __host.mlen(mesh.__h, elements); });
  const foreach = (attr, arr, write) => {
    if (data_type === "STRING") __attribute_string_foreach_error();
    __mesh_foreach(mesh, coll, attr, arr, write);
  };
  __method(p, "foreach_get", (attr, arr) => foreach(attr, arr, false));
  __method(p, "foreach_set", (attr, arr) => foreach(attr, arr, true));
  let column;
  const data = __indexed_view(p, () => __host.mlen(mesh.__h, elements), (i) => {
    if (data_type === "FLOAT") {
      column ??= __host.meshFloatColumn(mesh.__h, coll);
      const item = Object.create(__FLOAT_ATTRIBUTE_VALUE);
      __hidden(item, "__column", column);
      return __hidden(item, "__row", i);
    }
    const item = __typedValue({}, __rnaAttributeValue[data_type]);
    if (data_type === "FLOAT_COLOR" || data_type === "BYTE_COLOR") {
      const vec = (field) => () => __custom_vec(4, undefined, () => __host.mget(mesh.__h, coll, field, i), (a) => __host.mset(mesh.__h, coll, field, i, a));
      __member(item, "color", vec("color"), function (v) { __host.mset(mesh.__h, coll, "color", i, __unwrap(v)); });
      __member(item, "color_srgb", vec("color_srgb"), function (v) { __host.mset(mesh.__h, coll, "color_srgb", i, __unwrap(v)); });
    } else if (data_type === "FLOAT_VECTOR") {
      __member(item, "vector", function () { return __custom_vec(3, "v", () => __host.mget(mesh.__h, coll, "vector", i), (a) => __host.mset(mesh.__h, coll, "vector", i, a)); }, function (v) { __host.mset(mesh.__h, coll, "vector", i, __unwrap(v)); });
    } else if (data_type === "FLOAT2") {
      __member(item, "vector", function () { return __custom_vec(2, "v", () => __host.mget(mesh.__h, coll, "vector", i), (a) => __host.mset(mesh.__h, coll, "vector", i, a)); }, function (v) { __host.mset(mesh.__h, coll, "vector", i, __unwrap(v)); });
    } else if (data_type === "FLOAT4") {
      __member(item, "vector", function () { return __custom_vec(4, "v", () => __host.mget(mesh.__h, coll, "vector", i), (a) => __host.mset(mesh.__h, coll, "vector", i, a)); }, function (v) { __host.mset(mesh.__h, coll, "vector", i, __unwrap(v)); });
    } else if (data_type === "FLOAT4X4") {
      const write = (a) => __host.mset(mesh.__h, coll, "value", i, Array.from(a));
      __member(item, "value", function () { return __Matrix.__owned(() => __host.mget(mesh.__h, coll, "value", i), write, 4); }, (v) => write(__matrix_column(v)));
    } else if (data_type === "QUATERNION") {
      __member(item, "value", function () { return __custom_vec(4, "q", () => __host.mget(mesh.__h, coll, "value", i), (a) => __host.mset(mesh.__h, coll, "value", i, a)); }, function (v) { __host.mset(mesh.__h, coll, "value", i, __unwrap(v)); });
    } else if (data_type === "STRING") {
      __member(item, "value", () => Uint8Array.from(__host.apidata("geometry_attribute_io", mesh.__h, name, i, false)),
        v => __host.apidata("geometry_attribute_io", mesh.__h, name, i, false, __attribute_bytes(v)));
    } else {
      __member(item, "value", function () { return __host.mget(mesh.__h, coll, "value", i); }, function (v) { __host.mset(mesh.__h, coll, "value", i, __unwrap(v)); });
    }
    return item;
  });
  return __attributeRecord({ name, domain, data_type, data }, mesh, name, data_type);
}
/* Blender's struct names of the collections that interface lists are addressed through. */
const __COLLECTION_RNA = {
  vertex_groups: "VertexGroups", particle_systems: "ParticleSystems", "render.views": "RenderViews",
  "freestyle_settings.linesets": "Linesets",
};
/* A collection below a record is addressed as `owner.key`, like Blender's collection structs. */
function __identify(list, owner, key, rna) {
  if (rna !== undefined) __adRna(list, rna);
  __member(list, "__ui_sub", () => [owner(), key]);
  __member(list, "id_data", () => owner().id_data);
  __method(list, "path_from_id", () => {
    const at = owner();
    return (at === at.id_data ? "" : at.path_from_id() + ".") + key;
  });
}
/* RNA stores a Matrix by its columns and a nested sequence row after row. */
function __matrix_column(v) {
  if (v instanceof __Matrix && v.n === 4) return Array.from(v.m);
  if (Array.isArray(v) || ArrayBuffer.isView(v)) {
    if (v.length === 16 && typeof v[0] === "number") return Array.from(v);
    if (v.length === 4 && v.every(row => row?.length === 4)) return Array.from(v).flatMap(row => Array.from(row));
  }
  throw __err(TypeError, "expected a 4×4 matrix", "RNA_TYPE");
}
function __attribute_string_foreach_error() {
  const error = __err(Error, "Only boolean, int, float, and enum properties supported", "RNA_ERROR");
  error.name = "RuntimeError";
  throw error;
}
function __attribute_bytes(v) {
  if (!(v instanceof Uint8Array)) throw __err(TypeError, "expected a Uint8Array for a byte string", "RNA_TYPE");
  return Array.from(v);
}
function __attr_args(what, args, names) {
  /* Positional values, or one object of named ones. */
  const first = args[0];
  if (args.length === 1 && first !== null && typeof first === "object" && !Array.isArray(first)) {
    for (const k of Object.keys(first)) { if (!names.includes(k)) { throw __err(TypeError, "Mesh." + what + ".new(): unknown argument '" + k + "'; arguments are " + names.join(", "), "RNA_TYPE"); } }
    return names.map((k) => first[k]);
  }
  return names.map((_, i) => args[i]);
}
function __attr_name(what, v, fallback) { if (v === undefined || v === null) { return fallback; } if (typeof v !== "string" || v === "") { throw __err(TypeError, "Mesh." + what + ".new(): name is a non-empty string", "RNA_TYPE"); } return v; }
function __attr_choice(what, key, v, items) { if (!items.includes(v)) { throw __err(TypeError, "Mesh." + what + ".new(): " + key + " " + (v === undefined || v === null ? "is required" : "'" + v + "' not found") + "; it is one of " + items.join(", "), "RNA_VALUE"); } return v; }
function __attribute_list(mesh, what, pick, make) {
  const rows = __host.attrs(mesh.__h).filter(pick);
  const list = rows.map((row) => __attribute(mesh, row));
  __array_collection(list);
  for (const a of list) { if (!(a.name in list)) { __hidden(list, a.name, a); } }
  __method(list, "new", function (...args) { const made = make(...args); return __attribute(mesh, __host.attrs(mesh.__h).find((row) => row[0] === made)); });
  __method(list, "remove", function (attribute) {
    let name;
    if (typeof attribute === "string") {
      name = attribute;
    } else if (attribute !== null && typeof attribute === "object" && typeof attribute.name === "string") {
      name = attribute.name;
    } else {
      throw __err(TypeError, "Mesh." + what + ".remove(attribute): expected an Attribute or attribute name", "RNA_TYPE");
    }
    __host.attrrem(mesh.__h, name);
  });
  return list;
}
const __COLOR_TYPES = ["FLOAT_COLOR", "BYTE_COLOR"];
const __COLOR_DOMAINS = ["POINT", "CORNER"];
function __is_color(row) { return __COLOR_TYPES.includes(row[2]) && __COLOR_DOMAINS.includes(row[1]); }
function __color_list(mesh, what, pick, make) {
  const list = __attribute_list(mesh, what, pick, make);
  /* The mesh names its active and render colour; without a name it is the first. */
  const named = function (key) { const name = __host.get(mesh.__h, key); const found = typeof name === "string" && name !== "" ? list.get(name) : null; return found === null ? (list.length === 0 ? null : list[0]) : found; };
  __member(list, "active_color", function () { return named("active_color_attribute"); }, function (a) { __host.set(mesh.__h, "active_color_attribute", a === null ? "" : a.name); });
  __member(list, "active", function () { return named("active_color_attribute"); });
  __member(list, "active_color_name", function () { const a = named("active_color_attribute"); return a === null ? "" : a.name; }, function (name) { __host.set(mesh.__h, "active_color_attribute", String(name)); });
  __member(list, "default_color_name", function () { const a = named("default_color_attribute"); return a === null ? "" : a.name; }, function (name) { __host.set(mesh.__h, "default_color_attribute", String(name)); });
  __member(list, "active_color_index", function () { const a = named("active_color_attribute"); return a === null ? -1 : list.indexOf(list.get(a.name)); });
  __member(list, "render_color_index", function () { const a = named("default_color_attribute"); return a === null ? -1 : list.indexOf(list.get(a.name)); });
  return list;
}function __pydata(message) { return __err(TypeError, "from_pydata(): " + message, "RNA_VALUE"); }
const __WORLD_MATRIX = [];
function __world_matrix_proto(evaluated) {
  const idx = +evaluated;
  if (__WORLD_MATRIX[idx] !== undefined) return __WORLD_MATRIX[idx];
  const matrix = Object.create(__Matrix.prototype);
  Object.defineProperty(matrix, "m", { get() { return new Float32Array(__host.obmat(this.__owner, undefined, evaluated).buffer); } });
  __hidden(matrix, "__wb", function (a) { __host.set(this.__owner, "matrix_world", Array.from(a)); });
  for (let i = 0; i < 4; ++i) {
    const row = Object.create(__Vector.prototype);
    const base = Object.getOwnPropertyDescriptor(__Matrix.prototype, i);
    Object.defineProperty(row, "v", { get() {
      const {m,n} = this.__matrix;
      if (n === 4) return Float32Array.of(m[i], m[i + 4], m[i + 8], m[i + 12]);
      const values = new Float32Array(n);
      for (let c = 0; c < n; c++) values[c] = m[c * n + i];
      return values;
    } });
    __hidden(row, "__wb", function (v) { this.__matrix[i] = v; });
    for (const [key, j] of [[0, 0], [1, 1], [2, 2], [3, 3], ["x", 0], ["y", 1], ["z", 2], ["w", 3]]) {
      Object.defineProperty(row, key, {
        get() { return this.__matrix.n === 4 ? __host.obmat(this.__matrix.__owner, 4 * j + i, evaluated) : this.v[j]; },
        set(v) { const a = this.v; a[j] = v; this.__wb(a); },
      });
    }
    Object.defineProperty(matrix, i, {
      configurable: true,
      get() {
        if (this.n !== 4) return base.get.call(this);
        return __hidden(Object.create(row), "__matrix", this);
      },
      set: base.set,
    });
  }
  __WORLD_MATRIX[idx] = matrix;
  return matrix;
}
let __DIMENSION_VIEWS;
function __set_dimensions(ob, target, ev) {
  const cur = __host.obdim(ob.__h, ev), sc = ob.scale.toArray();
  ob.scale = [cur[0] > 1e-8 ? sc[0] * (target[0] / cur[0]) : sc[0],
              cur[1] > 1e-8 ? sc[1] * (target[1] / cur[1]) : sc[1],
              cur[2] > 1e-8 ? sc[2] * (target[2] / cur[2]) : sc[2]];
}
function __dimensions_view(ob) {
  if (__DIMENSION_VIEWS === undefined) __DIMENSION_VIEWS = [false, true].map(ev => {
    const p = Object.create(__vec_proto(3, "v"));
    __hidden(p, "__get", function () { return __host.obdim(this.__object.__h, ev); });
    __hidden(p, "__set", function (v) { __set_dimensions(this.__object, v, ev); });
    for (const [key, i] of [[0, 0], [1, 1], [2, 2], ["x", 0], ["y", 1], ["z", 2], ["r", 0], ["g", 1], ["b", 2]]) {
      Object.defineProperty(p, key, { get() { return __host.obdim(this.__object.__h, ev, i); }, set(v) { __seti(this, i, v); } });
    }
    return p;
  });
  return Object.preventExtensions(__hidden(Object.create(__DIMENSION_VIEWS[+!!ob.__eval]), "__object", ob));
}
function __object_members(p) {
  __hidden(p, "__rna_label", "Object");
  __member(p, "name", function () { return __host.obname(this.__h); }, function (name) { if (this.__eval) throw __err(TypeError, "an evaluated data-block is read-only", "RNA_READ_ONLY"); __RS.call(this, "name", name, false); });
  __member(p, "matrix_world", function () {
    const h = this.__h, evaluated = !!this.__eval, nonfinite = __host.obmat(h, true, evaluated);
    if (nonfinite !== undefined) return nonfinite;
    const matrix = Object.create(__world_matrix_proto(evaluated));
    matrix.n = 4;
    return __hidden(matrix, "__owner", h);
  }, function (value) { __RS.call(this, "matrix_world", value, false); });
  __method(p, "select_set", function (state, options) {
    if (state != null && typeof state === "object") ({state, view_layer: options} = state);
    __host.sel(this.__h, !!state, (options?.view_layer ?? options)?.__h);
  });
  __method(p, "select_get", function (options) {
    return __host.selget(this.__h, (options?.view_layer ?? options)?.__h);
  });
  __method(p, "hide_get", function ({view_layer} = {}) { return __host.basevis(this.__h, "hide_get", view_layer?.__h); });
  __method(p, "hide_set", function (state, {view_layer} = {}) { return __host.basevis(this.__h, "hide_set", view_layer?.__h, !!state); });
  __method(p, "visible_get", function ({view_layer, viewport} = {}) { return __host.basevis(this.__h, "visible_get", view_layer?.__h, viewport?.__h); });
  __method(p, "local_view_get", function (viewport) { return __ad("local_view_get", this, (viewport?.viewport ?? viewport)?.__h); });
  __method(p, "local_view_set", function (viewport, state) {
    if (viewport?.viewport !== undefined) ({viewport, state} = viewport);
    __ad("local_view_set", this, viewport?.__h, !!state);
  });
  __member(p, "dimensions", function () { return __dimensions_view(this); },
    function (v) { __set_dimensions(this, __unwrap(v), !!this.__eval); });
  __member(p, "bound_box", function () { return __host.obbb(this.__h, true); });
  __member(p, "light_linking", function () {
    const ob = this, h = this.__h, settings = {};
    __identify(settings, () => ob, "light_linking", "ObjectLightLinking");
    for (const field of ["receiver_collection", "blocker_collection"]) {
      __member(settings, field, () => __out(h, field, __host.get(h, field)),
        (v) => __host.set(h, field, __unwrap(v)));
    }
    return settings;
  });
  __method(p, "ray_cast", function (origin, direction, opts, depsgraph) {
    if (origin?.origin !== undefined) { opts = origin; direction = opts.direction; origin = opts.origin; }
    const [hit, loc, nor, idx] = __host.obray(this.__h, __unwrap(origin), __unwrap(direction), __ray_options(opts, depsgraph));
    return [hit, __Vector(loc), __Vector(nor), idx];
  });
  __method(p, "closest_point_on_mesh", function (origin, opts, depsgraph) {
    if (origin?.origin !== undefined) { opts = origin; origin = opts.origin; }
    const [hit, loc, nor, idx] = __host.obclosest(this.__h, __unwrap(origin), __ray_options(opts, depsgraph));
    return [hit, __Vector(loc), __Vector(nor), idx];
  });
  __member(p, "users_collection", function () { const out = []; for (const c of __D.collections) { if (c.objects.values().includes(this)) { out.push(c); } } for (const s of __D.scenes) { const c = s.collection; if (c !== null && c.objects.values().includes(this)) { out.push(c); } } return out; });
  __member(p, "children_recursive", function () { const out = []; const walk = (parent) => { for (const child of parent.children) { out.push(child); walk(child); } }; walk(this); return out; });
  __member(p, "users_scene", function () {
    return __D.scenes.filter(scene => scene.objects.values().includes(this));
  });
  /* A slot holds a material or none; the object's slots are its data's. */
  __member(p, "material_slots", function () { const ob = this; return __array_collection(__host.mslots(ob.__h).map((e, i) => { const slot = {}; __identify(slot, () => ob, "material_slots[" + i + "]", "MaterialSlot"); __member(slot, "slot_index", () => i); __member(slot, "material", function () { const now = __host.mslots(ob.__h)[i]; return now === null || now === undefined ? null : __wrap(now); }, function (m) { __host.msset(ob.__h, i, m === null ? null : m === undefined ? undefined : m.__h); }); __member(slot, "name", function () { const m = this.material; return m === null ? "" : m.name; }); __member(slot, "link", function () { return __host.mslink(ob.__h, i); }, function (v) { __host.mslink(ob.__h, i, String(v)); }); return slot; })); });
  __member(p, "active_material", function () { const slots = __host.mslots(this.__h); if (slots.length === 0) return null; const e = slots[Math.min(Math.max(__host.get(this.__h, "active_material_index") || 0, 0), slots.length - 1)]; return e === null || e === undefined ? null : __wrap(e); }, function (m) { const slots = __host.mslots(this.__h); const h = m === null ? null : m === undefined ? undefined : m.__h; if (slots.length === 0) { __host.msset(this.__h, null, h); return; } __host.msset(this.__h, Math.min(Math.max(__host.get(this.__h, "active_material_index") || 0, 0), slots.length - 1), h); });
}
function __text_members(p) {
  __method(p, "as_string", function () { return __host.text(this.__h); });
  __method0(p, "clear", function () { __host.settext(this.__h, ""); });
}
function __nodetree_members(p, type) {
  __method(p, "studio_link_search", function (socket) {
    return __host.nodelinksearch(this.__h, socket.__h);
  });
  __member(p, "interface", function () { return __geometryInterface(this); });
}
function __spline_members(p) {
  __method(p, "calc_length", function (resolution = 0) {
    return __host.spline(this.__h, "length", Number(resolution?.resolution ?? resolution));
  });
  for (const field of ["points", "bezier_points"]) {
    const bezier = field === "bezier_points";
    __member(p, field, function () {
      const h = this.__h, coll = {};
      const count = () => __host.spline(h, "count", bezier);
      __member(coll, "length", count);
      __method(coll, "add", (n) => __host.spline(h, "add", bezier, Number(n?.count ?? n)));
      return __indexed_view(coll, count, (i) => {
        const pt = {};
        __adRna(pt, bezier ? "BezierSplinePoint" : "SplinePoint");
        const properties = bezier
          ? ["co", "handle_left", "handle_right", "handle_left_type", "handle_right_type", "select_control_point", "select_left_handle", "select_right_handle"]
          : ["co", "weight", "select"];
        for (const key of properties.concat(["radius", "tilt", "weight_softbody", "hide"])) {
          const get = () => __host.spline(h, "get", bezier, i, key);
          const set = (value) => __host.spline(h, "set", bezier, i, key, __unwrap(value));
          const width = key === "co" ? (bezier ? 3 : 4) : key === "handle_left" || key === "handle_right" ? 3 : 0;
          __member(pt, key, width ? () => __custom_vec(width, "v", get, set) : get, set);
        }
        return pt;
      });
    });
  }
}
function __curves_attr_view(cv, attr_name, domain, width, prop_name) {
  const dp = {};
  __member(dp, "length", function () { return __host.cvlen(cv.__h, domain); });
  __method(dp, "foreach_get", function (attr, arr) { const f32 = arr instanceof Float32Array ? arr : null; if (!f32) { throw new TypeError("foreach_get takes a Float32Array"); } __host.cvforeach(cv.__h, attr_name, domain, width, f32, false, "Float32Array"); });
  __method(dp, "foreach_set", function (attr, arr) { const f32 = arr instanceof Float32Array ? arr : new Float32Array(arr); __host.cvforeach(cv.__h, attr_name, domain, width, f32, true, "Float32Array"); });
  return dp;
}
function __pointGeometryAttributeRows(owner) {
  return __host.apidata("geometry_attributes",owner.__h);
}
const __pointAttributeNames = new WeakMap();
function __pointGeometryAttribute(owner, [name, domain, data_type, size]) {
  const width = __meshAttributeWidths[data_type] ?? 1;
  const vector = ["FLOAT2", "FLOAT_VECTOR", "FLOAT4"].includes(data_type);
  const color = data_type.endsWith("_COLOR");
  const key = vector ? "vector" : color ? "color" : "value";
  const io = (i, srgb, ...args) => __host.apidata("geometry_attribute_io", owner.__h, name, i, srgb, ...args);
  const p = {};
  const foreach = (write, prop, buffer) => {
    if (prop !== key && !(color && prop === "color_srgb")) {
      throw __err(TypeError, "unknown attribute value property", "RNA_TYPE");
    }
    if (data_type === "STRING") __attribute_string_foreach_error();
    if (buffer?.length !== size * width) {
      throw __err(RangeError, "wrong attribute buffer length", "RNA_RANGE");
    }
    if (write) io(null, prop === "color_srgb", __unwrap(buffer));
    else {
      const column = io(null, prop === "color_srgb");
      if (ArrayBuffer.isView(buffer)) buffer.set(column);
      else for (let index = 0; index < column.length; ++index) buffer[index] = column[index];
    }
  };
  __method(p, "foreach_get", (prop, buffer) => foreach(false, prop, buffer));
  __method(p, "foreach_set", (prop, buffer) => foreach(true, prop, buffer));
  const data = __indexed_view(p, () => size, i => {
    const item = __typedValue({}, __rnaAttributeValue[data_type]);
    const get = () => io(i, false), set = v => io(i, false, __unwrap(v));
    if (data_type === "FLOAT4X4") {
      __member(item, key, () => __Matrix.__owned(get, set, 4), v => set(__matrix_column(v)));
    } else if (data_type === "STRING") {
      __member(item, key, () => Uint8Array.from(get()), v => set(__attribute_bytes(v)));
    } else if (vector || color || data_type === "QUATERNION") {
      __member(item, key, () => __custom_vec(width, data_type === "QUATERNION" ? "q" : "v", get, set), set);
    } else {
      __member(item, key, get, set);
    }
    if (color) __member(item, "color_srgb",
      () => __custom_vec(4, "v", () => io(i, true), v => io(i, true, v)),
      v => io(i, true, __unwrap(v)));
    return item;
  });
  const attribute = __attributeRecord({name, domain, data_type, data}, owner, name, data_type);
  __pointAttributeNames.set(attribute, name);
  return attribute;
}
function __pointGeometryAttributes(owner, type, domains) {
  const list = {}, rows = () => __pointGeometryAttributeRows(owner);
  const item = row => row === undefined ? null : __pointGeometryAttribute(owner, row);
  __method(list, "get", (k, fallback = null) =>
    item(typeof k === "number" ? rows()[k] : rows().find(row => row[0] === k)) ?? fallback);
  __member(list, "active_index", () => __host.get(owner.__h, "attributes.active_index"),
    v => __host.set(owner.__h, "attributes.active_index", v));
  __member(list, "active", () => list.get(list.active_index));
  __identify(list, () => owner, "attributes", type);
  __method(list, "new", function (...args) {
    const [name, type, domain] = __attr_args("attributes", args, ["name", "type", "domain"]);
    const n = __host.apidata("geometry_attribute_new", owner.__h, __attr_name("attributes", name, undefined),
      __attr_choice("attributes", "type", type, __attributeTypes), __attr_choice("attributes", "domain", domain, domains));
    return list.get(n);
  });
  __method(list, "remove", function (attribute) {
    const name = __pointAttributeNames.get(attribute) ?? __pointAttributeNames.get(attribute?.attribute);
    if (name === undefined) throw __err(TypeError, `${type}.remove(): expected an Attribute`, "RNA_TYPE");
    if (name === "position" && owner.__type !== "GreasePencil") {
      const error = __err(Error, "Error: Attribute is required and cannot be removed\n", "RNA_ERROR");
      error.name = "RuntimeError";
      throw error;
    }
    __host.apidata("geometry_attribute_remove",owner.__h,name);
  });
  return __indexed_view(list, () => rows().length, i => item(rows()[i]),
    k => item(rows().find(row => row[0] === k)));
}
function __curves_members(p) {
  __member(p, "attributes", function () { return __pointGeometryAttributes(this, "AttributeGroupCurves", ["POINT", "CURVE"]); });
}
const __EBC = __newIdentitySpace();
const __EBP = {};
__hidden(__EBP, "__type", "EditBone");
__member(__EBP, "id_data", function () { return __wrap(__host.iddata(this.__h)); });
__method(__EBP, "toString", function () { return "<EditBone>"; });
__member(__EBP, "name", function () { return __host.get(this.__h, "name"); }, function (v) { __host.set(this.__h, "name", String(v)); });
for (const key of ["select", "select_head", "select_tail", "hide"]) {
  const field = key === "hide" ? "hide_edit" : key;
  __member(__EBP, key, function () { return __host.get(this.__h, field); }, function (v) { __host.set(this.__h, field, !!v); });
}
__member(__EBP, "collections", function () { return __wrap(this.__h).collections; });
__member(__EBP, "color", function () { return __wrap(this.__h).color; });
__member(__EBP, "head", function () { return __custom_vec(3, "v", () => __host.ebget(this.__h, "head"), (a) => __host.ebset(this.__h, "head", a)); }, function (v) { __host.ebset(this.__h, "head", __unwrap(v)); });
__member(__EBP, "tail", function () { return __custom_vec(3, "v", () => __host.ebget(this.__h, "tail"), (a) => __host.ebset(this.__h, "tail", a)); }, function (v) { __host.ebset(this.__h, "tail", __unwrap(v)); });
__member(__EBP, "roll", function () { return __host.ebget(this.__h, "roll"); }, function (v) { __host.ebset(this.__h, "roll", v); });
__member(__EBP, "length", function () { return __host.ebget(this.__h, "length"); }, function (v) { __host.ebset(this.__h, "length", v); });
__member(__EBP, "use_connect", function () { return __host.ebget(this.__h, "use_connect"); }, function (v) { __host.ebset(this.__h, "use_connect", !!v); });
__member(__EBP, "use_deform", function () { return __host.ebget(this.__h, "use_deform"); }, function (v) { __host.ebset(this.__h, "use_deform", !!v); });
__member(__EBP, "parent", function () { return __wrap_eb(__host.ebget(this.__h, "parent")); }, function (v) { __host.ebset(this.__h, "parent", v === null ? null : __unwrap(v)); });
__apiEditBoneMembers(__EBP);
function __wrap_eb(h) {
  if (h === null || h === undefined || h < 0) return null;
  const known = __host.cached(__EBC, h); if (known !== undefined) return known;
  __host.info(h);
  const o = Object.create(__EBP);
  __hidden(o, "__h", h);
  return __host.cached(__EBC, h, o);
}
function __nodes_install(coll) {
  __member(coll, "active", function () { const h = __host.ntact(this.__h); return h < 0 ? null : __wrap(h); }, function (node) { __host.ntact(this.__h, node === null ? null : __unwrap(node)); });
}
function __refused_members(p, type, names) { for (const name of names) { __method(p, name, function () { __host.fnrefuse(type, name); }); } }
const __PROTOS = new Map();
function __node_members(p) {
  __color_ramp_member(p, (node) => ["ShaderNodeValToRGB", "TextureNodeValToRGB"].includes(node.bl_idname));
  __curve_mapping_member(p, "mapping", (node) => ["CompositorNodeCurveRGB", "CompositorNodeHueCorrect", "TextureNodeCurveRGB", "ShaderNodeRGBCurve", "ShaderNodeVectorCurve", "ShaderNodeFloatCurve"].includes(node.bl_idname));
  __curve_mapping_member(p, "curve", (node) => ["CompositorNodeTime", "TextureNodeCurveTime"].includes(node.bl_idname));
}
function __color_ramp_member(p, supports, unavailable, name = "color_ramp") {
  __member(p, name, function () {
    if (!supports(this)) return unavailable;
    const h = this.__h;
    const read = () => JSON.parse(__host.crget(h));
    const save = (state) => { __host.crset(h, JSON.stringify(state)); };
    const makeElem = (idx) => {
      const el = {};
      __adRna(el, "ColorRampElement");
      __member(el, "alpha", () => read().elements[idx]?.color[3], v => {
        const s = read(), element = s.elements[idx];
        if (!element) throw __err(ReferenceError, "ColorRampElement was removed", "RNA_REMOVED");
        element.color[3] = Math.max(0, Math.min(1, __adType(v, "number", "alpha")));
        save(s);
      });
      __member(el, "position", () => { const s = read(); return s.elements[idx] ? s.elements[idx].position : 0; }, (v) => { const s = read(); if (s.elements[idx]) { s.elements[idx].position = Number(v); s.elements.sort((a, b) => a.position - b.position); save(s); } });
      const color = () => read().elements[idx]?.color ?? [0, 0, 0, 1];
      const setColor = (v) => {
        const s = read(), element = s.elements[idx];
        if (!element) throw __err(ReferenceError, "ColorRampElement was removed", "RNA_REMOVED");
        element.color = Array.from(__unwrap(v), Number);
        save(s);
      };
      __member(el, "color", () => __custom_vec(4, undefined, color, setColor), setColor);
      __hidden(el, "__cr_idx", idx);
      return el;
    };
    const ramp = {};
    __adRna(ramp, "ColorRamp");
    __member(ramp, "interpolation", () => read().interpolation, (v) => { const s = read(); s.interpolation = String(v); save(s); });
    __member(ramp, "color_mode", () => read().color_mode, (v) => { const s = read(); s.color_mode = String(v); save(s); });
    __member(ramp, "hue_interpolation", () => read().hue_interpolation, (v) => { const s = read(); s.hue_interpolation = String(v); save(s); });
    __member(ramp, "elements", () => {
      const proto = {};
      __member(proto, "length", () => read().elements.length);
      __method(proto, "new", (pos) => {
        const s = read();
        const pval = Number(pos);
        s.elements.push({ position: pval, color: [0.5, 0.5, 0.5, 1.0] });
        s.elements.sort((a, b) => a.position - b.position);
        save(s);
        const idx = s.elements.findIndex((e) => Math.abs(e.position - pval) < 1e-6);
        return makeElem(idx < 0 ? s.elements.length - 1 : idx);
      });
      __method(proto, "remove", (el) => {
        const s = read();
        if (s.elements.length <= 1) throw __err(Error, "ColorRamp must have at least 1 element", "RNA_VALUE");
        const idx = typeof el === "number" ? el : el.__cr_idx;
        if (idx >= 0 && idx < s.elements.length) { s.elements.splice(idx, 1); save(s); }
      });
      return __indexed_view(proto, () => read().elements.length, makeElem);
    });
    __method(ramp, "evaluate", (pos) => {
      const s = read();
      const els = s.elements;
      if (els.length === 0) return [0, 0, 0, 1];
      const t = Number(pos);
      if (t <= els[0].position) return els[0].color.slice();
      if (t >= els[els.length - 1].position) return els[els.length - 1].color.slice();
      for (let i = 0; i + 1 < els.length; i++) {
        const a = els[i], b = els[i + 1];
        if (t >= a.position && t <= b.position) {
          if (s.interpolation === "CONSTANT") return a.color.slice();
          const span = b.position - a.position;
          const u = span > 1e-12 ? (t - a.position) / span : 0;
          return [0, 1, 2, 3].map((k) => a.color[k] + (b.color[k] - a.color[k]) * u);
        }
      }
      return els[els.length - 1].color.slice();
    });
    return ramp;
  });
}
function __curve_mapping_member(p, property, supports) {
  __member(p, property, function () { return supports(this) ? __curveMapping(this.__h) : undefined; });
}

function __curveMapping(h, defaultHandle = "AUTO", field = null) {
    const read = () => JSON.parse(__host.cmget(h, field));
    const save = (state) => { __host.cmset(h, JSON.stringify(state), field); };
    const makePoint = (ci, pi) => {
      const pt = {};
      const point = state => {
        const p=state.curves[ci]?.[pi];
        if(!p) throw __err(ReferenceError, "CurveMapPoint was removed", "RNA_REMOVED");
        return p;
      };
      const get = () => { const {x,y}=point(read()); return [x,y]; };
      const set = v => {
        const state=read(), p=point(state), a=__unwrap(v);
        if(!Array.isArray(a) || a.length!==2) throw __err(TypeError, "expected two curve point coordinates", "RNA_VALUE");
        [p.x,p.y]=a; save(state);
      };
      __adRna(pt, "CurveMapPoint");
      __member(pt, "location", () => __custom_vec(2,"v",get,set), set);
      __member(pt, "handle_type", () => point(read()).handle_type, v => {
        const state=read(); point(state).handle_type=String(v); save(state);
      });
      __member(pt, "select", () => !!(point(read()).flag&1), v => {
        const state=read(), p=point(state);
        p.flag=(p.flag&~1)|+__adType(v,"boolean","CurveMapPoint.select");
        save(state);
      });
      __hidden(pt, "__cm_pi", pi);
      __hidden(pt, "__cm_curve", ci);
      __hidden(pt, "__cm_map", h);
      return pt;
    };
    const makeCurve = (ci) => {
      const crv = {};
      __member(crv, "__curve_index", () => ci);
      __adRna(crv, "CurveMap");
      __member(crv, "points", () => {
        const proto = {};
        __member(proto, "length", () => (read().curves[ci] || []).length);
        __method(proto, "new", (x, y) => {
          const s = read();
          const pts = s.curves[ci] || [];
          const nx = Number(x), ny = Number(y);
          for (const p of pts) p.flag &= ~17;
          const idx = pts.findIndex((p) => nx < p.x);
          const at = idx < 0 ? pts.length : idx;
          pts.splice(at, 0, { x: nx, y: ny, handle_type: defaultHandle, flag: 1 });
          save(s);
          return makePoint(ci, at);
        });
        __method(proto, "remove", (pt) => {
          const s = read();
          const pts = s.curves[ci] || [];
          const idx = pt?.__cm_map === h && pt.__cm_curve === ci ? pt.__cm_pi : -1;
          if (pts.length <= 2 || idx < 0 || idx >= pts.length) throw new RangeError("Unable to remove curve point");
          pts.splice(idx, 1);
          save(s);
        });
        return __indexed_view(proto, () => (read().curves[ci] || []).length, (pi) => makePoint(ci, pi));
      });
      return crv;
    };
    const mapping = {};
    __adRna(mapping, "CurveMapping");
    for (const prop of ["tone","clip_min_x","clip_min_y","clip_max_x","clip_max_y","black_level","white_level"]){
      const get=()=>__host.apidata("curve_mapping_property",h,prop,field);
      const set=v=>__host.apidata("curve_mapping_property",h,prop,field,__unwrap(v));
      __member(mapping,prop,prop.endsWith("_level")?()=>__custom_vec(3,"k",get,set):get,set);
    }
    __member(mapping, "use_clip", () => read().use_clip, (v) => { const s = read(); s.use_clip = !!v; save(s); });
    __member(mapping, "extend", () => read().extend, (v) => { const s = read(); s.extend = String(v); save(s); });
    __member(mapping, "curves", () => {
      const proto = {};
      __member(proto, "length", () => read().curves.length);
      return __indexed_view(proto, () => read().curves.length, makeCurve);
    });
    __method0(mapping, "update", () => {
      const s = read();
      for (const pts of s.curves) {
        if (s.use_clip) {
          for (const [key, min, max] of [["x", s.clip[0], s.clip[1]], ["y", s.clip[2], s.clip[3]]]) {
            let shift = 0;
            for (const pt of pts) {
              if (!(pt.flag & 1)) continue;
              if (pt[key] < min) shift = Math.min(shift, pt[key] - min);
              else if (pt[key] > max) shift = Math.max(shift, pt[key] - max);
            }
            if (shift !== 0) for (const pt of pts) if (pt.flag & 1) pt[key] -= shift;
          }
        }
        pts.sort((a, b) => a.x - b.x);
      }
      save(s);
    });
    __method(mapping, "evaluate", (curve, position) => {
      if (curve?.curve !== undefined) { position = curve.position; curve = curve.curve; }
      const channel = curve?.__curve_index;
      if (channel === undefined) throw __err(TypeError, "CurveMapping.evaluate: expected a CurveMap", "RNA_TYPE");
      return __host.apidata("curve_mapping_evaluate", h, field, channel, position);
    });
    __method0(mapping, "reset_view", () => { __host.apidata("curve_mapping_reset_view", h, field); });
    __method0(mapping, "initialize", () => {
      if (field === null) __host.cminit(h);
      else __host.apidata("curve_mapping_property",h,"initialize",field);
    });
    return mapping;
}

function __proto(type) {
  let p = __PROTOS.get(type); if (p !== undefined) return p;
  p = Object.create(__SB);
  __hidden(p, "__type", type);
  if (__SUBS[type] !== undefined) __hidden(p, "__subs", __SUBS[type]);
  if (type === "Object") __object_members(p);
  else if (type === "Text") __text_members(p);
  else if (type === "TextureNodeTree") {
    __nodetree_members(p, type);
    __method(p, "studio_texture_preview", function (node) {
      return __host.apidata("node_editor_texture_preview", this.__h, node?.__h ?? null);
    });
  }
  else if (type === "Node") __node_members(p);
  else if (type === "NodeSocket") __member(p, "links", function () {
    const ref = __host.get(this.__h, "links");
    return __wrap(ref.__r).values();
  });
  else if (type === "NodeTree" || type === "ShaderNodeTree" || type === "CompositorNodeTree" || type === "GeometryNodeTree") __nodetree_members(p, type);
  else if (type === "Curves") __curves_members(p);
  else if (type === "Spline") __spline_members(p);
  // `"body" in curve` tells a text curve from the other legacy curves.
  else if (type === "TextCurve") for (const name of ["body", "body_format"]) {
    __member(p, name, function () { return __out(this.__h, name, __host.get(this.__h, name)); },
      function (v) { __host.set(this.__h, name, __unwrap(v)); });
  }
  __renderMembers(p, type);
  __freestyleMembers(p, type);
  __modifiersMembers(p, type);
  __geometryMembers(p, type);
  __meshEditMembers(p, type);
  __animationMembers(p, type);
  __apiMeshMembers(p, type);
  __libraryMembers(p, type);
  __vseMembers(p, type);
  __particleMembers(p, type);
  __gpMembers(p, type);
  __adMembers(p, type);
  __PROTOS.set(type, p); return p;
}

/* ---- collections ---- */
const __CG = function (k) { if (k === "then" || k === "toJSON") return undefined; const n = +k; const at = Number.isInteger(n) && String(n) === k; const e = at ? __host.at(this.__h, n) : __host.key(this.__h, k); return e < 0 ? undefined : (this.__eb ? __wrap_eb(e) : __noted(__wrap(e), this.__h, at ? n : k, false)); };
const __CS = function (k, value) {
  if (k === "active" && this.__armatureBones) return __set_active_bone.call(this, value);
  const index = +k;
  if (this.__type === "materials collection" && Number.isSafeInteger(index) && String(index) === k) {
    return __host.msset(this.__h, index, value === null ? null : value?.__h);
  }
  throw __err(TypeError, this.__type + " does not support index assignment ('" + k + "'); collections are changed through their functions (new, link, remove, ...)", "RNA_TYPE");
};
const __CD = function (k) { throw __err(TypeError, this.__type + "['" + k + "']: collections are changed through their functions (remove, unlink, ...)", "RNA_TYPE"); };
const __CB = {};
__member(__CB, "length", function () { return __host.len(this.__h); });
__method(__CB, "get", function (k, d) { const e = typeof k === "number" ? __host.at(this.__h, k) : __host.key(this.__h, String(k)); return e < 0 ? (d === undefined ? null : d) : __noted(__wrap(e), this.__h, typeof k === "number" ? k : String(k), false); });
__method(__CB, "at", function (i) { return this.get(i); });
__method(__CB, "values", function () {
  const items = __host.items(this.__h, true);
  for (let i = 0; i < items.length; ++i) items[i] = __noted(__wrap(items[i]), this.__h, i, false);
  return items;
});
__method(__CB, Symbol.iterator, function () {
  if (this.values !== __CB.values) return this.values()[Symbol.iterator]();
  const owner = this.__h, items = __host.items(owner, true), len = items.length;
  if (__origins === null) {
    if (this.__type === "BlendDataObjects" && len !== 0) {
      const template = __OBJECT_TEMPLATE ??= __wrapper_template("Object");
      let i = 0;
      return { [Symbol.iterator]() { return this; }, next() {
        return __host.nextObject(items, i < len ? i++ : i, template, __wrap);
      } };
    }
    return __iter(len, i => __wrap(items[i]));
  }
  return __iter(len, i => __noted(__wrap(items[i]), owner, i, false));
});
__method(__CB, "keys", function () {
  if (__origins === null && this[Symbol.iterator] === __CB[Symbol.iterator] && this.values === __CB.values) {
    const names = __host.idkeys(this.__h);
    if (names !== undefined) return names;
  }
  return __collection_keys.call(this);
});
__collection_protocol(__CB);
__method(__CB, "new", function (...args) { return __wrap(__host.make(this.__h, ...args.map(__unwrap))); });
__method(__CB, "remove", function (item, opts) { if (item === null || item === undefined || item.__h === undefined) { throw __err(TypeError, this.__type + ".remove(item): item is a member of the collection", "RNA_TYPE"); } let do_unlink = true; if (typeof opts === "boolean") { do_unlink = opts; } else if (opts !== undefined && opts !== null && typeof opts === "object" && opts.do_unlink !== undefined) { do_unlink = !!opts.do_unlink; } __host.remove(this.__h, __unwrap(item), do_unlink); });
__method0(__CB, "clear", function () { __host.collclear(this.__h); });
__method(__CB, "link", function (item) { if (item === null || item === undefined || item.__h === undefined) { throw __err(TypeError, this.__type + ".link(item): item is a data-block", "RNA_TYPE"); } __host.link(this.__h, __unwrap(item)); });
__method(__CB, "append", function (item) { if (item === null || item === undefined || item.__h === undefined) { throw __err(TypeError, this.__type + ".append(item): item is a data-block", "RNA_TYPE"); } __host.link(this.__h, __unwrap(item)); });
__method(__CB, "unlink", function (item) { if (item === null || item === undefined || item.__h === undefined) { throw __err(TypeError, this.__type + ".unlink(item): item is a data-block", "RNA_TYPE"); } __host.unlink(this.__h, __unwrap(item)); });
__method(__CB, "load", function () { __host.fnrefuse(this.__type, "load"); });
__method(__CB, "write", function () { __host.fnrefuse(this.__type, "write"); });
__method(__CB, "toString", function () { return "<" + this.__type + ">"; });

/* ---- wrappers ---- */
let __OBJECT_TEMPLATE, __MESH_TEMPLATE;
function __wrapper_template(type) {
  if (type === "Object") {
    __host.cached(0xffffffff, 0, __RG);
    __host.cached(0xffffffff, 1, __LOCATION ??= __location_template());
  }
  const value = __host.hi(__proto(type), type === "Object" ? __host.obget : __RG, __RS, __RD);
  if (type === "Mesh") __hidden(value, "__rna_label", type);
  return __hidden(value, "__h", 0);
}
let __wrap;
function __wrapUncached(h) {
  if (h >= 0x100000000 && h < 0x200000000) {
    return __host.typed(h - 0x100000000, __OBJECT_TEMPLATE ??= __wrapper_template("Object"));
  }
  if (h === null || h === undefined || h < 0) return null;
  if (h >= 0x200000000) {
    return __host.typed(h - 0x200000000, __MESH_TEMPLATE ??= __wrapper_template("Mesh"));
  }
  const info = __host.info(h, true);
  if (info === "Mesh") return __host.typed(h, __MESH_TEMPLATE ??= __wrapper_template("Mesh"));
  if (info === "Object") return __host.typed(h, __OBJECT_TEMPLATE ??= __wrapper_template("Object"));
  let o;
  if (info.k === "coll") {
    const p = Object.create(__CB); __hidden(p, "__type", info.t);
    if (info.p !== undefined) __identify(p, () => __wrap(info.p), info.of, __COLLECTION_RNA[info.of]);
    if (info.of === "nodes") { __nodes_install(p); }
    if (info.owner === "Area" && info.of === "spaces") {
      __member(p,"active",function(){return __out(this.__h,"active",__host.get(this.__h,"active"));});
    }
    if (info.owner === "SpaceNodeEditor" && info.of === "path") {
      const space=info.parent;
      __adRna(p,"SpaceNodeEditorPath");
      __method(p,"start",tree=>__host.apidata("node_editor_path_start",space,(tree?.node_tree??tree)?.__h??null));
      __method(p,"append",(tree,node)=>__host.apidata("node_editor_path_append",space,(tree?.node_tree??tree)?.__h,(tree?.node??node)?.__h));
      __method(p,"pop",()=>__host.apidata("node_editor_path_pop",space));
    }
    __renderCollection(p, info);
    __freestyleCollection(p, info);
    __modifiersCollection(p, info);
    __geometryCollection(p, info);
    __meshEditCollection(p, info);
    __animationCollection(p, info);
    __libraryCollection(p, info);
    __vseCollection(p, info);
    __particleCollection(p, info);
    __gpCollection(p, info);
    __adCollectionInstall(p, info);
    if (info.parent !== undefined && info.owner === "Object" && info.of === "modifiers") {
      __method(p, "path_from_id", () => "modifiers");
    }
    if (info.of === "materials" && info.parent !== undefined) {
      const parent = info.parent, slots = () => __host.mslots(parent);
      __member(p, "length", () => slots().length);
      __method(p, "values", () => slots().map(__wrap));
      __method(p, "get", function (k, d = null) {
        const all = slots();
        const i = typeof k === "number" ? __index_of(k, all.length) : all.findIndex(h => h !== null && __wrap(h).name === k);
        return i < 0 ? d : __wrap(all[i]);
      });
      __method(p, "pop", (opts = -1) => __wrap(__host.mspop(parent, opts?.index ?? opts)));
      o = __host.hi(p, function (k) {
        if (k === "then" || k === "toJSON") return undefined;
        const i = +k;
        if (Number.isInteger(i) && String(i) === k) {
          const all = slots(), n = __index_of(i, all.length);
          return n < 0 ? undefined : __wrap(all[n]);
        }
        return this.get(k, undefined) ?? undefined;
      }, function (k, v) {
        const i = +k;
        if (!Number.isInteger(i) || String(i) !== k) return __CS.call(this, k);
        __host.msset(parent, i, v === null ? null : v?.__h);
      }, __CD);
    } else {
      o = __host.hi(p, __CG, __CS, __CD);
    }
  }
  else if (info.k === "rec") {
    const p = __proto(info.t);
    o = __host.hi(info.t === "Modifier" ? __modifierRnaProto(p,info.label) : p, __RG, __RS, __RD);
    __hidden(o, "__rna_label", info.label);
  }
  else { throw new TypeError("not a data-block handle"); }
  return __host.cached(0, h, __hidden(o, "__h", h));
}
/* ---- D and C ---- */
let __DH, __CH, __D, __C;
const __DP = {};
__method(__DP, "orphans_purge", function (opts) {
  const o = opts === undefined || opts === null ? {} : opts;
  const do_local = o.do_local_ids === undefined ? true : !!o.do_local_ids;
  const do_linked = o.do_linked_ids === undefined ? true : !!o.do_linked_ids;
  const do_rec = o.do_recursive === undefined ? false : !!o.do_recursive;
  return __host.purge(do_local, do_linked, do_rec);
});
__adData(__DP);
__member(__DP, "_studio_file_generation", () => __host.apidata("file_generation"));
function __dataGet(k) {
  if (k === "then" || k === "toJSON") return undefined;
  const r = __host.get(__DH, k);
  return r === undefined ? undefined : __out(__DH, k, r);
}
function __dataSet(k) { throw __err(TypeError, "bpy.data." + k + " is read-only; change data through its collections (D.objects.new, D.objects.remove, ...)", "RNA_READ_ONLY"); }
function __ray_options(options, depsgraph) {
  if (options && typeof options === "object") { depsgraph = options.depsgraph; options = options.distance; }
  if (depsgraph !== undefined && depsgraph !== null) __adRequireGraph(depsgraph);
  return options;
}
/* C's members are getters on its prototype, so a context an operator makes over C (a context
   override) reads them too. */
const __CP = {};
function __cmember(k, get) { __member(__CP, k, function () { return __adCtxGetter.call(this, k, get); }, function () { throw __err(TypeError, "bpy.context." + k + " is read-only; make an object active with C.view_layer.objects.active = ob", "RNA_READ_ONLY"); }); }
for (const k of ["scene", "view_layer"]) { __cmember(k, function () { const r = __host.get(__CH, k); return r === undefined ? undefined : __out(__CH, k, r); }); }
__cmember("blend_data", function () { return __D; });
__cmember("mode", function () { return __host.get(__CH, "mode"); });
__vseContext(__CP);
__adCtxMembers(__CP);
function __contextGet() { return undefined; }
function __contextSet(k) { throw __err(TypeError, "bpy.context." + k + " is read-only; make an object active with C.view_layer.objects.active = ob", "RNA_READ_ONLY"); }

/* ---- bpy.ops ---- */
const __OM = new Map();
function __nm(v) { return v !== null && typeof v === "object" && v.__h !== undefined ? v.name : v instanceof Set ? Array.from(v, __nm) : Array.isArray(v) ? v.map(__nm) : __unwrap(v); }
function __opargs(what, o) { if (o === undefined || o === null) return {}; if (typeof o !== "object" || Array.isArray(o) || o.__h !== undefined) { throw __err(TypeError, "bpy.ops: " + what + " is an object of named values", "RNA_TYPE"); } return o; }
/* A number with no JSON would reach the operator as null, and null as its default. */
function __finite(k, v) { if (typeof v === "number" && !Number.isFinite(v)) { throw __err(TypeError, "bpy.ops: '" + k + "' is not a finite number", "RNA_VALUE"); } return v; }
function __names(o) { o = __opargs("the arguments", o); const r = {}; for (const k of Object.keys(o)) { if (o[k] !== undefined) { r[k] = __nm(o[k]); } } return JSON.stringify(r, __finite); }
/* A context override names its objects by what they are, not by a name another may share. */
function __ov(v) { return v !== null && typeof v === "object" && v.__h !== undefined ? { __r: v.__h } : Array.isArray(v) ? v.map(__ov) : v; }
function __over(o) { o = __opargs("the context override", o); const r = Object.create(null); for (const k of Object.keys(o)) { const format = k === "image_format" ? __imageFormatScenes.get(o[k]) : undefined; r[k] = format === undefined ? __ov(o[k]) : {__r: format}; } return JSON.stringify(r, __finite); }
function __opwarn(id) { try { const w = __blops_take_warnings(); if (w.length) { __host.warn(id, JSON.stringify(w)); for (let i = 0; i < w.length; i++) { __blops_report_warning(w[i]); } } } catch (e) {} }
function __script_op(id, context, data, kw, override) {
  /* Policy arguments are names; replay arguments preserve RNA identity and JS types. */
  __host.opcheck(id, __names(kw));
  const record = __host.opbegin(data === __D ? id : null);
  let done = false, finished = false, saved = null;
  try {
    if (record) {
      try {
        saved = [JSON.stringify(__record_repeat_arg(kw ?? {})), __native_table_override(context, data, override) ?? "{}"];
      } catch (_) { /* A non-serializable operator invocation can run but cannot be repeated. */ }
    }
    const out = __blops_call(id, context, data, kw, override);
    finished = record && __op_finished(out);
    done = true;
    return out;
  } catch (error) {
    // Blender preserves explicit CANCELLED results; an error report is thrown to the caller
    // after the operator returns. Other exceptions still roll back the operator.
    done = error?.code === "OPERATOR_CANCELLED_WITH_REPORT";
    throw error;
  } finally {
    if (finished && saved !== null) __host.opend(done, id, saved[0], saved[1]);
    else __host.opend(done);
    __opwarn(id);
  }
}
function __op_finished(result) {
  return typeof result === "string" ? result.split("|").includes("FINISHED") : Array.from(result ?? []).includes("FINISHED");
}
function __record_repeat_arg(value) {
  if (value === undefined) return { __undefined: true };
  if (value === null || typeof value === "string" || typeof value === "number" || typeof value === "boolean") return value;
  if (typeof value !== "object") throw new TypeError("unsupported repeat value");
  if (value.__h !== undefined) return { __r: value.__h };
  if (value instanceof Set) return { __set: Array.from(value, __record_repeat_arg) };
  if (Array.isArray(value)) return value.map(__record_repeat_arg);
  const unwrapped = __unwrap(value);
  if (unwrapped !== value) return __record_repeat_arg(unwrapped);
  if (Object.getPrototypeOf(value) !== Object.prototype && Object.getPrototypeOf(value) !== null) {
    throw new TypeError("unsupported repeat object");
  }
  return { __dict: Object.entries(value).map(([key, item]) => [key, __record_repeat_arg(item)]) };
}
function __restore_repeat_arg(value) {
  if (value === null || typeof value !== "object") return value;
  if (Array.isArray(value)) return value.map(__restore_repeat_arg);
  if (Object.hasOwn(value, "__r")) return __wrap(value.__r);
  if (Object.hasOwn(value, "__set")) return new Set(value.__set.map(__restore_repeat_arg));
  if (Object.hasOwn(value, "__undefined")) return undefined;
  return Object.fromEntries(value.__dict.map(([key, item]) => [key, __restore_repeat_arg(item)]));
}
function __script_repeat_context(value) {
  if (value === null || typeof value !== "object") return value;
  if (Array.isArray(value)) return value.map(__script_repeat_context);
  if (Object.keys(value).length === 1 && Object.hasOwn(value, "__r")) return __wrap(value.__r);
  return Object.fromEntries(Object.entries(value).map(([key, item]) => [key, __script_repeat_context(item)]));
}
function __repeat_script(id, args, override_json) {
  const redo = id === "ed.undo_redo";
  if (redo ? args !== "{}" : id !== "screen.repeat_last" && id !== "screen.repeat_history") return null;
  const last = __host.opredo_script_begin(override_json, id, args);
  if (!last) return null;
  if (last.cancelled) return ["CANCELLED"];
  if (!redo) __host.opbegin(null);
  let finished = false;
  try {
    const context = __script_repeat_context(last.context);
    if (last.python && __host.pyregistered(last.id)) {
      finished = __op_finished(__host.pyinvoke(last.id, JSON.stringify(last.arguments), __over(context)));
    } else if (!last.python && __blops_has(last.id)) {
      const properties = __restore_repeat_arg(last.arguments);
      if (__script_poll(last.id, __C, __D, context)) finished = __op_finished(__script_op(last.id, __C, __D, properties, context));
    } else {
      __host.warn(last.id, JSON.stringify(["The script operator is no longer registered"]), true);
    }
    return [finished && id !== "screen.repeat_last" ? "FINISHED" : "CANCELLED"];
  } finally {
    if (redo) __host.opredo_script_end(finished);
    else __host.opend(finished, last.id, JSON.stringify(last.arguments), JSON.stringify(last.context), last.python);
  }
}
function __script_poll(id, context, data, override) {
  try { __host.opcheck(id, null, true); } catch (e) { return false; }
  return __blops_poll(id, context, data, override);
}
function __baku_native_required(feature) {
  throw __err(TypeError, feature + " is not implemented by the daemon", "RNA_TYPE");
}
/* The one file operator that is a session command here. The policy check refuses it as it would
   the operator: a rollback probe, a program the file carries. Operators that replace the document
   stay refused: ba.session is the only way to open or reset a file. */
const __SESSION_OP = "wm.save_as_mainfile";
function __session_op(id, kw) {
  __host.opcheck(id, __names(kw));
  return __baku_native_compat()({ data: __D, context: __C, ops: __ops }, ba)["ops." + id](kw ?? {});
}
function __session_poll(id) {
  try { __host.opcheck(id, null, true); return true; } catch (e) { return false; }
}
const __OPCTX = new Set(["INVOKE", "EXEC"].flatMap(function (k) { return ["DEFAULT", "REGION_WIN", "REGION_CHANNELS", "REGION_PREVIEW", "AREA", "SCREEN"].map(function (r) { return k + "_" + r; }); }));
function __opfn(id) {
  const valid = id === id.trim() && /^[a-z][a-z0-9_]*\.[a-z][a-z0-9_]*$/i.test(id);
  const f = function (kw, override) {
    if (!valid) throw __err(TypeError, "operator must be a 'category.name' identifier", "RNA_TYPE");
    /* bpy's positional arguments: an execution context, then the undo flag. */
    if (typeof kw === "string") {
      if (!__OPCTX.has(kw)) throw __err(TypeError, 'expected a string enum in ' + [...__OPCTX].join(", ") + ', not "' + kw + '"', "RNA_TYPE");
      const at = typeof override === "boolean" ? 2 : 1;
      override = Object.assign({ operator_context: kw }, arguments[at + 1] ?? {});
      kw = arguments[at];
    }
    override = __adActiveOverride(override);
    __host.pyoff(id, false, kw?.filepath, kw?.module);
    if (__host.pyregistered(id)) return __host.pyinvoke(id, __names(kw), override == null ? null : __over(override));
    if (__host.hasop(id)) {
      const args = __names(kw), context = override === undefined || override === null ? null : __over(override);
      const repeated = __repeat_script(id, args, context);
      if (repeated !== null) return repeated;
      return __after_xr_op(id,__host.op(id, args, context),context);
    }
    if (__blops_has(id)) return __script_op(id, __C, __D, kw, override);
    if (id === __SESSION_OP) return __session_op(id, kw);
    if (__baku_native_operator?.(id)) return __baku_native_required("bpy.ops." + id);
    return __host.op(id, __names(kw), override === undefined || override === null ? null : __over(override));
  };
  f.poll = function (override) {
    if (valid && __host.pyoff(id, true)) return false;
    if (valid && __host.pyregistered(id)) return __host.pyinvoke(id, null, override == null ? null : __over(override));
    if (valid && __host.hasop(id)) {
      override = __adActiveOverride(override);
      return __host.op(id, null, override === undefined || override === null ? null : __over(override));
    }
    if (valid && __blops_has(id)) {
      return __script_poll(id, __C, __D, __adActiveOverride(override));
    }
    if (valid && id === __SESSION_OP) return __session_poll(id);
    if (valid && __baku_native_operator?.(id)) return __baku_native_required("bpy.ops." + id);
    if (valid && __host.knownop(id)) return false;
    throw __err(ReferenceError, 'Polling operator "bpy.ops.' + id + '" error, could not be found', "RNA_TYPE");
  };
  return f;
}
/* Native bodies use this run's data and context, with optional explicit object targets. */
function __native_table_override(context, data, override) {
  if (data !== undefined && data !== null && data !== __D) {
    throw __err(TypeError, "bl_ops: native operators require this run's bpy.data", "RNA_TYPE");
  }
  if (context === undefined || context === null || context === __C) {
    return override === undefined || override === null ? null : __over(override);
  }
  const scope = __opargs("the context", context);
  const proto = Object.getPrototypeOf(scope);
  if (proto !== __C && proto !== Object.prototype && proto !== null) {
    throw __err(TypeError, "bl_ops: native operators require this run's bpy.context or explicit object targets", "RNA_TYPE");
  }
  const targets = Object.create(null);
  for (const key of Object.getOwnPropertyNames(scope)) { targets[key] = scope[key]; }
  return __over(Object.assign(targets, __opargs("the context override", override)));
}
/* The operator table a program imports uses the same native priority as bpy.ops. */
function __table_has(id) { return __host.pyregistered(id) || __host.hasop(id) || __blops_has(id) || id === __SESSION_OP || (__baku_native_operator?.(id) ?? false); }
function __table_call(id, context, data, kw, override) {
  __host.pyoff(id, false, kw?.filepath, kw?.module);
  if (__host.pyregistered(id)) return __host.pyinvoke(id, __names(kw), __native_table_override(context, data, override));
  if (__host.hasop(id)) {
    const args = __names(kw), targets = __native_table_override(context, data, override);
    const repeated = __repeat_script(id, args, targets);
    if (repeated !== null) return repeated;
    return __after_xr_op(id,__host.op(id, args, targets),targets);
  }
  if (!__blops_has(id)) {
    if (id === __SESSION_OP) return __session_op(id, kw);
    if (__baku_native_operator?.(id)) return __baku_native_required("bpy.ops." + id);
    return __blops_call(id, context, data, kw, override);
  }
  return __script_op(id, context === undefined || context === null ? __C : context, data === undefined || data === null ? __D : data, kw, override);
}
function __table_poll(id, context, data, override, args) {
  if (__host.pyoff(id, true, args?.filepath, args?.module)) return false;
  if (__host.pyregistered(id)) return __host.pyinvoke(id, null, __native_table_override(context, data, override));
  if (__host.hasop(id)) {
    let targets;
    try { targets = __native_table_override(context, data, override); } catch (e) { return false; }
    return __host.op(id, null, targets);
  }
  if (!__blops_has(id)) {
    if (id === __SESSION_OP) return __session_poll(id);
    if (__baku_native_operator?.(id)) return __baku_native_required("bpy.ops." + id);
    return __blops_poll(id, context, data, override);
  }
  return __script_poll(id, context === undefined || context === null ? __C : context, data === undefined || data === null ? __D : data, override);
}
function __opmod(m) { let o = __OM.get(m); if (o === undefined) { const fns = new Map(); o = __host.hi(Object.prototype, function (n) { if (n === "then" || n === "toJSON") return undefined; let f = fns.get(n); if (f === undefined) { f = __opfn(m + "." + n); fns.set(n, f); } return f; }, undefined); __OM.set(m, o); } return o; }
let __ops;
function __operatorGet(m) { return m === "then" || m === "toJSON" ? undefined : __opmod(m); }

/* ---- bpy.path ---- */
function __path_error(message) { return __err(TypeError, message, "RNA_TYPE"); }
function __path_str(fn, name, value) { if (typeof value !== "string") { throw __path_error("bpy.path." + fn + "(): " + name + " must be a string"); } return value; }
function __slashes(p) { return __host.windows ? p.replace(/\\/g, "/") : p; }
function __native(p) { return __host.windows ? p.replace(/\//g, "\\") : p; }
function __path_split(p) { p = __slashes(p); const i = p.lastIndexOf("/") + 1; const head = p.slice(0, i); return [head !== "" && !/^\/+$/.test(head) ? head.replace(/\/+$/, "") : head, p.slice(i)]; }
function __path_join(a, b) { if (b.startsWith("/")) { return b; } return a === "" || a.endsWith("/") ? a + b : a + "/" + b; }
function __path_norm(p) { p = __slashes(p); if (p === "") { return "."; } const root = p.startsWith("///") ? "/" : p.startsWith("//") ? "//" : p.startsWith("/") ? "/" : ""; const comps = []; for (const comp of p.slice(root.length).split("/")) { if (comp === "" || comp === ".") { continue; } if (comp !== ".." || (root === "" && comps.length === 0) || (comps.length > 0 && comps[comps.length - 1] === "..")) { comps.push(comp); } else if (comps.length > 0) { comps.pop(); } } return root + comps.join("/") || "."; }
function __path_splitext(p) { const sep = p.lastIndexOf("/"); const dot = p.lastIndexOf("."); if (dot > sep) { for (let i = sep + 1; i < dot; i++) { if (p.charAt(i) !== ".") { return [p.slice(0, dot), p.slice(dot)]; } } } return [p, ""]; }
function __path_abs(p) { p = __slashes(p); return __path_norm(p.startsWith("/") || /^[a-zA-Z]:\//.test(p) ? p : __path_join(__slashes(__host.cwd()), p)); }
function __path_relative(path, start) {
  if (path === "") { throw __path_error("bpy.path.relpath(): no path specified"); }
  const from = __path_abs(start).split("/").filter((c) => c !== "");
  const to = __path_abs(path).split("/").filter((c) => c !== "");
  let i = 0;
  while (i < from.length && i < to.length && from[i] === to[i]) { i++; }
  const parts = [];
  for (let n = i; n < from.length; n++) { parts.push(".."); }
  for (let n = i; n < to.length; n++) { parts.push(to[n]); }
  return parts.length === 0 ? "." : __native(parts.join("/"));
}
const __PATH_DIRTY = /[\u0000-\u002c\u002e\u002f\u003a-\u0040\u005b-\u005e\u0060\u007b-\u00fe]/g;
const __path_literals = [[":","_colon_"],["+","_plus_"],["/","_slash_"]];
function __path_clean_utf8(s) {
  return s.replace(/[\ud800-\udbff][\udc00-\udfff]|[\ud800-\udfff]/g, c => c.length === 2 ? c : "?");
}
function __path_title(s) {
  let prev = false, result = "";
  for (const ch of s) {
    const up = ch.toUpperCase(), low = ch.toLowerCase();
    result += prev ? low : up;
    prev = up !== low;
  }
  return result;
}
const __path = {
  abspath(path, opts) {
    const o = opts === undefined || opts === null ? {} : opts;
    path = __path_str("abspath", "path", path);
    if (path.slice(0, 2) !== "//") { return path; }
    /* A path a library stores is relative to the library's own file. */
    const lib = o.library === undefined || o.library === null ? null : __path.abspath(String(o.library.filepath));
    const start = lib !== null ? __path_split(lib)[0] : o.start === undefined || o.start === null ? __path_split(__D.filepath)[0] : __path_str("abspath", "start", o.start);
    const tail = __slashes(path.slice(2)).replace(/^\/+/, "");
    return start === "" ? tail : __native(__path_join(__slashes(start), tail));
  },
  relpath(path, opts) {
    const o = opts === undefined || opts === null ? {} : opts;
    path = __path_str("relpath", "path", path);
    if (path.slice(0, 2) === "//") { return path; }
    const start = o.start === undefined || o.start === null ? __path_split(__D.filepath)[0] : __path_str("relpath", "start", o.start);
    return "//" + __path_relative(path, start);
  },
  basename(path) { path = __path_str("basename", "path", path); return __path_split(path.slice(0, 2) === "//" ? path.slice(2) : path)[1]; },
  clean_name(name, opts = {}) {
    name = __path_str("clean_name", "name", name);
    const replace = opts?.replace ?? "_";
    if (typeof replace !== "string" || replace.length !== 1 || replace.charCodeAt(0) > 255) {
      throw __path_error("bpy.path.clean_name(): replace must be a single byte character");
    }
    return name.replace(__PATH_DIRTY, () => replace);
  },
  display_name(name, opts = {}) {
    name = __path_str("display_name", "name", name);
    if (opts?.has_ext !== false) name = __path_splitext(__path.basename(name))[0];
    for (const [text, literal] of __path_literals) name = name.split(literal).join(text);
    name = name.replace(/_/g, " ").replace(/^ +/, "");
    if (opts?.title_case !== false && name === name.toLowerCase()) name = __path_title(name);
    return __path_clean_utf8(name);
  },
  display_name_from_filepath(name) {
    return __path_clean_utf8(__path_splitext(__path.basename(__path_str("display_name_from_filepath", "name", name)))[0]);
  },
  display_name_to_filepath(name) {
    name = __path_str("display_name_to_filepath", "name", name);
    for (const [text, literal] of __path_literals) name = name.split(text).join(literal);
    return name;
  },
  resolve_ncase(path) { return __host.resolveNcase(__path_str("resolve_ncase", "path", path)); },
  reduce_dirs(dirs) {
    const normalized = [...new Set(Array.from(dirs, d => __path_abs(__path_str("reduce_dirs", "directory", d))))];
    normalized.sort((a,b) => a.length - b.length);
    const kept = [];
    for (const dir of normalized) if (!kept.some(parent => __path.is_subdir(dir, parent))) kept.push(dir);
    return kept.map(__native);
  },
  extensions_image: new Set(".png .tga .bmp .jpg .jpeg .sgi .rgb .rgba .tif .tiff .tx .avif .jp2 .j2c .hdr .dds .dpx .cin .exr .psd .pdd .psb .webp".split(" ")),
  extensions_movie: new Set(".avi .flc .mov .movie .mp4 .m4v .m2v .m2t .m2ts .mts .ts .mv .avs .wmv .ogv .ogg .r3d .dv .mpeg .mpg .mpg2 .vob .mkv .flv .divx .xvid .mxf .webm .gif".split(" ")),
  extensions_audio: new Set(".wav .ogg .oga .mp3 .mp2 .ac3 .aac .flac .wma .eac3 .aif .aiff .m4a .mka .opus".split(" ")),
  ensure_ext(filepath, ext, opts) { const o = opts === undefined || opts === null ? {} : opts; filepath = __path_str("ensure_ext", "filepath", filepath); ext = __path_str("ensure_ext", "ext", ext); const tail = filepath.slice(-ext.length); return (o.case_sensitive ? tail.endsWith(ext) : tail.toLowerCase().endsWith(ext.toLowerCase())) ? filepath : filepath + ext; },
  is_subdir(path, directory) { path = __path_norm(__path_str("is_subdir", "path", path)); directory = __path_norm(__path_str("is_subdir", "directory", directory)); return path.length > directory.length && path.startsWith(directory.replace(/\/+$/, "") + "/"); },
  native_pathsep(path) { path = __path_str("native_pathsep", "path", path); if (!__host.windows) { return path.replace(/\\/g, "/"); } return path.startsWith("//") ? "//" + __native(path.slice(2)) : __native(path); },
};

function __after_xr_op(id, result, targets) {
  if (id==="wm.xr_session_toggle" && __xr("is_running")) {
    try {
      __host.pyxrstart(targets);
      for(const callback of [...__app.handlers.xr_session_start_pre]) callback(null);
    } finally {
      __xr("begin");
    }
  }
  return result;
}

const __app = Object.create(null);
for (const [name, value] of Object.entries({
  version: Object.freeze([5, 3, 1]), version_string: "5.3.1", autoexec: false,
  build_options: Object.freeze({fluid: true, openvdb: true, get xr_openxr(){return __host.xr_supported;}}),
  handlers: Object.freeze({xr_session_start_pre:[],persistent:f=>f}),
})) {
  Object.defineProperty(__app, name, {value, enumerable: true});
}
Object.defineProperty(__app, "background", {get: () => __host.apidata("background"), enumerable: true});
Object.defineProperty(__app, "debug_value", {
  get: () => __host.apidata("debug_value"),
  set: value => __host.apidata("debug_value", value),
  enumerable: true,
});
Object.defineProperty(__app, "tempdir", {get: () => __host.tempdir(), enumerable: true});
Object.freeze(__app);
const __typeSchema = new Map();
const __typePrototype = Object.freeze({
  Bone: Object.freeze({
    AxisRollFromMatrix: __apiAxisRollFromMatrix, MatrixFromAxisRoll: __apiMatrixFromAxisRoll,
    get bl_rna() { return __adMeta("Bone"); },
  }),
  keys() { return __host.apidatameta("type_names"); },
});
let __types;
function __lookupType(name) {
  if (typeof name !== "string" || name === "then" || name === "toJSON") return undefined;
  if (Object.hasOwn(__xrTypes,name)) return __xrTypes[name];
  if (__typeSchema.has(name)) return __typeSchema.get(name);
  if (!__host.apidatameta("type_exists", name)) return undefined;
  const type = Object.freeze({ get bl_rna() { return __adMeta(name); } });
  __typeSchema.set(name, type);
  return type;
}
const __utils = Object.freeze({
  registered_panels: (override) => override===undefined?__host.pypanels():__host.pypanels(__over(override)),
  python_draw_spaces: () => __host.pydraw(),
  python_draw: (space, view, context) => __host.pydraw(space, view, __over(context)),
  python_addons: () => __host.pyaddons(),
  console_history: space => __host.pyconsole(space?.__h),
});
/* The interface runtime's record packing and RNA metadata. */
function __ui_pack(tree) { return __host.uipack(tree); }
function __ui_presets(dir) { return __host.uipresets(dir); }
function __ui_meta(type) { return __host.uimeta(type); }
function __ui_region_categories(region, categories) { return __host.uicategories(region, categories); }
function __fsGet(k) {
  if (k === "then" || k === "toJSON") return undefined;
  throw new TypeError("fs has no member '" + k + "': its methods are " + Object.keys(this).map((m) => "fs." + m).join(", ") + (/append/i.test(String(k)) ? "; append: fs.write(p, (fs.exists(p) ? fs.read(p) : '') + text)" : ""));
}
function __initialize_bpy(rna, fs) {
  // Copy the run's host functions; reassigning a global must not redirect RNA.
  __host = Object.freeze({...rna});
  __host.cached(0xffffffff, 2, __wrapUncached);
  __wrap = __host.wrap;
  __host.global("__wrap", __wrap);
  __DH = __host.root(0);
  __CH = __host.root(1);
  __D = __host.hi(__DP, __dataGet, __dataSet);
  __C = __host.hi(__CP, __contextGet, __contextSet);
  __ops = __host.hi(Object.prototype, __operatorGet, undefined);
  __types = __host.hi(__typePrototype, __lookupType);
  __blops_bind({ data: __D, context: __C, ops: __ops, app: __app, get path() { return __path; } });
  const boundFs = __host.hi(Object.prototype, __fsGet);
  for (const k of Object.keys(fs)) Object.defineProperty(boundFs, k, { value: fs[k], enumerable: true });
  __host.global("fs", boundFs);
  return Object.freeze({ data: __D, context: __C, ops: __ops, path: __path, app: __app, types: __types, utils: __utils });
}
export { __D as data, __C as context, __ops as ops, __path as path, __app as app, __types as types, __utils as utils, __table_has, __table_call, __table_poll, __ui_pack, __ui_meta, __ui_presets, __ui_region_categories, __track_origins, __wrap };
export default __initialize_bpy(__rna, fs);
