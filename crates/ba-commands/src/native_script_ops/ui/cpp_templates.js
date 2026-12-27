
// ------------------------------------------------------------------ templates drawn from C++

// Widgets the studio draws itself: the C++ call becomes the same record Python's makes.
function template_id(layout, C, data, property, newop, openop, unlinkop, filter, live_icon, text) {
    layout.l.template_ID(data, property, __options_of({ new: __opname(newop), open: __opname(openop),
        unlink: __opname(unlinkop), live_icon: !!live_icon,
        text: text === null || text === undefined ? undefined : __cstr(text) }));
}
function template_color_ramp(layout, data, property, expand) {
    layout.l.template_color_ramp(data, property, __options_of({ expand: !!expand }));
}
function template_curve_mapping(layout, data, property, type, levels, brush, use_negative_slope, show_tone) {
    const kind = { 118: "VECTOR", 99: "COLOR", 104: "HUE" }[type];
    layout.l.template_curve_mapping(data, property, __options_of({ type: kind, levels: !!levels, brush: !!brush,
        use_negative_slope: !!use_negative_slope, show_tone: !!show_tone }));
}
function template_curve_profile(layout, data, property) { layout.l.template_curveprofile(data, property); }
function template_color_picker(layout, data, property, value_slider, lock, lock_luminosity, cubic) {
    layout.l.template_color_picker(data, property, __options_of({ value_slider: !!value_slider, lock: !!lock,
        lock_luminosity: !!lock_luminosity, cubic: !!cubic }));
}
function template_crypto_picker(layout, data, property, icon) {
    const properties = layout.op("UI_OT_eyedropper_color", "", icon);
    properties.prop_data_path = property === "add" ? "matte_add" : "matte_remove";
    void data;
}
function template_component_menu(layout, data, property, name) {
    layout.l.template_component_menu(data, property, __options_of({ name: __cstr(name) }));
}
function template_tree_interface(layout, C, interface_) { layout.l.template_node_tree_interface(interface_); }
function template_uilist(layout, C, type, id, data, property, active_data, active_property, tooltip, rows, maxrows,
    layout_type) {
    layout.l.template_list(type, __cstr(id), data, property, active_data, active_property,
        __options_of({ rows: rows || undefined, maxrows: maxrows || undefined, type: layout_type === 2 ? "GRID" : undefined }));
}
// `uiTemplateImage`: source, file path, generated settings, footage information, animation,
// multiview and color space of an image pointer.
function uiTemplateImage(layout, C, data, property, image_user, compact, multiview) {
    const image = __quiet(() => data[property]) ?? null;
    layout.context_ptr_set("edit_image", image);
    layout.context_ptr_set("edit_image_user", image_user);
    const space = __CTX.space_data?.type === "IMAGE_EDITOR" ? __CTX.space_data : null;
    if (!compact && (space === null || image_user?.__h !== space.image_user?.__h)) {
        template_id(layout, C, data, property, image === null ? "IMAGE_OT_new" : null, "IMAGE_OT_open", null);
        if (image !== null) layout.separator();
    }
    if (image === null) return;
    const source = __read(image, "source");
    if (source === "VIEWER") {
        __imageInfo(layout, image, image_user);
        if (__read(image, "type") === "RENDER_RESULT") __imagePasses(layout, image_user);
        return;
    }
    const dirty = !!__read(image, "is_dirty");
    if (dirty) {
        const row = layout.row(true);
        row.op("image.save", "Save", "NONE");
        row.op("image.reload", "Discard", "NONE");
        layout.separator();
    }
    layout = layout.column(false);
    layout.enabled_set(!dirty);
    layout.use_property_decorate_set(false);
    const source_column = layout.column(false);
    source_column.use_property_split_set(true);
    source_column.prop(image, "source", 0, null, "NONE");

    const packed = !!__read(image, "packed_file");
    if (source !== "GENERATED" && !(packed && !__cstr(__read(image, "filepath")))) {
        layout.separator();
        const row = layout.row(true);
        row.op(packed ? "image.unpack" : "image.pack", "", packed ? "PACKAGE" : "UGLYPACKAGE");
        const sub = row.row(true);
        sub.enabled_set(!packed);
        sub.prop(image, "filepath", 0, "", "NONE");
        sub.op("image.file_browse", "", "FILEBROWSER");
        sub.op("image.reload", "", "FILE_REFRESH");
    }
    if (source === "GENERATED") {
        layout.separator();
        const column = layout.column(false);
        column.use_property_split_set(true);
        const size = column.column(true);
        size.prop(image, "generated_width", 0, "X", "NONE");
        size.prop(image, "generated_height", 0, "Y", "NONE");
        column.prop(image, "use_generated_float", 0, null, "NONE");
        column.separator();
        column.prop(image, "generated_type", 2, "Type", "NONE");
        if (__read(image, "generated_type") === "BLANK") column.prop(image, "generated_color", 0, null, "NONE");
    } else if (!compact) {
        __imageInfo(layout, image, image_user);
    }
    if (__read(image, "type") === "MULTILAYER") {
        layout.separator();
        __imagePasses(layout, image_user);
    }
    if (source === "MOVIE" || source === "SEQUENCE") {
        layout.separator();
        const column = layout.column(true);
        column.use_property_split_set(true);
        const sub = column.column(true);
        const row = sub.row(true);
        row.prop(image_user, "frame_duration", 0, "Frames", "NONE");
        row.op("IMAGE_OT_match_movie_length", "", "FILE_REFRESH");
        sub.prop(image_user, "frame_start", 0, "Start", "NONE");
        sub.prop(image_user, "frame_offset", 0, null, "NONE");
        column.prop(image_user, "use_cyclic", 0, null, "NONE");
        column.prop(image_user, "use_auto_refresh", 0, null, "NONE");
        if (source === "MOVIE" && !compact) column.prop(image, "use_deinterlace", 0, "Deinterlace", "NONE");
    }
    if (multiview && !compact && __CTX.scene.render.use_multiview) {
        layout.separator();
        const column = layout.column(false);
        column.use_property_split_set(true);
        column.prop(image, "use_multiview", 0, null, "NONE");
        if (__read(image, "use_multiview")) image_buttons__uiTemplateImageViews(layout, image);
    }
    layout.separator();
    const column = layout.column(false);
    column.use_property_split_set(true);
    interface_template_color_management__template_colorspace_settings(column, image, "colorspace_settings");
    if (compact) return;
    if (source !== "GENERATED" && ["32", "64", "128"].includes(String(__read(image, "depth")))) {
        const sub = column.column(false);
        sub.prop(image, "alpha_mode", 0, "Alpha", "NONE");
        sub.active_set(!IMB_colormanagement_space_name_is_data(__quiet(() => image.colorspace_settings.name)));
    }
    if (source !== "GENERATED" && __read(image, "is_float")) column.prop(image, "use_half_precision", 0, null, "NONE");
    column.prop(image, "use_view_as_render", 0, null, "NONE");
    column.prop(image, "seam_margin", 0, null, "NONE");
}
// `uiTemplateImageInfo`.
function __imageInfo(layout, image, image_user) {
    const column = layout.column(true);
    column.alignment_set(3);
    const size = __quiet(() => Array.from(image.size)) ?? [0, 0];
    if (!size[0]) column.label("Cannot Load Image", "NONE");
    else {
        const channels = __read(image, "channels") ?? 4;
        const alpha = [32, 64, 128].includes(__read(image, "depth"));
        const kind = __read(image, "is_float")
            ? channels !== 4 ? `${channels} float channel(s)` : alpha ? " RGBA float" : " RGB float"
            : alpha ? " RGBA byte" : " RGB byte";
        column.label(`${size[0]} \u00d7 ${size[1]}, ${kind}`, "NONE");
    }
    const source = __read(image, "source");
    if (source === "SEQUENCE" || source === "MOVIE") {
        const frame = BKE_image_user_frame_get(image_user, __CTX.scene.frame_current);
        const duration = source === "MOVIE" ? __read(image, "frame_duration") ?? 0 : 0;
        const file = String(__read(image, "filepath") ?? "").split(/[\\/]/).pop();
        column.label(duration > 0 ? `Frame ${frame} / ${duration}`
            : source === "SEQUENCE" && size[0] ? `Frame ${frame}: ${file}` : `Frame ${frame}`, "NONE");
    }
}
// The layer and pass of a render result or multilayer image.
function __imagePasses(layout, image_user) {
    const row = layout.row(true);
    row.prop(image_user, "multilayer_layer", 0, "Layer", "NONE");
    row.prop(image_user, "multilayer_pass", 0, "Pass", "NONE");
}
function uiTemplateImageFormatViews(layout, settings) { layout.l.template_image_views(settings); }
function uiTemplateMovieClip(layout, C, data, property, compact) {
    const clip = __read(data, property);
    layout.context_ptr_set("edit_movieclip", clip);
    if (!compact) template_id(layout, C, data, property, null, "CLIP_OT_open", null);
    if (clip === null) return;
    layout.row(false).label("File Path:", "NONE");
    const row = layout.row(true);
    row.prop(clip, "filepath", 0, "", "NONE");
    row.op("clip.reload", "", "FILE_REFRESH");
    const col = layout.column(true);
    col.separator();
    col.prop(clip, "frame_start", 0, "Start Frame", "NONE");
    col.prop(clip, "frame_offset", 0, "Frame Offset", "NONE");
    col.separator();
    interface_template_color_management__template_colorspace_settings(col, clip, "colorspace_settings");
}

