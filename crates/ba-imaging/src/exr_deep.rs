//! Decode the flattened view of deep scanline parts, without holding all samples in memory.
use anyhow::{Context, Result, bail, ensure};
use exr::{
    block::{UncompressedBlock, chunk::{Chunk, CompressedBlock}},
    image::FlatImage,
    meta::{BlockDescription, header::Header},
    prelude::{AnyChannel, AnyChannels, Blocks, Compression, Encoding, FlatSamples, Image, Layer,
        LineOrder, MetaData, SampleType, Vec2, f16},
};
use std::io::{Cursor, Read};

fn take<'a>(bytes:&mut &'a [u8], n:usize) -> Result<&'a [u8]> {
    ensure!(n<=bytes.len(),"truncated EXR chunk");
    let (head,tail)=bytes.split_at(n);
    *bytes=tail;
    Ok(head)
}

fn uint(bytes:&mut &[u8]) -> Result<usize> {
    Ok(usize::try_from(u64::from_le_bytes(take(bytes,8)?.try_into()?))?)
}

fn unpack<'a>(mut packed:&'a [u8], size:usize, compression:Compression,
              scratch:&mut Vec<u8>, output:&'a mut Vec<u8>) -> Result<&'a [u8]> {
    if packed.len()==size {return Ok(packed);}
    ensure!(packed.len()<size,"invalid deep EXR block size");
    scratch.clear();
    match compression {
        Compression::ZIP16 | Compression::ZIP1 => {
            flate2::read::ZlibDecoder::new(packed).take(size as u64+1).read_to_end(scratch)?;
        }
        Compression::RLE => while let Some((&count,tail))=packed.split_first() {
            packed=tail;
            let count=count as i8;
            if count<0 {
                let n=usize::from(count.unsigned_abs());
                ensure!(n<=size-scratch.len(),"deep EXR run exceeds block");
                scratch.extend_from_slice(take(&mut packed,n)?);
            }else{
                let n=count as usize+1;
                ensure!(n<=size-scratch.len(),"deep EXR run exceeds block");
                scratch.resize(scratch.len()+n,take(&mut packed,1)?[0]);
            }
        },
        _=>bail!("unsupported deep EXR compression {compression:?}"),
    }
    ensure!(scratch.len()==size,"deep EXR decompressed block has the wrong length");
    let mut previous=scratch[0];
    for v in &mut scratch[1..] {
        *v=v.wrapping_add(previous).wrapping_sub(128);
        previous=*v;
    }
    output.clear();
    output.resize(size,0);
    let (even,odd)=scratch.split_at(size.div_ceil(2));
    for ((&a,&b),pair) in even.iter().zip(odd).zip(output.chunks_exact_mut(2)) {pair.copy_from_slice(&[a,b]);}
    if size%2!=0 {output[size-1]=even[even.len()-1];}
    Ok(output)
}

fn samples(ty:SampleType, n:usize) -> FlatSamples {
    match ty {
        SampleType::F16=>FlatSamples::F16(vec![f16::ZERO;n]),
        SampleType::F32=>FlatSamples::F32(vec![0.;n]),
        SampleType::U32=>FlatSamples::U32(vec![0;n]),
    }
}

fn sample(ty:SampleType, bytes:&[u8], i:usize) -> f32 {
    match ty {
        SampleType::F16=>f16::from_bits(u16::from_le_bytes([bytes[i*2],bytes[i*2+1]])).to_f32(),
        SampleType::F32=>f32::from_le_bytes(bytes[i*4..i*4+4].try_into().expect("one sample")),
        SampleType::U32=>u32::from_le_bytes(bytes[i*4..i*4+4].try_into().expect("one sample")) as f32,
    }
}

fn deep(h:&Header, offsets:&[u8], bytes:&[u8], multi:bool, part:usize,
        budget:u64, out:&mut [AnyChannel<FlatSamples>]) -> Result<()> {
    ensure!(matches!(h.blocks,BlockDescription::ScanLines),"cannot read a deep-tiled OpenEXR as a scanline image");
    ensure!(matches!(h.compression,Compression::Uncompressed|Compression::RLE|Compression::ZIP1),"unsupported deep scanline EXR compression");
    ensure!(h.deep_data_version==Some(1),"unsupported deep EXR version");
    let alpha=h.channels.list.iter().position(|c|c.name.eq("A")).context("deep EXR has no A channel")?;
    ensure!(h.channels.list.iter().any(|c|c.name.eq("Z")),"deep EXR has no Z channel");
    let (w,height)=(h.layer_size.0,h.layer_size.1);
    ensure!(h.chunk_count==height,"invalid deep EXR scanline count");
    let mut cursor=offsets;
    let mut scratch=Vec::new();
    let mut table=Vec::new();
    let mut pixels=Vec::new();
    let mut rows=vec![false;height];
    let offsets:Vec<_>=h.channels.list.iter().scan(0,|at,c|{
        let start=*at;
        *at+=c.sample_type.bytes_per_sample();
        Some(start)
    }).collect();
    let mut result=vec![0.;out.len()];
    for _ in 0..height {
        let mut chunk=bytes.get(uint(&mut cursor)?..).context("invalid EXR chunk offset")?;
        if multi {ensure!(u32::from_le_bytes(take(&mut chunk,4)?.try_into()?) as usize==part,"invalid EXR part number");}
        let y=i32::from_le_bytes(take(&mut chunk,4)?.try_into()?);
        let row=usize::try_from(i64::from(y)-i64::from(h.own_attributes.layer_position.1))?;
        ensure!(row<height&&!std::mem::replace(&mut rows[row],true),"invalid deep scanline address");
        let counts_len=uint(&mut chunk)?;
        let data_len=uint(&mut chunk)?;
        let raw_len=uint(&mut chunk)?;
        let counts=unpack(take(&mut chunk,counts_len)?,w*4,h.compression,&mut scratch,&mut table)?;
        let data=take(&mut chunk,data_len)?;
        let last=u32::from_le_bytes(counts[w*4-4..].try_into()?) as usize;
        ensure!(last.checked_mul(h.channels.bytes_per_pixel)==Some(raw_len),"deep EXR sample count does not match pixel payload");
        ensure!((raw_len as u64)<=budget/2,"deep EXR scanline exceeds the allocation limit");
        let raw=unpack(data,raw_len,h.compression,&mut scratch,&mut pixels)?;
        let mut start=0;
        for (x,stop) in counts.chunks_exact(4).enumerate() {
            let stop=u32::from_le_bytes(stop.try_into()?) as usize;
            ensure!((start..=last).contains(&stop),"invalid deep EXR sample offsets");
            result.fill(0.);
            for i in start..stop {
                let remaining=1.-result[alpha];
                for ((r,c),&at) in result.iter_mut().zip(&h.channels.list).zip(&offsets) {
                    *r+=remaining*sample(c.sample_type,&raw[last*at..],i);
                }
                if result[alpha]>=1. {break;}
            }
            start=stop;
            for (channel,&value) in out.iter_mut().zip(&result) {
                if let FlatSamples::F32(dst)=&mut channel.sample_data {dst[row*w+x]=value;}
            }
        }
    }
    Ok(())
}

