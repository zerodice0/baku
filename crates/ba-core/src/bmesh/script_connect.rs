use super::{EditSelection, Mesh, key};
use anyhow::{ensure,Result};
use glam::{Vec3,Vec3Swizzles};
use std::collections::BTreeSet;

fn arcs(n:usize,i:usize,j:usize)->[Vec<usize>;2] {
    [(i..=j).collect(),(j..n).chain(0..=i).collect()]
}
fn newell(coords:&[Vec3],ids:&[usize])->Vec3 {
    let mut n=Vec3::ZERO;
    let mut p=coords[*ids.last().unwrap()];
    for &i in ids {let q=coords[i];n+=(p-q)*(p+q).yzx();p=q;}
    n.yzx()
}

fn crosses(a:Vec3,b:Vec3,c:Vec3,d:Vec3,n:Vec3)->bool {
    let side=|a:Vec3,b:Vec3,c:Vec3|(b-a).cross(c-a).dot(n);
    side(a,b,c)*side(a,b,d)<0. && side(c,d,a)*side(c,d,b)<0.
}
fn legal(coords:&[Vec3],i:usize,j:usize,n:Vec3)->bool {
    let len=coords.len();
    let (a,b)=(coords[i],coords[j]);
    let inside=|i:usize,d:Vec3|{
        let p=coords[i];
        let u=p-coords[(i+len-1)%len];
        let v=coords[(i+1)%len]-p;
        let cross=|a:Vec3,b:Vec3|a.cross(b).dot(n);
        if cross(u,v)>=0. {cross(u,d)>=0.&&cross(v,d)>=0.}else{cross(u,d)>=0.||cross(v,d)>=0.}
    };
    inside(i,b-a)&&inside(j,a-b)&&(0..len).all(|k| {
        let next=(k+1)%len;
        [k,next].contains(&i)||[k,next].contains(&j)||!crosses(a,b,coords[k],coords[next],n)
    })
}

