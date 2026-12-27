import math
import sys
from types import ModuleType


class Vector:
    def __init__(self, values=(0, 0, 0)):
        self._v = list(map(float, values))
        self._write = None
        self._frozen = False

    def __len__(self): return len(self._v)
    def __iter__(self): return iter(self._v)
    def __getitem__(self, key):
        result = self._v[key]
        return tuple(result) if isinstance(key, slice) else result
    def __setitem__(self, key, value):
        if self._frozen: raise TypeError('Vector is frozen')
        self._v[key] = list(map(float, value)) if isinstance(key, slice) else float(value)
        if self._write: self._write(self)
    def __repr__(self): return f'{type(self).__name__}({tuple(self)!r})'
    def __eq__(self, other): return isinstance(other, Vector) and self._v == other._v
    def __hash__(self):
        if not self._frozen: raise TypeError('only frozen vectors are hashable')
        return hash(tuple(self))
    def freeze(self): self._frozen = True; return self
    def copy(self): return type(self)(self)
    def _pair(self, other):
        return zip(self, other, strict=True)
    def __add__(self, other): return Vector(x+y for x, y in self._pair(other))
    def __sub__(self, other): return Vector(x-y for x, y in self._pair(other))
    def __neg__(self): return Vector(-x for x in self)
    def __mul__(self, scalar): return Vector(x*scalar for x in self)
    __rmul__ = __mul__
    def __truediv__(self, scalar): return Vector(x/scalar for x in self)
    def __matmul__(self, other):
        if isinstance(other, Matrix): return Vector(self.dot(col) for col in other.col)
        return self.dot(other)
    def __getattr__(self, key):
        if key and all(k in 'xyzw' and 'xyzw'.index(k) < len(self) for k in key):
            if len(key) == 1: return self['xyzw'.index(key)]
            return Vector(self['xyzw'.index(k)] for k in key)
        raise AttributeError(key)
    def __setattr__(self, key, value):
        if key and all(k in 'xyzw' for k in key):
            if len(key) == 1: self['xyzw'.index(key)] = value
            else:
                for k, v in zip(key, value, strict=True): self['xyzw'.index(k)] = v
        else: object.__setattr__(self, key, value)
    def __iadd__(self, other): self[:] = self + other; return self
    def __isub__(self, other): self[:] = self - other; return self
    def __imul__(self, scalar): self[:] = self * scalar; return self
    def __itruediv__(self, scalar): self[:] = self / scalar; return self
    @property
    def length_squared(self): return self.dot(self)
    @property
    def length(self): return math.sqrt(self.length_squared)
    @length.setter
    def length(self, value):
        length = self.length
        if length: self[:] = self * (value/length)
    @property
    def magnitude(self): return self.length
    def dot(self, other): return sum(x*y for x, y in self._pair(other))
    def cross(self, other):
        if len(self) == len(other) == 2: return self[0]*other[1] - self[1]*other[0]
        x, y, z = self
        a, b, c = other
        return Vector((y*c-z*b, z*a-x*c, x*b-y*a))
    def normalized(self):
        length = self.length
        return self/length if length else self.copy()
    def normalize(self): self[:] = self.normalized()
    def lerp(self, other, factor): return self + (other-self)*factor
    def project(self, other):
        d = other.length_squared
        return other * (self.dot(other) / d) if d else Vector([0]*len(self))
    def reflect(self, normal): return self - normal*2*self.dot(normal)
    def angle(self, other, fallback=None):
        d = self.length * other.length
        if d: return math.acos(max(-1, min(1, self.dot(other)/d)))
        if fallback is not None: return fallback
        raise ValueError('angle between zero-length vectors')
    def angle_signed(self, other, fallback=None):
        result = self.angle(other, fallback)
        return -result if self.cross(other) > 0 else result
    def orthogonal(self):
        if len(self) == 2: return Vector((-self.y, self.x))
        n = max(range(3), key=lambda i: abs(self[i]))
        basis = [0.0, 0.0, 0.0]; basis[(n+1) % 3] = 1.0
        return self.cross(basis)
    def to_2d(self): return Vector(self._v[:2] + [0]*max(0, 2-len(self)))
    def to_3d(self): return Vector(self._v[:3] + [0]*max(0, 3-len(self)))
    def to_4d(self): return Vector(self.to_3d()._v + [self[3] if len(self) == 4 else 1])
    def rotate(self, rotation): self[:] = rotation @ self
    def rotation_difference(self, other):
        a, b = self.normalized(), other.normalized()
        s = a.dot(b)
        if s < -1.0 + 1e-12: return Quaternion(a.orthogonal(), math.pi)
        return Quaternion((1+s, *a.cross(b))).normalized()


