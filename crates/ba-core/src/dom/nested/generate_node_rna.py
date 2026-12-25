"""Probe Blender 5.3 node RNA and emit a compatibility corpus and storage schema.

Run with Blender -b --factory-startup -P generate_node_rna.py -- WORKDIR.
The scratch directory receives the full inventory and uncompressed probe blend.
"""
import collections
import itertools
import json
import math
import pathlib
import re
import struct
import sys
import warnings

import bpy

sys.dont_write_bytecode = True
sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
from generate_geometry import Blend, choices

TREES = ('ShaderNodeTree', 'CompositorNodeTree', 'GeometryNodeTree', 'TextureNodeTree')
BASE = {p.identifier for p in bpy.types.Node.bl_rna.properties}


def pack(value):
    if value is None or isinstance(value, (str, int, bool)):
        return value
    if isinstance(value, float):
        return value if math.isfinite(value) else str(value)
    if isinstance(value, set):
        return sorted(value)
    if isinstance(value, bpy.types.ID):
        return {'id': value.bl_rna.identifier, 'name': value.name}
    if hasattr(value, 'bl_rna'):
        return {'record': value.bl_rna.identifier}
    return [pack(v) for v in value]


def property_value(node, p):
    value = getattr(node, p.identifier)
    if p.type == 'COLLECTION':
        return [pack(x) for x in value]
    return pack(value)


def fixture(tree, work):
    data = bpy.data
    objects = {
        'Object': data.objects.new('RNA_Object', None),
        'Image': data.images.new('RNA_Image', 2, 2),
        'Texture': data.textures.new('RNA_Texture', type='CLOUDS'),
        'Scene': data.scenes.new('RNA_Scene'),
        'Text': data.texts.new('RNA_Text'),
        'Mask': data.masks.new('RNA_Mask'),
        'Material': data.materials.new('RNA_Material'),
        'Collection': data.collections.new('RNA_Collection'),
        'NodeTree': data.node_groups.new('RNA_Group_' + tree, tree),
    }
    movie = work/'node-rna-fixture.png'
    if not movie.exists():
        image = objects['Image']
        image.filepath_raw = str(movie)
        image.file_format = 'PNG'
        image.save()
    objects['MovieClip'] = data.movieclips.load(str(movie), check_existing=False)
    objects['MovieClip'].name = 'RNA_Clip'
    font = work/'node-rna-fixture.ttf'
    if font.is_file():
        objects['VectorFont'] = data.fonts.load(str(font), check_existing=False)
        objects['VectorFont'].name = 'RNA_Font'
    for value in objects.values():
        value.use_fake_user = True
    return objects


def probe_values(node, p, default, values):
    if p.is_readonly or node.is_property_readonly(p.identifier):
        return []
    if p.type == 'ENUM':
        ids = tuple(choices(node, p)) if not p.is_enum_flag else tuple(item.identifier for item in p.enum_items if item.identifier)
        return [set()] + [{x} for x in ids] + [set(ids)] if p.is_enum_flag else list(ids)
    if p.type == 'POINTER':
        t = p.fixed_type.identifier
        if t in values:
            return [values[t], None]
        return [None] if default is not None and hasattr(getattr(node, p.identifier), 'name') else []
    if p.type == 'BOOLEAN':
        return [False, True] if not p.array_length else [[state]*p.array_length for state in (False, True)]
    if p.type == 'STRING':
        if node.bl_idname in {'NodeReroute','NodeImplicitConversion'} and p.identifier == 'socket_idname':
            return [name for name in dir(bpy.types) if name.startswith('NodeSocket')] + ['RNA Probe','']
        return ['RNA Probe', 'Other Value', '']
    if p.type in {'FLOAT', 'INT'}:
        samples = (.375, .625, -1.25, 2.5) if p.type == 'FLOAT' else (3, 7, -2, 13)
        candidates = [max(p.hard_min, min(x, p.hard_max)) for x in samples]
        for bound in (p.hard_min, p.hard_max):
            if abs(bound) <= 10000 and bound not in candidates:
                candidates.append(bound)
        if p.array_length:
            return [[candidates[(i+j)%len(candidates)] for i in range(len(default))] for j in range(3)]
        return list(dict.fromkeys(candidates))[:6]
    return []


