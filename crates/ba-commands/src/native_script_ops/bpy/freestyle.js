function __freestyleMembers(proto, type) {
  if (type.startsWith("LineStyleColorModifier_")) {
    __color_ramp_member(proto, () => true);
  } else if (type.startsWith("LineStyleAlphaModifier_") ||
    (type.startsWith("LineStyleThicknessModifier_") && !type.endsWith("_Calligraphy") && !type.endsWith("_Noise"))) {
    __curve_mapping_member(proto, "curve", () => true);
  }
}

function __freestyleMark(element, handle, collection, index) {
  __member(element, "use_freestyle_mark",
    function () { return !!__host.mget(handle, collection, "use_freestyle_mark", index); },
    function (value) { __host.mset(handle, collection, "use_freestyle_mark", index, !!value); });
}

function __freestyleCollection(proto, info) {
  if (info.of !== "freestyle_settings.linesets") return;
  const layer = info.parent;
  __member(proto, "active_index", function () { return __host.get(layer, "freestyle_settings.linesets.active_index"); },
    function (index) { __host.set(layer, "freestyle_settings.linesets.active_index", index); });
  __member(proto, "active", function () { const i = this.active_index; return i < 0 ? null : this.get(i); });
}
