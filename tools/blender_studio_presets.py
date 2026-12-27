"""Convert Blender's preset files into the data Baku embeds.

Run by hand against a Blender source tree (GPL-2.0-or-later, ported under GPL-3.0-or-later):

    python3 tools/blender_studio_presets.py --scripts <blender>/scripts \
        --output crates/ba-commands/src/native_script_ops/ops/files_presets/builtin_presets.json

A preset is a list of property assignments with data paths rooted at `bpy.context`. The two
conditions Blender's presets test (NTSC frame rate, host system) stay as branches. Theme presets
are XML already; key configurations are only listed, Baku carries their keymaps itself. Any other
construct stops the run.
"""

import argparse
import ast
import json
from pathlib import Path


class Untranslatable(Exception):
    pass


def constant(node):
    """A literal, with the integer arithmetic preset files write out."""
    if isinstance(node, ast.BinOp):
        left, right = constant(node.left), constant(node.right)
        if isinstance(node.op, ast.Mult):
            return left * right
        if isinstance(node.op, ast.Add):
            return left + right
        if isinstance(node.op, ast.Sub):
            return left - right
        raise Untranslatable(ast.unparse(node))
    try:
        value = ast.literal_eval(node)
    except ValueError as error:
        raise Untranslatable(ast.unparse(node)) from error
    return list(value) if isinstance(value, (tuple, set)) else value


def data_path(node, aliases):
    """`bpy.context.a.b` or `alias.b` as `a.b`."""
    parts = []
    while isinstance(node, ast.Attribute):
        parts.append(node.attr)
        node = node.value
    if not isinstance(node, ast.Name):
        raise Untranslatable(ast.unparse(node))
    parts.reverse()
    if node.id == 'bpy':
        if parts[:1] != ['context'] or len(parts) < 2:
            raise Untranslatable('bpy.' + '.'.join(parts))
        return '.'.join(parts[1:])
    return '.'.join([aliases[node.id], *parts])


def statements(body, aliases, conditions):
    out = []
    for node in body:
        if isinstance(node, (ast.Import, ast.ImportFrom)):
            continue
        if isinstance(node, ast.Expr) and isinstance(node.value, ast.Constant):
            continue
        if isinstance(node, ast.Assign) and len(node.targets) == 1:
            target, value = node.targets[0], node.value
            if isinstance(target, ast.Name):
                if isinstance(value, ast.Compare) and len(value.ops) == 1 and isinstance(value.ops[0], ast.NotEq):
                    conditions[target.id] = [data_path(value.left, aliases), constant(value.comparators[0])]
                else:
                    aliases[target.id] = data_path(value, aliases)
                continue
            out.append([data_path(target, aliases), constant(value)])
            continue
        if isinstance(node, ast.If) and isinstance(node.test, ast.Name):
            out.append({'differs': conditions[node.test.id],
                        'then': statements(node.body, aliases, conditions),
                        'else': statements(node.orelse, aliases, conditions)})
            continue
        if isinstance(node, ast.Match) and ast.unparse(node.subject) == 'platform.system()' and len(node.cases) == 2:
            first, rest = node.cases
            if not (isinstance(first.pattern, ast.MatchValue) and ast.unparse(rest.pattern) == '_'):
                raise Untranslatable(ast.unparse(node))
            out.append({'system': constant(first.pattern.value),
                        'then': statements(first.body, aliases, conditions),
                        'else': statements(rest.body, aliases, conditions)})
            continue
        raise Untranslatable(ast.unparse(node))
    return out


def convert(root):
    presets = {}
    for path in sorted(root.rglob('*')):
        if not path.is_file() or path.suffix not in {'.py', '.xml'}:
            continue
        folder = path.parent.relative_to(root).as_posix()
        if folder.startswith('keyconfig/'):
            continue
        if folder == 'keyconfig':
            value = None
        elif path.suffix == '.xml':
            value = path.read_text(encoding='utf-8')
        else:
            try:
                value = statements(ast.parse(path.read_text(encoding='utf-8')).body, {}, {})
            except (Untranslatable, KeyError) as error:
                raise SystemExit(f'{path}: {error}') from error
        presets.setdefault(folder, {})[path.name] = value
    return presets


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument('--scripts', type=Path, required=True, help='Blender source scripts directory')
    parser.add_argument('--output', type=Path, required=True)
    args = parser.parse_args()
    presets = convert(args.scripts / 'presets')
    args.output.write_text(json.dumps(presets, separators=(',', ':'), sort_keys=True) + '\n', encoding='utf-8')
    print(f'{sum(map(len, presets.values()))} presets in {len(presets)} folders')


main()
