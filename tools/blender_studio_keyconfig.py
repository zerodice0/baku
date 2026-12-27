#!/usr/bin/env python3
"""Build the postcard keymap tables from Blender's GPL-2.0-or-later keyconfig scripts.

    python3 tools/blender_studio_keyconfig.py path/to/blender/scripts crates/ba-commands/src/native_script_ops/ops/files_presets/keyconfig_variants.bin.gz

Only the preferences influencing a keymap are varied. The runtime selects a row
from each map's table and Blender-specific mouse/keyboard rules stay in Blender's
source rather than being rewritten as patches to individual key bindings.
"""

import ast
import gzip
import itertools
import runpy
import struct
import sys
from pathlib import Path
from types import ModuleType, SimpleNamespace


def varint(n):
    data = bytearray()
    while n >= 128:
        data.append((n & 127) | 128)
        n >>= 7
    data.append(n)
    return bytes(data)


def text(s):
    data = s.encode()
    return varint(len(data)) + data


def value(v):
    if v is None:
        return b'\x00'
    if isinstance(v, bool):
        return b'\x01' + bytes([v])
    if isinstance(v, int):
        return b'\x02' + varint((v << 1) ^ (v >> 63))
    if isinstance(v, float):
        return b'\x03' + struct.pack('<d', v)
    if isinstance(v, str):
        return b'\x04' + text(v)
    if isinstance(v, (set, frozenset)):
        v = sorted(v)
    if isinstance(v, (list, tuple)):
        return b'\x05' + varint(len(v)) + b''.join(map(value, v))
    if isinstance(v, dict):
        return b'\x06' + props(v)
    raise TypeError(type(v))


def props(v):
    return varint(len(v)) + b''.join(text(k) + value(v[k]) for k in sorted(v))


def node(kind, attributes, children=()):
    return text(kind) + props(attributes) + varint(len(children)) + b''.join(children)


def schemas(path):
    cls = next(n for n in ast.parse(path.read_text()).body if isinstance(n, ast.ClassDef) and n.name == 'Prefs')
    out = {}
    for n in cls.body:
        if not isinstance(n, ast.AnnAssign):
            continue
        call = n.annotation
        args = {kw.arg: ast.literal_eval(kw.value) for kw in call.keywords if kw.arg not in {'update', 'translation_context'}}
        key = n.target.id
        rec = {'identifier': key, 'name': args['name'], 'description': args.get('description', ''), 'is_animatable': False}
        if call.func.id == 'EnumProperty':
            items = args['items']
            rec.update(type='ENUM', default=args.get('default', items[0][0]), items=[
                (item[0], item[1], item[2], item[3] if len(item) == 4 else index)
                for index, item in enumerate(items)
            ])
        elif call.func.id == 'BoolProperty':
            rec.update(type='BOOLEAN', default=args['default'])
        else:
            raise ValueError(call.func.id)
        out[key] = rec
    return out


def dependencies(path, domains):
    tree = ast.parse(path.read_text())
    params = next(n for n in tree.body if isinstance(n, ast.ClassDef) and n.name == 'Params')
    init = next(n for n in params.body if isinstance(n, ast.FunctionDef) and n.name == '__init__')
    attrs = {}

    def sources(expr):
        if expr is None:
            return set()
        return {n.id for n in ast.walk(expr) if isinstance(n, ast.Name) and n.id in domains} | {
            '@' + n.attr for n in ast.walk(expr) if isinstance(n, ast.Attribute) and isinstance(n.value, ast.Name) and n.value.id == 'self'
        }

    def assigned(body, control):
        for n in body:
            if isinstance(n, ast.If):
                assigned(n.body + n.orelse, control | sources(n.test))
            elif isinstance(n, ast.Assign):
                for field in n.targets:
                    assert isinstance(field, ast.Attribute) and field.value.id == 'self', ast.unparse(n)
                    attrs.setdefault(field.attr, set()).update(control | sources(n.value))
            else:
                assert isinstance(n, (ast.Expr, ast.Assert)), ast.unparse(n)

    assigned(init.body, set())
    while any(s.startswith('@') for fields in attrs.values() for s in fields):
        for key, fields in attrs.items():
            attrs[key] = {d for s in fields for d in (attrs[s[1:]] if s.startswith('@') else (s,))}
    funcs = {n.name: n for n in tree.body if isinstance(n, ast.FunctionDef)}
    memo = {}

    def fields(name):
        if name not in memo:
            nodes = list(ast.walk(funcs[name]))
            memo[name] = {key for n in nodes if isinstance(n, ast.Attribute) for key in attrs.get(n.attr, ())}
            for n in nodes:
                if isinstance(n, ast.Name) and n.id in funcs and n.id != name:
                    memo[name].update(fields(n.id))
        return memo[name]

    return fields


