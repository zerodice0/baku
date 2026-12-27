# SPDX-License-Identifier: GPL-3.0-or-later
# Port of editors/space_node/node_tree_interface_ui.cc (Blender 5.3.1, GPL-2.0-or-later).
# The per-socket-type `interface_draw` callbacks are drawn from the item's own properties.

from bpy.types import Panel


def draw_socket_interface(layout, item):
    """What the socket types' `interface_draw` functions add."""
    kind = item.socket_type
    col = layout.column()
    if kind.startswith("NodeSocketFloat") or kind.startswith("NodeSocketInt"):
        col.prop(item, "default_value")
        sub = col.column(align=True)
        sub.prop(item, "min_value", text="Min")
        sub.prop(item, "max_value", text="Max")
    elif kind.startswith("NodeSocketVector"):
        col.prop(item, "dimensions")
        col.prop(item, "default_value")
        sub = col.column(align=True)
        sub.prop(item, "min_value", text="Min")
        sub.prop(item, "max_value", text="Max")
    elif kind in {"NodeSocketBool", "NodeSocketColor", "NodeSocketString", "NodeSocketObject",
                  "NodeSocketImage", "NodeSocketCollection", "NodeSocketMaterial", "NodeSocketRotation",
                  "NodeSocketMenu", "NodeSocketFont"}:
        col.prop(item, "default_value")
    if "default_input" in item.bl_rna.properties:
        col.prop(item, "default_input")
    if "subtype" in item.bl_rna.properties:
        col.prop(item, "subtype")


class NODE_PT_node_tree_interface(Panel):
    bl_space_type = 'NODE_EDITOR'
    bl_region_type = 'UI'
    bl_category = "Group"
    bl_label = "Group Sockets"
    bl_order = 10

    @classmethod
    def poll(cls, context):
        snode = context.space_data
        if snode is None:
            return False
        tree = snode.edit_tree
        if tree is None or tree.is_embedded_data:
            return False
        return tree.bl_idname != 'TextureNodeTree' and tree.bl_idname != 'CompositorNodeTree' \
            or tree.bl_idname == 'CompositorNodeTree' and context.space_data.node_tree_sub_type == 'NODE_GROUP'

    def draw(self, context):
        layout = self.layout
        tree = context.space_data.edit_tree
        interface = tree.interface
        row = layout.row()
        row.template_node_tree_interface(interface)
        col = row.column(align=True)
        col.enabled = tree.is_editable
        col.menu("NODE_MT_node_tree_interface_new_item", text="", icon='ADD')
        col.operator("node.interface_item_remove", text="", icon='REMOVE')
        col.separator()
        col.menu("NODE_MT_node_tree_interface_context_menu", text="", icon='DOWNARROW_HLT')

        item = interface.active
        if item is None:
            return
        layout.use_property_split = True
        layout.use_property_decorate = False
        if item.item_type == 'SOCKET':
            layout.prop(item, "socket_type", text="Type")
            layout.textbox(item, "description")
            if tree.bl_idname == 'GeometryNodeTree':
                if item.socket_type not in {"NodeSocketGeometry", "NodeSocketObject", "NodeSocketImage",
                                            "NodeSocketCollection", "NodeSocketMaterial", "NodeSocketString",
                                            "NodeSocketBundle", "NodeSocketClosure", "NodeSocketMenu",
                                            "NodeSocketShader", "NodeSocketFont", "NodeSocketSound"}:
                    if item.in_out == 'OUTPUT':
                        layout.prop(item, "attribute_domain")
                    layout.prop(item, "default_attribute_name")
            draw_socket_interface(layout, item)
        if item.item_type == 'PANEL':
            layout.textbox(item, "description")
            layout.prop(item, "default_closed", text="Closed by Default")
            toggle = item.interface_items[0] if len(item.interface_items) else None
            if toggle is not None and toggle.item_type == 'SOCKET' and toggle.is_panel_toggle:
                header, body = layout.panel("panel_toggle", default_closed=False)
                header.label(text="Panel Toggle")
                if body is not None:
                    body.prop(toggle, "default_value", text="Default")
                    col = body.column()
                    col.prop(toggle, "hide_in_modifier")
                    col.prop(toggle, "structure_type", text="Shape")


classes = (
    NODE_PT_node_tree_interface,
)
