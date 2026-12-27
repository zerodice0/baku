"""A translator for the subset of C++ that Blender's interface draw functions use.

`Source(path)` finds the functions of a file; `translate(function)` parses a body with a
recursive-descent parser and writes it as JavaScript for the interface runtime. A construct
the parser or writer does not know raises `Unsupported`, so nothing is dropped silently.
"""
import json
import re
from dataclasses import dataclass, field

# Build options of the Blender the panels are compared with.
DEFINED = {'WITH_CYCLES', 'WITH_BULLET', 'WITH_MOD_REMESH', 'WITH_OPENSUBDIV', 'WITH_MOD_FLUID',
           'WITH_MOD_OCEANSIM', 'WITH_OPENVDB', 'WITH_ALEMBIC', 'WITH_USD', 'WITH_MANIFOLD', 'WITH_OCEANSIM',
           'WITH_INTERNATIONAL', 'WITH_FFTW3', 'WITH_FREESTYLE', 'WITH_IK_SOLVER', 'WITH_IK_ITASC',
           'WITH_AUDASPACE', 'WITH_CODEC_FFMPEG', 'WITH_OPENCOLORIO', 'WITH_OPENEXR', 'WITH_IMAGE_OPENEXR',
           'WITH_LIBMV', 'WITH_HYDRA', 'WITH_POTRACE', 'WITH_HARU', 'WITH_IO_WAVEFRONT_OBJ', 'WITH_XR_OPENXR'}


class Unsupported(Exception):
    pass


@dataclass
class Token:
    kind: str       # id, num, str, chr, punct, comment, end
    text: str
    line: int = 0


PUNCT = ['<<=', '>>=', '->*', '...', '::', '->', '++', '--', '<<', '>>', '<=', '>=', '==', '!=', '&&', '||',
         '+=', '-=', '*=', '/=', '%=', '&=', '|=', '^=', '{', '}', '(', ')', '[', ']', '<', '>', '=', '+', '-',
         '*', '/', '%', '&', '|', '^', '!', '~', '?', ':', ';', ',', '.', '#']
TOKEN = re.compile(r'''(?P<space>\s+)|(?P<comment>//[^\n]*|/\*.*?\*/)|(?P<raw>R"(\w*)\(.*?\)\4")
    |(?P<str>"(?:[^"\\\n]|\\.)*")|(?P<chr>'(?:[^'\\\n]|\\.)*')
    |(?P<num>0[xX](?:'?[0-9a-fA-F])+[uUlL]*
        |(?:\d(?:'?\d)*\.(?:\d(?:'?\d)*)?|\.\d+|\d(?:'?\d)*)(?:[eE][+-]?\d+)?[fFuUlL]*)
    |(?P<id>[A-Za-z_]\w*)|(?P<punct>''' + '|'.join(re.escape(p) for p in PUNCT) + ')', re.S | re.X)


def preprocess(text):
    """Drops directives and the branches of conditionals that this build leaves out."""
    text = text.replace('\\\n', ' ')
    out, stack = [], []
    for line in text.split('\n'):
        stripped = line.lstrip()
        if stripped.startswith('#'):
            directive = stripped[1:].strip()
            word = directive.split()[0] if directive else ''
            if word in ('if', 'ifdef', 'ifndef'):
                argument = directive[len(word):].split('//')[0].split('/*')[0].strip()
                if word == 'ifdef':
                    value = argument in DEFINED
                elif word == 'ifndef':
                    value = argument not in DEFINED
                else:
                    value = argument not in ('0', 'false')
                    match = re.fullmatch(r'(!?)\s*defined\s*\(?\s*(\w+)\s*\)?', argument)
                    if match:
                        value = (match[2] in DEFINED) != bool(match[1])
                stack.append([value, value])
            elif word == 'else' and stack:
                stack[-1][0] = not stack[-1][1]
            elif word == 'elif' and stack:
                stack[-1][0] = not stack[-1][1]
            elif word == 'endif' and stack:
                stack.pop()
            out.append('')
            continue
        out.append(line if all(s[0] for s in stack) else '')
    return '\n'.join(out)


def tokenize(text):
    tokens, position, line = [], 0, 1
    while position < len(text):
        match = TOKEN.match(text, position)
        if match is None:
            raise Unsupported(f'line {line}: cannot tokenize {text[position:position + 20]!r}')
        kind = match.lastgroup
        value = match[0]
        if kind not in ('space', 'comment'):
            tokens.append(Token('str' if kind == 'raw' else kind,
                                value.replace("'", '') if kind == 'num' else value, line))
        line += value.count('\n')
        position = match.end()
    return tokens


def closing(tokens, start):
    """The index of the bracket that closes `tokens[start]`."""
    pairs = {'(': ')', '{': '}', '[': ']'}
    opening, end = tokens[start].text, pairs[tokens[start].text]
    depth = 0
    for index in range(start, len(tokens)):
        text = tokens[index].text
        if tokens[index].kind != 'punct':
            continue
        if text == opening:
            depth += 1
        elif text == end:
            depth -= 1
            if depth == 0:
                return index
    raise Unsupported(f'line {tokens[start].line}: unbalanced {opening}')


@dataclass
class Function:
    name: str
    params: list        # (type text, name)
    body: list          # tokens between the braces
    returns: str
    path: str
    line: int


