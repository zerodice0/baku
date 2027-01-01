use super::{Edit, Handle, Key, NativeEngine, Result, ShimError, Value, edit::write_uint};
use ba_blend::{hair::particle_cloth_rest::{EmissionFrames, HairKey, Strand, rest_keys}, mesh::Mesh};
use glam::{Mat4, Vec2, Vec3};

#[path = "particle_brush.rs"]
mod brush;

#[path = "transform/particle.rs"]
mod transform;

const GLOBAL: i64 = 1 << 1;
const DONE: i64 = 1 << 9;
const EDITED: i64 = 1 << 11;
const SELECT: i64 = 1;
const HIDE: i64 = 4;
const WORLD: i64 = 8;

#[derive(Clone, Copy, PartialEq)]
struct KeyData {
    co: Vec3,
    time: f32,
    weight: f32,
    flags: i64,
}

#[derive(Clone, Copy)]
struct Row {
    start: usize,
    len: usize,
    old_index: usize,
    address: u64,
    old_len: usize,
    face: i64,
    cached_face: i64,
    fuv: [f32; 4],
    face_offset: f32,
    size: f32,
    initial_position: Option<Vec3>,
    hidden: bool,
    removed: bool,
}

struct Hair {
    rows: Vec<Row>,
    keys: Vec<KeyData>,
    offsets_changed: bool,
    use_cached_faces: bool,
}

fn sample(keys: &[KeyData], time: f32, b_spline: bool) -> Vec3 {
    if keys.len() < 2 { return keys.first().map_or(Vec3::ZERO, |p| p.co); }
    let i = keys.partition_point(|p| p.time < time).clamp(1, keys.len() - 1);
    let [a, b, c, d] = [i.saturating_sub(2), i - 1, i, (i + 1).min(keys.len() - 1)].map(|i| keys[i]);
    let x = if c.time == b.time { 0. } else { ((time - b.time) / (c.time - b.time)).clamp(0., 1.) };
    let x2 = x * x;
    let x3 = x2 * x;
    let w = if b_spline {
        [-(1./6.) * x3 + 0.5*x2 - 0.5*x + 1./6., 0.5*x3 - x2 + 2./3.,
         -0.5*x3 + 0.5*x2 + 0.5*x + 1./6., x3 / 6.]
    } else {
        let f = 0.71;
        [-f*x3 + 2.*f*x2 - f*x, (2.-f)*x3 + (f-3.)*x2 + 1.,
         (f-2.)*x3 + (3.-2.*f)*x2 + f*x, f*x3 - f*x2]
    };
    a.co*w[0] + b.co*w[1] + c.co*w[2] + d.co*w[3]
}

fn flags(key: &mut KeyData, set: bool) { key.flags = (key.flags & !SELECT) | i64::from(set); }
fn length(keys: &[KeyData]) -> f32 { keys.windows(2).map(|w| w[0].co.distance(w[1].co)).sum() }
fn selected(key: &KeyData) -> bool { key.flags & (SELECT | HIDE) == SELECT }
fn selected_for_mode(keys: &[KeyData], mode: i64) -> bool {
    match mode {
        2 => keys.iter().any(selected),
        4 => keys.last().is_some_and(selected),
        _ => false,
    }
}

fn trim(keys: &mut [KeyData], fraction: f32, spline: bool, scratch: &mut Vec<Vec3>) {
    if keys.len() < 2 { return; }
    let start = keys[0].time;
    let interval = (keys[keys.len()-1].time - start) * fraction / (keys.len()-1) as f32;
    scratch.clear();
    scratch.extend((1..keys.len()).map(|i| sample(keys, start + i as f32 * interval, spline)));
    for (key, &p) in keys[1..].iter_mut().zip(scratch.iter()) { key.co = p; }
}

fn reflect_x(p: Vec3) -> Vec3 { Vec3::new(-p.x,p.y,p.z) }

fn roots_by_x(hair:&Hair, frames:&[([Vec3;3],Vec3)], selected_only:bool) -> Vec<(usize,Vec3)> {
    let mut roots=hair.rows.iter().zip(frames).enumerate().filter_map(|(i,(row,&frame))| {
        let keys=hair.coordinates(row);
        if selected_only && (row.hidden || !keys.iter().any(selected)) {return None;}
        keys.first().map(|key|(i,to_world(Mat4::IDENTITY,frame).transform_point3(key.co)))
    }).collect::<Vec<_>>();
    roots.sort_unstable_by(|a,b|a.1.x.total_cmp(&b.1.x).then(a.0.cmp(&b.0)));
    roots
}

fn mirrored_rows(hair:&Hair, frames:&[([Vec3;3],Vec3)]) -> Vec<Option<usize>> {
    let roots=roots_by_x(hair,frames,false);
    let mut result=vec![None;hair.rows.len()];
    for &(i,point) in &roots {
        let p=reflect_x(point);
        let start=roots.partition_point(|(_,v)|v.x < p.x-0.0002);
        let nearest=roots[start..].iter().take_while(|(_,v)|v.x<=p.x+0.0002)
            .min_by(|a,b|p.distance_squared(a.1).total_cmp(&p.distance_squared(b.1)))
            .filter(|(j,v)|*j!=i && p.distance_squared(*v)<=0.0002_f32.powi(2));
        result[i]=nearest.map(|(j,_)|*j);
    }
    for i in 0..result.len() {
        if let Some(j)=result[i] {
            if j!=0 && result[j]!=Some(i) {result[i]=None;}
        }
    }
    result
}

fn remove_doubles(hair:&mut Hair, mut roots:Vec<(usize,Vec3)>, threshold:f32) {
    let threshold_squared=threshold*threshold;
    loop {
        let mut removed=false;
        for &(i,p) in &roots {
            let first=roots.partition_point(|(_,q)|q.x<p.x-threshold);
            let mut nearest=[(f32::INFINITY,usize::MAX);10];
            for &(j,q) in roots[first..].iter().take_while(|(_,q)|q.x<=p.x+threshold) {
                let d=p.distance_squared(q);
                if d>=threshold_squared {continue;}
                let insertion=nearest.partition_point(|&(old,index)| old<d || old==d && index<=j);
                if insertion<nearest.len() {
                    let last=nearest.len()-1;
                    nearest.copy_within(insertion..last,insertion+1);
                    nearest[insertion]=(d,j);
                }
            }
            if nearest.iter().any(|&(d,j)|d<threshold_squared&&j>i) {
                hair.rows[i].removed=true;
                removed=true;
            }
        }
        if !removed {break;}
        roots.retain(|&(i,_)|!hair.rows[i].removed);
    }
}

fn scale(keys: &mut [KeyData], factor: f32) {
    if let Some(root) = keys.first().map(|k| k.co) {
        for key in keys.iter_mut().skip(1) { key.co = root + (key.co - root) * factor; }
    }
}

impl Hair {
    fn read(ps: Value<'_>) -> Self {
        let mut hair = Self { rows: Vec::with_capacity(ps.int("totpart").max(0) as usize), keys: Vec::new(), offsets_changed: false,
            use_cached_faces: ps.follow("part").is_some_and(|p|p.int("use_modifier_stack")!=0) };
        for (index, row) in ps.array("particles").take(ps.int("totpart").max(0) as usize).enumerate() {
            let start = hair.keys.len();
            hair.keys.extend(row.array("hair").take(row.int("totkey").max(0) as usize).map(|key| KeyData {
                co: Vec3::from_array(key.floats("co")), time: key.float("time"), weight: key.float("weight"), flags: key.int("editflag"),
            }));
            let len = hair.keys.len() - start;
            hair.rows.push(Row { start, len, old_len: len, old_index: index, address: row.ptr("hair"), face: row.int("num"),
                cached_face: row.int("num_dmcache"), fuv: row.floats("fuv"), face_offset:row.float("foffset"),size: row.float("size"),
                initial_position: None, hidden: len > 0 && hair.keys[start..].iter().all(|k| k.flags & HIDE != 0), removed: false });
        }
        hair
    }
    fn generated(strands: Vec<Strand>) -> Self {
        let mut hair = Self { rows: Vec::with_capacity(strands.len()), keys: Vec::new(), offsets_changed: true, use_cached_faces: false };
        for strand in strands {
            let start = hair.keys.len();
            hair.keys.extend(strand.keys.into_iter().map(|k| KeyData { co: Vec3::from_array(k.co), time: k.time, weight: k.weight, flags: WORLD }));
            hair.rows.push(Row { start, len: hair.keys.len() - start, old_len: 0, old_index: usize::MAX, address: 0,
                face: strand.face as i64, cached_face: -1, fuv: strand.fuv, face_offset:0.,size: strand.size,
                initial_position: None, hidden: false, removed: false });
        }
        hair
    }
    fn roots(&self, emitter: &EditEmitter, from_vert: bool) -> Result<Vec<([Vec3; 3], Vec3)>> {
        let frames=emitter.frames(from_vert).ok_or_else(||ShimError::invalid("invalid particle emitter geometry"))?;
        self.rows.iter().map(|row|{
            let face=(if self.use_cached_faces && row.cached_face>=0 {row.cached_face}else{row.face}).max(0) as usize;
            frames.frame(face,&row.fuv).map(|(axes,co,_)|(axes.map(Vec3::from_array),Vec3::from_array(co)))
                .ok_or_else(||ShimError::invalid("invalid particle emitter face"))
        }).collect()
    }
    fn coordinates(&self, row: &Row) -> &[KeyData] { &self.keys[row.start..row.start + row.len] }
    fn write(&self, e: &mut Edit<'_>, system: Key, flags: i64) -> Result<()> {
        self.write_from(e,system,flags,None)
    }

