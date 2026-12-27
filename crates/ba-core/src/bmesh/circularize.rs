use super::{EditSelection, Mesh, edge_loop_edit::edge_chains, key};
use crate::dom::geom::bvh::{TriBvh, ray_triangle};
use anyhow::Result;
use glam::{Mat3, Vec2, Vec3};

const EPS: f32 = 1e-6;

pub struct CircularizeOptions {
    pub contract: bool,
    pub factor: f32,
    pub angle: f32,
    pub flatten: f32,
    pub radius: f32,
    pub regular: bool,
    pub lock: [bool; 3],
    pub mirror: [bool; 3],
}

fn fit(points: &[Vec2], contract: bool, fixed: bool) -> (Vec2, f32) {
    if contract {
        let (mut center, mut total) = (Vec2::ZERO, 0.);
        if !fixed {
            for (&a,&b) in points.iter().zip(points.iter().cycle().skip(1)) {
                let d = a.distance(b);
                center += (a+b)*d;
                total += d;
            }
            if total != 0. { center *= 0.5/total; }
        }
        let radius = points.iter().map(|p|p.distance_squared(center)).fold(f32::INFINITY,f32::min).sqrt();
        return (center,radius);
    }
    if !fixed {
        let (mut center, mut radius) = (Vec2::ZERO,1.);
        for _ in 0..500 {
            let (mut a,mut b) = (Mat3::ZERO,Vec3::ZERO);
            for &p in points {
                let delta=center-p;
                let d=delta.length();
                if d < EPS {continue;}
                let row=(delta/d).extend(-1.);
                a+=Mat3::from_cols(row*row.x,row*row.y,-row);
                b+=row*(radius-d);
            }
            if a.determinant()==0. {break;}
            let delta=a.inverse()*b;
            if !delta.is_finite() {break;}
            center+=delta.truncate();
            radius+=delta.z;
            if delta.abs().max_element()<EPS {return (center,radius);}
        }
    }
    (Vec2::ZERO,points.iter().map(|p|p.length()).sum::<f32>()/points.len() as f32)
}

struct Projection {
    triangles: Vec<[u32;3]>,
    incident: Vec<Vec<usize>>,
    disk: Vec<Vec<usize>>,
    surface: TriBvh,
}

impl Projection {
    fn new(mesh: &Mesh, state: &EditSelection) -> Result<Self> {
        let mut triangles:Vec<[u32;3]>=Vec::new();
        let mut tri=Vec::new();
        let mut incident=vec![Vec::new();mesh.positions.len()];
        let mut disk=vec![Vec::new();mesh.positions.len()];
        for (i,&[a,b]) in mesh.edges.iter().enumerate() {disk[a].push(i);disk[b].push(i);}
        for (i,f) in mesh.faces.iter().enumerate() {
            let start=triangles.len();
            let v=|j:usize|f.corners[j].vertex as u32;
            let n=f.corners.len();
            match n {
                3=>triangles.push([v(2),v(0),v(1)]),
                4=>triangles.extend([[v(3),v(0),v(1)],[v(3),v(1),v(2)]]),
                _=> {
                    crate::triangulate::triangles(n, |j|mesh.positions[v(j) as usize].to_array(), &mut tri)?;
                    triangles.extend(tri.iter().map(|t|t.map(v)));
                }
            }
            if state.hidden[2][i]==0 {
                for c in &f.corners {incident[c.vertex].extend(start..triangles.len());}
            }
        }
        let positions:Vec<_>=mesh.positions.iter().map(|p|p.as_dvec3().to_array()).collect();
        let surface=TriBvh::build(&positions,&triangles);
        Ok(Self {triangles,incident,disk,surface})
    }

    fn project(&self, mesh: &Mesh, i:usize, p:Vec3, n:Vec3) -> Vec3 {
        let co=mesh.positions[i];
        let Some(d)=(p-co).try_normalize() else {return p;};
        if d.cross(n).length_squared()<EPS*EPS {return co;}
        let origin=p.as_dvec3().to_array();
        let dirs=[n,-n];
        if let Some((delta,dir))=self.incident[i].iter().flat_map(|&f| {
            let tri=self.triangles[f].map(|v|mesh.positions[v as usize].as_dvec3().to_array());
            dirs.into_iter().filter_map(move |dir| {
                let (t,_,_)=ray_triangle(origin,dir.as_dvec3().to_array(),tri)?;
                Some((t,dir))
            })
        }).min_by(|a,b|a.0.total_cmp(&b.0)) {
            return p+dir*delta as f32;
        }
        if let Some(nearest)=self.disk[i].iter().filter_map(|&e| {
            let [a,b]=mesh.edges[e].map(|v|mesh.positions[v]);
            let delta=b-a;
            let t=(p-a).dot(delta)/delta.length_squared();
            (t>EPS && t<1.-EPS).then(||a+delta*t)
        }).min_by(|a,b|a.distance_squared(p).total_cmp(&b.distance_squared(p))) {return nearest;}
        self.surface.closest_point(origin).map_or(p,|hit|Vec3::from_array(hit.point.map(|v|v as f32)))
    }
}

