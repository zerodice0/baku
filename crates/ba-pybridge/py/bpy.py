import array
import collections
import contextlib
import importlib
import io
import json
import math
import os
import sys
import time
import weakref
from functools import cached_property
from types import ModuleType, SimpleNamespace
from mathutils import Euler, Matrix, Quaternion, Vector, Color

_cache = {}
_proxies = weakref.WeakValueDictionary()
_overrides = [{}]
_reports = []
_classes = {}
_operators = {}
_retired_addon_operators = set()
_addons = {}
_handlers = {}
_timers = {}
_subscriptions = {}
_pending_notifications = {}
_native_operator_io = {
    'import_scene.gltf', 'export_scene.gltf', 'import_scene.fbx', 'export_scene.fbx',
    'import_anim.bvh', 'import_curve.svg', 'uv.export_layout',
}
_window_progress = None


def _module(name, package=False):
    mod = ModuleType(name)
    if package: mod.__path__=[]
    sys.modules[name] = mod
    if '.' in name:
        parent, key = name.rsplit('.',1)
        setattr(sys.modules[parent],key,mod)
    return mod


def _encode(value):
    if isinstance(value, _Proxy): return {'__r': value._id}
    if isinstance(value, dict): return {key: _encode(v) for key,v in value.items()}
    if isinstance(value, (tuple,list,set,Vector,Matrix,array.array)): return [_encode(v) for v in value]
    return value


def _number_column(data, typecode):
    result = array.array(typecode)
    result.frombytes(data)
    if sys.byteorder != 'little': result.byteswap()
    return result


def _pack(values, typecode):
    result = array.array(typecode, values)
    if sys.byteorder != 'little': result.byteswap()
    return result.tobytes()


def _unpack(value, path=None):
    if isinstance(value,dict) and '__r' in value:
        return _proxy(value['__r'], value.get('c',False), path)
    if isinstance(value,list): return [_unpack(v) for v in value]
    return value


def _rna(method,*args):
    return _rpc(method,*(_encode(arg) for arg in args))


def _invalidate():
    _cache.clear()


def _frame_set(frame,subframe):
    _rna('frame',frame,subframe)
    _invalidate()


def _proxy(identifier, coll=False, path=None):
    if identifier is None or identifier < 0: return None
    key=(int(identifier), bool(coll))
    wrapper = _proxies.get(key)
    if wrapper is None:
        wrapper = (bpy_prop_collection if coll else _Proxy)(key[0],path)
        _proxies[key]=wrapper
    elif path is not None and (wrapper._path is None or path[0]=='context'):
        object.__setattr__(wrapper,'_path',path)
    return wrapper


def _path_child(path,key):
    return (path[0], [*path[1],key]) if path is not None else None


class _ItemKey(str):
    """A collection key inside an RNA path, as opposed to an attribute name."""
    __slots__=()


def _rna_path(value):
    path=getattr(value,'_path',None)
    if path is None: return None
    text='bpy.'+path[0]
    for step in path[1]:
        if isinstance(step,int): text+=f'[{step}]'
        elif isinstance(step,_ItemKey): text+=f'[{json.dumps(step)}]'
        else: text+='.'+step
    return text


_VECTOR_KEYS = frozenset('location scale co head tail head_local tail_local normal vector offset color dimensions rotation_euler rotation_quaternion rotation_axis_angle x_axis y_axis z_axis center bound_box custom_shape_scale_xyz custom_shape_translation custom_shape_rotation_euler'.split())
_EDIT_KEYS = frozenset('head tail roll parent use_connect use_deform length'.split())
_BONE_TYPES = frozenset(('Bone','EditBone','PoseBone'))
_BONE_HELPERS = frozenset(('x_axis','y_axis','z_axis','basename','center','vector','children',
                           'parent_index','parent_recursive','children_recursive','children_recursive_basename'))
_BBONE_POSE_KEYS = frozenset('bbone_curveinx bbone_curveinz bbone_curveoutx bbone_curveoutz bbone_rollin bbone_rollout bbone_easein bbone_easeout bbone_scalein bbone_scaleout'.split())
_BBONE_REST_KEYS = _BBONE_POSE_KEYS | frozenset('bbone_segments bbone_x bbone_z head_radius tail_radius envelope_distance envelope_weight bbone_mapping_mode bbone_handle_type_start bbone_handle_type_end use_endroll_as_inroll use_scale_easing bbone_handle_use_scale_start bbone_handle_use_scale_end bbone_handle_use_ease_start bbone_handle_use_ease_end'.split())
_BBONE_HANDLES = {'bbone_custom_handle_start':True,'bbone_custom_handle_end':False}
_TEXT_POSITIONS = ('current_line_index','current_character','select_end_line_index','select_end_character')
_TEXT_KEYS = frozenset((*_TEXT_POSITIONS,'as_module','from_string','write','region_as_string','region_from_string',
                        'cursor_set','select_set','is_modified'))
_ID_RECORD_METHODS = frozenset(('make_local','override_create','override_library_create','make_override_library',
                                'override_hierarchy_create','is_property_overridable_library',
                                'property_overridable_library_set'))
_LIBRARY_KEYS = frozenset(('version','is_editable','is_archive','needs_liboverride_resync','archive_libraries','reload','unpack'))
_RECORD_KEYS = _TEXT_KEYS | _ID_RECORD_METHODS | _LIBRARY_KEYS | {'operations_update'}
_MESH_KEYS = frozenset(('vertices','edges','loops','polygons','loop_triangles'))


def _wrapped_value(raw, key, path, write=None):
    if isinstance(raw,list) and raw and all(isinstance(v,(int,float)) for v in raw):
        if key.startswith('matrix') and len(raw) in {9,16}:
            n=math.isqrt(len(raw)); matrix=Matrix([[raw[j*n+i] for j in range(n)] for i in range(n)])
            if write:
                def push(_): write([matrix[i][j] for j in range(n) for i in range(n)])
                for row in matrix: row._write=push
            return matrix
        if key in _VECTOR_KEYS:
            if key=='rotation_euler': value=Euler(raw)
            elif key=='rotation_quaternion': value=Quaternion(raw)
            elif key=='color' and len(raw)==3: value=Color(raw)
            else: value=Vector(raw)
            value._write=write
            return value
    return _unpack(raw,path)


class _BoneColorCustom:
    def __init__(self, owner):
        object.__setattr__(self, '_owner', owner)
    def _full(self, key):
        if key not in ('normal', 'select', 'active'):
            raise AttributeError(key)
        return 'color.custom.' + key
    def __getattr__(self, key):
        full = self._full(key)
        raw = _rna('get', self._owner._id, full)
        value = Color(raw)
        value._write = lambda v, full=full: (_rna('set', self._owner._id, full, list(v)), _invalidate())
        return value
    def __setattr__(self, key, value):
        _rna('set', self._owner._id, self._full(key), list(value) if not isinstance(value, (int, float)) else [value, value, value])
        _invalidate()

class _BoneColor:
    def __init__(self, owner):
        object.__setattr__(self, '_owner', owner)
    @property
    def palette(self):
        return _rna('get', self._owner._id, 'color.palette')
    @palette.setter
    def palette(self, value):
        _rna('set', self._owner._id, 'color.palette', value)
        _invalidate()
    @property
    def custom(self):
        return _BoneColorCustom(self._owner)

class _FModifierCoefficients:
    def __init__(self, modifier):
        object.__setattr__(self, '_modifier', modifier)
    def _values(self):
        return list(_rna('get', self._modifier._id, 'coefficients'))
    def __len__(self): return len(self._values())
    def __iter__(self): return iter(self._values())
    def __getitem__(self, key): return self._values()[key]
    def __setitem__(self, key, value):
        values = self._values()
        if isinstance(key, slice):
            values[key] = [float(v) for v in value]
        else:
            values[key] = float(value)
        _rna('set', self._modifier._id, 'coefficients', values)
        _invalidate()

class _Proxy:
    def __init__(self, identifier, path):
        object.__setattr__(self,'_id',identifier)
        object.__setattr__(self,'_path',path)
        object.__setattr__(self,'_source',None)
        object.__setattr__(self,'_edit',False)

    def __repr__(self): return f'<bpy_struct {self._type} at {self._id}>'
    def __eq__(self, other): return isinstance(other,_Proxy) and self._id == other._id
    def __hash__(self): return hash(self._id)
    def as_pointer(self): return self._id+1
    @property
    def _info(self):
        k=(self._id,'\0info')
        if k not in _cache: _cache[k] = _rna('info',self._id)
        return _cache[k]
    @property
    def _type(self):
        if self._edit: return 'EditBone'
        typ=self._info['t']
        if typ=='FModifier':
            slot=(self._id,'\0fmodifier_type')
            if slot not in _cache: _cache[slot]=_rna('get',self._id,'type')
            typ={
                'GENERATOR':'FModifierGenerator', 'FNGENERATOR':'FModifierFunctionGenerator',
                'ENVELOPE':'FModifierEnvelope', 'CYCLES':'FModifierCycles', 'NOISE':'FModifierNoise',
                'LIMITS':'FModifierLimits', 'STEPPED':'FModifierStepped', 'SMOOTH':'FModifierSmooth',
            }.get(_cache[slot],typ)
        return typ
    @property
    def bl_rna(self): return _rna_type(self._type)
    @property
    def rna_type(self): return self.bl_rna
    def path_resolve(self,path,coerce=True):
        parts=_parse_rna_path(path)
        owner=self
        for attr,key in parts[:-1]:
            owner=getattr(owner,key) if attr else owner[key]
        if not parts: return owner
        attr,key=parts[-1]
        value=getattr(owner,key) if attr else owner[key]
        if coerce or not isinstance(owner,_Proxy): return value
        return _MessageProperty(owner,key)

    def is_property_set(self, name):
        prop=_rna_property(self._type,name)
        if prop is None: return name in self.keys()
        if self._id not in prop.values: prop.__get__(self,type(self))
        return self._id in prop.assigned
    def property_unset(self,name):
        prop=_rna_property(self._type,name)
        if prop is None: raise TypeError(f'unknown runtime property {name!r}')
        if 'SKIP_SAVE' not in prop.kw.get('options',()): _rna('sysprop',self._id,name,_missing)
        prop.values.pop(self._id,None)
        prop.assigned.discard(self._id)
    def is_property_readonly(self, name): return self.bl_rna.properties[name].is_readonly

    def __getattr__(self,key):
        if key.startswith('_'): raise AttributeError(key)
        if key=='xr_session_state' and self._type=='WindowManager':
            return _xr_session if _rna('xr','is_running') else None
        if key=='xr_session_settings' and self._type=='WindowManager':
            return XrSessionSettings(self._id)
        if key=='mirror_xr_session' and self._type=='SpaceView3D':
            return _rna('xr','mirror_get',self._id)
        if self._path == ('context',[]):
            if key in _overrides[-1]: return _overrides[-1][key]
            if key=='preferences': return _preferences
            if key=='blend_data': return data
            if key=='temp_override': return _temp_override
            if key=='copy': return _context_copy
            if key=='window_manager': return data.window_managers.get(0)
            if key=='window':
                wm=self.window_manager
                return wm.windows.get(0) if wm is not None else None
            if key=='screen':
                return self.window.screen if self.window is not None else None
            if key=='workspace':
                return self.window.workspace if self.window is not None else None
            if key in ('area','region'): return None
            if key=='space_data':
                area=self.area
                return area.spaces[0] if area is not None and len(area.spaces) else None
            if key in ('active_node','selected_nodes') and self.area is not None and self.area.type=='NODE_EDITOR':
                tree=self.space_data.edit_tree
                if key=='selected_nodes': return [node for node in tree.nodes if node.select] if tree else []
                return tree.nodes.active if tree else None
            if key=='evaluated_depsgraph_get': return _evaluated_depsgraph_get
            if key in ('active_pose_bone','selected_pose_bones','selected_pose_bones_from_active_object'):
                return _context_pose_bones(self,key)
        if self._path == ('data',[]) and key=='filepath': return _rna('file_path')
        if key in _BONE_HELPERS:
            bone_type=self._type
            if bone_type in _BONE_TYPES: return _bone_helper(self,bone_type,key)
        if key in ('selection_sets','active_selection_set') and self._type=='Object':
            if key=='selection_sets': return _SelectionRows(self)
            return _rna('apimeshObject',self._id,key)
        if key=='convert_space' and self._type=='Object':
            return lambda *, pose_bone=None, matrix=None, from_space='WORLD', to_space='WORLD': Matrix(
                _rna('apimeshObject',self._id,key,pose_bone._id if pose_bone is not None else None,
                     matrix if matrix is not None else Matrix.Identity(4),from_space,to_space))
        if key in _BBONE_HANDLES and self._type in ('Bone','EditBone'):
            bone=_proxy(_rna('apimeshRig',self._id,'custom_handle',_BBONE_HANDLES[key]))
            if self._edit and bone is not None: object.__setattr__(bone,'_edit',True)
            return bone
        if key in _RECORD_KEYS:
            member=_record_member(self,key)
            if member is not _missing: return member
        if self._edit:
            if key=='matrix': return Matrix(_rna('apimeshRig',self._id,'edit_matrix'))
            if key=='align_roll': return lambda vector: _edit_bone_call(self,'edit_align',vector)
            if key=='translate':
                return lambda vector: _edit_bone_call(self,'edit_transform',Matrix.Translation(vector),False,False)
            if key=='transform':
                return lambda matrix, *, scale=True, roll=True: _edit_bone_call(self,'edit_transform',matrix,scale,roll)
        slot=(self._id,key)
        if slot in _cache: raw=_cache[slot]
        else:
            if (prop := _rna_property(self._type,key)) is not None: return prop.__get__(self,type(self))
            if key=='id_type' and isinstance(self,ID):
                code=_rna('apidata','id_type',self._id)
                return _id_type_names().get(int.from_bytes(code.encode(),'little'),'')
            if self._type == 'Mesh':
                if key in _MESH_KEYS: return _MeshCollection(self,key)
                if key=='uv_layers': return _UVLayers(self)
                if key=='attributes': return _Attributes(self)
            if self._type=='BoneCollection' and key=='parent':
                return _proxy(_rna('bonecollparent',self._id))
            if key in _BBONE_REST_KEYS:
                kind=self._type
                if kind in _BONE_TYPES and (kind!='PoseBone' or key in _BBONE_POSE_KEYS):
                    return _unpack(_rna('apimeshRig',self._id,'parameter',key))
            if self._type=='ViewLayer' and key=='update': return _Depsgraph(self).update
            if self._type=='PoseBone':
                if key=='bone': return _proxy(_rna('apimeshRig',self._id,'bones','bone'))
                if key in ('matrix','matrix_basis','matrix_channel'):
                    return Matrix(_rna('apimeshRig',self._id,'pose',key))
                if key in ('head','tail','vector'): return Vector(_rna('apimeshRig',self._id,'pose',key))
                if key in ('length','is_in_ik_chain'): return _rna('apimeshRig',self._id,'pose',key)
            if self._type=='Bone' and key in ('matrix','matrix_local','head','tail','head_local','tail_local','vector'):
                value=_rna('apimeshRig',self._id,'bone',key)
                return Matrix(value) if key.startswith('matrix') else Vector(value)
            if self._type in ('Bone','EditBone','PoseBone') and key=='color':
                return _BoneColor(self)
            if self._type.startswith('FModifier') and key=='coefficients':
                return _FModifierCoefficients(self)
            if self._type=='FCurve':
                if key=='driver': return None if _rna('drvexpr',self._id) is None else _Driver(self)
                if key=='keyframe_points': return _KeyframePoints(self)
                if key=='evaluate': return lambda frame:_rna('fceval',self._id,frame)
                if key=='update': return _call_method('fcupd').__get__(self,type(self))
            if self._type=='DriverVariable':
                if key in ('name','type'): return _rna(_driver_var_fields[key],self._id)
                if key=='targets': return tuple(_DriverTarget(self,i) for i in range(_rna('drvtgtlen',self._id)))
            if self._type=='WindowManager' and app.background:
                if key=='keyconfigs': return _background_keyconfigs
                if key=='clipboard': return _rna('clipboard')
            if self._type=='Image':
                if key=='size': return tuple(_rna('imgsize',self._id))
                if key=='pixels': return _ImagePixels(self)
                if key=='save': return lambda *,filepath='': _rna('imgsave',self._id,None,filepath)
            if self._edit and key in _EDIT_KEYS:
                raw=_rna('ebget',self._id,key)
                if key=='parent':
                    parent=_proxy(raw)
                    if parent is not None: parent._edit=True
                    return parent
            else:
                source = self._source() if self._source else None
                if source is not None: source._prefetch(key)
                raw=_cache[slot] if slot in _cache else _rna('get',self._id,key)
            _cache[slot]=raw
        if raw is _missing:
            method = _methods.get(key)
            if method is not None: return method.__get__(self,type(self))
            raise AttributeError(f'{self._type} has no property {key!r}')
        if isinstance(raw,dict) and '__rna_subrecord' in raw:
            return _Subrecord(self,key,raw['__rna_subrecord'])
        return _wrapped_value(raw,key,_path_child(self._path,key),lambda v: setattr(self,key,v))

    def __setattr__(self,key,value):
        if key.startswith('_'):
            object.__setattr__(self,key,value); return
        if key=='active_selection_set' and self._type=='Object':
            _rna('apimeshObject',self._id,key,value)
            _invalidate()
            return
        if key in _TEXT_POSITIONS and self._type=='Text':
            _rna('apidata','text_pos',self._id,_TEXT_POSITIONS.index(key),value)
            _invalidate()
            return
        if key=='mirror_xr_session' and self._type=='SpaceView3D':
            _rna('xr','mirror_set',self._id,value); return
        if (prop := _rna_property(self._type,key)) is not None:
            prop.__set__(self,value); return
        if key=='pixels' and self._type=='Image':
            _ImagePixels(self).foreach_set(value)
            return
        if key=='clipboard' and self._type=='WindowManager' and app.background:
            _rna('clipboard',value)
            return
        if key in _driver_var_fields and self._type=='DriverVariable':
            _rna(_driver_var_fields[key],self._id,value)
            _invalidate()
            return
        if key in _BBONE_REST_KEYS:
            kind=self._type
            if kind in _BONE_TYPES and (kind!='PoseBone' or key in _BBONE_POSE_KEYS):
                _edit_bone_call(self,'parameter',key,value,self._edit)
                return
        if key in _BBONE_HANDLES and self._type in ('Bone','EditBone'):
            if value is not None and (not isinstance(value,_Proxy) or value._type!=self._type):
                raise TypeError(f'{key} requires a {self._type} or None')
            _edit_bone_call(self,'custom_handle',_BBONE_HANDLES[key],value._id if value is not None else None)
            return
        if self._type=='BoneCollection' and key=='parent':
            _rna('bonecollparent',self._id,value)
            _invalidate()
            return
        if self._edit and key=='matrix':
            _rna('apimeshRig',self._id,'edit_matrix',value)
            _invalidate()
            _publish_property(self,key)
            return
        if self._type=='PoseBone' and key in ('matrix','matrix_basis'):
            _rna('apimeshRig',self._id,'pose_matrix_set' if key=='matrix' else 'pose_basis_set',value)
            _invalidate()
            _publish_property(self,key)
            return
        if isinstance(value,Matrix): value=[value[i][j] for j in range(len(value[0])) for i in range(len(value))]
        if self._edit and key in _EDIT_KEYS:
            _rna('ebset',self._id,key,value)
        else:
            _rna('set',self._id,key,value)
        _invalidate()
        _publish_property(self,key)

    def __getitem__(self,key):
        value=_rna('pg',self._id,key)
        if value is _missing: raise KeyError(key)
        reference,value=value
        return _proxy(value) if reference else _unpack(value)
    def __setitem__(self,key,value):
        if isinstance(value,_Proxy): _rna('ps',self._id,key,None,value._id)
        elif isinstance(value,float): _rna('idpropSetTyped',self._id,key,'double',value)
        elif isinstance(value,(tuple,list,Vector)) and value and all(isinstance(v,float) for v in value):
            _rna('idpropSetTyped',self._id,key,'double_array',value)
        else: _rna('ps',self._id,key,value)
        _publish_property(self,key)
    def __delitem__(self,key):
        _rna('pdel',self._id,key)
        _publish_property(self,key)
    def id_properties_ui(self,key): return _IdPropertyUi(self,key)
    @property
    def id_data(self):
        if self._id == 0 or self._type == 'BlendData': return None
        return _proxy(_rna('iddata',self._id))
    @property
    def session_uid(self):
        if self._id == 0 or self._type == 'BlendData': return 0
        return _rna('uid',self._id)
    def as_pointer(self): return self._id
    def path_from_id(self, property=''):
        quote=lambda name:'["'+name.replace('\\','\\\\').replace('"','\\"')+'"]'
        typ=self._type
        if self.id_data==self: path=''
        elif typ=='PoseBone': path='pose.bones'+quote(self.name)
        elif typ in ('Bone','EditBone'): path=('edit_bones' if typ=='EditBone' else 'bones')+quote(self.name)
        else:
            collection=self._source() if self._source else None
            if collection is None: raise ValueError(f'no ID-relative path for {typ}')
            path=collection._info['of']+quote(self.name)
        return path+('.' if path and property and not property.startswith('[') else '')+property
    def get(self,key,default=None):
        try: return self[key]
        except KeyError: return default
    def keys(self): return _rna('pk',self._id)
    def values(self): return [self[key] for key in self.keys()]
    def items(self): return [(key,self[key]) for key in self.keys()]
    def __contains__(self,k): return k in self.keys()


