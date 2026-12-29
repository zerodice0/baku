/* Animation, action and bone RNA members. */
function __animationMembers(p, type) {
  if (type === "Object") {
    __method(p, "shape_key_add", function (opts, from_mix) {
      let name = "Key", mix = true;
      if (typeof opts === "string") { name = opts; if (typeof from_mix === "boolean") mix = from_mix; else if (from_mix && typeof from_mix === "object" && from_mix.from_mix !== undefined) mix = !!from_mix.from_mix; }
      else if (opts !== undefined && opts !== null && typeof opts === "object") { if (opts.name !== undefined) name = String(opts.name); if (opts.from_mix !== undefined) mix = !!opts.from_mix; }
      return __wrap(__host.skadd(this.__h, name, mix));
    });
    __method(p, "shape_key_remove", function (kb) { if (!kb || kb.__h === undefined) { throw __err(TypeError, "Object.shape_key_remove(key): expected a ShapeKey", "RNA_TYPE"); } __host.skrem(this.__h, __unwrap(kb)); });
    __method(p, "shape_key_clear", function () { __host.skclear(this.__h); });
    __member(p, "active_shape_key", function () { const d = this.data; if (!d || !d.shape_keys) return null; const blocks = d.shape_keys.key_blocks; return blocks.length === 0 ? null : blocks[Math.min(Math.max(this.active_shape_key_index || 0, 0), blocks.length - 1)]; });
  } else if (type === "Scene") __scene_members(p);
  else if (type === "FCurve") __fcurve_members(p);
  else if (type === "DriverVariable") __driver_var_members(p);
  else if (type === "Action") __action_members(p);
  else if (type === "ActionStrip") __strip_members(p);
  else if (type === "ShapeKey") __shapekey_members(p);
  else if (type === "FModifier") __fmodifier_members(p);
  else if (type === "BoneCollection") {
    __member(p, "bones_recursive", function () {
      const bones = new Set(), stack = [this];
      while (stack.length) {
        const group = stack.pop();
        for (const bone of group.bones) bones.add(bone);
        for (const child of group.children) stack.push(child);
      }
      return [...bones];
    });
    __member(p, "parent", function () { return __wrap(__host.bonecollparent(this.__h)); },
      function (parent) { __host.bonecollparent(this.__h, __unwrap(parent)); });
    __method(p, "assign", function (bone) { return __host.bonecollassign(this.__h, __unwrap(bone), true); });
    __method(p, "unassign", function (bone) { return __host.bonecollassign(this.__h, __unwrap(bone), false); });
  } else if (type === "AnimData" || type === "NlaStrip" || type === "Constraint" || type === "ActionConstraint") {
    if (type === "Constraint" || type === "ActionConstraint") __member(p, "action_suitable_slots", function () {
      if (type === "Constraint" && this.type !== "ACTION") return undefined;
      return __array_collection(this.action?.slots.filter(slot=>["OBJECT","UNSPECIFIED"].includes(slot.target_id_type)) ?? []);
    });
    for (const [name, slot] of [["action", false], ["action_slot", true]]) {
      __member(p, name, function () {
        if (type === "Constraint" && this.type !== "ACTION") return undefined;
        return __wrap(__host.actbind(this.__h, slot));
      }, function (value) { __host.actbind(this.__h, slot, __unwrap(value)); });
    }
  }
}

