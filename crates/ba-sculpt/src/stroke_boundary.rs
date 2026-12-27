use super::{SculptSurface,nearest_point};
use crate::mesh::Groups;
use super::stroke_grid::{GridAdjacency,GridLayout};
use glam::{Quat,Vec3};
use std::{collections::{BTreeMap,HashMap}, sync::Arc};

#[derive(Clone,Copy)]
pub struct BoundaryBrush {pub mode:i64,pub falloff:i64,pub offset:f32}

struct Row {v:usize,step:usize,factor:f32,pivot:Vec3,axis:Vec3}

pub(super) struct BoundaryStroke {
    rows:Vec<Row>,
    steps:Vec<usize>,
    neighbors:Option<Arc<Groups>>,
    grid_rows:Vec<GridRow>,
    twist_center:Vec3,
    twist_axis:Vec3,
    pivot:Vec3,
}

pub(crate) struct BMeshBoundaryLinks {
    pub boundary: Vec<bool>,
    pub neighbors: Arc<Groups>,
}

struct GridRow {
    copies:usize,
    smooth:Vec<usize>,
}

pub(super) fn nearest(surface:&SculptSurface,point:Vec3,radius:f32)->Option<usize> {
    let mut dist=radius*radius;
    let mut vertex=None;
    nearest_point(&surface.index,0,point,&mut dist,&mut|v,best|{
        if surface.hidden[v]!=0{return;}
        let d=point.distance_squared(surface.position(v,false));
        if d<*best{*best=d;vertex=Some(v);}
    });
    vertex
}

