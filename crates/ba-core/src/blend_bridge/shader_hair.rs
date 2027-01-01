//! Retain original Cycles strand keys alongside the editor's triangle proxy.
//! The worker selects keys only while the proxy's positions and topology match.
use super::super::geometry::color_bytes;
use anyhow::{Context, Result, anyhow, bail, ensure};
use ba_blend::{Blend, Value, mesh::Mesh};
use ba_scene_graph::{Id, Scene, shader::Value as ShaderValue, wire};
use std::collections::{BTreeMap, HashSet};

const DEFAULT_RADIUS: f32 = 0.01;
const SURFACE_UV: &str = "surface_uv_coordinate";

enum PointAttr<'a> {
    Array(&'a [u8]),
    Single(&'a [u8]),
}

fn point_attribute<'a>(
    cv: Value<'a>,
    name: &str,
    ty: i64,
    count: usize,
    stride: usize,
) -> Result<Option<PointAttr<'a>>> {
    let Some(a) = cv
        .array("geometry.attribute_storage.dna_attributes")
        .find(|v| v.string("name") == name)
    else {
        return Ok(None);
    };
    ensure!(
        a.int("domain") == 0 && a.int("data_type") == ty,
        "attribute '{name}' has unexpected domain {} or data_type {}",
        a.int("domain"),
        a.int("data_type")
    );
    match a.int("storage_type") {
        0 => {
            let array = a
                .follow("data")
                .ok_or_else(|| anyhow!("attribute '{name}' is missing its AttributeArray"))?;
            ensure!(
                array.ty() == "AttributeArray",
                "attribute '{name}' has unexpected storage struct '{}'",
                array.ty()
            );
            let raw = array
                .data("data")
                .ok_or_else(|| anyhow!("attribute '{name}' is missing its data buffer"))?;
            if array.int("is_single") != 0 {
                let slice = raw
                    .get(..stride)
                    .ok_or_else(|| anyhow!("attribute '{name}' single value is truncated"))?;
                Ok(Some(PointAttr::Single(slice)))
            } else {
                ensure!(
                    array.int("size") == count as i64,
                    "attribute '{name}' has {} elements, expected {count}",
                    array.int("size")
                );
                let need = count
                    .checked_mul(stride)
                    .ok_or_else(|| anyhow!("attribute '{name}' byte length overflow"))?;
                let slice = raw
                    .get(..need)
                    .ok_or_else(|| anyhow!("attribute '{name}' buffer is truncated"))?;
                Ok(Some(PointAttr::Array(slice)))
            }
        }
        1 => {
            let single = a
                .follow("data")
                .ok_or_else(|| anyhow!("attribute '{name}' is missing its AttributeSingle"))?;
            let raw = single
                .data("data")
                .ok_or_else(|| anyhow!("attribute '{name}' is missing its data buffer"))?;
            let slice = raw
                .get(..stride)
                .ok_or_else(|| anyhow!("attribute '{name}' single value is truncated"))?;
            Ok(Some(PointAttr::Single(slice)))
        }
        other => bail!("attribute '{name}' has unsupported storage_type {other}"),
    }
}

