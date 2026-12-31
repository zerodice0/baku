use super::data_blocks::{operator_bool,operator_int,operator_string};
use super::*;
use super::viewport::Viewport;
use glam::{Mat4, Vec2, Vec3};

pub(super) const OPS:&[Op]=&[
    Op{id:"paint.face_select_all",keys:&["action"],poll:poll::<0>,run:selection::<true,0>},
    Op{id:"paint.face_select_hide",keys:&["unselected"],poll:poll::<0>,run:selection::<true,1>},
    Op{id:"paint.vert_select_all",keys:&["action"],poll:poll::<1>,run:selection::<false,0>},
    Op{id:"paint.vert_select_hide",keys:&["unselected"],poll:poll::<1>,run:selection::<false,1>},
    Op{id:"paint.vert_select_ungrouped",keys:&["extend"],poll:poll::<1>,run:selection::<false,2>},
    Op{id:"paint.vertex_color_invert",keys:&[],poll:poll::<2>,run:color::<false>},
    Op{id:"paint.vertex_color_set",keys:&["use_alpha"],poll:poll::<2>,run:color::<true>},
    Op{id:"paint.weight_set",keys:&[],poll:poll::<3>,run:weight},
    Op{id:"paint.weight_gradient",keys:&["type","xstart","xend","ystart","yend","flip","cursor"],poll:poll::<4>,run:gradient},
    Op{id:"paint.weight_paint",keys:&["stroke","mode","brush_toggle","pen_flip","override_location"],poll:poll::<4>,run:stroke},
    Op{id:"paint.weight_sample",keys:&[],poll:poll::<3>,run:sample::<false>},
    Op{id:"paint.weight_sample_group",keys:&[],poll:poll::<5>,run:sample::<true>},
];

/// Whether a mesh object's data has faces; files store the count as `totpoly`.
pub(super) fn has_faces(object:ba_blend::Value<'_>)->bool{
    object.follow("data").is_some_and(|m|m.int("faces_num").max(m.int("totpoly"))!=0)
}
fn object(e:&NativeEngine,t:&Targets)->Rna<Handle>{
    t.active(e).filter(|&h|e.value(h).is_ok_and(|v|v.int("type")==1)).ok_or_else(||ShimError::missing("no active mesh"))
}
fn poll<const N:u8>(e:&NativeEngine,t:&Targets,_:&str)->bool{
    object(e,t).and_then(|h|e.value(h)).is_ok_and(|v|{
        let mode=v.int("mode");
        let edit=v.follow("data").map_or(0,|v|v.int("editflag"));
        match N{
            0=>mode&28!=0&&edit&8!=0,
            1=>mode&12!=0&&edit&32!=0,
            2=>mode&4!=0,
            3=>mode==8&&has_faces(v),
            4=>mode&8!=0&&t.area_space(e).is_some_and(|(kind,_)|kind==1),
            _=>mode==8&&has_faces(v)&&super::viewport::region_data(e,t).is_some(),
        }
    })
}
fn selection<const FACE:bool,const N:u8>(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let (action,extend)=match N{
        0=>{
            let action=operator_string(k,"action","TOGGLE")?;
            if !matches!(action,"TOGGLE"|"SELECT"|"DESELECT"|"INVERT"){return Err(ShimError::value(format!("invalid 'action'={action:?}")));}
            (action,false)
        }
        1=>(if operator_bool(k,"unselected",false)?{"HIDE_UNSELECTED"}else{"HIDE_SELECTED"},false),
        _=>("UNGROUPED",operator_bool(k,"extend",false)?),
    };
    e.mesh_paint_selection(object(e,t)?,FACE,action,extend)?;
    Ok("FINISHED")
}
fn color<const SET:bool>(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let mut rgb=None;
    if SET {
        let scene=e.value(t.scene(e)?)?;
        let paint=scene.follow("toolsettings").and_then(|t|t.follow("vpaint")).and_then(|x|x.field("paint"));
        rgb=Some(paint.map_or([1.;3],|v|v.floats("unified_paint_settings.color")));
    }
    let alpha=operator_bool(k,"use_alpha",true)?;
    let ob=object(e,t)?;
    if SET { e.mesh_ensure_active_color(ob)?; }
    Ok(if e.mesh_paint_color(ob,rgb,alpha)?{"FINISHED"}else{"CANCELLED"})
}
fn weight(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let scene=e.value(t.scene(e)?)?;
    let paint=scene.follow("toolsettings").and_then(|t|t.follow("wpaint")).and_then(|x|x.field("paint"));
    let weight=paint.map_or(1.,|v|{
        if v.int("unified_paint_settings.flag")&8!=0{v.float("unified_paint_settings.weight")}else{v.follow("brush").map_or(1.,|b|b.float("weight"))}
    });
    Ok(if e.mesh_paint_weight(object(e,t)?,weight)?{"FINISHED"}else{"CANCELLED"})
}

struct WeightBrush {
    value: f32,
    alpha: f32,
    blend: i64,
    preset: i64,
    tool: i64,
    curve: Vec<f32>,
    restricted: bool,
    accum: bool,
    tube: bool,
}

