
// ------------------------------------------------------------------ C++ draw code
// bl_cpanels.js holds draw functions translated from Blender's C++. This file gives them the
// C++ layout API, the RNA accessors, DNA field reads and the few kernel predicates they ask.

// Values translated code compares against that have no enumerator of their own.
const DEFAULT_FLAGS = 1 << 14;      // ITEM_R_SPLIT_EMPTY_NAME
const ERROR_LIBDATA_MESSAGE = "External library data";
const PROPERTY_SPLIT_FACTOR = 0.4;
const OPENEXR_CODEC_MASK = 0xf;
// ID type codes, as `GS(id->name)` reads them from the start of an ID name.
const ID_SCE = "SC";
const ID_NT = "NT";

const __CALL_CONTEXTS = ["INVOKE_DEFAULT", "INVOKE_REGION_WIN", "INVOKE_REGION_CHANNELS", "INVOKE_REGION_PREVIEW",
    "INVOKE_AREA", "INVOKE_SCREEN", "EXEC_DEFAULT", "EXEC_REGION_WIN", "EXEC_REGION_CHANNELS", "EXEC_REGION_PREVIEW",
    "EXEC_AREA", "EXEC_SCREEN"];
const __ALIGNMENTS = ["EXPAND", "LEFT", "CENTER", "RIGHT"];
const __EMBOSS = ["NORMAL", "NONE", "PULLDOWN_MENU", "PIE_MENU", "NONE_OR_STATUS"];
const __SEPARATORS = ["AUTO", "SPACE", "LINE"];

function __opname(name) {
    return typeof name === "string" && name.includes("_OT_")
        ? name.replace(/^(.*?)_OT_/, (_, module) => module.toLowerCase() + ".") : name;
}

// Keyword options of a layout item as the recorder takes them; absent ones are left out.
function __options_of(entries) {
    const out = {};
    for (const [key, value] of Object.entries(entries)) {
        if (value !== undefined && value !== null && value !== false) out[key] = value;
    }
    return __kw(out);
}
function __icon(icon) { return typeof icon === "string" && icon !== "NONE" ? icon : icon > 0 ? icon : undefined; }
function __itemOptions(flags, name, icon) {
    const f = flags || 0;
    return {
        text: name === null || name === undefined ? undefined : __cstr(name), icon: __icon(icon),
        expand: !!(f & 2), slider: !!(f & 4), toggle: f & 8 ? 1 : undefined, icon_only: !!(f & 32),
        event: !!(f & 64), full_event: !!(f & 128), emboss: f & 256 ? "NONE" : undefined,
        invert_checkbox: !!(f & 4096),
    };
}
function __propertyName(property) {
    return typeof property === "object" && property !== null ? property.identifier : property;
}

// `ui::Layout` over the recorder.
class __CL {
    constructor(layout) { this.l = layout; }
    __wrap(layout) { return layout === null || layout === undefined ? null : new __CL(layout); }
    row(align, heading) { return this.__wrap(this.l.row(__options_of({ align: !!align, heading }))); }
    column(align, heading) { return this.__wrap(this.l.column(__options_of({ align: !!align, heading }))); }
    column_flow(columns, align) { return this.__wrap(this.l.column_flow(__options_of({ columns, align: !!align }))); }
    grid_flow(row_major, columns, even_columns, even_rows, align) {
        return this.__wrap(this.l.grid_flow(__options_of({ row_major: !!row_major, columns: columns || undefined,
            even_columns: !!even_columns, even_rows: !!even_rows, align: !!align })));
    }
    box() { return this.__wrap(this.l.box()); }
    split(factor, align) { return this.__wrap(this.l.split(__options_of({ factor: factor || undefined, align: !!align }))); }
    menu_pie() { return this.__wrap(this.l.menu_pie()); }
    panel(C, idname, default_closed, label) {
        const [header, body] = this.l.panel(idname, __kw({ default_closed: !!default_closed }));
        if (label === undefined) return { header: this.__wrap(header), body: this.__wrap(body) };
        header.label(__kw({ text: __cstr(label) }));
        return this.__wrap(body);
    }
    panel_prop(C, data, property, label) {
        // State Blender keeps on the panel itself rather than in a record.
        const [header, body] = data.__panelState !== undefined
            ? this.l.panel(data.__panelState, __kw({ default_closed: data.default_closed }))
            : this.l.panel_prop(data, __propertyName(property));
        if (label === undefined) return { header: this.__wrap(header), body: this.__wrap(body) };
        header.label(__kw({ text: __cstr(label) }));
        return this.__wrap(body);
    }
    panel_prop_with_bool_header(C, data, property, bool_data, bool_property, label) {
        const [header, body] = this.l.panel_prop(data, __propertyName(property));
        header.use_property_split = false;
        header.prop(bool_data, __propertyName(bool_property),
            __options_of({ text: label === null || label === undefined ? undefined : __cstr(label) }));
        return { header: this.__wrap(header), body: this.__wrap(body) };
    }

