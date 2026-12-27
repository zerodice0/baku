use super::suzanne;
use super::super::{Kind, NativeEngine, Placement, Rna, ShimError, Targets, choice, count, mesh_edit, number, object_author, vector3, viewport, SIZE_MAX};
use crate::primitive_mesh::{Shape, face_edges, ico_sphere, write_shape};
use glam::{EulerRot, Mat3, Quat, Vec2, Vec3};
use serde_json::{Map, Value, json};
use std::f32::consts::{PI, TAU};


const VERTICES_MAX: u32 = 10_000_000;

/// A primitive's keywords multiply: its vertices and face corners must be ones a mesh's 32-bit
/// indices can address. No other bound is put on its size.
fn addressable(vertices: usize) -> Rna<()> {
    if vertices.saturating_mul(4) > i32::MAX as usize {
        return Err(ShimError::range(format!(
            "the primitive would have {vertices} vertices, more than a mesh's indices can address"
        )));
    }
    Ok(())
}


/// Blender's `sin_cos_from_fraction`: reduce by octant so circle points are exactly symmetric.
fn sin_cos_fraction(i: i32, n: i32) -> (f32, f32) {
    let (mut numerator, denominator) = (8 * i64::from(i), 8 * i64::from(n));
    let (swap, sign) = match (numerator / i64::from(n)) as u32 {
        0 => (false, 1.),
        1 | 2 => { numerator = denominator / 4 - numerator; (true, 1.) }
        3 | 4 => { numerator = denominator / 2 - numerator; (false, -1.) }
        5 | 6 => { numerator -= denominator * 3 / 4; (true, -1.) }
        _ => { numerator -= denominator; (false, 1.) }
    };
    let angle = (2. * PI) * (numerator as f32 / denominator as f32);
    let (s, c) = (angle.sin(), angle.cos() * sign);
    if swap { (c, s) } else { (s, c) }
}

fn plane(size: f32) -> Shape {
    let h = size / 2.;
    Shape {
        positions: vec![[-h, -h, 0.], [h, -h, 0.], [-h, h, 0.], [h, h, 0.]],
        faces: vec![vec![0, 1, 3, 2]],
        edges: Vec::new(),
        uvs: vec![[0., 0.], [1., 0.], [1., 1.], [0., 1.]],
    }
}

pub(super) fn cube(size: f32) -> Shape {
    let h = size / 2.;
    let positions = (0..8)
        .map(|i| {
            let sign = |bit: i32| if i & bit != 0 { h } else { -h };
            [sign(4), sign(2), sign(1)]
        })
        .collect();
    let faces = vec![
        vec![0, 1, 3, 2],
        vec![2, 3, 7, 6],
        vec![6, 7, 5, 4],
        vec![4, 5, 1, 0],
        vec![2, 6, 4, 0],
        vec![7, 3, 1, 5],
    ];
    // The same cross unwrap as the native stage, reordered for Blender's
    // primitive vertex order and each face's starting corner.
    let uvs = [(5, 1), (4, 1), (3, 1), (2, 1), (0, 1), (1, 2)]
        .into_iter()
        .flat_map(|(face, start)| {
            (0..4).map(move |corner| {
                ba_native_script::primitives::CUBE_UV_CROSS[face * 4 + (start + corner) % 4]
            })
        })
        .collect();
    Shape {
        positions,
        faces,
        edges: vec![
            [2, 0], [0, 1], [1, 3], [3, 2], [6, 2], [3, 7],
            [7, 6], [4, 6], [7, 5], [5, 4], [0, 4], [5, 1],
        ],
        uvs,
    }
}

