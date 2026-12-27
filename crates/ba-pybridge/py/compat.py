import ast
import importlib.abc
import importlib.util
import math
import os
import sys
from types import ModuleType, SimpleNamespace
import bpy
from mathutils import Vector

_addon_files={}
_enabled={}
_registered_components={}


class _InstalledFinder(importlib.abc.MetaPathFinder):
    def find_spec(self, fullname, path, target=None):
        filename=_addon_files.get(fullname)
        if filename is not None:
            locations=[os.path.dirname(filename)] if os.path.basename(filename)=='__init__.py' else None
            return importlib.util.spec_from_file_location(fullname,filename,submodule_search_locations=locations)
        if fullname=='bl_ext' or fullname.startswith('bl_ext.') and any(name.startswith(fullname+'.') for name in _addon_files):
            spec=importlib.util.spec_from_loader(fullname,loader=None,is_package=True)
            spec.submodule_search_locations=[]
            return spec


sys.meta_path.insert(0,_InstalledFinder())


def _load_menu_helpers(import_paths):
    if hasattr(bpy.types.Menu,'path_menu'):
        return
    # _bpy_types as a whole depends on _bpy's native RNA metaclasses.
    # Use the installed, pure Python Menu methods with the bridge's Menu class.
    for base in import_paths:
        path=os.path.join(base,'_bpy_types.py')
        if not os.path.isfile(path):
            continue
        with open(path,encoding='utf-8') as source:
            tree=ast.parse(source.read(),path)
        for node in tree.body:
            if isinstance(node,ast.ClassDef) and node.name=='Menu':
                helpers=[item for item in node.body if isinstance(item,ast.FunctionDef)]
                module=ast.Module(body=[ast.ClassDef(name='Menu',bases=[],keywords=[],body=helpers,decorator_list=[])],type_ignores=[])
                scope={}
                exec(compile(ast.fix_missing_locations(module),path,'exec'),scope)
                for item in helpers:
                    setattr(bpy.types.Menu,item.name,vars(scope['Menu'])[item.name])
                return


def configure(addons,import_paths=()):
    if addons is not None:
        _addon_files.clear(); _addon_files.update(addons)
        importlib.invalidate_caches()
    # Use the installed pure-Python helpers; Blender's compiled modules are
    # never loaded into the external interpreter.
    _load_menu_helpers(import_paths)
    if 'PropertyPanel' not in vars(sys.modules['rna_prop_ui']):
        for base in import_paths:
            path=os.path.join(base,'rna_prop_ui.py')
            if os.path.isfile(path):
                spec=importlib.util.spec_from_file_location('rna_prop_ui',path)
                helper=importlib.util.module_from_spec(spec)
                spec.loader.exec_module(helper)
                sys.modules['rna_prop_ui']=helper
                break
    for base in import_paths:
        root=os.path.join(base,'bpy_extras')
        if not os.path.isdir(root) or root in bpy_extras.__path__: continue
        bpy_extras.__path__.append(root)
        for name in ('io_utils','anim_utils','object_utils'):
            path=os.path.join(root,name+'.py')
            if not os.path.isfile(path): continue
            fullname='bpy_extras.'+name
            spec=importlib.util.spec_from_file_location(fullname,path)
            spec.loader.exec_module(sys.modules[fullname])
        break


def addon_id(name):
    if name in _addon_files or name in _enabled: return name
    candidates=[candidate for candidate in _addon_files if candidate.rsplit('.',1)[-1]==name]
    if len(candidates)==1: return candidates[0]
    raise ModuleNotFoundError(name)


def _components(mod):
    if mod.__name__=='viewport_vr_preview' and not bpy.app.build_options.xr_openxr:
        # Blender's modules can edit saved landmarks and mirror settings without
        # a headset. Keep its no-OpenXR info panel and the real runtime flag.
        return (mod,mod.action_map,mod.gui,mod.operators,mod.properties,mod.preferences)
    return (mod,)


def enable(name, *, default_set=False, persistent=False, handle_error=None):
    try:
        name=addon_id(name)
        if name in _enabled: return _enabled[name]
        owner,bpy._draw_owner=bpy._draw_owner,name
        class_owner=bpy._class_owner
        bpy._class_owner=name if name.startswith('bl_ext.') else ''
        registered=[]
        try:
            mod=importlib.import_module(name)
            bpy._preferences.addons[name]=SimpleNamespace(module=name,preferences=None,show_expanded=False)
            for component in _components(mod):
                component.register()
                registered.append(component)
        except BaseException as error:
            for component in reversed(registered):
                try: component.unregister()
                except BaseException as cleanup: error.add_note(f'{component.__name__}: {cleanup!r}')
            bpy._drop_draw_handlers(name)
            bpy._preferences.addons.pop(name,None)
            raise
        finally:
            bpy._draw_owner=owner
            bpy._class_owner=class_owner
        mod.__addon_enabled__=True; mod.__addon_persistent__=persistent
        _enabled[name]=mod
        _registered_components[name]=registered
        return mod
    except Exception as error:
        if handle_error is None: raise
        handle_error(error)
        return None


