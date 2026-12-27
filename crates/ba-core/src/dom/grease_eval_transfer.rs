use super::*;
use crate::dom::grease_pencil_splines::Spline;
use crate::blend_bridge::grease_nodes;
use crate::dom::render::grease_pencil::{entity_matrix,evaluated_layer_drawings};
use std::collections::HashMap;

pub struct GpEvaluatedLayer {
    pub layer:Option<Handle>,
    pub offsets:Vec<usize>,
    pub node_layer:Option<GpNodeLayer>,
    columns:Vec<(String,AttrType,u8,Vec<u8>)>,
    splines:Vec<Spline>,
    knots:Vec<u8>,
    groups:Vec<String>,
    weights:Vec<Vec<(usize,f32)>>,
}
pub struct GpNodeLayer {
    pub name:String,
    pub opacity:f32,
    pub world:Mat4,
    pub slots:Vec<Option<Handle>>,
    pub has_drawing:bool,
    pub source:Option<(Handle,Handle,usize)>,
}
#[derive(Clone,Copy)]
pub enum GpVectorAttribute<'a> {
    Record(gp::Attribute<'a>),
    Column(AttrType,&'a [u8]),
}
impl GpVectorAttribute<'_> {
    pub fn float<const N:usize>(self,i:usize)->Option<[f32;N]> {
        match self {
            Self::Record(a)=>a.float(i),
            Self::Column(_,a)=>{
                let v=a.get(i.checked_mul(N*4)?..(i+1).checked_mul(N*4)?)?.as_chunks::<4>().0;
                Some(std::array::from_fn(|j|f32::from_le_bytes(v[j])))
            },
        }
    }
    pub fn int(self,i:usize)->Option<i32> {
        match self {
            Self::Record(a)=>a.int(i),
            Self::Column(AttrType(0),a)=>Some(i32::from(*a.get(i)?)),
            Self::Column(AttrType(1),a)=>Some(i32::from(*a.get(i)? as i8)),
            Self::Column(AttrType(3),a)=>Some(i32::from_le_bytes(a.as_chunks::<4>().0.get(i).copied()?)),
            _=>None,
        }
    }
}

#[derive(Clone,Copy)]
pub enum GpVectorGeometry<'a> {
    Authored(Value<'a>),
    Evaluated(&'a GpEvaluatedLayer),
}
impl<'a> GpVectorGeometry<'a> {
    pub fn offsets(self)->Result<std::borrow::Cow<'a,[usize]>> {
        Ok(match self {
            Self::Authored(d)=>std::borrow::Cow::Owned(gp::offsets(d).ok_or_else(||ShimError::value("invalid drawing offsets"))?),
            Self::Evaluated(d)=>std::borrow::Cow::Borrowed(&d.offsets),
        })
    }
    pub fn attr(self,name:&str)->Option<GpVectorAttribute<'a>> {
        match self {
            Self::Authored(d)=>attribute(d,name).map(GpVectorAttribute::Record),
            Self::Evaluated(d)=>d.columns.iter().find(|a|a.0==name)
                .map(|a|GpVectorAttribute::Column(a.1,&a.3)),
        }
    }
    pub fn sample(self,curve:usize,offsets:&[usize],emit:impl FnMut(Vec3,&[(usize,f32)]))->bool {
        let scratch;
        let spline=match self {
            Self::Authored(d)=>{ scratch=Spline::read(d,curve,offsets); &scratch },
            Self::Evaluated(d)=>&d.splines[curve],
        };
        let pos=self.attr("position");
        let start=offsets[curve];
        let cyclic=self.attr("cyclic").and_then(|a|a.int(curve)).unwrap_or(0)!=0;
        spline.sample(offsets[curve+1]-start,cyclic,
            |i|Vec3::from_array(pos.and_then(|a|a.float(start+i)).unwrap_or([0.;3])),emit)
    }
    pub fn outline(coords:Vec<Vec3>,attrs:impl Fn(usize,bool)->f32,cyclic:bool,flat:[bool;2],matrix:Mat4)->Result<Vec<Vec<Vec3>>> {
        projection::vector_outline(coords,attrs,cyclic,flat,matrix)
    }
    pub fn nurbs_controls(self,curve:usize,range:Range<usize>,cyclic:bool)->Vec<(usize,[Vec3;3])> {
        let pos=self.attr("position");
        let positions:Vec<_>=range.map(|i|Vec3::from_array(pos.and_then(|a|a.float(i)).unwrap_or([0.;3]))).collect();
        let mode=self.attr("knots_mode").and_then(|a|a.int(curve)).unwrap_or(0) as u8;
        convert_types::nurbs_vector_controls(&positions,mode,cyclic)
    }
}