/// Position of each point in the node array after Blender's `kdtree_balance`.
fn kd_order(points:&[[f32;3]])->Vec<u32> {
    fn balance(nodes:&mut [u32],points:&[[f32;3]],axis:usize) {
        let n=nodes.len();
        if n<=1 {return;}
        let (mut left,mut right,median)=(0,n-1,n/2);
        while right>left {
            let co=points[nodes[right] as usize][axis];
            let (mut i,mut j)=(left as isize-1,right);
            loop {
                i+=1;
                while points[nodes[i as usize] as usize][axis]<co {i+=1;}
                j-=1;
                while points[nodes[j] as usize][axis]>co&&j>left {j-=1;}
                if i>=j as isize {break;}
                nodes.swap(i as usize,j);
            }
            let i=i as usize;
            nodes.swap(i,right);
            if i>=median {right=i-1;}
            if i<=median {left=i+1;}
        }
        let (low,high)=nodes.split_at_mut(median);
        balance(low,points,(axis+1)%3);
        balance(&mut high[1..],points,(axis+1)%3);
    }
    let mut nodes:Vec<u32>=(0..points.len() as u32).collect();
    balance(&mut nodes,points,0);
    let mut order=vec![0;points.len()];
    for (at,&node) in nodes.iter().enumerate() {order[node as usize]=at as u32;}
    order
}

fn uv_sphere(segments:usize,rings:usize,radius:f32,calc_uvs:bool)->Shape {
    if radius==0. {
        return Shape {positions:vec![[0.;3]],faces:Vec::new(),edges:Vec::new(),uvs:Vec::new()};
    }
    // Blender extrudes the +Y meridian `segments` times, rotating each copy from the
    // previous one, and remove_doubles keeps one of each first/last meridian pair.
    let width=rings+1;
    let angle=(-(std::f64::consts::PI*2.)/segments as f64) as f32;
    let (si,co)=(angle.sin(),angle.cos());
    let mut copies=Vec::with_capacity((segments+1)*width);
    copies.extend((0..=rings).map(|i| {
        let (s,c)=sin_cos_fraction(i as i32,2*rings as i32);
        [0.,radius*s,radius*c]
    }));
    for k in width..(segments+1)*width {
        let [x,y,z]=copies[k-width];
        copies.push([x*co+y*-si,x*si+y*co,z]);
    }
    let order=kd_order(&copies);
    // Equal coordinates keep the lower index; otherwise the first in tree order survives.
    let keep_last:Vec<bool>=(1..rings).map(|i| {
        let last=segments*width+i;
        copies[last]!=copies[i] && order[last]<order[i]
    }).collect();
    let mut positions=Vec::with_capacity(2+segments*(rings-1));
    let mut first=vec![0i32;width];
    for i in 0..=rings {
        if i==0||i==rings||!keep_last[i-1] {
            first[i]=positions.len() as i32;
            positions.push(copies[i]);
        }
    }
    let base=positions.len();
    for j in 1..segments {
        positions.extend_from_slice(&copies[j*width+1..j*width+rings]);
    }
    for i in 1..rings {
        if keep_last[i-1] {
            first[i]=positions.len() as i32;
            positions.push(copies[segments*width+i]);
        }
    }
    let at=|j:usize,i:usize| match i {
        0=>first[0],
        i if i==rings=>first[rings],
        _ if j==0=>first[i],
        _=>(base+(rings-1)*(j-1)+i-1) as i32,
    };
    let mut edges=Vec::with_capacity(segments*(2*rings-1));
    let mut faces=Vec::with_capacity(segments*rings);
    edges.extend((0..rings).map(|i|[at(0,i),at(0,i+1)]));
    for j in 0..segments {
        let next=(j+1)%segments;
        if next!=0 {edges.extend((1..rings-1).map(|i|[at(next,i),at(next,i+1)]));}
        edges.extend((1..rings).map(|i|[at(j,i),at(next,i)]));
        faces.push(vec![at(j,1),at(j,0),at(next,1)]);
        for i in 1..rings-1 {
            faces.push(vec![at(j,i+1),at(j,i),at(next,i),at(next,i+1)]);
        }
        faces.push(vec![at(j,rings),at(j,rings-1),at(next,rings-1)]);
    }
    for j in 1..segments {edges.extend([[at(j,0),at(j,1)],[at(j,rings-1),at(j,rings)]]);}
    let mut uvs=Vec::new();
    if calc_uvs {
        let longitude=|x:f32,y:f32| {
            let theta=y.atan2(x);
            0.5+(if (theta-PI).abs()<0.0001 {-PI}else{theta})/TAU
        };
        let point_uv:Vec<_>=positions.iter().map(|&[x,y,z]| {
            let length=Vec3::new(x,y,z).length();
            [longitude(x,y),1.-(z/length).clamp(-1.,1.).acos()/PI]
        }).collect();
        uvs.reserve_exact(segments*(rings*4-2));
        for f in &faces {
            let pole=f.len()==3;
            let pole_u=if pole {
                let (x,y)=f.iter().fold((0.,0.),|(x,y),&i| {
                    let p=positions[i as usize];
                    (x+p[0],y+p[1])
                });
                longitude(x/3.,y/3.)
            }else{0.};
            let start=uvs.len();
            for &i in f {
                let p=positions[i as usize];
                let mut uv=point_uv[i as usize];
                if pole&&p[0].abs()<0.0001&&p[1].abs()<0.0001 {uv[0]=pole_u;}
                uvs.push(uv);
            }
            let max=uvs[start..].iter().map(|uv|uv[0]).fold(0.,f32::max);
            for uv in &mut uvs[start..] {if max-uv[0]>0.5 {uv[0]+=1.;}}
        }
    }
    Shape {positions,faces,edges,uvs}
}

