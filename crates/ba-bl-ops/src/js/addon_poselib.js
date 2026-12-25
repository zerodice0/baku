/*
 * The Pose Library add-on (scripts/addons_core/pose_library/) as native operators:
 * asset.assign_action, poselib.copy_as_asset, poselib.paste_asset,
 * poselib.pose_asset_select_bones and poselib.restore_previous_action, ported one-to-one onto
 * the RNA runtime. Comments name the stock function each block follows:
 *
 *   operators.py      the five operators and their class mixins (PoseAssetCreator,
 *                     PoseAssetUser);
 *   pose_creation.py  PoseActionCreator, create_pose_asset[_from_context], the keyframe copy
 *                     helpers;
 *   pose_usage.py     _find_best_slot and select_bones;
 *   functions.py      the clipboard asset file (list and append one named Action rather than
 *                     every asset a file carries);
 *   asset_browser.py  the asset-browser area helpers paste_asset uses.
 *
 * The context members a script's bpy exposes beyond RNA (id, selected_pose_bones_from_active_
 * object, ...) are computed here the way Blender's screen context computes them, and an override
 * of one (bpy's temp_override, the runtime's context_override) is read as it is given: that is
 * how the two operators whose stock poll() needs an Asset Representation (context.asset) or an
 * active ID (context.id) can be driven from a script at all.
 *
 * The clipboard write is restricted to the private Action file. The same library API that scripts
 * use lists its Actions and appends the named Action, returning the data-block even on a name collision.
 */

/* --- context members the runtime does not compute ------------------------------------- */

/* A context member as an override gives it, else undefined (the runtime answers unknown members
   with undefined rather than raising). */
function __pl_ctx(C, name) {
  return C[name];
}

/* context.selected_pose_bones_from_active_object (screen_context.cc): the selected pose bones of
   the active object while it is in pose mode, and no data (null) otherwise. */
function __pl_selected_pose_bones_from_active_object(C) {
  const given = C.selected_pose_bones_from_active_object;
  if (given !== undefined && given !== null) {
    return given;
  }
  const ob = C.object;
  if (!ob || !ob.pose || ob.mode !== "POSE") {
    return null;
  }
  const out = [];
  for (const bone of ob.pose.bones) {
    if (bone.select) {
      out.push(bone);
    }
  }
  return out;
}

/* context.selected_objects, as the runtime computes it from the view layer. */
function __pl_selected_objects(C) {
  const given = C.selected_objects;
  if (given !== undefined && given !== null) {
    return given;
  }
  const out = [];
  for (const ob of C.view_layer.objects) {
    if (ob.select_get()) {
      out.push(ob);
    }
  }
  return out;
}

/* Whether a value is an Action: an override may hand over a plain object, which names itself. */
function __pl_is_action(value) {
  if (!value) {
    return false;
  }
  let type;
  try {
    type = value.id_type;
  } catch (error) {
    return false;
  }
  return type === "ACTION";
}

/* bpy.utils.flip_name (BLI_string_flip_side_name, string_utils.cc). */
function __pl_is_digit(ch) {
  return ch >= "0" && ch <= "9";
}

function __pl_is_sep(ch) {
  return ch === "." || ch === "_";
}

function __pl_flip_name(name, strip_digits) {
  let text = String(name);
  let len = text.length;
  if (len < 3) {
    /* Names such as ".R" or ".L" are not supported. */
    return text;
  }
  let number = "";
  if (__pl_is_digit(text[len - 1])) {
    const at = text.lastIndexOf(".");
    if (at >= 0 && at + 1 < text.length && __pl_is_digit(text[at + 1])) {
      if (!strip_digits) {
        number = text.slice(at);
      }
      text = text.slice(0, at);
      len = text.length;
    }
  }
  let prefix = text;
  let suffix = "";
  let replace = "";
  let is_set = false;

  /* A separator ('.' or '_') with the side's letter after it. */
  if (len > 1 && __pl_is_sep(text[len - 2])) {
    const side = text[len - 1];
    const table = { l: "r", r: "l", L: "R", R: "L" };
    if (table[side] !== undefined) {
      is_set = true;
      replace = table[side];
      prefix = text.slice(0, len - 1);
    }
  }
  /* The side's letter first, with a separator after it. */
  if (!is_set && __pl_is_sep(text[1])) {
    const table = { l: "r", r: "l", L: "R", R: "L" };
    if (table[text[0]] !== undefined) {
      is_set = true;
      replace = table[text[0]];
      prefix = "";
      suffix = text.slice(1);
    }
  }
  /* "left"/"right" at the start or at the end of the name. */
  if (!is_set && len > 5) {
    let at = prefix.toLowerCase().indexOf("right");
    if (at === 0 || at === len - 5) {
      is_set = true;
      replace = prefix[at] === "r" ? "left" : (prefix[at + 1] === "I" ? "LEFT" : "Left");
      suffix = prefix.slice(at + 5);
      prefix = prefix.slice(0, at);
    } else {
      at = prefix.toLowerCase().indexOf("left");
      if (at === 0 || at === len - 4) {
        is_set = true;
        replace = prefix[at] === "l" ? "right" : (prefix[at + 1] === "E" ? "RIGHT" : "Right");
        suffix = prefix.slice(at + 4);
        prefix = prefix.slice(0, at);
      }
    }
  }
  return prefix + replace + suffix + number;
}

/* bpy.utils.unescape_identifier (BLI_str_unescape, string.cc). */
const __PL_UNESCAPE = { '"': '"', "\\": "\\", t: "\t", n: "\n", r: "\r", a: "\u0007", b: "\b", f: "\f" };

