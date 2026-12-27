use super::{Extension, format_error, point_orientation};
use ruzstd::decoding::StreamingDecoder;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::io::{self, Cursor, Read, Seek, SeekFrom};

const SAFE_ORBIT: u32 = 0xADBE0002;
const GEOREFERENCE: u32 = 0x4E530001;
const CUSTOM: u32 = 0x4E530002;
const FRAME_MAGIC: u32 = 0x184D2A53;

pub(super) fn metadata(record: &Extension) -> Option<(&'static str, Value)> {
    let src=record.payload.as_slice();
    let f32_at=|offset|src.get(offset..offset+4)?.try_into().ok().map(f32::from_le_bytes);
    let f64_at=|offset|src.get(offset..offset+8)?.try_into().ok().map(f64::from_le_bytes);
    match record.kind {
        SAFE_ORBIT => {
            let limits=[f32_at(0)?,f32_at(4)?,f32_at(8)?];
            limits.iter().all(|x|x.is_finite()).then(||("spz_safe_orbit_camera",json!({
                "elevation_min":limits[0],"elevation_max":limits[1],"radius_min":limits[2]})))
        }
        GEOREFERENCE => {
            let flags=*src.get(1)?;
            let encoding=(flags>>1)&3;
            let len=u16::from_le_bytes(src.get(2..4)?.try_into().ok()?) as usize;
            let crs=std::str::from_utf8(src.get(76..76+len)?).ok()?;
            if src[0]!=1 || encoding>1 || crs.is_empty() {return None;}
            if encoding==0 && (!crs.bytes().all(|b|b.is_ascii_graphic() && b!=b'@')
                || !crs.split_once(':').is_some_and(|(a,b)|!a.is_empty() && !b.is_empty() && !b.contains(':'))) {return None;}
            let origin=[f64_at(4)?,f64_at(12)?,f64_at(20)?];
            let rotation=[f64_at(28)?,f64_at(36)?,f64_at(44)?,f64_at(52)?];
            let scale=f64_at(60)?;
            let epoch=if flags&1!=0 {Some(f64_at(68)?)} else {None};
            let norm=rotation.iter().map(|v|v*v).sum::<f64>().sqrt();
            if !origin.iter().all(|v|v.is_finite()) || !norm.is_finite() || (norm-1.0).abs()>1e-6
                || !scale.is_finite() || scale<=0.0 || epoch.is_some_and(|v|!v.is_finite()) {return None;}
            let mut meta=json!({"origin":origin,"rotation_xyzw":rotation,"scale":scale,"crs":crs,"crs_encoding":encoding,"source_axes":"RUB"});
            if let Some(epoch)=epoch {meta["epoch"]=json!(epoch);}
            Some(("spz_georeference",meta))
        }
        _=>None,
    }
}

#[derive(Clone, Copy)]
struct Attr<'a> { name:&'a str, dim:usize, spatial:bool, bits:u8, data:&'a [u8] }

fn attr(mut src:&[u8]) -> Option<Attr<'_>> {
    let name_len=u16::from_le_bytes(take(&mut src)?) as usize;
    let (name,rest)=src.split_at_checked(name_len)?;
    if name.is_empty() || !name.iter().all(|b|(b' '..=b'~').contains(b)) {return None;}
    src=rest;
    let dim=u16::from_le_bytes(take(&mut src)?) as usize;
    let [semantic,bits]=take(&mut src)?;
    if dim==0 || semantic>1 || semantic==1 && dim%3!=0 || !matches!(bits,1..=16|32) {return None;}
    Some(Attr{name:std::str::from_utf8(name).ok()?,dim,spatial:semantic==1,bits,data:src})
}

fn take<const N:usize>(src:&mut &[u8]) -> Option<[u8;N]> {
    let (value,rest)=src.split_at_checked(N)?;
    *src=rest;
    value.try_into().ok()
}