def _parse_rna_path(path):
    import ast
    import re
    parts=[]
    pos=0
    for match in re.finditer(r'([A-Za-z_]\w*)|\[("(?:\\.|[^"\\])*"|\d+)\]',path):
        attr=match[1] is not None
        if path[pos:match.start()] != ('.' if attr and pos else ''):
            raise ValueError(f'invalid RNA path {path!r}')
        parts.append((attr,match[1] if attr else ast.literal_eval(match[2])))
        pos=match.end()
    if pos!=len(path): raise ValueError(f'invalid RNA path {path!r}')
    return parts


class _MessageProperty:
    def __init__(self,owner,key):
        self.owner=owner
        self.key=key
    def update(self):
        _publish_property(self.owner,self.key)


def _message_key(key):
    if isinstance(key,_MessageProperty):
        return (key.owner._type,key.key,key.owner._id)
    if isinstance(key,_Proxy):
        return (key._type,None,key._id)
    if isinstance(key,_BpyType):
        return (key.__name__,None,None)
    if isinstance(key,tuple) and len(key)==2 and isinstance(key[0],_BpyType) and isinstance(key[1],str):
        return (key[0].__name__,key[1],None)
    raise TypeError('expected RNA type, data-block, property or (type, property) tuple')


def _subscribe_rna(*,key,owner,args,notify,options=()):
    if not callable(notify) or not isinstance(args,tuple):
        raise TypeError('notify must be callable and args must be a tuple')
    if set(options)-{'PERSISTENT'}: raise ValueError('unknown message bus subscription option')
    token=object()
    typed=_message_key(key)
    _subscriptions[token]=(typed,owner,args,notify,'PERSISTENT' in options)


def _clear_by_owner(owner):
    for token,(_,sub_owner,_,_,_) in list(_subscriptions.items()):
        if sub_owner is owner:
            del _subscriptions[token]
            _pending_notifications.pop(token,None)


def _publish_message(typ,prop,ref):
    for token,((sub_type,sub_prop,sub_ref),_,_,_,_) in _subscriptions.items():
        if sub_type==typ and (sub_prop is None or sub_prop==prop) and (sub_ref is None or sub_ref==ref):
            _pending_notifications[token]=None


def _publish_rna(*,key):
    _publish_message(*_message_key(key))


def _publish_property(owner,prop):
    if _subscriptions:
        _publish_message(owner._type,prop,owner._id)


def _flush_notifications():
    pending=list(_pending_notifications)
    _pending_notifications.clear()
    for token in pending:
        sub=_subscriptions.get(token)
        if sub is None: continue
        _,_,args,notify,_=sub
        try: notify(*args)
        except Exception as exc: _reports.append(f'Message bus callback failed: {exc}')


msgbus=_module('bpy.msgbus')
msgbus.subscribe_rna=_subscribe_rna
msgbus.clear_by_owner=_clear_by_owner
msgbus.publish_rna=_publish_rna


class _IdPropertyUi:
    def __init__(self,owner,key): self.owner=owner; self.key=key
    def as_dict(self): return _rna('idpui',self.owner._id,self.key)
    def clear(self): _rna('idpui',self.owner._id,self.key,None)
    def update(self,**options):
        if options.get('items') is not None:
            options['items']=[_idprop_enum_item(item) for item in options['items']]
        _rna('idpui',self.owner._id,self.key,options)
    def update_from(self,source): self.update(**source.as_dict())


_idprop_icons=None


def _idprop_enum_item(item):
    if item is None or len(item)!=5 or not isinstance(item[3],str): return item
    global _idprop_icons
    if _idprop_icons is None:
        raw=_rna('apidatameta','type','UILayout')
        _idprop_icons=raw['functions']['operator']['parameters']['icon']['enum_items']
    return (*item[:3],_idprop_icons.get(item[3],{}).get('value',0),item[4])


class _Subrecord:
    def __init__(self,owner,prefix,typename):
        object.__setattr__(self,'_owner',owner)
        object.__setattr__(self,'_prefix',prefix)
        object.__setattr__(self,'_typename',typename)
    @property
    def id_data(self): return self._owner.id_data
    @property
    def bl_rna(self): return _rna_type(self._typename)
    def __getattr__(self,key):
        path=self._prefix+'.'+key
        raw=_rna('get',self._owner._id,path)
        if raw is _missing: raise AttributeError(key)
        if isinstance(raw,dict) and '__rna_subrecord' in raw:
            return _Subrecord(self._owner,path,raw['__rna_subrecord'])
        return _wrapped_value(raw,key,_path_child(self._owner._path,path),lambda v:setattr(self,key,v))
    def __setattr__(self,key,value):
        _rna('set',self._owner._id,self._prefix+'.'+key,value)
        _invalidate()


class bpy_prop_collection(_Proxy):
    def __getattr__(self,key):
        if key=='write' and self._path == ('data',['libraries']):
            return _library_write
        if key=='update' and self._path and self._path[1][-1:] == ['view_layers']:
            return self._update_layers
        if key=='active_index' and self._info.get('owner')=='Armature' and self._info.get('of')=='collections':
            return _rna('bonecollactive',self._id,True)
        if key=='append' and self._info.get('of')=='materials':
            return self._append_material
        if key=='move' and self._info.get('of')=='constraints':
            def move(from_index, to_index):
                _rna('constraintmove', self._id, from_index, to_index)
                _invalidate()
            return move
        return super().__getattr__(key)

    def _append_material(self,material):
        _rna('msset',self._id,None,material._id)
        _invalidate()

    def _update_layers(self):
        for layer in self:
            layer.update()

    def __len__(self):
        key=(self._id,'\0length')
        if key not in _cache: _cache[key]=_rna('len',self._id)
        return _cache[key]
    def _ids(self):
        key=(self._id,'\0items')
        if key not in _cache: _cache[key]=_rna('items',self._id)
        return _cache[key]
    def _item(self,identifier,key):
        result=_proxy(identifier,False,_path_child(self._path,_ItemKey(key) if isinstance(key,str) else key))
        if result is not None:
            result._source=weakref.ref(self)
            result._edit=self._info.get('of')=='edit_bones'
        return result
    def __iter__(self): return (self._item(i,k) for k,i in enumerate(self._ids()))
    def __getitem__(self,key):
        if isinstance(key,slice): return list(self)[key]
        if isinstance(key,int):
            ids=self._ids()
            return self._item(ids[key],key)
        i=_rna('key',self._id,key)
        if i<0: raise KeyError(key)
        return self._item(i,key)
    def get(self,key,default=None):
        try: return self[key]
        except (KeyError,IndexError): return default
    def keys(self): return [v.name for v in self]
    def values(self): return list(self)
    def items(self): return [(v.name,v) for v in self]
    def __contains__(self,key): return self.get(key) is not None if isinstance(key,(str,int)) else any(key==v for v in self)
    @property
    def active(self):
        if self._info.get('owner')=='ViewLayer' and self._info.get('of')=='objects':
            return _unpack(_rna('active'))
        if self._info.get('of')=='nodes': return _proxy(_rna('ntact',self._id))
        if self._info.get('owner')=='Armature':
            kind=self._info.get('of')
            if kind in ('bones','edit_bones'):
                bone=_proxy(_rna('armboneactive',self._id))
                if bone is not None and kind=='edit_bones': bone._edit=True
                return bone
            if kind=='collections': return _proxy(_rna('bonecollactive',self._id,False))
        return super().__getattr__('active')
    @active.setter
    def active(self,target):
        if self._info.get('owner')=='ViewLayer' and self._info.get('of')=='objects':
            _rna('setactive',target)
            _invalidate()
        elif self._info.get('of')=='nodes':
            _rna('ntact',self._id,target)
            _invalidate()
        elif self._info.get('owner')=='Armature' and self._info.get('of') in ('bones','edit_bones'):
            _rna('armboneactive',self._id,target)
            _invalidate()
        elif self._info.get('owner')=='Armature' and self._info.get('of')=='collections':
            _rna('bonecollactive',self._id,False,target)
            _invalidate()
        else: super().__setattr__('active',target)
    def __setattr__(self,key,value):
        if key=='active': type(self).active.fset(self,value)
        elif key=='active_index' and self._info.get('owner')=='Armature' and self._info.get('of')=='collections':
            _rna('bonecollactive',self._id,True,value)
            _invalidate()
        else: super().__setattr__(key,value)
    def find(self,key,*,index=0):
        if self._info.get('of')=='fcurves':
            index=max(0,index)
            return next((curve for curve in self if curve.data_path==key and curve.array_index==index),None)
        return next((i for i,v in enumerate(self) if v.name==key),-1)
    def _prefetch(self,key):
        if key.startswith('matrix') and self._path and 'edit_bones' in self._path[1]: return
        slot=(self._id,'\0column',key)
        if slot in _cache: return
        _cache[slot]=True
        ids=self._ids()
        rows=_rna('properties',ids,[key])
        for identifier,row in zip(ids,rows,strict=True): _cache[int(identifier),key]=row[0]
    def foreach_get(self, attr, buffer):
        self._prefetch(attr)
        j=0
        for item in self:
            value=getattr(item,attr)
            if isinstance(value,(tuple,list,Vector,Matrix)): values=value
            else: values=(value,)
            for value in values:
                if j>=len(buffer): raise RuntimeError('sequence length mismatch')
                buffer[j]=value; j+=1
        if j!=len(buffer): raise RuntimeError('sequence length mismatch')
    def foreach_set(self, attr, buffer):
        self._prefetch(attr)
        changes=[]; i=0
        for item in self:
            old=getattr(item,attr)
            if isinstance(old,(tuple,list,Vector)):
                value=list(buffer[i:i+len(old)]); i+=len(old)
            else:
                if i>=len(buffer): raise RuntimeError('sequence length mismatch')
                value=type(old)(buffer[i]); i+=1
            changes.append([item._id,attr,value])
        if i!=len(buffer): raise RuntimeError('sequence length mismatch')
        _rna('set_many',changes); _invalidate()
    def new(self,*args,**kwargs):
        # Data collections are keyed by ID kind, child collections by their RNA name.
        fields={
            'Object':('name','object_data'), 'Image':('name','width','height','alpha','float_buffer'),
            'Armature':('name',), 'edit_bones':('name',), 'modifiers':('name','type'),
            'constraints':('type',), 'assets':('name',), 'ShaderNodeTree':('name','type'),
            'collections':('name','parent'), 'bone_collections':('name','parent'),
            'nodes':('type',), 'links':('input','output','verify_limits','handle_dynamic_sockets'),
            'slots':('id_type','name'),
            'strips':('type',) if self._info.get('owner')=='ActionLayer' else ('name','start','action'),
            'fcurves':('data_path','index','group_name'), 'drivers':('data_path','index'),
            'Curve':('name','type'), 'Light':('name','type'),
        }
        if kwargs:
            fields=fields.get(self._info.get('of'),('name','type'))
            args=list(args)
            for key in kwargs:
                if key not in fields or fields.index(key)<len(args): raise TypeError(f'unexpected keyword {key!r}')
            if any(k in kwargs for k in fields):
                args.extend(kwargs.get(k,_missing) for k in fields[len(args):max(fields.index(k) for k in kwargs)+1])
        identifier=_rna('make',self._id,*args); _invalidate()
        result=self._item(identifier,None)
        if result is not None: result._path=None
        return result
    def remove(self,item,do_unlink=True,**kwargs):
        if kwargs: raise TypeError(f'unsupported remove options {tuple(kwargs)}')
        _rna('remove',self._id,item,do_unlink); _invalidate()
    def link(self,item): _rna('link',self._id,item); _invalidate()
    def unlink(self,item): _rna('unlink',self._id,item); _invalidate()
    def load(self,filepath,*,check_existing=False,**options):
        if self._path == ('data',['libraries']):
            if check_existing: raise TypeError('libraries.load() does not accept check_existing')
            return _library_load(filepath,**options)
        if self._info.get('of')!='Image': raise AttributeError('load')
        if options: raise TypeError(f'unexpected image load options {tuple(options)}')
        result=_proxy(_rna('imgload',filepath,check_existing))
        _invalidate()
        return result
    def clear(self): _rna('collclear',self._id); _invalidate()
    def __bool__(self): return bool(len(self))