function __clipInformation(layout, clip, user) {
    if (!clip || !user) return;
    const current = user.frame_current - clip.frame_start + 1;
    const end = clip.frame_duration;
    const info = __quiet(() => clip._studio_frame_info(current));
    const [width, height] = info?.[0] ?? clip.size;
    let description = `${width} x ${height}, ${info?.[1] ?? "failed to load"}`;
    if (info?.[2] > 0) description += `, ${info[2].toFixed(2)} fps`;
    const col = layout.column(false);
    col.alignment_set(3);
    col.label(description, "NONE");
    col.label(`Frame: ${current <= end ? current : "-"} / ${end}`, "NONE");
    if (clip.source === "SEQUENCE") col.label(`File: ${current <= end ? info?.[3] ?? "-" : "-"}`, "NONE");
}
function template_node_socket(layout, C, color) { layout.l.template_node_socket(__kw({ color })); }

// Lists whose rows C++ draws are registered like Python's UIList classes.
function __cppList(name, draw_item) {
    __REGISTERED[name] = () => ({
        draw_item(C, layout, data, item, icon, active_data, active_property, index, flag) {
            draw_item(new __CL(layout), data, item, index);
        },
    });
}
// Menus C++ fills from a callback are registered like Python's Menu classes; the callback's
// argument arrives as the context member `context`.
function __cppMenu(idname, label, draw) {
    __REGISTERED[idname] = __class(idname, "bpy.types", [__TYPES.Menu], d => {
        d.bl_label = label;
        d.draw = (self, C) => draw(new __CL(self.layout), C);
    });
}
function __cppCallbackMenu(idname, context, draw) {
    __cppMenu(idname, "", (layout, C) => draw(C, layout, C[context]));
    return { idname, context };
}
function __menuCallback(create, idname, context) { create.__menu = __cppCallbackMenu(idname, context, create); }

// Blender's bundled bl_pkg appends these controls to the active repository menu.
__def("bl_pkg.bl_extension_ui:extensions_repo_active_draw", () => {
    __ns("bl_pkg.bl_extension_ui").extensions_repo_active_draw = (self, C) => {
        const extensions = C.preferences.extensions;
        const repo = extensions.repos[extensions.active_repo];
        const layout = self.layout;
        if (repo) layout.context_pointer_set("extension_repo", repo);
        layout.operator(repo?.use_remote_url ? "extensions.repo_sync_all" : "extensions.repo_refresh_all",
            __kw({text: "", icon: "FILE_REFRESH"})).use_active_only = true;
        layout.separator();
        layout.menu("USERPREF_MT_extensions_active_repo_extra", __kw({text: "", icon: "DOWNARROW_HLT"}));
    };
});
__addons([["USERPREF_MT_extensions_active_repo", "append", "bl_pkg.bl_extension_ui:extensions_repo_active_draw"]]);
__cppMenu("USERPREF_MT_extensions_active_repo_extra", "Active Extension Repository", layout => {
    layout.l.operator("extensions.package_upgrade_all",
        __kw({text: "Install Available Updates", icon: "IMPORT"})).use_active_only = true;
    layout.l.operator("extensions.repo_unlock", __kw({text: "Force Unlock Repository...", icon: "UNLOCKED"}));
});

__cppList("COLLECTION_UL_exporter_list", (layout, data, item) => {
    const row = layout.row(false);
    row.emboss_set(1);
    row.prop(item, "name", 0, "", "NONE");
});
__cppList("UI_UL_cache_file_layers", (layout, data, item) => {
    const row = layout.row(true);
    row.prop(item, "hide_layer", 256, "", "NONE");
    row.prop(item, "filepath", 256, "", "NONE");
});
__cppList("DATA_UL_nodes_modifier_data_blocks", (layout, data, item) => {
    const library = __cstr(__read(item, "lib_name"));
    const name = library ? `${__read(item, "id_name")} [${library}]` : __cstr(__read(item, "id_name"));
    layout.row(true).prop(item, "id", 0, name, "NONE");
});

// ------------------------------------------------------------------ socket item lists

function draw_items_list_with_operators(accessor_name, C, layout, tree, node) {
    const accessor = __ITEM_ACCESSORS[accessor_name];
    __cppList(accessor.list, (row_layout, data, item) => {
        const row = row_layout.row(true);
        if (accessor.has_type) template_node_socket(row, C, __read(item, "color"));
        row.emboss_set(1);
        row.prop(item, "name", 0, "", "NONE");
    });
    const row = layout.row(false);
    template_uilist(row, C, accessor.list, "", node, accessor.items, node, accessor.active_index, null, 3, 5, 0);
    const ops_col = row.column(false);
    const add_remove = ops_col.column(true);
    add_remove.op(accessor.add_item, "", "ADD");
    add_remove.op(accessor.remove_item, "", "REMOVE");
    const up_down = ops_col.column(true);
    RNA_enum_set(up_down.op(accessor.move_item, "", "TRIA_UP"), "direction", 0);
    RNA_enum_set(up_down.op(accessor.move_item, "", "TRIA_DOWN"), "direction", 1);
}
function draw_active_item_props(accessor_name, tree, node, draw) {
    const accessor = __ITEM_ACCESSORS[accessor_name];
    const items = __items_list(__read(node, accessor.items));
    const active = __read(node, accessor.active_index) ?? -1;
    if (active >= 0 && active < items.length) draw(items[active]);
}
function draw_extend_socket_fn(accessor_name) {
    return params => {
        const accessor = __ITEM_ACCESSORS[accessor_name];
        params.layout.emboss_set(1);
        const properties = params.layout.op(accessor.add_item, "", "ADD");
        properties.node_identifier = __quiet(() => params.node.identifier) ?? 0;
        properties.show_dialog = true;
        properties.init_from_active = false;
    };
}

// ------------------------------------------------------------------ node helpers written by hand

function node_shader_output_aov__aov_icon(view_layer, data) {
    const name = __cstr(__read(data, "aov_name"));
    const aov = name ? __items_list(__read(view_layer, "aovs")).find(a => a.name === name) : undefined;
    return aov?.type === "COLOR" ? "NODE_SOCKET_RGBA" : aov?.type === "VALUE" ? "NODE_SOCKET_FLOAT" : "RECORD_OFF";
}
function node_geo_index_switch__draw_item_socket(params) { params.draw_standard(params.layout); }
function drawnode__node_buts_curvecol(layout, C, data) {
    template_curve_mapping(layout, data, "mapping", 99, false, false, false, data.id_data.bl_idname === "CompositorNodeTree");
}
function drawnode__node_composit_buts_huecorrect(layout, C, data) {
    template_curve_mapping(layout, data, "mapping", 104, false, false, false, false);
}
function BKE_image_user_frame_get(image_user, frame) {
    const length = __read(image_user, "frame_duration") ?? 0;
    if (!length) return 0;
    let current = frame - (__read(image_user, "frame_start") ?? 1) + 1;
    if (__read(image_user, "use_cyclic")) {
        current %= length;
        if (current < 0) current += length;
        if (current === 0) current = length;
    }
    current = Math.min(Math.max(current, 0), length);
    return current + (__read(image_user, "frame_offset") ?? 0);
}
function BKE_image_is_dirty(image) { return !!__read(image, "is_dirty"); }
function IMB_colormanagement_space_name_is_data(name) {
    return name === "Non-Color" || name === "Raw" || name === "Utility - Raw";
}
function RNA_property_enum_get(data, property) { return RNA_enum_get(data, property.identifier); }
function node_composite_render_layers__node_draw_buttons(layout, C, node) {
    template_id(layout, C, node, "scene", null, null, null);
    const scene = __read(node, "scene");
    if (scene === null) return;
    const column = layout.column(false);
    const row = column.row(true);
    row.prop(node, "layer", DEFAULT_FLAGS, "", "NONE");
    const layer = __cstr(__read(node, "layer"));
    if (!layer) return;
    const properties = row.op("RENDER_OT_render", "", "RENDER_STILL");
    properties.layer = layer;
    properties.scene = scene.name;
}

// The output path preview of the File Output node.
function node_composite_file_output__output_paths_layout(layout, C, suffix, node, image_format) {
    const scene = __CTX.scene;
    const directory = __cstr(__read(node, "directory"));
    const name = __cstr(__read(node, "file_name")) + __cstr(suffix);
    const views = __quiet(() => scene.render.use_multiview) && __read(image_format, "views_format") === "INDIVIDUAL"
        ? __items_list(scene.render.views).filter(view => view.use) : [{ file_suffix: "" }];
    for (const view of views) {
        const base = __ENGINE_PATH.join(directory || "//", name);
        const frame = String(scene.frame_current).padStart(4, "0");
        let path = /#+/.test(base) ? base.replace(/#+/, hashes => String(scene.frame_current).padStart(hashes.length, "0"))
            : base + frame;
        path += view.file_suffix;
        if (__read(node, "use_file_extension") !== false) path += __extensionOf(__read(image_format, "file_format"));
        layout.label(path, "FILE_IMAGE");
    }
}
function __extensionOf(format) {
    return { BMP: ".bmp", IRIS: ".rgb", PNG: ".png", JPEG: ".jpg", JPEG2000: ".jp2", TARGA: ".tga", TARGA_RAW: ".tga",
        CINEON: ".cin", DPX: ".dpx", OPEN_EXR: ".exr", OPEN_EXR_MULTILAYER: ".exr", HDR: ".hdr", TIFF: ".tif",
        WEBP: ".webp" }[format] ?? "";
}

