use super::*;
use super::color_paint::{Brush, blend, linear_to_srgb, settings, srgb_to_linear, window};
use super::super::{uv_image as uv, viewport::Viewport};
use crate::native_script_ops::rna::render::image_user_pixels;
use ba_core::dom::media::ImagePixels;
use ba_sculpt::{BrushTexture,StrokeSample,TextureDab,TextureProjection};
use glam::{Mat4,Quat,Vec2,Vec3,Vec4};
use std::{collections::{HashMap, hash_map::Entry}, sync::Arc};

fn image(e: &NativeEngine,t: &Targets,space: Handle) -> Option<Handle> {
    t.member("edit_image").or(t.image).or_else(|| e.ptr(space,"image").ok().flatten())
}

pub(super) fn poll(e:&NativeEngine,t:&Targets,_:&str) -> bool {
    if settings(e, t, "imapaint").is_none() || !window(e, t)
        || !active_brush_settings(e, t).is_ok_and(|brush| brush.is_some()) { return false; }
    if let Some(s) = uv::space(e,t) {
        e.value(s).is_ok_and(|s| s.int("mode") == 1)
            && image(e,t,s).is_none_or(|h| e.apidata_check_image_writable(h).is_ok()
                && e.value(h).is_ok_and(|v| v.ptr("id.override_library")==0))
    } else {
        t.active(e).and_then(|h| e.value(h).ok()).is_some_and(|o| o.int("mode") & 16 != 0)
            && super::super::viewport::region_data(e,t).is_some()
    }
}

#[derive(Clone, Copy)]
struct Dab { center: Vec2, delta: Vec2, radius: f32, alpha: f32, color: [f32;3], pressure: f32, invert:bool }

struct Stroke {
    brush: Brush,
    dabs: Vec<Dab>,
    tool: i64,
    blend: i64,
    threshold: f32,
    clone: Option<Handle>,
    clone_offset: Vec2,
    mask: f32,
    mask_pressure: i64,
    opacity_masking: bool,
    blur_radius: i32,
    gaussian: bool,
    sharpen: f32,
    antialias: bool,
    gradient: Option<Box<dyn Fn(f32)->[f32;4]>>,
    radial_gradient: bool,
    texture: Option<BrushTexture>,
    mask_texture: Option<BrushTexture>,
}

impl Stroke {
    fn texture_dabs(&self,dab:Dab,index:usize,viewport:Vec2) -> [Option<TextureDab<'_>>;2] {
        let clip=Mat4::from_translation(Vec3::new(-1.,-1.,0.))*Mat4::from_scale((Vec2::splat(2.)/viewport).extend(1.));
        let screen=Some(TextureProjection{clip,viewport,pixels:dab.radius});
        [&self.texture,&self.mask_texture].map(|texture|texture.as_ref().map(|t|
            t.dab(screen,Vec3::ONE,Quat::IDENTITY,Vec3::ZERO,dab.center.extend(0.),Vec3::Z,Vec3::X,
                dab.center,dab.delta,index,dab.radius,1.)))
    }

    fn shade(&self,dabs:&[Option<TextureDab<'_>>;2],screen:Vec2,position:Vec3,pressure:f32) -> (Vec4,f32) {
        let sample=|tex:&Option<BrushTexture>,dab:&Option<TextureDab<'_>>| {
            dab.as_ref().map_or(Vec4::ONE,|d|d.rgba(if tex.as_ref().is_some_and(|t|t.mapping==2){position}else{screen.extend(0.)}))
        };
        let mask=sample(&self.mask_texture,&dabs[1]);
        let intensity=((mask.x+mask.y+mask.z)*(1./3.)*mask.w).clamp(0.,1.);
        let mask=if self.mask_texture.is_none(){1.}else{match self.mask_pressure{
            2=>pressure+intensity*(1.-pressure),
            4=>if 1.-intensity<pressure{1.}else{0.},
            _=>intensity,
        }};
        (sample(&self.texture,&dabs[0]),mask)
    }
}

fn build(e: &mut NativeEngine,k: &Keywords,t: &Targets) -> Rna<Stroke> {
    let brush_handle = brush_assets::ensure_active(e, t)?.ok_or_else(|| ShimError::missing("no image paint brush"))?;
    let paint = settings(e,t,"imapaint").ok_or_else(|| ShimError::missing("no image paint settings"))?;
    let b=e.value(brush_handle)?;
    let brush = Brush::new(paint,b);
    let mode = choice(k,"mode","NORMAL", &["NORMAL","INVERT"])?;
    let toggle = choice(k,"brush_toggle","None", &["None","SMOOTH","ERASE","MASK"])?;
    let flip = operator_bool(k,"pen_flip",false)?;
    operator_bool(k,"override_location",false)?;
    let tool = match toggle { "SMOOTH"=>1, "MASK"=>5, _=>b.int("image_brush_type") };
    let blend = if toggle == "ERASE" || flip { 6 } else { b.int("blend") };
    let points = brush.dabs(b,k,t)?;
    let gradient=if brush.flags&(1<<21)!=0 {
        b.follow("gradient").and_then(ba_core::blend_bridge::paint_color_ramp)
            .map(|r|Box::new(r) as Box<dyn Fn(f32)->[f32;4]>)
    }else{None};
    let gradient_mode=b.int("gradient_stroke_mode");
    let step=b.float("gradient_spacing").max(f32::EPSILON);
    let mut distance=0.;
    let mut previous = None;
    let dabs = points.into_iter().map(|p: StrokeSample| {
        let center = Vec2::from(p.mouse);
        let delta = if p.is_start { Vec2::ZERO } else { previous.map_or(Vec2::ZERO, |last| center-last) };
        previous = Some(center);
        distance+=delta.length();
        let invert=mode=="INVERT";
        let color=if invert||p.pen_flip{brush.secondary}else if let Some(ramp)=&gradient{
            let c=ramp(match gradient_mode{1=>(distance/step).fract(),2=>distance/step,_=>p.pressure});
            [c[0],c[1],c[2]]
        }else{brush.primary};
        Dab { center,delta,radius: if p.size > 0. {p.size} else {brush.size * brush.pressure_size(p.pressure)},
            alpha:brush.strength*if tool==4{1.}else{brush.pressure_alpha(p.pressure)},pressure:p.pressure,
            invert:if tool==1{invert!=(brush.flags&(1<<9)!=0)}else{invert},color }
    }).collect();
    let scene = t.scene(e)?;
    let ts = e.value(scene)?.follow("toolsettings").and_then(|v| v.field("imapaint"));
    let clone = if tool == 3 {
        ts.and_then(|v| v.follow("clone")).map(|image| e.find(Kind::Image, image.id_name())).transpose()?
    } else {
        None
    };
    let opacity_masking=!matches!(tool,1|2|4)&&!matches!(b.int("stroke_method"),1|2|4)
        &&brush.flags&(1<<21)==0
        &&(b.ptr("mtex.tex")==0||matches!(b.int("mtex.brush_map_mode"),1|2|5));
    Ok(Stroke { brush,dabs,tool,blend,threshold:b.float("fill_threshold"),
        clone,
        clone_offset: ts.map_or(Vec2::ZERO, |v|Vec2::from(v.floats::<2>("clone_offset"))),
        mask:b.float("weight"), mask_pressure:b.int("mask_pressure"), opacity_masking,
        blur_radius:b.int("blur_kernel_radius").max(1) as i32,gaussian:b.int("blur_mode")==0,
        sharpen:b.float("sharp_threshold"),antialias:b.int("sampling_flag")&1!=0,
        gradient:if tool==4{gradient}else{None},
        radial_gradient:b.int("gradient_fill_mode")==1,
        texture:e.paint_brush_texture(brush_handle,false)?, mask_texture:e.paint_brush_texture(brush_handle,true)? })
}