    fn write_from(&self, e: &mut Edit<'_>, system: Key, flags: i64, source: Option<Key>) -> Result<()> {
        let ps = e.value(system)?;
        let owner = system.owner;
        let old_array = ps.ptr("particles");
        let n = self.rows.iter().filter(|row| !row.removed).count();
        let header = e.file.header();
        let dna = e.file.dna();
        let row_id = dna.find("ParticleData").ok_or_else(|| ShimError::missing("ParticleData schema"))?;
        let row_size = dna.structure(row_id).ok_or_else(|| ShimError::missing("ParticleData schema"))?.size;
        let key_id = dna.find("HairKey").ok_or_else(|| ShimError::missing("HairKey schema"))?;
        let key_size = dna.structure(key_id).ok_or_else(|| ShimError::missing("HairKey schema"))?.size;
        let original_system = source.map(|key|e.value(key)).transpose()?.unwrap_or(ps);
        let old_payload = original_system.data("particles").unwrap_or_default();
        let size_for=|ty:&str|dna.find(ty).and_then(|id|dna.structure(id)).map(|s|s.size)
            .ok_or_else(||ShimError::missing(ty));
        let copied_runtime=if source.is_some() {
            let mut arrays=[None;2];
            for (field,ty,i) in [("keys","ParticleKey",0),("boid","BoidParticle",1)] {
                let Some(ptr)=original_system.array("particles").map(|p|p.ptr(field)).find(|&p|p!=0) else {continue;};
                let stride=size_for(ty)?;
                let source_count=if i==0 {
                    original_system.array("particles").try_fold(0usize,|sum,p|
                        sum.checked_add(p.int("totkey").max(0) as usize))
                        .ok_or_else(||ShimError::range("particle key count"))?
                } else {self.rows.len()};
                let count=source_count.checked_mul(stride).ok_or_else(||ShimError::range("particle runtime data size"))?;
                if count==0 {continue;}
                let block=e.add(owner,ty,source_count)?;
                let bytes=e.bytes_mut(block)?;
                if let Some(raw)=original_system.local_payload(ptr).and_then(|d|d.get(..count)){
                    bytes.copy_from_slice(raw);
                } else {
                    let mut offset=0;
                    for p in original_system.array("particles") {
                        let len=if i==0 {p.int("totkey").max(0) as usize*stride}else{stride};
                        if len==0 {continue;}
                        let raw=p.data(field).and_then(|v|v.get(..len))
                            .ok_or_else(||ShimError::missing(format!("resident particle {field}")))?;
                        bytes[offset..offset+len].copy_from_slice(raw);
                        offset+=len;
                    }
                }
                if i==1 {
                    let id=dna.find(ty).ok_or_else(||ShimError::missing(ty))?;
                    let ground=dna.field(id,"ground").ok_or_else(||ShimError::missing("boid ground pointer"))?;
                    for row in bytes.chunks_exact_mut(stride) {
                        row[ground.offset..ground.offset+ground.size].fill(0);
                    }
                }
                arrays[i]=Some((block.old,stride));
            }
            arrays
        }else{[None;2]};
        let needs_rows = self.offsets_changed || self.rows.iter().any(|row| row.removed);
        let rows = if needs_rows {
            if n == 0 { None } else { Some(e.add(owner, "ParticleData", n)?) }
        } else {
            (old_array != 0).then(|| Key::data(owner, old_array))
        };
        let mut next = 0;
        let mut resident_key_offset=0;
        let mut source_rows=original_system.array("particles");
        for row in &self.rows {
            let old_keys = (row.address != 0).then(|| Key::data(owner, row.address));
            if row.removed {
                if let Some(old) = old_keys { e.delete(old)?; }
                continue;
            }
            let Some(rows) = rows else { continue; };
            let original = row.old_index.checked_mul(row_size).and_then(|start| start.checked_add(row_size).and_then(|end| old_payload.get(start..end)));
            if needs_rows {
                if let Some(original) = original {
                    e.bytes_mut(rows)?[next*row_size..(next+1)*row_size].copy_from_slice(original);
                    if source.is_some() {
                        let src=source_rows.next().ok_or_else(||ShimError::missing("source particle row"))?;
                        let count=src.int("totkey").max(0) as usize;
                        for (i,name) in ["keys","boid"].into_iter().enumerate() {
                            let field=dna.field(row_id,name).ok_or_else(||ShimError::missing(name))?;
                            let start=next*row_size+field.offset;
                            let pointer=if i==0 && count==0 {0}else{
                                copied_runtime[i].map_or(0,|(ptr,stride)|ptr+((if i==0 {resident_key_offset}else{next})*stride) as u64)
                            };
                            write_uint(header.endian,&mut e.bytes_mut(rows)?[start..start+field.size],pointer)?;
                        }
                        resident_key_offset+=count;
                    }
                }
            }
            let source = ps.local_payload(row.address).unwrap_or_default();
            let replaces_keys = row.old_len != row.len || (row.address == 0 && row.len != 0);
            let new_keys = if replaces_keys {
                if let Some(old) = old_keys { e.delete(old)?; }
                if row.len == 0 { None } else { Some(e.add(owner, "HairKey", row.len)?) }
            } else { old_keys };
            let at = |ty, name: &str| dna.field(ty, name).map(|f| (f.offset, f.size)).ok_or_else(|| ShimError::missing(name));
            let write = |dst: &mut [u8], base: usize, offset: (usize,usize), val: u64| {
                write_uint(header.endian, &mut dst[base+offset.0..base+offset.0+offset.1], val)
            };
            if let Some(new_keys) = new_keys {
                let co = at(key_id, "co")?.0;
                let time = at(key_id, "time")?;
                let weight = at(key_id, "weight")?;
                let flag_off = at(key_id, "editflag")?;
                for (i, key) in self.coordinates(row).iter().enumerate() {
                    let mut raw = [0u8; 22];
                    for (j, v) in key.co.to_array().into_iter().enumerate() { write(&mut raw, 0, (j*4,4), u64::from(v.to_bits()))?; }
                    write(&mut raw, 0, (12,4), u64::from(key.time.to_bits()))?;
                    write(&mut raw, 0, (16,4), u64::from(key.weight.to_bits()))?;
                    write(&mut raw, 0, (20,2), key.flags as u64)?;
                    let base = i * key_size;
                    for (addr, src) in [(co, &raw[..12]), (time.0, &raw[12..16]), (weight.0, &raw[16..20]), (flag_off.0, &raw[20..])] {
                        let range = base+addr..base+addr+src.len();
                        if replaces_keys || source.get(range.clone()) != Some(src) { e.bytes_mut(new_keys)?[range].copy_from_slice(src); }
                    }
                }
            }
            let base = next * row_size;
            let geometry_changed = original.is_none_or(|src| {
                let read = |field: &str| dna.field(row_id, field).map(|field| &src[field.offset..field.offset+field.size]);
                let bytes = |n: u32| match header.endian { ba_blend::Endian::Little => n.to_le_bytes(), ba_blend::Endian::Big => n.to_be_bytes() };
                read("num") != Some(bytes(row.face as u32).as_slice())
                    || read("num_dmcache") != Some(bytes(row.cached_face as u32).as_slice())
                    || read("foffset") != Some(bytes(row.face_offset.to_bits()).as_slice())
                    || read("fuv").is_none_or(|stored| !stored.chunks_exact(4).zip(row.fuv).all(|(a,b)| a == bytes(b.to_bits())))
            });
            if needs_rows || replaces_keys || geometry_changed {
                let keyed=copied_runtime[0].is_some() && row.len==0;
                let out = e.bytes_mut(rows)?;
                for (field, val) in [("hair", new_keys.map_or(0, |k| k.old)), ("num", row.face as u32 as u64),
                    ("num_dmcache", row.cached_face as u32 as u64), ("totkey", row.len as u64),
                    ("size", u64::from(row.size.to_bits())), ("foffset",u64::from(row.face_offset.to_bits()))] {
                    if field!="totkey" || !keyed {write(out, base, at(row_id, field)?, val)?;}
                }
                let off = at(row_id, "fuv")?.0;
                for (i, v) in row.fuv.into_iter().enumerate() { write(out, base, (off + i*4, 4), u64::from(v.to_bits()))?; }
                if let Some(position) = row.initial_position {
                    let off = at(row_id, "state")?.0;
                    let state_id = dna.find("ParticleKey").ok_or_else(|| ShimError::missing("ParticleKey schema"))?;
                    let off = off + at(state_id, "co")?.0;
                    for (i, v) in position.to_array().into_iter().enumerate() {
                        write(out, base, (off + i * 4, 4), u64::from(v.to_bits()))?;
                    }
                }
            }
            next += 1;
        }
        if needs_rows {
            e.ptr(system, "particles", rows.map_or(0, |k| k.old))?;
            e.int(system, "totpart", n as i64)?;
            if old_array != 0 { e.delete(Key::data(owner, old_array))?; }
            let child = ps.ptr("child");
            if child != 0 {
                e.delete(Key::data(owner, child))?;
                e.ptr(system, "child", 0)?;
                e.int(system, "totchild", 0)?;
            }
        }
        if ps.int("flag") != flags { e.int(system, "flag", flags)?; }
        Ok(())
    }
}

