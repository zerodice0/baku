/* Render, image and view layer members. */
function __renderMembers(p, type) {
  if (type === "ViewLayer") __view_layer_members(p);
  else if (type === "Camera") __camera_members(p);
  else if (type === "Light") __light_members(p);
  else if (type === "Image") __image_members(p);
}

function __renderCollection(p, info) {
  if (info.owner === "Scene" && info.of === "render.views") {
    __member(p, "active_index", function () { return __host.get(this.__h, "active_index"); },
      function (value) { __host.set(this.__h, "active_index", value); });
    __member(p, "active", function () { return this.get(this.active_index); },
      function (view) { const index = this.values().findIndex(item => item === view); if (index >= 0) this.active_index = index; });
  }
  if (info.of === "Image") __img_install(p);
  if (info.owner === "ViewLayer" && info.of === "aovs") {
    __method0(p, "add", function () { return this.new(); });
  } else if (info.owner === "ViewLayer" && info.of === "lightgroups") {
    __method(p, "add", function (arg = "Lightgroup") {
      const name = arg && typeof arg === "object" ? arg.name : arg;
      if (arguments.length > 1 || typeof name !== "string") {
        throw __err(TypeError, "Lightgroups.add expects a name string", "RNA_TYPE");
      }
      return this.new(name);
    });
  }
}

function __view_layer_members(p) {
  const layers = new Map();
  __member(p, "cycles", function () { return __sub(this.__h, "cycles", "ViewLayer"); });
  __member(p, "objects", function () {
    const all = __out(this.__h, "objects", __host.get(this.__h, "objects"));
    let o = layers.get(all.__h);
    if (o === undefined) {
      o = __host.hi(Object.getPrototypeOf(all), __CG, __CS, __CD);
      __hidden(o, "__h", all.__h);
      const layer = this.__h;
      __member(o, "active", function () { return __wrap(__host.vlactive(layer)); }, function (ob) { if (ob === undefined) { throw __err(TypeError, "C.view_layer.objects.active = undefined: assign an object, or null for none", "RNA_VALUE"); } __host.vlsetactive(layer, ob === null ? null : ob.__h); });
      __member(o, "selected", function () { return this.filter((ob) => ob.select_get()); });
      layers.set(all.__h, o);
    }
    return o;
  });
}

function __light_members(p) {
  __method(p, "area", function (arg) {
    const matrix = arg?.matrix_world ?? arg;
    if (matrix == null || matrix.length !== 4 ||
        Array.from(matrix).some(row => row == null || row.length !== 4 || Array.from(row).some(v => !Number.isFinite(v)))) {
      throw __err(TypeError, "Light.area expects a finite 4×4 world matrix", "RNA_TYPE");
    }
    if (this.type === "AREA") {
      const scale = i => Math.hypot(matrix[0][i], matrix[1][i], matrix[2][i]);
      const second = this.shape === "RECTANGLE" || this.shape === "ELLIPSE" ? this.size_y : this.size;
      const area = this.size * scale(0) * second * scale(1);
      return this.shape === "DISK" || this.shape === "ELLIPSE" ? area * Math.PI / 4 : area;
    }
    if (this.type === "POINT" || this.type === "SPOT") {
      const radius = this.shadow_soft_size;
      return radius > 0 ? 4 * Math.PI * radius ** 2 : 4;
    }
    if (this.type === "SUN") return this.angle > 0 ? Math.PI * Math.sin(this.angle / 2) ** 2 : 1;
    return 1;
  });
}

function __camera_members(p) {
  /* Blender's Camera.view_frame: the frame's four corners at the display depth, top right
     first, then bottom right, bottom left and top left. */
  __method(p, "view_frame", function (opts) {
    const n = (v, d) => (typeof v === "number" ? v : d);
    const scene = opts !== undefined && opts !== null && opts.scene !== undefined && opts.scene !== null ? opts.scene : null;
    const fit = this.sensor_fit;
    let ax = 1, ay = 1;
    if (scene !== null) {
      const r = scene.render;
      const x = r.resolution_x * n(r.pixel_aspect_x, 1), y = r.resolution_y * n(r.pixel_aspect_y, 1);
      if (fit === "HORIZONTAL" || (fit !== "VERTICAL" && x > y)) { ay = y / x; } else { ax = x / y; }
    }
    const size = n(this.display_size, 1);
    let fx, fy, sx, sy, depth;
    if (this.type === "ORTHO") {
      const s = n(this.ortho_scale, 6);
      fx = 0.5 * s * ax; fy = 0.5 * s * ay; sx = n(this.shift_x, 0) * s; sy = n(this.shift_y, 0) * s; depth = -size;
    } else {
      const half = 0.5 * (fit === "VERTICAL" ? n(this.sensor_height, 24) : n(this.sensor_width, 36));
      const fac = size / 2;
      depth = (fac * n(this.lens, 50)) / -half; fx = fac * ax; fy = fac * ay; sx = n(this.shift_x, 0) * fac * 2; sy = n(this.shift_y, 0) * fac * 2;
    }
    return [[sx + fx, sy + fy], [sx + fx, sy - fy], [sx - fx, sy - fy], [sx - fx, sy + fy]].map((c) => __host.Vector([c[0], c[1], depth]));
  });
}

