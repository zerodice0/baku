# SPDX-License-Identifier: GPL-3.0-or-later
# Ports of the menus Blender registers from C++ (Blender 5.3.1, GPL-2.0-or-later):
# editors/object/object_collection.cc, object_edit.cc, space_topbar/space_topbar.cc,
# space_file/file_ops.cc and interface/interface_ops.cc.

import bpy
from bpy.types import Menu

# The C++ file handlers that export, in registration order; scripted ones follow them.
EXPORTERS = (
    ("IO_FH_alembic", "Alembic (.abc)"), ("IO_FH_usd", "Universal Scene Description (.usd*)"),
    ("IO_FH_obj", "Wavefront OBJ (.obj)"), ("IO_FH_ply", "Stanford PLY (.ply)"), ("IO_FH_stl", "STL (.stl)"),
    ("IO_FH_fbx", "FBX (.fbx)"), ("IO_FH_gltf2", "glTF 2.0 (.glb/.gltf)"),
)


class COLLECTION_MT_importer_add(Menu):
    bl_label = "Add Importer"

    def draw(self, context):
        props = self.layout.operator("collection.importer_add", text="Universal Scene Description (.usd*)")
        props.name = "IO_FH_usd"


class COLLECTION_MT_importer_control(Menu):
    bl_label = "Importer Control"

    def draw(self, context):
        layout = self.layout
        layout.operator("collection.importer_make_local", text="Apply and Make Local", icon='CHECKMARK')
        layout.operator("collection.importer_clear", text="Delete Collection Content")
        layout.separator()
        layout.operator("collection.importer_remove", text="Remove Importer", icon='TRASH')


class COLLECTION_MT_exporter_add(Menu):
    bl_label = "Add Exporter"

    def draw(self, context):
        for idname, label in EXPORTERS:
            self.layout.operator("collection.exporter_add", text=label).name = idname


def collection_icon(collection):
    tag = collection.color_tag
    return 'OUTLINER_COLLECTION' if tag == 'NONE' else 'COLLECTION_' + tag


def draw_collection_targets(menu, context, collection, scene_collection):
    layout = menu.layout
    move = menu.bl_idname in {"OBJECT_MT_move_to_collection", "OBJECT_MT_move_to_collection_recursive"}
    operator = "object.move_to_collection" if move else "object.link_to_collection"
    layout.operator_context = 'INVOKE_DEFAULT'
    if not scene_collection:
        props = layout.operator(operator, text="Move Inside" if move else "Link Inside")
        props.collection_uid = collection.session_uid
        layout.separator()
    props = layout.operator(operator, text="New Collection", icon='ADD')
    props.collection_uid = collection.session_uid
    props.is_new = True
    if scene_collection:
        layout.separator()
        props = layout.operator(operator, text="Scene Collection", icon='SCENE_DATA')
        props.collection_uid = collection.session_uid
    name = "OBJECT_MT_move_to_collection_recursive" if move else "OBJECT_MT_link_to_collection_recursive"
    for child in collection.children:
        layout.context_pointer_set("collection", child)
        layout.menu(name, text=child.name, icon=collection_icon(child))


class CollectionRecursiveMenu:
    def draw(self, context):
        collection = getattr(context, "collection", None)
        if collection is not None:
            draw_collection_targets(self, context, collection, False)


class CollectionTargetMenu:
    def draw(self, context):
        layout = self.layout
        if layout.operator_context == 'EXEC_REGION_WIN':
            layout.operator_context = 'INVOKE_REGION_WIN'
            layout.operator("wm.search_single_menu", text="Search...", icon='VIEWZOOM').menu_idname = self.bl_idname
            layout.separator()
        draw_collection_targets(self, context, context.scene.collection, True)


class OBJECT_MT_move_to_collection_recursive(CollectionRecursiveMenu, Menu):
    bl_label = "Move to Collection Recursive"


class OBJECT_MT_move_to_collection(CollectionTargetMenu, Menu):
    bl_label = "Move to Collection"


class OBJECT_MT_link_to_collection_recursive(CollectionRecursiveMenu, Menu):
    bl_label = "Link to Collection Recursive"


class OBJECT_MT_link_to_collection(CollectionTargetMenu, Menu):
    bl_label = "Link to Collection"


class TOPBAR_MT_file_open_recent(Menu):
    bl_label = "Open Recent"

    def draw(self, context):
        layout = self.layout
        layout.operator_context = 'INVOKE_DEFAULT'
        limit = context.preferences.filepaths.recent_files
        if getattr(context, "is_menu_search", False):
            layout.template_recent_files(rows=limit)
        elif layout.template_recent_files(rows=min(limit, 20)) != 0:
            layout.separator()
            props = layout.operator("wm.search_single_menu", text="More...", icon='VIEWZOOM')
            props.menu_idname = "TOPBAR_MT_file_open_recent"
            layout.operator("wm.clear_recent_files", text="Clear Recent Files List...", icon='TRASH')
        else:
            layout.label(text="No Recent Files")


FILE_OPERATIONS_FOLDER = ('FOLDER_OPEN', 'FOLDER_CMD', 'PROPERTIES')
FILE_OPERATIONS_FILE = ('OPEN', 'EDIT', 'NEW', 'FIND', 'SHOW', 'PLAY', 'BROWSE', 'PREVIEW', 'PRINT', 'INSTALL',
                        'RUNAS')


class FILEBROWSER_MT_operations_menu(Menu):
    bl_label = "Operations Menu"

    @classmethod
    def poll(cls, context):
        space = context.space_data
        if space is None or space.type != 'FILE_BROWSER' or space.browse_mode != 'FILES':
            return False
        return len(getattr(context, "selected_files", ())) == 1

    def draw(self, context):
        layout = self.layout
        entry = context.selected_files[0]
        root = context.space_data.params.directory.decode()
        path = bpy.path.native_pathsep(root + entry.relative_path)
        layout.operator_context = 'INVOKE_DEFAULT'
        if entry.is_directory:
            rows = [(path, operation) for operation in FILE_OPERATIONS_FOLDER]
        else:
            rows = [(path, operation) for operation in FILE_OPERATIONS_FILE]
            rows += [(root, 'FOLDER_OPEN'), (root, 'FOLDER_CMD'), (path, 'PROPERTIES')]
        for filepath, operation in rows:
            props = layout.operator("file.external_operation",
                                    text=bpy.ops.file.external_operation.get_rna_type()
                                    .properties["operation"].enum_items[operation].name)
            props.filepath = filepath
            props.operation = operation


class UI_MT_idtemplate_liboverride(Menu):
    bl_label = "Library Override"

    def draw(self, context):
        layout = self.layout
        layout.operator("ui.override_idtemplate_make", text="Make")
        layout.operator("ui.override_idtemplate_reset", text="Reset")
        layout.operator("ui.override_idtemplate_clear", text="Clear")


classes = (
    COLLECTION_MT_importer_add,
    COLLECTION_MT_importer_control,
    COLLECTION_MT_exporter_add,
    OBJECT_MT_move_to_collection_recursive,
    OBJECT_MT_move_to_collection,
    OBJECT_MT_link_to_collection_recursive,
    OBJECT_MT_link_to_collection,
    TOPBAR_MT_file_open_recent,
    FILEBROWSER_MT_operations_menu,
    UI_MT_idtemplate_liboverride,
)