class _KeyframePoint:
    def __init__(self,curve,index):
        object.__setattr__(self,'_curve',curve)
        object.__setattr__(self,'_index',index)

    def __getattr__(self,name):
        value=_rna('fcpoint',self._curve._id,self._index,name)
        if name in ('co','handle_left','handle_right'):
            return _wrapped_value(value,name,None,lambda value:setattr(self,name,value))
        return value

    def __setattr__(self,name,value):
        _rna('fcpoint',self._curve._id,self._index,name,value)
        _invalidate()


class _KeyframePoints:
    def __init__(self,curve): self._curve=curve
    def __len__(self): return _rna('fckplen',self._curve._id)
    def __iter__(self): return (_KeyframePoint(self._curve,i) for i in range(len(self)))
    def __getitem__(self,index):
        length=len(self)
        if index<0: index+=length
        if not 0<=index<length: raise IndexError('keyframe index out of range')
        return _KeyframePoint(self._curve,index)
    def add(self,count):
        _rna('fckpadd',self._curve._id,count)
        _invalidate()
    def insert(self,frame,value,*,keyframe_type='KEYFRAME'):
        index=_rna('fcpointedit',self._curve._id,True,frame,value)
        _invalidate()
        point=_KeyframePoint(self._curve,index)
        if keyframe_type!='KEYFRAME': point.type=keyframe_type
        return point
    def remove(self,point):
        if not isinstance(point,_KeyframePoint) or point._curve!=self._curve:
            raise TypeError('expected a keyframe from this F-Curve')
        _rna('fcpointedit',self._curve._id,False,point._index)
        _invalidate()


class _MeshRow:
    def __init__(self, collection, index):
        object.__setattr__(self,'_collection',collection)
        object.__setattr__(self,'index',index)
    def __getattr__(self,key):
        c=self._collection
        raw=c._row(key,self.index)
        return _wrapped_value(raw,key,None,lambda value:setattr(self,key,value))
    def __setattr__(self,key,val):
        c=self._collection; _rna('mset',c.mesh._id,c.key,key,self.index,val); _invalidate()


class _MeshCollection:
    _width = {'co':3,'normal':3,'center':3,'uv':2,'vertices':2,'edge_index':1,'vertex_index':1,'select':1,'hide':1,'use_smooth':1,'material_index':1,'loop_total':1,'loop_start':1,'area':1}
    def __init__(self,mesh,key): self.mesh=mesh; self.key=key
    def __len__(self):
        slot=(self.mesh._id,self.key,'len')
        if slot not in _cache: _cache[slot]=_rna('mlen',self.mesh._id,self.key)
        return _cache[slot]
    def __iter__(self): return (_MeshRow(self,i) for i in range(len(self)))
    def __getitem__(self,key):
        if isinstance(key,slice): return [_MeshRow(self,i) for i in range(*key.indices(len(self)))]
        if key<0: key+=len(self)
        if not 0<=key<len(self): raise IndexError(key)
        return _MeshRow(self,key)
    def _kind(self,attr,write=False): return 'i' if _rna('meshcolint',self.mesh._id,self.key,attr,write) else 'f'
    def foreach_get(self,attr,buffer):
        kind=self._kind(attr)
        values=_number_column(_rna('meshcolumn',self.mesh._id,self.key,attr,kind,len(buffer)),kind)
        if isinstance(buffer,array.array) and buffer.typecode==kind: buffer[:]=values
        else:
            for i,value in enumerate(values): buffer[i]=value
    def foreach_set(self,attr,buffer):
        kind=self._kind(attr,True)
        _rna('meshcolumn',self.mesh._id,self.key,attr,kind,_pack(buffer,kind)); _invalidate()
    def _row(self,attr,index):
        width=self._width.get(attr)
        if width and (attr!='vertices' or self.key=='edges'):
            slot=(self.mesh._id,self.key,attr)
            if slot not in _cache:
                kind=self._kind(attr)
                try: _cache[slot]=_number_column(_rna('meshcolumn',self.mesh._id,self.key,attr,kind,len(self)*width),kind)
                except RuntimeError: _cache[slot]=None
            col=_cache[slot]
            if col is not None:
                if width!=1: return list(col[index*width:(index+1)*width])
                return bool(col[index]) if attr in {'select','hide','use_smooth'} else col[index]
        return _rna('mget',self.mesh._id,self.key,attr,index)


class _AttributeData(_MeshCollection):
    def __len__(self):
        name=self.key.removeprefix('attributes.')
        return next(row[3] for row in self.mesh.attributes._rows() if row[0]==name)


class _Attribute:
    def __init__(self,mesh,row):
        self._mesh=mesh
        self.name,self.domain,self.data_type,_=row

    @property
    def data(self): return _AttributeData(self._mesh,'attributes.'+self.name)


class _Attributes:
    def __init__(self,mesh): self._mesh=mesh
    def _rows(self):
        slot=(self._mesh._id,'\0attrs')
        if slot not in _cache: _cache[slot]=_rna('attrs',self._mesh._id)
        return _cache[slot]
    def __len__(self): return len(self._rows())
    def __iter__(self): return (_Attribute(self._mesh,row) for row in self._rows())
    def __getitem__(self,key):
        rows=self._rows()
        if isinstance(key,int): return _Attribute(self._mesh,rows[key])
        if isinstance(key,slice): return [_Attribute(self._mesh,row) for row in rows[key]]
        for row in rows:
            if row[0]==key: return _Attribute(self._mesh,row)
        raise KeyError(key)
    def get(self,key,default=None):
        try: return self[key]
        except (KeyError,IndexError): return default
    def keys(self): return [row[0] for row in self._rows()]
    def new(self,name,type,domain):
        name=_rna('attrnew',self._mesh._id,name,type,domain,False)
        _invalidate()
        return self[name]
    def remove(self,attribute):
        if not isinstance(attribute,_Attribute) or attribute._mesh!=self._mesh:
            raise TypeError('expected an attribute of this mesh')
        _rna('attrrem',self._mesh._id,attribute.name)
        _invalidate()
    @property
    def active_index(self): return self._mesh.attributes_active_index
    @active_index.setter
    def active_index(self,index): self._mesh.attributes_active_index=index
    @property
    def active(self):
        index=self.active_index
        return self.get(index) if index>=0 else None
    @active.setter
    def active(self,attribute): self.active_index=self.keys().index(attribute.name) if attribute else -1


class _UVLayer:
    def __init__(self,mesh,name):
        self._mesh=mesh
        self.name=name

    @property
    def data(self):
        return _UVData(self._mesh,'uv_layers.'+self.name)

    uv=data

    @property
    def active(self): return self._mesh.uv_layers.active.name==self.name

    @active.setter
    def active(self,enabled):
        if enabled: self._mesh.active_uv_map_attribute=self.name

    @property
    def active_render(self):
        layers=self._mesh.uv_layers
        return (self._mesh.default_uv_map_attribute or layers.keys()[0])==self.name

    @active_render.setter
    def active_render(self,enabled):
        if enabled: self._mesh.default_uv_map_attribute=self.name


class _UVData(_MeshCollection):
    def __len__(self):
        return 0 if self.mesh.is_editmode else _MeshCollection(self.mesh,'loops').__len__()

    def foreach_get(self,attr,buffer):
        return super().foreach_get('uv' if attr=='vector' else attr,buffer)

    def foreach_set(self,attr,buffer):
        return super().foreach_set('uv' if attr=='vector' else attr,buffer)


class _UVLayers:
    def __init__(self,mesh): self._mesh=mesh

    def keys(self):
        key=(self._mesh._id,'\0uvnames')
        if key not in _cache: _cache[key]=_rna('uvnames',self._mesh._id)
        return list(_cache[key])

    def __len__(self): return len(self.keys())
    def __iter__(self): return (_UVLayer(self._mesh,name) for name in self.keys())
    def __getitem__(self,key):
        names=self.keys()
        if isinstance(key,slice): return [_UVLayer(self._mesh,name) for name in names[key]]
        if isinstance(key,int): key=names[key]
        elif key not in names: raise KeyError(key)
        return _UVLayer(self._mesh,key)
    def get(self,name,default=None):
        try: return self[name]
        except (KeyError,IndexError): return default

    @property
    def active_index(self):
        names=self.keys()
        if not names: return -1
        active=self._mesh.active_uv_map_attribute
        return names.index(active) if active in names else 0

    @active_index.setter
    def active_index(self,index):
        names=self.keys()
        if 0<=index<len(names): self._mesh.active_uv_map_attribute=names[index]

    @property
    def active(self): return self.get(self.active_index) if len(self) else None

    @active.setter
    def active(self,layer): self._mesh.active_uv_map_attribute=layer.name if layer else ''

    def new(self,name='UVMap',do_init=True):
        added=_rna('attrnew',self._mesh._id,name,'FLOAT2','CORNER',do_init)
        _invalidate()
        return _UVLayer(self._mesh,added)

    def remove(self,layer):
        if not isinstance(layer,_UVLayer) or layer._mesh!=self._mesh: raise TypeError('expected a UV layer of this mesh')
        _rna('attrrem',self._mesh._id,layer.name)
        _invalidate()


class _ImagePixels:
    def __init__(self,image): self._image=image
    def __len__(self): return _rna('imgpxlen',self._image._id)
    def _all(self): return _number_column(_rna('imgcolumn',self._image._id),'f')
    def __iter__(self): return iter(self._all())
    def __getitem__(self,key):
        if isinstance(key,slice): return tuple(self._all()[key])
        n=len(self)
        if key<0: key+=n
        if not 0<=key<n: raise IndexError(key)
        return _rna('imgpxat',self._image._id,key)
    def __setitem__(self,key,value):
        if isinstance(key,slice):
            data=self._all()
            data[key]=array.array('f',value)
            self.foreach_set(data)
            return
        n=len(self)
        if key<0: key+=n
        if not 0<=key<n: raise IndexError(key)
        _rna('imgpxset',self._image._id,key,value); _invalidate()
    def foreach_get(self,buffer):
        values=self._all()
        if len(values)!=len(buffer): raise RuntimeError('sequence length mismatch')
        if isinstance(buffer,array.array) and buffer.typecode=='f': buffer[:]=values
        else:
            for i,value in enumerate(values): buffer[i]=value
    def foreach_set(self,buffer):
        _rna('imgcolumn',self._image._id,_pack(buffer,'f')); _invalidate()


def _from_pydata(self, vertices, edges, faces, shade_flat=True):
    vertices=_pack((v for row in vertices for v in row),'f')
    edges=_pack((v for row in edges for v in row),'i')
    faces=list(faces)
    _rna('pydata',self._id,vertices,_pack((i for row in faces for i in row),'i'),_pack(map(len,faces),'i'),edges,shade_flat)
    _invalidate()


def _call_method(method,wrap=False,mutates=True):
    def call(self,*args):
        value=_rna(method,self._id,*args)
        if mutates: _invalidate()
        return _proxy(value) if wrap else _unpack(value)
    return call


_driver_var_fields={'name':'drvvarname','type':'drvvartype'}


class _DriverVariables:
    def __init__(self,curve): self._curve=curve
    def __iter__(self): return map(_proxy,_rna('drvvars',self._curve._id))
    def __len__(self): return len(_rna('drvvars',self._curve._id))
    def __getitem__(self,key):
        if isinstance(key,(int,slice)): return list(self)[key]
        for var in self:
            if var.name==key: return var
        raise KeyError(key)
    def get(self,key,default=None):
        try: return self[key]
        except (KeyError,IndexError): return default
    def new(self):
        var=_proxy(_rna('drvvarnew',self._curve._id))
        _invalidate()
        return var
    def remove(self,var):
        if var not in self: raise TypeError('expected a variable of this driver')
        _rna('drvvarrem',var._id)
        _invalidate()


