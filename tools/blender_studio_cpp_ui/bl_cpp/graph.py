# SPDX-License-Identifier: GPL-3.0-or-later
# Port of editors/space_graph/graph_buttons.cc (Blender 5.3.1, GPL-2.0-or-later). Buttons that
# run C++ callbacks call Baku's `anim.baku_*` operators.

from bpy.types import Panel

from bl_cpp.fmodifiers import draw_modifiers

AXES = {'QUATERNION': "WXYZ", 'AXISANGLE': "WXYZ", 'COLOR': "RGBA", 'COLOR_GAMMA': "RGBA"}


def active_fcurve(context):
    return getattr(context, "active_editable_fcurve", None)


def animated_id(context, fcurve):
    """The data-block an F-Curve animates (`bAnimListElem::id`)."""
    block = fcurve.id_data
    if block.bl_rna.identifier == 'Action':
        return context.active_object
    return block


def fcurve_label(owner, fcurve):
    """`getname_anim_fcurve`: the name and whether the path resolves."""
    path = fcurve.data_path
    if not path:
        return "<no path>"
    if owner is None:
        return "%s[%d]" % (path, fcurve.array_index)
    depth = 0
    split = -1
    for i, char in enumerate(path):
        if char == '[':
            depth += 1
        elif char == ']':
            depth -= 1
        elif char == '.' and depth == 0:
            split = i
    try:
        record = owner.path_resolve(path[:split]) if split >= 0 else owner
        prop = record.bl_rna.properties[path[split + 1:]]
    except (ValueError, KeyError, AttributeError):
        return "\"%s[%d]\"" % (path, fcurve.array_index)
    index = ""
    if getattr(prop, "is_array", False):
        letters = AXES.get(prop.subtype, "XYZW")
        index = letters[fcurve.array_index] + " " if fcurve.array_index < len(letters) else \
            "[%d]" % fcurve.array_index
    name = None
    if split >= 0:
        name = getattr(record, "name", None) or record.bl_rna.name
    if name:
        return "%s%s (%s)" % (index, prop.name, name)
    return "%s%s" % (index, prop.name)


def fcurve_icon(owner):
    if owner is None:
        return 'NONE'
    return {'Object': 'OBJECT_DATA', 'Mesh': 'MESH_DATA', 'Material': 'MATERIAL_DATA', 'Scene': 'SCENE_DATA',
            'World': 'WORLD_DATA', 'Camera': 'CAMERA_DATA', 'Key': 'SHAPEKEY_DATA',
            'ShaderNodeTree': 'NODETREE', 'GeometryNodeTree': 'NODETREE',
            'Armature': 'ARMATURE_DATA'}.get(owner.bl_rna.identifier, 'NONE')


class GraphPanel:
    bl_space_type = 'GRAPH_EDITOR'
    bl_region_type = 'UI'

    @classmethod
    def poll(cls, context):
        return active_fcurve(context) is not None


class GRAPH_PT_properties(GraphPanel, Panel):
    bl_category = "F-Curve"
    bl_label = "Active F-Curve"

    def draw(self, context):
        fcurve = active_fcurve(context)
        owner = animated_id(context, fcurve)
        layout = self.layout
        name_col = layout.column()
        name_col.label(text=fcurve_label(owner, fcurve), icon=fcurve_icon(owner))
        layout.use_property_split = True
        layout.use_property_decorate = False
        rna_col = layout.column()
        rna_col.enabled = not fcurve.is_valid
        rna_col.prop(fcurve, "data_path", text="", icon='RNA')
        rna_col.prop(fcurve, "array_index")
        color_col = layout.column(align=True)
        color_col.prop(fcurve, "color_mode", text="Display Color")
        if fcurve.color_mode == 'USER_DEFINED':
            color_col.prop(fcurve, "color", text="Color")
        layout.column(align=True).prop(fcurve, "auto_smoothing", text="Handle Smoothing")


def active_keyframe(fcurve):
    """`BKE_fcurve_active_keyframe_index`: the active point, when it is selected."""
    points = fcurve.keyframe_points
    index = getattr(fcurve, "active_keyframe_index", -1)
    if 0 <= index < len(points):
        point = points[index]
        if point.select_control_point or point.select_left_handle or point.select_right_handle:
            return point, points[max(index - 1, 0)]
    return None