impl GpEvaluatedLayer {
    pub fn into_rna_columns(self) -> impl Iterator<Item = (String, AttrType, u8, Vec<u8>)> {
        self.columns.into_iter()
    }

    pub fn materials(&self)->impl Iterator<Item=i32>+'_ {
        let a=self.columns.iter().find(|(name,_,_,_)|name=="material_index");
        (0..self.offsets.len()-1).map(move |i|a.map_or(0,|(_,_,_,b)|i32::from_le_bytes(b[i*4..i*4+4].try_into().unwrap())))
    }
    pub(super) fn write(&self,e:&mut Edit<'_>,target:Key,transform:impl Fn(Vec3)->Vec3,map:Option<&[i32]>) -> Result<()> {
        write_offsets(e,target,&self.offsets)?;
        let points=*self.offsets.last().unwrap();
        let curves=self.offsets.len()-1;
        for (name,kind,domain,bytes) in &self.columns {
            let new;
            let count=if *domain==POINT {points}else{curves};
            let bytes=match name.as_str() {
                "position"=>{
                    new=bytes.as_chunks::<12>().0.iter().flat_map(|b| {
                        let b=b.as_chunks::<4>().0;
                        let p=Vec3::new(f32::from_le_bytes(b[0]),f32::from_le_bytes(b[1]),f32::from_le_bytes(b[2]));
                        floats::<3,12>(transform(p).to_array())
                    }).collect::<Vec<_>>();
                    &new
                },
                "material_index" if map.is_some()=>{
                    let map=map.unwrap();
                    new=bytes.as_chunks::<4>().0.iter().flat_map(|b|map.get(i32::from_le_bytes(*b) as usize).copied().unwrap_or(-1).to_le_bytes()).collect();
                    &new
                },
                _=>bytes,
            };
            attrs::store(e,target,gp::GEOMETRY,name,*kind,*domain,count,bytes)?;
        }
        if let Some(map)=map && curves>0 && !self.columns.iter().any(|a|a.0=="material_index") {
            let index=map.first().copied().unwrap_or(-1);
            attrs::store(e,target,gp::GEOMETRY,"material_index",INT,CURVE,curves,&index.to_le_bytes().repeat(curves))?;
        }
        if !self.knots.is_empty() {
            let knots=e.raw(target.owner,&self.knots)?;
            e.ptr(target,"geometry.custom_knots",knots.old)?;
            e.int(target,"geometry.custom_knot_num",(self.knots.len()/4) as i64)?;
        }
        if !self.groups.is_empty() {
            let groups:Vec<_>=self.groups.iter().map(String::as_str).collect();
            grease_pencil_weights::store(e,target,false,&groups,&self.weights)?;
        }
        Ok(())
    }
}
impl NativeEngine {
    pub fn gp_needs_evaluated_geometry(&self,object:Handle,data:Handle)->Result<bool> {
        let ob=self.value(object)?;
        if ob.list("modifiers").any(|m|m.int("modifier.mode")&1!=0) {return Ok(true);}
        let d=self.value(data)?;
        Ok(["tint_color","radius_offset"].into_iter().any(|name|gp::attr(d,gp::LAYER_ATTRIBUTES,name).is_some()))
    }

