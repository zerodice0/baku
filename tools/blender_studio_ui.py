"""Translate Blender's interface scripts into the JavaScript the session's UI runtime draws with.

Run by hand against a Blender source tree (GPL-2.0-or-later, ported under GPL-3.0-or-later):

    python3 tools/blender_studio_ui.py --scripts <blender>/scripts \
        --output crates/ba-commands/src/native_script_ops/ui/bl_ui.js \\
        --labels crates/ba-studio/src/ui_labels.tsv

The RNA metadata beside the output (tools/blender_studio_rna_ui.py) is generated first.

Every class, helper and module constant becomes one lazily evaluated symbol, so a draw
evaluates only what it reaches. Constructs without a translation stop the run.
"""

import argparse
import ast
import json
import subprocess
import sys
from pathlib import Path

UI_BASES = {'Panel', 'Menu', 'Header', 'UIList', 'AssetShelf'}
META = ('bl_idname', 'bl_label', 'bl_space_type', 'bl_region_type', 'bl_context', 'bl_category',
        'bl_parent_id', 'bl_options', 'bl_order', 'bl_owner_id', 'bl_ui_units_x', 'bl_translation_context')
RESERVED = {
    'arguments', 'await', 'break', 'case', 'catch', 'class', 'const', 'continue', 'debugger', 'default',
    'delete', 'do', 'else', 'enum', 'eval', 'export', 'extends', 'false', 'finally', 'for', 'function',
    'if', 'implements', 'import', 'in', 'instanceof', 'interface', 'let', 'new', 'null', 'package',
    'private', 'protected', 'public', 'return', 'static', 'super', 'switch', 'this', 'throw', 'true',
    'try', 'typeof', 'undefined', 'var', 'void', 'while', 'with', 'yield', 'async', 'of', 'constructor',
}
BUILTINS = {
    'len': '__len', 'getattr': '__getattr', 'hasattr': '__hasattr', 'setattr': '__setattr',
    'isinstance': '__isinstance', 'issubclass': '__issubclass', 'str': '__str', 'repr': '__repr',
    'int': '__int', 'float': '__float', 'bool': '__bool', 'range': '__range', 'enumerate': '__enumerate',
    'reversed': '__reversed', 'sorted': '__sorted', 'min': '__min', 'max': '__max', 'any': '__any',
    'all': '__all', 'sum': '__sum', 'zip': '__zip', 'type': '__type', 'dict': '__dictOf',
    'set': '__setOf', 'frozenset': '__setOf', 'list': '__list', 'tuple': '__list', 'abs': '__abs',
    'round': '__round', 'print': '__print', 'callable': '__callable', 'next': '__next', 'iter': '__iter',
    'dir': '__dir', 'map': '__map', 'filter': '__filter', 'ord': '__ord', 'chr': '__chr', 'pow': '__pow',
    'hash': '__hash', 'eval': '__eval', 'divmod': '__divmod', 'object': '__object', 'id': '__id',
    'Exception': '__Exception', 'ValueError': '__ValueError', 'TypeError': '__TypeError',
    'KeyError': '__KeyError', 'IndexError': '__IndexError', 'AttributeError': '__AttributeError',
    'RuntimeError': '__RuntimeError', 'NotImplementedError': '__NotImplementedError', 'OSError': '__OSError',
    'StopIteration': '__StopIteration', 'ImportError': '__ImportError', 'ReferenceError': '__ReferenceError',
    'AssertionError': '__AssertionError', 'exec': '__exec', 'globals': '__globals', 'locals': '__locals',
    'open': '__open', '__import__': '__importModule',
}
# Modules of scripts/ this generator translates; everything else is provided by the runtime.
# Python ports of the panels and menus Blender draws from C++, beside this script.
CPP_PORTS = Path(__file__).resolve().parent / 'blender_studio_cpp_ui'
TRANSLATED_PREFIXES = ('bl_cpp', 'bl_ui', 'bl_operators', 'rna_prop_ui', 'rna_keymap_ui', '_bl_ui_utils',
                       'bl_keymap_utils', 'keyingsets_utils', 'cycles', 'io_anim_bvh', 'io_curve_svg',
                       'io_mesh_uv_layout', 'io_scene_fbx', 'io_scene_gltf2', 'pose_library')
# The add-ons a factory Blender enables, in the order it enables them, with the module whose
# `register` extends interface classes. Cycles is translated whole; of the others only the
# functions appended to menus are.
ADDON_MENUS = (('io_anim_bvh', '__init__'), ('io_curve_svg', '__init__'), ('io_mesh_uv_layout', '__init__'),
               ('io_scene_fbx', '__init__'), ('io_scene_gltf2', '__init__'), ('cycles', 'ui'),
               ('pose_library', 'gui'))
# Method names that exist on JavaScript strings, arrays or maps with other meanings, or that
# the value may carry under Python's name: dispatched by the receiver's type at run time.
DISPATCH = {
    'append', 'capitalize', 'clear', 'copy', 'count', 'difference', 'endswith', 'extend', 'find', 'format',
    'get', 'index', 'insert', 'intersection', 'isalnum', 'isalpha', 'isdigit', 'islower', 'isupper',
    'issubset', 'issuperset', 'items', 'join', 'keys', 'ljust', 'lower', 'lstrip', 'partition', 'pop',
    'remove', 'replace', 'reverse', 'rfind', 'rjust', 'rpartition', 'rsplit', 'rstrip', 'setdefault', 'sort',
    'split', 'splitlines', 'startswith', 'strip', 'title', 'union', 'update', 'upper', 'values', 'zfill',
    'add', 'discard', 'isdisjoint', 'symmetric_difference', 'fromkeys', 'send',
}


class Untranslatable(Exception):
    pass


class Module:
    def __init__(self, name, path, tree):
        self.name = name
        self.path = path
        self.tree = tree
        self.imports = {}  # local name -> ('symbol', module, name) | ('expr', js)
        self.parts = {}  # global name -> list of statements defining or mutating it
        self.order = []  # global names in definition order


def fail(module, node, what):
    raise Untranslatable(f'{module.path}:{getattr(node, "lineno", 0)}: {what}: {ast.unparse(node)[:200]}')


def resolve_module(current, node):
    if node.level:
        base = current.name.split('.')[:-node.level] if current.path.name != '__init__.py' else \
            current.name.split('.')[:len(current.name.split('.')) - node.level + 1]
        return '.'.join(base + ([node.module] if node.module else []))
    return node.module


