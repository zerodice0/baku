//! OpenVDB PointDataGrid leaves use separate passes for descriptors, offsets and attributes.
use super::{Archive, Bytes, Values, archive_grids, at, blosc, grid_head, invalid, is_on, set_bits};
use crate::Particle;
use std::{borrow::Cow, io};

const KIND:&str="Tree_ptdataidx32_5_4_3";
const AFFINE:[&str;3]=["baku_cx","baku_cy","baku_cz"];

#[derive(Clone,Copy)]
pub enum PointCache { Primary { apic:bool }, Secondary }
impl PointCache {
    fn name(self)->&'static str {match self{Self::Primary{..}=>"particles",Self::Secondary=>"particles_secondary"}}
    fn velocity(self)->&'static str {match self{Self::Primary{..}=>"particles_velocity",Self::Secondary=>"particles_velocity_secondary"}}
}

impl Archive {
    pub fn particles(&self,kind:PointCache)->io::Result<Option<Vec<Particle>>> {
        let Some(d)=self.descriptor(kind.name())?else{return Ok(None);};
        if !d.parent.is_empty() || d.kind.strip_suffix("_HalfFloat").unwrap_or(d.kind)!=KIND {
            return Err(invalid("Unsupported Mantaflow OpenVDB point tree"));
        }
        read_points(d.topology,d.buffers,kind).map(Some)
    }
}

