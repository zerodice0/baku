use super::{field::Field, integer::Grid, math, topology::{NONE, edge}};
use glam::{DVec3, IVec2};

#[derive(Clone,Copy)]
struct Space { offset:i32, relative:[i32;3], q:DVec3, n:DVec3 }

#[derive(Clone,Copy)]
struct Pending { edge:usize, length:f64, size:i32 }

#[derive(Default)]
struct Queue(Vec<Pending>);
impl Queue {
    fn push(&mut self, value:Pending) {
        let i=self.0.len();
        self.0.push(value);
        self.up(i,value);
    }

    fn up(&mut self,mut i:usize,value:Pending) {
        while i>0 {
            let parent=(i-1)/2;
            if self.0[parent].size>=value.size {break;}
            self.0[i]=self.0[parent];
            i=parent;
        }
        self.0[i]=value;
    }

    fn pop(&mut self)->Option<Pending> {
        let value=self.0.pop()?;
        let Some(&root)=self.0.first() else{return Some(value)};
        let mut i=0;
        let n=self.0.len();
        // libstdc++'s adjust_heap picks the right child on ties.
        while 2*i+1<n {
            let left=2*i+1;
            let right=left+1;
            let child=if right<n&&self.0[right].size>=self.0[left].size {right}else{left};
            self.0[i]=self.0[child];
            i=child;
        }
        self.up(i,value);
        Some(root)
    }
}

fn read_space(field:&Field, grid:&Grid, f:usize) -> Space {
    let t = field.triangles[f];
    let (q,n)=(field.q[t[0]],field.n[t[0]]);
    // Blender's remainders, which stay negative for negative quarter turns.
    let mut relative = std::array::from_fn(|j| {
        let [a,b]=grid.ends[grid.ids[f][j]];
        let (x,y)=math::rank(field.q[a],field.n[a],q,n);
        let target=((y-x+4)%4+if t[j]==b {2} else {0})%4;
        (grid.angle[f][j]-target+4)%4
    });
    let [x,y,z]=relative;
    let offset=if x==y || x==z {x} else if y==z {y} else {0};
    for a in &mut relative { *a=(*a-offset+4)%4; }
    Space {offset,relative,q,n}
}

fn orient(field:&Field,grid:&mut Grid,space:&mut Space,f:usize,d:[i32;3],diff:[IVec2;3]) {
    let t=field.triangles[f];
    for j in 0..3 {
        let a=t[j].min(t[(j+1)%3]);
        let (x,y)=math::rank(field.q[a],field.n[a],space.q,space.n);
        let rot=(space.offset+d[j]+y-x+if t[j]!=a{2}else{0}+4)%4;
        grid.angle[f][j]=rot;
        grid.delta[grid.ids[f][j]]=math::shift(diff[j],(4-rot)%4);
    }
    space.relative=d;
}