// ------------------------------------------------------------------ simulation and bake nodes

function node_geo_simulation__draw_simulation_state(C, layout, tree, node) {
    const panel = layout.panel(C, "simulation_state_items", false, "Simulation State");
    if (panel === null) return;
    draw_items_list_with_operators("SimulationItemsAccessor", C, panel, tree, node);
    draw_active_item_props("SimulationItemsAccessor", tree, node, item => {
        panel.use_property_split_set(true);
        panel.use_property_decorate_set(false);
        panel.prop(item, "socket_type", 0, null, "NONE");
        if (__ATTRIBUTE_TYPES.has("NodeSocket" + __socketTypeName(__read(item, "socket_type")))) {
            panel.prop(item, "attribute_domain", 0, null, "NONE");
        }
    });
}
function node_geo_bake__draw_bake_items(C, layout, node) {
    const panel = layout.panel(C, "bake_items", false, "Bake Items");
    if (panel === null) return;
    draw_items_list_with_operators("BakeItemsAccessor", C, panel, node.id_data, node);
    draw_active_item_props("BakeItemsAccessor", node.id_data, node, item => {
        panel.use_property_split_set(true);
        panel.use_property_decorate_set(false);
        panel.prop(item, "socket_type", 0, null, "NONE");
        if (__ATTRIBUTE_TYPES.has("NodeSocket" + __socketTypeName(__read(item, "socket_type")))) {
            panel.prop(item, "attribute_domain", 0, null, "NONE");
            panel.prop(item, "is_attribute", 0, null, "NONE");
        }
    });
}
// The socket class an item's socket type identifier names.
function __socketTypeName(type) {
    return { FLOAT: "Float", VECTOR: "Vector", RGBA: "Color", BOOLEAN: "Bool", INT: "Int", ROTATION: "Rotation",
        MATRIX: "Matrix" }[type] ?? "";
}

// The geometry nodes modifier that evaluates the tree the node editor shows, and its bake
// for `node`.
function get_bake_draw_context(C, node, context) {
    const space = __CTX.space_data;
    const root = __quiet(() => space.node_tree);
    const object = __CTX.object;
    if (root === null || object === null) return false;
    const modifiers = __items_list(__read(object, "modifiers")).filter(m => m.type === "NODES" && m.node_group?.name === root.name);
    const modifier = modifiers.find(m => m.is_active) ?? modifiers[0];
    if (modifier === undefined) return false;
    const bake = __items_list(__read(modifier, "bakes")).find(b => __read(b, "node")?.name === node.name);
    if (bake === undefined) return false;
    context.node = node;
    context.object = object;
    context.nmd = modifier;
    context.bake = bake;
    context.bake_rna = bake;
    context.is_bakeable_in_current_context = true;
    context.is_baked = (__read(bake, "bake_size") ?? 0) > 0;
    context.bake_still = node.bl_idname === "GeometryNodeBake" && __read(bake, "bake_mode") === "STILL";
    const own = __read(bake, "bake_target");
    context.bake_target = own === "INHERIT" || own === null ? __read(modifier, "bake_target") : own;
    context.frame_range = __read(bake, "use_custom_simulation_frame_range")
        ? [__read(bake, "frame_start"), __read(bake, "frame_end")]
        : [__CTX.scene.frame_start, __CTX.scene.frame_end];
    return true;
}
function get_bake_state_string(context) {
    const [first, last] = context.frame_range;
    if (context.is_baked) {
        const frames = context.bake_still ? `Baked Frame ${first}` : `Baked ${first} - ${last}`;
        const bytes = __read(context.bake, "bake_size") ?? 0;
        const units = ["B", "kB", "MB", "GB", "TB"];
        const power = bytes > 0 ? Math.min(Math.floor(Math.log10(bytes) / 3), units.length - 1) : 0;
        const size = `${Number((bytes / 1000 ** power).toFixed(power ? 1 : 0))} ${units[power]}`;
        return `${frames} (${size} ${__read(context.bake, "is_packed") ? "packed" : "on disk"})`;
    }
    return context.bake_still ? "" : `Frames ${first} - ${last}`;
}
function __bakeProperties(properties, context) {
    properties.session_uid = __quiet(() => context.object.session_uid) ?? 0;
    properties.modifier_name = context.nmd.name;
    properties.bake_id = context.bake.bake_id;
}
function draw_bake_button_row(context, layout, in_sidebar) {
    const row = layout.column(true).row(true);
    const label = !in_sidebar ? "Bake" : context.bake_target === "DISK" ? "Bake to Disk" : "Bake Packed";
    __bakeProperties(row.op("OBJECT_OT_geometry_node_bake_single", label, "NONE", 0), context);
    const sub = row.row(true);
    sub.active_set(context.is_baked);
    if (in_sidebar) {
        if (context.is_baked) {
            const packed = __read(context.bake, "is_packed");
            __bakeProperties(sub.op(packed ? "OBJECT_OT_geometry_node_bake_unpack_single"
                : "OBJECT_OT_geometry_node_bake_pack_single", "", packed ? "PACKAGE" : "UGLYPACKAGE", 0), context);
        } else {
            sub.op("OBJECT_OT_geometry_node_bake_pack_single", "",
                context.bake_target === "DISK" ? "UGLYPACKAGE" : "PACKAGE", 0);
        }
    }
    __bakeProperties(sub.op("OBJECT_OT_geometry_node_bake_delete_single", "", "TRASH", 0), context);
}
function draw_common_bake_settings(C, context, layout) {
    layout.use_property_split_set(true);
    layout.use_property_decorate_set(false);
    const settings = layout.column(false);
    settings.active_set(!context.is_baked);
    const bake = context.bake_rna;
    const col = settings.column(true);
    col.prop(bake, "bake_target", 0, null, "NONE");
    const sub = col.column(true);
    sub.active_set(context.bake_target === "DISK");
    sub.prop(bake, "use_custom_path", 0, "Custom Path", "NONE");
    const path = sub.column(true);
    path.active_set(!!__read(bake, "use_custom_path"));
    path.prop(bake, "directory", 0, "Path", "NONE");
    const range = settings.column(true);
    range.prop(bake, "use_custom_simulation_frame_range", 0, "Custom Range", "NONE");
    const frames = range.column(true);
    frames.active_set(!!__read(bake, "use_custom_simulation_frame_range"));
    frames.prop(bake, "frame_start", 0, "Start", "NONE");
    frames.prop(bake, "frame_end", 0, "End", "NONE");
}
function draw_data_blocks(C, layout, bake) {
    const panel = layout.panel(C, "data_block_references", true, "Data-Block References");
    if (panel !== null) {
        template_uilist(panel, C, "DATA_UL_nodes_modifier_data_blocks", "", bake, "data_blocks", bake, "active_index",
            null, 3, 5, 0);
    }
}

// ------------------------------------------------------------------ collection exporters

const __EXPORT_FORMATS = {
    WM_OT_alembic_export: ["Alembic", "abc"],
    WM_OT_usd_export: ["Universal Scene Description", "usd"],
    WM_OT_obj_export: ["Wavefront OBJ", "obj"],
    WM_OT_ply_export: ["Stanford PLY", "ply"],
    WM_OT_stl_export: ["STL", "stl"],
    EXPORT_SCENE_OT_fbx: ["FBX", "fbx"],
    EXPORT_SCENE_OT_gltf: ["glTF 2.0", "glb"],
};
function __templateCollectionExporters(layout) {
    const collection = __CTX.collection;
    if (collection == null) return;
    const index = collection.active_exporter_index;
    const cpp = new __CL(layout);
    const row = cpp.row(false);
    template_uilist(row, __CTX, "COLLECTION_UL_exporter_list", "", collection, "exporters",
        collection, "active_exporter_index", null, 3, 5, 0);
    const buttons = row.column(true);
    buttons.menu("COLLECTION_MT_exporter_add", "", "ADD");
    buttons.op("collection.exporter_remove", "", "REMOVE").index = index;
    buttons.separator();
    buttons.op("collection.exporter_move", "", "TRIA_UP").direction = "UP";
    buttons.op("collection.exporter_move", "", "TRIA_DOWN").direction = "DOWN";
    const exporters = collection.exporters;
    const all = cpp.column(true);
    all.enabled_set(exporters.length !== 0);
    all.op("collection.export_all", null, "EXPORT");
    const exporter = exporters[index];
    if (exporter == null) return;
    const {header, body} = cpp.panel_prop(__CTX, exporter, "is_open");
    const properties = exporter.export_properties;
    const type = properties?.bl_rna.identifier;
    const format = __EXPORT_FORMATS[type];
    if (format === undefined) {
        header.label(`Undefined ${__read(exporter, "fh_idname")}`, "NONE");
        return;
    }
    const [name, ext] = format;
    header.label(name, "NONE");
    const actions = header.row(false);
    actions.emboss_set(1);
    actions.op("collection.exporter_export", "", "EXPORT").index = index;
    if (body === null) return;

    const col = body.column(false);
    col.use_property_split_set(true);
    col.use_property_decorate_set(false);
    const extension = ext === "glb" && properties.export_format?.startsWith("GLTF") ? "gltf" : ext;
    col.l.prop(exporter, "filepath", __kw({placeholder: `//${collection.name.replace(/[\\/]/g, "_")}.${extension}`}));
    const idname = __opname(type);
    const local = __operatorPointer(idname, {});
    if (local === null) return;
    local.__ui_local.meta.delete("filepath");
    Object.defineProperty(properties, "__ui_local", { value: local.__ui_local });
    __drawOperatorProperties(body, idname, properties);
}