fn weight_brush(e:&NativeEngine,t:&Targets)->Rna<WeightBrush>{
    let scene=e.value(t.scene(e)?)?;
    let wp=scene.follow("toolsettings").and_then(|s|s.follow("wpaint"));
    let paint=wp.and_then(|p|p.field("paint"));
    let brush=paint.and_then(|p|p.follow("brush"));
    let unified=brush.is_some_and(|b|b.int("unified_paint_flags")&4!=0);
    let preset=brush.map_or(1,|b|b.int("curve_distance_falloff_preset"));
    let curve=if preset==0 {
        let points=brush.and_then(|b|b.follow("curve_distance_falloff"))
            .and_then(|v|v.field("cm")).and_then(|v|v.at(0))
            .map(|curve| curve.array("curve").take(curve.int("totpoint").max(0) as usize)
                .map(|p|(Vec2::new(p.float("x"),p.float("y")),p.int("flag"))).collect::<Vec<_>>())
            .unwrap_or_default();
        let curve=brush_curve_handles(&points);
        if curve.is_empty(){Vec::new()}
        else{(0..=256).map(|i|eval_brush_curve(&curve,i as f32/256.)).collect()}
    } else { Vec::new() };
    let flags=brush.map_or(0,|b|b.int("flag"));
    let ups=paint.and_then(|p|p.field("unified_paint_settings"));
    let unified_flags=brush.map_or(0,|b|b.int("unified_paint_flags"));
    Ok(WeightBrush{
        value:if unified {ups.map_or(1.,|p|p.float("weight"))} else {brush.map_or(1.,|b|b.float("weight"))},
        alpha:if unified_flags&2!=0 {ups.map_or(1.,|p|p.float("alpha"))} else {brush.map_or(0.05,|b|b.float("alpha"))},
        preset,
        tool:brush.map_or(0,|b|b.int("weight_brush_type")),
        blend:brush.map_or(0,|b|b.int("blend")),
        restricted:wp.is_some_and(|p|p.int("flag")&128!=0),
        accum:flags&(1<<13)!=0,
        tube:brush.is_some_and(|b|b.int("falloff_shape")==1),curve,
    })
}

fn brush_curve_handles(points:&[(Vec2,i64)])->Vec<[Vec2;3]>{
    if points.len()<2 { return Vec::new(); }
    let mut curve=Vec::with_capacity(points.len());
    for (i,&(p,flag)) in points.iter().enumerate() {
        let next=points.get(i+1).map(|a|a.0);
        let prev=i.checked_sub(1).map(|j|points[j].0);
        let a=prev.map_or_else(||next.unwrap()-p,|q|p-q);
        let b=next.map_or(a,|q|q-p);
        if flag&2!=0 {
            curve.push([p-a/3.,p,p+b/3.]);
        } else {
            let tangent=(a.normalize_or_zero()+b.normalize_or_zero()).normalize_or_zero()/2.5614;
            let mut left=p-tangent*a.length();
            let mut right=p+tangent*b.length();
            if flag&4!=0 && let (Some(prev),Some(next))=(prev,next) {
                if (prev.y-p.y)*(next.y-p.y)>=0. {
                    left.y=p.y;
                    right.y=p.y;
                } else {
                    left.y=left.y.clamp(prev.y.min(p.y),prev.y.max(p.y));
                    right.y=right.y.clamp(next.y.min(p.y),next.y.max(p.y));
                }
            }
            curve.push([left,p,right]);
        }
    }
    if curve.len()>2 {
        for (i,side,adjacent) in [(0,2,1),(curve.len()-1,0,curve.len()-2)] {
            if points[i].1&6!=0 {continue;}
            let p=curve[i][1];
            let mut q=curve[adjacent][2-side];
            q.x=if side==2 {q.x.max(p.x)}else{q.x.min(p.x)};
            if let Some(direction)=(q-p).try_normalize() {
                let d=direction*p.distance(curve[i][side]);
                curve[i][side]=p+d;
                curve[i][2-side]=p-d;
            }
        }
    }
    curve
}

fn eval_brush_curve(curve:&[[Vec2;3]],distance:f32)->f32{
    let i=curve.partition_point(|p|p[1].x<distance);
    if i==0 {return curve[0][1].y.clamp(0.,1.);}
    if i==curve.len() {return curve[i-1][1].y.clamp(0.,1.);}
    let [_,a,mut h0]=curve[i-1];
    let [mut h1,b,_]=curve[i];
    let width=b.x-a.x;
    let extent=(h0.x-a.x).abs()+(b.x-h1.x).abs();
    if width>0. && extent>width {
        h0=a+(h0-a)*(width/extent);
        h1=b+(h1-b)*(width/extent);
    }
    let at=|t:f32| {
        let s=1.-t;
        a*(s*s*s)+h0*(3.*s*s*t)+h1*(3.*s*t*t)+b*(t*t*t)
    };
    let (mut lo,mut hi)=(0.,1.);
    for _ in 0..18 {
        let mid=(lo+hi)*0.5;
        if at(mid).x<distance {lo=mid;}else{hi=mid;}
    }
    at((lo+hi)*0.5).y.clamp(0.,1.)
}

fn falloff(brush:&WeightBrush,distance:f32)->f32{
    if distance>=1. {return 0.}
    let x=1.-distance.max(0.);
    match brush.preset {
        0 if !brush.curve.is_empty()=>{
            let at=distance.max(0.)*256.;
            let i=at as usize;
            let a=brush.curve[i];
            a+(brush.curve[(i+1).min(256)]-a)*(at-i as f32)
        }
        2=>(x*(2.-x)).sqrt(),3=>x.sqrt(),4=>x*x,5=>x,6=>x.powi(4),
        7=>x*(2.-x),8=>1.,9=>x.powi(3)*(x*(6.*x-15.)+10.),
        _=>x*x*(3.-2.*x),
    }
}