fn proxy_hashes(proxy: &Mesh) -> Result<([u8; 32], [u8; 32])> {
    let pos_len = proxy
        .positions
        .len()
        .checked_mul(12)
        .ok_or_else(|| anyhow!("curves proxy position buffer overflow"))?;
    let mut pos = Vec::new();
    pos.try_reserve_exact(pos_len)
        .context("allocating curves proxy position hash buffer")?;
    for p in &proxy.positions {
        for &v in p {
            ensure!(v.is_finite(), "non-finite curves proxy vertex position");
            pos.extend_from_slice(&color_bytes(v));
        }
    }
    let pos_hash = wire::slab_hash(13, 7, 12, proxy.positions.len() as u64, &pos);
    drop(pos);

    // `render_proxy` emits pure triangle faces; match `geometry::lower` by
    // skipping degenerate triangles with duplicate vertex indices.
    let face_count = proxy.face_offsets.len().saturating_sub(1);
    let tri_cap = face_count
        .checked_mul(12)
        .ok_or_else(|| anyhow!("curves proxy index buffer overflow"))?;
    let mut tri = Vec::new();
    tri.try_reserve_exact(tri_cap)
        .context("allocating curves proxy index hash buffer")?;
    let mut tri_count = 0u64;
    for pair in proxy.face_offsets.windows(2) {
        let start = usize::try_from(pair[0]).context("negative curves proxy face offset")?;
        let end = usize::try_from(pair[1]).context("negative curves proxy face offset")?;
        ensure!(
            end == start + 3 && end <= proxy.corner_verts.len(),
            "curves proxy face is not a triangle"
        );
        let a = u32::try_from(proxy.corner_verts[start]).context("negative proxy vertex index")?;
        let b =
            u32::try_from(proxy.corner_verts[start + 1]).context("negative proxy vertex index")?;
        let c =
            u32::try_from(proxy.corner_verts[start + 2]).context("negative proxy vertex index")?;
        if a == b || b == c || a == c {
            continue;
        }
        tri.extend_from_slice(&a.to_le_bytes());
        tri.extend_from_slice(&b.to_le_bytes());
        tri.extend_from_slice(&c.to_le_bytes());
        tri_count += 1;
    }
    let tri_hash = wire::slab_hash(13, 9, 12, tri_count, &tri);
    Ok((pos_hash, tri_hash))
}

fn strand_offsets(cv: Value<'_>, n: usize, count: usize) -> Result<Vec<usize>> {
    let offset_bytes_len = count.checked_add(1).and_then(|c| c.checked_mul(4))
        .ok_or_else(|| anyhow!("curve_offsets byte length overflow"))?;
    let offsets = cv.data("geometry.curve_offsets").and_then(|b| b.get(..offset_bytes_len))
        .ok_or_else(|| anyhow!("missing or truncated curve_offsets"))?;
    let endian = cv.header().endian;
    let indices: Vec<_> = offsets.as_chunks::<4>().0.iter().map(|&b| endian.u32(b) as usize).collect();
    ensure!(indices[0] == 0 && indices[count] == n && indices.windows(2).all(|w| w[0] < w[1]),
        "invalid curve_offsets");
    Ok(indices)
}

fn renderable_ranges(offsets: &[usize]) -> impl Iterator<Item=(usize,std::ops::Range<usize>)> + '_ {
    offsets.windows(2).enumerate().filter_map(|(i,w)| (w[1]-w[0] >= 2).then_some((i,w[0]..w[1])))
}

fn strands(file: &Blend<'_>, cv: Value<'_>, cached_proxy: Option<&Mesh>) -> Result<Option<Vec<u8>>> {
    let point_i = if cv.field("geometry.point_num").is_some() {
        cv.int("geometry.point_num")
    } else {
        cv.int("geometry.point_size")
    };
    let curve_i = if cv.field("geometry.curve_num").is_some() {
        cv.int("geometry.curve_num")
    } else {
        cv.int("geometry.curve_size")
    };
    let n = usize::try_from(point_i).context("negative curves point count")?;
    let count = usize::try_from(curve_i).context("negative curves curve count")?;
    if n == 0 && count == 0 {
        return Ok(None);
    }
    ensure!(
        n <= i32::MAX as usize && count > 0 && count <= n,
        "invalid strand counts: {count} strands, {n} control points"
    );
    let indices = strand_offsets(cv,n,count)?;
    let kept_count = renderable_ranges(&indices).count();
    if kept_count == 0 { return Ok(None); }
    let endian = cv.header().endian;
    let p = point_attribute(cv, "position", 7, n, 12)?
        .ok_or_else(|| anyhow!("missing position attribute"))?;
    let radius = point_attribute(cv, "radius", 5, n, 4)?;
    // A `BAHAIR01` record only binds to a proxy mesh emitted by `nonmesh::collect`.
    let owned_proxy;
    let proxy = match cached_proxy {
        Some(proxy) => proxy,
        None => {
            let Some(built) = ba_blend::strands::try_render_proxy(file, cv.old())? else {
                return Ok(None);
            };
            owned_proxy = built;
            &owned_proxy
        }
    };
    let component = |attr: &PointAttr<'_>, i: usize, width: usize| {
        let (raw,idx) = match attr {
            PointAttr::Array(raw) => (*raw,i),
            PointAttr::Single(raw) => (*raw,i%width),
        };
        f32::from_bits(endian.u32(raw[idx*4..idx*4+4].try_into().unwrap()))
    };
    let radius_at = |i|radius.as_ref().map_or(DEFAULT_RADIUS,|r|component(r,i,1));
    if kept_count == count {
        return encode_keys(proxy,n,count,indices.iter().copied().skip(1),
            (0..n*3).map(|i|component(&p,i,3)),(0..n).map(radius_at)).map(Some);
    }
    let kept_points = n-(count-kept_count);
    let ends=renderable_ranges(&indices).scan(0,|last,(_,r)| { *last+=r.len(); Some(*last) });
    let points=||renderable_ranges(&indices).flat_map(|(_,r)|r);
    encode_keys(proxy,kept_points,kept_count,ends,
        points().flat_map(|i|(i*3..i*3+3).map(|j|component(&p,j,3))),points().map(radius_at)).map(Some)
}