def is_translated(name):
    return any(name == p or name.startswith(p + '.') for p in TRANSLATED_PREFIXES)


def add_import(module, modules, node, table):
    if isinstance(node, ast.Import):
        for alias in node.names:
            local = alias.asname or alias.name.split('.')[0]
            target = alias.name if alias.asname else alias.name.split('.')[0]
            if is_translated(target) and target in modules:
                table[local] = ('module', target)
            else:
                table[local] = ('expr', f'__import({json.dumps(target)})')
        return
    source = resolve_module(module, node)
    for alias in node.names:
        local = alias.asname or alias.name
        if alias.name == '*':
            fail(module, node, 'star import')
        full = f'{source}.{alias.name}'
        if source == '__future__':
            table[local] = ('expr', 'null')
        elif full in modules and is_translated(full):
            table[local] = ('module', full)
        elif source in modules and is_translated(source):
            table[local] = ('symbol', source, alias.name)
        else:
            table[local] = ('expr', f'__import({json.dumps(source)}, {json.dumps(alias.name)})')


def bound_names(node):
    """Names a module level statement binds or mutates."""
    names = []

    def target(t):
        if isinstance(t, ast.Name):
            names.append(t.id)
        elif isinstance(t, (ast.Tuple, ast.List)):
            for e in t.elts:
                target(e)
        elif isinstance(t, ast.Starred):
            target(t.value)
        else:
            base = t
            while isinstance(base, (ast.Attribute, ast.Subscript, ast.Call)):
                base = base.func if isinstance(base, ast.Call) else base.value
            if isinstance(base, ast.Name):
                names.append(base.id)

    if isinstance(node, (ast.FunctionDef, ast.ClassDef)):
        names.append(node.name)
    elif isinstance(node, ast.Assign):
        for t in node.targets:
            target(t)
    elif isinstance(node, (ast.AugAssign, ast.AnnAssign)):
        target(node.target)
    elif isinstance(node, ast.Delete):
        for t in node.targets:
            target(t)
    elif isinstance(node, ast.For):
        for child in node.body:
            names.extend(bound_names(child))
    elif isinstance(node, (ast.If, ast.Try, ast.With)):
        for child in ast.iter_child_nodes(node):
            if isinstance(child, ast.stmt):
                names.extend(bound_names(child))
    elif isinstance(node, ast.Expr) and isinstance(node.value, ast.Call):
        func = node.value.func
        if isinstance(func, ast.Attribute):
            target(func)
    return list(dict.fromkeys(names))


def parse_module(name, path):
    tree = ast.parse(path.read_text(encoding='utf-8'), filename=str(path))
    return Module(name, path, tree)


def collect(module, modules, keep=None):
    for node in module.tree.body:
        if isinstance(node, (ast.Import, ast.ImportFrom)):
            add_import(module, modules, node, module.imports)
            continue
        if isinstance(node, ast.Expr) and isinstance(node.value, ast.Constant):
            continue
        if isinstance(node, ast.If) and (ast.unparse(node.test) == "__name__ == '__main__'"
                                        or ast.unparse(node.test).endswith(" in locals()")):
            # Script entry points and developer reloads.
            continue
        if isinstance(node, ast.Expr) and isinstance(node.value, ast.Call) \
                and isinstance(node.value.func, ast.Name) and node.value.func.id == '__import__':
            continue
        names = bound_names(node)
        if not names:
            if isinstance(node, ast.If):
                # Conditional imports.
                for child in ast.walk(node):
                    if isinstance(child, (ast.Import, ast.ImportFrom)):
                        add_import(module, modules, child, module.imports)
                continue
            if keep is not None:
                continue
            fail(module, node, 'module statement without a binding')
        names = [n for n in names if n not in module.imports or isinstance(node, (ast.FunctionDef, ast.ClassDef))]
        if not names:
            continue
        key = names[0]
        if keep is not None and not any(n in keep for n in names):
            continue
        for n in names:
            if n not in module.parts:
                module.parts[n] = []
                module.order.append(n)
        module.parts[key].append((node, names))


class Scope:
    def __init__(self, kind, parent, names):
        self.kind = kind
        self.parent = parent
        self.names = names