impl Mesh {
    /// `mesh.vert_connect` and, with `path`, `mesh.vert_connect_path`.
    /// `Ok(Some(why))` is Blender's report on failure.
    pub fn connect_edit_vertices(&mut self,s:&EditSelection,mode:u8,path:bool)->Result<Option<&'static str>> {
        let visible=|domain:usize,count:usize| {
            (0..count).filter(|&i|s.flags[domain][i]!=0&&s.hidden[domain][i]==0).collect::<Vec<_>>()
        };
        let hidden=|domain:usize,count:usize|(0..count).filter(|&i|s.hidden[domain][i]!=0).collect::<Vec<_>>();
        let verts=visible(0,self.positions.len());
        if verts.is_empty() {return Ok(None);}
        let edges=visible(1,self.edges.len());
        let history=s.history.iter().copied().filter(|&[d,i]|s.flags[d][i]!=0).collect::<Vec<_>>();
        let (hidden_verts,hidden_faces)=(hidden(0,self.positions.len()),hidden(2,self.faces.len()));
        let done=self.apply_bm(crate::blend_bridge::BmEditOp::ConnectPath(crate::blend_bridge::ConnectInput {
            path,verts:&verts,edges:&edges,history:&history,hidden_verts:&hidden_verts,hidden_faces:&hidden_faces,
        }))?;
        if done.failed.is_some() {return Ok(done.failed);}
        let mut out=EditSelection::from_mesh(self);
        for e in done.edges {
            out.flags[1][e]=1;
            for v in self.edges[e] {out.flags[0][v]=1;}
        }
        out.reconcile(self,mode);
        out.attach(self);
        Ok(None)
    }

    pub fn connect_edit_nonplanar(&mut self,s:&EditSelection,angle_limit:f32)->Result<()> {
        let mut stack=s.domain_ids(2).filter(|&f|self.faces[f].corners.len()>3).collect::<Vec<_>>();
        let minimum=angle_limit.cos();
        while let Some(f)=stack.pop(){
            let coords=self.faces[f].corners.iter().map(|c|self.positions[c.vertex]).collect::<Vec<_>>();
            let len=coords.len();
            ensure!(len<=1024,"nonplanar split exceeds face complexity budget");
            let normal=newell(&coords,&(0..len).collect::<Vec<_>>());
            let mut best=None;
            let mut error=f32::INFINITY;
            for i in 0..len {for j in i+2..len {
                if i==0&&j==len-1 {continue;}
                let parts=arcs(len,i,j);
                let ns=parts.each_ref().map(|row|newell(&coords,row).normalize_or_zero());
                if ns.contains(&Vec3::ZERO) {continue;}
                let flatness=parts.iter().zip(ns).map(|(row,n)| {
                    row.iter().zip(row.iter().cycle().skip(1)).map(|(&a,&b)|(coords[a].dot(n)-coords[b].dot(n)).abs()).sum::<f32>()
                }).sum::<f32>();
                if flatness<error&&legal(&coords,i,j,normal) {error=flatness;best=Some((parts,ns[0].dot(ns[1])));}
            }}
            if let Some((parts,bend))=best && bend<minimum {
                let next=self.faces.len();
                self.split_edit_ngon(f,&parts);
                for i in [f,next] {if self.faces[i].corners.len()>3 {stack.push(i);}}
            }
        }
        let mut out=EditSelection::from_mesh(self);
        out.reconcile(self,7);
        out.attach(self);
        Ok(())
    }

    pub fn connect_edit_concave(&mut self,s:&EditSelection)->Result<()> {
        let mut diagonals=Vec::new();
        for f in s.domain_ids(2) {
            let n=self.faces[f].corners.len();
            if n<4{continue;}
            let coords=self.faces[f].corners.iter().map(|c|self.positions[c.vertex]).collect::<Vec<_>>();
            let normal=newell(&coords,&(0..n).collect::<Vec<_>>()).normalize_or_zero();
            if normal==Vec3::ZERO{continue;}
            let concave:BTreeSet<_>=(0..n).filter(|&i| {
                let [a,b,c]=[(i+n-1)%n,i,(i+1)%n].map(|j|coords[j]);
                (b-a).cross(c-b).dot(normal)<0.
            }).map(|i|self.faces[f].corners[i].vertex).collect();
            if concave.is_empty(){continue;}
            let mut tris=Vec::new();
            crate::triangulate::checked_triangles(n,|i|coords[i].to_array(),&mut tris)?;
            let parts=tris.into_iter().map(Vec::from).collect::<Vec<_>>();
            diagonals.extend(self.split_edit_ngon(f,&parts).into_iter().map(|[a,b]| {
                (concave.contains(&a)&&concave.contains(&b),self.positions[a].distance_squared(self.positions[b]),[a,b],normal)
            }));
        }
        diagonals.sort_by(|a,b|a.0.cmp(&b.0).then_with(||b.1.total_cmp(&a.1)));
        for (_,_,edge,normal) in diagonals {
            let incidence=self.uses();
            let Some(&[(a,i),(b,j)])=incidence.get(&edge).map(Vec::as_slice) else {continue;};
            let fa=&self.faces[a].corners;
            let fb=&self.faces[b].corners;
            let pos=|v|self.positions[v];
            let corner=|f:&[super::Corner],i:usize|pos(f[i%f.len()].vertex);
            let convex=|fa:&[super::Corner],i:usize,fb:&[super::Corner],j:usize| {
                let base=corner(fa,i);
                (corner(fb,j+2)-base).cross(corner(fa,i+fa.len()-1)-base).dot(normal)>f32::EPSILON
            };
            if convex(fa,i,fb,j)&&convex(fb,j,fa,i){self.join_faces_across(&BTreeSet::from([edge]))?;}
        }
        let mut out=EditSelection::from_mesh(self);
        out.reconcile(self,7);
        out.attach(self);
        Ok(())
    }
}
