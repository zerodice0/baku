"""Python-side objects for the host's validated wgpu drawing protocol."""
import array
import contextlib
import math

from mathutils import Matrix, Vector

_ACTIVE = None
_TARGETS = []


def _enum(value, choices):
    if value not in choices:
        raise ValueError(f'expected one of {choices}, got {value!r}')
    return value


def _number(value):
    value = float(value)
    if not math.isfinite(value):
        raise ValueError('nonfinite GPU value')
    return value


def _components(values, count):
    out = tuple(map(_number, values))
    if len(out) != count:
        raise ValueError(f'expected {count} components')
    return out


def _flatten(initial):
    for value in initial:
        if isinstance(value, (tuple,list,Vector,array.array)):
            yield from _flatten(value)
        else:
            yield value


class Buffer:
    _types = {'FLOAT': 'f', 'INT': 'i', 'UINT': 'I', 'UBYTE': 'B', 'BYTE': 'b', 'SHORT': 'h', 'USHORT': 'H'}

    def __init__(self, format, dimensions, data=None):
        if format not in self._types:
            raise ValueError(f'unknown buffer format {format!r}')
        self.format = format
        self._dimensions = ()
        shape = self._shape(dimensions)
        count = math.prod(shape)
        self._data = array.array(self._types[format], _flatten(data) if data is not None else ())
        if data is None:
            self._data = array.array(self._types[format], (0,)) * count
        if len(self._data) != count:
            raise ValueError('GPU buffer data size does not match dimensions')
        self._dimensions = shape

    @staticmethod
    def _shape(dimensions):
        shape = (dimensions,) if isinstance(dimensions,int) else tuple(dimensions)
        if not shape or any(not isinstance(n,int) or n<0 for n in shape):
            raise ValueError('invalid GPU buffer dimensions')
        return shape

    @property
    def dimensions(self):
        return list(self._dimensions)

    @dimensions.setter
    def dimensions(self, dimensions):
        shape = self._shape(dimensions)
        if math.prod(shape) != len(self._data):
            raise ValueError('cannot resize a GPU buffer with dimensions')
        self._dimensions = shape

    def __len__(self):
        return self._dimensions[0]

    def __getitem__(self, index):
        if len(self._dimensions) == 1:
            return self._data[index]
        return self.to_list()[index]

    def __setitem__(self, index, value):
        if len(self._dimensions) == 1:
            self._data[index] = value
        else:
            if not isinstance(index,int):
                raise TypeError('expected a buffer index')
            start = range(len(self))[index] * math.prod(self._dimensions[1:])
            values = array.array(self._data.typecode, _flatten(value))
            if len(values) != math.prod(self._dimensions[1:]):
                raise ValueError('incorrect buffer dimensions')
            self._data[start:start+len(values)] = values

    def to_list(self):
        def rows(shape, start):
            if len(shape)==1:
                return self._data[start:start+shape[0]].tolist()
            step = math.prod(shape[1:])
            return [rows(shape[1:],start+i*step) for i in range(shape[0])]
        return rows(self._dimensions,0)


class GPUTexture:
    def __init__(self, size, *, layers=0, is_cubemap=False, format='RGBA8', data=None):
        if layers or is_cubemap or format!='RGBA8':
            raise NotImplementedError('only 2D RGBA8 Python GPU textures are supported')
        self.width,self.height = map(int,size)
        if self.width <= 0 or self.height <= 0:
            raise ValueError('invalid texture size')
        n = 4*self.width*self.height
        if data is not None and (not isinstance(data,Buffer) or len(data._data)!=n):
            raise ValueError('texture data does not match its dimensions')
        self.format=format
        self._rgba=(bytes(n) if data is None else data._data.tobytes() if data.format=='UBYTE'
                    else bytes(round(min(max(_number(x),0.),1.)*255) for x in data._data))

    def read(self):
        return Buffer('UBYTE',(self.height,self.width,4),self._rgba)

    def clear(self, *, format, value):
        if format == 'UBYTE':
            pixel = bytes(value)
        elif format == 'FLOAT':
            pixel = bytes(round(min(max(x,0.),1.)*255) for x in _components(value,4))
        else:
            raise ValueError('expected a normalized RGBA texture clear value')
        if len(pixel)!=4:
            raise ValueError('expected four color components')
        self._rgba=pixel*(self.width*self.height)

    def _descriptor(self):
        return {'width':self.width,'height':self.height,'rgba':list(self._rgba)}


