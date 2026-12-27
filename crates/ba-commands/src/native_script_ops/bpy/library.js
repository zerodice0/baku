/* Data-block libraries and linked file collections. */
function __libraryMembers(p, type) {
  if (type === "Library") {
    __adRecord(p, "packed_file", "owned", "packedfile");
    __adRecord(p, "archive_parent_library", "owned", "archive_parent_library");
    __member(p, "version", function () { return __host.librecord("version", __unwrap(this)); });
    __member(p, "is_editable", function () { return __host.librecord("is_editable", __unwrap(this)); });
    __member(p, "is_archive", function () { return __host.librecord("is_archive", __unwrap(this)); });
    __member(p, "needs_liboverride_resync", function () { return __host.librecord("needs_liboverride_resync", __unwrap(this)); });
    __member(p, "archive_libraries", function () { return __adCollection(__host.librecord("archive_libraries", __unwrap(this)).map(__wrap)); });
    __member(p, "users_id", function () {
      const users = [];
      for (const name of ["actions", "armatures", "brushes", "cameras", "curves", "grease_pencils", "collections",
        "images", "lights", "lattices", "materials", "metaballs", "meshes", "node_groups", "objects", "scenes",
        "sounds", "speakers", "textures", "texts", "fonts", "worlds"]) {
        for (const id of __D[name]) if (id.library === this) users.push(id);
      }
      return users;
    });
    __method(p, "reload", function () { __host.librecord("reload", __unwrap(this)); });
    __method(p, "unpack", function (opts) {
      __host.librecord("unpack", __unwrap(this), __libraryUnpackMethod(opts));
    });
  } else if (type === "IDOverrideLibrary") {
    __method(p, "operations_update", function () { __host.librecord("operations_update", __unwrap(this)); });
    __member(p, "properties", function () {
      this.operations_update();
      return __out(this.__h, "properties", __host.get(this.__h, "properties"));
    });
  }
  if (type === "ID" || __AD_ID_TYPES.has(type)) {
    __method(p, "override_create", function (opts) {
      const remap = opts === true || (opts && opts.remap_local_usages === true);
      return __wrap(__host.librecord("override_create", __unwrap(this), remap === true));
    });
    __method(p, "override_library_create", p.override_create);
    __method(p, "make_override_library", p.override_create);
    __method(p, "override_hierarchy_create", function (scene, view_layer, opts) {
      if (scene !== __C.scene || view_layer !== __C.view_layer || (opts && opts.reference != null)) {
        throw __err(TypeError, "override_hierarchy_create: expected the current scene/view layer without a reference hint", "RNA_TYPE");
      }
      return __wrap(__host.librecord("override_hierarchy_create", __unwrap(this), false, !!(opts && opts.do_fully_editable)));
    });
  }
}

function __libraryUnpackMethod(opts) {
  return typeof opts === "string" ? opts : (opts && opts.method !== undefined ? opts.method : "USE_ORIGINAL");
}

function __libraryCollection(p, info) {
  if (info.of === "Library") {
    __member(p, "new", () => undefined);
    __lib_install(p);
  }
  else if (info.of === "Font") __font_install(p);
}

function __libcall(op, params) { return JSON.parse(__host.lib(op, JSON.stringify(params))); }

function __libnothing(given) { return __err(TypeError, "D.libraries.load(path, {" + Object.keys(given).join(", ") + "}): nothing to load. Name data-blocks per bpy.data collection, e.g. {collections: ['Hero'], objects: ['Prop'], materials: ['Skin']}, or call D.libraries.load(path) without options to list the library", "RNA_TYPE"); }

