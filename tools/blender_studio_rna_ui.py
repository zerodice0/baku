#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Record what Blender's interface reads from RNA for every property and operator.

Studio's layout records name only owner and property; the daemon resolves label, type,
range, unit and enum items from this table. Run inside Blender 5.3.1:

    blender --background --factory-startup --python tools/blender_studio_rna_ui.py -- \\
        crates/ba-commands/src/native_script_ops/ui/rna_ui.json
"""
import json
import sys

import bpy

UI_BASES = (bpy.types.Panel, bpy.types.Menu, bpy.types.Header, bpy.types.UIList,
            bpy.types.Operator, bpy.types.AssetShelf)
FLOAT_LIMIT = 3.4e38


def number(value):
    if isinstance(value, float):
        if value >= FLOAT_LIMIT:
            return FLOAT_LIMIT
        if value <= -FLOAT_LIMIT:
            return -FLOAT_LIMIT
        return float(f'{value:.7g}')
    return value


def enum_items(prop):
    try:
        items = prop.enum_items_static_ui if hasattr(prop, 'enum_items_static_ui') else prop.enum_items_static
    except (AttributeError, TypeError):
        items = prop.enum_items
    out = []
    for item in items:
        row = [item.identifier, item.name, item.description, '' if item.icon == 'NONE' else item.icon, item.value]
        while len(row) > 2 and row[-1] in ('', 0):
            row.pop()
        out.append(row)
    return out


def property_record(prop):
    out = {'id': prop.identifier, 'name': prop.name, 'type': prop.type}
    if prop.description:
        out['desc'] = prop.description
    if prop.subtype != 'NONE':
        out['subtype'] = prop.subtype
    if getattr(prop, 'unit', 'NONE') != 'NONE':
        out['unit'] = prop.unit
    if prop.is_readonly:
        out['ro'] = True
    if not prop.is_animatable:
        out['noanim'] = True
    if prop.is_hidden:
        out['hidden'] = True
    if prop.type in {'INT', 'FLOAT'}:
        out['range'] = [number(prop.hard_min), number(prop.hard_max), number(prop.soft_min),
                        number(prop.soft_max), number(prop.step)]
        if prop.type == 'FLOAT':
            out['precision'] = prop.precision
    if prop.type in {'BOOLEAN', 'INT', 'FLOAT'} and prop.array_length:
        out['length'] = prop.array_length
    if prop.type == 'ENUM':
        out['items'] = enum_items(prop)
        if prop.is_enum_flag:
            out['flag'] = True
    if prop.type in {'POINTER', 'COLLECTION'} and prop.fixed_type is not None:
        out['of'] = prop.fixed_type.identifier
    return out


def struct_record(rna, inherited):
    record = {'name': rna.name, 'properties': [
        property_record(prop) for prop in rna.properties
        if prop.identifier != 'rna_type' and prop.identifier not in inherited]}
    if rna.description:
        record['desc'] = rna.description
    if rna.base is not None:
        record['base'] = rna.base.identifier
    return record


def types():
    out = {}
    for name in dir(bpy.types):
        cls = getattr(bpy.types, name)
        rna = getattr(cls, 'bl_rna', None)
        if rna is None or rna.identifier != name:
            continue
        if isinstance(cls, type) and issubclass(cls, UI_BASES) and cls not in UI_BASES:
            continue
        inherited = set() if rna.base is None else {p.identifier for p in rna.base.properties}
        out[name] = struct_record(rna, inherited)
    return out


def operators():
    out = {}
    for module_name in dir(bpy.ops):
        module = getattr(bpy.ops, module_name)
        for function_name in dir(module):
            idname = f'{module_name}.{function_name}'
            try:
                rna = getattr(module, function_name).get_rna_type()
            except KeyError:
                continue
            record = struct_record(rna, set())
            record.pop('base', None)
            out[idname] = record
    return out


def main():
    target = sys.argv[sys.argv.index('--') + 1]
    data = {'types': types(), 'operators': operators()}
    with open(target, 'w', encoding='utf-8') as file:
        json.dump(data, file, ensure_ascii=False, separators=(',', ':'))
        file.write('\n')
    print(f"{len(data['types'])} types, {len(data['operators'])} operators")


main()