fn row(px:&ImagePixels,i:usize) -> [f32;4] { px.rgba[4*i..4*i+4].try_into().unwrap() }
fn coord(px:&ImagePixels,uv:Vec2) -> Option<usize> {
    ((0. ..1.).contains(&uv.x) && (0. ..1.).contains(&uv.y)).then(|| {
        (uv.y*px.height as f32) as usize * px.width as usize + (uv.x*px.width as f32) as usize
    })
}
fn dimensions(px:&ImagePixels) -> Vec2 { Vec2::new(px.width as f32,px.height as f32) }

fn premultiplied(c:[f32;4])->Vec4{Vec4::new(c[0]*c[3],c[1]*c[3],c[2]*c[3],c[3])}
fn straight(c:Vec4)->[f32;4]{
    if c.w>0.{(c.truncate()/c.w).extend(c.w).to_array()}else{[0.;4]}
}
fn image_is_srgb(e:&NativeEngine,h:Handle,px:&ImagePixels)->bool{
    px.depth<=32 && !e.value(h).is_ok_and(|v|matches!(v.string("colorspace_settings.name"),"Non-Color"|"Raw"))
}
fn blur_color(before:[f32;4],blurred:Vec4,dab:Dab,stroke:&Stroke)->Option<[f32;4]> {
    if dab.invert{
        let diff=premultiplied(before).truncate()-blurred.truncate();
        let light=diff.dot(Vec3::new(0.2126,0.7152,0.0722));
        (light.abs()>stroke.sharpen).then(||[(before[0]+light).max(0.),(before[1]+light).max(0.),(before[2]+light).max(0.),1.])
    }else{
        let mut c=straight(blurred);
        c[3]=1.;
        Some(c)
    }
}
fn pixel_color(px:&ImagePixels, i:usize, stroke:&Stroke, dab:Dab, delta_uv:Vec2,
               clone:Option<&ImagePixels>,srgb:bool) -> Option<[f32;4]> {
    let [r,g,b] = if srgb { dab.color.map(linear_to_srgb) } else { dab.color };
    let size = dimensions(px);
    let x = (i % px.width as usize) as i32; let y = (i / px.width as usize) as i32;
    match stroke.tool {
        1 => {
            let mut sum = glam::Vec4::ZERO; let mut weight = 0.;
            let radius=stroke.blur_radius;
            let variance=-2.*(radius as f32/3.).powi(2);
            for v in (-radius).max(-y)..=radius.min(px.height as i32-1-y){
                for u in (-radius).max(-x)..=radius.min(px.width as i32-1-x){
                    let w=if stroke.gaussian {((u as f32*u as f32+v as f32*v as f32)/variance).exp()}else{1.};
                    sum+=premultiplied(row(px,(y+v) as usize*px.width as usize+(x+u) as usize))*w;
                    weight+=w;
                }
            }
            blur_color(row(px,i),sum/weight,dab,stroke)
        }
        2 => (delta_uv != Vec2::ZERO).then(|| coord(px,(Vec2::new(x as f32+0.5,y as f32+0.5))/size-delta_uv))
            .flatten().map(|i| row(px,i)),
        3 => {
            let clone = clone?;
            let uv = Vec2::new(x as f32+0.5,y as f32+0.5)/size-stroke.clone_offset;
            coord(clone,uv).map(|i| row(clone,i))
        }
        5 => {
            let value=if dab.invert{1.-stroke.mask}else{stroke.mask};
            Some([value,value,value,1.])
        }
        _ => Some([r,g,b,1.]),
    }
}

fn paint_pixel(old:[f32;4],color:[f32;4],a:f32,stroke:&Stroke) -> [f32;4] {
    let lock=stroke.brush.flags&(1<<14)!=0||stroke.tool==1;
    if stroke.tool==2{return straight(premultiplied(old).lerp(premultiplied(color),a.clamp(0.,1.)));}
    let mode=if stroke.tool==1{0}else{stroke.blend};
    let a = (a*color[3]).clamp(0.,1.);
    if !lock && mode==0 {
        let alpha = a+old[3]*(1.-a);
        if alpha == 0. { return old; }
        return std::array::from_fn(|c| if c==3 {alpha} else {(color[c]*a+old[c]*old[3]*(1.-a))/alpha});
    }
    blend(old,color,a,mode,lock)
}