    prop(data, property, ...rest) {
        if (data === null || data === undefined) return;
        if (rest.length >= 5) {
            const [index, value, flags, name, icon] = rest;
            const options = __itemOptions(flags, name, icon);
            if (index >= 0) options.index = index;
            if (value) options.value = value;
            this.l.prop(data, __propertyName(property), __options_of(options));
            return;
        }
        const [flags, name, icon] = rest;
        this.l.prop(data, __propertyName(property), __options_of(__itemOptions(flags, name, icon)));
    }
    prop_search(data, property, search, search_property, name, icon) {
        if (data === null || data === undefined || search === null || search === undefined) return;
        this.l.prop_search(data, __propertyName(property), search, __propertyName(search_property),
            __options_of({ text: name === null || name === undefined ? undefined : __cstr(name), icon: __icon(icon) }));
    }
    prop_enum(data, property, value, name, icon) {
        if (data === null || data === undefined) return;
        const id = __propertyName(property);
        const identifier = typeof value === "number" ? __enumIdentifier(data, id, value) : value;
        this.l.prop_enum(data, id, identifier,
            __options_of({ text: name === null || name === undefined ? undefined : __cstr(name), icon: __icon(icon) }));
    }
    props_enum(data, property) { this.l.props_enum(data, __propertyName(property)); }
    prop_menu_enum(data, property, name, icon) {
        this.l.prop_menu_enum(data, __propertyName(property),
            __options_of({ text: name === null || name === undefined ? undefined : __cstr(name), icon: __icon(icon) }));
    }
    prop_tabs_enum(C, data, property, highlight, highlight_property, icon_only) {
        this.l.prop_tabs_enum(data, __propertyName(property), __options_of({ icon_only: !!icon_only }));
    }
    prop_with_menu(data, property, flags, name, icon, menu) {
        if (data === null || data === undefined) return;
        this.l.prop_with_menu(data, __propertyName(property),
            __options_of({ ...__itemOptions(flags, name, icon), menu }));
    }
    prop_with_popover(data, property, ...rest) {
        const [flags, name, icon, panel] = rest.length >= 6 ? rest.slice(2) : rest;
        this.l.prop_with_popover(data, __propertyName(property),
            __options_of({ ...__itemOptions(flags, name, icon), panel }));
    }
    prop_decorator(data, property, index) {
        if (data === null || data === undefined) return;
        this.l.prop_decorator(data, __propertyName(property), __options_of({ index: index ?? undefined }));
    }
    decorator(data, property, index) { this.prop_decorator(data, property, index); }
    textbox(C, data, property) { this.l.textbox(data, __propertyName(property)); }
    textbox_with_state(data, property) { this.l.textbox(data, __propertyName(property)); }