fn read_points(mut topology:Bytes<'_>,mut r:Bytes<'_>,kind:PointCache)->io::Result<Vec<Particle>> {
    let (compression,(map,_))=grid_head(&mut topology)?;
    // Mantaflow stores positions in solver grid space after removing the voxel scale.
    if !matches!(map,"UniformScaleMap"|"ScaleMap") {return Err(invalid("Invalid Mantaflow point transform"));}
    let background=topology.value::<1>(false)?;
    let tiles=topology.u32()?;
    let roots=topology.u32()?;
    topology.take(tiles as usize*17)?;
    let mut origins=Vec::new();
    for _ in 0..roots {
        let p=topology.pos()?;
        read_nodes(&mut topology,p,5,128,background,compression,&mut origins)?;
    }
    if origins.is_empty(){return Ok(Vec::new());}
    let passes=usize::from(r.u16()?);
    if passes<8 || passes%2!=0 {return Err(invalid("Invalid OpenVDB point buffer passes"));}
    let columns=(passes-4)/2;
    let mut leaves=Vec::with_capacity(origins.len());
    let sizes=r.take(origins.len().checked_mul(2).ok_or_else(||invalid("Too many point leaves"))?)?;
    let mut shared=None;
    for origin in origins {
        let attrs=if let Some(attrs)=&shared {std::rc::Rc::clone(attrs)}else{
            let flag=r.u8()?;
            if flag>3{return Err(invalid("Invalid OpenVDB point descriptor flag"));}
            let attrs=std::rc::Rc::new(descriptor(&mut r,columns)?);
            if flag&2!=0 {let skip=usize::try_from(r.i64()?).map_err(|_|invalid("Invalid point metadata size"))?;r.take(skip)?;}
            if flag&1!=0 {shared=Some(std::rc::Rc::clone(&attrs));}
            attrs
        };
        let mut arrays=Vec::with_capacity(attrs.len());
        for attr in attrs.iter() {
            let bytes=usize::try_from(r.i64()?).ok().and_then(|v|v.checked_sub(6)).ok_or_else(||invalid("Invalid OpenVDB point array size"))?;
            let _flags=r.u8()?;
            let flags=r.u8()?;
            let count=r.u32()? as usize;
            if flags&!10!=0 {return Err(invalid("Unsupported OpenVDB point attribute flags"));}
            let unit=attr.width()?;
            let uniform=flags&2!=0;
            let expected=if uniform{unit}else{count.checked_mul(unit).ok_or_else(||invalid("Invalid point count"))?};
            let paged=flags&8!=0;
            if (paged || uniform) && bytes!=expected {return Err(invalid("Invalid OpenVDB point column size"));}
            arrays.push(Array{bytes,expected,count,uniform,paged});
        }
        leaves.push(Leaf{origin,attrs,arrays,first:0,end:0});
    }
    let mut headers=Vec::with_capacity(columns);
    for col in 0..columns {
        let mut pages=Vec::new();
        let mut used=0usize;
        let mut end=0;
        for array in leaves.iter().filter_map(|leaf|leaf.arrays.get(col)).filter(|a|a.paged && a.bytes!=0) {
            if used==end {
                let size=r.u32()? as i32;
                let raw=if size>0 {r.u32()? as usize}else{size.unsigned_abs() as usize};
                if raw==0 {return Err(invalid("Invalid OpenVDB point page size"));}
                pages.push((size,raw));
                used=0;
                end=raw;
            }
            used=used.checked_add(array.bytes).filter(|&n|n<=end).ok_or_else(||invalid("OpenVDB point column crosses a page"))?;
        }
        if used!=end{return Err(invalid("Incomplete OpenVDB point page"));}
        headers.push(pages);
    }

    let mut particles=Vec::new();
    for (i,leaf) in leaves.iter_mut().enumerate() {
        let active=r.take(64)?;
        let from_header=u16::from_le_bytes(sizes[2*i..2*i+2].try_into().unwrap());
        let size=r.u16()?;
        if size!=from_header {return Err(invalid("Inconsistent OpenVDB point offsets size"));}
        let bytes=if size==u16::MAX {Cow::Borrowed(r.take(2048)?)}else{point_unblosc(r.take(size as usize)?,2048)?};
        let mut words=Bytes(&bytes);
        let count=leaf.arrays.first().ok_or_else(||invalid("Missing OpenVDB point positions"))?.count;
        if leaf.arrays.iter().any(|a|a.count!=count) {return Err(invalid("Inconsistent OpenVDB point attribute counts"));}
        let mut last=0;
        leaf.first=particles.len();
        particles.try_reserve(count).map_err(|_|invalid("Cannot allocate OpenVDB points"))?;
        for slot in 0..512 {
            let end=words.u32()? as usize;
            if end<last || end>count {return Err(invalid("Invalid OpenVDB point voxel offset"));}
            if is_on(active,slot) && end!=last {
                let position=at(leaf.origin,slot,3,1)?.map(|n|n as f32);
                particles.extend((last..end).map(|_|Particle{position,..Particle::default()}));
            }
            last=end;
        }
        if last!=count || particles.len()-leaf.first!=count {return Err(invalid("Invalid OpenVDB active point count"));}
        leaf.end=particles.len();
    }

    let mut order=Vec::new();
    for (col,pages) in headers.into_iter().enumerate() {
        let mut pages=pages.into_iter();
        let mut page=Cow::<[u8]>::Borrowed(&[]);
        let mut cursor=0;
        for leaf in &leaves {
            let Some((attribute,array))=leaf.attrs.get(col).zip(leaf.arrays.get(col)) else{continue;};
            let bytes=if array.paged {
                if array.bytes==0 {continue;}
                if cursor==page.len() {
                    let (stored,raw)=pages.next().ok_or_else(||invalid("Missing OpenVDB point page"))?;
                    let data=r.take(stored.unsigned_abs() as usize)?;
                    page=if stored>0 {point_unblosc(data,raw)?}else{Cow::Borrowed(data)};
                    cursor=0;
                }
                let end=cursor+array.bytes;
                let data=page.get(cursor..end).ok_or_else(||invalid("Truncated OpenVDB point attribute"))?;
                cursor=end;
                Cow::Borrowed(data)
            }else{
                let compressed=!array.uniform && r.u8()?!=0;
                let data=r.take(array.bytes)?;
                if compressed {point_unblosc(data,array.expected)?}else{Cow::Borrowed(data)}
            };
            if bytes.len()!=array.expected{return Err(invalid("Invalid OpenVDB point attribute size"));}
            let mut stream=Bytes(&bytes);
            for (i,p) in particles[leaf.first..leaf.end].iter_mut().enumerate() {
                if array.uniform {stream=Bytes(&bytes);}
                match attribute.name {
                    "P"=>{
                        let offset=attribute.vector(&mut stream)?;
                        for (x,dx) in p.position.iter_mut().zip(offset){*x+=dx;}
                    }
                    "U"=>p.flags=attribute.integer(&mut stream)?,
                    n if n==kind.velocity()=>p.velocity=attribute.vector(&mut stream)?,
                    "particles_life_secondary"=>p.life=attribute.real(&mut stream)?,
                    "baku_order"=>{
                        if order.is_empty(){order.resize(particles_count(&leaves),usize::MAX);}
                        order[leaf.first+i]=usize::try_from(attribute.integer(&mut stream)?).map_err(|_|invalid("Invalid particle index"))?;
                    }
                    n if AFFINE.contains(&n)=>p.affine[AFFINE.iter().position(|&a|a==n).unwrap()]=attribute.vector(&mut stream)?,
                    _=>break,
                }
            }
        }
    }
    if !order.is_empty() {
        for i in 0..order.len() {
            while order[i]!=i {
                let j=order[i];
                if j>=order.len() || order[j]==j {return Err(invalid("Invalid particle order permutation"));}
                order.swap(i,j);
                particles.swap(i,j);
            }
        }
    }
    Ok(particles)
}