impl Mesh {
    pub fn circularize_edit(&mut self, state:&EditSelection, o:&CircularizeOptions) -> Result<bool> {
        if state.domain_ids(0).take(3).count()<3 {return Ok(false);}
        let uses=self.uses();
        let mut rims=Vec::new();
        let mut wires=Vec::new();
        let mut touches_face=vec![false;self.positions.len()];
        let on_mirror=|v:usize,axis:usize|self.positions[v][axis].abs()<0.001;
        for i in state.domain_ids(1) {
            let [a,b]=self.edges[i];
            let radial=uses.get(&key(a,b));
            if radial.is_some() {touches_face[a]=true;touches_face[b]=true;}
            if (0..3).any(|axis|o.mirror[axis] && on_mirror(a,axis) && on_mirror(b,axis)) {continue;}
            if let Some(radial)=radial {
                if radial.iter().filter(|&&(f,_)|state.flags[2][f]!=0 && state.hidden[2][f]==0).take(2).count()<2 {rims.push(i);}
            } else {wires.push(i);}
        }
        let extract=|ids:&[usize]|edge_chains(|i|self.edges[i],ids,self.positions.len());
        let chains=extract(&rims).into_iter().map(|c|(false,c)).chain(extract(&wires).into_iter()
            .filter(|c|!c.verts.iter().any(|&v|touches_face[v])).map(|c|(true,c)))
            .filter(|(_,c)|c.verts.len()>=3).collect::<Vec<_>>();
        let normals=self.normals();
        let surface=if o.flatten<1. && chains.iter().any(|(wire,_)|!*wire) {
            Some(Projection::new(self,state)?)
        } else {None};
        let mut samples=Vec::new();
        for (wire,mut chain) in chains {
            let p=|i|self.positions[i];
            let n=chain.verts.len();
            let mut center=chain.verts.iter().map(|&i|p(i)).sum::<Vec3>()/n as f32;
            let mut normal=chain.verts.iter().zip(chain.verts.iter().cycle().skip(1))
                .map(|(&a,&b)|(p(a)-center).cross(p(b)-center)).sum::<Vec3>();
            if normal.length()<EPS {return Ok(false);}
            normal=normal.normalize();
            if normal.dot(chain.verts.iter().map(|&i|normals[i]).sum())<0. {
                normal=-normal;
                chain.verts.reverse();
            }
            let [first,last]=[chain.verts[0],chain.verts[n-1]];
            let mirror=(!chain.closed).then(||(0..3).rev().find(|&i|o.mirror[i] && p(first)[i].abs()<0.001 && p(last)[i].abs()<0.001)).flatten();
            let u=if mirror.is_some() {
                center=(p(first)+p(last))*0.5;
                (p(first)-center).normalize_or_zero()
            } else {normal.any_orthonormal_vector()};
            let v=normal.cross(u);
            samples.clear();
            samples.extend(chain.verts.iter().map(|&i| {
                let q=p(i)-center;
                Vec2::new(q.dot(u),q.dot(v))
            }));
            let (c,r)=fit(&samples,o.contract,mirror.is_some());
            let r=if o.radius>0. {o.radius}else{r};
            let (start,step)=if o.regular {
                let step=if chain.closed {std::f32::consts::TAU/n as f32} else {
                    let angle=samples.windows(2).map(|p| {
                        let (a,b)=((p[0]-c).normalize_or_zero(),(p[1]-c).normalize_or_zero());
                        a.perp_dot(b).atan2(a.dot(b))
                    }).sum::<f32>().clamp(-std::f32::consts::TAU,std::f32::consts::TAU);
                    angle/(n-1) as f32
                };
                let mean=samples.iter().enumerate().map(|(j,&p)|Vec2::from_angle((p.y-c.y).atan2(p.x-c.x)-step*j as f32)).sum::<Vec2>();
                (mean.y.atan2(mean.x),step)
            } else {(0.,0.)};
            for (j,(&i,&p)) in chain.verts.iter().zip(&samples).enumerate() {
                let angle=if o.regular {start+step*j as f32}else{(p.y-c.y).atan2(p.x-c.x)};
                let q=c+Vec2::from_angle(angle-o.angle)*r;
                let mut dst=center+u*q.x+v*q.y;
                if !wire && let Some(surface)=&surface {dst=surface.project(self,i,dst,normal).lerp(dst,o.flatten);}
                if let Some(axis)=mirror && (j==0 || j+1==n) {dst[axis]=0.;}
                let old=self.positions[i];
                for axis in 0..3 {if o.lock[axis] {dst[axis]=old[axis];}}
                self.positions[i]=old.lerp(dst,o.factor);
            }
        }
        Ok(true)
    }
}