class GRAPH_PT_key_properties(GraphPanel, Panel):
    bl_category = "F-Curve"
    bl_label = "Active Keyframe"

    def draw(self, context):
        fcurve = active_fcurve(context)
        layout = self.layout
        layout.use_property_split = True
        layout.use_property_decorate = False
        found = active_keyframe(fcurve)
        if found is None:
            if not len(fcurve.keyframe_points) and len(fcurve.modifiers):
                layout.label(text="F-Curve only has F-Modifiers")
                layout.label(text="See Modifiers panel below", icon='STATUS_INFO')
            elif len(fcurve.sampled_points):
                layout.label(text="F-Curve does not have any keyframes as it only contains sampled points")
            else:
                layout.label(text="No active keyframe on F-Curve")
            return
        point, previous = found
        interpolation = layout.column()
        owner = animated_id(context, fcurve)
        if fcurve.data_path and owner is not None and is_discrete(owner, fcurve.data_path):
            split = interpolation.split(factor=0.33, align=True)
            split.label(text="Interpolation:")
            split.label(text="None for Enum/Boolean", icon='IPO_CONSTANT')
        else:
            interpolation.prop(point, "interpolation")
        kind = point.interpolation
        if kind not in {'CONSTANT', 'LINEAR', 'BEZIER'}:
            interpolation.prop(point, "easing")
        if kind == 'BACK':
            layout.column(align=True).prop(point, "back")
        elif kind == 'ELASTIC':
            col = layout.column(align=True)
            col.prop(point, "amplitude")
            col.prop(point, "period")
        col = layout.column(align=True)
        split_label(col, "Key Frame").prop(point, "co_ui", index=0, text="")
        split_label(col, "Value").prop(point, "co_ui", index=1, text="")
        if previous.interpolation == 'BEZIER':
            col = layout.column(align=True)
            split_label(col, "Left Handle Type").prop(point, "handle_left_type", text="")
            split_label(col, "Frame").prop(point, "handle_left", index=0, text="")
            split_label(col, "Value").prop(point, "handle_left", index=1, text="")
        if kind == 'BEZIER':
            col = layout.column(align=True)
            split_label(col, "Right Handle Type").prop(point, "handle_right_type", text="")
            split_label(col, "Frame").prop(point, "handle_right", index=0, text="")
            split_label(col, "Value").prop(point, "handle_right", index=1, text="")


def split_label(col, text):
    """`uiItemL_respect_property_split`: a label in the label column of a split row."""
    split = col.split(factor=0.4, align=True)
    left = split.row()
    left.alignment = 'RIGHT'
    left.label(text=text)
    return split


def is_discrete(owner, path):
    """`FCURVE_DISCRETE_VALUES`: enum and boolean curves step."""
    split = path.rfind('.')
    try:
        record = owner.path_resolve(path[:split]) if split >= 0 else owner
        return record.bl_rna.properties[path[split + 1:]].type in {'ENUM', 'BOOLEAN'}
    except (ValueError, KeyError, AttributeError):
        return False


class DriverPanel(GraphPanel):
    bl_category = "Drivers"

    @classmethod
    def poll(cls, context):
        return context.space_data.mode == 'DRIVERS' and active_fcurve(context) is not None


def draw_driven_property(layout, owner, fcurve):
    row = layout.row(align=True)
    row.alignment = 'LEFT'
    row.label(text=owner.name, icon=fcurve_icon(owner))
    row.label(text="", icon='RIGHTARROW')
    row.label(text=fcurve_label(owner, fcurve), icon='RNA')


def draw_fallback(layout, target):
    if target.use_fallback_value:
        row = layout.row(align=True)
        row.prop(target, "use_fallback_value", text="")
        row.prop(target, "fallback_value")
    else:
        layout.prop(target, "use_fallback_value")


def draw_bone_search(col, target, text):
    ob = target.id
    if ob is not None and ob.bl_rna.identifier == 'Object' and ob.pose is not None:
        col.prop_search(target, "bone_target", ob.pose, "bones", text=text, icon='BONE_DATA')