fn copy_particle_record(edit: &mut Edit<'_>, owner: u64, source: Value<'_>) -> Result<Key> {
    let key = edit.add(owner, source.ty(), 1)?;
    edit.bytes_mut(key)?.copy_from_slice(source.bytes());
    Ok(key)
}

fn copy_particle_caches(edit: &mut Edit<'_>, source: Value<'_>, target: Key) -> Result<u64> {
    // A normal system copy uses BKE_ptcache_copy_list without COPY_CACHES.
    let mut first = 0;
    for cache in source.list("ptcaches") {
        let key = copy_particle_record(edit, target.owner, cache)?;
        if first == 0 { first = key.old; }
        for field in ["next", "prev", "cached_frames", "mem_cache.first", "mem_cache.last", "edit", "free_edit"] {
            if cache.field(field).is_some() { edit.ptr(key, field, 0)?; }
        }
        for field in ["cached_frames_len", "simframe"] {
            if cache.field(field).is_some() { edit.int(key, field, 0)?; }
        }
        edit.int(key, "flag", cache.int("flag") & ((1 << 6) | (1 << 9) | (1 << 11)))?;
        edit.push(target, "ptcaches", key)?;
    }
    Ok(first)
}

fn copy_hair_cloth(edit: &mut Edit<'_>, cloth: Value<'_>, system: Key, cache: u64) -> Result<Key> {
    let dst = copy_particle_record(edit, system.owner, cloth)?;
    for field in ["modifier.next", "modifier.prev", "modifier.runtime", "modifier.error",
        "clothObject", "hairdata", "solver_result", "ptcaches.first", "ptcaches.last"] {
        if cloth.field(field).is_some() { edit.ptr(dst, field, 0)?; }
    }
    edit.int(dst, "modifier.flag", cloth.int("modifier.flag") & !(1 << 1))?;
    copy_particle_caches(edit, cloth, dst)?;
    edit.ptr(dst, "point_cache", cache)?;
    if let Some(sim) = cloth.follow("sim_parms") {
        let key = copy_particle_record(edit, system.owner, sim)?;
        edit.ptr(key, "cache", 0)?;
        let weights = sim.follow("effector_weights")
            .map(|w| copy_particle_record(edit, system.owner, w))
            .transpose()?;
        edit.ptr(key, "effector_weights", weights.map_or(0, Key::old))?;
        edit.ptr(dst, "sim_parms", key.old)?;
    } else {
        edit.ptr(dst, "sim_parms", 0)?;
    }
    if let Some(coll) = cloth.follow("coll_parms") {
        let key = copy_particle_record(edit, system.owner, coll)?;
        edit.ptr(key, "collision_list", 0)?;
        edit.ptr(dst, "coll_parms", key.old)?;
    } else {
        edit.ptr(dst, "coll_parms", 0)?;
    }
    Ok(dst)
}

fn to_world(m: Mat4, (axes, root): ([Vec3; 3], Vec3)) -> Mat4 {
    m * Mat4::from_cols(axes[0].extend(0.), axes[1].extend(0.), axes[2].extend(0.), root.extend(1.))
}

const ORIGINAL_FACE:&str=".particle_original_face";
pub(crate) const PARTICLE_ORIGINAL_SPACE:&str=".particle_original_space";
type TessFace=(usize,[u32;4],usize);

fn mark_emitter_faces(mesh:&mut Mesh)->Option<()> {
    use ba_blend::mesh::{Float2Attribute,MeshDomain};
    let mut uv=vec![[0.;2];mesh.corner_verts.len()];
    let unit=[[0.,0.],[1.,0.],[1.,1.],[0.,1.]];
    for (face,range) in mesh.face_offsets.windows(2).enumerate() {
        let row=uv.get_mut(range[0] as usize..range[1] as usize)?;
        if row.len()<=4 {row.copy_from_slice(&unit[..row.len()]);continue;}
        let vertices=mesh.face_verts(face)?;
        let origin=Vec3::from_array(*mesh.positions.get(vertices[0] as usize)?);
        let mut normal=Vec3::ZERO;
        for pair in vertices[1..].windows(2) {
            let [a,b]=[Vec3::from_array(*mesh.positions.get(pair[0] as usize)?),
                Vec3::from_array(*mesh.positions.get(pair[1] as usize)?)];
            normal+=(a-origin).cross(b-origin);
        }
        let axis=normal.abs().max_position();
        let plane=[(axis+1)%3,(axis+2)%3];
        let (mut min,mut max)=(Vec2::splat(f32::INFINITY),Vec2::splat(f32::NEG_INFINITY));
        for (uv,&vertex) in row.iter_mut().zip(vertices) {
            let p=mesh.positions[vertex as usize];
            let p=Vec2::new(p[plane[0]],p[plane[1]]);
            *uv=p.to_array();min=min.min(p);max=max.max(p);
        }
        let span=(max-min).max(Vec2::splat(1e-9));
        for uv in row {*uv=((Vec2::from_array(*uv)-min)/span).to_array();}
    }
    let ids=(0..mesh.face_count()).map(|i|[((i+1)&0xffff) as f32,((i+1)>>16) as f32]).collect::<Vec<_>>();
    mesh.float2_attributes.push(Float2Attribute{name:ORIGINAL_FACE.into(),domain:MeshDomain::Face,values:ids.into()});
    mesh.float2_attributes.push(Float2Attribute{name:PARTICLE_ORIGINAL_SPACE.into(),domain:MeshDomain::Corner,values:uv.into()});
    Some(())
}

struct MappedEmitter {
    mesh:Mesh,
    paths:Vec<Vec<usize>>,
    faces:Vec<TessFace>,
    base_faces:Vec<TessFace>,
    base_space:std::sync::Arc<Vec<[f32;2]>>,
    corner_space:std::sync::Arc<Vec<[f32;2]>>,
}

impl MappedEmitter {
    fn new(mesh:Mesh,base_faces:Vec<TessFace>,base_space:std::sync::Arc<Vec<[f32;2]>>,count:usize)->Option<Self>{
        use ba_blend::hair::particle_cloth_rest::emitter_face_corners;
        let ids=&mesh.float2_attributes.iter().find(|a|a.name==ORIGINAL_FACE)?.values;
        let faces=emitter_face_corners(&mesh)?;
        let mut paths=vec![Vec::new();count];
        for (i,&(poly,_,_)) in faces.iter().enumerate(){
            let Some(&[lo,hi])=ids.get(poly)else{continue;};
            let Some(origin)=((lo as usize)|((hi as usize)<<16)).checked_sub(1)else{continue;};
            if let Some(path)=paths.get_mut(origin){path.push(i);}
        }
        let corner_space=mesh.float2_attributes.iter().find(|a|a.name==PARTICLE_ORIGINAL_SPACE)?.values.clone();
        Some(Self{mesh,paths,faces,base_faces,base_space,corner_space})
    }