class Color(Vector):
    r = property(lambda self: self[0], lambda self, x: self.__setitem__(0, x))
    g = property(lambda self: self[1], lambda self, x: self.__setitem__(1, x))
    b = property(lambda self: self[2], lambda self, x: self.__setitem__(2, x))


def _mat3_from(m):
    return [[float(m[i][j]) for j in range(3)] for i in range(3)]

def _mat3_mul(a, b):
    return [[sum(a[i][k]*b[k][j] for k in range(3)) for j in range(3)] for i in range(3)]

def _mat3_transpose(a):
    return [[a[j][i] for j in range(3)] for i in range(3)]

def _mat3_det(a):
    return (a[0][0]*(a[1][1]*a[2][2]-a[1][2]*a[2][1])
            - a[0][1]*(a[1][0]*a[2][2]-a[1][2]*a[2][0])
            + a[0][2]*(a[1][0]*a[2][1]-a[1][1]*a[2][0]))

def _mat3_polar(a):
    m = _mat3_from(a)
    mt = _mat3_transpose(m)
    s = _mat3_mul(mt, m)
    v = [[float(i == j) for j in range(3)] for i in range(3)]
    for _ in range(16):
        changed = False
        for p, q in ((0, 1), (0, 2), (1, 2)):
            if abs(s[p][q]) <= 1e-30:
                continue
            tau = (s[q][q] - s[p][p]) / (2.0 * s[p][q])
            t = (1.0 if tau >= 0 else -1.0) / (abs(tau) + math.sqrt(1.0 + tau * tau))
            c = 1.0 / math.sqrt(1.0 + t * t)
            sn = t * c
            if abs(t) > 1e-15:
                changed = True
            for k in range(3):
                skp, skq = s[k][p], s[k][q]
                s[k][p] = c * skp - sn * skq
                s[k][q] = sn * skp + c * skq
            for k in range(3):
                spk, sqk = s[p][k], s[q][k]
                s[p][k] = c * spk - sn * sqk
                s[q][k] = sn * spk + c * sqk
            for k in range(3):
                vkp, vkq = v[k][p], v[k][q]
                v[k][p] = c * vkp - sn * vkq
                v[k][q] = sn * vkp + c * vkq
        if not changed:
            break
    ev = [max(0.0, s[i][i]) for i in range(3)]
    sv = [math.sqrt(x) for x in ev]
    mv = _mat3_mul(m, v)
    u = [[0.0] * 3 for _ in range(3)]
    for i in range(3):
        for j in range(3):
            if sv[j] > 1e-15:
                u[i][j] = mv[i][j] / sv[j]
    # Orthonormalize any rank-deficient columns (Blender's SVD picks an orthogonal completion).
    cols = [[u[i][j] for i in range(3)] for j in range(3)]
    for j in range(3):
        if sv[j] <= 1e-15:
            cols[j] = [0.0, 0.0, 0.0]
        for k in range(j):
            d = sum(cols[j][i] * cols[k][i] for i in range(3))
            cols[j] = [cols[j][i] - d * cols[k][i] for i in range(3)]
        length = math.sqrt(sum(x * x for x in cols[j]))
        if length <= 1e-15:
            for axis in range(3):
                cand = [float(i == axis) for i in range(3)]
                for k in range(j):
                    d = sum(cand[i] * cols[k][i] for i in range(3))
                    cand = [cand[i] - d * cols[k][i] for i in range(3)]
                length = math.sqrt(sum(x * x for x in cand))
                if length > 1e-12:
                    cols[j] = cand
                    break
        cols[j] = [x / length for x in cols[j]] if length > 0 else [float(i == j) for i in range(3)]
    u = [[cols[j][i] for j in range(3)] for i in range(3)]
    u = _mat3_mul(u, _mat3_transpose(v))
    p = [[0.0] * 3 for _ in range(3)]
    for i in range(3):
        for j in range(3):
            p[i][j] = sum(v[i][k] * sv[k] * v[j][k] for k in range(3))
    if _mat3_det(u) < 0.0:
        u = [[-x for x in row] for row in u]
        p = [[-x for x in row] for row in p]
    return u, p