class _Driver:
    _fields={'type':'drvtype','expression':'drvexpr','is_valid':'drvvalid',
             'is_simple_expression':'drvsimple','use_self':'drvself'}
    def __init__(self,curve): object.__setattr__(self,'_curve',curve)
    @property
    def variables(self): return _DriverVariables(self._curve)
    def __getattr__(self,key):
        op=self._fields.get(key)
        if not op: raise AttributeError(key)
        return _rna(op,self._curve._id)
    def __setattr__(self,key,value):
        op=self._fields.get(key)
        if not op or key=='is_simple_expression': raise AttributeError(key)
        _rna(op,self._curve._id,value)
        _invalidate()


class _DriverTarget:
    _methods={'id':'drvtgtid','data_path':'drvtgtpath','bone_target':'drvtgtbone'}
    _properties=frozenset(('id_type','transform_type','transform_space','rotation_mode',
                            'context_property','fallback_value','use_fallback_value','is_fallback_used'))
    def __init__(self,var,index):
        object.__setattr__(self,'_key',(var._id,index))
    def __getattr__(self,key):
        if key in self._methods:
            value=_rna(self._methods[key],*self._key)
            if key=='id': return _proxy(value)
            return value
        if key in self._properties: return _rna('drvtgtprop',*self._key,key)
        raise AttributeError(key)
    def __setattr__(self,key,value):
        if key in self._methods: _rna(self._methods[key],*self._key,value)
        elif key in self._properties and key!='is_fallback_used': _rna('drvtgtprop',*self._key,key,value)
        else: raise AttributeError(key)
        _invalidate()


class _Depsgraph:
    def __init__(self,layer): self.view_layer=layer
    def update(self):
        _rna('apidata','graph_update',self.view_layer._id)
        _invalidate()


def _evaluated_depsgraph_get():
    graph=_Depsgraph(context.view_layer)
    if _rna('apidata','graph_ensure',graph.view_layer._id): _invalidate()
    return graph


def _driver_add(self,data_path,index=-1):
    curves=[_proxy(identifier) for identifier in _rna('drvadd',self._id,data_path,index)]
    _invalidate()
    return curves[0] if len(curves)==1 else curves


def _driver_remove(self,data_path,index=-1):
    removed=_rna('drvrem',self._id,data_path,index)
    if removed: _invalidate()
    return removed


def _keyframe(self,method,data_path,index=-1,frame=None,group='',options=None,keytype='KEYFRAME'):
    if group or options or keytype!='KEYFRAME':
        raise RuntimeError('Python keyframing does not yet support group, options or keytype')
    return _call_method(method)(self,data_path,index,frame)


def _text_as_module(text):
    module=ModuleType(os.path.splitext(text.name)[0])
    module.__file__=os.path.join(data.filepath,text.name)
    exec(compile(text.as_string(),module.__file__,'exec'),vars(module))
    return module


def _record_call(owner,op,*args):
    value=_rna('librecord',op,owner,*args)
    _invalidate()
    return _proxy(value) if value is not None else None


def _record_member(owner,key):
    if key in _ID_RECORD_METHODS:
        if key=='make_local':
            return lambda *,clear_liboverride=False,clear_asset_data=True: _record_call(
                owner,'make_local',True,bool(clear_asset_data),bool(clear_liboverride))
        if key=='override_hierarchy_create':
            def override_hierarchy(scene,view_layer,*,reference=None,do_fully_editable=False):
                if scene!=context.scene or view_layer!=context.view_layer or reference is not None:
                    raise TypeError('override_hierarchy_create: expected the current scene/view layer without a reference hint')
                return _record_call(owner,key,False,bool(do_fully_editable))
            return override_hierarchy
        if key=='is_property_overridable_library':
            return lambda property: _rna('librecord',key,owner,property)
        if key=='property_overridable_library_set':
            def overridable(property,value):
                result=_rna('librecord',key,owner,property,bool(value))
                _invalidate()
                return result
            return overridable
        return lambda *,remap_local_usages=False: _record_call(owner,'override_create',bool(remap_local_usages))
    kind=owner._type
    if kind=='Library' and key in _LIBRARY_KEYS:
        if key=='reload': return lambda: _record_call(owner,key) and None
        if key=='unpack': return lambda *,method='USE_ORIGINAL': _record_call(owner,key,method) and None
        value=_rna('librecord',key,owner)
        if key=='version': return tuple(int(part) for part in value)
        if key=='archive_libraries': return [_proxy(child) for child in value]
        return value
    if kind=='IDOverrideLibrary' and key=='operations_update':
        return lambda: _record_call(owner,key) and None
    if kind!='Text' or key not in _TEXT_KEYS: return _missing
    def call(op,*args):
        value=_rna('apidata',op,owner._id,*args)
        _invalidate()
        return value
    if key in _TEXT_POSITIONS:
        index=_TEXT_POSITIONS.index(key)
        return call('text_pos')[index>>1][index&1]
    if key=='is_modified': return call('text_modified')
    if key=='as_module': return lambda: _text_as_module(owner)
    if key=='from_string':
        def from_string(string):
            _rna('settext',owner._id,string)
            lines=string.split('\n')
            call('text_select',len(lines)-1,len(lines[-1]),len(lines)-1,len(lines[-1]))
        return from_string
    if key=='write': return lambda text: call('text_write',text) and None
    if key=='region_as_string': return lambda *,range=None: call('text_region',range)
    if key=='region_from_string': return lambda body,*,range=None: call('text_region',range,body) and None
    if key=='select_set':
        return lambda line_start,char_start,line_end,char_end: call(
            'text_select',line_start,char_start,line_end,char_end) and None
    def cursor_set(line,*,character=0,select=False):
        start=call('text_pos')[0] if select else (line,character)
        call('text_select',*start,line,character)
    return cursor_set


def _context_pose_bones(ctx,key):
    active=ctx.active_object
    if active is None: return None
    owner=active if active.type=='ARMATURE' else _proxy(_rna('apimeshObject',active._id,'armature'))
    if owner is None: return None
    if key=='active_pose_bone':
        bone=_proxy(_rna('active_armature_bone',owner.data._id))
        return None if bone is None or bone.hide else owner.pose.bones.get(bone.name)
    if owner==active and active.mode!='POSE': return []
    objects=(owner,)
    if key=='selected_pose_bones' and owner==active:
        objects=(ob for ob in ctx.view_layer.objects if ob.type=='ARMATURE' and ob.mode=='POSE')
    return [bone for ob in objects for bone in ob.pose.bones if bone.select and not bone.bone.hide]


def _bone_helper(bone,kind,key):
    def owner_bones():
        owner=bone.id_data
        if kind=='EditBone': return owner.edit_bones
        if kind=='PoseBone': return owner.pose.bones
        return owner.bones
    def ancestors():
        item=bone.parent
        while item is not None:
            yield item
            item=item.parent
    if key in ('x_axis','y_axis','z_axis'):
        return bone.matrix.to_3x3().col['xyz'.index(key[0])].copy()
    if key=='vector': return bone.tail-bone.head
    if key=='center': return (bone.head+bone.tail)*0.5
    if key=='basename': return bone.name.partition('.')[0]
    if key=='parent_recursive': return list(ancestors())
    if key=='parent_index':
        return lambda target: next((i for i,parent in enumerate(ancestors(),1) if parent.name==target.name),0)
    if key=='children':
        if kind=='EditBone': return [item for item in owner_bones() if item.parent==bone]
        if kind=='PoseBone':
            bones=owner_bones()
            return tuple(bones[child.name] for child in bone.bone.children)
        return [_proxy(child) for child in _rna('apimeshRig',bone._id,'bones','children')]
    if key=='children_recursive':
        children=[(item.parent_index(bone),item) for item in owner_bones()]
        return [item for depth,item in sorted(children,key=lambda row:row[0]) if depth]
    chain=[]
    item=bone
    while True:
        matches=[child for child in item.children if child.basename==bone.basename]
        if len(matches)!=1: return chain
        item=matches[0]
        chain.append(item)


class _SelectionRows:
    def __init__(self,owner,parent=None): self._owner=owner; self._parent=parent
    def _read(self):
        rows=_rna('apimeshObject',self._owner._id,'selection_sets')
        return rows, rows if self._parent is None else rows[self._parent]['bone_ids']
    def _write(self,rows):
        _rna('apimeshObject',self._owner._id,'selection_sets',rows)
        _invalidate()
    def __len__(self): return len(self._read()[1])
    def __iter__(self): return (_SelectionRow(self,i) for i in range(len(self)))
    def __getitem__(self,index):
        _, entries=self._read()
        if isinstance(index,str):
            try: index=next(i for i,row in enumerate(entries) if row['name']==index)
            except StopIteration: raise KeyError(index) from None
        if index<0: index+=len(entries)
        if not 0<=index<len(entries): raise IndexError(index)
        return _SelectionRow(self,index)
    def __contains__(self,item):
        return any(entry['name']==item for entry in self._read()[1])
    def keys(self): return [entry['name'] for entry in self._read()[1]]
    def add(self):
        rows, entries=self._read()
        index=len(entries)
        entries.append({'name':'','is_selected':False,'bone_ids':[]} if self._parent is None else {'name':''})
        self._write(rows)
        return _SelectionRow(self,index)
    def remove(self,index):
        rows, entries=self._read()
        del entries[index]
        self._write(rows)
    def move(self,index,destination):
        rows, entries=self._read()
        if not 0<=min(index,destination)<=max(index,destination)<len(entries): raise IndexError(index,destination)
        entries.insert(destination,entries.pop(index))
        self._write(rows)
    def clear(self):
        rows, entries=self._read()
        if entries:
            entries.clear()
            self._write(rows)


class _SelectionRow:
    def __init__(self,collection,index):
        self._collection=collection
        self._index=index
    def _get(self,key): return self._collection._read()[1][self._index][key]
    def _set(self,key,value):
        rows, entries=self._collection._read()
        entries[self._index][key]=value
        self._collection._write(rows)
    name=property(lambda self:self._get('name'),lambda self,value:self._set('name',str(value)))
    is_selected=property(lambda self:self._get('is_selected'),lambda self,value:self._set('is_selected',bool(value)))
    @property
    def bone_ids(self):
        return _SelectionRows(self._collection._owner,self._index)


def _edit_bone_call(self,operation,*args):
    _rna('apimeshRig',self._id,operation,*args)
    _invalidate()


def _id_user_clear(self):
    _rna('apidata','user_clear',self._id)
    _invalidate()


@contextlib.contextmanager
def _library_load(filepath,*,link=False,pack=False,relative=False,set_fake=False,recursive=False,
                  reuse_local_id=False,assets_only=False,clear_asset_data=False,create_liboverrides=False,
                  reuse_liboverrides=False,create_liboverrides_runtime=False):
    if (pack or create_liboverrides) and not link:
        raise ValueError('pack and create_liboverrides require link')
    if pack and create_liboverrides:
        raise ValueError('pack and create_liboverrides cannot be combined')
    path=os.fspath(filepath)
    listed=json.loads(_rna('lib','list',json.dumps(dict(
        path=path,assets_only=assets_only,rna_listing=True,include_empty=True))))
    names=listed['datablocks']
    source=SimpleNamespace(**names)
    target=SimpleNamespace(**{key:[] for key in names})
    try:
        yield source,target
    finally:
        selected={key:selection for key,selection in vars(target).items() if selection}
        if selected:
            payload=dict(path=path,datablocks=selected,require_all=False,link=link,pack=pack,relative=relative,
                         set_fake=set_fake,recursive=recursive,reuse_local=reuse_local_id,assets_only=assets_only,
                         clear_asset_data=clear_asset_data,create_liboverrides=create_liboverrides,
                         reuse_liboverrides=reuse_liboverrides,create_liboverrides_runtime=create_liboverrides_runtime)
            loaded=json.loads(_rna('lib','load',json.dumps(payload)))['addresses']
            _invalidate()
            for key,addresses in loaded.items():
                setattr(target,key,[_proxy(_rna('libid',address)) if address is not None else None
                                    for address in addresses])


def _library_write(filepath,datablocks,*,path_remap='RELATIVE',fake_user=False,compress=False):
    _rna('libwrite',os.fspath(filepath),list(datablocks),path_remap,fake_user,compress)


def _mesh_action(self,action,*args):
    value=_rna('apimesh',self._id,action,*args)
    _invalidate()
    return _unpack(value)


def _object_hide_set(self,state,*,view_layer=None):
    _rna('basevis',self._id,'hide_set',view_layer,bool(state))
    _invalidate()


_methods={
    'from_pydata':_from_pydata, 'select_set':lambda self,state,*,view_layer=None:_call_method('sel')(self,state,view_layer),
    'select_get':lambda self,*,view_layer=None:_rna('selget',self._id,view_layer),
    'hide_set':_object_hide_set,
    'hide_get':lambda self,*,view_layer=None:_rna('basevis',self._id,'hide_get',view_layer),
    'visible_get':lambda self,*,view_layer=None,viewport=None:_rna('basevis',self._id,'visible_get',view_layer,viewport),
    'as_string':_call_method('text',mutates=False),
    'copy':_call_method('copyid',True), 'animation_data_create':_call_method('adtmake',True),
    'animation_data_clear':_call_method('adtclear'), 'driver_add':_driver_add, 'driver_remove':_driver_remove,
    'shape_key_add':_call_method('skadd',True), 'shape_key_remove':_call_method('skrem'),
    'shape_key_clear':_call_method('skclear'), 'frame_set':lambda self,frame,subframe=0.0:_frame_set(frame,subframe),
    'asset_mark':_call_method('assetmark'), 'asset_clear':_call_method('assetclear'),
    'asset_generate_preview':lambda self: _rna('apidata','asset_generate_preview',self._id),
    'user_clear':lambda self: _id_user_clear(self),
    'transform':lambda self,matrix,shape_keys=False: _mesh_action(self,'transform',matrix,shape_keys),
    'calc_loop_triangles':lambda self:_mesh_action(self,'triangulate'),
    'update':lambda self,*,calc_edges=False,calc_edges_loose=False:_mesh_action(self,'update',calc_edges,calc_edges_loose),
    'validate':lambda self,*,verbose=False,clean_customdata=True:_mesh_action(self,'validate',verbose,clean_customdata),
    'vertex_group_weight':_call_method('vgw',mutates=False),
    'weight':_call_method('vgw',mutates=False),
    'add':lambda self,index,weight,type:_call_method('vgadd')(self,index,weight,type),
    'remove':lambda self,index:_call_method('vgrem')(self,index),
    'keyframe_insert':lambda self,data_path,**opts:_keyframe(self,'kf',data_path,**opts),
    'keyframe_delete':lambda self,data_path,**opts:_keyframe(self,'kfd',data_path,**opts),
    'channelbag':lambda self,slot,*,ensure=False:_call_method('actbag',True)(self,slot,ensure),
    'assign':lambda self,bone:_call_method('bonecollassign')(self,bone,True),
    'unassign':lambda self,bone:_call_method('bonecollassign')(self,bone,False),
    'fileselect_add':lambda self,operator:_operator_dialog('FILE_SELECTOR',operator),
    'invoke_props_dialog':lambda self,operator,**options:_operator_dialog('PROPS_DIALOG',operator,**options),
    'invoke_confirm':lambda self,operator,event,**options:_operator_dialog('CONFIRM',operator,**options),
    'progress_begin':lambda self,min,max:_progress_begin(min,max),
    'progress_update':lambda self,value:_progress_update(value),
    'progress_end':lambda self:_progress_end(),
}