function __pl_unescape_identifier(value) {
  const text = String(value);
  let out = "";
  for (let i = 0; i < text.length; i++) {
    const ch = text[i];
    if (ch === "\\" && i + 1 < text.length && __PL_UNESCAPE[text[i + 1]] !== undefined) {
      out += __PL_UNESCAPE[text[i + 1]];
      i++;
    } else {
      out += ch;
    }
  }
  return out;
}

/* Python's sorted() over strings: by code point, not by UTF-16 code unit. */
function __pl_sorted(names) {
  return names.slice().sort(function (a, b) {
    const left = Array.from(a);
    const right = Array.from(b);
    const n = Math.min(left.length, right.length);
    for (let i = 0; i < n; i++) {
      const x = left[i].codePointAt(0);
      const y = right[i].codePointAt(0);
      if (x !== y) {
        return x - y;
      }
    }
    return left.length - right.length;
  });
}

/* --- bpy_extras.anim_utils -------------------------------------------------------------- */

/* action_get_channelbag_for_slot: the first channelbag of the action that has the slot. */
function __pl_channelbag_for_slot(action, slot) {
  if (!action || !slot) {
    return null;
  }
  for (const layer of action.layers) {
    for (const strip of layer.strips) {
      const channelbag = strip.channelbag(slot);
      if (channelbag) {
        return channelbag;
      }
    }
  }
  return null;
}

/* action_ensure_channelbag_for_slot: a layer and a keyframe strip when the action has none, then
   the strip's channelbag for the slot. */
function __pl_ensure_channelbag_for_slot(action, slot) {
  let layer;
  if (action.layers.length > 0) {
    layer = action.layers[0];
  } else {
    layer = action.layers.new("Layer");
  }
  let strip;
  if (layer.strips.length > 0) {
    strip = layer.strips[0];
  } else {
    strip = layer.strips.new({ type: "KEYFRAME" });
  }
  return strip.channelbag(slot, { ensure: true });
}

/* --- pose_creation.py: PoseActionCreator ------------------------------------------------- */

/* pose_creation.py's pose_bone_re: re.match, so anchored at the start of the data path. */
const __PL_POSE_BONE = /^pose\.bones\["([^"]+)"\]/;

/* The values pose_creation.py copies for a bone: (property, array length) with None for a
   scalar. Taken from Blender's Action baking code in anim_utils.py. */
const __PL_BBONE_PROPS = [
  ["bbone_curveinx", 0],
  ["bbone_curveoutx", 0],
  ["bbone_curveinz", 0],
  ["bbone_curveoutz", 0],
  ["bbone_rollin", 0],
  ["bbone_rollout", 0],
  ["bbone_scalein", 3],
  ["bbone_scaleout", 3],
  ["bbone_easein", 0],
  ["bbone_easeout", 0],
];

/* datablock.path_resolve, with an unresolvable path as pose_creation.py's null. The enum branch
   of _current_value needs the resolved value and the error state apart, so this returns both. */
function __pl_resolve(datablock, data_path) {
  try {
    return { value: datablock.path_resolve(data_path), failed: false };
  } catch (error) {
    return { value: null, failed: true };
  }
}

/* The same resolution, held for the one creation the values are read in: pose_creation.py
   resolves a path once per (property, index) and twice for index 0, and no property it reads
   changes while the pose is stored. */
function __pl_resolve_once(creator, datablock, data_path) {
  const owner = datablock.__h !== undefined ? datablock.__h : datablock;
  const key = owner + ":" + data_path;
  const held = creator.resolved.get(key);
  if (held !== undefined) {
    return held;
  }
  const resolved = __pl_resolve(datablock, data_path);
  creator.resolved.set(key, resolved);
  return resolved;
}

/* PoseActionCreator._current_value: an RNA path and array index resolved to a number. */
function __pl_current_value(creator, datablock, data_path, array_index) {
  const resolved = __pl_resolve_once(creator, datablock, data_path);
  if (resolved.failed) {
    throw new Error("UnresolvablePathError: " + data_path);
  }
  let value = resolved.value;

  if (typeof value === "string") {
    /* Enums resolve to a string: the ID property holds the enum's integer. */
    const at = data_path.lastIndexOf("[");
    const bone_path = data_path.slice(0, at);
    const enum_property_name = data_path.slice(at + 1);
    const unescaped = __pl_unescape_identifier(enum_property_name);
    const owner = __pl_resolve_once(creator, datablock, bone_path);
    const property_name = unescaped.slice(1, -2);
    value = owner.value[property_name];
    return Number(value);
  }

  /* Both indices -1 and 0 are used for non-array properties. -1 cannot be used in arrays,
     whereas 0 can be used in both arrays and non-arrays. */
  if (array_index === -1) {
    return value;
  }
  if (typeof value === "number" || typeof value === "boolean") {
    return value;
  }
  return value[array_index];
}

/* PoseActionCreator._has_key_on_frame: a binary search for a key at the source frame. */
function __pl_has_key_on_frame(fcurve, frame_to_find) {
  const points = fcurve.keyframe_points;
  const length = points.length;
  if (length === 0) {
    return false;
  }
  const margin = 0.001;
  let high = length - 1;
  let low = 0;
  while (low <= high) {
    const mid = Math.floor((high + low) / 2);
    const diff = Number(points[mid].co[0]) - frame_to_find;
    if (Math.abs(diff) < margin) {
      return true;
    }
    if (diff < 0) {
      low = mid + 1;
    } else {
      high = mid - 1;
    }
  }
  return false;
}

