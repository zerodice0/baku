/* Geometry group interfaces, modifier properties, and dynamic node socket items. */
const __geometryRootOwner = new WeakMap();
function __geometryRootPanel(tree) {
  const root = __sub(tree.__h, "interface.root_panel", tree.__type, "bNodeTreeInterfacePanel");
  __geometryRootOwner.set(root, tree);
  return root;
}
function __geometryParentArg(tree, panel) {
  const owner = __geometryRootOwner.get(panel);
  if (owner === undefined) return __unwrap(panel);
  if (owner === tree) return null;
  throw __err(TypeError, "parent is in another node tree", "RNA_TYPE");
}
function __geometryInterfaceMetadata(iface, tree) {
  __adRna(iface, "NodeTreeInterface");
  const h = tree.__h;
  __member(iface, "root_panel", () => __geometryRootPanel(tree));
  __member(iface, "id_data", () => tree);
  __member(iface, "active_index", () => __host.get(h, "interface.active_index"),
    value => __host.set(h, "interface.active_index", value));
  __member(iface, "active", function () { return this.items_tree.get(this.active_index) ?? null; },
    function (item) {
      if (item == null) return;
      const index = this.items_tree.values().findIndex(it => it.__h === item.__h);
      if (index >= 0) this.active_index = index;
    });
  return iface;
}
function __geometryInterface(tree) {
  const iface = __geometryInterfaceMetadata({}, tree);
  __member(iface, "items_tree", function () { return __wrap(__host.get(tree.__h, "interface_items").__r); });
  function options(name, opts) { return name !== null && typeof name === "object" ? name : { ...(opts || {}), name }; }
  __method(iface, "new_socket", function (name, opts) {
    const o = options(name, opts);
    return __wrap(__host.geoInterfaceNew(tree.__h, __geometryParentArg(tree, o.parent), String(o.name), String(o.description ?? ""), String(o.socket_type ?? "NodeSocketFloat"), String(o.in_out ?? "INPUT"), false));
  });
  __method(iface, "new_panel", function (name, opts) {
    const o = options(name, opts);
    return __wrap(__host.geoInterfaceNew(tree.__h, __geometryParentArg(tree, o.parent), String(o.name), String(o.description ?? ""), null, null, !!o.default_closed));
  });
  __method(iface, "remove", function (item, opts) {
    if (item && item.item !== undefined) { opts = item; item = opts.item; }
    return __host.geoInterfaceRemove(tree.__h, __unwrap(item), !(opts === false || opts?.move_content_to_parent === false));
  });
  __method(iface, "copy", function (item) {
    return __wrap(__host.geoInterfaceCopy(tree.__h, __unwrap(item?.item ?? item)));
  });
  __method0(iface, "clear", function () {
    for (const item of this.items_tree.values().filter(item => __host.geoInterfaceParent(item.__h) == null)) {
      __host.geoInterfaceRemove(tree.__h, __unwrap(item), false);
    }
  });
  __method(iface, "move", function (item, to_position) {
    if (item && item.item !== undefined) { to_position = item.to_position; item = item.item; }
    return __host.geoInterfaceMove(tree.__h, __unwrap(item), undefined, to_position);
  });
  __method(iface, "move_to_parent", function (item, parent, to_position) {
    if (item && item.item !== undefined) { const o = item; item = o.item; parent = o.parent; to_position = o.to_position; }
    return __host.geoInterfaceMove(tree.__h, __unwrap(item), __geometryParentArg(tree, parent ?? null), to_position);
  });
  return iface;
}

const __itemOwners = new WeakMap();
const __itemCollections = new WeakMap();
const __editableItemFields = new Set(["name", "description", "socket_type", "data_type", "attribute_domain", "domain",
  "structure_type", "vector_socket_dimensions", "override_node_format", "save_as_render", "is_attribute"]);
