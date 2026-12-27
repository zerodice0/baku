# SPDX-License-Identifier: GPL-3.0-or-later
# Port of the breadcrumb of editors/space_buttons/buttons_context.cc (Blender 5.3.1,
# GPL-2.0-or-later): `buttons_context_path` and `buttons_panel_context_draw`.

import bpy
from bpy.types import Panel

# `RNA_def_struct_ui_icon` of the records a path can hold.
ICONS = {
    'Scene': 'SCENE_DATA', 'ViewLayer': 'RENDER_RESULT', 'World': 'WORLD_DATA', 'Collection': 'GROUP',
    'Object': 'OBJECT_DATA', 'Mesh': 'MESH_DATA', 'Curve': 'CURVE_DATA', 'SurfaceCurve': 'SURFACE_DATA',
    'TextCurve': 'FONT_DATA', 'MetaBall': 'META_DATA', 'Armature': 'ARMATURE_DATA', 'Lattice': 'LATTICE_DATA',
    'Camera': 'CAMERA_DATA', 'PointLight': 'LIGHT_POINT', 'SunLight': 'LIGHT_SUN', 'SpotLight': 'LIGHT_SPOT',
    'AreaLight': 'LIGHT_AREA', 'Speaker': 'SPEAKER', 'LightProbeSphere': 'LIGHTPROBE_SPHERE',
    'LightProbePlane': 'LIGHTPROBE_PLANE', 'LightProbeVolume': 'LIGHTPROBE_VOLUME', 'Curves': 'CURVES_DATA',
    'PointCloud': 'POINTCLOUD_DATA', 'Volume': 'VOLUME_DATA', 'GreasePencil': 'OUTLINER_DATA_GREASEPENCIL',
    'Material': 'MATERIAL_DATA', 'ParticleSystem': 'PARTICLE_DATA', 'ParticleSettings': 'PARTICLE_DATA',
    'Bone': 'BONE_DATA', 'EditBone': 'BONE_DATA', 'PoseBone': 'BONE_DATA', 'FreestyleLineStyle': 'LINE_DATA',
}

DATA_TYPES = {
    'MESH': 'Mesh', 'CURVE': 'Curve', 'SURFACE': 'SurfaceCurve', 'FONT': 'TextCurve', 'META': 'MetaBall',
    'ARMATURE': 'Armature', 'LATTICE': 'Lattice', 'CAMERA': 'Camera', 'LIGHT': 'Light', 'SPEAKER': 'Speaker',
    'LIGHT_PROBE': 'LightProbe', 'CURVES': 'Curves', 'POINTCLOUD': 'PointCloud', 'VOLUME': 'Volume',
    'GREASEPENCIL': 'GreasePencil',
}

MODIFIER_TYPES = {'MESH', 'CURVE', 'SURFACE', 'FONT', 'LATTICE', 'GREASEPENCIL', 'CURVES', 'POINTCLOUD', 'VOLUME'}

MATERIAL_TYPES = {'MESH', 'CURVE', 'SURFACE', 'FONT', 'META', 'GREASEPENCIL', 'CURVES', 'POINTCLOUD', 'VOLUME'}


def is_a(value, name):
    struct = value.bl_rna if value is not None else None
    while struct is not None:
        if struct.identifier == name:
            return True
        struct = struct.base
    return False


def icon_of(value):
    if isinstance(value, bpy.types.Modifier):
        return value.bl_rna.properties["type"].enum_items[value.type].icon
    if isinstance(value, bpy.types.Texture):
        return 'TEXTURE_DATA'
    if isinstance(value, bpy.types.Strip):
        return 'SEQ_STRIP'
    return ICONS.get(value.bl_rna.identifier, 'NONE')


def texture_user(context, ob):
    """The first texture user the Texture tab shows, as `buttons_texture_users_from_context`."""
    if ob is not None:
        for md in ob.modifiers:
            if md.type in {'DISPLACE', 'WAVE', 'WARP'}:
                return md, 'texture'
            if md.type in {'VERTEX_WEIGHT_EDIT', 'VERTEX_WEIGHT_MIX', 'VERTEX_WEIGHT_PROXIMITY'}:
                return md, 'mask_texture'
        system = ob.particle_systems.active
        if system:
            for slot in system.settings.texture_slots:
                if slot:
                    return slot, 'texture'
        if ob.field and ob.field.type == 'TEXTURE':
            return ob.field, 'texture'
    return None


