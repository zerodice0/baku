use super::{Surface, mc_cases::TRIANGLES, refined};
use crate::{Particle, Solver, grid::{Grid, fill}, solver::extend_levelset};
use glam::Vec3;

/// Cached scratch columns for Blender's liquid mesh stage.
#[derive(Default)]
pub struct MeshBuilder {
    offsets: Vec<usize>,
    points: Vec<Vec3>,
    weights: Vec<[f32;4]>,
    phi: Vec<f32>,
    temporary: Vec<f32>,
    layers: Vec<usize>,
    frontier: Vec<usize>,
    edges: Vec<[u32;3]>,
    surface:Surface,
    velocity_grid:Vec<[f32;3]>,
    vertex_velocity:Vec<[f32;3]>,
}

#[derive(Clone,Copy)]
pub struct MeshSettings {
    pub scale: usize,
    pub radius: f32,
    /// Improved mode uses positive/negative smoothing counts and concavity bounds.
    pub improved: Option<([usize;2],[f32;2])>,
}

impl MeshBuilder {
    pub fn velocities(&mut self,solver:&Solver,scale:usize)->Option<([usize;3],&[[f32;3]])> {
        let base=Grid::new(solver.settings.dims)?;
        let mesh=refined(base,scale)?;
        self.velocity_grid.resize(mesh.len,[0.;3]);
        let factor=scale as f32;
        fill(&mut self.velocity_grid,|i|base.interpolate_mac(&solver.velocity,mesh.cell(i)/factor));
        let dims=Vec3::from_array(mesh.dims.map(|n|n as f32));
        let positions=&self.surface.positions;
        self.vertex_velocity.resize(positions.len(),[0.;3]);
        let field=&self.velocity_grid;
        fill(&mut self.vertex_velocity,|i|{
            let p=Vec3::from_array(positions[i])*dims.max_element()+0.5*dims;
            mesh.velocity(field,p).to_array()
        });
        Some((mesh.dims,&self.vertex_velocity))
    }

    pub fn build(&mut self,solver:&Solver,settings:MeshSettings)->Option<&Surface> {
        let base=Grid::new(solver.settings.dims)?;
        let g=refined(base,settings.scale)?;
        if g.dims.iter().any(|&d|d<3) {return None;}
        let scale=settings.scale as f32;
        let radius=0.5*3f32.sqrt()*(settings.radius+0.01);
        if radius<=0. || !radius.is_finite() {return None;}
        bin_particles(g,&solver.particles,scale,&mut self.offsets,&mut self.points);
        self.phi.resize(g.len,0.);
        let reach=radius as usize+1;
        if let Some(([positive,negative],[lo,hi]))=settings.improved {
            self.weights.resize(g.len,[0.;4]);
            let inverse_support=(4.*radius*radius).recip();
            let offsets=&self.offsets;
            let points=&self.points;
            fill(&mut self.weights,|i| {
                let p=g.cell(i);
                let mut sum=Vec3::ZERO;
                let mut weight=0.;
                let mut effective_radius=0.;
                visit_points(g,i,reach,offsets,points,|q|{
                    let w=(1.-(p-q).length_squared()*inverse_support).max(0.);
                    weight+=w;
                    effective_radius+=radius*w;
                    sum+=q*w;
                });
                if weight<=1e-6 {return [0.;4];}
                let [x,y,z]=(sum/weight).to_array();
                [x,y,z,effective_radius/weight]
            });
            let weights=&self.weights;
            fill(&mut self.phi,|i|{
                let [x,y,z,r]=weights[i];
                if r<=1e-6 {return radius;}
                let cell=g.coord(i);
                let p=Vec3::new(x,y,z);
                let mut factor=1.;
                if !g.boundary(cell) {
                    let diff=|a:usize|Vec3::from_slice(&weights[i+g.stride[a]])-Vec3::from_slice(&weights[i-g.stride[a]]);
                    let eigen=largest_eigenvalue(0.5*diff(0),0.5*diff(1),0.5*diff(2));
                    if eigen>=lo {
                        let t=(hi-eigen)/(hi-lo);
                        factor=(t*t*t-3.*t*t+3.*t).clamp(0.,1.);
                    }
                }
                ((g.cell(i)-p).length()-r*factor).min(radius)
            });
            self.temporary.resize(g.len,0.);
            for pass in 0..positive.max(negative) {
                if pass<positive {smooth(g,&mut self.phi,&mut self.temporary,false);}
                if pass<negative {smooth(g,&mut self.phi,&mut self.temporary,true);}
            }
        }else{
            let offsets=&self.offsets;
            let points=&self.points;
            fill(&mut self.phi,|i|{
                let mut phi=radius;
                let p=g.cell(i);
                visit_points(g,i,reach,offsets,points,|q|phi=phi.min((p-q).length()-radius));
                phi
            });
        }
        for (i,phi) in self.phi.iter_mut().enumerate() {
            if g.boundary(g.coord(i)) {*phi=0.5;}
            let liquid=if settings.scale==1 {solver.levelset[i]}else{base.scalar(&solver.levelset,g.cell(i)/scale)};
            *phi=phi.min(liquid+1.);
        }
        self.layers.resize(g.len,0);
        extend_levelset(g,&mut self.phi,&mut self.layers,&mut self.frontier,5,-1.);
        extend_levelset(g,&mut self.phi,&mut self.layers,&mut self.frontier,3,1.);
        let band=if solver.settings.fractions.is_some() {settings.scale*2-1}else{settings.scale};
        let band=band.max(1);
        for (i,p) in self.phi.iter_mut().enumerate() {
            let c=g.coord(i);
            if (0..3).any(|a|c[a]<band || c[a]+band>=g.dims[a]) {*p=0.5;}
        }
        extract(g,&self.phi,&mut self.edges,&mut self.surface)?;
        Some(&self.surface)
    }
}