function __libload(path, options, callback) {
  const __LIBFLAGS = ["link", "pack", "override", "relative", "assets_only", "reuse_local", "reuse_local_id",
    "set_fake", "recursive", "clear_asset_data", "create_liboverrides", "reuse_liboverrides", "create_liboverrides_runtime"];
  if (typeof path !== "string") { throw __err(TypeError, "D.libraries.load(path, options): path is a string", "RNA_TYPE"); }
  if (typeof options === "function") { callback = options; options = undefined; }
  if (callback !== undefined && typeof callback !== "function") {
    throw __err(TypeError, "D.libraries.load: the selection callback must be a function", "RNA_TYPE");
  }
  const bare = options === undefined || options === null;
  const given = bare ? {} : options;
  if (given === null || typeof given !== "object" || Array.isArray(given)) {
    throw __err(TypeError, "D.libraries.load: expected an options object", "RNA_TYPE");
  }
  if (!bare && callback === undefined && Object.keys(given).length === 0) throw __libnothing(given);
  const flags = {}; const datablocks = {}; let listingTypes = [];
  for (const key of Object.keys(given)) {
    if (key === "types") { listingTypes = Array.isArray(given[key]) ? given[key] : []; }
    else if (__LIBFLAGS.includes(key)) {
      if (typeof given[key] !== "boolean") throw __err(TypeError, key + " must be a boolean", "RNA_TYPE");
      flags[key === "reuse_local_id" ? "reuse_local" : key] = given[key];
    }
    else { datablocks[key] = given[key]; }
  }
  if (flags.pack && !flags.link) {
    throw __err(TypeError, "D.libraries.load: pack must be false if link is false", "RNA_VALUE");
  }
  if (flags.pack && (flags.override || flags.create_liboverrides)) {
    throw __err(TypeError, "D.libraries.load: create_liboverrides must be false if pack is true", "RNA_VALUE");
  }
  if (flags.create_liboverrides_runtime) {
    throw __err(TypeError, "D.libraries.load: runtime-only library overrides are not supported", "RNA_TYPE");
  }
  const types = Object.keys(datablocks);
  if (types.length === 0) {
    if (callback === undefined && Object.keys(flags).some((key) => key !== "assets_only")) throw __libnothing(given);
    const listed = __libcall("list", { path: path, assets_only: flags.assets_only === true, types: listingTypes, rna_listing: true });
    const out = { path: listed.path, version: listed.version, assets: listed.assets, catalogs: listed.catalogs };
    for (const [type, names] of Object.entries(listed.datablocks)) {
      if (names.length !== 0) out[type] = names;
    }
    const select = (choose) => {
      if (typeof choose !== "function") throw __err(TypeError, "D.libraries.load(path).with(): expected a callback", "RNA_TYPE");
      const from = Object.assign(Object.create(null), listed.datablocks);
      const to = Object.create(null);
      for (const type of Object.keys(from)) to[type] = [];
      choose(from, to);
      const selected = Object.fromEntries(Object.entries(to).filter(([_, names]) => !Array.isArray(names) || names.length > 0));
      if (Object.keys(selected).length !== 0) {
        const loaded = __lib_load_selected(path, flags, selected, false);
        for (const type of Object.keys(selected)) to[type] = loaded[type] || [];
      }
      return to;
    };
    if (callback !== undefined) return select(callback);
    __method(out, "with", select);
    return out;
  }
  if (callback !== undefined) throw __err(TypeError, "D.libraries.load: select by callback or by named IDs, not both", "RNA_TYPE");
  if (types.every((type) => Array.isArray(datablocks[type]) && datablocks[type].length === 0)) { throw __libnothing(given); }
  return __lib_load_selected(path, flags, datablocks, true);
}

function __lib_load_selected(path, flags, datablocks, require_all) {
  const got = __libcall("load", Object.assign({ path: path, datablocks: datablocks, require_all }, flags));
  const out = { path: got.path, link: got.link, override: got.override, shadowed: got.shadowed, libraries: got.libraries };
  if (got.not_in_scene !== undefined && got.not_in_scene.length > 0) out.not_in_scene = got.not_in_scene;
  for (const type of Object.keys(got.addresses)) {
    out[type] = got.addresses[type].map((address) => address === null ? null : __wrap(__host.libid(address)));
  }
  return out;
}

function __lib_install(libraries) {
  __method(libraries, "catalog", function (id, path) { return __host.libcatalog(__unwrap(id), path); });
  __method(libraries, "load", __libload);
  __method(libraries, "previews", function(path, requests) {
    return __libcall("previews", {path, requests});
  });
  __method(libraries, "write", function (path, datablocks, opts) {
    if (typeof path !== "string" || datablocks === null || datablocks === undefined || typeof datablocks[Symbol.iterator] !== "function") {
      throw __err(TypeError, "D.libraries.write(path, datablocks): expected a path and iterable of IDs", "RNA_TYPE");
    }
    const options = opts || {};
    __host.libwrite(path, Array.from(datablocks, __unwrap), options.path_remap === undefined
      ? (options.relative_remap === false ? "NONE" : "RELATIVE") : options.path_remap,
      options.fake_user === true, options.compress === true);
  });
}

function __font_install(fonts) {
  __method(fonts, "load", function (filepath, opts) {
    if (typeof filepath !== "string") { throw __err(TypeError, "D.fonts.load(filepath, options): filepath is a string", "RNA_TYPE"); }
    const check = opts !== null && typeof opts === "object" && opts.check_existing === true;
    return __wrap(__host.fontload(filepath, check));
  });
}
