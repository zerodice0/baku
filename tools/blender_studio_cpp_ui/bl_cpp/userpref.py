# SPDX-License-Identifier: GPL-3.0-or-later
# Port of editors/space_userpref/userpref_asset_libraries_list.cc (Blender 5.3.1,
# GPL-2.0-or-later). The tree of libraries is a list of the preferences' custom libraries.

import bpy
from bpy.types import Panel, UIList


class USERPREF_UL_asset_libraries(UIList):
    def draw_item(self, context, layout, data, item, icon, active_data, active_propname, index):
        row = layout.row()
        kind = 'INTERNET' if item.use_remote_url else 'DISK_DRIVE'
        row.label(text=item.name, icon=kind)
        row.prop(item, "enabled", text="", icon='CHECKBOX_HLT' if item.enabled else 'CHECKBOX_DEHLT')


class USERPREF_PT_file_paths_asset_libraries(Panel):
    bl_space_type = 'PREFERENCES'
    bl_region_type = 'WINDOW'
    bl_context = "assets"
    bl_label = "Asset Libraries"

    def draw(self, context):
        layout = self.layout
        preferences = context.preferences
        libraries = preferences.filepaths.asset_libraries
        # "All" and "Essentials" come before the custom libraries.
        active = preferences.filepaths.active_asset_library
        row = layout.row()
        col = row.column()
        col.label(text="All")
        col.label(text="Essentials")
        col.template_list("USERPREF_UL_asset_libraries", "", preferences.filepaths, "asset_libraries",
                          preferences.filepaths, "active_asset_library")
        col = row.column(align=True)
        props = col.operator("preferences.asset_library_add", text="", icon='ADD')
        props.type = 'LOCAL'
        custom = active - 2
        library = libraries[custom] if 0 <= custom < len(libraries) else None
        sub = col.row(align=True)
        sub.enabled = library is not None
        props = sub.operator("preferences.asset_library_remove", text="", icon='REMOVE')
        if library is not None:
            props.index = custom
        if active < 0 or active >= len(libraries) + 2:
            return
        layout.separator()
        settings = layout.column()
        if active == 1:
            sub = settings.row()
            sub.active = bpy.app.online_access
            sub.prop(preferences.filepaths, "use_online_essentials", text="Include Online Essentials")
        if library is not None:
            draw_library_settings(settings, library)


def draw_library_settings(layout, library):
    layout.prop(library, "path")
    layout.prop(library, "import_method", text="Import Method")
    header, panel = layout.panel("advanced", default_closed=True)
    header.label(text="Advanced")
    if panel is not None:
        panel.use_property_split = True
        col = panel.column(align=True, heading="Authentication")
        col.prop(library, "use_auth_token")
        if library.use_auth_token:
            col.prop(library, "auth_token", text="Secret")


classes = (
    USERPREF_UL_asset_libraries,
    USERPREF_PT_file_paths_asset_libraries,
)