pub(in crate::blend_bridge) fn encode_keys(
    proxy: &Mesh,
    n: usize,
    count: usize,
    ends: impl Iterator<Item=usize>,
    positions: impl Iterator<Item=f32>,
    radii: impl Iterator<Item=f32>,
) -> Result<Vec<u8>> {
    let (pos_hash, tri_hash) = proxy_hashes(proxy)?;
    let offset_bytes_len = count.checked_add(1).and_then(|n|n.checked_mul(4))
        .context("curve offsets byte length overflow")?;
    let total_len = 8usize
        .checked_add(32 + 32 + 8)
        .and_then(|v| v.checked_add(n.checked_mul(16)?))
        .and_then(|v| v.checked_add(offset_bytes_len))
        .ok_or_else(|| anyhow!("BAHAIR01 payload size overflow"))?;
    let mut data = Vec::new();
    data.try_reserve_exact(total_len)
        .context("allocating BAHAIR01 payload")?;
    data.extend_from_slice(b"BAHAIR01");
    data.extend_from_slice(&pos_hash);
    data.extend_from_slice(&tri_hash);
    data.extend_from_slice(&u32::try_from(n)?.to_le_bytes());
    data.extend_from_slice(&u32::try_from(count)?.to_le_bytes());
    for v in positions {
        ensure!(v.is_finite(),"non-finite strand position");
        data.extend_from_slice(&color_bytes(v));
    }
    for v in radii {
        ensure!(v.is_finite() && v>=0.0,"invalid strand radius {v}");
        data.extend_from_slice(&color_bytes(v));
    }
    data.extend_from_slice(&0u32.to_le_bytes());
    let mut previous = 0;
    for end in ends {
        ensure!(end.saturating_sub(previous)>=2 && end<=n,"invalid strand offsets");
        data.extend_from_slice(&u32::try_from(end)?.to_le_bytes());
        previous = end;
    }
    ensure!(previous==n && data.len()==total_len,"mismatched strand key arrays");
    Ok(data)
}

pub(in crate::blend_bridge) struct EvaluatedHair {
    pub keys: Vec<u8>,
    pub attributes: Vec<ba_blend::strands::StrandAttribute>,
    pub points: usize,
    pub strands: usize,
    pub material: Option<u64>,
}