impl BoundaryStroke {
    pub(super) fn new(s:&SculptSurface,brush:BoundaryBrush,active:usize,radius:f32,falloff:&impl Fn(f32)->f32)->Option<Self> {
        let n=s.positions.len();
        let (neighbors, mesh_boundary);
        let boundary = if let Some(bmesh) = &s.bmesh_boundary {
            neighbors = bmesh.neighbors.clone();
            &bmesh.boundary
        } else {
            neighbors = Arc::new(s.make_visible_neighbors());
            let mut incidence = HashMap::<(i32, i32), usize>::new();
            let mut flags = vec![false; n];
            for (f,p) in s.offsets.windows(2).enumerate() {
                let ring = &s.corners[p[0] as usize..p[1] as usize];
                let face_hidden = s.rays.face_triangles[f] == s.rays.face_triangles[f + 1];
                for (&a, &b) in ring.iter().zip(ring.iter().cycle().skip(1)) {
                    *incidence.entry((a.min(b), a.max(b))).or_default() += 1;
                    flags[a as usize] |= face_hidden;
                }
            }
            for [a,b] in &s.edges {
                if incidence.get(&((*a).min(*b), (*a).max(*b))) == Some(&1) {
                    flags[*a as usize] = true; flags[*b as usize] = true;
                }
            }
            mesh_boundary = flags;
            &mesh_boundary
        };
        let editable=|v|s.hidden[v]==0 && neighbors.get(v).iter().filter(|&&w|s.hidden[w]==0).count()>2 &&
            neighbors.get(v).iter().filter(|&&w|s.hidden[w]==0 && boundary[w]).count()<=2;
        if !editable(active){return None;}
        let mut queue=vec![active];
        let mut marked=vec![false;n];
        marked[active]=true;
        let mut i=0;
        let p=|v|s.position(v,false);
        let nearby=p(active);
        let mut seed=None;
        while i<queue.len(){
            let v=queue[i];i+=1;
            if boundary[v]{seed=Some(v);break;}
            for &w in neighbors.get(v){
                if s.hidden[w]!=0 || std::mem::replace(&mut marked[w],true){continue;}
                if boundary[w]{seed=Some(w);break;}
                if p(w).distance_squared(nearby)<radius*radius{queue.push(w);}
            }
            if seed.is_some(){break;}
        }
        let seed=seed?;
        let mut border=vec![seed];
        let mut walk=vec![seed];
        let mut distance=vec![0.;n];
        marked.fill(false);
        i=0;
        while i<walk.len(){
            let v=walk[i];i+=1;
            for &w in neighbors.get(v){
                if !boundary[w] || s.hidden[w]!=0 || std::mem::replace(&mut marked[w],true){continue;}
                if w!=seed {
                    border.push(w);
                    distance[w]=distance[v]+p(v).distance(p(w));
                }
                if editable(w){walk.push(w);}
            }
        }
        let mut origin=vec![usize::MAX;n];
        let mut steps=vec![usize::MAX;n];
        for &v in &border{origin[v]=v;steps[v]=0;}
        queue.clear();queue.extend_from_slice(&border);
        i=0;
        let mut depth=0;
        let mut length=0.;
        let mut pivot=Vec3::ZERO;
        let max=radius*(1.+brush.offset);
        while i<queue.len() && length<=max {
            let end=queue.len();
            while i<end {
                let v=queue[i];i+=1;
                for &w in neighbors.get(v){
                    if steps[w]!=usize::MAX || s.bmesh_boundary.is_some() && s.hidden[w]!=0 {continue;}
                    steps[w]=depth+1;origin[w]=origin[v];queue.push(w);
                    if origin[v]==seed{pivot=p(w);length+=p(v).distance(p(w));}
                }
            }
            depth+=1;
        }
        let mut frame=vec![(Vec3::ZERO,Vec3::ZERO);n];
        for (v,&step) in steps.iter().enumerate(){
            if step!=depth{continue;}
            let root=origin[v];
            let shift=p(root)-p(v);
            let axis=if brush.mode==0{shift.cross(s.normal(v,false)).normalize_or_zero()}else{shift.normalize_or_zero()};
            frame[root]=(p(v),axis);
        }
        let rows=queue.into_iter().filter_map(|v|{
            let root=origin[v];
            let radial=if depth==0{1.}else{falloff(steps[v] as f32/depth as f32)};
            let dist=distance[root]/radius;
            let cycle=dist.floor() as i32;
            let frac=dist.fract();
            let ramp=if cycle&1==0{frac}else{1.-frac};
            let side=if root==seed{1.}else{match brush.falloff {
                1=>falloff(dist),2=>falloff(ramp),3=>falloff(ramp)*if (cycle-1)&2==0{-1.}else{1.},_=>1.,
            }};
            let factor=radial*side*(1.-s.mask.get(v).copied().unwrap_or(0.));
            if factor==0.{return None;}
            let (pivot,axis)=frame[root];
            Some(Row{v,step:steps[v],factor,pivot,axis})
        }).collect();
        let twist_center = if brush.mode == 4 {
            let sum = if s.bmesh_boundary.is_some() {
                // Dyntopo Twist gathers the leading BMesh table rows, not the boundary IDs.
                (0..border.len()).map(p).sum::<Vec3>()
            } else {
                border.iter().map(|&v|p(v)).sum::<Vec3>()
            };
            sum * (border.len() as f32).recip()
        } else {
            Vec3::ZERO
        };
        Some(Self{rows,steps,neighbors:Some(neighbors),grid_rows:Vec::new(),twist_center,twist_axis:(pivot-p(seed)).normalize_or_zero(),pivot})
    }

