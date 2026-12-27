use super::{BufDec,BufEnc,check};
use std::io;

#[derive(Clone,Debug,PartialEq)]
pub struct StrokeView {
    pub view:[f32;16],
    pub projection:[f32;16],
    pub size:[f32;2],
}

impl StrokeView {
    pub(super) fn encode(&self,out:&mut BufEnc)->io::Result<()> {
        out.f32_array(&self.view)?;
        out.f32_array(&self.projection)?;
        out.f32_array(&self.size)
    }
    pub(super) fn decode(input:&mut BufDec<'_>)->io::Result<Self> {
        Ok(Self {view:input.f32_array()?,projection:input.f32_array()?,size:input.f32_array()?})
    }
}

#[derive(Clone,Copy,Debug,PartialEq)]
pub struct StrokePoint {
    pub mouse:[f32;2],
    pub pressure:f32,
    pub time:f32,
    pub tilt:[f32;2],
}

impl StrokePoint {
    pub(super) fn encode(self,out:&mut BufEnc)->io::Result<()> {
        out.f32_array(&self.mouse)?;
        out.f32(self.pressure)?;
        out.f32(self.time)?;
        out.f32_array(&self.tilt)
    }
    pub(super) fn decode(input:&mut BufDec<'_>)->io::Result<Self> {
        Ok(Self {mouse:input.f32_array()?,pressure:input.f32()?,time:input.f32()?,tilt:input.f32_array()?})
    }
}

pub(super) fn write_count(out:&mut BufEnc,count:usize)->io::Result<()> {
    out.u32(u32::try_from(count).map_err(io::Error::other)?);
    Ok(())
}

pub(super) fn read_count(input:&mut BufDec<'_>,stride:usize)->io::Result<usize> {
    let count=input.u32()? as usize;
    check(count<=input.remaining()/stride,"incomplete brush gesture table")?;
    Ok(count)
}

#[derive(Clone,Debug,Default,PartialEq)]
pub struct StrokeDelta {
    pub object:u64,
    pub positions:Vec<(u32,[f32;3])>,
    pub colors:Vec<(u32,[f32;4])>,
    pub masks:Vec<(u32,[f32;1])>,
}

impl StrokeDelta {
    pub(super) fn encode(&self,out:&mut BufEnc)->io::Result<()> {
        fn rows<const N:usize>(out:&mut BufEnc,rows:&[(u32,[f32;N])])->io::Result<()> {
            write_count(out,rows.len())?;
            for (index,value) in rows {out.u32(*index);out.f32_array(value)?;}
            Ok(())
        }
        out.u64(self.object);
        rows(out,&self.positions)?;
        rows(out,&self.colors)?;
        rows(out,&self.masks)
    }
    pub(super) fn decode(input:&mut BufDec<'_>)->io::Result<Self> {
        fn rows<const N:usize>(input:&mut BufDec<'_>)->io::Result<Vec<(u32,[f32;N])>> {
            (0..read_count(input,4+4*N)?).map(|_|Ok((input.u32()?,input.f32_array()?))).collect()
        }
        Ok(Self {object:input.u64()?,positions:rows(input)?,colors:rows(input)?,masks:rows(input)?})
    }
}
