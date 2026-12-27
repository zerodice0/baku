use super::*;

pub enum GpBakeSource {
    Drawing(Handle),
    Evaluated(eval_transfer::GpEvaluatedLayer),
}

impl NativeEngine {
    pub fn gp_bake_frames(&mut self,data:Handle,layers:&[(Handle,Vec<(i32,GpBakeSource,Mat4,usize)>)],
                          materials:&[Vec<i32>],reproject:impl Fn(Vec3)->Vec3) -> Result<()> {
        self.writable(data)?;
        self.edit(|e| {
            let mut addresses=Vec::new();
            for (layer,samples) in layers {
                let mut frames=Vec::with_capacity(samples.len());
                for (number,source,matrix,mapping) in samples {
                    if addresses.len()>=gp::MAX_RECORDS { return Err(ShimError::range("too many baked Grease Pencil drawings")); }
                    let target=e.add(data.old(),gp::DRAWING,1)?;
                    let mapping=*mapping;
                    frames.push(Frame {number:*number,index:addresses.len() as i32,flag:2,kind:0});
                    addresses.push(target.old);
                    let source=match source {
                        GpBakeSource::Drawing(d)=>e.value(d.key)?,
                        GpBakeSource::Evaluated(d)=>{
                            e.int(target,"geometry.attributes_active_index",-1)?;
                            d.write(e,target,|p|reproject(matrix.transform_point3(p)),Some(&materials[mapping]))?;
                            continue;
                        },
                    };
                    let offsets=gp::offsets(source).ok_or_else(||ShimError::value("invalid source drawing offsets"))?;
                    let p=*offsets.last().unwrap();
                    let n=offsets.len()-1;
                    e.int(target,"geometry.attributes_active_index",source.int("geometry.attributes_active_index"))?;
                    write_offsets(e,target,&offsets)?;
                    attrs::copy_map(e,source,target,gp::GEOMETRY,|a| {
                        match a.name {
                            "position"=>{
                                let mut positions=Vec::with_capacity(p*12);
                                for i in 0..p {
                                    let x=Vec3::from_array(a.float(i).ok_or_else(||ShimError::value("missing stroke point"))?);
                                    positions.extend_from_slice(&floats::<3,12>(reproject(matrix.transform_point3(x)).to_array()));
                                }
                                Ok(Some((p,positions)))
                            },
                            "material_index"=>{
                                let map=&materials[mapping];
                                let indices=(0..n).flat_map(|i|map.get(a.int(i).unwrap_or(0) as usize).copied().unwrap_or(-1).to_le_bytes()).collect();
                                Ok(Some((n,indices)))
                            },
                            _=>Ok(None),
                        }
                    })?;
                    if n!=0 && attribute(source,"material_index").is_none() {
                        let idx=materials[mapping].first().copied().unwrap_or(-1);
                        attrs::store(e,target,gp::GEOMETRY,"material_index",INT,CURVE,n,&idx.to_le_bytes().repeat(n))?;
                    }
                    if let Some(knots)=source.data("geometry.custom_knots") {
                        let k=e.raw(data.old(),knots)?;
                        e.ptr(target,"geometry.custom_knots",k.old)?;
                    }
                    let groups=grease_pencil_weights::names(source,false);
                    if !groups.is_empty() {
                        let weights=grease_pencil_weights::read(source,false,p,groups.len());
                        grease_pencil_weights::store(e,target,false,&groups,&weights)?;
                    }
                }
                write_frames(e,layer.key,&frames)?;
            }
            if !addresses.is_empty() {
                let ptr=address_array(e,data.old(),&addresses)?;
                e.ptr(data.key,"drawing_array",ptr)?;
                e.int(data.key,"drawing_array_size",addresses.len() as i64)?;
            }
            Ok(())
        })
    }
}
