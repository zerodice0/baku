use super::*;

fn points(s: Value<'_>) -> impl Iterator<Item=Value<'_>> { s.array("points").take(s.int("tot_point").clamp(0,4096) as usize) }
fn selected(p: Value<'_>) -> bool { ["bezt.f1","bezt.f2","bezt.f3"].iter().any(|k|p.int(k)&1!=0) }
fn mask_visibility(l: Value<'_>) -> &'static str {
    if l.field("restrictflag").is_some(){"restrictflag"}else{"visibility_flag"}
}
fn eligible(l: Value<'_>) -> bool { l.int(mask_visibility(l))&3==0 }
fn set_selection(data: &mut [u8], layout: &PointLayout, on: bool) {
    for i in layout.selection {data[i]=(data[i]&!1)|u8::from(on);}
}

impl NativeEngine {
    pub fn vse_mask_batch(&mut self, mask: Handle, action: &str, option: &str, delta: [f32;2]) -> Result<()> {
        self.writable(mask)?;
        self.edit(|e|{
            let record=e.value(mask.key)?;
            let layers=record.list("masklayers").enumerate().filter(|(_,l)|eligible(*l)).collect::<Vec<_>>();
            let any=layers.iter().any(|(_,l)|l.list("splines").any(|s|points(s).any(selected)));
            let option=if option=="TOGGLE" {if any{"DESELECT"}else{"SELECT"}}else{option};
            for (li,layer) in layers {
                let layer_key=Key::data(mask.owner(),layer.old());
                let splines=layer.list("splines").collect::<Vec<_>>();
                if action=="hide" {
                    let was_selected=splines.iter().copied().any(|s|points(s).any(selected));
                    if was_selected==(option!="UNSELECTED") {
                        let field=mask_visibility(layer);
                        e.int(layer_key,field,layer.int(field)|1)?;
                        if li as i64==record.int("masklay_act") {e.int(mask.key,"masklay_act",-1)?;}
                        for s in splines {
                            let layout=PointLayout::new(s)?;
                            let data=e.bytes_mut(Key::data(mask.owner(),s.ptr("points")))?;
                            for p in data.chunks_exact_mut(layout.stride){set_selection(p,&layout,false);}
                        }
                    }
                    continue;
                }
                for s in splines.into_iter().filter(|s|s.int("tot_point")>0) {
                    let key=Key::data(mask.owner(),s.old());
                    let point_key=Key::data(mask.owner(),s.ptr("points"));
                    let layout=PointLayout::new(s)?;
                    let old=points(s).map(selected).collect::<Vec<_>>();
                    let count=old.len();
                    let any=old.iter().any(|&x|x);
                    let cyclic=s.int("flag")&2!=0;
                    let topology=matches!(action,"reverse"|"duplicate"|"delete");
                    if topology&&any&&layer.ptr("splines_shapes.first")!=0 {
                        return Err(ShimError::unsupported(format!("'mask.{action}' cannot change the topology of an animated mask")));
                    }
                    match action {
                        "selection" => {
                            let data=e.bytes_mut(point_key)?;
                            for (i,p) in data.chunks_exact_mut(layout.stride).enumerate() {
                                let prev=(i>0||cyclic)&&old[(i+count-1)%count];
                                let next=(i+1<count||cyclic)&&old[(i+1)%count];
                                let flag=match option{"SELECT"=>true,"DESELECT"=>false,"INVERT"=>!old[i],"LINKED"=>any,"MORE"=>prev||old[i]||next,"LESS"=>prev&&old[i]&&next,_=>old[i]};
                                set_selection(p,&layout,flag);
                            }
                        }
                        "cyclic" if any=>{
                            e.int(key,"flag",s.int("flag")^2)?;
                            layout.calculate_handles(e.bytes_mut(point_key)?,!cyclic);
                        }
                        "handles" if any=>{
                            let ty=HANDLES.iter().find(|x|x.0==option).map_or(1,|x|x.1) as u8;
                            let data=e.bytes_mut(point_key)?;
                            for (p,&sel) in data.chunks_exact_mut(layout.stride).zip(&old) {
                                if sel{p[layout.h1]=ty;p[layout.h2]=ty;}
                            }
                            layout.calculate_handles(data,cyclic);
                            if matches!(option,"ALIGNED"|"ALIGNED_DOUBLESIDE"){
                                let position=|d:&[u8],i:usize| {
                                    let at=i*layout.stride+layout.vector+12;
                                    glam::Vec2::new(read(d,at),read(d,at+4))
                                };
                                for i in 0..count {
                                    let prev=if i>0||cyclic{(i+count-1)%count}else{i};
                                    let next=if i+1<count||cyclic{(i+1)%count}else{i};
                                    let p=position(data,i);
                                    let tangent=position(data,next)-position(data,prev);
                                    let at=i*layout.stride;
                                    if !matches!(data[at+layout.h1],3|5)||!matches!(data[at+layout.h2],3|5){continue;}
                                    let off=at+layout.vector;
                                    let left=glam::Vec2::new(read(data,off),read(data,off+4))-p;
                                    let right=glam::Vec2::new(read(data,off+24),read(data,off+28))-p;
                                    if old[i]&&left.dot(tangent)>0.&&right.dot(tangent)<0.&&left.dot(right)<0. {
                                        for j in 0..12{data.swap(off+j,off+24+j);}
                                        continue;
                                    }
                                    let (adjust,direction,radius)=if old[i]&&left.dot(tangent)<0. {
                                        (off+24,left,right.length())
                                    }else{(off,right,left.length())};
                                    if direction.length_squared()>0. {
                                        let value=p-direction.normalize()*radius;
                                        write(data,adjust,value.x);write(data,adjust+4,value.y);
                                    }
                                }
                            }
                        }
                        "reverse" if any=>{
                            let mut data=Vec::with_capacity(count*layout.stride);
                            for p in points(s).collect::<Vec<_>>().into_iter().rev(){
                                let mut bytes=p.bytes().to_vec();
                                for j in 0..12{bytes.swap(layout.vector+j,layout.vector+24+j);}
                                bytes.swap(layout.h1,layout.h2);bytes.swap(layout.selection[0],layout.selection[2]);
                                data.extend(bytes);
                            }
                            let active=layer.ptr("act_point");
                            if active>=point_key.old && active<point_key.old+data.len() as u64 {
                                let i=(active-point_key.old)/layout.stride as u64;
                                e.ptr(layer_key,"act_point",point_key.old+(count as u64-1-i)*layout.stride as u64)?;
                            }
                            e.bytes_mut(point_key)?.copy_from_slice(&data);
                        }
                        "delete" if any=>{
                            if old.iter().all(|&x|x){e.unlink(layer_key,"splines",key)?;remove_spline(e,mask.owner(),s)?;}
                            else{
                                let size=old.iter().filter(|&&x|!x).count();
                                let new=e.add(mask.owner(),"MaskSplinePoint",size)?;
                                let mut output=Vec::with_capacity(size*layout.stride);
                                for (p,sel) in points(s).zip(old){
                                    if !sel{output.extend_from_slice(p.bytes());}
                                    else if p.ptr("uw")!=0 {e.delete(Key::data(mask.owner(),p.ptr("uw")))?;}
                                }
                                layout.calculate_handles(&mut output,cyclic);
                                e.bytes_mut(new)?.copy_from_slice(&output);
                                e.ptr(key,"points",new.old)?;e.int(key,"tot_point",size as i64)?;e.delete(point_key)?;
                            }
                            if layer.ptr("act_spline")==s.old(){e.ptr(layer_key,"act_spline",0)?;e.ptr(layer_key,"act_point",0)?;}
                        }
                        "duplicate" if any=>{
                            let raw=points(s).collect::<Vec<_>>();
                            let start=if cyclic&&old[0]&&old[count-1] {
                                old.iter().rposition(|&v|!v).map_or(0,|i|i+1)
                            }else{0};
                            let mut run=Vec::new();
                            for i in (0..count).map(|i|(start+i)%count).chain(std::iter::once(count)) {
                                if i<count && old[i] {run.push(i);continue;}
                                if run.is_empty(){continue;}
                                let closed=cyclic&&run.len()==count;
                                if run.iter().any(|&i|raw[i].ptr("uw")!=0){return Err(ShimError::unsupported("'mask.duplicate' cannot copy feather control points"));}
                                let duplicate=e.add(mask.owner(),"MaskSpline",1)?;
                                let dst=e.add(mask.owner(),"MaskSplinePoint",run.len())?;
                                e.int(duplicate,"flag",(s.int("flag")&!2)|if closed{2}else{0})?;
                                for field in ["weight_interp","offset_mode"]{e.int(duplicate,field,s.int(field))?;}
                                e.ptr(duplicate,"points",dst.old)?;e.int(duplicate,"tot_point",run.len() as i64)?;
                                let d=e.bytes_mut(dst)?;
                                for (&i,p) in run.iter().zip(d.chunks_exact_mut(layout.stride)) {
                                    p.copy_from_slice(raw[i].bytes());set_selection(p,&layout,true);
                                    for offset in [0,12,24] {
                                        let at=layout.vector+offset;
                                        write(p,at,read(p,at)+delta[0]);write(p,at+4,read(p,at+4)+delta[1]);
                                    }
                                }
                                e.push(layer_key,"splines",duplicate)?;
                                e.ptr(layer_key,"act_spline",duplicate.old)?;e.ptr(layer_key,"act_point",dst.old)?;
                                run.clear();
                            }
                            let data=e.bytes_mut(point_key)?;
                            for p in data.chunks_exact_mut(layout.stride){set_selection(p,&layout,false);}
                        }
                        _=>{}
                    }
                }
            }
            Ok(())
        })
    }

    pub fn vse_mask_add_primitive(&mut self, mask: Handle, center: [f32;2], radius: f32, circle: bool) -> Result<()> {
        let m=self.value(mask)?;
        let index=m.int("masklay_act");
        let layer=if index>=0 {
            m.list("masklayers").nth(index as usize).map(|l|self.handle(Key::data(mask.owner(),l.old()))).transpose()?
        }else{None};
        let layer=match layer {Some(l)=>l,None=>self.vse_mask_child(mask,"MaskLayer")?};
        let index=self.value(mask)?.list("masklayers").position(|l|l.old()==layer.old()).unwrap_or(0);
        self.vse_mask_batch(mask,"selection","DESELECT",[0.;2])?;
        let s=self.vse_mask_child(layer,"")?;
        self.edit(|e|{
            let initial=Key::data(mask.owner(),e.value(s.key)?.ptr("points"));
            let p=e.add(mask.owner(),"MaskSplinePoint",4)?;
            e.ptr(s.key,"points",p.old)?;e.int(s.key,"tot_point",4)?;e.int(s.key,"flag",2)?;
            e.delete(initial)?;
            let layout=PointLayout::new(e.value(s.key)?)?;
            let dirs=if circle{[[-1.,0.],[0.,1.],[1.,0.],[0.,-1.]]}else{[[-1.,-1.],[-1.,1.],[1.,1.],[1.,-1.]]};
            let data=e.bytes_mut(p)?;
            for (row,d) in data.chunks_exact_mut(layout.stride).zip(dirs){
                let co=[center[0]+radius*d[0],center[1]+radius*d[1]];
                write(row,layout.vector+12,co[0]);write(row,layout.vector+16,co[1]);
                row[layout.h1]=if circle{1}else{2};row[layout.h2]=row[layout.h1];set_selection(row,&layout,true);
            }
            if !circle||radius>0.{layout.calculate_handles(data,true);}
            e.int(mask.key,"masklay_act",index as i64)?;
            e.ptr(layer.key,"act_spline",s.old())?;e.ptr(layer.key,"act_point",p.old)
        })
    }

    pub fn vse_mask_move_to_layer(&mut self, mask: Handle, target: Handle) -> Result<()> {
        self.writable(mask)?;
        if target.owner()!=mask.owner() {
            return Err(ShimError::value("destination mask layer belongs to another mask"));
        }
        self.edit(|e|{
            let m=e.value(mask.key)?;
            let dest=e.value(target.key)?;
            if !eligible(dest){return Err(ShimError::value("destination mask layer is hidden or locked"));}
            for layer in m.list("masklayers").filter(|l|eligible(*l)&&l.old()!=target.old()){
                let from=Key::data(mask.owner(),layer.old());
                for s in layer.list("splines").filter(|s|points(*s).any(selected)){
                    if layer.ptr("splines_shapes.first")!=0||dest.ptr("splines_shapes.first")!=0{
                        return Err(ShimError::unsupported("'target_layer_name' cannot change animated mask topology"));
                    }
                    let spline=Key::data(mask.owner(),s.old());
                    e.unlink(from,"splines",spline)?;
                    e.push(target.key,"splines",spline)?;
                    if layer.ptr("act_spline")==s.old(){
                        e.ptr(target.key,"act_spline",s.old())?;
                        e.ptr(target.key,"act_point",layer.ptr("act_point"))?;
                        e.ptr(from,"act_spline",0)?;
                        e.ptr(from,"act_point",0)?;
                    }
                }
            }
            Ok(())
        })
    }

    pub fn vse_mask_set_active_layer(&mut self, mask: Handle, index: i64) -> Result<()> {
        self.writable(mask)?;
        self.edit(|e|e.int(mask.key,"masklay_act",index))
    }
}