class Source:
    """The top-level functions and aggregate definitions of one C++ file."""

    def __init__(self, path):
        self.path = str(path)
        self.text = preprocess(path.read_text())
        self.tokens = tokenize(self.text)
        self.functions = {}
        self.aggregates = []        # (type tokens text, variable name, initializer tokens)
        self._scan(0, len(self.tokens))

    def _scan(self, start, end):
        tokens = self.tokens
        head = start        # first token of the current declaration
        index = start
        while index < end:
            text = tokens[index].text
            if text == ';':
                head = index = index + 1
                continue
            if text == '(' or text == '[':
                index = closing(tokens, index) + 1
                continue
            if text == '{':
                stop = closing(tokens, index)
                words = [t.text for t in tokens[head:index]]
                if 'namespace' in words or words[:1] == ['extern']:
                    self._scan(index + 1, stop)
                elif any(w in ('struct', 'class', 'enum', 'union') for w in words[:3]) and '(' not in words:
                    pass
                elif '=' in words and '(' not in words[:words.index('=')]:
                    at = words.index('=')
                    self.aggregates.append((' '.join(words[:at - 1]), words[at - 1], tokens[index + 1:stop]))
                else:
                    self._function(head, index, stop)
                head = index = stop + 1
                continue
            index += 1

    def _function(self, head, brace, stop):
        tokens = self.tokens
        # The last parenthesized group before the brace (or a constructor's initializer) holds
        # the parameters.
        index = head
        while index < brace:
            if tokens[index].text == '<':
                depth = 0
                while index < brace:
                    depth += {'<': 1, '>': -1, '>>': -2}.get(tokens[index].text, 0)
                    index += 1
                    if depth <= 0:
                        break
                continue
            if tokens[index].text == '(' and index > head and tokens[index - 1].kind == 'id':
                break
            index += 1
        if index >= brace:
            return
        end = closing(tokens, index)
        name = tokens[index - 1].text
        params = []
        for part in split_top(tokens[index + 1:end]):
            while part and any(t.text == '=' for t in part):
                part = part[:[t.text for t in part].index('=')]
            if not part or [t.text for t in part] == ['void']:
                continue
            if part[-1].text == ']':
                part = part[:[t.text for t in part].index('[')]
            if part[-1].kind == 'id' and len(part) > 1 and part[-2].text not in ('::',):
                params.append((' '.join(t.text for t in part[:-1]), part[-1].text))
            else:
                params.append((' '.join(t.text for t in part), None))
        returns = ' '.join(t.text for t in tokens[head:index - 1])
        self.functions.setdefault(name, Function(name, params, tokens[brace + 1:stop], returns, self.path,
                                                 tokens[brace].line))


def split_top(tokens, separator=','):
    out, current, depth = [], [], 0
    for token in tokens:
        if token.kind == 'punct':
            if token.text in '([{<':
                depth += 1
            elif token.text in ')]}>':
                depth -= 1
            elif token.text == '>>':
                depth -= 2
            elif token.text == separator and depth == 0:
                out.append(current)
                current = []
                continue
        current.append(token)
    if current or out:
        out.append(current)
    return out


# ------------------------------------------------------------------ parser
# Nodes are tuples whose first element is the kind.

BUILTIN_TYPES = {'bool', 'char', 'short', 'int', 'long', 'float', 'double', 'void', 'size_t', 'uint', 'uchar',
                 'ushort', 'int8_t', 'int16_t', 'int32_t', 'int64_t', 'uint8_t', 'uint16_t', 'uint32_t',
                 'uint64_t', 'auto', 'unsigned', 'signed'}
QUALIFIERS = {'static', 'const', 'constexpr', 'inline', 'struct', 'enum', 'volatile', 'class', 'typename'}
# Templates of the socket item lists; their argument names the node's accessor.
ACCESSOR_TEMPLATES = {'draw_items_list_with_operators', 'draw_active_item_props', 'draw_extend_socket_fn'}
# Calls that also return a value through the pointer argument at this position.
OUT_ARGUMENTS = {'BKE_modifiers_get_cage_index': 2}
CASTS = {'static_cast', 'reinterpret_cast', 'const_cast', 'dynamic_cast', 'id_cast', 'blender::id_cast'}
TEMPLATE_CALLS = CASTS | {'std::make_optional', 'std::max', 'std::min', 'std::clamp', 'MEM_new', 'std::optional',
                          'Vector', 'blender::Vector', 'Span', 'std::array', 'IndexRange', 'std::get', 'std::nullopt'}
BINARY = [('||',), ('&&',), ('|',), ('^',), ('&',), ('==', '!='), ('<', '>', '<=', '>='), ('<<', '>>'), ('+', '-'),
          ('*', '/', '%')]
ASSIGN = {'=', '+=', '-=', '*=', '/=', '%=', '&=', '|=', '^=', '<<=', '>>='}


