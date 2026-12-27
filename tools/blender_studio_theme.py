#!/usr/bin/env python3
"""Generates the theme RNA-to-SDNA table from Blender's `rna_userdef.cc`.

python3 tools/blender_studio_theme.py --source <blender checkout> --rna <rna_ui.json> --output <theme_fields.tsv>

One line per property: struct, property, kind, SDNA field, argument.
Kinds: `group` (argument: the struct it leads to; an empty field stays on the same record),
`list` (same, one entry per array element), `color` (argument: components), `float`, `int`,
`bool` (argument: mask, `!` first when the stored bit means off), `enum`
(argument: `NAME=value` pairs), `string`.
A `list` argument is `struct:length`.
"""
import argparse
import json
import re
from pathlib import Path

# `rna_def_userdef_dothemes` calls every theme definition in order.
ROOT = 'rna_def_userdef_dothemes'


def functions(source):
    """Every theme definition function: name -> (parameter names, body)."""
    out = {}
    for match in re.finditer(r'^static void (rna_def_userdef_(?:theme\w*|dothemes))\(([^)]*)\)\s*\{\n(.*?)^\}',
                             source, re.M | re.S):
        name, params, body = match.groups()
        out[name] = ([p.split()[-1].lstrip('*') for p in params.split(',')], body)
    return out


def statements(body):
    """The body as statements and block braces, comments removed."""
    body = re.sub(r'/\*.*?\*/', '', body, flags=re.S)
    body = re.sub(r'//[^\n]*', '', body)
    body = re.sub(r'^#\s*if 0\b.*?^#\s*endif', '', body, flags=re.M | re.S)
    body = re.sub(r'^#[^\n]*', '', body, flags=re.M)
    # Initializer lists are declarations the walk does not need.
    body = re.sub(r'=\s*\{.*?\};', '= {};', body, flags=re.S)
    body = body.replace('= {};', ';')
    depth = 0
    current = ''
    quoted = False
    for i, c in enumerate(body):
        if c == '"' and body[i - 1] != '\\':
            quoted = not quoted
        if not quoted:
            depth += c == '('
            depth -= c == ')'
            if depth == 0 and c in ';{}':
                text = current.strip()
                if text:
                    yield text
                if c != ';':
                    yield c
                current = ''
                continue
        current += c


def arguments(call):
    """The arguments of a call statement, split at the top level."""
    inner = call[call.index('(') + 1:call.rindex(')')]
    out, depth, current, quoted = [], 0, '', False
    for i, c in enumerate(inner):
        if c == '"' and inner[i - 1] != '\\':
            quoted = not quoted
        if not quoted:
            depth += c in '({'
            depth -= c in ')}'
            if c == ',' and depth == 0:
                out.append(current.strip())
                current = ''
                continue
        current += c
    out.append(current.strip())
    return out


def string(token):
    return ''.join(re.findall(r'"((?:[^"\\]|\\.)*)"', token))