function __animationCollection(p, info) {
  if (info.of === "constraints") {
    __method(p, "move", function (from, to) { __host.constraintmove(this.__h, from, to); });
    return;
  }
  if (info.owner === "Armature" && (info.of === "bones" || info.of === "edit_bones")) {
    const edit = info.of === "edit_bones";
    const wrap = edit ? __wrap_eb : __wrap;
    __hidden(p, "__armatureBones", true);
    __member(p, "active", function () { return wrap(__host.armboneactive(this.__h)); }, __set_active_bone);
    if (edit) {
      __hidden(p, "__eb", true);
      __eb_install(p);
    }
  } else if (info.owner === "Armature" && info.of === "collections") {
    __member(p, "active", function () { return __wrap(__host.bonecollactive(this.__h, false)); },
      function (value) { __host.bonecollactive(this.__h, false, __unwrap(value)); });
    __member(p, "active_index", function () { return __host.bonecollactive(this.__h, true); },
      function (value) { __host.bonecollactive(this.__h, true, value); });
    __member(p, "is_solo_active", function () { return __host.bonecollsolo(this.__h); });
    __method(p, "new", function (name, parent) {
      if (name && typeof name === "object") { parent = name.parent; name = name.name; }
      else if (parent && parent.__h === undefined) parent = parent.parent;
      return __wrap(__host.make(this.__h, String(name ?? ""), __unwrap(parent ?? null)));
    });
  } else if (info.of === "fcurves" || info.of === "drivers") {
    __fcurves_install(p);
    if (info.owner === "ActionChannelBag" || info.owner === "NlaStrip" || info.owner === "AnimData") {
      __method(p, "new", function (path, opts) {
        if (path && typeof path === "object") { opts = path; path = opts.data_path; }
        const index = typeof opts === "number" ? opts : (opts?.index ?? 0);
        if (opts?.action_group) throw __err(Error, "F-Curve groups are not supported by this constructor", "RNA_UNSUPPORTED");
        return __wrap(__host.make(this.__h, String(path), index, opts?.group_name ?? null));
      });
    }
  } else if ((info.owner === "FCurve" || info.owner === "NlaStrip") && info.of === "modifiers") {
    __method(p, "new", function (type) {
      if (type && typeof type === "object") type = type.type;
      if (type === "NULL") return null;
      return __wrap(__host.make(this.__h, String(type)));
    });
  } else if (info.owner === "Action" && info.of === "slots") {
    __method(p, "new", function (id_type, name) {
      if (id_type && typeof id_type === "object") { name = id_type.name; id_type = id_type.id_type; }
      return __wrap(__host.make(this.__h, String(id_type), String(name ?? "")));
    });
  } else if (info.owner === "Action" && info.of === "layers") {
    __method(p, "new", function (name) { return __wrap(__host.make(this.__h, String(name?.name ?? name ?? "Layer"))); });
  } else if (info.owner === "ActionLayer" && info.of === "strips") {
    __method(p, "new", function (type) { return __wrap(__host.make(this.__h, String(type?.type ?? type ?? "KEYFRAME"))); });
  } else if (info.owner === "ActionStrip" && info.of === "channelbags") {
    __method(p, "new", function (slot) { return __wrap(__host.make(this.__h, __unwrap(slot?.slot ?? slot))); });
  } else if (info.owner === "AnimData" && info.of === "nla_tracks") {
    __method(p, "new", function (previous) {
      if (previous && previous.__h === undefined) previous = previous.prev;
      return __wrap(__host.make(this.__h, __unwrap(previous ?? null)));
    });
  } else if (info.owner === "NlaTrack" && info.of === "strips") {
    __method(p, "new", function (name, start, action) {
      if (name && typeof name === "object") { action = name.action; start = name.start; name = name.name; }
      else if (start && typeof start === "object") { action = start.action; start = start.start; }
      return __wrap(__host.make(this.__h, String(name ?? ""), start, __unwrap(action)));
    });
  }
}

function __scene_members(p) {
  __method(p, "frame_set", function (frame, opts) {
    const sub = opts !== null && typeof opts === "object" ? opts.subframe : opts;
    __host.frame(frame, sub === undefined ? 0 : sub);
    __meshInvalidateEvaluation("scene.frame_set()");
  });
}

function __driver_var_members(p) {
  __member(p, "name", function () { return __host.drvvarname(this.__h); }, function (v) { __host.drvvarname(this.__h, String(v)); });
  __member(p, "type", function () { return __host.drvvartype(this.__h); }, function (v) { __host.drvvartype(this.__h, String(v)); });
  __member(p, "targets", function () {
    const vh = this.__h, n = __host.drvtgtlen(vh), list = [];
    for (let i = 0; i < n; i++) {
      const t = {};
      __member(t, "id", function () { return __wrap(__host.drvtgtid(vh, i)); }, function (v) { __host.drvtgtid(vh, i, v === null ? null : v === undefined ? undefined : v.__h); });
      __member(t, "id_type", function () { return __host.drvtgtprop(vh, i, "id_type"); }, function (v) { __host.drvtgtprop(vh, i, "id_type", String(v)); });
      __member(t, "data_path", function () { return __host.drvtgtpath(vh, i); }, function (v) { __host.drvtgtpath(vh, i, String(v)); });
      __member(t, "bone_target", function () { return __host.drvtgtbone(vh, i); }, function (v) { __host.drvtgtbone(vh, i, String(v)); });
      __member(t, "transform_type", function () { return __host.drvtgtprop(vh, i, "transform_type"); }, function (v) { __host.drvtgtprop(vh, i, "transform_type", String(v)); });
      __member(t, "transform_space", function () { return __host.drvtgtprop(vh, i, "transform_space"); }, function (v) { __host.drvtgtprop(vh, i, "transform_space", String(v)); });
      __member(t, "rotation_mode", function () { return __host.drvtgtprop(vh, i, "rotation_mode"); }, function (v) { __host.drvtgtprop(vh, i, "rotation_mode", String(v)); });
      __member(t, "context_property", function () { return __host.drvtgtprop(vh, i, "context_property"); }, function (v) { __host.drvtgtprop(vh, i, "context_property", String(v)); });
      for (const prop of ["fallback_value", "use_fallback_value"]) {
        __member(t, prop, () => __host.drvtgtprop(vh, i, prop), v => __host.drvtgtprop(vh, i, prop, __adType(v, prop === "fallback_value" ? "number" : "boolean", prop)));
      }
      __member(t, "is_fallback_used", () => __host.drvtgtprop(vh, i, "is_fallback_used"));
      __adRna(t, "DriverTarget");
      list.push(Object.preventExtensions(t));
    }
    return list;
  });
}