    op(name, label, icon, context, flags) {
        const idname = __opname(name);
        const saved = this.l.operator_context;
        if (context !== undefined && context !== null) this.l.operator_context = __CALL_CONTEXTS[context];
        const f = flags || 0;
        const properties = this.l.operator(idname, __options_of({
            text: label === null || label === undefined ? undefined : __cstr(label), icon: __icon(icon),
            depress: !!(f & 1024), emboss: f & 256 ? "NONE" : undefined,
        }));
        this.l.operator_context = saved;
        __OPERATOR_IDS.set(properties, idname);
        return properties;
    }
    op_enum(name, property) { this.l.operator_enum(__opname(name), property); }
    op_menu_enum(C, name, property, label, icon) {
        const properties = this.l.operator_menu_enum(__opname(name), property,
            __options_of({ text: label === null || label === undefined ? undefined : __cstr(label), icon: __icon(icon) }));
        __OPERATOR_IDS.set(properties, __opname(name));
        return properties;
    }
    menu(name, label, icon) {
        this.l.menu(typeof name === "string" ? name : name.idname,
            __options_of({ text: label === null || label === undefined ? undefined : __cstr(label), icon: __icon(icon) }));
    }
    // A button whose menu is filled by a C++ callback: the callback is a registered menu that
    // reads its argument from the context set here.
    menu_fn(label, icon, create, argument) {
        const menu = create.__menu;
        this.l.context_pointer_set(menu.context, argument);
        this.l.menu(menu.idname, __options_of({ text: __cstr(label), icon: __icon(icon) }));
    }
    menu_contents(name) { this.l.menu_contents(name); }
    popover(C, panel, label, icon) {
        this.l.popover(panel, __options_of({ text: label === null || label === undefined ? undefined : __cstr(label),
            icon: __icon(icon) }));
    }

    label(text, icon) { this.l.label(__options_of({ text: __cstr(text ?? ""), icon: __icon(icon) })); }
    label_multiline(text, icon) { this.l.label_multiline(__options_of({ text: __cstr(text ?? ""), icon: __icon(icon) })); }
    separator(factor, type) {
        this.l.separator(__options_of({ factor: factor ?? undefined, type: type ? __SEPARATORS[type] : undefined }));
    }
    separator_spacer() { this.l.separator_spacer(); }
    progress_indicator(text, factor, type) {
        this.l.progress(__options_of({ text, factor, type: type ? "RING" : undefined }));
    }
    context_ptr_set(name, data) { if (data !== null && data !== undefined) this.l.context_pointer_set(name, data); }
    context_string_set(name, value) { this.l.context_string_set(name, value); }

    active_set(v) { this.l.active = !!v; }
    enabled_set(v) { this.l.enabled = !!v; }
    active() { return this.l.active; }
    enabled() { return this.l.enabled; }
    use_property_split_set(v) { this.l.use_property_split = !!v; }
    use_property_decorate_set(v) { this.l.use_property_decorate = !!v; }
    use_property_split() { return this.l.use_property_split; }
    emboss_set(v) { this.l.emboss = __EMBOSS[v] ?? "NORMAL"; }
    alignment_set(v) { this.l.alignment = __ALIGNMENTS[v]; }
    scale_x_set(v) { this.l.scale_x = v; }
    scale_y_set(v) { this.l.scale_y = v; }
    ui_units_x_set(v) { this.l.ui_units_x = v; }
    ui_units_y_set(v) { this.l.ui_units_y = v; }
    red_alert_set(v) { this.l.alert = !!v; }
    active_default_set(v) { this.l.active_default = !!v; }
    activate_init_set(v) { this.l.activate_init = !!v; }
    operator_context_set(v) { this.l.operator_context = __CALL_CONTEXTS[v]; }
    operator_context() { return __CALL_CONTEXTS.indexOf(this.l.operator_context); }
    fixed_size_set(v) {}
    block() { return { __block: this }; }
}
const __OPERATOR_IDS = new WeakMap();

function BKE_panel_layout_panel_state_ensure(panel, name, default_closed) {
    return { __panelState: `${panel.ptr.name}:${name}`, default_closed: !!default_closed };
}
function block_lock_set(block, lock) { if (lock) block.__block.enabled_set(false); }
function block_lock_clear(block) {}

// ------------------------------------------------------------------ values