fn stroke_pixel(old:[f32;4],color:[f32;4],fade:f32,alpha:f32,stroke:&Stroke,
                mask:Option<&mut ([f32;4],f32)>) -> [f32;4] {
    if let Some((origin,previous))=mask{
        let keep=if stroke.brush.flags&(1<<13)!=0{1.}else{1.-fade};
        let a=(((*previous*keep+alpha*fade).clamp(0.,1.)*65535.).floor()/65535.).max(*previous);
        if a<=*previous{return old;}
        *previous=a;
        paint_pixel(*origin,color,a,stroke)
    }else{paint_pixel(old,color,alpha*fade,stroke)}
}

fn store(run:&mut Run<'_>,h:Handle,tile:Option<i64>,px:ImagePixels) -> Rna<()> {
    let bytes = if px.depth > 32 || run.engine.image_is_float(h) { px.encoded("OPEN_EXR")? }
        else { crate::native_assets_ops::image::encode_png(&px, 8).map_err(ShimError::value)? };
    run.engine.image_editor_store_pixels(h,tile,&bytes)?;
    run.engine.apidata_remember_pixels(h,tile.unwrap_or(0),None,px);
    Ok(())
}

fn fill_parameter(point:Vec2,start:Vec2,delta:Vec2,radial:bool)->f32{
    let d=delta.length_squared();
    if d<=f32::EPSILON{0.}else if radial{point.distance(start)/d.sqrt()}
    else{(point-start).dot(delta)/d}
}

fn fill_gradient(px:&mut ImagePixels,start:Vec2,end:Vec2,stroke:&Stroke,srgb:bool)->bool{
    if coord(px,start).is_none(){return false;}
    let size=dimensions(px);
    let start=start*size;
    let delta=end*size-start;
    let ramp=stroke.gradient.as_ref().unwrap();
    let mut changed=false;
    let width=px.width as usize;
    for (i,p) in px.rgba.chunks_exact_mut(4).enumerate(){
        let point=Vec2::new((i%width) as f32,(i/width) as f32);
        let mut c=ramp(fill_parameter(point,start,delta,stroke.radial_gradient));
        if srgb{for v in &mut c[..3]{*v=linear_to_srgb(*v);}}
        let old=[p[0],p[1],p[2],p[3]];
        let next=paint_pixel(old,c,stroke.brush.strength,stroke);
        if next!=old{p.copy_from_slice(&next);changed=true;}
    }
    changed
}

fn fill(px: &mut ImagePixels, start: Vec2, stroke: &Stroke, dab:Dab,srgb:bool,float:bool) -> bool {
    let Some(i) = coord(px,start) else { return false; };
    let reference=premultiplied(row(px,i));
    let count = px.rgba.len()/4;
    let width = px.width as usize;
    let mut pending = vec![i];
    let mut seen = vec![false;count];
    seen[i] = true;
    let threshold = 3.*stroke.threshold.powi(2);
    let color=pixel_color(px,i,stroke,dab,Vec2::ZERO,None,srgb).unwrap();
    let mut changed = false;
    while let Some(i) = pending.pop() {
        let before=row(px,i);
        let a=if float && stroke.blend==0 && dab.alpha>0. {
            // Bucket fill hands the unscaled source RGB to the float over operation.
            let alpha=dab.alpha.clamp(0.,1.);
            straight(premultiplied(before)*(1.-alpha)+Vec4::new(color[0],color[1],color[2],alpha))
        }else{paint_pixel(before,color,dab.alpha,stroke)};
        changed |= before!=a;
        px.rgba[4*i..4*i+4].copy_from_slice(&a);
        let x=i%width; let y=i/width;
        for yy in y.saturating_sub(1)..=(y+1).min(px.height as usize-1) {
            for xx in x.saturating_sub(1)..=(x+1).min(width-1) {
                let j = yy*width+xx;
                if seen[j] { continue; }
                seen[j] = true;
                if premultiplied(row(px,j)).distance_squared(reference)<=threshold {pending.push(j);}
            }
        }
    }
    changed
}

fn tile_origin(n: i64) -> Vec2 { Vec2::new(((n-1001)%10) as f32,((n-1001)/10) as f32) }
fn tiles(e:&NativeEngine,h:Handle) -> Rna<Vec<(Option<i64>,Vec2)>> {
    let v = e.value(h)?;
    Ok(if v.int("source")==6 { v.list("tiles").map(|t|t.int("tile_number")).map(|n|(Some(n),tile_origin(n))).collect() }
        else { vec![(None,Vec2::ZERO)] })
}

fn planar_falloff(stroke:&Stroke, center:Vec2, offset:Vec2, radius:f32) -> f32 {
    let samples = if stroke.antialias { ((1. / (radius * 0.20)) as u32).clamp(3, 16) } else { 1 };
    let radius = radius.max(0.5);
    let center = if samples > 1 { center } else if (radius * 2.) as u32 % 2 == 0 {
        center.round()
    } else {
        center.floor() + 0.5
    };
    let step = 1. / samples as f32;
    let mut sum = 0.;
    for j in 0..samples {
        for i in 0..samples {
            let at = offset + (Vec2::new(j as f32, i as f32) + 0.5) * step;
            let d = ((at.distance(center) / radius) * 1024.).floor() / 1024.;
            sum += stroke.brush.fade(d);
        }
    }
    ((sum * (65535. / (samples * samples) as f32)) as u16) as f32 / 65535.
}

fn planar_byte(value: [f32;4]) -> [f32;4] {
    value.map(|x| (x.clamp(0., 1.) * 255.).round() / 255.)
}

