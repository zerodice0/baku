//! Blender's C01 configuration, MNT3 grids, PB02/PD01 particle data and BOBJ meshes.
use crate::{Particle, Surface};

pub mod vdb;
use flate2::{Compression, read::GzDecoder, write::GzEncoder};
use std::{fs::File, io::{self, BufWriter, Read, Write}, path::{Path, PathBuf}};

fn invalid(why: &str) -> io::Error { io::Error::new(io::ErrorKind::InvalidData, why) }

pub fn frame_path(root: &Path, layer: &str, name: &str, frame: i32, extension: &str) -> PathBuf {
    root.join(layer).join(format!("{name}_{frame:04}.{extension}"))
}

fn write_gzip(path: &Path, f: impl FnOnce(&mut dyn Write) -> io::Result<()>) -> io::Result<()> {
    let mut w = BufWriter::new(GzEncoder::new(File::create(path)?, Compression::fast()));
    f(&mut w)?;
    w.into_inner().map_err(|e|e.into_error())?.finish()?;
    Ok(())
}

fn read_gzip(path: &Path) -> io::Result<Vec<u8>> {
    let mut bytes=Vec::new();
    GzDecoder::new(File::open(path)?).read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn i32s(w: &mut dyn Write, words: impl IntoIterator<Item=i32>) -> io::Result<()> {
    for n in words { w.write_all(&n.to_le_bytes())?; } Ok(())
}
fn f32s(w: &mut dyn Write, words: impl IntoIterator<Item=f32>) -> io::Result<()> {
    for n in words { w.write_all(&n.to_le_bytes())?; } Ok(())
}
fn count(n: usize) -> io::Result<i32> { i32::try_from(n).map_err(|_|invalid("cache count exceeds i32")) }
fn dims_i32(d: [usize;3]) -> io::Result<[i32;3]> { Ok([count(d[0])?,count(d[1])?,count(d[2])?]) }
fn cell_count(d: [usize;3]) -> io::Result<usize> { d[0].checked_mul(d[1]).and_then(|n|n.checked_mul(d[2])).filter(|n|*n>0).ok_or_else(||invalid("invalid grid dimensions")) }

struct ReadBytes<'a>(&'a [u8]);
impl<'a> ReadBytes<'a> {
    fn take(&mut self,n:usize) -> io::Result<&'a[u8]> {
        let (a,b)=self.0.split_at_checked(n).ok_or_else(||invalid("truncated Blender fluid cache"))?;
        self.0=b;
        Ok(a)
    }
    fn int(&mut self) -> io::Result<i32> { Ok(i32::from_le_bytes(self.take(4)?.try_into().unwrap())) }
    fn ints(&mut self) -> io::Result<[i32;3]> { Ok([self.int()?,self.int()?,self.int()?]) }
    fn dims(&mut self) -> io::Result<[usize;3]> {
        let d=self.ints()?;
        if d.iter().any(|&x|x<=0) {return Err(invalid("invalid cache dimensions"));}
        Ok(d.map(|x|x as usize))
    }
    fn float(&mut self) -> io::Result<f32> {
        let f=f32::from_le_bytes(self.take(4)?.try_into().unwrap());
        if !f.is_finite() {return Err(invalid("nonfinite Blender fluid cache value"));}
        Ok(f)
    }
    fn vec<const N:usize>(&mut self) -> io::Result<[f32;N]> {
        let mut v=[0.;N];
        for f in &mut v {*f=self.float()?;}
        Ok(v)
    }
    fn count(&mut self,width:usize) -> io::Result<usize> {
        let n=usize::try_from(self.int()?).map_err(|_|invalid("negative cache record count"))?;
        if n>self.0.len()/width {return Err(invalid("truncated cache record array"));}
        Ok(n)
    }
}