class Emitter:
    def __init__(self, module, modules, classes):
        self.module = module
        self.modules = modules
        self.classes = classes  # class name -> symbol key
        self.deps = set()
        self.aliases = {}
        self.temp = 0

    def fail(self, node, what):
        fail(self.module, node, what)

    def fresh(self):
        self.temp += 1
        return f'$t{self.temp}'

    def ns(self, module):
        if module == self.module.name:
            return '$'
        if module not in self.aliases:
            self.aliases[module] = f'$m{len(self.aliases)}'
        return self.aliases[module]

    def ref(self, module, name, node):
        target = self.modules.get(module)
        if target is None:
            self.fail(node, f'module {module} is not translated')
        if name in target.parts:
            self.deps.add(f'{module}:{name}')
        elif name in target.imports:
            return self.imported(target.imports[name], node)
        else:
            self.fail(node, f'{module} has no {name}')
        return f'{self.ns(module)}.{ident(name)}'

    def imported(self, entry, node):
        if entry[0] == 'expr':
            return entry[1]
        if entry[0] == 'module':
            return f'__module({json.dumps(entry[1])})'
        return self.ref(entry[1], entry[2], node)

    def name(self, node, scope):
        name = node.id
        s = scope
        while s is not None:
            if name in s.names:
                if s.kind == 'class':
                    if s is scope:
                        return f'__d.{ident(name)}'
                else:
                    return s.names[name]
            s = s.parent
        if name in self.module.parts:
            return self.ref(self.module.name, name, node)
        if name in self.module.imports:
            return self.imported(self.module.imports[name], node)
        if f'{self.module.name}.{name}' in self.modules:
            return f'__module({json.dumps(f"{self.module.name}.{name}")})'
        if name in BUILTINS:
            return BUILTINS[name]
        if name == '__name__':
            return json.dumps(self.module.name)
        if name == '__package__':
            return json.dumps(self.module.name.rpartition('.')[0])
        if name == '__file__':
            return json.dumps(self.module.name.replace('.', '/') + '.py')
        if name == '__doc__' and scope.kind == 'class':
            return '__d.__doc__'
        self.fail(node, 'unresolved name')

    # ----------------------------------------------------------------- expressions
    def e(self, node, scope):
        method = getattr(self, 'e_' + type(node).__name__, None)
        if method is None:
            self.fail(node, 'expression')
        return method(node, scope)

    def test(self, node, scope):
        """A JavaScript boolean for Python truthiness."""
        if isinstance(node, ast.BoolOp):
            op = '&&' if isinstance(node.op, ast.And) else '||'
            return '(' + op.join(self.test(v, scope) for v in node.values) + ')'
        if isinstance(node, ast.UnaryOp) and isinstance(node.op, ast.Not):
            return f'!{self.test(node.operand, scope)}'
        if isinstance(node, ast.Compare):
            return self.e(node, scope)
        if isinstance(node, ast.Constant) and isinstance(node.value, bool):
            return 'true' if node.value else 'false'
        return f'__t({self.e(node, scope)})'

    def e_Constant(self, node, scope):
        v = node.value
        if v is None:
            return 'null'
        if v is True:
            return 'true'
        if v is False:
            return 'false'
        if isinstance(v, str):
            return json.dumps(v)
        if isinstance(v, int):
            return str(v) if v >= 0 else f'({v})'
        if isinstance(v, float):
            if v != v or v in (float('inf'), float('-inf')):
                return 'NaN' if v != v else ('Infinity' if v > 0 else '(-Infinity)')
            return repr(v) if v >= 0 else f'({v!r})'
        if v is Ellipsis:
            return '__Ellipsis'
        self.fail(node, 'constant')

    def e_Name(self, node, scope):
        return self.name(node, scope)

    def e_Attribute(self, node, scope):
        if ast.unparse(node.value) == 'bpy.types' and node.attr in self.classes:
            self.deps.add(self.classes[node.attr])
        base = self.e(node.value, scope)
        if isinstance(node.value, ast.Constant):
            base = f'({base})'
        return f'{base}.{node.attr}'

    def e_Subscript(self, node, scope):
        base = self.e(node.value, scope)
        if isinstance(node.slice, ast.Slice):
            return f'__slice({base}, {self.slice_args(node.slice, scope)})'
        return f'__get({base}, {self.e(node.slice, scope)})'

    def slice_args(self, s, scope):
        return ', '.join('null' if x is None else self.e(x, scope) for x in (s.lower, s.upper, s.step))

    def starred_list(self, elts, scope):
        out = []
        for x in elts:
            if isinstance(x, ast.Starred):
                out.append(f'...__iter({self.e(x.value, scope)})')
            else:
                out.append(self.e(x, scope))
        return '[' + ', '.join(out) + ']'

    def e_Tuple(self, node, scope):
        return self.starred_list(node.elts, scope)

    def e_List(self, node, scope):
        return self.starred_list(node.elts, scope)

    def e_Set(self, node, scope):
        return f'__set({self.starred_list(node.elts, scope)})'

    def e_Dict(self, node, scope):
        parts = []
        for k, v in zip(node.keys, node.values):
            if k is None:
                parts.append(f'...__entries({self.e(v, scope)})')
            else:
                parts.append(f'[{self.e(k, scope)}, {self.e(v, scope)}]')
        return f'__dict([{", ".join(parts)}])'

    def e_JoinedStr(self, node, scope):
        parts = []
        for v in node.values:
            if isinstance(v, ast.Constant):
                parts.append(json.dumps(v.value))
                continue
            conversion = {-1: '""', 115: '"s"', 114: '"r"', 97: '"r"'}[v.conversion]
            spec = self.e(v.format_spec, scope) if v.format_spec else '""'
            parts.append(f'__fmt({self.e(v.value, scope)}, {conversion}, {spec})')
        return '(' + ' + '.join(parts or ['""']) + ')'

    def e_UnaryOp(self, node, scope):
        if isinstance(node.op, ast.Not):
            return f'(!{self.test(node.operand, scope)})'
        op = {ast.USub: '-', ast.UAdd: '+', ast.Invert: '~'}[type(node.op)]
        return f'({op}{self.e(node.operand, scope)})'

    def e_BinOp(self, node, scope):
        return self.binary(node.op, self.e(node.left, scope), self.e(node.right, scope), node)

    def binary(self, op, a, b, node):
        helpers = {
            ast.Add: '__add', ast.Sub: '__sub', ast.Mult: '__mul', ast.Mod: '__mod',
            ast.FloorDiv: '__floordiv', ast.BitOr: '__or', ast.BitAnd: '__and', ast.BitXor: '__xor',
        }
        if type(op) in helpers:
            return f'{helpers[type(op)]}({a}, {b})'
        plain = {ast.Div: '/', ast.LShift: '<<', ast.RShift: '>>', ast.Pow: '**'}
        if type(op) in plain:
            return f'({a} {plain[type(op)]} {b})'
        self.fail(node, 'operator')

    def e_BoolOp(self, node, scope):
        helper = '__land' if isinstance(node.op, ast.And) else '__lor'
        out = self.e(node.values[-1], scope)
        for v in reversed(node.values[:-1]):
            out = f'{helper}({self.e(v, scope)}, () => {out})'
        return out

    def e_Compare(self, node, scope):
        left = node.left
        terms = []
        for op, right in zip(node.ops, node.comparators):
            terms.append(self.compare(op, left, right, scope, node))
            left = right
        return '(' + ' && '.join(terms) + ')'

    def compare(self, op, left, right, scope, node):
        a = self.e(left, scope)
        literal = isinstance(right, (ast.Set, ast.Tuple, ast.List)) and all(
            isinstance(x, ast.Constant) and isinstance(x.value, str) for x in right.elts)
        if isinstance(op, (ast.In, ast.NotIn)):
            neg = '!' if isinstance(op, ast.NotIn) else ''
            if literal:
                values = '[' + ', '.join(json.dumps(x.value) for x in right.elts) + ']'
                return f'{neg}{values}.includes({a})'
            return f'{neg}__in({a}, {self.e(right, scope)})'
        b = self.e(right, scope)
        if isinstance(op, (ast.Is, ast.IsNot)):
            eq = isinstance(op, ast.Is)
            if isinstance(right, ast.Constant) and right.value is None:
                return f'({a} {"==" if eq else "!="} null)'
            return f'{"" if eq else "!"}__is({a}, {b})'
        strings = any(isinstance(x, ast.Constant) and isinstance(x.value, str) for x in (left, right))
        if isinstance(op, (ast.Eq, ast.NotEq)):
            eq = isinstance(op, ast.Eq)
            if strings:
                return f'({a} {"===" if eq else "!=="} {b})'
            return f'{"" if eq else "!"}__eq({a}, {b})'
        symbol = {ast.Lt: '<', ast.LtE: '<=', ast.Gt: '>', ast.GtE: '>='}[type(op)]
        return f'__cmp({json.dumps(symbol)}, {a}, {b})'

    def e_IfExp(self, node, scope):
        return f'({self.test(node.test, scope)} ? {self.e(node.body, scope)} : {self.e(node.orelse, scope)})'

    def call_args(self, node, scope):
        args = []
        for a in node.args:
            if isinstance(a, ast.Starred):
                args.append(f'...__iter({self.e(a.value, scope)})')
            else:
                args.append(self.e(a, scope))
        if node.keywords:
            entries = []
            for k in node.keywords:
                if k.arg is None:
                    entries.append(f'...__plain({self.e(k.value, scope)})')
                else:
                    entries.append(f'{json.dumps(k.arg)}: {self.e(k.value, scope)}')
            args.append('__kw({' + ', '.join(entries) + '})')
        return args

    def e_Call(self, node, scope):
        func = node.func
        if isinstance(func, ast.Name) and func.id == 'super' and func.id not in self.module.parts:
            cls = scope
            while cls is not None and cls.kind != 'function':
                cls = cls.parent
            if cls is None or '$class' not in cls.names:
                self.fail(node, 'super outside a method')
            first = cls.names['$self']
            return f'__super({cls.names["$class"]}, {first})'
        args = self.call_args(node, scope)
        if isinstance(func, ast.Name) and func.id == 'isinstance' and len(node.args) == 2:
            pass
        if isinstance(func, ast.Attribute) and func.attr == 'menu_contents' and node.args \
                and isinstance(node.args[0], ast.Constant) and node.args[0].value in self.classes:
            self.deps.add(self.classes[node.args[0].value])
        if isinstance(func, ast.Attribute) and func.attr in DISPATCH:
            base = self.e(func.value, scope)
            return f'__method({base}, {json.dumps(func.attr)}{"".join(", " + a for a in args)})'
        callee = self.e(func, scope)
        if isinstance(func, ast.Lambda):
            callee = f'({callee})'
        return f'{callee}({", ".join(args)})'

    def e_Lambda(self, node, scope):
        return self.function(node, scope, None)

    def comprehension(self, node, scope, body_of):
        inner = Scope('function', scope, {})
        for gen in node.generators:
            for n in target_names(gen.target):
                inner.names[n] = ident(n)
        lines = []
        closers = []
        for i, gen in enumerate(node.generators):
            iterable = self.e(gen.iter, scope if i == 0 else inner)
            target = self.target(gen.target, inner, declare=True)
            lines.append(f'for (const {target} of __iter({iterable})) {{')
            closers.append('}')
            for cond in gen.ifs:
                lines.append(f'if (!{self.test(cond, inner)}) continue;')
        lines.append(body_of(inner))
        return ''.join(lines) + ''.join(closers)

    def e_ListComp(self, node, scope):
        body = self.comprehension(node, scope, lambda s: f'$r.push({self.e(node.elt, s)});')
        return f'(() => {{ const $r = []; {body} return $r; }})()'

    def e_GeneratorExp(self, node, scope):
        return self.e_ListComp(node, scope)

    def e_SetComp(self, node, scope):
        return f'__set({self.e_ListComp(node, scope)})'

    def e_DictComp(self, node, scope):
        body = self.comprehension(node, scope, lambda s: f'$r.push([{self.e(node.key, s)}, {self.e(node.value, s)}]);')
        return f'(() => {{ const $r = []; {body} return __dict($r); }})()'

    def e_NamedExpr(self, node, scope):
        s = scope
        while s is not None and s.kind == 'function' and node.target.id not in s.names:
            s = s.parent
        return f'({self.name(node.target, scope)} = {self.e(node.value, scope)})'

    def e_Yield(self, node, scope):
        return f'(yield {self.e(node.value, scope) if node.value else "null"})'

    def e_YieldFrom(self, node, scope):
        return f'(yield* __iter({self.e(node.value, scope)}))'

    # ----------------------------------------------------------------- functions and classes
    def function(self, node, scope, owner):
        a = node.args
        positional = [p.arg for p in a.posonlyargs + a.args]
        kwonly = [p.arg for p in a.kwonlyargs]
        vararg = a.vararg.arg if a.vararg else None
        kwarg = a.kwarg.arg if a.kwarg else None
        params = positional + kwonly + [x for x in (vararg, kwarg) if x]
        inner = Scope('function', scope, {p: ident(p) for p in params})
        if owner is not None and positional:
            inner.names['$class'] = owner
            inner.names['$self'] = ident(positional[0])
        elif scope.kind == 'function' and '$class' in scope.names:
            inner.names['$class'] = scope.names['$class']
            inner.names['$self'] = scope.names['$self']
        defaults = dict(zip(positional[len(positional) - len(a.defaults):], a.defaults))
        defaults.update({k.arg: v for k, v in zip(a.kwonlyargs, a.kw_defaults) if v is not None})
        js_params = []
        for p in params:
            if p in defaults:
                js_params.append(f'{ident(p)} = {self.e(defaults[p], scope)}')
            else:
                js_params.append(ident(p))
        if isinstance(node, ast.Lambda):
            bound = sorted({n.target.id for n in ast.walk(node.body) if isinstance(n, ast.NamedExpr)} - set(params))
            for n in bound:
                inner.names[n] = ident(n)
            decl = f'let {", ".join(map(ident, bound))};' if bound else ''
            body = f'{decl}return {self.e(node.body, inner)};'
            generator = False
        else:
            globals_, nonlocals = declared(node.body)
            local = [n for n in assigned(node.body) if n not in params and n not in globals_ and n not in nonlocals]
            for n in local:
                inner.names[n] = ident(n)
            for n in globals_:
                inner.names[n] = f'$.{ident(n)}'
            decl = f'let {", ".join(ident(n) for n in local)};' if local else ''
            body = decl + self.block(node.body, inner)
            generator = has_yield(node.body)
        star = '*' if generator else ''
        js = f'function{star}({", ".join(js_params)}) {{{body}}}'
        names = json.dumps(positional + kwonly)
        return f'__fn({js}, {names}, {len(positional)}, {js_bool(vararg)}, {js_bool(kwarg)})'

    def class_(self, node, scope):
        if node.keywords:
            self.fail(node, 'class keywords')
        bases = ', '.join(self.e(b, scope) for b in node.bases)
        names = {}
        for child in node.body:
            for n in bound_names(child):
                names[n] = f'__d.{ident(n)}'
        cls = Scope('class', scope, names)
        var = self.fresh()
        lines = []
        doc = ast.get_docstring(node, clean=False)
        if doc:
            lines.append(f'__d.__doc__ = {json.dumps(doc)};')
        for child in node.body:
            if isinstance(child, ast.FunctionDef):
                lines.append(f'__d.{ident(child.name)} = {self.decorated(child, cls, var)};')
            elif isinstance(child, ast.ClassDef):
                lines.append(f'__d.{ident(child.name)} = {self.class_(child, cls)};')
            elif isinstance(child, ast.Expr) and isinstance(child.value, ast.Constant):
                continue
            elif isinstance(child, ast.Pass):
                continue
            else:
                lines.append(self.s(child, cls))
        for d in node.decorator_list:
            self.fail(d, 'class decorator')
        body = ''.join(lines)
        return f'(() => {{ let {var}; {var} = __class({json.dumps(node.name)}, {json.dumps(self.module.name)}, ' \
               f'[{bases}], __d => {{{body}}}); return {var}; }})()'

    def decorated(self, node, scope, owner):
        kinds = []
        wrappers = []
        for d in node.decorator_list:
            text = ast.unparse(d)
            if text in ('classmethod', 'staticmethod', 'property'):
                kinds.append(text)
            else:
                wrappers.append(d)
        fn = self.function(node, scope, owner)
        for d in reversed(wrappers):
            fn = f'{self.e(d, scope)}({fn})'
        for k in kinds:
            fn = f'__{k}({fn})'
        return fn

    # ----------------------------------------------------------------- statements
    def block(self, body, scope):
        return ''.join(self.s(child, scope) for child in body)

    def s(self, node, scope):
        method = getattr(self, 's_' + type(node).__name__, None)
        if method is None:
            self.fail(node, 'statement')
        return method(node, scope)

    def s_Expr(self, node, scope):
        if isinstance(node.value, ast.Constant):
            return ''
        return f'{self.e(node.value, scope)};'

    def s_Pass(self, node, scope):
        return ''

    def s_Return(self, node, scope):
        return f'return {self.e(node.value, scope) if node.value else "null"};'

    def target(self, node, scope, declare=False):
        if isinstance(node, ast.Name):
            return ident(node.id) if declare else self.name(node, scope)
        if isinstance(node, (ast.Tuple, ast.List)):
            parts = []
            for e in node.elts:
                if isinstance(e, ast.Starred):
                    parts.append('...' + self.target(e.value, scope, declare))
                else:
                    parts.append(self.target(e, scope, declare))
            return '[' + ', '.join(parts) + ']'
        if isinstance(node, ast.Attribute):
            return f'{self.e(node.value, scope)}.{node.attr}'
        self.fail(node, 'assignment target')

    def assign(self, target, value, scope):
        if isinstance(target, ast.Subscript):
            base = self.e(target.value, scope)
            if isinstance(target.slice, ast.Slice):
                return f'__setslice({base}, {self.slice_args(target.slice, scope)}, {value});'
            return f'__setitem({base}, {self.e(target.slice, scope)}, {value});'
        if isinstance(target, (ast.Tuple, ast.List)):
            if any(isinstance(e, ast.Subscript) for e in target.elts):
                temp = self.fresh()
                parts = [f'const {temp} = __list({value});']
                for i, e in enumerate(target.elts):
                    parts.append(self.assign(e, f'{temp}[{i}]', scope))
                return '{' + ''.join(parts) + '}'
            return f'({self.target(target, scope)} = __list({value}));'
        return f'{self.target(target, scope)} = {value};'

    def s_Assign(self, node, scope):
        value = self.e(node.value, scope)
        if len(node.targets) == 1:
            return self.assign(node.targets[0], value, scope)
        temp = self.fresh()
        return '{' + f'const {temp} = {value};' + ''.join(self.assign(t, temp, scope) for t in node.targets) + '}'

    def s_AnnAssign(self, node, scope):
        if node.value is None:
            return ''
        return self.assign(node.target, self.e(node.value, scope), scope)

    def s_AugAssign(self, node, scope):
        current = self.e(node.target, scope)
        value = self.e(node.value, scope)
        if isinstance(node.op, ast.Add):
            result = f'__iadd({current}, {value})'
        elif isinstance(node.op, ast.BitOr):
            result = f'__ior({current}, {value})'
        else:
            result = self.binary(node.op, current, value, node)
        return self.assign(node.target, result, scope)

    def s_Delete(self, node, scope):
        out = []
        for t in node.targets:
            if isinstance(t, ast.Name):
                continue
            if isinstance(t, ast.Subscript):
                if isinstance(t.slice, ast.Slice):
                    out.append(f'__setslice({self.e(t.value, scope)}, {self.slice_args(t.slice, scope)}, []);')
                else:
                    out.append(f'__delitem({self.e(t.value, scope)}, {self.e(t.slice, scope)});')
                continue
            if isinstance(t, ast.Attribute):
                out.append(f'delete {self.e(t.value, scope)}.{t.attr};')
                continue
            self.fail(node, 'delete target')
        return ''.join(out)

    def s_If(self, node, scope):
        out = f'if ({self.test(node.test, scope)}) {{{self.block(node.body, scope)}}}'
        if node.orelse:
            out += f' else {{{self.block(node.orelse, scope)}}}'
        return out

    def s_While(self, node, scope):
        if node.orelse:
            self.fail(node, 'while else')
        return f'while ({self.test(node.test, scope)}) {{{self.block(node.body, scope)}}}'

    def s_For(self, node, scope):
        iterable = self.e(node.iter, scope)
        target = self.target(node.target, scope)
        if scope.kind != 'function':
            names = target_names(node.target)
            inner = Scope('function', scope, {n: ident(n) for n in names})
            decl = self.target(node.target, inner, declare=True)
            body = self.block(node.body, inner)
            if scope.kind == 'class':
                body = ''.join(f'__d.{ident(n)} = {ident(n)};' for n in names) + body
            return f'for (const {decl} of __iter({iterable})) {{{body}}}'
        body = self.block(node.body, scope)
        if node.orelse:
            flag = self.fresh()
            body = self.block(node.body, scope)
            return f'{{let {flag} = true; for ({target} of __iter({iterable})) {{{flag} = false; {body} {flag} = true;}}' \
                   f' if ({flag}) {{{self.block(node.orelse, scope)}}}}}'
        return f'for ({target} of __iter({iterable})) {{{body}}}'

    def s_Break(self, node, scope):
        return 'break;'

    def s_Continue(self, node, scope):
        return 'continue;'

    def s_Raise(self, node, scope):
        if node.exc is None:
            return 'throw $e;'
        return f'throw __raise({self.e(node.exc, scope)});'

    def s_Assert(self, node, scope):
        message = self.e(node.msg, scope) if node.msg else '"assertion failed"'
        return f'if (!{self.test(node.test, scope)}) throw __raise(__AssertionError({message}));'

    def s_Try(self, node, scope):
        out = f'try {{{self.block(node.body, scope)}{self.block(node.orelse, scope)}}}'
        if node.handlers:
            chain = []
            for handler in node.handlers:
                if handler.type is None:
                    condition = 'true'
                else:
                    types = handler.type.elts if isinstance(handler.type, ast.Tuple) else [handler.type]
                    condition = f'__catches($e, [{", ".join(self.e(t, scope) for t in types)}])'
                bind = f'{self.name(ast.Name(id=handler.name, ctx=ast.Store()), scope)} = $e;' if handler.name else ''
                chain.append(f'if ({condition}) {{{bind}{self.block(handler.body, scope)}}}')
            out += ' catch ($e) {' + ' else '.join(chain) + ' else { throw $e; }}'
        if node.finalbody:
            out += f' finally {{{self.block(node.finalbody, scope)}}}'
        return out

    def s_With(self, node, scope):
        out = self.block(node.body, scope)
        for item in reversed(node.items):
            temp = self.fresh()
            enter = f'const {temp} = {self.e(item.context_expr, scope)};'
            if item.optional_vars is not None:
                enter += self.assign(item.optional_vars, f'__enter({temp})', scope)
            else:
                enter += f'__enter({temp});'
            out = f'{{{enter} try {{{out}}} finally {{__exit({temp});}}}}'
        return out

    def s_Match(self, node, scope):
        subject = self.fresh()
        branches = []
        for case in node.cases:
            condition = self.pattern(case.pattern, subject, scope)
            if case.guard is not None:
                condition = f'({condition}) && {self.test(case.guard, scope)}'
            branches.append(f'if ({condition}) {{{self.block(case.body, scope)}}}')
        return f'{{const {subject} = {self.e(node.subject, scope)}; {" else ".join(branches)}}}'

    def pattern(self, p, subject, scope):
        if isinstance(p, ast.MatchValue):
            return f'__eq({subject}, {self.e(p.value, scope)})'
        if isinstance(p, ast.MatchSingleton):
            return f'{subject} === {self.e_Constant(ast.Constant(p.value), scope)}'
        if isinstance(p, ast.MatchOr):
            return ' || '.join(self.pattern(x, subject, scope) for x in p.patterns)
        if isinstance(p, ast.MatchAs):
            bind = f'({self.name(ast.Name(id=p.name, ctx=ast.Store()), scope)} = {subject}, true)' if p.name else 'true'
            return f'({self.pattern(p.pattern, subject, scope)}) && {bind}' if p.pattern else bind
        if isinstance(p, ast.MatchSequence):
            if any(isinstance(x, ast.MatchStar) for x in p.patterns):
                self.fail(p, 'star pattern')
            parts = [f'__len({subject}) === {len(p.patterns)}']
            parts += [self.pattern(x, f'__get({subject}, {i})', scope) for i, x in enumerate(p.patterns)]
            return ' && '.join(parts)
        self.fail(p, 'pattern')

    def s_Import(self, node, scope):
        return self.local_import(node, scope)

    def s_ImportFrom(self, node, scope):
        return self.local_import(node, scope)

    def local_import(self, node, scope):
        table = {}
        add_import(self.module, self.modules, node, table)
        out = []
        for local, entry in table.items():
            out.append(f'{self.name(ast.Name(id=local, ctx=ast.Store()), scope)} = {self.imported(entry, node)};')
        return ''.join(out)

    def s_Global(self, node, scope):
        return ''

    def s_Nonlocal(self, node, scope):
        return ''

    def s_FunctionDef(self, node, scope):
        name = self.name(ast.Name(id=node.name, ctx=ast.Store()), scope)
        return f'{name} = {self.decorated(node, scope, None)};'

    def s_ClassDef(self, node, scope):
        name = self.name(ast.Name(id=node.name, ctx=ast.Store()), scope)
        return f'{name} = {self.class_(node, scope)};'