fn frustum(vertices: usize, bottom: f32, top: f32, depth: f32, caps: &str) -> Shape {
    let n = vertices as i32;
    let h = depth * 0.5;
    let fan = caps == "TRIFAN";
    let capped = caps != "NOTHING";
    let radii = [bottom,top];
    let ends = [-h,h];
    let mut positions = Vec::with_capacity(2*vertices+2);
    let mut centers = [0;2];
    if fan {
        for z in 0..2 {
            if radii[z] == 0. {continue;}
            centers[z] = positions.len() as i32;
            positions.push([0.,0.,ends[z]]);
        }
    }
    let mut rings = [Vec::with_capacity(vertices),Vec::with_capacity(vertices)];
    let mut apex = [0;2];
    for i in 0..n {
        let (s,c) = sin_cos_fraction(i,n);
        for z in 0..2 {
            if radii[z] == 0. && i+1 != n { continue; }
            let j = positions.len() as i32;
            if radii[z] == 0. { apex[z] = j; }
            rings[z].push(j);
            positions.push([s*radii[z],c*radii[z],ends[z]]);
        }
    }
    let at = |z:usize,i:i32| if radii[z] == 0. {apex[z]} else {rings[z][(i%n) as usize]};
    let cap_uv = |v:i32,z:usize| {
        let p = positions[v as usize];
        let r = if capped {0.24} else {0.5};
        let k = r / if radii[z] == 0. {radii[1-z]} else {radii[z]};
        [if capped {if z == 0 {0.75} else {0.25}} else {0.5} + p[0]*k,
         if capped {0.25} else {0.5} + p[1]*k]
    };
    let mut faces = Vec::with_capacity(if fan {3*vertices} else {vertices+2});
    let mut uvs = Vec::new();
    let mut edges = Vec::new();
    let cap_face = |f: Vec<i32>, z:usize, faces: &mut Vec<Vec<i32>>, uvs: &mut Vec<[f32;2]>| {
        uvs.extend(f.iter().map(|&v|cap_uv(v,z)));
        faces.push(f);
    };
    for i in 0..n {
        let [a,b,c,d] = [at(0,i),at(1,i),at(1,i+1),at(0,i+1)];
        if fan {
            if bottom != 0. {cap_face(vec![centers[0],a,d],0,&mut faces,&mut uvs);}
            if top != 0. {cap_face(vec![centers[1],c,b],1,&mut faces,&mut uvs);}
        }
        if caps == "NGON" && i == n-2 {
            if top != 0. {
                cap_face((0..n).map(|j|at(1,(n+1-j)%n)).collect(),1,&mut faces,&mut uvs);
            } else if bottom != 0. {
                cap_face(rings[0].clone(),0,&mut faces,&mut uvs);
            }
        }
        if bottom != 0. && top != 0. {
            let x0 = 1.-i as f32/n as f32;
            let x1 = 1.-(i+1) as f32/n as f32;
            let y = if capped {0.5} else {0.};
            faces.push(vec![a,b,c,d]);
            uvs.extend([[x0,y],[x0,1.],[x1,1.],[x1,y]]);
            if !fan && i+1 < n {
                edges.push([d,a]);
                if capped { edges.push([b,c]); }
                if i == 0 {edges.push([a,b]);}
                if !capped {edges.push([b,c]);}
                edges.push([c,d]);
            }
        } else if top == 0. && bottom != 0. {
            cap_face(vec![a,b,d],1,&mut faces,&mut uvs);
            if !fan && i+1 < n {
                edges.push([d,a]);
                if i == 0 {edges.push([a,b]);}
                edges.push([b,d]);
            }
        } else if bottom == 0. && top != 0. {
            cap_face(vec![a,b,c],0,&mut faces,&mut uvs);
        }
    }
    if !fan && bottom != 0. && top != 0. {
        edges.extend([[at(0,0),at(0,n-1)],[at(1,n-1),at(1,0)]]);
    } else if !fan && bottom != 0. {
        edges.push([at(0,0),at(0,n-1)]);
    }
    if caps == "NGON" && bottom != 0. && top != 0. {
        cap_face(rings[0].clone(),0,&mut faces,&mut uvs);
    }
    Shape { positions, edges, faces, uvs }
}

