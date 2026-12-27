import array
import sys
from types import ModuleType
from mathutils import Matrix, Vector


def _unpack(data, kind):
    value=array.array(kind); value.frombytes(data)
    if sys.byteorder!='little': value.byteswap()
    return value


def _pack(values,kind):
    buf=array.array(kind,values)
    if sys.byteorder!='little': buf.byteswap()
    return buf.tobytes()


class _Element:
    def __init__(self,owner,index): self._owner=owner; self.index=index
    def __hash__(self): return hash((self._owner,self._domain,self.index))
    def __eq__(self,other): return type(self) is type(other) and self._owner is other._owner and self.index==other.index
    @property
    def is_valid(self): return self._owner.is_valid and self.index<len(self._owner._sequences[self._domain])


class BMVert(_Element):
    _domain=0
    @property
    def co(self):
        values=self._owner._positions()
        v=Vector(values[self.index*3:self.index*3+3]); v._write=lambda value:setattr(self,'co',value); return v
    @co.setter
    def co(self,value):
        if len(value)!=3: raise ValueError('expected three coordinates')
        values=self._owner._positions()
        values[self.index*3:self.index*3+3]=array.array('f',value)
        self._owner._changed=True


class BMEdge(_Element):
    _domain=1
    @property
    def verts(self): return tuple(self._owner.verts[i] for i in self._owner._call('verts',1,self.index))
    def other_vert(self,vertex):
        a,b=self.verts
        return b if vertex==a else a if vertex==b else None
    def calc_length(self):
        a,b=self.verts
        return (a.co-b.co).length


class BMLoop:
    def __init__(self, face, offset):
        self.face, self._offset = face, offset

    @property
    def is_valid(self): return self.face.is_valid
    @property
    def vert(self): return BMVert(self.face._owner,self.face._row(False)[self._offset])
    @property
    def edge(self): return BMEdge(self.face._owner,self.face._row(True)[self._offset])
    @property
    def link_loop_next(self): return BMLoop(self.face,(self._offset+1)%len(self.face._row(False)))
    @property
    def link_loop_prev(self): return BMLoop(self.face,(self._offset-1)%len(self.face._row(False)))


class BMFace(_Element):
    _domain=2
    def _row(self,edges): return self._owner._face_row(self.index,edges)
    @property
    def verts(self): return tuple(BMVert(self._owner,i) for i in self._row(False))
    @property
    def edges(self): return tuple(BMEdge(self._owner,i) for i in self._row(True))
    @property
    def loops(self): return tuple(BMLoop(self,i) for i in range(len(self._row(False))))
    @property
    def normal(self):
        from mathutils.geometry import normal
        return normal(v.co for v in self.verts)
    def calc_center_median(self):
        vertices=self.verts
        return sum((v.co for v in vertices),Vector())/len(vertices)


class _Sequence:
    def __init__(self,owner,kind): self._owner=owner; self._kind=kind
    def __len__(self): return self._owner._lengths()[self._kind._domain]
    def __getitem__(self,index):
        if isinstance(index,slice): return [self._kind(self._owner,i) for i in range(*index.indices(len(self)))]
        if index<0: index+=len(self)
        if not 0<=index<len(self): raise IndexError(index)
        return self._kind(self._owner,index)
    def __iter__(self): return (self._kind(self._owner,i) for i in range(len(self)))
    def ensure_lookup_table(self): self._owner._lengths()
    def index_update(self): self._owner._lengths()
    def new(self, values, example=None):
        if example is not None: raise NotImplementedError('copying BMesh element custom data from an example')
        domain=self._kind._domain
        self._owner._commit()
        if domain==0:
            data=list(values)
        else:
            data=[]
            for vert in values:
                if not isinstance(vert,BMVert) or vert._owner is not self._owner or not vert.is_valid:
                    raise ValueError('expected a live vertex belonging to this BMesh')
                data.append(vert.index)
        index=self._owner._call(('vert_new','edge_new','face_new')[domain],data)
        self._owner._topology_changed()
        return self._kind(self._owner,index)


