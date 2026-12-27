use glam::Vec2;
type Record<'a>=ba_blend::Value<'a>;

pub(super) enum Curve {
    Constant(f32),
    Identity,
    Mapping{table:Box<[f32;257]>,min:f32,step:f32,clip:Option<[f32;2]>,slopes:[f32;2]},
}
impl Curve {
    pub(super) fn read(mapping:Option<Record<'_>>)->Self {
        let Some((map,c))=mapping.and_then(|m|Some((m,m.field("cm")?.at(0)?))) else {return Self::Identity;};
        let flags=map.int("flag");
        let wrap=flags&32!=0;
        let keys:Vec<_>=c.array("curve").take(c.int("totpoint").max(0) as usize)
            .map(|k|(Vec2::new(k.float("x"),k.float("y")),k.int("flag"))).collect();
        if keys.len()<2 {return Self::Constant(keys.first().map_or(0.,|p|p.0.y));}
        let (first,last)=(keys[0].0,keys.last().unwrap().0);
        let min=map.float("clipr.xmin").min(first.x);
        let range=map.float("clipr.xmax").max(last.x)-min;
        if range<=0. {return Self::Constant(first.y);}
        let step=range/256.;
        let mut handles:Vec<_>=keys.iter().enumerate().map(|(i,&(p,f))| {
            let prev=i.checked_sub(1).map_or_else(||if wrap {last-Vec2::X*range}else{2.*p-keys[1].0},|j|keys[j].0);
            let next=keys.get(i+1).map_or_else(||if wrap {first+Vec2::X*range}else{2.*p-keys[i-1].0},|a|a.0);
            let (a,b)=(p-prev,next-p);
            if f&2!=0 { return [p-a/3.,p+b/3.]; }
            let lengths=[a.length(),b.length()].map(|v|if v==0. {1.}else{v});
            let dir=a/lengths[0]+b/lengths[1];
            let dir=dir.normalize_or_zero()/2.5614;
            let mut h=[p-dir*lengths[0],p+dir*lengths[1]];
            if f&4!=0 && (wrap || i!=0 && i+1<keys.len()) {
                if (prev.y-p.y)*(next.y-p.y)>=0. {h[0].y=p.y;h[1].y=p.y;}
                else {
                    h[0].y=if prev.y<=p.y {h[0].y.max(prev.y)}else{h[0].y.min(prev.y)};
                    h[1].y=if prev.y<=p.y {h[1].y.min(next.y)}else{h[1].y.max(next.y)};
                }
            }
            h
        }).collect();
        if keys.len()>2 && !wrap {
            let end=keys.len()-1;
            if keys[0].1&6==0 {
                let mut d=handles[1][0]-first;
                d.x=d.x.max(0.);
                if let Some(dir)=d.try_normalize() {
                    let d=dir*first.distance(handles[0][1]);
                    handles[0]=[first-d,first+d];
                }
            }
            if keys[end].1&6==0 {
                let mut d=handles[end-1][1]-last;
                d.x=d.x.min(0.);
                if let Some(dir)=d.try_normalize() {
                    let d=dir*last.distance(handles[end][0]);
                    handles[end]=[last+d,last-d];
                }
            }
        }
        let mut samples=Vec::with_capacity(32*(keys.len()-1+2*usize::from(wrap)));
        let slopes=[handles[0][0]-first,handles.last().unwrap()[1]-last].map(|d|{
            if flags&16==0 {0.}else if d.x==0. {d.y.signum()*10000.}else{d.y/d.x}
        });
        let mut segment=|a:Vec2,b:Vec2,c:Vec2,d:Vec2| {
            let (l,r)=(b-a,c-d);
            let len=l.x.abs()+r.x.abs();
            let scale=if len>d.x-a.x && len>0. {(d.x-a.x)/len}else{1.};
            let (b,c)=(a+l*scale,d+r*scale);
            let dt=1./31.;
            let f=(b-a)*(3.*dt);
            let g=(a-b*2.+c)*(3.*dt*dt);
            let h=(d-a+(b-c)*3.)*(dt*dt*dt);
            let (mut p,mut diff,mut dd)=(a,f+g+h,2.*g+6.*h);
            for _ in 0..32 {samples.push(p);p+=diff;diff+=dd;dd+=6.*h;}
        };
        if wrap {segment(last-Vec2::X*range,handles.last().unwrap()[1]-Vec2::X*range,handles[0][0],first);}
        for i in 0..keys.len()-1 {segment(keys[i].0,handles[i][1],handles[i+1][0],keys[i+1].0);}
        if wrap {segment(last,handles.last().unwrap()[1],handles[0][0]+Vec2::X*range,first+Vec2::X*range);}
        let mut index=0;
        let table=Box::new(std::array::from_fn(|i|{
            let x=min+step*i as f32;
            while index+1<samples.len() && x>=samples[index].x {index+=1;}
            let p=samples[index];
            if !wrap && (index==0 || index+1==samples.len() && x>=p.x) {
                let slope=slopes[usize::from(index!=0)];
                if (x-p.x).abs()<1e-6 {p.y}else{p.y+(x-p.x)*slope}
            } else if index==0 {p.y} else {
                let q=samples[index-1];
                let f=if p.x-q.x>f32::EPSILON {(p.x-x)/(p.x-q.x)}else{0.};
                f*q.y+(1.-f)*p.y
            }
        }));
        let clip=(flags&1!=0).then(||[map.float("clipr.ymin"),map.float("clipr.ymax")]);
        Self::Mapping{table,min,step,clip,slopes}
    }
    pub(super) fn value(&self,x:f32)->f32 {
        match self {
            Self::Identity=>x,
            Self::Constant(v)=>*v,
            Self::Mapping{table,min,step,clip,slopes}=>{
                let i=(x-min)/step;
                let v=if i<0. {table[0]+(x-min)*slopes[0]} else if i>=256. {table[256]+(x-min-256.*step)*slopes[1]}
                    else {let a=i as usize;let f=i-a as f32;(1.-f)*table[a]+f*table[a+1]};
                clip.map_or(v,|[a,b]|v.max(a).min(b))
            },
        }
    }
}