def draw_variable_target(box, variable):
    kind = variable.type
    if kind == 'SINGLE_PROP':
        target = variable.targets[0]
        row = box.row()
        row.alert = not variable.is_name_valid and target.id is None
        row.template_any_ID(target, "id", "id_type", text="Prop:")
        if target.id is not None:
            col = box.column(align=True)
            col.template_path_builder(target, "data_path", target.id, text="Path")
            draw_fallback(box, target)
    elif kind == 'ROTATION_DIFF' or kind == 'LOC_DIFF':
        for i in range(2):
            target = variable.targets[i]
            col = box.column(align=True)
            col.prop(target, "id", text="Object 2" if i == 1 else "Object 1")
            draw_bone_search(col, target, "" if kind == 'ROTATION_DIFF' else "Bone")
            if kind == 'LOC_DIFF':
                col.prop(target, "transform_space")
    elif kind == 'TRANSFORMS':
        target = variable.targets[0]
        col = box.column(align=True)
        col.prop(target, "id", text="Object")
        draw_bone_search(col, target, "Bone")
        sub = box.column(align=True)
        sub.prop(target, "transform_type")
        if target.transform_type.startswith('ROT_'):
            sub.prop(target, "rotation_mode", text="Mode")
        sub.prop(target, "transform_space", text="Space")
    elif kind == 'CONTEXT_PROP':
        target = variable.targets[0]
        box.row().prop(target, "context_property")
        col = box.column(align=True)
        col.template_path_builder(target, "data_path", None, text="Path")
        draw_fallback(box, target)


def variable_value(variable):
    value = getattr(variable, "current_value", 0.0)
    target = variable.targets[0]
    angle = variable.type == 'ROTATION_DIFF' or (
        variable.type == 'TRANSFORMS' and target.transform_type.startswith('ROT_')
        and target.rotation_mode != 'QUATERNION')
    if angle:
        return "%.3f (%4.1f\u00b0)" % (value, value * 180.0 / 3.14159265358979)
    return "%.3f" % value


def draw_driver_settings(layout, owner, fcurve, popover):
    driver = fcurve.driver
    col = layout.column(align=True)
    col.prop(driver, "type")
    row = col.row(align=True)
    row.label(text="Driver Value:")
    row.label(text="%.3f" % getattr(driver, "current_value", 0.0))
    layout.separator()
    layout.separator()
    if driver.type == 'SCRIPTED':
        col = layout.column(align=True)
        col.label(text="Expression:")
        col.prop(driver, "expression", text="")
        col.prop(driver, "use_self")
        errors = layout.column(align=True)
        if not driver.is_valid:
            errors.label(text="ERROR: Invalid Python expression", icon='STATUS_ERROR')
        elif not driver.is_simple_expression:
            errors.label(text="Slow Python expression", icon='STATUS_INFO')
        data_error = "bpy.data." in driver.expression
        context_error = "bpy.context." in driver.expression
        if data_error or context_error:
            errors.label(text="WARNING: Driver expression may not work correctly", icon='HELP')
            if data_error:
                errors.label(text="TIP: Use variables instead of bpy.data paths (see below)", icon='STATUS_WARNING')
            if context_error:
                errors.label(text="TIP: bpy.context is not safe for renderfarm usage", icon='STATUS_WARNING')
    else:
        col = layout.column(align=True)
        if not driver.is_valid:
            col.label(text="ERROR: Invalid target channel(s)", icon='STATUS_ERROR')
        if not len(driver.variables):
            col.label(text="ERROR: Driver is useless without any inputs", icon='STATUS_ERROR')
            if len(fcurve.modifiers):
                col.label(text="TIP: Use F-Curves for procedural animation instead", icon='STATUS_INFO')
                col.label(text="F-Modifiers can generate curves for those too", icon='STATUS_INFO')
    layout.separator()
    row = layout.row()
    sub = row.row(align=True)
    sub.operator("anim.baku_driver_variable_add", text="Add Input Variable", icon='ADD')
    if popover:
        sub.operator("ui.eyedropper_driver", text="", icon='EYEDROPPER')
    sub = row.row(align=True)
    sub.operator("graph.driver_variables_copy", text="", icon='COPYDOWN')
    sub.operator("graph.driver_variables_paste", text="", icon='PASTEDOWN')

    for index, variable in enumerate(driver.variables):
        col = layout.column(align=True)
        header = col.box()
        sub = header.row().row(align=True)
        type_sub = sub.row(align=True)
        type_sub.alignment = 'LEFT'
        type_sub.prop(variable, "type", icon_only=True, text="")
        name_sub = sub.row(align=True)
        name_sub.alignment = 'EXPAND'
        name_sub.prop(variable, "name", text="")
        buttons = sub.row(align=True)
        buttons.emboss = 'NONE'
        if not variable.is_name_valid:
            buttons.label(text="", icon='STATUS_ERROR')
        buttons.operator("anim.baku_driver_variable_remove", text="", icon='X').index = index
        box = col.box()
        draw_variable_target(box, variable)
        sub = col.box().row(align=True)
        sub.label(text="Value:")
        sub.label(text=variable_value(variable))

    layout.separator()
    layout.separator()
    layout.row(align=True)
    layout.operator("anim.baku_driver_update", text="Update Dependencies", icon='FILE_REFRESH')