class BMesh:
    def __init__(self):
        self._id=_rpc('bmesh','new')
        self._pos=None; self._counts=None; self._changed=False
        self._face_pages=[(0,()), (0,())]
        self._sequences=tuple(_Sequence(self, t) for t in (BMVert,BMEdge,BMFace))
        self.verts,self.edges,self.faces=self._sequences
    @property
    def is_valid(self): return self._id is not None
    def _call(self,method,*args):
        if not self.is_valid: raise ReferenceError('BMesh has been removed')
        return _rpc('bmesh',method,self._id,*args)
    def _lengths(self):
        if self._counts is None: self._counts=self._call('lengths')
        return self._counts
    def _positions(self):
        if self._pos is None: self._pos=_unpack(self._call('positions'),'f')
        return self._pos
    def _commit(self):
        if self._changed:
            self._call('positions_set',_pack(self._pos,'f'))
            self._changed=False
    def _face_row(self,index,edges):
        if not self.is_valid: raise ReferenceError('BMesh has been removed')
        start,page=self._face_pages[edges]
        if not start<=index<start+len(page):
            data=_unpack(self._call('face_page',index,edges),'I')
            result=[]
            cursor=0
            while cursor<len(data):
                end=cursor+1+data[cursor]
                result.append(data[cursor+1:end])
                cursor=end
            start,page=index,result
            self._face_pages[edges]=start,page
        row=page[index-start]
        if edges and 0xffffffff in row: raise ValueError('BMesh face has no boundary edge')
        return row
    def _topology_changed(self):
        self._counts=self._pos=None
        self._face_pages=[(0,()), (0,())]
    def from_mesh(self,mesh,**kwargs):
        if any(kwargs.values()): raise NotImplementedError('BMesh.from_mesh shape-key and normal-layer options')
        self._commit(); self._call('from_mesh',mesh._id); self._topology_changed()
    def to_mesh(self,mesh):
        self._commit(); self._call('to_mesh',mesh._id)
        import bpy
        bpy._invalidate()
    def free(self): self._call('free'); self._id=None
    def transform(self,matrix,filter=None):
        if filter: raise NotImplementedError('BMesh.transform filter')
        positions=self._positions()
        for i in range(0,len(positions),3): positions[i:i+3]=array.array('f',matrix @ Vector(positions[i:i+3]))
        self._changed=True


def new(*,use_operators=True): return BMesh()


class _Ops(ModuleType):
    def __getattr__(self, name):
        if name.startswith('_'): raise AttributeError(name)
        def operation(mesh, **options):
            mesh._commit()
            domains=[None,None,None]
            for key in ('verts','edges','faces','geom'):
                if key not in options: continue
                elements=options.pop(key)
                if key=='geom': domains=[[],[],[]]
                else: domains[('verts','edges','faces').index(key)]=[]
                for el in elements:
                    if not isinstance(el,_Element) or el._owner is not mesh: raise ValueError('expected a BMesh element belonging to the mesh')
                    if domains[el._domain] is None: domains[el._domain]=[]
                    domains[el._domain].append(el.index)
            import bpy
            output=mesh._call('operate',name,bpy._encode(options),*(_pack(d,'i') if d is not None else None for d in domains))
            mesh._topology_changed()
            return {key:[cls(mesh,index) for cls,data in zip((BMVert,BMEdge,BMFace),columns) for index in _unpack(data,'i')]
                    for key,*columns in output}
        return operation


ops=_Ops(__name__+'.ops'); sys.modules[ops.__name__]=ops
types=ModuleType(__name__+'.types'); sys.modules[types.__name__]=types
for cls in (BMesh,BMVert,BMEdge,BMFace): setattr(types,cls.__name__,cls)