fn particles_count(leaves:&[Leaf<'_>])->usize {leaves.last().map_or(0,|leaf|leaf.end)}

fn read_nodes(r:&mut Bytes<'_>,origin:[i32;3],bits:usize,span:i32,background:[f32;1],compression:u32,leaves:&mut Vec<[i32;3]>)->io::Result<()> {
    let mask_len=1<<(3*bits-3);
    let child=r.take(mask_len)?;
    let active=r.take(mask_len)?;
    Values::read(r,active,background,false,compression)?;
    for slot in set_bits(child) {
        let pos=at(origin,slot,bits,span)?;
        if bits==5 {read_nodes(r,pos,4,8,background,compression,leaves)?;}
        else {r.take(64)?;leaves.push(pos);}
    }
    Ok(())
}

fn point_unblosc(input:&[u8],expected:usize)->io::Result<Cow<'_,[u8]>> {
    let actual=u32::from_le_bytes(input.get(4..8).ok_or_else(||invalid("Truncated OpenVDB point Blosc buffer"))?.try_into().unwrap()) as usize;
    if actual==expected {return blosc(input,actual);}
    if actual!=128 || expected>actual{return Err(invalid("Invalid OpenVDB point Blosc data size"));}
    let mut data=blosc(input,actual)?.into_owned();
    data.truncate(expected);
    Ok(Cow::Owned(data))
}

struct Leaf<'a> {origin:[i32;3],attrs:std::rc::Rc<Vec<Attribute<'a>>>,arrays:Vec<Array>,first:usize,end:usize}
struct Array {bytes:usize,expected:usize,count:usize,uniform:bool,paged:bool}
#[derive(Clone,Copy)]
struct Attribute<'a> {name:&'a str,ty:&'a str,codec:&'a str}
impl Attribute<'_> {
    fn width(self)->io::Result<usize> {
        match (self.ty,self.codec) {
            ("int32"|"float","null")=>Ok(4),("int32"|"float","trnc")=>Ok(2),
            ("vec3s","null")=>Ok(12),("vec3s","trnc"|"fxpt16")=>Ok(6),("vec3s","fxpt8")=>Ok(3),
            _=>Err(invalid("Unsupported Mantaflow OpenVDB point attribute codec")),
        }
    }
    fn vector(self,r:&mut Bytes<'_>)->io::Result<[f32;3]> {
        Ok(match self.codec {
            "fxpt8"=>[r.u8()?,r.u8()?,r.u8()?].map(|x|f32::from(x)/255.-0.5),
            "fxpt16"=>[r.u16()?,r.u16()?,r.u16()?].map(|x|f32::from(x)/65535.-0.5),
            _=>r.value(self.codec=="trnc")?,
        })
    }
    fn integer(self,r:&mut Bytes<'_>)->io::Result<i32> {if self.codec=="trnc"{Ok(i32::from(r.u16()? as i16))}else{Ok(r.u32()? as i32)}}
    fn real(self,r:&mut Bytes<'_>)->io::Result<f32> {Ok(r.value::<1>(self.codec=="trnc")?[0])}
}

fn descriptor<'a>(r:&mut Bytes<'a>,max:usize)->io::Result<Vec<Attribute<'a>>> {
    let len=usize::try_from(r.i64()?).map_err(|_|invalid("Invalid OpenVDB point descriptor size"))?;
    if len>max || len<2 || len>r.0.len()/20 {return Err(invalid("Invalid OpenVDB point descriptor size"));}
    let mut attrs=Vec::with_capacity(len);
    for _ in 0..len {attrs.push(Attribute{name:"",ty:r.text()?,codec:r.text()?});}
    for _ in 0..len {
        let name=r.text()?;
        let i=usize::try_from(r.i64()?).map_err(|_|invalid("Invalid OpenVDB point attribute index"))?;
        let a=attrs.get_mut(i).ok_or_else(||invalid("Invalid OpenVDB point attribute index"))?;
        if !a.name.is_empty(){return Err(invalid("Duplicate OpenVDB point attribute index"));}
        a.name=name;
    }
    if !attrs.iter().any(|a|a.name=="P") || !attrs.iter().any(|a|a.name=="U") {return Err(invalid("Missing Mantaflow OpenVDB point attributes"));}
    for _ in 0..r.i64()? {r.text()?;r.i64()?;}
    r.metadata()?;
    Ok(attrs)
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct PointKey(u128);

