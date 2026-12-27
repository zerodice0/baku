use super::*;
use crate::dom::screen_session::ScreenRuler;

const ANNOTATION: i64 = 1;
const LOCKED: i64 = 2;
const ACTIVE: i64 = 4;
const FRAME_LOCK: i64 = 1 << 6;

fn active_layer(data: Value<'_>) -> Option<Value<'_>> {
    data.list("layers").find(|v| v.int("flag") & ACTIVE != 0)
}
fn set_list(e: &mut Edit<'_>, owner: Key, path: &str, nodes: &[u64]) -> Result<()> {
    for (i,&old) in nodes.iter().enumerate() {
        let key = Key::data(owner.owner,old);
        e.ptr(key,"prev",i.checked_sub(1).map_or(0,|i| nodes[i]))?;
        e.ptr(key,"next",nodes.get(i+1).copied().unwrap_or(0))?;
    }
    e.ptr(owner,&format!("{path}.first"),nodes.first().copied().unwrap_or(0))?;
    e.ptr(owner,&format!("{path}.last"),nodes.last().copied().unwrap_or(0))
}
fn copy_stroke_deform(e:&mut Edit<'_>,stroke:Value<'_>,target:Key,indices:impl ExactSizeIterator<Item=usize>)->Result<()> {
    let n=indices.len();
    if stroke.ptr("dvert")==0 || n==0 { return e.ptr(target,"dvert",0); }
    let deform=stroke.follow("dvert").ok_or_else(||ShimError::value("invalid annotation deform vertices"))?;
    let dst=e.add(target.owner,"MDeformVert",n)?;
    for (j,i) in indices.enumerate() {
        let src=deform.at(i).ok_or_else(||ShimError::value("truncated annotation deform vertices"))?;
        let weights=src.int("totweight").max(0) as usize;
        let row=if weights==0 {0}else{
            let key=e.add(target.owner,"MDeformWeight",weights)?;
            let raw=src.data("dw").ok_or_else(||ShimError::value("invalid annotation deform weights"))?;
            let out=e.bytes_mut(key)?;
            out.copy_from_slice(raw.get(..out.len()).ok_or_else(||ShimError::value("truncated annotation deform weights"))?);
            key.old
        };
        field(e,dst,"MDeformVert",j,"dw",row)?;
        field(e,dst,"MDeformVert",j,"totweight",weights as u64)?;
        field(e,dst,"MDeformVert",j,"flag",src.int("flag") as u64)?;
    }
    e.ptr(target,"dvert",dst.old)
}
fn remove_stroke(e: &mut Edit<'_>, owner: u64, stroke: Value<'_>) -> Result<()> {
    if stroke.ptr("dvert")!=0 {
        for d in stroke.array("dvert").take(stroke.int("totpoints").max(0) as usize) {
            if d.ptr("dw")!=0 {e.delete(Key::data(owner,d.ptr("dw")))?;}
        }
        e.delete(Key::data(owner,stroke.ptr("dvert")))?;
    }
    for path in ["points","triangles"] {
        if stroke.ptr(path) != 0 { e.delete(Key::data(owner,stroke.ptr(path)))?; }
    }
    e.delete(Key::data(owner,stroke.old()))
}
pub(in crate::dom) fn remove_frame(e: &mut Edit<'_>, owner: u64, frame: Value<'_>) -> Result<()> {
    for stroke in frame.list("strokes") { remove_stroke(e,owner,stroke)?; }
    e.delete(Key::data(owner,frame.old()))
}

fn clone_annotation_strokes(e: &mut Edit<'_>, owner: u64, source: Value<'_>) -> Result<Vec<u64>> {
    source.list("strokes").map(|old| {
        let stroke = e.add(owner, "bGPDstroke", 1)?;
        e.bytes_mut(stroke)?.copy_from_slice(old.bytes());
        for (name, ty, n) in [
            ("points", "bGPDspoint", old.int("totpoints")),
            ("triangles", "bGPDtriangle", old.int("tot_triangles")),
        ] {
            if n <= 0 || old.ptr(name) == 0 { e.ptr(stroke, name, 0)?; continue; }
            let buf = e.add(owner, ty, n as usize)?;
            let src = old.data(name).ok_or_else(|| ShimError::value("truncated legacy annotation stroke"))?;
            let dst = e.bytes_mut(buf)?;
            dst.copy_from_slice(src.get(..dst.len()).ok_or_else(|| ShimError::value("truncated legacy annotation stroke"))?);
            e.ptr(stroke, name, buf.old)?;
        }
        copy_stroke_deform(e, old, stroke, 0..old.int("totpoints").max(0) as usize)?;
        Ok(stroke.old)
    }).collect()
}

impl NativeEngine {
    pub(in crate::dom) fn annotation_rulers(&self,scene:Handle,frame:i32)->Vec<ScreenRuler> {
        let Some(data)=self.value(scene).ok().and_then(|v|v.follow("gpd")) else {return Vec::new();};
        let Some(layer)=data.list("layers").find(|l|l.int("flag")&(1<<14)!=0) else {return Vec::new();};
        let Some(frame)=layer.list("frames").take_while(|f|f.int("framenum")<=i64::from(frame)).last() else {return Vec::new();};
        frame.list("strokes").filter_map(|s|{
            let count=s.int("totpoints");
            if !matches!(count,2|3) {return None;}
            let points=s.follow("points")?;
            let read=|index|points.at(index).map(|p|[p.float("x"),p.float("y"),p.float("z")]);
            let a=read(0)?;
            let b=read(1)?;
            Some(ScreenRuler {
                points:if count==3 {[a,b,read(2)?]}else{[a,a,b]},
                is_angle:count==3,active:false,
            })
        }).collect()
    }

    pub fn annotation_save_rulers(&mut self,scene:Handle,frame:i32,rulers:&[ScreenRuler])->Result<()> {
        self.transaction(|engine|{
            let data=if let Some(data)=engine.gp_annotation(scene)? {data}else{
                let data=engine.create(Kind::Annotation,"Annotations")?;
                engine.edit(|e| {
                    e.int(data.key,"flag",ANNOTATION|2|4|16|512)?;
                    e.floats(data.key,"line_color",&[0.6,0.6,0.6,0.5])?;
                    e.floats(data.key,"pixfactor",&[1.])?;
                    e.int(data.key,"curve_edit_resolution",32)
                })?;
                engine.gp_annotation_set(scene,Some(data))?;
                data
            };
            engine.writable(data)?;
            let color=engine.with_user_preferences(|u|Ok(std::array::from_fn::<_,4,_>(|i|
                u.float(u.root(),&format!("gpencil_new_layer_col[{i}]")).unwrap_or([0.38,0.61,0.78,0.9][i]))))?;
            engine.edit(|e|{
                let layer=e.value(data.key)?.list("layers").find(|l|l.int("flag")&(1<<14)!=0)
                    .map(|v|Key::data(data.old(),v.old()));
                let layer=if let Some(layer)=layer {layer}else{
                    let key=e.add(data.old(),"bGPDlayer",1)?;
                    e.string(key,"info","RulerData3D")?;
                    e.int(key,"flag",1|(1<<14))?;
                    e.int(key,"thickness",1)?;
                    e.floats(key,"opacity",&[1.])?;
                    e.floats(key,"color",&color)?;
                    e.push(data.key,"layers",key)?;
                    key
                };
                let record=e.value(layer)?;
                let current=record.list("frames").find(|f|f.int("framenum")==i64::from(frame));
                let frame=if let Some(current)=current {
                    for stroke in current.list("strokes") {remove_stroke(e,data.old(),stroke)?;}
                    Key::data(data.old(),current.old())
                }else{
                    let mut frames:Vec<_>=record.list("frames").map(|f|(f.int("framenum"),f.old())).collect();
                    let at=frames.partition_point(|&(n,_)|n<i64::from(frame));
                    let key=e.add(data.old(),"bGPDframe",1)?;
                    e.int(key,"framenum",i64::from(frame))?;
                    frames.insert(at,(i64::from(frame),key.old));
                    set_list(e,layer,"frames",&frames.into_iter().map(|(_,id)|id).collect::<Vec<_>>())?;
                    key
                };
                let mut strokes=Vec::with_capacity(rulers.len());
                for ruler in rulers {
                    let stroke=e.add(data.old(),"bGPDstroke",1)?;
                    let points=if ruler.is_angle {&[0,1,2][..]}else{&[0,2][..]};
                    let storage=e.add(data.old(),"bGPDspoint",points.len())?;
                    e.ptr(stroke,"points",storage.old)?;
                    e.int(stroke,"totpoints",points.len() as i64)?;
                    e.int(stroke,"thickness",3)?;
                    e.int(stroke,"flag",1)?;
                    for path in ["hardness","fill_opacity_fac","uv_scale"] {e.floats(stroke,path,&[1.])?;}
                    e.floats(stroke,"aspect_ratio",&[1.,1.])?;
                    for (i,&index) in points.iter().enumerate() {
                        let [x,y,z]=ruler.points[index];
                        for (field_name,value) in [("x",x),("y",y),("z",z),("pressure",1.),("strength",1.)] {
                            field(e,storage,"bGPDspoint",i,field_name,u64::from(value.to_bits()))?;
                        }
                    }
                    strokes.push(stroke.old);
                }
                set_list(e,frame,"strokes",&strokes)?;
                e.ptr(layer,"actframe",frame.old)
            })
        })
    }
    pub(in crate::dom) fn editor_annotation_insert(&mut self, layer: Handle, number: i32, hold: bool) -> Result<()> {
        let raw = self.value(layer)?;
        if let Some(active) = raw.follow("actframe") {
            if raw.int("flag") & FRAME_LOCK != 0 || active.int("flag") & 1 != 0 { return Ok(()); }
        }
        self.writable(layer)?;
        self.edit(|e| {
            let raw = e.value(layer.key)?;
            let mut addrs = Vec::new();
            let mut source = None;
            let mut at = 0;
            for frame in raw.list("frames") {
                if frame.int("framenum") < i64::from(number) {
                    source = Some(frame);
                    at = addrs.len() + 1;
                }
                addrs.push(frame.old());
            }
            let key = e.add(layer.owner(), "bGPDframe", 1)?;
            if let Some(source) = source.filter(|_| hold) {
                let strokes = clone_annotation_strokes(e, layer.owner(), source)?;
                set_list(e, key, "strokes", &strokes)?;
                e.int(key, "key_type", source.int("key_type"))?;
            }
            e.int(key, "framenum", i64::from(number))?;
            addrs.insert(at, key.old);
            set_list(e, layer.key, "frames", &addrs)?;
            e.ptr(layer.key, "actframe", key.old)
        })
    }

    pub(in crate::dom) fn editor_annotation_clone_frame(e: &mut Edit<'_>, owner: u64, source: Value<'_>) -> Result<Key> {
        let key = e.add(owner, "bGPDframe", 1)?;
        e.bytes_mut(key)?.copy_from_slice(source.bytes());
        let strokes = clone_annotation_strokes(e, owner, source)?;
        set_list(e, key, "strokes", &strokes)?;
        Ok(key)
    }

    pub fn gp_annotation_erase(&mut self,owner:Handle,area:i64,events:&[glam::Vec2],radius:f32,
        project:impl Fn(i64,glam::Vec3)->Option<glam::Vec2>,
        occluded:impl Fn(&Self,glam::Vec3,glam::Vec2)->Result<bool>) -> Result<bool> {
        let Some(data)=self.gp_annotation(owner)? else { return Ok(false); };
        self.writable(data)?;
        let Some(layer)=active_layer(self.value(data)?) else { return Ok(false); };
        let flags=layer.int("flag");
        if flags&3!=0 { return Ok(false); }
        let depth_test=area==1 && flags&(1<<7)!=0;
        let Some(frame)=layer.follow("actframe") else { return Ok(false); };
        let frame=Key::data(data.old(),frame.old());
        let radius_squared=radius*radius;
        for &mouse in events {
            let mut hidden=std::collections::HashSet::new();
            if depth_test {
                for stroke in frame.value(self.document())?.list("strokes") {
                    if stroke.int("flag")&1==0 || stroke.int("totpoints")<2 {continue;}
                    for p in stroke.array("points").take(stroke.int("totpoints") as usize) {
                        let co=glam::Vec3::from_array([p.float("x"),p.float("y"),p.float("z")]);
                        if let Some(screen)=project(1,co) && occluded(self,co,screen.trunc())? {
                            hidden.insert(co.to_array().map(f32::to_bits));
                        }
                    }
                }
            }
            self.edit(|e| {
                let mut out=Vec::new();
                let mut head=Vec::new();
                let mut changed=false;
                for stroke in e.value(frame)?.list("strokes") {
                    let flag=stroke.int("flag");
                    let eligible=if flag&1!=0 {area==1} else if flag&4!=0 {area==6} else { flag&2==0 || area!=1 };
                    if !eligible { out.push(stroke.old()); continue; }
                    let n=stroke.int("totpoints").max(0) as usize;
                    let mut cut=vec![false;n];
                    let mut last:Option<(bool,bool)>=None;
                    for (i,p) in stroke.array("points").take(n).enumerate() {
                        let co=glam::Vec3::new(p.float("x"),p.float("y"),p.float("z"));
                        let q=project(flag,co).filter(|p|p.is_finite()).map(|p|p.trunc());
                        let is_inside=q.is_some_and(|p|p.distance_squared(mouse)<=radius_squared);
                        let invisible=hidden.contains(&co.to_array().map(f32::to_bits));
                        if n==1 {cut[i]=is_inside;}
                        if let Some((was_inside,was_invisible))=last {
                            if !was_invisible || !invisible {
                                cut[i-1]|=was_inside;
                                cut[i]|=is_inside;
                            }
                        }
                        last=Some((is_inside,invisible));
                    }
                    if n>0 && !cut.iter().any(|&b|b) { out.push(stroke.old()); continue; }
                    changed=true;
                    let mut runs=Vec::<std::ops::Range<usize>>::new();
                    let mut i=0;
                    while i<cut.len() {
                        if cut[i] { i+=1; continue; }
                        let a=i;
                        while i<cut.len()&&!cut[i] { i+=1; }
                        runs.push(a..i);
                    }
                    if !runs.is_empty() {
                        let raw=stroke.data("points").ok_or_else(||ShimError::value("truncated annotation points"))?;
                        let stride=e.file.dna().find("bGPDspoint").and_then(|i|e.file.dna().structure(i))
                            .ok_or_else(||ShimError::missing("annotation point SDNA"))?.size;
                        let times:Vec<_>=stroke.array("points").take(n).map(|p|p.float("time")).collect();
                        let mut write=|indices:&[usize], joined:bool| -> Result<u64> {
                            let key=e.add(data.old(),"bGPDstroke",1)?;
                            e.bytes_mut(key)?.copy_from_slice(stroke.bytes());
                            let points=e.add(data.old(),"bGPDspoint",indices.len())?;
                            e.ptr(key,"points",points.old)?;
                            e.ptr(key,"triangles",0)?;
                            e.int(key,"tot_triangles",0)?;
                            e.int(key,"totpoints",indices.len() as i64)?;
                            e.int(key,"flag",flag&!(1<<7))?;
                            let start=times[indices[0]];
                            for (i,&p) in indices.iter().enumerate() {
                                let from=p*stride;
                                e.bytes_mut(points)?[i*stride..(i+1)*stride].copy_from_slice(&raw[from..from+stride]);
                                let time=if joined {i as f32*0.01} else {(times[p]-start).max(0.)};
                                field(e,points,"bGPDspoint",i,"time",u64::from(time.to_bits()))?;
                            }
                            copy_stroke_deform(e,stroke,key,indices.iter().copied())?;
                            Ok(key.old)
                        };
                        if flag&(1<<7)!=0 && runs.len()>1 {
                            let end=runs.pop().unwrap();
                            let joined:Vec<_>=end.chain(runs.remove(0)).collect();
                            head.insert(0,write(&joined,true)?);
                        }
                        for run in runs { out.push(write(&run.collect::<Vec<_>>(),false)?); }
                    }
                    remove_stroke(e,data.old(),stroke)?;
                }
                if changed { head.extend(out); set_list(e,frame,"strokes",&head)?; }
                Ok(())
            })?;
        }
        Ok(true)
    }

    pub fn gp_annotation_record(&mut self, owner: Handle, number: i32, retain: bool,
                                strokes: &[(i64,Vec<([f32;3],f32,f32)>)]) -> Result<bool> {
        if !self.gp_annotation(owner)?.is_some_and(|g| self.gp_annotation_has_layer(g,false)) {
            self.gp_annotation_add_layer(owner,false)?;
        }
        let data = self.gp_annotation(owner)?.ok_or_else(||ShimError::missing("annotation data"))?;
        self.writable(data)?;
        let layer = active_layer(self.value(data)?).ok_or_else(|| ShimError::missing("annotation layer"))?;
        if layer.int("flag") & LOCKED != 0 { return Ok(false); }
        let layer_key=Key::data(data.old(),layer.old());
        self.edit(|e| {
            let layer=e.value(layer_key)?;
            let current=layer.follow("actframe");
            let held=current.filter(|f| layer.int("flag")&FRAME_LOCK!=0 || f.int("flag")&1!=0);
            let existing=held.or_else(||layer.list("frames").find(|f|f.int("framenum")==i64::from(number)));
            let mut previous_strokes=Vec::new();
            let frame=if let Some(f)=existing {
                previous_strokes.extend(f.list("strokes").map(|s|s.old()));
                Key::data(data.old(),f.old())
            } else {
                let key=e.add(data.old(),"bGPDframe",1)?;
                let mut frames:Vec<_>=layer.list("frames").map(|f|(f.int("framenum"),f.old())).collect();
                let at=frames.partition_point(|&(n,_)|n<i64::from(number));
                if retain && let Some(before)=at.checked_sub(1).and_then(|i|e.value(Key::data(data.old(),frames[i].1)).ok()) {
                    previous_strokes = clone_annotation_strokes(e, data.old(), before)?;
                }
                frames.insert(at,(i64::from(number),key.old));
                e.int(key,"framenum",i64::from(number))?;
                set_list(e,layer_key,"frames",&frames.into_iter().map(|(_,id)|id).collect::<Vec<_>>())?;
                key
            };
            for (flag,points) in strokes.iter().filter(|(_,p)| !p.is_empty()) {
                let stroke=e.add(data.old(),"bGPDstroke",1)?;
                let storage=e.add(data.old(),"bGPDspoint",points.len())?;
                e.ptr(stroke,"points",storage.old)?;
                e.int(stroke,"totpoints",points.len() as i64)?;
                e.int(stroke,"thickness",layer.int("thickness"))?;
                e.int(stroke,"flag",*flag)?;
                for name in ["fill_opacity_fac","hardness","uv_scale"] { e.floats(stroke,name,&[1.])?; }
                e.floats(stroke,"aspect_ratio",&[1.,1.])?;
                for (i,&([x,y,z],pressure,time)) in points.iter().enumerate() {
                    for (name,value) in [("x",x),("y",y),("z",z),("pressure",pressure),("time",time),("strength",1.)] {
                        field(e,storage,"bGPDspoint",i,name,u64::from(value.to_bits()))?;
                    }
                }
                previous_strokes.push(stroke.old);
            }
            set_list(e,frame,"strokes",&previous_strokes)?;
            e.ptr(layer_key,"actframe",frame.old)
        })?;
        Ok(true)
    }

    pub fn gp_annotation(&self, owner: Handle) -> Result<Option<Handle>> {
        let v = self.value(owner)?;
        Ok(v.follow("gpd").filter(|v| v.ty() == "bGPdata").and_then(|v| self.handle(Key::id(v.old())).ok()))
    }

    pub fn gp_annotation_set(&mut self, owner: Handle, data: Option<Handle>) -> Result<()> {
        self.writable(owner)?;
        let old = self.gp_annotation(owner)?;
        if old == data { return Ok(()); }
        self.edit(|e| {
            if let Some(old) = old { e.int(old.key,"id.us",(e.value(old.key)?.int("id.us")-1).max(0))?; }
            if let Some(new) = data { e.int(new.key,"id.us",e.value(new.key)?.int("id.us")+1)?; }
            e.ptr(owner.key,"gpd",data.map_or(0,Handle::old))
        })
    }

    pub fn gp_annotation_add_layer(&mut self, owner: Handle, replace: bool) -> Result<()> {
        let data = if let Some(data) = self.gp_annotation(owner)?.filter(|_| !replace) { data } else {
            let data = self.create(Kind::Annotation,"Annotations")?;
            self.edit(|e| {
                e.int(data.key,"flag",ANNOTATION | 2 | 4 | 16 | 512)?;
                e.floats(data.key,"line_color",&[0.6,0.6,0.6,0.5])?;
                e.floats(data.key,"pixfactor",&[1.])?;
                e.int(data.key,"curve_edit_resolution",32)
            })?;
            self.gp_annotation_set(owner,Some(data))?;
            data
        };
        let value = self.value(data)?;
        let mut nodes: Vec<_> = value.list("layers").map(|v| v.old()).collect();
        let mut name = "Note".to_owned();
        let names: HashSet<_> = value.list("layers").map(|v| v.string("info")).collect();
        if names.contains(name.as_str()) {
            for n in 1.. {
                name = format!("Note.{n:03}");
                if !names.contains(name.as_str()) { break; }
            }
        }
        let prev = active_layer(value).map(|v| (v.old(),v.int("flag")));
        let index = prev.and_then(|(p,_)| nodes.iter().position(|&x| x == p)).map_or(nodes.len(),|i| i+1);
        let flags = value.int("flag") | ANNOTATION;
        self.writable(data)?;
        self.edit(|e| {
            e.int(data.key,"flag",flags)?;
            let key = e.add(data.old(),"bGPDlayer",1)?;
            e.string(key,"info",&name)?;
            e.int(key,"thickness",3)?;
            e.int(key,"flag",ACTIVE | (1<<11))?;
            e.floats(key,"opacity",&[1.])?;
            e.floats(key,"color",&[0.38,0.61,0.78,0.9])?;
            e.floats(key,"gcolor_prev",&[0.302,0.851,0.302])?;
            e.floats(key,"gcolor_next",&[0.25,0.1,1.])?;
            e.floats(key,"scale",&[1.;3])?;
            e.floats(key,"layer_mat",&IDENTITY)?;
            e.floats(key,"layer_invmat",&IDENTITY)?;
            if let Some((p,f)) = prev { e.int(Key::data(data.old(),p),"flag",f & !ACTIVE)?; }
            nodes.insert(index,key.old);
            set_list(e,data.key,"layers",&nodes)
        })
    }

    pub fn gp_annotation_has_layer(&self, data: Handle, frame: bool) -> bool {
        self.value(data).ok().and_then(active_layer).is_some_and(|v| !frame || v.ptr("actframe") != 0)
    }

    pub fn gp_annotation_edit_layer(&mut self, owner: Handle, data: Handle, direction: i32) -> Result<bool> {
        self.writable(data)?;
        let v = self.value(data)?;
        let Some(layer) = active_layer(v) else { return Ok(false); };
        let mut nodes: Vec<_> = v.list("layers").map(|n| n.old()).collect();
        let Some(i) = nodes.iter().position(|&x| x == layer.old()) else { return Ok(false); };
        if direction != 0 {
            if let Some(other) = i.checked_add_signed(direction as isize).filter(|&i| i < nodes.len()) {
                nodes.swap(i,other);
                self.edit(|e| set_list(e,data.key,"layers",&nodes))?;
            }
        } else {
            if layer.int("flag") & LOCKED != 0 { return Ok(false); }
            if nodes.len() == 1 {
                self.gp_annotation_set(owner,None)?;
                self.remove_id(data,true)?;
            } else {
                let prev = if i > 0 { layer.follow("prev") } else { layer.follow("next") };
                let prev = prev.map(|p| (Key::data(data.old(),p.old()),p.int("flag")));
                let key = Key::data(data.old(),layer.old());
                nodes.remove(i);
                self.edit(|e| {
                    let current = e.value(key)?;
                    for f in current.list("frames") { remove_frame(e,data.old(),f)?; }
                    for m in current.list("mask_layers") { e.delete(Key::data(data.old(),m.old()))?; }
                    e.delete(key)?;
                    if let Some((key,f)) = prev { e.int(key,"flag",f | ACTIVE)?; }
                    set_list(e,data.key,"layers",&nodes)
                })?;
            }
        }
        Ok(true)
    }

    pub fn gp_annotation_remove_frame(&mut self, data: Handle, number: i32) -> Result<bool> {
        self.writable(data)?;
        let v = self.value(data)?;
        let Some(layer) = active_layer(v) else { return Ok(false); };
        let current = layer.follow("actframe");
        let frame = if layer.int("flag") & FRAME_LOCK != 0 || current.is_some_and(|f| f.int("flag") & 1 != 0) {
            current
        } else {
            layer.list("frames").take_while(|f| f.int("framenum") <= i64::from(number)).last()
        };
        let Some(frame) = frame else { return Ok(false); };
        let l = Key::data(data.old(),layer.old());
        let f = Key::data(data.old(),frame.old());
        let prev = frame.ptr("prev");
        self.edit(|e| {
            let frame = e.value(f)?;
            e.ptr(l,"actframe",prev)?;
            e.unlink(l,"frames",f)?;
            remove_frame(e,data.old(),frame)
        })?;
        Ok(true)
    }
}