fn blend(mode:i64,w:f32,p:f32,a:f32)->f32{
    let scale=|v|v*a+w*(1.-a);
    match mode{
        1=>w+p*a,2=>w-p*a,3=>((1.-a)+a*p)*w,
        4 if w>=p=>w,5 if w<=p=>w,
        8=>scale(if w>0.5 {1.-2.*(1.-w)*(1.-p)}else{2.*w*p}),
        9=>scale(if p>0.5 {1.-2.*(1.-w)*(1.-p)}else{2.*w*p}),
        12=>scale(if p==1. {1.}else{(w*(225./255.)/(1.-p)).min(1.)}),
        13=>scale(1.-(1.-w)*(1.-p)),
        14=>scale(if w<0.5 {(p+0.5)*w}else{1.-(1.5-p)*(1.-w)}),
        18=>scale((w-p).abs()),19=>scale(0.5-2.*(w-0.5)*(p-0.5)),
        _=>p*a.min(1.)+w*(1.-a.min(1.)),
    }.clamp(0.,1.)
}

fn active_group(e:&mut NativeEngine,ob:Handle)->Rna<(u32,String)>{
    if e.vertex_group_active_index(ob)?<0 { e.vertex_group_new(ob,"Group")?; }
    let index=e.vertex_group_active_index(ob)? as u32;
    let group=e.collection_items(ob,"vertex_groups")?[index as usize];
    let g=e.value(group)?;
    if g.int("flag")&1!=0 {return Err(ShimError::value("Active group is locked, aborting"));}
    Ok((index,g.string("name").to_owned()))
}

fn weight_at(weights:&ba_blend::mesh::DeformWeights,i:usize,group:u32)->Option<f32>{
    weights.get(i)?.iter().find_map(|&(idx,w)|(idx==group).then_some(w))
}

#[derive(Clone,Copy,PartialEq)]
enum WeightUse { Gradient, Stroke, Sample }

struct WeightGroups {
    active: u32,
    selected: Vec<bool>,
    deform: Vec<bool>,
    locked: Vec<bool>,
    selected_count: usize,
    normalize: bool,
    relative: bool,
}

impl WeightGroups {
    fn read(e:&NativeEngine,t:&Targets,object:Handle,active:u32,usage:WeightUse)->Rna<Self>{
        let allow_multi=usage!=WeightUse::Gradient;
        let tool=e.value(t.scene(e)?)?.follow("toolsettings");
        let normalize=tool.is_some_and(|t|t.int("auto_normalize")&1!=0);
        let relative=allow_multi&&tool.is_some_and(|t|t.int("wpaint_lock_relative")&1!=0);
        let multi=allow_multi&&tool.is_some_and(|t|t.int("multipaint")&1!=0);
        let deform=if normalize||relative {
            super::object_weights::group_subset(e,object,"BONE_DEFORM")?
        } else {Vec::new()};
        let mut selected=if multi {
            super::object_weights::group_subset(e,object,"BONE_SELECT")?
        } else {Vec::new()};
        let mut selected_count=selected.iter().filter(|&&s|s).count();
        if selected_count>1 && e.value(object)?.follow("data")
            .is_some_and(|mesh|mesh.int("symmetry")&1!=0&&mesh.int("editflag")&1!=0)
        {
            let mirror=e.mirrored_vertex_groups(object)?;
            for (i,g) in mirror.into_iter().enumerate() {
                if selected[i]||selected[g as usize] {
                    selected[i]=true;
                    selected[g as usize]=true;
                }
            }
            selected_count=selected.iter().filter(|&&s|s).count();
        }
        let locked=if normalize||relative||selected_count>1 {
            e.collection_items(object,"vertex_groups")?.into_iter()
                .map(|g| Ok(e.value(g)?.int("flag")&1!=0)).collect::<Rna<Vec<_>>>()?
        } else {Vec::new()};
        let selected_locked=selected_count>1&&selected.iter().zip(&locked).any(|(&s,&l)|s&&l);
        if usage==WeightUse::Stroke&&selected_locked {
            return Err(ShimError::value("Multipaint group is locked, aborting"));
        }
        let relative=relative&&deform.get(active as usize)==Some(&true)&&!locked[active as usize]
            &&!selected_locked&&(selected_count<=1||selected.iter().enumerate().all(|(i,&s)|!s||deform[i]));
        let normalize=normalize&&(deform.get(active as usize)==Some(&true)||selected_count>1);
        Ok(Self{active,selected,deform,locked,selected_count,normalize,relative})
    }

    fn includes(&self, g:u32)->bool {
        if self.selected_count>1 {self.selected.get(g as usize)==Some(&true)}
        else {g==self.active}
    }

    fn amounts(&self, row:&[(u32,f32)])->(Option<f32>,f32,f32) {
        let (mut paint,mut free,mut fixed)=(None,0.,0.);
        for &(group,weight) in row {
            if self.includes(group){ *paint.get_or_insert(0.)+=weight; }
            if (self.normalize||self.relative) && self.deform.get(group as usize)==Some(&true) {
                if self.locked[group as usize] {fixed+=weight;}else if self.relative {free+=weight;}
            }
        }
        if !self.normalize&&!self.relative&&self.selected_count>1 {
            paint=paint.map(|x|x/self.selected_count as f32);
        }
        (paint,free,fixed.min(1.))
    }