    pub fn gp_capture_evaluated(&self,object:Handle,data:Handle,export:bool,warnings:&mut Vec<String>)->Result<Vec<GpEvaluatedLayer>> {
        Ok(self.gp_capture_evaluated_data(object,data,export,warnings)?.1)
    }

    pub fn gp_capture_evaluated_data(&self,object:Handle,data:Handle,export:bool,warnings:&mut Vec<String>)
        ->Result<(Option<bool>,Vec<GpEvaluatedLayer>)> {
        let (snapshot,side)=self.preview_snapshot_and_sidecar();
        let file=side.blend();
        if file.get(object.old()).is_some_and(grease_nodes::has_nodes) {
            let frame=snapshot.root_record().frame;
            let world=Mat4::from_cols_array(&self.object_world_matrix(object)?);
            let (order_3d, output)=grease_nodes::drawings(file,object.old(),frame,|old|entity_matrix(&side,&snapshot,old),export)
                .map_err(|err|ShimError::unsupported(format!("Grease Pencil Geometry Nodes: {err}")))?
                .ok_or_else(||ShimError::value("missing evaluated Geometry Nodes output"))?;
            let mut out=Vec::with_capacity(output.len());
            for row in output {
                let source=row.source.map(|(object,owner,old,index)| {
                    let owner=self.handle(Key::id(owner))?;
                    Result::Ok((self.handle(Key::id(object))?,self.gp_owned(owner,old)?,index))
                }).transpose()?;
                let layer=source.filter(|&(_,h,_)|h.owner()==data.old()).map(|(_,h,_)|h);
                let slots=row.materials.into_iter().map(|old| {
                    if old==0 {Ok(None)}else{self.handle(Key::id(old)).map(Some)}
                }).collect::<Result<Vec<_>>>()?;
                let node_layer=Some(GpNodeLayer{name:row.name,opacity:row.opacity,world:world*row.transform,slots,has_drawing:row.has_drawing,source});
                let knots=if export {Vec::new()}else{row.knots.values().flat_map(|k|k.iter().flat_map(|x|x.to_le_bytes())).collect()};
                let mut result=GpEvaluatedLayer{layer,node_layer,offsets:row.offsets,columns:row.columns,
                    splines:Vec::new(),knots,groups:row.groups,weights:row.weights};
                if export {
                    let d=GpVectorGeometry::Evaluated(&result);
                    let ints=|name,i,default| d.attr(name).and_then(|a|a.int(i)).unwrap_or(default);
                    let scalar=|name,i,default| d.attr(name).and_then(|a|a.float::<1>(i)).map_or(default,|a|a[0]);
                    let vec=|name,i|d.attr(name).and_then(|a|a.float::<3>(i)).map(Vec3::from_array);
                    result.splines=result.offsets.windows(2).enumerate().map(|(i,r)| {
                        let resolution=ints("resolution",i,12).max(1) as usize;
                        match ints("curve_type",i,1) {
                            0=>Spline::Catmull(resolution),
                            2=>{
                                let handles=(r[0]..r[1]).map(|j|Some([
                                    (vec("handle_left",j)?,ints("handle_type_left",j,0)),
                                    (vec("handle_right",j)?,ints("handle_type_right",j,0))
                                ])).collect::<Option<_>>();
                                handles.map_or(Spline::Poly,|handles|Spline::Bezier{resolution,handles})
                            }
                            3=>{
                                let order=ints("nurbs_order",i,4).max(0) as usize;
                                let mode=ints("knots_mode",i,0);
                                let n=r[1]-r[0];
                                let cyclic=ints("cyclic",i,0)!=0;
                                if order<2 || n<order || mode==2 && n==order || cyclic && (mode==2||mode==3) && n%(order-1)!=0 {
                                    Spline::Poly
                                }else{
                                    let knots=if let Some(stored)=row.knots.get(&i) {
                                        let mut knots=stored.to_vec();
                                        if cyclic{gp::extend_cyclic_knots(&mut knots,order);}
                                        knots
                                    }else{crate::dom::grease_pencil_splines::knots(n,order,mode,cyclic)};
                                    let weights=(r[0]..r[1]).map(|j|scalar("nurbs_weight",j,1.)).collect();
                                    Spline::Nurbs{resolution,order,knots,weights}
                                }
                            }
                            _=>Spline::Poly,
                        }
                    }).collect();
                }
                out.push(result);
            }
            return Ok((Some(order_3d),out));
        }
        let draws=evaluated_layer_drawings(self,&side,&snapshot,object.old(),false,true,false,warnings)
            .ok_or_else(||ShimError::value("invalid evaluated Grease Pencil geometry"))?;
        let mut out=Vec::with_capacity(draws.len());
        for d in draws {
            let n=d.curves.len();
            let mut offsets=Vec::with_capacity(n+1);
            offsets.push(0usize);
            for s in &d.curves { offsets.push(offsets.last().unwrap()+s.count()); }
            let p=*offsets.last().unwrap();
            let has_bezier = d.curves.iter().any(|stroke| stroke.is_bezier());
            let mut layout:Vec<_>=gp::attributes(d.source,gp::GEOMETRY)
                .filter(|a|a.kind.size().is_some() && (has_bezier ||
                    !matches!(a.name, "handle_left" | "handle_right" | "handle_type_left" | "handle_type_right")))
                .map(|a|(a.name,(a.kind,if a.domain==1 {CURVE}else{a.domain}))).collect();
            for (name,layout_item) in [("position",(FLOAT3,POINT)),("curve_type",(INT8,CURVE)),("cyclic",(BOOLEAN,CURVE))]
                .into_iter().chain(d.curves.iter().flat_map(|s|s.derived_attributes())) {
                if !layout.iter().any(|a|a.0==name) { layout.push((name,layout_item)); }
            }
            if export {
                layout.retain(|a|matches!(a.0,"position"|"curve_type"|"cyclic"|"material_index"|"fill_id"|"hide_stroke"|
                    "radius"|"opacity"|"vertex_color"|"fill_color"|"start_cap"|"end_cap"|"miter_angle"|
                    "handle_left"|"handle_right"|"knots_mode"));
            }
            let mut columns=Vec::with_capacity(layout.len());
            for (name,(kind,dom)) in layout {
                let count=if dom==CURVE {n}else{p};
                let mut buf=Vec::with_capacity(kind.size().unwrap()*count);
                let a=attribute(d.source,name);
                for stroke in &d.curves {
                    stroke.write_attr(a,name,kind,dom,&mut buf).ok_or_else(||ShimError::value(format!("invalid evaluated Grease Pencil {name} attribute")))?;
                }
                columns.push((name.to_owned(),kind,dom,buf));
            }
            let mut knots=Vec::new();
            let mut weights=Vec::new();
            let splines=if export {
                d.curves.into_iter().map(|s|s.into_spline()).collect()
            }else{
                for stroke in &d.curves { stroke.write_knots(d.source,&mut knots); }
                if !d.groups.is_empty() {
                    weights=d.curves.iter().flat_map(|s|s.vertices().map(|(_,w)|w.to_vec())).collect();
                }
                Vec::new()
            };
            out.push(GpEvaluatedLayer {layer:Some(self.gp_owned(data,d.layer.old())?),node_layer:None,offsets,columns,splines,knots,groups:d.groups,weights});
        }
        Ok((None,out))
    }
    pub fn gp_has_node_modifier(&self,object:Handle)->Result<bool> {
        Ok(grease_nodes::has_nodes(self.value(object)?))
    }

