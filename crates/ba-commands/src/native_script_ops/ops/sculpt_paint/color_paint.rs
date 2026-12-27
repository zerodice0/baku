use super::*;
use ba_blend::{hair::curve, mesh::MeshDomain};
use ba_sculpt::{StrokeSample, TextureProjection};
use glam::{Vec2, Vec3, Vec4};
use std::collections::BTreeMap;

pub(super) const STROKE_KEYS: &[&str] = &["stroke", "mode", "brush_toggle", "pen_flip", "override_location"];

pub(super) fn settings<'a>(e: &'a NativeEngine, t: &Targets, slot: &str) -> Option<ba_blend::Value<'a>> {
    let ts = e.value(t.scene(e).ok()?).ok()?.follow("toolsettings")?;
    if slot == "imapaint" { ts.field(slot)?.field("paint") } else { ts.follow(slot)?.field("paint") }
}

pub(super) fn window(e: &NativeEngine, t: &Targets) -> bool {
    t.region.and_then(|h| e.value(h).ok()).is_some_and(|r| r.int("regiontype") == 0)
}

pub(super) fn poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.area_space(e).is_some_and(|(kind, _)| kind == 1) && window(e, t)
        && object(e, t).and_then(|h| e.value(h)).is_ok_and(|ob| ob.int("mode") == 4
            && super::super::paint_edit::has_faces(ob))
        && settings(e, t, "vpaint").is_some()
        && active_brush_settings(e, t).is_ok_and(|brush| brush.is_some())
}

pub(in crate::native_script_ops::ops) struct Brush {
    pub primary: [f32; 3],
    pub secondary: [f32; 3],
    pub strength: f32,
    pub size: f32,
    pub flags: i64,
    pub mode: i64,
    pub radius: Option<f32>,
    pub size_curve: Option<curve::Curve>,
    pub strength_curve: Option<curve::Curve>,
    falloff: Option<curve::Curve>,
    preset: i64,
}

impl Brush {
    pub fn new(paint: ba_blend::Value<'_>, b: ba_blend::Value<'_>) -> Self {
        let unified = paint.field("unified_paint_settings").unwrap_or(b);
        let flags = b.int("flag");
        let use_unified = b.int("unified_paint_flags");
        let size = if use_unified & 1 != 0 { unified } else { b };
        let strength = if use_unified & 2 != 0 { unified } else { b };
        let color = if use_unified & 8 != 0 { unified } else { b };
        let lock = if use_unified & 1 != 0 { unified.int("flag") & 4 != 0 } else { flags & (1 << 20) != 0 };
        Self { primary: color.floats("color"), secondary: color.floats("secondary_color"),
            strength: strength.float("alpha"), size: size.int("size") as f32 * 0.5,
            flags, mode: b.int("blend"), radius: lock.then(|| size.float("unprojected_size") * 0.5),
            size_curve: b.follow("curve_size").and_then(curve::read), strength_curve: b.follow("curve_strength").and_then(curve::read),
            falloff: b.follow("curve_distance_falloff").and_then(curve::read), preset: b.int("curve_distance_falloff_preset") }
    }
    pub fn pressure_size(&self, p: f32) -> f32 { stroke::mapped(&self.size_curve, p, self.flags & 8 != 0) }
    pub fn pressure_alpha(&self, p: f32) -> f32 { stroke::mapped(&self.strength_curve, p, self.flags & 4 != 0) }
    pub fn fade(&self, d: f32) -> f32 {
        if !(0.0..1.0).contains(&d) { return 0.; }
        if self.preset == 0 { self.falloff.as_ref().map_or(1. - d, |c| c.eval(d)) }
        else { ba_sculpt::preset_falloff(self.preset, d) }
    }
    pub fn dabs(&self, b: ba_blend::Value<'_>, k: &Keywords, t: &Targets) -> Rna<Vec<StrokeSample>> {
        if k.contains_key("stroke") || !t.invoked() { return stroke::samples(k); }
        let points = stroke::pointer_samples(t)?;
        let mut dabs = stroke::brush_pointer_steps(points, b.int("stroke_method"), self.size, b, &self.size_curve, self.flags & 8 != 0, false)?;
        stroke::jitter_pointer_steps(&mut dabs, b, self.size)?;
        Ok(dabs)
    }
}

pub(super) fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
}
pub(super) fn linear_to_srgb(c: f32) -> f32 {
    if c <= 0.0031308 { 12.92 * c } else { 1.055 * c.powf(1. / 2.4) - 0.055 }
}

