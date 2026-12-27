use super::{field::Field, flow::Flow, math::{self, Frame}, topology::{NONE, edge}};
use glam::IVec2;
use std::collections::VecDeque;

pub(super) struct Union {
    parent: Vec<usize>,
    size: Vec<usize>,
    angle: Vec<i32>,
}

impl Union {
    pub fn new(n: usize) -> Self { Self { parent:(0..n).collect(),size:vec![1;n],angle:vec![0;n] } }
    pub fn root(&mut self, a: usize) -> usize {
        let p = self.parent[a];
        if p == a { return a; }
        let r = self.root(p);
        self.angle[a] = (self.angle[a] + self.angle[p]) & 3;
        self.parent[a] = r;
        r
    }
    pub fn merge(&mut self, a: usize, b: usize) {
        let (p,q) = (self.root(a),self.root(b));
        if p == q { return; }
        let (p,q) = if self.size[p] < self.size[q] { (q,p) } else { (p,q) };
        self.parent[q] = p;
        self.size[p] += self.size[q];
    }
    fn rotate_merge(&mut self, a: usize, b: usize, u: i32, v: i32) {
        let (p,q) = (self.root(a),self.root(b));
        if p == q { return; }
        let angle = (u-v+self.angle[b]-self.angle[a]) & 3;
        if self.size[q] < self.size[p] {
            self.parent[q] = p;
            self.angle[q] = (-angle) & 3;
            self.size[p] += self.size[q];
        } else {
            self.parent[p] = q;
            self.angle[p] = angle;
            self.size[q] += self.size[p];
        }
    }
    pub fn compact(&mut self) -> (usize, Vec<usize>) {
        let mut compact = vec![NONE; self.parent.len()];
        let mut n = 0;
        for (i,&p) in self.parent.iter().enumerate() {
            if i == p { compact[i]=n; n+=1; }
        }
        (n,(0..self.parent.len()).map(|i| compact[self.root(i)]).collect())
    }
}

struct Mt { state: [u32;624], cursor: usize }
impl Mt {
    fn new(seed: u32) -> Self {
        let mut state = [seed;624];
        for i in 1..624 { state[i] = 1812433253_u32.wrapping_mul(state[i-1] ^ (state[i-1] >> 30)).wrapping_add(i as u32); }
        Self { state, cursor:624 }
    }
    fn draw(&mut self) -> u32 {
        if self.cursor == 624 {
            for i in 0..624 {
                let j = (i+1)%624;
                let x = (self.state[i] & 0x80000000) | (self.state[j] & 0x7fffffff);
                self.state[i] = self.state[(i+397)%624] ^ (x>>1) ^ if x&1==0 { 0 } else { 0x9908b0df };
            }
            self.cursor = 0;
        }
        let mut x = self.state[self.cursor];
        self.cursor += 1;
        x ^= x >> 11;
        x ^= (x << 7) & 0x9d2c5680;
        x ^= (x << 15) & 0xefc60000;
        x ^ (x >> 18)
    }
    fn bounded(&mut self, n: u32) -> usize {
        loop {
            let x = u64::from(self.draw()) * u64::from(n);
            if x as u32 >= n.wrapping_neg() % n { return (x >> 32) as usize; }
        }
    }
    fn shuffle<T>(&mut self, values: &mut [T]) {
        let n = values.len();
        if n < 2 { return; }
        if u32::MAX as usize / n >= n {
            let mut i = 1;
            if n % 2 == 0 { values.swap(i,self.bounded(2)); i+=1; }
            while i < n {
                let b = i+2;
                let r = self.bounded(((i+1)*b) as u32);
                values.swap(i,r/b);
                values.swap(i+1,r%b);
                i+=2;
            }
        } else {
            for i in 1..n { values.swap(i,self.bounded((i+1) as u32)); }
        }
    }
}

pub(super) struct Grid {
    pub ids: Vec<[usize;3]>,
    pub angle: Vec<[i32;3]>,
    pub ends: Vec<[usize;2]>,
    pub delta: Vec<IVec2>,
    pub allowed: Vec<[bool;2]>,
}