// ------------------------------------------------------------------ cache files

function template_cache_file_velocity(layout, file) {
    if (!file) return;
    layout.context_ptr_set("edit_cachefile", file);
    layout.prop(file, "velocity_name", 0, null, "NONE");
    layout.prop(file, "velocity_unit", 0, null, "NONE");
}
function template_cache_file_time_settings(layout, file) {
    if (!file) return;
    layout.context_ptr_set("edit_cachefile", file);
    layout.row(false).prop(file, "is_sequence", 0, null, "NONE");
    const row = layout.row(true, "Override Frame");
    const sub = row.row(true);
    sub.use_property_decorate_set(false);
    sub.prop(file, "override_frame", 0, "", "NONE");
    const frame = sub.row(true);
    frame.active_set(__read(file, "override_frame"));
    frame.prop(file, "frame", 0, "", "NONE");
    row.decorator(file, "frame", 0);
    const offset = layout.row(false);
    offset.prop(file, "frame_offset", 0, null, "NONE");
    offset.active_set(!__read(file, "is_sequence"));
}
function template_uilist_flags(layout, C, file) {
    if (!file) return;
    layout.context_ptr_set("edit_cachefile", file);
    const row = layout.row(false);
    template_uilist(row.column(true), C, "UI_UL_cache_file_layers", "cache_file_layers", file, "layers", file,
        "active_index", "", 1, 5, 0);
    const col = row.column(true);
    col.op("cachefile.layer_add", "", "ADD");
    col.op("cachefile.layer_remove", "", "REMOVE");
    if (__items_list(__read(file, "layers")).length > 1) {
        col.separator(1);
        col.op("cachefile.layer_move", "", "TRIA_UP").direction = "UP";
        col.op("cachefile.layer_move", "", "TRIA_DOWN").direction = "DOWN";
    }
}
function template_cache_file_pointer(data, property) {
    return __quiet(() => data[property]);
}
function template_cache_file(layout, C, data, property) {
    if (!data) return;
    const file = __quiet(() => data[property]);
    layout.context_ptr_set("edit_cachefile", file);
    template_id(layout, C, data, property, null, "CACHEFILE_OT_open", null);
    if (file === null) return;
    layout.use_property_split_set(true);
    const row = layout.row(true);
    row.prop(file, "filepath", 0, null, "NONE");
    row.row(true).op("cachefile.reload", "", "FILE_REFRESH");
    if (__quiet(() => __CTX.space_data.context) === "CONSTRAINT") {
        layout.row(false).prop(file, "scale", 0, "Manual Scale", "NONE");
    }
}

// ------------------------------------------------------------------ node group interface

// `node_tree_interface_draw`: the socket list, its buttons and the active item's settings.
function node_tree_interface_ui__node_tree_interface_draw(C, layout, tree) {
    const interface_ = tree.interface;
    const row = layout.row(false);
    template_tree_interface(row, C, interface_);
    const col = row.column(true);
    col.enabled_set(ID_IS_EDITABLE(tree));
    col.menu("NODE_MT_node_tree_interface_new_item", "", "ADD");
    col.op("node.interface_item_remove", "", "REMOVE");
    col.separator();
    col.menu("NODE_MT_node_tree_interface_context_menu", "", "DOWNARROW_HLT");
    const active = __quiet(() => interface_.active);
    if (active === null) return;
    layout.use_property_split_set(true);
    layout.use_property_decorate_set(false);
    if (active.item_type === "SOCKET") {
        layout.prop(active, "socket_type", 0, "Type", "NONE");
        layout.textbox(C, active, "description");
        if (tree.bl_idname === "GeometryNodeTree" && __ATTRIBUTE_TYPES.has(__baseSocket(active))) {
            if (active.in_out === "OUTPUT") layout.prop(active, "attribute_domain", 0, null, "NONE");
            layout.prop(active, "default_attribute_name", 0, null, "NONE");
        }
        __interfaceSocketSettings(layout, tree, active);
    } else if (active.item_type === "PANEL") {
        layout.textbox(C, active, "description");
        layout.prop(active, "default_closed", 0, "Closed by Default", "NONE");
        const first = __interfaceItems(tree)(active)[0];
        if (first !== undefined && __read(first, "is_panel_toggle")) {
            const panel = layout.panel(C, "panel_toggle", false, "Panel Toggle");
            if (panel !== null) {
                panel.prop(first, "default_value", 0, "Default", "NONE");
                const toggle = panel.column(false);
                toggle.prop(first, "hide_in_modifier", 0, null, "NONE");
                toggle.prop(first, "structure_type", 0, "Shape", "NONE");
            }
        }
    }
}

// `std_node_socket_interface_draw`.
function __interfaceSocketSettings(layout, tree, socket) {
    const type = __baseSocket(socket);
    const flags = DEFAULT_FLAGS;
    let col = layout.column(false);
    const range = () => {
        const sub = col.column(true);
        sub.prop(socket, "min_value", flags, "Min", "NONE");
        sub.prop(socket, "max_value", flags, "Max", "NONE");
    };
    switch (type) {
        case "NodeSocketFloat": case "NodeSocketInt":
            col.prop(socket, "subtype", flags, "Subtype", "NONE");
            col.prop(socket, "default_value", flags, "Default", "NONE");
            range();
            break;
        case "NodeSocketVector": case "NodeSocketIntVector":
            col.prop(socket, "subtype", flags, "Subtype", "NONE");
            col.prop(socket, "dimensions", flags, "Dimensions", "NONE");
            col.prop(socket, "default_value", 2, "Default", "NONE");
            range();
            break;
        case "NodeSocketString":
            col.prop(socket, "subtype", flags, "Subtype", "NONE");
            col.prop(socket, "default_value", flags, "Default", "NONE");
            break;
        case "NodeSocketMenu":
            col.prop(socket, "default_value", flags, "Default", "NONE");
            col.prop(socket, "menu_expanded", flags, "Expanded", "NONE");
            break;
        case "NodeSocketShader": case "NodeSocketGeometry": case "NodeSocketMatrix": case "NodeSocketBundle":
        case "NodeSocketClosure":
            break;
        default:
            col.prop(socket, "default_value", flags, "Default", "NONE");
    }
    col = layout.column(false);
    const geometry = tree.bl_idname === "GeometryNodeTree", compositor = tree.bl_idname === "CompositorNodeTree";
    const input = socket.in_out === "INPUT";
    if (input && (geometry || compositor) && (["NodeSocketInt", "NodeSocketFloat", "NodeSocketVector",
        "NodeSocketMatrix"].includes(type) || geometry && type === "NodeSocketObject")) {
        col.prop(socket, "default_input", flags, null, "NONE");
    }
    if (input) col.prop(socket, "optional_label", flags, null, "NONE");
    const hide = col.column(false);
    hide.active_set((__read(socket, "default_input") ?? "VALUE") === "VALUE");
    hide.prop(socket, "hide_value", flags, null, "NONE");
    if (!input) return;
    if (geometry) {
        if (type === "NodeSocketBool") col.prop(socket, "layer_selection_field", flags, null, "NONE");
        const sub = col.column(false);
        sub.active_set(!(type === "NodeSocketBool" && __read(socket, "layer_selection_field")));
        sub.prop(socket, "hide_in_modifier", flags, null, "NONE");
        sub.prop(socket, "structure_type", flags, "Shape", "NONE");
    } else if (compositor) {
        col.prop(socket, "hide_in_modifier", flags, null, "NONE");
    }
}

// ------------------------------------------------------------------ geometry nodes modifier

// The group interface as Blender's `interface_panel.items()` orders it.
function __interfaceItems(tree) {
    const children = new Map();
    for (const item of __items_list(tree.interface.items_tree)) {
        const parent = __quiet(() => item.parent);
        const key = parent === null || (parent.index ?? -1) < 0 ? null : parent.__h ?? parent.index;
        let list = children.get(key);
        if (list === undefined) children.set(key, list = []);
        list.push(item);
    }
    return panel => children.get(panel === null ? null : panel.__h ?? panel.index) ?? [];
}
const __ATTRIBUTE_TYPES = new Set(["NodeSocketFloat", "NodeSocketVector", "NodeSocketColor", "NodeSocketBool",
    "NodeSocketInt", "NodeSocketRotation", "NodeSocketMatrix"]);