    pub fn gp_evaluated_layer_keys(&self,object:Handle,layer:Handle,index:usize,frame:i32,node_input:bool)->Result<Vec<gp::Frame>> {
        let (_,side)=self.preview_snapshot_and_sidecar();
        let file=side.blend();
        let raw=file.get(object.old()).ok_or_else(||ShimError::removed("Grease Pencil source object"))?;
        let l=file.get(layer.old()).ok_or_else(||ShimError::removed("Grease Pencil source layer"))?;
        crate::dom::render::grease_pencil::evaluated_keys(file,raw,l,index,frame,node_input)
    }

    pub fn gp_layer_drawing_for_index(&self,layer:Handle,index:i32)->Result<Option<Handle>>{
        let data=self.value(self.gp_id(layer)?)?;
        gp::drawing_at(data,index).filter(|d|d.ty()==gp::DRAWING).map(|v|self.gp_owned(layer,v.old())).transpose()
    }

    pub fn gp_node_instance_sources(&self,object:Handle)->Result<Option<Vec<Handle>>> {
        if !self.gp_has_node_modifier(object)? {return Ok(None);}
        let (snapshot,side)=self.preview_snapshot_and_sidecar();
        grease_nodes::instance_sources(side.blend(),object.old(),snapshot.root_record().frame,|old|entity_matrix(&side,&snapshot,old))
            .map_err(|err|ShimError::unsupported(format!("Geometry Nodes instances: {err}")))?
            .map(|objects|objects.into_iter().map(|old|self.handle(Key::id(old))).collect()).transpose()
    }