fn planar(run:&mut Run<'_>,t:&Targets,s:Handle,stroke:&Stroke) -> Rna<bool> {
    let Some(h) = image(run.engine,t,s) else { return Ok(false); };
    if !matches!(run.engine.value(h)?.int("source"),1|4|6) { return Ok(false); }
    run.engine.apidata_check_image_writable(h)?;
    let region=run.engine.value(t.region.ok_or_else(||ShimError::missing("no image editor region"))?)?;
    let viewport=Vec2::new(
        (region.int("winrct.xmax")-region.int("winrct.xmin")+1) as f32,
        (region.int("winrct.ymax")-region.int("winrct.ymin")+1) as f32,
    );
    let reference_size=uv::image_size(run.engine,t);
    // Image Paint uses the region's View2D, including its saved layout. The
    // serialized SpaceImage zoom can differ from the layout's actual zoom.
    let axes=uv::axes(run.engine,t);
    let fallback=if axes.is_err() {
        let space=run.engine.value(s)?;
        let aspect=run.engine.value(h)?;
        let size=reference_size*Vec2::new(1.,aspect.float("aspy")/aspect.float("aspx"));
        let scale=size*space.float("zoom");
        if !scale.is_finite() || scale.min_element()<=0. { return Err(axes.err().unwrap()); }
        let offset=Vec2::new(space.float("xof"),space.float("yof"));
        let center=size*0.5+offset+Vec2::splat(0.5-f32::EPSILON*10_000.);
        Some((center/size,scale.recip()))
    } else { None };
    let position=|p:Vec2| match &axes {
        Ok((x,y))=>Vec2::new(x.view(p.x),y.view(p.y)),
        Err(_)=>{let (center,unit)=fallback.unwrap();center+(p-viewport*0.5)*unit}
    };
    let screen=|p:Vec2| match &axes {
        Ok((x,y))=>Vec2::new(x.pixel(p.x),y.pixel(p.y)),
        Err(_)=>{let (center,unit)=fallback.unwrap();(p-center)/unit+viewport*0.5}
    };
    let clone = if stroke.tool == 3 { stroke.clone.map(|image|image_user_pixels(run,image,None,None)).transpose()? } else {None};
    if stroke.tool == 3 && clone.is_none() { return Ok(false); }
    let first = stroke.dabs[0];
    let mut edits = Vec::new();
    let mut changes = Vec::new();
    let mut canvas_dirty = false;
    let mut base_size = None;
    for (tile,offset) in tiles(run.engine,h)? {
        let image = image_user_pixels(run,h,None,tile)?;
        let size = dimensions(&image);
        let first_size = *base_size.get_or_insert(size);
        let radius_scale = ((size.x * size.y) / (first_size.x * first_size.y)).sqrt();
        let intersects = |dab:&Dab| {
            let c = position(dab.center)-offset;
            let ext = Vec2::splat(dab.radius * radius_scale + 3.) / size;
            c.x+ext.x>=0. && c.y+ext.y>=0. && c.x-ext.x<=1. && c.y-ext.y<=1.
        };
        if !stroke.dabs.iter().any(intersects) { continue; }
        let byte = image.depth <= 32;
        let mut px = run.engine.apidata_take_pixels(image);
        let retain_rows = byte && stroke.tool != 4 && !run.engine.image_is_float(h);
        let solid = if retain_rows && run.engine.apidata_is_unpainted_solid(h,tile)? { Some(row(&px,0)) } else { None };
        let mut changed_rows = retain_rows.then(|| vec![false; px.height as usize]);
        let (width, height) = (px.width as usize, px.height as usize);
        let mut bounds = [width, height, 0, 0];
        let srgb=image_is_srgb(run.engine,h,&px);
        let mut dirty=false;
        let mut masks=HashMap::new();
        if stroke.tool==4 {
            let start=position(first.center)-offset;
            dirty=if stroke.gradient.is_some(){
                fill_gradient(&mut px,start,position(stroke.dabs.last().unwrap().center)-offset,stroke,srgb)
            }else{
                let float=px.depth>32 || run.engine.image_is_float(h);
                fill(&mut px,start,stroke,first,srgb,float)
            };
        }
        else { for (index,&dab) in stroke.dabs.iter().enumerate() {
            if !intersects(&dab) || dab.radius<=0. {continue;}
            let center= (position(dab.center)-offset) * size;
            let radius = dab.radius * radius_scale;
            let diameter = (radius * 2.) as u32 + 4;
            let corner = center.floor() - (diameter / 2) as f32;
            let min = corner.max(Vec2::ZERO);
            let max = (corner + diameter as f32).min(size);
            if min.x >= max.x || min.y >= max.y { continue; }
            canvas_dirty = true;
            let textures=stroke.texture_dabs(dab,index,viewport);
            let delta=position(dab.center)-position(dab.center-dab.delta);
            changes.clear();
            for y in min.y as usize..max.y as usize { for x in min.x as usize..max.x as usize {
                let pixel = Vec2::new(x as f32, y as f32);
                let p=(pixel+0.5)/size;
                let fade=planar_falloff(stroke,center-corner,pixel-corner,radius);
                if fade<=0. {continue;}
                let i=y*px.width as usize+x;
                let Some(mut color)=pixel_color(&px,i,stroke,dab,delta,clone.as_deref(),srgb)else{continue;};
                let (tex,mask)=stroke.shade(&textures,screen(p+offset),(p+offset).extend(0.),dab.pressure);
                if stroke.tool==0 {for c in 0..3 {color[c]*=tex[c];}}
                let old=row(&px,i);
                let state=stroke.opacity_masking.then(||masks.entry(i).or_insert((old,0.)));
                let after=if byte {
                    let alpha = dab.alpha * tex.w * mask;
                    let (origin, opacity) = if let Some((origin, previous)) = state {
                        let add = alpha * fade;
                        let keep = if stroke.brush.flags & (1 << 13) != 0 { 1. } else { 1. - fade };
                        let next = (*previous * keep + add).clamp(0., 1.);
                        if next <= *previous { continue; }
                        *previous = (next * 65535.).floor() / 65535.;
                        (*origin, next)
                    } else { (old, alpha * fade) };
                    planar_byte(paint_pixel(origin, planar_byte(color), (opacity * 255.).round() / 255., stroke))
                } else {
                    stroke_pixel(old,color,fade,dab.alpha*tex.w*mask,stroke,state)
                };
                if after!=old{changes.push((i,after));}
            }}
            dirty|=!changes.is_empty();
            for (i,rgba) in changes.drain(..) {
                px.rgba[4*i..4*i+4].copy_from_slice(&rgba);
                if let Some(rows) = &mut changed_rows {
                    let (x,y) = (i%width,i/width);
                    rows[y] = true;
                    bounds = [bounds[0].min(x), bounds[1].min(y), bounds[2].max(x+1), bounds[3].max(y+1)];
                }
            }
        }}
        if dirty {
            edits.push((tile,px,changed_rows,bounds,solid));
        }
    }
    if edits.is_empty() && canvas_dirty {
        run.engine.image_mark_painted(h, false);
    } else {
        for (tile,px,rows,bounds,solid) in edits {
            if let Some(rows) = rows {
                run.engine.apidata_store_paint_rows(h,tile,px,&rows,bounds,solid)?;
            } else {
                store(run,h,tile,px)?;
            }
        }
    }
    Ok(true)
}