def node_types():
    return [name for name in sorted(dir(bpy.types))
            if isinstance(ty := getattr(bpy.types, name), type)
            and issubclass(ty, bpy.types.Node) and ty.is_registered_node_type()]


def inventory(work):
    warnings.filterwarnings('ignore', category=DeprecationWarning)
    names = node_types()
    serial = itertools.count()
    corpus = {}
    rejected = {}
    for family in TREES:
        t = bpy.data.node_groups.new('RNA_' + family, family)
        t.use_fake_user = True
        values = fixture(family, work)
        nodes = corpus[family] = {}
        def output_tree():
            tree = bpy.data.node_groups.new(f'RNA_Output_{family}_{next(serial)}',family)
            tree.use_fake_user = True
            return tree
        for name in names:
            # Class-level poll() does not implement Blender's node-type poll.
            # In particular, it falsely rejects the FunctionNode subclasses.
            try:
                base = t.nodes.new(name)
            except RuntimeError as err:
                rejected.setdefault(family,{})[name] = str(err)
                continue
            isolated = base.bl_rna.properties.get('is_active_output') is not None
            if isolated:
                t.nodes.remove(base)
                base = output_tree().nodes.new(name)
            base.name = f'N{next(serial)}'
            out = nodes[name] = {'base': base.name, 'label': base.bl_label, 'isolated': isolated, 'properties': {}}
            if family == 'ShaderNodeTree':
                out['socket_order'] = [[s.identifier for s in side] for side in (base.inputs, base.outputs)]
            for p in base.bl_rna.properties:
                if p.identifier in BASE:
                    continue
                row = out['properties'][p.identifier] = {'type': p.type, 'readonly': p.is_readonly, 'writes': []}
                try:
                    default = row['default'] = property_value(base, p)
                except (AttributeError, TypeError, ValueError, RuntimeError) as err:
                    row['read_error'] = str(err)
                    continue
                if p.type == 'POINTER':
                    row['target'] = p.fixed_type.identifier
                if p.type in {'FLOAT', 'INT'}:
                    row['range'] = [p.hard_min, p.hard_max]
                if p.type == 'ENUM' and p.is_enum_flag:
                    row['flags'] = True
                if getattr(p, 'array_length', 0):
                    row['arity'] = len(default)
                if name == 'CompositorNodeCryptomatteV2' and p.identifier == 'image':
                    row['setup'] = {'source':'IMAGE'}
                for inp in probe_values(base, p, default, values):
                    # Never mutate the baseline. An enum can change another property's value.
                    owner = output_tree() if isolated else t
                    changed = owner.nodes.new(name)
                    changed.name = f'N{next(serial)}'
                    try:
                        for attr,value in row.get('setup',{}).items():
                            setattr(changed,attr,value)
                        setattr(changed, p.identifier, inp)
                        output = property_value(changed, p)
                    except (AttributeError, TypeError, ValueError, RuntimeError) as err:
                        row.setdefault('rejected', []).append([pack(inp), str(err)])
                        owner.nodes.remove(changed)
                        continue
                    row['writes'].append([pack(inp), output, changed.name])
    bpy.ops.wm.save_as_mainfile(filepath=str(work/'node-rna-stock.blend'), compress=False)
    (work/'node-rna-inventory.json').write_text(json.dumps(corpus, ensure_ascii=False, allow_nan=False, indent=2)+'\n')
    (work/'node-rna-rejected.json').write_text(json.dumps(rejected,ensure_ascii=False,indent=2)+'\n')
    print('Node/property/write counts:', {k:(len(v), sum(len(x.get('properties',{})) for x in v.values()), sum(len(p['writes']) for x in v.values() for p in x.get('properties',{}).values())) for k,v in corpus.items()})
    return corpus