    fn display(&self, (paint,free,fixed):(Option<f32>,f32,f32))->Option<f32> {
        paint.map(|w| if !self.relative{w}
            else if free>0.{w/free}
            else if fixed<=0.{w}
            else if fixed>=1.-1e-6{if w>0.{1.}else{0.}}
            else{w/(1.-fixed)})
    }

    fn normalize_row(&self,row:&mut [(u32,f32)],painted:impl Fn(u32)->bool){
        for protect in [true,false] {
            let lock=|g:u32|self.locked[g as usize]||protect&&painted(g);
            let (mut fixed,mut free,mut count)=(0.,0.,0);
            for &(group,weight) in row.iter() {
                if self.deform.get(group as usize)!=Some(&true){continue;}
                if lock(group){fixed+=weight;}else{free+=weight;count+=1;}
            }
            if fixed+free==1. { return; }
            if count==0 {if protect{continue;}return;}
            let remaining=if fixed>=1.-1e-6 {0.}else{1.-fixed};
            for (group,weight) in row.iter_mut() {
                if self.deform.get(*group as usize)==Some(&true)&&!lock(*group) {
                    *weight=if free!=0.{(*weight*(remaining/free)).clamp(0.,1.)}
                        else{remaining/count as f32};
                }
            }
            if !protect||fixed<=1. {return;}
        }
    }

    fn apply(&self,row:&mut Vec<(u32,f32)>,mut other:Option<(&mut Vec<(u32,f32)>,u32)>,
             on_center:Option<u32>,value:f32,restricted:bool)->bool {
        let on_center=on_center.filter(|&g|g!=self.active&&self.selected_count<=1);
        let on_center=on_center.filter(|&g|!restricted||row.iter().any(|&(k,_)|k==g));
        let (old,free,fixed)=self.amounts(row);
        let old_weight=old.unwrap_or(0.);
        let unrelative=|value:f32,old_weight:f32| {
            if self.normalize||free<=0. {value*(1.-fixed)}
            else if old_weight>=free {old_weight}
            else if value<1.{(value*(free-old_weight)/(1.-value)).min(1.)}
            else{1.}
        };
        let value=if !self.relative {value}
            else if let Some(g)=on_center {
                let mirrored=row.iter().find(|&&(k,_)|k==g).map_or(0.,|&(_,w)|w);
                0.5*unrelative(value*2.,old_weight+mirrored)
            } else { unrelative(value,old_weight) }.clamp(0.,1.);
        if self.selected_count>1 {
            if value<=0.||old_weight<=0. {return false;}
            let limit=|weights:&[(u32,f32)],scale:f32| weights.iter()
                .filter(|(g,w)|self.includes(*g)&&*w>0.)
                .fold(scale, |f, &(_,w)|f.min(1./w));
            let mut factor=limit(row,value/old_weight);
            let mirror_factor=other.as_ref().and_then(|(other,_)| {
                let old_other=self.amounts(other).0.unwrap_or(0.);
                if old_other<=0.{return None;}
                let desired=old_weight*factor/old_other;
                if desired<=0.{return None;}
                let scale=limit(other,desired);
                factor*=scale/desired;
                Some(scale)
            });
            let can_scale=|weights:&[(u32,f32)],factor:f32| weights.iter()
                .all(|&(g,w)|!self.includes(g)||w<=0.||w*factor>0.);
            if !can_scale(row,factor)
                || mirror_factor.is_some_and(|f|other.as_ref().is_some_and(|(weights,_)|!can_scale(weights,f))) {
                return false;
            }
            if factor==1.&&mirror_factor.is_none_or(|f|f==1.){return false;}
            let scale=|weights:&mut [(u32,f32)],factor:f32| {
                for (g,w) in weights.iter_mut(){if self.includes(*g){*w=(*w*factor).min(1.);}}
                if self.normalize {self.normalize_row(weights,|g|self.includes(g));}
            };
            scale(row,factor);
            if let Some(f)=mirror_factor{scale(other.unwrap().0,f);}
        } else {
            let mut changed=set_weight(row,self.active,value,true);
            if let Some(g)=on_center {changed|=set_weight(row,g,value,true);}
            if let Some((other,g))=other.as_mut(){
                let mirrored=set_weight(other,*g,value,!restricted);
                if self.normalize&&mirrored {self.normalize_row(other,|i|i==*g);}
                changed|=mirrored;
            }
            if !changed{return false;}
            if self.normalize {self.normalize_row(row,|g|g==self.active||Some(g)==on_center);}
        }
        true
    }
}

fn set_weight(row:&mut Vec<(u32,f32)>,group:u32,value:f32,create:bool)->bool{
    if let Some((_,weight))=row.iter_mut().find(|(g,_)|*g==group){
        let changed=*weight!=value;
        *weight=value;
        changed
    }else if create{
        row.push((group,value));
        true
    }else{false}
}

fn screen(view:&Viewport,point:Vec3)->Option<Vec2>{
    let projected=view.project_depth(point)?;
    let p=projected.truncate();
    (projected.z>=-1.&&p.cmpge(Vec2::ZERO).all()&&p.cmplt(view.size).all()).then_some(p)
}