class Matrix:
    def __init__(self, rows=None):
        self._rows = [Vector(row) for row in (rows if rows is not None else ((1,0,0,0),(0,1,0,0),(0,0,1,0),(0,0,0,1)))]
        if not self._rows or any(len(r) != len(self._rows[0]) for r in self): raise ValueError('unequal matrix rows')
        self._frozen = False
    def __len__(self): return len(self._rows)
    def __iter__(self): return iter(self._rows)
    def __getitem__(self, key): return self._rows[key]
    def __setitem__(self, key, row): self._rows[key][:] = row
    def __repr__(self): return f'Matrix({tuple(tuple(row) for row in self)!r})'
    def __eq__(self, other): return isinstance(other, Matrix) and len(self)==len(other) and all(a==b for a,b in zip(self,other))
    def __hash__(self):
        if not self._frozen: raise TypeError('only frozen matrices are hashable')
        return hash(tuple(self))
    @property
    def is_frozen(self): return self._frozen
    def freeze(self):
        if any(row._write is not None for row in self._rows):
            raise TypeError('cannot freeze a wrapped matrix')
        for row in self._rows: row.freeze()
        self._rows=tuple(self._rows)
        self._frozen=True
        return self
    def _replace(self, matrix):
        if self._frozen: raise TypeError('Matrix is frozen')
        for out,row in zip(self,matrix,strict=True): out[:]=row
    def __matmul__(self, other):
        if isinstance(other, Matrix):
            columns = tuple(other.col)
            return Matrix([row.dot(column) for column in columns] for row in self)
        augment = len(other) + 1 == len(self[0]) == len(self)
        v = (*other, 1.0) if augment else other
        result = Vector(row.dot(v) for row in self)
        return Vector(result[:-1]) if augment else result
    def __mul__(self, scale): return Matrix(r*scale for r in self)
    __rmul__ = __mul__
    def __add__(self, other): return Matrix(a+b for a, b in zip(self, other, strict=True))
    def __sub__(self, other): return Matrix(a-b for a, b in zip(self, other, strict=True))
    @property
    def row(self): return self._rows
    @property
    def col(self):
        columns=[]
        for i,col in enumerate(zip(*self,strict=True)):
            vector=Vector(col)
            def write(value,i=i):
                for row,element in zip(self._rows,value,strict=True): row[i]=element
            vector._write=write
            columns.append(vector)
        return tuple(columns)
    @property
    def translation(self):
        v = Vector(row[3] for row in self[:3])
        v._write = lambda value: setattr(self, 'translation', value)
        return v
    @translation.setter
    def translation(self, value):
        for i, x in enumerate(value): self[i][3] = x
    @property
    def is_negative(self): return self.determinant() < 0
    @property
    def is_identity(self): return self == Matrix.Identity(len(self))
    def copy(self): return Matrix(self)
    def transposed(self): return Matrix(self.col)
    def transpose(self):
        if self._frozen: raise TypeError('Matrix is frozen')
        transposed=self.transposed()
        if len(self)==len(transposed): self._replace(transposed)
        else: self._rows=transposed._rows
    def to_2x2(self): return self._square(2)
    def to_3x3(self): return self._square(3)
    def to_4x4(self): return self._square(4)
    def _square(self, n): return Matrix([self[i][j] if i < len(self) and j < len(self[0]) else float(i == j) for j in range(n)] for i in range(n))
    def resize_4x4(self):
        if self._frozen or any(row._write is not None for row in self):
            raise TypeError('cannot resize a frozen or wrapped matrix')
        self._rows=self._square(4)._rows
    def to_translation(self): return self.translation.copy()
    def to_scale(self):
        sign = -1 if self.is_negative else 1
        return Vector(Vector(col[:3]).length*sign for col in self.col[:3])
    def lerp(self, other, factor):
        if not isinstance(other, Matrix) or len(self) != len(other) or len(self[0]) != len(other[0]):
            raise ValueError('Matrix.lerp(): expects both matrix objects of the same dimensions')
        if len(self) not in (3, 4) or len(self[0]) not in (3, 4) or len(self) != len(self[0]):
            raise ValueError('Matrix.lerp(): only 3x3 and 4x4 matrices supported')
        t = float(factor)
        ua, pa = _mat3_polar(self)
        ub, pb = _mat3_polar(other)
        qa, qb = Matrix(ua).to_quaternion(), Matrix(ub).to_quaternion()
        cosom = sum(a*b for a, b in zip(qa, qb))
        if cosom < 0.0:
            cosom = -cosom
            qa = Quaternion(-x for x in qa)
        if abs(cosom) < 1.0 - 1e-4:
            omega = math.acos(max(-1.0, min(1.0, cosom)))
            sinom = math.sin(omega)
            w0, w1 = math.sin((1.0-t)*omega)/sinom, math.sin(t*omega)/sinom
        else:
            w0, w1 = 1.0-t, t
        q = Quaternion(w0*qa[i] + w1*qb[i] for i in range(4))
        rot = q.to_matrix()
        pm = Matrix([[pa[i][j]*(1.0-t) + pb[i][j]*t for j in range(3)] for i in range(3)])
        r3 = rot @ pm
        if len(self) == 3:
            return r3
        result = Matrix.Identity(4)
        for i in range(3):
            for j in range(3):
                result[i][j] = r3[i][j]
            result[i][3] = self[i][3]*(1.0-t) + other[i][3]*t
        return result
    def normalized(self): return Matrix(col.normalized() for col in self.col).transposed()
    def normalize(self): self._replace(self.normalized())
    def decompose(self): return self.to_translation(), self.to_quaternion(), self.to_scale()
    def to_quaternion(self):
        r = self.to_3x3().normalized()
        if r.is_negative: r = r * -1
        trace = sum(r[i][i] for i in range(3))
        if trace > 0:
            s = math.sqrt(1+trace)*2
            return Quaternion((s/4, (r[2][1]-r[1][2])/s, (r[0][2]-r[2][0])/s, (r[1][0]-r[0][1])/s)).normalized()
        i = max(range(3), key=lambda k: r[k][k]); j, k = (i+1)%3, (i+2)%3
        s = math.sqrt(max(0, 1+r[i][i]-r[j][j]-r[k][k]))*2
        q = [0.0]*4
        q[0], q[i+1] = (r[k][j]-r[j][k])/s, s/4
        q[j+1], q[k+1] = (r[j][i]+r[i][j])/s, (r[k][i]+r[i][k])/s
        return Quaternion(q).normalized()
    def to_euler(self, order='XYZ', euler_compat=None):
        i, j, k = ('XYZ'.index(c) for c in order)
        sign = 1 if (j-i) % 3 == 1 else -1
        r = self.to_3x3().normalized()
        mid = max(-1, min(1, -sign*r[k][i]))
        v = [0.0]*3
        v[j] = math.asin(mid)
        if abs(mid) < 1.0-1e-12:
            v[i] = math.atan2(sign*r[k][j], r[k][k]); v[k] = math.atan2(sign*r[j][i], r[i][i])
        else: v[i] = math.atan2(-sign*r[j][k], r[j][j])
        if euler_compat is not None:
            v = [x + math.tau*round((old-x)/math.tau) for x, old in zip(v, euler_compat)]
        return Euler(v, order)
    def _eliminate(self, invert):
        n = len(self)
        if n != len(self[0]): raise ValueError('expected a square matrix')
        a = [list(row)+([float(i == j) for j in range(n)] if invert else []) for i, row in enumerate(self)]
        product = 1.0
        for i in range(n):
            p = max(range(i,n), key=lambda k: abs(a[k][i]))
            if a[p][i] == 0:
                if invert: raise ValueError('matrix is singular')
                return 0.0
            if p != i: a[p], a[i] = a[i], a[p]; product = -product
            pivot = a[i][i]; product *= pivot
            a[i] = [v/pivot for v in a[i]]
            for j in (range(n) if invert else range(i+1,n)):
                if j != i:
                    s = a[j][i]
                    for k in range(i,len(a[i])): a[j][k] -= s*a[i][k]
        return Matrix(row[n:] for row in a) if invert else product
    def determinant(self): return self._eliminate(False)
    def inverted(self, fallback=None):
        try: return self._eliminate(True)
        except ValueError:
            if fallback is None: raise
            return fallback
    def invert(self): self._replace(self.inverted())
    def inverted_safe(self):
        try: return self.inverted()
        except ValueError:
            m = self.copy()
            for i in range(len(m)): m[i][i] += 1e-8
            return m.inverted(Matrix.Identity(len(self)))
    def invert_safe(self): self._replace(self.inverted_safe())
    @classmethod
    def Identity(cls, n): return cls([float(i==j) for j in range(n)] for i in range(n))
    @classmethod
    def Diagonal(cls, v): return cls([x if i==j else 0 for j in range(len(v))] for i,x in enumerate(v))
    @classmethod
    def Translation(cls, v):
        result = cls.Identity(4); result.translation = v; return result
    @classmethod
    def Rotation(cls, angle, size, axis):
        if size == 2:
            c, s = math.cos(angle), math.sin(angle)
            return cls(((c,-s),(s,c)))
        vec = tuple(float(k==axis.upper()) for k in 'XYZ') if isinstance(axis, str) else axis
        return Quaternion(vec, angle).to_matrix()._square(size)
    @classmethod
    def Scale(cls, factor, size, axis=None):
        diag = size if size < 4 else 3
        if axis is None: return cls.Diagonal([factor]*diag + [1]*(size-diag))
        axis = Vector(axis).normalized()
        return cls([float(i==j) + (factor-1)*axis[i]*axis[j] if i<diag and j<diag else float(i==j) for j in range(size)] for i in range(size))
    @classmethod
    def LocRotScale(cls, location, rotation, scale):
        result = rotation.to_matrix().to_4x4() if rotation is not None else cls.Identity(4)
        if scale is not None: result = result @ cls.Diagonal([*scale,1])
        if location is not None: result.translation = location
        return result