# Limit node-level candidates to authored settings. Runtime bookkeeping must
# never become an RNA binding simply because a probe happened to change it.
NODE_FIELDS = {'custom1', 'custom2', 'custom3', 'custom4', 'flag', 'id'}
INTEGER = re.compile(r'(?:u?int(?:8|16|32|64)_t|u?char|u?short|u?int|u?long|bool|int64|uint64)$')
ID_TYPES = {'NodeTree': 'bNodeTree', 'Texture': 'Tex', 'MovieClip': 'MovieClip',
            'VectorFont': 'VFont', 'Material': 'Material'}


def leaves(blend, ty, buf, prefix=''):
    for name, (off, size, ft, ptr, count) in blend.fields[ty].items():
        if name.startswith('_pad') or name in {'runtime', 'typeinfo'}:
            continue
        key = prefix+name
        if not ptr and ft in blend.fields:
            for i in range(count):
                step = size//count
                sub = key if count == 1 else f'{key}[{i}]'
                yield from leaves(blend, ft, buf[off+i*step:off+(i+1)*step], sub+'.')
        else:
            yield key, ft, ptr, count, bytes(buf[off:off+size])


def storage_fields(blend, ty, buf, depth=0):
    pairs = {}
    for key, ft, ptr, count, data in leaves(blend, ty, buf):
        if not any(data):
            continue
        if not ptr:
            pairs[key] = data.hex()
        elif count == 1 and key.rsplit('.',1)[-1] not in {'next','prev','first','last'}:
            address = int.from_bytes(data, 'little')
            block = blend.local.get(address)
            if not block or depth >= 6:
                continue
            sdna, count, data = block
            if not sdna:
                pairs[key] = {'raw': bytes(data).hex()}
            else:
                name = blend.structs[sdna]
                step = len(data)//count
                pairs[key] = [name, [storage_fields(blend, name, data[i*step:(i+1)*step], depth+1)
                                     for i in range(count)]]
    return pairs


class Records:
    def __init__(self, path):
        self.blend = b = Blend(path)
        self.nodes = {}
        for parent in b.owners:
            for sdna, count, data in parent.values():
                if count == 1 and sdna and b.structs[sdna] == 'bNode':
                    name = b.text('bNode', data, 'name')
                    self.nodes[name] = data, parent

    def storage(self, name):
        data, local = self.nodes[name]
        addr = self.blend.integer('bNode', data, 'storage')
        block = local.get(addr)
        if block is not None and block[0] and block[1] == 1:
            return self.blend.structs[block[0]], block[2]
        return None

    def fields(self, name):
        b = self.blend
        data, _ = self.nodes[name]
        result = {k: (ft, ptr, count, raw) for k,ft,ptr,count,raw in leaves(b,'bNode',data)
                  if k in NODE_FIELDS}
        if (storage := self.storage(name)) is not None:
            result.update({'storage:'+k: (ft,ptr,count,raw)
                           for k,ft,ptr,count,raw in leaves(b,*storage)})
        return result

    def text(self, name, ptr, raw):
        if ptr:
            address = int.from_bytes(raw, 'little')
            _, local = self.nodes[name]
            if address and address not in local:
                return None
            raw = bytes(local[address][2]) if address else b''
        return raw.split(b'\0',1)[0].decode(errors='replace')

    def view(self, base, target):
        storage = self.storage(base)
        if not storage:
            return None
        ty, _ = storage
        if ty == target:
            return {'f':'storage','k':'p','r':1,'t':target}
        found = []
        def scan(ty, prefix):
            for name, (_, _, ft, ptr, count) in self.blend.fields[ty].items():
                if ptr or count != 1:
                    continue
                path = prefix+name
                if ft == target:
                    found.append(path)
                elif ft in self.blend.fields:
                    scan(ft, path+'.')
        scan(ty, '')
        if len(found) == 1:
            return {'f':found[0],'k':'n','r':1,'t':target,'owner':'storage'}
        return None

    def target(self, name, raw):
        if not (address := int.from_bytes(raw, 'little')):
            return None
        _, local = self.nodes[name]
        self.blend.local = local
        try:
            ty, _, _ = self.blend.block(address)
            return ty
        except KeyError:
            return None