    fn map(&self,face:usize,weights:[f32;4])->Option<(usize,[f32;4])>{
        use super::nested::curves_particles::{quad_weights,triangle_weights};
        let &(poly,corners,count)=self.base_faces.get(face)?;
        let mut point=Vec2::ZERO;
        for i in 0..count {
            point+=Vec2::from_array(*self.base_space.get(corners[i] as usize)?)*weights[i];
        }
        let inside=|[a,b,c]:[Vec2;3]|{
            let side=|(a,b):(Vec2,Vec2)|(b-a).perp_dot(point-a);
            let signs=[side((a,b)),side((b,c)),side((c,a))];
            (b-a).perp_dot(c-a).abs()>f32::EPSILON
                && (signs.iter().all(|&v|v>=-1e-6)||signs.iter().all(|&v|v<=1e-6))
        };
        for &index in self.paths.get(poly)? {
            let (_,corners,count)=self.faces[index];
            let mut positions=[Vec2::ZERO;4];
            for i in 0..count {positions[i]=Vec2::from_array(*self.corner_space.get(corners[i] as usize)?);}
            if inside([positions[0],positions[1],positions[2]]) || count==4 && inside([positions[0],positions[2],positions[3]]) {
                let p=positions.map(|p|p.extend(0.));
                let weights=if count==4 {quad_weights(p,point.extend(0.))}
                    else{triangle_weights([p[0],p[1],p[2]],point.extend(0.),(p[1]-p[0]).cross(p[2]-p[0]).normalize_or_zero())};
                return Some((index,weights));
            }
        }
        None
    }
}

struct EditEmitter {
    mesh: Mesh,
    mapping: Option<MappedEmitter>,
    derived: bool,
}

impl std::ops::Deref for EditEmitter {
    type Target=Mesh;
    fn deref(&self)->&Mesh {&self.mesh}
}

struct EditFrames<'a> {
    base:EmissionFrames<'a>,
    derived:Option<(&'a MappedEmitter,EmissionFrames<'a>)>,
}

impl EditFrames<'_> {
    fn frame(&self,face:usize,weights:&[f32;4])->Option<([[f32;3];3],[f32;3],[u32;4])> {
        if let Some((mapping,frames))=&self.derived
            && let Some((face,weights))=mapping.map(face,*weights)
        {
            return frames.frame(face,&weights);
        }
        self.base.frame(face,weights)
    }
}

impl EditEmitter {
    fn frames(&self,from_vertex:bool)->Option<EditFrames<'_>> {
        let derived=self.mapping.as_ref().filter(|_|!from_vertex)
            .and_then(|m|Some((m,EmissionFrames::new(&m.mesh,false)?)));
        Some(EditFrames{base:EmissionFrames::new(&self.mesh,from_vertex)?,derived})
    }

    fn cache_face(&self,face:usize,fuv:[f32;4])->i64 {
        if self.mesh.face_count()==0 {-1}
        else if self.derived {-2}
        else if let Some(map)=&self.mapping {map.map(face,fuv).map_or(-1,|(index,_)|index as i64)}
        else {face as i64}
    }
}

struct Surface {
    vertices: Vec<[f64; 3]>,
    faces: Vec<([usize; 4], usize)>,
    map: Vec<usize>,
    tree: super::geom::TriBvh,
}

impl Surface {
    fn new(mesh: &Mesh, matrix: Mat4) -> Option<Self> {
        use ba_blend::hair::particle_cloth_rest::emitter_face_vertices;
        let faces = emitter_face_vertices(mesh)?;
        let vertices: Vec<_> = mesh.positions.iter().map(|p| matrix.transform_point3(Vec3::from_array(*p)).as_dvec3().to_array()).collect();
        let mut triangles = Vec::with_capacity(faces.len());
        let mut map = Vec::with_capacity(faces.len());
        for (i, &(v, n)) in faces.iter().enumerate() {
            triangles.push([v[0] as u32, v[1] as u32, v[2] as u32]);
            map.push(i);
            if n == 4 {
                triangles.push([v[0] as u32, v[2] as u32, v[3] as u32]);
                map.push(i);
            }
        }
        let tree = super::geom::TriBvh::build(&vertices,&triangles);
        (!map.is_empty()).then_some(Self { vertices, faces, map, tree })
    }

    fn resolve(&self, hit: usize, point: Vec3) -> (usize,[f32;4]) {
        use super::nested::curves_particles::{quad_weights, triangle_weights};
        let index = self.map[hit];
        let (face,n) = self.faces[index];
        let v = face.map(|i| Vec3::from_array(self.vertices[i].map(|v| v as f32)));
        let weights = if n == 4 { quad_weights(v,point) } else {
            let normal = (v[1]-v[0]).cross(v[2]-v[0]).normalize_or_zero();
            triangle_weights([v[0],v[1],v[2]],point,normal)
        };
        (index, weights)
    }

    fn normal(&self, triangle: u32) -> Vec3 {
        let Some([a,b,c]) = self.tree.triangle(triangle) else {return Vec3::ZERO;};
        let [a,b,c] = [a,b,c].map(|p|Vec3::from_array(p.map(|x|x as f32)));
        (b-a).cross(c-a).normalize_or_zero()
    }

    fn mirrored_face(&self, row: Row) -> Option<(usize,[f32;4])> {
        let &(old,n) = self.faces.get(row.face as usize)?;
        let xyz = |v:usize| Vec3::from_array(self.vertices[v].map(|v| v as f32));
        let center = old[..n].iter().fold(Vec3::ZERO, |p,&v| p+xyz(v)) / n as f32;
        let (_, face, _) = self.closest(reflect_x(center))?;
        let (new,m) = self.faces[face];
        if m != n { return None; }
        for rotation in 0..n {
            let reversed = |i| (rotation+n-i)%n;
            if (0..n).all(|i| xyz(new[reversed(i)]).distance_squared(reflect_x(xyz(old[i]))) <= 0.0002_f32.powi(2)) {
                let mut weights = [0.;4];
                for i in 0..n { weights[reversed(i)] = row.fuv[i]; }
                return Some((face,weights));
            }
        }
        None
    }

    fn ray(&self, start: Vec3, end: Vec3) -> Option<(Vec3,Vec3,usize,[f32;4])> {
        let delta = (end-start).as_dvec3();
        let len = delta.length();
        if len == 0. { return None; }
        let hit = self.tree.raycast(start.as_dvec3().to_array(),(delta/len).to_array(),len)?;
        let point = Vec3::from_array(hit.point.map(|v|v as f32));
        let (face,uv) = self.resolve(hit.triangle as usize,point);
        Some((point,Vec3::from_array(hit.normal.map(|v|v as f32)),face,uv))
    }

    fn closest(&self, point: Vec3) -> Option<(Vec3,usize,[f32;4])> {
        let hit = self.tree.closest_point(point.as_dvec3().to_array())?;
        let p = Vec3::from_array(hit.point.map(|v| v as f32));
        let (face,weights) = self.resolve(hit.triangle as usize,p);
        Some((p,face,weights))
    }
}