def disable(name, *, default_set=False, handle_error=None):
    try:
        name=addon_id(name)
        if name not in _enabled: return False
        mod=_enabled[name]
        try:
            for component in reversed(_registered_components[name]): component.unregister()
        finally: bpy._drop_draw_handlers(name)
        del _registered_components[name]
        del _enabled[name]
        mod.__addon_enabled__=False
        bpy._preferences.addons.pop(name,None)
        return True
    except Exception as error:
        if handle_error is None: raise
        handle_error(error)
        return False


def reload_addons():
    order=list(_enabled)
    for idname in reversed(order): disable(idname)
    for idname in order:
        if idname in sys.modules: importlib.reload(sys.modules[idname])
        enable(idname)


def module(name,package=False): return bpy._module(name,package)


class _CyclesBackend(ModuleType):
    """Initializes the add-on against the same native worker that renders scenes."""
    _features=None

    def init(self, _addon_path, _user_path, _background):
        self._features=tuple(bpy._rna('cycles_addon_features'))

    def exit(self):
        self._features=None

    @property
    def with_osl(self):
        return self._features[0] if self._features is not None else False

    @property
    def with_openimagedenoise(self):
        return self._features[1] if self._features is not None else False


sys.modules['_cycles']=_CyclesBackend('_cycles')


def _bl_owner_id_set(value):
    if value is not None and not isinstance(value,str):
        raise ValueError('owner ID must be a string or None')
    bpy._class_owner=value


_bpy=module('_bpy')
_bpy._bl_owner_id_get=lambda:bpy._class_owner
_bpy._bl_owner_id_set=_bl_owner_id_set


addon_utils=module('addon_utils')
addon_utils.enable=enable
addon_utils.disable=disable
addon_utils.check=lambda name:(name in _enabled,name in _enabled)
addon_utils.modules=lambda module_cache=None,refresh=True:[sys.modules.get(name,SimpleNamespace(__name__=name,__file__=filename,bl_info={})) for name,filename in _addon_files.items()]
def _refresh_addons():
    configure(bpy._rna('refresh_addon_inventory'))


def _extension_repos_pre(*_args):
    importlib.invalidate_caches()


def _extension_repos_post(*_args):
    _refresh_addons()
    for name in tuple(_enabled):
        if addon_utils.check_extension(name) and name not in _addon_files:
            disable(name)


def _extensions_refresh(ensure_wheels=True, addon_modules_pending=None, handle_error=None):
    try:
        _refresh_addons()
    except Exception as error:
        if handle_error is None: raise
        handle_error(error)


addon_utils.modules_refresh=_refresh_addons
addon_utils._is_first_reset=importlib.invalidate_caches
addon_utils.extensions_refresh=_extensions_refresh
addon_utils._initialize_extension_repos_pre=_extension_repos_pre
addon_utils._initialize_extension_repos_post=_extension_repos_post
bpy.app.handlers._extension_repos_update_pre.append(_extension_repos_pre)
bpy.app.handlers._extension_repos_update_post.append(_extension_repos_post)
addon_utils.module_bl_info=lambda mod:getattr(mod,'bl_info',{})
addon_utils.paths=lambda:list(dict.fromkeys(os.path.dirname(os.path.dirname(p)) for p in _addon_files.values()))
addon_utils.reset_all=lambda **kw:reload_addons()
addon_utils.check_extension=lambda name:name.startswith('bl_ext.')

bpy.utils.load_scripts=lambda reload_scripts=False,**kw:reload_addons() if reload_scripts else importlib.invalidate_caches()
bpy.utils.script_path_user=lambda:bpy.utils.user_resource('SCRIPTS')
bpy.app.driver_namespace={}

idprop=module('idprop',True)
idprop_types=module('idprop.types')
idprop_types.IDPropertyArray=bpy.bpy_prop_array if hasattr(bpy,'bpy_prop_array') else __import__('array').array
idprop_types.IDPropertyGroup=dict

bpy_extras=module('bpy_extras',True)
io_utils=module('bpy_extras.io_utils')


class ExportHelper:
    filename_ext=''
    check_extension=True
    def check(self,context):
        orig=self.filepath
        if self.check_extension and self.filename_ext: self.filepath=bpy.path.ensure_ext(orig,self.filename_ext)
        return self.filepath!=orig
    def invoke(self,context,event):
        if self.filepath: self.check(context); return self.execute(context)
        return {'INTERFACE'}


class ImportHelper:
    def check(self,context): return False
    def invoke(self,context,event):
        if getattr(self,'filepath',''): return self.execute(context)
        return {'INTERFACE'}


def unpack_list(rows): return [value for row in rows for value in row]


def unpack_face_list(faces):
    out=[]
    for face in faces:
        face=list(face)
        if len(face)==3: face.append(0)
        elif len(face)==4 and face[-1]==0: face=face[2:]+face[:2]
        if len(face)!=4: raise ValueError('expected triangles or quads')
        out.extend(face)
    return out