pub(super) fn paint_cage(
    e:&NativeEngine,ob:Handle,reports:&mut Vec<String>,
)->Rna<Option<ba_core::dom::eval::PolygonRead>>{
    let raw=e.value(ob)?;
    if raw.ptr("modifiers.first")==0&&raw.follow("data").is_none_or(|m|m.ptr("key")==0) {
        return Ok(None);
    }
    Ok(e.object_polygon_columns(ob,true,reports,None)?.filter(|eval| !eval.authored))
}

fn gradient(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,reports:&mut Vec<String>)->Rna<&'static str>{
    let kind=operator_string(k,"type","LINEAR")?;
    if !matches!(kind,"LINEAR"|"RADIAL"){return Err(ShimError::value("invalid Weight Gradient type"));}
    let coord=|name|operator_int(k,name,0).map(|i|i as f32);
    let start=Vec2::new(coord("xstart")?,coord("ystart")?);
    let end=Vec2::new(coord("xend")?,coord("yend")?);
    let _=operator_bool(k,"flip",false)?;
    let _=operator_int(k,"cursor",0)?;
    let ob=object(e,t)?;
    let view=Viewport::from_context(e,t)?;
    let (index,name)=active_group(e,ob)?;
    let delta=end-start;
    let len2=delta.length_squared();
    let world=Mat4::from_cols_array(&e.object_world_matrix(ob)?);
    let brush=weight_brush(e,t)?;
    let groups=WeightGroups::read(e,t,ob,index,WeightUse::Gradient)?;
    let mesh=e.mesh_read(ob)?;
    let cage=paint_cage(e,ob,reports)?;
    let positions=cage.as_ref().map_or(&mesh.positions,|c|&c.mesh.positions);
    let source=cage.as_ref().map(|c|c.paint_source(&mesh)).filter(|s|!s.points_are_aligned());
    let mut mapped=if source.is_some(){vec![false;mesh.positions.len()]}else{Vec::new()};
    let edit=e.value(ob)?.follow("data").map_or(0,|v|v.int("editflag"));
    let mask=e.mesh_edit_selection(ob)?;
    let mut indices=Vec::new();
    let mut values=Vec::new();
    for (point,co) in positions.iter().copied().enumerate(){
        let i=if let Some(source)=&source{let Some(i)=source.point(point)else{continue;};i}else{point};
        if mask.hidden[0][i]!=0 || edit&40!=0&&mask.flags[0][i]==0 {continue}
        let Some(p)=screen(&view,world.transform_point3(co.into()))else{continue};
        if let Some(seen)=mapped.get_mut(i) && std::mem::replace(seen,true){continue;}
        let orig=weight_at(&mesh.weights,i,index);
        if brush.restricted&&orig.is_none(){continue}
        let distance=if kind=="RADIAL"{
            if len2==0. {continue}
            (p-start).length()/len2.sqrt()
        }else if len2>0.{(p-start).dot(delta)/len2}else{0.};
        let alpha=falloff(&brush,distance.max(0.));
        if alpha==0.{continue}
        let w=blend(brush.blend,orig.unwrap_or(0.),brush.value,alpha*brush.alpha);
        if orig==Some(w){continue}
        indices.push(i as i32);
        values.push(w);
    }
    if groups.normalize&&!indices.is_empty() {
        let mut changed:Vec<_>=indices.into_iter().zip(values).filter_map(|(i,w)|{
            let i=i as usize;
            let mut row=mesh.weights.get(i).unwrap_or_default().to_vec();
            groups.apply(&mut row,None,None,w,brush.restricted).then_some((i,row))
        }).collect();
        changed.sort_unstable_by_key(|(i,_)|*i);
        e.patch_object_weight_rows(ob,changed.iter().map(|(i,row)|(*i,row.as_slice())))?;
    } else if !indices.is_empty(){
        e.vertex_group_assign(ob,&name,&indices,&values,0)?;
    }
    Ok("FINISHED")
}

fn ray_face(e:&NativeEngine,ob:Handle,view:&Viewport,inv:Mat4,pixel:Vec2)->Rna<Option<(usize,Vec3)>>{
    let (a,b)=view.ray(pixel).ok_or_else(||ShimError::value("invalid paint ray"))?;
    let a=inv.transform_point3(a);
    let move_by=inv.transform_point3(b)-a;
    let (hit,location,_,face)=e.object_ray_cast(ob,a.into(),move_by.into(),move_by.length())?;
    Ok(hit.then_some((face as usize,location.into())))
}

