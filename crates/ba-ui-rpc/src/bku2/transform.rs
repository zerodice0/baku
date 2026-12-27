//! Modal Studio edits: one gesture per connection, resolved and applied on the session actor.
use super::{BufDec,BufEnc,check};
use std::io;

mod stroke;
pub use stroke::{StrokeDelta,StrokePoint,StrokeView};

#[derive(Clone,Copy,Debug,PartialEq)]
pub enum Kind { Translate,Rotate,Resize,Trackball,EdgeSlide,VertexSlide,
    /// `transform.transform` in a time editor, whose value is one scalar.
    TimeTranslate,TimeScale,TimeExtend,TimeSlide }
impl Kind {
    pub fn operator(self)->&'static str {
        match self {Self::Translate=>"transform.translate",Self::Rotate=>"transform.rotate",Self::Resize=>"transform.resize",
            Self::Trackball=>"transform.trackball",Self::EdgeSlide=>"transform.edge_slide",Self::VertexSlide=>"transform.vert_slide",
            Self::TimeTranslate|Self::TimeScale|Self::TimeExtend|Self::TimeSlide=>"transform.transform"}
    }
    pub fn time_mode(self)->Option<&'static str> {
        match self {Self::TimeTranslate=>Some("TIME_TRANSLATE"),Self::TimeScale=>Some("TIME_SCALE"),
            Self::TimeExtend=>Some("TIME_EXTEND"),Self::TimeSlide=>Some("TIME_SLIDE"),_=>None}
    }
}

#[derive(Clone,Copy,Debug,PartialEq)]
pub struct Ray {pub origin:[f64;3],pub direction:[f64;3]}

#[derive(Clone,Copy,Debug,PartialEq)]
pub struct Context {pub window:Option<u64>,pub area:u64,pub region:u64}

#[derive(Clone,Debug,PartialEq)]
pub enum Request {
    Begin {context:Context,kind:Kind,ray:Ray,constraint:[bool;3],orientation:Option<String>,correct_uv:bool},
    /// The pointer ray, with Blender's precision modifier (Shift).
    Ray(Ray,bool),
    Values([f64;3]),
    Commit,
    Cancel,
    StrokeBegin {context:Context,operator:String,view:StrokeView,invert:bool,point:StrokePoint},
    StrokeSamples(Vec<StrokePoint>),
}

/// Changed local coordinates grouped by the serialized object ID.
pub type MeshPositions=Vec<(u64,Vec<(u32,[f32;3])>)>;

#[derive(Clone,Debug,PartialEq)]
pub enum Result {
    Preview {matrix:[f64;16],header:String,mesh_positions:MeshPositions},
    Finished,
    Cancelled,
    Stroke(StrokeDelta),
    StrokeUnavailable {topology:bool},
}