class GRAPH_PT_driven_property(DriverPanel, Panel):
    bl_label = "Driven Property"

    def draw(self, context):
        fcurve = active_fcurve(context)
        draw_driven_property(self.layout, animated_id(context, fcurve), fcurve)


class GRAPH_PT_drivers(DriverPanel, Panel):
    bl_label = "Driver"

    def draw_header(self, context):
        self.layout.prop(active_fcurve(context), "mute", text="Driver")

    def draw(self, context):
        fcurve = active_fcurve(context)
        self.layout.context_pointer_set("active_editable_fcurve", fcurve)
        draw_driver_settings(self.layout, animated_id(context, fcurve), fcurve, False)


class GRAPH_PT_drivers_popover(Panel):
    bl_space_type = 'GRAPH_EDITOR'
    bl_region_type = 'HEADER'
    bl_category = "Drivers"
    bl_label = "Add/Edit Driver"

    @classmethod
    def poll(cls, context):
        area = context.area
        return area is None or area.type != 'GRAPH_EDITOR'

    def draw(self, context):
        layout = self.layout
        found = driver_of_active_property(context)
        if found is not None:
            owner, fcurve = found
            layout.context_pointer_set("active_editable_fcurve", fcurve)
            layout.label(text="Driven Property:")
            draw_driven_property(layout, owner, fcurve)
            layout.separator()
            layout.separator()
            layout.prop(fcurve, "mute", text="Driver:")
            draw_driver_settings(layout, owner, fcurve, True)
        layout.operator("screen.drivers_editor_show", text="Show in Drivers Editor", icon='DRIVER')


def driver_of_active_property(context):
    """The driver of the property under the button the popover opened from."""
    record = getattr(context, "button_pointer", None)
    prop = getattr(context, "button_prop", None)
    if record is None or prop is None:
        return None
    owner = record.id_data
    if owner is None or owner.animation_data is None:
        return None
    path = record.path_from_id(prop.identifier)
    for fcurve in owner.animation_data.drivers:
        if fcurve.data_path == path:
            return owner, fcurve
    return None


class GRAPH_PT_modifiers(GraphPanel, Panel):
    bl_category = "Modifiers"
    bl_label = "Modifiers"
    bl_options = {'HIDE_HEADER'}

    def draw(self, context):
        fcurve = active_fcurve(context)
        layout = self.layout
        layout.context_pointer_set("active_editable_fcurve", fcurve)
        row = layout.row()
        row.operator_menu_enum("graph.fmodifier_add", "type", text="Add Modifier")
        sub = row.row(align=True)
        sub.operator("graph.fmodifier_copy", text="", icon='COPYDOWN')
        sub.operator("graph.fmodifier_paste", text="", icon='PASTEDOWN')
        draw_modifiers(layout, fcurve, True)


class GRAPH_PT_view(Panel):
    bl_space_type = 'GRAPH_EDITOR'
    bl_region_type = 'UI'
    bl_category = "View"
    bl_label = "Show Cursor"

    def draw_header(self, context):
        self.layout.column().prop(context.space_data, "show_cursor", text="")

    def draw(self, context):
        space = context.space_data
        layout = self.layout
        layout.use_property_split = True
        layout.use_property_decorate = False
        col = layout.column()
        col.active = space.show_cursor
        position = col.column(align=True)
        if space.mode == 'DRIVERS':
            position.prop(space, "cursor_position_x", text="Cursor X")
        else:
            position.prop(context.scene, "frame_current", text="Cursor X")
        position.prop(space, "cursor_position_y", text="Y")
        sub = col.column(align=True)
        sub.operator("graph.frame_jump", text="Cursor to Selection")
        sub.operator("graph.snap_cursor_value", text="Cursor Value to Selection")


classes = (
    GRAPH_PT_properties,
    GRAPH_PT_key_properties,
    GRAPH_PT_driven_property,
    GRAPH_PT_drivers,
    GRAPH_PT_drivers_popover,
    GRAPH_PT_modifiers,
    GRAPH_PT_view,
)