function __cstr(value) {
    if (value === null || value === undefined) return "";
    return typeof value === "string" ? value : __isRna(value) ? __quiet(() => value.name) ?? "" : String(value);
}
function __cint(value) { return Math.trunc(Number(value ?? 0)); }
function __ELEM(value, ...options) { return options.some(option => option == value); }
function __items(value) {
    if (value === null || value === undefined) return [];
    return Array.isArray(value) ? value : __iter(value);
}
function __bind(value) { return Array.isArray(value) ? value : [value?.first, value?.second]; }
function __index_of(value, index) {
    if (value === null || value === undefined) return null;
    if (Array.isArray(value) || typeof value === "string") return value[index];
    return value[index] ?? (typeof value.values === "function" ? value.values()[index] : null);
}
function __ref_of(value) { return value ?? {}; }

function __sprintf(format, ...args) {
    let next = 0;
    return String(format).replace(/%(%|[-+ #0]*\d*(?:\.(\d+|\*))?(?:hh|h|ll|l|z)?([diufFeEgGsxX]))/g,
        (all, spec, precision, type) => {
            if (spec === "%") return "%";
            let p = precision === "*" ? args[next++] : precision === undefined ? undefined : Number(precision);
            const value = args[next++];
            if (type === "s") return p === undefined ? __cstr(value) : __cstr(value).slice(0, p);
            if ("diu".includes(type)) return String(Math.trunc(value));
            if ("fF".includes(type)) return Number(value).toFixed(p ?? 6);
            if ("xX".includes(type)) return Math.trunc(value).toString(16);
            return String(Number(Number(value).toPrecision(p || 6)));
        });
}
// `fmt::format` with the placeholders the draw code uses.
function format(template, ...args) {
    let next = 0;
    return String(template).replace(/\{\{|\}\}|\{(?::([^}]*))?\}/g, (all, spec) => {
        if (all === "{{") return "{";
        if (all === "}}") return "}";
        const value = args[next++];
        if (spec === undefined) return __cstr(value);
        const fixed = /^\.(\d+)f$/.exec(spec);
        if (fixed) return Number(value).toFixed(Number(fixed[1]));
        const general = /^\.(\d+)g$/.exec(spec);
        if (general) return String(Number(Number(value).toPrecision(Number(general[1]))));
        return __cstr(value);
    });
}
function max(a, b) { return Math.max(a, b); }
function min(a, b) { return Math.min(a, b); }
function STREQ(a, b) { return __cstr(a) === __cstr(b); }
function STRPREFIX(a, b) { return __cstr(a).startsWith(__cstr(b)); }
function STR_ELEM(a, ...options) { return options.includes(__cstr(a)); }
function UNUSED_VARS() {}
function IndexRange(a, b) {
    const [start, count] = b === undefined ? [0, a] : [a, b];
    return Array.from({ length: Math.max(0, count) }, (_, i) => start + i);
}
function BLI_findlink(list, index) { return index >= 0 ? __items_list(list)[index] ?? null : null; }
function BLI_findstring(list, value, field) { return __items_list(list).find(item => item.name === value) ?? null; }
function __items_list(list) { return Array.from(__items(list)); }
function BLI_path_is_rel(path) { return __cstr(path).startsWith("//"); }
function BLI_path_rel(path) { return __ENGINE_PATH.relpath(__cstr(path)); }
function BLI_str_format_int_grouped(value) {
    return String(Math.trunc(value)).replace(/\B(?=(\d{3})+(?!\d))/g, ",");
}

// Methods of containers and strings the C++ calls on values that are not layouts.
function __call(object, method, ...args) {
    if (object === null || object === undefined) return null;
    if (object.__h !== undefined) {
        switch (method) {
            case "zones": return __zonesOf(object);
            case "node_by_id": return args[0];
            case "input_socket": return __items_list(object.inputs)[args[0]] ?? null;
            case "output_socket": return __items_list(object.outputs)[args[0]] ?? null;
            case "segments": return __items_list(__read(object, "segments"));
            case "is_inactive": return !!__read(object, "is_inactive");
            // A socket's typed value is read through the socket.
            case "default_value_typed": return object;
            case "has_conflict": return false;
        }
    }
    if (typeof object === "string") {
        if (method === "c_str" || method === "data" || method === "ref") return object;
        if (method === "is_empty" || method === "empty") return object.length === 0;
        if (method === "size") return object.length;
        if (method === "find") return object.indexOf(args[0]);
    }
    if (typeof object[method] === "function") return object[method](...args);
    switch (method) {
        case "is_empty": return __items_list(object).length === 0;
        case "size": case "count": return __items_list(object).length;
        case "first": return __items_list(object)[0] ?? null;
        case "c_str": case "data": case "ref": return object;
    }
    throw __TypeError(`C++ method ${method} is not provided`);
}

// The zone a simulation, repeat, closure or for-each node belongs to, by its output node.
function __zonesOf(tree) {
    return { get_zone_by_node: node => {
        const output = __read(node, "paired_output") ?? node;
        return { output_node_id: output, output_node: () => output };
    } };
}

// ------------------------------------------------------------------ RNA

function __idCode(id) {
    return __isA(id, "Scene") ? "SC" : __isA(id, "NodeTree") ? "NT" : "";
}
// Lookups that fail are reported by Blender on stdout; the record shows nothing for them.
function printf() {}
const __func__ = "template";
function RNA_struct_identifier(data) { return data?.bl_rna?.identifier ?? ""; }
const __PROPERTY_TYPES = ["BOOLEAN", "INT", "FLOAT", "STRING", "ENUM", "POINTER", "COLLECTION"];
function RNA_property_type(property) { return __PROPERTY_TYPES.indexOf(property.type); }
function RNA_property_pointer_get(data, property) { return __read(data, property.identifier); }

const __METAS = new Map();
function __metaOf(data) {
    const name = data?.bl_rna?.identifier;
    if (name === undefined) return null;
    let meta = __METAS.get(name);
    if (meta === undefined) __METAS.set(name, meta = __rnaType(name));
    return meta;
}
function __metaProperty(data, property) { return __metaOf(data)?.properties.get(property) ?? null; }
function __enumItemOf(data, property, identifier) {
    return __metaProperty(data, property)?.enum_items.get(identifier)
        ?? __quiet(() => data.bl_rna.properties.get(property).enum_items.get(identifier));
}
function __enumValue(data, property, identifier) {
    if (identifier instanceof Set) {
        let bits = 0;
        for (const one of identifier) bits |= __enumValue(data, property, one);
        return bits;
    }
    return __enumItemOf(data, property, identifier)?.value ?? 0;
}
function __enumIdentifier(data, property, value) {
    const items = __metaProperty(data, property)?.enum_items.values() ?? [];
    return items.find(item => item.identifier && item.value === value)?.identifier ?? null;
}
function __isEnum(data, property) { return __metaProperty(data, property)?.type === "ENUM"; }
function __read(data, property) {
    if (data === null || data === undefined) return null;
    try { return data[property] ?? null; } catch (e) { return null; }
}

function RNA_boolean_get(data, name) { return !!__read(data, name); }
function RNA_int_get(data, name) { return __cint(__read(data, name)); }
function RNA_float_get(data, name) { return Number(__read(data, name) ?? 0); }
function RNA_string_get(data, name) { return __cstr(__read(data, name)); }
function RNA_string_length(data, name) { return __cstr(__read(data, name)).length; }
function RNA_enum_get(data, name) {
    const value = __read(data, name);
    return value === null ? 0 : typeof value === "number" ? value : __enumValue(data, name, value);
}
function RNA_pointer_get(data, name) { return __read(data, name); }
function RNA_collection_get(data, name) { return __read(data, name); }
function RNA_boolean_set(target, name, value) { if (target) target[name] = !!value; }
function RNA_int_set(target, name, value) { if (target) target[name] = __cint(value); }
function RNA_string_set(target, name, value) { if (target) target[name] = __cstr(value); }
function RNA_float_set(target, name, value) { if (target) target[name] = Number(value); }
function RNA_enum_set(target, name, value) {
    if (!target) return;
    const identifiers = __OP_ENUMS[__OPERATOR_IDS.get(target)]?.[name];
    target[name] = identifiers === undefined ? value : identifiers[value] ?? value;
}
function RNA_struct_is_a(data, type) { return __isinstance(data, { __rna: type }); }
// An operator's properties are compared by identity with the one a callback was given.
function RNA_struct_find_property(data, name) {
    return data?.__ui_local === undefined ? __metaProperty(data, name) : data.bl_rna.properties.get(name) ?? null;
}
// Modifier and effect records take their struct's icon from the enumerator that names them.
function RNA_struct_ui_icon(data) {
    const type = __read(data, "type");
    return type === null ? "NONE" : __enumItemOf(data, "type", type)?.icon ?? "NONE";
}
// A record the C++ addresses by type inside another one.
const __MEMBERS_OF_TYPE = { ImageUser: "image_user", ColorRamp: "color_ramp", CurveMapping: "mapping" };
function __asType(data, type) {
    if (data === null || data === undefined || type === undefined) return data ?? null;
    if (__isinstance(data, { __rna: type })) return data;
    const member = __MEMBERS_OF_TYPE[type];
    return member === undefined ? data : __read(data, member) ?? data;
}
function RNA_id_pointer_create(id) { return id; }
function RNA_pointer_create_discrete(owner, type, data) { return __asType(data, type); }
function RNA_pointer_create_id_subdata(id, type, data) { return __asType(data, type); }
function RNA_pointer_create_with_parent(parent, type, data) { return __asType(data, type); }

// ------------------------------------------------------------------ DNA

// The C field `field` of the struct behind `value`, read through the RNA property that
// makesrna defines on it.
function __fieldOf(value, field) {
    if (value === null || value === undefined) return null;
    if (value.__h === undefined) return value[field] ?? null;
    switch (field) {
        case "owner_id": return __ownerOf(value);
        case "data": return __quiet(() => value.data) ?? value;
        // `ModifierData` is the first member of every modifier struct.
        case "storage": case "runtime": case "modifier": case "identifier": return value;
        case "id": {
            const rows = __dnaRows(value, "id");
            // Without a mapping this is the `ID` at the start of a data-block.
            return rows === null ? value : __read(value, rows[0][1]);
        }
    }
    const special = __DNA_SPECIAL[value.bl_rna?.identifier]?.[field];
    if (special !== undefined) return special(value);
    const rows = __dnaRows(value, field);
    if (rows !== null) return __dnaValue(value, rows);
    let found;
    try { found = value[field]; } catch (e) { found = undefined; }
    if (found === undefined) {
        // DNA names a few fields RNA exposes under another name.
        const renamed = __DNA_RENAMED[field];
        if (renamed !== undefined) return renamed(value);
        throw __TypeError(`DNA field ${value.bl_rna?.identifier}.${field} has no RNA property`);
    }
    return typeof found === "string" && __isEnum(value, field) ? __enumValue(value, field, found) : found;
}
function __ownerOf(value) { return __quiet(() => value.id_data) ?? value; }
// Fields a struct's accessors compute rather than store.
const __DNA_SPECIAL = {
    GeometryNodeSetMeshNormal: { custom1: node => __enumValue(node, "mode", __read(node, "mode")) },
};
const __DNA_RENAMED = {
    output_node_id: node => __read(node, "paired_output"),
    segments_num: modifier => __items_list(__read(modifier, "segments")).length,
    // Set on menu sockets once a link gives them their items.
    enum_items: socket => socket.is_linked ? { items: [0] } : null,
    used_gpu: () => false, used_cpu: () => false,
    textbox_state_panel: () => null,
    type_legacy: node => __NODE_LEGACY[node.bl_idname] ?? 0,
    items_num: node => __items_list(__read(node, "index_switch_items") ?? __read(node, "combine_list_items")
        ?? __read(node, "enum_items") ?? __read(node, "file_output_items")).length,
    prev: value => __neighbour(value, -1), next: value => __neighbour(value, 1),
    error: () => null, ui_expand_flag: () => 0,
    // File Output node storage.
    items_count: node => __items_list(__read(node, "file_output_items")).length,
    items: node => __read(node, "file_output_items"),
};
function __neighbour(value, step) {
    const owner = __quiet(() => value.id_data);
    for (const name of ["modifiers", "shader_effects"]) {
        const list = __quiet(() => __list(owner[name]));
        const at = list?.findIndex(item => item.__h === value.__h) ?? -1;
        if (at >= 0) return list[at + step] ?? null;
    }
    const strip = __quiet(() => __CTX.scene.sequence_editor.active_strip);
    const list = __quiet(() => __list(strip.modifiers)) ?? [];
    const at = list.findIndex(item => item.name === value.name);
    return at < 0 ? null : list[at + step] ?? null;
}
function __dnaRows(value, field) {
    for (let type = value.bl_rna; type !== null && type !== undefined; type = type.base) {
        const rows = __DNA_FIELDS[type.identifier]?.[field];
        if (rows !== undefined) return rows;
    }
    return null;
}
function __dnaValue(value, rows) {
    const direct = rows.find(row => row[0] !== "b");
    if (direct !== undefined) {
        const found = __read(value, direct[1]);
        if (direct[0] === "e" && found !== null && typeof found !== "number") return __enumValue(value, direct[1], found);
        return found;
    }
    if (rows.length === 1 && !rows[0][2]) return rows[0][3] ? !__read(value, rows[0][1]) : __read(value, rows[0][1]);
    let bits = 0;
    for (const [, property, bit, negated] of rows) {
        if (!!__read(value, property) !== !!negated) bits |= bit;
    }
    return bits;
}
function node_storage(node) { return node; }

// ------------------------------------------------------------------ context

function CTX_data_scene() { return __CTX.scene; }
function CTX_data_sequencer_scene() { return __quiet(() => __C.sequencer_scene); }
function CTX_data_view_layer() { return __CTX.view_layer; }
function CTX_data_main() { return __D; }
function CTX_data_depsgraph_pointer() { return null; }
function CTX_data_active_object() { return __CTX.active_object; }
function CTX_data_engine_type() { return { idname: __CTX.scene.render.engine }; }
function CTX_wm_region() { return __CTX.region; }
function CTX_wm_space_node() { return __CTX.space_data; }
function context_active_object() { return __CTX.object; }
function editing_get(scene) { return __quiet(() => scene.sequence_editor); }
function DEG_get_evaluated(depsgraph, data) { return data ?? depsgraph; }
function ID_IS_EDITABLE(id) { return __read(id, "library") === null; }
function RE_engines_is_registered() { return true; }
const G = { is_rendering: false, moving: 0 };
function panel_custom_data_get(panel) { return panel.ptr; }
function panel_context_pointer_set(panel, name, data) { panel.layout.context_ptr_set(name, data); }
function __panel_owner(panel) { return panel.owner; }
function __panelPointers(panel, name) {
    if (!ID_IS_EDITABLE(panel.owner)) panel.layout.enabled_set(false);
    panel.layout.context_ptr_set(name, panel.ptr);
    return panel.ptr;
}
function modifier_panel_get_property_pointers(panel) { return __panelPointers(panel, "modifier"); }
function shaderfx_panel_get_property_pointers(panel) { return __panelPointers(panel, "shaderfx"); }

// ------------------------------------------------------------------ modifier and effect types

let __modifierTypes = null;
function __typeByValue(struct, table) {
    const items = __rnaType(struct).properties.get("type").enum_items.values();
    return new Map(items.filter(i => i.identifier).map(i => [i.value, table[i.identifier]]));
}
function __typeInfo(entry) {
    return { panel_register: entry !== undefined, flags: entry?.flags ?? 0, type: entry?.type ?? 0,
        is_disabled: entry?.disabled ?? null };
}
function BKE_modifier_get_info(type) {
    __modifierTypes ??= __typeByValue("Modifier", __CPANELS.modifier);
    return __typeInfo(__modifierTypes.get(type));
}
let __shaderfxTypes = null;
function BKE_shaderfx_get_info(type) {
    __shaderfxTypes ??= __typeByValue("ShaderFx", __CPANELS.shaderfx);
    return __typeInfo(__shaderfxTypes.get(type));
}
// eModifierMode
const __REALTIME = 1, __RENDER = 2, __EDITMODE = 4, __ONCAGE = 8, __DISABLE_TEMPORARY = 0x40000000;
// ModifierTypeType and the flags the predicates read.
const __ONLY_DEFORM = 1, __NON_GEOMETRICAL = 4, __SUPPORTS_MAPPING = 4, __SUPPORTS_EDITMODE = 8;
function __disabled(mti, scene, md, render) { return mti.is_disabled !== null && !!mti.is_disabled(scene, md, render); }
function BKE_modifier_supports_mapping(md) {
    const mti = BKE_modifier_get_info(__fieldOf(md, "type"));
    return mti.type === __ONLY_DEFORM || !!(mti.flags & __SUPPORTS_MAPPING);
}
function BKE_modifier_supports_cage(scene, md) {
    const mti = BKE_modifier_get_info(__fieldOf(md, "type"));
    return !__disabled(mti, scene, md, false) && !!(mti.flags & __SUPPORTS_EDITMODE) && BKE_modifier_supports_mapping(md);
}
function BKE_modifier_couldbe_cage(scene, md) {
    const mode = __fieldOf(md, "mode");
    return !!(mode & __REALTIME) && !!(mode & __EDITMODE)
        && !__disabled(BKE_modifier_get_info(__fieldOf(md, "type")), scene, md, false) && BKE_modifier_supports_mapping(md);
}
function BKE_modifiers_get_cage_index(scene, ob) {
    let last = -1, cage = -1;
    const list = __items_list(__read(ob, "modifiers"));
    for (let i = 0; i < list.length; i++) {
        const md = list[i];
        const mti = BKE_modifier_get_info(__fieldOf(md, "type"));
        if (__disabled(mti, scene, md, false) || !(mti.flags & __SUPPORTS_EDITMODE)) continue;
        const mode = __fieldOf(md, "mode");
        if (mode & __DISABLE_TEMPORARY) continue;
        const mapping = BKE_modifier_supports_mapping(md);
        if (mapping) last = i;
        if (!(mode & __REALTIME) || !(mode & __EDITMODE)) continue;
        if (!mapping) break;
        if (mode & __ONCAGE) cage = i;
    }
    return [cage, last];
}
function BKE_modifier_is_same_topology(md) {
    const type = BKE_modifier_get_info(__fieldOf(md, "type")).type;
    return type === __ONLY_DEFORM || type === __NON_GEOMETRICAL;
}
function BKE_modifier_is_non_geometrical(md) { return BKE_modifier_get_info(__fieldOf(md, "type")).type === __NON_GEOMETRICAL; }
function BKE_modifier_is_enabled(scene, md, required) {
    const mti = BKE_modifier_get_info(__fieldOf(md, "type"));
    const mode = __fieldOf(md, "mode");
    if ((mode & required) !== required) return false;
    if (scene !== null && __disabled(mti, scene, md, required === __RENDER)) return false;
    if (mode & __DISABLE_TEMPORARY) return false;
    return !(required & __EDITMODE) || !!(mti.flags & __SUPPORTS_EDITMODE);
}
function BKE_modifiers_findby_name(ob, name) { return __quiet(() => ob.modifiers.get(__cstr(name))); }
function BKE_subsurf_modifier_force_disable_gpu_evaluation_for_mesh(smd, mesh) {
    if (!__quiet(() => __C.preferences.system.use_gpu_subdivision)) return false;
    return !!__read(smd, "use_custom_normals") && __read(mesh, "normals_domain") === "CORNER";
}
function get_render_subsurf_level(render, level, for_render) {
    const scene = __CTX.scene.render;
    if (!scene.use_simplify) return level;
    return Math.min(for_render ? scene.simplify_subdivision_render : scene.simplify_subdivision, level);
}
function BKE_tracking_object_get_named(tracking, name) { return __quiet(() => tracking.objects.get(__cstr(name))); }

// ------------------------------------------------------------------ node helpers

function node_find_socket(node, in_out, identifier) {
    const sockets = in_out === 1 ? node.inputs : node.outputs;
    return __items_list(sockets).find(socket => socket.identifier === identifier) ?? null;
}
function value_node_has_gizmo() { return false; }
function get_space_editor_object(C) {
    return __quiet(() => __CTX.space_data.id_from?.data === undefined ? __CTX.object : __CTX.space_data.id_from);
}