#[derive(Clone, Debug)]
pub struct Configuration {
    pub active_fields: i32,
    pub dims: [usize;3],
    pub dx: f32,
    pub dt: f32,
    pub p0: [f32;3],
    pub p1: [f32;3],
    pub dp0: [f32;3],
    pub shift: [i32;3],
    pub object_shift: [f32;3],
    pub matrix: [f32;16],
    pub base_dims: [usize;3],
    pub min: [i32;3],
    pub max: [i32;3],
    pub color: [f32;3],
    pub time_total: f32,
}
impl Configuration {
    pub fn read(path: &Path) -> io::Result<Self> {
        Self::read_with_legacy_format(path).map(|(config,_)|config)
    }

    /// Whether the configuration predates the shared data/noise/particle format.
    pub fn read_with_legacy_format(path: &Path) -> io::Result<(Self,bool)> {
        let mut bytes=[0;200];
        let mut stream=GzDecoder::new(File::open(path)?);
        stream.read_exact(&mut bytes)?;
        let mut version=[0;4];
        let legacy=stream.read(&mut version[..1])?==0;
        if !legacy {
            stream.read_exact(&mut version[1..])?;
            if version!=*b"C01\0" || stream.read(&mut [0])?!=0 {
                return Err(invalid("invalid fluid cache configuration version"));
            }
        }
        let mut r=ReadBytes(&bytes);
        let config=Self {active_fields:r.int()?,dims:r.dims()?,dx:r.float()?,dt:r.float()?,p0:r.vec()?,p1:r.vec()?,dp0:r.vec()?,shift:r.ints()?,object_shift:r.vec()?,matrix:r.vec()?,base_dims:r.dims()?,min:r.ints()?,max:r.ints()?,color:r.vec()?,time_total:r.float()?};
        if config.dx<=0. {return Err(invalid("invalid fluid cache cell size"));}
        Ok((config,legacy))
    }
    pub fn write(&self,path:&Path) -> io::Result<()> {
        write_gzip(path,|w| {
            i32s(w,[self.active_fields])?;
            i32s(w,dims_i32(self.dims)?)?;
            f32s(w,[self.dx,self.dt])?;
            f32s(w,self.p0.into_iter().chain(self.p1).chain(self.dp0))?;
            i32s(w,self.shift)?;
            f32s(w,self.object_shift.into_iter().chain(self.matrix))?;
            i32s(w,dims_i32(self.base_dims)?.into_iter().chain(self.min).chain(self.max))?;
            f32s(w,self.color.into_iter().chain([self.time_total]))?;
            w.write_all(b"C01\0")
        })
    }
}

#[derive(Clone, Copy)]
pub enum GridData<'a> {Int(&'a[i32]),Scalar(&'a[f32]),LevelSet(&'a[f32]),Mac(&'a[[f32;3]]),Vector(&'a[[f32;3]])}

impl GridData<'_> {
    pub fn write(self, path:&Path, dims:[usize;3]) -> io::Result<()> {
        let (kind,elem,width,len)=match self {Self::Int(a)=>(34,0,4,a.len()),Self::Scalar(a)=>(1,1,4,a.len()),Self::LevelSet(a)=>(17,1,4,a.len()),Self::Mac(a)=>(12,2,12,a.len()),Self::Vector(a)=>(4,2,12,a.len())};
        if len!=cell_count(dims)? {return Err(invalid("grid values do not match dimensions"));}
        write_gzip(path,|w| {
            if path.extension().and_then(|p|p.to_str())!=Some("raw") {
                w.write_all(b"MNT3")?;
                i32s(w,dims_i32(dims)?.into_iter().chain([kind,elem,width]))?;
                w.write_all(&[0;264])?;
            }
            #[cfg(target_endian="little")]
            match self {
                Self::Int(a)=>w.write_all(bytemuck::cast_slice(a)),
                Self::Scalar(a)|Self::LevelSet(a)=>w.write_all(bytemuck::cast_slice(a)),
                Self::Mac(a)|Self::Vector(a)=>w.write_all(bytemuck::cast_slice(a)),
            }
            #[cfg(target_endian="big")]
            match self {
                Self::Int(a)=>i32s(w,a.iter().copied()),
                Self::Scalar(a)|Self::LevelSet(a)=>f32s(w,a.iter().copied()),
                Self::Mac(a)|Self::Vector(a)=>f32s(w,a.iter().flatten().copied()),
            }
        })
    }
}