fn bin_particles(g:Grid,particles:&[Particle],scale:f32,offsets:&mut Vec<usize>,points:&mut Vec<Vec3>) {
    offsets.resize(g.len+1,0);
    offsets.fill(0);
    let point=|p:&Particle| {
        if p.flags&(1<<10)!=0 {return None;}
        let p=Vec3::from_array(p.position)*scale;
        let c=p.floor().to_array();
        if (0..3).any(|a|c[a]<0. || c[a]>=g.dims[a] as f32 || !c[a].is_finite()){return None;}
        Some((g.index(c.map(|x|x as usize)),p))
    };
    for p in particles.iter().filter_map(point) {offsets[p.0]+=1;}
    let mut total=0;
    for x in &mut offsets[..g.len] {total+=*x;*x=total;}
    offsets[g.len]=total;
    points.resize(total,Vec3::ZERO);
    for (i,p) in particles.iter().rev().filter_map(point) {
        offsets[i]-=1;
        points[offsets[i]]=p;
    }
}

fn visit_points(g:Grid,i:usize,reach:usize,offsets:&[usize],points:&[Vec3],mut visit:impl FnMut(Vec3)) {
    let c=g.coord(i);
    let lo=c.map(|v|v.saturating_sub(reach));
    let hi=[0,1,2].map(|a|c[a].saturating_add(reach).min(g.dims[a]-1));
    for z in lo[2]..=hi[2] {for y in lo[1]..=hi[1] {
        let row=y*g.stride[1]+z*g.stride[2];
        for &p in &points[offsets[row+lo[0]]..offsets[row+hi[0]+1]] {visit(p);}
    }}
}

fn largest_eigenvalue(x:Vec3,y:Vec3,z:Vec3)->f32 {
    let b=-x.x-y.y-z.z;
    let c=x.x*(y.y+z.z)+y.y*z.z-z.y*y.z-y.x*x.y-z.x*x.z;
    let d=-x.dot(y.cross(z));
    let f=(3.*c-b*b)/3.;
    let g=(2.*b*b*b-9.*b*c+27.*d)/27.;
    let h=g*g/4.+f*f*f/27.;
    if h>0. {
        let root=h.sqrt();
        ((-g/2.+root).cbrt()+(-g/2.-root).cbrt()-b/3.).max(0.)
    }else if h==0. {
        // The reference uses zero for the two unused roots and -cbrt(abs(d)) for the first.
        0.
    }else{
        let i=(g*g/4.-h).sqrt();
        let j=i.cbrt();
        let angle=(-g/(2.*i)).acos()/3.;
        let (s,m)=angle.sin_cos();
        let n=3f32.sqrt()*s;
        let p=-b/3.;
        (2.*j*m+p).max(-j*(m+n)+p).max(-j*(m-n)+p)
    }
}