fn face_frame(field: &Field, t: [usize;3]) -> ([Frame;3], [i32;3]) {
    let mut frames = t.map(|i| Frame { p:field.p[i],n:field.n[i],q:math::normalized(field.q[i]),o:field.o[i] });
    let rot = frames.map(|f| [0,1,2,3].map(|r| math::rotate(f.q,f.n,r)));
    let mut best = f64::NEG_INFINITY;
    let mut ranks = [0;3];
    for i in 0..4 {
        for j in 0..4 {
            for k in 0..4 {
                let (a,b,c) = (rot[0][i],rot[1][j],rot[2][k]);
                let d = a.dot(b).min(b.dot(c)).min(c.dot(a));
                if d > best { best = d; ranks = [i as i32,j as i32,k as i32]; }
            }
        }
    }
    for i in 0..3 { frames[i].q = rot[i][ranks[i] as usize]; }
    (frames,ranks)
}

impl Grid {
    pub fn new(field: &Field, seed: u32) -> Self {
        let mut ids = vec![[NONE;3];field.triangles.len()];
        let mut angle = Vec::with_capacity(field.triangles.len());
        let mut ends = Vec::new();
        let mut delta = Vec::new();
        let mut directed = Vec::<[usize;2]>::new();
        for (f,&t) in field.triangles.iter().enumerate() {
            let (frames,ranks) = face_frame(field,t);
            for j in 0..3 {
                let k = (j+1)%3;
                let (a,b) = (t[j],t[k]);
                let (_,_,x,y) = math::compatible(frames[j],frames[k],field.scale,true);
                let diff = if a>b { math::shift(y-x,ranks[k]) } else { math::shift(x-y,ranks[j]) };
                let e = f*3+j;
                let opp = field.topology.opp[e];
                let id = ids[f][j];
                if id == NONE {
                    ids[f][j] = ends.len();
                    if opp != NONE { ids[opp/3][opp%3] = ends.len(); }
                    ends.push(edge(a,b));
                    delta.push(diff);
                    directed.push([e,NONE]);
                } else {
                    directed[id][1] = e;
                    if !field.singular[f] { delta[id] = diff; }
                }
            }
            let [a,b,c] = t;
            let (x,y) = math::rank(field.q[a],field.n[a],field.q[b],field.n[b]);
            let (u,v) = math::rank(field.q[a],field.n[a],field.q[c],field.n[c]);
            let (rb,rc) = ((x-y) & 3,(u-v) & 3);
            angle.push([if b<a {(rb+2)&3} else {0}, if c<b {(rc+2)&3} else {rb}, if c<a {rc} else {2}]);
        }
        let mut sharp = vec![false;ends.len()];
        let mut allowed = vec![[true;2];ends.len()];
        for (e,&is_sharp) in field.sharp.iter().enumerate() {
            if !is_sharp { continue; }
            let id = ids[e/3][e%3];
            sharp[id] = true;
            let [a,b] = ends[id];
            if delta[id].x != 0 && delta[id].y != 0 {
                let d = field.o[b]-field.o[a];
                if field.q[a].dot(d).abs() > field.n[a].cross(field.q[a]).dot(d) { delta[id].y = 0; }
                else { delta[id].x = 0; }
            }
            allowed[id] = [delta[id].x != 0,delta[id].y != 0];
        }
        let mut tree = Union::new(angle.len());
        let merge = |tree: &mut Union, [x,y]: [usize;2]| {
            if y == NONE { return; }
            tree.rotate_merge(x/3,y/3,(angle[y/3][y%3]+2)&3,angle[x/3][x%3]);
        };
        for (i,&[x,y]) in directed.iter().enumerate() {
            if y != NONE && !sharp[i] && !field.singular[x/3] && !field.singular[y/3] { merge(&mut tree,[x,y]); }
        }
        for (f,&sing) in field.singular.iter().enumerate() {
            if sing {
                for &i in &ids[f] { if !sharp[i] { merge(&mut tree,directed[i]); } }
            }
        }
        for (i,&e) in directed.iter().enumerate() { if sharp[i] { merge(&mut tree,e); } }
        for (i,rot) in angle.iter_mut().enumerate() {
            tree.root(i);
            for x in rot { *x = (*x+tree.angle[i])&3; }
        }
        let mut grid = Self { ids,angle,ends,delta,allowed };
        let mut mt = Mt::new(seed);
        let mut colors = vec![NONE;grid.ids.len()];
        let mut num = 0;
        let mut queue = VecDeque::new();
        for i in 0..colors.len() {
            if colors[i] != NONE { continue; }
            colors[i] = num;
            queue.push_back(i);
            while let Some(f) = queue.pop_front() {
                for &e in &grid.ids[f] {
                    let [a,b] = directed[e];
                    if b == NONE || sharp[e] || (grid.angle[a/3][a%3]-grid.angle[b/3][b%3])&3 != 2 { continue; }
                    for g in [a/3,b/3] {
                        if colors[g] == NONE { colors[g] = num; queue.push_back(g); }
                    }
                }
            }
            num+=1;
        }
        grid.balance(num, &colors, true, &mut mt);
        let equations = grid.equations();
        let mut tree = Union::new(grid.ids.len()*2);
        for (i,&(a,x,b,y)) in equations.iter().enumerate() {
            if b != NONE && x == -y && grid.allowed[i/2][i%2] { tree.merge(a,b); }
        }
        let (num,colors) = tree.compact();
        grid.balance(num,&colors,false,&mut mt);
        grid
    }

