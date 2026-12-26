/* bpy on the document engine: D (bpy.data), C (bpy.context), bpy.ops and bpy.path over the
 * __rna host functions. A data-block or record is one object for the run (ob === D.objects.get(ob.name));
 * its properties are read from the document at each read and written through the engine, which
 * refuses a bad write with a code (RNA_LINKED, RNA_DRIVEN, RNA_RANGE, RNA_VALUE, RNA_READ_ONLY,
 * RNA_REMOVED) before the document changes. */
import { Vector as __Vector, Matrix as __Matrix, Euler as __Euler, Quaternion as __Quaternion, Color as __Color } from "mathutils";
import { bind as __blops_bind, has as __blops_has, poll as __blops_poll, call as __blops_call, warnings as __blops_take_warnings, report_warning as __blops_report_warning } from "bl_ops";

function __err(Type, message, code) { const e = new Type(message); e.code = code; return e; }
function __fixed(name) { return function () { throw new TypeError("cannot overwrite member '" + name + "'"); }; }
function __method(p, name, fn) { Object.defineProperty(p, name, { configurable: true, get() { return fn; }, set: __fixed(name) }); }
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
function __idprop_set(h, key, v) {
  if (v?.__temporary_mesh || v?.__eval) {
    throw __err(TypeError, "an ID property cannot refer to a temporary or evaluated data-block", "RNA_TYPE");
  }
  if (v !== null && typeof v === "object" && __WC.get(v.__h) === v) {
    __host.ps(h, key, undefined, v.__h);
  } else {
    __host.ps(h, key, v?.__h === undefined ? __unwrap(v) : v);
  }
}
function __idprop_get(h, key) {
  const result = __host.pg(h, key);
  return result?.[0] ? __wrap(result[1]) : result?.[1];
}

/* ---- live vectors: ob.location.x = 1 writes the document ---- */
/* The host functions as this module found them: a program that replaces the global, or a
   member of it, changes nothing here. */