class Parser:
    def __init__(self, tokens, where):
        self.tokens = tokens
        self.i = 0
        self.where = where

    def peek(self, offset=0):
        index = self.i + offset
        return self.tokens[index] if index < len(self.tokens) else Token('end', '', 0)

    def is_(self, *texts):
        return self.peek().text in texts and self.peek().kind in ('punct', 'id')

    def take(self):
        token = self.peek()
        self.i += 1
        return token

    def fail(self, message=None):
        token = self.peek()
        context = ' '.join(t.text for t in self.tokens[max(0, self.i - 6):self.i + 8])
        raise Unsupported(f'{self.where}:{token.line}: {message or "unexpected"} near `{context}`')

    def expect(self, text):
        if self.peek().text != text:
            self.fail(f'expected {text!r}')
        return self.take()

    def accept(self, *texts):
        if self.is_(*texts):
            return self.take().text
        return None

    # ---- types

    def skip_angles(self):
        depth = 0
        while True:
            text = self.take().text
            depth += {'<': 1, '>': -1, '>>': -2}.get(text, 0)
            if not text:
                self.fail('unclosed <')
            if depth <= 0:
                return

    def type_name(self):
        """Reads `a::b<c> * const &`; returns (name, pointer depth) or None without moving."""
        start = self.i
        while self.peek().text in QUALIFIERS:
            self.i += 1
        token = self.peek()
        if token.kind != 'id' and token.text != '::':
            self.i = start
            return None
        parts = []
        if token.text in BUILTIN_TYPES:
            while self.peek().text in BUILTIN_TYPES or self.peek().text == 'const':
                parts.append(self.take().text)
            name = ' '.join(p for p in parts if p != 'const')
        else:
            self.accept('::')
            name = self.take().text
            while True:
                if self.peek().text == '<':
                    save = self.i
                    try:
                        self.skip_angles()
                    except Unsupported:
                        self.i = save
                        break
                if self.peek().text == '::' and self.peek(1).kind == 'id':
                    self.i += 1
                    name += '::' + self.take().text
                    continue
                break
        stars = 0
        while self.peek().text in ('*', '&', 'const') or self.peek().text == '&&' and name == 'auto':
            stars += self.take().text == '*'
        return name, stars

    def declaration(self):
        """A declaration statement without its terminator, or None without moving."""
        start = self.i
        typed = self.type_name()
        if typed is None:
            return None
        name = self.peek()
        if typed[0] == 'auto' and name.text == '[':
            end = closing(self.tokens, self.i)
            names = [t.text for t in self.tokens[self.i + 1:end] if t.kind == 'id']
            self.i = end + 1
            self.expect('=')
            return ('bind', names, self.expression_no_comma())
        if name.kind != 'id' or name.text in ('return', 'if') or self.peek(1).text not in ('=', ';', '(', '{', '[',
                                                                                         ',', ':'):
            self.i = start
            return None
        out = []
        while True:
            name = self.take().text
            init = None
            array = False
            while self.peek().text == '[':
                array = True
                self.i = closing(self.tokens, self.i) + 1
            if self.accept('='):
                init = self.expression_no_comma()
            elif self.peek().text == '(':
                end = closing(self.tokens, self.i)
                args = self.arguments(end)
                init = args[0] if len(args) == 1 else ('construct', typed[0], args)
            elif self.peek().text == '{':
                end = closing(self.tokens, self.i)
                args = self.arguments(end)
                init = args[0] if len(args) == 1 and typed[0] != 'PointerRNA' else ('construct', typed[0], args)
            out.append((name, init, array))
            if not self.accept(','):
                break
            while self.peek().text in ('*', '&', 'const'):
                self.i += 1
        return ('declare', typed[0], typed[1], out)

    def arguments(self, end):
        """The comma separated expressions up to the bracket at `end`, which is consumed."""
        self.i += 1
        out = []
        while self.i < end:
            out.append(self.expression_no_comma())
            if not self.accept(','):
                break
        if self.i != end:
            self.fail('bad argument list')
        self.i = end + 1
        return out

    # ---- statements

    def statements(self):
        out = []
        while self.i < len(self.tokens):
            out.append(self.statement())
        return out

    def statement(self):
        token = self.peek()
        text = token.text
        if text == '{':
            end = closing(self.tokens, self.i)
            self.i += 1
            body = []
            while self.i < end:
                body.append(self.statement())
            self.i = end + 1
            return ('block', body)
        if text == ';':
            self.i += 1
            return ('block', [])
        if text == 'if':
            self.i += 1
            self.accept('constexpr')
            self.expect('(')
            init = None
            declared = self.declaration()
            if declared is not None and self.accept(';'):
                init, declared = declared, None
            if declared is not None:
                condition = None
            else:
                condition = self.expression()
            self.expect(')')
            then = self.statement()
            other = self.statement() if self.accept('else') else None
            return ('if', init, declared, condition, then, other)
        if text == 'for':
            self.i += 1
            self.expect('(')
            init = self.declaration() if self.peek().text != ';' else None
            if init is not None and self.accept(':'):
                iterable = self.expression()
                self.expect(')')
                return ('foreach', init, iterable, self.statement())
            if init is None and self.peek().text != ';':
                init = ('expr', self.expression())
            self.expect(';')
            condition = None if self.peek().text == ';' else self.expression()
            self.expect(';')
            step = None if self.peek().text == ')' else self.expression()
            self.expect(')')
            return ('for', init, condition, step, self.statement())
        if text == 'LISTBASE_FOREACH' or text == 'LISTBASE_FOREACH_INDEX':
            self.i += 1
            self.expect('(')
            self.type_name()
            self.expect(',')
            name = self.take().text
            self.expect(',')
            iterable = self.expression_no_comma()
            self.expect(')')
            return ('foreach', ('declare', '', 0, [(name, None, False)]), iterable, self.statement())
        if text == 'RNA_BEGIN':
            self.i += 1
            self.expect('(')
            owner = self.expression_no_comma()
            self.expect(',')
            name = self.take().text
            self.expect(',')
            collection = self.expression_no_comma()
            self.expect(')')
            body = self.statement()
            self.expect('RNA_END')
            self.expect(';')
            iterable = ('call', ('name', 'RNA_collection_get'), [owner, collection])
            return ('foreach', ('declare', '', 0, [(name, None, False)]), iterable, body)
        if text == 'while':
            self.i += 1
            self.expect('(')
            condition = self.expression()
            self.expect(')')
            return ('while', condition, self.statement())
        if text == 'do':
            self.i += 1
            body = self.statement()
            self.expect('while')
            self.expect('(')
            condition = self.expression()
            self.expect(')')
            self.expect(';')
            return ('do', body, condition)
        if text == 'switch':
            self.i += 1
            self.expect('(')
            subject = self.expression()
            self.expect(')')
            end = closing(self.tokens, self.i)
            self.i += 1
            cases = []
            while self.i < end:
                if self.accept('case'):
                    label = self.conditional()
                    self.expect(':')
                    cases.append(('case', label))
                elif self.accept('default'):
                    self.expect(':')
                    cases.append(('default',))
                else:
                    cases.append(self.statement())
            self.i = end + 1
            return ('switch', subject, cases)
        if text == 'return':
            self.i += 1
            value = None if self.peek().text == ';' else self.expression()
            self.expect(';')
            return ('return', value)
        if text in ('break', 'continue'):
            self.i += 1
            self.expect(';')
            return (text,)
        if text in ('using', 'static_assert'):
            while self.take().text != ';':
                pass
            return ('block', [])
        if text in ('goto', 'try', 'new', 'delete'):
            self.fail(f'{text} statement')
        if token.kind == 'id' and text.startswith('BLI_assert'):
            self.i += 1
            self.i = closing(self.tokens, self.i) + 1
            self.expect(';')
            return ('block', [])
        declared = self.declaration()
        if declared is not None:
            self.expect(';')
            return declared
        value = self.expression()
        self.expect(';')
        return ('expr', value)

    # ---- expressions

    def expression(self):
        value = self.expression_no_comma()
        while self.accept(','):
            value = ('comma', value, self.expression_no_comma())
        return value

    def expression_no_comma(self):
        left = self.conditional()
        if self.peek().text in ASSIGN and self.peek().kind == 'punct':
            op = self.take().text
            return ('assign', op, left, self.expression_no_comma())
        return left

    def conditional(self):
        value = self.binary(0)
        if self.accept('?'):
            then = self.expression_no_comma()
            self.expect(':')
            return ('ternary', value, then, self.expression_no_comma())
        return value

    def binary(self, level):
        if level == len(BINARY):
            return self.unary()
        value = self.binary(level + 1)
        while self.peek().kind == 'punct' and self.peek().text in BINARY[level]:
            op = self.take().text
            value = ('binary', op, value, self.binary(level + 1))
        return value

    def unary(self):
        text = self.peek().text
        if self.peek().kind == 'punct' and text in ('!', '-', '+', '~', '*', '&', '++', '--'):
            self.i += 1
            return ('unary', text, self.unary())
        if text == 'sizeof':
            self.i += 1
            self.i = closing(self.tokens, self.i) + 1
            return ('num', '0')
        if text == '(':
            cast = self.c_cast()
            if cast is not None:
                return cast
        return self.postfix()

    def c_cast(self):
        start = self.i
        end = closing(self.tokens, start)
        inside = self.tokens[start + 1:end]
        if not inside or end + 1 >= len(self.tokens):
            return None
        self.i = start + 1
        typed = self.type_name()
        if typed is None or self.i != end:
            self.i = start
            return None
        name, stars = typed
        after = self.tokens[end + 1]
        builtin = all(part in BUILTIN_TYPES for part in name.split())
        pointer = stars > 0 and (after.kind in ('id', 'str', 'num') or after.text in ('(', '&', '*'))
        if not (pointer or builtin and (after.kind in ('id', 'str', 'num') or after.text in ('(', '!', '&'))):
            self.i = start
            return None
        self.i = end + 1
        return ('cast', name, stars, self.unary())

    def postfix(self):
        value = self.primary()
        while True:
            text = self.peek().text
            if self.peek().kind != 'punct':
                return value
            if text in ('.', '->'):
                self.i += 1
                self.accept('template')
                name = self.take().text
                if name in ('data_as', 'default_value_typed') and self.peek().text == '<':
                    self.skip_angles()
                value = ('member', value, name)
            elif text == '(':
                end = closing(self.tokens, self.i)
                value = ('call', value, self.arguments(end))
            elif text == '[':
                self.i += 1
                index = self.expression()
                self.expect(']')
                value = ('index', value, index)
            elif text in ('++', '--'):
                self.i += 1
                value = ('postfix', text, value)
            else:
                return value

    def lambda_(self):
        self.i = closing(self.tokens, self.i) + 1
        names = []
        if self.peek().text == '(':
            end = closing(self.tokens, self.i)
            for part in split_top(self.tokens[self.i + 1:end]):
                if part:
                    names.append(part[-1].text if part[-1].kind == 'id' else f'_{len(names)}')
            self.i = end + 1
        while self.peek().text != '{':
            if not self.take().text:
                self.fail('bad lambda')
        return ('lambda', names, self.statement())

    def primary(self):
        token = self.peek()
        if token.kind == 'num':
            self.i += 1
            return ('num', token.text)
        if token.kind == 'str':
            parts = []
            while self.peek().kind == 'str':
                parts.append(self.take().text)
                if self.peek().kind == 'id' and self.peek().text.startswith('_'):
                    self.i += 1
            return ('str', parts)
        if token.kind == 'chr':
            self.i += 1
            return ('chr', token.text)
        if token.text == '(':
            self.i += 1
            value = self.expression()
            self.expect(')')
            return ('paren', value)
        if token.text == '{':
            end = closing(self.tokens, self.i)
            if end > self.i + 1 and self.tokens[self.i + 1].text == '.':
                self.i += 1
                pairs = []
                while self.i < end:
                    self.expect('.')
                    key = self.take().text
                    self.expect('=')
                    pairs.append((key, self.expression_no_comma()))
                    if not self.accept(','):
                        break
                self.i = end + 1
                return ('record', pairs)
            return ('list', self.arguments(end))
        if token.text == '[':
            return self.lambda_()
        if token.kind == 'id' or token.text == '::':
            self.accept('::')
            name = self.take().text
            while True:
                if self.peek().text == '::' and self.peek(1).kind == 'id':
                    self.i += 1
                    name += '::' + self.take().text
                    continue
                if self.peek().text == '<' and name.split('::')[-1] in ACCESSOR_TEMPLATES:
                    self.i += 1
                    accessor = self.type_name()[0]
                    self.expect('>')
                    return ('template', name, accessor)
                if self.peek().text == '<' and (name in TEMPLATE_CALLS or name.split('::')[-1] in CASTS):
                    self.skip_angles()
                    continue
                break
            if self.peek().text == '{' and ('::' in name or name[:1].isupper() and name[1:2].islower()):
                end = closing(self.tokens, self.i)
                return ('construct', name, self.primary()[1] if end else [])
            return ('name', name)
        self.fail()


