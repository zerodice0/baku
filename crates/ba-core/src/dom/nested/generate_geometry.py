"""Run with Blender 5.3: blender -b --factory-startup -P generate_geometry.py -- WORKDIR.

Generate geometry53.json from RNA declarations and saved SDNA (no runtime addresses).
WORKDIR is an existing scratch directory. Only uncompressed 64-bit 5.3 files are read.
"""

import ast
import collections
import json
import pathlib
import re
import struct
import sys
import warnings

import bpy


class Blend:
    def __init__(self, path):
        raw = path.read_bytes()
        assert raw[:17] == b"BLENDER17-01v0503", raw[:17]
        self.blocks = {}
        self.owners = []
        self.local = {}
        local = {}
        at = 17
        while at < len(raw):
            code, sdna, addr, size, count = struct.unpack_from("<4sIQQQ", raw, at)
            at += 32
            if code == b"DNA1":
                dna = raw[at:at+size]
            if addr:
                record = (sdna, count, memoryview(raw)[at:at+size])
                self.blocks[addr] = record
                if code == b"DATA":
                    local[addr] = record
                else:
                    local = {}
                    self.owners.append(local)
            at += size
        at = 4

        def strings(tag):
            nonlocal at
            assert dna[at:at+4] == tag
            count, = struct.unpack_from("<I", dna, at+4)
            at += 8
            out = []
            for _ in range(count):
                end = dna.index(0, at)
                out.append(dna[at:end].decode())
                at = end+1
            at = (at+3) & ~3
            return out

        names = strings(b"NAME")
        types = strings(b"TYPE")
        assert dna[at:at+4] == b"TLEN"
        sizes = struct.unpack_from(f"<{len(types)}H", dna, at+4)
        at = (at+4+len(types)*2+3) & ~3
        assert dna[at:at+4] == b"STRC"
        count, = struct.unpack_from("<I", dna, at+4)
        at += 8
        self.structs = []
        self.fields = {}
        for _ in range(count):
            ty, n = struct.unpack_from("<HH", dna, at)
            at += 4
            fields = {}
            off = 0
            for _ in range(n):
                ft, fn = struct.unpack_from("<HH", dna, at)
                at += 4
                name = names[fn]
                pointer = "*" in name
                copies = 1
                for dim in re.findall(r"\[(\d+)\]", name):
                    copies *= int(dim)
                size = copies * (8 if pointer else sizes[ft])
                key = re.match(r"(?:\(\*)?\**(\w+)", name)[1]
                fields[key] = (off, size, types[ft], pointer, copies)
                off += size
            if off > sizes[ty]:
                raise ValueError((types[ty], off, sizes[ty]))
            self.structs.append(types[ty])
            self.fields[types[ty]] = fields

    def block(self, addr):
        sdna, count, buf = self.local[addr] if addr in self.local else self.blocks[addr]
        return self.structs[sdna] if sdna else "", count, buf

    def field(self, ty, buf, name):
        off, size, _, _, _ = self.fields[ty][name]
        return buf[off:off+size]

    def integer(self, ty, buf, name, signed=False):
        return int.from_bytes(self.field(ty, buf, name), "little", signed=signed)

    def text(self, ty, buf, name):
        return bytes(self.field(ty, buf, name)).split(b"\0", 1)[0].decode()

    def records(self, addr, depth=0):
        ty, count, buf = self.block(addr)
        if not ty:
            return {"raw": bytes(buf).hex()}
        assert depth < 8, ty
        stride = len(buf)//count
        return [ty, [self.record(ty, buf[i*stride:(i+1)*stride], depth) for i in range(count)]]

    def record(self, ty, buf, depth=0):
        fields = {}
        for name, (off, size, ft, pointer, copies) in self.fields[ty].items():
            data = buf[off:off+size]
            if not any(data) or name.startswith("_pad"):
                continue
            if pointer:
                addr = int.from_bytes(data, "little")
                if copies == 1 and addr in self.local and name not in {"next", "prev", "runtime", "typeinfo"}:
                    fields[name] = self.records(addr, depth+1)
            elif copies == 1 and ft in self.fields:
                fields.update({name+"."+k: v for k, v in self.record(ft, data, depth).items()})
            else:
                fields[name] = bytes(data).hex()
        return fields

    def sockets(self, node, key):
        addr = int.from_bytes(self.field("bNode", node, key)[:8], "little")
        while addr:
            ty, _, buf = self.block(addr)
            assert ty == "bNodeSocket"
            addr = self.integer(ty, buf, "next")
            default = self.integer(ty, buf, "default_value")
            yield [self.text(ty, buf, k) for k in ("idname", "identifier", "name")] + [
                self.integer(ty, buf, k, signed=k == "type") for k in ("type", "flag", "limit")
            ] + [self.records(default) if default else None]