/* PoseActionCreator: an Action holding one frame of the given bones' pose. */
const __PL_CREATOR = {
  params: null,
  bones: null,
  /* The channels this creation has written, as path + index: the action is new and this is its
     only writer, so a channel exists here exactly when fcurves.find() would answer it. */
  channels: null,
  resolved: null,

  /* The bone by name. pose_creation.py memoises this (functools.lru_cache); one creation is a
     short walk over selected bones, so the cache is the maps below, cleared with the creator. */
  find_bone: function (bone_name) {
    const bone = this.bones.get(bone_name);
    if (bone === undefined) {
      throw new Error("KeyError: '" + bone_name + "'");
    }
    return bone;
  },
};

/* PoseActionCreator.create: the new Action, or null when no animatable property keyed. */
function __pl_create_action(params) {
  const creator = Object.create(__PL_CREATOR);
  creator.params = params;
  creator.bones = new Map();
  creator.channels = new Set();
  creator.resolved = new Map();
  for (const bone of params.armature_ob.pose.bones) {
    creator.bones.set(bone.name, bone);
  }

  const dst_action = D.actions.new(params.new_asset_name);
  /* The action exists only to become a pose asset on disk: an exception while it is filled (a
     slot, a layer or a value the runtime refuses) must not leave it in the file, any more than a
     failed copy does. */
  try {
    /* actions.new() sets users=1, but marking as asset also increments the user count. */
    dst_action.user_clear();
    const slot = dst_action.slots.new(params.armature_ob.id_type, params.armature_ob.name);
    const channelbag = __pl_ensure_channelbag_for_slot(dst_action, slot);

    __pl_store_bone_pose_parameters(creator, channelbag);
    __pl_store_animated_parameters(creator, channelbag);

    if (channelbag.fcurves.length === 0) {
      D.actions.remove(dst_action);
      return null;
    }
  } catch (error) {
    D.actions.remove(dst_action);
    throw error;
  }
  return dst_action;
}

/* _store_bone_pose_parameters: loc/rot/scale/bbone values, in sorted bone order. */
function __pl_store_bone_pose_parameters(creator, channelbag) {
  const names = __pl_sorted(Array.from(creator.params.bone_names));
  for (const bone_name of names) {
    __pl_store_bone_array(creator, channelbag, bone_name, "location", 3);
    __pl_store_rotation(creator, channelbag, bone_name);
    __pl_store_bone_array(creator, channelbag, bone_name, "scale", 3);
    for (const entry of __PL_BBONE_PROPS) {
      if (entry[1] > 0) {
        __pl_store_bone_array(creator, channelbag, bone_name, entry[0], entry[1]);
      } else {
        __pl_store_bone_property(creator, channelbag, bone_name, entry[0], -1);
      }
    }
  }
}

/* _store_rotation: the current rotation mode decides which channels are stored. */
function __pl_store_rotation(creator, channelbag, bone_name) {
  const bone = creator.find_bone(bone_name);
  if (bone.rotation_mode === "QUATERNION") {
    __pl_store_bone_array(creator, channelbag, bone_name, "rotation_quaternion", 4);
  } else if (bone.rotation_mode === "AXIS_ANGLE") {
    __pl_store_bone_array(creator, channelbag, bone_name, "rotation_axis_angle", 4);
  } else {
    __pl_store_bone_array(creator, channelbag, bone_name, "rotation_euler", 3);
  }
}

/* _store_bone_array: every element of an array property. */
function __pl_store_bone_array(creator, channelbag, bone_name, property_name, array_length) {
  for (let index = 0; index < array_length; index++) {
    __pl_store_bone_property(creator, channelbag, bone_name, property_name, index);
  }
}

/* RNA's array index for an F-curve: pose_creation.py passes -1 for a scalar property, which
   Blender stores as 0 (FCurve.array_index is unsigned; find() matches either way). */
function __pl_fcurve_index(index) {
  return index < 0 ? 0 : index;
}

/* _store_bone_property: one channel's value, as a single key at the source frame. */
function __pl_store_bone_property(creator, channelbag, bone_name, property_path, array_index) {
  const bone = creator.find_bone(bone_name);
  let value = __pl_current_value(creator, bone, property_path, array_index);
  if (typeof value === "boolean") {
    /* A custom property holding True/False keys as 1.0/0.0, as RNA's float conversion does. */
    value = value ? 1.0 : 0.0;
  }
  /* The full 'pose.bones["bone_name"].blablabla' path suitable for F-curves. */
  const rna_path = bone.path_from_id(property_path);
  const index = __pl_fcurve_index(array_index);
  const key = index + ":" + rna_path;
  let fcurve = null;
  if (creator.channels.has(key)) {
    fcurve = channelbag.fcurves.find(rna_path, { index: index });
  }
  if (fcurve === null || fcurve === undefined) {
    fcurve = channelbag.fcurves.new(rna_path, { index, group_name: bone_name });
    creator.channels.add(key);
  }
  fcurve.keyframe_points.insert(creator.params.src_frame_nr, value);
  fcurve.update();
}

/* _store_animated_parameters: the current value of any animated bone property that has a key on
   this frame, unless a _store_xxx() call already wrote that channel. */