class GPUVertFormat:
    def __init__(self): self.attrs={}
    def attr_add(self, *, id, comp_type, len, fetch_mode):
        if id in self.attrs or not 1<=len<=4:
            raise ValueError('invalid GPU vertex attribute')
        _enum(comp_type,('F32','I32','U32','I16','U16','I8','U8'))
        _enum(fetch_mode,('FLOAT','INT','INT_TO_FLOAT_UNIT','INT_TO_FLOAT'))
        self.attrs[id]=(len, comp_type, fetch_mode)
        return id


class GPUVertBuf:
    def __init__(self, format, len):
        if not isinstance(format,GPUVertFormat) or len<0:
            raise ValueError('invalid GPU vertex buffer')
        self.size,self.format,self.columns = len,format,{}

    def attr_fill(self, id, data):
        width,comp_type,fetch_mode = self.format.attrs[id]
        scale = (2**(int(comp_type[1:])-(comp_type[0]=='I'))-1) if fetch_mode=='INT_TO_FLOAT_UNIT' else 1
        rows=[(_number(row)/scale,) if width==1 and isinstance(row,(int,float))
              else tuple(x/scale for x in _components(row,width)) for row in data]
        if len(rows)!=self.size:
            raise ValueError('vertex data count does not match its buffer')
        self.columns[id]=rows


class GPUIndexBuf:
    def __init__(self, *, type, seq):
        self.type = _enum(type,('POINTS','LINES','LINE_STRIP','LINE_LOOP','TRIS','TRI_STRIP','TRI_FAN'))
        self.indices=tuple(_flatten(seq))
        if any(not isinstance(i,int) or i<0 for i in self.indices):
            raise ValueError('invalid GPU vertex index')


class GPUShader:
    def __init__(self, *sources, **kwargs):
        raise NotImplementedError('custom GLSL shaders have no Python wgpu translation')

    @classmethod
    def _builtin(cls, name, config='DEFAULT'):
        _enum(config,('DEFAULT',))
        _enum(name,('UNIFORM_COLOR','FLAT_COLOR','SMOOTH_COLOR','POLYLINE_UNIFORM_COLOR',
                    'POLYLINE_FLAT_COLOR','POLYLINE_SMOOTH_COLOR','IMAGE','IMAGE_COLOR',
                    'POINT_UNIFORM_COLOR','POINT_FLAT_COLOR','POINT_SMOOTH_COLOR'))
        obj=object.__new__(cls)
        obj.name,obj.uniforms=name,{}
        return obj

    def bind(self):
        _target().shader=self

    def uniform_float(self,name,value):
        self.uniforms[name]=tuple(map(_number,value)) if not isinstance(value,(float,int)) else _number(value)

    def uniform_int(self,name,value):
        self.uniforms[name]=tuple(map(int,value)) if not isinstance(value,(float,int)) else int(value)

    uniform_bool=uniform_int

    def uniform_sampler(self,name,texture):
        if not isinstance(texture,GPUTexture): raise TypeError('expected a GPU texture')
        self.uniforms[name]=texture


def _expand(vertices, primitive, size, width, point):
    def corner(vertex, x, y):
        p,c,uv=vertex
        return ((p[0]+x*p[3],p[1]+y*p[3],p[2],p[3]),c,uv)
    def quad(a,b,c,d):
        return (a,b,c,a,c,d)
    if primitive=='TRIS':
        if len(vertices)%3: raise ValueError('incomplete triangle batch')
        return vertices
    if primitive=='TRI_FAN':
        return [v for i in range(1,len(vertices)-1) for v in (vertices[0],vertices[i],vertices[i+1])]
    if primitive=='TRI_STRIP':
        return [v for i in range(len(vertices)-2) for v in (vertices[i+i%2],vertices[i+1-i%2],vertices[i+2])]
    if primitive=='POINTS':
        x,y=point/size[0],point/size[1]
        return [v for vertex in vertices for v in quad(corner(vertex,-x,-y),corner(vertex,x,-y),corner(vertex,x,y),corner(vertex,-x,y))]
    if primitive=='LINES' and len(vertices)%2: raise ValueError('incomplete line batch')
    lines=(zip(vertices[::2],vertices[1::2]) if primitive=='LINES' else
           zip(vertices,vertices[1:]+(vertices[:1] if primitive=='LINE_LOOP' else [])))
    output=[]
    for a,b in lines:
        p,q=a[0],b[0]
        if p[3]<=0 and q[3]<=0: continue
        if p[3]<=1e-7 or q[3]<=1e-7:
            first,second=(a,b) if p[3]<q[3] else (b,a)
            t=(1e-7-first[0][3])/(second[0][3]-first[0][3])
            clipped=tuple(tuple(x+t*(y-x) for x,y in zip(u,v)) for u,v in zip(first,second))
            if p[3]<q[3]: a,p=clipped,clipped[0]
            else: b,q=clipped,clipped[0]
        dx,dy=(q[0]/q[3]-p[0]/p[3])*size[0],(q[1]/q[3]-p[1]/p[3])*size[1]
        length=math.hypot(dx,dy)
        if length:
            x,y=-dy/length*width/size[0],dx/length*width/size[1]
            output.extend(quad(corner(a,-x,-y),corner(b,-x,-y),corner(b,x,y),corner(a,x,y)))
    return output