/// Named strand values the bound material reads, addressed by geometry so a
/// deforming groom resends only its keys.
pub(in crate::blend_bridge) fn stage_attributes(
    file: &Blend<'_>,
    scene: &mut Scene,
    objects: &[ba_blend::scene::Object],
    object_id: &impl Fn(u64) -> Id,
    evaluated: &std::collections::HashMap<Id,std::sync::Arc<EvaluatedHair>>,
) -> Result<()> {
    let mut staged = HashSet::new();
    for object in objects {
        let Some(geometry) = scene
            .entities
            .get(&object_id(object.old))
            .map(|e| e.geometry)
        else {
            continue;
        };
        let Some(mesh) = scene.meshes.get(&geometry) else {
            continue;
        };
        if !staged.insert(geometry) { continue; }
        let authored = file.get(object.data).filter(|cv| cv.ty()=="Curves");
        let evaluated = evaluated.get(&geometry);
        if evaluated.is_none() && authored.is_none() { continue; }
        if let Some(hair) = evaluated {
            let h = wire::slab_hash(13,1,1,hair.keys.len() as u64,&hair.keys);
            scene.assets.0.entry(h[..16].try_into().unwrap()).or_insert_with(||hair.keys.clone().into());
        }
        let mut wanted = HashSet::new();
        let mut uses_uv = false;
        for node in mesh
            .slots
            .iter()
            .filter_map(|slot| scene.materials.get(slot))
            .flat_map(|material| material.nodes.values())
        {
            uses_uv |= matches!(
                node.ty,
                "image_texture" | "normal_map" | "texture_coordinate" | "uvmap"
            );
            if let Some(ShaderValue::Str(name)) = node.params.get("attribute") {
                let name = name
                    .strip_prefix(".cycles.attr.")
                    .or_else(|| name.strip_prefix(".cycles.uv."))
                    .unwrap_or(name);
                wanted.insert(name.to_owned());
            }
        }
        let owned;
        let (points,strands,attributes) = if let Some(hair) = evaluated {
            (hair.points,hair.strands,hair.attributes.as_slice())
        } else {
            let cv = authored.unwrap();
            let Some((mut points,mut strands,mut attrs)) = ba_blend::strands::try_attributes(cv)
                .with_context(||format!("Curves '{}': reading strand attributes",cv.id_name()))?
            else { continue; };
            if strands != 0 {
                let offsets=strand_offsets(cv,points,strands)?;
                let retained=renderable_ranges(&offsets).count();
                if retained < strands {
                    for attr in &mut attrs {
                        let width=usize::from(attr.width);
                        let mut write=0;
                        for (i,range) in renderable_ranges(&offsets) {
                            let r=if attr.per_strand { i..i+1 } else { range };
                            let count=r.len()*width;
                            attr.values.copy_within(r.start*width..r.end*width,write);
                            write+=count;
                        }
                        attr.values.truncate(write);
                    }
                    points-=strands-retained;
                    strands=retained;
                }
            }
            owned = attrs;
            (points,strands,owned.as_slice())
        };
        // Prefer Blender's attachment UV name, then the first per-strand pair.
        let uv = attributes
            .iter()
            .position(|a| a.per_strand && a.width == 2 && a.name == SURFACE_UV)
            .or_else(|| attributes.iter().position(|a| a.per_strand && a.width == 2))
            .filter(|_| uses_uv);
        let kept: Vec<_> = attributes
            .iter()
            .enumerate()
            .filter(|(index, a)| {
                uv == Some(*index) || wanted.contains(&a.name)
                    || (a.name == "velocity" && !a.per_strand && a.width == 3)
            })
            .collect();
        if kept.is_empty() {
            continue;
        }
        let mut total_len = 8usize + 16 + 12;
        for (_, a) in &kept {
            let entry_len = 4usize
                .checked_add(a.name.len())
                .and_then(|v| v.checked_add(4))
                .and_then(|v| v.checked_add(a.values.len().checked_mul(4)?))
                .ok_or_else(|| anyhow!("BAHAIR03 attribute '{}' size overflow", a.name))?;
            total_len = total_len
                .checked_add(entry_len)
                .ok_or_else(|| anyhow!("BAHAIR03 payload size overflow"))?;
        }
        let mut data = Vec::new();
        data.try_reserve_exact(total_len)
            .context("allocating BAHAIR03 payload")?;
        data.extend_from_slice(b"BAHAIR03");
        data.extend_from_slice(&geometry);
        data.extend_from_slice(&u32::try_from(points)?.to_le_bytes());
        data.extend_from_slice(&u32::try_from(strands)?.to_le_bytes());
        data.extend_from_slice(&u32::try_from(kept.len())?.to_le_bytes());
        for (index, a) in kept {
            data.extend_from_slice(&u32::try_from(a.name.len())?.to_le_bytes());
            data.extend_from_slice(a.name.as_bytes());
            data.extend_from_slice(&[
                u8::from(a.per_strand),
                a.width,
                u8::from(uv == Some(index)),
                0,
            ]);
            for &v in &a.values {
                data.extend_from_slice(&color_bytes(v));
            }
        }
        let h = wire::slab_hash(13, 1, 1, data.len() as u64, &data);
        scene.assets.0.insert(h[..16].try_into().unwrap(), data.into());
    }
    Ok(())
}

