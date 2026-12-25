use super::*;
use super::super::{Placement, Shape, add_mesh};

pub(super) fn quad_sphere(e: &mut NativeEngine, k: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let segments=count(k,"segments",4,1,500)?;
    let method=choice(k,"method","EVEN_AREA",&["EVEN_AREA","EVEN_ANGLE"])?;
    let radius=number(k,"radius",1.,0.,1e12)?;
    let calc_uvs=flag(k,"calc_uvs",true)?;
    let placement=Placement::of(k)?;
    let shape=construct(segments,method=="EVEN_AREA",radius,calc_uvs);
    if t.active(e).is_some_and(|o|e.value(o).is_ok_and(|v|v.int("mode")==1 && v.int("type")==1)) {
        return super::super::mesh_edit::add_edit_primitive(e,t,shape,&placement,calc_uvs);
    }
    add_mesh(e,"Quadsphere",shape,&placement,calc_uvs,false,None)?;
    DONE
}

fn construct(n: usize, area: bool, radius: f32, uvs: bool) -> Shape {
    let stride=n+1;
    let cap=stride*stride;
    let perimeter=4*n;
    let index=|[x,y,z]:[usize;3]| {
        if z==0{return y*stride+x;}
        if z==n{return cap+(n-1)*perimeter+y*stride+x;}
        let p=if y==0{x}else if x==n{n+y}else if y==n{3*n-x}else{4*n-y};
        cap+(z-1)*perimeter+p
    };
    let ring=|p:usize,z|match (p%perimeter)/n {
        0=>[p%n,0,z],
        1=>[n,p%n,z],
        2=>[n-p%n,n,z],
        _=>[0,n-p%n,z],
    };
    let mut shape=Shape {
        positions:Vec::with_capacity(6*n*n+2),
        edges:Vec::with_capacity(12*n*n),
        faces:Vec::with_capacity(6*n*n),
        uvs:Vec::with_capacity(if uvs{24*n*n}else{0}),
    };
    let mapped:Vec<_>=(0..=n).map(|i| {
        if i==0 {return -1.;}
        if i==n {return 1.;}
        let t=2.*i as f64/n as f64-1.;
        if !area{return (t*std::f64::consts::FRAC_PI_4).tan();}
        // The separable 5.3 projection fitted in t²; independent 43- and 53-segment
        // grids give a maximum axis-ratio deviation of 1.4e-7 from Blender.
        let x=t*t;
        t*[0.7348143895,0.1848425216,0.0557594656,0.0172689124,0.0044481656,
            0.0029981523,-0.0008716055,0.0007399985]
            .into_iter().rev().fold(0.,|p,a|p*x+a)
    }).collect();
    let mut vertex=|p:[usize;3]| {
        let co=DVec3::from_array(p.map(|v|mapped[v])).normalize()*f64::from(radius);
        shape.positions.push(co.as_vec3().to_array());
        let a=index(p) as i32;
        for axis in 0..3 {
            if p[axis]==n || !(0..3).any(|j|j!=axis && (p[j]==0||p[j]==n)) {continue;}
            let mut q=p;
            q[axis]+=1;
            shape.edges.push([a,index(q) as i32]);
        }
    };
    for z in 0..=n {
        if z==0||z==n {
            for y in 0..=n {for x in 0..=n {vertex([x,y,z]);}}
        }else{
            for p in 0..perimeter{vertex(ring(p,z));}
        }
    }
    let mut face=|corners:[[usize;3];4],side:usize| {
        shape.faces.push(corners.into_iter().map(|p|index(p) as i32).collect());
        if !uvs{return;}
        for [x,y,z] in corners {
            let [x,y,z]=[x,y,z].map(|a| a as f32/(4*n) as f32);
            let (u,v)=match side {
                0=>(0.375+z,1.-x),
                1=>(0.375+z,0.75-y),
                2=>(0.375+z,0.25+x),
                3=>(0.375+z,y),
                4=>(0.125+x,0.75-y),
                _=>(0.875-x,0.75-y),
            };
            shape.uvs.push([u,v]);
        }
    };
    for y in 0..n {
        for p in 0..perimeter {
            face([ring(p,y),ring(p+1,y),ring(p+1,y+1),ring(p,y+1)],p/n);
        }
    }
    for y in 0..n {for x in 0..n {
        face([[x,y+1,0],[x+1,y+1,0],[x+1,y,0],[x,y,0]],4);
        face([[x+1,y+1,n],[x,y+1,n],[x,y,n],[x+1,y,n]],5);
    }}
    shape
}