impl PointKey {
    const INDEX_BITS: u32 = 31;
    const SLOT_BITS: u32 = 9;

    fn new(cell: [i32; 3], index: usize) -> Self {
        // Preserve signed root order, then lexicographic child and leaf order,
        // then voxel slot and original particle order. Every field fits even
        // for coordinates saturated to the endpoints of i32.
        let [x,y,z] = cell.map(|v| (v as u32 ^ 0x8000_0000) as u128);
        let pack = |shift: u32, bits: u32| {
           let mask = (1u128 << bits) - 1u128;
            (((x >> shift) & mask) << (2 * bits))
                | (((y >> shift) & mask) << bits)
                | ((z >> shift) & mask)
        };
        let voxel = (pack(12,20) << 36) | (pack(7,5) << 21) | (pack(3,4) << 9) | pack(0,3);
        Self((voxel << Self::INDEX_BITS) | index as u128)
    }

    fn index(self) -> usize { (self.0 & ((1 << Self::INDEX_BITS) - 1)) as usize }
    fn slot(self) -> usize { ((self.0 >> Self::INDEX_BITS) & ((1 << Self::SLOT_BITS) - 1)) as usize }
    fn leaf(self) -> u128 { self.0 >> (Self::INDEX_BITS + Self::SLOT_BITS) }
}

fn particle_cell(p: &Particle) -> [i32; 3] {
    p.position.map(|v| (v+0.5).floor() as i32)
}

struct WriteLeaf<'a> {origin:[i32;3],keys:&'a [PointKey]}
impl WriteLeaf<'_> {
    fn mask(&self)->[u8;64] {
        let mut mask=[0;64];
        for &key in self.keys {let slot=key.slot();mask[slot/8]|=1<<(slot%8);}
        mask
    }
}
fn align(p:[i32;3],width:i32)->[i32;3] {p.map(|n|n & -width)}
fn string(out:&mut Vec<u8>,s:&str) {out.extend_from_slice(&(s.len() as u32).to_le_bytes());out.extend_from_slice(s.as_bytes());}
fn coord(out:&mut Vec<u8>,p:[i32;3]) {for n in p{out.extend_from_slice(&n.to_le_bytes());}}
fn string_meta(out:&mut Vec<u8>,name:&str,value:&str) {string(out,name);string(out,"string");string(out,value);}

#[test]
fn packed_keys_preserve_signed_tree_and_particle_order() {
    let coordinates = [i32::MIN,-4097,-4096,-129,-128,-9,-8,-1,0,7,8,127,128,4095,4096,i32::MAX];
    let mut rows: Vec<_> = coordinates.into_iter().flat_map(|x| coordinates.into_iter()
        .flat_map(move |y| coordinates.into_iter().map(move |z| [x,y,z])))
        .chain([[0;3],[-1;3],[i32::MAX;3]]).enumerate().collect();
    let expected = |&(i, p): &(usize, [i32;3])| {
        let align = |width| p.map(|n|n.div_euclid(width)*width);
        let [x,y,z] = p.map(|n|n.rem_euclid(8));
        (align(4096),align(128),align(8),x*64+y*8+z,i)
    };
    let mut packed: Vec<_> = rows.iter().map(|&(i,p)|PointKey::new(p,i)).collect();
    packed.sort_unstable();
    rows.sort_unstable_by_key(expected);
    assert!(packed.into_iter().map(|key|(key.index(),key.slot()))
        .eq(rows.iter().map(|row|(row.0,expected(row).3 as usize))));
}