# ------------------------------------------------------------------ writer

LAYOUT_METHODS = {
    'row', 'column', 'column_flow', 'grid_flow', 'box', 'split', 'panel', 'panel_prop',
    'panel_prop_with_bool_header', 'prop', 'prop_search', 'prop_enum', 'props_enum', 'prop_menu_enum',
    'prop_with_popover', 'prop_with_menu', 'prop_tabs_enum', 'prop_decorator', 'decorator', 'op', 'op_enum',
    'op_menu_enum', 'op_menu_hold', 'menu', 'menu_fn', 'menu_fn_argN', 'menu_contents', 'popover', 'label',
    'label_multiline', 'separator', 'separator_spacer', 'context_ptr_set', 'context_string_set', 'active_set',
    'enabled_set', 'use_property_split_set', 'use_property_decorate_set', 'emboss_set', 'alignment_set',
    'scale_x_set', 'scale_y_set', 'ui_units_x_set', 'ui_units_y_set', 'red_alert_set', 'active_default_set',
    'activate_init_set', 'operator_context_set', 'fixed_size_set', 'block', 'active', 'enabled', 'textbox_with_state',
    'use_property_split', 'use_property_decorate', 'operator_context', 'emboss', 'alignment',
    'scale_x', 'scale_y', 'ui_units_x', 'ui_units_y', 'red_alert', 'op_menu_enum_id', 'progress', 'textbox',
}
# Calls that write one of their arguments.
# Formatting functions whose first argument receives the text.
WRITE_FIRST = {'BLI_str_format_int_grouped', 'BLI_str_format_byte_unit'}
PRINTF = {'SNPRINTF': 0, 'SNPRINTF_UTF8': 0, 'BLI_snprintf': 1, 'BLI_snprintf_utf8': 1, 'BLI_sprintf': 0,
          'BLI_snprintf_rlen': 1, 'BLI_snprintf_utf8_rlen': 1, 'SNPRINTF_UTF8_RLEN': 0}