    pub fn gp_particle_instance_sources(&self,object:Handle)->Result<Vec<Handle>> {
        let (snapshot,side)=self.preview_snapshot_and_sidecar();
        let scene=snapshot.root_record();
        let dir=self.doc.path.parent().unwrap_or_else(||std::path::Path::new("."));
        crate::blend_bridge::viewport_particle_sources(side.blend(),dir,object.old(),scene.frame as f32+scene.subframe)
            .map_err(|err|ShimError::unsupported(format!("viewport particle instances: {err}")))?
            .into_iter().map(|old|self.handle(Key::id(old))).collect()
    }

    pub fn gp_legacy_instance_domain(&self,object:Handle,faces:bool)->Result<bool> {
        let raw=self.evaluated_value(object)?;
        if !raw.list("modifiers").any(|m|m.int("modifier.mode")&1!=0) {
            let mesh=raw.follow("data").ok_or_else(||ShimError::missing("instance mesh"))?;
            return Ok(mesh.int(if faces {"faces_num"}else{"verts_num"})>0);
        }
        let (snapshot,side)=self.preview_snapshot_and_sidecar();
        grease_nodes::mesh_has_domain(side.blend(),object.old(),faces,|old|entity_matrix(&side,&snapshot,old))
            .map_err(|err|ShimError::unsupported(format!("legacy instance mesh: {err}")))
    }

    pub fn gp_deformed_positions(&self,object:Handle,data:Handle,scene:Handle)->Result<HashMap<u64,Vec<Vec3>>> {
        if self.value(object)?.ptr("modifiers.first")==0 { return Ok(HashMap::new()); }
        let (snapshot,side)=self.preview_snapshot_and_sidecar();
        let mut warnings=Vec::new();
        let edit_hints=self.value(object)?.int("mode")&(1|512|1024|2048)!=0;
        let eval=evaluated_layer_drawings(self,&side,&snapshot,object.old(),false,false,edit_hints,&mut warnings)
            .ok_or_else(||ShimError::value("invalid evaluated Grease Pencil geometry"))?;
        let frame=self.value(scene)?.int("r.cfra") as i32;
        let mut positions=HashMap::new();
        for d in eval {
            let layer=self.gp_owned(data,d.layer.old())?;
            let Some(key)=self.gp_frame_at(layer,frame)? else {continue;};
            let Some(draw)=self.gp_frame_drawing(layer,key)? else {continue;};
            let count=gp::counts(self.value(draw)?).map_or(0,|(points,_)|points);
            if let Some(hint)=d.edit_hint {
                if hint.len()==count {positions.insert(draw.old(),hint);}
            }else if d.curves.iter().map(|c|c.count()).sum::<usize>()==count {
                positions.insert(draw.old(),d.curves.iter().flat_map(|s|s.vertices().map(|(p,_)|Vec3::from_array(p))).collect());
            }
        }
        Ok(positions)
    }
}