class Quaternion(Vector):
    def __init__(self, values=(1,0,0,0), angle=None):
        v = tuple(values)
        if angle is not None:
            v = (math.cos(angle/2), *(Vector(v).normalized()*math.sin(angle/2)))
        elif len(v) == 3:
            length = Vector(v).length
            v = (math.cos(length/2), *(Vector(v).normalized()*math.sin(length/2)))
        if len(v) != 4: raise ValueError('expected four quaternion components')
        super().__init__(v)
    w = property(lambda self: self[0], lambda self, x: self.__setitem__(0, x))
    x = property(lambda self: self[1], lambda self, x: self.__setitem__(1, x))
    y = property(lambda self: self[2], lambda self, x: self.__setitem__(2, x))
    z = property(lambda self: self[3], lambda self, x: self.__setitem__(3, x))
    def __setattr__(self, key, value): object.__setattr__(self, key, value)
    def normalized(self):
        length = self.length
        return Quaternion(x/length for x in self) if length else Quaternion()
    def conjugated(self): return Quaternion((self.w,-self.x,-self.y,-self.z))
    def conjugate(self): self[:] = self.conjugated()
    def inverted(self): return Quaternion(self.conjugated()/self.length_squared)
    def invert(self): self[:] = self.inverted()
    def __matmul__(self, other):
        if not isinstance(other, Quaternion): return self.to_matrix() @ other
        a, b = Vector(self[1:]), Vector(other[1:])
        return Quaternion((self.w*other.w-a.dot(b), *(a*other.w+b*self.w+a.cross(b))))
    def to_matrix(self):
        w,x,y,z = self.normalized()
        return Matrix(((1-2*(y*y+z*z),2*(x*y-w*z),2*(x*z+w*y)),
                       (2*(x*y+w*z),1-2*(x*x+z*z),2*(y*z-w*x)),
                       (2*(x*z-w*y),2*(y*z+w*x),1-2*(x*x+y*y))))
    def to_euler(self, order='XYZ', euler_compat=None): return self.to_matrix().to_euler(order,euler_compat)
    def to_swing_twist(self, axis):
        if axis not in ('X', 'Y', 'Z'):
            raise ValueError("Quaternion.to_swing_twist(): the axis argument must be a string in 'X', 'Y', 'Z'")
        index = 'XYZ'.index(axis)
        q = Quaternion(-x for x in self) if self[0] < 0.0 else Quaternion(self)
        t = math.atan2(q[index + 1], q[0])
        sin_t, cos_t = math.sin(t), math.cos(t)
        twist_inv = [0.0, 0.0, 0.0, 0.0]
        twist_inv[0] = cos_t
        twist_inv[index + 1] = -sin_t
        swing = q @ Quaternion(twist_inv)
        return swing, 2.0 * t
    def rotation_difference(self, other): return self.inverted() @ other
    @property
    def angle(self): return 2*math.acos(max(-1,min(1,self.normalized().w)))
    @property
    def axis(self): return Vector(self[1:]).normalized() if any(self[1:]) else Vector((0,1,0))
    def to_axis_angle(self): return self.axis, self.angle
    def slerp(self, other, factor):
        dot = self.dot(other)
        if dot < 0: other, dot = Quaternion(-other), -dot
        if dot > 0.9995: return Quaternion(self*(1-factor)+other*factor).normalized()
        angle = math.acos(max(-1,min(1,dot)))
        return Quaternion((self*math.sin((1-factor)*angle)+other*math.sin(factor*angle))/math.sin(angle))