def ident(name):
    return name + '$' if name in RESERVED else name


def js_bool(value):
    return 'true' if value else 'false'


def target_names(node):
    return [n.id for n in ast.walk(node) if isinstance(n, ast.Name) and isinstance(n.ctx, ast.Store)]


def walk_local(body):
    """Statements and expressions of a function body, not of nested functions or classes."""
    stack = list(body)
    while stack:
        node = stack.pop()
        yield node
        if isinstance(node, (ast.FunctionDef, ast.ClassDef, ast.Lambda)):
            continue
        stack.extend(ast.iter_child_nodes(node))


def assigned(body):
    names = {}
    for node in walk_local(body):
        if isinstance(node, (ast.FunctionDef, ast.ClassDef)):
            names[node.name] = None
        elif isinstance(node, ast.Name) and isinstance(node.ctx, ast.Store):
            names[node.id] = None
        elif isinstance(node, (ast.Import, ast.ImportFrom)):
            for alias in node.names:
                names[alias.asname or alias.name.split('.')[0]] = None
        elif isinstance(node, ast.ExceptHandler) and node.name:
            names[node.name] = None
        elif isinstance(node, (ast.MatchAs, ast.MatchStar)) and node.name:
            names[node.name] = None
    # Comprehension variables are local to the comprehension.
    comprehension = set()
    for node in walk_local(body):
        if isinstance(node, ast.comprehension):
            comprehension.update(target_names(node.target))
    plain = {n.id for node in walk_local(body) if isinstance(node, ast.stmt)
             for n in ast.iter_child_nodes(node) if isinstance(n, ast.Name) and isinstance(n.ctx, ast.Store)}
    for node in walk_local(body):
        if isinstance(node, (ast.For, ast.Assign, ast.AugAssign, ast.AnnAssign, ast.NamedExpr)):
            targets = node.targets if isinstance(node, ast.Assign) else [node.target]
            for t in targets:
                plain.update(target_names(t))
    return sorted(n for n in names if n not in comprehension or n in plain)