def generate(scripts):
    preset = scripts / 'presets/keyconfig'
    source = preset / 'keymap_data/blender_default.py'
    blender = runpy.run_path(str(source))
    industry = runpy.run_path(str(preset / 'keymap_data/industry_compatible_data.py'))
    platform = runpy.run_path(str(scripts / 'modules/bl_keymap_utils/platform_helpers.py'))
    mac = platform['keyconfig_data_oskey_from_ctrl_for_macos']
    # The file loader in Industry Compatible only loads its adjacent Blender keymap module.
    bpy = ModuleType('bpy'); utils = ModuleType('bpy.utils')
    utils.execfile = lambda path: SimpleNamespace(**runpy.run_path(path))
    sys.modules['bpy'] = bpy; sys.modules['bpy.utils'] = utils

    choices = {
        'select_mouse': ('LEFT', 'RIGHT'), 'spacebar_action': ('PLAY', 'TOOL', 'SEARCH'),
        'use_gizmo_drag': (True, False), 'use_fallback_tool_select_handled': (False, True),
        'use_alt_navigation': (True, False), 'v3d_tilde_action': ('VIEW', 'GIZMO'),
        'v3d_alt_mmb_drag_action': ('RELATIVE', 'ABSOLUTE'),
    }
    for key in ('use_key_activate_tools', 'use_region_toggle_pie', 'use_select_all_toggle', 'use_mouse_emulate_3_button',
                'use_v3d_tab_menu', 'use_v3d_shade_ex_pie', 'use_v3d_mmb_pan', 'use_alt_tool_or_cursor',
                'use_alt_click_leader', 'use_pie_click_drag', 'use_file_single_click'):
        choices[key] = (False, True)
    dimensions = tuple(choices)
    defaults = {k: domain[0] for k, domain in choices.items()}
    deps = dependencies(source, choices)

    def params(**settings):
        values = defaults | settings
        if values['use_mouse_emulate_3_button']:
            values['use_alt_tool_or_cursor'] = False
        return blender['Params'](use_fallback_tool=True, **values)

    # Keep the official order, including repeated invocations with different fallback modes.
    official = blender['generate_keymaps']
    g = official.__globals__
    captured = {}

    def record(fn):
        def capture(p, *args, **kwargs):
            row = fn(p, *args, **kwargs)
            captured[id(row)] = (row, fn, args, kwargs)
            return row
        return capture

    replaced = {k: f for k, f in g.items() if k.startswith('km_') and callable(f)}
    g.update({k: record(f) for k, f in replaced.items()})
    original = official(params())
    g.update(replaced)
    calls = [captured[id(row)][1:] for row in original]
    bank = {}

    def index(row):
        data = node('map', {'row': row})
        return bank.setdefault(data, len(bank))

    routes = []
    for (fn, args, kwargs), baseline in zip(calls, original):
        keys = [k for k in dimensions if k in deps(fn.__name__)]
        table = []
        for combo in itertools.product(*(choices[k] for k in keys)):
            row = fn(params(**dict(zip(keys, combo))), *args, **kwargs)
            if row == baseline:
                table.append((-1, -1))
            else:
                table.append((index(row), index(mac([row])[0])))
        # macOS also needs stock groups that differ from the non-Mac factory bindings.
        mac_base = mac([baseline])[0]
        mac_row = index(mac_base) if mac_base != baseline else -1
        table = [(other, mac_row if apple == -1 else apple) for other, apple in table]
        if any(a >= 0 or b >= 0 for a, b in table):
            routes.append(node('group', {'keys': keys, 'table': [x for pair in table for x in pair]}))

    # Verify mixed settings against the unrestricted Blender generator for both platforms.
    import random
    rng = random.Random(0)
    for _ in range(48):
        settings = {k: rng.choice(domain) for k, domain in choices.items()}
        if settings['use_mouse_emulate_3_button']:
            settings['use_alt_tool_or_cursor'] = False
        data = official(params(**settings))
        simulated = []
        for (fn, args, kwargs), row in zip(calls, data):
            keys = deps(fn.__name__)
            actual = fn(params(**{k: v for k, v in settings.items() if k in keys}), *args, **kwargs)
            assert actual == row, (fn.__name__, settings, keys)
            simulated.append(actual)
        assert mac(simulated) == mac(data)

    fixed = {}

    def add_preset(key, rows):
        fixed[key] = [index(row) for row in rows]
        fixed[key + '_mac'] = [index(row) for row in mac(rows)]

    add_preset('blender', original)
    for emulate in (False, True):
        add_preset(f'industry_{int(emulate)}', industry['generate_keymaps'](
            industry['Params'](use_mouse_emulate_3_button=emulate)))
        for select_mouse in ('LEFT', 'RIGHT'):
            add_preset(f'legacy_{select_mouse}_{int(emulate)}', official(blender['Params'](
                select_mouse=select_mouse, use_mouse_emulate_3_button=emulate,
                spacebar_action='SEARCH', use_select_all_toggle=True, use_gizmo_drag=False, legacy=True)))

    route_count = len(routes)
    fields = {'schema': schemas(preset / 'Blender.py'), 'legacy_schema': schemas(preset / 'Blender_27x.py'),
              'domains': choices, 'routes': route_count, **fixed}
    print(f'{route_count} decision tables, {len(bank)} distinct native keymaps')
    return b'\x01' + node('keyconfig', fields, (*routes, *bank))


if __name__ == '__main__':
    dst = Path(sys.argv[2])
    dst.write_bytes(gzip.compress(generate(Path(sys.argv[1])), mtime=0))
