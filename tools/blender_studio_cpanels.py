#!/usr/bin/env python3
"""Translates the interface Blender draws from C++ into JavaScript for the interface runtime.

python3 tools/blender_studio_cpanels.py --source <blender checkout> \
    [--output crates/ba-commands/src/native_script_ops/ui/bl_cpanels.js]

Covered: modifier (mesh, curve, volume, lattice, Grease Pencil), shader effect and strip
modifier panel trees with their headers and `is_disabled` callbacks; `draw_buttons` and
`draw_buttons_ex` of every node type and the panel structure of its declaration; operator
`ui` callbacks; and the DNA field names the draw code reads, mapped to RNA properties from
`makesrna`. A function the drawing calls is either translated or written by hand in
`ui/cpp_runtime.js` / `ui/cpp_templates.js`; anything else fails the generator.
"""
import argparse
import json
import re
import warnings
from pathlib import Path

from blender_studio_cpp import (Parser, Source, Unsupported, Writer, closing, enum_constants, parse, preprocess,
                                split_top, translate)

UI = Path(__file__).resolve().parent.parent / 'crates/ba-commands/src/native_script_ops/ui'
HAND_FILES = ('cpp_runtime.js', 'cpp_templates.js', 'cpp_operators.js')
# Files whose functions any translated file may call.
SHARED = ('modifiers/intern/MOD_ui_common.cc', 'shader_fx/intern/FX_ui_common.cc',
          'sequencer/intern/modifiers/modifier.cc', 'editors/space_node/drawnode.cc',
          'nodes/intern/node_common.cc', 'editors/space_node/node_tree_interface_ui.cc',
          'modifiers/intern/MOD_grease_pencil_util.cc', 'modifiers/intern/MOD_weightvg_util.cc',
          'editors/interface/templates/interface_template_color_management.cc', 'editors/space_image/image_buttons.cc',
          'blenkernel/intern/image_format.cc', 'windowmanager/intern/wm_stereo.cc')


def hand_names():
    names = set()
    for name in HAND_FILES:
        path = UI / name
        if path.exists():
            text = path.read_text()
            names |= set(re.findall(r'^(?:function|const|let|class) (\w+)', text, re.M))
    return names


class Translation:
    def __init__(self, blender):
        self.blender = blender
        self.hand = hand_names()
        self.sources = {}
        self.done = {}          # js name -> code
        self.queue = []         # (Source, function name)
        self.missing = {}       # name -> first user
        self.errors = []
        headers = []
        for folder in ('makesdna', 'editors/include', 'blenkernel', 'sequencer', 'modifiers', 'shader_fx', 'nodes',
                       'windowmanager', 'makesrna', 'imbuf', 'geometry', 'blenlib', 'bmesh', 'io', 'animation'):
            for suffix in ('*.h', '*.hh'):
                headers += [p.read_text() for p in sorted((blender / folder).rglob(suffix))]
        self.constants = enum_constants(headers)
        self.shared = [self.source(blender / p) for p in SHARED]

    def source(self, path):
        key = str(path)
        if key not in self.sources:
            source = Source(path)
            # Enumerators a file declares for itself.
            source.constants = enum_constants([source.text])
            self.sources[key] = source
        return self.sources[key]

    def stem(self, source):
        return Path(source.path).stem

    def reference(self, source, name, user, call=False):
        """The JavaScript name of function `name` as `source` sees it, queueing it."""
        short = name.split('::')[-1]
        if short in self.hand:
            return short
        for candidate in (source, *self.shared):
            if f'{self.stem(candidate)}__{short}' in self.hand:
                return f'{self.stem(candidate)}__{short}'
            if short in candidate.functions:
                js = f'{self.stem(candidate)}__{short}'
                if js not in self.done:
                    self.done[js] = None
                    self.queue.append((candidate, short, js))
                return js
        if re.fullmatch(r'RNA_[A-Z]\w*', short) and not call:
            return json.dumps(short[4:])
        self.missing.setdefault(short, user)
        return short

    def run(self):
        while self.queue:
            source, name, js = self.queue.pop()
            function = source.functions[name]
            constants = dict(self.constants)
            constants.update(source.constants)
            where = f'{Path(source.path).name}:{name}'
            try:
                aliases = dict(re.findall(r'^using (\w+) = ([\w:]+);', source.text, re.M))
                code, _ = translate(function, constants,
                                    lambda n, call, s=source, w=where: self.reference(s, n, w, call), js, aliases)
            except (Unsupported, RecursionError) as error:
                self.errors.append(str(error))
                code = f'function {js}() {{}}'
            self.done[js] = code


