# SPDX-License-Identifier: GPL-3.0-or-later
# Port of editors/space_nla/nla_buttons.cc (Blender 5.3.1, GPL-2.0-or-later).

from bpy.types import Panel

from bl_cpp.fmodifiers import draw_modifiers


def nla_context(context):
    """`nla_panel_context`: (AnimData, track, strip) of the active channel."""
    track = getattr(context, "active_nla_track", None)
    if track is not None:
        return track.id_data.animation_data, track, getattr(context, "active_nla_strip", None)
    ob = context.active_object
    adt = ob.animation_data if ob is not None else None
    return adt, None, None


class NlaPanel:
    bl_space_type = 'NLA_EDITOR'
    bl_region_type = 'UI'


class NLA_PT_animdata(NlaPanel, Panel):
    bl_category = "Edited Action"
    bl_label = "Animation Data"
    bl_options = {'HIDE_HEADER'}

    @classmethod
    def poll(cls, context):
        adt, track, _strip = nla_context(context)
        return adt is not None and track is None

    def draw(self, context):
        adt = nla_context(context)[0]
        layout = self.layout
        layout.use_property_split = True
        layout.use_property_decorate = False
        block = adt.id_data
        row = layout.row(align=True)
        row.alignment = 'LEFT'
        row.label(text=block.name, icon='OBJECT_DATA' if block.bl_rna.identifier == 'Object' else 'NONE')
        row.label(text="", icon='RIGHTARROW')
        row.label(text="Animation Data", icon='ANIM_DATA')
        layout.separator()
        col = layout.column(align=True)
        col.template_ID(adt, "action", new="action.new", unlink="nla.action_unlink")
        col.template_search(adt, "action_slot", adt, "action_suitable_slots", text="Slot")
        layout.row(align=True).prop(adt, "action_extrapolation", text="Extrapolation")
        layout.row(align=True).prop(adt, "action_blend_type", text="Blending")
        layout.row(align=True).prop(adt, "action_influence", text="Influence")


class NlaStripPanel(NlaPanel):
    bl_category = "Strip"

    @classmethod
    def poll(cls, context):
        return nla_context(context)[2] is not None


class NlaEvaluationPanel(NlaPanel):
    bl_category = "Strip"

    @classmethod
    def poll(cls, context):
        strip = nla_context(context)[2]
        return strip is not None and strip.type != 'SOUND'


class NLA_PT_stripname(NlaStripPanel, Panel):
    bl_label = "Active Strip Name"
    bl_options = {'HIDE_HEADER'}

    def draw(self, context):
        strip = nla_context(context)[2]
        row = self.layout.row()
        kind = strip.type
        if kind == 'CLIP':
            row.label(text="", icon='ANIM')
        elif kind == 'TRANSITION':
            row.label(text="", icon='ARROW_LEFTRIGHT')
        elif kind == 'META':
            row.label(text="", icon='SEQ_STRIP_META')
        elif kind == 'SOUND':
            row.label(text="", icon='SOUND')
        row.prop(strip, "name", text="", icon='NLA')
        row.emboss = 'NONE_OR_STATUS'
        row.prop(strip, "mute", text="")


class NLA_PT_properties(NlaStripPanel, Panel):
    bl_label = "Active Strip"

    def draw(self, context):
        strip = nla_context(context)[2]
        layout = self.layout
        layout.use_property_split = True
        layout.use_property_decorate = False
        col = layout.column(align=True)
        col.prop(strip, "frame_start_ui", text="Frame Start")
        col.prop(strip, "frame_end_ui", text="End")
        if strip.type == 'SOUND':
            return
        col = layout.column()
        col.prop(strip, "extrapolation")
        col.prop(strip, "blend_type")
        layout.separator()
        blend = layout.column(align=True)
        blend.active = not strip.use_auto_blend
        blend.prop(strip, "blend_in", text="Blend In")
        blend.prop(strip, "blend_out", text="Out")
        sub = blend.row(align=True)
        sub.active = not strip.use_animated_influence
        sub.prop(strip, "use_auto_blend")
        playback = layout.column(align=True, heading="Playback")
        sub = playback.row(align=True)
        sub.active = not (strip.use_animated_influence or strip.use_animated_time)
        sub.prop(strip, "use_reverse")
        playback.prop(strip, "use_animated_time_cyclic")


class NLA_PT_actionclip(NlaPanel, Panel):
    bl_category = "Strip"
    bl_label = "Action Clip"
    bl_options = {'DEFAULT_CLOSED'}

    @classmethod
    def poll(cls, context):
        strip = nla_context(context)[2]
        return strip is not None and strip.type == 'CLIP'

    def draw(self, context):
        strip = nla_context(context)[2]
        layout = self.layout
        layout.use_property_split = True
        layout.use_property_decorate = False
        col = layout.column(align=True)
        col.prop(strip, "action", icon='ACTION')
        if strip.action:
            col.context_pointer_set("animated_id", strip.id_data)
            col.context_pointer_set("nla_strip", strip)
            col.template_search(strip, "action_slot", strip, "action_suitable_slots",
                                unlink="anim.slot_unassign_from_nla_strip", text="Slot")
        extent = layout.column(align=True)
        extent.prop(strip, "action_frame_start", text="Frame Start")
        extent.prop(strip, "action_frame_end", text="End")
        row = layout.row(heading="Sync Length")
        row.prop(strip, "use_sync_length", text="")
        row.operator("nla.action_sync_length", text="Now", icon='FILE_REFRESH')
        usage = layout.column(align=True)
        usage.active = not strip.use_animated_time
        usage.prop(strip, "scale", text="Playback Scale")
        usage.prop(strip, "repeat")


class NLA_PT_evaluation(NlaEvaluationPanel, Panel):
    bl_label = "Animated Influence"
    bl_parent_id = "NLA_PT_properties"
    bl_options = {'DEFAULT_CLOSED'}

    def draw_header(self, context):
        self.layout.column(align=True).prop(nla_context(context)[2], "use_animated_influence", text="")

    def draw(self, context):
        strip = nla_context(context)[2]
        layout = self.layout
        layout.use_property_split = True
        layout.enabled = strip.use_animated_influence
        layout.prop(strip, "influence")


class NLA_PT_animated_strip_time(NlaEvaluationPanel, Panel):
    bl_label = "Animated Strip Time"
    bl_parent_id = "NLA_PT_properties"
    bl_options = {'DEFAULT_CLOSED'}

    def draw_header(self, context):
        self.layout.column(align=True).prop(nla_context(context)[2], "use_animated_time", text="")

    def draw(self, context):
        strip = nla_context(context)[2]
        layout = self.layout
        layout.use_property_split = True
        layout.enabled = strip.use_animated_time
        layout.prop(strip, "strip_time")


class NLA_PT_modifiers(NlaEvaluationPanel, Panel):
    bl_category = "Modifiers"
    bl_label = "Modifiers"
    bl_options = {'HIDE_HEADER'}

    def draw(self, context):
        strip = nla_context(context)[2]
        layout = self.layout
        row = layout.row()
        row.operator_menu_enum("nla.fmodifier_add", "type", text="Add Modifier")
        sub = row.row(align=True)
        sub.operator("nla.fmodifier_copy", text="", icon='COPYDOWN')
        sub.operator("nla.fmodifier_paste", text="", icon='PASTEDOWN')
        draw_modifiers(layout, strip, False)


classes = (
    NLA_PT_animdata,
    NLA_PT_stripname,
    NLA_PT_properties,
    NLA_PT_actionclip,
    NLA_PT_evaluation,
    NLA_PT_animated_strip_time,
    NLA_PT_modifiers,
)