function __pl_store_animated_parameters(creator, channelbag) {
  if (creator.params.src_action === null || creator.params.src_action === undefined) {
    return;
  }
  const src_channelbag = __pl_channelbag_for_slot(creator.params.src_action, creator.params.src_action_slot);
  if (!src_channelbag) {
    return;
  }
  const frame = creator.params.src_frame_nr;
  for (const fcurve of src_channelbag.fcurves) {
    const match = __PL_POSE_BONE.exec(fcurve.data_path);
    if (!match) {
      /* Not animating a bone property. */
      continue;
    }
    const bone_name = match[1];
    if (!creator.params.bone_names.has(bone_name)) {
      /* Bone is not our export set. */
      continue;
    }
    const key = fcurve.array_index + ":" + fcurve.data_path;
    if (creator.channels.has(key)
        && channelbag.fcurves.find(fcurve.data_path, { index: fcurve.array_index })) {
      /* This property is already handled by a previous _store_xxx() call. */
      continue;
    }
    /* Only include in the pose if there is a key on this frame. */
    if (!__pl_has_key_on_frame(fcurve, frame)) {
      continue;
    }
    let value;
    try {
      value = __pl_current_value(creator, creator.params.armature_ob, fcurve.data_path, fcurve.array_index);
    } catch (error) {
      /* A once-animated property no longer exists. */
      continue;
    }
    const dst_fcurve = channelbag.fcurves.new(fcurve.data_path, { index: fcurve.array_index, group_name: bone_name });
    creator.channels.add(key);
    dst_fcurve.keyframe_points.insert(frame, typeof value === "boolean" ? Number(value) : value);
    dst_fcurve.update();
  }
}

/* create_pose_asset: DOES mark as asset, DOES NOT configure asset metadata. */
function __pl_create_pose_asset(params) {
  const pose_action = __pl_create_action(params);
  if (pose_action === null) {
    return null;
  }
  try {
    pose_action.asset_mark();
    pose_action.asset_generate_preview();
  } catch (error) {
    /* The preview is generated from the action's data; a preview or asset mark that fails throws
       here, before the copy operator's own try, so the transient action is removed here. */
    pose_action.asset_clear();
    pose_action.use_fake_user = false;
    D.actions.remove(pose_action);
    throw error;
  }
  return pose_action;
}

/* create_pose_asset_from_context: an Action asset from the active object and its selected
   bones. */
function __pl_create_pose_asset_from_context(C, new_asset_name) {
  const bones = __pl_selected_pose_bones_from_active_object(C);
  const bone_names = new Set();
  for (const bone of bones) {
    bone_names.add(bone.name);
  }
  const animation_data = C.object.animation_data;
  const params = {
    armature_ob: C.object,
    src_action: animation_data ? animation_data.action : null,
    src_action_slot: animation_data ? animation_data.action_slot : null,
    src_frame_nr: C.scene.frame_current,
    bone_names: bone_names,
    new_asset_name: new_asset_name,
  };
  return __pl_create_pose_asset(params);
}

/* --- pose_creation.py's copy_* helpers ------------------------------------------------ */

/* pose_creation.py also defines find_keyframe(), copy_fcurve_without_keys(), copy_keyframe() and
   create_single_key_fcurve(), which had no caller in Blender 5.3 (nothing in scripts/ names
   them, and the C pose-asset operator does its own keyframe copying), so they are not part of a
   port of the five operators' behaviour. */

/* --- functions.py ---------------------------------------------------------------------- */

/* functions.py's has_assets and load_assets_from appended every asset-marked data-block of the
   clipboard file into the session and kept those that were assets. The port does neither: the
   clipboard file is listed first and only the pose Action is appended
   (see __pl_target_asset_action and the paste operator), so a file never contributes data-blocks
   the caller did not ask for. */

/* --- asset_browser.py ------------------------------------------------------------------ */

/* SpaceAssetInfo.is_asset_browser (bpy_extras/asset_utils.py). */
function __pl_is_asset_browser(space_data) {
  return !!(space_data && space_data.type === "FILE_BROWSER" && space_data.browse_mode === "ASSETS");
}

/* suitable_areas: the Asset Browser areas of a screen. */
function __pl_suitable_areas(screen) {
  const out = [];
  if (!screen) {
    return out;
  }
  for (const area of screen.areas) {
    const space_data = area.spaces[0];
    if (!__pl_is_asset_browser(space_data)) {
      continue;
    }
    out.push(area);
  }
  return out;
}

/* biggest_asset_browser_area: the largest Asset Browser area on the screen. */
function __pl_biggest_asset_browser_area(screen) {
  const areas = __pl_suitable_areas(screen);
  let best = null;
  let best_size = -1;
  for (const area of areas) {
    const size = area.width * area.height;
    if (size > best_size) {
      best = area;
      best_size = size;
    }
  }
  return best;
}

/* area_from_context: the current Asset Browser when the context has one, else the biggest on the
   current screen, else the biggest on another window's screen. */
function __pl_area_from_context(C) {
  if (__pl_is_asset_browser(C.space_data)) {
    return C.area;
  }
  let browser_area = __pl_biggest_asset_browser_area(C.screen);
  if (browser_area) {
    return browser_area;
  }
  for (const win of C.window_manager.windows) {
    const screen = win.screen;
    if (screen === null || screen === undefined || (C.screen && screen.name === C.screen.name)) {
      continue;
    }
    browser_area = __pl_biggest_asset_browser_area(screen);
    if (browser_area) {
      return browser_area;
    }
  }
  return null;
}

/* params: an Asset Browser area's file-browser parameters. */
function __pl_params(asset_browser) {
  return asset_browser.spaces[0].params;
}

/* active_catalog_id: the catalog the browser shows. */
function __pl_active_catalog_id(asset_browser) {
  return __pl_params(asset_browser).catalog_id;
}

