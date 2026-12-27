use super::*;
use glam::{Mat2,Vec2,Vec4};

fn plane_normal(points:&[Vec3])->Vec3 {
    if points.len()<2 { return Vec3::X; }
    let normal=points.iter().cycle().skip(points.len()-1).zip(points).fold(Vec3::ZERO,|n,(&a,&b)| {
        n+Vec3::new((a.y-b.y)*(a.z+b.z),(a.z-b.z)*(a.x+b.x),(a.x-b.x)*(a.y+b.y))
    });
    let extent=points.iter().map(|&a|a.distance_squared(points[0])).fold(0.,f32::max);
    if normal.length()>=f32::EPSILON*(points.len() as f32*extent).max(1.) { return normal.normalize_or_zero(); }
    points.windows(2).find_map(|w| {
        let d=w[0]-w[1];
        (d!=Vec3::ZERO).then(||Vec3::new(d.y,-d.x,0.).normalize_or_zero())
    }).unwrap_or_default()
}
fn components(points:&[Vec3],normal:Vec3,[u,v]:[Vec4;2])->(f32,Vec2,Vec2) {
    let mut x=Vec3::X; let mut y=Vec3::Y; let mut o=Vec3::ZERO;
    if points.len()>2 {
        let a=(points[1]-points[0]).normalize_or_zero();
        let b=normal.cross(a).normalize_or_zero();
        if a!=Vec3::ZERO && b!=Vec3::ZERO { x=a; y=b; o=points[0]; }
    }
    let uv=|p:Vec4|Vec2::new(p.dot(u),p.dot(v));
    let a=uv(x.extend(0.)); let b=uv(y.extend(0.));
    let inv=|v:f32|if v==0. { 0. } else { 1./v };
    let det=a.perp_dot(b);
    let sign=if det==0. { 0. } else { det.signum() };
    (a.y.atan2(a.x),uv(o.extend(1.)),Vec2::new(inv(a.length()),inv(sign*b.length())))
}
fn vec2(v:Vec2)->[u8;8] {
    let mut b=[0;8];
    b[..4].copy_from_slice(&v.x.to_le_bytes()); b[4..].copy_from_slice(&v.y.to_le_bytes()); b
}
impl NativeEngine {
    pub fn gp_stroke_texture(points:&[Vec3],rows:[Vec4;2])->(f32,Vec2,Vec2) {
        components(points,plane_normal(points),rows)
    }
    pub fn gp_texture_gradient(&mut self,object:Handle,data:Handle,scene:Handle,inverse:Mat4,size:Vec2,start:Vec2,end:Vec2)->Result<()> {
        for layer in self.gp_nodes(data,None,gp::LAYER)? {
            if self.gp_layer_editable(layer)? { self.gp_auto_key_draw(data,layer,scene,true,false)?; }
        }
        let flags=self.gp_edit_styles(object)?;
        let slots=self.material_slots(object)?;
        let direction=end-start;
        if direction==Vec2::ZERO { return Ok(()); }
        let tangent=start+Vec2::new(-direction.y,direction.x);
        let rays=[start,tangent,end].map(|p| {
            let xy=(p/size*2.-Vec2::ONE);
            let a=inverse.project_point3(xy.extend(-1.));
            let b=inverse.project_point3(xy.extend(0.));
            (a,b-a)
        });
        for (layer,drawing) in self.gp_edit_drawings(data,scene,"EDIT")? {
            let v=Drawing::new(self,layer,drawing)?;
            let count=v.count(CURVE);
            let world=self.gp_layer_world(object,layer)?;
            let pos=v.attr("position");
            let (mut turns,mut offsets,mut scales)=(Vec::new(),Vec::new(),Vec::new());
            for (i,range) in v.curves() {
                if range.is_empty() || !v.editable(&flags,i)||!v.selected(i,range.clone()) { continue; }
                let points:Vec<_>=range.map(|p|Vec3::from_array(float(pos,p,[0.;3]))).collect();
                let normal=plane_normal(&points);
                let world_point=world.transform_point3(points[0]);
                let world_normal=world.transform_vector3(normal);
                let project=|(a,b):(Vec3,Vec3)|->Option<Vec3> {
                    let det=b.dot(world_normal);
                    if det==0.||!det.is_finite() { return None; }
                    Some(a+b*((world_point-a).dot(world_normal)/det))
                };
                let (Some(a),Some(middle),Some(b))=(project(rays[0]),project(rays[1]),project(rays[2])) else { continue; };
                let axis=b-a;
                let length=axis.length_squared();
                if length==0. || !length.is_finite() { continue; }
                let u=axis/length;
                let mut v_axis=u.cross(world_normal);
                if (middle-a).dot(v_axis)<0. { v_axis=-v_axis; }
                let style=slots.get(v.material(i) as usize).copied().flatten().and_then(|m|self.value(m).ok()?.follow("gp_style"));
                let radial=style.is_some_and(|s|s.int("gradient_type")==1);
                let scale=style.map_or(Vec2::ONE,|s|Vec2::from_array(s.floats("texture_scale")));
                let angle=style.map_or(0.,|s|s.float("texture_angle"));
                let offset=style.map_or(Vec2::new(-0.5,0.),|s|Vec2::from_array(s.floats("texture_offset")));
                let map=Mat2::from_angle(angle)*Mat2::from_diagonal(scale);
                let add=map*Vec2::splat(if radial {0.}else{-0.5})-offset;
                let mul=map*if radial {0.5}else{1.};
                let world_u=u.extend(-u.dot(a));
                let world_v=v_axis.extend(-v_axis.dot(a));
                let wt=world.transpose();
                let row=|x:f32,y:f32,o:f32|wt*(world_u*x+world_v*y+Vec4::W*o);
                let rows=[row(mul.x_axis.x,mul.y_axis.x,add.x),row(mul.x_axis.y,mul.y_axis.y,add.y)];
                let (turn,off,s)=components(&points,normal,rows);
                turns.push((i,turn.to_le_bytes()));
                offsets.push((i,vec2(off)));
                scales.push((i,vec2(s)));
            }
            if !turns.is_empty() {
                self.writable(drawing)?;
                self.edit(|e| {
                    patch(e,drawing.key,"uv_rotation",FLOAT,CURVE,count,[0;4],&turns)?;
                    patch(e,drawing.key,"uv_translation",FLOAT2,CURVE,count,[0;8],&offsets)?;
                    patch(e,drawing.key,"uv_scale",FLOAT2,CURVE,count,vec2(Vec2::ONE),&scales)
                })?;
            }
        }
        Ok(())
    }
}