fn hsv(c: [f32; 4]) -> [f32; 3] {
    let max = c[0].max(c[1]).max(c[2]);
    let delta = max - c[0].min(c[1]).min(c[2]);
    let h = if delta == 0. { 0. } else if max == c[0] { (c[1] - c[2]) / delta }
        else if max == c[1] { 2. + (c[2] - c[0]) / delta } else { 4. + (c[0] - c[1]) / delta };
    [(h / 6.).rem_euclid(1.), if max == 0. { 0. } else { delta / max }, max]
}
fn rgb([h,s,v]: [f32; 3]) -> [f32; 3] {
    std::array::from_fn(|i| {
        let n = [5., 3., 1.][i];
        let k: f32 = (n + h * 6.).rem_euclid(6.);
        v - v * s * k.min(4. - k).clamp(0., 1.)
    })
}

pub(super) fn blend(a: [f32; 4], b: [f32; 4], amount: f32, mode: i64, lock_alpha: bool) -> [f32; 4] {
    let amount = amount.clamp(0., 1.);
    if mode == 6 || mode == 7 {
        return [a[0], a[1], a[2], (a[3] + if mode == 6 { -amount } else { amount }).clamp(0., 1.)];
    }
    let mix = |x, y| x + (y - x) * amount;
    let dodge = |x: f32, y: f32| if y >= 1. { 1. } else { (x / (1. - y)).min(1.) };
    let burn = |x: f32, y: f32| if y <= 0. { 0. } else { (1. - (1. - x) / y).max(0.) };
    let hard = |x, y| if y <= 0.5 { 2. * x * y } else { 1. - 2. * (1. - x) * (1. - y) };
    let hsv_color = if (20..=23).contains(&mode) {
        let [mut h,mut s,mut v] = hsv(a);
        let [bh,bs,bv] = hsv(b);
        match mode { 20 if bs != 0. => h = bh, 21 if s != 0. => s = bs, 22 => v = bv,
            23 if bs != 0. => { h = bh; s = bs; }, _ => {} }
        rgb([h,s,v])
    } else { [0.;3] };
    std::array::from_fn(|i| {
        let x = a[i]; let y = b[i];
        if i == 3 { return if !lock_alpha && matches!(mode, 0 | 24) { mix(x,y) } else { x }; }
        let c = match mode {
            1 => (x + y).min(1.), 2 => (x - y).max(0.), 3 => x * y,
            4 => x.max(y), 5 => x.min(y), 8 => hard(y,x), 9 => hard(x,y), 10 => burn(x,y),
            11 => (x+y-1.).max(0.), 12 => dodge(x,y), 13 => x + y - x*y,
            14 => if y < 0.5 { x - (1.-2.*y)*x*(1.-x) } else {
                let d = if x <= 0.25 { ((16.*x-12.)*x+4.)*x } else { x.sqrt() };
                x + (2.*y-1.)*(d-x)
            },
            15 => if y < 0.5 { x.min(2.*y) } else { x.max(2.*y-1.) },
            16 => if y < 0.5 { burn(x,2.*y) } else { dodge(x,2.*y-1.) },
            17 => (x+2.*y-1.).clamp(0.,1.), 18 => (x-y).abs(), 19 => x+y-2.*x*y,
            20..=23 => hsv_color[i], _ => y,
        };
        match mode { 1 => (x+y*amount).min(1.), 2 => (x-y*amount).max(0.), _ => mix(x,c) }
    })
}

fn quantize_color(c:[f32;4])->[f32;4] {
    c.map(|v|(v.clamp(0.,1.)*255.).round()/255.)
}

fn vertex_color(c:[f32;4],byte:bool,encode:bool)->[f32;4] {
    if !byte{return c;}
    let [r,g,b,a]=c;
    if encode{quantize_color([linear_to_srgb(r),linear_to_srgb(g),linear_to_srgb(b),a])}
    else{[srgb_to_linear(r),srgb_to_linear(g),srgb_to_linear(b),a]}
}

fn vertex_blend(a:[f32;4],b:[f32;4],alpha:f32,mode:i64,byte:bool)->[f32;4] {
    let mut alpha=alpha.clamp(0.,1.);
    if byte{alpha=(alpha*255.).floor()/255.;}
    let out=if mode==0 {
        std::array::from_fn(|i|((1.-alpha)*a[i]*a[i]+alpha*b[i]*b[i]).sqrt())
    }else{blend(a,b,alpha,mode,false)};
    if byte{quantize_color(out)}else{out}
}