function __fcurve_members(p) {
  __member(p, "driver", function () {
    const curve = this;
    if (__host.drvexpr(curve.__h) === null) return null;
    const driver = {};
    __member(driver, "type", function () { return __host.drvtype(curve.__h); }, function (v) { __host.drvtype(curve.__h, String(v)); });
    __member(driver, "expression", function () { return __host.drvexpr(curve.__h); }, function (text) { __host.drvexpr(curve.__h, String(text)); });
    __member(driver, "is_valid", function () { return __host.drvvalid(curve.__h); }, function (v) { __host.drvvalid(curve.__h, !!v); });
    __member(driver, "is_simple_expression", function () { return __host.drvsimple(curve.__h); });
    __member(driver, "use_self", function () { return __host.drvself(curve.__h); }, function (v) { __host.drvself(curve.__h, !!v); });
    __member(driver, "variables", function () {
      const list = __array_collection(__host.drvvars(curve.__h).map(__wrap));
      for (const v of list) { if (!(v.name in list)) __hidden(list, v.name, v); }
      __method(list, "new", function () { return __wrap(__host.drvvarnew(curve.__h)); });
      __method(list, "remove", function (v) { if (v === null || v === undefined || v.__h === undefined) { throw __err(TypeError, "ChannelDriver.variables.remove(v): expected a DriverVariable", "RNA_TYPE"); } __host.drvvarrem(v.__h); });
      return list;
    });
    return driver;
  });
  __member(p, "keyframe_points", function () {
    const curve = this, kp = {};
    __member(kp, "length", function () { return __host.fckplen(curve.__h); });
    __method(kp, "add", function (count) { __host.fckpadd(curve.__h, count === undefined ? 1 : count); });
    __method(kp, "foreach_get", function (attr, arr) { __float_foreach(arr, false, data => __host.fckpforeach(curve.__h, String(attr), data, false, "Float32Array")); });
    __method(kp, "foreach_set", function (attr, arr) { __float_foreach(arr, true, data => __host.fckpforeach(curve.__h, String(attr), data, true, "Float32Array")); });
    const point = (i) => {
      const pt = {};
      __hidden(pt, "__point_index", i);
      __hidden(pt, "__point_owner", curve.__h);
      for (const name of ["co", "handle_left", "handle_right"]) {
        __member(pt, name, function () { return __custom_vec(2, "v", () => __host.fcpoint(curve.__h, i, name), (a) => __host.fcpoint(curve.__h, i, name, a)); },
          function (v) { __host.fcpoint(curve.__h, i, name, __unwrap(v)); });
      }
      for (const name of ["interpolation", "easing", "handle_left_type", "handle_right_type", "type", "back", "amplitude", "period", "select_left_handle", "select_control_point", "select_right_handle"]) {
        __member(pt, name, function () { return __host.fcpoint(curve.__h, i, name); }, function (v) { __host.fcpoint(curve.__h, i, name, v); });
      }
      __apiKeyframeMembers(pt, curve.__h, i);
      return pt;
    };
    __method(kp, "insert", function (frame, value, opts) {
      if (frame && typeof frame === "object") { opts = frame; value = opts.value; frame = opts.frame; }
      if (opts?.options?.size || opts?.options?.length) throw __err(Error, "keyframe insertion options are unsupported", "RNA_UNSUPPORTED");
      const key = point(__host.fcpointedit(curve.__h, true, frame, value));
      if (opts?.keyframe_type !== undefined) key.type = opts.keyframe_type;
      return key;
    });
    __method(kp, "remove", function (pt) {
      if (!pt || pt.__point_owner !== curve.__h) throw __err(TypeError, "expected a keyframe from this F-Curve", "RNA_TYPE");
      __host.fcpointedit(curve.__h, false, pt.__point_index);
    });
    return __indexed_view(kp, () => __host.fckplen(curve.__h), point);
  });
  __method(p, "update", function () { __host.fcupd(this.__h); });
  __method(p, "evaluate", function (frame) { return __host.fceval(this.__h, frame); });
  __method(p, "convert_to_samples", function (start, end) { __host.fcconvert(this.__h, start?.start ?? start, start?.end ?? end, true); });
  __method(p, "convert_to_keyframes", function (start, end) { __host.fcconvert(this.__h, start?.start ?? start, start?.end ?? end, false); });
  __method(p, "bake", function (start, end, opts) {
    if (start && typeof start === "object") { opts = start; end = opts.end; start = opts.start; }
    __host.fcbake(this.__h, start, end, opts?.step ?? 1, opts?.remove ?? "IN_RANGE");
  });
}