fn smooth(g:Grid,phi:&mut Vec<f32>,temporary:&mut Vec<f32>,negative:bool) {
    fill(temporary,|i|{
        if g.boundary(g.coord(i)) {return 0.;}
        let [x,y,z]=g.stride;
        let value=(phi[i]+phi[i+x]+phi[i-x]+phi[i+y]+phi[i-y]+(phi[i+z]+phi[i-z]))*(1./7.);
        if negative && value>=0. {phi[i]}else{value}
    });
    std::mem::swap(phi,temporary);
}

fn extract(g:Grid,values:&[f32],edge_vertices:&mut Vec<[u32;3]>,out:&mut Surface)->Option<()> {
    const EDGE:[[usize;2];12]=[[0,1],[1,2],[2,3],[3,0],[4,5],[5,6],[6,7],[7,4],[0,4],[1,5],[2,6],[3,7]];
    const ISO:f32=1e-4;
    out.positions.clear();out.triangles.clear();out.normals.clear();
    edge_vertices.resize(g.len,[u32::MAX;3]);
    edge_vertices.fill([u32::MAX;3]);
    let offsets=[0,1,1+g.stride[1],g.stride[1],g.stride[2],g.stride[2]+1,g.stride[2]+1+g.stride[1],g.stride[2]+g.stride[1]];
    for z in 0..g.dims[2]-1 {for y in 0..g.dims[1]-1 {for x in 0..g.dims[0]-1 {
        let base=g.index([x,y,z]);
        let values=offsets.map(|off|-values[base+off]);
        let mut case=0usize;
        for (i,&val) in values.iter().enumerate() {
            if -val<=-1000. {case=0;break;}
            if val<ISO {case|=1<<i;}
        }
        if case==0 || case==255 {continue;}
        let mut verts=[0;12];
        for (e,[i,j]) in EDGE.into_iter().enumerate() {
            if (case>>i&1)==(case>>j&1){continue;}
            let a=offsets[i]; let b=offsets[j];
            let axis=g.stride.iter().position(|&s|s==a.abs_diff(b))?;
            let id=&mut edge_vertices[base+a.min(b)][axis];
            if *id==u32::MAX {
                let t=(ISO-values[i])/(values[j]-values[i]);
                let p=g.cell(base+a);let q=g.cell(base+b);
                *id=u32::try_from(out.positions.len()).ok()?;
                out.positions.push((p+(q-p)*t).to_array());
            }
            verts[e]=*id;
        }
        let mut row=TRIANGLES[case];
        while row&15!=15 {
            out.triangles.push([verts[(row&15) as usize],verts[(row>>4&15) as usize],verts[(row>>8&15) as usize]]);
            row>>=12;
        }
    }}}
    out.normals.resize(out.positions.len(),[0.;3]);
    for &[i,j,k] in &out.triangles {
        let ids=[i as usize,j as usize,k as usize];
        let [a,b,c]=ids.map(|i|Vec3::from_array(out.positions[i]));
        let [e0,e1,e2]=[a-b,b-c,c-a];
        let [l0,l1,l2]=[e0.length_squared(),e1.length_squared(),e2.length_squared()];
        let n=e0.cross(e1);
        for (i,w) in ids.into_iter().zip([l0*l2,l0*l1,l1*l2]) {
            if w>0. {out.normals[i]=(Vec3::from_array(out.normals[i])+n*w.recip()).to_array();}
        }
    }
    let dims=Vec3::from_array(g.dims.map(|n|n as f32));
    let center=0.5*dims;
    let dx=dims.max_element().recip();
    for (p,n) in out.positions.iter_mut().zip(&mut out.normals) {
        *p=((Vec3::from_array(*p)-center)*dx).to_array();
        let v=Vec3::from_array(*n);
        let l=v.length_squared();
        *n=if l<=1e-6 {[0.;3]}else if (l-1.).abs()<1e-6 {*n}else{(v/l.sqrt()).to_array()};
    }
    Some(())
}