fn stroke(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,reports:&mut Vec<String>)->Rna<&'static str>{
    let mode=operator_string(k,"mode","NORMAL")?;
    if !matches!(mode,"NORMAL"|"INVERT"){return Err(ShimError::value("invalid Weight Paint mode"));}
    let toggle=operator_string(k,"brush_toggle","None")?;
    if !matches!(toggle,"None"|"SMOOTH"|"ERASE"|"MASK"){return Err(ShimError::value("invalid Weight Paint brush toggle"));}
    let flip=operator_bool(k,"pen_flip",false)?;
    let override_location=operator_bool(k,"override_location",false)? || !k.contains_key("stroke");
    // Executing without stroke samples paints nothing, so it needs no brush.
    if !t.invoked() && k.get("stroke").is_none_or(|s|s.as_array().is_some_and(Vec::is_empty)) {
        return Ok("FINISHED");
    }
    let brush = super::sculpt_paint::brush_assets::ensure_active(e, t)?
        .ok_or_else(|| ShimError::missing("Weight Paint brush"))?;
    let scene=e.value(t.scene(e)?)?;
    let paint=scene.follow("toolsettings").and_then(|s|s.follow("wpaint")).and_then(|wp|wp.field("paint"))
        .ok_or_else(||ShimError::missing("Weight Paint settings"))?;
    let b = e.value(brush)?;
    let pressure_brush=super::sculpt_paint::color_paint::Brush::new(paint,b);
    let samples=pressure_brush.dabs(b,k,t)?;
    if samples.is_empty(){return Ok(if t.invoked(){"CANCELLED"}else{"FINISHED"});}
    let ob=object(e,t)?;
    let view=Viewport::from_context(e,t)?;
    let (group,name)=active_group(e,ob)?;
    let data=e.value(ob)?.follow("data").ok_or_else(||ShimError::missing("mesh data"))?;
    let edit=data.int("editflag");
    let symmetry=data.int("symmetry") as usize & 7;
    let radial=data.field("radial_symmetry").and_then(|v|v.bytes().get(..3)?.try_into().ok()).unwrap_or([1;3]);
    let mirror_groups=edit&1!=0&&symmetry&1!=0;
    let passes:Vec<_>=if edit&1!=0 {ba_sculpt::symmetry_passes(0,[1;3]).collect()}
        else {ba_sculpt::symmetry_passes(symmetry,radial).collect()};
    let mirror_group=if mirror_groups {
        let flipped=ba_core::dom::apimesh::flip_side(&name);
        let handles=e.collection_items(ob,"vertex_groups")?;
        if let Some(index)=handles.iter().position(|&h|e.value(h).is_ok_and(|v|v.string("name")==flipped)){
            if e.value(handles[index])?.int("flag")&1!=0 {
                return Err(ShimError::value("Mirror group is locked, aborting"));
            }
            index as u32
        }else{
            e.vertex_group_new(ob,&flipped)?;
            e.set_vertex_group_active_index(ob,group as i32)?;
            handles.len() as u32
        }
    }else{group};
    let groups=WeightGroups::read(e,t,ob,group,WeightUse::Stroke)?;
    let brush=weight_brush(e,t)?;
    let factors=super::sculpt_paint::color_paint::weight_mask_factors(e,t,ob,samples[0].mouse_event.into())?;
    let mask_factor=|i:usize|factors.get(i).copied().unwrap_or(1.);
    let world=Mat4::from_cols_array(&e.object_world_matrix(ob)?);
    let inverse=world.inverse();
    let local_normal=(inverse*view.inverse_view).transform_vector3(Vec3::Z).normalize_or_zero();
    let mesh=e.object_weight_paint_geometry(ob)?;
    let cage=paint_cage(e,ob,reports)?;
    let vertices=cage.as_ref().map_or(&mesh.positions,|c|&c.mesh.positions);
    let sources=cage.as_ref().map(|c|c.paint_source(&mesh)).filter(|s|!s.points_are_aligned());
    let point_map=sources.as_ref();
    let point_index=e.paint_point_index(&mesh,cage.as_ref());
    let mirror=if !mirror_groups{Vec::new()}
        else if edit&16!=0{ba_core::dom::topology_mirror_vertices(&mesh)}
        else{ba_core::dom::spatial_mirror_vertices(&mesh.positions)};
    let mask=e.mesh_edit_selection(ob)?;
    let point_mask=if edit&40!=0{Some(e.mesh_stored_point_selection(ob)?)}else{None};
    // Weight Paint only overrides the brush for Smooth. Erase and Mask belong
    // to other paint modes and use the active brush here.
    let smooth=toggle=="SMOOTH"||brush.tool==1;
    let average=!smooth&&brush.tool==2;
    let smear=!smooth&&brush.tool==3;
    let blend_mode=if toggle=="SMOOTH"{0}else{brush.blend};
    let accumulate=brush.accum||smear;
    let displayed=|row:&[(u32,f32)]|groups.display(groups.amounts(row)).unwrap_or(0.).clamp(0.,1.);
    let mut original=std::collections::BTreeMap::<usize,Vec<(u32,f32)>>::new();
    let mut updated=std::collections::BTreeMap::<usize,Vec<(u32,f32)>>::new();
    let mut strongest=std::collections::BTreeMap::<usize,f32>::new();
    let mut rows_to_read=Vec::new();
    let mut hits=Vec::new();
    let mut candidates=Vec::new();
    let mut neighboring_faces=Vec::new();
    if smooth||smear{
        neighboring_faces.resize_with(mesh.positions.len(),Vec::new);
        for f in 0..mesh.face_count(){
            for &vertex in mesh.face_verts(f).into_iter().flatten(){
                neighboring_faces[vertex as usize].push(f);
            }
        }
    }
    let eligible=|i:usize,pos:Vec3|mask.hidden[0][i]==0
        &&point_mask.as_ref().is_none_or(|flags|flags[i]!=0)
        &&!view.clipped(world.transform_point3(pos));
    let mut previous=None;
    let mut pending=Vec::new();
    let mut mapped_hits=std::collections::BTreeMap::<usize,(f32,Vec3)>::new();
    for sample in samples {
        let center=if override_location{
            ray_face(e,ob,&view,inverse,sample.mouse_event.into())?.map(|(_,p)|p)
        }else{Some(Vec3::from(sample.center))};
        let Some(center)=center else{continue;};
        let motion=previous.replace(center).map(|from|center-from);
        let invert=mode=="INVERT"||flip||sample.pen_flip;
        let strength=brush.alpha*pressure_brush.pressure_alpha(sample.pressure);
        let center_world=world.transform_point3(center);
        let radius=if let Some(radius)=pressure_brush.radius{radius}else{
            let Some(p)=view.project_depth(center_world)else{continue;};
            center.distance(inverse.transform_point3(view.unproject(p.truncate()+Vec2::X*pressure_brush.size,p.z)))
        }*pressure_brush.pressure_size(sample.pressure);
        if radius<=0.||strength<=0.{continue;}
        for &(flip,rotation) in &passes {
        let center=rotation*(center*flip);
        let normal=rotation*(local_normal*flip);
        let planar=|v:Vec3|v-normal*v.dot(normal);
        let distance=|v:Vec3|if brush.tube{planar(v).length()}else{v.length()};
        let direction=if smear {
            let Some(motion)=motion else{continue;};
            let direction=planar(rotation*(motion*flip)).normalize_or_zero();
            if direction==Vec3::ZERO{continue;}
            direction
        }else{Vec3::ZERO};
        pending.clear();
        let hit=|i,point:[f32;3]|{
            let point=Vec3::from(point);
            if !eligible(i,point) {return None;}
            let alpha=falloff(&brush,distance(center-point)/radius)*strength*mask_factor(i);
            (alpha!=0.).then_some((i,point,alpha))
        };
        candidates.clear();
        point_index.candidates(center,radius,brush.tube.then_some(normal),&mut candidates);
        mapped_hits.clear();
        if let Some(source)=point_map{
            candidates.sort_unstable();
            for &i in &candidates{
                if let Some((id,p,a))=source.point(i).and_then(|id|hit(id,vertices[i])){
                    let entry=mapped_hits.entry(id).or_insert((a,p));
                    if a>entry.0{*entry=(a,p);}
                }
            }
        }
        hits.clear();
        if point_map.is_none(){
            candidates.sort_unstable();
            hits.extend(candidates.iter().copied().filter_map(|i|hit(i,vertices[i])));
        }else{
            hits.extend(mapped_hits.iter().map(|(&i,&(a,p))|(i,p,a)));
        }
        if hits.is_empty(){continue;}
        let neighbors=|i:usize|neighboring_faces[i].iter().filter_map(|&f|mesh.face_verts(f))
            .flatten().map(|&vertex|vertex as usize);
        rows_to_read.clear();
        let mut need=|i:usize|{if !original.contains_key(&i){rows_to_read.push(i as i32);}};
        for &(i,_,_) in &hits{
            need(i);
            if let Some(j)=mirror.get(i).copied().flatten(){need(j);}
            if smooth||smear{for j in neighbors(i){need(j);}}
        }
        if !rows_to_read.is_empty(){
            rows_to_read.sort_unstable();
            rows_to_read.dedup();
            let rows=e.object_paint_weight_rows(ob,&rows_to_read)?;
            original.extend(rows_to_read.iter().zip(rows).map(|(&i,row)|(i as usize,row)));
        }
        let current=|i|updated.get(&i).unwrap_or(&original[&i]);
        let average_weight=if average {
            hits.iter().map(|&(i,_,_)|displayed(current(i))).sum::<f32>()/hits.len() as f32
        }else{0.};
        for &(i,vertex,alpha) in &hits{
            let amounts=groups.amounts(current(i));
            if (brush.restricted || groups.normalize&&amounts.2>=1.-1e-6)&&amounts.0.is_none(){continue}
            let old=groups.display(amounts);
            let base=if accumulate{old.unwrap_or(0.)}else{
                let strongest=strongest.entry(i).or_default();
                if alpha<=*strongest{continue;}
                *strongest=alpha;
                displayed(&original[&i])
            };
            let paint=if smooth||smear {
                let neighbors=neighbors(i);
                if smear {
                    let mut best=0.;
                    let mut source=None;
                    for neighbor in neighbors.filter(|&j|j!=i) {
                        let position=if point_map.is_none(){vertices[neighbor]}else{
                            mapped_hits.get(&neighbor).map_or(mesh.positions[neighbor],|&(_,p)|p.to_array())
                        };
                        let to=planar(vertex-Vec3::from(position)).normalize_or_zero();
                        let score=to.dot(direction);
                        if score>best {best=score;source=Some(neighbor);}
                    }
                    let Some(source)=source else{continue;};
                    displayed(current(source))
                }else{
                    let (mut sum,mut count)=(0.,0);
                    for j in neighbors {
                        sum+=if accumulate{displayed(current(j))}else{displayed(&original[&j])};
                        count+=1;
                    }
                    if count==0{continue;}
                    sum/count as f32
                }
            }else if average{average_weight}else{brush.value};
            let (blend_mode,paint)=if invert {match blend_mode{
                0=>(0,1.-paint),1=>(2,paint),2=>(1,paint),4=>(5,paint),5=>(4,paint),
                _=>(blend_mode,paint),
            }}else{(blend_mode,paint)};
            let paint=if average||smooth||smear||groups.selected_count>1{paint}else{paint*mask_factor(i)};
            let value=blend(blend_mode,base,paint,alpha);
            let mut value=if value<1e-4{0.}else{value};
            if let Some(current)=old {
                if value>base{value=value.max(current);}
                else if value<base{value=value.min(current);}
            }
            pending.push((i,value));
        }
        for &(i,w) in &pending {
            let mut row=updated.remove(&i).unwrap_or_else(||original[&i].clone());
            let partner=mirror.get(i).copied().flatten();
            let mut other=partner.filter(|&j|j!=i)
                .map(|j|(j,updated.remove(&j).unwrap_or_else(||original[&j].clone())));
            let on_center=partner.filter(|&j|j==i).map(|_|mirror_group);
            groups.apply(&mut row,other.as_mut().map(|(_,r)|(r,mirror_group)),on_center,w,brush.restricted);
            if row!=original[&i]{updated.insert(i,row);}
            if let Some((j,row))=other && row!=original[&j]{updated.insert(j,row);}
        }
        }
    }
    e.patch_object_weight_rows(ob,updated.iter().map(|(&i,row)|(i,row.as_slice())))?;
    Ok("FINISHED")
}