fn grid_header(r:&mut ReadBytes<'_>, element:i32, width:i32) -> io::Result<([usize;3],usize)> {
    if r.take(4)?!=b"MNT3" {return Err(invalid("not an MNT3 grid"));}
    let d=r.dims()?;
    let _kind=r.int()?;
    if r.int()?!=element || r.int()?!=width {return Err(invalid("unexpected MNT3 element type"));}
    r.take(264)?;
    Ok((d,cell_count(d)?))
}

fn read_grid<T:bytemuck::Pod>(path:&Path,element:i32,raw_dims:Option<[usize;3]>,budget:usize) -> io::Result<([usize;3],Vec<T>)> {
    let mut stream=GzDecoder::new(File::open(path)?);
    let (dims,n)=if let Some(dims)=raw_dims {(dims,cell_count(dims)?)}else{
        let mut header=[0;292];
        stream.read_exact(&mut header)?;
        grid_header(&mut ReadBytes(&header),element,size_of::<T>() as i32)?
    };
    if n>budget {return Err(invalid("MNT3 grid exceeds the evaluation budget"));}
    if n.checked_mul(size_of::<T>()).is_none_or(|bytes|bytes>isize::MAX as usize) {
        return Err(invalid("invalid MNT3 payload size"));
    }
    // Grow as the data arrives; a malformed header alone must not allocate the grid.
    let mut values=Vec::new();
    let chunk=64*1024/size_of::<T>();
    while values.len()<n {
        let start=values.len();
        let end=n.min(start+chunk);
        values.resize(end,T::zeroed());
        let records=&mut values[start..end];
        stream.read_exact(bytemuck::cast_slice_mut(records))?;
        #[cfg(target_endian="big")]
        for word in bytemuck::cast_slice_mut::<T,u32>(records) {*word=u32::from_le(*word);}
        if element!=0 && bytemuck::cast_slice::<T,f32>(records).iter().any(|v|!v.is_finite()) {
            return Err(invalid("nonfinite Blender fluid cache value"));
        }
    }
    if stream.read(&mut [0])?!=0 {return Err(invalid("invalid MNT3 payload size"));}
    Ok((dims,values))
}
pub fn read_flags(path:&Path,dims:[usize;3])->io::Result<([usize;3],Vec<i32>)> {
    let raw=(path.extension().and_then(|p|p.to_str())==Some("raw")).then_some(dims);
    read_grid(path,0,raw,usize::MAX)
}

pub fn read_scalar(path:&Path) -> io::Result<([usize;3],Vec<f32>)> {
    read_scalar_bounded(path,usize::MAX)
}
pub fn read_scalar_bounded(path:&Path,budget:usize) -> io::Result<([usize;3],Vec<f32>)> {
    read_grid(path,1,None,budget)
}
pub fn read_vector(path:&Path) -> io::Result<([usize;3],Vec<[f32;3]>)> {
    read_vector_bounded(path, usize::MAX)
}
pub fn read_vector_bounded(path:&Path,budget:usize) -> io::Result<([usize;3],Vec<[f32;3]>)> {
    read_grid(path,2,None,budget)
}
pub fn read_raw_scalar(path:&Path,dims:[usize;3],budget:usize) -> io::Result<([usize;3],Vec<f32>)> {
    read_grid(path,1,Some(dims),budget)
}
pub fn read_raw_vector(path:&Path,dims:[usize;3])->io::Result<([usize;3],Vec<[f32;3]>)> {
    read_grid(path,2,Some(dims),usize::MAX)
}

