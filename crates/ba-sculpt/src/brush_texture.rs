use glam::{Mat4,Quat,Vec2,Vec3,Vec4};

#[derive(Clone,Copy)]
pub struct TextureProjection {
    pub clip:Mat4,
    pub viewport:Vec2,
    pub pixels:f32,
}

pub struct BrushTexture {
    pub mapping:i64,
    pub rotation:f32,
    pub angle_flags:i64,
    pub random_angle:f32,
    pub stencil_position:Vec2,
    pub stencil_size:Vec2,
    pub stroke_random:Vec<(Option<Vec2>,f32)>,
    pub sample:Box<dyn Fn(Vec3)->Vec4+Send+Sync>,
}

/// Paint settings that remain available to modal tools after a stroke.
#[derive(Clone,Copy,Default)]
pub struct TextureSampling {
    pub mouse:Vec2,
    pub pixels:f32,
    pub start_pixels:f32,
    pub rotation:f32,
}

pub struct TextureDab<'a> {
    texture:&'a BrushTexture,
    screen:Option<TextureProjection>,
    mirror:Vec3,
    inverse_rotation:Quat,
    tile:Vec3,
    origin:Vec3,
    local_x:Vec3,
    local_y:Vec3,
    mouse:Vec2,
    scale:f32,
    rotation:Vec2,
}

impl BrushTexture {
    pub fn expand_intensity(&self,p:Vec3,state:TextureSampling)->f32 {
        if self.mapping==2 {return (self.sample)(p).w;}
        // Expand passes object coordinates directly rather than projecting a
        // vertex into the brush stamp's screen coordinates.
        let mut rotation=-self.rotation;
        let mut xy=p.truncate();
        match self.mapping {
            0|4=>{
                xy=(xy-state.mouse)*state.pixels.recip();
                rotation-=state.rotation;
            }
            1=>xy*=state.start_pixels.recip(),
            5=>xy-=self.stencil_position,
            _=>xy=Vec2::ZERO,
        }
        if rotation.abs()>0.001 {
            let angle=xy.y.atan2(xy.x)+rotation;
            xy=Vec2::new(angle.cos(),angle.sin())*xy.length();
        }
        if self.mapping==5 {
            if xy.abs().cmpgt(self.stencil_size).any() {return 0.;}
            xy/=self.stencil_size;
        }
        (self.sample)(xy.extend(0.)).w
    }

    pub fn dab(&self,projection:Option<TextureProjection>,mirror:Vec3,rotation:Quat,tile:Vec3,
        origin:Vec3,normal:Vec3,screen_x:Vec3,mouse:Vec2,motion:Vec2,index:usize,radius:f32,size_factor:f32)->TextureDab<'_> {
        let pixels=projection.map_or(1.,|p|p.pixels);
        let random=|n|super::filter_mesh::hash_2d((index as u32).wrapping_mul(4).wrapping_add(n),0) as f32/u32::MAX as f32;
        let mut angle=self.rotation;
        if matches!(self.mapping,0|3|4) {
            if self.angle_flags&2!=0 && motion!=Vec2::ZERO {angle+=motion.y.atan2(motion.x)+std::f32::consts::FRAC_PI_2;}
            if self.angle_flags&1!=0 {
                angle+=self.stroke_random.get(index).map_or_else(||(random(2)-0.5)*self.random_angle,|&(_,angle)|angle);
            }
        }
        let (sin,cos)=angle.sin_cos();
        let mut local_x=Vec3::ZERO;
        let mut local_y=Vec3::ZERO;
        if self.mapping==3 {
            let sy=normal.cross(screen_x).try_normalize().unwrap_or_else(||normal.any_orthonormal_vector());
            let sx=sy.cross(normal);
            let motion=sx*cos+sy*sin;
            local_y=normal.cross(motion).normalize_or_zero()/radius;
            local_x=local_y.cross(normal);
        }
        let mouse=match self.mapping {
            0=>mouse,
            4=>self.stroke_random.get(index).map_or_else(||Vec2::new(random(0),random(1))*(pixels*size_factor),|&(point,_)|point.unwrap_or(mouse)),
            5=>self.stencil_position,
            _=>Vec2::ZERO,
        };
        let scale=match self.mapping{0|4=>(pixels*size_factor).recip(),1=>pixels.recip(),_=>1.};
        TextureDab{texture:self,screen:projection,mirror,inverse_rotation:rotation.conjugate(),tile,origin,
            local_x,local_y,mouse,scale,rotation:Vec2::new(cos,-sin)}
    }
}

impl TextureDab<'_> {
    pub fn rgba(&self,p:Vec3)->Vec4 {
        let p=p-self.tile;
        if self.texture.mapping==2{return (self.texture.sample)(p);}
        let p=(self.inverse_rotation*p)*self.mirror;
        if self.texture.mapping==3 {
            let q=p-self.origin;
            return (self.texture.sample)(Vec3::new(q.dot(self.local_x),q.dot(self.local_y),0.));
        }
        let Some(screen)=self.screen else{return Vec4::ONE;};
        let q=screen.clip*p.extend(1.);
        if q.w==0.{return Vec4::ZERO;}
        let xy=(Vec2::ONE+q.truncate().truncate()/q.w)*screen.viewport*0.5;
        let p=(xy-self.mouse)*self.scale;
        let p=Vec2::new(self.rotation.x*p.x-self.rotation.y*p.y,self.rotation.y*p.x+self.rotation.x*p.y);
        let p=if self.texture.mapping==5 {
            if p.abs().cmpgt(self.texture.stencil_size).any() || self.texture.stencil_size.min_element()<=0.{return Vec4::ZERO;}
            p/self.texture.stencil_size
        }else{p};
        (self.texture.sample)(p.extend(0.))
    }
}
