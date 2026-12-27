use super::{*,batch::{points,selected,eligible,mask_visibility,set_selection}};
use glam::Vec2;
use crate::blend_bridge::mask_pose::MaskShape;

pub(in crate::dom) struct SplineClipboard{
    fields:[i64;3],
    points:Vec<u8>,
    feather:Vec<Vec<u8>>,
    parent_names:Vec<String>,
}

fn offset(v:Value<'_>,ty:&str,key:&str)->Result<usize>{
    let dna=v.file().dna();let sdna=dna.find(ty).ok_or_else(||ShimError::missing(ty))?;
    dna.field(sdna,key).map(|f|f.offset).ok_or_else(||ShimError::missing(key))
}
pub(super) fn reorder(e:&mut Edit<'_>,owner:Key,list:&str,items:&[Key])->Result<()> {
    e.ptr(owner,&format!("{list}.first"),items.first().map_or(0,|k|k.old))?;
    e.ptr(owner,&format!("{list}.last"),items.last().map_or(0,|k|k.old))?;
    for (i,&k) in items.iter().enumerate(){e.ptr(k,"prev",i.checked_sub(1).map_or(0,|n|items[n].old))?;e.ptr(k,"next",items.get(i+1).map_or(0,|n|n.old))?;}
    Ok(())
}
fn bits(p:Value<'_>)->u8{
    ["bezt.f1","bezt.f2","bezt.f3"].iter().enumerate().fold(0,|m,(i,k)|m|(((p.int(k)&1) as u8)<<i))
}
pub fn selectionbits(before:u8,hit:u8,mode:&str)->u8 {
    match mode{"SET"=>hit,"ADD"=>before|hit,"SUB"=>before&!hit,"XOR"=>before^hit,"AND"=>before&hit,_=>before}
}
pub(super) fn shape_row(p:Value<'_>)->[f32;8]{
    let [a,b,_,c,d,_,e,f,_]=p.floats("bezt.vec");[a,b,c,d,e,f,p.float("bezt.weight"),p.float("bezt.radius")]
}
fn shape_value(data:&[u8],i:usize)->[f32;8]{std::array::from_fn(|j|read(data,i*32+j*4))}
fn set_shape_row(bytes:&mut [u8],row:usize,data:[f32;8]){for (i,v) in data.into_iter().enumerate(){write(bytes,row*32+i*4,v);}}
fn coord(p:Value<'_>)->[Vec2;3]{let a=p.floats::<9>("bezt.vec");std::array::from_fn(|i|Vec2::new(a[3*i],a[3*i+1]))}
fn cubic(a:[Vec2;3],b:[Vec2;3],u:f32)->(Vec2,Vec2){
    let v=1.-u;
    let p=a[1]*v.powi(3)+a[2]*3.*v*v*u+b[0]*3.*v*u*u+b[1]*u.powi(3);
    let t=(a[2]-a[1])*3.*v*v+(b[0]-a[2])*6.*u*v+(b[1]-b[0])*3.*u*u;
    (p,t.perp().normalize_or_zero())
}
fn base_weight([a,b]:[f32;2],u:f32)->f32{
    a*(1.-u)+b*u
}
fn weight(s:Value<'_>,a:Value<'_>,radii:[f32;2],u:f32)->f32{
    let entries=a.array("uw").take(a.int("tot_uw").max(0) as usize)
        .map(|p| (p.float("u"),p.float("w"))).chain(std::iter::once((1.,1.)));
    let mut left=(0.,radii[0]);
    for (x,multiplier) in entries {
        let y=base_weight(radii,x)*multiplier;
        if x>=u{
            let t=(u-left.0)/(x-left.0).max(f32::EPSILON);
            let t=if s.int("weight_interp")==2{t*t*(3.-2.*t)}else{t};
            return left.1+(y-left.1)*t;
        }
        left=(x,y);
    }
    left.1
}
fn key_feather(e:&mut Edit<'_>,owner:u64,layer:Value<'_>,frame:f32,index:usize,value:f32)->Result<()> {
    let time=frame.floor() as i64;
    let mut keys=layer.list("splines_shapes").collect::<Vec<_>>();
    keys.sort_by_key(|key|key.int("frame"));
    let pos=keys.partition_point(|key|key.int("frame")<time);
    let rows=layer.list("splines").flat_map(points).collect::<Vec<_>>();
    if let Some(existing)=keys.get(pos).copied().filter(|key|key.int("frame")==time
        &&key.int("tot_vert")==rows.len() as i64&&key.data("data").is_some_and(|b|b.len()>=rows.len()*32))
    {
        write(e.bytes_mut(Key::data(owner,existing.ptr("data")))?,index*32+24,value);
        return Ok(());
    }
    let pose=MaskShape::evaluate(layer,frame,rows.len());
    let mut bytes=Vec::with_capacity(rows.len()*32);
    for (i,point) in rows.into_iter().enumerate(){
        let mut row=MaskShape::row(pose.as_ref(),i,point);
        if i==index{row[6]=value;}
        bytes.extend(row.into_iter().flat_map(f32::to_le_bytes));
    }
    let count=bytes.len()/32;
    let data=e.add_owned_raw_data(owner,bytes)?;
    let key=if let Some(existing)=keys.get(pos).copied().filter(|key|key.int("frame")==time){
        if existing.ptr("data")!=0{e.delete(Key::data(owner,existing.ptr("data")))?;}
        Key::data(owner,existing.old())
    }else{
        let key=e.add(owner,"MaskLayerShape",1)?;
        let mut order=keys.iter().map(|record|Key::data(owner,record.old())).collect::<Vec<_>>();
        order.insert(pos,key);
        reorder(e,Key::data(owner,layer.old()),"splines_shapes",&order)?;
        key
    };
    e.ptr(key,"data",data.old)?;
    e.int(key,"tot_vert",count as i64)?;
    e.int(key,"frame",time)?;
    Ok(())
}

fn feather_at(e:&mut Edit<'_>,owner:u64,s:Value<'_>,i:usize,a:Value<'_>,sample:(f32,f32),replace:Option<usize>)->Result<()> {
    let mut uw=a.array("uw").map(|v|(v.float("u"),v.float("w"),v.int("flag"))).collect::<Vec<_>>();
    if let Some(j)=replace{if let Some(v)=uw.get_mut(j){*v=(sample.0,sample.1,v.2);}}
    else{uw.push((sample.0,sample.1,1));}
    uw.sort_by(|a,b|a.0.total_cmp(&b.0));
    let key=e.add(owner,"MaskSplinePointUW",uw.len())?;
    let n=e.file.dna().find("MaskSplinePointUW").and_then(|i|e.file.dna().structure(i)).map_or(12,|v|v.size);
    let bytes=e.bytes_mut(key)?;
    for (j,(u,w,f)) in uw.iter().copied().enumerate(){let at=j*n;write(bytes,at,u);write(bytes,at+4,w);bytes[at+8..at+12].copy_from_slice(&(f as i32).to_le_bytes());}
    let layout=PointLayout::new(s)?;
    let at=i*layout.stride;
    let field=offset(s,"MaskSplinePoint","uw")?;
    let cnt=offset(s,"MaskSplinePoint","tot_uw")?;
    let bytes=e.bytes_mut(Key::data(owner,s.ptr("points")))?;
    bytes[at+field..at+field+8].copy_from_slice(&key.old.to_le_bytes());
    bytes[at+cnt..at+cnt+4].copy_from_slice(&(uw.len() as i32).to_le_bytes());
    if a.ptr("uw")!=0{e.delete(Key::data(owner,a.ptr("uw")))?;}
    Ok(())
}

impl NativeEngine{
    pub fn mask_select(&mut self,mask:Handle,hits:&[(u64,usize,u8)],mode:&str,active:Option<(u64,usize)>)->Result<bool>{
        self.writable(mask)?;
        self.edit(|e|{
            let m=e.value(mask.key)?;let mut changed=false;
            for (li,l) in m.list("masklayers").enumerate().filter(|(_,l)|eligible(*l)){
                let lkey=Key::data(mask.owner(),l.old());
                for s in l.list("splines").filter(|s|s.int("tot_point")>0){
                    let layout=PointLayout::new(s)?;let key=Key::data(mask.owner(),s.ptr("points"));
                    let hit_start=hits.partition_point(|h|h.0<s.old());
                    let mut updates=Vec::new();let mut any=false;
                    for (i,p) in points(s).enumerate(){
                        let before=bits(p);
                        let hit=hits[hit_start..].iter().take_while(|h|h.0==s.old()).find(|h|h.1==i).map_or(0,|h|h.2);
                        let after=selectionbits(before,hit,mode);any|=after!=0;
                        if before!=after{updates.push((i,after));}
                    }
                    if !updates.is_empty(){
                        let bytes=e.bytes_mut(key)?;
                        for (i,b) in updates{for (j,o) in layout.selection.into_iter().enumerate(){let v=&mut bytes[i*layout.stride+o];*v=(*v&!1)|((b>>j)&1);}}
                        e.int(Key::data(mask.owner(),s.old()),"flag",(s.int("flag")&!1)|i64::from(any))?;
                        changed=true;
                    }
                    if let Some((a,i))=active.filter(|&(a,_)|a==s.old()){
                        e.int(mask.key,"masklay_act",li as i64)?;
                        e.ptr(lkey,"act_spline",a)?;e.ptr(lkey,"act_point",key.old+i as u64*layout.stride as u64)?;
                        changed=true;
                    }
                }
            }
            Ok(changed)
        })
    }
    pub fn mask_reveal(&mut self,mask:Handle,select:bool)->Result<bool>{
        self.writable(mask)?;
        self.edit(|e|{
            let m=e.value(mask.key)?;let mut found=false;
            for l in m.list("masklayers"){
                let v=mask_visibility(l);if l.int(v)&1==0{continue;}
                found=true;e.int(Key::data(mask.owner(),l.old()),v,l.int(v)&!1)?;
                for s in l.list("splines").filter(|s|s.int("tot_point")>0){
                    let layout=PointLayout::new(s)?;let data=e.bytes_mut(Key::data(mask.owner(),s.ptr("points")))?;
                    for p in data.chunks_exact_mut(layout.stride){set_selection(p,&layout,select);}
                    e.int(Key::data(mask.owner(),s.old()),"flag",s.int("flag")&!1|i64::from(select))?;
                }
            }
            Ok(found)
        })
    }
    pub fn mask_move_layer(&mut self,mask:Handle,delta:i64)->Result<bool>{
        self.writable(mask)?;
        self.edit(|e|{
            let m=e.value(mask.key)?;let i=m.int("masklay_act");
            let mut layers=m.list("masklayers").map(|l|Key::data(mask.owner(),l.old())).collect::<Vec<_>>();
            let j=i+delta;
            if i<0||j<0||i as usize>=layers.len()||j as usize>=layers.len(){return Ok(false);}
            layers.swap(i as usize,j as usize);reorder(e,mask.key,"masklayers",&layers)?;e.int(mask.key,"masklay_act",j)?;
            Ok(true)
        })
    }
    pub fn mask_edit_selected(&mut self,mask:Handle,clear_weight:bool)->Result<bool>{
        self.writable(mask)?;
        self.edit(|e|{
            let mut changed=false;
            for l in e.value(mask.key)?.list("masklayers").filter(|l|eligible(*l)){
                for s in l.list("splines").filter(|s|s.int("tot_point")>0){
                    let layout=PointLayout::new(s)?;
                    for (i,p) in points(s).enumerate().filter(|(_,p)|selected(*p)){
                        let data=e.bytes_mut(Key::data(mask.owner(),s.ptr("points")))?;
                        let off=i*layout.stride;
                        if clear_weight{write(data,off+layout.weight,0.);}
                        else{
                            let [a,b,c]=coord(p);
                            let cyclic=s.int("flag")&2!=0;
                            let n=s.int("tot_point") as usize;
                            let prev=if i>0||cyclic{points(s).nth((i+n-1)%n).map(|p|coord(p)[1])}else{None};
                            let next=if i+1<n||cyclic{points(s).nth((i+1)%n).map(|p|coord(p)[1])}else{None};
                            let dir=match (prev,next){(Some(p),Some(q))=>(b-p).normalize_or_zero()+(q-b).normalize_or_zero(),(Some(p),None)=>b-p,(None,Some(q))=>q-b,_=>c-a};
                            let dir=dir.normalize_or_zero();
                            for (j,h) in [(0,b-dir*a.distance(b)),(24,b+dir*c.distance(b))]{write(data,off+layout.vector+j,h.x);write(data,off+layout.vector+j+4,h.y);}
                        }
                        changed=true;
                    }
                }
            }
            Ok(changed)
        })
    }
    pub fn mask_set_parent(&mut self,mask:Handle,parent:Option<(Handle,&str,&str,i64,[f32;2],[f32;8])>)->Result<()> {
        self.writable(mask)?;
        self.edit(|e|{
            let m=e.value(mask.key)?;
            for l in m.list("masklayers").filter(|l|eligible(*l)){
                for s in l.list("splines").filter(|s|s.int("tot_point")>0){
                    let layout=PointLayout::new(s)?;
                    let base=offset(s,"MaskSplinePoint","parent")?;
                    let fields=["id","id_type","type","parent","sub_parent","parent_orig","parent_corners_orig"].map(|k|offset(s,"MaskParent",k));
                    let [a,b,c,d,f,g,h]=fields;let [a,b,c,d,f,g,h]=[a?,b?,c?,d?,f?,g?,h?];
                    let key=Key::data(mask.owner(),s.ptr("points"));
                    for (i,_) in points(s).enumerate().filter(|(_,p)|selected(*p)){
                        let p=&mut e.bytes_mut(key)?[i*layout.stride+base..];
                        p[a..a+8].copy_from_slice(&parent.map_or(0,|v|v.0.old()).to_le_bytes());
                        if let Some((_,object,track,kind,origin,quad))=parent{
                            p[b..b+4].copy_from_slice(&i32::from(u16::from_le_bytes(*b"MC")).to_le_bytes());
                            p[c..c+4].copy_from_slice(&(kind as i32).to_le_bytes());
                            for (at,s) in [(d,object),(f,track)]{
                                let raw=s.as_bytes();let len=s.floor_char_boundary(raw.len().min(63));p[at..at+64].fill(0);p[at..at+len].copy_from_slice(&raw[..len]);
                            }
                            for (j,v) in origin.into_iter().enumerate(){write(p,g+j*4,v);}
                            for (j,v) in quad.into_iter().enumerate(){write(p,h+j*4,v);}
                        }
                    }
                }
            }
            Ok(())
        })
    }
    pub fn mask_active_layer(&self, mask: Handle) -> Result<Option<Handle>> {
        let m = self.value(mask)?;
        Ok(usize::try_from(m.int("masklay_act")).ok()
            .and_then(|i| m.list("masklayers").nth(i))
            .map(|l| self.handle(Key::data(mask.owner(), l.old()))).transpose()?)
    }

    pub fn mask_active_spline(&self, layer: Handle) -> Result<Option<Handle>> {
        let l = self.value(layer)?;
        let old = l.ptr("act_spline");
        l.list("splines").find(|s| s.old() == old)
            .map(|s| self.handle(Key::data(layer.owner(), s.old()))).transpose()
    }

    pub fn mask_set_active_spline(&mut self, layer: Handle, spline: Option<Handle>) -> Result<()> {
        self.writable(layer)?;
        let l = self.value(layer)?;
        let old = spline.filter(|s| s.owner() == layer.owner()
            && l.list("splines").any(|v| v.old() == s.old())).map_or(0, Handle::old);
        self.edit(|e| e.ptr(layer.key, "act_spline", old))
    }

    pub fn mask_active_point(&self, layer: Handle) -> Result<Option<(Handle, usize)>> {
        let l = self.value(layer)?;
        let old = l.ptr("act_point");
        if old == 0 { return Ok(None); }
        let stride = PointLayout::new(l)?.stride;
        for s in l.list("splines") {
            if let Some(delta) = old.checked_sub(s.ptr("points"))
                && delta % stride as u64 == 0
                && delta / (stride as u64) < s.int("tot_point").max(0) as u64
            {
                return Ok(Some((self.handle(Key::data(layer.owner(), s.old()))?, delta as usize / stride)));
            }
        }
        Ok(None)
    }

    pub fn mask_set_active_point(&mut self, layer: Handle, point: Option<(Handle, usize)>) -> Result<()> {
        self.writable(layer)?;
        let l = self.value(layer)?;
        let stride = PointLayout::new(l)?.stride;
        let mut address = 0;
        if let Some((h, i)) = point
            && h.owner() == layer.owner()
            && let Some(s) = l.list("splines").find(|s| s.old() == h.old())
            && i < s.int("tot_point").max(0) as usize
        {
            address = s.ptr("points") + (i * stride) as u64;
        }
        self.edit(|e| e.ptr(layer.key, "act_point", address))
    }

    pub fn mask_point_parent_get(&self, spline: Handle, index: usize, field: &str) -> Result<serde_json::Value> {
        let s = self.value(spline)?;
        let p = points(s).nth(index).ok_or_else(|| ShimError::range("mask point index"))?;
        Ok(match field {
            "id_type" => serde_json::json!("MOVIECLIP"),
            "type" => serde_json::json!(if p.int("parent.type") == 1 { "PLANE_TRACK" } else { "POINT_TRACK" }),
            "parent" => serde_json::json!(p.string("parent.parent")),
            "sub_parent" => serde_json::json!(p.string("parent.sub_parent")),
            _ => return Err(ShimError::missing(field)),
        })
    }

    pub fn mask_point_parent_clip(&self, spline: Handle, index: usize) -> Result<Option<Handle>> {
        let s = self.value(spline)?;
        let p = points(s).nth(index).ok_or_else(|| ShimError::range("mask point index"))?;
        let id = p.ptr("parent.id");
        if id == 0 { Ok(None) } else { self.handle(Key::id(id)).map(Some) }
    }

    pub fn mask_point_parent_set(&mut self, spline: Handle, index: usize, field: &str, value: &str, clip: Option<Handle>) -> Result<()> {
        use crate::blend_bridge::motion_tracking as motion;
        self.writable(spline)?;
        let s = self.value(spline)?;
        let p = points(s).nth(index).ok_or_else(|| ShimError::range("mask point index"))?;
        let mut id = p.ptr("parent.id");
        let mut kind = p.int("parent.type");
        let mut object = p.string("parent.parent");
        let mut track = p.string("parent.sub_parent");
        match field {
            "id" => {
                id = match clip {
                    Some(h) if self.value(h)?.ty() == "MovieClip" => h.old(),
                    Some(_) => return Err(ShimError::value("expected a MovieClip")),
                    None => 0,
                };
            }
            "id_type" if value == "MOVIECLIP" => {}
            "type" => kind = match value {
                "POINT_TRACK" => 0,
                "PLANE_TRACK" => 1,
                _ => return Err(ShimError::value("unknown mask parent type")),
            },
            "parent" => object = &value[..value.floor_char_boundary(value.len().min(63))],
            "sub_parent" => track = &value[..value.floor_char_boundary(value.len().min(63))],
            _ => return Err(ShimError::value("unknown mask parent property or value")),
        }
        let frame = self.value(self.active_scene()?)?.int("r.cfra");
        let mut origin = p.floats::<2>("parent.parent_orig");
        let mut corners = p.floats::<8>("parent.parent_corners_orig");
        if let Some(c) = s.get(id)
            && let Some(o) = c.list("tracking.objects").find(|o| o.string("name") == object)
        {
            let frame = frame - c.int("start_frame") + 1;
            if kind == 0 {
                if let Some(t) = o.list("tracks").find(|t| t.string("name") == track)
                    && let Some(position) = motion::marker(t, frame as f32)
                {
                    let size = motion::mask_clip_extent(c);
                    if size.is_finite() && size.min_element() > 0. {
                        origin = ((position.as_dvec2() - 0.5) * size / size.max_element() + 0.5).as_vec2().to_array();
                    }
                }
            } else if let Some(t) = o.list("plane_tracks").find(|t| t.string("name") == track) {
                let mut markers = t.array("markers");
                if let Some(first) = markers.next() {
                    let m = markers.take_while(|m| m.int("framenr") <= frame).last().unwrap_or(first);
                    corners = m.floats("corners");
                    origin = [0.; 2];
                }
            }
        }
        let row = index * PointLayout::new(s)?.stride + offset(s, "MaskSplinePoint", "parent")?;
        let lookup = |name| offset(s, "MaskParent", name).map(|at| row + at);
        let [a,b,c,d,f,g,h] = ["id","id_type","type","parent","sub_parent","parent_orig","parent_corners_orig"].map(lookup);
        let [a,b,c,d,f,g,h] = [a?,b?,c?,d?,f?,g?,h?];
        let key = Key::data(spline.owner(), s.ptr("points"));
        let object = object.to_owned();
        let track = track.to_owned();
        self.edit(|e| {
            let p = e.bytes_mut(key)?;
            p[a..a+8].copy_from_slice(&id.to_le_bytes());
            p[b..b+4].copy_from_slice(&(CLIP_PARENT as i32).to_le_bytes());
            p[c..c+4].copy_from_slice(&(kind as i32).to_le_bytes());
            for (at, value) in [(d, object.as_str()), (f, track.as_str())] {
                p[at..at+64].fill(0);
                p[at..at+value.len()].copy_from_slice(value.as_bytes());
            }
            for (i, v) in origin.into_iter().enumerate() { write(p, g + i*4, v); }
            for (i, v) in corners.into_iter().enumerate() { write(p, h + i*4, v); }
            Ok(())
        })
    }

    pub fn mask_clipboard_available(&self)->bool{
        self.editor_clipboard.mask.as_ref().is_some_and(|v|!v.is_empty())
    }
    pub fn mask_copy_splines(&mut self,layer:Handle)->Result<()> {
        let l=self.value(layer)?;let mut rows=Vec::new();
        for s in l.list("splines").filter(|s|points(*s).any(selected)){
            let samples=points(s).collect::<Vec<_>>();
            rows.push(SplineClipboard{fields:[s.int("flag"),s.int("weight_interp"),s.int("offset_mode")],
                points:samples.iter().flat_map(|p|p.bytes().iter().copied()).collect(),
                feather:samples.iter().map(|p|p.data("uw").unwrap_or_default().to_vec()).collect(),
                parent_names:samples.iter().map(|p|p.follow("parent.id").map_or(String::new(),|v|v.id_name().to_owned())).collect()});
        }
        self.editor_clipboard.mask=Some(rows.into());Ok(())
    }
    pub fn mask_paste_splines(&mut self,mask:Handle,layer:Handle)->Result<()> {
        let Some(rows)=self.editor_clipboard.mask.clone()else{return Ok(());};
        self.writable(mask)?;
        self.edit(|e|{
            let l=e.value(layer.key)?;
            let layout=PointLayout::new(l)?;
            let uw=offset(l,"MaskSplinePoint","uw")?;
            let id=offset(l,"MaskSplinePoint","parent")?+offset(l,"MaskParent","id")?;
            let mut new_shapes=Vec::new();
            for row in rows.iter(){
                let n=row.points.len()/layout.stride;
                let s=e.add(mask.owner(),"MaskSpline",1)?;let p=e.add(mask.owner(),"MaskSplinePoint",n)?;
                e.ptr(s,"points",p.old)?;e.int(s,"tot_point",n as i64)?;
                for (f,v) in ["flag","weight_interp","offset_mode"].into_iter().zip(row.fields){e.int(s,f,v)?;}
                let mut bytes=row.points.clone();
                for (i,((r,f),name)) in bytes.chunks_exact_mut(layout.stride).zip(&row.feather).zip(&row.parent_names).enumerate(){
                    let ptr=if f.is_empty(){0}else{
                        let Some(n)=e.file.dna().find("MaskSplinePointUW").and_then(|i|e.file.dna().structure(i)).map(|s|s.size)else{return Err(ShimError::missing("MaskSplinePointUW"));};
                        let addr=e.add(mask.owner(),"MaskSplinePointUW",f.len()/n)?;e.bytes_mut(addr)?.copy_from_slice(f);addr.old
                    };
                    r[uw..uw+8].copy_from_slice(&ptr.to_le_bytes());
                    let target=e.file.ids("MC").find(|v|v.id_name()==name).map_or(0,|v|v.old());
                    r[id..id+8].copy_from_slice(&target.to_le_bytes());
                    let o=layout.vector;
                    let radius=offset(l,"MaskSplinePoint","bezt")?+offset(l,"BezTriple","radius")?;
                    let vals=[read(r,o),read(r,o+4),read(r,o+12),read(r,o+16),read(r,o+24),read(r,o+28),read(r,layout.weight),read(r,radius)];
                    new_shapes.extend(vals.map(f32::to_le_bytes).as_flattened());
                    let _=i;
                }
                e.bytes_mut(p)?.copy_from_slice(&bytes);e.push(layer.key,"splines",s)?;
            }
            for shape in l.list("splines_shapes"){
                let mut bytes=shape.data("data").unwrap_or_default().to_vec();bytes.extend_from_slice(&new_shapes);
                let addr=e.add_owned_raw_data(mask.owner(),bytes)?;let key=Key::data(mask.owner(),shape.old());
                e.ptr(key,"data",addr.old)?;e.int(key,"tot_vert",shape.int("tot_vert")+(new_shapes.len()/32) as i64)?;
                if shape.ptr("data")!=0{e.delete(Key::data(mask.owner(),shape.ptr("data")))?;}
            }
            Ok(())
        })
    }
    pub fn mask_shape_edit(&mut self,mask:Handle,frame:i32,mode:u8,location:bool,feather:bool)->Result<bool>{
        self.writable(mask)?;
        self.edit(|e|{
            let mut changed=false;
            for l in e.value(mask.key)?.list("masklayers").filter(|l|eligible(*l)){
                let p=l.list("splines").flat_map(points).collect::<Vec<_>>();
                if !p.iter().copied().any(selected){continue;}
                let owner=mask.owner();let lkey=Key::data(owner,l.old());
                let mut keys=l.list("splines_shapes").collect::<Vec<_>>();keys.sort_by_key(|v|v.int("frame"));
                match mode{
                    0=>{
                        let bytes=p.iter().flat_map(|&p|shape_row(p).into_iter().flat_map(f32::to_le_bytes)).collect::<Vec<_>>();
                        let arr=e.add_owned_raw_data(owner,bytes)?;
                        let mut order=keys.iter().map(|v|Key::data(owner,v.old())).collect::<Vec<_>>();
                        let pos=keys.partition_point(|s|s.int("frame")<i64::from(frame));
                        let key=if let Some(&s)=keys.get(pos).filter(|s|s.int("frame")==i64::from(frame)){
                            if s.ptr("data")!=0{e.delete(Key::data(owner,s.ptr("data")))?;}order[pos]
                        }else{
                            let key=e.add(owner,"MaskLayerShape",1)?;order.insert(pos,key);reorder(e,lkey,"splines_shapes",&order)?;key
                        };
                        e.ptr(key,"data",arr.old)?;e.int(key,"tot_vert",p.len() as i64)?;e.int(key,"frame",i64::from(frame))?;
                        for k in order{e.int(k,"flag",i64::from(k.old==key.old))?;}changed=true;
                    }
                    1=>{
                        if let Some(s)=keys.iter().find(|s|s.int("frame")==i64::from(frame)){
                            let k=Key::data(owner,s.old());e.unlink(lkey,"splines_shapes",k)?;
                            if s.ptr("data")!=0{e.delete(Key::data(owner,s.ptr("data")))?;}e.delete(k)?;changed=true;
                        }
                    }
                    2=>for &s in &keys{
                        if s.int("tot_vert")!=p.len() as i64||s.ptr("data")==0{continue;}
                        let d=e.bytes_mut(Key::data(owner,s.ptr("data")))?;
                        for (i,p) in p.iter().enumerate().filter(|(_,p)|selected(**p)){write(d,i*32+24,p.float("bezt.weight"));}changed=true;
                    },
                    _=>{
                        let saved=|v:Value<'_>|v.int("flag")&1==0&&v.int("tot_vert")==p.len() as i64&&v.data("data").is_some_and(|d|d.len()>=p.len()*32);
                        let mut before=None;
                        let mut next=0;
                        for (idx,s) in keys.iter().copied().enumerate(){
                            if saved(s){before=Some(s);continue;}
                            if s.int("flag")&1==0||s.int("tot_vert")!=p.len() as i64||s.ptr("data")==0{continue;}
                            if next<=idx{next=idx+1;while next<keys.len()&&!saved(keys[next]){next+=1;}}
                            let after=keys.get(next).copied();
                            let lo=before.or(after);let hi=after.or(before);
                            let at=s.int("frame");
                            let u=lo.zip(hi).map_or(0.,|(a,b)|if a.old()==b.old(){0.}else{(at-a.int("frame")) as f32/(b.int("frame")-a.int("frame")) as f32});
                            let d=e.bytes_mut(Key::data(owner,s.ptr("data")))?;
                            for (i,&p) in p.iter().enumerate().filter(|(_,p)|selected(**p)){
                                let x=lo.and_then(|s|s.data("data")).map_or_else(||shape_row(p),|d|shape_value(d,i));
                                let y=hi.and_then(|s|s.data("data")).map_or(x,|d|shape_value(d,i));
                                let old=shape_value(d,i);
                                let row=std::array::from_fn(|j|if (j<6&&location)||(j==6&&feather){x[j]+u*(y[j]-x[j])}else{old[j]});
                                set_shape_row(d,i,row);
                            }
                            changed=true;
                        }
                    }
                }
            }
            Ok(changed)
        })
    }
    pub fn mask_edit_curve(&mut self,mask:Handle,point:[f32;2],scale:[f32;2],mode:u8,delta:[f32;2],frame:f32,autokey:bool)->Result<bool>{
        self.writable(mask)?;
        let p=Vec2::from_array(point);let scale=Vec2::from_array(scale);let d=Vec2::from_array(delta);
        let m=self.value(mask)?;
        if mode==1
            && let Some((_,s,i))=active_edit_point(m)?
            && s.int("flag")&2==0
        {
            let n=s.int("tot_point").max(0) as usize;
            let other=if i+1==n{Some(0)}else if i==0{Some(n-1)}else{None};
            if let Some(v)=other.and_then(|j|points(s).nth(j)) && (scale*(p-coord(v)[1])).length_squared()<=16.{
                let key=Key::data(mask.owner(),s.old());
                let flags=s.int("flag");
                let vertices=points(s).map(coord).collect::<Vec<_>>();
                let layout=PointLayout::new(s)?;
                let data=Key::data(mask.owner(),s.ptr("points"));
                self.edit(|e|{
                    e.int(key,"flag",flags|2)?;
                    let bytes=e.bytes_mut(data)?;
                    for index in [0,n-1].into_iter().take(if n==1{1}else{2}){
                        let [left,center,right]=vertices[index];
                        let previous=vertices[(index+n-1)%n][1];
                        let next=vertices[(index+1)%n][1];
                        let tangent=((center-previous).normalize_or_zero()+(next-center).normalize_or_zero()).normalize_or_zero();
                        let length=(left.distance(center)+right.distance(center))*0.5;
                        for (offset,co) in [(0,center-tangent*length),(24,center+tangent*length)]{
                            let o=index*layout.stride+layout.vector+offset;
                            write(bytes,o,co.x);write(bytes,o+4,co.y);
                        }
                    }
                    Ok(())
                })?;
                return Ok(true);
            }
        }
        let mut hit=None;
        for (li,l) in m.list("masklayers").enumerate().filter(|(_,l)|eligible(*l)){
            let evaluated=matches!(mode,0|3);
            let count=l.list("splines").map(|s|s.int("tot_point").max(0) as usize).sum();
            let shape=evaluated.then(||MaskShape::evaluate(l,frame,count)).flatten();
            let mut base=0;
            for s in l.list("splines"){
                let marks=points(s).collect::<Vec<_>>();let n=marks.len();if n==0{continue;}
                let start=base;
                base+=s.int("tot_point").max(0) as usize;
                let pose=evaluated.then(||MaskShape::spline(shape.as_ref(),start,s,frame));
                let vertex=|i:usize| {
                    let point=marks[i];
                    if let Some((v,_))=pose.as_ref().and_then(|v|v.get(i)){
                        (v.handles.map(Vec2::from_array),v.weight)
                    }else{(coord(point),point.float("bezt.weight"))}
                };
                let mut v=vertex(0);
                for i in 0..n{
                    let a=marks[i];let (vk,aw)=v;
                    v=vertex((i+1)%n);
                    let vt=|pt:Vec2|(scale*(p-pt)).length_squared();
                    if mode==0&&vt(vk[1])<144.{return Ok(true);}
                    if mode==2{
                        for (j,v) in vk.into_iter().enumerate(){let dist=vt(v);if hit.is_none_or(|(b,_,_,_,_,_,_,_,_,_)|dist<b){hit=Some((dist,li,l,s,i,0.,j as i32,-1,Vec2::ZERO,[0.;2]));}}
                    }
                    if i+1==n&&s.int("flag")&2==0{
                        if mode==3&&i>0 {
                            let (q,normal)=cubic(vertex(i-1).0,vk,1.);
                            let dist=vt(q+normal*aw);
                            if hit.is_none_or(|(b,_,_,_,_,_,_,_,_,_)|dist<b){hit=Some((dist,li,l,s,i,1.,-1,-1,normal,[aw,aw]));}
                        }
                        continue;
                    }
                    if mode==2{continue;}
                    let (bk,bw)=v;
                    let radii=[aw,bw];
                    if matches!(mode,1|4){
                        let min=vk[1].min(vk[2]).min(bk[0]).min(bk[1]);
                        let max=vk[1].max(vk[2]).max(bk[0]).max(bk[1]);
                        let threshold=hit.as_ref().map_or(144_f32,|h|h.0.min(144.));
                        if vt(p.clamp(min,max))>=threshold{continue;}
                    }
                    let candidate=|u:f32|{let (q,n)=cubic(vk,bk,u);let w=weight(s,a,radii,u);(vt(q+if mode==0{n*w}else{Vec2::ZERO}),n,w)};
                    if mode==3{
                        let (q,n)=cubic(vk,bk,0.);let dist=vt(q+n*aw);
                        if hit.is_none_or(|(b,_,_,_,_,_,_,_,_,_)|dist<b){hit=Some((dist,li,l,s,i,0.,-1,-1,n,[aw,aw]));}
                        for (j,f) in a.array("uw").take(a.int("tot_uw").max(0) as usize).enumerate(){
                            let u=f.float("u");let (q,n)=cubic(vk,bk,u);let radius=base_weight(radii,u);
                            let w=f.float("w")*radius;let dist=vt(q+n*w);
                            if hit.is_none_or(|(b,_,_,_,_,_,_,_,_,_)|dist<b){hit=Some((dist,li,l,s,i,u,-1,j as i32,n,[w,radius]));}
                        }
                    }else{
                        let mut u=(1..64).map(|i|i as f32/64.).min_by(|&a,&b|candidate(a).0.total_cmp(&candidate(b).0)).unwrap();
                        let mut step=1./64.;for _ in 0..7{step*=0.5;u=[u,(u-step).max(1e-5),(u+step).min(1.-1e-5)].into_iter().min_by(|&a,&b|candidate(a).0.total_cmp(&candidate(b).0)).unwrap();}
                        let (dist,n,w)=candidate(u);
                        if hit.is_none_or(|(b,_,_,_,_,_,_,_,_,_)|dist<b){hit=Some((dist,li,l,s,i,u,-1,-1,n,[w,base_weight(radii,u)]));}
                    }
                }
            }
        }
        let Some((dist,li,l,s,i,u,j,fw,normal,[w,radius]))=hit.filter(|h|h.0<144.)else{
            if mode==1{return self.mask_append_vertex(mask,p,p+d,frame).map(|()|true);}
            return Ok(false);
        }; let _=dist;
        let owner=mask.owner();let layer=l.old();let spline=s.old();
        if mode==1{
            return self.transaction(|e|{
                e.vse_mask_batch(mask,"selection","DESELECT")?;
                e.edit(|e|{
                    let l=e.value(Key::data(owner,layer))?;
                    let s=e.value(Key::data(owner,spline))?;
                    insert_curve_point(e,owner,l,s,i+1,p+d,u,None,frame)
                })
            }).map(|()|true);
        }
        self.edit(|e|{
            let l=e.value(Key::data(owner,layer))?;let s=e.value(Key::data(owner,spline))?;
            let layout=PointLayout::new(s)?;let a=points(s).nth(i).ok_or_else(||ShimError::missing("mask point"))?;
            let count=s.int("tot_point") as usize;let key=Key::data(owner,s.ptr("points"));
            let multiplier=|weight|if radius==0.{weight}else{weight/radius};
            match mode{
                0=>feather_at(e,owner,s,i,a,(u,multiplier(w+d.dot(normal))),None)?,
                2=>{
                    let o=i*layout.stride;let row=&mut e.bytes_mut(key)?[o..o+layout.stride];
                    let movable=if j==1{&[0,12,24][..]}else if j==0{row[layout.h1]=0;&[0]}else{row[layout.h2]=0;&[24]};
                    for &j in movable{let at=layout.vector+j;write(row,at,read(row,at)+d.x);write(row,at+4,read(row,at+4)+d.y);}
                    e.int(mask.key,"masklay_act",li as i64)?;
                    let l=Key::data(owner,l.old());e.ptr(l,"act_spline",s.old())?;e.ptr(l,"act_point",key.old+o as u64)?;
                }
                3=>{
                    let w=(w+d.dot(normal)).max(0.);
                    if fw<0{
                        let at=i*layout.stride+layout.weight;
                        write(e.bytes_mut(key)?,at,w);
                        if autokey {
                            let index=l.list("splines").take_while(|v|v.old()!=spline)
                                .map(|v|v.int("tot_point").max(0) as usize).sum::<usize>()+i;
                            key_feather(e,owner,l,frame,index,w)?;
                        }
                    }
                    else{feather_at(e,owner,s,i,a,(u,multiplier(w)),Some(fw as usize))?;}
                }
                _=>{
                    let data=e.bytes_mut(key)?;let b=(i+1)%count;
                    let (f,g)=(3.*u*(1.-u).powi(2),3.*u*u*(1.-u));
                    let denom=f*f+g*g;
                    for (j,h,v) in [(i,24,d*f/denom),(b,0,d*g/denom)]{
                        let o=j*layout.stride;let at=o+layout.vector+h;
                        write(data,at,read(data,at)+v.x);write(data,at+4,read(data,at+4)+v.y);
                        data[o+if h==0{layout.h1}else{layout.h2}]=0;
                    }
                }
            }
            Ok(true)
        })
    }
    fn mask_append_vertex(&mut self,mask:Handle,p:Vec2,end:Vec2,frame:f32)->Result<()> {
        let Some((l,s,i))=active_edit_point(self.value(mask)?)?else{return self.vse_mask_start_spline(mask,end.to_array());};
        let vertices=points(s).collect::<Vec<_>>();
        let n=vertices.len();
        let cyclic=s.int("flag")&2!=0;
        let at=if cyclic || (i>0&&i+1<n){
            let previous=coord(vertices[(i+n-1)%n])[1];
            let next=coord(vertices[(i+1)%n])[1];
            let center=coord(vertices[i])[1];
            let tangent=(center-previous).normalize_or_zero()+(next-center).normalize_or_zero();
            let before=tangent.dot(p-center)<0.;
            if before&&i==0{n}else{i+usize::from(!before)}
        }else if i==0{0}else{n};
        let reference=if at==0{0}else{at-1};
        let l=Key::data(mask.owner(),l.old());let s=Key::data(mask.owner(),s.old());
        self.transaction(|e|{
            e.vse_mask_batch(mask,"selection","DESELECT")?;
            e.edit(|e|{
                let l=e.value(l)?;let s=e.value(s)?;
                insert_curve_point(e,mask.owner(),l,s,at,end,0.5,Some(reference),frame)
            })
        })
    }
}

fn active_edit_point(mask:Value<'_>)->Result<Option<(Value<'_>,Value<'_>,usize)>>{
    let index=mask.int("masklay_act");
    let layer=(index>=0).then(||mask.list("masklayers").nth(index as usize)).flatten().filter(|l|eligible(*l));
    let Some(l)=layer else{return Ok(None);};
    let Some(s)=l.follow("act_spline")else{return Ok(None);};
    let stride=PointLayout::new(s)?.stride;
    let Some(i)=l.ptr("act_point").checked_sub(s.ptr("points")).filter(|p|p%stride as u64==0).map(|p|p as usize/stride)
        .filter(|&i|points(s).nth(i).is_some_and(selected))else{return Ok(None);};
    Ok(Some((l,s,i)))
}

fn insert_curve_point(e:&mut Edit<'_>,owner:u64,l:Value<'_>,s:Value<'_>,at:usize,co:Vec2,u:f32,reference:Option<usize>,frame:f32)->Result<()> {
    let layout=PointLayout::new(s)?;let n=s.int("tot_point") as usize;
    let cyclic=s.int("flag")&2!=0;
    let prev=if at>0{points(s).nth(at-1)}else if cyclic{points(s).nth(n-1)}else{None};
    let next=if at<n{points(s).nth(at)}else if cyclic{points(s).next()}else{None};
    let handle_type=|p:Value<'_>|p.int("bezt.h1").max(p.int("bezt.h2"));
    let (handle,parent_ref)=if let Some(index)=reference{
        let reference=points(s).nth(index).unwrap();
        let handle=if reference.int("bezt.h1")==VECTOR&&reference.int("bezt.h2")==VECTOR{
            let mut handle=3;
            let mut idx=index;
            for _ in 1..n{
                let adjacent=if at==0{if idx+1<n{Some(idx+1)}else{None}}
                    else{idx.checked_sub(1).or_else(||cyclic.then_some(n-1))};
                let Some(i)=adjacent else{break;};
                idx=i;
                let p=points(s).nth(i).unwrap();
                if p.int("bezt.h1")!=VECTOR||p.int("bezt.h2")!=VECTOR{handle=handle_type(p);break;}
            }
            handle
        }else{handle_type(reference)};
        (handle,Some(reference))
    }else{
        let near=match (prev,next){
            (Some(a),Some(b))=>Some(if co.distance_squared(coord(a)[1])<co.distance_squared(coord(b)[1]){a}else{b}),
            _=>prev.or(next),
        };
        (prev.into_iter().chain(next).map(|p|p.int("bezt.h2")).max().unwrap_or(0),near)
    };
    let stride=layout.stride;
    let dst=e.add(owner,"MaskSplinePoint",n+1)?;let old=Key::data(owner,s.ptr("points"));
    let mut data=vec![0;(n+1)*stride];
    for (j,p) in points(s).enumerate(){let q=j+usize::from(j>=at);let r=&mut data[q*stride..(q+1)*stride];r.copy_from_slice(p.bytes());set_selection(r,&layout,false);}
    let set=|d:&mut [u8],index:usize,h:usize,v:Vec2|{let j=index*stride+layout.vector+h*12;write(d,j,v.x);write(d,j+4,v.y);};
    for i in 0..3{set(&mut data,at,i,co);}
    if let Some(parent)=parent_ref.and_then(|p|crate::blend_bridge::motion_tracking::mask_parent_transform(p,frame)){
        let pos=parent.inverse()*co.as_dvec2().extend(1.);
        if pos.is_finite()&&pos.z!=0.{set(&mut data,at,1,(pos.truncate()/pos.z).as_vec2());}
    }
    set_selection(&mut data[at*stride..],&layout,true);
    let weight=match (prev,next){
        (Some(a),Some(b))=>base_weight([a.float("bezt.weight"),b.float("bezt.weight")],u),
        _=>prev.or(next).map_or(0.,|p|p.float("bezt.weight")),
    };
    write(&mut data,at*stride+layout.weight,weight);
    let radius=offset(s,"MaskSplinePoint","bezt")?+offset(s,"BezTriple","radius")?;
    let parent=offset(s,"MaskSplinePoint","parent")?;
    if let Some(p)=parent_ref.and_then(|p|p.field("parent")){
        let dest=at*stride+parent;
        data[dest..dest+p.bytes().len()].copy_from_slice(p.bytes());
    }else{
        let id=at*stride+parent+offset(s,"MaskParent","id_type")?;
        data[id..id+4].copy_from_slice(&(CLIP_PARENT as i32).to_le_bytes());
    }
    data[at*stride+layout.h1]=handle as u8;data[at*stride+layout.h2]=handle as u8;
    layout.calculate_handles(&mut data,cyclic);
    e.bytes_mut(dst)?.copy_from_slice(&data);
    let key=Key::data(owner,s.old());e.ptr(key,"points",dst.old)?;e.int(key,"tot_point",(n+1) as i64)?;e.int(key,"flag",s.int("flag")|1)?;
    let layer=Key::data(owner,l.old());e.ptr(layer,"act_spline",s.old())?;e.ptr(layer,"act_point",dst.old+(at*stride) as u64)?;
    if n!=0{e.delete(old)?;}
    if l.ptr("splines_shapes.first")==0{return Ok(());}
    let prior=l.list("splines").take_while(|p|p.old()!=s.old()).map(|s|s.int("tot_point") as usize).sum::<usize>();
    let point=prior+at;
    let left=(at+n)%(n+1);
    let right=(at+1)%(n+1);
    let vertex=|i,j|{let o=i*stride+layout.vector+j*12;Vec2::new(read(&data,o),read(&data,o+4))};
    let mut initial=[0.;8];
    let basis:[Vec2;3]=std::array::from_fn(|j|{
        let a=vertex(left,j);
        let line=vertex(right,j)-a;
        let p=vertex(at,j);
        initial[2*j]=p.x;initial[2*j+1]=p.y;
        let len=line.length_squared();
        if len==0.{Vec2::X}else{Vec2::new(line.dot(p-a),line.perp().dot(p-a))/len}
    });
    initial[6]=weight;initial[7]=read(&data,at*stride+radius);
    let old_count=l.list("splines").map(|p|p.int("tot_point") as usize).sum::<usize>();
    for keyframe in l.list("splines_shapes"){
        let Some(src)=keyframe.data("data")else{continue;};
        if keyframe.int("tot_vert") as usize!=old_count||src.len()<old_count*32{continue;}
        let mut bytes=Vec::with_capacity(src.len()+32);
        bytes.extend_from_slice(&src[..point*32]);bytes.extend_from_slice(&[0;32]);bytes.extend_from_slice(&src[point*32..]);
        let mut v=initial;
        if n>1{
            let a=shape_value(src,prior+left-usize::from(left>at));
            let b=shape_value(src,prior+right-usize::from(right>at));
            for (j,uv) in basis.into_iter().enumerate(){
                let a=Vec2::new(a[2*j],a[2*j+1]);
                let line=Vec2::new(b[2*j],b[2*j+1])-a;
                let p=a+line*uv.x+line.perp()*uv.y;
                v[2*j]=p.x;v[2*j+1]=p.y;
            }
        }
        set_shape_row(&mut bytes,point,v);
        let dst=e.add_owned_raw_data(owner,bytes)?;let k=Key::data(owner,keyframe.old());
        e.ptr(k,"data",dst.old)?;e.int(k,"tot_vert",keyframe.int("tot_vert")+1)?;e.delete(Key::data(owner,keyframe.ptr("data")))?;
    }
    Ok(())
}
