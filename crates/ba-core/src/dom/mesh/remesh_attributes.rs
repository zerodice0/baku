use super::{MeshGeometry, OutAttr, Result, ShimError, decode_attr_elems, encode_attr_elems};
use crate::{blend_bridge::apimesh_corner_tris as corner_tris, bmesh::attrs::AttrElem, dom::geom::bvh::TriBvh};
use ba_blend::mesh::Mesh;
use glam::Vec3;
use rayon::prelude::*;
use std::collections::BTreeMap;

pub(super) struct Triangles { pub corners: Vec<[u32;3]>, pub faces: Vec<usize> }

pub(super) fn triangles(points:&[[f32;3]],corners:&[i32],offsets:&[i32],face_map:bool)->Triangles {
    let count=corners.len().saturating_sub(2*offsets.len().saturating_sub(1));
    let mut result=Triangles{corners:Vec::with_capacity(count),faces:Vec::with_capacity(if face_map{count}else{0})};
    let mut local=Vec::new();
    for (f,win) in offsets.windows(2).enumerate(){
        let (a,b)=(win[0] as usize,win[1] as usize);
        if corner_tris(b-a,|j|points[corners[a+j] as usize],&mut local) {
            result.corners.extend(local.iter().map(|t|t.map(|c|(c+a) as u32)));
            if face_map{result.faces.extend(std::iter::repeat_n(f,local.len()));}
        }
    }
    result
}

#[derive(Clone,Copy)]
struct Sample { corner:[u32;3], vertex:[u32;3], weight:[f32;3] }

pub(super) struct Projection {
    point:Vec<Sample>,
    pub edge:Vec<usize>,
    pub faces:Vec<usize>,
}

fn weighted([x,y,z]:[f32;3], w:[f32;3])->f32 {w[0]*x+w[1]*y+w[2]*z}

fn rotation_map([w,x,y,z]:[f32;4])->Vec3 {
    let axis=Vec3::new(x,y,z);
    let s=axis.length();
    if s<0.0005 {Vec3::ZERO}else{axis/s*(s.atan2(w)*2.0)}
}

fn blend_vector([a,b,c]:[Vec3;3],w:[f32;3])->Vec3 {a*w[0]+b*w[1]+c*w[2]}

fn blend_rotation(values:[[f32;4];3],w:[f32;3])->[f32;4] {
    use std::f32::consts::{PI,TAU};
    let v=blend_vector(values.map(rotation_map),w);
    let angle=v.length();
    if angle*angle<=1e-35{return [1.0,0.0,0.0,0.0];}
    let half=((angle+PI)%TAU-PI)*0.5;
    let xyz=v/angle*half.sin();
    [half.cos(),xyz.x,xyz.y,xyz.z]
}

fn matrix_parts(m:[f32;16])->(Vec3,[f32;4],Vec3) {
    let x=Vec3::new(m[0],m[1],m[2]);
    let y=Vec3::new(m[4],m[5],m[6]);
    let z=Vec3::new(m[8],m[9],m[10]);
    let scale=Vec3::new(x.length(),y.length(),z.length());
    let [x,y,z]=[x,y,z].map(Vec3::normalize_or_zero);
    let cy=x.x.hypot(x.y);
    let a=if cy>16.0*f32::EPSILON {
        let a=Vec3::new(y.z.atan2(z.z),(-x.z).atan2(cy),x.y.atan2(x.x));
        let b=Vec3::new((-y.z).atan2(-z.z),(-x.z).atan2(-cy),(-x.y).atan2(-x.x));
        let sum=|v:Vec3|v.x.abs()+v.y.abs()+v.z.abs();
        if sum(a)>sum(b){b}else{a}
    }else{Vec3::new((-z.y).atan2(y.y),(-x.z).atan2(cy),0.0)}*0.5;
    let (sx,cx)=a.x.sin_cos();let (sy,cy)=a.y.sin_cos();let (sz,cz)=a.z.sin_cos();
    let q=[cy*(cx*cz)+sy*(sx*sz),cy*(sx*cz)-sy*(cx*sz),cy*(sx*sz)+sy*(cx*cz),cy*(cx*sz)-sy*(sx*cz)];
    (Vec3::new(m[12],m[13],m[14]),q,scale)
}

fn blend_matrix(values:[[f32;16];3],w:[f32;3])->[f32;16] {
    let parts=values.map(matrix_parts);
    let loc=blend_vector(parts.map(|p|p.0),w);
    let [a,b,c,d]=blend_rotation(parts.map(|p|p.1),w).map(|x|std::f64::consts::SQRT_2*f64::from(x));
    let s=blend_vector(parts.map(|p|p.2),w);
    [
        (1.0-c*c-d*d) as f32*s.x,(a*d+b*c) as f32*s.x,(-a*c+b*d) as f32*s.x,0.0,
        (-a*d+b*c) as f32*s.y,(1.0-b*b-d*d) as f32*s.y,(a*b+c*d) as f32*s.y,0.0,
        (a*c+b*d) as f32*s.z,(-a*b+c*d) as f32*s.z,(1.0-b*b-c*c) as f32*s.z,0.0,
        loc.x,loc.y,loc.z,1.0,
    ]
}