fn flat(meta:&MetaData,h:&Header,offsets:&[u8],bytes:&[u8],part:usize,out:&mut [AnyChannel<FlatSamples>]) -> Result<()> {
    let mut cursor=offsets;
    for _ in 0..h.chunk_count {
        let block=bytes.get(uint(&mut cursor)?..).context("invalid EXR chunk offset")?;
        let chunk=Chunk::read(&mut &block[..],meta)?;
        ensure!(chunk.layer_index==part,"invalid EXR part number");
        if matches!(&chunk.compressed_block,CompressedBlock::Tile(t) if t.coordinates.level_index!=Vec2(0,0)) {continue;}
        let block=UncompressedBlock::decompress_chunk(chunk,meta,false)?;
        for line in block.lines(&h.channels) {
            let info=line.location;
            let start=info.position.1*h.layer_size.0+info.position.0;
            let end=start+info.sample_count;
            match &mut out[info.channel].sample_data {
                FlatSamples::F16(values)=>for (v,src) in values[start..end].iter_mut().zip(line.value.chunks_exact(2)) {
                    *v=f16::from_bits(u16::from_ne_bytes([src[0],src[1]]));
                },
                FlatSamples::F32(values)=>for (v,src) in values[start..end].iter_mut().zip(line.value.chunks_exact(4)) {
                    *v=f32::from_ne_bytes(src.try_into()?);
                },
                FlatSamples::U32(values)=>for (v,src) in values[start..end].iter_mut().zip(line.value.chunks_exact(4)) {
                    *v=u32::from_ne_bytes(src.try_into()?);
                },
            }
        }
    }
    Ok(())
}

pub fn decode(bytes:&[u8], total_budget:u64) -> Result<FlatImage> {
    let mut cursor=Cursor::new(bytes);
    let meta=MetaData::read_from_buffered(&mut cursor,false)?;
    let first=meta.headers.first().context("missing EXR parts")?;
    let mut offsets=&bytes[cursor.position() as usize..];
    let multi=meta.requirements.is_multilayer();
    let mut layers=exr::prelude::SmallVec::new();
    let mut budget=total_budget.saturating_sub(bytes.len() as u64);
    for h in &meta.headers {
        let pixels=h.layer_size.0.checked_mul(h.layer_size.1).context("EXR size overflow")?;
        ensure!(pixels!=0,"empty EXR data window");
        let cost=(pixels as u64).checked_mul(h.channels.list.len() as u64).and_then(|n|n.checked_mul(24)).context("EXR size overflow")?;
        budget=budget.checked_sub(cost).context("EXR exceeds the image allocation limit")?;
        ensure!(h.channels.list.iter().all(|c|c.sampling==Vec2(1,1)),"subsampled EXR channel does not match its frame buffer");
    }
    for (part,h) in meta.headers.iter().enumerate() {
        let pixels=h.layer_size.0*h.layer_size.1;
        let part_offsets=take(&mut offsets,h.chunk_count.checked_mul(8).context("EXR chunk table overflow")?)?;
        let mut channels=AnyChannels::sort(h.channels.list.iter().map(|c|{
            AnyChannel {name:c.name.clone(),quantize_linearly:c.quantize_linearly,sampling:Vec2(1,1),
                sample_data:samples(if h.deep {SampleType::F32} else {c.sample_type},pixels)}
        }).collect());
        let mut attributes=h.own_attributes.clone();
        let encoding=if h.deep {
            deep(h,part_offsets,bytes,multi,part,budget,&mut channels.list)?;
            attributes.deep_image_state=None;
            Encoding{compression:Compression::ZIP16,blocks:Blocks::ScanLines,line_order:LineOrder::Increasing}
        }else{
            flat(&meta,h,part_offsets,bytes,part,&mut channels.list)?;
            Encoding{compression:h.compression,blocks:match h.blocks {BlockDescription::ScanLines=>Blocks::ScanLines,
                BlockDescription::Tiles(t)=>Blocks::Tiles(t.tile_size)},line_order:h.line_order}
        };
        layers.push(Layer::new(h.layer_size,attributes,encoding,channels));
    }
    Ok(Image{attributes:first.shared_attributes.clone(),layer_data:layers})
}