STRCOPY = {'STRNCPY': (0, 1), 'STRNCPY_UTF8': (0, 1), 'BLI_strncpy': (0, 1), 'BLI_strncpy_utf8': (0, 1),
           'STRNCPY_UTF8_RLEN': (0, 1)}
STRCAT = {'BLI_strncat': (0, 1), 'STRNCAT': (0, 1)}
IDENTITY = {'runtime', 'IFACE_', 'RPT_', 'TIP_', 'N_', 'BLT_TIP_', 'DATA_'}
CONTEXT_IDENTITY = {'CTX_IFACE_', 'CTX_TIP_', 'CTX_RPT_', 'CTX_DATA_', 'pgettext', 'BLT_translate_do_iface',
                    'BLT_pgettext'}
STRING_TYPES = {'std::string', 'StringRefNull', 'StringRef'}
JS_RESERVED = {'function', 'in', 'var', 'let', 'arguments', 'eval', 'with', 'yield', 'await', 'export', 'import',
               'package', 'interface', 'default', 'new', 'delete', 'this', 'super', 'typeof', 'instanceof', 'of'}


class Writer:
    """Writes parsed statements as JavaScript. `resolve(name, call)` says how a free name is
    written: it returns the JavaScript name or raises."""

    def __init__(self, constants, resolve, where, aliases=None):
        self.aliases = aliases or {}
        self.enum_types = {k.rsplit('::', 1)[0].split('::')[-1] for k in constants if '::' in k}
        self.constants = constants
        self.resolve = resolve
        self.where = where
        self.scopes = [set()]
        self.pointers = set()
        self.used_constants = set()

    def declare(self, name):
        self.scopes[-1].add(name)
        return self.local(name)

    def local(self, name):
        return name + '_' if name in JS_RESERVED else name

    def is_local(self, name):
        return any(name in scope for scope in self.scopes)

    def is_pointer(self, node):
        """Whether the expression is a `PointerRNA` variable."""
        while node[0] == 'paren' or node[0] == 'unary' and node[1] in ('*', '&'):
            node = node[1] if node[0] == 'paren' else node[2]
        return node[0] == 'name' and node[1] in self.pointers

    def block(self, statements):
        self.scopes.append(set())
        out = ''.join(self.statement(s) for s in statements)
        self.scopes.pop()
        return out

    def braced(self, statement):
        statements = statement[1] if statement[0] == 'block' else [statement]
        return '{' + self.block(statements) + '}'

    def statement(self, node):
        kind = node[0]
        if kind == 'block':
            return '{' + self.block(node[1]) + '}' if node[1] else ''
        if kind == 'expr':
            if node[1] == ('name', 'ATTR_FALLTHROUGH'):
                return ''
            return self.value(node[1]) + ';\n'
        if kind == 'declare':
            return self.declaration(node) + ';\n'
        if kind == 'bind':
            value = self.value(node[2])
            return 'let [' + ','.join(self.declare(n) for n in node[1]) + '] = __bind(' + value + ');\n'
        if kind == 'if':
            _, init, declared, condition, then, other = node
            self.scopes.append(set())
            prefix = ''
            if init is not None:
                prefix = self.statement(init)
            if declared is not None:
                prefix += self.declaration(declared) + ';\n'
                test = self.local(declared[3][0][0])
            else:
                test = self.value(condition)
            out = f'if ({test}) {self.braced(then)}'
            if other is not None:
                out += ' else ' + (self.statement(other) if other[0] == 'if' and not other[1] and not other[2]
                                   else self.braced(other))
            self.scopes.pop()
            return '{' + prefix + out + '}\n' if prefix else out + '\n'
        if kind == 'foreach':
            _, declared, iterable, body = node
            source = self.value(iterable)
            self.scopes.append(set())
            if declared[0] == 'bind':
                target = '[' + ','.join(self.declare(n) for n in declared[1]) + ']'
            else:
                target = self.declare(declared[3][0][0])
            out = f'for (let {target} of __items({source})) {self.braced(body)}\n'
            self.scopes.pop()
            return out
        if kind == 'for':
            _, init, condition, step, body = node
            self.scopes.append(set())
            first = '' if init is None else (self.declaration(init) if init[0] == 'declare' else self.value(init[1]))
            test = '' if condition is None else self.value(condition)
            after = '' if step is None else self.value(step)
            out = f'for ({first}; {test}; {after}) {self.braced(body)}\n'
            self.scopes.pop()
            return out
        if kind == 'while':
            return f'while ({self.value(node[1])}) {self.braced(node[2])}\n'
        if kind == 'do':
            return f'do {self.braced(node[1])} while ({self.value(node[2])});\n'
        if kind == 'switch':
            out = f'switch (__cint({self.value(node[1])})) {{\n'
            self.scopes.append(set())
            for item in node[2]:
                if item[0] == 'case':
                    out += f'case {self.value(item[1])}: '
                elif item[0] == 'default':
                    out += 'default: '
                else:
                    out += self.statement(item)
            self.scopes.pop()
            return out + '}\n'
        if kind == 'return':
            return 'return;\n' if node[1] is None else f'return {self.value(node[1])};\n'
        if kind in ('break', 'continue'):
            return kind + ';\n'
        raise Unsupported(f'{self.where}: statement {kind}')

    def declaration(self, node):
        _, type_name, stars, variables = node
        out = []
        if type_name == 'PointerRNA':
            self.pointers.update(v[0] for v in variables)
        else:
            self.pointers.difference_update(v[0] for v in variables)
        for name, init, array in variables:
            if init is None:
                if type_name in STRING_TYPES or array and type_name == 'char':
                    value = '""'
                elif array:
                    value = '[]'
                elif type_name == 'PointerRNA' and not stars:
                    value = 'null'
                else:
                    value = 'null' if stars else '0'
            else:
                value = self.value(init)
                if not stars and type_name in ('int', 'short', 'char', 'int8_t', 'int16_t', 'int32_t', 'uint8_t',
                                               'uint32_t', 'int64_t') and not array:
                    value = f'__cint({value})'
            out.append(f'{self.declare(name)} = {value}')
        return 'let ' + ', '.join(out)

    def constant(self, name):
        """The JavaScript form of an enumerator or interface constant, or None."""
        if name.startswith('ICON_'):
            return json.dumps(name[5:])
        short = name.split('::')[-1]
        if name in ('nullptr', 'NULL', 'std::nullopt'):
            return 'null'
        if name in ('true', 'false'):
            return name
        if name == 'std::string::npos':
            return '-1'
        if short in ('ITEM_NONE', 'UI_ITEM_NONE'):
            return '0'
        candidates = [name]
        parts = name.split('::')
        for start in range(1, len(parts)):
            candidates.append('::'.join(parts[start:]))
        for candidate in candidates:
            if candidate in self.constants:
                self.used_constants.add(candidate)
                value = self.constants[candidate]
                return json.dumps(value)
        return None

    def target(self, node):
        """An assignable form."""
        while node[0] == 'paren' or node[0] == 'unary' and node[1] in ('*', '&'):
            node = node[1] if node[0] == 'paren' else node[2]
        if node[0] == 'name':
            if not self.is_local(node[1]):
                return self.resolve(node[1], False)
            return self.local(node[1])
        if node[0] == 'index':
            return f'{self.value(node[1])}[{self.value(node[2])}]'
        if node[0] == 'member':
            return f'__ref_of({self.value(node[1])}).{node[2]}'
        raise Unsupported(f'{self.where}: cannot assign to {node[0]}')

    def value(self, node):
        kind = node[0]
        if kind == 'num':
            text = node[1]
            if text.startswith(('0x', '0X')):
                return text.rstrip('uUlL')
            text = text.rstrip('fFuUlL') or '0'
            if text.endswith('.'):
                text += '0'
            return text.lstrip('0') or '0' if re.fullmatch(r'0\d+', text) else text
        if kind == 'str':
            return json.dumps(''.join(json.loads(json_string(p)) for p in node[1]))
        if kind == 'chr':
            inner = node[1][1:-1]
            return str(ord(inner.encode().decode('unicode_escape')))
        if kind == 'name':
            name = node[1]
            if self.is_local(name):
                return self.local(name)
            constant = self.constant(name)
            if constant is not None:
                return constant
            return self.resolve(name, False)
        if kind == 'paren':
            return f'({self.value(node[1])})'
        if kind == 'comma':
            return f'({self.value(node[1])}, {self.value(node[2])})'
        if kind == 'unary':
            op, operand = node[1], node[2]
            if op in ('*', '&'):
                return self.value(operand)
            if op in ('++', '--'):
                return f'{op}{self.target(operand)}'
            return f'{op}({self.value(operand)})'
        if kind == 'postfix':
            return f'{self.target(node[2])}{node[1]}'
        if kind == 'binary':
            op = node[1]
            left, right = self.value(node[2]), self.value(node[3])
            return f'({left} {op} {right})'
        if kind == 'ternary':
            return f'({self.value(node[1])} ? {self.value(node[2])} : {self.value(node[3])})'
        if kind == 'assign':
            op, left, right = node[1], node[2], self.value(node[3])
            return f'{self.target(left)} {op} {right}'
        if kind == 'cast':
            value = self.value(node[3])
            if not node[2] and node[1] in ('int', 'short', 'char', 'long'):
                return f'__cint({value})'
            if not node[2] and node[1] == 'bool':
                return f'!!({value})'
            return value
        if kind == 'member':
            if self.is_pointer(node[1]):
                if node[2] in ('data', 'type'):
                    return self.value(node[1])
                if node[2] == 'owner_id':
                    return f'__ownerOf({self.value(node[1])})'
            return f'__fieldOf({self.value(node[1])}, "{node[2]}")'
        if kind == 'index':
            return f'__index_of({self.value(node[1])}, {self.value(node[2])})'
        if kind == 'list':
            return '[' + ', '.join(self.value(v) for v in node[1]) + ']'
        if kind == 'record':
            return '({' + ', '.join(f'{k}: {self.value(v)}' for k, v in node[1]) + '})'
        if kind == 'construct':
            name = node[1].split('::')[-1]
            args = [self.value(a) for a in node[2]]
            if name in ('PointerRNA', 'PointerRNAwithPrefix'):
                return 'null'
            if node[1] in STRING_TYPES:
                return f'__cstr({args[0]})' if args else '""'
            if name == 'optional':
                return args[0] if args else 'null'
            return '[' + ', '.join(args) + ']'
        if kind == 'lambda':
            self.scopes.append(set())
            names = [self.declare(n) for n in node[1]]
            body = self.braced(node[2])
            self.scopes.pop()
            return f'(({", ".join(names)}) => {body})'
        if kind == 'call':
            return self.call(node[1], node[2])
        raise Unsupported(f'{self.where}: expression {kind}')

    def call(self, callee, args):
        if callee[0] == 'member':
            obj, method = callee[1], callee[2]
            values = ', '.join(self.value(a) for a in args)
            if method == 'data_as':
                return self.value(obj)
            if method in LAYOUT_METHODS:
                return f'{self.value(obj)}.{method}({values})'
            return f'__call({self.value(obj)}, "{method}"{", " if values else ""}{values})'
        if callee[0] == 'template':
            _, name, accessor = callee
            values = ''.join(', ' + self.value(a) for a in args)
            accessor = self.aliases.get(accessor, accessor)
            target = self.resolve(name.split('::')[-1], True)
            return f'{target}({json.dumps(accessor.split("::")[-1])}{values})'
        if callee[0] != 'name':
            values = ', '.join(self.value(a) for a in args)
            return f'{self.value(callee)}({values})'
        name = callee[1]
        short = name.split('::')[-1]
        if self.is_local(name):
            return f'{self.local(name)}({", ".join(self.value(a) for a in args)})'
        if short in IDENTITY or short == 'make_optional' or name in CASTS or short == 'id_cast' \
                or len(args) == 1 and (short in self.enum_types or short in BUILTIN_TYPES):
            return self.value(args[0])
        if short in CONTEXT_IDENTITY:
            return self.value(args[-1])
        if short in ('int', 'short') and len(args) == 1:
            return f'__cint({self.value(args[0])})'
        if short in ('float', 'double') and len(args) == 1:
            return self.value(args[0])
        if short == 'bool' and len(args) == 1:
            return f'!!({self.value(args[0])})'
        if short == 'string' or name in STRING_TYPES:
            return f'__cstr({self.value(args[0])})' if args else '""'
        if short == 'GS' and len(args) == 1 and args[0][0] == 'member':
            return f'__idCode({self.value(args[0][1])})'
        if short == 'ELEM':
            return '__ELEM(' + ', '.join(self.value(a) for a in args) + ')'
        if short in WRITE_FIRST:
            rest = ', '.join(self.value(a) for a in args[1:])
            return f'({self.target(args[0])} = {self.resolve(short, True)}({rest}))'
        if short in PRINTF:
            at = PRINTF[short]
            rest = [self.value(a) for a in args[at + 1:]]
            return f'({self.target(args[0])} = __sprintf({", ".join(rest)}))'
        if short in STRCOPY:
            return f'({self.target(args[0])} = __cstr({self.value(args[1])}))'
        if short in STRCAT:
            return f'({self.target(args[0])} += __cstr({self.value(args[1])}))'
        if short in OUT_ARGUMENTS and len(args) > OUT_ARGUMENTS[short]:
            at = OUT_ARGUMENTS[short]
            out = args[at]
            values = ', '.join(self.value(a) for a in args[:at])
            call = f'{self.resolve(short, True)}({values})'
            if out == ('name', 'nullptr'):
                return f'{call}[0]'
            return f'((__out => ({self.target(out)} = __out[1], __out[0]))({call}))'
        if short.endswith('panel_get_property_pointers') and len(args) == 2:
            panel = self.value(args[0])
            pointer = f'{self.resolve(short, True)}({panel})'
            out = args[1]
            if out == ('name', 'nullptr'):
                return pointer
            return f'({self.target(out)} = __panel_owner({panel}), {pointer})'
        target = self.resolve(name, True)
        return f'{target}({", ".join(self.value(a) for a in args)})'