def declared(body):
    globals_, nonlocals = set(), set()
    for node in walk_local(body):
        if isinstance(node, ast.Global):
            globals_.update(node.names)
        elif isinstance(node, ast.Nonlocal):
            nonlocals.update(node.names)
    return globals_, nonlocals


def has_yield(body):
    return any(isinstance(n, (ast.Yield, ast.YieldFrom)) for n in walk_local(body))


# ----------------------------------------------------------------- interface classes

class Metadata:
    """Which definitions are interface classes, through their bases."""

    def __init__(self, modules):
        self.modules = modules

    def lookup(self, module, name):
        m = self.modules.get(module)
        if m is None:
            return None
        for node, _ in m.parts.get(name, []):
            if isinstance(node, ast.ClassDef) and node.name == name:
                return m, node
        entry = m.imports.get(name)
        if entry and entry[0] == 'symbol':
            return self.lookup(entry[1], entry[2])
        return None

    def ui_base(self, module, node, seen=()):
        for base in node.bases:
            found = None
            if isinstance(base, ast.Name):
                found = self.lookup(module.name, base.id)
                label = base.id
            elif isinstance(base, ast.Attribute):
                label = base.attr
                if isinstance(base.value, ast.Name):
                    entry = module.imports.get(base.value.id)
                    if entry and entry[0] == 'module':
                        found = self.lookup(entry[1], base.attr)
            else:
                continue
            if label in UI_BASES and not found:
                return label
            if found and found[1] not in seen:
                ui = self.ui_base(*found, seen=(*seen, node))
                if ui:
                    return ui
        return None