function __baseSocket(item) { return __cstr(__read(item, "socket_type") ?? __read(item, "bl_socket_idname")); }
function __socketKind(item) {
    const type = __baseSocket(item);
    return type.replace(/^NodeSocket/, "").match(/^(Float|Vector|IntVector|Int)?/)?.[1] ?? type.replace(/^NodeSocket/, "");
}

// A group input is used when a Group Input node output of it is linked anywhere.
function __usedInputs(tree) {
    const used = new Set();
    let has_input_node = false;
    for (const node of __items_list(tree.nodes)) {
        if (node.bl_idname !== "NodeGroupInput") continue;
        has_input_node = true;
        for (const socket of __items_list(node.outputs)) if (socket.is_linked) used.add(socket.identifier);
    }
    return identifier => !has_input_node || used.has(identifier);
}

function __interfacePanelHasSocket(items_of, panel, visible) {
    return items_of(panel).some(item => item.item_type === "PANEL" ? __interfacePanelHasSocket(items_of, item, visible)
        : !__read(item, "hide_in_modifier") && item.in_out === "INPUT" && visible(item));
}

// The panels and sockets of a node group interface, for modifiers and tool redo panels.
function __drawInterfaceContent(C, layout, properties, items, panel, active, draw_socket, parent_name) {
    for (const item of items) {
        if (item.item_type === "PANEL") {
            const items_of = panel.items_of;
            if (!__interfacePanelHasSocket(items_of, item, () => true)) continue;
            const all = items_of(item);
            const toggle = all[0] !== undefined && all[0].item_type === "SOCKET" && __read(all[0], "is_panel_toggle")
                ? all[0] : null;
            const panels = __quiet(() => properties.panels.get(String(item.persistent_uid)));
            const key = `${panel.key}/${item.persistent_uid ?? item.name}`;
            let header, body, skip = 0;
            if (toggle !== null && !__read(toggle, "hide_in_modifier")) {
                const value = __quiet(() => properties.inputs.get(toggle.identifier));
                const made = layout.l.panel(key, __kw({ default_closed: !!__read(item, "default_closed") }));
                header = new __CL(made[0]);
                body = made[1] === null ? null : new __CL(made[1]);
                header.use_property_split_set(false);
                header.prop(value, "value", 0, item.name, "NONE");
                skip = 1;
            } else {
                const made = layout.l.panel(key, __kw({ default_closed: !!__read(item, "default_closed") }));
                header = new __CL(made[0]);
                body = made[1] === null ? null : new __CL(made[1]);
                header.label(item.name, "NONE");
            }
            void panels;
            const affects = list => list.some(child => child.item_type === "PANEL" ? affects(items_of(child))
                : !__read(child, "hide_in_modifier") && child.in_out === "INPUT" && active(child.identifier));
            if (!affects(all)) header.active_set(false);
            if (body !== null) {
                __drawInterfaceContent(C, body, properties, all.slice(skip), panel, active, draw_socket, item.name);
            }
        } else if (item.in_out === "INPUT" && !__read(item, "hide_in_modifier")) {
            const socket = __quiet(() => properties.inputs.get(item.identifier));
            if (socket !== null) draw_socket(layout, item, socket, parent_name);
        }
    }
}

const __ID_SOCKETS = {
    NodeSocketObject: ["objects", "OBJECT_DATA"], NodeSocketCollection: ["collections", "OUTLINER_COLLECTION"],
    NodeSocketMaterial: ["materials", "MATERIAL"], NodeSocketTexture: ["textures", "TEXTURE"],
    NodeSocketScene: ["scenes", "SCENE"], NodeSocketText: ["texts", "TEXT"], NodeSocketMask: ["masks", "NONE"],
};
const __TEMPLATE_SOCKETS = {
    NodeSocketFont: ["", "FONT_OT_open", "FONT_OT_unlink"], NodeSocketSound: ["", "SOUND_OT_open", ""],
    NodeSocketImage: ["image.new", "image.open", ""],
};

function __drawSocketProperty(C, layout, item, properties, parent_name, modifier, active) {
    const row = layout.row(true);
    row.use_property_decorate_set(true);
    row.active_set(active(item.identifier));
    const type = __baseSocket(item);
    if (["NodeSocketGeometry", "NodeSocketMatrix", "NodeSocketBundle", "NodeSocketClosure", "NodeSocketShader",
        "NodeSocketVirtual"].includes(type)) return;
    let name = item.name;
    if (parent_name && name.startsWith(parent_name + " ") && name.length > parent_name.length) {
        name = name.slice(parent_name.length + 1);
    }
    const toggles = modifier !== null && __ATTRIBUTE_TYPES.has(type) && __read(item, "structure_type") !== "SINGLE";
    const ids = __ID_SOCKETS[type];
    if (ids !== undefined) {
        row.prop_search(properties, "value", __D, ids[0], name, ids[1]);
    } else if (__TEMPLATE_SOCKETS[type] !== undefined) {
        const [newop, openop, unlinkop] = __TEMPLATE_SOCKETS[type];
        template_id(row, C, properties, "value", newop || null, openop, unlinkop || null, 0, false, name);
    } else if (type === "NodeSocketMenu") {
        if (__read(item, "menu_expanded")) row.prop(properties, "value", 2, name || " ", "NONE");
        else row.prop(properties, "value", 0, name, "NONE");
    } else if (type === "NodeSocketBool" && __read(item, "layer_selection_field")) {
        row.prop(properties, "value", 0, name, "OUTLINER_DATA_GP_LAYER");
        row.label("", "BLANK1");
    } else if (toggles) {
        __drawAttributeOrValue(row, item, properties, name, modifier);
    } else {
        row.prop(properties, "value", 0, name, "NONE");
    }
    if (!toggles) row.label("", "BLANK1");
}

function __drawAttributeOrValue(layout, item, properties, name, modifier) {
    const attribute = __read(properties, "type") === "ATTRIBUTE";
    const bool = __baseSocket(item) === "NodeSocketBool";
    layout.use_property_decorate_set(false);
    const split = layout.split(0.4, false);
    const name_row = split.row(false);
    name_row.alignment_set(3);
    let prop_row;
    if (bool && !attribute) {
        name_row.label("", "NONE");
        prop_row = split.row(true);
    } else {
        prop_row = layout.row(true);
    }
    if (bool) {
        prop_row.use_property_split_set(false);
        prop_row.alignment_set(0);
    }
    if (attribute) {
        name_row.label(name, "NONE");
        prop_row = split.row(true);
        prop_row.prop(properties, "attribute_name", 0, "", "NONE");
        layout.label("", "BLANK1");
    } else {
        prop_row.prop(properties, "value", 0, name, "NONE");
        layout.decorator(properties, "value", -1);
    }
    const toggle = prop_row.op("object.geometry_nodes_input_attribute_toggle", "", "SPREADSHEET", 0);
    toggle.modifier_name = modifier.name;
    toggle.input_name = item.identifier;
}

function draw_geometry_nodes_modifier_ui(C, modifier, layout) {
    const tree = __read(modifier, "node_group");
    const properties = __quiet(() => modifier.properties);
    layout.use_property_split_set(true);
    layout.use_property_decorate_set(false);
    if (__read(modifier, "show_group_selector") !== false) {
        template_id(layout, C, modifier, "node_group",
            tree === null ? "node.new_geometry_node_group_assign" : "object.geometry_node_tree_copy_assign", null, null);
    }
    const items_of = tree === null ? null : __interfaceItems(tree);
    if (tree !== null) {
        const active = __usedInputs(tree);
        __drawInterfaceContent(C, layout, properties, items_of(null), { items_of, key: "NodesModifier:" + tree.name },
            active, (row_layout, item, socket, parent_name) =>
                __drawSocketProperty(C, row_layout, item, socket, parent_name, modifier, active), undefined);
    }
    MOD_ui_common__modifier_error_message_draw(layout, modifier);
    __drawNodeWarnings(C, layout, modifier);
    if (tree === null) return;
    const outputs = __items_list(tree.interface.items_tree).filter(item =>
        item.item_type === "SOCKET" && item.in_out === "OUTPUT" && __ATTRIBUTE_TYPES.has(__baseSocket(item)));
    if (outputs.length > 0) {
        const panel = layout.panel_prop(C, modifier, "open_output_attributes_panel", "Output Attributes");
        if (panel !== null) {
            for (const item of outputs) {
                const split = panel.split(0.4, false);
                const name_row = split.row(false);
                name_row.alignment_set(3);
                name_row.label(item.name, "NONE");
                const socket = __quiet(() => properties.outputs.get(item.identifier));
                split.row(true).prop(socket, "attribute_name", 0, "", "NONE");
            }
        }
    }
    if (__read(modifier, "show_manage_panel") !== false) {
        const manage = layout.panel_prop(C, modifier, "open_manage_panel", "Manage");
        if (manage !== null) {
            const bake = manage.panel_prop(C, modifier, "open_bake_panel", "Bake");
            if (bake !== null) {
                const col = bake.column(false);
                col.use_property_split_set(true);
                col.use_property_decorate_set(false);
                col.prop(modifier, "bake_target", 0, null, "NONE");
                col.prop(modifier, "bake_directory", 0, "Bake Path", "NONE");
            }
            const attributes = manage.panel_prop(C, modifier, "open_named_attributes_panel", "Named Attributes");
            if (attributes !== null) attributes.label("No named attributes used", "STATUS_INFO");
        }
    }
}