impl NativeEngine {
    fn particle_hair_mesh(&self, system: Handle) -> Result<(Handle, EditEmitter)> {
        use crate::blend_bridge::{hair_edit_emitter,hair_emitter_topology_modifiers};
        let object=self.handle(Key::id(system.owner()))?;
        let mesh=self.ptr(object,"data")?.ok_or_else(||ShimError::missing("hair emitter mesh"))?;
        let mut base=self.mesh_read(mesh)?;
        let record=self.value(object)?;
        let modifier=record.list("modifiers").enumerate()
            .find(|(_,m)|m.ty()=="ParticleSystemModifierData" && m.ptr("psys")==system.old());
        let original=|mesh|Ok((object,EditEmitter{mesh,mapping:None,derived:false}));
        let Some((index,modifier))=modifier else {return original(base);};
        if index==0 && !record.follow("data").is_some_and(|v|v.ptr("key")!=0) {return original(base);}
        let settings=self.value(system)?.follow("part");
        let stack=settings.is_some_and(|p|p.int("use_modifier_stack")!=0);
        let from_vertex=settings.is_some_and(|p|p.int("from")==0);
        let topology=hair_emitter_topology_modifiers(self.document(),object.old(),modifier.old());
        let dir=self.doc.path.parent().unwrap_or_else(||std::path::Path::new("."));
        let evaluate=|base,use_stack|hair_edit_emitter(self.document(),base,object.old(),modifier.old(),use_stack,None,dir)
            .map_err(|error|ShimError::unsupported(format!("particle emitter: {error}")));
        if topology && !stack && !from_vertex && base.face_count()>0 {
            let count=base.face_count();
            mark_emitter_faces(&mut base).ok_or_else(||ShimError::invalid("invalid emitter corner topology"))?;
            let space=base.float2_attributes.last().unwrap().values.clone();
            let mesh=evaluate(base.clone(),false)?;
            let mapping=ba_blend::hair::particle_cloth_rest::emitter_face_corners(&mesh)
                .map(|faces|evaluate(base,true).map(|derived|MappedEmitter::new(derived,faces,space,count)))
                .transpose()?.flatten();
            Ok((object,EditEmitter{mesh,mapping,derived:false}))
        }else{
            let mesh=evaluate(base,stack)?;
            Ok((object,EditEmitter{mesh,mapping:None,derived:topology&&stack}))
        }
    }

    pub fn particle_edit_uses_hair(&self,object:Handle,system:Handle,scene:Handle)->Result<bool>{
        let ob=self.value(object)?;
        let ps=self.value(system)?;
        if !ps.follow("part").is_some_and(|p|p.int("type")==2) {
            return Ok(false);
        }
        let cache_count=ob.list("particlesystem").count()
            + usize::from(ob.ptr("soft")!=0)
            + ob.list("modifiers").filter(|m|m.ty()=="ClothModifierData").count();
        let ty=self.value(scene)?.follow("toolsettings").and_then(|v|v.field("particle")).map_or(0,|v|v.int("edittype"));
        let uses_hair=ps.int("flag")&4==0||!ps.follow("pointcache").is_some_and(|c|c.int("flag")&1!=0);
        // Memory cache edit points do not carry the evaluated particle modifier required by PE_poll.
        Ok((cache_count==1||ty==0)&&uses_hair&&ob.list("modifiers").any(|m|
            m.ty()=="ParticleSystemModifierData"&&m.ptr("psys")==system.old()&&m.int("modifier.mode")&1!=0))
    }

    pub fn set_particle_edit_mode(&mut self, object: Handle, enabled: bool) -> Result<()> {
        self.writable(object)?;
        self.transaction(|engine| {
            if enabled && let Some(system)=engine.active_particle_system(object)?
                && engine.particle_edit_uses_hair(object,system,engine.active_scene()?)?
            {
                engine.prepare_particle_hair(system)?;
                if engine.particle_edit_sessions.insert(system) { engine.deselect_generated_hair(system)?; }
            }
            engine.edit(|e| e.int(object.key, "mode", if enabled { 32 } else { 0 }))
        })
    }

    /// Blender regenerates hair that was never edited when a file loads, so its stored key
    /// selection does not reach the edit session.
    fn deselect_generated_hair(&mut self, system: Handle) -> Result<()> {
        let ps = self.value(system)?;
        let state = ps.int("flag");
        if state & (EDITED | GLOBAL) != 0 || !ps.follow("part").is_some_and(|p| p.int("type") == 2) { return Ok(()); }
        let mut hair = Hair::read(ps);
        if !hair.keys.iter().any(|k| k.flags & SELECT != 0) { return Ok(()); }
        for key in &mut hair.keys { flags(key, false); }
        self.edit(|e| hair.write(e, system.key, state))
    }

    fn prepare_particle_hair(&mut self, system: Handle) -> Result<()> {
        let ps = self.value(system)?;
        let flags = ps.int("flag");
        let part = ps.follow("part").ok_or_else(|| ShimError::missing("particle settings"))?;
        if part.int("type") != 2 || ps.ptr("particles") != 0 || flags & (EDITED | GLOBAL) != 0 { return Ok(()); }
        let count = part.int("totpart");
        // A finished system whose stored count differs from the settings is distributed again.
        if count == 0 || (flags & DONE != 0 && ps.int("totpart") == count) { return Ok(()); }
        let (object, mesh) = self.particle_hair_mesh(system)?;
        let strands = rest_keys(&mesh, ps, part).ok_or_else(|| ShimError::unsupported("particle emitter cannot generate hair keys"))?;
        let mut hair = Hair::generated(strands);
        let world = Mat4::from_cols_array(&self.object_world_matrix(object)?);
        let frames = hair.roots(&mesh, part.int("from") == 0)?;
        for (row, frame) in hair.rows.iter_mut().zip(frames) {
            row.cached_face=mesh.cache_face(row.face as usize,row.fuv);
            if let Some(tip) = hair.keys[row.start..row.start + row.len].last() {
                row.initial_position = Some(to_world(world, frame).transform_point3(tip.co));
            }
        }
        self.edit(|e| hair.write(e, system.key, flags | DONE))
    }

    pub fn clear_particle_hair_edits(&mut self, system: Handle) -> Result<()> {
        self.writable(system)?;
        self.edit(|e| {
            let ps = e.value(system.key)?;
            let old = ps.ptr("particles");
            if old != 0 && ps.follow("part").is_some_and(|p| p.int("type") == 2) {
                for row in ps.array("particles") {
                    let keys = row.ptr("hair");
                    if keys != 0 { e.delete(Key::data(system.owner(), keys))?; }
                }
                e.delete(Key::data(system.owner(), old))?;
                e.ptr(system.key, "particles", 0)?;
                e.int(system.key, "totpart", 0)?;
            }
            e.int(system.key, "flag", ps.int("flag") & !(EDITED | GLOBAL | DONE))
        })
    }

    pub fn particle_hair_selection_edit(&mut self, system: Handle, operation: &str, action: &str, random: &mut dyn FnMut() -> bool) -> Result<bool> {
        self.writable(system)?;
        self.prepare_particle_hair(system)?;
        let ps = self.value(system)?;
        let mut hair = Hair::read(ps);
        let mut changed = false;
        let within = |i: usize, n: usize| match operation { "ROOTS" => i == 0, "TIPS" => i + 1 == n, _ => true };
        let action = if action == "TOGGLE" {
            if hair.rows.iter().filter(|r| !r.hidden).any(|r| hair.coordinates(r).iter().enumerate().any(|(i,k)| within(i,r.len) && selected(k))) { "DESELECT" } else { "SELECT" }
        } else { action };
        let mut before = Vec::new();
        for row in &mut hair.rows {
            let keys = &mut hair.keys[row.start..row.start + row.len];
            if keys.is_empty() { continue; }
            if row.hidden && operation != "REVEAL" { continue; }
            let picked = keys.iter().any(selected);
            let random_row = if operation == "RANDOM_HAIR" { random() } else { false };
            if matches!(operation, "MORE" | "LESS") {
                before.clear();
                before.extend(keys.iter().map(|key| key.flags & SELECT != 0));
            }
            if operation == "REVEAL" && !row.hidden { continue; }
            if operation == "HIDE" && (picked == (action == "UNSELECTED")) { continue; }
            for (i, key) in keys.iter_mut().enumerate() {
                let old = key.flags;
                match operation {
                    "MORE" | "LESS" => {
                        let available = [i.checked_sub(1), (i + 1 < row.len).then_some(i + 1)];
                        if operation == "MORE" && available.into_iter().flatten().any(|j| before[j]) { flags(key, true); }
                        if operation == "LESS" && available.into_iter().flatten().any(|j| !before[j]) { flags(key, false); }
                    }
                    "LINKED" if picked => flags(key, true),
                    "HIDE" => { flags(key, false); key.flags |= HIDE; }
                    "REVEAL" => { key.flags &= !HIDE; flags(key, action == "SELECT"); }
                    "RANDOM_HAIR" => flags(key, random_row == (action == "SELECT")),
                    "RANDOM_POINTS" if old & HIDE == 0 => flags(key, random() == (action == "SELECT")),
                    "ROOTS" | "TIPS" | "ALL" if within(i, row.len) && old & HIDE == 0 => flags(key, match action {
                        "INVERT" => old & SELECT == 0, "SELECT" => true, _ => false,
                    }),
                    _ => {}
                }
                changed |= old != key.flags;
            }
        }
        let ps_flags = ps.int("flag");
        if changed { self.edit(|e| hair.write(e, system.key, ps_flags))?; }
        Ok(changed)
    }

