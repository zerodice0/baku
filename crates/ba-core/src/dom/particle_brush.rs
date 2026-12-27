use super::*;
use glam::Vec4;

struct View<'a> {
    projection: Mat4,
    inverse: Mat4,
    size: Vec2,
    visible: &'a dyn Fn(Vec3) -> Result<bool>,
}

impl View<'_> {
    fn project(&self, co: Vec3) -> Option<Vec2> {
        let p=self.projection*co.extend(1.);
        (p.w>0. && p.z>=-p.w).then(|| truncate((p.truncate().truncate()/p.w+Vec2::ONE)*0.5*self.size))
    }
    fn unproject(&self, pos:Vec2, depth:f32)->Vec3 {
        let xy=pos/self.size*2.-Vec2::ONE;
        let p=self.inverse*Vec4::new(xy.x,xy.y,depth,1.);
        p.truncate()/p.w
    }
}

fn truncate(p:Vec2)->Vec2 {Vec2::new(p.x.trunc(),p.y.trunc())}

fn radius_hit(view:&View<'_>, matrix:Mat4, key:&KeyData, mouse:Vec2, radius:f32, restrict:bool)->Result<Option<f32>> {
    if key.flags&HIDE!=0 || restrict && !selected(key) {return Ok(None);}
    let p=matrix.transform_point3(key.co);
    let Some(pixel)=view.project(p) else {return Ok(None);};
    let d=pixel.distance(mouse);
    Ok((d<=radius && (view.visible)(p)?).then_some(d))
}

fn cut_at(view:&View<'_>,matrix:Mat4,keys:&[KeyData],mouse:Vec2,radius:f32,steps:usize,spline:bool)->Result<Option<f32>> {
    let start=keys[0].time;
    let interval=(keys[keys.len()-1].time-start)/steps as f32;
    let root=matrix.transform_point3(sample(keys,start,spline));
    let Some(root_pixel)=view.project(root) else {return Ok(None);};
    let mut prev=root_pixel-mouse;
    if prev.length_squared()<radius*radius && (view.visible)(root)? {return Ok(Some(-1.));}
    for i in 1..=steps {
        let p=matrix.transform_point3(sample(keys,start+i as f32*interval,spline));
        let Some(next)=view.project(p) else {continue;};
        let next=next-mouse;
        let delta=next-prev;
        let len=delta.length_squared();
        let discr=len*radius*radius-delta.perp_dot(prev).powi(2);
        if discr>0. {
            let t=(-delta.dot(prev)-discr.sqrt())/len;
            if t>0. && t<1. && (view.visible)(p)? {return Ok(Some((i as f32-1.+t)/steps as f32));}
        }
        prev=next;
    }
    Ok(None)
}

fn random(seed:u32)->impl FnMut()->f32 {
    let init=|s:u32| {
        let byte=ba_anim::fmodifier::LEGACY_NOISE_HASH[(s&255) as usize];
        (u64::from(s.wrapping_add(u32::from(byte)))<<16)|0x330e
    };
    let step=|state:u64| state.wrapping_mul(0x5deece66d).wrapping_add(11)&0xffff_ffff_ffff;
    let mut state=init(seed);
    for _ in 0..2 {state=init((step(state)>>17) as u32);}
    move || {state=step(state); (state>>17) as f32/2_147_483_648.}
}

