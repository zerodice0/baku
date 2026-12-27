use super::*;
use ba_blend::{hair::{curve,kdtree::KdTree3}, mesh::Mesh};
use ba_core::dom::geom::bvh::{RayHit, TriBvh};
use ba_sculpt::{accumulate_lengths, brush_entry, constrain_segments, CurveResample, segment_distance,
    segment_factor, segment_pair, symmetric_signs};
use glam::{Mat4, Quat, Vec2, Vec3};
use super::super::blender_random::BlenderRandom;

#[derive(Clone, Copy)]
pub(super) struct Dab { pub mouse: Vec2, pub pressure: f32 }

#[derive(Clone, Copy)]
struct Root { pos: Vec3, normal: Vec3, uv: Vec2 }
struct AddedCurve {
    points: Vec<Vec3>,
    uv: Vec2,
    radii: Option<Vec<f32>>,
    resolution: i32,
    evaluated_root: Vec3,
}
struct Surface {
    mesh: Mesh,
    bvh: TriBvh,
    corner_tris: Vec<[usize;3]>,
    normals: Vec<[f32;3]>,
    transform: Mat4,
    inverse: Mat4,
}
fn v3(a: [f64;3]) -> Vec3 { Vec3::new(a[0] as f32,a[1] as f32,a[2] as f32) }
impl Surface {
    fn new(mesh: Mesh, transform: Mat4) -> Rna<Self> {
        let mut corner_tris=Vec::new();
        let mut tris=Vec::new();
        let mut tmp=Vec::new();
        for w in mesh.face_offsets.windows(2) {
            let start=w[0] as usize;
            let verts=&mesh.corner_verts[start..w[1] as usize];
            tmp.clear();
            ba_blend::triangulate::triangles(verts.len(),|i|mesh.positions[verts[i] as usize],&mut tmp)
                .map_err(ShimError::invalid)?;
            for &t in &tmp {
                corner_tris.push(t.map(|l|l+start));
                tris.push(t.map(|l|verts[l] as u32));
            }
        }
        let positions: Vec<_>=mesh.positions.iter().map(|p|p.map(f64::from)).collect();
        let bvh=TriBvh::build(&positions,&tris);
        let normals=mesh.auto_corner_normals().map_err(ShimError::invalid)?;
        Ok(Self{mesh,bvh,corner_tris,normals,transform,inverse:transform.inverse()})
    }
    fn ray(&self,a:Vec3,b:Vec3, near:Option<Vec3>,front:bool)->Option<RayHit> {
        let a=self.inverse.transform_point3(a);
        let b=self.inverse.transform_point3(b);
        let delta=b-a;
        let dir=delta.normalize_or_zero();
        let distance=f64::from(delta.length());
        if near.is_none() {
            return self.bvh.raycast(a.as_dvec3().to_array(),dir.as_dvec3().to_array(),distance)
                .filter(|h|!front || v3(h.normal).dot(dir)<0.);
        }
        let near=near.map(|p|self.inverse.transform_point3(p)).unwrap_or(a);
        self.bvh.raycast_all(a.as_dvec3().to_array(),dir.as_dvec3().to_array(),distance).into_iter()
            .filter(|h|!front || v3(h.normal).dot(dir)<0.)
            .min_by(|a,b|v3(a.point).distance_squared(near).total_cmp(&v3(b.point).distance_squared(near)))
    }
    fn root(&self, tri:usize, weights:Vec3, pos:Vec3, uv:Vec2)->Root {
        let indices=self.corner_tris[tri];
        let n=Vec3::from(self.normals[indices[0]])*weights.x+Vec3::from(self.normals[indices[1]])*weights.y
            +Vec3::from(self.normals[indices[2]])*weights.z;
        Root{pos:self.transform.transform_point3(pos),normal:self.inverse.transpose().transform_vector3(n).normalize_or_zero(),uv}
    }
    fn sample(&self, tri:u32, pos:Vec3, uv_name:&str)->Option<Root> {
        let [a,b,c]=self.bvh.triangle(tri)?.map(v3);
        let weights=bary3(pos,a,b,c)?;
        let uv=self.mesh.uv_map(uv_name).map_or(Vec2::ZERO,|layer| {
            let [a,b,c]=self.corner_tris[tri as usize].map(|i|Vec2::from(layer.values[i]));
            a*weights.x+b*weights.y+c*weights.z
        });
        Some(self.root(tri as usize,weights,pos,uv))
    }
    fn collide(&self,points:&mut [Vec3],start:&[Vec3],lengths:&[f32],distance:f32) {
        const ITERATIONS:usize=5;
        for i in 1..points.len() {
            let prev=points[i-1];
            let goal=lengths[i-1];
            let ray_start=self.inverse.transform_point3(start[i]);
            for iteration in 0..ITERATIONS {
                let point=points[i];
                let ray_end=self.inverse.transform_point3(point);
                let delta=ray_end-ray_start;
                let len=delta.length();
                let dir=delta.normalize_or_zero();
                let hit=(len!=0.).then(||self.bvh.raycast(ray_start.as_dvec3().to_array(),dir.as_dvec3().to_array(),
                    f64::from(len+distance))).flatten().filter(|h|v3(h.normal).dot(dir)<=0.);
                // The reference restores the whole curve if the fifth iteration was needed.
                if iteration+1==ITERATIONS {points.copy_from_slice(start);return;}
                let Some(hit)=hit else{break;};
                let normal=self.inverse.transpose().transform_vector3(v3(hit.normal)).normalize_or_zero();
                let plane=self.transform.transform_point3(v3(hit.point))+normal*distance;
                let segment=plane-prev;
                let n=normal*segment.dot(normal);
                let tangent=segment-n;
                let n2=n.length_squared();
                points[i]=if goal*goal>n2 {
                    plane+tangent.normalize_or_zero()*((goal*goal-n2).sqrt()-tangent.length())
                }else{
                    prev+(ray_end-prev).normalize_or_zero()*goal
                };
            }
        }
    }

    fn brush_depth(&self,view:&gesture::View,mouse:Vec2,radius:f32)->Option<(Vec3,f32)> {
        let (a,b)=view.ray(mouse)?;
        let p=self.transform.transform_point3(v3(self.ray(a,b,None,false)?.point));
        let (a,b)=view.ray(mouse+Vec2::X*radius)?;
        Some((p,(p-a).cross(b-a).length()/a.distance(b)))
    }