fn grid(xs: usize, ys: usize, size: f32) -> Shape {
    let mut positions = Vec::with_capacity((xs + 1) * (ys + 1));
    for y in 0..=ys {
        for x in 0..=xs {
            positions.push([
                size * (x as f32 / xs as f32 - 0.5),
                size * (y as f32 / ys as f32 - 0.5),
                0.,
            ]);
        }
    }
    let at = |x: usize, y: usize| (y * (xs + 1) + x) as i32;
    let mut edges = Vec::with_capacity(xs * (ys + 1) + ys * (xs + 1));
    let mut faces = Vec::with_capacity(xs * ys);
    let mut uvs = Vec::with_capacity(xs * ys * 4);
    let xf = xs as f32;
    let yf = ys as f32;
    for y in 0..ys {
        for x in 0..xs {
            let corners = [at(x, y), at(x + 1, y), at(x + 1, y + 1), at(x, y + 1)];
            let [a, b, c, d] = corners;
            // BM_edges_from_verts_ensure visits the closing edge first.
            if x == 0 { edges.push([d, a]); }
            if y == 0 { edges.push([a, b]); }
            edges.extend([[b, c], [c, d]]);
            faces.push(corners.to_vec());
            let u0 = x as f32 / xf;
            let u1 = (x + 1) as f32 / xf;
            let v0 = y as f32 / yf;
            let v1 = (y + 1) as f32 / yf;
            uvs.extend([[u0, v0], [u1, v0], [u1, v1], [u0, v1]]);
        }
    }
    Shape { positions, faces, edges, uvs }
}

fn circle(vertices: usize, radius: f32, fill: &str) -> Shape {
    let n = vertices as i32;
    let fan = fill == "TRIFAN";
    let start = i32::from(fan);
    let mut positions = Vec::with_capacity(vertices+start as usize);
    let mut uv = Vec::with_capacity(positions.capacity());
    if fan { positions.push([0.;3]); uv.push([0.5;2]); }
    for i in 0..n {
        let (s,c) = sin_cos_fraction(i,n);
        positions.push([-radius*s,radius*c,0.]);
        uv.push([0.5-0.5*s,0.5+0.5*c]);
    }
    let mut faces = Vec::new();
    let mut edges = Vec::with_capacity(if fan {2*vertices} else {vertices});
    if fan {
        for i in 1..=n {
            let j = 1+i%n;
            edges.push([j,i]);
            if i != n {edges.push([j,0]);}
            if i == 1 {edges.push([0,1]);}
            faces.push(vec![0,i,j]);
        }
    } else {
        edges.extend((1..n).map(|i|[i,i-1]));
        edges.push([0,n-1]);
        if fill == "NGON" {faces.push((0..n).collect());}
    }
    let uvs = faces.iter().flatten().map(|&i|uv[i as usize]).collect();
    Shape { positions,edges,faces,uvs }
}