fn mix(data_type:i16,values:[AttrElem;3],w:[f32;3])->AttrElem {
    use AttrElem::*;
    macro_rules! vector {($tag:ident,$a:expr,$b:expr,$c:expr,$cast:ty)=>{
        $tag(std::array::from_fn(|i|weighted([$a[i] as f32,$b[i] as f32,$c[i] as f32],w) as $cast))
    };}
    match values {
        [Bool(a),Bool(b),Bool(c)]=>Bool(weighted([a as u8 as f32,b as u8 as f32,c as u8 as f32],w)>=0.5),
        [Int8(a),Int8(b),Int8(c)]=>Int8(weighted([a as f32,b as f32,c as f32],w).round() as i8),
        [Int(a),Int(b),Int(c)]=>Int(weighted([a as f32,b as f32,c as f32],w).round() as i32),
        [Int2(a),Int2(b),Int2(c)]=>vector!(Int2,a,b,c,i32),
        [Int16_2(a),Int16_2(b),Int16_2(c)]=>vector!(Int16_2,a,b,c,i16),
        [Float(a),Float(b),Float(c)]=>Float(weighted([a,b,c],w)),
        [Float2(a),Float2(b),Float2(c)]=>vector!(Float2,a,b,c,f32),
        [Float3(a),Float3(b),Float3(c)]=>vector!(Float3,a,b,c,f32),
        [Float4x4(a),Float4x4(b),Float4x4(c)]=>Float4x4(blend_matrix([a,b,c],w)),
        [ColorFloat(a),ColorFloat(b),ColorFloat(c)] if data_type==11=>ColorFloat(blend_rotation([a,b,c],w)),
        [ColorFloat(a),ColorFloat(b),ColorFloat(c)]=>vector!(ColorFloat,a,b,c,f32),
        [ColorByte(a),ColorByte(b),ColorByte(c)]=>ColorByte(std::array::from_fn(|i|weighted([a[i] as f32,b[i] as f32,c[i] as f32],w) as u8)),
        _=>values[0],
    }
}

fn barycentric(p:Vec3,a:Vec3,b:Vec3,c:Vec3)->[f32;3] {
    let ab=b-a;let ac=c-a;
    let d1=ab.dot(p-a);let d2=ac.dot(p-a);
    if d1<=0.0&&d2<=0.0{return [1.0,0.0,0.0];}
    let d3=ab.dot(p-b);let d4=ac.dot(p-b);
    if d3>=0.0&&d4<=d3{return [0.0,1.0,0.0];}
    let vc=d1*d4-d3*d2;
    if vc<=0.0&&d1>=0.0&&d3<=0.0 {
        let ab=d1-d3;
        let v=if ab==0.0{0.0}else{d1/ab};
        return [1.0-v,v,0.0];
    }
    let d5=ab.dot(p-c);let d6=ac.dot(p-c);
    if d6>=0.0&&d5<=d6{return [0.0,0.0,1.0];}
    let vb=d5*d2-d1*d6;
    if vb<=0.0&&d2>=0.0&&d6<=0.0 {
        let ac=d2-d6;
        let w=if ac==0.0{0.0}else{d2/ac};
        return [1.0-w,0.0,w];
    }
    let va=d3*d6-d5*d4;
    if va<=0.0&&d4-d3>=0.0&&d5-d6>=0.0 {
        let bc=(d4-d3)+(d5-d6);
        let w=if bc==0.0{0.0}else{(d4-d3)/bc};
        return [0.0,1.0-w,w];
    }
    let inv=1.0/(va+vb+vc);
    let (v,w)=(vb*inv,vc*inv);
    [1.0-v-w,v,w]
}

fn map<T:Send>(n:usize,f:impl Fn(usize)->T+Sync+Send)->Vec<T>{
    if n>=1024{(0..n).into_par_iter().map(f).collect()}else{(0..n).map(f).collect()}
}

impl Projection {
    pub fn new(src:&Mesh,tess:&Triangles,dst:&MeshGeometry,points:bool,edges:bool,faces:bool)->Result<Self> {
        if !points&&!edges&&!faces{return Ok(Self{point:Vec::new(),edge:Vec::new(),faces:Vec::new()});}
        let xyz:Vec<_>=src.positions.iter().map(|p|p.map(f64::from)).collect();
        let triangles:Vec<_>=tess.corners.iter().map(|t|t.map(|i|src.corner_verts[i as usize] as u32)).collect();
        let tree=TriBvh::build(&xyz,&triangles);
        Self::with_tree(src, tess, dst, [points, edges, faces], &triangles, &tree)
    }

