"""With Blender 5.3: blender -b --factory-startup --python-exit-code 1 -P generate_apidata.py

Emit apidata_rna.bin next to this script. Each struct has its own deflate block, with a
shared preset dictionary and a sorted index that can be searched without loading it.
A struct lists what it adds to or changes in its base. Registered Python operator
classes and their operator argument structs can have the same RNA identifier.
"""
from collections import Counter
import json, math, pathlib, struct, zlib

import bpy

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

def function_data(func):
    return dict(identifier=func.identifier, description=func.description,
                parameters={p.identifier: property_data(p) for p in func.parameters})


rows = {}
def add(key, rna):
    inherited = {p.identifier: property_data(p) for p in rna.base.properties} if rna.base else {}
    base_functions = {f.identifier: function_data(f) for f in rna.base.functions} if rna.base else {}
    own = {}
    for p in rna.properties:
        data = property_data(p)
        if inherited.get(p.identifier) != data:
            own[p.identifier] = data
    functions = {}
    for func in rna.functions:
        data = function_data(func)
        if base_functions.get(func.identifier) != data:
            functions[func.identifier] = data
    rows[key] = dict(
        identifier=rna.identifier, name=rna.name, description=rna.description,
        translation_context=rna.translation_context,
        base=rna.base.identifier if rna.base else None,
        name_property=rna.name_property.identifier if rna.name_property else None,
        properties=own, functions=functions)

# Read operator property structs first. Their identifiers are also used by keymaps.
operators = {}
for module in dir(bpy.ops):
    for function in dir(getattr(bpy.ops, module)):
        rna = getattr(getattr(bpy.ops, module), function).get_rna_type()
        operators[rna.identifier] = rna

pending = list(operators.items())
discovered = set()
for name in dir(bpy.types):
    rna = getattr(getattr(bpy.types, name), 'bl_rna', None)
    if rna is None:
        continue
    key = "$" + name if name in operators and rna != operators[name] else name
    pending.append((key, rna))
    discovered.add(key)
# The built-in keying sets are Python classes, so their structs are not in `bpy.types`.
for cls in bpy.types.KeyingSetInfo.__subclasses__():
    pending.append((cls.bl_rna.identifier, cls.bl_rna))

# Seed all public types before following pointers, which may refer to separately
# allocated RNA structs with the same identifier.
def append_references(rna):
    if rna.base is not None:
        pending.append((rna.base.identifier, rna.base))
    for p in rna.properties:
        if p.type in {'POINTER', 'COLLECTION'}:
            for target in (p.fixed_type, getattr(p, 'srna', None)):
                if target is not None:
                    pending.append((target.identifier, target))

initial, pending = pending, []
for key, rna in initial:
    if key not in rows:
        add(key, rna)
        append_references(rna)
while pending:
    key, rna = pending.pop()
    if key not in rows:
        add(key, rna)
        append_references(rna)


def encode(data):
    return json.dumps(data, separators=(',', ':'), ensure_ascii=False, allow_nan=False).encode()


# The most frequent property shapes occupy the end of the deflate window.
common = Counter(encode(prop) for row in rows.values()
                 for prop in row['properties'].values())
dictionary = b'\n'.join(prop for prop, _ in reversed(common.most_common(256)))[-32768:]
index, names, blocks = bytearray(), bytearray(), bytearray()
ordinals = {name: i for i, name in enumerate(sorted(rows), 1)}
for name in ordinals:
    row = rows[name]
    raw = encode(row)
    encoder = zlib.compressobj(9, wbits=-15, zdict=dictionary)
    base = ordinals[row['base']] if row['base'] else 0
    index += struct.pack('<IIII', len(names) | ((name in discovered) << 31), len(blocks), len(raw), base)
    names += name.encode() + b'\0'
    blocks += encoder.compress(raw) + encoder.flush()
index += struct.pack('<IIII', len(names), len(blocks), 0, 0)
output = pathlib.Path(__file__).with_name('apidata_rna.bin')
output.write_bytes(struct.pack('<III', len(rows), len(names), len(dictionary))
                   + index + names + dictionary + blocks)
print(f'{len(rows)} structs ({len(discovered)} public), {output.stat().st_size} bytes')