def _progress_begin(minimum,maximum):
    global _window_progress
    lo,hi=float(minimum),float(maximum)
    if not math.isfinite(lo) or not math.isfinite(hi) or hi<=lo:
        raise ValueError('progress bounds must be finite and increasing')
    _window_progress=(lo,hi,lo)

def _progress_update(value):
    global _window_progress
    if _window_progress is not None:
        lo,hi,_=_window_progress
        _window_progress=(lo,hi,min(hi,max(lo,float(value))))

def _progress_end():
    global _window_progress
    _window_progress=None

_dialogs = {}


def _operator_dialog(kind,operator,**options):
    import secrets
    if not isinstance(operator,Operator) or _operators.get(operator.bl_idname) is not type(operator):
        raise TypeError('expected a registered operator instance')
    # A closed window never answers its dialog; keep only recent requests.
    while len(_dialogs)>=32: del _dialogs[next(iter(_dialogs))]
    cls=type(operator)
    layout=None
    editable=set()
    if kind=='PROPS_DIALOG':
        operator.layout=UILayout()
        if hasattr(operator,'draw'):
            operator.draw(context)
        else:
            for name in dir(cls):
                prop=getattr(cls,name,None)
                if isinstance(prop,_Property) and 'HIDDEN' not in prop.kw.get('options',()):
                    operator.layout.prop(operator,name)
        layout=operator.layout._node

        def collect(node,enabled=True):
            props=node['props']
            enabled=enabled and props.get('active',True) and props.get('enabled',True)
            if enabled and node.get('_op') and not isinstance(props['rna']['value'],list):
                editable.add(props['id'])
            for child in node['children']:
                collect(child,enabled)

        collect(layout)
    if kind=='FILE_SELECTOR':
        from bpy_extras.io_utils import ExportHelper
        if not isinstance(getattr(cls,'filepath',None),_Property) and isinstance(getattr(cls,'directory',None),_Property):
            mode,path='directory',operator.directory
        else:
            mode,path=('save' if isinstance(operator,ExportHelper) else 'open'),getattr(operator,'filepath','')
    else:
        mode,path=('properties' if kind=='PROPS_DIALOG' else 'confirm'),''
    token=secrets.token_hex(16)
    _rna('operator_dialog',kind,token,path,mode,options.get('title',operator.bl_label),options,layout)
    _dialogs[token]=operator,dict(_overrides[-1]),editable,mode
    return None if kind=='FILE_SELECTOR' else {'RUNNING_MODAL'}


def _resume_dialog(msg):
    pending=_dialogs.pop(msg['dialog'],None)
    if pending is None:
        return {'CANCELLED'}
    op,overrides,editable,mode=pending
    cls=type(op)
    if _operators.get(op.bl_idname) is not cls:
        return {'CANCELLED'}
    with _temp_override(**overrides):
        if msg['cancel']:
            if hasattr(op,'cancel'): op.cancel(context)
            return {'CANCELLED'}
        for name,value in (msg['values'] or {}).items():
            if name not in editable: raise ValueError(f'{name!r} is not editable in this dialog')
            setattr(op,name,value)
        path=msg['filepath']
        if mode in {'open','save'}:
            if not path: raise ValueError('the file selector needs a file')
            op.filepath=path
            if isinstance(getattr(cls,'directory',None),_Property):
                op.directory=os.path.dirname(path)+os.sep
            if isinstance(getattr(cls,'filename',None),_Property):
                op.filename=os.path.basename(path)
            if isinstance(getattr(cls,'files',None),_Property):
                op.files.clear()
                op.files.add().name=os.path.basename(path)
        elif mode=='directory':
            if not msg['directory']: raise ValueError('the file selector needs a directory')
            op.directory=msg['directory']
        return op.execute(context)


def _context_copy():
    out={}
    for key in ('scene','view_layer','object','active_object','mode','collection','selected_objects','selected_editable_objects','window','screen','area','region','space_data','preferences','window_manager'):
        try: out[key]=getattr(context,key)
        except AttributeError: pass
    return out


@contextlib.contextmanager
def _temp_override(**values):
    _overrides.append({**_overrides[-1],**values})
    try: yield context
    finally: _overrides.pop()


class _BpyType(type):
    def __getattr__(cls,key):
        if key=='bl_rna': return _rna_type(cls.__name__)
        raise AttributeError(key)
    def __setattr__(cls,key,value):
        if isinstance(value,_Property): value.key=key
        super().__setattr__(key,value)
    def __instancecheck__(cls, obj):
        if isinstance(obj,_Proxy):
            typ=getattr(types,obj._type,bpy_struct)
            return issubclass(typ,cls)
        return super().__instancecheck__(obj)


class bpy_struct(metaclass=_BpyType):
    def __init__(self): self._props={}; self._assigned=set()
    def as_pointer(self): return id(self)
    def __getitem__(self,key): return self._props[key]
    def __setitem__(self,key,val): self._props[key]=val
    def __delitem__(self,key): del self._props[key]
    def __contains__(self,key): return key in self._props
    def get(self,key,default=None): return self._props.get(key,default)
    def items(self): return self._props.items()
    def keys(self): return self._props.keys()
    def is_property_set(self,name): return name in self._assigned or name in self._props and _rna_property(type(self).__name__,name) is None
    def is_property_readonly(self,name): return self.bl_rna.properties[name].is_readonly
    def property_unset(self,name):
        self._props.pop(name,None)
        self._assigned.discard(name)


class Operator(bpy_struct):
    def __init__(self):
        super().__init__()
        self._error_reports=[]

    @classmethod
    def poll_message_set(cls,message,*args):
        cls._poll_message=(message,args)

    def report(self, levels, message):
        _reports.append(f"{', '.join(sorted(levels))}: {message}")
        if levels & {'ERROR','ERROR_INVALID_INPUT','ERROR_INVALID_CONTEXT','ERROR_OUT_OF_MEMORY'}:
            self._error_reports.append(message)
    @property
    def properties(self): return self
    def as_keywords(self, *, ignore=()):
        return {name:getattr(self,name) for name in self.properties.rna_type.properties.keys()
                if name not in ignore and name!='rna_type'}
    @property
    def rna_type(self): return self.bl_rna


class _DrawType(bpy_struct):
    _draw_funcs=()
    @classmethod
    def append(cls, func): cls._draw_funcs=(*cls._draw_funcs,func)
    @classmethod
    def prepend(cls, func): cls._draw_funcs=(func,*cls._draw_funcs)
    @classmethod
    def remove(cls, func): cls._draw_funcs=tuple(f for f in cls._draw_funcs if f != func)


class Panel(_DrawType): pass
class Menu(_DrawType): pass
class UIList(_DrawType):
    bitflag_filter_item=1<<30


class UI_UL_list(UIList):
    @staticmethod
    def filter_items_by_name(pattern,bitflag,items,propname='name',flags=None,reverse=False):
        import fnmatch
        import re
        if not pattern or not items: return flags or []
        if flags is None: flags=[0]*len(items)
        pattern=re.compile(fnmatch.translate('*'+pattern+'*'),re.IGNORECASE)
        for index,item in enumerate(items):
            name=getattr(item,propname,None)
            if bool(name and pattern.match(name))!=reverse: flags[index]|=bitflag
        return flags

    @staticmethod
    def sort_items_helper(sort_data,key,reverse=False):
        sort_data.sort(key=key,reverse=reverse)
        new_order=[0]*len(sort_data)
        for new_index,entry in enumerate(sort_data):
            new_order[entry[0]]=new_index
        return new_order

    @classmethod
    def sort_items_by_name(cls,items,propname='name'):
        return cls.sort_items_helper([(i,getattr(item,propname,'')) for i,item in enumerate(items)],
                                     lambda entry:entry[1].lower())


class PropertyGroup(bpy_struct):
    def __init__(self):
        super().__init__()
        self._notify=lambda:None
        self._id_data=None

    @property
    def id_data(self): return self._id_data

    @property
    def name(self): return self._props.get('name','')
    @name.setter
    def name(self,value): self['name']=value

    def __setitem__(self,key,value):
        super().__setitem__(key,value)
        self._notify()

    def __delitem__(self,key):
        super().__delitem__(key)
        self._notify()

    def property_unset(self,name):
        super().property_unset(name)
        self._notify()

    def _snapshot(self):
        result={}
        for name,value in self._props.items():
            prop=getattr(type(self),name,None)
            if not isinstance(prop,_Property): result[name]=value
            elif 'SKIP_SAVE' not in prop.kw.get('options',()): result[name]=prop._stored(self,value)
        return result

    def _restore(self,stored,notify,id_data):
        self._notify=notify
        self._id_data=id_data
        for name,value in stored.items():
            prop=getattr(type(self),name,None)
            self._props[name]=prop._bind(self,prop._restore(self,value,notify),notify) if isinstance(prop,_Property) else _unpack(value)
            self._assigned.add(name)
class AddonPreferences(bpy_struct): pass
class KeyingSet(bpy_struct): pass
class Node(bpy_struct): pass
class NodeSocket(bpy_struct): pass
class NodeTree(bpy_struct): pass
class RenderEngine(bpy_struct): pass
class HydraRenderEngine(RenderEngine): pass


class FileHandler(bpy_struct): pass
class GizmoGroup(bpy_struct): pass
class ID(bpy_struct): pass
class Bone(bpy_struct):
    @staticmethod
    def MatrixFromAxisRoll(axis, roll):
        return Matrix(_rna('apimeshRig',None,'from_axis',axis,roll))

    @staticmethod
    def AxisRollFromMatrix(matrix, *, axis=None):
        direction,roll=_rna('apimeshRig',None,'axis_roll',matrix,axis)
        return Vector(direction),roll


class _Property:
    def __init__(self,kind,**kw): self.kind=kind; self.kw=kw; self.key=None; self.values={}; self.assigned=set()
    @property
    def function(self): return getattr(props,self.kind+'Property')
    @property
    def keywords(self): return self.kw
    def _default(self):
        if self.kind=='Collection': return _PropCollection(self.kw['type'])
        if self.kind=='Pointer':
            cls=self.kw['type']; return cls() if issubclass(cls,PropertyGroup) else None
        if 'default' in self.kw: return self.kw['default']
        if self.kind=='Enum':
            items=self.kw['items']
            if 'ENUM_FLAG' in self.kw.get('options',()): return set()
            return items[0][0] if items and not callable(items) else ''
        if self.kind.endswith('Vector'): return tuple(self._scalar(self.kind[:-6]) for _ in range(self.kw.get('size',3)))
        return self._scalar(self.kind)
    def _scalar(self, kind): return {'String':'','Bool':False,'Float':0.0,'Int':0}.get(kind)
    def _enum(self,obj):
        items=self.kw.get('items',())
        if callable(items): items=items(obj,context)
        flags='ENUM_FLAG' in self.kw.get('options',())
        return {item[0]:item[-1] if len(item)>3 and isinstance(item[-1],int) else (1<<i if flags else i)
                for i,item in enumerate(items) if item and item[0]}

    def _stored(self,obj,value):
        if isinstance(value,PropertyGroup): return value._snapshot()
        if isinstance(value,_PropCollection): return [row._snapshot() for row in value]
        if self.kind=='Enum':
            items=self._enum(obj)
            if isinstance(value,set): return sum(items.get(key,0) for key in value)
            return items.get(value,0)
        return value

    def _restore(self,obj,raw,notify):
        if self.kind=='Collection':
            result=_PropCollection(self.kw['type'])
            result._notify=notify
            result._id_data=getattr(obj,'id_data',None)
            for row in raw:
                child=result.item_type()
                child._restore(row,notify,result._id_data)
                list.append(result,child)
            return result
        if self.kind=='Pointer' and issubclass(self.kw['type'],PropertyGroup):
            result=self.kw['type']()
            result._restore(raw or {},notify,getattr(obj,'id_data',None))
            return result
        if self.kind=='Enum' and isinstance(raw,int):
            items=self._enum(obj)
            if 'ENUM_FLAG' in self.kw.get('options',()): return {key for key,value in items.items() if raw&value}
            return next((key for key,value in items.items() if value==raw),self._default())
        return _unpack(raw)

    def _bind(self,obj,value,notify):
        if self.kind=='Float': return float(value)
        if isinstance(value,(PropertyGroup,_PropCollection)):
            value._notify=notify
            value._id_data=getattr(obj,'id_data',None)
        elif self.kind.endswith('Vector'):
            if self.kind=='FloatVector' and len(value) in (2,3,4):
                subtype=self.kw.get('subtype')
                vector_type=Color if subtype in ('COLOR','COLOR_GAMMA') and len(value)==3 else Quaternion if subtype=='QUATERNION' and len(value)==4 else Vector
                value=vector_type(value)
                value._write=lambda v:notify()
            else:
                value=_PropertyArray(value,notify)
        return value

    def _write(self,obj):
        _rna('sysprop',obj._id,self.key,self._stored(obj,self.values[obj._id]))
        self.assigned.add(obj._id)
        _invalidate()
        _publish_property(obj,self.key)

    def __get__(self, obj, owner):
        if obj is None: return self
        if 'get' in self.kw: return self.kw['get'](obj)
        if isinstance(obj,_Proxy):
            if obj._id not in self.values:
                persistent='SKIP_SAVE' not in self.kw.get('options',())
                notify=(lambda:self._write(obj)) if persistent else (lambda:None)
                raw=_rna('sysprop',obj._id,self.key) if persistent else _missing
                value=self._default() if raw is _missing else self._restore(obj,raw,notify)
                self.values[obj._id]=self._bind(obj,value,notify)
                if raw is not _missing: self.assigned.add(obj._id)
            value=self.values[obj._id]
            if isinstance(value,(PropertyGroup,_PropCollection)):
                value._path=_path_child(obj._path,self.key)
            return value
        if self.key not in obj._props:
            obj._props[self.key]=self._bind(obj,self._default(),lambda:getattr(obj,'_notify',lambda:None)())
        value=obj._props[self.key]
        if isinstance(value,(PropertyGroup,_PropCollection)):
            value._path=_path_child(getattr(obj,'_path',None),self.key)
        return value

    def __set__(self,obj,value):
        if 'set' in self.kw: self.kw['set'](obj,value)
        elif isinstance(obj,_Proxy):
            persistent='SKIP_SAVE' not in self.kw.get('options',())
            self.values[obj._id]=self._bind(obj,value,(lambda:self._write(obj)) if persistent else (lambda:None))
            if persistent: self._write(obj)
            self.assigned.add(obj._id)
        else:
            notify=getattr(obj,'_notify',lambda:None)
            obj._props[self.key]=self._bind(obj,value,notify)
            obj._assigned.add(self.key)
            if 'SKIP_SAVE' not in self.kw.get('options',()): notify()
        if 'update' in self.kw: self.kw['update'](obj,context)
        if isinstance(obj,_Proxy) and ('set' in self.kw or 'SKIP_SAVE' in self.kw.get('options',())):
            _publish_property(obj,self.key)


