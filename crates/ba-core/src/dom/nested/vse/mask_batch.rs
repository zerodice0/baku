use super::*;
use super::extra::{reorder,shape_row};

pub(super) fn points(s: Value<'_>) -> impl Iterator<Item=Value<'_>> { s.array("points").take(s.int("tot_point").max(0) as usize) }
pub(super) fn selected(p: Value<'_>) -> bool { ["bezt.f1","bezt.f2","bezt.f3"].iter().any(|k|p.int(k)&1!=0) }
pub(super) fn mask_visibility(l: Value<'_>) -> &'static str {
    if l.field("restrictflag").is_some(){"restrictflag"}else{"visibility_flag"}
}
pub(super) fn eligible(l: Value<'_>) -> bool { l.int(mask_visibility(l))&3==0 }
pub(super) fn set_selection(data: &mut [u8], layout: &PointLayout, on: bool) {
    for i in layout.selection {data[i]=(data[i]&!1)|u8::from(on);}
}

fn shape_geometry(row: &[u8], layout: &PointLayout, radius: usize) -> [f32;8] {
    let o=layout.vector;
    [read(row,o),read(row,o+4),read(row,o+12),read(row,o+16),read(row,o+24),read(row,o+28),read(row,layout.weight),read(row,radius)]
}

pub(super) fn remap_shapes(e:&mut Edit<'_>,owner:u64,layer:Value<'_>,indices:&[usize],appended:&[[f32;8]])->Result<()> {
    let l=Key::data(owner,layer.old());
    for shape in layer.list("splines_shapes"){
        let row=Key::data(owner,shape.old());
        let old=shape.ptr("data");
        if indices.is_empty()&&appended.is_empty(){
            e.unlink(l,"splines_shapes",row)?;
            if old!=0{e.delete(Key::data(owner,old))?;}
            e.delete(row)?;
            continue;
        }
        let source=shape.data("data").unwrap_or_default().as_chunks::<32>().0;
        let mut bytes=Vec::with_capacity((indices.len()+appended.len())*32);
        for &i in indices {
            bytes.extend_from_slice(source.get(i).ok_or_else(||ShimError::invalid("mask shape does not match spline topology"))?);
        }
        for &row in appended {bytes.extend_from_slice(row.map(f32::to_le_bytes).as_flattened());}
        let block=e.add_owned_raw_data(owner,bytes)?;
        e.ptr(row,"data",block.old)?;
        e.int(row,"tot_vert",(indices.len()+appended.len()) as i64)?;
        if old!=0{e.delete(Key::data(owner,old))?;}
    }
    Ok(())
}

fn shape_keys(layer:Value<'_>)->Vec<Value<'_>>{
    let mut keys=layer.list("splines_shapes").collect::<Vec<_>>();
    keys.sort_unstable_by_key(|k|k.int("frame"));
    keys
}

fn append_shape_frame(
    out:&mut Vec<u8>,keys:&[Value<'_>],frame:i64,indices:impl IntoIterator<Item=usize>,rest:&[[f32;8]],
)->Result<()> {
    let i=keys.partition_point(|k|k.int("frame")<frame);
    let hi=keys.get(i).copied();
    let lo=if hi.is_some_and(|k|k.int("frame")==frame){hi}else{i.checked_sub(1).map(|i|keys[i])};
    let Some(a)=lo.or(hi) else{
        for row in rest{out.extend_from_slice(row.map(f32::to_le_bytes).as_flattened());}
        return Ok(());
    };
    let b=hi.unwrap_or(a);
    let ar=a.data("data").unwrap_or_default().as_chunks::<32>().0;
    let br=b.data("data").unwrap_or_default().as_chunks::<32>().0;
    let t=if a.old()==b.old(){0.}else{(frame-a.int("frame")) as f32/(b.int("frame")-a.int("frame")) as f32};
    for i in indices{
        let x=ar.get(i).ok_or_else(||ShimError::invalid("mask shape does not match spline topology"))?;
        if t==0.{out.extend_from_slice(x);continue;}
        let y=br.get(i).ok_or_else(||ShimError::invalid("mask shape does not match spline topology"))?;
        for j in (0..32).step_by(4){
            let a=read(x,j);let b=read(y,j);
            out.extend_from_slice(&(a+t*(b-a)).to_le_bytes());
        }
    }
    Ok(())
}

fn remove_selected_feather(e:&mut Edit<'_>,owner:u64,p:Value<'_>,row:&mut[u8],ptr:usize,count:usize)->Result<()>{
    let old=p.ptr("uw");
    if old==0{return Ok(());}
    let n=p.int("tot_uw").max(0) as usize;
    let mut all=p.array("uw").take(n);
    if !all.any(|w|w.int("flag")&1!=0){return Ok(());}
    let keep=p.array("uw").take(n).filter(|w|w.int("flag")&1==0).collect::<Vec<_>>();
    let address=if keep.is_empty(){0}else{
        let dst=e.add(owner,"MaskSplinePointUW",keep.len())?;
        let stride=keep[0].bytes().len();
        for (chunk,source) in e.bytes_mut(dst)?.chunks_exact_mut(stride).zip(&keep){chunk.copy_from_slice(source.bytes());}
        dst.old
    };
    row[ptr..ptr+8].copy_from_slice(&address.to_le_bytes());
    row[count..count+4].copy_from_slice(&(keep.len() as i32).to_le_bytes());
    e.delete(Key::data(owner,old))
}

fn spline_field(s:Value<'_>,ty:&str,name:&str)->Result<usize>{
    let d=s.file().dna();
    d.find(ty).and_then(|i|d.field(i,name)).map(|f|f.offset).ok_or_else(||ShimError::missing(name))
}

impl NativeEngine {
    pub fn vse_mask_batch(&mut self, mask: Handle, action: &str, option: &str) -> Result<bool> {
        self.writable(mask)?;
        let changed=self.edit(|e|{
            let record=e.value(mask.key)?;
            let layers=record.list("masklayers").enumerate().filter(|(_,l)|eligible(*l)).collect::<Vec<_>>();
            let any=layers.iter().any(|(_,l)|l.list("splines").any(|s|points(s).any(selected)));
            let option=if option=="TOGGLE" {if any{"DESELECT"}else{"SELECT"}}else{option};
            let mut changed=false;
            for (li,layer) in layers {
                let layer_key=Key::data(mask.owner(),layer.old());
                let mut splines=layer.list("splines").collect::<Vec<_>>();
                if action=="hide" {
                    let was_selected=splines.iter().copied().any(|s|points(s).any(selected));
                    if was_selected==(option!="UNSELECTED") {
                        changed=true;
                        let field=mask_visibility(layer);
                        e.int(layer_key,field,layer.int(field)|1)?;
                        if li as i64==record.int("masklay_act") {e.int(mask.key,"masklay_act",-1)?;}
                        for s in splines {
                            e.int(Key::data(mask.owner(),s.old()),"flag",s.int("flag")&!1)?;
                            if s.int("tot_point")==0{continue;}
                            let layout=PointLayout::new(s)?;
                            let data=e.bytes_mut(Key::data(mask.owner(),s.ptr("points")))?;
                            for p in data.chunks_exact_mut(layout.stride){set_selection(p,&layout,false);}
                        }
                    }
                    continue;
                }
                let shapes=matches!(action,"reverse"|"duplicate"|"delete")&&layer.ptr("splines_shapes.first")!=0;
                let mut base=0;
                let mut shape_order=Vec::new();
                let mut shape_new=Vec::new();
                let mut shape_changed=false;
                let mut active_spline=layer.ptr("act_spline");
                let mut active_point=layer.ptr("act_point");
                if action=="duplicate"{splines.reverse();}
                for s in splines.into_iter().filter(|s|s.int("tot_point")>0) {
                    let key=Key::data(mask.owner(),s.old());
                    let point_key=Key::data(mask.owner(),s.ptr("points"));
                    let layout=PointLayout::new(s)?;
                    let old=points(s).map(selected).collect::<Vec<_>>();
                    let count=old.len();
                    let any=old.iter().any(|&x|x);
                    let cyclic=s.int("flag")&2!=0;
                    if shapes {
                        match action {
                            "reverse" if any=>{shape_order.extend((base..base+count).rev());shape_changed|=count>1;}
                            "delete" if any=>{shape_order.extend((0..count).filter(|&i|!old[i]).map(|i|base+i));shape_changed=true;}
                            "duplicate"=>{},
                            _=>shape_order.extend(base..base+count),
                        }
                        base+=count;
                    }
                    match action {
                        "selection" => {
                            let data=e.bytes_mut(point_key)?;
                            let mut selected=false;
                            for (i,p) in data.chunks_exact_mut(layout.stride).enumerate() {
                                let prev=(i>0||cyclic)&&old[(i+count-1)%count];
                                let next=(i+1<count||cyclic)&&old[(i+1)%count];
                                let flag=match option{"SELECT"=>true,"DESELECT"=>false,"INVERT"=>!old[i],"LINKED"=>any,"MORE"=>prev||old[i]||next,"LESS"=>prev&&old[i]&&next,_=>old[i]};
                                set_selection(p,&layout,flag);
                                selected|=flag;
                            }
                            e.int(key,"flag",(s.int("flag")&!1)|i64::from(selected))?;
                        }
                        "cyclic" if any=>{
                            e.int(key,"flag",s.int("flag")^2)?;
                        }
                        "handles" if any=>{
                            changed=true;
                            let ty=HANDLES.iter().find(|x|x.0==option).map_or(1,|x|x.1) as u8;
                            let data=e.bytes_mut(point_key)?;
                            for (p,&sel) in data.chunks_exact_mut(layout.stride).zip(&old) {
                                if !sel{continue;}
                                if (p[layout.selection[0]]|p[layout.selection[1]])&1!=0{p[layout.h1]=ty;}
                                if (p[layout.selection[2]]|p[layout.selection[1]])&1!=0{p[layout.h2]=ty;}
                                if ty==3 {p.copy_within(layout.vector..layout.vector+12,layout.vector+24);}
                            }
                        }
                        "reverse" if any=>{
                            changed=true;
                            if count<2{continue;}
                            let uw=spline_field(s,"MaskSplinePoint","uw")?;
                            let total=spline_field(s,"MaskSplinePoint","tot_uw")?;
                            let mut data=Vec::with_capacity(count*layout.stride);
                            let points=points(s).collect::<Vec<_>>();
                            for i in (0..count).rev(){
                                let p=points[i];
                                let mut bytes=p.bytes().to_vec();
                                for j in 0..8{bytes.swap(layout.vector+j,layout.vector+24+j);}
                                bytes.swap(layout.h1,layout.h2);bytes.swap(layout.selection[0],layout.selection[2]);
                                let f=points[(i+count-1)%count];
                                bytes[uw..uw+8].copy_from_slice(&f.ptr("uw").to_le_bytes());
                                bytes[total..total+4].copy_from_slice(&(f.int("tot_uw") as i32).to_le_bytes());
                                if f.ptr("uw")!=0{
                                    let layout=s.file().dna().find("MaskSplinePointUW").and_then(|i|s.file().dna().structure(i))
                                        .ok_or_else(||ShimError::missing("MaskSplinePointUW"))?;
                                    let u=spline_field(s,"MaskSplinePointUW","u")?;
                                    let rows=e.bytes_mut(Key::data(mask.owner(),f.ptr("uw")))?;
                                    for j in 0..(rows.len()/layout.size)/2 {
                                        let other=rows.len()-(j+1)*layout.size;
                                        for k in 0..layout.size{rows.swap(j*layout.size+k,other+k);}
                                    }
                                    for row in rows.chunks_exact_mut(layout.size){write(row,u,1.-read(row,u));}
                                }
                                data.extend(bytes);
                            }
                            e.bytes_mut(point_key)?.copy_from_slice(&data);
                        }
                        "delete"=>{
                            changed=true;
                            if !any && !points(s).any(|p|p.array("uw").any(|w|w.int("flag")&1!=0)){continue;}
                            if old.iter().all(|&x|x){
                                e.unlink(layer_key,"splines",key)?;remove_spline(e,mask.owner(),s)?;
                                if active_spline==s.old(){active_spline=0;active_point=0;}
                            }
                            else{
                                let size=old.iter().filter(|&&x|!x).count();
                                let new=e.add(mask.owner(),"MaskSplinePoint",size)?;
                                let mut output=Vec::with_capacity(size*layout.stride);
                                let uw=spline_field(s,"MaskSplinePoint","uw")?;
                                let total=spline_field(s,"MaskSplinePoint","tot_uw")?;
                                for (i,(p,sel)) in points(s).zip(old).enumerate(){
                                    if active_point==point_key.old+(i*layout.stride) as u64 {
                                        active_point=if sel{0}else{new.old+output.len() as u64};
                                    }
                                    if !sel{
                                        let at=output.len();
                                        output.extend_from_slice(p.bytes());
                                        remove_selected_feather(e,mask.owner(),p,&mut output[at..],uw,total)?;
                                    }else if p.ptr("uw")!=0 {e.delete(Key::data(mask.owner(),p.ptr("uw")))?;}
                                }
                                e.bytes_mut(new)?.copy_from_slice(&output);
                                e.ptr(key,"points",new.old)?;e.int(key,"tot_point",size as i64)?;e.int(key,"flag",s.int("flag")&!1)?;e.delete(point_key)?;
                            }
                        }
                        "duplicate" if any=>{
                            let raw=points(s).collect::<Vec<_>>();
                            changed=true;
                            let uw=spline_field(s,"MaskSplinePoint","uw")?;
                            let radius=spline_field(s,"MaskSplinePoint","bezt")?+spline_field(s,"BezTriple","radius")?;
                            let mut run=Vec::new();
                            for i in 0..=count {
                                if i<count && old[i] {run.push(i);continue;}
                                if run.is_empty(){continue;}
                                let closed=cyclic&&run.len()==count;
                                let (duplicate,dst)=add_spline(e,layer_key,run.len(),(s.int("flag")&!2)|1|if closed{2}else{0})?;
                                for field in ["weight_interp","offset_mode"]{e.int(duplicate,field,s.int(field))?;}
                                let mut output=Vec::with_capacity(run.len()*layout.stride);
                                for &i in &run {
                                    let from=raw[i];
                                    let feather=if let Some(bytes)=from.data("uw"){
                                        let key=e.add(mask.owner(),"MaskSplinePointUW",from.int("tot_uw").max(0) as usize)?;
                                        e.bytes_mut(key)?.copy_from_slice(bytes);
                                        key.old
                                    }else{0};
                                    output.extend_from_slice(from.bytes());
                                    let at=output.len()-layout.stride;
                                    let p=&mut output[at..];
                                    p[uw..uw+8].copy_from_slice(&feather.to_le_bytes());
                                    set_selection(p,&layout,true);
                                    if shapes{shape_new.push(shape_geometry(p,&layout,radius));shape_changed=true;}
                                    if active_point==point_key.old+(i*layout.stride) as u64{
                                        active_point=dst.old+at as u64;
                                    }
                                }
                                e.bytes_mut(dst)?.copy_from_slice(&output);
                                if active_spline==s.old(){active_spline=duplicate.old;}
                                run.clear();
                            }
                            let data=e.bytes_mut(point_key)?;
                            for p in data.chunks_exact_mut(layout.stride){set_selection(p,&layout,false);}
                            e.int(key,"flag",s.int("flag")&!1)?;
                        }
                        _=>{}
                    }
                }
                if shape_changed {
                    if action=="duplicate"{shape_order.extend(0..base);}
                    remap_shapes(e,mask.owner(),layer,&shape_order,&shape_new)?;
                }
                if active_spline!=layer.ptr("act_spline"){e.ptr(layer_key,"act_spline",active_spline)?;}
                if active_point!=layer.ptr("act_point"){e.ptr(layer_key,"act_point",active_point)?;}
            }
            Ok(changed)
        })?;
        // These tag the mask for evaluation, which solves every handle again.
        if matches!(action,"handles"|"cyclic"|"delete"|"duplicate"|"reverse") {
            self.edit(|e|{
                for s in e.value(mask.key)?.list("masklayers").flat_map(|l|l.list("splines")).filter(|s|s.int("tot_point")>0) {
                    let layout=PointLayout::new(s)?;
                    let data=e.bytes_mut(Key::data(mask.owner(),s.ptr("points")))?;
                    layout.calculate_handles(data,s.int("flag")&2!=0);
                }
                Ok(())
            })?;
        }
        Ok(changed)
    }

    pub fn vse_mask_add_primitive(&mut self, mask: Handle, center: [f32;2], radius: f32, circle: bool) -> Result<()> {
        self.transaction(|e|{
            let (layer,index)=e.mask_layer_for_geometry(mask)?;
            e.vse_mask_batch(mask,"selection","DESELECT")?;
            e.edit(|e|{
                let l=e.value(layer.key)?;
                let (spline,p)=add_spline(e,layer.key,4,3)?;
                let layout=PointLayout::new(l)?;
                let parent=spline_field(l,"MaskSplinePoint","parent")?+spline_field(l,"MaskParent","id_type")?;
                let radius_field=spline_field(l,"MaskSplinePoint","bezt")?+spline_field(l,"BezTriple","radius")?;
                let dirs=if circle{[[-1.,0.],[0.,1.],[1.,0.],[0.,-1.]]}else{[[-1.,-1.],[-1.,1.],[1.,1.],[1.,-1.]]};
                let data=e.bytes_mut(p)?;
                for (row,d) in data.chunks_exact_mut(layout.stride).zip(dirs){
                    let co=[center[0]+radius*d[0],center[1]+radius*d[1]];
                    for j in [0,12,24]{write(row,layout.vector+j,co[0]);write(row,layout.vector+j+4,co[1]);}
                    row[layout.h1]=if circle{1}else{2};row[layout.h2]=row[layout.h1];set_selection(row,&layout,true);
                    row[parent..parent+4].copy_from_slice(&(CLIP_PARENT as i32).to_le_bytes());
                }
                layout.calculate_handles(data,true);
                if l.ptr("splines_shapes.first")!=0{
                    let rows=data.chunks_exact(layout.stride).map(|r|shape_geometry(r,&layout,radius_field)).collect::<Vec<_>>();
                    let n=l.list("splines").map(|s|s.int("tot_point").max(0) as usize).sum::<usize>();
                    remap_shapes(e,mask.owner(),l,&(0..n).collect::<Vec<_>>(),&rows)?;
                }
                e.int(mask.key,"masklay_act",index)?;
                e.ptr(layer.key,"act_spline",spline.old)?;
                e.ptr(layer.key,"act_point",0)
            })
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
            let dest_keys=shape_keys(dest);
            let mut moved=Vec::new();
            for layer in m.list("masklayers").filter(|l|eligible(*l)&&l.old()!=target.old()){
                let from=Key::data(mask.owner(),layer.old());
                let animated=layer.ptr("splines_shapes.first")!=0;
                let mut changed=false;
                let mut kept=Vec::new();
                let mut base=0;
                let mut indices=Vec::new();
                let mut geometry=Vec::new();
                for s in layer.list("splines"){
                    let count=s.int("tot_point").max(0) as usize;
                    if points(s).any(selected){
                        indices.extend(base..base+count);
                        geometry.extend(points(s).map(shape_row));
                        let spline=Key::data(mask.owner(),s.old());
                        e.unlink(from,"splines",spline)?;
                        e.push(target.key,"splines",spline)?;
                        if layer.ptr("act_spline")==s.old(){
                            e.ptr(from,"act_spline",0)?;
                            e.ptr(from,"act_point",0)?;
                        }
                        changed=true;
                    }else if animated{kept.extend(base..base+count);}
                    base+=count;
                }
                if changed {
                    let keys=shape_keys(layer);
                    if animated{remap_shapes(e,mask.owner(),layer,&kept,&[])?;}
                    moved.push((keys,indices,geometry));
                }
            }
            let frames=dest_keys.iter().chain(moved.iter().flat_map(|(keys,_,_)|keys.iter()))
                .map(|k|k.int("frame")).collect::<std::collections::BTreeSet<_>>();
            if moved.is_empty()||frames.is_empty(){return Ok(());}
            let existing=dest.list("splines").flat_map(points).map(shape_row).collect::<Vec<_>>();
            let count=existing.len()+moved.iter().map(|(_,_,g)|g.len()).sum::<usize>();
            let mut order=Vec::with_capacity(frames.len());
            let owner=mask.owner();
            for f in frames{
                let mut bytes=Vec::with_capacity(count*32);
                append_shape_frame(&mut bytes,&dest_keys,f,0..existing.len(),&existing)?;
                for (keys,indices,geometry) in &moved{
                    append_shape_frame(&mut bytes,keys,f,indices.iter().copied(),geometry)?;
                }
                let arr=e.add_owned_raw_data(owner,bytes)?;
                let key=if let Ok(i)=dest_keys.binary_search_by_key(&f,|k|k.int("frame")){
                    let k=dest_keys[i];let old=k.ptr("data");
                    if old!=0{e.delete(Key::data(owner,old))?;}
                    Key::data(owner,k.old())
                }else{
                    let k=e.add(owner,"MaskLayerShape",1)?;
                    e.int(k,"frame",f)?;
                    k
                };
                e.ptr(key,"data",arr.old)?;
                e.int(key,"tot_vert",count as i64)?;
                order.push(key);
            }
            reorder(e,target.key,"splines_shapes",&order)?;
            Ok(())
        })
    }

    pub fn vse_mask_set_active_layer(&mut self, mask: Handle, index: i64) -> Result<()> {
        self.writable(mask)?;
        self.edit(|e|e.int(mask.key,"masklay_act",index))
    }
}