def registration_order(modules):
    """Modules in the order `bl_ui` registers their `classes`."""
    init = modules['bl_ui']
    order = []
    for node, _ in init.parts.get('_modules', []):
        if isinstance(node, ast.Assign):
            order = [c.value for c in node.value.elts]
        else:
            # Build options append optional modules; the runtime reports them available.
            order += [c.args[0].value for c in ast.walk(node) if isinstance(c, ast.Call)
                      and isinstance(c.func, ast.Attribute) and c.func.attr == 'append']
    if not order:
        raise Untranslatable('bl_ui/__init__.py: no _modules list')
    names = ['bl_ui'] + [f'bl_ui.{n}' for n in order]
    for name in names:
        if name not in modules:
            raise Untranslatable(f'bl_ui registers {name}, which has no source')
    # Blender registers its C++ panels with the editors, before any script.
    ports = [f'bl_cpp.{c.value}' for node, _ in modules['bl_cpp'].parts['_modules'] for c in node.value.elts]
    names = ports + names
    # Add-ons register after the bundled interface.
    names.append('cycles.ui')
    return [n for n in names if 'classes' in modules[n].parts]


def appends_of(tree):
    """`bpy.types.X.append(f)` and `prepend` calls in source order, as (class, mode, function)."""
    out = []
    for node in ast.walk(tree):
        if isinstance(node, ast.Call) and isinstance(node.func, ast.Attribute) \
                and node.func.attr in ('append', 'prepend') and len(node.args) == 1 \
                and isinstance(node.args[0], ast.Name) and ast.unparse(node.func.value).startswith('bpy.types.'):
            out.append((node, node.func.value.attr, node.func.attr, node.args[0].id))
    return [entry[1:] for entry in sorted(out, key=lambda e: e[0].lineno)]