# ------------------------------------------------------------------ panel trees

def item_accessors(blender):
    """What the socket item list templates read from each `…ItemsAccessor`."""
    out = {}
    for path in sorted((blender / 'nodes').rglob('*.hh')) + sorted((blender / 'blenkernel').glob('*.hh')):
        text = path.read_text()
        for match in re.finditer(r'struct (\w+ItemsAccessor)\b.*?^\};', text, re.M | re.S):
            body = match[0]

            def value(key, body=body):
                found = re.search(rf'\b{key}\b[^=;]*=\s*(?:\n\s*)?"([^"]*)"', body)
                return found[1] if found else None

            out[match[1]] = {key: value(key) for key in ('node_idname', 'list', 'add_item', 'remove_item', 'move_item',
                                                          'items', 'active_index')}
            out[match[1]]['has_type'] = bool(re.search(r'has_type = true', body))
    return out


# ------------------------------------------------------------------ node declarations

def statements_of(tokens):
    """Splits a body at the semicolons and braces that are outside parentheses."""
    out, current, depth = [], [], 0
    for token in tokens:
        if token.kind == 'punct' and token.text in '([':
            depth += 1
        elif token.kind == 'punct' and token.text in ')]':
            depth -= 1
        if depth == 0 and token.kind == 'punct' and token.text in (';', '{', '}'):
            if current:
                out.append(current)
            current = []
        else:
            current.append(token)
    return out


def strings_in(tokens):
    return [t.text[1:-1] for t in tokens if t.kind == 'str']


def declaration(translation, source, function_name, idname):
    """The panels, sockets and layouts `declare` adds, in order; None without any."""
    function = source.functions.get(function_name)
    if function is None:
        return None
    root, variables, sockets, special = [], {}, {}, False
    for statement in statements_of(function.body):
        panel, socket = None, None
        words = [t.text for t in statement]
        index = 0
        while index < len(statement):
            word = words[index]
            if word not in ('add_panel', 'add_input', 'add_output', 'add_layout', 'default_closed', 'custom_draw',
                            'optional_label', 'compact', 'expanded'):
                index += 1
                continue
            at = index + 1
            if at < len(words) and words[at] == '<':
                depth = 0
                while at < len(words):
                    depth += {'<': 1, '>': -1, '>>': -2}.get(words[at], 0)
                    at += 1
                    if depth <= 0:
                        break
            if at >= len(words) or words[at] != '(':
                index += 1
                continue
            end = closing(statement, at)
            inside = statement[at + 1:end]
            owner = words[index - 2] if index >= 2 and words[index - 1] == '.' else None
            parent = variables.get(owner, panel[3] if panel else root)
            if word == 'add_panel':
                names = strings_in(split_top(inside)[0]) if inside else []
                panel = ['p', names[0] if names else '', 0, []]
                parent.append(panel)
                special = True
                head = words[:index]
                if '=' in head:
                    variables[head[head.index('=') - 1]] = panel[3]
            elif word == 'default_closed':
                if panel is not None and [t.text for t in inside] != ['false']:
                    panel[2] = 1
            elif word in ('add_input', 'add_output'):
                parts = split_top(inside)
                names = [p[0].text[1:-1] for p in parts[:2] if p and p[0].kind == 'str']
                if not names:
                    # Sockets made from the node's data are placed after the declared ones.
                    break
                socket = ['s', names[-1], {'out': 1} if word == 'add_output' else {}]
                parent.append(socket)
                head = words[:index]
                if '=' in head:
                    sockets[head[head.index('=') - 1]] = socket
            elif word == 'add_layout':
                parent.append(['l', callback(translation, source, inside, idname)])
                special = True
            elif word in ('custom_draw', 'optional_label', 'compact', 'expanded'):
                target = socket or sockets.get(words[0])
                if target is None:
                    break
                if word == 'custom_draw':
                    target[2]['d'] = callback(translation, source, inside, idname)
                    special = True
                elif [t.text for t in inside] != ['false']:
                    target[2][word[0]] = 1
                    special = True
            index = at + 1
    return root if special else None