/* activate_asset: select and focus the asset in the browser. */
function __pl_activate_asset(asset, asset_browser, deferred) {
  const space_data = asset_browser.spaces[0];
  space_data.activate_asset_by_id(asset, { deferred: deferred });
}

/* tag_redraw: tag every Asset Browser on the screen for redrawing. */
function __pl_tag_redraw(screen) {
  for (const area of __pl_suitable_areas(screen)) {
    area.tag_redraw();
  }
}

/* --- operators.py: shared ------------------------------------------------ */

/* An operator's report({'ERROR'}, ...) reaches a script as a RuntimeError whose message is
   "Error: <report>", so a port reports it the same way: by throwing that message. An INFO or
   WARNING report has no counterpart (script.run has no report list); where stock's flow depends
   on one, the comment says so. */
function __pl_report_error(message) {
  throw new Error("Error: " + message);
}

/* PoseAssetCreator.poll: an object in pose mode with selected bones. */
function __pl_pose_asset_creator_poll(C) {
  if (!C.object) {
    return false;
  }
  if (C.object.mode !== "POSE" || !C.object.pose) {
    return false;
  }
  const bones = __pl_selected_pose_bones_from_active_object(C);
  return !!(bones && bones.length > 0);
}

/* PoseAssetUser.poll: pose mode and an Action asset in context. */
function __pl_pose_asset_user_poll(C) {
  if (!C.object || C.object.mode !== "POSE" || !C.asset) {
    return false;
  }
  return C.asset.id_type === "ACTION";
}

/* PoseAssetUser.execute: the asset's local Action, or the one appended from its library. */
function __pl_pose_asset_user_execute(C, use_pose) {
  const asset = C.asset;
  if (asset.local_id) {
    return use_pose(C, asset.local_id);
  }
  return __pl_load_and_use_pose(C, use_pose);
}

/* POSELIB_OT_copy_as_asset.CLIPBOARD_ASSET_MARKER, shared with paste_asset. */
const __PL_CLIPBOARD_ASSET_MARKER = "ASSET-BLEND=";

/* The directory a temporary copy goes in: bpy.app.tempdir, which stock Blender always names.
   There is no fallback to the process's working directory: a relative poselib_copy_*.blend would
   land wherever the daemon happened to start, so a session without a usable temp dir is refused
   instead of writing into the CWD. */
function __pl_temp_dir() {
  let tempdir = "";
  try {
    tempdir = String(bpy.app.tempdir);
  } catch (error) {
    tempdir = "";
  }
  if (tempdir === "" || tempdir === "undefined" || tempdir === "null") {
    __pl_report_error(
      "No temporary directory is set (bpy.app.tempdir is empty): the pose asset copy needs one, and writing it relative to the daemon's working directory is refused"
    );
  }
  const absolute = tempdir[0] === "/" || tempdir[0] === "\\" || /^[A-Za-z]:[\\/]/.test(tempdir);
  if (!absolute) {
    __pl_report_error(
      "bpy.app.tempdir ('" + tempdir + "') is not an absolute directory: refusing to write the pose asset copy relative to the daemon's working directory"
    );
  }
  const last = tempdir[tempdir.length - 1];
  return last === "/" || last === "\\" ? tempdir : tempdir + "/";
}

/* The clipboard file this session owns, poselib_copy_session.blend in bpy.app.tempdir: the
   clipboard names one file, so the newest copy replaces the one before it.

   Stock writes one copied_asset.blend and overwrites it every time. A name per copy would keep
   two copies from sharing a file, but nothing reachable from here can delete the superseded one
   (the VM has no unlink and a .blend is not written through fs), so per-copy names grow the
   session's temp dir by one file per copy for as long as it lives. One owned file per session:
   a copy supersedes the previous clipboard file by writing over it, and copies repeated a
   thousand times leave one .blend behind. The path this run wrote is kept here so a later copy
   knows it replaces its own file and not one a paste still needs. */
let __pl_clipboard_path = null;

function __pl_copied_asset_path() {
  const filepath = __pl_temp_dir() + "poselib_copy_session.blend";
  /* One file per clipboard, so a copy supersedes the one before it in place. A previous path this
     run did not write (a temp dir that changed under the session) cannot be retired: nothing here
     deletes a file, and writing the new copy over it would leave the clipboard's text pointing at
     another directory. It is named, so its leftover is a fact the caller reads rather than a slow
     leak nobody mentions. */
  if (__pl_clipboard_path !== null && __pl_clipboard_path !== filepath) {
    __bl_report_warning(
      "The pose asset clipboard moved from '" + __pl_clipboard_path + "' to '" + filepath +
      "'; the old file is left for the temp directory's cleanup"
    );
  }
  return filepath;
}

/* POSELIB_OT_copy_as_asset.save_datablock: the pose Action written to a .blend of its own.

   Stock calls bpy.data.libraries.write(filepath, {action}, path_remap="NONE", fake_user=True,
   compress=True): Blender's partial library write (BLO_write_partial_*), which writes the named
   data-block and the data-blocks it uses, never the session. The host's libraryWriteAction runs
   that same partial write for one Action, so the file holds the pose (and what the pose needs),
   not the objects, packed images and scripts the session happens to have. The write is checked
   before the path is advertised: a copy that did not reach disk never becomes the clipboard. */
