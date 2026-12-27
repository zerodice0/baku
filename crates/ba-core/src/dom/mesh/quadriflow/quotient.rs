use super::{integer::Grid, math, topology::{NONE,next,prev}};
use glam::IVec2;
use std::collections::BTreeMap;

pub(super) struct Quotient {
    pub ids: Vec<[usize;3]>,
    pub angle: Vec<[i32;3]>,
    pub delta: Vec<IVec2>,
    allowed: Vec<[bool;2]>,
    pub faces: Vec<[usize;2]>,
    source: Vec<usize>,
    singular: Vec<bool>,
}

struct Link { edges: Vec<Option<(usize,i32)>>, faces: Vec<usize> }

/// The first and second face of every edge, in face order.
fn edge_faces(ids: &[[usize;3]], edges: usize) -> Vec<[usize;2]> {
    let mut faces = vec![[NONE;2];edges];
    for (i,f) in ids.iter().enumerate() {
        for &e in f {
            let x = &mut faces[e];
            x[usize::from(x[0]!=NONE)] = i;
        }
    }
    faces
}

impl Quotient {
    fn base(grid: &Grid) -> Self {
        let faces = edge_faces(&grid.ids,grid.delta.len());
        let singular = (0..grid.ids.len()).map(|i| { let [a,b,c]=grid.face_delta(i); a+b+c != IVec2::ZERO }).collect();
        Self { ids:grid.ids.clone(),angle:grid.angle.clone(),delta:grid.delta.clone(),allowed:grid.allowed.clone(),faces,source:(0..grid.ids.len()).collect(),singular }
    }

    fn coarsen(&self) -> Option<(Self,Link)> {
        let mut fixed: Vec<_> = self.singular.iter().map(|&x| u8::from(x)).collect();
        let mut state = vec![0_u8;self.faces.len()];
        for (i,(&d,&adjacent)) in self.delta.iter().zip(&self.faces).enumerate() {
            if d != IVec2::ZERO || adjacent.into_iter().any(|f| f != NONE && fixed[f] != 0) { continue; }
            for f in adjacent.into_iter().filter(|&f| f != NONE) {
                for &e in &self.ids[f] {
                    for &g in &self.faces[e] {
                        if g != NONE && fixed[g] == 0 { fixed[g] = 1; }
                    }
                }
            }
            for f in adjacent.into_iter().filter(|&f| f!=NONE) { fixed[f]=2; }
            state[i]=2;
        }
        for (i,&fs) in self.faces.iter().enumerate() {
            if state[i] != 2 && fs.into_iter().all(|f| f==NONE || fixed[f]==2) { state[i]=3; }
        }
        let mut mapping = vec![None;self.faces.len()];
        let mut faces = Vec::new();
        let mut path = Vec::new();
        for (i,&fs) in self.faces.iter().enumerate() {
            if state[i]!=0 || mapping[i].is_some() { continue; }
            let target = faces.len();
            mapping[i]=Some((target,0));
            if fs.into_iter().all(|f| f==NONE || fixed[f]<2) { faces.push(fs); continue; }
            let f0 = if fs[1]==NONE || fs[0]!=NONE && fixed[fs[0]]<2 { fs[0] } else { fs[1] };
            let (mut e,mut f,mut rot)=(i,f0,0);
            path.clear();
            path.push(i);
            loop {
                // An edge with both ends on one face (an earlier level's
                // closed path) leaves `f` as it is, and a walk through it
                // revisits edges; the last visit's orientation wins.
                let [a,b]=self.faces[e];
                if a==f { f=b; } else if b==f { f=a; }
                if f==NONE || fixed[f]<2 { faces.push([f0,f]); break; }
                if path.len()>2*self.faces.len() { return None; }
                let j=self.ids[f].iter().position(|&x| x==e)?;
                if let Some(k)=(0..3).find(|&k| self.ids[f][k]!=e && state[self.ids[f][k]]!=2) {
                    e=self.ids[f][k];
                    rot=(rot+self.angle[f][k]-self.angle[f][j]+6)%4;
                    mapping[e]=Some((target,rot));
                    path.push(e);
                } else {
                    if self.delta[e]!=IVec2::ZERO { return None; }
                    for &e in &path { mapping[e]=Some((target,0)); }
                    faces.push([f0,f0]); break;
                }
            }
        }
        if faces.len()==self.faces.len() { return None; }
        let mut delta=vec![IVec2::ZERO;faces.len()];
        let mut allowed=vec![[true;2];faces.len()];
        for (i,m) in mapping.iter().enumerate() {
            if let Some((e,rot))=*m {
                if rot==0 { delta[e]=self.delta[i]; }
                let d=(rot&1) as usize;
                allowed[e][0]&=self.allowed[i][d];
                allowed[e][1]&=self.allowed[i][1-d];
            }
        }
        let mut upper=vec![NONE;self.ids.len()];
        let mut ids=Vec::new();
        let mut angle=Vec::new();
        let mut source=Vec::new();
        let mut singular=Vec::new();
        for (i,&[a,b,c]) in self.ids.iter().enumerate() {
            let (Some((a,ra)),Some((b,rb)),Some((c,rc)))=(mapping[a],mapping[b],mapping[c]) else { continue };
            upper[i]=ids.len();
            ids.push([a,b,c]);
            let [x,y,z]=self.angle[i];
            // Remainders, not masks: a negative quarter turn from repairs
            // keeps its sign, as `rshift90` treats it differently.
            angle.push([(x+4-ra)%4,(y+4-rb)%4,(z+4-rc)%4]);
            source.push(self.source[i]);
            singular.push(self.singular[i]);
        }
        for fs in &mut faces { for f in fs { if *f!=NONE { *f=upper[*f]; } } }
        Some((Self {ids,angle,delta,allowed,faces,source,singular},Link {edges:mapping,faces:upper}))
    }