    pub fn face_delta(&self, f: usize) -> [IVec2;3] {
        std::array::from_fn(|j| math::shift(self.delta[self.ids[f][j]],self.angle[f][j]))
    }

    fn equations(&self) -> Vec<(usize,i32,usize,i32)> {
        let mut out = vec![(NONE,0,NONE,0);self.delta.len()*2];
        for (i,face) in self.ids.iter().enumerate() {
            for (j,&e) in face.iter().enumerate() {
                let vars = math::shift(IVec2::new((e*2+1) as i32,(e*2+2) as i32),self.angle[i][j]);
                for k in 0..2 {
                    let v = vars[k];
                    let entry = &mut out[v.unsigned_abs() as usize-1];
                    if entry.0 == NONE { (entry.0,entry.1) = (i*2+k,v.signum()); }
                    else { (entry.2,entry.3) = (i*2+k,v.signum()); }
                }
            }
        }
        out
    }

    fn balance(&mut self, n: usize, colors: &[usize], face_colors: bool, rng: &mut Mt) {
        let mut total = vec![0;n];
        for f in 0..self.ids.len() {
            let [a,b,c] = self.face_delta(f);
            let sum = a+b+c;
            if face_colors { total[colors[f]] += sum.x+sum.y; }
            else { total[colors[f*2]] += sum.x; total[colors[f*2+1]] += sum.y; }
        }
        let mut edits = [vec![Vec::<(usize,i32)>::new();n],vec![Vec::new();n]];
        for (i,&(a,x,b,y)) in self.equations().iter().enumerate() {
            if a == NONE || b != NONE && x == -y || !self.allowed[i/2][i%2] { continue; }
            let c = colors[if face_colors { a/2 } else { a }];
            let sign = x+y;
            if sign == 0 || total[c] == 0 { continue; }
            let step = -sign.signum()*total[c].signum();
            let d = self.delta[i/2][i%2];
            if step < 0 && d > -1 || step > 0 && d < 1 {
                edits[(sign.abs()%2) as usize][c].push((i,step));
            }
        }
        for group in &mut edits { for edit in group { rng.shuffle(edit); } }
        for (c,amount) in total.iter_mut().enumerate() {
            for (i,group) in edits.iter().enumerate() {
                let unit = 2-i as i32;
                let m = (amount.abs()/unit) as usize;
                if m == 0 { continue; }
                let dir = -amount.signum();
                for &(v,d) in group[c].iter().take(m) { self.delta[v/2][v%2] += d; *amount += unit*dir; }
            }
        }
    }

    pub fn solve_flow(&mut self) {
        let eq = self.equations();
        let n = self.ids.len()*2;
        for capacity in 2..12 {
            let mut initial = vec![0;n];
            for (i,&(a,x,b,y)) in eq.iter().enumerate() {
                let d = self.delta[i/2][i%2];
                if a != NONE { initial[a] += x*d; }
                if b != NONE { initial[b] += y*d; }
            }
            let mut network = Flow::new(n+2,eq.len());
            for (i,&(a,x,b,y)) in eq.iter().enumerate() {
                if b == NONE || x != -y || !self.allowed[i/2][i%2] { continue; }
                let (u,v) = if x < 0 { (b,a) } else { (a,b) };
                let d = self.delta[i/2][i%2];
                network.add(u+1,v+1,(d+capacity).max(0),(-d+capacity).max(0),Some(i));
            }
            let mut supply = 0;
            for (j,&d) in initial.iter().enumerate() {
                if d > 0 { network.add(0,j+1,d,0,None); supply+=d; }
                else if d < 0 { network.add(j+1,n+1,-d,0,None); }
            }
            if network.run(supply,&mut self.delta) == supply { break; }
        }
    }
}
