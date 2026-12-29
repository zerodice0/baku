/* Object modifier RNA members and collections. */
let __multiresModifierProto, __nodesModifierProto;
function __modifierRnaProto(base, label) {
  if (label === "MultiresModifier") {
    if (__multiresModifierProto) return __multiresModifierProto;
    const p=Object.create(base);
    __member(p,"filepath",function(){return __ad("multires_filepath",this);},
      function(value){__ad("multires_filepath",this,__adType(value,"string","MultiresModifier.filepath"));});
    __member(p,"is_external",function(){return __ad("multires_is_external",this);});
    return __multiresModifierProto=p;
  }
  if (label === "NodesModifier") {
    if (__nodesModifierProto) return __nodesModifierProto;
    const p=Object.create(base);
    for (const [name, op] of [["is_input_used","nodes_modifier_input_used"],["is_input_visible","nodes_modifier_input_visible"]])
      __method(p,name,function(identifier){return __ad(op,this,
        __adType(identifier?.identifier??identifier,"string","NodesModifier."+name));});
    __member(p,"node_warnings",function(){
      return __array_collection(__ad("nodes_modifier_warnings",this).map(row=>__typedValue(row,"NodesModifierWarning")));
    });
    return __nodesModifierProto=p;
  }
  return base;
}

function __modifiersMembers(p, type) {
  if (type !== "Modifier") return;
  __member(p, "use_pin_to_last",
    function () { return __host.modpin(__unwrap(this)); },
    function (pinned) { __host.modpin(__unwrap(this), pinned); });
  __member(p, "vertex_indices_set", function () {
    if (this.type !== "HOOK") return undefined;
    return indices => __host.hookindices(__unwrap(this), Array.from(indices));
  });
  __member(p, "projectors", function () {
    if (this.type !== "UV_PROJECT") return undefined;
    const h = __unwrap(this), length = () => this.projector_count;
    const at = i => {
      const slot = {};
      __member(slot, "object", () => __wrap(__host.uvprojector(h, i)),
        target => __host.uvprojector(h, i, target === null ? null : __unwrap(target)));
      return slot;
    };
    const items = {};
    __member(items, "length", length);
    __method(items, "values", () => Array.from({ length: length() }, (_, i) => at(i)));
    __method(items, Symbol.iterator, function* () { for (let i = 0; i < length(); i++) yield at(i); });
    return __indexed_view(items, length, at);
  });
}

function __modifiersCollection(p, info) {
  if (info.owner === "DynamicPaintCanvasSettings" && info.of === "canvas_surfaces") {
    const owner = info.p;
    __member(p, "active_index", () => __host.get(owner, "canvas_surfaces.active_index"),
      value => __host.set(owner, "canvas_surfaces.active_index", value));
    __adRna(p, "DynamicPaintSurfaces");
    __member(p, "active", () => __out(owner, "canvas_surfaces.active", __host.get(owner, "canvas_surfaces.active")) ?? null);
    return;
  }
  if (info.owner !== "Object" || info.of !== "modifiers") return;
  __method(p, "new", function (name, type) {
    if (name !== null && typeof name === "object") {
      for (const k of Object.keys(name)) if (k !== "name" && k !== "type") {
        throw __err(TypeError, "ObjectModifiers.new(): unexpected argument '" + k + "'", "RNA_CALL");
      }
      type = name.type;
      name = name.name;
    }
    for (const [param, value] of [["name",name],["type",type]]) {
      if (value === undefined) throw __err(TypeError, "ObjectModifiers.new(): required parameter '" + param + "' missing", "RNA_CALL");
      if (typeof value !== "string") throw __err(TypeError, "ObjectModifiers.new(): '" + param + "' expects a string", "RNA_TYPE");
    }
    return __wrap(__host.make(this.__h, name, type));
  });
  __method(p, "move", function (from, to) { __host.modmove(this.__h, from, to); });
  __member(p, "active",
    function () { return __wrap(__host.modactive(this.__h)); },
    function (modifier) { __host.modactive(this.__h, modifier === null ? null : __unwrap(modifier)); });
}