pub(in crate::blend_bridge) fn stage_with_proxies(
    file: &Blend<'_>,
    scene: &mut Scene,
    linked: &BTreeMap<u64, Mesh>,
) -> Result<()> {
    for cv in file.ids("CV") {
        if let Some(bytes) = strands(file, cv, linked.get(&cv.old()))
            .with_context(|| format!("Curves '{}': staging strand keys", cv.id_name()))?
        {
            let h = wire::slab_hash(13, 1, 1, bytes.len() as u64, &bytes);
            scene
                .assets
                .0
                .entry(h[..16].try_into().unwrap())
                .or_insert(bytes.into());
        }
    }
    Ok(())
}

#[cfg(test)]
pub(super) fn stage(file: &Blend<'_>, scene: &mut Scene) -> Result<()> {
    stage_with_proxies(file, scene, &BTreeMap::new())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dom::{Kind, NativeEngine};

    #[test]
    fn stages_default_radius_and_large_finite_coordinates() {
        let mut engine = NativeEngine::new().expect("engine");
        let cv = engine.create(Kind::Curves, "LargeHair").expect("cv");
        engine.curves_add(cv, &[2]).expect("add");
        engine
            .curves_attribute_set_floats(
                cv,
                "position",
                "POINT",
                3,
                &[0.0, 0.0, 0.0, 0.0, 0.0, 2.0e10],
            )
            .expect("pos");
        // No explicit radius attribute: defaults to 0.01 instead of dropping BAHAIR01.
        let mut scene = Scene::default();
        stage(engine.document(), &mut scene).expect("stage");
        let hair = scene
            .assets
            .0
            .values()
            .find(|b| b.starts_with(b"BAHAIR01"))
            .expect("BAHAIR01 staged");
        assert_eq!(u32::from_le_bytes(hair[72..76].try_into().unwrap()), 2);
        assert_eq!(u32::from_le_bytes(hair[76..80].try_into().unwrap()), 1);
        let r0 = f32::from_le_bytes(hair[80 + 24..80 + 28].try_into().unwrap());
        assert_eq!(r0, DEFAULT_RADIUS);
    }

    #[test]
    fn rejects_negative_radius_and_leaves_single_point_strands_out() {
        let mut engine = NativeEngine::new().expect("engine");
        let cv = engine.create(Kind::Curves, "BadRadius").expect("cv");
        engine.curves_add(cv, &[2]).expect("add");
        engine
            .curves_attribute_set_floats(cv, "position", "POINT", 3, &[0.0, 0.0, 0.0, 0.0, 0.0, 1.0])
            .expect("pos");
        let err = engine
            .curves_attribute_set_floats(cv, "radius", "POINT", 1, &[-0.1, 0.1])
            .and_then(|()| engine.flush_deferred());
        assert!(err.is_err(), "negative strand radius must fail loudly");

        // Blender keeps a strand of one point in the file and draws nothing for it.
        let staged = |sizes: &[i32]| {
            let mut engine = NativeEngine::new().expect("engine2");
            let cv = engine.create(Kind::Curves, "OnePoint").expect("cv2");
            engine.curves_add(cv, sizes).expect("add2");
            let n = sizes.iter().map(|&s| s as usize).sum::<usize>();
            let points: Vec<f32> = (0..n * 3).map(|i| i as f32).collect();
            engine.curves_attribute_set_floats(cv, "position", "POINT", 3, &points).expect("pos2");
            engine.flush_deferred().expect("flush");
            let mut scene = Scene::default();
            stage(engine.document(), &mut scene).expect("stage");
            scene.assets.0.values().find(|b| b.starts_with(b"BAHAIR01")).map(|hair| {
                let at = |o: usize| u32::from_le_bytes(hair[o..o + 4].try_into().unwrap());
                (at(72), at(76))
            })
        };
        assert_eq!(staged(&[1]), None);
        assert_eq!(staged(&[1, 2]), Some((2, 1)));
    }
}