    pub(super) fn with_tree(src: &Mesh, tess: &Triangles, dst: &MeshGeometry,
        [points, edges, faces]: [bool; 3], triangles: &[[u32; 3]], tree: &TriBvh,
    ) -> Result<Self> {
        if !points && !edges && !faces {
            return Ok(Self {point: Vec::new(), edge: Vec::new(), faces: Vec::new()});
        }
        if tree.is_empty(){return Err(ShimError::value("cannot reproject attributes from an empty surface"));}
        let src_point=|i:i32|Vec3::from_array(src.positions[i as usize]);
        let dst_point=|i:i32|Vec3::from_array(dst.positions[i as usize]);
        let loc=|p:Vec3|tree.closest_point(p.to_array().map(f64::from)).expect("nonempty triangle tree");
        let point=if points{map(dst.positions.len(),|i|{
            let p=Vec3::from_array(dst.positions[i]);
            let j=loc(p).triangle as usize;
            let [a,b,c]=triangles[j].map(|i|src_point(i as i32));
            let weight=barycentric(p,a,b,c);
            Sample{corner:tess.corners[j],vertex:triangles[j],weight}
        })}else{Vec::new()};
        let edge=if edges{map(dst.edges.len(),|i|{
            let [a,b]=dst.edges[i];let p=(dst_point(a)+dst_point(b))*0.5;
            let f=tess.faces[loc(p).triangle as usize];
            let (lo,hi)=(src.face_offsets[f] as usize,src.face_offsets[f+1] as usize);
            let mut result=0;let mut best=f32::INFINITY;
            for &e in &src.corner_edges[lo..hi]{
                let [a,b]=src.edges[e as usize];
                let d=p.distance_squared((src_point(a)+src_point(b))*0.5);
                if d<best{best=d;result=e as usize;}
            }
            result
        })}else{Vec::new()};
        let faces=if faces{map(dst.face_offsets.len().saturating_sub(1),|i|{
            let (a,b)=(dst.face_offsets[i] as usize,dst.face_offsets[i+1] as usize);
            let p=match dst.corner_verts[a..b]{
                [a,b,c]=>(dst_point(a)+dst_point(b)+dst_point(c))/3.0,
                [a,b,c,d]=>(dst_point(a)+dst_point(b)+dst_point(c)+dst_point(d))/4.0,
                ref corners=>{
                    let w=1.0/corners.len() as f32;
                    corners.iter().fold(Vec3::ZERO,|p,&v|p+dst_point(v)*w)
                }
            };
            tess.faces[loc(p).triangle as usize]
        })}else{Vec::new()};
        Ok(Self{point,edge,faces})
    }

    pub fn attr(&self,src:&super::OldAttr,data:&[u8],header:ba_blend::Header,dst:&MeshGeometry)->Option<OutAttr>{
        let domain=src.domain;
        let n=match domain {0=>dst.positions.len(),1=>dst.edges.len(),2=>dst.face_offsets.len()-1,3=>dst.corner_verts.len(),_=>return None};
        if src.is_single {return None;}
        let values=decode_attr_elems(src.data_type,data,src.array_size as usize,false,header.endian)?;
        let out:Vec<_>=match domain{
            0=>self.point.iter().map(|s|mix(src.data_type,s.vertex.map(|i|values[i as usize]),s.weight)).collect(),
            1=>self.edge.iter().map(|&i|values[i]).collect(),
            2=>self.faces.iter().map(|&i|values[i]).collect(),
            _=>{
                let per_point:Vec<_>=self.point.iter().map(|s|mix(src.data_type,s.corner.map(|i|values[i as usize]),s.weight)).collect();
                dst.corner_verts.iter().map(|&i|per_point[i as usize]).collect()
            }
        };
        Some(OutAttr{name:src.name.clone(),data_type:src.data_type,domain,count:n,bytes:encode_attr_elems(src.data_type,&out,header.endian).into(),existing:None})
    }

    pub fn reorder(&mut self,points:&[usize],faces:&[usize]){
        if !self.point.is_empty()&&!points.is_empty(){self.point=points.iter().map(|&i|self.point[i]).collect();}
        if !self.faces.is_empty()&&!faces.is_empty(){self.faces=faces.iter().map(|&i|self.faces[i]).collect();}
    }

    pub fn uv(&self,src:&[[f32;2]],dst:&MeshGeometry)->Vec<[f32;2]>{
        let values:Vec<_>=self.point.iter().map(|s|std::array::from_fn(|j|weighted(s.corner.map(|i|src[i as usize][j]),s.weight))).collect();
        dst.corner_verts.iter().map(|&i|values[i as usize]).collect()
    }

    pub fn weights(&self,src:&Mesh)->Vec<Vec<(u32,f32)>>{
        if src.weights.is_empty(){return Vec::new();}
        self.point.iter().map(|sample|{
            let mut map=BTreeMap::new();
            for (i,w) in sample.vertex.into_iter().zip(sample.weight){
                for &(g,v) in &src.weights[i as usize]{*map.entry(g).or_insert(0.0)+=w*v;}
            }
            // Blender's writer adds an entry for any nonzero sample.
            map.into_iter().filter(|&(_,w)|w!=0.0).collect()
        }).collect()
    }
}
