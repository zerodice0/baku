# SPDX-License-Identifier: GPL-3.0-or-later
# Port of editors/space_spreadsheet/spreadsheet_dataset_draw.cc and
# spreadsheet_row_filter_ui.cc (Blender 5.3.1, GPL-2.0-or-later). The data set tree is drawn
# as rows that set the space's component and domain; the instanced filter panels as layout
# panels.

from bpy.types import Panel


def current_object(context):
    space = context.space_data
    path = space.viewer_path.path
    if space.is_pinned and len(path) and path[0].type == 'ID':
        return path[0].id
    return context.active_object


def draw_context_panel(context, layout, block):
    space = context.space_data
    header, body = layout.panel("context", default_closed=False)
    header.emboss = 'NONE'
    if block is not None:
        label = block.name
        if body is None:
            label += {'EVALUATED': " (Evaluated)", 'ORIGINAL': " (Original)",
                      'VIEWER_NODE': " (Viewer)"}.get(space.object_eval_state, "")
        header.label(text=label, icon='OBJECT_DATA')
    else:
        header.label(text="Context")
    header.operator("spreadsheet.toggle_pin", text="", icon='PINNED' if space.is_pinned else 'UNPINNED')
    if body is None:
        return
    if block is None or block.bl_rna.identifier != 'Object':
        body.label(text="No Object")
        return
    body.prop(space, "object_eval_state", text="")


def geometry_rows(data):
    """(component, domain, label, count) as the data set tree lists them."""
    kind = data.bl_rna.identifier
    if kind == 'Mesh':
        return [('MESH', 'POINT', "Vertex", len(data.vertices)), ('MESH', 'EDGE', "Edge", len(data.edges)),
                ('MESH', 'FACE', "Face", len(data.polygons)), ('MESH', 'CORNER', "Face Corner", len(data.loops))]
    if kind == 'Curves':
        return [('CURVE', 'POINT', "Control Point", len(data.points)), ('CURVE', 'CURVE', "Spline", len(data.curves))]
    if kind == 'PointCloud':
        return [('POINTCLOUD', 'POINT', "Point", len(data.points))]
    if kind == 'GreasePencil':
        return [('GREASEPENCIL', 'LAYER', "Layer", len(data.layers))]
    return []


class SPREADSHEET_PT_data_set(Panel):
    bl_space_type = 'SPREADSHEET'
    bl_region_type = 'TOOLS'
    bl_label = "Data Set"
    bl_options = {'HIDE_HEADER'}

    def draw(self, context):
        layout = self.layout
        space = context.space_data
        ob = current_object(context)
        draw_context_panel(context, layout, ob)
        if ob is None or ob.bl_rna.identifier != 'Object':
            return
        if space.object_eval_state != 'ORIGINAL':
            ob = ob.evaluated_get(context.evaluated_depsgraph_get())
        data = ob.data
        if data is None:
            return
        header, body = layout.panel("geometry_domain_tree_view", default_closed=False)
        header.label(text="Domain")
        if body is None:
            return
        col = body.column(align=True)
        for component, domain, label, count in geometry_rows(data):
            row = col.row()
            active = space.geometry_component_type == component and space.attribute_domain == domain
            row.active = count > 0
            props = row.operator("wm.context_set_enum", text=label, depress=active)
            props.data_path = "space_data.geometry_component_type"
            props.value = component
            props = row.operator("wm.context_set_enum", text=str(count), emboss=False)
            props.data_path = "space_data.attribute_domain"
            props.value = domain


def filter_column(space, name):
    """The visible column a filter applies to."""
    if not len(space.tables):
        return None
    for column in space.tables[0].columns:
        if column.id.name == name:
            return column
    return None


