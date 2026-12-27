
// ------------------------------------------------------------------ operator properties
// The redo panel and operator popups: an operator's `ot->ui` callback when it has one (the
// translated `__COPERATORS`), otherwise every property that is not hidden, as
// `uiDefAutoButsRNA` draws them. The values are the caller's; edits stay in its dialog.

const ID_AC = "AC";

// `CTX_data_mode_enum`, in the order of `eContextObjectMode`.
const __MODE_ENUM = ["EDIT_MESH", "EDIT_CURVE", "EDIT_SURFACE", "EDIT_TEXT", "EDIT_ARMATURE", "EDIT_METABALL",
    "EDIT_LATTICE", "EDIT_CURVES", "EDIT_GREASE_PENCIL", "EDIT_POINTCLOUD", "POSE", "SCULPT", "PAINT_WEIGHT",
    "PAINT_VERTEX", "PAINT_TEXTURE", "PARTICLE", "OBJECT", "PAINT_GPENCIL", "EDIT_GPENCIL", "SCULPT_GPENCIL",
    "WEIGHT_GPENCIL", "VERTEX_GPENCIL", "SCULPT_CURVES", "PAINT_GREASE_PENCIL", "SCULPT_GREASE_PENCIL",
    "WEIGHT_GREASE_PENCIL", "VERTEX_GREASE_PENCIL"];
function CTX_data_mode_enum() { return __MODE_ENUM.indexOf(__C.mode); }
function CTX_data_edit_object() { return __CTX.edit_object ?? null; }
function context_object() { return __CTX.object; }
function CTX_wm_space_file() { return __CTX.area?.type === "FILE_BROWSER" ? __CTX.space_data : null; }
function CTX_wm_area() { return __CTX.area; }
function CTX_wm_manager() { return __C.window_manager; }
function RNA_property_identifier(property) { return property.identifier; }
function RNA_property_boolean_get(data, property) { return !!__read(data, property.identifier); }

// The properties of operator `idname` as the record `op->ptr` points at. `hidden` and `items`
// are what a draw callback changes on the property definitions.
// A macro's operator reads and writes `values["MESH_OT_x.property"]` (`prefix`).
function __operatorPointer(idname, values, prefix = "") {
    const meta = JSON.parse(__ui_meta("op:" + idname) || "null");
    if (meta === null) return null;
    const rna = __rnaType("op:" + idname);
    const ptr = {};
    const local = { meta: new Map(meta.properties.map(p => [p.id, p])), items: {}, prefix,
        given: new Set(Object.keys(values).filter(k => k.startsWith(prefix)).map(k => k.slice(prefix.length))) };
    Object.defineProperty(ptr, "__ui_operator", { value: idname });
    Object.defineProperty(ptr, "__ui_local", { value: local });
    Object.defineProperty(ptr, "bl_rna", { value: rna });
    for (const p of meta.properties) {
        Object.defineProperty(ptr, p.id, {
            enumerable: true,
            get: () => values[prefix + p.id] ?? (p.type === "BOOLEAN" ? false : p.type === "STRING" ? ""
                : p.type === "ENUM" ? (p.flag ? new Set() : p.items?.find(i => i[0])?.[0] ?? "") : p.length ? new Array(p.length).fill(0) : 0),
            set: value => { values[prefix + p.id] = value; },
        });
    }
    ptr.rna_type = rna;
    return ptr;
}

// `uiDefAutoButsRNA` with `BUT_LABEL_ALIGN_NONE`.
function uiDefAutoButsRNA(layout, ptr, check, user_data) {
    let added = false;
    for (const [id, p] of ptr.__ui_local.meta) {
        if (p.hidden) continue;
        const property = ptr.bl_rna.properties.get(id);
        if (check && !check(ptr, property, user_data)) continue;
        layout.prop(ptr, property, 0, null, "NONE");
        added = true;
    }
    return added;
}