function __image_members(p) {
  __method(p, "pack", function () { __host.imgpack(this.__h); });
  __method(p, "reload", function () { __host.imgreload(this.__h); });
  __method(p, "scale", function (w, h) { if (w !== null && typeof w === "object") { h = w.height; w = w.width; } __host.imgscale(this.__h, w, h); });
  __member(p, "packed_file", function () { return __host.imgpacked(this.__h); });
  __member(p, "size", function () { return __host.imgsize(this.__h); });
  __member(p, "is_dirty", function () { return __host.imgdirty(this.__h); });
  __method(p, "studio_read_texture", function (opts) {
    return __host.imgstudio(this.__h, opts.tile ?? null, opts.frame ?? null, opts.channels, opts.max_texture,
        opts.space?.__h, !!opts.repeat, opts.window?.__h, opts.previous ?? null);
  });
  __member(p, "pixels", function () {
    const img = this, px = {};
    __member(px, "length", function () { return __host.imgpxlen(img.__h); });
    __method(px, "toArray", function () { const n = __host.imgpxlen(img.__h), a = new Float32Array(n); if (n > 0) __host.imgpx(img.__h, a, false, "Float32Array"); return Array.from(a); });
    __method(px, "slice", function (a, b) { return this.toArray().slice(a, b); });
    __method(px, Symbol.iterator, function () { return this.toArray()[Symbol.iterator](); });
    __method(px, "foreach_get", function (a, b) {
      const arr = b === undefined ? a : b;
      if (b !== undefined && a !== "pixels") { throw __err(TypeError, "Image.pixels.foreach_get: unexpected attribute '" + a + "'", "RNA_TYPE"); }
      __float_foreach(arr, false, data => __host.imgpx(img.__h, data, false, "Float32Array"));
    });
    __method(px, "foreach_set", function (a, b) {
      const arr = b === undefined ? a : b;
      if (b !== undefined && a !== "pixels") { throw __err(TypeError, "Image.pixels.foreach_set: unexpected attribute '" + a + "'", "RNA_TYPE"); }
      __float_foreach(arr, true, data => __host.imgpx(img.__h, data, true, "Float32Array"));
    });
    return __host.hi(px, function (k) {
      if (k === "then" || k === "toJSON") return undefined;
      const n = +k;
      if (!Number.isInteger(n) || String(n) !== String(k) || n < 0) return undefined;
      return __host.imgpxat(img.__h, n);
    }, function (k, v) {
      const n = +k;
      if (!Number.isInteger(n) || String(n) !== String(k) || n < 0) { throw __err(TypeError, "Image.pixels['" + k + "'] is not a pixel index", "RNA_TYPE"); }
      __host.imgpxset(img.__h, n, v);
    });
  }, function (v) {
    if (v === null || v === undefined || typeof v.length !== "number") { throw __err(TypeError, "Image.pixels = ...: expected an array or Float32Array of floats", "RNA_TYPE"); }
    const f32 = v instanceof Float32Array ? v : new Float32Array(v);
    __host.imgpx(this.__h, f32, true, "Float32Array");
  });
  __refused_members(p, "Image", ["unpack"]);
}

function __img_install(images) {
  __refused_members(images,"BlendDataImages",["load_ex"]);
  __method(images, "load", function (filepath, opts) {
    if (typeof filepath !== "string") { throw __err(TypeError, "D.images.load(filepath, options): filepath is a string", "RNA_TYPE"); }
    const check = opts !== null && typeof opts === "object" && opts.check_existing === true;
    return __wrap(__host.imgload(filepath, check));
  });
}
