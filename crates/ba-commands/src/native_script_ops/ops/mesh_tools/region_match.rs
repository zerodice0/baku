use super::*;
use std::collections::{BTreeMap, HashMap, HashSet};

fn edge(a:usize,b:usize)->[usize;2] {[a.min(b),a.max(b)]}

struct Graph<'a> {
    mesh:&'a Mesh,
    edges:Vec<Vec<usize>>,
    vertices:Vec<Vec<(usize,usize)>>,
    disk:Vec<Vec<usize>>,
    radial:Vec<Vec<usize>>,
}

impl<'a> Graph<'a> {
    fn new(mesh:&'a Mesh)->Self {
        let mut edges=Vec::with_capacity(mesh.faces.len());
        let mut vertices=vec![Vec::new();mesh.positions.len()];
        let mut disk=vec![Vec::new();mesh.positions.len()];
        let mut radial=vec![Vec::new();mesh.edges.len()];
        let lookup:HashMap<_,_>=mesh.edges.iter().enumerate().map(|(i,&[a,b])|{
            disk[a].push(i);disk[b].push(i);(edge(a,b),i)
        }).collect();
        for (f,face) in mesh.faces.iter().enumerate() {
            edges.push(face.pairs().enumerate().map(|(c,(a,b))| {
                vertices[a.vertex].push((f,c));
                let e=lookup[&edge(a.vertex,b.vertex)];
                radial[e].push(f);
                e
            }).collect());
        }
        Self {mesh,edges,vertices,disk,radial}
    }

    fn other(&self,e:usize,v:usize)->usize {
        let [a,b]=self.mesh.edges[e];
        if a==v {b}else{a}
    }

    fn pivot(&self, region:&[usize], group:&[usize], id:usize)->Option<(usize,usize,HashSet<usize>)> {
        let tagged=|f|group[f]==id;
        let boundary=|e:usize|self.radial[e].len()==1||self.radial[e].iter().any(|&f|!tagged(f));
        let mut edges=HashSet::new();
        let mut fallback=None;
        let mut ids=HashMap::new();
        let mut wave=Vec::new();
        for &f in region {
            for &e in &self.edges[f] {
                edges.insert(e);
                if !boundary(e) {fallback=Some(e);continue;}
                for v in self.mesh.edges[e] {
                    ids.entry(v).or_insert_with(|| {
                        wave.push(v);
                        let mut value=103usize;
                        for &(f,i) in &self.vertices[v] {
                            let row=&self.edges[f];
                            let rim=boundary(row[i])||boundary(row[(i+row.len()-1)%row.len()]);
                            value^=row.len()*if rim {7}else{13};
                        }
                        (value^(self.vertices[v].len()*131)).max(1)
                    });
                }
            }
        }
        let mut distance=0usize;
        loop {
            let mut next=Vec::new();
            let mut discovered=HashSet::new();
            for &v in wave.iter().rev() {
                for &e in &self.disk[v] {
                    if !edges.contains(&e) {continue;}
                    let v=self.other(e,v);
                    if ids.contains_key(&v)||!discovered.insert(v) {continue;}
                    let mut len=0usize;
                    let mut count=0usize;
                    let mut sum=0usize;
                    for &e in &self.disk[v] {
                        if edges.contains(&e) && let Some(uid)=ids.get(&self.other(e,v)) {
                            count+=1;
                            sum=sum.wrapping_add(*uid);
                            len+=self.radial[e].iter().filter(|&&f|tagged(f)).map(|&f|self.edges[f].len()).sum::<usize>();
                        }
                    }
                    next.push((v,((count*23)^(len*31)^sum).max(1)));
                }
            }
            if next.is_empty() {break;}
            wave.clear();
            for (v,uid) in next {ids.insert(v,uid);wave.push(v);}
            distance+=1;
        }
        if distance==0 {return fallback.map(|e|(e,0,edges));}
        let deepest:HashSet<_>=wave.iter().copied().collect();
        let mut best=None::<(bool,[usize;2],usize)>;
        for v in wave.into_iter().rev() {
            for &e in &self.disk[v] {
                if !edges.contains(&e) {continue;}
                let u=self.other(e,v);
                let mut pair=[ids[&v],ids[&u]];
                pair.sort_unstable();
                let both=deepest.contains(&u);
                if best.is_none_or(|b|(both,pair)>(b.0,b.1)) {best=Some((both,pair,e));}
            }
        }
        if let Some((both,_,e))=best {Some((e,distance+usize::from(both),edges))}
        else{fallback.map(|e|(e,0,edges))}
    }
}