def json_string(token):
    """A C string literal as a JSON one."""
    if token.startswith('R"'):
        start, end = token.index('(') + 1, token.rindex(')')
        return json.dumps(token[start:end])
    body = token[1:-1]
    body = re.sub(r'\\x([0-9a-fA-F]{2})', lambda m: '\\u00' + m[1], body)
    body = body.replace("\\'", "'")
    return '"' + body + '"'


def parse(function):
    parser = Parser(function.body, f'{function.path}:{function.name}')
    return parser.statements()


def translate(function, constants, resolve, name, aliases=None):
    """`function` as a JavaScript function called `name`."""
    writer = Writer(constants, resolve, f'{function.path}:{function.name}', aliases)
    params = [writer.declare(n) if n else f'_{index}' for index, (_, n) in enumerate(function.params)]
    writer.pointers.update(n for type_name, n in function.params if 'PointerRNA' in type_name.split())
    body = writer.block(parse(function))
    return f'function {name}({", ".join(params)}) {{\n{body}}}', writer.used_constants


ENUM_BLOCK = re.compile(r'\benum\b[^;{()=]*\{.*?\}', re.S)


def enum_constants(texts):
    """Every enumerator of the given headers and sources with its value, by plain and scoped name."""
    values, pending = {}, []
    for text in texts:
        clean = preprocess(re.sub(r'//[^\n]*|/\*.*?\*/', ' ', text, flags=re.S))
        for match in ENUM_BLOCK.finditer(clean):
            tokens = tokenize(match[0])
            index, scoped, scope = 1, False, ''
            if tokens[index].text in ('class', 'struct'):
                scoped, index = True, index + 1
            if tokens[index].kind == 'id':
                scope = tokens[index].text
            while tokens[index].text != '{':
                index += 1
            pending.append((scope, scoped, split_top(tokens[index + 1:-1])))
    for _ in range(3):
        for scope, scoped, entries in pending:
            previous, local = -1, {}
            for entry in entries:
                if not entry:
                    continue
                name = entry[0].text
                words = [t.text for t in entry]
                if '=' in words:
                    expression = ''
                    for token in entry[words.index('=') + 1:]:
                        part = token.text
                        if token.kind == 'num':
                            part = re.sub(r'[uUlL]+$', '', part)
                        elif token.kind == 'chr':
                            part = str(ord(part[1]))
                        elif token.kind == 'id':
                            part = '' if part in BUILTIN_TYPES else str(local.get(part, values.get(part, part)))
                        expression += part + ' '
                    try:
                        previous = int(eval(expression.replace('::', '.'), {'__builtins__': {}}))
                    except Exception:
                        previous = None
                        continue
                elif previous is None:
                    continue
                else:
                    previous += 1
                local[name] = previous
                if not scoped:
                    values.setdefault(name, previous)
                if scope:
                    values[f'{scope}::{name}'] = previous
    for text in texts:
        for name, expression in re.findall(r'^#define (\w+) \(?(1 << \d+|-?\d+)\)?[ \t]*(?://.*|/\*.*)?$', text, re.M):
            values.setdefault(name, eval(expression))
    return values