class Euler(Vector):
    def __init__(self, values=(0,0,0), order='XYZ'):
        super().__init__(values)
        if sorted(order)!=list('XYZ') or len(self)!=3: raise ValueError('invalid Euler')
        self.order = order
    def copy(self): return Euler(self, self.order)
    def to_matrix(self):
        result = Matrix.Identity(3)
        for axis in self.order: result = Matrix.Rotation(self['XYZ'.index(axis)],3,axis) @ result
        return result
    def to_quaternion(self): return self.to_matrix().to_quaternion()
    def rotate(self, rotation): self[:] = (rotation.to_matrix() @ self.to_matrix()).to_euler(self.order,self)
    def rotate_axis(self, axis, angle): self.rotate(Quaternion(tuple(float(k==axis) for k in 'XYZ'),angle))
    def make_compatible(self, other): self[:] = [x + math.tau*round((old-x)/math.tau) for x,old in zip(self,other)]


def _sub(name):
    m = ModuleType(__name__+'.'+name); sys.modules[m.__name__]=m; globals()[name]=m; return m


def intersect_point_line(point, a, b):
    direction = b-a
    factor = (point-a).dot(direction)/direction.length_squared if direction.length_squared else 0
    return a+direction*factor, factor


def normal(*vertices):
    if len(vertices)==1: vertices=tuple(vertices[0])
    vs=tuple(Vector(v).to_3d() for v in vertices)
    n=Vector()
    for a,b in zip(vs, vs[1:]+vs[:1]): n += a.cross(b)
    return n.normalized()