def menu_module(name, path, functions):
    """`functions` of an add-on module, with the classes they name reduced to their constants."""
    tree = ast.parse(path.read_text(encoding='utf-8'), filename=str(path))
    definitions = {n.name: n for n in tree.body if isinstance(n, (ast.FunctionDef, ast.ClassDef))}
    body = [n for n in tree.body
            if isinstance(n, ast.Import) and n.names[0].name == 'bpy'
            or isinstance(n, ast.ImportFrom) and n.module in ('bpy.types', 'bpy.app.translations',
                                                              '_bl_ui_utils.layout')]
    wanted, todo = [], list(functions)
    while todo:
        key = todo.pop(0)
        node = definitions.get(key)
        if node is None or node in wanted:
            continue
        wanted.append(node)
        if isinstance(node, ast.FunctionDef):
            for child in node.body:
                todo += [n.id for n in ast.walk(child) if isinstance(n, ast.Name)]
    for node in sorted(wanted, key=lambda n: n.lineno):
        if isinstance(node, ast.ClassDef):
            constants = [n for n in node.body if isinstance(n, ast.Assign) and isinstance(n.value, ast.Constant)]
            stub = ast.ClassDef(name=node.name, bases=[], keywords=[], body=constants or [ast.Pass()],
                                decorator_list=[], type_params=[])
            body.append(ast.copy_location(stub, node))
        else:
            body.append(node)
    return Module(name, path, ast.Module(body=body, type_ignores=[]))


def load_addons(scripts, modules):
    """Adds the add-ons' interface modules; returns the menu extensions their registration makes."""
    appends = []
    cycles = scripts.parent / 'intern/cycles/blender/addon'
    for addon, stem in ADDON_MENUS:
        path = (cycles if addon == 'cycles' else scripts / 'addons_core' / addon) / f'{stem}.py'
        name = addon if stem == '__init__' else f'{addon}.{stem}'
        found = appends_of(ast.parse(path.read_text(encoding='utf-8')))
        if addon == 'cycles':
            modules[name] = parse_module(name, path)
            modules[name].tree.body = [n for n in modules[name].tree.body
                                       if not (isinstance(n, ast.FunctionDef) and n.name in ('register', 'unregister'))]
        else:
            modules[name] = menu_module(name, path, [f for _, _, f in found])
        appends += [[target, mode, f'{name}:{function}'] for target, mode, function in found]
    return appends