function __drawOperator(params, root) {
    const shared = __shared(params);
    const idname = params.name;
    const values = { ...params.members?.operator_values };
    const layout = new __CL(new __Layout(root, shared, undefined));
    layout.use_property_split_set(true);
    layout.use_property_decorate_set(false);
    const ptr = __operatorPointer(idname, values);
    if (ptr === null) { shared.errors.push(`unknown operator ${idname}`); return shared; }
    // A macro shows the properties of each operator it runs, one after the other.
    const steps = [...ptr.__ui_local.meta.values()].filter(p => p.type === "POINTER" && p.of?.includes("_OT_"));
    if (steps.length === 0) __drawOperatorProperties(layout, idname, ptr);
    for (const step of steps) {
        const [module, name] = step.of.split("_OT_");
        const sub = `${module.toLowerCase()}.${name}`;
        const nested = __operatorPointer(sub, values, step.id + ".");
        if (nested !== null) __drawOperatorProperties(layout, sub, nested);
    }
    return shared;
}
function __drawOperatorProperties(layout, idname, ptr) {
    const [module, name] = idname.split(".");
    const op = { layout, ptr, properties: ptr, idname, customdata: null,
        type: { idname: `${module.toUpperCase()}_OT_${name}`, srna: undefined } };
    const draw = __COPERATORS[idname];
    __guard(layout.l, idname, () => {
        if (draw !== undefined) draw(__CTX, op);
        else {
            const poll = __CPOLL_PROPERTY[idname];
            const check = poll === undefined ? undefined : (data, property) => poll(__CTX, op, property);
            if (!uiDefAutoButsRNA(layout, ptr, check)) layout.label("No Properties", "NONE");
        }
    });
}

// ------------------------------------------------------------------ callbacks written by hand

// The ID picker of a property that holds a data-block's session UID.
function template_ID_session_uid(layout, C, ptr, property, idcode) {
    const collection = { AC: "actions", AR: "armatures", BR: "brushes", CF: "cache_files", CA: "cameras",
        GR: "collections", CU: "curves", CV: "hair_curves", VF: "fonts", GD: "grease_pencils_v2",
        GP: "grease_pencils", IM: "images", KE: "shape_keys", LT: "lattices", LI: "libraries", LA: "lights",
        LP: "lightprobes", LS: "linestyles", MS: "masks", MA: "materials", ME: "meshes", MB: "metaballs",
        MC: "movieclips", NT: "node_groups", OB: "objects", PC: "paint_curves", PL: "palettes", PA: "particles",
        PT: "pointclouds", SC: "scenes", SR: "screens", SO: "sounds", SK: "speakers", TX: "texts", TE: "textures",
        VO: "volumes", WM: "window_managers", WS: "workspaces", WO: "worlds" }[__ID_CODES[idcode] ?? idcode];
    const items = collection === undefined ? [] : __quiet(() => __list(__D[collection]).map(id => [id.session_uid, id.name])) ?? [];
    layout.l.__push(__node("template_ID_session_uid",
        { owner: "", id: ptr.__ui_local.prefix + property, value: ptr[property], items }));
}
// `id_type` enumerators of the operators that remap data-blocks.
const __ID_CODES = { ACTION: "AC", ARMATURE: "AR", BRUSH: "BR", CACHEFILE: "CF", CAMERA: "CA", COLLECTION: "GR",
    CURVE: "CU", CURVES: "CV", FONT: "VF", GREASEPENCIL: "GD", GREASEPENCIL_V3: "GP", IMAGE: "IM", KEY: "KE",
    LATTICE: "LT", LIBRARY: "LI", LIGHT: "LA", LIGHT_PROBE: "LP", LINESTYLE: "LS", MASK: "MS", MATERIAL: "MA",
    MESH: "ME", META: "MB", MOVIECLIP: "MC", NODETREE: "NT", OBJECT: "OB", PAINTCURVE: "PC", PALETTE: "PL",
    PARTICLE: "PA", POINTCLOUD: "PT", SCENE: "SC", SCREEN: "SR", SOUND: "SO", SPEAKER: "SK", TEXT: "TX",
    TEXTURE: "TE", VOLUME: "VO", WINDOWMANAGER: "WM", WORKSPACE: "WS", WORLD: "WO" };

// `rna_property_name_for_type`: the value property of each attribute data type.
const __ATTRIBUTE_VALUE = { FLOAT: "value_float", FLOAT2: "value_float_vector_2d",
    FLOAT_VECTOR: "value_float_vector_3d", FLOAT4: "value_float_vector_4d", BYTE_COLOR: "value_color",
    FLOAT_COLOR: "value_color", BOOLEAN: "value_bool", INT8: "value_int", INT: "value_int",
    INT16_2D: "value_int_vector_2d", INT32_2D: "value_int_vector_2d" };
function __setAttributeUi(C, op) {
    const layout = op.layout.column(true);
    layout.use_property_split_set(true);
    layout.use_property_decorate_set(false);
    const attribute = __quiet(() => __CTX.active_object.data.attributes.active);
    const property = __ATTRIBUTE_VALUE[attribute?.data_type];
    if (property !== undefined) layout.prop(op.ptr, property, 0, attribute.name, "NONE");
}
function curves_attribute_set__set_attribute_ui(C, op) { __setAttributeUi(C, op); }
function attribute_set__set_attribute_ui(C, op) { __setAttributeUi(C, op); }
function editmesh_attribute__mesh_set_attribute_ui(C, op) { __setAttributeUi(C, op); }