class _PropertyArray(list):
    def __init__(self,values,notify):
        super().__init__(values)
        self._notify=notify
    def __setitem__(self,index,value):
        super().__setitem__(index,value)
        self._notify()


class _PropCollection(list):
    def __init__(self,item_type):
        super().__init__()
        self.item_type=item_type
        self._notify=lambda:None
        self._id_data=None
    def __iter__(self): return (self[i] for i in range(len(self)))
    def add(self):
        value=self.item_type()
        value._notify=self._notify
        value._id_data=self._id_data
        self.append(value)
        self._notify()
        return value
    def remove(self,index):
        del self[index]
        self._notify()
    def clear(self):
        if self:
            super().clear()
            self._notify()
    def move(self,from_index,to_index):
        self.insert(to_index,self.pop(from_index))
        self._notify()
    def find(self,name): return next((i for i,v in enumerate(self) if getattr(v,'name',None)==name),-1)
    def get(self,name,default=None):
        i=self.find(name); return self[i] if i>=0 else default
    def __getitem__(self,key):
        if isinstance(key,str):
            i=self.find(key)
            if i<0: raise KeyError(key)
            return self[i]
        child=super().__getitem__(key)
        if isinstance(key,int) and (path:=getattr(self,'_path',None)) is not None:
            child._path=_path_child(path,key%len(self))
        return child
    def keys(self): return [getattr(x,'name','') for x in self]
    def values(self): return list(self)
    def items(self): return list(zip(self.keys(),self))


props=_module('bpy.props')
props._PropertyDeferred=_Property
for _kind in ('Bool','BoolVector','Collection','Enum','Float','FloatVector','Int','IntVector','Pointer','String'):
    setattr(props,_kind+'Property',lambda _kind=_kind,**kwargs:_Property(_kind,**kwargs))


_draw_handlers={}
_draw_owner=None
_class_owner=None


class _SpaceDraw(bpy_struct):
    @classmethod
    def draw_handler_add(cls,callback,args,region_type,draw_type):
        if not callable(callback) or not isinstance(args,tuple):
            raise TypeError('expected a draw callable and a tuple of arguments')
        if region_type!='WINDOW' or draw_type not in {'PRE_VIEW','POST_VIEW','POST_PIXEL'}:
            raise ValueError('unsupported Studio draw region or phase')
        if cls._space=='NODE_EDITOR' and draw_type!='POST_PIXEL':
            raise ValueError('node editor draw handlers need POST_PIXEL')
        token=object()
        _draw_handlers[token]=(cls._space,region_type,draw_type,callback,args,_draw_owner or getattr(callback,'__module__','') or '')
        return token

    @classmethod
    def draw_handler_remove(cls,token,region_type):
        handler=_draw_handlers.get(token)
        if handler is None or (cls._space,region_type)!=handler[:2]:
            raise ValueError('draw handler is no longer registered for this region')
        del _draw_handlers[token]


class SpaceView3D(_SpaceDraw): _space='VIEW_3D'
class SpaceNodeEditor(_SpaceDraw): _space='NODE_EDITOR'


def _drop_draw_handlers(module):
    for token,(_,_,_,_,_,name) in list(_draw_handlers.items()):
        if name==module or name.startswith(module+'.'):
            del _draw_handlers[token]


class _DrawRegion:
    def __init__(self, region, width, height, bounds):
        self._region=region
        self.width,self.height=width,height
        if bounds is not None:
            left,bottom,right,top=bounds
            sx=(right-left)/width
            sy=(top-bottom)/height
            if sx and sy:
                def to_region(x,y,*,clip=True):
                    u,v=(x-left)/sx,(y-bottom)/sy
                    if clip and not (0<=u<=width and 0<=v<=height): return (-12000,-12000)
                    return int(u),int(v)
                self.view2d=SimpleNamespace(view_to_region=to_region,
                    region_to_view=lambda x,y:(left+sx*x,bottom+sy*y))

    def __getattr__(self,name): return getattr(self._region,name)


def _draw_region(space,view):
    import _ba_gpu
    width,height=view['size']
    if width<1 or height<1: return []
    def matrix(key):
        values=view.get(key)
        return Matrix([values[i::4] for i in range(4)]) if values else Matrix.Identity(4)
    model,projection=matrix('view'),matrix('window')
    region_data=SimpleNamespace(view_matrix=model,window_matrix=projection,perspective_matrix=projection @ model)
    result=[]
    region=_DrawRegion(context.region,width,height,view.get('view2d'))
    with _temp_override(region=region,region_data=region_data if space=='VIEW_3D' else None):
        for token,(kind,_,phase,callback,args,_) in tuple(_draw_handlers.items()):
            if kind!=space or token not in _draw_handlers: continue
            try:
                result.append({'phase':phase,**_ba_gpu.capture(width,height,model,projection,phase=='POST_PIXEL',callback,args)})
            except Exception as error:
                result.append({'phase':phase,'error':f'{type(error).__name__}: {error}'})
    return result


_XR_FIELDS={
    'viewer_pose_location':Vector,'viewer_pose_rotation':Quaternion,'viewer_scale':float,
    'navigation_location':Vector,'navigation_rotation':Quaternion,'navigation_scale':float,
    'active_actionmap':int,'selected_actionmap':int,
}


class _XrShading(bpy_struct):
    def __init__(self, owner): object.__setattr__(self, '_owner', owner)
    def __getattr__(self,key):
        value=_rna('xr','settings_get',self._owner,'shading.'+key)
        return Color(value) if key in ('background_color','single_color','object_outline_color') else value
    def __setattr__(self,key,value):
        _rna('xr','settings_set',self._owner,'shading.'+key,list(value) if isinstance(value,Color) else value)


class XrSessionSettings(bpy_struct):
    def __init__(self,owner): object.__setattr__(self,'_owner',owner)
    def __getattr__(self,key):
        if key=='shading': return _XrShading(self._owner)
        value=_rna('xr','settings_get',self._owner,key)
        if key=='base_pose_object': return _proxy(value)
        if key=='base_pose_location': return Vector(value)
        return value
    def __setattr__(self,key,value):
        _rna('xr','settings_set', self._owner,key,list(value) if isinstance(value,Vector) else value)


class XrSessionState(bpy_struct):
    def __init__(self): pass
    actionmaps=property(lambda self:_XrCollection(0,'actionmaps'))
    def __getattr__(self,name):
        if name not in _XR_FIELDS: raise AttributeError(name)
        return _XR_FIELDS[name](_rna('xr','state',name))
    def __setattr__(self,name,value):
        if name not in _XR_FIELDS: raise AttributeError(name)
        _rna('xr','state_set',name,list(value) if isinstance(value,(Vector,Quaternion)) else value)


def _xr_method(name, convert=lambda value:value):
    def call(context,*args):
        return convert(_rna('xr',name,*(arg._xr_id if isinstance(arg,_XrRecord) else arg for arg in args)))
    return staticmethod(call)


for _name in ('is_running','reset_to_base_pose','action_set_create','action_create','action_binding_create',
              'active_action_set_set','controller_pose_actions_set','haptic_action_apply','haptic_action_stop'):
    setattr(XrSessionState,_name,_xr_method(_name))
for _name in ('grip','aim'):
    setattr(XrSessionState,f'controller_{_name}_location_get',_xr_method(f'controller_{_name}_location_get',Vector))
    setattr(XrSessionState,f'controller_{_name}_rotation_get',_xr_method(f'controller_{_name}_rotation_get',Quaternion))
XrSessionState.action_state_get=_xr_method('action_state_get',tuple)
_xr_session=XrSessionState()


class _XrOperatorProperties:
    def __init__(self,owner): object.__setattr__(self,'_owner',owner)
    def __getattr__(self,key): return _rna('xr','map_operator_get',self._owner,key)
    def __setattr__(self,key,value): _rna('xr','map_operator_set',self._owner,key,value)


class _XrRecord(bpy_struct):
    _collections=()
    def __init__(self,identifier): object.__setattr__(self,'_xr_id',identifier)
    def __getattr__(self,key):
        if key in self._collections: return _XrCollection(self._xr_id,key)
        data=_rna('xr','map_get',self._xr_id)
        if data is None: raise ReferenceError(f'{type(self).__name__} has been removed')
        if key=='op_properties' and isinstance(self,XrActionMapItem):
            return _XrOperatorProperties(self._xr_id) if data['op'] else None
        if key not in data: raise AttributeError(key)
        value=data[key]
        if key=='pose_location': return Vector(value)
        if key=='pose_rotation': return Euler(value)
        return value
    def __setattr__(self,key,value):
        _rna('xr','map_set',self._xr_id,key,list(value) if isinstance(value,(Vector,Euler)) else value)
    def __eq__(self,other): return isinstance(other,_XrRecord) and self._xr_id==other._xr_id
    def __hash__(self): return hash(self._xr_id)


class XrActionMap(_XrRecord): _collections=('actionmap_items',)
class XrActionMapItem(_XrRecord): _collections=('bindings','user_paths')
class XrActionMapBinding(_XrRecord): _collections=('component_paths',)
class XrUserPath(_XrRecord): pass
class XrComponentPath(_XrRecord): pass


class _XrCollection:
    def __init__(self,parent,key): self._parent,self._key=parent,key
    def _call(self,method,*args):
        if self._parent==0 and args and isinstance(args[0],XrSessionState): args=args[1:]
        return _rna('xr',method,self._parent,self._key,*(arg._xr_id if isinstance(arg,_XrRecord) else arg for arg in args))
    def _wrap(self,identifier):
        if identifier is None: return None
        cls={'actionmaps':XrActionMap,'actionmap_items':XrActionMapItem,'bindings':XrActionMapBinding,
             'user_paths':XrUserPath,'component_paths':XrComponentPath}[self._key]
        return cls(identifier)
    def _ids(self): return self._call('map_list') or []
    def __iter__(self): return map(self._wrap,self._ids())
    def __len__(self): return len(self._ids())
    def __getitem__(self,key):
        if isinstance(key,str):
            value=self.find(key)
            if value is None: raise KeyError(key)
            return value
        rows=self._ids()[key]
        return list(map(self._wrap,rows)) if isinstance(key,slice) else self._wrap(rows)
    def keys(self): return [getattr(row,'name','') for row in self]
    def values(self): return list(self)
    def items(self): return list(zip(self.keys(),self))
    def get(self,name,default=None): return self.find(name) or default
    def find(self,*args): return self._wrap(self._call('map_find',*args))
    def new(self,*args,**kw):
        if kw:
            args=(*args,*(kw[key] for key in ('session_state','name','path','replace_existing') if key in kw))
        return self._wrap(self._call('map_new',*args))
    def remove(self,*args): self._call('map_remove',*args)
    def new_from_actionmap(self,*args): return self._wrap(self._call('map_copy',*args))
    new_from_item=new_from_binding=new_from_actionmap


def _xr_start_handlers():
    for callback in tuple(_handlers['xr_session_start_pre']):
        callback(None)


types=_module('bpy.types')
for _cls in (bpy_struct,bpy_prop_collection,Operator,Panel,Menu,UIList,UI_UL_list,PropertyGroup,AddonPreferences,KeyingSet,Node,NodeSocket,NodeTree,RenderEngine,HydraRenderEngine,FileHandler,GizmoGroup,ID,Bone,SpaceView3D,SpaceNodeEditor,XrSessionSettings,XrSessionState,XrActionMap,XrActionMapItem,XrActionMapBinding,XrUserPath,XrComponentPath):
    setattr(types,_cls.__name__,_cls)
types.bpy_prop_array=array.array
types.bpy_prop=_MessageProperty


def _lookup_type(name):
    if name.startswith('__'): raise AttributeError(name)
    if name in _classes: return _classes[name]
    parent=_rna('apidatameta','bpy_type_base',name)
    if parent is False: raise AttributeError(name)
    base=getattr(types,parent,bpy_struct) if parent else bpy_struct
    cls=_BpyType(name,(base,),{'__module__':'bpy.types'})
    setattr(types,name,cls)
    return cls


_stock_type_names=None


def _type_names():
    global _stock_type_names
    if _stock_type_names is None:
        _stock_type_names=frozenset(_rna('apidatameta','type_names'))
    return _stock_type_names.union(vars(types),_classes)


types.__getattr__=_lookup_type
types.__dir__=_type_names


def _rna_property(typ,key):
    cls=getattr(types,typ,bpy_struct)
    for base in cls.__mro__:
        p=vars(base).get(key)
        if isinstance(p,_Property): return p
    return None


class _RnaRows(dict):
    def __iter__(self): return iter(self.values())
    def __getitem__(self,key):
        if isinstance(key,int): return tuple(self.values())[key]
        return super().__getitem__(key)


class _RnaProperty(SimpleNamespace):
    translation_context='*'

    @property
    def fixed_type(self):
        name=self.__dict__.get('fixed_type')
        return _stock_rna_type(name) if name else None

    @property
    def srna(self):
        name=self.__dict__.get('srna')
        return _stock_rna_type(name) if name else None


_rna_metadata={}
_id_types=None


def _id_type_names():
    global _id_types
    if _id_types is None:
        _id_types={item.value:item.identifier for item in _stock_rna_type('ID').properties['id_type'].enum_items}
    return _id_types


def _stock_rna_property(row):
    value=_RnaProperty(**row)
    if 'enum_items' in row:
        enum=_RnaRows((k,SimpleNamespace(**v)) for k,v in row['enum_items'].items())
        value.enum_items=value.enum_items_static=value.enum_items_static_ui=enum
        if row.get('is_enum_flag'):
            value.default_flag=set(row['default'])
    return value


class _RnaStruct(SimpleNamespace):
    @cached_property
    def base(self):
        name=self._raw.get('base')
        return _stock_rna_type(name) if name else None

    @cached_property
    def properties(self):
        rows=_RnaRows(self.base.properties) if self.base else _RnaRows()
        for identifier,row in self._raw.get('properties',{}).items():
            rows[identifier]=_stock_rna_property(row)
        return rows

    @cached_property
    def functions(self):
        rows=_RnaRows(self.base.functions) if self.base else _RnaRows()
        for identifier,func in self._raw.get('functions',{}).items():
            params=_RnaRows((k,_stock_rna_property(p)) for k,p in func['parameters'].items())
            rows[identifier]=SimpleNamespace(**{**func,'parameters':params})
        return rows

    @property
    def name_property(self):
        key=self._raw.get('name_property')
        return self.properties.get(key) if key else None