function __pl_save_datablock(action) {
  const filepath = __pl_copied_asset_path();
  if (filepath === "") {
    __pl_report_error("No temporary directory to write the pose asset to");
  }
  let written = false;
  /* The native write's own message: BLO_write_partial_* says which data-block or path failed, and
     a bare "could not write" would throw that detail away. */
  let failure = "";
  try {
    written = __rna.libraryWriteAction(action.name, filepath) === true;
  } catch (error) {
    written = false;
    failure = error && error.message ? String(error.message) : String(error);
  }
  if (!written) {
    __pl_report_error(
      "Could not write the pose asset to " + filepath +
      (failure === "" ? "" : ": " + failure)
    );
  }
  __pl_clipboard_path = filepath;
  return filepath;
}

/* Every bpy.data collection a library append can add to. An append brings the data-block it
   names and the data-blocks that one uses, and stock frees the whole temporary main afterwards; a
   paste keeps them, which is the point of a paste. The names each collection holds before the
   append are what tells the two apart. */
const __PL_DATABLOCKS = [
  "actions",
  "armatures",
  "brushes",
  "cache_files",
  "cameras",
  "collections",
  "curves",
  "grease_pencils",
  "images",
  "lattices",
  "libraries",
  "lightprobes",
  "lights",
  "linestyles",
  "masks",
  "materials",
  "meshes",
  "metaballs",
  "movieclips",
  "node_groups",
  "objects",
  "paint_curves",
  "palettes",
  "particles",
  "pointclouds",
  "scenes",
  "shape_keys",
  "sounds",
  "speakers",
  "texts",
  "textures",
  "volumes",
  "worlds",
];

/* The names each bpy.data collection holds now: every data-block an append adds from here on is
   one this run introduced. */
function __pl_datablock_snapshot() {
  /* Pairs, not a Map: the collections are walked in order and only names are compared. */
  const snapshot = [];
  for (const name of __PL_DATABLOCKS) {
    let collection;
    try {
      collection = D[name];
    } catch (error) {
      continue;
    }
    if (!collection) {
      continue;
    }
    const names = new Set();
    for (const item of collection) {
      names.add(item.name);
    }
    snapshot.push([name, names]);
  }
  return snapshot;
}

/* Remove every data-block an append introduced since snapshot, as stock's temporary main frees
   all of them (a paste keeps what it pasted, so it calls this only on failure). Returns the
   "collection.name" of each data-block that could not be removed, so the caller can say what a
   rollback left behind instead of claiming a clean undo. */
function __pl_remove_new_datablocks(snapshot) {
  const failed = [];
  for (const entry of snapshot) {
    const name = entry[0];
    const before = entry[1];
    let collection;
    try {
      collection = D[name];
    } catch (error) {
      continue;
    }
    if (!collection) {
      continue;
    }
    const added = [];
    for (const item of collection) {
      if (!before.has(item.name)) {
        added.push(item.name);
      }
    }
    for (const item_name of added) {
      const item = collection.get(item_name);
      if (item === null || item === undefined) {
        continue;
      }
      try {
        collection.remove(item);
      } catch (error) {
        failed.push(name + "." + item_name);
      }
    }
  }
  return failed;
}

/* List asset-marked Actions without appending. A clipboard copy made here holds one pose;
   refuse a file with more instead of silently importing unrelated data-blocks. */
function __pl_target_asset_action(filepath) {
  const assets = D.libraries.load(filepath, {types: ["actions"], assets_only: true}).actions ?? [];
  if (assets.length === 0) {
    return null;
  }
  if (assets.length > 1) {
    /* Stock pastes every asset a file carries; a clipboard copy made here holds exactly one. A
       file with several is refused before anything is appended, and the error names the file and
       every asset it would have pasted. */
    __pl_report_error(
      "Did not find a single pose asset on clipboard: '" + filepath + "' holds " + assets.length +
      " asset Actions (" + assets.join(", ") + ")"
    );
  }
  return assets[0];
}

/* PoseAssetUser._load_and_use_pose: the asset appended from its library, used and let go.

   Stock appends it into bpy.types.BlendData.temp_data(), which frees it, and everything the
   append brought with it, when the block ends. There is no temporary main here, so the Action is
   appended into the live Main (Blender suffixes a name already in use), used, and the data-block
   names of every bpy.data collection are compared with what they held before: everything the
   append introduced leaves again in the finally. Cleanup by the appended name alone would leave a
   dependency the file happened to carry behind; a same-name collision or a failing pose leaves
   neither a suffixed .001 action nor the data-blocks it dragged in. */
function __pl_load_and_use_pose(C, use_pose) {
  const asset = C.asset;
  const asset_lib_path = asset.full_library_path;
  if (!asset_lib_path) {
    __pl_report_error("Selected asset " + asset.name + " could not be located inside the asset library");
  }
  if (asset.id_type !== "ACTION") {
    __pl_report_error("Selected asset " + asset.name + " is not an Action");
  }
  const target = String(asset.name);
  const listing = D.libraries.load(asset_lib_path, {types: ["actions"]});
  if (!listing.actions?.includes(target)) {
    __pl_report_error("Selected asset " + target + " could not be located inside the asset library");
  }
  const before = __pl_datablock_snapshot();
  try {
    const action = D.libraries.load(asset_lib_path, {actions: [target]}).actions[0];
    if (action === null) {
      __pl_report_error("Selected asset " + asset.name + " is not an Action");
    }
    return use_pose(C, action);
  } finally {
    const left = __pl_remove_new_datablocks(before);
    if (left.length > 0) {
      __bl_report_warning(
        "Rollback: could not remove " + left.join(", ") + ", appended from '" + asset_lib_path + "'"
      );
    }
  }
}

/* --- pose_usage.py --------------------------------------------------------------------- */

