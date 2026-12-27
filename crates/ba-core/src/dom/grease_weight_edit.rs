use super::*;
use super::super::grease_pencil_weights as weights;
use glam::Vec2;
use std::collections::{BTreeMap,BTreeSet};

fn deform_layer(d: Value<'_>) -> Option<Value<'_>> {
    let attrs = d.field("geometry.point_data")?;
    attrs.array("layers").take(attrs.int("totlayer").max(0) as usize).find(|a| a.int("type") == 2)
}

fn normalize(row: &mut [(usize, f32)], locked: &[bool], active: Option<usize>) {
    if row.len() <= 1 { return; }
    for switching in [active, None] {
        let lock = |i| locked.get(i).copied().unwrap_or(true) || switching == Some(i);
        let mut sum = 0.;
        let mut sum_locked = 0.;
        let mut sum_unlocked = 0.;
        let mut count_locked = 0;
        for &(i,w) in row.iter().filter(|(_,w)| *w > f32::EPSILON) {
            sum += w;
            if lock(i) { sum_locked += w; count_locked += 1; }
            else { sum_unlocked += w; }
        }
        if sum == 1. { return; }
        if sum_unlocked == 0. {
            if count_locked == 1 { return; }
            continue;
        }
        if sum_locked >= 1. - 1e-6 {
            for (i,w) in row.iter_mut() { if !lock(*i) { *w = 0.; } }
            if sum_locked == 1. { return; }
            continue;
        }
        let f = (1.-sum_locked)/sum_unlocked;
        for (i,w) in row.iter_mut() { if !lock(*i) && *w > f32::EPSILON { *w = (*w*f).clamp(0.,1.); } }
        return;
    }
}

fn smooth(src: &[f32], dst: &mut [f32], iterations: usize, influence: f32, cyclic: bool) {
    if src.len() <= 1 { return; }
    let half = iterations*iterations/4 + 2*iterations + 12;
    let mut w = 1_f64;
    let mut total = 0.;
    dst.fill(0.);
    for offset in (1..=iterations).rev() {
        for (i,x) in dst.iter_mut().enumerate() {
            let before = if cyclic { (i + src.len() - offset % src.len()) % src.len() } else { i.saturating_sub(offset) };
            let after = if cyclic { (i+offset) % src.len() } else { (i+offset).min(src.len()-1) };
            *x = (f64::from(*x) + f64::from(src[before] - src[i])*w) as f32;
            *x = (f64::from(*x) + f64::from(src[after] - src[i])*w) as f32;
        }
        total += 2.*w;
        w *= (half+offset) as f64 / (half+1-offset) as f64;
    }
    total += w;
    for (x,&o) in dst.iter_mut().zip(src) { *x = (f64::from(o) + f64::from(influence * *x) / total) as f32; }
}

fn store_rows(e: &mut Edit<'_>, d: Key, names: &[String], rows: &[Vec<(usize, f32)>], changes: &[usize]) -> Result<()> {
    let Some(layer) = deform_layer(e.value(d)?) else {
        return weights::store(e,d,false,&names.iter().map(String::as_str).collect::<Vec<_>>(),rows);
    };
    let verts = Key::data(d.owner, layer.ptr("data"));
    for (i,row) in layer.array("data").enumerate().take(rows.len()).filter(|(i,_)| changes.binary_search(i).is_ok()) {
        let weights = &rows[i];
        let size = row.int("totweight").max(0) as usize;
        if size == weights.len() {
            if size == 0 { continue; }
            let existing = Key::data(d.owner,row.ptr("dw"));
            for (j, ((group, w), old)) in weights.iter().zip(row.array("dw").take(size)).enumerate() {
                if *w != old.float("weight") || *group != old.int("def_nr") as usize {
                    field(e,existing,"MDeformWeight",j,"def_nr",*group as u64)?;
                    field(e,existing,"MDeformWeight",j,"weight",u64::from(w.to_bits()))?;
                }
            }
        } else if weights.is_empty() {
            field(e,verts,"MDeformVert",i,"dw",0)?;
            field(e,verts,"MDeformVert",i,"totweight",0)?;
        } else {
            let new = e.add(d.owner,"MDeformWeight",weights.len())?;
            for (j,&(group,w)) in weights.iter().enumerate() {
                field(e,new,"MDeformWeight",j,"def_nr",group as u64)?;
                field(e,new,"MDeformWeight",j,"weight",u64::from(w.to_bits()))?;
            }
            field(e,verts,"MDeformVert",i,"dw",new.old)?;
            field(e,verts,"MDeformVert",i,"totweight",weights.len() as u64)?;
        }
    }
    Ok(())
}

struct PaintPoint {
    drawing:usize,
    point:usize,
    xy:Vec2,
    readonly:bool,
}
struct PaintDrawing {
    handle:Handle,
    names:Vec<String>,
    weights:Vec<Vec<(usize,f32)>>,
    group:usize,
    created:bool,
    locked:Vec<bool>,
    changed:BTreeSet<usize>,
    falloff:f32,
}
impl PaintDrawing {
    fn weight(&self,p:usize)->f32 {
        self.weights[p].iter().find(|&&(g,_)|g==self.group).map_or(0.,|&(_,w)|w)
    }
}

fn nearest<const N:usize>(points:&[PaintPoint],touched:&BTreeSet<usize>,i:usize)->[(f32,usize);N] {
    let p=points[i].xy;
    let mut list=[(f32::INFINITY,usize::MAX);N];
    let mut left=touched.range(..i).rev().copied().peekable();
    let mut right=touched.range(i..).copied().peekable();
    loop {
        let dx=|j:Option<&usize>|j.map_or(f32::INFINITY,|&j|(points[j].xy.x-p.x).abs());
        let a=dx(left.peek());let b=dx(right.peek());
        if !a.min(b).is_finite() || a.min(b).powi(2)>list[N-1].0{break;}
        let j=if a<b{left.next()}else{right.next()}.unwrap();
        let distance=p.distance_squared(points[j].xy);
        let at=list.partition_point(|&(d,ix)| (d,ix)<(distance,j));
        if at<N {list.copy_within(at..N-1,at+1);list[at]=(distance,j);}
    }
    list
}

impl NativeEngine {
    pub fn gp_weight_drawn_stroke(&mut self,object:Handle,scene:Handle,drawing:Handle,back:bool)->Result<()> {
        let groups=self.collection_items(object,"vertex_groups")?;
        let Some(&group)=groups.get(self.vertex_group_active_index(object)? as usize) else{return Ok(());};
        let name=self.value(group)?.string("name").to_owned();
        let weight=self.value(scene)?.follow("toolsettings").map_or(0.,|t|t.float("vgroup_weight"));
        let offsets=self.gp_offsets(drawing)?;
        if offsets.len()<2{return Ok(());}
        let i=if back{0}else{offsets.len()-2};
        let points=offsets[i]..offsets[i+1];
        let inverse=if weight!=0.{
            let armature=self.value(object)?.list("modifiers")
                .filter(|m|m.ty()=="GreasePencilArmatureModifierData" && m.int("modifier.mode")&1!=0)
                .filter_map(|m|m.follow("object"))
                .find_map(|arm|{
                    let channel=arm.follow("pose")?.list("chanbase").find(|b|b.string("name")==name)?;
                    let rest=Mat4::from_cols_array(&channel.follow("bone")?.floats("arm_mat"));
                    Some((arm.old(),rest))
                });
            if let Some((arm,rest))=armature{
                let arm=self.handle(Key::id(arm))?;
                let eval=self.evaluated_bone_matrices(arm)?;
                let pose=eval.bones.iter().find(|b|b.name==name).ok_or_else(||ShimError::missing("Grease Pencil weight bone"))?;
                let post=Mat4::from_cols_array(&self.object_world_matrix(object)?).inverse()*eval.world;
                let matrix=post*rest*pose.matrix.inverse()*post.inverse();
                if !matrix.is_finite(){return Err(ShimError::value("singular Grease Pencil weight bone transform"));}
                Some(matrix)
            }else{None}
        }else{None};
        let d=self.value(drawing)?;
        let position=attribute(d,"position");
        let coords=inverse.map(|m|points.clone().map(|p|{
            let v=m.transform_point3(Vec3::from_array(float(position,p,[0.;3])));
            (p,v.to_array())
        }).collect::<Vec<_>>());
        let mut names=weights::names(d,false);
        let mut rows=weights::read(d,false,*offsets.last().unwrap(),names.len());
        let index=names.iter().position(|n|*n==name).unwrap_or_else(||{names.push(&name);names.len()-1});
        for p in points{rows[p]=vec![(index,weight)];}
        let names=names.iter().map(|s|s.to_string()).collect::<Vec<_>>();
        self.edit(|e|weights::store(e,drawing.key,false,&names.iter().map(String::as_str).collect::<Vec<_>>(),&rows))?;
        if let Some(coords)=coords{self.gp_patch_samples::<3,12>(drawing,"position",AttrType(7),false,[0.;3],&coords)?;}
        Ok(())
    }

    pub fn gp_apply_weight_stroke(
        &mut self,source:Vec<(Handle,i32,f32,Vec<(usize,Vec2,bool)>)>,dabs:&[(Vec2,f32,f32)],
        group:&str,target:f32,kind:i64,invert:bool,normalized:Option<&BTreeSet<String>>,locked_names:&[String],
        falloff:impl Fn(f32)->f32,
    )->Result<()> {
        let mut frames=BTreeMap::<i32,Vec<PaintPoint>>::new();
        let mut drawings=Vec::<PaintDrawing>::new();
        for (drawing,frame,falloff,positions) in source {
            if positions.is_empty(){continue;}
            self.writable(drawing)?;
            let v=self.value(drawing)?;
            let (count,_)=gp::counts(v).ok_or_else(||ShimError::value("invalid Grease Pencil drawing"))?;
            let mut names=weights::names(v,false).into_iter().map(str::to_owned).collect::<Vec<_>>();
            let rows=weights::read(v,false,count,names.len());
            let existing=names.iter().position(|n|n==group);
            let group=existing.unwrap_or_else(||{names.push(group.to_owned());names.len()-1});
            let locked=normalized.map_or_else(Vec::new,|bones|names.iter().map(|n|locked_names.contains(n)||!bones.contains(n)).collect());
            let i=drawings.len();
            frames.entry(frame).or_default().extend(positions.into_iter().map(|(point,xy,readonly)|PaintPoint{drawing:i,point,xy,readonly}));
            drawings.push(PaintDrawing{handle:drawing,names,weights:rows,group,created:existing.is_none(),locked,changed:BTreeSet::new(),falloff});
        }
        for points in frames.values_mut() {
            points.sort_unstable_by(|a,b|a.xy.x.total_cmp(&b.xy.x).then(a.drawing.cmp(&b.drawing)).then(a.point.cmp(&b.point)));
            let mut touched=BTreeSet::new();
            let mut affected=Vec::new();
            let mut changes=Vec::new();
            let mut previous=dabs.first().map_or(Vec2::ZERO,|&(p,_,_)|p);
            let mut direction=Vec2::ZERO;
            for &(mouse,radius,strength) in dabs {
                if radius<=0. || strength<=0.{continue;}
                let radius_wide=if kind==1{1.3*radius}else{radius};
                let begin=points.partition_point(|p|p.xy.x<mouse.x-radius_wide);
                let end=points.partition_point(|p|p.xy.x<=mouse.x+radius_wide);
                for (i,p) in points.iter().enumerate().take(end).skip(begin) {
                    let distance=p.xy.distance(mouse);
                    if distance>radius_wide{continue;}
                    if kind==1 || kind==3 {touched.insert(i);}
                    if distance>radius{continue;}
                    let amount=drawings[p.drawing].falloff*strength*falloff(distance/radius);
                    if amount!=0. {affected.push((i,amount));}
                }
                if kind==3 {
                    let delta=mouse-previous;
                    if delta.length_squared()>=9. {direction=delta.normalize();previous=mouse;}
                    if direction==Vec2::ZERO{affected.clear();continue;}
                }
                let weight=|i:usize|drawings[points[i].drawing].weight(points[i].point);
                let avg=if kind==2 && !affected.is_empty() {affected.iter().map(|&(i,_)|weight(i)).sum::<f32>()/affected.len() as f32}else{target};
                for (i,amount) in affected.drain(..) {
                    let p=&points[i];
                    if p.readonly{continue;}
                    let value=match kind {
                        1=>{
                            let nearest=nearest::<5>(points,&touched,i);
                            let n=nearest.partition_point(|a|a.0.is_finite());
                            let sum=nearest[..n].iter().map(|(d,_)|d.sqrt()).sum::<f32>();
                            if n<2 || sum==0.{continue;}
                            nearest[..n].iter().map(|&(d,j)|(1.-d.sqrt()/sum)*weight(j)).sum::<f32>()/(n-1) as f32
                        },
                        3=>{
                            let mut neighbors=nearest::<8>(points,&touched,i);
                            let mut max=0f32;let mut min=f32::INFINITY;
                            let mut scores=[0.;8];
                            for (j,(d,index)) in neighbors.iter_mut().enumerate() {
                                if !d.is_finite() || *d<1e-12{continue;}
                                *d=d.sqrt();
                                let dot=(p.xy-points[*index].xy).dot(direction)/ *d;
                                if dot>0.{scores[j]=dot;min=min.min(*d);max=max.max(*d);}
                            }
                            if !min.is_finite(){continue;}
                            let norm=if max==min{1.}else{0.95/(max-min)};
                            let best=scores.iter().zip(neighbors).filter_map(|(&s,(d,j))|(s>0.).then_some((s*(1.-(d-min)*norm),j)))
                                .max_by(|a,b|a.0.total_cmp(&b.0)).unwrap().1;
                            weight(best)
                        },
                        _=>avg,
                    };
                    let old=weight(i);
                    let target=if invert{1.-value}else{value};
                    let next=(old+(target-old)*amount).clamp(0.,1.);
                    if next!=old{changes.push((p.drawing,p.point,next));}
                }
                for (drawing,p,value) in changes.drain(..) {
                    let d=&mut drawings[drawing];
                    let row=&mut d.weights[p];
                    if let Some((_,w))=row.iter_mut().find(|(g,_)|*g==d.group){*w=value;}
                    else if value!=0.{row.push((d.group,value));}
                    if normalized.is_some(){normalize(row,&d.locked,Some(d.group));}
                    d.changed.insert(p);
                }
            }
        }
        for d in drawings {
            if d.changed.is_empty(){continue;}
            self.edit(|e|if d.created{
                weights::store(e,d.handle.key,false,&d.names.iter().map(String::as_str).collect::<Vec<_>>(),&d.weights)
            }else{
                store_rows(e,d.handle.key,&d.names,&d.weights,&d.changed.into_iter().collect::<Vec<_>>())
            })?;
        }
        Ok(())
    }

    pub(in crate::dom) fn gp_bind_armature_weights(
        &mut self, object: Handle, armature: Handle, scene: Handle, automatic: bool,
    ) -> Result<()> {
        let data = self.ptr(object, "data")?.ok_or_else(|| ShimError::missing("Grease Pencil data"))?;
        self.writable(data)?;
        let arm = self.ptr(armature, "data")?.ok_or_else(|| ShimError::missing("armature data"))?;
        let world = Mat4::from_cols_array(&self.object_world_matrix(armature)?);
        let scale = world.transform_vector3(Vec3::splat(1. / 3.0_f32.sqrt())).length();
        let mut bones = Vec::new();
        for handle in self.bones(arm)? {
            let bone = self.value(handle)?;
            if bone.int("flag") & (1 << 12) != 0 { continue; }
            let head = world.transform_point3(Vec3::from_array(bone.floats("arm_head")));
            let tail = world.transform_point3(Vec3::from_array(bone.floats("arm_tail")));
            bones.push((
                bone.string("name").to_owned(), head, tail, head.distance(tail),
                [bone.float("rad_head") * scale, bone.float("rad_tail") * scale],
                bone.float("dist") * scale,
            ));
        }
        if bones.is_empty() { return Ok(()); }
        let mut groups: HashSet<_> = self.collection_items(object, "vertex_groups")?.into_iter()
            .map(|g| self.value(g).map(|v|v.string("name").to_owned())).collect::<Result<_>>()?;
        for (name, ..) in &bones {
            if groups.insert(name.clone()) { self.vertex_group_new(object, name)?; }
        }
        let mut positions = Vec::new();
        for (layer, drawing) in self.gp_edit_drawings(data, scene, "EDIT")? {
            let view = Drawing::new(self, layer, drawing)?;
            let n = view.count(POINT);
            if n == 0 { continue; }
            let layer_world = self.gp_layer_world(object, layer)?;
            let position = view.attr("position");
            positions.clear();
            positions.extend((0..n).map(|i| layer_world.transform_point3(Vec3::from_array(float(position,i,[0.;3])))));
            let mut names: Vec<_> = weights::names(view.value, false).into_iter().map(str::to_owned).collect();
            let previous_groups = names.len();
            let mut rows = weights::read(view.value, false, n, previous_groups);
            let mut changed = vec![false; n];
            for (name, head, tail, length, radii, falloff) in &bones {
                let index = names.iter().position(|n| n == name).unwrap_or_else(|| {
                    names.push(name.clone());
                    names.len() - 1
                });
                let axis = (*tail - *head).normalize_or_zero();
                let radius_sq = length.powi(2) * 0.1;
                let decay = radius_sq - radius_sq * 0.8;
                for (i, &p) in positions.iter().enumerate() {
                    let height = (p - *head).dot(axis);
                    let dist = if height < 0. { p.distance_squared(*head) }
                        else if height > *length { p.distance_squared(*tail) }
                        else { ((p - *head).length_squared() - height * height).max(0.) };
                    let weight = if automatic {
                        if dist >= radius_sq { 0. }
                        else if dist < decay { 1. }
                        else { 0.9 * (1. - (dist - decay) / (radius_sq - decay)) }
                    } else {
                        let t = if *length > 0. { (height / *length).clamp(0., 1.) } else { 0. };
                        let radius = radii[0] + t * (radii[1] - radii[0]);
                        if dist < radius * radius { 1. }
                        else if *falloff == 0. || dist >= (radius + falloff).powi(2) { 0. }
                        else { 1. - ((dist.sqrt() - radius) / *falloff).powi(2) }
                    };
                    if weight != 0. {
                        if let Some((_, w)) = rows[i].iter_mut().find(|(g,_)| *g == index) {
                            changed[i] |= *w != weight;
                            *w = weight;
                        } else {
                            rows[i].push((index, weight));
                            changed[i] = true;
                        }
                    }
                }
            }
            let changes: Vec<_> = changed.into_iter().enumerate().filter_map(|(i,c)|c.then_some(i)).collect();
            if names.len() == previous_groups && changes.is_empty() { continue; }
            let has_deform = deform_layer(view.value).is_some();
            self.edit(|e| {
                if has_deform {
                    let mut last = e.value(drawing.key)?.ptr("geometry.vertex_group_names.last");
                    for name in &names[previous_groups..] {
                        let group = e.add(drawing.owner(), "bDeformGroup", 1)?;
                        e.string(group, "name", name)?;
                        e.ptr(group, "prev", last)?;
                        if last == 0 { e.ptr(drawing.key, "geometry.vertex_group_names.first", group.old)?; }
                        else { e.ptr(Key::data(drawing.owner(),last), "next", group.old)?; }
                        last = group.old;
                    }
                    e.ptr(drawing.key,"geometry.vertex_group_names.last",last)?;
                }
                store_rows(e, drawing.key, &names, &rows, &changes)
            })?;
        }
        Ok(())
    }
    pub fn gp_clear_vertex_weights(
        &mut self, data: Handle, scene: Handle, groups: &[String], selected_only: bool,
    ) -> Result<()> {
        self.writable(data)?;
        for (layer,drawing) in self.gp_edit_drawings(data,scene,"EDIT")? {
            let view=Drawing::new(self,layer,drawing)?;
            let names=weights::names(view.value,false);
            let remove:Vec<_>=names.iter().map(|&name|groups.iter().any(|g|g==name)).collect();
            if !remove.iter().any(|&r|r){continue;}
            let mut rows=weights::read(view.value,false,view.count(POINT),names.len());
            let mut changes=Vec::new();
            for (curve,points) in view.curves() {
                for i in points {
                    if selected_only&&!gp_point_selection(view.selection,curve,i){continue;}
                    let row=&mut rows[i];
                    let before=row.len();
                    let mut j=0;
                    while j<row.len() {
                        if remove[row[j].0]{row.swap_remove(j);}else{j+=1;}
                    }
                    if row.len()!=before{changes.push(i);}
                }
            }
            if !changes.is_empty(){
                let names:Vec<_>=names.into_iter().map(str::to_owned).collect();
                self.edit(|e|store_rows(e,drawing.key,&names,&rows,&changes))?;
            }
        }
        Ok(())
    }

    pub fn gp_sample_weight(&mut self, object: Handle, data: Handle, scene: Handle, brush: Handle,
                            mouse: glam::Vec2, project: impl Fn(Vec3) -> Option<glam::Vec2>) -> Result<bool> {
        let g=self.value(data)?;
        let idx=(g.int("vertex_group_active_index")-1) as usize;
        let Some(group)=g.list("vertex_group_names").nth(idx).map(|g|g.string("name")) else { return Ok(false); };
        let frame=self.value(scene)?.int("r.cfra") as i32;
        let styles=self.gp_edit_styles(object)?;
        let deformation=self.gp_deformed_positions(object,data,scene)?;
        let dpi=self.document().ids("USER").next().map_or(1.,|u|u.float("pixelsize").max(1.));
        let mut best=None;
        let mut best_dist=f32::INFINITY;
        let max_dist=(75.*dpi).powi(2);
        for layer in self.gp_nodes(data,None,gp::LAYER)? {
            let mut l=Some(self.value(layer)?);
            let mut hidden=false;
            while let Some(node)=l {
                if node.int("base.flag")&1!=0 { hidden=true; break; }
                l=node.follow("base.parent");
            }
            if hidden { continue; }
            let Some(key)=self.gp_frame_at(layer,frame)? else { continue; };
            let Some(drawing)=self.gp_frame_drawing(layer,key)? else { continue; };
            let d=Drawing::new(self,layer,drawing)?;
            let Some(index)=weights::names(d.value,false).iter().position(|&n|n==group) else { continue; };
            let world=self.gp_layer_world(object,layer)?;
            let pos=d.attr("position");
            let deformed=deformation.get(&drawing.old());
            let mut closest=None;
            let mut closest_dist=best_dist;
            for (c,points) in d.curves() {
                if styles.get(d.material(c) as usize).is_some_and(|&flag|flag&HIDE!=0) { continue; }
                for p in points {
                    let v=world.transform_point3(deformed.map_or_else(||Vec3::from_array(float(pos,p,[0.;3])),|co|co[p]));
                    let Some(q)=project(v) else { continue; };
                    let distance=q.distance_squared(mouse);
                    if distance<=max_dist && distance<=closest_dist {closest_dist=distance;closest=Some((drawing,p,index));}
                }
            }
            if closest_dist<best_dist {best_dist=closest_dist;best=closest;}
        }
        let Some((drawing,point,index))=best else { return Ok(false); };
        let v=self.value(drawing)?;
        let weight=deform_layer(v).and_then(|d|d.array("data").nth(point)).and_then(|p| {
            p.array("dw").take(p.int("totweight").max(0) as usize).find(|w| w.int("def_nr")==index as i64)
        }).map_or(0.,|w|w.float("weight").clamp(0.,1.));
        if self.value(brush)?.int("unified_paint_flags")&4!=0 {
            let settings=self.value(scene)?.follow("toolsettings").ok_or_else(|| ShimError::missing("scene tool settings"))?;
            let paint=settings.follow("gp_weightpaint").ok_or_else(|| ShimError::missing("Grease Pencil weight paint"))?;
            let key=Key::data(scene.old(),paint.old());
            self.writable(scene)?;
            self.edit(|e| e.floats(key,"paint.unified_paint_settings.weight",&[weight]))?;
        } else {
            self.writable(brush)?;
            self.edit(|e| e.floats(brush.key,"weight",&[weight]))?;
        }
        Ok(true)
    }

    pub fn gp_edit_weights(&mut self, data: Handle, scene: Handle, action: &str, factor: f32, repeat: usize, lock_active: bool) -> Result<bool> {
        let g = self.value(data)?;
        let active_index = (g.int("vertex_group_active_index") - 1) as usize;
        let groups: Vec<_> = g.list("vertex_group_names").map(|g| (g.string("name").to_owned(),g.int("flag") & 1 != 0)).collect();
        let active = groups.get(active_index);
        if action != "all" && active.is_none_or(|(_,locked)| *locked) { return Ok(false); }
        let drawings = self.gp_edit_drawings(data,scene,"EDIT")?;
        let current = self.value(scene)?.int("r.cfra") as i32;
        let mut per_frame = BTreeMap::new();
        if action == "normalize" {
            let name = &active.unwrap().0;
            for &(layer,d) in &drawings {
                let v = self.value(d)?;
                let key = self.gp_frame_at(layer,current)?.filter(|&f| self.gp_frame_drawing(layer,f).ok().flatten()==Some(d))
                    .map(|_| current).or_else(|| self.gp_frames(layer).ok()?.into_iter().find(|&f| self.gp_frame_drawing(layer,f).ok().flatten()==Some(d)));
                let Some(key) = key else { continue; };
                let names = weights::names(v,false);
                let Some(group) = names.iter().position(|n| *n == name) else { continue; };
                let size = gp::counts(v).map_or(0,|(n,_)| n);
                let max = deform_layer(v).into_iter().flat_map(|a| a.array("data").take(size)).flat_map(|row| row.array("dw").take(row.int("totweight").max(0) as usize))
                    .filter(|w| w.int("def_nr") == group as i64).map(|w| w.float("weight")).fold(0., f32::max);
                let entry = per_frame.entry(key).or_insert_with(|| (0_f32,Vec::new()));
                entry.0 = entry.0.max(max);
                entry.1.push(d);
            }
        }
        let mut maxima = std::collections::HashMap::new();
        for (m,ds) in per_frame.into_values() {
            for d in ds { maxima.insert(d,m); }
        }
        for (layer,d) in drawings {
            let max = maxima.get(&d).copied().unwrap_or(0.);
            if action == "normalize" && (max == 0. || max == 1.) { continue; }
            let view = Drawing::new(self,layer,d)?;
            let v = view.value;
            let names = weights::names(v,false);
            let selected = active.and_then(|(name,_)| names.iter().position(|n| *n == name));
            if action != "all" && selected.is_none() || names.is_empty() { continue; }
            let states: Vec<_> = names.iter().map(|&n| groups.iter().find(|(name,_)| name == n).is_some_and(|(_,locked)| *locked)).collect();
            let mut rows = weights::read(v,false,view.count(POINT),names.len());
            let mut changes = Vec::new();
            if action == "all" {
                for (i,row) in rows.iter_mut().enumerate().filter(|(_,row)| row.len() > 1) {
                    normalize(row,&states,selected.filter(|_| lock_active));
                    changes.push(i);
                }
            } else {
                let group = selected.unwrap();
                let get = |row: &Vec<(usize,f32)>| row.iter().find(|(i,_)| *i == group).map_or(0.,|(_,w)| *w);
                let values = if action == "smooth" {
                    let src: Vec<_> = rows.iter().map(get).collect();
                    let mut dst = src.clone();
                    let cyclic = view.attr("cyclic");
                    for (c,p) in view.curves() { smooth(&src[p.clone()],&mut dst[p],repeat,factor,int(cyclic,c,0)!=0); }
                    dst
                } else { Vec::new() };
                for (i,row) in rows.iter_mut().enumerate() {
                    let before = get(row);
                    let to = match action { "invert" => 1.-before, "smooth" => values[i], _ => before/max };
                    if before == to { continue; }
                    if let Some((_,old)) = row.iter_mut().find(|(i,_)| *i == group) { *old = to; }
                    else { row.push((group,to)); }
                    changes.push(i);
                }
            }
            if !changes.is_empty() {
                let names: Vec<_> = names.into_iter().map(str::to_owned).collect();
                self.edit(|e| store_rows(e,d.key,&names,&rows,&changes))?;
            }
        }
        Ok(true)
    }
}