class GPUBatch:
    def __init__(self,type,buf=None,elem=None):
        self.type=_enum(type,('POINTS','LINES','LINE_STRIP','LINE_LOOP','TRIS','TRI_STRIP','TRI_FAN'))
        if buf is not None and not isinstance(buf,GPUVertBuf): raise TypeError('expected GPUVertBuf')
        if elem is not None and (not isinstance(elem,GPUIndexBuf) or elem.type!=type): raise TypeError('incompatible GPUIndexBuf')
        self.buffers=[buf] if buf is not None else []
        self.elem=elem

    def vertbuf_add(self,buf):
        if not isinstance(buf,GPUVertBuf) or self.buffers and self.buffers[0].size!=buf.size:
            raise ValueError('incompatible vertex buffer')
        self.buffers.append(buf)

    def draw(self,program=None):
        target=_target()
        program=target.shader if program is None else program
        if not isinstance(program,GPUShader): raise ValueError('GPU batch requires a bound shader')
        columns={key:values for buf in self.buffers for key,values in buf.columns.items()}
        positions=columns.get('pos')
        if positions is None: raise ValueError('missing GPU vertex position')
        if not positions: return
        vertices=[]
        name=program.name
        uniforms=program.uniforms
        colors=columns.get('color')
        if ('FLAT_COLOR' in name or 'SMOOTH_COLOR' in name) and colors is None:
            raise ValueError('missing GPU vertex colors')
        uvs=columns.get('texCoord')
        texture=uniforms.get('image') if name in {'IMAGE','IMAGE_COLOR'} else None
        if name in {'IMAGE','IMAGE_COLOR'} and (uvs is None or texture is None):
            raise ValueError('image shader requires a texture and texture coordinates')
        color=_components(uniforms.get('color',(1.,1.,1.,1.)),4)
        mvp=target.projection[-1] @ target.model[-1]
        indices=self.elem.indices if self.elem else range(len(positions))
        for i in indices:
            if i>=len(positions): raise ValueError('GPU index is outside its vertex buffer')
            p=positions[i]
            if len(p)==2: p=(*p,0.,1.)
            elif len(p)==3: p=(*p,1.)
            elif len(p)!=4: raise ValueError('GPU needs a two-, three-, or four-component position')
            vertices.append((tuple(mvp @ Vector(p)), _components(colors[i],4) if colors is not None else color,
                             _components(uvs[i],2) if uvs is not None else (0.,0.)))
        viewport=target.state['viewport']
        vertices=_expand(vertices,self.type,viewport[2:],max(_number(uniforms.get('lineWidth',target.state['line_width'])),0.),target.state['point_size'])
        if vertices:
            target.pixels=None
            target.batches.append({'vertices':vertices,'blend':target.state['blend'],'depth':target.state['depth_test'],
                                   'depth_mask':target.state['depth_mask'],'cull':target.state['face_culling'],
                                   'flat':'FLAT_COLOR' in name,'texture':texture._descriptor() if texture else None,
                                   'viewport':viewport,'scissor':target.state['scissor'] if target.state['scissor_test'] else None})


def batch_for_shader(shader,type,content,*,indices=None):
    size=len(next(iter(content.values()),()))
    format=GPUVertFormat()
    for key,rows in content.items():
        if len(rows)!=size: raise ValueError('inconsistent attribute length')
        if len(rows): format.attr_add(id=key,comp_type='F32',len=len(rows[0]) if not isinstance(rows[0],(float,int)) else 1,fetch_mode='FLOAT')
    buf=GPUVertBuf(format,size)
    for key,rows in content.items():
        if len(rows): buf.attr_fill(key,rows)
    if not size:
        buf.columns['pos']=[]
    return GPUBatch(type,buf,GPUIndexBuf(type=type,seq=indices) if indices is not None else None)