def filter_value(row_filter, data_type):
    if data_type in {'INT8', 'INT32', 'INT64'}:
        return str(row_filter.value_int)
    if data_type == 'FLOAT':
        return "%.3f" % row_filter.value_float
    if data_type == 'INT32_2D':
        return "(%d, %d)" % tuple(row_filter.value_int2)
    if data_type == 'INT32_3D':
        return "(%d, %d, %d)" % tuple(row_filter.value_int3)
    if data_type == 'FLOAT2':
        return "(%.3f, %.3f)" % tuple(row_filter.value_float2)
    if data_type == 'FLOAT3':
        return "(%.3f, %.3f, %.3f)" % tuple(row_filter.value_float3)
    if data_type == 'FLOAT4':
        return "(%.3f, %.3f, %.3f, %.3f)" % tuple(row_filter.value_float4)
    if data_type == 'BOOLEAN':
        return "True" if row_filter.value_boolean else "False"
    if data_type in {'INSTANCES', 'STRING'}:
        return row_filter.value_string
    if data_type in {'FLOAT_COLOR', 'BYTE_COLOR'}:
        return "(%.3f, %.3f, %.3f, %.3f)" % tuple(row_filter.value_color)
    return ""


VALUE_PROPERTY = {
    'INT8': "value_int8", 'INT32': "value_int", 'INT64': "value_int", 'INT32_2D': "value_int2",
    'INT32_3D': "value_int3", 'FLOAT': "value_float", 'FLOAT2': "value_float2", 'FLOAT3': "value_float3",
    'FLOAT4': "value_float4", 'FLOAT_COLOR': "value_color", 'BYTE_COLOR': "value_color",
}


def draw_filter(context, layout, row_filter, index):
    space = context.space_data
    column = filter_column(space, row_filter.column_name)
    name = row_filter.column_name
    enabled = space.use_filter and (column is not None or not name)
    header, body = layout.panel_prop(row_filter, "show_expanded")
    header.active = enabled
    row = header.row(align=True)
    row.emboss = 'NONE'
    row.prop(row_filter, "enabled", icon_only=True, text="")
    if not name:
        row.label(text="Filter")
    elif column is None:
        row.label(text=name)
    else:
        operation = "=" if column.data_type in {'BOOLEAN', 'INSTANCES'} else \
            {'EQUAL': "=", 'GREATER': ">", 'LESS': "<"}.get(row_filter.operation, "=")
        row.label(text="%s %s %s" % (name, operation, filter_value(row_filter, column.data_type)))
    row = header.row(align=True)
    row.emboss = 'NONE'
    row.operator("spreadsheet.remove_row_filter_rule", text="", icon='X').index = index
    header.separator(factor=0.25)
    if body is None:
        return
    body.active = enabled and row_filter.enabled
    body.use_property_split = True
    body.use_property_decorate = False
    body.prop(row_filter, "column_name", text="Column")
    if column is None or not name:
        return
    kind = column.data_type
    if kind == 'BOOLEAN':
        body.prop(row_filter, "value_boolean", text="Value")
    elif kind in {'INSTANCES', 'STRING'}:
        body.prop(row_filter, "value_string", text="Value")
    elif kind in VALUE_PROPERTY:
        body.prop(row_filter, "operation")
        body.prop(row_filter, VALUE_PROPERTY[kind], text="Value")
        if kind not in {'INT8', 'INT32', 'INT64', 'INT32_2D', 'INT32_3D'} and row_filter.operation == 'EQUAL':
            body.prop(row_filter, "threshold")
    else:
        body.label(text="Unsupported column type", icon='STATUS_ERROR')


class SPREADSHEET_PT_row_filters(Panel):
    bl_space_type = 'SPREADSHEET'
    bl_region_type = 'UI'
    bl_category = "Filters"
    bl_label = "Filters"
    bl_options = {'HIDE_HEADER'}

    def draw(self, context):
        layout = self.layout
        space = context.space_data
        layout.active = space.use_filter
        layout.operator("spreadsheet.add_row_filter_rule", icon='ADD')
        for index, row_filter in enumerate(space.row_filters):
            draw_filter(context, layout, row_filter, index)


classes = (
    SPREADSHEET_PT_data_set,
    SPREADSHEET_PT_row_filters,
)
