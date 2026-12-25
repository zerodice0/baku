use super::{Corner, EditSelection, Face, Mesh, attrs::AttrElem, key};
use anyhow::{Result, ensure};
use rustc_hash::FxHashSet;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy)]
pub struct JoinTriangleLimits {
    pub face_angle: f32,
    pub shape_angle: f32,
    pub uv: bool,
    pub color: bool,
    pub seam: bool,
    pub sharp: bool,
    pub material: bool,
    pub deselect: bool,
}

impl Mesh {
    pub fn join_edit_triangles(&mut self, s: &EditSelection, limits: JoinTriangleLimits) -> Result<()> {
        let incidence=self.uses();
        let mut candidates=Vec::new();
        let flag=|e,name| self.attrs.edge_attrs.iter().find(|a|a.name==name).is_some_and(|a|a.values.get(&e)==Some(&AttrElem::Bool(true)));
        for (ei,&[a,b]) in self.edges.iter().enumerate() {
            let edge=key(a,b);
            let Some(&[(f,j),(g,k)])=incidence.get(&edge).map(Vec::as_slice) else {continue;};
            let (left,right)=(&self.faces[f],&self.faces[g]);
            if left.corners.len()!=3 || right.corners.len()!=3 || s.flags[2][f]==0 || s.flags[2][g]==0 || s.hidden[2][f]!=0 || s.hidden[2][g]!=0 {continue;}
            let (a,b)= (left.corners[j].vertex,left.corners[(j+1)%3].vertex);
            if right.corners[k].vertex!=b || (limits.material && left.material!=right.material) || (limits.seam && flag(edge,"uv_seam")) || (limits.sharp && flag(edge,"sharp_edge")) {continue;}
            let [c,d]=[left.corners[(j+2)%3].vertex,right.corners[(k+2)%3].vertex];
            if c==d {continue;}
            let x=left.area(&self.positions).normalize_or_zero();
            let y=right.area(&self.positions).normalize_or_zero();
            let bend=x.dot(y).clamp(-1.,1.).acos();
            if bend>limits.face_angle {continue;}
            let verts=[a,d,b,c];
            let p=verts.map(|i|self.positions[i]);
            let cross=|a:usize,b:usize,c:usize|(p[b]-p[a]).cross(p[c]-p[a]);
            let alt=[cross(1,2,3),cross(3,0,1)];
            let alt_bend=alt[0].normalize_or_zero().dot(alt[1].normalize_or_zero()).clamp(-1.,1.).acos();
            let area=cross(0,1,2).length()+cross(0,2,3).length();
            let alt_area=alt[0].length()+alt[1].length();
            let mut error=bend+alt_bend;
            let mut legal=true;
            for i in 0..4 {
                let before=(p[i]-p[(i+3)%4]).normalize_or_zero();
                let after=(p[(i+1)%4]-p[i]).normalize_or_zero();
                let deviation=(before.dot(after).clamp(-1.,1.).acos()-std::f32::consts::FRAC_PI_2).abs();
                let convex=before.cross(after).dot(x+y)>0.;
                if !convex || deviation>limits.shape_angle {legal=false;break;}
                error+=deviation;
            }
            if !legal {continue;}
            let different_uv = left.corners[j].uv!=right.corners[(k+1)%3].uv || left.corners[(j+1)%3].uv!=right.corners[k].uv;
            let mut different_color=false;
            let mut different_layer=false;
            for layer in &self.attrs.corner_attrs {
                let v=layer.values[f][j]!=layer.values[g][(k+1)%3] || layer.values[f][(j+1)%3]!=layer.values[g][k];
                if matches!(layer.default,AttrElem::Float2(_)) && limits.uv && v {legal=false;break;}
                if matches!(layer.default,AttrElem::ColorFloat(_) | AttrElem::ColorByte(_)) {different_color|=v;}
                else {different_layer|=v && !layer.name.starts_with(".uv_select");}
            }
            if !legal || (limits.uv && different_uv) || (limits.color && different_color) {continue;}
            error=error/std::f32::consts::TAU+1.-area.min(alt_area)/area.max(alt_area);
            candidates.push((error,ei,f,g,edge,verts,different_uv||different_color||different_layer));
        }
        candidates.sort_unstable_by(|a,b|a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        let mut joined=BTreeSet::new();
        let mut faces=BTreeSet::new();
        let mut merged=BTreeSet::new();
        for (_,_,a,b,e,mut verts,discontinuous) in candidates {
            if faces.contains(&a) || faces.contains(&b) {continue;}
            ensure!(!discontinuous,"merge across discontinuous corner attributes requires Blender's loop transfer");
            faces.extend([a,b]);joined.insert(e);
            verts.sort_unstable();merged.insert(verts);
        }
        if joined.is_empty() {return Ok(());}
        self.join_faces_across(&joined)?;
        if limits.deselect {
            let mut out=EditSelection::from_mesh(self);
            for (i,face) in self.faces.iter().enumerate() {
                if face.corners.len()==4 {
                    let mut ids=std::array::from_fn(|j|face.corners[j].vertex);
                    ids.sort_unstable();
                    if merged.contains(&ids) {out.flags[2][i]=0;}
                }
            }
            out.reconcile(self,4);
            out.attach(self);
        }
        Ok(())
    }

    pub fn fill_edit_holes(&mut self, s:&EditSelection, sides:usize)->Result<bool> {
        let incidence=self.uses();
        let mut next=BTreeMap::new();
        let mut incoming=BTreeMap::<usize,usize>::new();
        for ei in s.domain_ids(1) {
            let [a,b]=self.edges[ei];
            let Some(&[(f,j)])=incidence.get(&key(a,b)).map(Vec::as_slice) else {continue;};
            let face=&self.faces[f];
            let (a,b)=(face.corners[j].vertex,face.corners[(j+1)%face.corners.len()].vertex);
            ensure!(next.insert(b,(a,f,j)).is_none(),"'sides={sides}' has a branching or inconsistently oriented hole boundary");
            *incoming.entry(a).or_default()+=1;
        }
        ensure!(incoming.values().all(|&n|n==1),"'sides={sides}' has a branching hole boundary");
        let orig=self.faces.len();
        while let Some((start, _))=next.first_key_value() {
            let start=*start;
            let mut at=start;
            let mut row=Vec::new();
            while let Some((dst,f,j))=next.remove(&at) {
                row.push((at,f,(j+1)%self.faces[f].corners.len()));
                at=dst;
            }
            if at!=start || row.len()<3 || (sides!=0 && row.len()>sides) {continue;}
            let first=row[0].1;
            let base=&self.faces[first];
            ensure!(row.iter().all(|&(_,f,_)|self.faces[f].material==base.material && self.faces[f].smooth==base.smooth),"'sides={sides}' requires a uniform material and smoothness around the hole");
            let rows:Vec<_>=row.iter().map(|&(_,f,j)| self.attrs.corner_attrs.iter().map(|layer|layer.values[f][j]).collect::<Vec<_>>()).collect();
            let face=base.child(row.iter().map(|&(v,f,j)|Corner{vertex:v,uv:self.faces[f].corners[j].uv}).collect::<Vec<_>>());
            self.attrs.push_face(&self.attrs.capture_face(first),&rows);
            self.faces.push(face);
        }
        if self.faces.len()==orig {return Ok(false);}
        let mut out=EditSelection::from_mesh(self);
        out.flags[2][orig..].fill(1);
        out.reconcile(self,7);
        out.attach(self);
        Ok(true)
    }

    pub fn subdivide_edit_edge_ring(&mut self,s:&EditSelection,cuts:usize,interpolation:&str,smoothness:f32)->Result<bool> {
        let edges:BTreeSet<_>=s.domain_ids(1).collect();
        if edges.is_empty() || cuts==0 {return Ok(false);}
        let sources:Vec<_>=edges.iter().map(|&i|self.edges[i]).collect();
        let keyset:BTreeSet<_>=sources.iter().map(|&[a,b]|key(a,b)).collect();
        let incidence=self.uses();
        let rail=self.positions[sources[0][1]]-self.positions[sources[0][0]];
        ensure!(interpolation!="SURFACE","'interpolation=SURFACE' requires surface tangents");
        if interpolation=="PATH" {ensure!(rail.length_squared()>0.,"'interpolation=PATH' has a zero-length rail");}
        for &[a,b] in &sources {
            let Some(adjoining)=incidence.get(&key(a,b)).filter(|row|row.len()<=2) else {
                anyhow::bail!("'interpolation={interpolation}' requires manifold edges incident to quad strips");
            };
            for &(f,j) in adjoining {
                let face=&self.faces[f];
                ensure!(face.corners.len()==4 && s.hidden[2][f]==0,
                    "'interpolation={interpolation}' requires visible quad strips");
                let [v,w,c,d]=[0,1,2,3].map(|i|face.corners[(j+i)%4].vertex);
                ensure!(keyset.contains(&key(c,d)),"'interpolation={interpolation}' requires both sides of each ring quad selected");
                ensure!(!keyset.contains(&key(w,c))&&!keyset.contains(&key(v,d)),
                    "'interpolation={interpolation}' cannot split intersecting rings");
                if interpolation=="PATH" {
                    let r=self.positions[b]-self.positions[a];
                    ensure!(r.abs_diff_eq(rail,1e-6)||r.abs_diff_eq(-rail,1e-6),
                        "'interpolation=PATH' requires parallel rails of equal length");
                    let side=self.positions[c]-self.positions[w];
                    ensure!(side.dot(rail).abs()<=1e-6, "'interpolation=PATH' requires perpendicular rails and rims");
                }
            }
        }
        let opts=serde_json::json!({"cuts":cuts,"ring_only":true});
        let start=self.positions.len();
        self.loop_cut(&opts,&edges)?;
        if interpolation=="PATH" {
            // Each straight, parallel rim faces its opposite. The Bézier tangents
            // are opposite, so both handles have length 3/8 of the rail.
            let handle=0.375*smoothness;
            for (i,&[a,b]) in sources.iter().enumerate() {
                for j in 1..=cuts {
                    let t=j as f32/(cuts+1) as f32;
                    let u=1.-t;
                    let beta=3.*u*t*(u*handle+t*(1.-handle))+t*t*t;
                    self.positions[start+i*cuts+j-1]=self.positions[a].lerp(self.positions[b],beta);
                }
            }
        }
        let mut out=EditSelection::from_mesh(self);
        out.flags[0][start..].fill(0);
        out.attach(self);
        Ok(true)
    }

    pub fn hull_edit_points(&mut self, s:&EditSelection, delete_unused:bool, use_existing_faces:bool, join_triangles:bool)->Result<bool> {
        let ids:Vec<_>=s.domain_ids(0).collect();
        if ids.len()<3 {return Ok(false);}
        ensure!(self.edges.iter().all(|&[a,b]|s.flags[0][a]==0 && s.flags[0][b]==0),
            "'use_existing_faces={use_existing_faces}' requires isolated selected points; connected hull replacement is not supported");
        let input=ids.iter().map(|&i|self.positions[i].to_array()).collect();
        let polygons=crate::blend_bridge::edit_hull(input)?;
        ensure!(polygons.iter().all(|p|p.len()<=if join_triangles {4}else{3}),
            "'join_triangles={join_triangles}' cannot retain Blender's triangulation on this coplanar hull facet");
        let faces:Vec<Vec<_>>=polygons.into_iter().map(|p|p.into_iter().map(|i|ids[i]).collect()).collect();
        let used:BTreeSet<_>=faces.iter().flatten().copied().collect();
        self.append_hull_faces(s,faces);
        if delete_unused {
            self.remove_unused((0..self.positions.len()).map(|i|s.flags[0][i]==0 || used.contains(&i)).collect());
        }
        Ok(true)
    }

    fn append_hull_faces(&mut self,s:&EditSelection,faces:Vec<Vec<usize>>) {
        let orig=self.faces.len();
        let mut boundary=BTreeSet::new();
        for inds in faces {
            for (&a,&b) in inds.iter().zip(inds.iter().cycle().skip(1)) {boundary.insert(key(a,b));}
            let face=Face::new(inds);
            let attrs=self.attrs.default_face();
            let rows=vec![self.attrs.default_corner();face.corners.len()];
            self.attrs.push_face(&attrs,&rows);
            self.faces.push(face);
        }
        self.rebuild(&FxHashSet::default());
        let mut out=EditSelection::from_mesh(self);
        out.flags[0][..s.flags[0].len()].copy_from_slice(&s.flags[0]);
        out.flags[2][orig..].fill(1);
        for (i,&[a,b]) in self.edges.iter().enumerate() { if boundary.contains(&key(a,b)) {out.flags[1][i]=1;} }
        out.reconcile(self,7);
        out.attach(self);
    }

    pub fn delete_edit_loop(&mut self,s:&EditSelection,split:bool)->Result<bool> {
        let selected:BTreeSet<_>=s.domain_ids(1).map(|i| {let [a,b]=self.edges[i];key(a,b)}).collect();
        if selected.is_empty() {return Ok(false);}
        let incidence=self.uses();
        let mut target_faces=BTreeSet::new();
        let mut usage=vec![0;self.positions.len()];
        let mut degree=vec![0;self.positions.len()];
        for e in &selected {
            let Some(pair)=incidence.get(e).filter(|v|v.len()==2&&v.iter().all(|&(f,_)|s.hidden[2][f]==0)) else {
                anyhow::bail!("'use_face_split={split}' requires a manifold selected edge loop");
            };
            for &(f,_) in pair {target_faces.insert(f);}
            for &v in e {usage[v]+=1;}
        }
        for &[a,b] in &self.edges {degree[a]+=1;degree[b]+=1;}
        for (v,&edges) in usage.iter().enumerate().filter(|&(_, &edges)|edges!=0) {
            ensure!(edges==2,"'use_face_split={split}' requires closed, unbranched selected loops");
            ensure!(degree[v]>2,"'use_face_split={split}' cannot collapse degree-two endpoint vertices");
        }
        let mut out=s.clone();
        for &i in &target_faces {out.flags[2][i]=1;}
        out.attach(self);
        if split {
            for f in 0..self.faces.len() {
                let face=&self.faces[f];
                let n=face.corners.len();
                if n<4 {continue;}
                let tag=|i:usize| {let v=face.corners[i%n].vertex;degree[v]>2 && degree[v]-usage[v]<=2};
                let cuts:Vec<_>=(0..n).filter(|&j|tag(j)&&!tag(j+n-1)&&!tag(j+1)).collect();
                if let [i]=cuts.as_slice() {
                    let (prev,next)=((i+n-1)%n,(i+1)%n);
                    let primary=(0..n).filter(|j|j!=i).collect();
                    let corner=vec![prev,*i,next];
                    self.split_edit_ngon(f,&[primary,corner]);
                } else {
                    ensure!(cuts.len()<2,"'use_face_split=true' requires a single cut at each loop-adjacent face");
                }
            }
        }
        self.join_faces_across(&selected)?;
        let mut out=EditSelection::from_mesh(self);
        out.reconcile(self,7);
        out.attach(self);
        Ok(true)
    }

    pub(super) fn split_edit_ngon(&mut self, f:usize, parts:&[Vec<usize>])->BTreeSet<[usize;2]> {
        let face=self.faces[f].clone();
        let old=self.face_edges();
        let rows=self.attrs.capture_face_corners(f,face.corners.len());
        let data=self.attrs.capture_face(f);
        for (i,part) in parts.iter().enumerate() {
            let child=face.child(part.iter().map(|&j|face.corners[j]).collect::<Vec<_>>());
            let layer_rows=part.iter().map(|&j|rows[j].clone()).collect::<Vec<_>>();
            if i==0 {
                self.faces[f]=child;
                for (layer,a) in self.attrs.corner_attrs.iter_mut().enumerate() {
                    a.values[f]=layer_rows.iter().map(|row|row[layer]).collect();
                }
            } else {
                self.faces.push(child);
                self.attrs.push_face(&data,&layer_rows);
            }
        }
        self.rebuild(&old);
        self.face_edges().difference(&old).copied().collect()
    }
}