    pub(super) fn new_grid(s:&SculptSurface,layout:&GridLayout,brush:BoundaryBrush,active:usize,face:usize,
        radius:f32,falloff:&impl Fn(f32)->f32)->Option<Self> {
        let g=GridAdjacency::new(layout);
        let n=layout.vertices.len();
        let cells=layout.side-1;
        let area=layout.side*layout.side;
        let guess=face/(cells*cells);
        let hit_face=(face<s.offsets.len()-1).then(||&s.corners[s.offsets[face] as usize..s.offsets[face+1] as usize]);
        // Evaluated face order can differ from the order of the CCG charts.
        // At a stitched vertex, pick the copy belonging to the hit quad.
        let hit_row=|g,rows:&[usize]| {
            let row=rows.iter().position(|&v|v==active)?;
            hit_face.is_none_or(|face|face.iter().all(|&v|rows.contains(&(v as usize)))).then_some(g*area+row)
        };
        let active=layout.vertices.chunks_exact(area).nth(guess).and_then(|rows|hit_row(guess,rows))
            .or_else(||layout.vertices.chunks_exact(area).enumerate().find_map(|(g,rows)|hit_row(g,rows)))?;
        let vertex=|i:usize|layout.vertices[i];
        let p=|i|s.position(vertex(i),false);
        let hidden=|i|s.hidden[vertex(i)]!=0;
        let editable=|row,nbrs:&[usize]|!hidden(row) && nbrs.iter().filter(|&&w|!hidden(w)).count()>2 &&
            nbrs.iter().filter(|&&w|!hidden(w) && g.is_boundary(w)).count()<=2;
        let (mut ns,mut duplicates)=(Vec::new(),Vec::new());
        g.neighbors(active,&mut ns,&mut duplicates);
        if !editable(active,&ns){return None;}
        let mut queue=vec![active];
        let mut visited=vec![false;n];
        let mut steps=vec![usize::MAX;n];
        let mut seed=g.is_boundary(active).then_some(active);
        if seed.is_none() {
            let mut best=usize::MAX;
            steps[active]=0;
            visited[active]=true;
            let mut i=0;
            while i<queue.len() {
                let v=queue[i];i+=1;
                g.neighbors(v,&mut ns,&mut duplicates);
                for (neighbors,increment) in [(&duplicates,0),(&ns,1)] {
                    for &w in neighbors.iter().rev() {
                        if hidden(w) || std::mem::replace(&mut visited[w],true){continue;}
                        let step=steps[v]+increment;
                        steps[w]=step;
                        if step<best && g.is_boundary(w){seed=Some(w);best=step;}
                        if p(w).distance_squared(p(active))<radius*radius{queue.push(w);}
                    }
                }
            }
        }
        let seed=seed?;
        let mut borders=vec![seed];
        let mut distance=vec![0.;n];
        let mut origin=vec![usize::MAX;n];
        queue.clear();queue.push(seed);
        visited.fill(false);
        let mut test=Vec::new();
        let mut scratch=Vec::new();
        let mut i=0;
        while i<queue.len() {
            let v=queue[i];i+=1;
            g.neighbors(v,&mut ns,&mut duplicates);
            for &w in duplicates.iter().rev().chain(ns.iter().rev()) {
                if hidden(w) || std::mem::replace(&mut visited[w],true) || !g.is_boundary(w){continue;}
                if w!=seed {
                    distance[w]=distance[v]+p(v).distance(p(w));
                    borders.push(w);
                }
                g.neighbors(w,&mut test,&mut scratch);
                if editable(w,&test){queue.push(w);}
            }
        }
        steps.fill(usize::MAX);
        let twist_center=borders.iter().map(|&v|p(v)).sum::<Vec3>()*(borders.len() as f32).recip();
        for &v in &borders {
            steps[v]=0;origin[v]=v;
            g.neighbors(v,&mut ns,&mut duplicates);
            for &w in &duplicates {origin[w]=v;}
        }
        queue=borders;
        let (mut i,mut depth,mut accumulated)=(0,0,0.);
        let mut pivot=Vec3::ZERO;
        let limit=radius*(1.+brush.offset);
        while i<queue.len() && accumulated<=limit {
            let end=queue.len();
            while i<end {
                let v=queue[i];i+=1;
                g.neighbors(v,&mut ns,&mut duplicates);
                for &w in &duplicates {
                    if !hidden(w) && steps[w]==usize::MAX {origin[w]=origin[v];steps[w]=steps[v];}
                }
                for &w in &ns {
                    if hidden(w) || steps[w]!=usize::MAX{continue;}
                    origin[w]=origin[v];steps[w]=steps[v]+1;queue.push(w);
                    g.neighbors(w,&mut test,&mut scratch);
                    for &duplicate in &scratch {origin[duplicate]=origin[v];steps[duplicate]=steps[w];}
                    if origin[v]==seed {
                        pivot=p(w);
                        accumulated+=p(v).distance(pivot);
                    }
                }
            }
            depth+=1;
        }
        let mut frame=vec![(Vec3::ZERO,Vec3::ZERO);n];
        if matches!(brush.mode,0|1) {
            for (v,_) in steps.iter().enumerate().filter(|(_,step)|**step==depth) {
                let root=origin[v];
                let shift=p(root)-p(v);
                let axis=if brush.mode==0{shift.cross(s.normal(vertex(v),false)).normalize_or_zero()}
                    else{shift.normalize_or_zero()};
                frame[root]=(p(v),axis);
            }
        }
        let mut rows=Vec::new();
        let mut grid_rows=Vec::new();
        for (v,&step) in steps.iter().enumerate().filter(|(_,step)|**step!=usize::MAX) {
            let root=origin[v];
            let radial=if depth==0{1.}else{falloff(step as f32/depth as f32)};
            let along=distance[root];
            let cycle=(along/radius) as i32;
            let remaining=along%radius;
            let ramp=(if cycle&1==0{remaining}else{radius-remaining})/radius;
            let side=if root==seed{1.}else{match brush.falloff {
                1=>falloff(along/radius),2=>falloff(ramp),
                3=>falloff(ramp)*if (cycle-1)&2==0{-1.}else{1.},_=>1.,
            }};
            let factor=radial*side*(1.-s.mask.get(vertex(v)).copied().unwrap_or(0.));
            if factor==0.{continue;}
            let (pivot,axis)=frame[root];
            rows.push(Row{v,step,factor,pivot,axis});
            g.neighbors(v,&mut ns,&mut duplicates);
            let smooth=if brush.mode==5 {
                ns.iter().filter(|&&w|steps[w]==step).map(|&w|vertex(w)).collect()
            }else{Vec::new()};
            grid_rows.push(GridRow{copies:duplicates.len()+1,smooth});
        }
        Some(Self{rows,steps:Vec::new(),neighbors:None,grid_rows,twist_center,twist_axis:(pivot-p(seed)).normalize_or_zero(),pivot})
    }