function __drawNodeWarnings(C, layout, modifier) {
    const warnings = __items_list(__read(modifier, "node_warnings"));
    if (warnings.length === 0) return;
    const rank = { ERROR: 3, WARNING: 2, INFO: 1 };
    const titles = { ERROR: "Errors", WARNING: "Warnings", INFO: "Info" };
    const name = ["ERROR", "WARNING", "INFO"].map(type => [type, warnings.filter(w => w.type === type).length])
        .filter(([, count]) => count > 0).map(([type, count]) => `${titles[type]} (${count})`).join(", ");
    const panel = layout.panel_prop(C, modifier, "open_warnings_panel");
    panel.header.label(name, "NONE");
    if (panel.body === null) return;
    const col = panel.body.column(false);
    warnings.sort((a, b) => (rank[b.type] ?? 0) - (rank[a.type] ?? 0) || a.message.localeCompare(b.message));
    const icons = { ERROR: "CANCEL", WARNING: "ERROR", INFO: "INFO" };
    for (const warning of warnings) col.label(warning.message, icons[warning.type] ?? "INFO");
}

function draw_compositor_nodes_modifier_ui(C, modifier, layout) {
    layout.use_property_split_set(true);
    layout.use_property_decorate_set(false);
    const tree = __read(modifier, "node_group");
    if (__read(modifier, "show_group_selector") !== false) {
        template_id(layout, C, modifier, "node_group", "node.new_compositor_sequencer_node_group", null, null);
    }
    if (tree === null) return;
    const items_of = __interfaceItems(tree);
    const active = __usedInputs(tree);
    const properties = __quiet(() => modifier.properties);
    __drawInterfaceContent(C, layout, properties, items_of(null), { items_of, key: "CompositorModifier:" + tree.name },
        active, (row_layout, item, socket, parent_name) =>
            __drawSocketProperty(C, row_layout, item, socket, parent_name, null, active), undefined);
}

// ------------------------------------------------------------------ modifier, effect and strip stacks

// One instanced panel: header, body and sub-panels, as Blender's region layout draws it.
function __instancedPanel(layout, panel, entry) {
    const node = __node("panel", { idname: panel.idname, label: "", open: panel.open, open_owner: panel.open_owner,
        open_id: "show_expanded", drag: panel.drag });
    layout.__n.children.push(node);
    const header = __node("panel_header");
    node.children.push(header);
    __runCpp(entry.header, new __Layout(header, layout.__s, layout), panel);
    if (!panel.open) return;
    const body = __node("panel_body");
    node.children.push(body);
    const body_layout = new __Layout(body, layout.__s, layout);
    __runCpp(entry.draw, body_layout, panel);
    __subPanels(body_layout, panel, entry);
}

function __subPanels(body, panel, entry) {
    for (const child of entry.panels) {
        const idname = `${panel.type_idname}_${child.id}`;
        const key = `${idname}:${panel.ptr.name}`;
        const open = !!body.__s.open[key];
        const node = __node("panel", { idname: key, label: child.label, open, default_closed: true });
        body.__n.children.push(node);
        const header = __node("panel_header");
        node.children.push(header);
        __runCpp(child.header, new __Layout(header, body.__s, body), panel);
        if (!open) continue;
        const inner = __node("panel_body");
        node.children.push(inner);
        const inner_layout = new __Layout(inner, body.__s, body);
        __runCpp(child.draw, inner_layout, panel);
        __subPanels(inner_layout, { ...panel, type_idname: idname }, child);
    }
}

// Runs one translated panel callback, keeping what it drew before an error.
function __runCpp(draw, layout, panel) {
    if (draw === null) return;
    const wrapped = new __CL(layout);
    __guard(layout, panel.type_idname, () => draw(__CTX, { layout: wrapped, ptr: panel.ptr, owner: panel.owner, sizex: 0 }));
}
function __guard(layout, name, run) {
    try { run(); }
    catch (e) {
        layout.__s.errors.push(`${name}: ${__errorText(e)}`);
        layout.__n.children.push(__node("error", { message: __errorText(e) }));
    }
}

function __stack(layout, owner, records, family, prefix, collection, move_op, move_arg) {
    __items_list(records).forEach((record, index) => {
        const entry = __CPANELS[family][record.type];
        if (entry === undefined) return;
        const type_idname = `${prefix}_PT_${record.type}`;
        __instancedPanel(layout, {
            idname: `${type_idname}:${record.name}`, type_idname, ptr: record, owner,
            open: !!__read(record, "show_expanded"), open_owner: __ref(record),
            drag: { collection: `${__ref(owner)}.${collection}`, name: record.name, index, move_op, move_arg },
        }, entry);
    });
}

function __templateModifiers(layout) {
    const object = __CTX.object;
    if (object === null) return;
    __stack(layout, object, __read(object, "modifiers"), "modifier", "MOD", "modifiers",
        "object.modifier_move_to_index", "modifier");
}
function __templateShaderfx(layout) {
    const object = __CTX.object;
    if (object === null || object.type !== "GREASEPENCIL") return;
    __stack(layout, object, __read(object, "shader_effects"), "shaderfx", "FX", "shader_effects",
        "object.shaderfx_move_to_index", "shaderfx");
}
function __templateStripModifiers(layout) {
    const scene = CTX_data_sequencer_scene();
    const strip = __quiet(() => scene.sequence_editor.active_strip);
    if (strip === null) return;
    __items_list(strip.modifiers).forEach((record, index) => {
        const entry = __CPANELS.strip[record.type];
        if (entry === undefined) return;
        const type_idname = `STRIPMOD_PT_${record.type}`;
        __instancedPanel(layout, {
            idname: `${type_idname}:${record.name}`, type_idname, ptr: record, owner: strip,
            open: !!__read(record, "show_expanded"), open_owner: __ref(record),
            drag: { collection: `${__ref(strip)}.modifiers`, name: record.name, index,
                move_op: "sequencer.strip_modifier_move_to_index", move_arg: "modifier" },
        }, entry);
    });
}

// ------------------------------------------------------------------ constraints

// The constraint panels are Python classes; each constraint instantiates the one of its type,
// which reads it from `custom_data`.
function __templateConstraints(layout, args) {
    const bone = !!args.use_bone_constraints;
    const owner = bone ? __CTX.pose_bone : __CTX.object;
    if (owner === null) return;
    const prefix = bone ? "BONE_PT_" : "OBJECT_PT_";
    const children = new Map();
    for (const row of __panels("PROPERTIES", "WINDOW")) {
        if (!row[5]) continue;
        let list = children.get(row[5]);
        if (list === undefined) children.set(row[5], list = []);
        list.push(row[1]);
    }
    __items_list(owner.constraints).forEach((constraint, index) => {
        const struct = __CONSTRAINT_STRUCTS[constraint.type];
        if (struct === undefined) return;
        const drag = { collection: `${__ref(owner)}.constraints`, name: constraint.name, index,
            move_op: "constraint.move_to_index", move_arg: "constraint" };
        __constraintPanel(layout, prefix + struct, constraint, children, {
            idname: `${prefix}${struct}:${constraint.name}`, open: !!__read(constraint, "show_expanded"),
            open_owner: __ref(constraint), drag });
    });
}
function __constraintPanel(layout, idname, constraint, children, instance) {
    const cls = __find(idname);
    if (cls === undefined) return;
    const node = __node("panel", { idname: instance.idname, label: instance.label ?? cls.bl_label ?? "",
        open: instance.open, open_owner: instance.open_owner, open_id: instance.open_owner ? "show_expanded" : undefined,
        drag: instance.drag, default_closed: instance.open_owner ? undefined : true });
    layout.__n.children.push(node);
    const run = (part, method) => {
        if (typeof cls[method] !== "function") return;
        const self = __instance(cls, part);
        self.custom_data = constraint;
        __guard(part, `${cls.__name__}.${method}`, () => self[method](__CTX));
    };
    if (typeof cls.draw_header_preset === "function") {
        const preset = __node("panel_preset");
        run(new __Layout(preset, layout.__s, layout), "draw_header_preset");
        if (preset.children.length) node.children.push(preset);
    }
    const header = __node("panel_header");
    run(new __Layout(header, layout.__s, layout), "draw_header");
    if (header.children.length) node.children.push(header);
    if (!instance.open) return;
    const body = __node("panel_body");
    node.children.push(body);
    const body_layout = new __Layout(body, layout.__s, layout);
    run(body_layout, "draw");
    for (const child of children.get(cls.bl_idname) ?? []) {
        const key = `${child}:${constraint.name}`;
        const sub = __find(child);
        if (sub === undefined) continue;
        const open = layout.__s.open[key] ?? !__options(sub).has("DEFAULT_CLOSED");
        __constraintPanel(body_layout, child, constraint, children, { idname: key, open });
    }
}

