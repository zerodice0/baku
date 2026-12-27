/* Blender 5.3 sequence editor and strip collections. */
function __vseContext() {
  __cmember("sequencer_scene", function () { return this.workspace?.sequencer_scene ?? null; });
  __cmember("selected_strips", function () { const editor = this.sequencer_scene?.sequence_editor; return editor == null ? [] : editor.strips.filter((s) => s.select); });
  __cmember("active_strip", function () { return this.sequencer_scene?.sequence_editor?.active_strip ?? null; });
}

const __MASK_POINT_REFS = new WeakMap();
function __maskPoint(spline, i) {
  const h = __unwrap(spline);
  const point = {};
  __adRna(point, "MaskSplinePoint");
  __MASK_POINT_REFS.set(point, [h, i]);
  for (const k of ["co", "handle_left", "handle_right", "weight", "handle_type", "handle_left_type", "handle_right_type",
    "select", "select_control_point", "select_left_handle", "select_right_handle"]) {
    const get = () => __host.vse("mask_point", h, i, k);
    const set = value => __host.vse("mask_point", h, i, k, __unwrap(value));
    __member(point, k, k === "co" || k.startsWith("handle_") && !k.endsWith("type")
      ? () => __custom_vec(2, "v", get, set) : get, set);
  }
  const parent = {};
  __adRna(parent, "MaskParent");
  for (const key of ["id", "id_type", "type", "parent", "sub_parent"]) {
    __member(parent, key, () => {
      const value = __host.vse("mask_point_parent", h, i, key);
      return key === "id" ? __wrap(value) : value;
    }, value => __host.vse("mask_point_parent", h, i, key, __unwrap(value)));
  }
  __member(point, "parent", () => parent);
  return point;
}

function __vseMembers(p, type) {
  if (type === "WorkSpace") {
    __member(p, "studio_sequence_tools", function () { return JSON.parse(__host.vse("studio_sequence_tools", __unwrap(this))); });
  }
  if (type === "Scene") {
    __method(p, "studio_preview_overlay", function (area) {
      return JSON.parse(__host.vse("preview_overlay", __unwrap(this), __unwrap(area)));
    });
    __method(p, "sequence_editor_create", function () { return __wrap(__host.vse("ensure", __unwrap(this))); });
    __method(p, "sequence_editor_clear", function () { __host.vse("clear", __unwrap(this)); });
    __member(p, "sequencer_colorspace_settings", function () { return __sub(this.__h, "sequencer_colorspace_settings", type); });
  } else if (type === "Strip") {
    __member(p, "colorspace_settings", function () { return __sub(this.__h, "colorspace_settings", type); });
    __method(p, "move_to_meta", function (meta) { __host.vse("move_to_meta", __unwrap(this), __unwrap(meta)); });
    __method(p, "split", function (frame, method) {
      if (frame && typeof frame === "object") {
        if (frame.ignore_connections) throw __err(Error, "disconnecting strips during split is not supported", "RNA_UNSUPPORTED");
        method = frame.split_method;
        frame = frame.frame;
      }
      return __wrap(__host.vse("split", __unwrap(this), frame, method));
    });
    __method(p, "parent_meta", function () { const p = __wrap(__host.vse("parent", __unwrap(this))); return p.__type === "Strip" ? p : null; });
    __method(p, "path_from_id", function (path) { return "sequence_editor.strips_all[" + JSON.stringify(this.name) + "]" + (path ? "." + path : ""); });
    __member(p, "elements", function () {
      const h = __unwrap(this), read = () => JSON.parse(__host.vse("elements", h));
      const proto = {};
      __member(proto, "length", () => read().length);
      const element = (i) => {
        const el = {};
        __member(el, "filename", () => read()[i].filename, (v) => __host.vse("element_set", h, i, String(v)));
        for (const k of ["orig_width", "orig_height", "orig_fps"]) __member(el, k, () => read()[i][k]);
        return el;
      };
      __method(proto, "append", (filename) => {
        __host.vse("element_append", h, String(filename));
        return element(read().length - 1);
      });
      __method(proto, "pop", (index = -1) => __host.vse("element_pop", h, Number(index)));
      __method(proto, Symbol.iterator, function* () { const n = read().length; for (let i = 0; i < n; ++i) yield element(i); });
      return __indexed_view(proto, () => read().length, element);
    });
    __member(p, "studio_retiming_keys", function () { return JSON.parse(__host.vse("retiming_keys", __unwrap(this))); });
    __member(p, "studio_elements", function () { return JSON.parse(__host.vse("elements", __unwrap(this))); });
    __member(p, "studio_media_stamp", function () { return JSON.parse(__host.vse("studio_media_stamp", __unwrap(this))); });
    __member(p, "studio_text_editing", function () { return __host.vse("studio_text_editing", __unwrap(this)); });
    __member(p, "retiming_keys", function () {
      // Only media strips carry retiming; effect and meta strips lack the property.
      if (!["IMAGE", "SCENE", "MOVIE", "SOUND"].includes(this.type)) return undefined;
      const h = __unwrap(this), read = () => JSON.parse(__host.vse("retiming_keys", h));
      const proto = {};
      __member(proto, "length", () => read().length);
      const key = (i) => {
        const k = {};
        __member(k, "timeline_frame", () => read()[i].timeline_frame, (v) => __host.vse("retime", h, "move", read()[i].timeline_frame, Number(v)));
        __member(k, "retiming_factor", () => read()[i].retiming_factor);
        __method(k, "remove", () => __host.vse("retime", h, "remove", read()[i].timeline_frame, 0));
        return k;
      };
      __method(proto, "add", (frame) => {
        frame = Number(frame?.timeline_frame ?? frame);
        __host.vse("retime", h, "add", frame, 0);
        const at = read().findIndex((k) => k.timeline_frame === frame);
        return at < 0 ? null : key(at);
      });
      __method(proto, "reset", () => __host.vse("retime", h, "reset", 0, 0));
      __method(proto, Symbol.iterator, function* () { const n = read().length; for (let i = 0; i < n; ++i) yield key(i); });
      return __indexed_view(proto, () => read().length, key);
    });
  } else if (type === "MaskSpline") {
    __member(p, "points", function () {
      const h = __unwrap(this);
      const count = () => __host.vse("mask_count", h);
      const spline = this;
      const create = (i) => __maskPoint(spline, i);
      const coll = {};
      __member(coll, "length", count);
      __method(coll, "add", (n=1) => __host.vse("mask_add_points", h, Number(n?.count ?? n)));
      __method(coll, "remove", (point) => __host.vse("mask_remove_point", h, Number(__MASK_POINT_REFS.get(point)?.[1] ?? point)));
      return __indexed_view(coll, count, create);
    });
  } else if (type === "CurvesModifier" || type === "HueCorrectModifier" || type === "EQCurveMappingData") {
    __member(p, "curve_mapping", function () {
      return __curveMapping(this.__h, type === "EQCurveMappingData" ? "AUTO_CLAMPED" : "AUTO");
    });
  } else if (type === "SoundEqualizerModifier") {
    __method(p, "new_graphic", function (min, max) {
      const low = min?.min_freq ?? min;
      const high = min?.max_freq ?? max;
      return __wrap(__host.vse("eq_add", __unwrap(this), Number(low), Number(high)));
    });
    __method(p, "clear_soundeqs", function () { __host.vse("eq_clear", __unwrap(this)); });
  } else if (type === "ColorBalanceModifier") {
    __member(p, "color_balance", function () { return __sub(this.__h, "color_balance", type); });
  }
}