def intersect_line_plane(a,b,point,normal,no_flip=False):
    direction=b-a; d=direction.dot(normal)
    if d and (not no_flip or d < 0): return a+direction*((point-a).dot(normal)/d)
    return None


def intersect_line_line(a,b,c,d):
    dim=len(a)
    if dim not in (2,3) or any(len(v)!=dim for v in (b,c,d)):
        raise ValueError('intersect_line_line expects four 2D or four 3D vectors')
    a,b,c,d=(Vector(v).to_3d() for v in (a,b,c,d))
    u,v,w=b-a,d-c,a-c
    cross=u.cross(v)
    denom=cross.length_squared
    if denom==0: return None
    first=a+u*(v.cross(w).dot(cross)/denom)
    second=c+v*(u.cross(w).dot(cross)/denom)
    return (first,second) if dim==3 else (Vector(first[:2]),Vector(second[:2]))


def convex_hull_2d(points):
    xy=[(float(v[0]),float(v[1]),i) for i,v in enumerate(points)]
    ordered=[]
    for row in sorted(xy):
        if not ordered or row[:2]!=ordered[-1][:2]:
            ordered.append(row)
    if len(ordered)<2: return [row[2] for row in ordered]
    def chain(rows):
        out=[]
        for row in rows:
            while len(out)>=2:
                a,b=out[-2:]
                if (b[0]-a[0])*(row[1]-a[1])>(b[1]-a[1])*(row[0]-a[0]): break
                out.pop()
            out.append(row)
        return out
    lo,hi=chain(ordered),chain(reversed(ordered))
    return [row[2] for row in (*lo[:-1],*hi[:-1])]