type Target=(Handle,Option<i64>);

#[derive(Clone,Copy)]
struct TexelHit {
    screen:Vec2,
    position:Vec3,
    mask:f32,
    clone_source:Option<(Handle,Vec2)>,
}

struct ScreenSampler<'a>{
    triangles:&'a [uv::Triangle],
    size:Vec2,
    width:usize,
    bins:Vec<Vec<usize>>,
    backface:bool,
}

impl<'a> ScreenSampler<'a>{
    const CELL:f32=32.;
    fn new(triangles:&'a[uv::Triangle],size:Vec2,backface:bool)->Self{
        let [width,height]=(size/Self::CELL).ceil().to_array().map(|v|v as usize);
        let mut bins=vec![Vec::new();width*height];
        for (i,t) in triangles.iter().enumerate(){
            let clip=t.corners.map(|v|v.clip);
            if clip.iter().all(|c|c.w<=0.){continue;}
            let (lo,hi)=if clip.iter().any(|c|c.w<=0.){(Vec2::ZERO,size)}else{
                let p=clip.map(|c|(c.truncate().truncate()/c.w*0.5+0.5)*size);
                (p[0].min(p[1]).min(p[2]),p[0].max(p[1]).max(p[2]))
            };
            if hi.x<0.||hi.y<0.||lo.x>=size.x||lo.y>=size.y{continue;}
            let [x0,y0]=(lo/Self::CELL).max(Vec2::ZERO).to_array().map(|v|v as usize);
            let [x1,y1]=(hi/Self::CELL).to_array().map(|v|v as usize);
            for y in y0..=y1.min(height-1){
                for x in x0..=x1.min(width-1){bins[y*width+x].push(i);}
            }
        }
        Self{triangles,size,width,bins,backface}
    }

    fn source(&self,p:Vec2)->Option<(Handle,Vec2)>{
        if p.x<0.||p.x>=self.size.x||p.y<0.||p.y>=self.size.y{return None;}
        let [x,y]=(p/Self::CELL).to_array().map(|v|v as usize);
        let ndc=p/self.size*2.-Vec2::ONE;
        let mut best_depth=1.;
        let mut best=None;
        for &i in self.bins.get(y*self.width+x)?{
            let t=self.triangles[i];
            let clip=t.corners.map(|v|v.clip);
            let [a,b,c]=clip.map(|q|q.truncate().truncate()-ndc*q.w);
            let weights=Vec3::new(b.perp_dot(c),c.perp_dot(a),a.perp_dot(b));
            let sum=weights.element_sum();
            if sum==0.||(!self.backface&&sum<0.){continue;}
            let w=weights/sum;
            if w.min_element() < -1e-6{continue;}
            let q=clip[0]*w.x+clip[1]*w.y+clip[2]*w.z;
            if q.w<=0.{continue;}
            let depth=q.z/q.w;
            if depth < -1.||depth>=best_depth{continue;}
            best_depth=depth;
            best=t.image.map(|image|(image,t.corners[0].uv*w.x+t.corners[1].uv*w.y+t.corners[2].uv*w.z));
        }
        best
    }
}

fn material_clone(e:&NativeEngine,h:Handle)->Option<(Handle,String)>{
    fn visit<'a>(tree:ba_blend::Value<'a>,index:&mut usize)->Option<(ba_blend::Value<'a>,ba_blend::Value<'a>)>{
        for node in tree.list("nodes"){
            if node.string("idname")=="ShaderNodeTexImage"&&node.ptr("id")!=0 {
                if *index==0{return Some((tree,node));}
                *index-=1;
            }else if node.string("idname")=="ShaderNodeGroup"&&let Some(group)=node.follow("id"){
                if let Some(pick)=visit(group,index){return Some(pick);}
            }
        }
        None
    }
    let material=e.value(h).ok()?;
    let mut index=material.int("paint_clone_slot").max(0) as usize;
    if index==material.int("paint_active_slot") as usize{return None;}
    let (tree,node)=visit(material.follow("nodetree")?,&mut index)?;
    let image=e.find(Kind::Image,node.follow("id")?.id_name()).ok()?;
    let uv=tree.list("links").filter(|l|l.ptr("tonode")==node.old())
        .find_map(|l|l.follow("fromnode").filter(|n|n.string("idname")=="ShaderNodeUVMap"))
        .and_then(|n|n.follow("storage")).map_or("",|p|p.string("uv_map"));
    Some((image,uv.to_owned()))
}