    fn spherical_samples(&self, center:Vec3, radius:f32, view_dir:Option<Vec3>,
        count:usize, uv_name:&str, rng:&mut BlenderRandom, samples:&mut Vec<Root>) {
        let radius=self.inverse.transform_vector3(Vec3::X*radius).length();
        if !(radius>0.) {return;}
        let center=self.inverse.transform_point3(center);
        let view_dir=view_dir.map(|v|self.inverse.transform_vector3(v));
        let r2=radius*radius;
        let disk_area=std::f32::consts::PI*r2;
        let density=count as f32/disk_area;
        self.bvh.visit_radius(center.as_dvec3().to_array(),f64::from(radius),|tri,xyz|{
            let [a,b,c]=xyz.map(v3);
            let ab=b-a;
            let ac=c-a;
            let cross=ab.cross(ac);
            let normal=cross.normalize_or_zero();
            if view_dir.is_some_and(|dir|normal.dot(dir)>=0.) {return;}
            let area=0.5*cross.length();
            let stochastic_count=|value:f32,rng:&mut BlenderRandom|value as usize+usize::from(value.fract()>rng.probability());
            if area<disk_area {
                for _ in 0..stochastic_count(density*area,rng) {
                    let (mut u,mut v)=(rng.probability(),rng.probability());
                    if u+v>1. {u=1.-u;v=1.-v;}
                    let p=a*u+b*v+c*(1.-u-v);
                    if center.distance_squared(p)<=r2 && let Some(root)=self.sample(tri,p,uv_name) {samples.push(root);}
                }
            }else{
                let height=(center-a).dot(normal);
                let disk_r2=r2*(1.-(height*height/r2).min(1.));
                let origin=center-height*normal;
                let disk_r=disk_r2.sqrt();
                let x=ab.normalize_or_zero()*disk_r;
                let y=x.cross(x.cross(ac)).normalize_or_zero()*disk_r;
                for _ in 0..stochastic_count(density*std::f32::consts::PI*disk_r2,rng) {
                    let offset=disk_sample(rng);
                    let p=origin+x*offset.x+y*offset.y;
                    if bary3(p,a,b,c).is_some_and(|w|w.min_element()>=0.)
                        && let Some(root)=self.sample(tri,p,uv_name) {samples.push(root);}
                }
            }
        });
    }
    fn reverse_uv(&self, uv:Vec2,name:&str)->Option<Root> {
        let layer=self.mesh.uv_map(name)?;
        let mut result:Option<Root>=None;
        for (tri,&indices) in self.corner_tris.iter().enumerate() {
            let [a,b,c]=indices.map(|i|Vec2::from(layer.values[i]));
            let d=(b-a).perp_dot(c-a);
            if d==0. {continue;}
            let v=(uv-a).perp_dot(c-a)/d;
            let w=(b-a).perp_dot(uv-a)/d;
            let bary=Vec3::new(1.-v-w,v,w);
            if bary.min_element() < -0.00001 { continue; }
            let p=indices.map(|i|Vec3::from(self.mesh.positions[self.mesh.corner_verts[i] as usize]));
            let new=self.root(tri,bary,p[0]*bary.x+p[1]*bary.y+p[2]*bary.z,uv);
            if result.is_some_and(|r|r.pos.distance_squared(new.pos)>1e-10) {return None;}
            result=Some(new);
        }
        result
    }
    fn closest(&self, p:Vec3, name:&str)->Option<Root> {
        let hit=self.bvh.closest_point(self.inverse.transform_point3(p).as_dvec3().to_array())?;
        self.sample(hit.triangle,v3(hit.point),name)
    }
}
fn disk_sample(rng:&mut BlenderRandom)->Vec2 {
    let r=rng.probability().sqrt();
    let theta=rng.probability()*std::f32::consts::TAU;
    let (s,c)=theta.sin_cos();
    Vec2::new(c,s)*r
}

struct AddSources<'a> {
    flags:i64,
    positions:&'a [Vec3],
    offsets:&'a [usize],
    lengths:&'a [f32],
    uvs:&'a [f32],
    radii:Option<&'a [f32]>,
    resolution:Option<&'a [usize]>,
    tree:&'a KdTree3,
    original:&'a Surface,
    uv_name:&'a str,
    point_count:usize,
    length:f32,
}

impl AddSources<'_> {
    fn add(&self, root:Root, evaluated_root:Vec3) -> AddedCurve {
        let (count,mut nearest)=self.tree.find_nearest_n::<5>(root.pos.to_array());
        let nearest=&mut nearest[..count];
        let mut weight=0.;
        for (w,_) in nearest.iter_mut() { *w=1./w.max(0.00001); weight+=*w; }
        for (w,_) in nearest.iter_mut() { *w/=weight; }
        let n=if self.flags&16!=0 && count>0 {
            nearest.iter().map(|&(w,i)|w*(self.offsets[i+1]-self.offsets[i]) as f32).sum::<f32>().round().max(1.) as usize
        }else{self.point_count};
        let length=if self.flags&4!=0 && count>0 {
            nearest.iter().map(|&(w,i)|w*self.lengths[self.offsets[i+1]-1]).sum::<f32>()
        }else{self.length};
        let resolution=self.resolution.filter(|_|count>0).map_or(12,|r|
            nearest.iter().map(|&(w,i)|w*r[i] as f32).sum::<f32>().round() as i32);
        let shape=self.flags&8!=0 && count>0;
        let mut points=vec![root.pos;n];
        if !shape {
            let tip=root.pos+length*root.normal;
            let step=1./n.saturating_sub(1).max(1) as f32;
            for (i,p) in points.iter_mut().enumerate().skip(1) {*p=root.pos.lerp(tip,i as f32*step);}
        }
        let mut radii=self.radii.filter(|_|count>0).map(|_|vec![0.;n]);
        if shape || radii.is_some() {
            let step=1./n.saturating_sub(1).max(1) as f32;
            for &(w,i) in nearest.iter() {
                let (a,b)=(self.offsets[i],self.offsets[i+1]);
                let lengths=&self.lengths[a..b];
                let positions=&self.positions[a..b];
                let total=*lengths.last().unwrap();
                let scale=if total>0. {step*(length/total).min(1.)}else{0.};
                let rotation=if shape && b-a>1 {
                    self.uvs.get(i*2..i*2+2).and_then(|uv|
                        self.original.reverse_uv(Vec2::new(uv[0],uv[1]),self.uv_name))
                        .map(|old|Quat::from_rotation_arc(old.normal,root.normal))
                }else{None};
                for j in 0..n {
                    let distance=j as f32*scale*total;
                    let next=lengths.partition_point(|&d|d<=distance).clamp(1,lengths.len());
                    let prev=next-1;
                    let t=if next==lengths.len() {0.} else {
                        (distance-lengths[prev])/(lengths[next]-lengths[prev])
                    };
                    let next=next.min(lengths.len()-1);
                    if let Some(rotation)=rotation {
                        points[j]+=w*(rotation*(positions[prev].lerp(positions[next],t)-positions[0]));
                    }
                    if let Some(dst)=radii.as_mut() {
                        let src=self.radii.unwrap();
                        dst[j]+=w*(src[a+prev]+(src[a+next]-src[a+prev])*t);
                    }
                }
            }
        }
        AddedCurve {points,uv:root.uv,radii,resolution,evaluated_root}
    }
}