geometry = _sub('geometry')
geometry.intersect_point_line = intersect_point_line
geometry.intersect_line_plane = intersect_line_plane
geometry.intersect_line_line = intersect_line_line
geometry.convex_hull_2d = convex_hull_2d
geometry.normal = normal


def tessellate_polygon(polylines):
    rings=[tuple(Vector(value).to_3d() for value in ring) for ring in polylines]
    nonempty=[ring for ring in rings if ring]
    if len(nonempty)>1:
        raise NotImplementedError('tessellation of multiple contours requires Blender scan-fill')
    if not nonempty or len(nonempty[0])<3:
        return []
    vertices=nonempty[0]
    axis=max(range(3),key=lambda i:abs(normal(vertices)[i]))
    xy=[(v[(axis+1)%3],v[(axis+2)%3]) for v in vertices]
    n=len(xy)
    signed=sum(x*y1-y*x1 for (x,y),(x1,y1) in zip(xy,xy[1:]+xy[:1]))
    if signed==0:
        return []
    direction=1 if signed>0 else -1
    def cross(a,b,c):
        x,y=xy[a]
        p,q=xy[b]
        u,v=xy[c]
        return direction*((p-x)*(v-y)-(q-y)*(u-x))
    live=list(range(n))
    triangles=[]
    while len(live)>3:
        for j,b in enumerate(live):
            a,c=live[j-1],live[(j+1)%len(live)]
            if cross(a,b,c)<=0: continue
            if any(i not in (a,b,c) and cross(a,b,i)>=0 and cross(b,c,i)>=0 and cross(c,a,i)>=0 for i in live):
                continue
            triangles.append((a,b,c))
            del live[j]
            break
        else:
            raise ValueError('cannot tessellate degenerate or self-intersecting polygon')
    triangles.append(tuple(live))
    return triangles


geometry.tessellate_polygon=tessellate_polygon
geometry.area_tri = lambda a,b,c: (b-a).cross(c-a).length/2


class KDTree:
    def __init__(self, size): self._points=[]; self._root=None
    def insert(self, coordinate, index): self._points.append((Vector(coordinate),index)); self._root=None
    def balance(self):
        def build(points, depth):
            if not points: return None
            axis=depth%3; points.sort(key=lambda item:item[0][axis]); i=len(points)//2
            return points[i],axis,build(points[:i],depth+1),build(points[i+1:],depth+1)
        self._root=build(self._points,0)
    def find(self, co, filter=None):
        def search(node,best):
            if node is None: return best
            (point,index),axis,left,right=node
            delta=co[axis]-point[axis]
            near,far=(left,right) if delta<0 else (right,left)
            best=search(near,best)
            distance=(co-point).length_squared
            if distance<best[2] and (filter is None or filter(index)): best=(point,index,distance)
            return search(far,best) if delta*delta<=best[2] else best
        if self._root is None and self._points: self.balance()
        p,i,d=search(self._root,(None,None,math.inf))
        return (p.copy(),i,math.sqrt(d)) if p is not None else (None,None,None)
    def find_n(self, co, n): return sorted(((p.copy(),i,(co-p).length) for p,i in self._points),key=lambda x:x[2])[:n]
    def find_range(self, co, radius): return [item for item in self.find_n(co,len(self._points)) if item[2]<=radius]


_sub('kdtree').KDTree=KDTree
