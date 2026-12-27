use super::*;
use super::color_paint::{srgb_to_linear,window};
use super::super::{uv_image as uv,viewport::Viewport};
use crate::native_script_ops::rna::render::image_user_pixels;
use ba_blend::mesh::MeshDomain;
use glam::{Vec2,Vec3};

pub(super) fn poll(e:&NativeEngine,t:&Targets,op:&str)->bool {
    image_paint::poll(e,t,op) || color_paint::poll(e,t,op) || window(e,t)
        && t.area_space(e).is_some_and(|(space,_)|space==1)
        && t.active(e).and_then(|h|e.value(h).ok()).is_some_and(|o|matches!(o.int("mode"),2|256|2048)
            || o.int("mode")==4 && super::super::paint_edit::has_faces(o))
}

fn texture_sample(run:&Run<'_>,h:Handle,tile:Option<i64>,uv:Vec2,point:bool) -> Rna<Option<Vec3>> {
    let pixels=image_user_pixels(run,h,None,tile)?;
    let [r,g,b,a]=if point {
        if !(0. ..1.).contains(&uv.x) || !(0. ..1.).contains(&uv.y){return Ok(None);}
        let i=(uv.y*pixels.height as f32) as usize*pixels.width as usize+(uv.x*pixels.width as f32) as usize;
        pixels.rgba[4*i..4*i+4].try_into().unwrap()
    }else{uv::sample(&pixels,uv)};
    let color=Vec3::new(r,g,b);
    let colorspace=run.engine.value(h)?.string("colorspace_settings.name");
    Ok(Some(if run.engine.image_is_float(h){if point{color}else{color*a}}
        else if matches!(colorspace,"Non-Color"|"Raw"){color}
        else{Vec3::from(color.to_array().map(srgb_to_linear))}))
}

fn choose_tile(e:&NativeEngine,h:Handle,uv:Vec2)->Rna<Option<(Option<i64>,Vec2)>> {
    let image=e.value(h)?;
    if image.int("source")!=6{return Ok(Some((None,uv)));}
    let p=uv.floor();
    if p.x<0. || p.x>=10. || p.y<0.{return Ok(None);}
    let tile=1001+p.x as i64+10*p.y as i64;
    Ok(image.list("tiles").any(|v|v.int("tile_number")==tile).then_some((Some(tile),uv-p)))
}

fn mesh_sample(run:&mut Run<'_>,ob:Handle,t:&Targets,point:Vec2,reports:&mut Vec<String>)->Rna<Option<Vec3>> {
    let e=&mut *run.engine;
    let view=gesture::View::from_context(e,t,ob)?;
    let Some((from,to))=view.ray(point)else{return Ok(None);};
    let mesh=e.mesh_read(ob)?;
    let color=e.value(ob)?.follow("data").map(|m|m.string("active_color_attribute")).unwrap_or_default();
    let Some(col)=mesh.colors.iter().find(|c|c.name==color)else{return Ok(None);};
    let (vert,face)=if let Some(evaluated)=super::super::paint_edit::paint_cage(e,ob,reports)?{
        let dir=to-from;
        let (ok,p,_,face)=e.object_ray_cast(ob,from.into(),dir.into(),dir.length())?;
        let p=Vec3::from(p);
        if !ok||view.clips(p){return Ok(None);}
        let face=face as usize;
        let shape=&evaluated.mesh;
        let Some(span)=shape.face_offsets.get(face..=face+1)else{return Ok(None);};
        let positions=&shape.positions;
        let nearest=shape.corner_verts[span[0] as usize..span[1] as usize].iter().map(|&v|v as usize)
            .min_by(|&a,&b|p.distance_squared(positions[a].into()).total_cmp(&p.distance_squared(positions[b].into())));
        let source=evaluated.paint_source(&mesh);
        let Some(vert)=nearest.and_then(|v|source.point(v))else{return Ok(None);};
        let Some(face)=source.face(face)else{return Ok(None);};
        (vert,face)
    }else{
        let Some(hit)=e.sculpt_surface_elements(ob,from,to,|p|!view.clips(p))?else{return Ok(None);};
        hit
    };
    let index=if col.domain==MeshDomain::Point {Some(vert)} else if col.domain==MeshDomain::Corner {
        let span=mesh.face_offsets.get(face..=face+1).map(|a|a[0] as usize..a[1] as usize);
        span.and_then(|mut r|r.find(|&i|mesh.corner_verts[i] as usize==vert))
    } else {None};
    Ok(index.and_then(|i|col.values.get(i)).map(|&[r,g,b,_]|Vec3::new(r,g,b)))
}