def callback(translation, source, tokens, idname):
    """A draw callback given as a function, a lambda or a template."""
    parser = Parser(tokens, f'{Path(source.path).name}:{idname}')
    node = parser.expression_no_comma()
    constants = dict(translation.constants)
    constants.update(source.constants)
    aliases = dict(re.findall(r'^using (\w+) = ([\w:]+);', source.text, re.M))
    writer = Writer(constants, lambda n, call: translation.reference(source, n, idname, call), idname, aliases)
    if node[0] == 'name':
        return translation.reference(source, node[1], idname)
    code = writer.value(node)
    name = f'{Path(source.path).stem}__callback{len(translation.done)}'
    translation.done[name] = f'const {name} = (...args) => ({code})(...args);'
    return name


def constraint_structs(translation, blender, items):
    """{constraint type identifier: DNA struct name}; the Python panels are named after it."""
    identifiers = {value: identifier for value, identifier, _ in items['rna_enum_constraint_type_items']}
    text = (blender / 'blenkernel/intern/constraint.cc').read_text()
    out = {}
    for match in re.finditer(r'bConstraintTypeInfo CTI_\w+ = \{(.*?)\n\};', text, re.S):
        kind = re.search(r'CONSTRAINT_TYPE_\w+', match[1])
        struct = re.search(r'/\*struct_name\*/ "(\w+)"', match[1])
        if kind and struct and kind[0] in identifiers:
            out[identifiers[kind[0]]] = struct[1]
    return out


def walk_statements(statements):
    for statement in statements:
        yield statement
        for part in statement[1:]:
            if isinstance(part, tuple) and part and part[0] in ('block', 'if', 'for', 'foreach', 'while'):
                yield from walk_statements([part])
            elif statement[0] == 'block' and isinstance(part, list):
                yield from walk_statements(part)


def plain(node):
    while node and node[0] in ('paren',) or node and node[0] == 'unary' and node[1] == '&':
        node = node[1] if node[0] == 'paren' else node[2]
    return node


def text_of(node):
    """The string or name of an argument of a registration call."""
    node = plain(node)
    if node[0] == 'str':
        return ''.join(p[1:-1] for p in node[1])
    if node[0] == 'name':
        return node[1]
    if node[0] == 'call' and node[1][0] == 'name':
        return text_of(node[2][-1])
    raise Unsupported(f'registration argument {node[0]}')