// `layout.template_constraint_header(constraint)`, drawn by the Python panels' headers.
function __templateConstraintHeader(layout, args) {
    const constraint = args.data;
    const owner = __quiet(() => constraint.id_data);
    const cl = new __CL(layout);
    if (owner !== null && !ID_IS_EDITABLE(owner)) cl.enabled_set(false);
    cl.context_ptr_set("constraint", constraint);
    const icon_row = cl.row(false);
    icon_row.emboss_set(0);
    icon_row.red_alert_set(__read(constraint, "is_valid") === false);
    icon_row.label("", RNA_struct_ui_icon(constraint));
    const row = cl.row(true);
    row.prop(constraint, "name", 0, "", "NONE");
    row.prop(constraint, "enabled", 0, "", "NONE");
    row.menu_fn("", "DOWNARROW_HLT", __constraintOps, constraint);
    const sub = row.row(false);
    sub.emboss_set(1);
    sub.operator_context_set(0);
    sub.op("CONSTRAINT_OT_delete", "", "X");
    cl.separator();
}
function __constraintOps(C, layout, constraint) {
    const owner = __quiet(() => __CTX.pose_bone.constraints.get(constraint.name))?.__h === constraint?.__h
        ? __CTX.pose_bone : __CTX.object;
    const list = __items_list(__quiet(() => owner.constraints));
    const index = list.findIndex(item => item.name === constraint?.name);
    layout.context_ptr_set("constraint", constraint);
    layout.operator_context_set(0);
    layout.ui_units_x_set(4);
    layout.op("CONSTRAINT_OT_apply", "Apply", "CHECKMARK");
    layout.op("CONSTRAINT_OT_copy", "Duplicate", "DUPLICATE");
    layout.op("CONSTRAINT_OT_copy_to_selected", "Copy to Selected", 0);
    layout.separator();
    let row = layout.column(false);
    row.op("CONSTRAINT_OT_move_to_index", "Move to First", "TRIA_UP", 0).index = 0;
    if (index <= 0) row.enabled_set(false);
    row = layout.column(false);
    row.op("CONSTRAINT_OT_move_to_index", "Move to Last", "TRIA_DOWN", 0).index = list.length - 1;
    if (index >= list.length - 1) row.enabled_set(false);
}

__menuCallback(__constraintOps, "OBJECT_MT_baku_constraint_ops", "constraint");

// ------------------------------------------------------------------ node inputs

function __nodeDrawer(node, key) {
    const entry = __CNODES[node.bl_idname];
    if (entry?.[key] !== undefined) return entry[key];
    // drawnode.cc gives all group nodes and frames their buttons by node type, not by idname.
    if (key === "buttons" && node.type === "GROUP") return drawnode__node_draw_buttons_group;
    return undefined;
}
// `draw_buttons` of a node, from Python for scripted node classes and from the C++ translation.
function __drawNodeButtons(layout, node, extended) {
    const draw = extended ? __nodeDrawer(node, "buttons_ex") ?? __nodeDrawer(node, "buttons") : __nodeDrawer(node, "buttons");
    if (draw !== undefined) {
        layout.context_ptr_set("node", node);
        __guard(layout.l, node.bl_idname, () => draw(layout, __CTX, node));
        return;
    }
    const cls = __find(node.bl_idname);
    const method = extended && typeof cls?.draw_buttons_ex === "function" ? "draw_buttons_ex" : "draw_buttons";
    if (typeof cls?.[method] === "function") {
        const self = __instance(cls, layout.l);
        __guard(layout.l, `${cls.__name__}.${method}`, () => self[method].call(node, __CTX, layout.l));
    }
}

const __NO_VALUE_SOCKETS = new Set(["GEOMETRY", "MATRIX", "SHADER", "BUNDLE", "CLOSURE", "CUSTOM"]);

// The value widgets of one socket, as `std_node_socket_draw` lays them out.
function __drawSocket(layout, node, socket, label, declaration) {
    const flags = DEFAULT_FLAGS;
    const optional = !!declaration?.o || !label;
    const text = optional ? "" : label;
    const type = socket.type;
    if (socket.is_output || __read(socket, "hide_value") || socket.is_linked) {
        layout.label(label, "NONE");
        return;
    }
    const split_label = () => {
        const row = layout.split(0.4, false);
        row.label(label, "NONE");
        return row;
    };
    switch (type) {
        case "VALUE": case "INT": case "BOOLEAN": layout.prop(socket, "default_value", flags, text, "NONE"); break;
        case "VECTOR": case "INT_VECTOR": case "ROTATION": {
            if (declaration?.c && type !== "ROTATION") {
                template_component_menu(layout, socket, "default_value", text);
            } else if (__quiet(() => socket.bl_subtype_label) === "Direction" || /Direction/.test(socket.bl_idname)) {
                layout.prop(socket, "default_value", flags, "", "NONE");
            } else {
                const column = layout.column(false);
                if (!optional) column.row(true).label(text, "NONE");
                column.prop(socket, "default_value", flags, "", "NONE");
            }
            break;
        }
        case "RGBA": {
            if (optional) layout.prop(socket, "default_value", flags, "", "NONE");
            else {
                const row = layout.split(0.4, false);
                row.column(true).label(label, "NONE");
                row.column(true).prop(socket, "default_value", flags, "", "NONE");
            }
            break;
        }
        case "MENU": {
            const expanded = !!declaration?.e;
            const target = optional ? layout : split_label();
            if (expanded) (optional ? target : target.row(true)).prop(socket, "default_value", 2, " ", "NONE");
            else target.prop(socket, "default_value", flags, "", "NONE");
            break;
        }
        case "MATRIX": layout.label(label, "NONE"); break;
        case "OBJECT": case "COLLECTION": case "MATERIAL": case "TEXTURE": case "SCENE": case "TEXT_ID": case "MASK": {
            const icons = { OBJECT: "OBJECT_DATA", COLLECTION: "OUTLINER_COLLECTION", MATERIAL: "MATERIAL",
                TEXTURE: "TEXTURE", SCENE: "SCENE", TEXT_ID: "TEXT", MASK: "NONE" };
            if (optional) layout.prop(socket, "default_value", 0, "", icons[type]);
            else split_label().prop(socket, "default_value", 0, "", icons[type]);
            break;
        }
        case "IMAGE": case "FONT": case "SOUND": {
            const [newop, openop] = type === "IMAGE" ? ["image.new", "image.open"]
                : type === "FONT" ? [null, "FONT_OT_open"] : [null, "SOUND_OT_open"];
            const target = optional ? layout : split_label();
            template_id(target, __CTX, socket, "default_value", newop, openop, null);
            break;
        }
        default:
            if (optional) layout.prop(socket, "default_value", 0, "", "NONE");
            else split_label().prop(socket, "default_value", 0, "", "NONE");
    }
}

function __drawNodeInput(layout, node, socket, declaration) {
    if (__read(socket, "enabled") === false || socket.is_linked || __read(socket, "hide_value")) return;
    if (__NO_VALUE_SOCKETS.has(socket.type) || node.bl_idname === "NodeReroute") return;
    if (socket.bl_idname === "NodeSocketVirtual") return;
    const label = __cstr(__read(socket, "label") || socket.name);
    const row = layout.row(true);
    if (__read(socket, "is_inactive")) row.active_set(false);
    __drawSocket(row, node, socket, label, declaration);
}

function __customSocket(layout, node, socket, declaration) {
    const row = layout.row(false);
    __guard(row.l, node.bl_idname, () => declaration.d({ C: __CTX, layout: row, tree: node.id_data, node,
        socket, node_ptr: node, socket_ptr: socket,
        draw_standard: target => __drawNodeInput(target, node, socket, declaration) }));
}

// The sockets a declaration places, by identifier.
function __declaredIdentifiers(items, found) {
    for (const item of items) {
        if (item[0] === "s") found.add((item[2]?.out ? "out:" : "in:") + item[1]);
        else if (item[0] === "p") __declaredIdentifiers(item[3], found);
    }
    return found;
}
function __panelHasUsedInputs(node, inputs, items) {
    return items.some(item => item[0] === "s" ? !item[2]?.out && inputs.has(item[1]) && !__read(inputs.get(item[1]), "is_inactive")
        : item[0] === "p" && __panelHasUsedInputs(node, inputs, item[3]));
}
function __drawDeclaredPanel(layout, node, inputs, item, path) {
    const [, name, closed, items] = item;
    const key = `NodePanel:${node.name}/${path}/${name}`;
    const [header, body] = layout.l.panel(key, __kw({ default_closed: !!closed }));
    const header_layout = new __CL(header);
    header_layout.active_set(__panelHasUsedInputs(node, inputs, items));
    header_layout.label(name, "NONE");
    if (body === null) return;
    const inner = new __CL(body);
    for (const child of items) {
        if (child[0] === "s") {
            if (!child[2]?.out && inputs.has(child[1])) __drawNodeInput(inner, node, inputs.get(child[1]), child[2]);
        } else if (child[0] === "p") {
            __drawDeclaredPanel(inner, node, inputs, child, `${path}/${name}`);
        } else {
            child[1](inner.column(false), __CTX, node);
        }
    }
}