fn bary3(p:Vec3,a:Vec3,b:Vec3,c:Vec3)->Option<Vec3> {
    let (u,v,w)=(b-a,c-a,p-a);
    let (uu,vv,uv,wu,wv)=(u.dot(u),v.dot(v),u.dot(v),w.dot(u),w.dot(v));
    let d=uu*vv-uv*uv;
    if d==0. {return None;}
    let t=(vv*wu-uv*wv)/d;
    let s=(uu*wv-uv*wu)/d;
    Some(Vec3::new(1.-t-s,t,s))
}

pub(super) fn poll(_: &NativeEngine, _: &Targets, _: &str) -> bool {true}
pub(super) fn stroke(e:&mut NativeEngine,k:&Keywords,t:&Targets,warnings:&mut Vec<String>)->Status {
    if !t.invoked() {return Ok("PASS_THROUGH");}
    let invert=choice(k,"mode","NORMAL",&["NORMAL","INVERT"])?=="INVERT";
    let smooth=choice(k,"brush_toggle","None",&["None","SMOOTH","ERASE","MASK"])?=="SMOOTH";
    let mut points=Vec::new();
    if let Some(p)=k.get("stroke") {
        let data=p.as_array().ok_or_else(||ShimError::rna_type("'stroke' expects a collection"))?;
        for sample in data {
            let sample=sample.as_object().ok_or_else(||ShimError::rna_type("stroke sample must be an object"))?;
            let xy=sample.get("mouse").or_else(||sample.get("mouse_event")).and_then(Value::as_array)
                .filter(|v|v.len()==2).ok_or_else(||ShimError::value("stroke sample requires a mouse position"))?;
            let point=|i:usize|xy[i].as_f64().map(|f|f as f32).filter(|f|f.is_finite())
                .ok_or_else(||ShimError::value("invalid mouse position"));
            points.push(Dab{mouse:Vec2::new(point(0)?,point(1)?),pressure:number(sample,"pressure",0.,0.,1.)?});
        }
    } else {
        let samples=t.member_value("event").and_then(|v|v.get("path")).and_then(Value::as_array);
        for (i,mouse) in filters::event_points(t)?.into_iter().enumerate() {
            let pressure=samples.and_then(|a|a.get(i)).and_then(|p|p.get("pressure")).and_then(Value::as_f64).unwrap_or(1.) as f32;
            points.push(Dab{mouse,pressure:pressure.clamp(0.,1.)});
        }
    }
    replay(e,t,&points,invert,smooth,warnings)
}

fn local_at(view:&gesture::View,pixel:Vec2,depth:Vec3)->Vec3 {
    view.world_to_local.transform_point3(view.win_to_world(pixel,view.world.transform_point3(depth)))
}
fn projected(view:&gesture::View,p:Vec3)->Vec2 {view.pixel(view.screen(p))}
fn sample_depth(view:&gesture::View,positions:&[Vec3],offsets:&[usize],surface:Option<&Surface>,
    mouse:Vec2,radius:f32,ui:f32,occlude:bool)->Option<(Vec3,f32)> {
    let (a,mut b)=view.ray(mouse)?;
    if occlude && let Some(s)=surface && let Some(hit)=s.ray(a,b,None,false) {b=s.transform.transform_point3(v3(hit.point));}
    let limit=a.distance_squared(b);
    let inner=radius.min(ui/3.).powi(2);
    let (mut best,mut best_distance,mut best_depth)=(None,f32::INFINITY,f32::INFINITY);
    for w in offsets.windows(2) {
        let pts=&positions[w[0]..w[1]];
        for i in 0..pts.len().saturating_sub(1).max(1) {
            let p=pts[i];
            let q=pts[(i+1).min(pts.len()-1)];
            let p2=projected(view,p);
            let q2=projected(view,q);
            let t=segment_factor(mouse.extend(0.),p2.extend(0.),q2.extend(0.));
            let pos=p.lerp(q,t);
            let dist=mouse.distance_squared(p2.lerp(q2,t));
            let depth=a.distance_squared(pos);
            if depth<=limit && if dist<=inner {best_distance>inner || depth<best_depth} else {dist<best_distance} {
                best=Some(a.lerp(b,segment_factor(pos,a,b)));
                best_distance=dist; best_depth=depth;
            }
        }
    }
    let p=best?;
    let (c,d)=view.ray(mouse+Vec2::X*radius)?;
    let direction=d-c;
    let r=(p-c).cross(direction).length()/direction.length();
    Some((p,r))
}

struct Footprint<'a> { view:&'a gesture::View, mouse:Vec2, prev:Vec2, center:Vec3, before:Vec3, radius:f32, sphere:bool }
impl Footprint<'_> {
    fn pos(&self,p:Vec3,sign:Vec3)->Vec3 {let p=p*sign; if self.sphere {p}else{projected(self.view,p).extend(0.)}}
    fn current(&self)->Vec3 {if self.sphere {self.center}else{self.mouse.extend(0.)}}
    fn previous(&self)->Vec3 {if self.sphere {self.before}else{self.prev.extend(0.)}}
    fn translate(&self,p:Vec3,sign:Vec3,weight:f32)->Vec3 {
        if self.sphere {p+(self.center-self.before)*sign*weight}
        else{local_at(self.view,projected(self.view,p*sign)+(self.mouse-self.prev)*weight,p*sign)*sign}
    }
    fn weight(&self,d:f32,falloff:&impl Fn(f32)->f32)->f32 {
        if self.radius>0. && d<=self.radius {falloff(d/self.radius)} else {0.}
    }
}