function __fmodifier_members(p) {
  __member(p, "control_points", function () {
    if (this.type !== "ENVELOPE") return undefined;
    const h = this.__h, list = {};
    const len = () => __host.fmenv(h, "len", 0, "");
    const point = (i) => {
      const item = {};
      __hidden(item, "__envelope", h);
      __hidden(item, "__index", i);
      for (const key of ["frame", "min", "max"]) {
        __member(item, key, function () { return __host.fmenv(h, "get", i, key); }, function (value) { __host.fmenv(h, "set", i, key, value); });
      }
      return item;
    };
    __member(list, "length", len);
    __method(list, "add", function (frame) { return point(__host.fmenv(h, "add", 0, "", frame?.frame ?? frame)); });
    __method(list, "remove", function (pt) {
      if (!pt || pt.__envelope !== h) throw __err(TypeError, "expected a point from this envelope", "RNA_TYPE");
      __host.fmenv(h, "remove", pt.__index, "");
    });
    return __indexed_view(list, len, point);
  });
}

function __action_members(p) {
  __method(p, "fcurve_ensure_for_datablock", function (datablock, data_path, opts) {
    if (datablock === null || datablock === undefined || datablock.__h === undefined) { throw __err(TypeError, "Action.fcurve_ensure_for_datablock: datablock is an ID", "RNA_TYPE"); }
    let index = 0;
    if (typeof opts === "number") index = opts;
    else if (opts !== null && typeof opts === "object" && opts.index !== undefined) index = opts.index;
    return __wrap(__host.actfc(this.__h, datablock.__h, String(data_path), index));
  });
}

function __strip_members(p) {
  __method(p, "channelbag", function (slot, opts) {
    if (slot && slot.__h === undefined) { opts = slot; slot = opts.slot; }
    return __wrap(__host.actbag(this.__h, __unwrap(slot), typeof opts === "boolean" ? opts : !!opts?.ensure));
  });
}

function __shapekey_members(p) {
  const make_data = function () {
    const kb = this, dp = {};
    __member(dp, "length", function () { return __host.sklen(kb.__h); });
    __method(dp, "foreach_get", function (attr, arr) { __float_foreach(arr, false, data => __host.skforeach(kb.__h, String(attr), data, false, "Float32Array")); });
    __method(dp, "foreach_set", function (attr, arr) { __float_foreach(arr, true, data => __host.skforeach(kb.__h, String(attr), data, true, "Float32Array")); });
    return __indexed_view(dp, () => __host.sklen(kb.__h), (i) => {
      const pt = {};
      __adRna(pt, "ShapeKeyPoint");
      __member(pt, "co", function () { return __custom_vec(3, "v", () => __host.skget(kb.__h, i), (a) => __host.skset(kb.__h, i, a)); }, function (v) { __host.skset(kb.__h, i, __unwrap(v)); });
      return pt;
    });
  };
  __member(p, "data", make_data);
  __member(p, "points", make_data);
}

function __set_active_bone(bone) {
  const type = this.__eb ? "EditBone" : "Bone";
  if (bone !== null && bone?.__type !== type) {
    throw __err(TypeError, this.__type + ".active expects a " + type + " or null", "RNA_TYPE");
  }
  __host.armboneactive(this.__h, __unwrap(bone));
}

function __eb_install(coll) {
  __method(coll, "get", function (k, d) { const e = typeof k === "number" ? __host.at(this.__h, k) : __host.key(this.__h, String(k)); return e < 0 ? (d === undefined ? null : d) : __wrap_eb(e); });
  __method(coll, "values", function () { return __host.items(this.__h).map(__wrap_eb); });
  __method(coll, "new", function (name) { return __wrap_eb(__host.make(this.__h, name)); });
}

function __fcurves_install(coll) {
  __method(coll, "find", function (data_path, opts) {
    if (typeof data_path === "function") throw __err(TypeError, ".find() takes a name or data_path; use [...coll].find(fn) for a predicate", "RNA_TYPE");
    const p = String(data_path);
    let idx = 0;
    if (typeof opts === "number") idx = opts;
    else if (opts !== null && typeof opts === "object" && opts.index !== undefined) idx = opts.index;
    return this.values().find((fc) => fc.data_path === p && fc.array_index === idx) || null;
  });
}