def raw_values(ft, count, raw, is_float=False):
    if is_float:
        return struct.unpack('<'+'f'*count, raw)
    size = len(raw)//count
    signed = ft not in {'char','bool'} and not ft.startswith('u')
    return tuple(int.from_bytes(raw[i*size:(i+1)*size], 'little', signed=signed) for i in range(count))


def static_items(name, key):
    p = bpy.types.Node.bl_rna_get_subclass_py(name).bl_rna.properties[key]
    return [(x.identifier, x.value) for x in p.enum_items_static if x.identifier]


def bind(records, node_type, base, key, prop):
    # Prefer the declared identifier and then an exact byte-level encoding.
    # An enum must explain every successful stock item assignment.
    kind = prop['type']
    prop_types = {'ENUM':'e','BOOLEAN':'b','FLOAT':'f','INT':'i','STRING':'s','POINTER':'p'}
    if kind not in prop_types or 'default' not in prop:
        return None
    default = prop['default']
    if key == 'is_active_output':
        return {'f':'flag','k':'b','m':64,'exclusive':True,
                'reselect':any(inp is False and out is True for inp,out,_ in prop['writes'])}
    if kind == 'POINTER' and prop['readonly'] and isinstance(default,dict) and 'record' in default:
        return records.view(base,{'ColorRamp':'ColorBand','ImageFormatSettings':'ImageFormatData'}
                            .get(prop['target'],prop['target']))
    samples = [(n,out) for _,out,n in prop['writes']]
    # In the other mode the same pointer holds a different ID type even
    # though this property's getter returns null.
    if kind != 'POINTER' or not prop.get('setup'):
        samples.insert(0, (base, default))
    raw = {n:records.fields(n) for n,_ in samples}
    if base not in raw:
        raw[base] = records.fields(base)
    choices = static_items(node_type, key) if kind == 'ENUM' else []
    opts=[]
    for path,(ft,pointer,count,data) in raw[base].items():
        if not all(path in raw[n] and raw[n][path][:3] == (ft,pointer,count) for n,_ in samples):
            continue
        owner, _, field = path.rpartition(':')
        if kind == 'POINTER':
            t = ID_TYPES.get(prop.get('target'), prop.get('target'))
            if default and 'record' in default:
                # Embedded record views require more than a raw scalar binding.
                if path == 'storage' or (pointer and records.target(base,data) == t):
                    pass
                else:
                    continue
            elif not pointer or not prop['writes'] or not any(isinstance(v,dict) for _,v in samples):
                continue
            elif not all((records.target(n,raw[n][path][3]) == t if out is not None else not any(raw[n][path][3]))
                         for n,out in samples):
                continue
            row={'f':field,'k':'p','t':t,'c':int(t not in {'Object','Scene','Collection'})}
        elif kind in {'STRING','ENUM'} and ft=='char' and (count>1 or pointer and count==1):
            if not prop['writes']:
                continue
            storage_text=[records.text(n,pointer,raw[n][path][3]) for n,_ in samples]
            if kind == 'STRING':
                if any(text != out for text,(_,out) in zip(storage_text,samples)):
                    continue
                row={'f':field,'k':'s','allocated':pointer}
            else:
                if pointer or any(text is None for text in storage_text):
                    continue
                read,write={},{}
                for stored,(_,output) in zip(storage_text,samples):
                    read.setdefault(stored,set()).add(output)
                if len(read)<2 or any(len(items)!=1 for items in read.values()):
                    continue
                for stored,(value,_,_) in zip(storage_text[1:],prop['writes']):
                    write[value]=stored
                row={'f':field,'k':'s','decode':{k:next(iter(v)) for k,v in read.items()},'encode':write}
        else:
            if pointer or not (ft=='float' if kind=='FLOAT' else INTEGER.fullmatch(ft)):
                continue
            values=[raw_values(ft,count,raw[n][path][3],kind=='FLOAT') for n,_ in samples]
            neutral = {'f':field,'k':prop_types[kind]}
            if kind=='ENUM':
                if count!=1:
                    continue
                flags=prop.get('flags',False)
                if flags:
                    if not choices:
                        continue
                    table=dict(choices)
                    codes=[sum(table.get(k,0) for k in x) for _,x in samples]
                    mask=0
                    for code in table.values(): mask|=code
                    if not all((r[0]&mask)==x for r,x in zip(values,codes)): continue
                    row={**neutral,'e':choices,'a':1,'m':mask}
                else:
                    mapping={}
                    for (_,val),r in zip(samples,values):
                        if val is not None: mapping.setdefault(val,set()).add(r[0])
                    if any(len(v)!=1 for v in mapping.values()):
                        continue
                    if len(mapping)<2:
                        # No differentiating probe. Do not guess based on one zero.
                        if not choices or field.rsplit('.',1)[-1]!=key:
                            continue
                    mask=0
                    for v in mapping.values():
                        mask |= next(iter(v)) ^ values[0][0]
                    signed = min(r[0] for r in values)<0
                    if field=='flag' and not signed:
                        # Preserve unrelated bits in the node's ordinary UI flags.
                        table={label:(next(iter(v))&mask) for label,v in mapping.items()}
                    else:
                        table={label:next(iter(v)) for label,v in mapping.items()}
                    if choices and all(table.get(k,v)==v for k,v in choices):
                        table.update(choices)
                    if len(table)!=len(set(table.values())): continue
                    row={**neutral,'e':list(table.items())}
                    if field=='flag' and not signed: row['m']=mask
                    if not table: continue
            else:
                arity=prop.get('arity',0)
                width=arity or 1
                decoded=[out if arity else [out] for _,out in samples]
                for index in range(count-width+1):
                    window=[v[index:index+width] for v in values]
                    item=neutral.copy()
                    if arity: item['n']=arity
                    if index or count!=width: item['start']=index; item['partial']=True
                    if kind=='BOOLEAN':
                        if width==1:
                            yes=[x[0] for x,out in zip(window,decoded) if out[0]]
                            no=[x[0] for x,out in zip(window,decoded) if not out[0]]
                            if not yes or not no:
                                continue
                            vs=0
                            for a,b in itertools.product(yes,no): vs|=a^b
                            if vs<=0 or vs&(vs-1):
                                continue
                            if any(x&vs for x in no):
                                item['v']=1
                            item['m']=vs
                        elif not all(all(bool(x)==y for x,y in zip(a,b)) for a,b in zip(window,decoded)):
                            continue
                    elif not all(all(isinstance(y,(int,float)) and math.isclose(x,y,rel_tol=1e-6,abs_tol=1e-7)
                                     for x,y in zip(a,b)) for a,b in zip(window,decoded)):
                        continue
                    if len(set(tuple(out) for out in decoded)) < 2:
                        continue
                    if kind in {'INT','FLOAT'}:
                        item['l'],item['h']=prop['range']
                    opts.append((path,item))
                continue
        opts.append((path,row))
    if not opts:
        return None

    def rank(option):
        path,row=option
        _,_,field=path.rpartition(':')
        leaf=field.rsplit('.',1)[-1]
        exact=leaf == key
        aliases=leaf in {key.removeprefix('use_'),key.removeprefix('is_')}
        static=bool(choices) and row.get('e') == choices
        return (exact,aliases,static,not row.get('partial'),not path.startswith('storage:'),leaf.startswith('custom'))
    opts.sort(key=rank, reverse=True)
    if len(opts)>1 and rank(opts[0])==rank(opts[1]):
        return None
    path,row=opts[0]
    if path.startswith('storage:'):
        row['owner']='storage'
    if prop['readonly']:
        row['r']=1
    return row