struct Walk<'a> {
    graph:&'a Graph<'a>,
    isolate:Option<(&'a [usize],usize)>,
    verts:HashMap<usize,usize>,
    faces:HashMap<usize,usize>,
    steps:Vec<Vec<usize>>,
    pass:usize,
}

impl<'a> Walk<'a> {
    fn new(graph:&'a Graph<'a>,e:usize,isolate:Option<(&'a [usize],usize)>)->Self {
        let mut w=Self {graph,isolate,verts:HashMap::new(),faces:HashMap::new(),steps:Vec::new(),pass:1};
        w.verts.extend(graph.mesh.edges[e].map(|v|(v,100003)));
        let mut start:Vec<_>=graph.radial[e].iter().copied().filter(|&f|w.accept(f)).collect();
        start.sort_by_key(|&f|graph.edges[f].len());
        for same_size in start.chunk_by(|&a,&b|graph.edges[a].len()==graph.edges[b].len()) {w.add(same_size);}
        w
    }

    fn accept(&self,f:usize)->bool {self.isolate.is_none_or(|(group,id)|group[f]==id)}

    fn face_uid(&self,f:usize)->usize {
        let mut uid=(self.pass*self.graph.edges[f].len()).wrapping_mul(1013);
        for c in &self.graph.mesh.faces[f].corners {
            if let Some(x)=self.verts.get(&c.vertex) {uid^=x.wrapping_mul(11);}
        }
        for &e in &self.graph.edges[f] {
            for &g in &self.graph.radial[e] {
                if g!=f && let Some(x)=self.faces.get(&g) {uid^=x.wrapping_mul(17);}
            }
        }
        uid
    }

    fn vert_uid(&self,v:usize)->usize {
        let mut uid=self.pass.wrapping_mul(1031);
        let mut count=0;
        for &e in &self.graph.disk[v] {
            if let Some(x)=self.verts.get(&self.graph.other(e,v)) {uid^=x.wrapping_mul(7);count+=1;}
        }
        uid^=count*43;
        count=0;
        for &(f,_) in &self.graph.vertices[v] {
            if let Some(x)=self.faces.get(&f) {uid^=x.wrapping_mul(13);count+=1;}
        }
        uid^(count*53)
    }

    fn add(&mut self,faces:&[usize]) {
        let mut values:Vec<_>=faces.iter().map(|&f|(f,self.face_uid(f))).collect();
        self.faces.extend(values.iter().copied());
        let mut verts=HashMap::new();
        let mut next=HashSet::new();
        for &f in faces {
            for c in &self.graph.mesh.faces[f].corners {
                let v=c.vertex;
                if !self.verts.contains_key(&v) {
                    verts.entry(v).or_insert_with(|| {
                        if self.graph.disk[v].iter().any(|&e|self.verts.contains_key(&self.graph.other(e,v))) {self.vert_uid(v)}else{0}
                    });
                }
            }
            for &e in &self.graph.edges[f] {
                for &g in &self.graph.radial[e] {
                    if !self.faces.contains_key(&g)&&self.accept(g) {next.insert(g);}
                }
            }
        }
        self.verts.extend(verts);
        for (f,x) in &mut values {*x=self.face_uid(*f);}
        self.faces.extend(values);
        self.steps.push(next.into_iter().collect());
        self.pass+=1;
    }

    fn groups(&self,i:usize)->BTreeMap<usize,Vec<usize>> {
        let mut out=BTreeMap::<_,Vec<_>>::new();
        for &f in &self.steps[i] {
            if !self.faces.contains_key(&f) {out.entry(self.face_uid(f)).or_default().push(f);}
        }
        out
    }

    fn refine(&mut self) {
        let mut values:Vec<_>=self.verts.keys().map(|&v|(v,self.vert_uid(v))).collect();
        self.verts.extend(values.iter().copied());
        values.clear();
        values.extend(self.faces.keys().map(|&f|(f,self.face_uid(f))));
        self.faces.extend(values);
    }
}

fn match_region<'a>(g:&'a Graph<'a>,a:usize,b:usize,group:&'a [usize],id:usize,n:usize)->Option<HashMap<usize,usize>> {
    let mut a=Walk::new(g,a,Some((group,id)));
    let mut b=Walk::new(g,b,None);
    if a.steps.len()!=b.steps.len()||b.faces.len()>n {return None;}
    loop {
        let mut matched=false;
        for i in (0..a.steps.len()).rev() {
            let src=a.groups(i);
            if src.is_empty() {continue;}
            let dst=b.groups(i);
            if dst.is_empty() {continue;}
            for (uid,src) in src {
                let Some(dst)=dst.get(&uid).filter(|d|d.len()>=src.len()) else{matched=false;break;};
                if src.len()==dst.len() {
                    a.add(&src);b.add(dst);matched=true;
                }
            }
        }
        if !matched||b.faces.len()>n {return None;}
        if b.faces.len()==n {return Some(b.faces);}
        a.refine();b.refine();
    }
}