const __host = Object.freeze({...__rna});
const __KINDS = { location: "v", scale: "v", translation: "v", rotation: "v", relative_offset_displace: "v", constant_offset_displace: "v", delta_location: "v", delta_scale: "v", head: "v", tail: "v", instance_offset: "v", rotation_euler: "u", delta_rotation_euler: "u", rotation_quaternion: "q", color: "k", diffuse_color: "k" };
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
    const mode = function (self) { const m = __host.get(self.__o, "rotation_mode"); return __EORDERS.indexOf(m) >= 0 ? m : undefined; };
    Object.defineProperty(p, "order", { configurable: true, get() { return mode(this) || "XYZ"; }, set(o) { if (__EORDERS.indexOf(o) < 0) { throw new Error("euler.order: invalid euler order '" + o + "'"); } __host.set(this.__o, "rotation_mode", o); } });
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
function __object_location(h) {
  const other = __host.obloc(h, -2);
  if (other !== undefined) return other;
  if (__LOCATION === undefined) {
    const p = Object.create(__vec_proto(3, "v"));
    __hidden(p, "toArray", function () { return __host.obloc(this.__o); });
    for (const [key, i] of [[0, 0], [1, 1], [2, 2], ["x", 0], ["y", 1], ["z", 2], ["r", 0], ["g", 1], ["b", 2]]) {
      Object.defineProperty(p, key, { get() { return __host.obloc(this.__o, i); }, set(v) { __seti(this, i, v); } });
    }
    __LOCATION = p;
  }
  return __live_vector(h, "location", __LOCATION);
}
function __custom_vec(len, sub, get, set) {
  const v = Object.create(__vec_proto(len, sub));
  __hidden(v, "__get", get);
  if (set !== undefined) __hidden(v, "__set", set);
  return Object.preventExtensions(v);
}
function __out(h, key, r) {
  if (r === null || r === undefined || typeof r !== "object") return r;
  if (r.__r !== undefined) {
    const item=__wrap(r.__r);
    if (item?.__type === "FieldSettings" && (key === "collision" || key === "settings")) {
      return __sub(r.__r, "collision_settings", "FieldSettings");
    }
    return item?.__type === "CurveMapping" ? __curveMapping(r.__r) : item;
  }
  if (r.__rna_subrecord === true) return __sub(h, key, __host.info(h).t);
  if (Array.isArray(r) && r.length > 0 && (typeof r[0] === "number" || typeof r[0] === "boolean")) {
    if (r.length === 16 && __leaf(key).startsWith("matrix")) { return __Matrix.__owned(() => __Matrix(__host.get(h, key)).m, (a) => __host.set(h, key, Array.from(a)), 4); }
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
const __SC = new Map();
function __sub(h, prefix, type) {
  const id = h + ":" + prefix; let o = __SC.get(id); if (o !== undefined) return o;
  const sub_proto = {}, cycle = __CYCLES_SUBS[type]?.[prefix];
  __adSub(sub_proto, h, prefix, type);
  if (type === "Image" && prefix === "colorspace_settings") {
    __member(sub_proto, "is_data", function () { return __host.get(h, "colorspace_settings.name") === "Non-Color"; });
  }
  if (cycle !== undefined) {
    __adRna(sub_proto, cycle);
    __method(sub_proto, "toString", () => "<" + cycle + ">");
  }
  __method(sub_proto, "path_from_id", function (k) {
    if (k === undefined || k === null) return prefix;
    const key = prefix + "." + String(k?.property ?? k);
    if (!__host.has(h, key)) throw __err(TypeError, key + " not found", "RNA_TYPE");
    return key;
  });
  __method(sub_proto, "is_property_set", function (k) {
    const key = String(k);
    if (cycle !== undefined) return __host.acycles(h, prefix, key, undefined, true);
    return __host.has(h, prefix + "." + key);
  });
  if (prefix === "dof" || prefix === "render" || cycle !== undefined) {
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
  o = __host.hi(sub_proto, function (k) {
    if (k === "then" || k === "toJSON") return undefined;
    if (prefix === "render" && k === "image_settings") return __sub(h, "render.image_settings", type);
    if (prefix === "render" && k === "motion_blur_shutter_curve") return __curveMapping(h, "AUTO", "render.motion_blur_shutter_curve");
    if (prefix === "render" && k === "bake") return __sub(h, "render.bake", type);
    if (prefix === "color" && k === "custom") return __sub(h, "color.custom", type);
    const r = __host.get(h, prefix + "." + k);
    return r === undefined && cycle !== undefined ? __host.acycles(h, prefix, k) : __out(h, prefix + "." + k, r);
  }, function (k, v) {
    const path = prefix + "." + k;
    if (__host.has(h, path)) { __host.set(h, path, __unwrap(v)); return; }
    if (cycle !== undefined) { __host.acycles(h, prefix, k, __unwrap(v)); return; }
    throw __err(TypeError, "'" + type + "." + path + "' is not a property this engine writes", "RNA_TYPE");
  });
  __SC.set(id, o); return o;
}
const __RG = function (k) {
  if (k === "then" || k === "toJSON") return undefined;
  const type = this.__type;
  if (type === "Object") {
    if (k === "type") return __host.obtype(this.__h);
    if (k === "location") return __object_location(this.__h);
    if (k === "data") return __wrap(__host.obdata(this.__h));
  } else if (type === "Mesh" && k === "name") {
    return __host.obname(this.__h);
  }
  const subs = this.__subs, cycles = __CYCLES_SUBS[type];
  if (subs?.includes(k) || (cycles !== undefined && Object.hasOwn(cycles, k))) return __sub(this.__h, k, type);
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
  if (computed && this.__type.endsWith("Modifier") && this.type === "NODES") {
    throw __err(TypeError, "Nodes modifiers do not support custom properties. To set an interface input, use mod.properties.inputs[id].value.", "RNA_TYPE");
  }
  if (__host.has(this.__h, k)) {
    if (k === "matrix_parent_inverse" || (k === "inverse_matrix" && this.__type === "Constraint" && this.type === "CHILD_OF")) {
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
__method(__SB, "copy", function () { return __wrap(__host.copyid(this.__h)); });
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
function __collection_protocol(p) {
  const add = (name, f) => { if (!(name in p)) __method(p, name, f); };
  add("get", function (k, d = null) {
    const i = typeof k === "number" ? __index_of(k, this.length) : this.find(String(k));
    return i < 0 ? d : this[i];
  });
  add("at", function (i) { return this.get(i); });
  add("values", function () { return Array.from(this); });
  add("keys", function () {
    const out = [];
    for (const item of this) { if (typeof item?.name === "string") out.push(item.name); }
    return out;
  });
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
function __indexed_view(proto, get_len, make_item) {
  if (!("length" in proto)) __member(proto, "length", get_len);
  __method(proto, Symbol.iterator, function () { return __iter(get_len(), make_item); });
  __collection_protocol(proto);
  return __host.hi(proto, function (k) {
    if (k === "then" || k === "toJSON") return undefined;
    const idx = __index_of(k, get_len());
    return idx < 0 ? undefined : make_item(idx);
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
  const row = Object.create(proto);
  row.index = i;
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
function __elements(mesh, name) {
  const p = {}, h = mesh.__h;
  const len = () => __host.mlen(h, name);
  __member(p, "length", len);
  if (name === "vertices") __method(p, "add", function (count) { __apiMeshCall(h, "add_vertices", count?.count ?? count); });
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
function __typedValue(value, type) {
  if (type) __adRna(value, type);
  return value;
}
function __attribute(mesh, row) {
  const [name, domain, data_type] = row;
  const elements = { POINT: "vertices", EDGE: "edges", FACE: "polygons", CORNER: "loops" }[domain];
  const coll = "attributes." + name;
  const p = {};
  __member(p, "length", function () { return __host.mlen(mesh.__h, elements); });
  __method(p, "foreach_get", function (attr, arr) { __mesh_foreach(mesh, coll, attr, arr, false); });
  __method(p, "foreach_set", function (attr, arr) { __mesh_foreach(mesh, coll, attr, arr, true); });
  const data = __indexed_view(p, () => __host.mlen(mesh.__h, elements), (i) => {
    const item = __typedValue({}, __rnaAttributeValue[data_type]);
    if (data_type === "FLOAT_COLOR" || data_type === "BYTE_COLOR") {
      const vec = (field) => () => __custom_vec(4, undefined, () => __host.mget(mesh.__h, coll, field, i), (a) => __host.mset(mesh.__h, coll, field, i, a));
      __member(item, "color", vec("color"), function (v) { __host.mset(mesh.__h, coll, "color", i, __unwrap(v)); });
      __member(item, "color_srgb", vec("color_srgb"), function (v) { __host.mset(mesh.__h, coll, "color_srgb", i, __unwrap(v)); });
    } else if (data_type === "FLOAT_VECTOR") {
      __member(item, "vector", function () { return __custom_vec(3, "v", () => __host.mget(mesh.__h, coll, "vector", i), (a) => __host.mset(mesh.__h, coll, "vector", i, a)); }, function (v) { __host.mset(mesh.__h, coll, "vector", i, __unwrap(v)); });
    } else if (data_type === "FLOAT2") {
      __member(item, "vector", function () { return __custom_vec(2, "v", () => __host.mget(mesh.__h, coll, "vector", i), (a) => __host.mset(mesh.__h, coll, "vector", i, a)); }, function (v) { __host.mset(mesh.__h, coll, "vector", i, __unwrap(v)); });
    } else if (data_type === "QUATERNION") {
      __member(item, "value", function () { return __custom_vec(4, "q", () => __host.mget(mesh.__h, coll, "value", i), (a) => __host.mset(mesh.__h, coll, "value", i, a)); }, function (v) { __host.mset(mesh.__h, coll, "value", i, __unwrap(v)); });
    } else {
      __member(item, "value", function () { return __host.mget(mesh.__h, coll, "value", i); }, function (v) { __host.mset(mesh.__h, coll, "value", i, __unwrap(v)); });
    }
    return item;
  });
  return { name, domain, data_type, data };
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
let __WORLD_MATRIX;
function __world_matrix_proto() {
  if (__WORLD_MATRIX !== undefined) return __WORLD_MATRIX;
  const matrix = Object.create(__Matrix.prototype);
  Object.defineProperty(matrix, "m", { get() { return new Float32Array(__host.obmat(this.__owner).buffer); } });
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
        get() { return this.__matrix.n === 4 ? __host.obmat(this.__matrix.__owner, 4 * j + i) : this.v[j]; },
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
  __WORLD_MATRIX = matrix;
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
  __member(p, "name", function () { return __host.obname(this.__h); }, function (name) { __RS.call(this, "name", name, false); });
  __member(p, "matrix_world", function () {
    const h = this.__h, nonfinite = __host.obmat(h, true);
    if (nonfinite !== undefined) return nonfinite;
    const matrix = Object.create(__world_matrix_proto());
    matrix.n = 4;
    return __hidden(matrix, "__owner", h);
  }, function (value) { __RS.call(this, "matrix_world", value, false); });
  __method(p, "select_set", function (state) { __host.sel(this.__h, !!state); });
  __method(p, "select_get", function () { return __host.selget(this.__h); });
  __member(p, "dimensions", function () { return __dimensions_view(this); },
    function (v) { __set_dimensions(this, __unwrap(v), !!this.__eval); });
  __member(p, "bound_box", function () { return __host.obbb(this.__h, false); });
  __member(p, "light_linking", function () {
    const h = this.__h, settings = {};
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
  __member(p, "material_slots", function () { const ob = this; return __array_collection(__host.mslots(ob.__h).map((e, i) => { const slot = {}; __member(slot, "material", function () { const now = __host.mslots(ob.__h)[i]; return now === null || now === undefined ? null : __wrap(now); }, function (m) { __host.msset(ob.__h, i, m === null ? null : m === undefined ? undefined : m.__h); }); __member(slot, "name", function () { const m = this.material; return m === null ? "" : m.name; }); __member(slot, "link", function () { return __host.mslink(ob.__h, i); }, function (v) { __host.mslink(ob.__h, i, String(v)); }); return slot; })); });
  __member(p, "active_material", function () { const slots = __host.mslots(this.__h); if (slots.length === 0) return null; const e = slots[Math.min(Math.max(__host.get(this.__h, "active_material_index") || 0, 0), slots.length - 1)]; return e === null || e === undefined ? null : __wrap(e); }, function (m) { const slots = __host.mslots(this.__h); const h = m === null ? null : m === undefined ? undefined : m.__h; if (slots.length === 0) { __host.msset(this.__h, null, h); return; } __host.msset(this.__h, Math.min(Math.max(__host.get(this.__h, "active_material_index") || 0, 0), slots.length - 1), h); });
}
function __text_members(p) {
  __method(p, "as_string", function () { return __host.text(this.__h); });
  __method(p, "clear", function () { __host.settext(this.__h, ""); });
}
function __nodetree_members(p, type) {
  __member(p, "interface", function () {
    if ((type === "NodeTree" || type === "GeometryNodeTree") && __host.geoInterface(this.__h)) return __geometryInterface(this);
    const tree = this, iface = __geometryInterfaceMetadata({}, tree);
    __member(iface, "items_tree", function () { return __wrap(__host.get(tree.__h, "interface_items").__r); });
    __method(iface, "new_socket", function (name, opts) {
      let nm = name, o = opts === undefined || opts === null ? {} : opts;
      if (name !== null && typeof name === "object" && !Array.isArray(name)) { o = name; nm = o.name; }
      const in_out = o.in_out === undefined ? "INPUT" : String(o.in_out);
      const socket_type = o.socket_type === undefined ? "NodeSocketFloat" : String(o.socket_type);
      const description = o.description === undefined ? "" : String(o.description);
      return __host.ntsock(tree.__h, String(nm), in_out, socket_type, description);
    });
    return iface;
  });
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
function __curves_members(p) {
  __member(p, "attributes", function () {
    const cv = this, list = [];
    __method(list, "new", function (...args) {
      const [name, type, domain] = __attr_args("attributes", args, ["name", "type", "domain"]);
      const nm = __attr_name("attributes", name, undefined);
      const ty = __attr_choice("attributes", "type", type, ["FLOAT", "FLOAT2", "FLOAT_VECTOR", "FLOAT_COLOR"]);
      const dom = __attr_choice("attributes", "domain", domain, ["POINT", "CURVE"]);
      const width = { FLOAT: 1, FLOAT2: 2, FLOAT_VECTOR: 3, FLOAT_COLOR: 4 }[ty];
      __host.cvattrnew(cv.__h, nm, ty, dom);
      return { name: nm, domain: dom, data_type: ty, data: __curves_attr_view(cv, nm, dom, width, width === 1 ? "value" : "vector") };
    });
    return list;
  });
}
const __EBC = new Map();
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
  const known = __EBC.get(h); if (known !== undefined) return known;
  __host.info(h);
  const o = Object.create(__EBP);
  __hidden(o, "__h", h);
  __EBC.set(h, o);
  return o;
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
    __method(mapping, "update", () => {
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
    __method(mapping, "initialize", () => {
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
  else if (type === "Node") __node_members(p);
  else if (type === "NodeSocket") __member(p, "links", function () {
    const ref = __host.get(this.__h, "links");
    return __wrap(ref.__r).values();
  });
  else if (type === "NodeTree" || type === "ShaderNodeTree" || type === "CompositorNodeTree" || type === "GeometryNodeTree" || type === "TextureNodeTree") __nodetree_members(p, type);
  else if (type === "Curves") __curves_members(p);
  else if (type === "Spline") __spline_members(p);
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
const __CG = function (k) { if (k === "then" || k === "toJSON") return undefined; const n = +k; const e = Number.isInteger(n) && String(n) === k ? __host.at(this.__h, n) : __host.key(this.__h, k); return e < 0 ? undefined : (this.__eb ? __wrap_eb(e) : __wrap(e)); };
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
__method(__CB, "get", function (k, d) { const e = typeof k === "number" ? __host.at(this.__h, k) : __host.key(this.__h, String(k)); return e < 0 ? (d === undefined ? null : d) : __wrap(e); });
__method(__CB, "at", function (i) { return this.get(i); });
__method(__CB, "values", function () {
  const items = __host.items(this.__h, true);
  for (let i = 0; i < items.length; ++i) items[i] = __wrap(items[i]);
  return items;
});
__method(__CB, Symbol.iterator, function () { return this.values()[Symbol.iterator](); });
__collection_protocol(__CB);
__method(__CB, "new", function (...args) { return __wrap(__host.make(this.__h, ...args.map(__unwrap))); });
__method(__CB, "remove", function (item, opts) { if (item === null || item === undefined || item.__h === undefined) { throw __err(TypeError, this.__type + ".remove(item): item is a member of the collection", "RNA_TYPE"); } let do_unlink = true; if (typeof opts === "boolean") { do_unlink = opts; } else if (opts !== undefined && opts !== null && typeof opts === "object" && opts.do_unlink !== undefined) { do_unlink = !!opts.do_unlink; } __host.remove(this.__h, __unwrap(item), do_unlink); });
__method(__CB, "clear", function () { __host.collclear(this.__h); });
__method(__CB, "link", function (item) { if (item === null || item === undefined || item.__h === undefined) { throw __err(TypeError, this.__type + ".link(item): item is a data-block", "RNA_TYPE"); } __host.link(this.__h, __unwrap(item)); });
__method(__CB, "append", function (item) { if (item === null || item === undefined || item.__h === undefined) { throw __err(TypeError, this.__type + ".append(item): item is a data-block", "RNA_TYPE"); } __host.link(this.__h, __unwrap(item)); });
__method(__CB, "unlink", function (item) { if (item === null || item === undefined || item.__h === undefined) { throw __err(TypeError, this.__type + ".unlink(item): item is a data-block", "RNA_TYPE"); } __host.unlink(this.__h, __unwrap(item)); });
__method(__CB, "load", function () { __host.fnrefuse(this.__type, "load"); });
__method(__CB, "write", function () { __host.fnrefuse(this.__type, "write"); });
__method(__CB, "toString", function () { return "<" + this.__type + ">"; });

/* ---- wrappers ---- */
const __WC = new Map();
let __OBJECT_PROTO;
function __wrap(h) {
  if (h >= 0x100000000 && h < 0x200000000) {
    h -= 0x100000000;
    const known = __WC.get(h); if (known !== undefined) return known;
    const o = __host.hi(__OBJECT_PROTO ??= __proto("Object"), __RG, __RS, __RD);
    __WC.set(h, __hidden(o, "__h", h));
    return o;
  }
  if (h === null || h === undefined || h < 0) return null;
  const mesh = h >= 0x200000000;
  if (mesh) h -= 0x200000000;
  const known = __WC.get(h); if (known !== undefined) return known;
  const info = mesh ? "Mesh" : __host.info(h, true);
  let o;
  if (info === "Mesh") {
    o = __host.hi(__proto(info), __RG, __RS, __RD);
    __hidden(o, "__rna_label", info);
  }
  else if (info === "Object") {
    o = __host.hi(__OBJECT_PROTO ??= __proto("Object"), __RG, __RS, __RD);
  }
  else if (info.k === "coll") {
    const p = Object.create(__CB); __hidden(p, "__type", info.t);
    if (info.of === "nodes") { __nodes_install(p); }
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
    o = __host.hi(__proto(info.t), __RG, __RS, __RD);
    __hidden(o, "__rna_label", info.label);
  }
  else { throw new TypeError("not a data-block handle"); }
  __hidden(o, "__h", h); __WC.set(h, o); return o;
}
__host.global("__wrap", __wrap);

/* ---- D and C ---- */
const __DH = __host.root(0);
const __CH = __host.root(1);
const __DP = {};
__method(__DP, "orphans_purge", function (opts) {
  const o = opts === undefined || opts === null ? {} : opts;
  const do_local = o.do_local_ids === undefined ? true : !!o.do_local_ids;
  const do_linked = o.do_linked_ids === undefined ? true : !!o.do_linked_ids;
  const do_rec = o.do_recursive === undefined ? false : !!o.do_recursive;
  return __host.purge(do_local, do_linked, do_rec);
});
__adData(__DP);
const __D = __host.hi(__DP, function (k) {
  if (k === "then" || k === "toJSON") return undefined;
  const r = __host.get(__DH, k);
  return r === undefined ? undefined : __out(__DH, k, r);
}, function (k) { throw __err(TypeError, "bpy.data." + k + " is read-only; change data through its collections (D.objects.new, D.objects.remove, ...)", "RNA_READ_ONLY"); });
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
const __C = __host.hi(__CP, function (k) { return undefined; }, function (k) { throw __err(TypeError, "bpy.context." + k + " is read-only; make an object active with C.view_layer.objects.active = ob", "RNA_READ_ONLY"); });

/* ---- bpy.ops ---- */
const __OM = new Map();
function __nm(v) { return v !== null && typeof v === "object" && v.__h !== undefined ? v.name : v instanceof Set ? Array.from(v, __nm) : Array.isArray(v) ? v.map(__nm) : __unwrap(v); }
function __opargs(what, o) { if (o === undefined || o === null) return {}; if (typeof o !== "object" || Array.isArray(o) || o.__h !== undefined) { throw __err(TypeError, "bpy.ops: " + what + " is an object of named values", "RNA_TYPE"); } return o; }
/* A number with no JSON would reach the operator as null, and null as its default. */
function __finite(k, v) { if (typeof v === "number" && !Number.isFinite(v)) { throw __err(TypeError, "bpy.ops: '" + k + "' is not a finite number", "RNA_VALUE"); } return v; }
function __names(o) { o = __opargs("the arguments", o); const r = {}; for (const k of Object.keys(o)) { if (o[k] !== undefined) { r[k] = __nm(o[k]); } } return JSON.stringify(r, __finite); }
/* A context override names its objects by what they are, not by a name another may share. */
function __ov(v) { return v !== null && typeof v === "object" && v.__h !== undefined ? { __r: v.__h } : Array.isArray(v) ? v.map(__ov) : v; }
function __over(o) { o = __opargs("the context override", o); const r = Object.create(null); for (const k of Object.keys(o)) { r[k] = __ov(o[k]); } return JSON.stringify(r, __finite); }
function __opwarn(id) { try { const w = __blops_take_warnings(); if (w.length) { __host.warn(id, JSON.stringify(w)); for (let i = 0; i < w.length; i++) { __blops_report_warning(w[i]); } } } catch (e) {} }
function __script_op(id, context, data, kw, override) {
  /* Check the run's policy, and leave no partial changes if the JS operator throws. */
  __host.opcheck(id, __names(kw));
  __host.opbegin();
  let done = false;
  try { const out = __blops_call(id, context, data, kw, override); done = true; return out; } finally { __host.opend(done); __opwarn(id); }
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
function __opfn(id) {
  const valid = id === id.trim() && /^[a-z][a-z0-9_]*\.[a-z][a-z0-9_]*$/i.test(id);
  const f = function (kw, override) {
    if (!valid) throw __err(TypeError, "operator must be a 'category.name' identifier", "RNA_TYPE");
    override = __adActiveOverride(override);
    if (__host.hasop(id)) {
      return __host.op(id, __names(kw), override === undefined || override === null ? null : __over(override));
    }
    if (__blops_has(id)) return __script_op(id, __C, __D, kw, override);
    if (id === __SESSION_OP) return __session_op(id, kw);
    if (__baku_native_operator?.(id)) return __baku_native_required("bpy.ops." + id);
    return __host.op(id, __names(kw), override === undefined || override === null ? null : __over(override));
  };
  f.poll = function (override) {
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
function __table_has(id) { return __host.hasop(id) || __blops_has(id) || id === __SESSION_OP || (__baku_native_operator?.(id) ?? false); }
function __table_call(id, context, data, kw, override) {
  if (__host.hasop(id)) { return __host.op(id, __names(kw), __native_table_override(context, data, override)); }
  if (!__blops_has(id)) {
    if (id === __SESSION_OP) return __session_op(id, kw);
    if (__baku_native_operator?.(id)) return __baku_native_required("bpy.ops." + id);
    return __blops_call(id, context, data, kw, override);
  }
  return __script_op(id, context === undefined || context === null ? __C : context, data === undefined || data === null ? __D : data, kw, override);
}
function __table_poll(id, context, data, override) {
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
const __ops = __host.hi(Object.prototype, function (m) { return m === "then" || m === "toJSON" ? undefined : __opmod(m); }, undefined);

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

const __app = Object.create(null);
for (const [name, value] of Object.entries({
  version: Object.freeze([5, 3, 1]), version_string: "5.3.1", background: true, autoexec: false,
  build_options: Object.freeze({fluid: true, openvdb: true}),
})) {
  Object.defineProperty(__app, name, {value, enumerable: true});
}
Object.defineProperty(__app, "tempdir", {get: () => __host.tempdir(), enumerable: true});
Object.freeze(__app);
/* The native operators' bodies reach bpy through this one handle. */
__blops_bind({ data: __D, context: __C, ops: __ops, app: __app, get path() { return __path; } });
const __types = Object.freeze({ Bone: Object.freeze({
  AxisRollFromMatrix: __apiAxisRollFromMatrix, MatrixFromAxisRoll: __apiMatrixFromAxisRoll,
}) });
export { __D as data, __C as context, __ops as ops, __path as path, __types as types, __table_has, __table_call, __table_poll };
export default Object.freeze({ data: __D, context: __C, ops: __ops, path: __path, app: __app, types: __types });

/* fs: reading a member it does not have throws a TypeError naming its methods, at the read. */
{ const __ba_fs = __host.hi(Object.prototype, function (k) { if (k === "then" || k === "toJSON") return undefined; throw new TypeError("fs has no member '" + k + "': its methods are " + Object.keys(this).map((m) => "fs." + m).join(", ") + (/append/i.test(String(k)) ? "; append: fs.write(p, (fs.exists(p) ? fs.read(p) : '') + text)" : "")); }); for (const k of Object.keys(fs)) Object.defineProperty(__ba_fs, k, { value: fs[k], enumerable: true }); __host.global("fs", __ba_fs); }