const __itemIndexFields = new Set(["vector_socket_dimensions", "override_node_format", "save_as_render", "is_attribute"]);
function __itemEdit(node, key, action, id = 0, destination = 0, value = "") {
  return __host.geoEditItem(node.__h, key, action, id, destination, value);
}
function __itemId(item, node, key) {
  const owner = __itemOwners.get(item);
  if (owner?.node !== node.__h || owner.key !== key) throw __err(TypeError, "socket item does not belong to this collection", "RNA_TYPE");
  return owner.identifier;
}
function __fileItemFormat(node, item, prefix = "") {
  const data = {};
  for (const field of ["display_settings", "linear_colorspace_settings", "stereo_3d_format", "view_settings"]) {
    __member(data, field, () => __fileItemFormat(node, item, prefix + field + "."));
  }
  return __host.hi(data,
    (field) => __host.geoItemFormat(node.__h, __itemId(item, node, "file_output_items"), prefix + field),
    (field, value) => __host.geoSetItemFormat(node.__h, __itemId(item, node, "file_output_items"), prefix + field, __unwrap(value)));
}
function __geometryItems(node, key) {
  let collections = __itemCollections.get(node);
  if (!collections) { collections = new Map(); __itemCollections.set(node, collections); }
  if (collections.has(key)) return collections.get(key);
  const read = (id) => __host.geoNodeItems(node.__h, key, id);
  if (read() === undefined) { collections.set(key, undefined); return undefined; }
  const items = {};
  const wrappers = new Map();
  const edit = (...args) => __itemEdit(node, key, ...args);
  const wrap = (row) => {
    const identifier = row.identifier;
    const known = wrappers.get(identifier);
    if (known) return known;
    const item = {};
    __itemOwners.set(item, { node: node.__h, key, identifier });
    __member(item, "identifier", () => identifier);
    if (key === "file_output_items") __member(item, "format", () => __fileItemFormat(node, item));
    for (const field of Object.keys(row)) {
      if (field === "identifier") continue;
      const set = !__editableItemFields.has(field) ? undefined : value => {
        __itemId(item, node, key);
        return __itemIndexFields.has(field) ? edit(field, identifier, Number(value)) : edit(field, identifier, 0, String(value));
      };
      __member(item, field, () => __itemOwners.has(item) ? read(identifier)?.[field] : undefined, set);
    }
    Object.freeze(item);
    wrappers.set(identifier, item);
    return item;
  };
  __method(items, "remove", item => {
    item = item?.item ?? item;
    const id = __itemId(item, node, key);
    edit("remove", id);
    wrappers.delete(id);
    __itemOwners.delete(item);
  });
  __method(items, "clear", () => {
    edit("clear");
    for (const item of wrappers.values()) __itemOwners.delete(item);
    wrappers.clear();
  });
  __method(items, "move", (from_index, to_index) => {
    if (from_index !== null && typeof from_index === "object") ({from_index, to_index} = from_index);
    const from = Number(from_index);
    const to = Number(to_index);
    if (!Number.isInteger(from) || !Number.isInteger(to)) throw __err(RangeError, "invalid socket item index", "RNA_VALUE");
    const row = read()[Math.max(0, from)];
    if (row) edit("move", row.identifier, Math.max(0, to));
  });
  __member(items, "length", () => read().length);
  __method(items, "new", function (type, name) {
    if (key === "enum_items") return wrap(__host.geoNodeNewItem(node.__h, key, "", String(type?.name ?? type ?? "")));
    if (key === "index_switch_items" || key === "combine_list_items") return wrap(__host.geoNodeNewItem(node.__h, key, "", ""));
    if (key === "rasterize_items") return wrap(__host.geoNodeNewItem(node.__h, key, "SCALAR", String(type?.name ?? type ?? "")));
    if (type !== null && typeof type === "object") { name = type.name; type = type.socket_type ?? type.data_type ?? type.type; }
    return wrap(__host.geoNodeNewItem(node.__h, key, String(type), String(name ?? "")));
  });
  __method(items, "get", function (name) {
    const rows = read();
    const row = typeof name === "number" ? rows[name] : rows.find(item => item.name === name);
    return row === undefined ? null : wrap(row);
  });
  __method(items, "values", () => read().map(wrap));
  __method(items, Symbol.iterator, function () { return this.values()[Symbol.iterator](); });
  __collection_protocol(items);
  const collection = __host.hi(items, function (k) {
    const rows = read();
    const i = __index_of(k, rows.length);
    return i < 0 ? undefined : wrap(rows[i]);
  }, function () { throw __err(TypeError, "socket item collections are changed through their methods", "RNA_READ_ONLY"); });
  collections.set(key, collection);
  return collection;
}