impl Surface {
    pub fn write_bobj(&self,path:&Path) -> io::Result<()> {
        write_gzip(path,|w| {
            i32s(w,[count(self.positions.len())?])?;
            f32s(w,self.positions.iter().flatten().copied())?;
            i32s(w,[count(self.normals.len())?])?;
            f32s(w,self.normals.iter().flatten().copied())?;
            i32s(w,[count(self.triangles.len())?])?;
            i32s(w,self.triangles.iter().flatten().map(|i|*i as i32))
        })
    }
    pub fn read_bobj(path:&Path) -> io::Result<Self> {
        let bytes=read_gzip(path)?;
        let mut r=ReadBytes(&bytes);
        let n=r.count(12)?;
        let positions=(0..n).map(|_|r.vec()).collect::<io::Result<_>>()?;
        let normals_n=r.count(12)?;
        if normals_n!=0 && normals_n!=n {return Err(invalid("BOBJ normal count differs from vertex count"));}
        let normals=(0..normals_n).map(|_|r.vec()).collect::<io::Result<_>>()?;
        let faces=r.count(12)?;
        let mut triangles=Vec::with_capacity(faces);
        for _ in 0..faces {
            let t=r.ints()?;
            if t.iter().any(|&i|i<0 || i as usize>=n) {return Err(invalid("BOBJ index outside mesh"));}
            triangles.push(t.map(|i|i as u32));
        }
        Ok(Self {positions,normals,triangles})
    }
    pub fn write_obj(&self,path:&Path) -> io::Result<()> {
        let mut w=BufWriter::new(File::create(path)?);
        for [x,y,z] in &self.positions {writeln!(w,"v {x} {y} {z}")?;}
        for [x,y,z] in &self.normals {writeln!(w,"vn {x} {y} {z}")?;}
        for &[a,b,c] in &self.triangles {writeln!(w,"f {}//{} {}//{} {}//{}",a+1,a+1,b+1,b+1,c+1,c+1)?;}
        w.flush()
    }
    pub fn read_obj(source:&str) -> io::Result<Self> {
        fn vec3<'a>(mut words:impl Iterator<Item=&'a str>) -> io::Result<[f32;3]> {
            let mut a=[0.;3];
            for v in &mut a { *v=words.next().and_then(|f|f.parse().ok()).filter(|f:&f32|f.is_finite()).ok_or_else(||invalid("invalid OBJ vector"))?; }
            Ok(a)
        }
        let mut out=Self::default();
        for line in source.lines() {
            let mut words=line.split_ascii_whitespace();
            match words.next() {
                Some("v")=>out.positions.push(vec3(words)?),
                Some("vn")=>out.normals.push(vec3(words)?),
                Some("f")=>{
                    let mut t=[0;3];
                    for v in &mut t {*v=words.next().and_then(|w|w.split('/').next()).and_then(|i|i.parse::<u32>().ok()).and_then(|v|v.checked_sub(1)).filter(|v|(*v as usize)<out.positions.len()).ok_or_else(||invalid("invalid OBJ triangle index"))?;}
                    if words.next().is_some() {return Err(invalid("nontriangular Mantaflow OBJ face"));}
                    out.triangles.push(t);
                }
                _=>(),
            }
        }
        Ok(out)
    }
}

fn write_pdata(path:&Path, n:usize, dims:[usize;3], magic:&[u8;4], stride:i32, f:impl FnOnce(&mut dyn Write)->io::Result<()>) -> io::Result<()> {
    write_gzip(path,|w| {
        w.write_all(magic)?;
        i32s(w,[count(n)?].into_iter().chain(dims_i32(dims)?).chain([i32::from(magic!=b"PB02"),stride]))?;
        w.write_all(&[0;264])?;
        f(w)
    })
}