pub(super) fn select(e:&mut NativeEngine,_:&Kw,t:&Targets,warnings:&mut Vec<String>)->Rna<&'static str> {
    let Some(o)=t.active(e) else {return CANCEL;};
    let mut s=e.mesh_edit_selection(o)?;
    if s.domain_ids(2).take(2).count()<2 {
        warnings.push("No face regions selected".into());
        return CANCEL;
    }
    let m=e.bmesh_read(o)?;
    let g=Graph::new(&m);
    let mut group=vec![usize::MAX;m.faces.len()];
    let mut seen=vec![false;m.positions.len()];
    let mut regions=Vec::new();
    for f in s.domain_ids(2) {
        if group[f]!=usize::MAX {continue;}
        let id=regions.len();
        let mut region=vec![f];
        group[f]=id;
        let mut i=0;
        while i<region.len() {
            for c in &m.faces[region[i]].corners {
                if std::mem::replace(&mut seen[c.vertex],true) {continue;}
                for &(next,_) in &g.vertices[c.vertex] {
                    if group[next]==usize::MAX&&s.flags[2][next]!=0&&s.hidden[2][next]==0 {
                        group[next]=id;region.push(next);
                    }
                }
            }
            i+=1;
        }
        regions.push(region);
    }
    let mut changed=false;
    for (id,region) in regions.iter().enumerate() {
        let Some((root,depth,mut visited))=g.pivot(region,&group,id) else{continue;};
        let hashes=(depth>0).then(|| {
            let base:Vec<_>=(0..m.positions.len()).map(|v| {
                let mut n=0usize;let mut f=0usize;let mut l=0usize;
                for &e in &g.disk[v] {
                    if !g.radial[e].is_empty() {n+=1;f+=g.radial[e].len();l+=g.radial[e].iter().map(|&f|g.edges[f].len()).sum::<usize>();}
                }
                (n*7)^(f*31).wrapping_mul(l*61)
            }).collect();
            base.iter().enumerate().map(|(v,&x)|g.disk[v].iter().filter(|&&e|!g.radial[e].is_empty())
                .fold(x,|sum,&e|sum.wrapping_add(base[g.other(e,v)]))).collect::<Vec<_>>()
        });
        let signature=|edge:usize|hashes.as_ref().map(|h|{let mut x=m.edges[edge].map(|v|h[v]);x.sort_unstable();x});
        let expected=signature(root);
        for edge in 0..m.edges.len() {
            if visited.contains(&edge)||g.radial[edge].is_empty()||signature(edge)!=expected {continue;}
            if let Some(matched)=match_region(&g,root,edge,&group,id,region.len()) {
                for &f in matched.keys() {
                    visited.extend(g.edges[f].iter().copied());
                    if s.hidden[2][f]==0 {s.flags[2][f]=1;}
                }
                changed=true;
            }
        }
    }
    if changed {
        s.reconcile(&m,4);
        e.mesh_write_edit_selection(o,&s)?;
        if let Some(data)=e.ptr(o,"data")? {e.image_editor_clear_uv_sync(data);}
    }else{warnings.push("No matching face regions found".into());}
    DONE
}