    pub fn particle_hair_geometry_edit(&mut self, system: Handle, operation: &str, count: usize, factor: f32, strength: f32) -> Result<bool> {
        self.writable(system)?;
        self.prepare_particle_hair(system)?;
        let ps = self.value(system)?;
        let ps_flags = ps.int("flag");
        let part = ps.follow("part").ok_or_else(|| ShimError::missing("particle settings"))?;
        let b_spline = part.int("flag") & (1 << 10) != 0;
        let mut hair = Hair::read(ps);
        if operation == "REMOVE_DOUBLES" {
            if ps_flags & GLOBAL != 0 { return Ok(false); }
            let (_, mesh) = self.particle_hair_mesh(system)?;
            let frames = hair.roots(&mesh, part.int("from") == 0)?;
            let roots = roots_by_x(&hair,&frames,true);
            remove_doubles(&mut hair,roots,factor);
            if !hair.rows.iter().any(|r| r.removed) { return Ok(false); }
        } else {
            let average = if operation == "UNIFY" {
                let (sum, n) = hair.rows.iter().filter(|r| !r.hidden && hair.coordinates(r).iter().any(selected))
                    .fold((0.,0), |(s,n),r| (s + length(hair.coordinates(r)), n+1));
                if n == 0 || sum == 0. { return Ok(false); }
                sum / n as f32
            } else { 0. };
            let new_flags = SELECT | if ps_flags & GLOBAL == 0 { WORLD } else { 0 };
            let mut tags = Vec::new();
            if matches!(operation,"DELETE"|"DELETE_KEYS") && ps_flags&GLOBAL==0 {
                let object=self.value(self.handle(Key::id(system.owner()))?)?;
                if object.follow("data").is_some_and(|v|v.int("symmetry")&1!=0) {
                    let (_,mesh)=self.particle_hair_mesh(system)?;
                    let frames=hair.roots(&mesh,part.int("from")==0)?;
                    let mirrors=mirrored_rows(&hair,&frames);
                    tags=vec![false;hair.keys.len()];
                    for (i,row) in hair.rows.iter().enumerate().filter(|(_,row)|!row.hidden) {
                        let keys=hair.coordinates(row);
                        if operation=="DELETE" && keys.iter().any(selected) {
                            tags[row.start..row.start+row.len].fill(true);
                            if let Some(m)=mirrors[i] {
                                let dest=&hair.rows[m];
                                tags[dest.start..dest.start+dest.len].fill(true);
                            }
                        } else if operation=="DELETE_KEYS" {
                            for (j,_) in keys.iter().enumerate().filter(|(_,key)|selected(key)) {
                                tags[row.start+j]=true;
                            }
                        }
                    }
                    if operation=="DELETE_KEYS" {
                        let mut mirrored=Vec::new();
                        for (i,m) in mirrors.into_iter().enumerate() {
                            let Some(m)=m else {continue;};
                            let src=hair.rows[i];
                            let dst=hair.rows[m];
                            if !tags[src.start..src.start+src.len].iter().any(|&v|v) {continue;}
                            let a=to_world(Mat4::IDENTITY,frames[i]);
                            let b=to_world(Mat4::IDENTITY,frames[m]).inverse();
                            let keys=hair.coordinates(&src).iter().copied().enumerate().map(|(j,mut k)|{
                                k.co=b.transform_point3(reflect_x(a.transform_point3(k.co)));
                                if src.len!=dst.len {k.flags&=!SELECT;}
                                else {k=KeyData{co:k.co,..hair.keys[dst.start+j]};}
                                (k,tags[src.start+j] || j<dst.len && tags[dst.start+j])
                            }).collect::<Vec<_>>();
                            mirrored.push((m,keys));
                        }
                        for (m,keys) in mirrored {
                            let row=&mut hair.rows[m];
                            if row.len==keys.len() {
                                for (j,(key,tag)) in keys.into_iter().enumerate() {
                                    hair.keys[row.start+j]=key;
                                    tags[row.start+j]|=tag;
                                }
                            } else {
                                row.start=hair.keys.len();
                                row.len=keys.len();
                                for (key,tag) in keys {
                                    hair.keys.push(key);
                                    tags.push(tag);
                                }
                            }
                        }
                    }
                }
            }
            let mut scratch = Vec::new();
            for row in &mut hair.rows {
                let range = row.start..row.start+row.len;
                let keys = &mut hair.keys[range.clone()];
                let is_tagged=|i:usize,k:&KeyData|if tags.is_empty() {!row.hidden&&selected(k)}else{tags[row.start+i]};
                if !keys.iter().enumerate().any(|(i,k)|is_tagged(i,k)) { continue; }
                match operation {
                    "UNIFY" => { let old = length(keys); if old != 0. { scale(keys, average / old); } }
                    "WEIGHT" => for key in keys.iter_mut().filter(|k| selected(k)) { key.weight += factor * (strength - key.weight); },
                    "DELETE" => { row.removed = true; }
                    "DELETE_KEYS" => {
                        scratch.clear();
                        scratch.extend(keys.iter().enumerate().filter_map(|(i,k)|(!is_tagged(i,k)).then_some(*k)));
                        if scratch.len() < 2 { row.removed = true; continue; }
                        row.len = scratch.len();
                        keys[..row.len].copy_from_slice(&scratch);
                    }
                    "REKEY" if keys.len() >= 2 => {
                        scratch.clear();
                        let a = keys[0]; let b = keys[keys.len()-1];
                        let delta = (b.time - a.time) / (count - 1) as f32;
                        for i in 0..count {
                            let time = a.time + delta * i as f32;
                            let co = if i == 0 { a.co } else if i + 1 == count { b.co } else { sample(keys, time, b_spline) };
                            scratch.push(KeyData { co, time, weight: 0., flags: new_flags });
                        }
                        row.start = hair.keys.len(); row.len = scratch.len(); hair.keys.extend_from_slice(&scratch);
                    }
                    "SUBDIVIDE" if keys.len() >= 2 => {
                        scratch.clear();
                        let end = keys[keys.len()-1];
                        for pair in keys.windows(2) {
                            scratch.push(pair[0]);
                            if pair.iter().all(|key| key.flags & SELECT != 0) {
                                let time = (pair[0].time + pair[1].time) * 0.5;
                                scratch.push(KeyData { co: sample(keys, time, b_spline), time, weight: 0., flags: new_flags });
                            }
                        }
                        scratch.push(end);
                        if scratch.len() != keys.len() {
                            row.start = hair.keys.len(); row.len = scratch.len(); hair.keys.extend_from_slice(&scratch);
                        }
                    }
                    _ => {}
                }
            }
        }
        self.edit(|e| hair.write(e, system.key, ps_flags | EDITED))?;
        Ok(true)
    }

    pub fn particle_disconnect_hair(&mut self, system: Handle) -> Result<()> {
        self.writable(system)?;
        let ps = self.value(system)?;
        let flags = ps.int("flag");
        let Some(part) = ps.follow("part") else { return Ok(()); };
        if part.int("type") != 2 || flags & GLOBAL != 0 { return Ok(()); }
        if ps.int("totpart") == 0 {
            return self.edit(|e| e.int(system.key, "flag", flags | GLOBAL));
        }
        let (object, mesh) = self.particle_hair_mesh(system)?;
        let world = Mat4::from_cols_array(&self.object_world_matrix(object)?);
        let mut hair = Hair::read(ps);
        let frames = hair.roots(&mesh, part.int("from") == 0)?;
        for (row, frame) in hair.rows.iter().zip(frames) {
            let transform = to_world(world, frame);
            for key in &mut hair.keys[row.start..row.start + row.len] {
                key.co = transform.transform_point3(key.co);
                key.flags &= !WORLD;
            }
        }
        self.edit(|e| hair.write(e, system.key, flags | GLOBAL))
    }