    pub fn directed(&self) -> Option<Vec<usize>> {
        let mut dir = vec![NONE;self.ids.len()*3];
        for (i,&[a,b]) in self.faces.iter().enumerate() {
            if a==NONE || b==NONE { continue; }
            let x=a*3+self.ids[a].iter().position(|&e|e==i)?;
            let y=b*3+self.ids[b].iter().rposition(|&e|e==i)?;
            dir[x]=y; dir[y]=x;
        }
        Some(dir)
    }

    fn face_area(&self, f: usize) -> i64 {
        let x=math::shift(self.delta[self.ids[f][0]],self.angle[f][0]);
        let y=math::shift(self.delta[self.ids[f][1]],self.angle[f][1]);
        math::det(x,y)
    }

    fn shrink(&mut self, dir: &[usize], mut e: usize, limit: i32) -> bool {
        if e==NONE { return false; }
        let initial=e;
        loop {
            e=prev::<3>(e);
            if dir[e]==NONE { break; }
            e=dir[e];
            if e==initial { break; }
        }
        let start=e;
        let first=self.delta[self.ids[e/3][e%3]];
        let mut shift=first;
        let mut updates=BTreeMap::new();
        let mut changed=Vec::new();
        loop {
            let id=self.ids[e/3][e%3];
            let d=updates.entry(id).or_insert(self.delta[id]);
            for j in 0..2 { if shift[j]!=0 && !self.allowed[id][j] { return false; } }
            *d-=shift;
            if d.x.abs()>limit || d.y.abs()>limit || d.x.abs()>1 && d.y!=0 || d.y.abs()>1 && d.x!=0 { return false; }
            changed.push(e/3);
            e=dir[e];
            if e==NONE { return false; }
            shift=-math::shift(shift,self.angle[e/3][e%3]);
            e=next::<3>(e);
            shift=math::shift(shift,(-self.angle[e/3][e%3])&3);
            if e==start { break; }
        }
        if shift!=first { return false; }
        let before=changed.iter().filter(|&&f|self.face_area(f)<0).count();
        for (&i,x) in &mut updates { std::mem::swap(&mut self.delta[i],x); }
        let after=changed.iter().filter(|&&f|self.face_area(f)<0).count();
        if after<before { return true; }
        for (&i,x) in &mut updates { std::mem::swap(&mut self.delta[i],x); }
        false
    }

    fn repair(&mut self) -> bool {
        let Some(dir)=self.directed() else { return false; };
        let flipped:Vec<_>=(0..self.ids.len()).filter(|&f|self.face_area(f)<0).collect();
        let mut change=false;
        for f in flipped {
            if self.face_area(f)>=0 { continue; }
            for j in 0..3 {
                if self.shrink(&dir,f*3+j,1) || self.shrink(&dir,dir[f*3+j],1) { change=true; break; }
            }
        }
        change
    }

    fn inherit(&mut self, upper: &Self, link: Link) {
        for (i,m) in link.edges.iter().enumerate() {
            self.delta[i]=m.map_or(IVec2::ZERO,|(e,r)|math::shift(upper.delta[e],(-r)&3));
        }
        for (i,&f) in link.faces.iter().enumerate() {
            if f==NONE { continue; }
            for j in 0..3 {
                if let Some((_,r))=link.edges[self.ids[i][j]] { self.angle[i][j]=(upper.angle[f][j]+r)%4; }
            }
        }
    }
}

fn hierarchy(base: Quotient) -> Vec<(Quotient, Option<Link>)> {
    let mut out=vec![(base,None)];
    for _ in 1..100 {
        let Some((q,link))=out.last().and_then(|(q,_)|q.coarsen()) else { break };
        out.push((q,Some(link)));
    }
    out
}

fn repair(base: Quotient) -> Quotient {
    let mut levels=hierarchy(base);
    let (mut top,mut link)=levels.pop().expect("base level");
    if top.repair() {
        top.faces=edge_faces(&top.ids,top.delta.len());
        top=repair(top);
    }
    while let Some((mut low,next))=levels.pop() {
        if let Some(link)=link { low.inherit(&top,link); }
        top=low;
        link=next;
    }
    top
}

pub(super) fn fix(grid: &mut Grid) {
    let q=repair(Quotient::base(grid));
    grid.delta=q.delta;
    grid.angle=q.angle;
}

pub(super) fn extract_levels(grid: &Grid) -> Quotient {
    hierarchy(Quotient::base(grid)).pop().expect("base level").0
}

impl Quotient { pub fn source(&self, f: usize) -> usize { self.source[f] } }