def choices(node, prop):
    if prop.type == "BOOLEAN":
        return (False, True)
    try:
        setattr(node, prop.identifier, "< not an enum >")
    except (TypeError, ValueError) as error:
        # RNA's dynamic EnumPropertyItem callback is not exposed by enum_items.
        match = re.search(r"not found in \((.*)\)$", str(error))
        if match:
            return ast.literal_eval(f"({match[1]},)") if match[1] else ()
    return tuple(item.identifier for item in prop.enum_items if item.identifier)


def state(node, names):
    return tuple(getattr(node, p) for p in names)


def extract(work):
    warnings.filterwarnings("ignore", category=DeprecationWarning)
    tree = bpy.data.node_groups.new("Baku declaration probe", "GeometryNodeTree")
    probes = {}
    unavailable = []
    menu_probes = {}
    serial = 0
    for idname in sorted(dir(bpy.types)):
        if (not idname.startswith(("GeometryNode", "FunctionNode", "ShaderNode"))
            and idname not in {"NodeFrame", "NodeReroute"}) or idname == "GeometryNodeTree":
            continue
        try:
            base = tree.nodes.new(idname)
        except RuntimeError:
            unavailable.append(idname)
            continue
        tree.name = idname
        tree.use_fake_user = True
        base.name = f"recipe_{serial}"
        serial += 1
        # Most properties are independent and do not change the declaration. Only
        # expand an independent property across other states when its declaration
        # changes, or RNA exposes context-dependent choices.
        name = base.bl_label
        props = [prop for prop in base.bl_rna.properties if not prop.is_readonly
                 and (prop.type == "BOOLEAN" or (prop.type == "ENUM" and not prop.is_enum_flag))
                 and prop.identifier not in bpy.types.Node.bl_rna.properties]
        names = tuple(prop.identifier for prop in props)
        initial = state(base, names)
        states = {initial: base}
        samples = {initial: [choices(base, p) for p in props]}
        changing = set()
        dependencies = collections.defaultdict(set)

        def signature(n):
            def socket(s):
                v = getattr(s, "default_value", None)
                if hasattr(v, "__len__") and not isinstance(v, str):
                    v = tuple(v)
                return (s.identifier, s.bl_idname, s.name, s.enabled, s.is_multi_input,
                        s.hide_value, v)
            return tuple(tuple(map(socket, group)) for group in (n.inputs, n.outputs))

        def add(current, i, option):
            nonlocal serial
            new = tree.nodes.new(idname)
            try:
                pending = list(zip(names, current))
                while pending:
                    remaining = []
                    for p, v in pending:
                        if getattr(new, p) == v:
                            continue
                        try:
                            setattr(new, p, v)
                        except (TypeError, ValueError):
                            remaining.append((p, v))
                    if remaining == pending:
                        tree.nodes.remove(new)
                        return None
                    pending = remaining
                if state(new, names) != current:
                    tree.nodes.remove(new)
                    return None
                setattr(new, names[i], option)
            except (TypeError, ValueError):
                tree.nodes.remove(new)
                return None
            key = state(new, names)
            dependencies[names[i]].update(p for j, (p, a, b) in enumerate(zip(names, current, key))
                                          if i != j and a != b)
            if key in states:
                tree.nodes.remove(new)
                return key
            new.name = f"recipe_{serial}"
            serial += 1
            states[key] = new
            samples[key] = [choices(new, p) for p in props]
            return key

        sig = signature(base)
        for i, options in enumerate(samples[initial]):
            for option in options:
                if option == initial[i]:
                    continue
                key = add(initial, i, option)
                if key is not None and (signature(states[key]) != sig or samples[key] != samples[initial]):
                    changing.add(i)
        # An enum can affect sockets only beneath another selector (Compare's
        # vector mode is irrelevant on its default float sockets).
        scanned = set()
        while True:
            queue = collections.deque(k for k in states if all(a == b or i in changing
                                      for i, (a, b) in enumerate(zip(k, initial))))
            seen = set()
            axes = set(changing)
            while queue:
                current = queue.popleft()
                if current in seen:
                    continue
                seen.add(current)
                for i in range(len(names)):
                    if i not in axes and (current, i) in scanned:
                        continue
                    scanned.add((current, i))
                    for option in samples[current][i]:
                        if option == current[i]:
                            continue
                        key = add(current, i, option)
                        if key is None:
                            continue
                        if i in axes and key not in seen:
                            queue.append(key)
                        elif signature(states[key]) != signature(states[current]) or samples[key] != samples[current]:
                            changing.add(i)
            if changing == axes:
                break
        probes[idname] = (name, names, {k: n.name for k, n in states.items()}, sorted(changing), dependencies)
        if idname != "GeometryNodeMenuSwitch":
            for s in base.inputs:
                if s.bl_idname != "NodeSocketMenu":
                    continue
                for option in choices(s, s.bl_rna.properties["default_value"]):
                    menu = tree.nodes.new(idname)
                    menu.name = f"recipe_{serial}"
                    serial += 1
                    match = next(x for x in menu.inputs if x.identifier == s.identifier)
                    try:
                        match.default_value = option
                    except (TypeError, ValueError):
                        tree.nodes.remove(menu)
                        continue
                    menu_probes.setdefault(idname, {}).setdefault(s.identifier, {})[option] = menu.name
        tree = bpy.data.node_groups.new("Baku declaration probe", "GeometryNodeTree")

    bpy.data.node_groups.remove(tree)

    path = work / "node-declarations.blend"
    bpy.context.preferences.filepaths.save_version = 0
    bpy.ops.wm.save_as_mainfile(filepath=str(path), compress=False)
    blend = Blend(path)
    nodes = {}
    for local in blend.owners:
        blend.local = local
        for addr in local:
            ty, count, buf = blend.block(addr)
            if ty == "bNode" and count == 1:
                nodes[blend.text(ty, buf, "name")] = (buf, local)
    result = {}
    for idname, (name, names, samples, changing, dependencies) in probes.items():
        # RNA can alias legacy class names. Only index an actual constructible idname.
        _, first = next(iter(samples.items()))
        base, blend.local = nodes[first]
        if idname != blend.text("bNode", base, "idname"):
            continue
        storage = blend.integer("bNode", base, "storage")
        defaults = blend.records(storage) if storage else None
        node_fields = ("type", "flag", "custom1", "custom2", "custom3", "custom4", "width", "height", "color")
        node_data = {p: bytes(blend.field("bNode", base, p)).hex() for p in node_fields if p in blend.fields["bNode"]}
        if storage:
            storage_ty, _, _ = blend.block(storage)
            scalar_fields = [p for p, (_, sz, ft, ptr, copies) in blend.fields[storage_ty].items()
                             if not ptr and copies == 1 and sz <= 4 and ft != "float"]
        else:
            scalar_fields = []
        paths = [p for p in ("custom1", "custom2", "flag") if p in node_data]
        paths += ["storage."+p for p in scalar_fields]
        pool, pool_ids = [], {}
        variants = {}
        raw_data = {}
        for values, probe_name in samples.items():
            node, blend.local = nodes[probe_name]
            pair = []
            for direction in ("inputs", "outputs"):
                slots = []
                for slot in blend.sockets(node, direction):
                    encoded = json.dumps(slot, separators=(",", ":"))
                    if encoded not in pool_ids:
                        pool_ids[encoded] = len(pool)
                        pool.append(slot)
                    slots.append(pool_ids[encoded])
                pair.append(slots)
            # Independent properties that do not change sockets share a variant.
            key = tuple(values[i] for i in changing)
            variants.setdefault(key, pair)
            assert variants[key] == pair, (idname, key)
            storage_addr = blend.integer("bNode", node, "storage")
            current = blend.block(storage_addr)[2] if storage_addr else None
            raw_data[values] = [blend.integer(storage_ty, current, p[8:]) if p.startswith("storage.")
                                else blend.integer("bNode", node, p) for p in paths]
        props = {}
        for i, prop in enumerate(names):
            masks = [0] * len(paths)
            groups = collections.defaultdict(list)
            for values, bits in raw_data.items():
                groups[values[:i]+values[i+1:]].append(bits)
            for group in groups.values():
                for other in group[1:]:
                    masks = [m | (a ^ b) for m, a, b in zip(masks, group[0], other)]
            keep = [j for j, m in enumerate(masks) if m]
            if not keep:
                continue
            encoded = {}
            for values, bits in raw_data.items():
                key = str(values[i]).lower() if isinstance(values[i], bool) else values[i]
                code = [bits[j] & masks[j] for j in keep]
                if key in encoded and code != encoded[key]:
                    # This property shares state with a dependent enum; the table's
                    # layout discriminator will constrain which choices are legal.
                    continue
                encoded[key] = code
            props[prop] = [[paths[j] for j in keep], [masks[j] for j in keep],
                           encoded, sorted(dependencies[prop])]
        menus = {}
        for identifier, menu_samples in menu_probes.get(idname, {}).items():
            for token, probe in menu_samples.items():
                node, blend.local = nodes[probe]
                for s in blend.sockets(node, "inputs"):
                    if s[1] == identifier:
                        code = int.from_bytes(bytes.fromhex(s[6][1][0].get("value", "00000000")), "little", signed=True)
                        menus.setdefault(identifier, {})[token] = code
        result[idname] = [name, node_data, defaults, pool, [names[i] for i in changing],
                          [[k, v] for k, v in variants.items()], props, menus]
    print(f"Captured {len(result)} node types and {sum(len(x[5]) for x in result.values())} declarations")
    print("Not constructible in a GeometryNodeTree:", ", ".join(unavailable))
    return result


if __name__ == "__main__":
    if bpy.app.version[:2] != (5, 3):
        raise RuntimeError("Blender 5.3 is required")
    work = pathlib.Path(sys.argv[sys.argv.index("--")+1]).resolve()
    output = pathlib.Path(__file__).with_name("geometry53.json")
    data = extract(work)
    output.write_text("{\n"+",\n".join(json.dumps(k)+":"+json.dumps(v, separators=(",", ":"))
                                       for k, v in data.items())+"\n}\n")