    pub fn particle_connect_hair(&mut self, system: Handle) -> Result<bool> {
        self.writable(system)?;
        let ps = self.value(system)?;
        let flags = ps.int("flag");
        let Some(part) = ps.follow("part") else { return Ok(false); };
        if part.int("type") != 2 || part.int("from") != 1 { return Ok(false); }
        let (object, mesh) = self.particle_hair_mesh(system)?;
        let world = Mat4::from_cols_array(&self.object_world_matrix(object)?);
        let Some(surface) = Surface::new(&mesh,world) else { return Ok(false); };
        let mut hair = Hair::read(ps);
        let frames = if flags&GLOBAL==0 {hair.roots(&mesh,false)?}else{Vec::new()};
        for (index,row) in hair.rows.iter_mut().enumerate() {
            let keys=&mut hair.keys[row.start..row.start+row.len];
            let Some(first)=keys.first() else {continue;};
            let transform=if flags&GLOBAL==0 {to_world(world,frames[index])}else{Mat4::IDENTITY};
            let root=transform.transform_point3(first.co);
            let Some((nearest,face,weights)) = surface.closest(root) else { return Ok(false); };
            row.face = face as i64;
            row.cached_face = mesh.cache_face(face,weights);
            row.fuv = weights;
            for key in keys {key.co=transform.transform_point3(key.co)+nearest-root;}
        }
        let frames = hair.roots(&mesh,false)?;
        for (row,frame) in hair.rows.iter().zip(frames) {
            let inverse = to_world(world,frame).inverse();
            for key in &mut hair.keys[row.start..row.start+row.len] {
                key.co = inverse.transform_point3(key.co);
                key.flags |= WORLD;
            }
        }
        self.edit(|e| hair.write(e,system.key,flags & !GLOBAL))?;
        Ok(true)
    }

    pub fn particle_shape_cut(&mut self, system: Handle, scene: Handle, warnings: &mut Vec<String>) -> Result<bool> {
        let settings = self.value(scene)?.follow("toolsettings").and_then(|v|v.field("particle"))
            .ok_or_else(||ShimError::missing("particle edit settings"))?;
        let Some(shape) = settings.follow("shape_object").filter(|v|v.int("type")==1) else {return Ok(false);};
        let shape = self.handle(Key::id(shape.old()))?;
        let selection = settings.int("selectmode");
        let steps = 1usize << settings.int("draw_step").clamp(1,10);
        let Some(mesh) = self.object_polygon_mesh(shape,true,warnings)? else {return Ok(false);};
        let positions=mesh.positions.iter().map(|v|v.map(f64::from)).collect::<Vec<_>>();
        let mut triangles=Vec::new();
        let mut corners=Vec::new();
        for poly in 0..mesh.face_count() {
            let Some(face)=mesh.face_verts(poly) else {continue;};
            if face.len()<3 || face.iter().any(|&i|i as usize>=positions.len()) {continue;}
            crate::triangulate::triangles(face.len(),|i|mesh.positions[face[i] as usize],&mut corners)?;
            triangles.extend(corners.iter().map(|t|t.map(|i|face[i] as u32)));
        }
        if triangles.is_empty(){return Ok(false);}
        let tree=super::geom::TriBvh::build(&positions,&triangles);
        self.writable(system)?;
        self.prepare_particle_hair(system)?;
        let ps = self.value(system)?;
        let flags = ps.int("flag");
        let part = ps.follow("part").ok_or_else(||ShimError::missing("particle settings"))?;
        let spline = part.int("flag") & (1<<10) != 0;
        let (object,emitter) = self.particle_hair_mesh(system)?;
        let shape_inverse = Mat4::from_cols_array(&self.object_world_matrix(shape)?).inverse();
        let world = Mat4::from_cols_array(&self.object_world_matrix(object)?);
        let mut hair = Hair::read(ps);
        let frames = if flags & GLOBAL == 0 { hair.roots(&emitter,part.int("from")==0)? } else {Vec::new()};
        let restrict = hair.rows.iter().any(|row| !row.hidden && selected_for_mode(hair.coordinates(row),selection));
        let mut scratch = Vec::new();
        for (index,row) in hair.rows.iter_mut().enumerate() {
            let keys = &mut hair.keys[row.start..row.start+row.len];
            if row.hidden || keys.len() < 2 || restrict && !selected_for_mode(keys,selection) {continue;}
            let transform = shape_inverse * if flags & GLOBAL == 0 { to_world(world,frames[index]) } else {Mat4::IDENTITY};
            let ray_start = transform.transform_point3(keys[0].co);
            let intersects = tree.raycast_all(ray_start.as_dvec3().to_array(),[1.,0.,0.],f64::INFINITY).len();
            if intersects % 2 == 0 {row.removed=true;continue;}
            let start = keys[0].time;
            let interval = (keys[keys.len()-1].time-start)/steps as f32;
            let mut previous = ray_start;
            for i in 1..=steps {
                let point = transform.transform_point3(sample(keys,start+i as f32*interval,spline));
                let delta=(point-previous).as_dvec3();
                let len=delta.length();
                if len>0. && let Some(hit)=tree.raycast(previous.as_dvec3().to_array(),(delta/len).to_array(),len)
                    && hit.t<len {
                    trim(keys,(i as f32-1.+(hit.t/len) as f32)/steps as f32,spline,&mut scratch);
                    break;
                }
                previous=point;
            }
        }
        self.edit(|e|hair.write(e,system.key,flags|EDITED))?;
        Ok(true)
    }

    pub fn particle_mirror_hair(&mut self, system: Handle) -> Result<()> {
        self.writable(system)?;
        self.prepare_particle_hair(system)?;
        let ps = self.value(system)?;
        let flags = ps.int("flag");
        let (_,mesh) = self.particle_hair_mesh(system)?;
        let Some(surface) = Surface::new(&mesh,Mat4::IDENTITY) else {return Ok(());};
        let mut hair = Hair::read(ps);
        if flags & GLOBAL != 0 { return Err(ShimError::unsupported("mirror disconnected hair")); }
        let strand_frames = hair.roots(&mesh,false)?;
        let mirrors=mirrored_rows(&hair,&strand_frames);
        let mut additions = Vec::new();
        let mut changes = Vec::new();
        for (index,row) in hair.rows.iter().copied().enumerate() {
            let keys = hair.coordinates(&row);
            if row.hidden || !keys.iter().any(selected) {continue;}
            if let Some(i)=mirrors[index] {
                changes.push((index,i));
                continue;
            }
            if let Some((face,weights)) = surface.mirrored_face(row) {
                additions.push((index,Row {face:face as i64,cached_face:mesh.cache_face(face,weights),fuv:weights,address:0,old_len:0,..row}));
            }
        }
        let first_new = hair.rows.len();
        hair.rows.extend(additions.iter().map(|(_,row)|*row));
        let frames = if additions.is_empty() {strand_frames} else {hair.roots(&mesh,false)?};
        changes.extend(additions.iter().enumerate().map(|(i,(src,_))|(*src,first_new+i)));
        let mut scratch = Vec::new();
        for (src,dst) in changes {
            let src_transform = to_world(Mat4::IDENTITY,frames[src]);
            let dst_inverse = to_world(Mat4::IDENTITY,frames[dst]).inverse();
            scratch.clear();
            scratch.extend(hair.coordinates(&hair.rows[src]).iter().map(|key|KeyData {co:dst_inverse.transform_point3(reflect_x(src_transform.transform_point3(key.co))),..*key}));
            let row = &mut hair.rows[dst];
            if dst >= first_new || row.len != scratch.len() {
                row.start = hair.keys.len();
                row.len = scratch.len();
                hair.keys.extend_from_slice(&scratch);
            } else {
                hair.keys[row.start..row.start+row.len].copy_from_slice(&scratch);
            }
        }
        hair.offsets_changed = !additions.is_empty();
        self.edit(|e|hair.write(e,system.key,flags|EDITED))
    }