fn projected_sample(run:&Run<'_>,ob:Handle,scene:Handle,view:Viewport,point:Vec2)->Rna<Option<Vec3>> {
    let camera=uv::Camera::from_view(view);
    let canvas=uv::projection_canvas(run.engine,scene)?;
    let triangles=uv::triangle_list(run.engine,ob,camera,canvas,false,false,false)?;
    let p=point/view.size*2.-Vec2::ONE;
    let mut best=None;
    let mut best_depth=1.;
    for triangle in triangles {
        let clip=triangle.corners.map(|c|c.clip);
        if clip.iter().any(|c|c.w<=0.){continue;}
        let [a,b,c]=clip.map(|c|c.truncate()/c.w);
        let v=b.truncate()-a.truncate();let w=c.truncate()-a.truncate();
        let d=v.perp_dot(w);
        if d.abs()<f32::EPSILON{continue;}
        let q=p-a.truncate();
        let beta=q.perp_dot(w)/d; let gamma=v.perp_dot(q)/d; let alpha=1.-beta-gamma;
        if alpha<0. || beta<0. || gamma<0.{continue;}
        let depth=alpha*a.z+beta*b.z+gamma*c.z;
        if depth < -1. || depth>=best_depth {continue;}
        best_depth=depth;
        let w=[alpha/clip[0].w,beta/clip[1].w,gamma/clip[2].w];
        best=triangle.image.map(|h|(h, (triangle.corners[0].uv*w[0]+triangle.corners[1].uv*w[1]+triangle.corners[2].uv*w[2])/w.iter().sum::<f32>()));
    }
    let Some((h,p))=best else{return Ok(None);};
    let Some((tile,p))=choose_tile(run.engine,h,p)?else{return Ok(None);};
    texture_sample(run,h,tile,p-p.floor(),false)
}

pub(super) fn run(run:&mut Run<'_>,k:&Keywords,t:&Targets,reports:&mut Vec<String>)->Status {
    let scene=t.scene(run.engine)?;
    let slot=brush::paint_slot(run.engine,t);
    let brush=brush::brush(run.engine,t)?;
    let merged=operator_bool(k,"merged",false)?;
    let palette=operator_bool(k,"palette",false)?;
    let mut point=Vec2::ZERO;
    if let Some(loc)=k.get("location") {
        let loc=loc.as_array().filter(|v|v.len()==2).ok_or_else(||ShimError::value("location expects two integers"))?;
        point=Vec2::new(loc[0].as_i64().ok_or_else(||ShimError::value("invalid location"))?.max(0) as f32,
            loc[1].as_i64().ok_or_else(||ShimError::value("invalid location"))?.max(0) as f32);
    }
    if t.invoked() && let Some(p)=filters::event_points(t)?.last(){point=*p;}
    let color=if let Some(space)=uv::space(run.engine,t) {
        let (x,y)=uv::axes(run.engine,t)?;
        let p=Vec2::new(x.view(point.x),y.view(point.y));
        let image=t.member("edit_image").or(t.image).or(run.engine.ptr(space,"image")?);
        if let Some(h)=image && let Some((tile,p))=choose_tile(run.engine,h,p)?{texture_sample(run,h,tile,p,true)?}else{None}
    }else{
        let view=Viewport::from_context(run.engine,t)?;
        let ob=t.active(run.engine);
        let point=point.clamp(Vec2::ZERO,(view.size-Vec2::ONE).max(Vec2::ZERO));
        let mut col=None;
        if !merged && let Some(ob)=ob {
            if matches!(slot,"vpaint"|"sculpt") {
                let value=run.engine.value(ob)?;
                if value.follow("data").is_some_and(|m|m.int("flag")&(1<<10)!=0)
                    || value.list("modifiers").any(|m|m.int("type")==29&&m.int("mode")&1!=0) {
                    reports.push("Not supported in dynamic topology or multiresolution mode".into());
                    return Ok("CANCELLED");
                }
                col=mesh_sample(run,ob,t,point,reports)?;
            }else if slot=="imapaint"{col=projected_sample(run,ob,scene,view,point)?;}
        }
        if col.is_none() {
            let kind=t.area_space(run.engine).and_then(|(_,s)|run.engine.value(s).ok()).map_or(3,|v|v.int("shading.type"));
            let frame=uv::render_snapshot(run,uv::Camera::from_view(view),[view.size.x as u32,view.size.y as u32],kind)?;
            let color=uv::sample(&frame,(point+Vec2::splat(0.5))/view.size);
            col=Some(Vec3::from([color[0],color[1],color[2]].map(srgb_to_linear)));
        }
        col
    };
    let Some(color)=color else{return Ok("CANCELLED");};
    Ok(if run.engine.paint_sample_brush_color(scene,slot,brush,color.to_array(),palette)?{"FINISHED"}else{"CANCELLED"})
}