struct Projected {
    // The same texel can belong to multiple UV islands.
    hits: HashMap<usize,(TexelHit,Vec<TexelHit>)>,
    hit_index: Option<(Vec<usize>, ba_sculpt::PointIndex)>,
    covered: Vec<u64>,
    bleed: HashMap<usize,(f32,TexelHit)>,
    opacity:HashMap<usize,([f32;4],f32)>,
    srgb:bool,
    dirty:bool,
}

impl Projected {
    fn new(count:usize,bleed:bool,srgb:bool)->Self {
        Self {hits:HashMap::new(),hit_index:None,covered:if bleed{vec![0;count.div_ceil(64)]}else{Vec::new()},
            bleed:HashMap::new(),opacity:HashMap::new(),srgb,dirty:false}
    }

    fn covered(&self,index:usize)->bool { self.covered.get(index/64).is_some_and(|&bits|bits&(1<<(index%64))!=0) }

    fn index_hits(&mut self) {
        let mut order = Vec::with_capacity(self.hits.len());
        let mut bounds = Vec::with_capacity(self.hits.len());
        for (&i, (first, others)) in &self.hits {
            let (min, max) = others.iter().fold((first.screen, first.screen), |(min, max), hit| {
                (min.min(hit.screen), max.max(hit.screen))
            });
            order.push(i);
            bounds.push((min.extend(0.), max.extend(0.)));
        }
        self.hit_index = Some((order, ba_sculpt::PointIndex::from_bounds(bounds.len(), |i| bounds[i])));
    }

    fn add(&mut self,index:usize,hit:TexelHit) {
        match self.hits.entry(index){
            Entry::Vacant(entry)=>{entry.insert((hit,Vec::new()));}
            Entry::Occupied(mut entry)=>entry.get_mut().1.push(hit),
        }
    }
}

fn sample_projected(
    run:&Run<'_>,images:&HashMap<Target,(ImagePixels,Projected)>,
    sources:&mut HashMap<Target,Arc<ImagePixels>>,src:(Handle,Vec2),srgb:bool,
)->Rna<Option<[f32;4]>>{
    let (h,uv)=src;
    let origin=uv.floor();
    let tiled=run.engine.value(h)?.int("source")==6;
    if tiled&&(origin.x<0.||origin.x>=10.||origin.y<0.){return Ok(None);}
    let tile=tiled.then(||1001+origin.x as i64+10*origin.y as i64);
    let key=(h,tile);
    let (px,source_srgb)=if let Some((px,proj))=images.get(&key){(px,proj.srgb)}else{
        let p=match sources.entry(key){
            Entry::Occupied(slot)=>slot.into_mut(),
            Entry::Vacant(slot)=>{
                if tile.is_some_and(|n|!run.engine.value(h).is_ok_and(|v|v.list("tiles").any(|tile|tile.int("tile_number")==n))){
                    return Ok(None);
                }
                slot.insert(image_user_pixels(run,h,None,tile)?)
            }
        };
        (&**p,image_is_srgb(run.engine,h,p))
    };
    let mut c=uv::sample(px,uv-origin);
    if source_srgb!=srgb{
        for v in &mut c[..3]{*v=if srgb{linear_to_srgb(*v)}else{srgb_to_linear(*v)};}
    }
    Ok(Some(c))
}