    pub fn copy_particle_system_to(&mut self, source: Handle, target: Handle, world_space: bool, copy_settings: bool, index: usize) -> Result<()> {
        self.writable(target)?;
        let original_object = self.handle(Key::id(source.owner()))?;
        let part_handle = self.ptr(source,"settings")?.ok_or_else(|| ShimError::missing("particle settings"))?;
        let value = self.value(source)?;
        let part = self.value(part_handle)?;
        let flags = value.int("flag");
        let is_hair = part.int("type") == 2;
        let mut prepared = if is_hair && original_object!=target && value.ptr("particles")==0 && flags&(EDITED|GLOBAL)==0 {
            let (_,mesh)=self.particle_hair_mesh(source)?;
            Some(Hair::generated(rest_keys(&mesh,value,part).ok_or_else(||ShimError::unsupported("particle emitter cannot generate hair keys"))?))
        } else if value.ptr("particles")!=0 {Some(Hair::read(value))} else {None};
        let remap=is_hair && original_object!=target;
        let from_vertex=part.int("from")==0;
        if let Some(hair) = &mut prepared {
            for row in &mut hair.rows { row.address=0; row.old_len=0; }
            hair.offsets_changed = true;
        }
        self.transaction(|e| {
            let settings = if copy_settings { e.copy_id(part_handle)? } else { part_handle };
            let modifier = e.create_modifier_record(target,"PARTICLE_SYSTEM",&format!("ParticleSystem {index}"),false)?;
            let key = e.edit(|edit| {
                let src = edit.value(source.key)?;
                let dst = edit.add(target.old(),"ParticleSystem",1)?;
                let existing = edit.value(target.key)?.list("particlesystem").map(|v|v.string("name").to_owned()).collect::<Vec<_>>();
                let name = super::nested::unique_child_name(src.string("name"),63,&existing);
                edit.string(dst,"name",&name)?;
                edit.ptr(dst,"part",settings.old())?;
                let users = edit.value(settings.key)?.int("id.us");
                edit.int(settings.key,"id.us",users+1)?;
                let flag = if existing.is_empty() {flags|1} else {flags&!1};
                edit.int(dst,"flag",flag & !(1<<15))?;
                for name in ["seed","child_seed","target_psys","bakespace","vg_neg","vgroup","imat","cfra"] {
                    if let Some(field) = src.field(name) {
                        edit.field(dst,name)?.copy_from_slice(field.bytes());
                    }
                }
                for name in ["target_ob","parent"] { edit.ptr(dst,name,src.ptr(name))?; }
                for row in src.list("targets") {
                    let key = edit.add(target.old(),"ParticleTarget",1)?;
                    edit.ptr(key,"ob",row.ptr("ob"))?;
                    for name in ["psys","flag","mode"] { edit.int(key,name,row.int(name))?; }
                    for name in ["time","duration"] { edit.floats(key,name,&[row.float(name)])?; }
                    edit.push(dst,"targets",key)?;
                }
                let cache = copy_particle_caches(edit, src, dst)?;
                edit.ptr(dst,"pointcache",cache)?;
                if let Some(cloth) = src.follow("clmd") {
                    let copy = copy_hair_cloth(edit, cloth, dst, cache)?;
                    edit.ptr(dst,"clmd",copy.old)?;
                }
                edit.push(target.key,"particlesystem",dst)?;
                edit.ptr(modifier.key,"psys",dst.old)?;
                Ok(dst)
            })?;
            if let Some(hair)=prepared.as_mut().filter(|h|!h.rows.is_empty()) {
                let handle=e.handle(key)?;
                if remap {
                    e.remap_particle_emitter(hair,source,handle,original_object,target,world_space,flags&GLOBAL!=0,from_vertex)?;
                }
                let copy_flags=e.value(handle)?.int("flag");
                e.edit(|edit|hair.write_from(edit,key,copy_flags,Some(source.key)))?;
            }
            e.edit(|edit| {
                let src=edit.value(source.key)?;
                if src.ptr("child")==0 || src.int("totchild")==0 {return Ok(());}
                let count=usize::try_from(src.int("totchild")).map_err(|_|ShimError::range("child particle count"))?;
                let children=edit.add(target.old(),"ChildParticle",count)?;
                let raw=edit.bytes_mut(children)?;
                let len=raw.len();
                let bytes=src.data("child").and_then(|data|data.get(..len)).ok_or_else(||ShimError::missing("child particle data"))?;
                raw.copy_from_slice(bytes);
                edit.ptr(key,"child",children.old)?;
                edit.int(key,"totchild",count as i64)
            })?;
            Ok(())
        })
    }

    fn remap_particle_emitter(
        &self,hair:&mut Hair,source:Handle,dest:Handle,original:Handle,target:Handle,
        world_space:bool,global:bool,from_vertex:bool,
    )->Result<()> {
        let (_,target_mesh)=self.particle_hair_mesh(dest)?;
        let placement=&target_mesh;
        let source_world=Mat4::from_cols_array(&self.object_world_matrix(original)?);
        let target_world=Mat4::from_cols_array(&self.object_world_matrix(target)?);
        let from=if world_space{source_world}else{Mat4::IDENTITY};
        let to=if world_space{target_world}else{Mat4::IDENTITY};
        let source_frames=if global{Vec::new()}else{
            let (_,source_mesh)=self.particle_hair_mesh(source)?;
            hair.roots(&source_mesh,from_vertex)?
        };
        let surface=Surface::new(placement,to);
        let target_frames=target_mesh.frames(from_vertex)
            .ok_or_else(||ShimError::invalid("invalid target emitter geometry"))?;
        let from_global=from*source_world.inverse();
        let to_global=target_world*to.inverse();
        let vertices=surface.is_none().then(||placement.positions.iter().map(|&p|
            to.transform_point3(Vec3::from_array(p))).collect::<Vec<_>>());
        if surface.is_none() && placement.edges.is_empty() {return Err(ShimError::missing("target emitter faces or edges"));}
        for (i,row) in hair.rows.iter_mut().enumerate() {
            let keys=&mut hair.keys[row.start..row.start+row.len];
            if keys.is_empty(){continue;}
            let matrix=if global{from_global}else{to_world(from,source_frames[i])};
            let root=matrix.transform_point3(keys[0].co);
            let hit=if let Some(surface)=&surface {surface.closest(root)}else{
                let vertices=vertices.as_ref().unwrap();
                placement.edges.iter().enumerate().filter_map(|(i,&[a,b])|{
                    let (a,b)=(*vertices.get(a as usize)?,*vertices.get(b as usize)?);
                    let edge=b-a;
                    let t=if edge.length_squared()>0.{(edge.dot(root-a)/edge.length_squared()).clamp(0.,1.)}else{0.};
                    Some((a+edge*t,i,[1.-t,t,0.,0.]))
                }).min_by(|a,b|a.0.distance_squared(root).total_cmp(&b.0.distance_squared(root)))
            };
            let Some((nearest,face,fuv))=hit else {continue;};
            let dest=if global{to_global}else {
                let (axes,p,_)=target_frames.frame(face,&fuv).ok_or_else(||ShimError::missing("target hair root frame"))?;
                to_world(to,(axes.map(Vec3::from_array),Vec3::from_array(p))).inverse()
            };
            let delta=nearest-root;
            for key in keys {key.co=dest.transform_point3(matrix.transform_point3(key.co)+delta);}
            row.face=face as i64;
            row.cached_face=target_mesh.cache_face(face,fuv);
            row.fuv=fuv;
            row.face_offset=0.;
        }
        Ok(())
    }

    pub fn particle_select_hair_at(
        &mut self, system: Handle, projection: [[f32; 4]; 4], region: [f32; 2], mouse: [f32; 2],
        select: bool, visible: impl Fn(&Self, Handle, Mat4, Vec3) -> Result<bool>,
    ) -> Result<()> {
        self.prepare_particle_hair(system)?;
        let ps = self.value(system)?;
        let fs = ps.int("flag");
        let part = ps.follow("part").ok_or_else(|| ShimError::missing("particle settings"))?;
        let (object, mesh) = self.particle_hair_mesh(system)?;
        let world = Mat4::from_cols_array(&self.object_world_matrix(object)?);
        let projection = Mat4::from_cols_array_2d(&projection);
        let region = Vec2::from_array(region);
        let mouse = Vec2::from_array(mouse);
        let mut hair = Hair::read(ps);
        let frames = if fs & GLOBAL == 0 { hair.roots(&mesh, part.int("from") == 0)? } else { Vec::new() };
        let mut near = 75.0f32;
        let mut picked = None;
        let world_to_object = world.inverse();
        for (i, row) in hair.rows.iter().enumerate().filter(|(_,r)| !r.hidden) {
            let matrix = if fs & GLOBAL != 0 { Mat4::IDENTITY } else { to_world(world, frames[i]) };
            for key in hair.coordinates(row).iter().filter(|k| k.flags & HIDE == 0) {
                let p = matrix.transform_point3(key.co);
                let clip = projection * p.extend(1.);
                if clip.w <= 0.0 { continue; }
                let pixel = (clip.truncate().truncate() / clip.w * 0.5 + Vec2::splat(0.5)) * region;
                if pixel.min_element() < 0. || pixel.x > region.x || pixel.y > region.y { continue; }
                let dist = mouse.distance(pixel);
                if dist < near && visible(self, object, world_to_object, p)? { near = dist; picked = Some(i); }
            }
        }
        if let Some(i) = picked {
            let row = &hair.rows[i];
            for key in &mut hair.keys[row.start..row.start+row.len] { flags(key, select); }
            self.edit(|e| hair.write(e, system.key, fs))?;
        }
        Ok(())
    }
}