def panel_trees(translation, source, function):
    """(type enumerator, panel) for every panel the registration function builds."""
    variables, roots = {}, []
    for statement in walk_statements(parse(function)):
        variable, value = None, None
        if statement[0] == 'declare':
            (name, value, _), = statement[3][:1]
            variable = name
        elif statement[0] == 'expr':
            value = statement[1]
            if value[0] == 'assign':
                target, value = value[2], value[3]
                if target[0] == 'member':
                    owner = variables.get(text_of(target[1]))
                    if owner is not None and target[2] == 'draw_header':
                        owner['header'] = translation.reference(source, text_of(value), function.name)
                    continue
                variable = text_of(target)
        if not value or value[0] != 'call' or value[1][0] != 'name':
            continue
        called, args = value[1][1], value[2]
        match = re.fullmatch(r'(gpencil_)?(modifier|shaderfx)_(sub)?panel_register', called)
        if not match:
            continue

        def reference(node):
            name = text_of(node)
            return None if name in ('nullptr', 'NULL') else translation.reference(source, name, function.name)

        if match[3]:
            _, ident, label, header, draw, parent = args
            panel = {'id': text_of(ident), 'label': text_of(label), 'header': reference(header),
                     'draw': reference(draw), 'panels': []}
            variables[text_of(parent)]['panels'].append(panel)
        else:
            panel = {'id': '', 'label': '', 'header': None, 'draw': reference(args[2]), 'panels': []}
            roots.append((text_of(args[1]), panel))
        if variable:
            variables[variable] = panel
    return roots


def enum_items(blender):
    """{table name: [(enumerator, identifier, name)]} of every RNA enum item table."""
    out = {}
    for path in sorted((blender / 'makesrna/intern').glob('rna_*.cc')):
        raw = path.read_text()
        macros = {name: body for name, body in re.findall(r'^#define (\w+) (.*)$', raw.replace('\\\n', ' '), re.M)}
        text = preprocess(raw)
        for match in re.finditer(r'EnumPropertyItem (rna_enum_\w+)\[\] = \{(.*?)\n\};', text, re.S):
            body = match[2]
            for _ in range(3):
                body = re.sub(r'\b\w+\b', lambda m: macros.get(m[0], m[0]), body)
            rows = re.findall(r'\{\s*([\w:]+),\s*"(\w+)",\s*([\w:]+),\s*(?:N_\()?"((?:[^"\\]|\\.)*)"', body)
            out[match[1]] = [(value, identifier, name) for value, identifier, _, name in rows]
    return out


# (position of `type`, `flags` and `is_disabled` in the struct, flag prefix)
INFO_FIELDS = {'ModifierTypeInfo': (5, 6, 18, 'eModifierTypeFlag_'),
               'ShaderFxTypeInfo': (3, 4, 8, 'eShaderFxTypeFlag_')}


def type_info(translation, source):
    """The type info struct of a file, as the header draw reads it."""
    for type_name, _, tokens in source.aggregates:
        struct = type_name.split()[-1]
        if struct not in INFO_FIELDS:
            continue
        type_at, flags_at, disabled_at, prefix = INFO_FIELDS[struct]
        parts = split_top(tokens)
        flags = 0
        for token in parts[flags_at]:
            if token.kind == 'id' and token.text.startswith(prefix):
                flags |= translation.constants[token.text]
        disabled = parts[disabled_at][-1].text if len(parts) > disabled_at else 'nullptr'
        kind = parts[type_at][-1].text
        scoped = f'ModifierTypeType::{kind}'
        return {'type': translation.constants.get(scoped, translation.constants.get(kind, 0)), 'flags': flags,
                'disabled': None if disabled == 'nullptr' else translation.reference(source, disabled, 'info')}
    return None


def modifier_panels(translation, blender, items):
    identifiers = {value: identifier for value, identifier, _ in items['rna_enum_object_modifier_type_items'] if value}
    fx_identifiers = {value: identifier for value, identifier, _ in items['rna_enum_object_shaderfx_type_items']}
    strip_identifiers = {value: identifier for value, identifier, _ in items['rna_enum_strip_modifier_type_items']}
    out = {'modifier': {}, 'shaderfx': {}, 'strip': {}}
    families = (('modifier', 'modifiers/intern', 'MOD_*.cc', identifiers),
                ('shaderfx', 'shader_fx/intern', 'FX_*.cc', fx_identifiers),
                ('strip', 'sequencer/intern/modifiers', '*.cc', strip_identifiers))
    for family, folder, pattern, names in families:
        for path in sorted((blender / folder).glob(pattern)):
            if '_panel_register' not in path.read_text():
                continue
            source = translation.source(path)
            info = type_info(translation, source)
            for function in list(source.functions.values()):
                body = {t.text for t in function.body}
                if not any(re.fullmatch(r'(gpencil_)?(modifier|shaderfx)_panel_register', t) for t in body):
                    continue
                for kind, panel in panel_trees(translation, source, function):
                    if kind not in names:
                        raise SystemExit(f'{path.name}: {kind} has no RNA identifier')
                    if info:
                        panel.update(info)
                    out[family][names[kind]] = panel
    return out