function __geometryModifierProperties(mod) {
  const proto = {};
  const keys = () => __host.geoModifierInputs(mod.__h);
  const read = (id, field) => {
    const path = "properties.inputs." + id + "." + field;
    return __out(mod.__h, path, __host.get(mod.__h, path));
  };
  const write = (id, field, value) => __host.set(mod.__h, "properties.inputs." + id + "." + field, __unwrap(value));
  const input = (id) => {
    if (!keys().includes(id)) return undefined;
    const socket = {};
    for (const field of ["value", "type", "attribute_name"]) {
      __member(socket, field, () => read(id, field), v => write(id, field, v));
    }
    return socket;
  };
  __method(proto, "keys", keys);
  __method(proto, "get", (id, d = null) => input(String(id)) ?? d);
  __method(proto, "values", () => keys().map(input));
  const inputs = __host.hi(proto, input, function (id, value) {
    if (!keys().includes(id)) throw __err(TypeError, "unknown modifier input " + id, "RNA_TYPE");
    write(id, "value", value);
  });
  return { inputs };
}

function __geometryBakes(mod) {
  const rows = () => __host.get(mod.__h, "bakes");
  if (!Array.isArray(rows())) return undefined;
  const wrap = (row) => {
    if (!row) return null;
    const id = row.bake_id;
    const item = {};
    for (const field of Object.keys(row)) {
      const setter = field === "bake_id" || field === "bake_size" ? undefined
        : (value) => __host.set(mod.__h, "bakes." + id + "." + field, __unwrap(value));
      __member(item, field, () => rows().find(r => r.bake_id === id)?.[field], setter);
    }
    return item;
  };
  const collection = {};
  __member(collection, "length", () => rows().length);
  __method(collection, "values", () => rows().map(wrap));
  __method(collection, Symbol.iterator, () => collection.values()[Symbol.iterator]());
  return __host.hi(collection, key => {
    const list = rows();
    const index = __index_of(key, list.length);
    return index < 0 ? undefined : wrap(list[index]);
  }, () => { throw __err(TypeError, "bake collection is read-only", "RNA_READ_ONLY"); });
}

function __geometryMembers(p, type) {
  if (type === "bNodeTreeInterfaceSocket" || type === "bNodeTreeInterfacePanel") {
    __member(p, "parent", function () {
      const parent = __wrap(__host.geoInterfaceParent(this.__h));
      return parent ?? __geometryRootPanel(this.id_data);
    });
  } else if (type === "Node") {
    for (const key of ["enum_items", "index_switch_items", "bake_items", "capture_items", "repeat_items", "state_items", "input_items", "main_items", "generation_items", "output_items", "format_items", "bundle_items", "file_output_items", "list_items", "combine_list_items", "grid_items", "viewer_items", "rasterize_items"]) {
      __member(p, key, function () { return __geometryItems(this, key); });
    }
    __member(p, "enum_definition", function () { return this.bl_idname === "GeometryNodeMenuSwitch" ? this : undefined; });
    const activeItems = { GeometryNodeSimulationOutput: "state_items", GeometryNodeBake: "bake_items",
      GeometryNodeCaptureAttribute: "capture_items", GeometryNodeRepeatOutput: "repeat_items",
      GeometryNodeMenuSwitch: "enum_items" };
    __member(p, "active_item", function () {
      const key = activeItems[this.bl_idname];
      return key ? __geometryItems(this, key).get(__host.geoActiveIndex(this.__h, key)) : __out(this.__h, "active_item", __host.get(this.__h, "active_item"));
    }, function (item) {
      const key = activeItems[this.bl_idname];
      if (!key) return __host.set(this.__h, "active_item", __unwrap(item));
      if (item !== null) __itemEdit(this, key, "active_item", __itemId(item, this, key));
    });
    __member(p, "paired_output", function () {
      return ["GeometryNodeRepeatInput", "GeometryNodeSimulationInput", "GeometryNodeForeachGeometryElementInput", "NodeClosureInput"].includes(this.bl_idname)
        ? __wrap(__host.geoPairedOutput(this.__h)) : undefined;
    });
    __method(p, "pair_with_output", function (output) { return __host.geoPairZone(this.__h, __unwrap(output?.output_node ?? output)); });
  } else if (type === "Modifier" || type === "NodesModifier") {
    __member(p, "properties", function () { return this.type === "NODES" ? __geometryModifierProperties(this) : undefined; });
    __member(p, "bakes", function () { return this.type === "NODES" ? __geometryBakes(this) : undefined; });
    for (const field of ["bake_target", "bake_directory"]) {
      __member(p, field, function () { return __host.get(this.__h, field); }, function (value) { __host.set(this.__h, field, __unwrap(value)); });
    }
  }
}

function __geometryCollection(p, info) {
  if (info.of !== "interface_items") return;
  __method(p, "new", function () { throw __err(TypeError, "use tree.interface.new_socket or new_panel", "RNA_TYPE"); });
}
