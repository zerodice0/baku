"""With Blender 5.3: blender -b --factory-startup --python-exit-code 1 -P generate_apidata.py

Emit apidata_rna.bin next to this script: every RNA struct the factory session registers
(operator property structs included), as
its own zlib block behind a `name -> [offset, length]` index, so a session inflates only the
types a program reads. A struct lists what it adds to or changes in its base.
"""
import json, math, pathlib, struct, zlib

import bpy

UI = (bpy.types.Operator, bpy.types.Panel, bpy.types.Menu, bpy.types.Header, bpy.types.UIList,
      bpy.types.Macro)

def property_data(prop):
    kind = prop.type
    data = dict(identifier=prop.identifier, name=prop.name, description=prop.description, type=kind,
                subtype=prop.subtype, is_readonly=prop.is_readonly, is_hidden=prop.is_hidden,
                is_animatable=prop.is_animatable, is_required=prop.is_required,
                is_never_none=prop.is_never_none, is_output=prop.is_output,
                is_runtime=prop.is_runtime, is_skip_save=prop.is_skip_save,
                is_library_editable=prop.is_library_editable, unit=prop.unit,
                is_argument_optional=prop.is_argument_optional)
    if prop.translation_context != bpy.app.translations.contexts.default:
        data['translation_context'] = prop.translation_context
    if kind in {'POINTER', 'COLLECTION'}:
        if prop.fixed_type is not None:
            data['fixed_type'] = prop.fixed_type.identifier
        srna = getattr(prop, 'srna', None)
        if srna is not None:
            data['srna'] = srna.identifier
    if kind in {'INT', 'FLOAT', 'BOOLEAN'}:
        data['array_length'] = prop.array_length
        data['array_dimensions'] = list(prop.array_dimensions)
        data['default'] = prop.default
        if prop.is_array:
            data['default_array'] = list(prop.default_array)
    if kind in {'INT', 'FLOAT'}:
        for key in ('hard_min', 'hard_max', 'soft_min', 'soft_max', 'step'):
            value = getattr(prop, key)
            if math.isfinite(value):
                data[key] = value
    if kind == 'FLOAT':
        data['precision'] = prop.precision
    if kind == 'STRING':
        data['default'] = prop.default
        data['length_max'] = prop.length_max
    if kind == 'ENUM':
        items = prop.enum_items_static
        data['is_enum_flag'] = prop.is_enum_flag
        data['default'] = sorted(prop.default_flag) if prop.is_enum_flag else prop.default
        data['enum_items'] = {
            item.identifier: dict(identifier=item.identifier, name=item.name,
                                  description=item.description, value=item.value, icon=item.icon)
            for item in items if item.identifier}
    for k, v in list(data.items()):
        if isinstance(v, float) and not math.isfinite(v):
            del data[k]
    return data

rows = {}
def add(rna):
    inherited = {p.identifier: property_data(p) for p in rna.base.properties} if rna.base else {}
    base_functions = {f.identifier for f in rna.base.functions} if rna.base else set()
    own = {}
    for p in rna.properties:
        data = property_data(p)
        if inherited.get(p.identifier) != data:
            own[p.identifier] = data
    rows[rna.identifier] = dict(
        identifier=rna.identifier, name=rna.name, description=rna.description,
        translation_context=rna.translation_context,
        base=rna.base.identifier if rna.base else None,
        name_property=rna.name_property.identifier if rna.name_property else None, properties=own,
        functions={f.identifier: dict(identifier=f.identifier, description=f.description, parameters={
            p.identifier: property_data(p) for p in f.parameters})
            for f in rna.functions if f.identifier not in base_functions})

pending = []
for name in dir(bpy.types):
    typ = getattr(bpy.types, name)
    rna = getattr(typ, 'bl_rna', None)
    if rna is None or (isinstance(typ, type) and issubclass(typ, UI) and typ not in UI):
        continue
    pending.append(rna)
# Operator property structs, as keymap items and exporter settings show them.
for module in dir(bpy.ops):
    for function in dir(getattr(bpy.ops, module)):
        pending.append(getattr(getattr(bpy.ops, module), function).get_rna_type())
# The built-in keying sets are Python classes, so their structs are not in `bpy.types`.
for cls in bpy.types.KeyingSetInfo.__subclasses__():
    pending.append(cls.bl_rna)
while pending:
    rna = pending.pop()
    if rna.identifier in rows:
        continue
    add(rna)
    if rna.base is not None:
        pending.append(rna.base)
    for p in rna.properties:
        if p.type in {'POINTER', 'COLLECTION'}:
            if p.fixed_type is not None:
                pending.append(p.fixed_type)
            if getattr(p, 'srna', None) is not None:
                pending.append(p.srna)

index, blocks, offset = {}, [], 0
for name, row in sorted(rows.items()):
    block = zlib.compress(json.dumps(row, separators=(',', ':'), allow_nan=False).encode(), 9)
    index[name] = (offset, len(block))
    blocks.append(block)
    offset += len(block)
header = json.dumps(index, separators=(',', ':')).encode()
output = pathlib.Path(__file__).with_name('apidata_rna.bin')
output.write_bytes(struct.pack('<I', len(header)) + header + b''.join(blocks))
print(f'{len(rows)} structs, {output.stat().st_size} bytes')
