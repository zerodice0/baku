# SPDX-License-Identifier: GPL-3.0-or-later
# Port of editors/space_file/file_panels.cc (Blender 5.3.1, GPL-2.0-or-later). The asset
# catalog tree is Baku's asset shelf catalog list.

import sys

from bpy.types import Panel

# `file_panel_operator` hides these.
HIDDEN = {"filepath", "files", "directory", "filename", "rna_type"}


class FILE_PT_operator(Panel):
    bl_space_type = 'FILE_BROWSER'
    bl_region_type = 'TOOL_PROPS'
    bl_label = "Operator"

    @classmethod
    def poll(cls, context):
        space = context.space_data
        return space is not None and space.active_operator is not None

    def draw_header(self, context):
        self.layout.label(text=context.space_data.active_operator.name)

    def draw(self, context):
        operator = context.space_data.active_operator
        properties = operator.properties
        layout = self.layout
        layout.use_property_split = True
        layout.use_property_decorate = False
        for prop in properties.bl_rna.properties:
            if prop.identifier in HIDDEN or prop.is_hidden:
                continue
            layout.prop(properties, prop.identifier)


class FILE_PT_execution_buttons(Panel):
    bl_space_type = 'FILE_BROWSER'
    bl_region_type = 'EXECUTE'
    bl_label = "Execute Buttons"
    bl_options = {'HIDE_HEADER'}

    @classmethod
    def poll(cls, context):
        space = context.space_data
        return space is not None and space.active_operator is not None

    def draw(self, context):
        params = context.space_data.params
        row = self.layout.row()
        row.scale_y = 1.3
        row.prop(params, "filename", text="")
        sub = row.row()
        sub.operator_context = 'EXEC_REGION_WIN'
        if sys.platform == "win32":
            execute_button(sub, params.title)
            cancel_button(sub)
        else:
            cancel_button(sub)
            execute_button(sub, params.title)


def cancel_button(layout):
    row = layout.row()
    row.scale_x = 0.8
    row.operator("file.cancel", text="Cancel")


def execute_button(layout, title):
    row = layout.row()
    row.scale_x = 0.8
    row.active_default = True
    row.operator("file.execute", text=title)


class FILE_PT_asset_catalog_buttons(Panel):
    bl_space_type = 'FILE_BROWSER'
    bl_region_type = 'TOOLS'
    bl_label = "Asset Catalogs"
    bl_options = {'HIDE_HEADER'}

    @classmethod
    def poll(cls, context):
        space = context.space_data
        return space is not None and space.browse_mode == 'ASSETS' and space.params is not None

    def draw(self, context):
        params = context.space_data.params
        col = self.layout.column()
        row = col.row(align=True)
        row.prop(params, "asset_library_reference", text="")
        if params.asset_library_reference == 'LOCAL':
            col.separator()
            col.operator_menu_enum("asset.bundle_install", "asset_library_reference",
                                   text="Copy Bundle to Asset Library...", icon='IMPORT')
        else:
            row.operator("asset.library_refresh", text="", icon='FILE_REFRESH').use_shift_for_remote_listing = True


classes = (
    FILE_PT_operator,
    FILE_PT_execution_buttons,
    FILE_PT_asset_catalog_buttons,
)
