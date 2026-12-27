# SPDX-License-Identifier: GPL-3.0-or-later
# Port of editors/animation/fmodifier_ui.cc (Blender 5.3.1, GPL-2.0-or-later). Blender adds one
# instanced panel per modifier; each is drawn here as a layout panel in the same order. Its
# buttons that run C++ callbacks call Baku's `anim.baku_*` operators.


def draw_influence(layout, fmod):
    layout.separator()
    row = layout.row(align=True, heading="Influence")
    row.prop(fmod, "use_influence", text="")
    sub = row.row(align=True)
    sub.active = fmod.use_influence
    sub.prop(fmod, "influence", text="")


def draw_generator(layout, fmod):
    layout.prop(fmod, "mode", text="")
    layout.use_property_split = True
    layout.use_property_decorate = False
    layout.prop(fmod, "use_additive")
    layout.prop(fmod, "poly_order", text="Order")
    col = layout.column(align=True)
    size = len(fmod.coefficients)
    if fmod.mode == 'POLYNOMIAL':
        label = "Constant"
        for i in range(size):
            col.prop(fmod, "coefficients", index=i, text=label)
            label = "x^%d" % (i + 1)
    else:
        split = col.split(factor=0.4)
        split.column()
        title_col = split.column()
        title_row = title_col.row(align=True)
        title_row.label(text="A")
        title_row.label(text="B")
        first_row = col.row(align=True)
        first_row.prop(fmod, "coefficients", index=0, text="y = (Ax + B)")
        first_row.prop(fmod, "coefficients", index=1, text="")
        for i in range(2, size - 1, 2):
            row = col.row(align=True)
            row.prop(fmod, "coefficients", index=i, text="\u00d7 (Ax + B)")
            row.prop(fmod, "coefficients", index=i + 1, text="")
    draw_influence(layout, fmod)


def draw_function_generator(layout, fmod):
    layout.prop(fmod, "function_type", text="")
    layout.use_property_split = True
    layout.use_property_decorate = False
    col = layout.column()
    col.prop(fmod, "use_additive")
    col = layout.column()
    col.prop(fmod, "amplitude")
    col.prop(fmod, "phase_multiplier")
    col.prop(fmod, "phase_offset")
    col.prop(fmod, "value_offset")
    draw_influence(layout, fmod)


def draw_cycles(layout, fmod, first):
    layout.use_property_split = True
    layout.use_property_decorate = False
    if not first:
        layout.label(text="Modifier must be first in the stack.", icon='STATUS_ERROR')
    col = layout.column()
    col.prop(fmod, "mode_before")
    col.prop(fmod, "cycles_before", text="Count")
    col = layout.column()
    col.prop(fmod, "mode_after")
    col.prop(fmod, "cycles_after", text="Count")
    draw_influence(layout, fmod)


def draw_noise(layout, fmod):
    layout.use_property_split = True
    layout.use_property_decorate = False
    layout.prop(fmod, "blend_type")
    col = layout.column()
    col.prop(fmod, "scale")
    col.prop(fmod, "strength")
    col.prop(fmod, "offset")
    col.prop(fmod, "phase")
    col.prop(fmod, "depth")
    col.prop(fmod, "use_legacy_noise")
    if not fmod.use_legacy_noise:
        col.prop(fmod, "lacunarity")
        col.prop(fmod, "roughness")
    draw_influence(layout, fmod)


def draw_envelope(layout, fmod):
    layout.use_property_split = True
    layout.use_property_decorate = False
    col = layout.column(align=True)
    col.prop(fmod, "reference_value", text="Reference")
    col.prop(fmod, "default_min", text="Min")
    col.prop(fmod, "default_max", text="Max")
    row = layout.row()
    row.operator("anim.baku_envelope_point_add", text="Add Control Point")
    col = layout.column()
    col.use_property_split = False
    for i, point in enumerate(fmod.control_points):
        row = col.row(align=True)
        row.prop(point, "frame")
        row.prop(point, "min", text="Min")
        row.prop(point, "max", text="Max")
        row.operator("anim.baku_envelope_point_remove", text="", icon='X').index = i
    draw_influence(layout, fmod)