# ------------------------------------------------------------------ nodes

def node_files(blender):
    return sorted((blender / 'nodes').rglob('*.cc')) + [blender / 'editors/space_node/drawnode.cc']


# The context member each menu button callback reads its argument from.
MENU_CALLBACKS = {
    'MOD_ui_common__modifier_ops_extra_draw': ('OBJECT_MT_baku_modifier_ops', 'modifier'),
    'FX_ui_common__gpencil_shaderfx_ops_extra_draw': ('OBJECT_MT_baku_shaderfx_ops', 'shaderfx'),
    'modifier__modifier_ops_extra_draw': ('SEQUENCER_MT_baku_strip_modifier_ops', 'modifier'),
}


def menu_callbacks(code):
    used = set(re.findall(r'\.menu_fn\([^\n]*?, (\w+__\w+), ', code))
    unknown = used - set(MENU_CALLBACKS)
    if unknown:
        raise SystemExit(f'menu callbacks without a context member: {sorted(unknown)}')
    return [f'__menuCallback({name}, {json.dumps(MENU_CALLBACKS[name][0])}, {json.dumps(MENU_CALLBACKS[name][1])});'
            for name in sorted(used)]


# Templates of the interface library that are translated, by file; `cpp_templates.js` calls them.
TEMPLATE_FUNCTIONS = {
    'editors/interface/templates/interface_template_color_management.cc':
        ('template_colorspace_settings', 'template_colormanaged_view_settings'),
    'editors/space_image/image_buttons.cc':
        ('uiTemplateImageSettings', 'uiTemplateImageStereo3d', 'uiTemplateImageViews', 'uiTemplateImageFormatViews'),
}


def template_functions(translation, blender):
    for file, names in TEMPLATE_FUNCTIONS.items():
        source = translation.source(blender / file)
        for name in names:
            translation.reference(source, name, file)


def operator_callbacks(translation, blender, member):
    """{operator idname: function} for every `ot-><member> = …` of an operator type."""
    out = {}
    for folder in ('editors', 'io', 'windowmanager'):
        for path in sorted((blender / folder).rglob('*.cc')):
            if f'ot->{member} = ' not in path.read_text():
                continue
            source = translation.source(path)
            # Some types name themselves with a file constant (`OP_TRANSLATION`).
            names = dict(re.findall(r'\b(\w+)(?:\[\])? *=? +"(\w+_OT_\w+)"', source.text))
            for body in functions_with(source, member):
                words = [t.text for t in body]
                idname, function = None, None
                for index, word in enumerate(words):
                    if word == 'idname' and words[index - 2:index] == ['ot', '->']:
                        value = body[index + 2]
                        full = value.text[1:-1] if value.kind == 'str' else names.get(value.text)
                        if full:
                            idname = full.replace('_OT_', '.')
                            module, _, name = idname.partition('.')
                            idname = f'{module.lower()}.{name}'
                    elif word == member and words[index - 2:index] == ['ot', '->'] and words[index + 1] == '=':
                        function = words[words.index(';', index) - 1]
                if idname and function and function != 'nullptr':
                    out[idname] = (source, function)
    return out