// The unused data-blocks by type, as `unused_message_gen` writes them.
function __unusedMessage(linked) {
    const names = [["actions", "Action"], ["armatures", "Armature"], ["brushes", "Brush"], ["cameras", "Camera"],
        ["curves", "Curve"], ["images", "Image"], ["lights", "Light"], ["materials", "Material"], ["meshes", "Mesh"],
        ["node_groups", "NodeTree"], ["objects", "Object"], ["collections", "Collection"], ["textures", "Texture"],
        ["worlds", "World"]];
    const parts = [];
    for (let i = names.length - 1; i >= 0; i--) {
        const count = __quiet(() => __list(__D[names[i][0]])
            .filter(id => id.users === 0 && !id.use_fake_user && (id.library !== null) === linked).length) ?? 0;
        if (count) parts.push(`${count} ${count > 1 ? __UNUSED_PLURALS[names[i][1]] ?? names[i][1] + "s" : names[i][1]}`);
    }
    return parts.join(", ") || "None";
}
const __UNUSED_PLURALS = { Brush: "Brushes", Mesh: "Meshes" };
function outliner_edit__outliner_orphans_purge_ui(C, op) {
    const layout = op.layout;
    for (const [property, linked] of [["do_local_ids", false], ["do_linked_ids", true]]) {
        const column = layout.column(true);
        column.prop(op.ptr, property, 0, null, "NONE");
        const sub = column.row(true);
        sub.separator(2.67);
        sub.label(__unusedMessage(linked), "NONE");
    }
    layout.prop(op.ptr, "do_recursive", 0, null, "NONE");
}

function project_ops__project_new_ui(C, op) {
    const layout = op.layout, ptr = op.ptr;
    const labeled = text => {
        const split = layout.split(0.25, false);
        const column = split.column(false);
        column.alignment_set(3);
        column.label(text, "NONE");
        return split.row(true);
    };
    labeled("Name").prop(ptr, "name", 0, "", "NONE");
    const suggested = ptr.__ui_local.meta.get("existing_directory")?.items?.length;
    if (!ptr.directory && suggested) {
        const row = labeled("Project Root Folder");
        row.prop(ptr, "existing_directory", 0, "", "NONE");
    } else {
        labeled("Project Root Folder").prop(ptr, "directory", 0, "", "NONE");
    }
}

// The codec and sample format follow the container, as `sound_mixdown_draw` sets them.
const __PCM = ["U8", "S16", "S24", "S32", "F32", "F64"];
const __ALL_CODECS = ["AAC", "AC3", "FLAC", "MP2", "MP3", "PCM", "OPUS", "VORBIS"];
function sound_ops__sound_mixdown_draw(C, op) {
    const ptr = op.ptr, local = ptr.__ui_local;
    const layout = op.layout;
    layout.use_property_split_set(true);
    layout.use_property_decorate_set(false);
    const shown = new Set(["bitrate"]);
    const items = (property, ids) => { local.items[property] = ids; };
    const codecs = () => items("codec", __ALL_CODECS);
    switch (ptr.container) {
        case "AAC": codecs(); break;
        case "AC3": codecs(); break;
        case "FLAC":
            shown.delete("bitrate");
            codecs();
            shown.add("format");
            items("format", ["S16", "S24"]);
            break;
        case "MATROSKA":
            shown.add("codec");
            codecs();
            if (ptr.codec === "FLAC") shown.delete("bitrate");
            if (ptr.codec === "MP3") { shown.add("format"); items("format", ["S16", "S32"]); }
            if (ptr.codec === "PCM") { shown.delete("bitrate"); shown.add("format"); items("format", __PCM); }
            break;
        case "MP2": codecs(); break;
        case "MP3": shown.add("format"); items("format", ["S16", "S32"]); codecs(); break;
        case "OGG": shown.add("codec"); items("codec", ["FLAC", "OPUS", "VORBIS"]); break;
        case "WAV": shown.delete("bitrate"); shown.add("format"); items("format", __PCM); codecs(); break;
    }
    const skipped = new Set(["filepath", "directory", "filename"]);
    for (const [id, p] of local.meta) {
        const toggled = id === "bitrate" || id === "codec" || id === "format";
        if (skipped.has(id) || (toggled ? !shown.has(id) : p.hidden)) continue;
        layout.prop(ptr, id, 0, null, "NONE");
    }
}

// ------------------------------------------------------------------ `poll_property`

