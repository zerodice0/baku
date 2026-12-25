import * as math from "mathutils";

// bpy binds the context on import, but most operations use the native Rust table.
// Only a JS implementation needs the operator bodies and their metadata.
const load = __baku_load_operators;
const known = __baku_js_operator;
const registryMap = Map;
const parse = JSON.parse;
let bpy, operators;
function table() {
  if (operators === undefined) {
    const factory = load();
    const bound = factory(math, registryMap, parse);
    if (bpy !== undefined) bound.bind(bpy);
    operators = bound;
  }
  return operators;
}
const __rs = {
  bind(value) { bpy = value; operators?.bind(value); },
  has(id) { return typeof id === "string" && known(id); },
  call(...args) { return table().call(...args); },
  poll(...args) { return table().poll(...args); },
  register(...args) { return table().register(...args); },
  install_specs(...args) { return table().install_specs(...args); },
  object_data_add(...args) { return table().object_data_add(...args); },
  add_object_align_init(...args) { return table().add_object_align_init(...args); },
  report_warning(...args) { return table().report_warning(...args); },
  warnings(...args) { return table().warnings(...args); },
  drain_warnings(...args) { return table().drain_warnings(...args); },
};