/* _find_best_slot: the object's own slot in the action, else the first OBJECT slot. */
function __pl_find_best_slot(action, object) {
  if (action.slots.length === 0) {
    return null;
  }
  const anim_data = object.animation_data;
  if (anim_data) {
    const identifier = anim_data.last_slot_identifier;
    if (identifier) {
      const slot = action.slots.get(identifier);
      if (slot) {
        return slot;
      }
    }
  }
  for (const slot of action.slots) {
    if (slot.target_id_type === "OBJECT") {
      return slot;
    }
  }
  return null;
}

/* select_bones: select (or deselect) the pose bones the action animates. */
function __pl_select_bones(arm_object, action, select, flipped) {
  const pose = arm_object.pose;
  if (!pose) {
    return;
  }
  const slot = __pl_find_best_slot(action, arm_object);
  if (!slot) {
    return;
  }
  const seen_bone_names = new Set();
  const channelbag = __pl_channelbag_for_slot(action, slot);
  if (!channelbag) {
    return;
  }
  for (const fcurve of channelbag.fcurves) {
    const match = __PL_POSE_BONE.exec(fcurve.data_path);
    if (!match) {
      continue;
    }
    let bone_name = match[1];
    if (seen_bone_names.has(bone_name)) {
      continue;
    }
    seen_bone_names.add(bone_name);
    if (flipped) {
      bone_name = __pl_flip_name(bone_name, false);
    }
    const pose_bone = pose.bones.get(bone_name);
    if (!pose_bone) {
      continue;
    }
    pose_bone.select = select;
  }
}

/* --- operators -------------------------------------------------------------------------- */

__bl_register("asset.assign_action", {
  poll: function (C) {
    return __pl_is_action(__pl_ctx(C, "id")) && !!C.object;
  },
  exec: function (C) {
    C.object.animation_data_create().action = C.id;
    return ["FINISHED"];
  },
});

function __pl_extract_pose_slot(ob, strip, action) {
  const slot = action.slots.new(ob.id_type, ob.name);
  const animation = ob.animation_data;
  const animated = new Set();
  if (animation?.action && animation.action_slot) {
    for (const layer of animation.action.layers) {
      for (const source of layer.strips) {
        const bag = source.channelbag(animation.action_slot);
        if (bag) for (const curve of bag.fcurves) {
          animated.add(curve.array_index + ":" + curve.data_path);
        }
      }
    }
  }
  let bag = null;
  const store = (path, index, value) => {
    bag ??= strip.channelbag(slot, {ensure: true});
    const curve = bag.fcurves.new(path, {index});
    const key = curve.keyframe_points.insert(1, Number(value));
    key.handle_left_type = key.handle_right_type = "AUTO";
  };
  for (const bone of ob.pose.bones) {
    if (!bone.select) continue;
    const rotation = bone.rotation_mode === "QUATERNION" ? ["rotation_quaternion", 4]
      : bone.rotation_mode === "AXIS_ANGLE" ? ["rotation_axis_angle", 4]
      : ["rotation_euler", 3];
    for (const [prop, size] of [["location", 3], ["scale", 3], rotation, ...__PL_BBONE_PROPS]) {
      const value = bone[prop], path = bone.path_from_id(prop);
      if (size === 0) store(path, 0, value);
      else for (let i = 0; i < size; i++) store(path, i, value[i]);
    }
    if (animated.size === 0) continue;
    for (const [key, value] of bone.items()) {
      const path = bone.path_from_id("[" + JSON.stringify(key) + "]");
      if (typeof value === "number" || typeof value === "boolean") {
        if (animated.has("0:" + path)) store(path, 0, value);
      } else if (Array.isArray(value) || ArrayBuffer.isView(value)) {
        for (let i = 0; i < value.length; i++) {
          if (typeof value[i] === "number" && animated.has(i + ":" + path)) store(path, i, value[i]);
        }
      }
    }
  }
}

__bl_register("poselib.create_pose_asset", {
  poll: C => C.object?.mode === "POSE" && !!C.object.pose,
  exec: function (C, D, props) {
    if (!props.pose_name) __pl_report_error("No name set");
    const active = C.active_object ?? C.object;
    const objects = __pl_selected_objects(C).filter(ob => ob.pose);
    if (!objects.includes(active)) objects.push(active);
    const action = D.actions.new(props.pose_name);
    action.user_clear();
    const strip = action.layers.new("pose").strips.new("KEYFRAME");
    for (const ob of objects) __pl_extract_pose_slot(ob, strip, action);
    if (props.catalog_path) __rna.assetLocalCatalog(action.__h, props.catalog_path);
    else action.asset_mark();
    return ["FINISHED"];
  }
});

__bl_register("poselib.copy_as_asset", {
  poll: __pl_pose_asset_creator_poll,
  exec: function (C, D) {
    /* Creating the action, marking it an asset and generating its preview all happen inside the
       try: an exception anywhere from the first data-block to the finished preview leaves the
       transient action in the file unless the cleanup below sees it, so nothing precedes it. */
    let asset = null;
    try {
      asset = __pl_create_pose_asset_from_context(C, C.object.name);
      if (asset === null) {
        /* Stock's WARNING "No animation data found to create asset from". */
        return ["CANCELLED"];
      }
      /* The transient action exists only to be written and then discarded: whatever happens next
         (a failed write, a refused report), it leaves the file. */
      const filepath = __pl_save_datablock(asset);
      C.window_manager.clipboard = __PL_CLIPBOARD_ASSET_MARKER + filepath;
      __pl_tag_redraw(C.screen);
    } finally {
      /* A failure before the action existed has nothing to undo, and the exception keeps
         travelling: only an action this call made is cleaned up. */
      if (asset !== null) {
        /* The asset has been saved to disk, so to clean up it has to lose its asset & fake user
           status. */
        asset.asset_clear();
        asset.use_fake_user = false;
        /* The asset can be removed from the main DB, as it was purely created to be stored to
           disk, and not to be used in this file. */
        if (asset.users > 0) {
          __bl_report_warning(
            "Unexpected non-zero user count for the pose asset '" + asset.name +
            "', please report this as a bug"
          );
        }
        D.actions.remove(asset);
      }
    }
    return ["FINISHED"];
  },
});