fn mask_factors(e:&mut NativeEngine,ob:Handle,mut mask:ba_sculpt::StrokeAutomask,
                view:&gesture::View,mouse:Vec2)->Rna<Vec<f32>>{
    if mask.flags==0{return Ok(Vec::new());}
    mask.view_eye=view.eye();
    let hit=if let Some((a,b))=view.ray(mouse){
        e.sculpt_surface_elements(ob,a,b,|p|!view.clips(p))?
    }else{None};
    let normal=view.world.transpose().transform_vector3(view.view_dir()).normalize_or_zero();
    e.sculpt_filter_automask(ob,&mask,hit,normal)
}

pub(in crate::native_script_ops::ops) fn weight_mask_factors(
    e:&mut NativeEngine,t:&Targets,ob:Handle,mouse:Vec2,
)->Rna<Vec<f32>>{
    let settings=e.value(t.scene(e)?)?.follow("toolsettings").and_then(|s|s.follow("wpaint"));
    let brush=settings.and_then(|s|s.field("paint")).and_then(|p|p.follow("brush"));
    let mask=stroke::read_automask(e,ob,brush,settings)?;
    if mask.flags==0{return Ok(Vec::new());}
    let view=gesture::View::from_context(e,t,ob)?;
    mask_factors(e,ob,mask,&view,mouse)
}