fn write_vec<const N:usize>(out:&mut BufEnc,values:[f64;N])->io::Result<()> {
    for v in values {check(v.is_finite(),"non-finite transform input")?;out.u64(v.to_bits());}
    Ok(())
}
fn read_vec<const N:usize>(input:&mut BufDec<'_>)->io::Result<[f64;N]> {
    let mut values=[0.;N];
    for v in &mut values {*v=f64::from_bits(input.u64()?);check(v.is_finite(),"non-finite transform input")?;}
    Ok(values)
}
impl Ray {
    fn encode(self,out:&mut BufEnc)->io::Result<()> {write_vec(out,self.origin)?;write_vec(out,self.direction)}
    fn decode(input:&mut BufDec<'_>)->io::Result<Self> {Ok(Self{origin:read_vec(input)?,direction:read_vec(input)?})}
}
impl Context {
    fn encode(self,out:&mut BufEnc)->io::Result<()> {
        out.option(&self.window,|out,id|{out.u64(*id);Ok(())})?;
        out.u64(self.area);
        out.u64(self.region);
        Ok(())
    }
    fn decode(input:&mut BufDec<'_>)->io::Result<Self> {
        Ok(Self {window:input.option(|input|input.u64())?,area:input.u64()?,region:input.u64()?})
    }
}
impl Request {
    pub(super) fn encode(&self,out:&mut BufEnc)->io::Result<()> {
        match self {
            Self::Begin{context,kind,ray,constraint,orientation,correct_uv}=>{
                out.u8(0);
                context.encode(out)?;
                out.u8(match kind {Kind::Translate=>0,Kind::Rotate=>1,Kind::Resize=>2,Kind::Trackball=>3,Kind::EdgeSlide=>4,Kind::VertexSlide=>5,
                    Kind::TimeTranslate=>6,Kind::TimeScale=>7,Kind::TimeExtend=>8,Kind::TimeSlide=>9});
                ray.encode(out)?;
                for axis in constraint {out.bool(*axis);}
                out.option(orientation,|out,name|out.str(name))?;
                if !correct_uv {out.bool(false);}
            }
            Self::Ray(ray,precision)=>{out.u8(1);ray.encode(out)?;if *precision {out.bool(true);}}
            Self::Values(values)=>{out.u8(2);write_vec(out,*values)?;}
            Self::Commit=>out.u8(3),
            Self::Cancel=>out.u8(4),
            Self::StrokeBegin{context,operator,view,invert,point}=>{
                out.u8(5);
                context.encode(out)?;
                out.str(operator)?;
                view.encode(out)?;
                out.bool(*invert);
                point.encode(out)?;
            }
            Self::StrokeSamples(points)=>{
                out.u8(6);
                stroke::write_count(out,points.len())?;
                for point in points {point.encode(out)?;}
            }
        }
        Ok(())
    }
    pub(super) fn decode(input:&mut BufDec<'_>)->io::Result<Self> {
        Ok(match input.u8()? {
            0=>{
                let context=Context::decode(input)?;
                let kind=match input.u8()? {0=>Kind::Translate,1=>Kind::Rotate,2=>Kind::Resize,3=>Kind::Trackball,
                    4=>Kind::EdgeSlide,5=>Kind::VertexSlide,
                    6=>Kind::TimeTranslate,7=>Kind::TimeScale,8=>Kind::TimeExtend,9=>Kind::TimeSlide,_=>return Err(super::invalid("unknown transform mode"))};
                let ray=Ray::decode(input)?;
                let constraint=[input.bool()?,input.bool()?,input.bool()?];
                let orientation=input.option(|input|input.str())?;
                let correct_uv=input.remaining()==0||input.bool()?;
                Self::Begin{context,kind,ray,constraint,orientation,correct_uv}
            }
            1=>Self::Ray(Ray::decode(input)?,input.remaining()!=0&&input.bool()?),
            2=>Self::Values(read_vec(input)?),
            3=>Self::Commit,
            4=>Self::Cancel,
            5=>Self::StrokeBegin{context:Context::decode(input)?,operator:input.str()?,view:StrokeView::decode(input)?,
                invert:input.bool()?,point:StrokePoint::decode(input)?},
            6=>Self::StrokeSamples((0..stroke::read_count(input,24)?).map(|_|StrokePoint::decode(input)).collect::<io::Result<_>>()?),
            _=>return Err(super::invalid("unknown transform phase")),
        })
    }
}
impl Result {
    pub fn encode_preview<I:Copy+TryInto<u32>>(
        matrix:[f64;16],header:&str,mesh_positions:&[(u64,Vec<(I,[f32;3])>)],
    )->io::Result<Vec<u8>> {
        let table_bytes=if mesh_positions.is_empty(){0}else{
            4+mesh_positions.iter().map(|(_,vertices)|12+16*vertices.len()).sum::<usize>()
        };
        let mut out=BufEnc{bytes:Vec::with_capacity(133+header.len()+table_bytes),items:0};
        out.u8(0);
        write_vec(&mut out,matrix)?;
        out.str(header)?;
        if !mesh_positions.is_empty() {
            out.u32(u32::try_from(mesh_positions.len()).map_err(io::Error::other)?);
            for (object,vertices) in mesh_positions {
                out.u64(*object);
                out.u32(u32::try_from(vertices.len()).map_err(io::Error::other)?);
                for &(index,position) in vertices {
                    let i=index.try_into().map_err(|_|super::invalid("transform vertex index overflow"))?;
                    check(position.into_iter().all(f32::is_finite),"non-finite f32 in BKU2")?;
                    let values=[i,position[0].to_bits(),position[1].to_bits(),position[2].to_bits()];
                    let row=values.map(u32::to_le_bytes);
                    out.bytes.extend_from_slice(row.as_flattened());
                }
            }
        }
        Ok(out.bytes)
    }
    pub fn encode(&self)->io::Result<Vec<u8>> {
        let mut out=BufEnc::default();
        match self {
            Self::Preview{matrix,header,mesh_positions}=>return Self::encode_preview(*matrix,header,mesh_positions),
            Self::Finished=>out.u8(1),
            Self::Cancelled=>out.u8(2),
            Self::Stroke(delta)=>{out.u8(3);delta.encode(&mut out)?;}
            Self::StrokeUnavailable{topology}=>{out.u8(4);out.bool(*topology);}
        }
        Ok(out.bytes)
    }
    pub fn decode(data:&[u8])->io::Result<Self> {
        let mut input=BufDec::new(data);
        let result=match input.u8()? {
            0=>{
                let matrix=read_vec(&mut input)?;
                let header=input.str()?;
                let mut mesh_positions=Vec::new();
                if input.remaining()!=0 {
                    let count=input.u32()? as usize;
                    check(count<=input.remaining()/12,"incomplete transform object table")?;
                    mesh_positions.reserve(count);
                    for _ in 0..count {
                        let object=input.u64()?;
                        let count=input.u32()? as usize;
                        check(count<=input.remaining()/16,"incomplete transform vertex table")?;
                        let vertices=(0..count).map(|_|Ok((input.u32()?,input.f32_array()?))).collect::<io::Result<_>>()?;
                        mesh_positions.push((object,vertices));
                    }
                }
                Self::Preview{matrix,header,mesh_positions}
            }
            1=>Self::Finished,
            2=>Self::Cancelled,
            3=>Self::Stroke(StrokeDelta::decode(&mut input)?),
            4=>Self::StrokeUnavailable{topology:input.bool()?},
            _=>return Err(super::invalid("unknown transform result")),
        };
        input.finish()?;
        Ok(result)
    }
}