class _AxisConversion:
    def __init__(self,matrix): self.matrix=matrix
    def to_3x3(self): return self.matrix.copy()
    def to_4x4(self): return self.matrix.to_4x4()


def axis_conversion(from_forward='Y',from_up='Z',to_forward='Y',to_up='Z'):
    from mathutils import Matrix
    def basis(forward,up):
        def vector(axis): return Vector([(1 if not axis.startswith('-') else -1) if axis[-1]==letter else 0 for letter in 'XYZ'])
        f,u=vector(forward),vector(up)
        if abs(f.dot(u))==1: raise ValueError('forward and up axes must differ')
        return Matrix((f.cross(u),f,u)).transposed()
    return _AxisConversion(basis(to_forward,to_up) @ basis(from_forward,from_up).transposed())


io_utils.ExportHelper=ExportHelper
io_utils.ImportHelper=ImportHelper
io_utils.unpack_list=unpack_list
io_utils.unpack_face_list=unpack_face_list
io_utils.axis_conversion=axis_conversion


def poll_file_object_drop(context):
    area=context.area
    return bool(area and (area.type=='VIEW_3D' or
        area.type=='OUTLINER' and area.spaces.active.display_mode=='VIEW_LAYER'))


io_utils.poll_file_object_drop=poll_file_object_drop

object_utils=module('bpy_extras.object_utils')


def object_data_add(context, data, operator=None, *, name=None):
    obj=bpy.data.objects.new(name or data.name,data)
    context.collection.objects.link(obj)
    for old in context.selected_objects: old.select_set(False)
    obj.select_set(True); context.view_layer.objects.active=obj
    if operator is not None:
        for k in ('location','rotation','scale'):
            if hasattr(operator,k): setattr(obj,'rotation_euler' if k=='rotation' else k,getattr(operator,k))
    return obj


object_utils.object_data_add=object_data_add
anim_utils=module('bpy_extras.anim_utils')
anim_utils.action_get_first_suitable_slot=lambda action,target_id_type:next((
    slot for slot in action.slots if slot.target_id_type in ('UNSPECIFIED',target_id_type)),None) if action else None
anim_utils.action_get_channelbag_for_slot=lambda action,slot:next((strip.channelbag(slot) for layer in action.layers for strip in layer.strips if strip.channelbag(slot) is not None),None)
shader=module('bpy_extras.node_shader_utils')


class PrincipledBSDFWrapper:
    _sockets={'base_color':'Base Color','roughness':'Roughness','metallic':'Metallic','alpha':'Alpha','ior':'IOR','emission_color':'Emission Color','emission_strength':'Emission Strength','specular':'Specular IOR Level'}
    def __init__(self,material,is_readonly=True,use_nodes=True):
        self.material=material; self.is_readonly=is_readonly
        if use_nodes and not material.use_nodes and not is_readonly: material.use_nodes=True
    @property
    def node_principled_bsdf(self):
        tree=self.material.node_tree
        if tree is None: return None
        node=next((n for n in tree.nodes if n.type=='BSDF_PRINCIPLED'),None)
        if node is None and not self.is_readonly: node=tree.nodes.new('ShaderNodeBsdfPrincipled')
        return node
    def __getattr__(self,key):
        name=self._sockets.get(key)
        if name is None: raise AttributeError(key)
        return self.node_principled_bsdf.inputs[name].default_value
    def __setattr__(self,key,value):
        if key not in self._sockets: object.__setattr__(self,key,value); return
        if self.is_readonly: raise AttributeError('material wrapper is read-only')
        self.node_principled_bsdf.inputs[self._sockets[key]].default_value=value


shader.PrincipledBSDFWrapper=PrincipledBSDFWrapper

rna_ui=module('rna_prop_ui')
rna_ui.rna_idprop_quote_path=lambda key:'["'+key.replace('\\','\\\\').replace('"','\\"')+'"]'
rna_ui.rna_idprop_value_to_python=lambda value:value.to_dict() if hasattr(value,'to_dict') else value.to_list() if hasattr(value,'to_list') else value
rna_ui.rna_idprop_ui_prop_update=lambda item,key: item.id_properties_ui(key).update()


def idprop_create(item,key,*,default,description=None,**metadata):
    item[key]=default
    if description is not None: metadata['description']=description
    item.id_properties_ui(key).update(**{k:v for k,v in metadata.items() if v is not None})


rna_ui.rna_idprop_ui_create=idprop_create
bl_math=module('bl_math')
bl_math.clamp=lambda v,min=0,max=1: v if min<=v<=max else min if v<min else max
bl_math.lerp=lambda a,b,t:a+(b-a)*t
bl_math.smoothstep=lambda a,b,v:(lambda t:t*t*(3-2*t))(bl_math.clamp((v-a)/(b-a)))


import _ba_gpu
_ba_gpu.install(module)