pub(super) fn replay(e:&mut NativeEngine,t:&Targets,dabs:&[Dab],invert:bool,smooth:bool,warnings:&mut Vec<String>)->Status {
    let Some(object)=t.active(e).filter(|&h|e.value(h).is_ok_and(|v|v.int("type")==27 && v.int("mode")&4096!=0)) else {return Ok("CANCELLED");};
    let data=e.ptr(object,"data")?.ok_or_else(||ShimError::missing("Curves data"))?;
    let Some(&first)=dabs.first() else {return Ok("CANCELLED");};
    let brush=match brush::brush(e,t)? {
        Some(h)=>h,
        None=>match brush_assets::essentials(e,t,"")?{Some(h)=>h,None=>return Ok("CANCELLED")},
    };
    let raw=e.value(brush)?;
    let mut kind=raw.int("curves_sculpt_brush_type");
    if smooth && kind!=5 {kind=7;}
    let owner=e.value(data)?;
    let symmetry=owner.int("symmetry");
    let brush_settings=raw.follow("curves_sculpt_settings");
    let settings=|field:&str|brush_settings.map_or(0,|v|v.int(field));
    let scalar=|field:&str|brush_settings.map_or(0.,|v|v.float(field));
    let sphere=raw.int("falloff_shape")==0;
    let radius_preset=raw.int("curve_distance_falloff_preset");
    let custom=raw.follow("curve_distance_falloff").and_then(curve::read);
    let size_curve=raw.follow("curve_size").and_then(curve::read);
    let strength_curve=raw.follow("curve_strength").and_then(curve::read);
    let parameter=brush_settings.and_then(|v|v.follow("curve_parameter_falloff")).and_then(curve::read);
    let falloff=|d|if radius_preset==0 {custom.as_ref().map_or(1.-d,|c|c.eval(d))}
        else {ba_sculpt::preset_falloff(radius_preset,d)};
    let flag=raw.int("flag");
    let united=raw.int("unified_paint_flags");
    let scene=e.value(t.scene(e)?)?;
    let unified=scene.follow("toolsettings").and_then(|s|s.follow("curves_sculpt"))
        .and_then(|c|c.field("paint.unified_paint_settings"));
    let size=if united&1!=0 {unified.map_or(raw.int("size"),|u|u.int("size"))}else{raw.int("size")};
    let radius=(size as f32)*0.5;
    let alpha=if united&2!=0 {unified.map_or(raw.float("alpha"),|u|u.float("alpha"))}else{raw.float("alpha")};
    let subtract=(flag&(1<<9)!=0)!=invert;
    let use_collision=owner.int("flag")&2!=0;
    let collision_distance=owner.float("surface_collision_distance");
    let ui=t.member_value("event").and_then(|v|v.get("ui_unit_x")).and_then(Value::as_f64).unwrap_or(20.) as f32;
    let view=gesture::View::from_context(e,t,object)?;
    let uv_name=owner.string("surface_uv_map");
    let surface_id=e.ptr(data,"surface")?;
    let mut original=None;
    let mut evaluated=None;
    if (sphere || use_collision || matches!(kind,3|8..=10)) && let Some(id)=surface_id {
        let x=view.world_to_local*super::super::mesh_edit::object_world_dmat4(e,id)?.as_mat4();
        if let Some(mesh)=e.object_polygon_mesh(id,false,warnings)? {original=Some(Surface::new(mesh,x)?);}
        if (sphere || matches!(kind,3|9|10)) && let Some(mesh)=e.object_polygon_mesh(id,true,warnings)? {evaluated=Some(Surface::new(mesh,x)?);}
    }
    if matches!(kind,3|8|9|10) && original.as_ref().is_none_or(|s|s.bvh.is_empty()) {
        warnings.push("Curves must have a mesh surface object set".into());
        return Ok("FINISHED");
    }
    if matches!(kind,3|10) && (original.as_ref().and_then(|s|s.mesh.uv_map(uv_name)).is_none()
        || evaluated.as_ref().and_then(|s|s.mesh.uv_map(uv_name)).is_none()) {
        warnings.push("Surface mesh does not have a valid UV map".into());
        return Ok("FINISHED");
    }
    let offsets=e.api_curves_offsets(data)?;
    let mut positions:Vec<_>=if offsets.last().copied().unwrap_or(0)==0{Vec::new()}
        else{e.curves_attribute_get_floats(data,"position",3)?.as_chunks::<3>().0.iter().copied().map(Vec3::from).collect()};
    let deformation=match e.curves_sculpt_deformation(object) {
        Ok(value)=>value.map(|(p,m)|{
            let evaluated=p.into_iter().map(Vec3::from).collect::<Vec<_>>();
            let basis=m.into_iter().map(|m|{
                let inverse=m.inverse();
                (m,if inverse.is_finite(){inverse}else{glam::Mat3::IDENTITY})
            }).collect::<Vec<_>>();
            (evaluated,basis)
        }),
        Err(error)=>{warnings.push(format!("Curves edit deformation: {}",error.message));None}
    };
    let start_positions=if kind==10 || deformation.is_some() {positions.clone()}else{Vec::new()};
    let eval_pos=|i:usize,p:Vec3|deformation.as_ref().map_or(p,|(eval,m)|eval[i]+m[i].0*(p-start_positions[i]));
    let original_delta=|i:usize,d:Vec3|deformation.as_ref().map_or(d,|(_,m)|m[i].1*d);
    let (curve_domain,mut selection)=e.sculpt_curves_selection(data)?;
    let point_weight=|curve:usize,i:usize,sel:&[f32]|if curve_domain {sel[curve]}else{sel[i]};
    let curve_weight=|i:usize,sel:&[f32]|if curve_domain {sel[i]}else{
        let weights=&sel[offsets[i]..offsets[i+1]];
        weights.iter().sum::<f32>()/weights.len() as f32
    };
    let curve_on=|i:usize,sel:&[f32]|if curve_domain {sel[i]!=0.}else{sel[offsets[i]..offsets[i+1]].iter().any(|&s|s!=0.)};
    let signs:Vec<_>=symmetric_signs(symmetry).collect();
    let mut sizes:Vec<_>=offsets.windows(2).map(|p|p[1]-p[0]).collect();
    let cyclic=if kind==11 {e.curves_int_attribute(data,"cyclic","CURVE",0)?}else{Vec::new()};
    let mut cut=vec![None;cyclic.len()];
    let mut uv=e.curves_attribute_get_floats(data,"surface_uv_coordinate",2).unwrap_or_default();
    let mut uv_changed=false;
    let mut added=Vec::<AddedCurve>::new();
    let mut changed=false;
    let mut scratch=Vec::new();
    let mut resample=CurveResample::default();
    let mut segment_lengths=Vec::new();
    let mut totals=Vec::new();
    if matches!(kind,0|6) {
        segment_lengths.resize(positions.len(),0.);
        for w in offsets.windows(2) {
            let mut total=0.;
            for (i,segment) in positions[w[0]..w[1]].windows(2).enumerate() {
                let d=segment[0].distance(segment[1]);
                segment_lengths[w[0]+i]=d;
                total+=d;
            }
            totals.push(total);
        }
    }
    let mut previous_points=if use_collision && matches!(kind,0|6) {positions.clone()}else{Vec::new()};
    let occlude=t.area_space(e).and_then(|(_,h)|e.value(h).ok()).is_none_or(|v|v.int("shading.flag")&1==0);
    let view_positions=deformation.as_ref().map_or(positions.as_slice(),|(p,_)|p);
    let depth=if sphere && !matches!(kind,3|9|10) {
        sample_depth(&view,view_positions,&offsets,evaluated.as_ref(),first.mouse,radius,ui,occlude)
    }else{None};
    let minimum=scalar("minimum_distance");
    let density_add=kind==9 && match settings("density_mode") {
        1=>!invert, 2=>invert,
        _=>{
            let mut want_add=true;
            if let Some((p,r))=evaluated.as_ref().and_then(|s|s.brush_depth(&view,first.mouse,radius*0.5)) {
                let mut nearest=[(r*r,usize::MAX);8];
                for i in offsets.windows(2).filter(|w|w[0]!=w[1]).map(|w|w[0]) {
                    let d=view_positions[i].distance_squared(p);
                    if d>=r*r {continue;}
                    let j=nearest.partition_point(|&row|row<=(d,i));
                    if j<nearest.len() {
                        let last=nearest.len()-1;
                        nearest.copy_within(j..last,j+1);
                        nearest[j]=(d,i);
                    }
                }
                let count=nearest.partition_point(|&(_,i)|i!=usize::MAX);
                want_add=!(0..count).any(|i|(i+1..count).any(|j|
                    view_positions[nearest[i].1].distance_squared(view_positions[nearest[j].1])<=minimum*minimum));
            }
            want_add!=invert
        }
    };
    if kind==9 && density_add && (original.as_ref().and_then(|s|s.mesh.uv_map(uv_name)).is_none()
        || evaluated.as_ref().and_then(|s|s.mesh.uv_map(uv_name)).is_none()) {
        warnings.push("Surface mesh does not have a valid UV map".into());
        return Ok("FINISHED");
    }
    if kind==5 && !subtract && !smooth {selection.fill(0.);}
    let mut slide_brush=Vec::new();
    let mut invalid_slide_uv=false;
    if kind==10 {
        if original.as_ref().and_then(|s|s.mesh.uv_map(uv_name)).is_none()
            || evaluated.as_ref().and_then(|s|s.mesh.uv_map(uv_name)).is_none() {
            warnings.push("Surface mesh does not have a valid UV map".into());
            return Ok("FINISHED");
        }
        slide_brush.resize(sizes.len(),None);
        let rfac=if flag&8!=0 {size_curve.as_ref().map_or(first.pressure,|c|c.eval(first.pressure))}else{1.};
        let Some((p,r))=evaluated.as_ref().and_then(|s|s.brush_depth(&view,first.mouse,radius*rfac)) else{return Ok("FINISHED");};
        if uv.len()!=sizes.len()*2 {warnings.push("Curves have no surface attachment".into());return Ok("FINISHED");}
        for (i,&root) in offsets[..sizes.len()].iter().enumerate() {
            if !curve_on(i,&selection) {continue;}
            let Some((sign,d))=signs.iter().map(|&s|(s,(view_positions[root]*s).distance(p)))
                .filter(|(_,d)|*d<=r).min_by(|a,b|a.1.total_cmp(&b.1)) else{continue;};
            let old_uv=Vec2::new(uv[i*2],uv[i*2+1]);
            if let Some(old)=original.as_ref().and_then(|s|s.reverse_uv(old_uv,uv_name)) {
                slide_brush[i]=Some((sign,falloff(d/r),old));
            }else{invalid_slide_uv=true;}
        }
    }
    let mut seed=0;
    let fixed_seed=t.member_value("event").and_then(|v|v.get("seed")).and_then(Value::as_u64).map(|s|s as u32);
    let mut random=||{
        BlenderRandom::new(fixed_seed.unwrap_or_else(||{
            if seed==0 {
                seed=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
                    .map_or(1,|s|s.as_nanos() as u32);
            }
            seed=seed.wrapping_mul(1664525).wrapping_add(1013904223);
            seed
        }))
    };
    let adding=kind==3 || density_add;
    let add_flags=settings("flag");
    let attributes=||owner.array("geometry.attribute_storage.dna_attributes");
    let source_radii=if adding && add_flags&32!=0 {e.curves_attribute_get_floats(data,"radius",1).ok()}else{None};
    let source_resolution=if adding && attributes().any(|a|a.string("name")=="resolution") {
        Some(e.curves_resolution(data)?)
    }else{None};
    let selection_type=adding.then(||attributes().find(|a|a.string("name")==".selection")
        .map(|a|a.int("data_type"))).flatten();
    let has_neighbors=adding && (add_flags&60!=0 || source_resolution.is_some());
    let source_tree=KdTree3::build(if has_neighbors {
        offsets[..sizes.len()].iter().enumerate().map(|(i,&start)|(positions[start].to_array(),i as u32)).collect()
    }else{Vec::new()});
    let density_tree=KdTree3::build(if kind==9 {
        offsets[..sizes.len()].iter().enumerate().filter(|(i,_)|adding || curve_on(*i,&selection))
            .map(|(i,&start)|(view_positions[start].to_array(),i as u32)).collect()
    }else{Vec::new()});
    let mut source_lengths=Vec::new();
    if has_neighbors && add_flags&44!=0 {
        source_lengths.resize(positions.len(),0.);
        for w in offsets.windows(2) {
            accumulate_lengths(&positions[w[0]..w[1]],&mut scratch);
            source_lengths[w[0]..w[1]].copy_from_slice(&scratch);
        }
    }
    let mut prev=first.mouse;
    let mut smoothing=Vec::<f32>::new();
    let mut sampled=Vec::<Root>::new();
    let mut seed_samples=Vec::<Root>::new();
    let mut density_allowed=vec![false;if kind==9 && !adding {sizes.len()}else{0}];
    let mut density_skip=Vec::<bool>::new();
    let mut duplicates=Vec::<bool>::new();
    let fallback_radius=scalar("curve_radius");
    for (dab_i,dab) in dabs.iter().enumerate() {
        let old_mouse=prev;
        prev=dab.mouse;
        if dab_i==0 && matches!(kind,0|2|4|10) {continue;}
        let pressure_size=if flag&8!=0 {size_curve.as_ref().map_or(dab.pressure,|c|c.eval(dab.pressure))}else{1.};
        let pressure_strength=if flag&4!=0 && !matches!(kind,6|10) {strength_curve.as_ref().map_or(dab.pressure,|c|c.eval(dab.pressure))}else{1.};
        let strength=alpha*pressure_strength;
        if sphere && depth.is_none() && !matches!(kind,3|9|10) {continue;}
        let (anchor,local_radius)=depth.unwrap_or((Vec3::ZERO,0.));
        let footprint=Footprint{view:&view,mouse:dab.mouse,prev:old_mouse,center:local_at(&view,dab.mouse,anchor),
            before:local_at(&view,old_mouse,anchor),radius:pressure_size*if sphere{local_radius}else{radius},sphere};
        if adding {
            let (Some(surface),Some(orig))=(&evaluated,&original) else{continue;};
            let count=(if density_add {settings("density_add_attempts")}else{settings("add_amount")}).max(0) as usize;
            if count==0 {continue;}
            let radius_re=radius*pressure_size;
            let multiple=density_add || count>1;
            let sphere_depth=(multiple && sphere).then(||surface.brush_depth(&view,dab.mouse,radius_re)).flatten();
            let ray_dir=if sphere_depth.is_some() && !density_add && flag&(1<<27)!=0 {
                view.ray(dab.mouse).map(|(a,b)|b-a)
            }else{None};
            seed_samples.clear();
            let mut rng=random();
            for &sign in &signs {
                sampled.clear();
                if multiple && sphere {
                    let Some((center,radius_cu))=sphere_depth else{continue;};
                    let iterations=if density_add {1}else{5};
                    for _ in 0..iterations {
                        if sampled.len()>=count {break;}
                        surface.spherical_samples(center*sign,radius_cu,ray_dir.map(|v|v*sign),
                            count,uv_name,&mut rng,&mut sampled);
                    }
                    if !density_add {
                        while sampled.len()>count {
                            let i=rng.index(count);
                            sampled.swap_remove(i);
                        }
                    }
                }else{
                    let attempts=if multiple && !density_add {count.saturating_mul(100)}else{count};
                    for _ in 0..attempts {
                        if sampled.len()==count {break;}
                        let mouse=if multiple {dab.mouse+disk_sample(&mut rng)*radius_re}else{dab.mouse};
                        let Some((a,b))=view.ray(mouse) else{continue;};
                        let front=density_add || multiple && flag&(1<<27)!=0;
                        let Some(hit)=surface.ray(a*sign,b*sign,None,front) else{continue;};
                        if let Some(root)=surface.sample(hit.triangle,v3(hit.point),uv_name) {sampled.push(root);}
                    }
                }
                if density_add {
                    for i in (0..sampled.len()).rev() {
                        let pos=sampled[i].pos*sign;
                        let f=if let Some((center,radius_cu))=sphere_depth {
                            pos.distance(center)/radius_cu
                        }else{projected(&view,pos).distance(dab.mouse)/radius_re};
                        let weight=if f<=1. {falloff(f)*strength}else{0.};
                        if rng.probability()>weight {sampled.swap_remove(i);}
                    }
                }
                seed_samples.extend_from_slice(&sampled);
            }
            if density_add && !seed_samples.is_empty() {
                let recent_tree=KdTree3::build(added.iter().enumerate().map(|(i,a)|
                    (a.evaluated_root.to_array(),i as u32)).collect());
                let new_tree=KdTree3::build(seed_samples.iter().enumerate().map(|(i,r)|
                    (r.pos.to_array(),i as u32)).collect());
                density_skip.clear();
                density_skip.extend(seed_samples.iter().map(|r|{
                    let p=r.pos.to_array();
                    let old=density_tree.find_nearest_n::<1>(p).1[0].0;
                    let recent=recent_tree.find_nearest_n::<1>(p).1[0].0;
                    old<minimum || recent<minimum
                }));
                duplicates.clear();
                duplicates.resize(seed_samples.len(),false);
                for (i,root) in seed_samples.iter().enumerate() {
                    if !duplicates[i] {
                        new_tree.visit_radius(root.pos.to_array(),minimum,|j|if j>i {duplicates[j]=true;});
                    }
                }
                for i in (0..seed_samples.len()).rev() {
                    if density_skip[i] || duplicates[i] {seed_samples.swap_remove(i);}
                }
            }
            let source=AddSources{flags:add_flags,positions:&positions,offsets:&offsets,lengths:&source_lengths,
                uvs:&uv,radii:source_radii.as_deref(),resolution:source_resolution.as_deref(),tree:&source_tree,
                original:orig,uv_name,point_count:settings("points_per_curve").max(2) as usize,length:scalar("curve_length")};
            let mut invalid=false;
            for eval in &seed_samples {
                if let Some(root)=orig.reverse_uv(eval.uv,uv_name) {added.push(source.add(root,eval.pos));}
                else{invalid=true;}
            }
            if invalid && !warnings.iter().any(|w|w=="UV map or surface attachment is invalid") {
                warnings.push("UV map or surface attachment is invalid".into());
            }
            continue;
        }
        if kind==9 {
            let active=if sphere {evaluated.as_ref().and_then(|s|s.brush_depth(&view,dab.mouse,radius*pressure_size))}
                else{Some((Vec3::ZERO,radius*pressure_size))};
            let Some((center,radius))=active else{continue;};
            if radius<=0. {continue;}
            for &sign in &signs {
                let dist=|p:Vec3|if sphere {(p*sign).distance(center)}else{projected(&view,p*sign).distance(dab.mouse)};
                for (chunk,roots) in offsets[..sizes.len()].chunks(512).enumerate() {
                    let mut rng=random();
                    for (i,&start) in roots.iter().enumerate() {
                        let i=chunk*512+i;
                        let d=dist(eval_pos(start,positions[start]));
                        density_allowed[i]=sizes[i]==0 || d<=radius && rng.probability()<strength*falloff(d/radius);
                    }
                }
                for (i,&start) in offsets[..sizes.len()].iter().enumerate() {
                    let root=eval_pos(start,positions[start]);
                    if sizes[i]==0 || !density_allowed[i] || !curve_on(i,&selection) || dist(root)>radius {continue;}
                    density_tree.visit_radius(root.to_array(),minimum,|j|{
                        if i!=j && density_allowed[j] {sizes[j]=0;}
                    });
                }
            }
            continue;
        }
        for (i,&start) in offsets[..sizes.len()].iter().enumerate() {
            if sizes[i]==0 || kind!=5 && !curve_on(i,&selection) {continue;}
            let end=start+sizes[i];
            let pts=&mut positions[start..end];
            let center=footprint.current();
            let before=footprint.previous();
            let weight=|d|footprint.weight(d,&falloff);
            let range_falloff=|pts:&[Vec3],sign:Vec3| {
                if pts.len()==1 {return weight(footprint.pos(eval_pos(start,pts[0]),sign).distance(center));}
                pts.windows(2).enumerate().map(|(j,w)|weight(segment_distance(center,
                    footprint.pos(eval_pos(start+j,w[0]),sign),footprint.pos(eval_pos(start+j+1,w[1]),sign))))
                    .fold(0.,f32::max)
            };
            if kind==5 {
                let goal=if subtract{0.}else{1.};
                for &sign in &signs {
                    if curve_domain {
                        let f=range_falloff(pts,sign)*strength;
                        selection[i]+=(goal-selection[i])*f;
                    }else{
                        for (j,p) in pts.iter().enumerate(){
                            let f=weight(footprint.pos(eval_pos(start+j,*p),sign).distance(center))*strength;
                            selection[start+j]+=(goal-selection[start+j])*f;
                        }
                    }
                }
                continue;
            }
            if kind==10 {
                let Some((sign,weight,old))=slide_brush[i] else{continue;};
                let old_root=start_positions[start];
                let evaluated_root=eval_pos(start,old_root);
                let mouse=projected(&view,evaluated_root*sign)+(dab.mouse-first.mouse)*(alpha*weight*curve_weight(i,&selection));
                let Some((a,b))=view.ray(mouse) else{continue;};
                let s=evaluated.as_ref().unwrap();
                let Some(h)=s.ray(a*sign,b*sign,Some(evaluated_root),false) else{continue;};
                let Some(root)=s.sample(h.triangle,v3(h.point),uv_name).and_then(|r|original.as_ref()?.reverse_uv(r.uv,uv_name)) else{
                    invalid_slide_uv=true;
                    continue;
                };
                let rot=Quat::from_rotation_arc(old.normal,root.normal);
                for (p,&initial) in pts.iter_mut().zip(&start_positions[start..end]) {*p=root.pos+rot*(initial-old_root);}
                uv[i*2..i*2+2].copy_from_slice(&root.uv.to_array());
                changed=true; uv_changed=true;
                continue;
            }
            if kind==11 {
                if cyclic[i]!=0{continue;}
                let closest=|p:Vec3|signs.iter().copied().map(|sign| {
                    let p=footprint.pos(p,sign);
                    (p.distance_squared(center),sign)
                }).min_by(|a,b|a.0.total_cmp(&b.0)).unwrap();
                let r2=footprint.radius*footprint.radius;
                let Some((first,(dist,sign)))=pts.iter().enumerate().map(|(j,&p)|(j,closest(eval_pos(start+j,p))))
                    .find(|(_,v)|v.0<=r2) else{continue;};
                if strength<1. && ba_sculpt::curve_cut_chance(dab.mouse,dist)>strength {continue;}
                let Some(j)=(first..pts.len()).find(|&j|point_weight(i,start+j,&selection)>0.&&closest(eval_pos(start+j,pts[j])).0<=r2)
                    else{continue;};
                if j==0{sizes[i]=0;continue;}
                if j==first {
                    let prev=eval_pos(start+j-1,pts[j-1]);
                    let next=eval_pos(start+j,pts[j]);
                    let a=footprint.pos(prev,sign);
                    let b=footprint.pos(next,sign);
                    let boundary=brush_entry(a,b,center,footprint.radius);
                    let len=pts[j-1].distance(pts[j]);
                    let t=if len>0. {(1.-(1.-boundary)*prev.distance(next)/len).clamp(0.,1.)}else{0.};
                    if t>0. {
                        let existing=cut[i].filter(|&(last,_)|last==j).map_or(1.,|(_,t)|t);
                        cut[i]=Some((j,existing*t));
                        pts[j]=pts[j-1].lerp(pts[j],t);
                        sizes[i]=j+1;
                    }else{cut[i]=None;sizes[i]=j;}
                }else{cut[i]=None;sizes[i]=j;}
                changed=true;
                continue;
            }
            if kind==7 {smoothing.clear();smoothing.resize(pts.len(),0.);}
            let mut curve_changed=false;
            let mut grow_distance=0_f32;
            let curve_strength=if matches!(kind,2|4){strength*curve_weight(i,&selection)}else{0.};
            for &sign in &signs {
                match kind {
                    0|6 => {
                        let lengths=&segment_lengths[start..end];
                        let total=totals[i];
                        let mut arc=0.;
                        for (j,p) in pts.iter_mut().enumerate().skip(1) {
                            arc+=lengths[j-1];
                            let eval=eval_pos(start+j,*p);
                            let q=footprint.pos(eval,sign);
                            let d=if kind==0 {segment_distance(q,before,center)}else{q.distance(center)};
                            let fac=weight(d)*strength*point_weight(i,start+j,&selection);
                            if fac==0. {continue;}
                            let next=if kind==0 {
                                let s=if total>0.{arc/total}else{0.};
                                footprint.translate(eval,sign,fac*parameter.as_ref().map_or(s,|c|c.eval(s)))
                            }else{
                                let fac=fac*0.1*d/footprint.radius*if subtract{-1.}else{1.};
                                if sphere {eval.lerp(center*sign,fac)}else{local_at(&view,q.lerp(center,fac).truncate(),eval*sign)*sign}
                            };
                            *p+=original_delta(start+j,next-eval);
                            curve_changed=true;
                        }
                    }
                    1=>{
                        let inside=if pts.len()==1 {footprint.pos(eval_pos(start,pts[0]),sign).distance(center)<=footprint.radius}
                            else{pts.windows(2).enumerate().any(|(j,w)|segment_distance(center,
                                footprint.pos(eval_pos(start+j,w[0]),sign),footprint.pos(eval_pos(start+j+1,w[1]),sign))<=footprint.radius)};
                        if inside {sizes[i]=0;break;}
                    }
                    2=>{
                        let tip=*pts.last().unwrap();
                        let eval=eval_pos(end-1,tip);
                        let p=footprint.pos(eval,sign);
                        let d=if sphere {segment_distance(p,before,center)}else{p.distance(before)};
                        let fac=weight(d)*curve_strength;
                        if fac!=0. {
                            resample.move_tip(pts,tip+original_delta(end-1,footprint.translate(eval,sign,fac)-eval));
                            curve_changed=true;
                        }
                    }
                    4=>{
                        for (j,w) in pts.windows(2).enumerate() {
                            let (ea,eb)=(eval_pos(start+j,w[0]),eval_pos(start+j+1,w[1]));
                            let (p,q)=(footprint.pos(ea,sign),footprint.pos(eb,sign));
                            let (a,b)=segment_pair(p,q,before,center);
                            let fac=weight(p.lerp(q,a).distance(before.lerp(center,b)))*curve_strength;
                            let delta=if sphere {before.distance(center)}else{
                                let depth=ea.lerp(eb,a)*sign;
                                local_at(&view,dab.mouse,depth).distance(local_at(&view,old_mouse,depth))
                            };
                            grow_distance=grow_distance.max(fac*delta);
                        }
                    }
                    7=>{
                        for j in 1..pts.len().saturating_sub(1) {
                            let f=0.1*strength*weight(footprint.pos(eval_pos(start+j,pts[j]),sign).distance(center))*point_weight(i,start+j,&selection);
                            smoothing[j]=smoothing[j].max(f);
                        }
                    }
                    8=>{
                        grow_distance=grow_distance.max(range_falloff(pts,sign));
                    }
                    _=>{}
                }
            }
            if curve_changed && matches!(kind,0|6) {
                let lengths=&segment_lengths[start..end];
                constrain_segments(pts,lengths);
                if !previous_points.is_empty() && let Some(s)=original.as_ref() {
                    s.collide(pts,&previous_points[start..end],lengths,collision_distance);
                }
                if !previous_points.is_empty() {previous_points[start..end].copy_from_slice(pts);}
            }
            if kind==4 && grow_distance>0. {
                resample.change_length(pts,if subtract{-grow_distance}else{grow_distance},scalar("minimum_length"),settings("flag")&1!=0);
                curve_changed=true;
            }
            if kind==7 && smoothing.iter().any(|&w|w>0.) {
                let mut prev=pts[0];
                for j in 1..pts.len().saturating_sub(1) {
                    let old=pts[j];
                    pts[j]=old.lerp((prev+pts[j+1])*0.5,smoothing[j]);
                    prev=old;
                }
                curve_changed=true;
            }
            if kind==8 && grow_distance>0. && let Some(root)=original.as_ref().and_then(|s|s.closest(pts[0],uv_name)) {
                smoothing.clear();
                smoothing.extend((start..end).map(|j|0.01*strength*point_weight(i,j,&selection)*grow_distance));
                ba_sculpt::puff(pts,root.normal,&smoothing,&mut scratch);
                curve_changed=true;
            }
            changed|=curve_changed;
        }
    }
    if invalid_slide_uv {warnings.push("UV map or surface attachment is invalid".into());}
    if kind==5 && !selection.is_empty() {
        e.curves_attribute_set_floats(data,".selection",if curve_domain{"CURVE"}else{"POINT"},1,&selection)?;
        return Ok("FINISHED");
    }
    let removed:Vec<_>=sizes.iter().enumerate().filter_map(|(i,&n)|(n==0).then_some(i)).collect();
    let resized:Vec<_>=sizes.iter().enumerate().filter_map(|(i,&n)|(n>0 && n!=offsets[i+1]-offsets[i]).then_some(i)).collect();
    let new_sizes:Vec<_>=resized.iter().map(|&i|sizes[i]).collect();
    let topology=!removed.is_empty() || !resized.is_empty() || !added.is_empty();
    if !(changed || topology || uv_changed) {return Ok("FINISHED");}
    e.transaction(|e|{
        if cut.iter().any(Option::is_some) {
            let maps=sizes.iter().enumerate().filter(|&(_,&n)|n>0).map(|(i,&n)|{
                let start=offsets[i];
                let mut points=(start..start+n).map(|p|(p,p,0.)).collect::<Vec<_>>();
                if let Some((j,t))=cut[i]{points[j]=(start+j-1,start+j,t);}
                (i,points,false)
            }).collect::<Vec<_>>();
            e.curves_copy_point_map(data,&maps)?;
        } else {
            if !resized.is_empty(){e.api_curves_edit(data,"resize",&new_sizes,Some(&resized))?;}
            if !removed.is_empty(){e.api_curves_edit(data,"remove",&[],Some(&removed))?;}
        }
        if !added.is_empty() {e.api_curves_edit(data,"add",&added.iter().map(|a|a.points.len()).collect::<Vec<_>>(),None)?;}
        if changed || !added.is_empty() {
            let flat:Vec<_>=sizes.iter().enumerate().flat_map(|(i,&n)|positions[offsets[i]..offsets[i]+n].iter())
                .chain(added.iter().flat_map(|a|a.points.iter())).flat_map(|p|p.to_array()).collect();
            e.curves_attribute_set_floats(data,"position","POINT",3,&flat)?;
        }
        if !added.is_empty() {
            if uv.len()!=sizes.len()*2 {uv.resize(sizes.len()*2,0.);}
            let flat:Vec<_>=uv.as_chunks::<2>().0.iter().zip(&sizes).filter(|&(_,&n)|n>0).flat_map(|(p,_)|*p)
                .chain(added.iter().flat_map(|a|a.uv.to_array())).collect();
            e.curves_attribute_set_floats(data,"surface_uv_coordinate","CURVE",2,&flat)?;
            let n=e.curves_point_count(data)?;
            let mut radii=e.curves_attribute_get_floats(data,"radius",1).unwrap_or_else(|_|vec![0.01;n]);
            let mut next=sizes.iter().sum::<usize>();
            for curve in &added {
                let end=next+curve.points.len();
                if let Some(values)=&curve.radii {radii[next..end].copy_from_slice(values);}
                else{radii[next..end].fill(fallback_radius);}
                next=end;
            }
            e.curves_attribute_set_floats(data,"radius","POINT",1,&radii)?;
            if let Some(source)=&source_resolution {
                let values=source.iter().zip(&sizes).filter_map(|(&r,&n)|(n>0).then_some(r as i32))
                    .chain(added.iter().map(|a|a.resolution)).collect::<Vec<_>>();
                e.curves_set_resolution(data,&values)?;
            }
            if let Some(ty)=selection_type {
                let (curves,mut sel)=e.sculpt_curves_selection(data)?;
                let n=if curves {added.len()}else{added.iter().map(|a|a.points.len()).sum()};
                let start=sel.len()-n;
                sel[start..].fill(1.);
                if ty==0 {e.curves_bool_attribute_set(data,".selection",curves,sel.into_iter().map(|v|u8::from(v!=0.)).collect())?;}
                else{e.curves_attribute_set_floats(data,".selection",if curves{"CURVE"}else{"POINT"},1,&sel)?;}
            }
        } else if uv_changed { e.curves_attribute_set_floats(data,"surface_uv_coordinate","CURVE",2,&uv)?; }
        Ok(())
    })?;
    Ok("FINISHED")
}

pub(super) fn surface_hit(e:&NativeEngine,t:&Targets,object:Handle,surface:Handle,mouse:Vec2,warnings:&mut Vec<String>)->Rna<bool> {
    let view=gesture::View::from_context(e,t,object)?;
    let transform=view.world_to_local*super::super::mesh_edit::object_world_dmat4(e,surface)?.as_mat4();
    let Some(mesh)=e.object_polygon_mesh(surface,true,warnings)? else{return Ok(false);};
    let Some((a,b))=view.ray(mouse) else{return Ok(false);};
    Ok(Surface::new(mesh,transform)?.ray(a,b,None,false).is_some())
}
