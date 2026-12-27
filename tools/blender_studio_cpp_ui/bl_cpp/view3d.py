# SPDX-License-Identifier: GPL-3.0-or-later
# Port of editors/space_view3d/view3d_buttons.cc (Blender 5.3.1, GPL-2.0-or-later).

import bmesh
from bpy.types import Panel


def draw_transform_channels(layout, ptr):
    split = layout.split(factor=0.8)
    if ptr.bl_rna.identifier == "PoseBone":
        bone = ptr.bone
        split.active = not (bone.parent and bone.use_connect)
    colsub = split.column(align=True)
    colsub.prop(ptr, "location")
    colsub = split.column(align=True)
    colsub.emboss = 'NONE_OR_STATUS'
    colsub.label(text="")
    colsub.prop(ptr, "lock_location", toggle=True, icon_only=True, text="", icon='DECORATE_UNLOCKED')

    split = layout.split(factor=0.8)
    mode = ptr.rotation_mode
    if mode == 'QUATERNION':
        draw_rotation_4d(split, ptr, "rotation_quaternion")
    elif mode == 'AXIS_ANGLE':
        draw_rotation_4d(split, ptr, "rotation_axis_angle")
    else:
        colsub = split.column(align=True)
        colsub.prop(ptr, "rotation_euler", text="Rotation")
        colsub = split.column(align=True)
        colsub.emboss = 'NONE_OR_STATUS'
        colsub.label(text="")
        colsub.prop(ptr, "lock_rotation", toggle=True, icon_only=True, text="", icon='DECORATE_UNLOCKED')

    row = layout.row(align=True)
    row.prop(ptr, "rotation_mode", text="")
    row.menu("ANIM_MT_rotation_mode_convert", text="", icon='DOWNARROW_HLT')

    split = layout.split(factor=0.8)
    colsub = split.column(align=True)
    colsub.prop(ptr, "scale")
    colsub = split.column(align=True)
    colsub.emboss = 'NONE_OR_STATUS'
    colsub.label(text="")
    colsub.prop(ptr, "lock_scale", toggle=True, icon_only=True, text="", icon='DECORATE_UNLOCKED')


def draw_rotation_4d(split, ptr, rotation):
    colsub = split.column(align=True)
    colsub.prop(ptr, rotation, text="Rotation")
    colsub = split.column(align=True)
    colsub.emboss = 'NONE_OR_STATUS'
    colsub.prop(ptr, "lock_rotations_4d", toggle=True, text="4L")
    if ptr.lock_rotations_4d:
        colsub.prop(ptr, "lock_rotation_w", toggle=True, icon_only=True, text="", icon='DECORATE_UNLOCKED')
    else:
        colsub.label(text="")
    colsub.prop(ptr, "lock_rotation", toggle=True, icon_only=True, text="", icon='DECORATE_UNLOCKED')


def draw_edit_armature(layout, ob):
    arm = ob.data
    ebone = arm.edit_bones.active
    visible = ebone is not None and (not ebone.collections or any(c.is_visible_effectively for c in ebone.collections))
    if not visible:
        layout.label(text="Nothing selected")
        return
    col = layout.column()
    col.prop(ebone, "head")
    if ebone.parent and ebone.use_connect:
        col.prop(ebone.parent, "tail_radius", text="Radius (Parent)")
    else:
        col.prop(ebone, "head_radius", text="Radius")
    col.prop(ebone, "tail")
    col.prop(ebone, "tail_radius", text="Radius")
    col.prop(ebone, "roll")
    col.prop(ebone, "length")
    col.prop(ebone, "envelope_distance", text="Envelope")


def draw_edit_metaball(layout, ob):
    mball = ob.data
    element = mball.elements.active
    if element is None:
        layout.label(text="Nothing selected")
        return
    col = layout.column()
    col.prop(element, "co")
    col.prop(element, "radius")
    col.prop(element, "stiffness")
    col.prop(element, "type")
    col = layout.column(align=True)
    kind = element.type
    if kind == 'BALL':
        return
    col.label(text="Size:")
    col.prop(element, "size_x", text="X")
    if kind != 'CAPSULE':
        col.prop(element, "size_y", text="Y")
    if kind == 'CUBE' or kind == 'ELLIPSOID':
        col.prop(element, "size_z", text="Z")