fn torus(
    major_segments: usize,
    minor_segments: usize,
    major_radius: f32,
    minor_radius: f32,
) -> Shape {
    let total = major_segments * minor_segments;
    let mut positions = Vec::with_capacity(total);
    let mut faces = Vec::with_capacity(total);
    let mut uvs = Vec::with_capacity(total * 4);
    let major_f = major_segments as f32;
    let minor_f = minor_segments as f32;
    // Blender starts each axis close to the middle of the map, keeping the
    // upper edge of the face at the seam so adjacent faces do not straddle it.
    let u_step = 1.0 / major_segments as f64;
    let v_step = 1.0 / minor_segments as f64;
    let mut u0 = 0.5 + (0.5 % u_step);
    let v_start = 0.5 + (0.5 % v_step);
    for i in 0..major_segments {
        let phi = TAU * i as f32 / major_f;
        let (sp, cp) = phi.sin_cos();
        let u1 = u0 + u_step;
        let mut v_min = v_start;
        for j in 0..minor_segments {
            let theta = TAU * j as f32 / minor_f;
            let (st, ct) = theta.sin_cos();
            let r = major_radius + ct * minor_radius;
            positions.push([r * cp, r * sp, st * minor_radius]);
            let i_next = (i + 1) % major_segments;
            let j_next = (j + 1) % minor_segments;
            let v0 = (i * minor_segments + j) as i32;
            let v1 = (i_next * minor_segments + j) as i32;
            let v2 = (i_next * minor_segments + j_next) as i32;
            let v3 = (i * minor_segments + j_next) as i32;
            faces.push(vec![v0, v1, v2, v3]);
            let v_max = v_min + v_step;
            let [u0, u1, v0, v1] = [u0, u1, v_min, v_max].map(|v| v as f32);
            uvs.extend([[u0, v0], [u1, v0], [u1, v1], [u0, v1]]);
            v_min = if v_max > 1.0 - v_step / 2.0 { v_max - 1.0 } else { v_max };
        }
        u0 = if u1 > 1.0 - u_step / 2.0 { u1 - 1.0 } else { u1 };
    }
    Shape {
        positions,
        faces,
        edges: Vec::new(),
        uvs,
    }
}

fn monkey(size: f32, uvs: bool) -> Shape {
    let mut positions = Vec::with_capacity(507);
    let mut vertices = [[0; 271]; 2];
    let unit = size / 256.;
    for (i, [x,y,z]) in suzanne::VERTICES.into_iter().enumerate() {
        let x = (i32::from(x) + 127) as f32;
        let point = [unit*x, -unit*f32::from(z), unit*f32::from(y)];
        vertices[0][i] = positions.len() as i32;
        positions.push(point);
        if x == 0. {
            vertices[1][i] = vertices[0][i];
        } else {
            vertices[1][i] = positions.len() as i32;
            positions.push([-point[0],point[1],point[2]]);
        }
    }
    let mut faces = Vec::with_capacity(500);
    for (i, [a,b,c,d]) in suzanne::FACES.into_iter().enumerate() {
        for (side, ordered) in [[a,b,c,d], [c,b,a,d]].into_iter().enumerate() {
            let n = if c == d { 3 } else { 4 };
            faces.push(ordered[..n].iter().map(|&d| vertices[side][(i as i32 + i32::from(d) - 4) as usize]).collect());
        }
    }
    let uvs = if uvs { suzanne::UVS.as_chunks::<2>().0.to_vec() } else { Vec::new() };
    Shape { positions, faces, edges: Vec::new(), uvs }
}