def functions_with(source, word):
    """Every top-level function of a file whose body mentions `word`. Files register one node
    type per `node_register` in its own namespace, so all of them count, not just the first."""
    tokens = source.tokens
    index, out = 0, []
    text = source.text
    if word not in text:
        return out
    depth_names = []
    while index < len(tokens):
        if tokens[index].text == '{' and index and tokens[index - 1].text == ')':
            from blender_studio_cpp import closing
            end = closing(tokens, index)
            body = tokens[index + 1:end]
            if any(word in t.text for t in body):
                out.append(body)
            index = end + 1
            continue
        index += 1
    del depth_names
    return out


def registrations(translation, blender):
    """{node idname: {'buttons': js, 'buttons_ex': js, 'declare': (source, function)}} and the
    legacy type numbers drawnode.cc switches on."""
    nodes, legacy = {}, {}
    for path in node_files(blender):
        text = path.read_text()
        if 'node_type_base' not in text:
            continue
        source = translation.source(path)
        for body in functions_with(source, 'node_type_base'):
            current = None
            for index, token in enumerate(body):
                if token.text.endswith('node_type_base') or token.text == 'node_type_base_custom':
                    end = index
                    while end < len(body) and body[end].text != ';':
                        end += 1
                    words = body[index + 1:end]
                    strings = [t.text[1:-1] for t in words if t.kind == 'str']
                    if not strings:
                        continue
                    current = strings[0]
                    entry = nodes.setdefault(current, {})
                    numbers = [t.text for t in words if t.kind == 'id' and t.text in translation.constants]
                    if not numbers:
                        numbers = [t.text for t in words if t.kind == 'id' and t.text in source.constants]
                    if numbers:
                        legacy[translation.constants.get(numbers[-1], source.constants.get(numbers[-1]))] = current
                    entry.setdefault('source', source)
                elif token.text in ('draw_buttons', 'draw_buttons_ex', 'declare') and current \
                        and index + 1 < len(body) and body[index + 1].text == '=':
                    end = index + 2
                    while body[end].text != ';':
                        end += 1
                    name = body[end - 1].text
                    if name in ('nullptr', 'NULL'):
                        continue
                    nodes[current]['declare' if token.text == 'declare' else token.text[5:]] = (source, name)
    return nodes, legacy


def drawnode_switches(translation, blender, nodes, legacy):
    """`ntype->draw_buttons` assignments made by drawnode.cc's per-family switches."""
    source = translation.source(blender / 'editors/space_node/drawnode.cc')
    for function in source.functions.values():
        if not function.name.endswith('_set_butfunc'):
            continue
        for statement in walk_statements(parse(function)):
            if statement[0] != 'switch':
                continue
            labels, fresh = [], True
            for item in statement[2]:
                if item[0] == 'case':
                    if not fresh:
                        labels, fresh = [], True
                    node = plain(item[1])
                    labels.append(node[1])
                elif item[0] == 'break':
                    labels, fresh = [], True
                elif item[0] == 'expr' and item[1][0] == 'assign':
                    fresh = False
                    member = item[1][2][2]
                    name = text_of(item[1][3])
                    for label in labels:
                        number = translation.constants.get(label, source.constants.get(label))
                        idname = legacy.get(number)
                        if idname is None:
                            # Composite and shader types share numbers; the label names the family.
                            continue
                        family = {'SH': 'ShaderNode', 'CMP': 'CompositorNode', 'TEX': 'TextureNode',
                                  'NODE': 'Node', 'GEO': 'GeometryNode', 'FN': 'FunctionNode'}[label.split('_')[0]]
                        if not idname.startswith(family):
                            continue
                        nodes[idname][member[5:]] = (source, name)


def node_panels(translation, nodes):
    buttons = {}
    for idname, entry in sorted(nodes.items()):
        row = {}
        for key in ('buttons', 'buttons_ex'):
            if key in entry:
                source, name = entry[key]
                row[key] = translation.reference(source, name, idname)
        if row:
            buttons[idname] = row
    return buttons


# ------------------------------------------------------------------ DNA fields

