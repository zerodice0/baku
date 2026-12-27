use super::*;
use super::interpolation_geometry as geo;
use std::collections::BTreeMap;

type Sample=(usize,usize,f32);

fn padded(v:Value<'_>,range:Range<usize>,n:usize,reverse:bool,cyclic:bool)->Vec<Sample>{
    let point=attribute(v,"position");
    let index=|i|if reverse{range.end-1-i}else{range.start+i};
    let count=range.len();
    if count<=1 {return vec![(range.start,range.start,0.);n];}
    if count==n {return (0..n).map(|i|{let a=index(i);(a,a,0.)}).collect();}
    let mut dist=Vec::with_capacity(count+1);dist.push(0.);
    let point=|j|Vec3::from_array(float(point,index(j%count),[0.;3]));
    for i in 0..count {
        let length=if i+1==count && !cyclic{0.}else{point(i).distance(point(i+1))};
        dist.push(dist[i]+length);
    }
    if dist[count]<=1e-4 {for (i,value) in dist.iter_mut().enumerate(){*value=i as f32;}}
    let factor=(n-count) as f32/dist[count];
    let mut samples=Vec::with_capacity(n);
    for (i,v) in dist.windows(2).enumerate(){
        let segments=1+((v[1]*factor).round()-(v[0]*factor).round()) as usize;
        let a=index(i);
        let b=index(if i+1==count && !cyclic{i}else{(i+1)%count});
        samples.extend((0..segments).map(|j|(a,b,j as f32/segments as f32)));
    }
    if reverse && cyclic {
        let trailing= samples.iter().rev().take_while(|&&(a,_,t)|a==range.start && t>0.).count();
        samples.rotate_right(trailing);
    }
    samples
}
fn component(a:gp::Attribute<'_>,sample:Sample,i:usize)->f32 {
    let scalar=|p|a.element(p).and_then(|b|b.get(i*4..i*4+4)).and_then(|b|b.try_into().ok())
        .map_or(0.,|b|f32::from_bits(a.record.header().endian.u32(b)));
    let (a,b,t)=sample;let s=scalar(a);if t==0.{s}else{s+(scalar(b)-s)*t}
}
fn auto_flip(a:[Vec3;2],b:[Vec3;2])->bool{
    let u=b[0]-a[0];let v=b[1]-a[1];
    let det=u.truncate().perp_dot(v.truncate());
    if det.abs()>f32::EPSILON{
        let d=(a[1]-a[0]).truncate();
        let x=d.perp_dot(v.truncate())/det;let y=d.perp_dot(u.truncate())/det;
        if x>0. && x<1. && y>0. && y<1. {
            if u.normalize_or_zero().dot(v.normalize_or_zero())>0.9659258 {
                let left=a[0].distance_squared(b[0]);let other=a[1].distance_squared(b[0]);
                return if left>=other{other>=a[1].distance_squared(b[1])}else{left<a[0].distance_squared(b[1])};
            }
            return true;
        }
    }
    (a[1]-a[0]).dot(b[1]-b[0])<0.
}

fn curve_selection(v:Value<'_>,offsets:&[usize])->Vec<usize>{
    let s=attribute(v,".selection");
    offsets.windows(2).enumerate().filter_map(|(c,w)| {
        (w[0]..w[1]).any(|i|s.is_none_or(|s|s.int(if s.domain==CURVE{c}else{i}).unwrap_or(1)!=0)).then_some(c)
    }).collect()
}

impl NativeEngine {
    pub fn gp_take_interpolation_preview(&mut self,object:Handle,frame:i32)->Option<f32> {
        let (_,generation,source,number,factor)=self.grease_interpolation_preview.take()?;
        (self.doc_generation()==generation && object==source && frame==number).then_some(factor)
    }

    pub fn gp_set_interpolation_preview(&mut self,base:crate::dom::Checkpoint,object:Handle,frame:i32,factor:f32)->Result<()>{
        let preview=self.checkpoint();
        self.restore(&base)?;
        self.grease_interpolation_preview=Some((std::sync::Arc::new(preview),self.doc_generation(),object,frame,factor));
        Ok(())
    }