function RNA_property_is_set(data, property) { return data.__ui_local.given.has(property.identifier); }
function RNA_collection_is_empty(data, name) { return __items_list(__read(data, name)).length === 0; }
// A callback that makes a property editable or not; the flag is the record's `readonly`.
function RNA_def_property_flag(property, flag) { if (flag === PROP_EDITABLE) property.is_readonly = false; }
function RNA_def_property_clear_flag(property, flag) { if (flag === PROP_EDITABLE) property.is_readonly = true; }

function BKE_editmesh_from_object() { return { selectmode: __selectModeBits() }; }
function __selectModeBits() {
    const [vertex, edge, face] = Array.from(__CTX.scene.tool_settings.mesh_select_mode);
    return (vertex ? 1 : 0) | (edge ? 2 : 0) | (face ? 4 : 0);
}
function editmesh_select__edbm_select_loop_poll_property(C, op, property) {
    return property.identifier !== (__selectModeBits() & 4 ? "delimit_edge_loop" : "delimit_face_loop");
}
function editmesh_select__edbm_select_ring_poll_property(C, op, property) {
    return property.identifier !== (__selectModeBits() & 4 ? "delimit_edge_ring" : "delimit_face_loop");
}

function object_remesh__quadriflow_poll_property(C, op, property) {
    const id = property.identifier;
    if (!id.startsWith("target")) return true;
    const mode = op.ptr.mode;
    if (id === "target_edge_length" && mode !== "EDGE") return false;
    if (id === "target_ratio" && mode !== "RATIO") return false;
    if (id === "target_faces") property.is_readonly = mode !== "FACES";
    return true;
}
function rigidbody_object__mass_calculate_poll_property(C, op, property) {
    // Only the `Custom` material (-1) takes a density.
    if (property.identifier === "density") property.is_readonly = RNA_enum_get(op.ptr, "material") >= 0;
    return true;
}
function buttons_ops__file_browse_poll_property() { return true; }

// `DT_DATATYPE_IS_*` over the `DT_TYPE_*` bits.
const __DT_DOMAINS = {
    islands_precision: [1 << 24, 1 << 17, 1 << 29, 1 << 28, (1 << 28) | (1 << 29)],
    vert_mapping: [1, 1 << 2, 1 << 3, 1 << 27, 1 << 16, (1 << 16) | (1 << 27)],
    edge_mapping: [1 << 10, 1 << 8, 1 << 9, 1 << 11, 1 << 12],
    loop_mapping: [1 << 24, 1 << 17, 1 << 29, 1 << 28, (1 << 28) | (1 << 29)],
    poly_mapping: [1 << 24, 1 << 25, 1 << 26],
    layers_select_src: [1, 1 << 16, 1 << 27, (1 << 16) | (1 << 27), 1 << 28, 1 << 29, (1 << 28) | (1 << 29), 1 << 24],
};
__DT_DOMAINS.layers_select_dst = __DT_DOMAINS.layers_select_src;
function object_data_transfer__data_transfer_poll_property(C, op, property) {
    const id = property.identifier, ptr = op.ptr, local = ptr.__ui_local;
    const use_modifier = local.meta.has("modifier") && local.given.has("modifier") && !!ptr.modifier;
    if (id === "modifier") return use_modifier;
    if (use_modifier) return false;
    if (id === "use_object_transform") return !(local.meta.has("use_auto_transform") && ptr.use_auto_transform);
    if (id === "max_distance") return !local.meta.has("use_max_distance") || !!ptr.use_max_distance;
    const domain = __DT_DOMAINS[id];
    return domain === undefined || domain.includes(RNA_enum_get(ptr, "data_type"));
}

// Only the `ALIGN` mode (29) of `transform.transform` changes what the callback shows.
function transform_ops__transformops_mode(op) { return op.ptr.mode === "ALIGN" ? 29 : 0; }

// `seq::effect_type_get_min_num_inputs` and `seq::select_has_any`.
function sequencer_add__is_op_for_effect_with_inputs(scene, type) {
    const zero = [31, 30, 28, 41, 16];
    const effect = (type >= 8 && type <= 16) || (type >= 25 && type <= 31) || (type >= 40 && type <= 42);
    if (effect && !zero.includes(type)) return true;
    if (type !== 16) return false;
    return __quiet(() => __list(scene.sequence_editor.strips_all).some(strip => strip.select)) ?? false;
}

// The Apply Pose dialog asks only whether to apply the selected bones.
function pose_transform__apply_armature_pose2bones_ui(C, op) { op.layout.prop(op.ptr, "selected", 0, null, "NONE"); }