def _stock_rna_type(name, *, for_class=False):
    table='bpy_type' if for_class and '_OT_' in name else 'type'
    key=(table,name)
    if key in _rna_metadata: return _rna_metadata[key]
    raw=_rna('apidatameta',table,name) or {}
    row=_RnaStruct(_raw=raw,identifier=raw.get('identifier',name),name=raw.get('name',name),
                   description=raw.get('description',''),translation_context=raw.get('translation_context','*'))
    _rna_metadata[key]=row
    return row


def _rna_type(name):
    cls=getattr(types,name,bpy_struct)
    native=_stock_rna_type(name,for_class=True)
    props=None
    for c in reversed(cls.__mro__):
        for identifier, prop in vars(c).items():
            if isinstance(prop,_Property):
                if props is None: props=_RnaRows(native.properties)
                kind=prop.kind.removesuffix('Vector')
                if kind=='Bool': kind='Boolean'
                default=None if prop.kind in ('Collection','Pointer') else prop._default()
                props[identifier]=SimpleNamespace(identifier=identifier,is_runtime=True,is_readonly='set' not in prop.kw and 'get' in prop.kw,type=kind.upper(),default=default)
    return native if props is None else _RnaStruct(**{**vars(native),'properties':props})


_storm_engine=None


def _hydra_engine_registration(cls, registered):
    global _storm_engine
    if (issubclass(cls,HydraRenderEngine)
            and getattr(cls,'bl_idname',None)=='HYDRA_STORM'
            and getattr(cls,'bl_delegate_id',None)=='HdStormRendererPlugin'
            and (registered or _storm_engine is cls)):
        _rna('hydra_engine_registration',cls.bl_idname,cls.bl_delegate_id,registered)
        _storm_engine=cls if registered else None


def register_class(cls):
    if not issubclass(cls,bpy_struct): raise TypeError('expected a Blender RNA class')
    if _classes.get(cls.__name__) is cls or getattr(cls,'is_registered',False):
        raise ValueError(f'{cls.__name__} is already registered')
    for base in reversed(cls.__mro__):
        if sys.version_info >= (3,14):
            import annotationlib
            annotations=annotationlib.get_annotations(base,format=annotationlib.Format.FORWARDREF)
        else:
            annotations=base.__dict__.get('__annotations__',{})
        for key,value in annotations.items():
            if isinstance(value,str) and (base is cls or 'Property(' in value):
                value=eval(value,vars(sys.modules[base.__module__]),vars(base))
            if isinstance(value,_Property):
                value.key=key
                setattr(cls,key,value)
    cls.is_registered=True
    if issubclass(cls,(Panel,UIList,Operator,GizmoGroup)):
        cls.bl_owner_id=_class_owner or ''
    _classes[cls.__name__]=cls
    setattr(types,cls.__name__,cls)
    if issubclass(cls,Operator):
        idname=cls.__dict__.get('bl_idname')
        if not isinstance(idname,str) or idname.count('.')!=1: raise ValueError('operator needs a category.name bl_idname')
        _operators[idname]=cls
        _retired_addon_operators.discard(idname)
    if issubclass(cls,AddonPreferences):
        addon=_preferences.addons.get(cls.bl_idname)
        if addon is not None: addon.preferences=cls()
    if (hook:=getattr(cls,'register',None)) is not None: hook()
    _hydra_engine_registration(cls,True)


def unregister_class(cls):
    if _classes.get(cls.__name__) is not cls and not getattr(cls,'is_registered',False):
        raise RuntimeError(f'{cls.__name__} is not registered')
    if (hook:=getattr(cls,'unregister',None)) is not None: hook()
    _hydra_engine_registration(cls,False)
    if _classes.get(cls.__name__) is cls:
        del _classes[cls.__name__]
        if getattr(types,cls.__name__,None) is cls:
            delattr(types,cls.__name__)
    cls.is_registered=False
    if _operators.get(getattr(cls,'bl_idname',None)) is cls:
        del _operators[cls.bl_idname]
        _retired_addon_operators.add(cls.bl_idname)


_LAYOUT_DEFAULTS={'active':True,'enabled':True,'alert':False,'scale_x':1.0,'scale_y':1.0,'ui_units_x':0.0,
    'alignment':'EXPAND','use_property_split':False,'use_property_decorate':True,
    'operator_context':'INVOKE_DEFAULT','emboss':'NORMAL'}
# Positional parameter names of UILayout methods, from Blender's rna_ui_api.cc.
_LAYOUT_ARGS={
    'row':('align',),'column':('align',),'column_flow':('columns','align'),
    'grid_flow':('row_major','columns','even_columns','even_rows','align'),'split':('factor','align'),
    'label':('text',),'separator':('factor',),
    'prop':('data','property'),'props_enum':('data','property'),'prop_menu_enum':('data','property'),
    'prop_enum':('data','property','value'),'prop_search':('data','property','search_data','search_property'),
    'prop_decorator':('data','property','index'),'prop_tabs_enum':('data','property'),
    'prop_with_popover':('data','property'),'prop_with_menu':('data','property'),
    'operator':('operator',),'operator_menu_hold':('operator',),'operator_enum':('operator','property'),
    'operator_menu_enum':('operator','property'),
    'menu':('menu',),'popover':('panel',),'menu_contents':('menu',),
    'popover_group':('space_type','region_type','context','category'),
    'panel':('idname',),'panel_prop':('data','property'),
    'template_ID':('data','property'),'template_ID_preview':('data','property'),'template_ID_tabs':('data','property'),
    'template_any_ID':('data','property','type_property'),
    'template_list':('listtype_name','list_id','dataptr','propname','active_dataptr','active_propname'),
    'template_icon_view':('data','property'),'template_preview':('id',),'template_curve_mapping':('data','property'),
    'template_color_ramp':('data','property'),'template_color_picker':('data','property'),
    'template_palette':('data','property'),'template_layers':('data','property','used_layers_data','used_layers_property','active_layer'),
    'template_node_view':('ntree','node','socket'),'template_path_builder':('data','property','root'),
    'template_search':('data','property','search_data','search_property'),
    'template_search_preview':('data','property','search_data','search_property'),
}


def _layout_value(value):
    if isinstance(value,(_Proxy,PropertyGroup,_PropCollection)): return _rna_path(value)
    return _encode(value)


def _enum_items(prop,owner):
    items=prop.kw['items']
    if callable(items): items=items(owner,context)
    flags='ENUM_FLAG' in prop.kw.get('options',())
    result=[]
    for index,item in enumerate(items):
        if not item or not item[0]: continue
        identifier,name,description=item[:3]
        icon,number='NONE',1<<index if flags else index
        if len(item)==4: number=item[3]
        elif len(item)>4: icon,number=item[3],item[4]
        result.append([identifier,name,icon,description,number])
    return result


def _layout_property(owner,name):
    if isinstance(owner,_Proxy): return _rna_property(owner._type,name)
    prop=getattr(type(owner),name,None)
    return prop if isinstance(prop,_Property) else None


def _layout_rna(owner,name):
    # Document properties are described by the daemon; Python-defined ones are not.
    prop=_layout_property(owner,name)
    if prop is None: return None
    vector=prop.kind.endswith('Vector')
    base=prop.kind.removesuffix('Vector')
    kind={'Bool':'BOOLEAN','Int':'INT','Float':'FLOAT','String':'STRING','Enum':'ENUM'}.get(base)
    if kind is None: return None
    rna={'type':kind,'name':prop.kw.get('name') or name,'readonly':'set' not in prop.kw and 'get' in prop.kw}
    for key in ('subtype','unit','description','min','max','soft_min','soft_max','step','precision'):
        if key in prop.kw: rna[key]=prop.kw[key]
    value=getattr(owner,name)
    if isinstance(value,set): value=sorted(value)
    elif vector:
        value=list(value)
        rna['length']=len(value)
    if base=='String' and prop.kw.get('subtype')=='PASSWORD': value=''
    rna['value']=_encode(value)
    if base=='Enum': rna['items']=_enum_items(prop,owner)
    return rna


class UILayout(bpy_struct):
    """Records draw calls as `{"type": method, "props": {...}, "children": [...]}`."""

    @property
    def property_split_factor(self):
        return 0.4000000059604645  # Blender's Layout::PROPERTY_SPLIT_FACTOR (0.4f).

    def __init__(self,typ='layout',props=None,context=None):
        self._node={'type':typ,'props':props or {},'children':[]}
        self._context=dict(context or {})

    def __setattr__(self,key,value):
        if key.startswith('_') or key=='property_split_factor': object.__setattr__(self,key,value)
        elif _LAYOUT_DEFAULTS.get(key,_missing)==value: self._node['props'].pop(key,None)
        else: self._node['props'][key]=_encode(value)

    def __getattr__(self,key):
        if key in ('bl_rna','rna_type'): return type(self).bl_rna
        if key.startswith('_'): raise AttributeError(key)
        if key in self._node['props']: return self._node['props'][key]
        if key in _LAYOUT_DEFAULTS: return _LAYOUT_DEFAULTS[key]
        def append(*args,**kwargs): return self._add(key,args,kwargs)
        return append

    def context_pointer_set(self,name,data): self._context[name]=_rna_path(data)

    def enum_item_name(self,data,property,identifier): return self._enum_item(data,property,identifier)[1]
    def enum_item_description(self,data,property,identifier): return self._enum_item(data,property,identifier)[3]

    def _enum_item(self,data,name,identifier):
        prop=_layout_property(data,name)
        if prop is None or prop.kind!='Enum':
            raise NotImplementedError('enum item text is only known for Python-defined enum properties')
        for item in _enum_items(prop,data):
            if item[0]==identifier: return item
        return [identifier,'','','',0]

    def _child(self,typ,props):
        child=UILayout(typ,props,self._context)
        self._node['children'].append(child._node)
        return child

    def _add(self,method,args,kwargs):
        names=_LAYOUT_ARGS.get(method,())
        named=dict(zip(names,args),**kwargs)
        extra=args[len(names):]
        props={}
        owner=None
        if 'data' in named and 'property' in named:
            owner,name=named.pop('data'),named.pop('property')
            props['id']=name
            path=_rna_path(owner)
            if path is not None: props['owner']=path
            rna=_layout_rna(owner,name)
            if rna is not None: props['rna']=rna
        operator=method in ('operator','operator_menu_hold','operator_enum','operator_menu_enum')
        if operator:
            props['idname']=named.pop('operator')
            props['args']={}
            if self._context: props['context']=dict(self._context)
            frame=sys._getframe(2)
            props['button_source']={'filepath':frame.f_code.co_filename,'line':frame.f_lineno}
        if extra: props['args']=[_layout_value(value) for value in extra]
        props.update({key:_layout_value(value) for key,value in named.items() if value is not None})
        child=self._child(method,props)
        if isinstance(owner,Operator) and 'rna' in props: child._node['_op']=True
        if method in ('operator','operator_menu_hold'): return _LayoutOperator(props['args'])
        if method in ('panel','panel_prop'): return child._child('panel_header',{}),child._child('panel_body',{})
        return child


class _LayoutOperator:
    def __init__(self,properties): object.__setattr__(self,'_properties',properties)
    def __setattr__(self,k,v): self._properties[k]=_encode(v)


types.UILayout=UILayout


def _record_panels(space_type=None):
    result=[]
    workspace=getattr(context,'workspace',None)
    owners=({owner.name for owner in workspace.owner_ids}
            if workspace is not None and getattr(workspace,'use_filter_by_owner',False) else None)
    for cls in list(_classes.values()):
        if not issubclass(cls,Panel) or not hasattr(cls,'draw'): continue
        if owners is not None and cls.bl_owner_id and cls.bl_owner_id not in owners: continue
        if space_type is not None and getattr(cls,'bl_space_type','')!=space_type: continue
        try:
            if hasattr(cls,'poll') and not cls.poll(context): continue
            instance=cls(); instance.layout=UILayout()
            instance.draw(context)
            for draw in instance._draw_funcs: draw(instance,context)
        except Exception as exc:
            _reports.append(f"Could not draw {cls.__name__}: {exc}")
            continue
        result.append({'id':getattr(cls,'bl_idname',cls.__name__), 'label':getattr(cls,'bl_label',''),
                       'space_type':getattr(cls,'bl_space_type',''), 'region_type':getattr(cls,'bl_region_type',''),
                       'category':getattr(cls,'bl_category',''), 'parent_id':getattr(cls,'bl_parent_id',''),
                       'context':getattr(cls,'bl_context',''), 'layout':instance.layout._node})
    return result


def _local_op(idname, poll, kwargs, context_mode=None):
    cls=_operators[idname]
    cls._poll_message=None
    ready=not hasattr(cls,'poll') or cls.poll(context)
    if poll: return bool(ready)
    if not ready:
        message,args=cls._poll_message or ('context is incorrect',())
        raise RuntimeError(f'bpy.ops.{idname}.poll() failed, {message(*args) if callable(message) else message}')
    op=cls()
    for k,v in kwargs.items():
        if not isinstance(getattr(cls,k,None), _Property): raise TypeError(f'bpy.ops.{idname}: unknown keyword {k!r}')
        setattr(op,k,v)
    if context_mode and context_mode.startswith('INVOKE') and hasattr(op,'invoke'):
        event=_overrides[-1].get('event',SimpleNamespace())
        result=op.invoke(context,event)
    else:
        if not hasattr(op,'execute'): raise RuntimeError(f'bpy.ops.{idname} needs an invoke context')
        result=op.execute(context)
    if op._error_reports:
        raise RuntimeError('\n'.join(f'Error: {message}' for message in op._error_reports))
    return result


def _registered_ui_list(idname, kwargs):
    if idname not in {'uilist.entry_add', 'uilist.entry_move', 'uilist.entry_remove'}:
        return None
    def resolve(path):
        owner = context
        parts = _parse_rna_path(path)
        for attr, key in parts[:-1]:
            owner = getattr(owner, key) if attr else owner[key]
        return owner, parts[-1]
    path = kwargs.get('list_path')
    if not isinstance(path, str) or not path:
        return None
    try:
        owner, (attr, name) = resolve(path)
        if not attr:
            return None
        descriptor = _rna_property(owner._type, name) if isinstance(owner, _Proxy) else getattr(type(owner), name, None)
        if not isinstance(descriptor, _Property) or descriptor.kind != 'Collection':
            return None
        rows = getattr(owner, name)
    except (AttributeError, IndexError, KeyError, ValueError):
        return None
    allowed = {'list_path', 'active_index_path'}
    if idname == 'uilist.entry_move':
        allowed.add('direction')
    extra = kwargs.keys() - allowed
    if extra:
        raise TypeError(f'bpy.ops.{idname}: unknown keyword {min(extra)!r}')
    index_path = kwargs.get('active_index_path')
    if not isinstance(index_path, str) or not index_path:
        return {'CANCELLED'}
    index_owner, (attr, name) = resolve(index_path)
    if not attr:
        return {'CANCELLED'}
    current = getattr(index_owner, name)
    if type(current) is not int:
        raise TypeError('active index path must name an integer RNA property')
    if idname == 'uilist.entry_add':
        target = min(len(rows), current + 1)
        if target < 0:
            return {'CANCELLED'}
        row = rows.item_type()
        row._notify = rows._notify
        list.insert(rows, target, row)
        rows._notify()
    elif not 0 <= current < len(rows):
        return {'CANCELLED'}
    elif idname == 'uilist.entry_remove':
        rows.remove(current)
        target = min(current, len(rows) - 1)
    else:
        direction = kwargs.get('direction', 'UP')
        if direction not in {'UP', 'DOWN'}:
            raise TypeError(f'invalid UI list move direction {direction!r}')
        target = (current + (1 if direction == 'DOWN' else -1)) % len(rows)
        if target != current:
            rows.move(current, target)
    setattr(index_owner, name, target)
    return {'FINISHED'}