def emit_socket_structures(names, output):
    # A fresh unlinked tree captures default inference, not the declared display shape.
    tree = bpy.data.node_groups.new('RNA default socket structures', 'GeometryNodeTree')
    for name in names:
        tree.nodes.new(name)
    bpy.context.view_layer.update()
    values = {}
    for node in tree.nodes:
        sides = [
            {socket.identifier: socket.inferred_structure_type
             for socket in sockets if socket.inferred_structure_type != 'SINGLE'}
            for sockets in (node.inputs, node.outputs)
        ]
        if any(sides):
            values[node.bl_idname] = sides
    rows = [json.dumps(name) + ':' + json.dumps(sides, separators=(',', ':'), sort_keys=True)
            for name, sides in sorted(values.items())]
    output.write_text('{\n' + ',\n'.join(rows) + '\n}\n')
    bpy.data.node_groups.remove(tree)


def emit(work, corpus):
    records=Records(work/'node-rna-stock.blend')
    b=records.blend
    all_nodes={}
    uncovered={}
    stats=collections.Counter()
    for family,nodes in corpus.items():
        for name,node in nodes.items():
            if 'base' not in node: continue
            base=node['base']
            raw,b.local=records.nodes[base]
            values={p:bytes(b.field('bNode',raw,p)).hex()
                    for p in ['custom1','custom2','custom3','custom4','type']}
            flag=b.integer('bNode',raw,'flag')
            storage=records.storage(base)
            sockets = []
            for i, side in enumerate(('inputs','outputs')):
                declarations = [
                    dict(idname=stype, identifier=identifier, name=label, code=code, flag=flag, limit=limit, default=default)
                    for stype,identifier,label,code,flag,limit,default in b.sockets(raw, side)
                ]
                if order := node.get('socket_order'):
                    # Saving may move implicit light sockets after the other inputs.
                    rank = {identifier: position for position, identifier in enumerate(order[i])}
                    declarations.sort(key=lambda socket: rank.get(socket['identifier'], len(rank)))
                sockets.append(declarations)
            resources = [p['default']['id'] for p in node['properties'].values()
                         if isinstance(p.get('default'),dict) and 'id' in p['default']]
            assert len(resources)<=1, (name,resources)
            schema=[values, [storage[0],[storage_fields(b,*storage)]] if storage else None,{},sockets,flag,
                    resources[0] if resources else None]
            for key,prop in node['properties'].items():
                if binding:=bind(records,name,base,key,prop):
                    if key == 'mode' and name in {'ShaderNodeTexIES','ShaderNodeScript'}:
                        effects = binding['effects'] = [{'text_source':'filepath'}]
                        if name == 'ShaderNodeScript':
                            effects += [{'clear_bits':['flag',1]}, {'free_string':'bytecode'}, {'clear_string':'bytecode_hash'}]
                    if name in {'NodeReroute','NodeImplicitConversion'} and key == 'socket_idname':
                        binding['accepted_strings'] = [inp for inp,out,_ in prop['writes'] if inp == out]
                    if name == 'FunctionNodeInputVector' and key == 'vector':
                        binding['length_field'] = 'dimensions'
                    if name == 'CompositorNodeCryptomatteV2':
                        if key in {'scene','image'}:
                            binding['guard'] = ['custom1',int(key=='image')]
                            binding['c'] = 1
                        if key == 'source':
                            binding['effects'] = ['clear_id']
                    schema[2][key]=binding
                    stats[family]+=1
                else:
                    uncovered.setdefault(family,{}).setdefault(name,[]).append(key)
            all_nodes.setdefault(family,{})[name]=schema
    output=pathlib.Path(__file__).with_name('node_rna53.json')
    output.write_text(json.dumps(all_nodes, separators=(',', ':'), ensure_ascii=False) + '\n')
    emit_socket_structures(all_nodes['GeometryNodeTree'], output.with_name('socket_structure53.json'))
    (work/'node-rna-uncovered.json').write_text(json.dumps(uncovered,indent=2)+'\n')
    print('Generated node RNA bindings:', dict(stats))


if __name__ == '__main__':
    if bpy.app.version[:2] != (5, 3):
        raise RuntimeError('Blender 5.3 is required')
    args = sys.argv[sys.argv.index('--') + 1:]
    work = pathlib.Path(args[0]).resolve()
    corpus = inventory(work)
    if '--inventory-only' not in args:
        emit(work, corpus)