def rna_fields(blender, wanted):
    """{RNA struct: {DNA field: [[kind, property, bit, negated]]}} from makesrna."""
    table = {}
    defines = {}        # def function -> [struct names]
    calls = {}          # def function -> helpers it calls with the struct
    for path in sorted((blender / 'makesrna/intern').glob('rna_*.cc')):
        text = preprocess(re.sub(r'/\*.*?\*/', ' ', path.read_text(), flags=re.S))
        for base, name, function in re.findall(r'\bdefine\(\s*"(\w+)",\s*"(\w+)",\s*(\w+)', text):
            defines.setdefault(function, []).append(name)
        current, function, prop = None, None, None
        statements = re.split(r';|\{|^\}', text, flags=re.M)
        for statement in statements:
            header = re.search(r'\b(?:void|StructRNA \*)\s*(\w+)\s*\(([^)]*)\)\s*$', statement.strip(), re.S)
            if header:
                function, prop = header[1], None
                current = ('function', function) if 'StructRNA *srna' in header[2] else None
                continue
            if match := re.search(r'RNA_def_struct(?:_ptr)?\(\s*brna,\s*"(\w+)"', statement):
                current, prop = match[1], None
            elif match := re.search(r'RNA_def_property\(\s*(\w+),\s*"(\w+)",\s*PROP_(\w+)', statement):
                prop = (match[2], match[3])
            elif match := re.search(r'\b(\w+)\(\s*(?:brna,\s*)?srna\b', statement):
                if function and not match[1].startswith('RNA_'):
                    calls.setdefault(function, []).append(match[1])
            elif match := re.search(r'RNA_def_property_(\w+?)_sdna\(\s*prop,\s*(?:"\w+"|nullptr),\s*"([\w.\[\]]+)"'
                                    r'(?:,\s*([^)]+))?\)', statement):
                if current is None or prop is None:
                    continue
                kind, field, extra = match[1], match[2], match[3]
                field = field.split('[')[0]
                leaf = field.split('.')[-1]
                if leaf not in wanted:
                    continue
                negated = 'negative' in kind
                bit = 0
                if extra and kind.startswith('boolean'):
                    expression = extra.split(',')[0]
                    bit = expression.strip()
                code = {'b': 'b', 'e': 'e', 'i': 'n', 'f': 'n', 's': 's', 'p': 'p', 'c': 'p'}[kind[0]]
                table.setdefault(current, {}).setdefault(leaf, []).append([code, prop[0], bit, int(negated)])
    # Node and other properties are written in functions that take the struct.
    def helpers(function, seen):
        yield function
        for helper in calls.get(function, []):
            if helper not in seen:
                seen.add(helper)
                yield from helpers(helper, seen)

    for function, names in defines.items():
        for helper in helpers(function, set()):
            for field, rows in table.get(('function', helper), {}).items():
                for name in names:
                    table.setdefault(name, {}).setdefault(field, []).extend(rows)
    return {k: v for k, v in table.items() if isinstance(k, str)}


def operator_enums(code):
    """The identifiers of the enum properties of the operators the draw code names, by value."""
    operators = json.loads((UI / 'rna_ui.json').read_text())['operators']
    out = {}
    for module, name in set(re.findall(r'"([A-Z0-9]+)_OT_(\w+)"', code)):
        idname = f'{module.lower()}.{name}'
        for prop in operators.get(idname, {}).get('properties', []):
            if prop.get('type') == 'ENUM' and prop.get('items'):
                values = {}
                for item in prop['items']:
                    if item[0]:
                        values[item[4] if len(item) > 4 else 0] = item[0]
                out.setdefault(idname, {})[prop['id']] = values
    return out


def operator_table(operators):
    return '{' + ','.join(f'{json.dumps(idname)}:{name}' for idname, name in sorted(operators.items())) + '}'