pub(super) fn run(field:&mut Field, grid:&mut Grid) -> Option<()> {
    let mut diff:Vec<_>=(0..grid.ids.len()).map(|f|grid.face_delta(f)).collect();
    let mut spaces:Vec<_>=(0..grid.ids.len()).map(|f|read_space(field,grid,f)).collect();
    let mut queue=Queue::default();
    let push=|queue:&mut Queue,field:&Field,diff:&[[IVec2;3]],e:usize| {
        let d=diff[e/3][e%3];
        let size=d.x.abs().max(d.y.abs());
        if size<=1 { return; }
        let f=field.triangles[e/3];
        let length=(field.p[f[e%3]]-field.p[f[(e+1)%3]]).length_squared();
        queue.push(Pending{edge:e,length,size});
    };
    for (e,&o) in field.topology.opp.iter().enumerate() {
        let f=field.triangles[e/3];
        if o>e && !field.topology.non_manifold[f[e%3]] && !field.topology.non_manifold[f[(e+1)%3]] {
            push(&mut queue,field,&diff,e);
        }
    }
    while let Some(Pending{edge:e,length,..})=queue.pop() {
        let f=e/3;
        let i=e%3;
        let old_t=field.triangles[f];
        if (field.p[old_t[i]]-field.p[old_t[(i+1)%3]]).length_squared()!=length { continue; }
        let d0=diff[f][i];
        if d0.x.abs()<2 && d0.y.abs()<2 { continue; }
        let vn=field.p.len();
        let s=field.topology.split(&mut field.triangles,e,vn);
        let [a,b,c,d]=s.vertices;
        let [f,g,h,k]=s.faces;
        let r=s.reverse;
        let j=r%3;
        field.p.push((field.p[a]+field.p[b])*0.5);
        field.n.push(field.n[a]);
        field.q.push(field.q[a]);
        field.o.push((field.o[a]+field.o[b])*0.5);
        let sf=spaces[f];
        let fu=grid.ids[f];
        let [sa,sb,sc]=std::array::from_fn(|m|field.sharp[3*f+(i+m)%3]);
        let id0=fu[i];
        grid.ends[id0]=edge(a,vn);
        let id1=grid.ends.len();
        grid.ends.push(edge(vn,b));
        let id2=grid.ends.len();
        grid.ends.push(edge(vn,c));
        grid.delta.resize(grid.ends.len(),IVec2::ZERO);
        let d1=diff[f][(i+1)%3];
        let d2=diff[f][(i+2)%3];
        let half=d0/2;
        let len=field.triangles.len();
        spaces.resize(len,sf);
        diff.resize(len,[IVec2::ZERO;3]);
        grid.ids.resize(len,[0;3]);
        grid.angle.resize(len,[0;3]);
        field.sharp.resize(len*3,false);
        grid.ids[f]=[id2,fu[(i+2)%3],id0];
        field.sharp[f*3..f*3+3].copy_from_slice(&[false,sc,sa]);
        diff[f]=[d0+d1-half,d2,half];
        orient(field,grid,&mut spaces[f],f,[0,sf.relative[(i+2)%3],sf.relative[i]],diff[f]);
        if g!=NONE {
            let sg=spaces[g];
            let gu=grid.ids[g];
            let sh1=field.sharp[g*3+(j+1)%3];
            let sh2=field.sharp[g*3+(j+2)%3];
            let [dr,ds,dt]=std::array::from_fn(|m|diff[g][(j+m)%3]);
            let rot=(0..4).find(|&rot| math::shift(d0,rot)==dr)?;
            let part=math::shift(half,rot);
            let id3=grid.ends.len();
            grid.ends.push(edge(vn,d));
            grid.delta.push(IVec2::ZERO);
            grid.ids[g]=[id0,gu[(j+1)%3],id3];
            grid.ids[h]=[id3,gu[(j+2)%3],id1];
            field.sharp[g*3..g*3+3].copy_from_slice(&[sa,sh1,false]);
            field.sharp[h*3..h*3+3].copy_from_slice(&[false,sh2,sa]);
            diff[g]=[part,ds,dt+dr-part];
            diff[h]=[-dt-(dr-part),dt,dr-part];
            orient(field,grid,&mut spaces[g],g,[sg.relative[j],sg.relative[(j+1)%3],0],diff[g]);
            spaces[h]=spaces[g];
            orient(field,grid,&mut spaces[h],h,[0,sg.relative[(j+2)%3],sg.relative[j]],diff[h]);
        }
        spaces[k]=spaces[f];
        grid.ids[k]=[id1,fu[(i+1)%3],id2];
        field.sharp[k*3..k*3+3].copy_from_slice(&[sa,sb,false]);
        diff[k]=[d0-half,d1,half-(d0+d1)];
        orient(field,grid,&mut spaces[k],k,[sf.relative[i],sf.relative[(i+1)%3],0],diff[k]);
        for f in [f,g,h,k] {
            if f==NONE { continue; }
            for j in 0..3 {
                let d=grid.delta[grid.ids[f][j]];
                let old=grid.angle[f][j];
                if math::shift(d,old)!=diff[f][j] {
                    let rot=(0..4).find(|&r|math::shift(d,r)==diff[f][j]).unwrap_or(4);
                    grid.angle[f][j]=rot;
                    spaces[f].relative[j]=(spaces[f].relative[j]+rot-old)%4;
                }
            }
        }
        for f in [f,h,g,k] { if f!=NONE { for j in 0..3 { push(&mut queue,field,&diff,f*3+j); } } }
    }
    if grid.delta.iter().any(|d|d.x.abs()>1||d.y.abs()>1) { return None; }
    grid.allowed=vec![[true;2];grid.delta.len()];
    for (e,&sharp) in field.sharp.iter().enumerate() {
        if sharp {
            let i=grid.ids[e/3][e%3];
            grid.allowed[i]=[grid.delta[i].x!=0,grid.delta[i].y!=0];
        }
    }
    Some(())
}
