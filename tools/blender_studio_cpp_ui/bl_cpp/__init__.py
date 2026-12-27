# SPDX-License-Identifier: GPL-3.0-or-later
# Ports of the panels and menus Blender draws from C++ (Blender 5.3.1, GPL-2.0-or-later).
#
# Blender has no Python classes for them, so these are the same draw code written against
# `bpy`: tools/blender_studio_ui.py translates them into the interface runtime next to
# `bl_ui`, and the Blender interface recorder draws them to compare the two.

_modules = [
    "view3d",
    "buttons",
    "node",
    "nla",
    "graph",
    "spreadsheet",
    "userpref",
    "file",
    "menus",
]