def main():
    # Constant folding of C casts in enumerators; those entries are skipped.
    warnings.filterwarnings('ignore', category=SyntaxWarning)
    parser = argparse.ArgumentParser()
    parser.add_argument('--source', required=True, type=Path)
    parser.add_argument('--output', type=Path, default=UI / 'bl_cpanels.js')
    parser.add_argument('--report', action='store_true', help='list every unresolved name and construct')
    args = parser.parse_args()
    blender = args.source / 'source/blender'
    translation = Translation(blender)
    items = enum_items(blender)

    template_functions(translation, blender)
    operators, poll_properties = (
        {idname: translation.reference(source, function, idname)
         for idname, (source, function) in sorted(operator_callbacks(translation, blender, member).items())}
        for member in ('ui', 'poll_property'))
    families = modifier_panels(translation, blender, items)
    nodes, legacy = registrations(translation, blender)
    drawnode_switches(translation, blender, nodes, legacy)
    buttons = node_panels(translation, nodes)
    declarations = {}
    for idname, entry in sorted(nodes.items()):
        if 'declare' in entry:
            source, name = entry['declare']
            try:
                items_of = declaration(translation, source, name, idname)
            except Unsupported as error:
                translation.errors.append(str(error))
                continue
            if items_of:
                declarations[idname] = items_of
    translation.run()
    fatal = list(translation.errors)
    fatal += [f'{user}: unknown name {name}' for name, user in sorted(translation.missing.items())]
    if fatal:
        for line in fatal:
            print(line)
        raise SystemExit(f'{len(fatal)} unsupported constructs or names')

    # Callback constants refer to functions, which are hoisted.
    code = '\n'.join(translation.done[name] for name in sorted(translation.done))
    wanted = set(re.findall(r'__fieldOf\([^\n]*?, "(\w+)"\)', code))
    wanted |= set(re.findall(r', "(\w+)"\)', code))
    wanted |= {'id'}
    fields = rna_fields(blender, wanted)
    for struct in fields.values():
        for rows in struct.values():
            for row in rows:
                if row[2]:
                    bit = 0
                    for part in re.findall(r'[\w:]+', str(row[2])):
                        value = translation.constants.get(part)
                        if value is None:
                            value = int(part, 0) if part[0].isdigit() else 0
                        bit |= value
                    row[2] = bit

    def table(value):
        text = json.dumps(value, separators=(',', ':'))
        text = re.sub(r'\["l","(\w+)"\]', r'["l",\1]', text)
        return re.sub(r'"(draw|header|disabled|buttons|buttons_ex|d)":"(\w+)"', r'"\1":\2', text)

    output = ['// Generated by tools/blender_studio_cpanels.py from the Blender 5.3.1 sources (GPL-2.0-or-later).',
              '// Ported under GPL-3.0-or-later. Do not edit.', code,
              f'const __CPANELS = {table(families)};', f'const __CNODES = {table(buttons)};',
              f'const __ITEM_ACCESSORS = {table(item_accessors(blender))};',
              f'const __COPERATORS = {operator_table(operators)};',
              f'const __CPOLL_PROPERTY = {operator_table(poll_properties)};',
              f'const __CNODE_DECLS = {table(declarations)};',
              f'const __NODE_LEGACY = {table({idname: number for number, idname in sorted(legacy.items(), key=lambda r: r[1])})};',
              f'const __CONSTRAINT_STRUCTS = {table(constraint_structs(translation, blender, items))};',
              f'const __OP_ENUMS = {table(operator_enums(code))};', *menu_callbacks(code),
              f'const __DNA_FIELDS = {table(fields)};']
    args.output.write_text('\n'.join(output) + '\n')
    print(f'{len(families["modifier"])} modifier, {len(families["shaderfx"])} effect and {len(families["strip"])} strip '
          f'modifier panel types; {len(buttons)} of {len(nodes)} node types with buttons, '
          f'{len(declarations)} with declared panels or layouts; '
          f'{len(translation.done)} functions')


if __name__ == '__main__':
    main()