impl NativeEngine {
    pub fn particle_brush_stroke(
        &mut self, system:Handle, scene:Handle, projection:[[f32;4];4], size:[f32;2], stroke:&[[f32;2]],
        flip:bool, visible:impl Fn(&Self,Handle,Mat4,Vec3)->Result<bool>,
        ray:impl Fn(Vec2)->Option<(Vec3,Vec3)>,
    )->Result<bool> {
        let settings=self.value(scene)?.follow("toolsettings").and_then(|v|v.field("particle"))
            .ok_or_else(||ShimError::missing("particle edit settings"))?;
        let tool=settings.int("brushtype");
        if !(0..=6).contains(&tool) {return Ok(false);}
        let brush=settings.field("brush").and_then(|v|v.at(tool as usize)).ok_or_else(||ShimError::missing("particle brush"))?;
        let radius=brush.int("size").max(1) as f32;
        let strength=brush.float("strength");
        let inverted=(brush.int("invert")!=0)^flip;
        let volume=brush.int("flag")&1!=0;
        let selection=settings.int("selectmode");
        let options=settings.int("flag");
        let emitter_distance=settings.float("emitterdist");
        let steps=1usize<<settings.int("draw_step").clamp(1,10);
        let count=brush.int("count").max(1) as usize;
        let spacing=brush.int("step").max(1) as f32;
        let key_count=settings.int("totaddkey").max(2) as usize;
        self.writable(system)?;
        self.prepare_particle_hair(system)?;
        let ps=self.value(system)?;
        let flags=ps.int("flag");
        let seed=ps.int("seed") as u32;
        let global=flags&GLOBAL!=0;
        let part=ps.follow("part").ok_or_else(||ShimError::missing("particle settings"))?;
        let spline=part.int("flag")&(1<<10)!=0;
        let emission=part.int("from");
        let lifetime=100.;
        let hair_length=4.*part.float("normfac")*part.float("timetweak");
        let (object,mesh)=self.particle_hair_mesh(system)?;
        let world=Mat4::from_cols_array(&self.object_world_matrix(object)?);
        let projection=Mat4::from_cols_array_2d(&projection);
        if projection.determinant()==0. {return Ok(false);}
        let world_to_object=world.inverse();
        let can_see=|p|visible(self,object,world_to_object,p);
        let view=View{projection,inverse:projection.inverse(),size:Vec2::from_array(size),visible:&can_see};
        let surface=if matches!(tool,3|4) || options&4!=0 && !global {Surface::new(&mesh,world)} else {None};
        let mirror=tool==4 && !global && self.value(object)?.follow("data").is_some_and(|m|m.int("symmetry")&1!=0);
        let mirror_surface=(mirror && emission!=0).then(||Surface::new(&mesh,Mat4::IDENTITY)).flatten();
        let mirrored_vertices=if mirror && emission==0 {
            let mut vertices=mesh.positions.iter().enumerate().map(|(i,&p)|(i,Vec3::from_array(p))).collect::<Vec<_>>();
            vertices.sort_unstable_by(|a,b|a.1.x.total_cmp(&b.1.x));
            vertices
        } else {Vec::new()};
        let add_frames=(tool==4).then(||mesh.frames(emission==0)).flatten();
        let texture=(tool==4).then(||crate::blend_bridge::particles::influences::Influences::new(
            part,&mesh,self.doc.path.parent(),&mut Vec::new()));
        let mut hair=Hair::read(ps);
        let mut frames=if global {vec![Mat4::IDENTITY;hair.rows.len()]} else {
            hair.roots(&mesh,emission==0)?.into_iter().map(|frame|to_world(world,frame)).collect()
        };
        let mut min=Vec3::splat(f32::INFINITY);
        let mut max=Vec3::splat(f32::NEG_INFINITY);
        for (row,mat) in hair.rows.iter().zip(&frames).filter(|(row,_)|!row.hidden) {
            for key in hair.coordinates(row) {
                let p=mat.transform_point3(key.co);
                min=min.min(p);
                max=max.max(p);
            }
        }
        let center=if min.is_finite() {(min+max)*0.5} else {world.transform_point3(Vec3::ZERO)};
        let depth=projection*center.extend(1.);
        let depth=depth.z/depth.w;
        let strength_curve=(strength-0.5)*2.;
        let falloff=1.-if strength_curve<0. {9.*strength_curve}else{strength_curve};
        let lock_root=options&2!=0&&!global;
        let keep_length=options&1!=0;
        let mut last=None;
        let mut scratch=Vec::new();
        let mut lengths=Vec::new();
        let mut nearby=Vec::new();
        let mut cut_rng=random(seed);
        for &point in stroke {
            let mouse=truncate(Vec2::from_array(point));
            let origin=last.unwrap_or(mouse);
            let diff=mouse-origin;
            if last.is_some() && (tool==4 && diff.length()<=spacing || tool!=4 && diff==Vec2::ZERO) {continue;}
            last=Some(mouse);
            let samples=(diff.abs().max_element()/(0.2*radius)) as usize+1;
            let delta=diff/samples as f32;
            let restrict=hair.rows.iter().any(|row|!row.hidden&&!row.removed&&selected_for_mode(hair.coordinates(row),selection));
            for step in 1..=samples {
                let point=truncate(origin+delta*step as f32);
                let displacement=view.unproject(point+delta,depth)-view.unproject(point,depth);
                if tool==4 {
                    let Some(add_frames)=&add_frames else {continue;};
                    if global || !(0..=2).contains(&emission) {continue;}
                    let original=hair.rows.len();
                    let mut rng=random(seed.wrapping_add(point.x as i32 as u32).wrapping_add(point.y as i32 as u32));
                    for _ in 0..count {
                        let mut offset=Vec2::ZERO;
                        if count>1 {loop {offset=Vec2::new(rng()*2.-1.,rng()*2.-1.);if offset.length_squared()<=1. {break;}}}
                        let m=point+offset*radius;
                        let hit=surface.as_ref().and_then(|surface|ray(m).and_then(|(a,b)|surface.ray(a,b)));
                        let (face,fuv)=if emission==0 {
                            let nearest=if let Some((co,_,face,_))=hit {
                                let (verts,n)=surface.as_ref().unwrap().faces[face];
                                verts[..n].iter().copied().min_by(|&a,&b| {
                                    let distance=|i|world.transform_point3(Vec3::from_array(mesh.positions[i])).distance_squared(co);
                                    distance(a).total_cmp(&distance(b))
                                })
                            } else if surface.is_none() {
                                mesh.positions.iter().enumerate().filter_map(|(i,&p)|
                                    view.project(world.transform_point3(p.into())).map(|p|(i,p.distance_squared(m))))
                                    .filter(|&(_,d)|d<=radius*radius).min_by(|a,b|a.1.total_cmp(&b.1)).map(|(i,_)|i)
                            } else {None};
                            let Some(vertex)=nearest else {continue;};
                            (vertex, [1.,0.,0.,0.])
                        } else {
                            let Some((_,_,face,fuv))=hit else {continue;};
                            (face,fuv)
                        };
                        let Some((axes,p,_))=add_frames.frame(face,&fuv) else {continue;};
                        let matrix=to_world(world,(axes.map(Vec3::from_array),Vec3::from_array(p)));
                        let root=matrix.w_axis.truncate();
                        let normal=matrix.z_axis.truncate().normalize_or_zero();
                        let length=hair_length*texture.as_ref().map_or(1.,|tex|{
                            let Some((axes,p,corners))=add_frames.base.frame(face,&fuv) else{return 1.;};
                            tex.hair_add_velocity(&mesh,
                                ba_blend::hair::particle_birth::Root{element:face,weights:fuv,corners,position:p,normal:axes[2],birth_index:hair.rows.len()},
                                root,original+count)
                        });
                        let inverse=matrix.inverse();
                        let start=hair.keys.len();
                        nearby.clear();
                        if options&8!=0 {
                            for (i,row) in hair.rows[..original].iter().enumerate().filter(|(_,row)|!row.removed&&row.len>1) {
                                let p=frames[i].transform_point3(hair.keys[row.start].co);
                                let distance=p.distance(root);
                                let at=nearby.partition_point(|&(_,d)| d<distance);
                                if at<3 {nearby.insert(at,(i,distance));nearby.truncate(3);}
                            }
                        }
                        let max=nearby.last().map_or(0.,|&(_,d)|d);
                        let weight=|d:f32|if max>0. {(-6.*d/max).exp2()}else{1.};
                        let denominator=nearby.iter().map(|&(_,d)|weight(d)).sum::<f32>();
                        for j in 0..key_count {
                            let f=j as f32/(key_count-1) as f32;
                            let mut world_key=root+normal*(length*f);
                            let mut w=1.-f;
                            if let Some(&(nearest,_))=nearby.first() {
                                world_key=root;
                                for &(i,d) in &nearby {
                                    let keys=hair.coordinates(&hair.rows[i]);
                                    let t=keys[0].time+f*(keys[keys.len()-1].time-keys[0].time);
                                    world_key+=frames[i].transform_vector3(sample(keys,t,spline)-sample(keys,keys[0].time,spline))*(weight(d)/denominator);
                                }
                                let row=&hair.rows[nearest];
                                w=hair.keys[row.start+j.min(row.len-1)].weight;
                            }
                            hair.keys.push(KeyData{co:inverse.transform_point3(world_key),time:f*lifetime,weight:w,flags:WORLD});
                        }
                        frames.push(matrix);
                        let row=Row {start,len:key_count,old_index:usize::MAX,address:0,old_len:0,face:face as i64,
                            cached_face:mesh.cache_face(face,fuv),fuv,face_offset:0.,size:1.,
                            initial_position:Some(root),hidden:false,removed:false};
                        hair.rows.push(row);
                        let counterpart=if emission==0 && mirror {
                            let p=reflect_x(Vec3::from_array(mesh.positions[face]));
                            let start=mirrored_vertices.partition_point(|(_,v)|v.x<p.x-0.0002);
                            mirrored_vertices[start..].iter().take_while(|(_,v)|v.x<=p.x+0.0002)
                                .filter(|(i,v)|*i!=face && v.distance_squared(p)<=0.0002_f32.powi(2))
                                .min_by(|a,b|a.1.distance_squared(p).total_cmp(&b.1.distance_squared(p)))
                                .map(|&(i,_)|(i,fuv))
                        } else {mirror_surface.as_ref().and_then(|surface|surface.mirrored_face(row))};
                        if let Some((face,fuv))=counterpart
                            && let Some((axes,p,_))=add_frames.frame(face,&fuv) {
                            let frame=to_world(world,(axes.map(Vec3::from_array),Vec3::from_array(p)));
                            let inverse=frame.inverse();
                            let reflect=world*Mat4::from_scale(Vec3::new(-1.,1.,1.))*world_to_object;
                            let from_source=inverse*reflect*matrix;
                            let start=hair.keys.len();
                            for i in row.start..row.start+row.len {
                                let key=hair.keys[i];
                                hair.keys.push(KeyData{co:from_source.transform_point3(key.co),..key});
                            }
                            frames.push(frame);
                            hair.rows.push(Row{start,face:face as i64,cached_face:mesh.cache_face(face,fuv),fuv,
                                initial_position:Some(reflect.transform_point3(root)),..row});
                        }
                    }
                    hair.offsets_changed|=original!=hair.rows.len();
                    continue;
                }
                let mut smooth=Vec3::ZERO;
                let mut n=0;
                if tool==5 {
                    for (row,&matrix) in hair.rows.iter().zip(&frames).filter(|(row,_)|!row.hidden&&!row.removed) {
                        let keys=hair.coordinates(row);
                        for (i,key) in keys.iter().enumerate().skip(1) {
                            if (selection!=4||i+1==keys.len()) && radius_hit(&view,matrix,key,point,radius,restrict)?.is_some() {
                                smooth+=matrix.transform_vector3(key.co-keys[i-1].co);
                                n+=1;
                            }
                        }
                    }
                    if n==0 {continue;}
                    smooth/=n as f32;
                }
                for (row,&matrix) in hair.rows.iter_mut().zip(&frames).filter(|(row,_)|!row.hidden&&!row.removed) {
                    let keys=&mut hair.keys[row.start..row.start+row.len];
                    if keys.len()<2 {continue;}
                    if tool==1 {
                        if restrict&&!selected_for_mode(keys,selection)||cut_rng()>strength {continue;}
                        if let Some(f)=cut_at(&view,matrix,keys,point,radius,steps,spline)? {
                            if f<0. {row.removed=true;}else{trim(keys,f,spline,&mut scratch);}
                        }
                        continue;
                    }
                    let start=if selection==4 {keys.len()-1}else{0};
                    let mut distance=f32::INFINITY;
                    for key in &keys[start..] {
                        if let Some(d)=radius_hit(&view,matrix,key,point,radius,restrict)? {distance=distance.min(d);}
                    }
                    if !distance.is_finite() {continue;}
                    if keep_length && matches!(tool,0|3|5) {
                        lengths.clear();
                        lengths.extend(keys.windows(2).map(|w|w[0].co.distance(w[1].co)));
                    }
                    let inverse=matrix.inverse();
                    match tool {
                        0|5|6 => {
                            for i in start..keys.len() {
                                if i==0 && (lock_root||tool!=0) {continue;}
                                let Some(d)=radius_hit(&view,matrix,&keys[i],point,radius,restrict)? else {continue;};
                                match tool {
                                    0=>keys[i].co+=inverse.transform_vector3(displacement)*(1.-d/radius).powf(falloff),
                                    5=>{let old=keys[i].co-keys[i-1].co;keys[i].co+=(inverse.transform_vector3(smooth)-old)*strength;}
                                    _=>keys[i].weight=strength,
                                }
                            }
                        }
                        2 => scale(keys,1.+if inverted {-strength/50.} else {strength/50.}),
                        3 => {
                            let root=matrix.transform_point3(keys[0].co);
                            let Some(surface)=&surface else {continue;};
                            let Some(hit)=surface.tree.closest_point(root.as_dvec3().to_array()) else {continue;};
                            let normal=surface.normal(hit.triangle);
                            let factor=(1.-distance/radius).powf(falloff)*if inverted {-0.025}else{0.025};
                            let mut previous=root;
                            let mut length=0.;
                            let mut offset=Vec3::ZERO;
                            for (i,key) in keys.iter_mut().enumerate().skip(1) {
                                let old=matrix.transform_point3(key.co);
                                length+=old.distance(previous);
                                let mut p=old;
                                if i>=start && key.flags&HIDE==0 && (!restrict||selected(key)) {
                                    p=root+(old.lerp(root+normal*length,factor)-root).normalize_or_zero()*length;
                                    offset=p-old;
                                }else if volume && offset!=Vec3::ZERO {
                                    let n=surface.tree.closest_point(old.as_dvec3().to_array()).map_or(normal,|hit|surface.normal(hit.triangle));
                                    p+=n*offset.length();
                                }
                                previous=p;
                                key.co=inverse.transform_point3(p);
                            }
                        }
                        _=>unreachable!(),
                    }
                    if options&4!=0 && !global && matches!(tool,0|3|5) {
                        if let Some(surface)=&surface {
                            let lower=emitter_distance;
                            for key in &mut keys[1..] {
                                let co=matrix.transform_point3(key.co);
                                if let Some(hit)=surface.tree.closest_point(co.as_dvec3().to_array()) {
                                    let p=Vec3::from_array(hit.point.map(|x|x as f32));
                                    let n=surface.normal(hit.triangle);
                                    let distance=(co-p).dot(n);
                                    if distance<lower {key.co=inverse.transform_point3(co+n*(lower-distance));}
                                }
                            }
                        }
                    }
                    if keep_length && matches!(tool,0|3|5) {
                        for (i,&length) in lengths.iter().enumerate() {
                            let p=keys[i].co;
                            keys[i+1].co=p+(keys[i+1].co-p).normalize_or_zero()*length;
                        }
                    }
                }
            }
        }
        if last.is_some() {self.edit(|e|hair.write(e,system.key,flags|EDITED))?;}
        Ok(true)
    }
}