class _Target:
    def __init__(self,width,height,model=None,projection=None):
        self.size=(width,height)
        self.model=[Matrix.Identity(4) if model is None else model]
        self.projection=[Matrix.Identity(4) if projection is None else projection]
        self.state={'blend':'NONE','depth_test':'NONE','depth_mask':False,'face_culling':'NONE',
                    'line_width':1.,'point_size':1.,'viewport':(0,0,width,height),
                    'scissor':(0,0,width,height),'scissor_test':False}
        self.shader=None
        self.batches=[]
        self.text=[]
        self.clear=(0.,0.,0.,0.)
        self.depth=1.
        self.pixels=None

    def descriptor(self):
        return {'size':self.size,'clear':self.clear,'depth':self.depth,'batches':self.batches,'text':self.text}

    def render(self):
        if self.text: raise NotImplementedError('text is available in Studio draws, not offscreen targets')
        if self.pixels is None: self.pixels=_rpc('gpu_offscreen',self.descriptor())
        return self.pixels


def _target():
    if _TARGETS: return _TARGETS[-1]
    if _ACTIVE is not None: return _ACTIVE
    raise RuntimeError('Python GPU drawing needs a bound offscreen or a Studio draw callback')


class GPUFrameBuffer:
    def __init__(self,target): self._target=target

    def clear(self, *, color=None, depth=None, stencil=None):
        target=self._target
        if stencil is not None or depth is not None and target.batches and color is None:
            raise NotImplementedError('stencil and mid-frame depth-only clears are not supported')
        if color is not None:
            target.clear=_components(color,4)
            target.batches.clear()
        if depth is not None: target.depth=_number(depth)
        target.pixels=None

    def read_color(self,x,y,xsize,ysize,channels,slot,format,*,data=None):
        target=self._target
        width,height=target.size
        if min(x,y,xsize,ysize)<0 or x+xsize>width or y+ysize>height or not 1<=channels<=4 or slot!=0:
            raise ValueError('invalid framebuffer read range')
        _enum(format,('UBYTE','FLOAT'))
        pixels=target.render()
        if channels==4 and x==0 and xsize==width:
            raw=pixels[y*width*4:(y+ysize)*width*4]
        else:
            raw=(pixels[(row*width+col)*4+c] for row in range(y,y+ysize) for col in range(x,x+xsize) for c in range(channels))
        if format=='FLOAT':raw=(v/255 for v in raw)
        output=Buffer(format,(ysize,xsize,channels),raw)
        if data is not None:
            if not isinstance(data,Buffer) or data.format!=format or len(data._data)!=len(output._data):
                raise ValueError('incompatible GPU readback buffer')
            data._data[:]=output._data
            return data
        return output


class _Bind:
    def __init__(self,owner): self.owner=owner
    def __enter__(self): return None
    def __exit__(self,*exc): self.owner.unbind()


class GPUOffScreen:
    def __init__(self,width,height,*,format='RGBA8'):
        if format!='RGBA8': raise NotImplementedError('only RGBA8 offscreen targets are supported')
        if width<=0 or height<=0: raise ValueError('invalid offscreen dimensions')
        self.width,self.height=int(width),int(height)
        self._target=_Target(self.width,self.height)

    def bind(self,*,save=True):
        if self._target is None: raise ReferenceError('freed GPUOffScreen')
        _TARGETS.append(self._target)
        return _Bind(self)

    def unbind(self,*,restore=True):
        if not _TARGETS or _TARGETS[-1] is not self._target:
            raise RuntimeError('offscreen is not bound')
        _TARGETS.pop()

    def free(self):
        if self._target in _TARGETS: raise RuntimeError('cannot free a bound offscreen')
        self._target=None

    @property
    def texture_color(self):
        if self._target is None: raise ReferenceError('freed GPUOffScreen')
        result=GPUTexture.__new__(GPUTexture)
        result.width,result.height,result.format=self.width,self.height,'RGBA8'
        result._rgba=self._target.render()
        return result


def _set_state(name,*values):
    target=_target()
    if name in {'viewport','scissor'}:
        if len(values)!=4 or not all(isinstance(v,int) and v>=0 for v in values):
            raise ValueError('invalid viewport or scissor rectangle')
        value=values
    else:
        value,=values
        choices={'blend':('NONE','ALPHA','ALPHA_PREMULT','ADDITIVE','ADDITIVE_PREMULT','MULTIPLY','SUBTRACT'),
                 'depth_test':('NONE','ALWAYS','LESS','LESS_EQUAL','EQUAL','GREATER','GREATER_EQUAL'),
                 'face_culling':('NONE','FRONT','BACK')}
        if name in choices: value=_enum(value,choices[name])
        elif name in {'line_width','point_size'}: value=max(_number(value),0.)
        else: value=bool(value)
    target.state[name]=value