def draw_limits(layout, fmod):
    layout.use_property_split = True
    layout.use_property_decorate = False
    for side, heading in (("min", "Minimum X"), ("max", "Maximum X")):
        col = layout.column()
        for axis, label in (("x", heading), ("y", "Y")):
            row = col.row(align=True, heading=label)
            row.prop(fmod, "use_%s_%s" % (side, axis), text="")
            sub = row.column(align=True)
            sub.active = getattr(fmod, "use_%s_%s" % (side, axis))
            sub.prop(fmod, "%s_%s" % (side, axis), text="")
    draw_influence(layout, fmod)


def draw_stepped(layout, fmod):
    layout.use_property_split = True
    layout.use_property_decorate = False
    col = layout.column()
    col.prop(fmod, "frame_step")
    col.prop(fmod, "frame_offset")
    for key, heading in (("start", "Start Frame"), ("end", "End Frame")):
        row = layout.row(align=True, heading=heading)
        row.prop(fmod, "use_frame_%s" % key, text="")
        sub = row.column(align=True)
        sub.active = getattr(fmod, "use_frame_%s" % key)
        sub.prop(fmod, "frame_%s" % key, text="")
    draw_influence(layout, fmod)


def draw_smooth(layout, fmod, first):
    layout.use_property_split = True
    layout.use_property_decorate = False
    if not first:
        layout.label_multiline(text="Modifier must be first in the stack.", icon='STATUS_ERROR')
    col = layout.column()
    col.prop(fmod, "sigma")
    col.prop(fmod, "filter_width")
    draw_influence(layout, fmod)


def draw_frame_range(layout, fmod):
    layout.use_property_split = True
    layout.use_property_decorate = False
    layout.active = fmod.use_restricted_range
    col = layout.column(align=True)
    col.prop(fmod, "frame_start", text="Start")
    col.prop(fmod, "frame_end", text="End")
    col = layout.column(align=True)
    col.prop(fmod, "blend_in", text="Blend In")
    col.prop(fmod, "blend_out", text="Out")


def draw_modifiers(layout, owner, graph):
    layout.context_pointer_set("fmodifier_owner", owner)
    for index, fmod in enumerate(owner.modifiers):
        header, body = layout.panel_prop(fmod, "show_expanded")
        header.context_pointer_set("fmodifier", fmod)
        sub = header.row(align=True)
        sub.prop(fmod, "active", icon_only=True, text="")
        if not fmod.is_valid:
            sub.alert = True
        sub.prop(fmod, "name", text="")
        sub = header.row(align=True)
        sub.alignment = 'RIGHT'
        sub.emboss = 'NONE'
        sub.prop(fmod, "mute", icon_only=True, text="")
        sub.operator("anim.baku_fmodifier_remove", text="", icon='X')
        header.separator()
        if body is None:
            continue
        body.context_pointer_set("fmodifier", fmod)
        kind = fmod.type
        if kind == 'GENERATOR':
            draw_generator(body, fmod)
        elif kind == 'FNGENERATOR':
            draw_function_generator(body, fmod)
        elif kind == 'CYCLES':
            if graph:
                draw_cycles(body, fmod, index == 0)
        elif kind == 'NOISE':
            draw_noise(body, fmod)
        elif kind == 'ENVELOPE':
            draw_envelope(body, fmod)
        elif kind == 'LIMITS':
            draw_limits(body, fmod)
        elif kind == 'STEPPED':
            draw_stepped(body, fmod)
        elif kind == 'SMOOTH':
            draw_smooth(body, fmod, index == 0)
        range_header, range_body = body.panel("fmodifier_frame_range_%d" % index, default_closed=True)
        range_header.prop(fmod, "use_restricted_range")
        if range_body is not None:
            draw_frame_range(range_body, fmod)