fn quad_sphere(n: usize, even_area: bool, radius: f32, calc_uvs: bool) -> Shape {
    let stride = n + 1;
    let cap = stride * stride;
    let perimeter = 4*n;
    let index = |[x,y,z]: [usize;3]| {
        if z == 0 { return y*stride+x; }
        if z == n { return cap+(n-1)*perimeter+y*stride+x; }
        let p = if y == 0 { x } else if x == n { n+y } else if y == n { 3*n-x } else { 4*n-y };
        cap+(z-1)*perimeter+p
    };
    let (angle,scale) = if even_area { (0.8687_f32,0.845878184_f32) } else { (std::f32::consts::FRAC_PI_4,1.) };
    let mapped: Vec<_> = (0..=n).map(|i| match i {
        0 => -1., i if i == n => 1., i => (((2*i) as f32 - n as f32)/n as f32*angle).tan()*scale,
    }).collect();
    let mut positions = Vec::with_capacity(6*n*n+2);
    let mut vertex = |p: [usize;3]| {
        positions.push((Vec3::from_array(p.map(|v| mapped[v])).normalize()*radius).to_array());
    };
    for z in 0..=n {
        if z == 0 || z == n {
            for y in 0..=n { for x in 0..=n { vertex([x,y,z]); } }
        } else {
            for p in 0..perimeter {
                vertex(match p/n { 0=>[p%n,0,z],1=>[n,p%n,z],2=>[n-p%n,n,z],_=>[0,n-p%n,z] });
            }
        }
    }
    let corners = [[0,1,3,2],[2,3,7,6],[6,7,5,4],[4,5,1,0],[2,6,4,0],[7,3,1,5]];
    let atlas = [[0.375,0.],[0.375,0.25],[0.375,0.5],[0.375,0.75],[0.125,0.5],[0.625,0.5]];
    let mut faces = Vec::with_capacity(6*n*n);
    let mut uvs = Vec::with_capacity(if calc_uvs {24*n*n} else {0});
    let step = 0.25/n as f32;
    for ([c,u,_,v],[u0,v0]) in corners.into_iter().zip(atlas) {
        let grid = |corner: i32| glam::IVec3::new((corner>>2)&1,(corner>>1)&1,corner&1);
        let origin = grid(c);
        let a = grid(u)-origin;
        let b = grid(v)-origin;
        for y in 0..n {
            for x in 0..n {
                let q = origin*n as i32+a*x as i32+b*y as i32;
                let mut p = [q,q+a,q+a+b,q+b];
                let flip = (2*x+1<n) != (2*y+1<n);
                if flip { p.rotate_left(1); }
                faces.push(p.into_iter().map(|q| index(q.to_array().map(|v|v as usize)) as i32).collect());
                if calc_uvs {
                    let (lo,hi) = ([u0+step*x as f32,v0+step*y as f32],[u0+step*(x+1) as f32,v0+step*(y+1) as f32]);
                    let mut uv = [lo,[hi[0],lo[1]],hi,[lo[0],hi[1]]];
                    if flip { uv.rotate_left(1); }
                    uvs.extend(uv);
                }
            }
        }
    }
    Shape { positions, faces, edges: Vec::new(), uvs }
}

fn placement(e: &NativeEngine, t: &Targets, k: &Map<String, Value>) -> Rna<Placement> {
    let align = choice(k, "align", "WORLD", &["WORLD", "VIEW", "CURSOR"])?;
    let scene = t.scene(e)?;
    let location = vector3(k, "location")?.map_or_else(|| e.get_json(scene, "cursor.location"), Ok)?;
    let mut rotation = vector3(k, "rotation")?;
    if rotation.is_none() && align != "WORLD" {
        let q = if align == "CURSOR" {
            let data: [f32;16] = serde_json::from_value(e.get_json(scene, "cursor.matrix")?)
                .map_err(|err| ShimError::invalid(err.to_string()))?;
            Quat::from_mat3(&Mat3::from_mat4(glam::Mat4::from_cols_array(&data)))
        } else if let Some(rv) = viewport::region_data(e, t) {
            let [w,x,y,z] = rv.floats::<4>("viewquat");
            let q = Quat::from_xyzw(x,y,z,-w);
            if q.length_squared() > 0. { q.normalize() } else { Quat::IDENTITY }
        } else {
            Quat::IDENTITY
        };
        let (z,y,x) = q.to_euler(EulerRot::ZYX);
        rotation = Some(json!([x,y,z]));
    }
    Ok(Placement { location: Some(location), rotation, scale: vector3(k,"scale")?, matrix: None,
        enter_editmode: object_author::flag(k, "enter_editmode", false)? })
}