class Builder:
    def __init__(self, source):
        self.functions = functions(source)
        self.masks = self.enum_values(source)
        self.items = {}
        for name, block in re.findall(r'EnumPropertyItem (\w+)\[\] = \{(.*?)\n\s*\};', source, re.S):
            self.items[name] = [(string(ident), int(value)) for value, ident in
                                re.findall(r'\{(\d+),\s*("[^"]*")', block)]
        # struct -> ordered properties
        self.structs = {}
        self.current = None

    def enum_values(self, source):
        return {}

    def run(self, name, bound):
        params, body = self.functions[name]
        skip = 0
        prop = None
        pending_if = None
        for statement in statements(body):
            if skip:
                skip += (statement == '{') - (statement == '}')
                continue
            if statement in '{}':
                if statement == '{' and pending_if is False:
                    skip = 1
                pending_if = None
                continue
            if match := re.match(r'if \((!?)(\w+)\)$', statement):
                value = bound.get(match[2], False)
                pending_if = value != bool(match[1])
                continue
            if match := re.match(r'(rna_def_userdef_theme\w*)\(', statement):
                callee = match[1]
                if callee not in self.functions:
                    raise SystemExit(f'{name}: unknown definition function {callee}')
                names = self.functions[callee][0]
                passed = {p: a == 'true' or bound.get(a, False) for p, a in zip(names, arguments(statement))
                          if a != 'srna'}
                self.run(callee, passed)
                prop = None
                continue
            if statement.startswith('srna = RNA_def_struct(') or statement.startswith('srna = RNA_def_struct ('):
                self.current = string(arguments(statement)[1])
                self.structs.setdefault(self.current, {})
                prop = None
                continue
            if statement.startswith('prop = RNA_def_property(') or re.match(r'prop = RNA_def_\w+\(srna', statement):
                args = arguments(statement)
                ident = string(args[1])
                kind = args[2] if statement.startswith('prop = RNA_def_property(') else ''
                prop = {'id': ident, 'type': kind, 'field': ident, 'count': 0, 'struct': '', 'mask': 1,
                        'negated': False, 'items': '', 'getter': ''}
                self.structs[self.current][ident] = prop
                continue
            if prop is None or not statement.startswith('RNA_def_property'):
                continue
            function = statement[:statement.index('(')].strip()
            args = arguments(statement)
            if function == 'RNA_def_property_array':
                prop['count'] = int(args[1])
            elif function == 'RNA_def_property_struct_type':
                prop['struct'] = string(args[1])
            elif function in ('RNA_def_property_pointer_funcs', 'RNA_def_property_collection_funcs'):
                # A getter returning the record itself.
                prop['field'] = ''
            elif function == 'RNA_def_property_float_funcs':
                prop['getter'] = string(args[1])
            elif function == 'RNA_def_property_enum_items':
                prop['items'] = args[1]
            elif function.endswith('_sdna'):
                prop['field'] = string(args[2])
                if 'boolean' in function:
                    prop['negated'] = 'negative' in function
                    if len(args) > 3:
                        prop['mask'] = args[3]

    def mask(self, token, dna_headers):
        if isinstance(token, int):
            return token
        total = 0
        for part in token.split('|'):
            part = part.strip().strip('()')
            if re.fullmatch(r'\d+', part):
                total |= int(part)
                continue
            match = re.search(rf'\b{part}\s*=\s*\(?\s*(\d+)\s*(?:<<\s*(\d+))?\s*\)?\s*,', dna_headers)
            if not match:
                raise SystemExit(f'unresolved mask {part}')
            total |= int(match[1]) << int(match[2] or 0)
        return total

    def lines(self, dna_headers):
        for struct, properties in self.structs.items():
            for prop in properties.values():
                ident, kind, field = prop['id'], prop['type'], prop['field']
                if kind == 'PROP_POINTER':
                    yield struct, ident, 'group', field, prop['struct']
                elif kind == 'PROP_COLLECTION':
                    length = re.search(rf'\b{field}\[(\w+)\];', dna_headers)[1]
                    yield struct, ident, 'list', field, f'{prop["struct"]}:{self.mask(length, dna_headers)}'
                elif kind == 'PROP_BOOLEAN':
                    mask = self.mask(prop['mask'], dna_headers)
                    yield struct, ident, 'bool', field, f'{"!" if prop["negated"] else ""}{mask}'
                elif kind == 'PROP_FLOAT' and prop['count'] in (3, 4):
                    yield struct, ident, 'color', field, str(prop['count'])
                elif kind == 'PROP_FLOAT':
                    scale = '2' if prop['getter'] == 'rna_ThemeUI_roundness_get' else str(max(prop['count'], 1))
                    yield struct, ident, 'scaled' if scale == '2' else 'float', field, scale
                elif kind == 'PROP_INT':
                    yield struct, ident, 'int', field, str(max(prop['count'], 1))
                elif kind == 'PROP_ENUM':
                    items = self.items.get(prop['items'], [])
                    yield struct, ident, 'enum', field, ','.join(f'{name}={value}' for name, value in items if name)
                elif kind == 'PROP_STRING':
                    yield struct, ident, 'string', field, ''
                else:
                    raise SystemExit(f'{struct}.{ident}: unhandled property type {kind!r}')


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--source', required=True, type=Path)
    parser.add_argument('--rna', required=True, type=Path,
                        help='ui/rna_ui.json, for pointer struct types and array lengths')
    parser.add_argument('--output', required=True, type=Path)
    args = parser.parse_args()
    types = json.loads(args.rna.read_text())['types']
    blender = args.source / 'source/blender'
    source = (blender / 'makesrna/intern/rna_userdef.cc').read_text()
    dna = ''.join(p.read_text() for p in sorted((blender / 'makesdna').glob('DNA_*.h')))
    builder = Builder(source)
    builder.run(ROOT, {})
    for struct, properties in builder.structs.items():
        # makesrna infers a pointer's struct and an array's length from the DNA type unless the
        # definition names them.
        known = {p['id']: p for p in types.get(struct, {}).get('properties', [])}
        for prop in properties.values():
            metadata = known.get(prop['id'], {})
            prop['struct'] = prop['struct'] or metadata.get('of', '')
            prop['count'] = metadata.get('length', prop['count'])
    rows = ['\t'.join(row) for row in builder.lines(dna)]
    args.output.write_text('\n'.join(rows) + '\n')
    print(f'{len(rows)} properties of {len(builder.structs)} theme structs')


if __name__ == '__main__':
    main()