class VIEW3D_PT_transform(Panel):
    bl_space_type = 'VIEW_3D'
    bl_region_type = 'UI'
    bl_category = "Item"
    bl_label = "Transform"

    @classmethod
    def poll(cls, context):
        return context.view_layer.objects.active is not None

    def draw(self, context):
        layout = self.layout
        ob = context.view_layer.objects.active
        col = layout.column()
        if ob.mode == 'EDIT':
            if ob.type == 'ARMATURE':
                draw_edit_armature(col, ob)
            elif ob.type == 'META':
                draw_edit_metaball(col, ob)
        elif ob.mode == 'POSE':
            bone = context.active_pose_bone
            if bone is None:
                col.label(text="No Bone Active")
            else:
                draw_transform_channels(col.column(), bone)
        else:
            draw_transform_channels(col, ob)
            if ob.type in {'MESH', 'CURVE', 'SURFACE', 'FONT', 'META', 'ARMATURE', 'LATTICE', 'CURVES',
                           'POINTCLOUD', 'GREASEPENCIL', 'VOLUME', 'LIGHT_PROBE'}:
                draw_dimensions(col, ob)


def draw_dimensions(layout, ob):
    col = layout.column()
    col.enabled = ob.is_editable
    col.label(text="Dimensions:")
    sub = col.column(align=True)
    for axis in range(3):
        sub.prop(ob, "dimensions", index=axis, text="XYZ"[axis])


def active_vertex(context, ob):
    """The vertex `ED_mesh_active_dvert_get_only` reads weights from."""
    if ob is None or ob.type != 'MESH':
        return None
    mesh = ob.data
    if ob.mode != 'EDIT':
        return None
    index = getattr(mesh, "_studio_active_vertex", None)
    if index is None:
        element = bmesh.from_edit_mesh(mesh).select_history.active
        index = element.index if isinstance(element, bmesh.types.BMVert) else -1
    return mesh.vertices[index] if 0 <= index < len(mesh.vertices) else None


class VIEW3D_PT_vgroup(Panel):
    bl_space_type = 'VIEW_3D'
    bl_region_type = 'UI'
    bl_category = "Item"
    bl_label = "Vertex Weights"

    @classmethod
    def poll(cls, context):
        vertex = active_vertex(context, context.view_layer.objects.active)
        return vertex is not None and len(vertex.groups) > 0

    def draw(self, context):
        layout = self.layout
        ob = context.view_layer.objects.active
        vertex = active_vertex(context, ob)
        settings = context.tool_settings
        bcol = layout.column(align=True)
        row = bcol.row(align=True)
        row.prop(settings, "vertex_group_subset", expand=True)
        col = bcol.column(align=True)
        weights = {element.group: element for element in vertex.groups}
        armature = ob.find_armature()
        pose_bones = armature.pose.bones if armature is not None else None
        subset = settings.vertex_group_subset
        lock_count = 0
        for index, group in enumerate(ob.vertex_groups):
            if subset != 'ALL':
                bone = pose_bones.get(group.name) if pose_bones is not None else None
                if bone is None:
                    valid = subset == 'OTHER_DEFORM'
                else:
                    valid = bone.bone.use_deform and (subset == 'BONE_DEFORM' and bone.bone.select
                                                      or subset == 'BONE_SELECT' and bone.bone.select)
                if not valid:
                    continue
            element = weights.get(index)
            if element is None:
                continue
            locked = group.lock_weight
            split = col.split(factor=0.45, align=True)
            row = split.row(align=True)
            name = row.row(align=True)
            name.active = ob.vertex_groups.active_index == index
            props = name.operator("object.vertex_weight_set_active", text=group.name)
            props.weight_group = index
            row = split.row(align=True)
            row.enabled = not locked
            row.prop(element, "weight", text="")
            if locked:
                lock_count += 1
            props = row.operator("object.vertex_weight_paste", text="", icon='BLANK1' if locked else 'PASTEDOWN')
            props.weight_group = index
            props = row.operator("object.vertex_weight_delete", text="", icon='LOCKED' if locked else 'X')
            props.weight_group = index
        col = layout.column(align=True)
        row = col.row(align=True)
        row.operator("object.vertex_weight_normalize_active_vertex", text="Normalize")
        copy = row.row(align=True)
        copy.enabled = not lock_count
        copy.operator("object.vertex_weight_copy", text="Copy")


classes = (
    VIEW3D_PT_transform,
    VIEW3D_PT_vgroup,
)