pub(super) struct Jitter {
    seed:[f32;6], amounts:[f32;6], pressure:[Curve;6], along:i64,
}
impl Jitter {
    pub(super) fn new(settings:Record<'_>,paint:Record<'_>,brush:Record<'_>,seed:u32)->Self {
        let mut state=u64::from(seed)<<16|0x330e;
        let seed=std::array::from_fn(|_|{
            state=state.wrapping_mul(0x5deece66d).wrapping_add(11)&((1u64<<48)-1);
            ((state>>17) as f32/2147483648.)*2.-1.
        });
        let flag=settings.int("flag2");
        let unified=brush.int("unified_paint_flags")&8!=0;
        let color=if unified {paint.field("unified_paint_settings").unwrap_or(paint)}else{brush};
        let color_jitter=if unified {color.int("flag")&(1<<8)!=0}else{brush.int("flag2")&(1<<10)!=0};
        let hsv=if color_jitter {color.floats::<3>("hsv_jitter")}else{[0.;3]};
        let cf=color.int("color_jitter_flag");
        let along=(flag>>3)&7|(cf&7)<<3;
        let pressure_flags=(flag>>9)&7|cf&56;
        let amounts=[settings.float("draw_random_press"),settings.float("draw_random_strength"),settings.float("uv_random"),hsv[0],hsv[1],hsv[2]];
        let keys=["curve_rand_pressure","curve_rand_strength","curve_rand_uv","curve_rand_hue","curve_rand_saturation","curve_rand_value"];
        let pressure=std::array::from_fn(|i|if amounts[i]>0. && pressure_flags&(1<<i)!=0 {
            Curve::read((if i<3 {settings}else{color}).follow(keys[i]))
        }else{Curve::Constant(1.)});
        Self{seed,amounts,pressure,along}
    }
    pub(super) fn rotation(&self)->bool {self.amounts[2]>0.}
    pub(super) fn values(&self,distance:f32,p:f32,radius:f32,alpha:f32,color:[f32;4])->(f32,f32,f32,[f32;4]) {
        let sample=|i:usize|{
            let scale=self.amounts[i]*self.pressure[i].value(p);
            if scale==0. {return 0.;}
            let value=if self.along&(1<<i)!=0 {self.seed[i]}
                else if i<3 {signed_perlin(distance/20.,self.seed[i])}
                else {signed_perlin(distance/20.,100.*self.seed[i])*0.5+0.5};
            scale*if i==3 {value-0.5}else if i>3 {value*2.-1.}else{value}
        };
        let r=if self.amounts[0]>0. {(radius*(1.+sample(0))).max(0.)}else{radius};
        let a=if self.amounts[1]>0. {(alpha+sample(1)).clamp(0.,1.)}else{alpha};
        let c=if color[3]!=0. && self.amounts[3..].iter().any(|&a|a>0.) {
            let [red,green,blue,alpha]=color;
            let max=red.max(green).max(blue);
            let chroma=max-red.min(green).min(blue);
            let hue=if chroma==0. {0.}else if max==red {(green-blue)/chroma}
                else if max==green {2.+(blue-red)/chroma}else{4.+(red-green)/chroma};
            let hue=(hue/6.+sample(3)).rem_euclid(1.)*6.;
            let sat=if max==0. {0.}else{chroma/max*(1.+sample(4))};
            let val=max*(1.+sample(5));
            let rgb=[5.,3.,1.].map(|n| {let k=(n+hue).rem_euclid(6.);val-val*sat*k.min(4.-k).clamp(0.,1.)});
            [rgb[0],rgb[1],rgb[2],alpha]
        }else{color};
        (r,a,sample(2)*std::f32::consts::PI,c)
    }
}

fn signed_perlin(x:f32,y:f32)->f32 {
    fn hash(x:i32,y:i32)->u32 {
        let mut c=0xdeadbf04u32;
        let mut a=c.wrapping_add(x as u32);
        let mut b=c.wrapping_add(y as u32);
        c=(c^b).wrapping_sub(b.rotate_left(14));
        a=(a^c).wrapping_sub(c.rotate_left(11));
        b=(b^a).wrapping_sub(a.rotate_left(25));
        c=(c^b).wrapping_sub(b.rotate_left(16));
        a=(a^c).wrapping_sub(c.rotate_left(4));
        b=(b^a).wrapping_sub(a.rotate_left(14));
        (c^b).wrapping_sub(b.rotate_left(24))
    }
    let wrap=|v:f32|v%100000.+if v.abs()>=1e6 {0.5}else{0.};
    let (x,y)=(wrap(x),wrap(y));
    let (i,j)=(x.floor() as i32,y.floor() as i32);
    let (x,y)=(x-i as f32,y-j as f32);
    let g=|u:i32,v:i32| {
        let h=hash(i+u,j+v)&7;
        let (x,y)=(x-u as f32,y-v as f32);
        let (a,b)=if h<4 {(x,2.*y)}else{(y,2.*x)};
        (if h&1!=0 {-a}else{a})+(if h&2!=0 {-b}else{b})
    };
    let fade=|v:f32|v*v*v*(v*(v*6.-15.)+10.);
    let (u,v)=(fade(x),fade(y));
    0.6616*((1.-v)*((1.-u)*g(0,0)+u*g(1,0))+v*((1.-u)*g(0,1)+u*g(1,1)))
}