    pub(super) fn deform(&self,s:&SculptSurface,brush:BoundaryBrush,start:Vec3,drag:Vec3,strength:f32,radius:f32,
        inverted:bool,axes:Vec3,clip:&impl Fn([f32;3])->bool,filter:&impl Fn(&SculptSurface,usize)->f32,rows:&mut Vec<(usize,[f32;3])>) {
        let displacement=drag.dot((start-self.pivot).normalize_or_zero())*strength;
        let angle=displacement/radius;
        let angle=if inverted{(angle*10.).floor()/10.}else{angle}*std::f32::consts::PI;
        let mut grid_deltas=BTreeMap::new();
        for (i,row) in self.rows.iter().enumerate() {
            let grid=self.grid_rows.get(i);
            let v=if grid.is_some(){s.grid_layout.as_ref().unwrap().vertices[row.v]}else{row.v};
            if s.hidden[v]!=0 || clip(s.positions[v]){continue;}
            let p=s.position(v,brush.mode!=5);
            let f=row.factor*filter(s,v);
            let rotate=|pivot:Vec3,axis:Vec3|if axis!=Vec3::ZERO{Quat::from_axis_angle(axis,angle*f)*(p-pivot)+pivot-p}else{Vec3::ZERO};
            let delta=match brush.mode {
                // Bend uses Rodrigues' matrix even when no deepest vertex
                // initialized this root's axis. A zero axis scales by cos(angle).
                0 if row.axis == Vec3::ZERO => (p - row.pivot) * ((angle * f).cos() - 1.),
                0=>rotate(row.pivot,row.axis),
                1=>row.axis*(displacement*f),
                2=>s.normal(v,true)*(displacement*f),
                3=>drag*(strength*f),
                4=>rotate(self.twist_center,self.twist_axis),
                _=>{
                    let mut n=0;
                    let mean=if let Some(grid)=grid {
                        n=grid.smooth.len();
                        grid.smooth.iter().map(|&w|s.position(w,false)).sum::<Vec3>()
                    }else{
                        self.neighbors.as_ref().unwrap().get(v).iter().filter(|&&w|self.steps[w]==row.step)
                            .map(|&w|{n+=1;s.position(w,false)}).sum::<Vec3>()
                    };
                    if n==0{continue;}
                    (mean/n as f32-p)*(strength*f)
                }
            };
            let q=p+delta*axes;
            if let Some(grid)=grid {
                let (sum,_)=grid_deltas.entry(v).or_insert((Vec3::ZERO,grid.copies));
                *sum+=q-s.position(v,false);
            }else if q.to_array()!=s.positions[v]{rows.push((v,q.to_array()));}
        }
        rows.extend(grid_deltas.into_iter().filter_map(|(v,(delta,copies))|{
            let q=(s.position(v,false)+delta/copies as f32).to_array();
            (q!=s.positions[v]).then_some((v,q))
        }));
    }
}