def load(scripts):
    modules = {}
    roots = [scripts / 'startup', scripts / 'modules', CPP_PORTS]
    for root in roots:
        for path in sorted(root.rglob('*.py')):
            rel = path.relative_to(root).with_suffix('')
            parts = list(rel.parts)
            if parts[-1] == '__init__':
                parts.pop()
            name = '.'.join(parts)
            if name and is_translated(name):
                modules[name] = parse_module(name, path)
    bpy_types = parse_module('_bpy_types', scripts / 'modules' / '_bpy_types.py')
    modules['_bpy_types'] = bpy_types
    return modules


def wanted_operator_symbols(modules, meta):
    """The interface classes of bl_operators."""
    keep = {}
    for name, m in modules.items():
        if not name.startswith('bl_operators'):
            continue
        classes = [n for n in m.tree.body if isinstance(n, ast.ClassDef)]
        collect(m, modules, keep=set())
        for n in classes:
            m.parts.setdefault(n.name, [(n, [n.name])])
        keep[name] = set()
        for n in classes:
            if meta.ui_base(m, n):
                keep[name].add(n.name)
        m.parts.clear()
        m.order.clear()
        m.imports.clear()
    return keep


def translate(scripts):
    modules = load(scripts)
    appends = load_addons(scripts, modules)
    meta = Metadata(modules)
    ui_modules = [n for n in modules if not n.startswith('bl_operators') and n != '_bpy_types']
    for name in ui_modules:
        collect(modules[name], modules)
    operator_keep = wanted_operator_symbols(modules, meta)
    # Every definition of bl_operators can be a dependency; only those reached are emitted.
    for name in operator_keep:
        collect(modules[name], modules)
    collect(modules['_bpy_types'], modules, keep={'_GenericUI', 'Menu', 'Panel', 'Header', 'UIList'})
    modules['_bpy_types'].imports.setdefault('_types', ('expr', '__import("_bpy", "types")'))

    classes = {}
    for name in [*ui_modules, *operator_keep]:
        m = modules[name]
        for symbol in m.order:
            for node, _ in m.parts[symbol]:
                if isinstance(node, ast.ClassDef) and meta.ui_base(m, node):
                    classes.setdefault(node.name, f'{name}:{symbol}')

    symbols = {}
    pending = []
    for name in ui_modules:
        pending.extend(f'{name}:{s}' for s in modules[name].order if modules[name].parts[s])
    for name, keep in operator_keep.items():
        pending.extend(f'{name}:{s}' for s in sorted(keep))
    pending.extend(f'_bpy_types:{s}' for s in ('_GenericUI', 'Menu'))
    while pending:
        key = pending.pop(0)
        if key in symbols:
            continue
        module_name, symbol = key.split(':', 1)
        m = modules[module_name]
        parts = m.parts[symbol]
        if not parts:
            # Bound by a statement recorded under its first name.
            first = next(k for k, v in m.parts.items() if any(symbol in names for _, names in v))
            symbols[key] = {'alias': f'{module_name}:{first}'}
            pending.append(f'{module_name}:{first}')
            continue
        emitter = Emitter(m, modules, classes)
        scope = Scope('module', None, {})
        chunks = []
        for node, names in parts:
            if module_name == '_bpy_types' and isinstance(node, ast.ClassDef):
                chunks.append(bpy_types_class(emitter, node, scope))
                continue
            chunks.append(emitter.s(node, ModuleScope(scope, m)))
        deps = sorted(d for d in emitter.deps if d != key)
        prelude = f'const $ = __ns({json.dumps(module_name)});' + ''.join(
            f'const {alias} = __ns({json.dumps(mod)});' for mod, alias in emitter.aliases.items())
        symbols[key] = {'code': '{' + prelude + ''.join(chunks) + '}'}
        pending.extend(deps)

    return {'symbols': symbols, 'classes': classes, 'modules': registration_order(modules), 'appends': appends,
            'operator_classes': sorted(f'{name}:{symbol}' for name, keep in operator_keep.items() for symbol in keep)}


class ModuleScope(Scope):
    """Module level: names are globals of the module namespace."""

    def __init__(self, parent, module):
        super().__init__('module', parent, {})


def bpy_types_class(emitter, node, scope):
    """`_bpy_types` classes keep their interface helpers without the RNA metaclass."""
    keep = {'_GenericUI': {'_dyn_ui_initialize', 'is_extended', 'append', 'prepend', 'remove'},
            'Menu': {'path_menu', 'draw_preset', 'draw_collapsible'}}
    if node.name not in keep:
        return ''
    stripped = ast.ClassDef(name=node.name, bases=[], keywords=[],
                            body=[n for n in node.body if isinstance(n, ast.FunctionDef) and n.name in keep[node.name]],
                            decorator_list=[], type_params=[])
    ast.copy_location(stripped, node)
    return f'$.{ident(node.name)} = {emitter.class_(stripped, scope)};'


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument('--scripts', type=Path, required=True, help='Blender source scripts directory')
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--bun', default='bun', help='Bun, which registers the classes to index them')
    parser.add_argument('--labels', type=Path, required=True, help="Studio's table of class titles")
    args = parser.parse_args()
    try:
        data = translate(args.scripts)
    except Untranslatable as error:
        sys.exit(str(error))
    lines = ['// Generated by tools/blender_studio_ui.py from Blender 5.3.1 scripts (GPL-2.0-or-later).',
             '// Ported under GPL-3.0-or-later. Do not edit.']
    for key, symbol in sorted(data['symbols'].items()):
        if 'alias' in symbol:
            lines.append(f'__alias({json.dumps(key)}, {json.dumps(symbol["alias"])});')
        else:
            lines.append(f'__def({json.dumps(key)}, () => {symbol["code"]});')
    lines.append(f'__addons({json.dumps(data["appends"])});')
    lines.append(f'__catalog({json.dumps(data["modules"])}, {json.dumps(data["classes"], sort_keys=True)}, '
                 f'{json.dumps(data["operator_classes"])});')
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text('\n'.join(lines) + '\n', encoding='utf-8')
    print(f"{len(data['symbols'])} symbols, {len(data['classes'])} interface classes")
    index = Path(__file__).with_name('blender_studio_ui_index.js')
    subprocess.run([args.bun, str(index), str(args.output.parent), str(args.labels)], check=True)


if __name__ == '__main__':
    main()