class _OperatorCall:
    def __init__(self,idname): self.idname=idname
    def get_rna_type(self):
        cls=_operators.get(self.idname)
        if cls is not None: return _rna_type(cls.__name__)
        if self.idname not in _retired_addon_operators and _rna('operator_available',self.idname):
            group,name=self.idname.split('.',1)
            identifier=f'{group.upper()}_OT_{name}'
            return _stock_rna_type(identifier)
        raise KeyError(f'operator {self.idname!r} has no Python RNA type')
    def poll(self):
        if self.idname in _operators and self.idname not in _native_operator_io:
            return _local_op(self.idname,True,{})
        try: return bool(_rna('operator',self.idname,None,_overrides[-1]))
        except RuntimeError: return False
    def __call__(self,*args,**kwargs):
        if len(args)>2 or (args and not isinstance(args[0],str)) or (len(args)==2 and not isinstance(args[1],bool)):
            raise TypeError('bpy.ops accepts an execution context and an undo flag')
        mode=args[0] if args else None
        if self.idname in _operators and (self.idname not in _native_operator_io or mode and mode.startswith('INVOKE')):
            result=_local_op(self.idname,False,kwargs,mode)
        else:
            result=_registered_ui_list(self.idname,kwargs)
            if result is None:
                result=_rna('operator',self.idname,kwargs,{**_overrides[-1],**({'operator_context':mode} if mode else {})})
        _invalidate()
        status=set(result) if not isinstance(result,dict) else {result['status']}
        if self.idname=='wm.xr_session_toggle' and 'FINISHED' in status and _rna('xr','is_running'):
            try: _xr_start_handlers()
            finally: _rna('xr','begin')
        if self.idname=='object.mode_set' and _subscriptions and 'FINISHED' in status:
            obj=context.active_object
            if obj is not None: _publish_property(obj,'mode')
        return status


class _OpsModule:
    def __init__(self,module): self.module=module
    def __getattr__(self,name):
        if name.startswith('_'): raise AttributeError(name)
        return _OperatorCall(self.module+'.'+name)
    def __dir__(self): return sorted(i.split('.')[1] for i in _operators if i.startswith(self.module+'.'))


class _Ops:
    def __getattr__(self,name):
        if name.startswith('_'): raise AttributeError(name)
        return _OpsModule(name)


ops=_Ops()


def _persistent(func): func._bpy_persistent=True; return func


app=_module('bpy.app',True)
app.version=(5,3,1)
app.version_file=(5,3,1)
app.debug_value=0
app.version_string='5.3.1'
app.version_cycle='release'
app.background=True
app.autoexec_fail=False
app.binary_path=sys.executable
app.tempdir=''
app.debug=False
# Background sessions have no window key configuration to bind add-on shortcuts to.
_background_keyconfigs=SimpleNamespace(active=None,default=None,user=None,addon=None)
app.build_options=SimpleNamespace(
    fluid=True,openvdb=True,freestyle=True,xr_openxr=False,cycles=True,bullet=True,
    alembic=True,usd=True,io_fbx=True,io_gpencil=True,io_ply=True,io_stl=True,
    io_wavefront_obj=True,io_spz=False,haru=False,input_ndof=False,international=True,
    opentimelineio=False,potrace=False,pugixml=True,
)
handlers=_module('bpy.app.handlers')
handlers.persistent=_persistent
for _event in 'load_pre load_post load_post_fail save_pre save_post save_post_fail depsgraph_update_pre depsgraph_update_post frame_change_pre frame_change_post render_pre render_post render_init render_complete render_cancel render_write undo_pre undo_post redo_pre redo_post version_update animation_playback_pre animation_playback_post extension_repos_update_pre extension_repos_update_post xr_session_start_pre'.split():
    _handlers[_event]=[]; setattr(handlers,_event,_handlers[_event])
handlers._extension_repos_update_pre=handlers.extension_repos_update_pre
handlers._extension_repos_update_post=handlers.extension_repos_update_post
handlers._extension_repos_sync=[]
handlers._extension_repos_files_clear=[]


def _timer_register(func, *, first_interval=0, persistent=False):
    if func in _timers: raise ValueError('timer is already registered')
    _timers[func]=time.monotonic()+max(0,first_interval), persistent


def _timer_unregister(func):
    if func not in _timers: raise ValueError('timer is not registered')
    del _timers[func]


def _timers_due():
    now=time.monotonic()
    for fn,(when,persistent) in tuple(_timers.items()):
        if when>now or fn not in _timers: continue
        try: wait=fn()
        except Exception as exc:
            _reports.append(f'Timer {fn!r}: {exc}'); wait=None
        if fn in _timers:
            if wait is None: del _timers[fn]
            else: _timers[fn]=time.monotonic()+max(0,float(wait)),persistent


timers=_module('bpy.app.timers')
timers.register=_timer_register
timers.unregister=_timer_unregister
timers.is_registered=lambda f:f in _timers
translations=_module('bpy.app.translations')
translations.locale='en_US'
translations.locales=('en_US',)
# Blender 5.3's BLT_I18NCONTEXTS_DESC, including case-sensitive catalog keys.
translations.contexts=SimpleNamespace(
    default_real=None, default='*', operator_default='Operator',
    ui_events_keymaps='UI_Events_KeyMaps', plural='Plural', countable='Countable',
    no_translation='Do not translate',
    id_action='Action', id_armature='Armature', id_brush='Brush', id_cachefile='CacheFile',
    id_camera='Camera', id_collection='Collection', id_curves='Curves', id_curve='Curve',
    id_fs_linestyle='FreestyleLineStyle', id_gpencil='GPencil', id_id='ID', id_image='Image',
    id_lattice='Lattice', id_library='Library', id_light='Light', id_lightprobe='LightProbe',
    id_mask='Mask', id_material='Material', id_mesh='Mesh', id_metaball='Metaball',
    id_movieclip='MovieClip', id_nodetree='NodeTree', id_object='Object', id_paintcurve='PaintCurve',
    id_palette='Palette', id_particlesettings='ParticleSettings', id_pointcloud='PointCloud',
    id_scene='Scene', id_screen='Screen', id_sequence='Sequence', id_shapekey='Key',
    id_simulation='Simulation', id_sound='Sound', id_speaker='Speaker', id_text='Text',
    id_texture='Texture', id_vfont='VFont', id_volume='Volume', id_windowmanager='WindowManager',
    id_workspace='WorkSpace', id_world='World', editor_filebrowser='File browser',
    editor_python_console='Python console', editor_preferences='Preferences', editor_view3d='View3D',
    amount='Amount', color='Color', color_management='Color Management', constraint='Constraint',
    modifier='Modifier', navigation='Navigation', render_layer='Render Layer', time='Time', unit='Unit',
)
translations._catalogs={}
translations.register=lambda module,catalog:translations._catalogs.__setitem__(module,catalog)
translations.unregister=lambda module:translations._catalogs.pop(module,None)
def _pgettext(msgid,msgctxt=None):
    key=(msgctxt or '*',msgid)
    for catalog in translations._catalogs.values():
        entry=catalog.get(translations.locale,{}).get(key)
        if entry is not None: return entry
    return msgid

for _name in ('pgettext','pgettext_iface','pgettext_tip','pgettext_rpt','pgettext_data'):
    setattr(translations,_name,_pgettext)
# The extractor marker does not translate the string.
translations.pgettext_n=lambda msgid,msgctxt=None: msgid


utils=_module('bpy.utils')
utils.register_class=register_class
utils.unregister_class=unregister_class


class _CliCommand:
    def __init__(self,identifier,execute):
        self.identifier=identifier
        self.execute=execute


_cli_commands={}


def _register_cli_command(identifier,execute):
    if not isinstance(identifier,str) or not identifier or not callable(execute):
        raise TypeError('expected a command identifier and a callable')
    handle=_CliCommand(identifier,execute)
    _cli_commands.setdefault(identifier,[]).append(handle)
    return handle


def _unregister_cli_command(handle):
    if not isinstance(handle,_CliCommand): raise TypeError('expected a registered command handle')
    handles=_cli_commands.get(handle.identifier)
    if not handles or handle not in handles: raise ValueError('command handle is not registered')
    handles.remove(handle)
    if not handles: del _cli_commands[handle.identifier]


def _run_cli_command(identifier,args):
    handles=_cli_commands.get(identifier,())
    if len(handles)!=1: raise ValueError(f'{identifier!r} must name exactly one registered command')
    status=handles[0].execute(list(args))
    if not isinstance(status,int): raise TypeError('command status must be an integer')
    return status


utils.register_cli_command=_register_cli_command
utils.unregister_cli_command=_unregister_cli_command
utils.run_cli_command=_run_cli_command

def _classes_factory(classes):
    classes=tuple(classes)
    def register():
        for cls in classes: register_class(cls)
    def unregister():
        for cls in reversed(classes): unregister_class(cls)
    return register,unregister

utils.register_classes_factory=_classes_factory
utils.register_submodule_factory=lambda module,names:(lambda:[importlib.import_module(module+'.'+n).register() for n in names],lambda:[importlib.import_module(module+'.'+n).unregister() for n in reversed(names)])
utils.user_resource=lambda kind,path='',create=False:os.path.join('baku-python',kind.lower(),path)
utils.system_resource=lambda kind,path='':os.path.join('/usr/share/blender/5.3',kind.lower(),path)
utils.resource_path=lambda kind:'/usr/share/blender/5.3' if kind=='SYSTEM' else 'baku-python'
utils.script_paths=lambda **kw:[utils.system_resource('SCRIPTS')]
utils.preset_paths=lambda subdir:[utils.user_resource('SCRIPTS',path='presets/'+subdir)]
utils.escape_identifier=lambda value:value.replace('\\','\\\\').replace('"','\\"')
utils.flip_name=lambda name,*,strip_digits=False:_rna('flip_name',name,strip_digits)

def _unescape_identifier(value):
    import re
    return re.sub(r'\\([\\"])',r'\1',value)

utils.unescape_identifier=_unescape_identifier


def _execfile(filepath):
    scope={'__name__':'__main__','__file__':filepath}
    with open(filepath,'rb') as f: exec(compile(f.read(),filepath,'exec'),scope)
    return scope


utils.execfile=_execfile


class _AddonSet(dict):
    def __iter__(self): return iter(self.values())


class _AssetLibraryPreference(SimpleNamespace):
    def is_available(self):
        return self.enabled and (bool(self.remote_url) if self.use_remote_url else os.path.isdir(self.path))


class _ExtensionRepoPreference(SimpleNamespace):
    # Credentials remain in the native extension transport.
    use_access_token=False

    @property
    def use_access_token_for_asset_libraries(self):
        return self._auth_overrides.get(self.module, self.asset_library_auth)

    @use_access_token_for_asset_libraries.setter
    def use_access_token_for_asset_libraries(self,value):
        self._auth_overrides[self.module]=bool(value)


class _ExtensionPreferences:
    def __init__(self):
        self._auth_overrides={}

    @property
    def repos(self):
        return tuple(_ExtensionRepoPreference(_auth_overrides=self._auth_overrides,**row)
                     for row in _rna('extension_preferences')['repos'])

    @property
    def active_repo(self):
        return _rna('extension_preferences')['active_repo']


class _Filepaths:
    @property
    def asset_libraries(self):
        return tuple(_AssetLibraryPreference(**row) for row in _rna('asset_library_preferences'))

    def __getattr__(self,key):
        if key in ('text_editor','text_editor_args'): return _rpc('text_editor_preference',key)
        raise AttributeError(key)
    def __setattr__(self,key,value):
        if key not in ('text_editor','text_editor_args'): raise AttributeError(key)
        _rpc('text_editor_preference',key,value)


class _ExperimentalPreferences:
    @property
    def use_cycles_debug(self): return _rna('cycles_debug_preference')
    @property
    def use_remote_asset_libraries(self): return _rna('remote_asset_libraries_preference')


_preferences=SimpleNamespace(addons=_AddonSet(),view=SimpleNamespace(show_developer_ui=False,show_statusbar_stats=False,language='en_US'),filepaths=_Filepaths(),system=SimpleNamespace(ui_scale=1.0),extensions=_ExtensionPreferences(),experimental=_ExperimentalPreferences())


def _bind(overrides):
    global data,context
    app.build_options.xr_openxr=bool(_rna('xr','supported'))
    _invalidate()
    if 'data' not in globals():
        # Keep the two root objects alive; stored wrappers resolve against the session table.
        data=_proxy(_rna('root',0),False,('data',[]))
        context=_proxy(_rna('root',1),False,('context',[]))
    _overrides[:]=[{k:_unpack(v,('context',[k])) for k,v in (overrides or {}).items()}]


path=_module('bpy.path')
path.extensions_image=frozenset('.png .tga .bmp .jpg .jpeg .sgi .rgb .rgba .tif .tiff .tx .avif .jp2 .j2c .hdr .dds .dpx .cin .exr .psd .pdd .psb .webp'.split())
path.extensions_movie=frozenset('.avi .flc .mov .movie .mp4 .m4v .m2v .m2t .m2ts .mts .ts .mv .avs .wmv .ogv .ogg .r3d .dv .mpeg .mpg .mpg2 .vob .mkv .flv .divx .xvid .mxf .webm .gif'.split())
path.extensions_audio=frozenset('.wav .ogg .oga .mp3 .mp2 .ac3 .aac .flac .wma .eac3 .aif .aiff .m4a .mka .opus'.split())
path.abspath=lambda p,*,start=None,library=None:os.path.abspath(os.path.join(start or os.path.dirname(data.filepath),p[2:])) if p.startswith('//') else os.path.abspath(p)
path.relpath=lambda p,*,start=None:'//'+os.path.relpath(p,start or os.path.dirname(data.filepath) or '.')
path.clean_name=lambda s,replace='_':''.join(c if c.isascii() and (c.isalnum() or c in '-_.') else replace for c in s)
path.ensure_ext=lambda p,e,case_sensitive=False:p if (p.endswith(e) if case_sensitive else p.lower().endswith(e.lower())) else p+e
path.display_name=lambda p,title_case=True,has_ext=True:(lambda s:s.title() if title_case and s.islower() else s)((os.path.splitext(p)[0] if has_ext else p).replace('_',' ').lstrip())
path.display_name_from_filepath=lambda p:path.display_name(os.path.basename(p))
path.basename=lambda p:os.path.basename(p[2:] if p.startswith('//') else p)
path.native_pathsep=os.path.normpath
path.is_subdir=lambda p,d:os.path.abspath(p)!=os.path.abspath(d) and os.path.commonpath((p,d))==os.path.abspath(d)