def context_path(context, space):
    """`buttons_context_path`: the records the tab walks, or None."""
    tab = space.context
    scene = context.scene
    view_layer = context.view_layer
    pin = space.pin_id if space.use_pin_id else None
    path = []
    if pin is not None:
        path.append(pin)
    elif tab != 'TOOL':
        if tab in {'STRIP', 'STRIP_MODIFIER'}:
            sequencer_scene = context.workspace.sequencer_scene
            if sequencer_scene is None:
                return None
            path.append(sequencer_scene)
        else:
            path.append(scene)
        if tab not in {'SCENE', 'RENDER', 'OUTPUT', 'VIEW_LAYER', 'WORLD', 'STRIP', 'STRIP_MODIFIER', 'COMPOSITOR'}:
            path.append(view_layer)

    def last():
        return path[-1] if path else None

    def has_view_layer():
        if is_a(last(), 'ViewLayer'):
            return True
        if is_a(last(), 'Scene'):
            path.append(view_layer)
            return True
        return False

    def has_object():
        if is_a(last(), 'Object'):
            return True
        if not is_a(last(), 'ViewLayer'):
            return False
        ob = last().objects.active
        if ob is None:
            return False
        path.append(ob)
        return True

    def has_data(kind):
        value = last()
        for data_type, name in DATA_TYPES.items():
            if is_a(value, name) and (kind is None or kind == data_type):
                return True
        if has_object():
            ob = last()
            if ob.data is not None and (kind is None or kind == ob.type):
                path.append(ob.data)
                return True
        return False

    found = False
    if tab in {'SCENE', 'RENDER', 'OUTPUT', 'COMPOSITOR'}:
        found = is_a(last(), 'Scene')
    elif tab == 'VIEW_LAYER':
        found = has_view_layer()
    elif tab == 'WORLD':
        if is_a(last(), 'World'):
            found = True
        elif is_a(last(), 'Scene'):
            if last().world:
                path.append(last().world)
            found = True
    elif tab == 'COLLECTION':
        if is_a(last(), 'Collection'):
            found = True
        elif has_view_layer():
            collection = context.view_layer.active_layer_collection.collection
            if collection != scene.collection:
                path.append(collection)
                found = True
    elif tab == 'TOOL':
        found = True
    elif tab in {'OBJECT', 'PHYSICS', 'CONSTRAINT'}:
        found = has_object()
    elif tab == 'MODIFIER':
        if has_object() and last().type in MODIFIER_TYPES:
            active = last().modifiers.active
            if active:
                path.append(active)
            found = True
    elif tab == 'SHADERFX':
        found = has_object() and last().type == 'GREASEPENCIL'
    elif tab == 'DATA':
        found = has_data(None)
    elif tab == 'PARTICLES':
        if is_a(last(), 'ParticleSettings'):
            found = True
        elif has_object() and last().type == 'MESH':
            system = last().particle_systems.active
            if system:
                path.append(system)
            found = True
    elif tab == 'MATERIAL':
        if is_a(last(), 'Material'):
            found = True
        elif has_object() and last().type in MATERIAL_TYPES:
            ob = last()
            material = ob.active_material
            slot = max(ob.active_material_index, 0)
            if ob.material_slots and ob.material_slots[slot].link == 'DATA':
                has_data(None)
            if material:
                path.append(material)
            found = True
    elif tab == 'TEXTURE':
        user = texture_user(context, view_layer.objects.active)
        if is_a(last(), 'Texture'):
            found = True
        elif user is not None:
            record, prop = user
            block = record.id_data
            if is_a(block, 'Object'):
                has_object()
            elif is_a(block, 'ParticleSettings') and has_object() and last().particle_systems.active:
                path.append(last().particle_systems.active)
            texture = getattr(record, prop)
            if texture:
                path.append(texture)
            found = True
    elif tab == 'BONE':
        if has_data('ARMATURE'):
            armature = last()
            if armature.is_editmode:
                if armature.edit_bones.active:
                    path.append(armature.edit_bones.active)
                    found = True
            elif armature.bones.active:
                path.append(armature.bones.active)
                found = True
        if not found:
            found = has_data('ARMATURE')
    elif tab == 'BONE_CONSTRAINT':
        if is_a(last(), 'PoseBone'):
            found = True
        elif has_object() and last().type == 'ARMATURE':
            ob = last()
            if not ob.data.is_editmode and ob.data.bones.active:
                pose_bone = ob.pose.bones.get(ob.data.bones.active.name)
                if pose_bone:
                    path.append(pose_bone)
                    found = True
    elif tab in {'STRIP', 'STRIP_MODIFIER'}:
        found = is_a(last(), 'Strip')
        if not found and is_a(last(), 'Scene'):
            editor = last().sequence_editor
            strip = editor.active_strip if editor else None
            if strip:
                path.append(strip)
                found = True
        if found and tab == 'STRIP_MODIFIER':
            modifier = last().modifiers.active
            if modifier:
                path.append(modifier)
    return path if found else None


class PROPERTIES_PT_context(Panel):
    bl_space_type = 'PROPERTIES'
    bl_region_type = 'WINDOW'
    bl_label = "Context"
    bl_options = {'HIDE_HEADER'}

    @classmethod
    def poll(cls, context):
        return context.space_data.context != 'TOOL'

    def draw(self, context):
        space = context.space_data
        path = context_path(context, space)
        if path is None:
            return
        tab = space.context
        row = self.layout.row(align=True)
        row.alignment = 'LEFT'
        first = True
        for value in path:
            if is_a(value, 'Scene') and tab not in {'RENDER', 'OUTPUT', 'SCENE', 'VIEW_LAYER', 'WORLD', 'STRIP',
                                                    'STRIP_MODIFIER', 'COMPOSITOR'}:
                continue
            if is_a(value, 'ViewLayer') and tab not in {'RENDER', 'OUTPUT', 'SCENE', 'VIEW_LAYER', 'WORLD'}:
                continue
            if not first:
                row.label(text="", icon='RIGHTARROW')
            row.label(text=getattr(value, "name", ""), icon=icon_of(value))
            first = False
        pin_row = row.row()
        pin_row.alignment = 'RIGHT'
        pin_row.separator_spacer()
        pin_row.emboss = 'NONE'
        pin_row.operator("buttons.toggle_pin", text="", icon='PINNED' if space.use_pin_id else 'UNPINNED')


classes = (
    PROPERTIES_PT_context,
)
