use super::*;
use glam::{DVec3, Mat4, Vec3};
use std::collections::BTreeSet;

fn attr<'a>(d: Value<'a>, name: &str) -> Option<gp::Attribute<'a>> { gp::attr(d, gp::GEOMETRY, name) }
fn index(d: Value<'_>, name: &str, i: usize) -> i32 { attr(d,name).and_then(|a| a.int(i)).unwrap_or(0) }
fn style(styles: &[i64], d: Value<'_>, c: usize) -> i64 {
    styles.get(index(d,"material_index",c).max(0) as usize).copied().unwrap_or(256)
}
fn curve_value(d: Value<'_>, name: &str, w: &[usize]) -> f32 {
    let default=if name=="radius" {0.01}else{1.};
    let value=attr(d,name);
    (w[0]..w[1]).map(|p|value.and_then(|a|a.float::<1>(p)).map_or(default,|x|x[0])).sum::<f32>() /(w[1]-w[0]) as f32
}
fn selected(d: Value<'_>, c: usize, p: usize) -> bool { gp_point_selection(attr(d,".selection"),c,p) }
fn curve_selected(d: Value<'_>, c: usize, w: &[usize]) -> bool { (w[0]..w[1]).any(|p| selected(d,c,p)) }
fn store_selection(e: &mut Edit<'_>, d: Key, domain: u8, flags: &[u8]) -> Result<()> {
    attrs::store_on_domain(e,d,gp::GEOMETRY,".selection",AttrType(0),domain,flags)
}

impl NativeEngine {
    fn gp_batch_styles(&self, data: Handle) -> Result<Vec<i64>> {
        self.gp_materials(data)?.into_iter().map(|m| {
            m.map_or(Ok(256), |h| Ok(self.value(h)?.follow("gp_style").map_or(256, |s| s.int("flag"))))
        }).collect()
    }

    pub fn gp_set_drawing_selection_domain(&mut self, drawing: Handle, stroke: bool) -> Result<()> {
        let d = expected(self,drawing,gp::DRAWING)?;
        let Some(selection) = attr(d,".selection") else { return Ok(()); };
        if (selection.domain==4)==stroke { return Ok(()); }
        let offsets=self.gp_offsets(drawing)?;
        let flags=offsets.windows(2).enumerate().flat_map(|(i,w)| {
            let value=u8::from(curve_selected(d,i,w));
            std::iter::repeat_n(value,if stroke {1} else {w[1]-w[0]})
        }).collect::<Vec<_>>();
        self.edit(|e|store_selection(e,drawing.key,if stroke {4}else{0},&flags))
    }

    pub fn gp_batch_select(&mut self, data: Handle, drawings: &[(Handle,Handle)], action: &str, option: &str, flag: bool, threshold: f32) -> Result<()> {
        let styles=self.gp_batch_styles(data)?;
        let mut materials=BTreeSet::new();
        let mut ranges=Vec::new();
        let similarity=matches!(option,"RADIUS"|"OPACITY");
        let name=if option=="RADIUS" {"radius"}else{"opacity"};
        if action=="similar" && (option=="MATERIAL" || similarity) {
            for &(_,drawing) in drawings {
                let d=self.value(drawing)?;
                for (c,w) in self.gp_offsets(drawing)?.windows(2).enumerate() {
                    if style(&styles,d,c)&6!=0 || !curve_selected(d,c,w) { continue; }
                    if similarity { ranges.push(curve_value(d,name,w)); } else { materials.insert(index(d,"material_index",c)); }
                }
            }
            ranges.sort_by(f32::total_cmp);
        }
        for &(_,drawing) in drawings {
            let d=self.value(drawing)?;
            let offsets=self.gp_offsets(drawing)?;
            let stroke=attr(d,".selection").is_some_and(|a|a.domain==4);
            if stroke && matches!(action,"less"|"more"|"linked") { continue; }
            let mut fill=BTreeSet::new();
            if action=="fill" {
                for (c,w) in offsets.windows(2).enumerate() {
                    let id=index(d,"fill_id",c);
                    if id!=0 && style(&styles,d,c)&6==0 && curve_selected(d,c,w) {fill.insert(id);}
                }
            }
            let layer=action=="similar" && option=="LAYER" && offsets.windows(2).enumerate()
                .any(|(c,w)|style(&styles,d,c)&6==0 && curve_selected(d,c,w));
            let mut out=Vec::with_capacity(if stroke {offsets.len().saturating_sub(1)}else{*offsets.last().unwrap_or(&0)});
            for (c,w) in offsets.windows(2).enumerate() {
                let a=w[0];let b=w[1];let power=style(&styles,d,c);let any=curve_selected(d,c,w);
                let matched=match action {
                    "linked" if flag => (a..b).all(|p|selected(d,c,p)),
                    "linked" => any,
                    "fill" => any || fill.contains(&index(d,"fill_id",c)),
                    "type" => power & if option=="FILL" {512}else{256} !=0,
                    "similar" if similarity => {
                        let v=curve_value(d,name,w);
                        let i=ranges.partition_point(|&k|k < v-threshold);
                        ranges.get(i).is_some_and(|&k|k<=v+threshold)
                    }
                    "similar" if option=="MATERIAL" => materials.contains(&index(d,"material_index",c)),
                    "similar" => layer,
                    _ => false,
                };
                let cyclic=index(d,"cyclic",c)!=0;
                for p in a..if stroke {a+1}else{b} {
                    let old=selected(d,c,p);
                    let v=if power&6!=0 {old} else if matches!(action,"less"|"more") {
                        let prev=if p>a {selected(d,c,p-1)}else{cyclic && selected(d,c,b-1)};
                        let next=if p+1<b {selected(d,c,p+1)}else{cyclic && selected(d,c,a)};
                        if action=="less" {old&&prev&&next}else{old||prev||next}
                    } else if matched { !flag } else {old};
                    out.push(u8::from(v));
                }
            }
            self.edit(|e|store_selection(e,drawing.key,if stroke{4}else{0},&out))?;
        }
        Ok(())
    }

    pub fn gp_batch_curve_edit(&mut self, data: Handle, drawing: Handle, action: &str, direction: &str) -> Result<()> {
        let d=expected(self,drawing,gp::DRAWING)?;
        let offsets=self.gp_offsets(drawing)?;
        let material=self.gp_batch_styles(data)?;
        let spans=offsets.windows(2).collect::<Vec<_>>();
        let is_selected=spans.iter().enumerate().map(|(c,w)| material.get(index(d,"material_index",c).max(0) as usize).is_none_or(|f|f&6==0) && curve_selected(d,c,w)).collect::<Vec<_>>();
        if !is_selected.contains(&true) {return Ok(());}
        let mut order=(0..spans.len()).collect::<Vec<_>>();
        if action=="reorder" {
            match direction {
                "TOP"=>order.sort_by_key(|&c|is_selected[c]),
                "BOTTOM"=>order.sort_by_key(|&c|!is_selected[c]),
                "UP"=>for i in (1..order.len()).rev() {if is_selected[order[i-1]]&&!is_selected[order[i]] {order.swap(i-1,i);}},
                _=>for i in 1..order.len() {if is_selected[order[i]]&&!is_selected[order[i-1]] {order.swap(i-1,i);}},
            }
            if order.iter().copied().eq(0..order.len()) {return Ok(());}
            return self.gp_strokes(drawing,"reorder",&[],Some(&order));
        }
        let mut point_map=Vec::new();let mut curve_map=Vec::new();let mut new_offsets=vec![0];let mut selection=Vec::new();let mut cycles=Vec::new();
        let mut append=|c, points: Vec<usize>, force: Option<bool>, cyclic: bool| {
            if points.is_empty(){return;}
            curve_map.push(Some(c));cycles.push(u8::from(cyclic));
            for p in points {point_map.push(Some(p));selection.push(u8::from(force.unwrap_or_else(||selected(d,c,p))));}
            new_offsets.push(point_map.len());
        };
        for (c,w) in spans.into_iter().enumerate() {
            let span=w[0]..w[1];let cyclic=index(d,"cyclic",c)!=0;
            if is_selected[c] && action=="reverse" {
                if matches!(index(d,"curve_type",c),2|3) && attr(d,"handle_left").is_some() {
                    return Err(ShimError::unsupported("'stroke_switch_direction' cannot reverse Bezier handles"));
                }
                append(c,span.rev().collect(),None,cyclic);
            } else if is_selected[c] && action=="split" && !span.clone().all(|p|selected(d,c,p)) {
                let mut current=w[0];
                while current<w[1] {
                    let active=selected(d,c,current);
                    let end=(current+1..w[1]).find(|&p|selected(d,c,p)!=active).unwrap_or(w[1]);
                    if active {append(c,(current..end).collect(),Some(true),false);}
                    current=end;
                }
                if cyclic {
                    if (w[0]..w[1]).filter(|&p|selected(d,c,p)).take(2).count()>1 {
                        return Err(ShimError::unsupported("'stroke_split' cannot split multiple selected points on a cyclic stroke"));
                    }
                    append(c,(w[0]..w[1]).collect(),Some(false),true);
                } else {
                    let mut runs=Vec::new(); let mut p=w[0];
                    while p<w[1] {
                        if selected(d,c,p){p+=1;continue;}
                        let end=(p+1..w[1]).find(|&i|selected(d,c,i)).unwrap_or(w[1]);
                        let a=p.saturating_sub(1).max(w[0]);
                        let b=(end+1).min(w[1]);
                        runs.push(a..b);
                        p=end;
                    }
                    for run in runs {append(c,run.collect(),Some(false),false);}
                }
            } else {append(c,span.collect(),None,cyclic);}
        }
        self.edit(|e| {
            attrs::remap(e,drawing.key,gp::GEOMETRY,&[(0,&point_map),(4,&curve_map)])?;
            write_offsets(e,drawing.key,&new_offsets)?;
            store_selection(e,drawing.key,0,&selection)?;
            attrs::store_on_domain(e,drawing.key,gp::GEOMETRY,"cyclic",AttrType(0),4,&cycles)
        })
    }

    pub fn gp_batch_opacity(&mut self, data: Handle, drawing: Handle, stroke: f32, fill: f32) -> Result<()> {
        let d=expected(self,drawing,gp::DRAWING)?;
        let offsets=self.gp_offsets(drawing)?;
        let styles=self.gp_batch_styles(data)?;
        let value=|name,i| attr(d,name).and_then(|a|a.float::<1>(i)).map_or(1.,|[v]|v);
        let mut stroke_data=Vec::with_capacity(offsets.last().copied().unwrap_or(0)*4);
        let mut fill_data=Vec::with_capacity(offsets.len().saturating_sub(1)*4);
        for (c,w) in offsets.windows(2).enumerate(){
            let editable=styles.get(index(d,"material_index",c).max(0) as usize).is_none_or(|f|f&6==0);
            let any=editable&&curve_selected(d,c,w);
            fill_data.extend(if any{fill}else{value("fill_opacity",c)}.to_le_bytes());
            for p in w[0]..w[1] {stroke_data.extend(if any{stroke}else{value("opacity",p)}.to_le_bytes());}
        }
        self.edit(|e|{
            attrs::store(e,drawing.key,gp::GEOMETRY,"opacity",AttrType(5),0,stroke_data.len()/4,&stroke_data)?;
            attrs::store(e,drawing.key,gp::GEOMETRY,"fill_opacity",AttrType(5),4,fill_data.len()/4,&fill_data)
        })
    }

    pub fn gp_interpolate_between(&mut self, layer: Handle, low: i32, high: i32, step: usize, flip: &str) -> Result<()> {
        let from=self.gp_frame_drawing(layer,low)?.ok_or_else(||ShimError::missing("start drawing"))?;
        let to=self.gp_frame_drawing(layer,high)?.ok_or_else(||ShimError::missing("end drawing"))?;
        let offsets=self.gp_offsets(from)?;
        if offsets!=self.gp_offsets(to)? {
            return Err(ShimError::unsupported("'interpolate_sequence' requires equal stroke topology"));
        }
        let start=self.value(from)?;let end=self.value(to)?;
        let positions=|d|attr(d,"position");
        let mut mapping=Vec::with_capacity(*offsets.last().unwrap_or(&0));
        for w in offsets.windows(2) {
            let p=|d,i| positions(d).and_then(|a|a.float::<3>(i)).map(Vec3::from_array).unwrap_or(Vec3::ZERO);
            let left=p(start,w[0]);let right=p(start,w[1]-1);
            let a=p(end,w[0]);let b=p(end,w[1]-1);
            let reverse=flip=="FLIP" || flip=="AUTO" && left.distance_squared(a)+right.distance_squared(b)>left.distance_squared(b)+right.distance_squared(a);
            if reverse{mapping.extend((w[0]..w[1]).rev());}else{mapping.extend(w[0]..w[1]);}
        }
        let cols=[("position",AttrType(7),3,0.),("radius",AttrType(5),1,0.01),("opacity",AttrType(5),1,1.)];
        let data=cols.into_iter().filter_map(|(name,kind,n,default)| {
            let a=attr(start,name);let b=attr(end,name);
            if a.is_none()&&b.is_none(){return None;}
            let values=|v:Option<gp::Attribute<'_>>,i| match n {
                3=>v.and_then(|a|a.float::<3>(i)).unwrap_or([default;3]),
                _=>[v.and_then(|a|a.float::<1>(i)).map_or(default, |x|x[0]),0.,0.],
            };
            Some((name,kind,n,mapping.iter().copied().enumerate().map(|(i,j)|(values(a,i),values(b,j))).collect::<Vec<_>>()))
        }).collect::<Vec<_>>();
        let existing=self.gp_frames(layer)?.into_iter().collect::<BTreeSet<_>>();
        for at in (low.saturating_add(step as i32)..high).step_by(step) {
            if existing.contains(&at){continue;}
            self.gp_edit_frame(layer,"copy",low,at,false)?;
            self.gp_set_frame(layer,at,"select",&json!(false))?;
            self.gp_set_frame(layer,at,"keyframe_type",&json!("BREAKDOWN"))?;
            let d=self.gp_frame_drawing(layer,at)?.ok_or_else(||ShimError::missing("interpolated drawing"))?;
            let t=((i64::from(at)-i64::from(low)) as f32)/((i64::from(high)-i64::from(low)) as f32);
            self.edit(|e|{
                for (name,kind,n,values) in &data {
                    let mut bytes=Vec::with_capacity(values.len()*n*4);
                    for (a,b) in values {
                        for j in 0..*n {bytes.extend((a[j]+(b[j]-a[j])*t).to_le_bytes());}
                    }
                    attrs::store(e,d.key,gp::GEOMETRY,name,*kind,0,values.len(),&bytes)?;
                }
                Ok(())
            })?;
        }
        Ok(())
    }

    pub fn gp_selected_position_sum(&self, data: Handle, layer: Handle, drawing: Handle) -> Result<(DVec3,u64)> {
        let d=expected(self,drawing,gp::DRAWING)?;
        let styles=self.gp_batch_styles(data)?;
        let mut transform=Mat4::IDENTITY;
        let mut node=Some(self.value(layer)?);
        for _ in 0..4096 {
            let Some(v)=node else { break; };
            if v.ty()==gp::LAYER {transform=crate::dom::render::grease_pencil::record_transform(v,"translation","rotation","scale")*transform;}
            node=v.follow("base.parent");
        }
        let position=attr(d,"position");let mut sum=DVec3::ZERO;let mut count=0;
        for (c,w) in self.gp_offsets(drawing)?.windows(2).enumerate() {
            if styles.get(index(d,"material_index",c).max(0) as usize).is_some_and(|f|f&6!=0){continue;}
            for p in w[0]..w[1] {
                if selected(d,c,p) && let Some(co)=position.and_then(|pvec|pvec.float::<3>(p)) {
                    sum+=transform.transform_point3(Vec3::from_array(co)).as_dvec3();count+=1;
                }
            }
        }
        Ok((sum,count))
    }
}