#[derive(Clone,Copy,PartialEq,Eq)]
pub enum PointPrecision {Full,Half,Mini}

pub fn append_particles(out:&mut Vec<u8>,grid:PointCache,parts:&[Particle],dims:[usize;3],voxel:f32,precision:PointPrecision)->io::Result<()> {
    let (grids,contents)=archive_grids(out)?;
    let count_at=out.len()-contents.0.len()-4;
    let mut keys=Vec::with_capacity(parts.len());
    if parts.len()>i32::MAX as usize {return Err(invalid("Mantaflow point count exceeds i32"));}
    for (i,p) in parts.iter().enumerate() {
        if p.position.iter().any(|p|!p.is_finite()) {return Err(invalid("Nonfinite Mantaflow particle position"));}
        keys.push(PointKey::new(particle_cell(p),i));
    }
    keys.sort_unstable();
    let leaves:Vec<_>=keys.chunk_by(|a,b|a.leaf()==b.leaf())
        .map(|keys|WriteLeaf{origin:align(particle_cell(&parts[keys[0].index()]),8),keys}).collect();
    let root_count=leaves.chunk_by(|a,b|align(a.origin,4096)==align(b.origin,4096)).count() as u32;
    let original=out.len();
    string(out,grid.name());
    if precision==PointPrecision::Full {string(out,KIND);}else{string(out,"Tree_ptdataidx32_5_4_3_HalfFloat");}
    string(out,"");
    let offsets=out.len();out.extend_from_slice(&[0;24]);
    let begin=out.len();
    out.extend_from_slice(&2u32.to_le_bytes()); // Active-mask compression for internal tiles.
    out.extend_from_slice(&4u32.to_le_bytes());
    string_meta(out,"name",grid.name());
    string_meta(out,"class","unknown");
    string(out,"file_base_resolution");string(out,"vec3i");out.extend_from_slice(&12u32.to_le_bytes());coord(out,dims.map(|n|n as i32));
    string(out,"file_voxel_size");string(out,"float");out.extend_from_slice(&4u32.to_le_bytes());out.extend_from_slice(&voxel.to_le_bytes());
    string(out,"UniformScaleMap");
    let s=f64::from(voxel);
    for n in [s,s,s.recip(),(s*s).recip(),(2.*s).recip()] {for _ in 0..3 {out.extend_from_slice(&n.to_le_bytes());}}
    out.extend_from_slice(&1u32.to_le_bytes());
    out.extend_from_slice(&[0;8]); // Background and root tile count.
    out.extend_from_slice(&root_count.to_le_bytes());
    for root in leaves.chunk_by(|a,b|align(a.origin,4096)==align(b.origin,4096)) {
        let origin=align(root[0].origin,4096);
        coord(out,origin);
        let same=|a:&WriteLeaf<'_>,b:&WriteLeaf<'_>|align(a.origin,128)==align(b.origin,128);
        child_mask(out,origin,5,128,root.chunk_by(same).map(|leaves|align(leaves[0].origin,128)));
        for leaves in root.chunk_by(same) {
            let origin=align(leaves[0].origin,128);
            child_mask(out,origin,4,8,leaves.iter().map(|leaf|leaf.origin));
            for leaf in leaves {out.extend_from_slice(&leaf.mask());}
        }
    }
    let blocks=out.len();
    let cols=match grid {PointCache::Primary{apic:true}=>7,PointCache::Secondary=>5,_=>4};
    let half=precision!=PointPrecision::Full;
    let truncated=if half{"trnc"}else{"null"};
    let word=if half{2_u64}else{4};
    let position=if precision==PointPrecision::Mini {("fxpt8",3)}else{(truncated,3*word)};
    let scalar=matches!(grid,PointCache::Secondary);
    let attrs=[("P","vec3s",position.0,position.1),("U","int32",truncated,word),
        (grid.velocity(),"vec3s",truncated,3*word),("baku_order","int32","null",4),
        (if scalar{"particles_life_secondary"}else{AFFINE[0]},if scalar{"float"}else{"vec3s"},truncated,if scalar{word}else{3*word}),
        (AFFINE[1],"vec3s",truncated,3*word),(AFFINE[2],"vec3s",truncated,3*word)];
    let real=|out:&mut Vec<u8>,x:f32|if half{
        out.extend_from_slice(&half::f16::from_f32(x).to_bits().to_le_bytes());
    }else{
        out.extend_from_slice(&x.to_le_bytes());
    };
    if leaves.is_empty() {out.extend_from_slice(&0u16.to_le_bytes());}
    else {
        out.extend_from_slice(&((2*cols+4) as u16).to_le_bytes());
        for _ in &leaves {out.extend_from_slice(&u16::MAX.to_le_bytes());}
        out.push(1); // Shared descriptor, followed by every leaf's attribute headers.
        out.extend_from_slice(&(cols as u64).to_le_bytes());
        for &(_,ty,codec,_) in &attrs[..cols]{string(out,ty);string(out,codec);}
        let mut indices:Vec<_>=(0..cols).collect();
        indices.sort_unstable_by_key(|&i|attrs[i].0);
        for i in indices {string(out,attrs[i].0);out.extend_from_slice(&(i as u64).to_le_bytes());}
        out.extend_from_slice(&[0;12]); // Empty point group map and descriptor metadata.
        for leaf in &leaves {
            let n=leaf.keys.len();
            for &(_,_,_,width) in &attrs[..cols] {
                out.extend_from_slice(&(6+n as u64*width).to_le_bytes());
                out.extend_from_slice(&[8,0]); // Constant stride, raw nonuniform data.
                out.extend_from_slice(&(n as u32).to_le_bytes());
            }
        }
        for leaf in &leaves {
            out.extend_from_slice(&leaf.mask());
            out.extend_from_slice(&u16::MAX.to_le_bytes());
            let mut used=0;
            for slot in 0..512 {
                while used<leaf.keys.len() && leaf.keys[used].slot()==slot {used+=1;}
                out.extend_from_slice(&(used as u32).to_le_bytes());
            }
        }
        for col in 0..cols {for leaf in &leaves {
            out.push(0); // Attribute is not Blosc-compressed.
            for &key in leaf.keys {
                let i=key.index();
                let p=&parts[i];
                match col {
                    0=>for (p,c) in p.position.into_iter().zip(particle_cell(p)) {
                        let x=p-c as f32;
                        if precision==PointPrecision::Mini {out.push(((x+0.5).clamp(0.,1.)*255.) as u8);}
                        else{real(out,x);}
                    },
                    1 if half=>out.extend_from_slice(&(p.flags as i16).to_le_bytes()),
                    1=>out.extend_from_slice(&p.flags.to_le_bytes()),
                    2=>for x in p.velocity {real(out,x);},
                    3=>out.extend_from_slice(&(i as i32).to_le_bytes()),
                    4 if scalar=>real(out,p.life),
                    _=>for x in p.affine[col-4] {real(out,x);},
                }
            }
        }}
    }
    let end=out.len();
    for (i,offset) in [begin,blocks,end].into_iter().enumerate() {out[offsets+8*i..offsets+8*(i+1)].copy_from_slice(&(offset as i64).to_le_bytes());}
    out[count_at..count_at+4].copy_from_slice(&(grids+1).to_le_bytes());
    let hash=out[original..].iter().fold(0xcbf2_9ce4_8422_2325u64,|h,&b|(h^u64::from(b)).wrapping_mul(0x0100_0000_01b3));
    let tail=format!("{:012X}",hash&0xffff_ffff_ffff);
    out[45..57].copy_from_slice(tail.as_bytes());
    Ok(())
}

fn child_mask(out:&mut Vec<u8>,origin:[i32;3],bits:usize,span:i32,children:impl Iterator<Item=[i32;3]>) {
    let len=1<<(3*bits-3);
    let start=out.len();
    out.resize(start+2*len+1,0); // Child mask, value mask, background-only indicator.
    for pos in children {
        let [x,y,z]=std::array::from_fn(|i|((pos[i]-origin[i])/span) as usize);
        let off=(x<<(2*bits))|(y<<bits)|z;
        out[start+off/8]|=1<<(off%8);
    }
}