fn frames(attr:Attr<'_>,file:&mut (impl Read+Seek),stream:(u64,u64,u64),points:usize,limit:u64) -> io::Result<Vec<f32>> {
    let (start,length,core)=stream;
    let count=points.checked_mul(attr.dim).ok_or_else(||format_error("SPZ custom attribute exceeds memory limit"))?;
    let bytes=u64::try_from(count).unwrap_or(u64::MAX).saturating_mul(u64::from(attr.bits.div_ceil(8)));
    if count as u64>limit/4 || bytes>limit {return Err(format_error("SPZ custom attribute exceeds memory limit"));}
    let src=attr.data;
    let parse=|| -> Option<(&[u8],&[u8],&[u8])> {
        let sizes=if attr.bits==32 {0} else {attr.dim*4};
        let (min,rest)=src.split_at_checked(sizes)?;
        let (max,mut rest)=rest.split_at_checked(sizes)?;
        let frames=u32::from_le_bytes(take(&mut rest)?) as usize;
        Some((min,max,rest.get(..frames.checked_mul(24)?)?))
    };
    let (min,max,frames)=parse().ok_or_else(||format_error("truncated SPZ custom attribute table"))?;
    let mut used=0u64;
    let mut ranges=Vec::with_capacity(frames.len()/24);
    for mut frame in frames.chunks_exact(24) {
        let [offset,packed,size]=std::array::from_fn(|_|u64::from_le_bytes(take(&mut frame).unwrap()));
        let end=offset.checked_add(8).and_then(|at|at.checked_add(packed))
            .filter(|&end|end<=length && offset>=core && packed<=u64::from(u32::MAX))
            .ok_or_else(||format_error("invalid SPZ extension frame range"))?;
        used=used.checked_add(size).filter(|&used|used<=bytes).ok_or_else(||format_error("invalid SPZ extension size"))?;
        ranges.push((offset,end));
    }
    ranges.sort_unstable();
    if used!=bytes || ranges.windows(2).any(|x|x[0].1>x[1].0) {return Err(format_error("inconsistent SPZ extension frames"));}
    let mut decoded=vec![0u8;bytes as usize];
    let mut cursor=Cursor::new(decoded.as_mut_slice());
    for mut frame in frames.chunks_exact(24) {
        let [offset,packed,size]=std::array::from_fn(|_|u64::from_le_bytes(take(&mut frame).unwrap()));
        file.seek(SeekFrom::Start(start+offset))?;
        let mut tag=[0u8;8];
        file.read_exact(&mut tag)?;
        if u32::from_le_bytes(tag[..4].try_into().unwrap())!=FRAME_MAGIC
            || u64::from(u32::from_le_bytes(tag[4..].try_into().unwrap()))!=packed {
            return Err(format_error("invalid SPZ extension frame tag"));
        }
        let pos=cursor.position() as usize;
        let mut reader=StreamingDecoder::new_with_max_window_size((&mut *file).take(packed),limit.min(128<<20)).map_err(io::Error::other)?;
        if reader.decoder.content_size()!=size {return Err(format_error("SPZ extension frame content size differs"));}
        reader.read_exact(&mut cursor.get_mut()[pos..pos+size as usize])?;
        if reader.read(&mut [0])?!=0 || reader.get_ref().limit()!=0 {return Err(format_error("invalid SPZ extension frame size"));}
        cursor.set_position((pos+size as usize) as u64);
    }
    let mut out=vec![0.0;count];
    if attr.bits==32 {
        for (component,plane) in decoded.chunks_exact(points.max(1)*4).enumerate() {
            for (point,bytes) in plane.chunks_exact(4).enumerate() {
                out[point*attr.dim+component]=f32::from_le_bytes(bytes.try_into().unwrap());
            }
        }
    } else {
        let width=usize::from(attr.bits.div_ceil(8));
        let cap=(1u32<<attr.bits)-1;
        for component in 0..attr.dim {
            let offset=component*points*width;
            let f=|bytes:&[u8]|f32::from_le_bytes(bytes[component*4..component*4+4].try_into().unwrap()) as f64;
            let (min,max)=(f(min),f(max));
            if !min.is_finite() || !max.is_finite() || min>max {return Err(format_error("invalid SPZ quantization range"));}
            for i in 0..points {
                let low=u32::from(decoded[offset+i]);
                let high=if width==2 {u32::from(decoded[offset+points+i])<<8} else {0};
                let level=low|high;
                if level>cap {return Err(format_error("invalid SPZ quantization level"));}
                out[i*attr.dim+component]=(min+f64::from(level)*(max-min)/f64::from(cap)) as f32;
            }
        }
    }
    Ok(out)
}

pub(super) fn columns(
    extensions:&[Extension],file:&mut (impl Read+Seek),stream:(u64,u64,u64),points:usize,coords:u32,limit:u64,
) -> Vec<(String,i64,Vec<u8>)> {
    let mut attrs=Vec::new();
    let mut counts=HashMap::new();
    for record in extensions.iter().filter(|r|r.kind==CUSTOM) {
        if let Some(attr)=attr(&record.payload) {
            *counts.entry(attr.name).or_insert(0usize)+=1;
            attrs.push(attr);
        }
    }
    let mut out=Vec::new();
    let mut names=HashSet::new();
    let mut remaining=limit/4;
    for attr in attrs.into_iter().filter(|attr|counts[attr.name]==1) {
        if attr.name.len()>55 || matches!(attr.name,"position"|"scale"|"rotation"|"radiance:base") || attr.name.starts_with("radiance:sh_") {continue;}
        let Ok(mut data)=frames(attr,file,stream,points,remaining) else {continue;};
        remaining=remaining.saturating_sub((data.len() as u64)*4);
        if attr.spatial && coords!=12 {
            for xyz in data.chunks_exact_mut(3) {xyz.copy_from_slice(&point_orientation(coords,[xyz[0],xyz[1],xyz[2]]));}
        }
        let typed=match attr.dim {1=>Some(5),2=>Some(6),3=>Some(7),4=>Some(13),16=>Some(8),_=>None};
        if let Some(kind)=typed {
            if names.insert(attr.name.to_owned()) {
                out.push((attr.name.to_owned(),kind,data.into_iter().flat_map(f32::to_le_bytes).collect()));
            }
        } else {
            for i in 0..attr.dim {
                let name=format!("{}[{i}]",attr.name);
                if names.insert(name.clone()) {
                    let column=data.iter().skip(i).step_by(attr.dim).flat_map(|x|x.to_le_bytes()).collect();
                    out.push((name,5,column));
                }
            }
        }
    }
    out
}