fn projected(run:&mut Run<'_>,t:&Targets,stroke:&Stroke) -> Rna<bool> {
    let view = Viewport::from_context(run.engine,t)?;
    let camera = uv::Camera::from_view(view);
    let ob = object(run.engine,t)?;
    let local_from_camera=(view.view*Mat4::from_cols_array(&run.engine.object_world_matrix(ob)?)).inverse();
    let scene = t.scene(run.engine)?;
    let ts = run.engine.value(scene)?.follow("toolsettings").and_then(|v|v.field("imapaint"));
    let flags = ts.map_or(0,|s|s.int("flag"));
    let layer_clone=stroke.tool==3 && flags&128!=0;
    let use_depth=stroke.tool!=4 && flags&16==0;
    let use_cull=stroke.tool!=4 && flags&32==0;
    let material_mode=ts.is_none_or(|s|s.int("mode")!=1);
    let cavity = ts.is_some_and(|v|v.int("paint.flags")&8!=0);
    let cavity_curve=ts.and_then(|v|v.follow("paint.cavity_curve")).and_then(ba_core::blend_bridge::paint_cavity_curve);
    let bleed=ts.map_or(0.,|v|v.int("seam_bleed").max(0) as f32);
    let angle=ts.map_or(80.,|v|v.int("normal_angle") as f32);
    let (inner,outer)=(angle.to_radians(),((angle+90.)*0.5).to_radians());
    let stencil_image=run.engine.ptr(scene,"tool_settings")?
        .map(|settings|run.engine.ptr(settings,"image_paint.stencil_image")).transpose()?.flatten();
    let stencil=if flags & 256 !=0 && stroke.tool!=5 {stencil_image.map(|i|image_user_pixels(run,i,None,None)).transpose()?}else{None};
    let face_mask=run.engine.value(ob)?.follow("data").is_some_and(|m|m.int("editflag")&8!=0);
    let canvas=if stroke.tool==5 {stencil_image}else{uv::projection_canvas(run.engine,scene)?};
    if stroke.tool==5 && canvas.is_none() {return Ok(false);}
    let tris=uv::triangle_list(run.engine,ob,camera,canvas,face_mask,cavity,bleed>0.)?;
    let clone_columns=if layer_clone{run.engine.object_polygon_columns(ob,true,&mut Vec::new(),None)?}else{None};
    let mesh=run.engine.value(ob)?.follow("data").ok_or_else(||ShimError::missing("mesh data"))?;
    let clone_name=mesh.string("clone_uv_map_attribute");
    let clone_offset=if stroke.tool==3&&!layer_clone{
        let cursor=Vec3::from(run.engine.value(scene)?.floats("cursor.location"));
        let Some(p)=view.project(cursor)else{return Ok(false);};
        stroke.dabs[0].center-p
    }else{Vec2::ZERO};
    if !tris.iter().any(|t|t.image.is_some()) {return Ok(false);}
    let screen_size=[view.size.x as u32,view.size.y as u32];
    if screen_size.contains(&0) {return Ok(false);}
    let mut depth=if use_depth {vec![(f32::INFINITY,usize::MAX);screen_size[0] as usize*screen_size[1] as usize]}else{Vec::new()};
    if !depth.is_empty() {
        let mut clip=[Vec::with_capacity(9),Vec::with_capacity(9)];
        for &tri in &tris { uv::raster_screen(tri,screen_size,&mut clip,|i,z,_|if z<depth[i].0{depth[i]=(z,tri.face)}); }
    }
    let mut images=HashMap::<Target,(ImagePixels,Projected)>::new();
    let mut layers=HashMap::<Handle,Vec<(Option<i64>,Vec2)>>::new();
    let mut clones=HashMap::new();
    for &tri in &tris {
        let Some(h)=tri.image else {continue;};
        let coords=tri.corners.map(|c|if stroke.tool==5 {c.stencil}else{c.uv});
        let sc=tri.corners.map(|c|c.clip.truncate().truncate()/c.clip.w);
        if use_cull && (sc[1]-sc[0]).perp_dot(sc[2]-sc[0])<=0. {continue;}
        let clone_map=if let Some(read)=&clone_columns{
            let (source,name)=if material_mode{
                let Some(material)=tri.material else{continue;};
                let Some((image,name))=clones.entry(material).or_insert_with(||material_clone(run.engine,material))else{continue;};
                (*image,name.as_str())
            }else{
                let Some(image)=stroke.clone.filter(|&image|image!=h)else{continue;};
                (image,clone_name)
            };
            let uv=read.mesh.uv_map(name).map_or(read.mesh.uvs.as_ref(),|layer|layer.values.as_ref());
            let values=tri.corner_indices.map(|i|uv.get(i).copied());
            let [Some(a),Some(b),Some(c)]=values else{continue;};
            Some((source,[Vec2::from(a),b.into(),c.into()]))
        }else{None};
        if let Entry::Vacant(entry)=layers.entry(h) {
            if run.engine.apidata_check_image_writable(h).is_err() || !matches!(run.engine.value(h)?.int("source"),1|4|6) {entry.insert(Vec::new());}
            else {entry.insert(tiles(run.engine,h)?);}
        }
        for &(tile,origin) in &layers[&h] {
            let offset=if tile.is_none(){coords[0].floor()}else{origin};
            if (0..2).any(|a|coords.iter().all(|p|p[a]<offset[a]) || coords.iter().all(|p|p[a]>offset[a]+1.)) {continue;}
            let (px,dest)=match images.entry((h,tile)) {
                Entry::Occupied(v)=>v.into_mut(),
                Entry::Vacant(v)=>{
                    let px=Arc::unwrap_or_clone(image_user_pixels(run,h,None,tile)?);
                    let coverage=Projected::new(px.rgba.len()/4,bleed>0.,image_is_srgb(run.engine,h,&px));
                    v.insert((px,coverage))
                }
            };
            let points=coords.map(|p|(p-offset)*dimensions(px));
            let locate=|w:[f32;3]| {
                let [a,b,c]=tri.corners;
                let p=a.clip*w[0]+b.clip*w[1]+c.clip*w[2];
                if p.w<=0. {return None;}
                let p=p.truncate()/p.w;
                if p.abs().max_element()>1. {return None;}
                let at=(p.truncate()*0.5+0.5)*view.size;
                if use_depth {
                    let i=(at.y as usize).min(screen_size[1] as usize-1)*screen_size[0] as usize+(at.x as usize).min(screen_size[0] as usize-1);
                    if depth[i].1!=tri.face && p.z>depth[i].0+1e-4 {return None;}
                }
                let mut mask=1.;
                if cavity { let value=a.cavity*w[0]+b.cavity*w[1]+c.cavity*w[2];
                    mask*=cavity_curve.as_ref().map_or(value,|f|f(value)).clamp(0.,1.); }
                if let Some(stencil)=stencil.as_deref() {
                    let p=a.stencil*w[0]+b.stencil*w[1]+c.stencil*w[2];
                    let [r,g,b,a]=uv::sample(stencil,p-p.floor());
                    let v=(r+g+b)*a/3.; mask*=if flags&512==0 {1.-v}else{v};
                }
                if stroke.tool!=4 && flags & 64==0 && outer>inner {
                    let n=(a.normal*w[0]+b.normal*w[1]+c.normal*w[2]).normalize_or_zero();
                    let eye=if camera.ortho {Vec3::Z}else{-(a.camera_pos*w[0]+b.camera_pos*w[1]+c.camera_pos*w[2]).normalize_or_zero()};
                    let mut cos=n.dot(eye); if flags&32!=0 {cos=cos.abs();}
                    if cos<=outer.cos(){return None;}
                    if cos<inner.cos(){mask*=(outer-cos.acos())/(outer-inner);}
                }
                (mask>0. && (stroke.tool==4 || stroke.dabs.iter().any(|d|at.distance_squared(d.center)<d.radius*d.radius))).then(||TexelHit{
                    screen:at,mask,clone_source:clone_map.map(|(src,[a,b,c])|(src,a*w[0]+b*w[1]+c*w[2])),
                    position:if stroke.texture.is_some()||stroke.mask_texture.is_some() {
                        local_from_camera.transform_point3(a.camera_pos*w[0]+b.camera_pos*w[1]+c.camera_pos*w[2])
                    }else{Vec3::ZERO},
                })
            };
            uv::raster(points,[px.width,px.height],|i,w| {
                if let Some(bits)=dest.covered.get_mut(i/64){*bits|=1<<(i%64);}
                if let Some(p)=locate(w){dest.add(i,p);}
            });
            if bleed>0. {
                uv::raster_bleed(points,tri.seams,[px.width,px.height],bleed,|i,d,w| {
                    if !dest.covered(i) && dest.bleed.get(&i).is_none_or(|v|d<v.0)
                        && let Some(p)=locate(w) {dest.bleed.insert(i,(d,p));}
                });
            }
        }
    }
    let screen=(matches!(stroke.tool,1|2)||stroke.tool==3&&!layer_clone)
        .then(||ScreenSampler::new(&tris,view.size,!use_cull));
    let mut sources=HashMap::new();
    let mut clone_colors=HashMap::new();
    for (_,proj) in images.values_mut(){
        for (i,(_,hit)) in std::mem::take(&mut proj.bleed){if !proj.covered(i){proj.add(i,hit);}}
        if stroke.tool!=4 && stroke.dabs.len()>1 && proj.hits.len()>32 {proj.index_hits();}
    }
    let mut dab_hits=Vec::new();
    let mut candidates=Vec::new();
    let dabs=if stroke.tool==4{&stroke.dabs[..1]}else{stroke.dabs.as_slice()};
    for (index,&dab) in dabs.iter().enumerate(){
        if dab.alpha<=0.||stroke.tool!=4&&dab.radius<=0.||stroke.tool==2&&dab.delta==Vec2::ZERO{continue;}
        let textures=stroke.texture_dabs(dab,index,view.size);
        for (&key,(px,proj)) in &images{
            candidates.clear();
            let (order, all) = if let Some((order, index)) = &proj.hit_index {
                index.candidates(dab.center.extend(0.), dab.radius, None, &mut candidates);
                (order.as_slice(), None)
            } else {
                (&[][..], Some(proj.hits.iter()))
            };
            let selected = candidates.iter().map(|&j| {
                let i = &order[j];
                (i, &proj.hits[i])
            });
            for (&i,(first,others)) in all.into_iter().flatten().chain(selected){
                let mut best=(0.,0.,Vec4::ONE,first);
                for hit in std::iter::once(first).chain(others){
                    let fade=if stroke.tool==4{1.}else{stroke.brush.fade(hit.screen.distance(dab.center)/dab.radius)};
                    if fade<=0.{continue;}
                    let (tex,mask)=if stroke.tool==4{(Vec4::ONE,1.)}
                        else{stroke.shade(&textures,hit.screen,hit.position,dab.pressure)};
                    let custom=hit.mask*tex.w*mask;
                    if custom*fade>best.0*best.1{best=(fade,custom,tex,hit);}
                }
                let (fade,custom,tex,hit)=best;
                if fade<=0.{continue;}
                let color=match stroke.tool{
                    1=>{
                        let screen=screen.as_ref().unwrap();
                        let mut sum=Vec4::ZERO;
                        let mut count=0.;
                        for offset in [Vec2::new(-1.,-1.),Vec2::new(-1.,1.),Vec2::new(1.,-1.),Vec2::new(1.,1.)]{
                            if let Some(src)=screen.source(hit.screen+offset)
                                && let Some(c)=sample_projected(run,&images,&mut sources,src,proj.srgb)?{
                                sum+=premultiplied(c);
                                count+=1.;
                            }
                        }
                        if count>0.{blur_color(row(px,i),sum/count,dab,stroke)}else{None}
                    }
                    2=>{
                        let screen=screen.as_ref().unwrap();
                        if let Some(src)=screen.source(hit.screen-dab.delta){
                            sample_projected(run,&images,&mut sources,src,proj.srgb)?
                        }else{None}
                    }
                    3=>{
                        let id=(key,i,hit.screen.x.to_bits(),hit.screen.y.to_bits());
                        if let Some(&c)=clone_colors.get(&id){c}else{
                            let src=if layer_clone{hit.clone_source}
                                else{screen.as_ref().and_then(|s|s.source(hit.screen-clone_offset))};
                            let c=if let Some(src)=src{
                                sample_projected(run,&images,&mut sources,src,proj.srgb)?
                            }else{None};
                            clone_colors.insert(id,c);
                            c
                        }
                    }
                    4 if stroke.gradient.is_some()=>{
                        let delta=stroke.dabs.last().unwrap().center-dab.center;
                        let mut c=stroke.gradient.as_ref().unwrap()(fill_parameter(hit.screen,dab.center,delta,stroke.radial_gradient));
                        if proj.srgb{for v in &mut c[..3]{*v=linear_to_srgb(*v);}}
                        Some(c)
                    }
                    _=>{
                        let mut d=dab;
                        if stroke.tool==5&&flags&512!=0{d.invert=!d.invert;}
                        pixel_color(px,i,stroke,d,Vec2::ZERO,None,proj.srgb)
                    }
                };
                let Some(mut color)=color else{continue;};
                if stroke.tool==0{for c in 0..3{color[c]*=tex[c];}}
                dab_hits.push((key,i,color,fade,custom*dab.alpha));
            }
        }
        for (key,i,color,fade,alpha) in dab_hits.drain(..){
            let (px,proj)=images.get_mut(&key).unwrap();
            let old=row(px,i);
            let mask=stroke.opacity_masking.then(||proj.opacity.entry(i).or_insert((old,0.)));
            let c=stroke_pixel(old,color,fade,alpha,stroke,mask);
            if c!=old{
                px.rgba[4*i..4*i+4].copy_from_slice(&c);
                proj.dirty=true;
            }
        }
    }
    for ((h,tile),(px,proj)) in images{
        if proj.dirty{store(run,h,tile,px)?;}
    }
    Ok(true)
}

pub(super) fn run(run:&mut Run<'_>,k:&Keywords,t:&Targets,_:&mut Vec<String>) -> Status {
    let stroke=build(run.engine,k,t)?;
    if stroke.dabs.is_empty() {return Ok(if t.invoked(){"CANCELLED"}else{"FINISHED"});}
    let ok=if let Some(space)=uv::space(run.engine,t){planar(run,t,space,&stroke)?}else{projected(run,t,&stroke)?};
    Ok(if ok {"FINISHED"}else{"CANCELLED"})
}