def _stack(projection):
    target=_target()
    return target.projection if projection else target.model


def _pop(projection):
    stack=_stack(projection)
    if len(stack)==1: raise RuntimeError('cannot pop the last GPU matrix')
    stack.pop()


@contextlib.contextmanager
def _push_pop(projection):
    stack=_stack(projection)
    saved=stack.copy()
    stack.append(stack[-1].copy())
    try: yield
    finally: stack[:]=saved


def capture(width,height,model,projection,pixel,callback,args):
    global _ACTIVE
    saved=_ACTIVE
    depth=len(_TARGETS)
    transform=Matrix.Identity(4)
    transform[0][0],transform[1][1]=2/width,2/height
    transform[0][3]=transform[1][3]=-1
    target=_Target(width,height,Matrix.Identity(4) if pixel else model,transform if pixel else projection)
    _ACTIVE=target
    try:
        callback(*args)
        return target.descriptor()
    finally:
        _ACTIVE=saved
        del _TARGETS[depth:]


_fonts={}


def _font_setting(font,key,value): _fonts.setdefault(font,{})[key]=value


def _text(font,text):
    target=_target()
    settings=_fonts.get(font,{})
    target.text.append({'text':str(text),'position':settings.get('position',(0,0,0)),
                        'size':settings.get('size',11.),'color':settings.get('color',(1.,1.,1.,1.))})


def install(module):
    module('gpu',True)
    gpu_types=module('gpu.types')
    for cls in (Buffer,GPUTexture,GPUVertFormat,GPUVertBuf,GPUIndexBuf,GPUShader,GPUBatch,GPUFrameBuffer,GPUOffScreen): setattr(gpu_types,cls.__name__,cls)
    module('gpu.shader').from_builtin=GPUShader._builtin
    state=module('gpu.state')
    for key in ('blend','depth_test','depth_mask','face_culling','line_width','point_size','viewport','scissor','scissor_test'):
        setattr(state,key+'_set',lambda *value,key=key:_set_state(key,*value))
        setattr(state,key+'_get',lambda key=key:_target().state[key])
    state.active_framebuffer_get=lambda:GPUFrameBuffer(_target())
    textures=module('gpu.texture')
    def from_image(image):
        width,height=image.size
        return GPUTexture((width,height),data=Buffer('FLOAT',width*height*4,image.pixels[:]))
    textures.from_image=from_image
    matrix=module('gpu.matrix')
    for suffix,projection in (('',False),('_projection',True)):
        setattr(matrix,'push'+suffix,lambda projection=projection:_stack(projection).append(_stack(projection)[-1].copy()))
        setattr(matrix,'pop'+suffix,lambda projection=projection:_pop(projection))
        setattr(matrix,'push_pop'+suffix,lambda projection=projection:_push_pop(projection))
    matrix.get_model_view_matrix=lambda:_stack(False)[-1].copy()
    matrix.get_projection_matrix=lambda:_stack(True)[-1].copy()
    matrix.get_normal_matrix=lambda:_stack(False)[-1].to_3x3().inverted().transposed()
    matrix.load_identity=lambda:_stack(False).__setitem__(-1,Matrix.Identity(4))
    matrix.load_matrix=lambda value:_stack(False).__setitem__(-1,Matrix(value).to_4x4())
    matrix.load_projection_matrix=lambda value:_stack(True).__setitem__(-1,Matrix(value).to_4x4())
    matrix.multiply_matrix=lambda value:matrix.load_matrix(_stack(False)[-1] @ Matrix(value).to_4x4())
    matrix.translate=lambda value:matrix.multiply_matrix(Matrix.Translation(Vector(value).to_3d()))
    matrix.scale=lambda value:matrix.multiply_matrix(Matrix.Diagonal((*value,1.)))
    matrix.scale_uniform=lambda value:matrix.scale((value,value,value))
    module('gpu_extras',True)
    module('gpu_extras.batch').batch_for_shader=batch_for_shader
    blf=module('blf')
    blf.size=lambda font,size:_font_setting(font,'size',_number(size))
    blf.position=lambda font,x,y,z:_font_setting(font,'position',_components((x,y,z),3))
    blf.color=lambda font,r,g,b,a:_font_setting(font,'color',_components((r,g,b,a),4))
    blf.draw=_text