__bl_register("poselib.paste_asset", {
  poll: function (C) {
    /* bpy_extras.asset_utils.SpaceAssetInfo.is_asset_browser, then the Current File library and
       the clipboard. Stock's poll_message_set() texts are the reasons. */
    const space_data = C.space_data;
    if (!__pl_is_asset_browser(space_data)) {
      return false;
    }
    const asset_lib_ref = space_data.params.asset_library_reference;
    if (asset_lib_ref !== "LOCAL") {
      return false;
    }
    const clipboard = C.window_manager.clipboard;
    if (!clipboard) {
      return false;
    }
    if (String(clipboard).indexOf(__PL_CLIPBOARD_ASSET_MARKER) !== 0) {
      return false;
    }
    return true;
  },
  exec: function (C, D) {
    const clipboard = String(C.window_manager.clipboard);
    const filepath = clipboard.slice(__PL_CLIPBOARD_ASSET_MARKER.length);

    /* Append only the named pose Action, not other data-blocks the file carries. */
    const target = __pl_target_asset_action(filepath);
    if (target === null) {
      /* Stock's ERROR "Did not find any assets on clipboard". */
      __pl_report_error("Did not find any assets on clipboard");
    }
    /* A paste commits what the file carries, so the new data-blocks stay; a paste that fails
       after the append leaves the file as it was, which means every data-block the append
       introduced (the Action and anything it brought) goes back out. */
    const before = __pl_datablock_snapshot();
    try {
      const asset = D.libraries.load(filepath, {actions: [target]}).actions[0];
      if (asset === null) {
        __pl_report_error("Did not find any assets on clipboard");
      }
      /* Fake User is lost when appending from another file. */
      asset.use_fake_user = true;
      /* Stock's INFO "Pasted %d assets". */

      /* Stock calls bpy.ops.asset.library_refresh() here, which bpy refuses (RuntimeError) in a
         context where it does not poll. It polls in an Asset Browser; the context that reaches
         here is one, so the call is made when it can be, as stock's own line would be. */
      if (bpy.ops.asset.library_refresh.poll()) {
        bpy.ops.asset.library_refresh();
      }

      const asset_browser_area = __pl_area_from_context(C);
      if (asset_browser_area) {
        /* Assign same catalog as in asset browser. */
        const catalog_id = __pl_active_catalog_id(asset_browser_area);
        asset.asset_data.catalog_id = catalog_id;
        __pl_activate_asset(asset, asset_browser_area, true);
      }
    } catch (error) {
      const left = __pl_remove_new_datablocks(before);
      if (left.length > 0) {
        __bl_report_warning(
          "Rollback: could not remove " + left.join(", ") + ", appended from '" + filepath + "'"
        );
      }
      throw error;
    }
    return ["FINISHED"];
  },
});

__bl_register("poselib.pose_asset_select_bones", {
  poll: __pl_pose_asset_user_poll,
  exec: function (C, D, props) {
    const select = props.select;
    const flipped = props.flipped;
    return __pl_pose_asset_user_execute(C, function (context, pose_asset) {
      for (const object of __pl_selected_objects(context)) {
        __pl_select_bones(object, pose_asset, select, flipped);
      }
      /* Stock's INFO "Selected bones from %s" / "Deselected bones from %s". */
      return ["FINISHED"];
    });
  },
});

__bl_register("poselib.restore_previous_action", {
  poll: function (C) {
    const previous = __pl_ctx(C.window_manager, "poselib_previous_action");
    if (!previous || !C.object) {
      return false;
    }
    const animation_data = C.object.animation_data;
    if (!animation_data || !animation_data.action) {
      return false;
    }
    return animation_data.action.asset_data !== null && animation_data.action.asset_data !== undefined;
  },
  exec: function (C) {
    /* This is the Action that was just created with "Create Pose Asset". It has to be re-applied
       after switching to the previous action, to ensure the character keeps the same pose. */
    const pose_action = C.object.animation_data.action;

    const previous = C.window_manager.poselib_previous_action;
    C.object.animation_data.action = previous;
    C.window_manager.poselib_previous_action = null;

    /* Stock returns {RUNNING_MODAL} and applies the pose from the modal timer
       (POSELIB_OT_restore_previous_action.modal), after the action assignment has been handled.
       The runtime has no timer pass to come back in, and the whole effect is the one below, so
       the execution is synchronous and reports FINISHED: returning RUNNING_MODAL from a call
       that has already finished would tell the caller the operator is still waiting for input.

       An Action without slots has no pose to apply: pose_apply_action() asserts that and, in a
       release build, dereferences the slot it could not find (stock 5.3.0 crashes on
       pose.apply_pose_from_action() with such an action), so it is skipped here. */
    if (pose_action.slots.length > 0) {
      C.object.pose.apply_pose_from_action(pose_action);
    }
    return ["FINISHED"];
  },
});