fn sample<const GROUP:bool>(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,warnings:&mut Vec<String>)->Rna<&'static str>{
    if !t.invoked(){return Ok("PASS_THROUGH");}
    if GROUP { e.clear_weight_group_menu(); }
    let Some(event)=t.member_value("event") else{return Ok("CANCELLED");};
    let Some(x)=event.get("mouse_region_x").or_else(||event.get("end_mouse_region_x"))
        .and_then(Value::as_f64)else{return Ok("CANCELLED");};
    let Some(y)=event.get("mouse_region_y").or_else(||event.get("end_mouse_region_y"))
        .and_then(Value::as_f64)else{return Ok("CANCELLED");};
    let pixel=Vec2::new(x as f32,y as f32);
    let ob=object(e,t)?;
    let mesh=e.mesh_read(ob)?;
    if mesh.vertex_groups.is_empty()||mesh.weights.is_empty(){
        if GROUP{warnings.push("No vertex group data".to_owned());}
        return Ok("CANCELLED");
    }
    let view=Viewport::from_context(e,t)?;
    let world=Mat4::from_cols_array(&e.object_world_matrix(ob)?);
    let mask=e.mesh_edit_selection(ob)?;
    let vert_mode=e.value(ob)?.follow("data").is_some_and(|v|v.int("editflag")&32!=0);
    let cage=paint_cage(e,ob,warnings)?;
    let shape=cage.as_ref().map_or(&mesh,|c|c.mesh.as_ref());
    let sources=cage.as_ref().map(|c|c.paint_source(&mesh));
    let point_source=|index| sources.as_ref().map_or(Some(index),|s|s.point(index));
    let face_source=|index| sources.as_ref().map_or(Some(index),|s|s.face(index));
    let mut vertices=Vec::new();
    let mut nearest=(f32::INFINITY,None);
    let mut inspect=|i:usize,co:[f32;3],limit:f32|{
        if let Some(p)=screen(&view,world.transform_point3(co.into())){
            let d=p.distance_squared(pixel);
            if d<limit&&d<nearest.0{nearest=(d,Some(i));}
        }
    };
    if vert_mode{
        let selection=e.mesh_stored_point_selection(ob)?;
        for (i,&co) in shape.positions.iter().enumerate(){
            let Some(source)=point_source(i) else{continue;};
            if mask.hidden[0][source]==0&&selection[source]!=0{inspect(source,co,25_f32.powi(2));}
        }
        if let Some(i)=nearest.1{vertices.push(i);}
    }else if let Some((face,_))=ray_face(e,ob,&view,world.inverse(),pixel)?
        && let Some(original)=face_source(face)
        && mask.hidden[2][original]==0
    {
        if GROUP {
            let range=&mesh.face_offsets[original..original+2];
            vertices.extend(mesh.corner_verts[range[0] as usize..range[1] as usize].iter().map(|&i|i as usize));
        }else if let Some(range)=shape.face_offsets.get(face..face+2) {
            for &i in &shape.corner_verts[range[0] as usize..range[1] as usize] {
                if let Some(source)=point_source(i as usize){inspect(source,shape.positions[i as usize],f32::INFINITY);}
            }
        }
    }
    if GROUP{
        let mut groups=vec![false;mesh.vertex_groups.len()];
        for row in vertices.iter().filter_map(|&i|mesh.weights.get(i)){
            for &(g,_) in row {
                if let Some(found)=groups.get_mut(g as usize){*found=true;}
            }
        }
        let groups:Vec<_>=mesh.vertex_groups.into_iter().zip(groups)
            .filter_map(|(name,present)|present.then_some(name)).collect();
        if groups.is_empty(){
            warnings.push("No vertex groups found".to_owned());
            return Ok("CANCELLED");
        }
        e.request_weight_group_menu(ob,groups);
        return Ok("INTERFACE");
    }
    let Some(i)=nearest.1 else{return Ok("CANCELLED");};
    let active=e.vertex_group_active_index(ob)?;
    if active<0{return Ok("CANCELLED");}
    let scene=t.scene(e)?;
    let Some(brush)=e.value(scene)?.follow("toolsettings").and_then(|s|s.follow("wpaint"))
        .and_then(|p|p.follow("paint.brush"))else{return Ok("CANCELLED");};
    let unified=brush.int("unified_paint_flags")&4!=0;
    let groups=WeightGroups::read(e,t,ob,active as u32,WeightUse::Sample)?;
    let w=mesh.weights.get(i).and_then(|row|groups.display(groups.amounts(row))).unwrap_or(0.);
    e.set_weight_paint_sample(scene,unified,w)?;
    Ok("FINISHED")
}