pub(in crate::native_script_ops::ops) fn add(op: &str, e: &mut NativeEngine, kwargs: &Map<String, Value>, t: &Targets) -> Rna<&'static str> {
    const FILL: &[&str] = &["NOTHING", "NGON", "TRIFAN"];
    let bmesh = op != "mesh.primitive_torus_add";
    let calc_uvs = object_author::flag(kwargs,"calc_uvs",true)? && object_author::flag(kwargs,"generate_uvs",true)?;
    let mut torus_args;
    let args = if op == "mesh.primitive_torus_add" {
        // RNA validates alignment before AddObjectHelper substitutes the preference.
        choice(kwargs, "align", "WORLD", &["WORLD", "VIEW", "CURSOR"])?;
        torus_args = kwargs.clone();
        if !torus_args.contains_key("rotation") {
            torus_args.remove("align");
        } else if torus_args.get("align").is_some_and(|align| align != "WORLD") {
            torus_args.remove("rotation");
        }
        &torus_args
    } else {
        kwargs
    };
    let mut placement = placement(e,t,args)?;
    // The monkey faces -Y, so a view alignment turns it upright (`align_axis` 'Y').
    if op == "mesh.primitive_monkey_add" && args.get("align").is_some_and(|align| align == "VIEW")
        && !args.contains_key("rotation") && viewport::region_data(e, t).is_some()
        && let Some([x, y, z]) = placement.rotation.take().and_then(|v| serde_json::from_value::<[f32; 3]>(v).ok())
    {
        placement.rotation = Some(json!([x - std::f32::consts::FRAC_PI_2, y, z]));
    }
    // Blender's exec of these ignores `scale`.
    if matches!(op,"mesh.primitive_plane_add"|"mesh.primitive_circle_add"|"mesh.primitive_grid_add"|"mesh.primitive_monkey_add") {
        placement.scale = None;
    }
    let (name, mut shape) = match op {
        "mesh.primitive_plane_add" => {
            ("Plane", plane(number(kwargs, "size", 2., 0., SIZE_MAX)?))
        }
        "mesh.primitive_cube_add" => ("Cube", cube(number(kwargs, "size", 2., 0., SIZE_MAX)?)),
        "mesh.primitive_uv_sphere_add" => {
            let segments = count(kwargs, "segments", 32, 3, 100_000)?;
            let rings = count(kwargs, "ring_count", 16, 3, 100_000)?;
            addressable(segments.saturating_mul(rings))?;
            (
                "Sphere",
                uv_sphere(segments,rings,number(kwargs,"radius",1.,0.,SIZE_MAX)?,calc_uvs),
            )
        }
        "mesh.primitive_cylinder_add" => {
            let radius = number(kwargs, "radius", 1., 0., SIZE_MAX)?;
            (
                "Cylinder",
                frustum(
                    count(kwargs, "vertices", 32, 3, VERTICES_MAX)?,
                    radius,
                    radius,
                    number(kwargs, "depth", 2., 0., SIZE_MAX)?,
                    choice(kwargs, "end_fill_type", "NGON", FILL)?,
                ),
            )
        }
        "mesh.primitive_cone_add" => {
            let bottom = number(kwargs, "radius1", 1., 0., SIZE_MAX)?;
            let top = number(kwargs, "radius2", 0., 0., SIZE_MAX)?;
            if bottom == 0. && top == 0. {
                return Err(ShimError::value(
                    "radius1 and radius2 are both 0: the cone has no surface",
                ));
            }
            (
                "Cone",
                frustum(
                    count(kwargs, "vertices", 32, 3, VERTICES_MAX)?,
                    bottom,
                    top,
                    number(kwargs, "depth", 2., 0., SIZE_MAX)?,
                    choice(kwargs, "end_fill_type", "NGON", FILL)?,
                ),
            )
        }
        "mesh.primitive_grid_add" => {
            let xs = count(kwargs, "x_subdivisions", 10, 1, VERTICES_MAX)?;
            let ys = count(kwargs, "y_subdivisions", 10, 1, VERTICES_MAX)?;
            addressable((xs + 1).saturating_mul(ys + 1))?;
            (
                "Grid",
                grid(xs, ys, number(kwargs, "size", 2., 0., SIZE_MAX)?),
            )
        }
        "mesh.primitive_circle_add" => (
            "Circle",
            circle(
                count(kwargs, "vertices", 32, 3, VERTICES_MAX)?,
                number(kwargs, "radius", 1., 0., SIZE_MAX)?,
                choice(kwargs, "fill_type", "NOTHING", FILL)?,
            ),
        ),
        "mesh.primitive_ico_sphere_add" => {
            let subs = count(kwargs, "subdivisions", 2, 1, 10)?;
            let radius = number(kwargs, "radius", 1., 0., SIZE_MAX)?;
            let keyed = t.active(e).is_some_and(|o| e.value(o).is_ok_and(|v| v.int("type") == 1 && v.int("mode") == 1
                && v.follow("data").is_some_and(|mesh| mesh.ptr("key") != 0)));
            ("Icosphere", ico_sphere(subs, radius, calc_uvs, keyed))
        }
        "mesh.primitive_torus_add" => {
            let major_seg = count(kwargs, "major_segments", 48, 3, 10_000)?;
            let minor_seg = count(kwargs, "minor_segments", 12, 3, 10_000)?;
            addressable(major_seg.saturating_mul(minor_seg))?;
            let mode = choice(kwargs, "mode", "MAJOR_MINOR", &["MAJOR_MINOR", "EXT_INT"])?;
            let (major_rad, minor_rad) = if mode == "EXT_INT" {
                let ext = number(kwargs, "abso_major_rad", 1.25, 0., SIZE_MAX)?;
                let int = number(kwargs, "abso_minor_rad", 0.75, 0., SIZE_MAX)?;
                let minor = (ext - int) * 0.5;
                (int + minor, minor)
            } else {
                (
                    number(kwargs, "major_radius", 1., 0., SIZE_MAX)?,
                    number(kwargs, "minor_radius", 0.25, 0., SIZE_MAX)?,
                )
            };
            ("Torus", torus(major_seg, minor_seg, major_rad, minor_rad))
        }
        "mesh.primitive_monkey_add" => {
            let size = number(kwargs, "size", 2., 0., SIZE_MAX)?;
            ("Suzanne", monkey(size, calc_uvs))
        }
        "mesh.primitive_quad_sphere_add" => {
            let segments = count(kwargs, "segments", 4, 1, 500)?;
            let even_area = choice(kwargs, "method", "EVEN_AREA", &["EVEN_AREA", "EVEN_ANGLE"])? == "EVEN_AREA";
            let radius = number(kwargs, "radius", 1., 0., SIZE_MAX)?;
            ("Quadsphere", quad_sphere(segments, even_area, radius, calc_uvs))
        }
        other => {
            return Err(ShimError::unsupported(format!(
                "bpy.ops.{other} has no native body"
            )));
        }
    };
    if shape.edges.is_empty() || op == "mesh.primitive_cone_add" || op == "mesh.primitive_cylinder_add" {
        face_edges(&shape.faces, &mut shape.edges);
    }
    e.transaction(|e| {
        if t.active(e).is_some_and(|object| e.value(object).is_ok_and(|v| v.int("type") == 1 && v.int("mode") == 1)) {
            return mesh_edit::add_edit_primitive(e,t,shape,&placement,calc_uvs);
        }
        if bmesh && let Some(scale) = placement.scale.take() {
            let scale: [f32;3] = serde_json::from_value(scale).map_err(|err| ShimError::invalid(err.to_string()))?;
            for p in &mut shape.positions {
                for i in 0..3 { p[i] *= scale[i]; }
            }
        }
        add_mesh(e,name,shape,&placement,calc_uvs,bmesh,(!bmesh).then_some(0))?;
        Ok("FINISHED")
    })
}

fn add_mesh(
    engine: &mut NativeEngine,
    name: &str,
    shape: Shape,
    placement: &Placement,
    calc_uvs: bool,
    bmesh_primitive: bool,
    active_face: Option<usize>,
) -> Rna<()> {
    let mesh = engine.create(Kind::Mesh, name)?;
    write_shape(engine, mesh, shape, calc_uvs, bmesh_primitive, active_face)?;
    object_author::place(engine, name, Some(mesh), placement)?;
    Ok(())
}