function __vseCollection(p, info) {
  if (info.owner === "Mask" && info.of === "layers" || info.owner === "MaskLayer" && info.of === "splines") {
    const owner = { __r: info.parent };
    __adRna(p, info.owner === "Mask" ? "MaskLayers" : "MaskSplines");
    const action = info.owner === "Mask" ? "mask_active_layer" : "mask_active_spline";
    __member(p, "active", () => __wrap(__host.vse(action, owner)), value => __host.vse(action, owner, __unwrap(value)));
    if (info.owner === "MaskLayer") {
      __member(p, "active_point", () => {
        const point = __host.vse("mask_active_point", owner);
        return point === null ? null : __maskPoint(__wrap(point.spline), point.index);
      }, value => {
        const ref = __MASK_POINT_REFS.get(value);
        if (value != null && ref === undefined) throw new TypeError("expected a mask spline point");
        __host.vse("mask_active_point", owner, ...(ref ?? [null]));
      });
    }
  }
  if (info.of !== "strips" || (info.owner !== "SequenceEditor" && info.owner !== "Strip")) return;
  const spec = {
    new_image: ["name", "filepath", "channel", "frame_start", "fit_method"],
    new_movie: ["name", "filepath", "channel", "frame_start", "fit_method", "stream"],
    new_sound: ["name", "filepath", "channel", "frame_start", "stream"],
    new_scene: ["name", "scene", "channel", "frame_start"],
    new_clip: ["name", "clip", "channel", "frame_start"],
    new_mask: ["name", "mask", "channel", "frame_start"],
    new_meta: ["name", "channel", "frame_start"],
    new_effect: ["name", "type", "channel", "frame_start", "length", "input1", "input2"],
  };
  for (const f of Object.keys(spec)) {
    const names = spec[f];
    __method(p, f, function (...args) {
      const last = args[args.length - 1];
      const kw = last && typeof last === "object" && last.__h === undefined ? args.pop() : {};
      const params = {};
      for (let i = 0; i < names.length; ++i) params[names[i]] = args[i] === undefined ? kw[names[i]] : args[i];
      const parent = __host.vseOwner(this.__h);
      const src = params.filepath ?? params.scene ?? params.clip ?? params.mask ?? params.type ?? "";
      return __wrap(__host.vse(f, { __r: parent }, String(params.name ?? "Strip"), __unwrap(src), Number(params.channel ?? 1), Number(params.frame_start ?? 1), Number(params.length ?? ((params.frame_end === undefined && kw.frame_end === undefined) ? 1 : kw.frame_end - params.frame_start)), params.fit_method ?? "ORIGINAL", Number(params.stream ?? 0), __unwrap(params.input1 ?? null), __unwrap(params.input2 ?? null)));
    });
  }
}