pub(super) fn run(e: &mut NativeEngine, k: &Keywords, t: &Targets, warnings: &mut Vec<String>) -> Status {
    let ob = object(e,t)?;
    let brush_handle = brush_assets::ensure_active(e, t)?.ok_or_else(|| ShimError::missing("no vertex paint brush"))?;
    let paint = settings(e,t,"vpaint").ok_or_else(|| ShimError::missing("no vertex paint settings"))?;
    let b = e.value(brush_handle)?;
    let brush = Brush::new(paint,b);
    let tube = b.int("falloff_shape") == 1;
    let mode = choice(k,"mode","NORMAL", &["NORMAL","INVERT"])?;
    let toggle = choice(k,"brush_toggle","None", &["None","SMOOTH","ERASE","MASK"])?;
    let pen_flip = operator_bool(k,"pen_flip",false)?;
    let tool = if toggle == "SMOOTH" { 1 } else { b.int("vertex_brush_type") };
    let dabs = brush.dabs(b,k,t)?;
    let override_location = operator_bool(k,"override_location",false)? || t.invoked() && !k.contains_key("stroke");
    if dabs.is_empty() { return Ok(if override_location { "CANCELLED" } else { "FINISHED" }); }
    let data = e.value(ob)?.follow("data").ok_or_else(|| ShimError::missing("no mesh"))?;
    let mesh = e.mesh_read(ob)?;
    let Some(col) = mesh.colors.iter().position(|c| c.name == data.string("active_color_attribute")) else { return Ok("CANCELLED"); };
    let corner = mesh.colors[col].domain == MeshDomain::Corner;
    let values = &mesh.colors[col].values;
    let byte=e.mesh_paint_color_is_byte(ob)?;
    let accumulate=brush.flags&(1<<13)!=0||tool==3;
    let lock_alpha=brush.flags&(1<<14)!=0&&!matches!(brush.mode,6|7);
    let symmetry = data.int("symmetry") as usize & 7;
    let radial=data.field("radial_symmetry").and_then(|v|v.bytes().get(..3)?.try_into().ok()).unwrap_or([1;3]);
    let flags = data.int("editflag");
    let cage = e.object_polygon_columns(ob, true, warnings, None)?;
    let shape = cage.as_ref().map_or(&mesh, |m| m.mesh.as_ref());
    let positions = shape.positions.as_slice();
    let sources=cage.as_ref().map(|c|c.paint_source(&mesh)).filter(|s|!s.points_are_aligned());
    let point_map=sources.as_ref();
    let point_index=e.paint_point_index(&mesh,cage.as_ref());
    let texture=e.paint_brush_texture(brush_handle,false)?;
    let settings=e.value(t.scene(e)?)?.follow("toolsettings").and_then(|s|s.follow("vpaint"));
    let automask=stroke::read_automask(e,ob,Some(b),settings)?;
    let viewport=super::super::viewport::Viewport::from_context(e,t)?;
    let view = gesture::View::from_context(e,t,ob)?;
    let screen_x=view.world_to_local.transform_vector3(view.inverse_view.x_axis.truncate()).normalize_or_zero();
    let local_normal=view.world.transpose().transform_vector3(view.view_dir()).normalize_or_zero();
    let factors=mask_factors(e,ob,automask,&view,dabs[0].mouse_event.into())?;
    let selection = e.mesh_edit_selection(ob)?;
    let selected_vertices = if flags & 32 != 0 { e.mesh_stored_point_selection(ob)? } else { Vec::new() };
    let mut incidents = vec![Vec::<usize>::new(); mesh.positions.len()];
    let mut face_of_corner = Vec::with_capacity(mesh.corner_verts.len());
    for (f,bounds) in mesh.face_offsets.windows(2).enumerate() {
        for i in bounds[0] as usize..bounds[1] as usize {
            incidents[mesh.corner_verts[i] as usize].push(i); face_of_corner.push(f);
        }
    }
    let mut normals = if brush.flags & (1 << 27) != 0 { vec![Vec3::ZERO; positions.len()] } else { Vec::new() };
    if !normals.is_empty() {
        for bounds in shape.face_offsets.windows(2) {
            let (start,end)=(bounds[0] as usize,bounds[1] as usize);
            if end-start<3 {continue;}
            let a=Vec3::from(positions[shape.corner_verts[start] as usize]);
            let mut n=Vec3::ZERO;
            for pair in shape.corner_verts[start+1..end].windows(2) {
                n+=(Vec3::from(positions[pair[0] as usize])-a).cross(Vec3::from(positions[pair[1] as usize])-a);
            }
            for &v in &shape.corner_verts[start..end] {normals[v as usize]+=n;}
        }
    }
    let face_ok = |f| selection.hidden[2][f] == 0 && (flags & 8 == 0 || selection.flags[2][f] != 0);
    let mut updates = BTreeMap::<usize, [f32;4]>::new();
    let mut stroke_buffer=BTreeMap::<usize,[f32;4]>::new();
    let mut changes = Vec::new();
    let mut hits = Vec::new();
    let mut candidates = Vec::new();
    let mut mapped_hits=BTreeMap::<usize,(f32,Vec3)>::new();
    let mut previous = None;
    let mut last_mouse = None;
    let mut hit_surface = false;
    for (index,dab) in dabs.into_iter().enumerate() {
        let mouse = Vec2::from(dab.mouse_event);
        let center = if override_location {
            let Some((start,end)) = view.ray(mouse) else { continue; };
            let dir = end-start;
            let (ok, point, _, _) = e.object_ray_cast(ob,start.to_array(),dir.to_array(),dir.length())?;
            if !ok || view.clips(point.into()) { continue; }
            Vec3::from(point)
        } else { Vec3::from(dab.center) };
        hit_surface = true;
        let pixel_radius=brush.size;
        let radius = brush.radius.unwrap_or_else(|| view.radius(center,pixel_radius)) * brush.pressure_size(dab.pressure);
        let alpha = brush.strength * brush.pressure_alpha(dab.pressure);
        let primary = if mode == "INVERT" || pen_flip || dab.pen_flip { brush.secondary } else { brush.primary };
        if radius<=0. {continue;}
        let target = [primary[0],primary[1],primary[2],1.];
        let projection=Some(TextureProjection{clip:viewport.perspective*view.world,viewport:view.size,pixels:pixel_radius});
        let motion=last_mouse.replace(mouse).map_or(Vec2::ZERO,|last|mouse-last);
        for (flip,rotation) in ba_sculpt::symmetry_passes(symmetry,radial) {
            let co=rotation*(center*flip);
            let normal=rotation*(local_normal*flip);
            let direction=previous.map(|p:Vec3| rotation*((center-p)*flip).normalize_or_zero());
            let tex=texture.as_ref().map(|texture|texture.dab(projection,flip,rotation,Vec3::ZERO,center,local_normal,screen_x,
                            mouse,motion,index,radius,brush.pressure_size(dab.pressure)));
            hits.clear();
            mapped_hits.clear();
            candidates.clear();
            point_index.candidates(co,radius,tube.then_some(normal),&mut candidates);
            candidates.sort_unstable();
            for &evaluated in &candidates {
                let v=if let Some(map)=point_map {let Some(v)=map.point(evaluated)else{continue;};v}else{evaluated};
                let p=Vec3::from(positions[evaluated]);
                if selection.hidden[0][v]!=0 || selected_vertices.get(v).is_some_and(|&s|s==0)
                    || view.clips(p) || (!normals.is_empty() && normals[evaluated].dot(normal)<=0.) {continue;}
                let mut delta=p-co;
                if tube {delta-=normal*normal.dot(delta);}
                let fade=brush.fade(delta.length()/radius)*factors.get(v).copied().unwrap_or(1.);
                if fade<=0. || (flags&8!=0 && !incidents[v].iter().any(|&i|face_ok(face_of_corner[i]))) {continue;}
                if point_map.is_some() {
                    let entry=mapped_hits.entry(v).or_insert((fade,p));
                    if fade>entry.0 {*entry=(fade,p);}
                }else{hits.push((v,fade,p));}
            }
            hits.extend(mapped_hits.iter().map(|(&v,&(fade,p))|(v,fade,p)));
            let read=|i:usize|updates.get(&i).copied().unwrap_or_else(||vertex_color(values[i],byte,true));
            let average=if tool==2 {
                let mut sum=Vec3::ZERO;
                let mut count=0.;
                for &(v,_,_) in &hits{
                    for &i in &incidents[v] {
                        let c=Vec4::from(read(if corner{i}else{v})).truncate();
                        sum+=c*c;
                        count+=1.;
                    }
                }
                if count>0. {
                    let color=(sum/count).to_array().map(f32::sqrt);
                    vertex_color([color[0],color[1],color[2],1.],byte,false)
                }else{target}
            }else{target};
            changes.clear();
            for &(v,fade,p) in &hits {
                let mark=if matches!(tool,1|3){Vec4::ONE}else{tex.as_ref().map_or(Vec4::ONE,|tex|tex.rgba(p))};
                let opacity=mark.w;
                if opacity<=0. {continue;}
                let mut neighbor = if matches!(tool,1|3) {
                    let mut sum = glam::Vec4::ZERO; let mut count = 0.; let mut best = 0.;
                    for &i in &incidents[v] {
                        let f = face_of_corner[i];
                        if !face_ok(f) { continue; }
                        for loop_index in mesh.face_offsets[f] as usize..mesh.face_offsets[f+1] as usize {
                            let n = mesh.corner_verts[loop_index] as usize;
                            if tool == 3 {
                                let Some(dir) = direction else { continue; };
                                let next=if point_map.is_none(){positions[n]}else{mapped_hits.get(&n)
                                    .map_or(mesh.positions[n],|&(_,p)|p.to_array())};
                                let d=p-Vec3::from(next);
                                let score = dir.dot(d.normalize_or_zero());
                                if score <= best { continue; }
                                best = score; sum = read(if corner {loop_index}else{n}).into(); count = 1.;
                            } else {
                                let color=Vec4::from(read(if corner{loop_index}else{n}));
                                sum+=color*color;
                                count+=1.;
                            }
                        }
                    }
                    if count == 0. { continue; }
                    let color=(sum/count).to_array();
                    if tool==1 {
                        let avg=color.map(f32::sqrt);
                        if byte{quantize_color(avg)}else{avg}
                    }else{color}
                }else{average};
                if !matches!(tool,1|3) {
                    for c in 0..3{neighbor[c]*=mark[c];}
                    neighbor=vertex_color(neighbor,byte,true);
                }
                let mut write=|i,changes:&mut Vec<_>|{
                    let before=read(i);
                    let paint=if !accumulate&&matches!(tool,0|2){
                        let buffered=stroke_buffer.entry(i).or_insert([before[0],before[1],before[2],0.]);
                        *buffered=vertex_blend(neighbor,*buffered,buffered[3],0,byte);
                        *buffered
                    }else{neighbor};
                    let mut after=vertex_blend(before,paint,fade*alpha*opacity,brush.mode,byte);
                    if !accumulate {
                        let origin=vertex_color(values[i],byte,true);
                        let strength=brush.strength*factors.get(v).copied().unwrap_or(1.);
                        let limit=vertex_blend(origin,paint,strength,brush.mode,byte);
                        for c in 0..4{after[c]=after[c].clamp(origin[c].min(limit[c]),origin[c].max(limit[c]));}
                    }
                    if lock_alpha{after[3]=before[3];}
                    if after!=before{changes.push((i,after));}
                };
                if corner { for &i in &incidents[v] { if face_ok(face_of_corner[i]) { write(i,&mut changes); } } }
                else { write(v,&mut changes); }
            }
            updates.extend(changes.drain(..));
        }
        previous = Some(center);
    }
    let rows:Vec<_>=updates.into_iter().filter_map(|(i,row)|
        (row!=vertex_color(values[i],byte,true)).then(||(i,vertex_color(row,byte,false)))).collect();
    e.mesh_paint_active_color_rows(ob,&rows)?;
    Ok(if override_location && !hit_surface { "CANCELLED" } else { "FINISHED" })
}
