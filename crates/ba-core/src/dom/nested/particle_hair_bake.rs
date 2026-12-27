use super::{BAKED, Edit, Key, OUTDATED, Result, VALID, err, ptr_channel, remove_frames};
use crate::blend_bridge::particles::hair_dynamics::HairBake;
use ba_blend::{Endian, hair::particle_cloth_rest::Strand};

fn put(e: &mut Edit<'_>, array: Key, ty: &str, i: usize, field: &str, val: u64) -> Result<()> {
    let d = e.file.dna();
    let schema = d.find(ty).ok_or_else(|| err("missing hair cache schema"))?;
    let stride = d
        .structure(schema)
        .ok_or_else(|| err("missing hair cache stride"))?
        .size;
    let f = d
        .field(schema, field)
        .ok_or_else(|| err(format!("missing {ty}.{field}")))?;
    let endian = e.file.header().endian;
    let start = i * stride + f.offset;
    let width = f.size.min(8);
    let bytes = match endian {
        Endian::Little => val.to_le_bytes(),
        Endian::Big => val.to_be_bytes(),
    };
    let bytes = match endian {
        Endian::Little => &bytes[..width],
        Endian::Big => &bytes[8 - width..],
    };
    e.bytes_mut(array)?[start..start + width].copy_from_slice(bytes);
    Ok(())
}

fn floats<const N: usize>(
    e: &mut Edit<'_>,
    array: Key,
    ty: &str,
    i: usize,
    field: &str,
    data: [f32; N],
) -> Result<()> {
    let d = e.file.dna();
    let schema = d.find(ty).ok_or_else(|| err("missing hair cache schema"))?;
    let stride = d
        .structure(schema)
        .ok_or_else(|| err("missing hair cache stride"))?
        .size;
    let f = d
        .field(schema, field)
        .filter(|f| f.size == N * 4)
        .ok_or_else(|| err(format!("invalid {ty}.{field} size")))?;
    let endian = e.file.header().endian;
    let start = i * stride + f.offset;
    for (dst, v) in e.bytes_mut(array)?[start..start + N * 4]
        .chunks_exact_mut(4)
        .zip(data)
    {
        dst.copy_from_slice(&match endian {
            Endian::Little => v.to_le_bytes(),
            Endian::Big => v.to_be_bytes(),
        });
    }
    Ok(())
}

fn init_cloth(e: &mut Edit<'_>, system: Key, cache: Key) -> Result<()> {
    let clmd = e.add(system.owner, "ClothModifierData", 1)?;
    e.int(clmd, "modifier.type", 22)?;
    e.int(clmd, "modifier.mode", 3)?;
    super::super::physics_modifiers::cloth(e, clmd, Some(cache))?;
    e.ptr(system, "clmd", clmd.old)
}

pub(in crate::dom::nested) fn persist_keys(e: &mut Edit<'_>, system: Key, strands: &[Strand], baked: bool) -> Result<()> {
    let rows = e.add(system.owner, "ParticleData", strands.len())?;
    let mut hair_index = 1;
    for (i, s) in strands.iter().enumerate() {
        let keys = e.add(system.owner, "HairKey", s.keys.len())?;
        for (j, k) in s.keys.iter().enumerate() {
            floats(e, keys, "HairKey", j, "co", k.co)?;
            floats(e, keys, "HairKey", j, "time", [k.time])?;
            floats(e, keys, "HairKey", j, "weight", [k.weight])?;
        }
        for (name, v) in [
            ("hair", keys.old),
            ("num", s.face as u64),
            ("num_dmcache", u32::MAX as u64),
            ("totkey", s.keys.len() as u64),
            ("hair_index", if baked { hair_index } else { 0 }),
            ("alive", if baked { 3 } else { 0 }),
        ] {
            put(e, rows, "ParticleData", i, name, v)?;
        }
        floats(e, rows, "ParticleData", i, "fuv", s.fuv)?;
        floats(e, rows, "ParticleData", i, "size", [s.size])?;
        hair_index += s.keys.len() as u64 + 1;
    }
    e.ptr(system, "particles", rows.old)?;
    e.int(system, "totpart", strands.len() as i64)?;
    let flag = e.value(system)?.int("flag");
    e.int(system, "flag", flag | (1 << 9))
}

pub(super) fn store(
    e: &mut Edit<'_>,
    system: Key,
    cache: Key,
    clmd: u64,
    cfg: i64,
    range: [i64; 4],
    baked: bool,
    disk_index: Option<i64>,
    cloth: &HairBake,
) -> Result<()> {
    let [start, end, last, step] = range;
    if clmd == 0 {
        init_cloth(e, system, cache)?;
    }
    if let Some(strands) = &cloth.generated {
        persist_keys(e, system, strands, true)?;
    }
    remove_frames(e, cache)?;
    let endian = e.file.header().endian;
    for (frame, points) in cloth.frames.iter().filter(|_| disk_index.is_none()) {
        let mem = e.add(system.owner, "PTCacheMem", 1)?;
        e.int(mem, "frame", *frame)?;
        e.int(mem, "totpoint", points.len() as i64)?;
        e.int(mem, "data_types", 0x16)?;
        let mut bytes = Vec::with_capacity(points.len() * 12);
        for (i, channel) in [1, 2, 4].into_iter().enumerate() {
            bytes.clear();
            for p in points {
                for v in p[i].to_array() {
                    bytes.extend(match endian {
                        Endian::Little => v.to_le_bytes(),
                        Endian::Big => v.to_be_bytes(),
                    });
                }
            }
            let data = e.raw(system.owner, &bytes)?;
            ptr_channel(e, mem, channel, data.old)?;
        }
        e.push(cache, "mem_cache", mem)?;
    }
    if let Some(index) = disk_index { e.int(cache, "index", index)?; }
    for (name, val) in [
        ("startframe", start),
        ("endframe", end),
        ("step", step),
        ("simframe", last),
        ("last_exact", last),
        ("last_valid", last),
        (
            "flag",
            (cfg & !(OUTDATED | BAKED)) | VALID | if baked { BAKED } else { 0 },
        ),
    ] {
        e.int(cache, name, val)?;
    }
    Ok(())
}