function __templateNodeInputs(layout, args) {
    const node = args.node;
    if (node === null || node === undefined) return;
    const cl = new __CL(layout);
    __drawNodeButtons(cl, node, true);
    const inputs = new Map(__items_list(node.inputs).map(socket => [socket.identifier, socket]));
    const outputs = new Map(__items_list(node.outputs).map(socket => [socket.identifier, socket]));
    const declaration = __CNODE_DECLS[node.bl_idname];
    if (declaration === undefined) {
        for (const socket of inputs.values()) __drawNodeInput(cl, node, socket, undefined);
        return;
    }
    const declared = __declaredIdentifiers(declaration, new Set());
    for (const item of declaration) {
        if (item[0] === "p") {
            __guard(layout, node.bl_idname, () => __drawDeclaredPanel(cl, node, inputs, item, ""));
        } else if (item[0] === "l") {
            __guard(layout, node.bl_idname, () => item[1](cl.column(false), __CTX, node));
        } else {
            const socket = (item[2]?.out ? outputs : inputs).get(item[1]);
            if (socket === undefined) continue;
            if (item[2]?.d) __customSocket(cl, node, socket, item[2]);
            else if (!item[2]?.out) __drawNodeInput(cl, node, socket, item[2]);
        }
    }
    // Sockets the declaration makes from the node's own data (item lists, extensions).
    for (const [identifier, socket] of inputs) {
        if (!declared.has("in:" + identifier)) __drawNodeInput(cl, node, socket, undefined);
    }
}

// `template_node_view`: the nodes linked into a material or world input, inline.
function __templateNodeView(layout, args) {
    const { ntree, node, socket } = args;
    if (!ntree || !node) return;
    const cl = new __CL(layout);
    cl.context_ptr_set("node", node);
    cl.context_ptr_set("socket", socket);
    if (socket) __drawViewSocket(cl, ntree, node, socket, 0);
    else __drawViewNode(cl, ntree, node, 0);
}
function __linkedNode(ntree, socket) {
    const link = __items_list(ntree.links).find(l => l.to_socket.identifier === socket.identifier
        && l.to_node.name === socket.node.name && !__read(l, "is_muted"));
    return link === undefined ? null : link.from_node;
}
function __drawViewNode(layout, ntree, node, depth) {
    layout.context_ptr_set("node", node);
    __drawNodeButtons(layout, node, false);
    for (const socket of __items_list(node.inputs)) __drawViewSocket(layout, ntree, node, socket, depth + 1);
}
function __drawViewSocket(layout, ntree, node, socket, depth) {
    if (__read(socket, "enabled") === false) return;
    const split = layout.split(0.4, false);
    const label_row = split.row(false);
    label_row.alignment_set(3);
    const from = socket.is_linked ? __linkedNode(ntree, socket) : null;
    label_row.label(socket.name, "NONE");
    const value = split.row(true);
    value.l.template_node_link(ntree, node, socket);
    if (from !== null) {
        const [header, body] = layout.l.panel(`NodeView:${from.name}:${depth}:${socket.identifier}`,
            __kw({ default_closed: depth > 0 }));
        new __CL(header).label(__cstr(from.label || from.bl_label), "NONE");
        if (body !== null) __drawViewNode(new __CL(body), ntree, from, depth);
    } else if (!__NO_VALUE_SOCKETS.has(socket.type) && !__read(socket, "hide_value")) {
        __drawSocket(layout.row(true), node, socket, "", undefined);
    }
}
// The link button names the node it is linked to, or the socket.
function __templateNodeLink(layout, args) {
    const { ntree, node, socket } = args;
    if (!ntree || !node || !socket) return;
    const from = socket.is_linked ? __linkedNode(ntree, socket) : null;
    Object.assign(layout.__n.props, { node_name: node.name, socket_identifier: socket.identifier,
        text: from === null ? socket.name : __cstr(from.label || from.bl_label) });
}

// The Project asset library editor uses the project's collection, not the user's libraries.
__cppList("PROJECT_UL_studio_libraries", (layout, _data, library) => {
    const row = layout.l.row();
    row.label(__kw({text: library.name, icon: library.use_remote_url ? "INTERNET" : "DISK_DRIVE"}));
    if (library.use_remote_url && library.enabled && !library.remote_url) row.label(__kw({icon: "ERROR"}));
    if (!library._studio_uuid_valid) {
        row.label(__kw({icon: "ERROR"}));
        row.enabled = false;
    }
    row.prop(library, "enabled", __kw({text: "", icon: library.enabled ? "CHECKBOX_HLT" : "CHECKBOX_DEHLT"}));
});

function __templateProjectLibraries(layout) {
    const project = __D.project;
    if (project === null) return;
    const index = project.active_asset_library;
    const library = project.asset_libraries[index];
    const row = layout.row();
    row.template_list("PROJECT_UL_studio_libraries", "Project Asset Library Preferences",
        project, "asset_libraries", project, "active_asset_library");
    const buttons = row.column(__kw({align: true}));
    if (__CTX.preferences.experimental?.use_remote_asset_libraries) {
        buttons.operator_menu_enum("project.asset_library_add", "type", __kw({text: "", icon: "ADD"}));
    } else {
        buttons.operator("project.asset_library_add", __kw({text: "", icon: "ADD"})).type = "LOCAL";
    }
    const remove = buttons.row(__kw({align: true}));
    remove.enabled = library !== undefined;
    remove.operator("project.asset_library_remove", __kw({text: "", icon: "REMOVE"})).index = index;
    if (library === undefined) return;
    layout.separator();
    if (library.use_remote_url) {
        layout.prop(library, "remote_url", __kw({text: "Repository URL", icon: "INTERNET"}));
    } else {
        layout.prop(library, "path");
    }
    layout.prop(library, "import_method", __kw({text: "Import Method"}));
    if (!library.use_remote_url) layout.prop(library, "use_relative_path");
}

function __templateProjectSplash(layout) {
    const project = __D.project;
    if (project === null) return;
    if (!project.splash_image_path) {
        layout.operator("project.splash_image_create", __kw({text: "Create from Image...", icon: "FILEBROWSER"}));
        return;
    }
    const row = layout.row(__kw({align: true}));
    const path = row.row(__kw({align: true}));
    path.enabled = false;
    path.prop(project, "splash_image_path", __kw({text: ""}));
    row.operator("project.splash_image_create", __kw({text: "", icon: "FILEBROWSER"}));
    row.operator("project.splash_image_clear", __kw({text: "", icon: "X"}));
    layout.separator();
    layout.__push(__node("project_splash_artwork"));
}

// ------------------------------------------------------------------ dispatch

const __EXPAND = {
    template_modifiers: __templateModifiers, template_shaderfx: __templateShaderfx,
    template_strip_modifiers: __templateStripModifiers, template_constraints: __templateConstraints,
    template_collection_exporters: __templateCollectionExporters,
    template_project_asset_libraries_tree: __templateProjectLibraries,
    template_project_splash: __templateProjectSplash,
    template_constraint_header: __templateConstraintHeader, template_node_inputs: __templateNodeInputs,
    template_node_view: __templateNodeView, template_node_link: __templateNodeLink,
    template_image: (layout, a) => uiTemplateImage(new __CL(layout), __CTX, a.data, a.property, a.image_user,
        !!a.compact, !!a.multiview),
    template_image_settings: (layout, a) => image_buttons__uiTemplateImageSettings(new __CL(layout), __CTX,
        a.image_settings, !!a.color_management, a.panel_idname ?? null),
    template_image_stereo_3d: (layout, a) =>
        image_buttons__uiTemplateImageStereo3d(new __CL(layout), a.stereo_3d_format),
    template_image_views: (layout, a) => image_buttons__uiTemplateImageViews(new __CL(layout), a.image_settings),
    template_movieclip: (layout, a) => uiTemplateMovieClip(new __CL(layout), __CTX, a.data, a.property, !!a.compact),
    template_movieclip_information: (layout, a) => __clipInformation(new __CL(layout), __read(a.data, a.property), a.clip_user),
    template_colormanaged_view_settings: (layout, a) =>
        interface_template_color_management__template_colormanaged_view_settings(
            new __CL(layout), __CTX, a.data, a.property),
    template_cache_file: (layout, a) => template_cache_file(new __CL(layout), __CTX, a.data, a.property),
    template_cache_file_velocity: (layout, a) =>
        template_cache_file_velocity(new __CL(layout), template_cache_file_pointer(a.data, a.property)),
    template_cache_file_time_settings: (layout, a) =>
        template_cache_file_time_settings(new __CL(layout), template_cache_file_pointer(a.data, a.property)),
    template_cache_file_layers: (layout, a) =>
        template_uilist_flags(new __CL(layout), __CTX, template_cache_file_pointer(a.data, a.property)),
};
function __expandTemplate(name, parent, node, args) {
    const expand = __EXPAND[name];
    if (expand === undefined) return;
    const layout = new __Layout(node, parent.__s, parent);
    __guard(layout, name, () => expand(layout, args));
}