    pub fn gp_interpolate_strokes(&mut self,layer:Handle,low:i32,high:i32,frames:&[(i32,f32)],flip:&str,
                                  selected:bool,smooth:f32,steps:usize,replace:bool)->Result<()> {
        if frames.is_empty(){return Ok(());}
        let from=self.gp_frame_drawing(layer,low)?.ok_or_else(||ShimError::missing("from drawing"))?;
        let to=self.gp_frame_drawing(layer,high)?.ok_or_else(||ShimError::missing("to drawing"))?;
        let source=self.document_arc();
        let start=from.key.value(&source)?;
        let end=to.key.value(&source)?;
        let av=self.gp_offsets(from)?;let bv=self.gp_offsets(to)?;
        let (as_,bs_)=if selected {(curve_selection(start,&av),curve_selection(end,&bv))}else{(Vec::new(),Vec::new())};
        let mut paired=vec![None;av.len()-1];
        if !as_.is_empty()&&!bs_.is_empty(){for (a,b) in as_.into_iter().zip(bs_){paired[a]=Some(b);}}
        else {for (i,slot) in paired.iter_mut().take(bv.len()-1).enumerate(){*slot=Some(i);}}
        let ap=attribute(start,"position");let bp=attribute(end,"position");
        let ca=attribute(start,"cyclic");let cb=attribute(end,"cyclic");
        let ta=attribute(start,"curve_type");let tb=attribute(end,"curve_type");
        let oa=attribute(start,"nurbs_order");let ob=attribute(end,"nurbs_order");
        let ma=attribute(start,"knots_mode");let mb=attribute(end,"knots_mode");
        let mut ka=geo::custom_knots(start,&av)?;
        let mut kb=geo::custom_knots(end,&bv)?;
        let mut offset=vec![0];let mut points=Vec::new();
        let mut left_controls=Vec::new();
        let mut right_controls=Vec::new();
        let mut kinds=Vec::new();
        let mut cycles=Vec::new();
        let mut knot_modes=Vec::new();
        let mut orders=Vec::new();
        let mut knots=Vec::new();
        let priorities=[1,0,2,3];
        for (i,j) in paired.iter().copied().enumerate(){
            let a=av[i]..av[i+1];
            let x=int(ta,i,0).clamp(0,3);
            let cycle=int(ca,i,0)!=0;
            let Some(j)=j.filter(|&j|bv[j+1]>bv[j] && !a.is_empty()) else {
                let samples=padded(start,a.clone(),a.len(),false,cycle);
                left_controls.extend(geo::controls(start,a.clone(),x,cycle,false,&samples));
                right_controls.resize(left_controls.len(),None);
                points.extend(samples.into_iter().map(|s|(s,None)));offset.push(points.len());
                kinds.push(x as u8);
                cycles.push(cycle);
                let mode=int(ma,i,0);
                knot_modes.push(mode as u8);
                orders.push(int(oa,i,4) as u8);
                knots.push((ka[i].take(),None));
                continue;
            };
            let b=bv[j]..bv[j+1];
            let flip=if flip=="AUTO" {
                let ends=|p,r:&Range<usize>|[r.start,r.end-1].map(|i|Vec3::from_array(float(p,i,[0.;3])));
                a.len()>1 && b.len()>1 && auto_flip(ends(ap,&a),ends(bp,&b))
            }else{flip=="FLIP"};
            let n=a.len().max(b.len());
            if n>gp::MAX_POINTS-points.len(){return Err(ShimError::range("interpolated Grease Pencil drawing size"));}
            let a_reverse=flip && a.len()<b.len();
            let b_reverse=flip && !a_reverse;
            let y=int(tb,j,0).clamp(0,3);
            let cycle_b=int(cb,j,0)!=0;
            let kind=if priorities[x as usize]>=priorities[y as usize]{x}else{y};
            let sa=padded(start,a.clone(),n,a_reverse,cycle);
            let sb=padded(end,b.clone(),n,b_reverse,cycle_b);
            left_controls.extend(geo::controls(start,a,x,cycle,a_reverse,&sa));
            right_controls.extend(geo::controls(end,b,y,cycle_b,b_reverse,&sb).into_iter().map(Some));
            points.extend(sa.into_iter().zip(sb.into_iter().map(Some)));
            offset.push(points.len());
            kinds.push(kind as u8);
            cycles.push(if ca.is_some(){cycle}else{cycle_b});
            let take_left=x==3;
            let mode=if take_left{int(ma,i,0)}else{int(mb,j,0)};
            let order=if take_left{int(oa,i,4)}else{int(ob,j,4)}.clamp(2,127) as usize;
            knot_modes.push(mode as u8);
            orders.push(order as u8);
            let knots_a=ka[i].take().map(|k|geo::pad_knots(k,n,order,a_reverse));
            let knots_b=kb[j].take().map(|k|geo::pad_knots(k,n,order,b_reverse));
            knots.push(if mode==4 {(knots_a,knots_b)}else{(None,None)});
        }
        let existing=self.gp_frames(layer)?.into_iter().collect::<std::collections::HashSet<_>>();
        for &(frame,t) in frames {
            if !replace && existing.contains(&frame){continue;}
            let mut fields=BTreeMap::new();
            for attr in gp::attributes(start,gp::GEOMETRY){fields.insert(attr.name,(Some(attr),None));}
            for attr in gp::attributes(end,gp::GEOMETRY){fields.entry(attr.name).or_insert((None,None)).1=Some(attr);}
            let mut controls=left_controls.iter().copied().zip(&right_controls).map(|(a,b)|b.map_or(a,|b|geo::Control{
                p:a.p.lerp(b.p,t),
                h:std::array::from_fn(|i|a.h[i].lerp(b.h[i],t)),
                types:std::array::from_fn(|i|geo::handle_type(a.types[i],b.types[i])),
            })).collect::<Vec<_>>();
            let mut cols=Vec::new();
            if kinds.contains(&2){
                for (i,r) in offset.windows(2).enumerate(){
                    if kinds[i]==2{geo::update_handles(&mut controls[r[0]..r[1]],cycles[i]);}
                }
                for (side,name,ty) in [(0,"handle_left","handle_type_left"),(1,"handle_right","handle_type_right")]{
                    cols.push((name.to_owned(),FLOAT3,POINT,controls.len(),controls.iter().flat_map(|c|floats::<3,12>(c.h[side].to_array())).collect()));
                    cols.push((ty.to_owned(),INT8,POINT,controls.len(),controls.iter().map(|c|c.types[side] as u8).collect()));
                }
            }
            if smooth>0. && steps>0 {
                for (i,w) in offset.windows(2).enumerate(){
                    if w[1]<=w[0]+1{continue;}
                    let old=controls[w[0]..w[1]].iter().map(|c|c.p).collect::<Vec<_>>();
                    let cycle=cycles[i];
                    for (p,c) in controls[w[0]..w[1]].iter_mut().enumerate(){
                        if !cycle && (p==0 || p+1==old.len()){continue;}
                        let (sum,norm)=gp::smooth_weights(steps,old.len() as isize,p as isize,cycle,false,true)
                            .fold((Vec3::ZERO,0.),|(v,n),(j,w)|(v+(old[j]-old[p])*w as f32,n+w as f32));
                        if norm>0.{c.p+=sum*(smooth/norm);}
                    }
                }
            }
            cols.push(("position".to_owned(),FLOAT3,POINT,controls.len(),controls.iter().flat_map(|c|floats::<3,12>(c.p.to_array())).collect()));
            cols.push(("curve_type".to_owned(),INT8,CURVE,kinds.len(),kinds.clone()));
            if kinds.contains(&3){
                cols.push(("knots_mode".to_owned(),INT8,CURVE,kinds.len(),knot_modes.clone()));
                cols.push(("nurbs_order".to_owned(),INT8,CURVE,kinds.len(),orders.clone()));
            }
            for (name,(a,b)) in fields {
                if matches!(name,"position"|"curve_type"|"nurbs_order"|"knots_mode"|"handle_left"|"handle_right"|"handle_type_left"|"handle_type_right")
                    || name=="nurbs_weight" && !kinds.contains(&3){continue;}
                let ty=a.or(b).unwrap().kind;
                if let (Some(a),Some(b))=(a,b) && (a.kind!=b.kind || a.domain!=b.domain){return Err(ShimError::unsupported("interpolation attribute type mismatch"));}
                let domain=a.or(b).unwrap().domain;
                if !matches!(domain,POINT|CURVE) {return Err(ShimError::unsupported("interpolation attribute domain"));}
                let count=if domain==POINT{points.len()}else{paired.len()};
                let width=ty.size().ok_or_else(||ShimError::unsupported("interpolation attribute storage"))?;
                let mut bytes=Vec::with_capacity(count*width);
                let mut append=|l:Sample,r:Option<Sample>|{
                    if ty.floats(){
                        for k in 0..width/4 {
                            let default=match name {"opacity"|"fill_opacity"|"u_scale"=>1.,"radius"=>0.01,_=>0.};
                            let x=a.map(|a|component(a,l,k));
                            let y=b.zip(r).map(|(b,r)|component(b,r,k));
                            let value=match (x,y){(Some(x),Some(y))=>x+(y-x)*t,(Some(x),None)|(None,Some(x))=>x,_=>default};
                            bytes.extend(value.to_le_bytes());
                        }
                    }else{
                        let at=|s:Sample|if s.2<0.5{s.0}else{s.1};
                        let original=a.and_then(|a|a.element(at(l)));
                        let other=b.zip(r).and_then(|(b,q)|b.element(at(q)));
                        if let Some(row)=if domain==CURVE || t<0.5 {original.or(other)}else{other.or(original)}{bytes.extend_from_slice(row);}
                        else{bytes.resize(bytes.len()+width,0);}
                    }
                };
                if domain==POINT {for &(a,b) in &points{append(a,b);}}
                else {for (i,j) in paired.iter().copied().enumerate(){append((i,i,0.),j.map(|j|(j,j,0.)));}}
                cols.push((name.to_owned(),ty,domain,count,bytes));
            }
            let new=!existing.contains(&frame);
            if new {
                let end_marker=gp::frames(self.value(layer)?).any(|f|f.number==frame && f.index<0);
                if end_marker {self.gp_edit_frame(layer,"remove",frame,0,false)?;}
                self.gp_edit_frame(layer,"new",frame,0,false)?;
                self.gp_set_frame(layer,frame,"keyframe_type",&json!("BREAKDOWN"))?;
            }
            let drawing=self.gp_frame_drawing(layer,frame)?.ok_or_else(||ShimError::missing("interpolated drawing"))?;
            let detached=if new{None}else{self.gp_detach_shared_frame(layer,frame)?};
            let drawing=detached.unwrap_or(drawing);
            let columns=cols.iter_mut().map(|(n,t,d,c,b)|(n.as_str(),*t,*d,*c,std::mem::take(b))).collect::<Vec<_>>();
            let mut knot_bytes=Vec::new();
            for (i,(a,b)) in knots.iter().enumerate().filter(|(i,_)|kinds[*i]==3 && knot_modes[*i]==4) {
                let count=offset[i+1]-offset[i]+usize::from(orders[i]);
                let key=a.as_ref().or(b.as_ref()).ok_or_else(||ShimError::value("missing interpolated NURBS knot vector"))?;
                if key.len()!=count{return Err(ShimError::range("interpolated NURBS knot count"));}
                for (j,&x) in key.iter().enumerate(){
                    let y=b.as_ref().and_then(|b|b.get(j)).copied().unwrap_or(x);
                    knot_bytes.extend((x+(y-x)*t.clamp(0.,1.)).to_le_bytes());
                }
            }
            if new || detached.is_some(){self.gp_init_drawing_columns(drawing,&offset,&columns)?;}
            else{
                self.writable(drawing)?;
                self.edit(|e|{
                    let d=drawing.key;
                    attrs::remove_matching(e,d,gp::GEOMETRY,|_|true)?;
                    discard_deform(e,d)?;
                    if e.value(d)?.ptr("geometry.custom_knots")!=0{
                        e.ptr(d,"geometry.custom_knots",0)?;
                        e.int(d,"geometry.custom_knot_num",0)?;
                    }
                    write_offsets(e,d,&offset)?;
                    attrs::store_columns(e,d,gp::GEOMETRY,&columns)
                })?;
            }
            if !knot_bytes.is_empty(){
                self.edit(|e|{
                    let storage=e.raw(drawing.owner(),&knot_bytes)?;
                    e.ptr(drawing.key,"geometry.custom_knots",storage.old)?;
                    e.int(drawing.key,"geometry.custom_knot_num",(knot_bytes.len()/4) as i64)
                })?;
            }
        }
        Ok(())
    }
}