pub fn write_particles(path:&Path,dims:[usize;3],parts:&[Particle]) -> io::Result<()> {
    write_pdata(path,parts.len(),dims,b"PB02",16,|w| {
        for p in parts { f32s(w,p.position)?; i32s(w,[p.flags])?; }
        Ok(())
    })
}
pub fn write_particle_velocity(path:&Path,dims:[usize;3],parts:&[Particle]) -> io::Result<()> {
    write_pdata(path,parts.len(),dims,b"PD01",12,|w|f32s(w,parts.iter().flat_map(|p|p.velocity)))
}
pub fn write_particle_affine(path:&Path,dims:[usize;3],parts:&[Particle]) -> io::Result<()> {
    write_pdata(path,parts.len(),dims,b"PD01",36,|w|f32s(w,parts.iter().flat_map(|p|p.affine.into_iter().flatten())))
}
pub fn read_particle_affine(path:&Path,parts:&mut[Particle]) -> io::Result<()> {
    let bytes=read_gzip(path)?;
    let mut r=ReadBytes(&bytes);
    if pdata_header(&mut r,b"PD01",36)?!=parts.len() {return Err(invalid("particle positions and affine matrices differ in count"));}
    for p in parts {p.affine=[r.vec()?,r.vec()?,r.vec()?];}
    Ok(())
}
pub fn write_particle_life(path:&Path,dims:[usize;3],parts:&[Particle]) -> io::Result<()> {
    write_pdata(path,parts.len(),dims,b"PD01",4,|w|f32s(w,parts.iter().map(|p|p.life)))
}
pub fn write_mesh_velocity(path:&Path,dims:[usize;3],values:&[[f32;3]]) -> io::Result<()> {
    write_pdata(path,values.len(),dims,b"MD01",12,|w|f32s(w,values.iter().flatten().copied()))
}
pub fn read_mesh_velocity(path:&Path,vertices:usize) -> io::Result<Vec<[f32;3]>> {
    let mut stream = std::io::BufReader::new(GzDecoder::new(File::open(path)?));
    let mut header = [0; 292];
    stream.read_exact(&mut header)?;
    if pdata_count(&mut ReadBytes(&header), b"MD01", 12)? != vertices {
        return Err(invalid("mesh positions and velocities differ in count"));
    }
    let mut velocities = Vec::with_capacity(vertices);
    let mut row = [0; 12];
    for _ in 0..vertices {
        stream.read_exact(&mut row)?;
        velocities.push(ReadBytes(&row).vec()?);
    }
    if stream.read(&mut [0])? != 0 {
        return Err(invalid("invalid mesh velocity payload size"));
    }
    Ok(velocities)
}
fn pdata_count(r:&mut ReadBytes<'_>, magic:&[u8;4], stride:usize) -> io::Result<usize> {
    if r.take(4)?!=magic {return Err(invalid("unexpected Mantaflow particle cache signature"));}
    let n=usize::try_from(r.int()?).map_err(|_|invalid("negative particle count"))?;
    let _dims=r.dims()?;
    r.take(4)?;
    if r.int()?!=stride as i32 {return Err(invalid("unexpected Mantaflow particle record width"));}
    r.take(264)?;
    Ok(n)
}
fn pdata_header(r:&mut ReadBytes<'_>, magic:&[u8;4], stride:usize) -> io::Result<usize> {
    let n = pdata_count(r, magic, stride)?;
    if n!=r.0.len()/stride || r.0.len()%stride!=0 {return Err(invalid("invalid Mantaflow particle payload size"));}
    Ok(n)
}
pub fn read_particles(path:&Path, velocity:Option<&Path>, life:Option<&Path>) -> io::Result<Vec<Particle>> {
    let bytes=read_gzip(path)?;
    let mut r=ReadBytes(&bytes);
    let n=pdata_header(&mut r,b"PB02",16)?;
    let mut parts=Vec::with_capacity(n);
    for _ in 0..n {parts.push(Particle{position:r.vec()?,flags:r.int()?,..Particle::default()});}
    if let Some(path)=velocity {
        let bytes=read_gzip(path)?;
        let mut r=ReadBytes(&bytes);
        if pdata_header(&mut r,b"PD01",12)?!=n {return Err(invalid("particle positions and velocities differ in count"));}
        for p in &mut parts {p.velocity=r.vec()?;}
    }
    if let Some(path)=life {
        let bytes=read_gzip(path)?;
        let mut r=ReadBytes(&bytes);
        if pdata_header(&mut r,b"PD01",4)?!=n {return Err(invalid("particle positions and lifetimes differ in count"));}
        for p in &mut parts {p.life=r.float()?;}
    }
    Ok(parts)
}
