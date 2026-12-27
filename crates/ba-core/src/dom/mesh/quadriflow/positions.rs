use super::{extract::{self,Quads},field::Field,integer::Grid,math,topology::{self,Directed,NONE}};
use glam::{DVec3,IVec2};
use std::collections::{BTreeMap,BTreeSet};

pub(super) type Constraints = Vec<Option<(DVec3,DVec3)>>;

fn desired(field:&Field,a:usize,b:usize,d:IVec2)->DVec3 {
    let (qa,qb,na,nb)=(field.q[a],field.q[b],field.n[a],field.n[b]);
    let (i,j)=math::rank(qa,na,qb,nb);
    let rank=(j-i)&3;
    let qx=0.5*(math::rotate(qb,nb,rank)+qa);
    let qy=0.5*(math::rotate(nb.cross(qb),nb,rank)+na.cross(qa));
    f64::from(d.x)*field.scale*qx+f64::from(d.y)*field.scale*qy
}

fn sharp_constraints(field:&mut Field,grid:&Grid,cluster:&[usize],num:usize)->(Constraints,Vec<bool>) {
    let mut sharp=vec![false;field.p.len()];
    let mut individual=vec![BTreeSet::new();field.p.len()];
    let mut sharp_edges=BTreeSet::new();
    for (e,&is_sharp) in field.sharp.iter().enumerate() {
        if !is_sharp {continue;}
        let t=field.triangles[e/3];
        let (a,b)=(t[e%3],t[(e+1)%3]);
        sharp[a]=true;sharp[b]=true;
        individual[a].insert(b);
        sharp_edges.insert(topology::edge(cluster[a],cluster[b]));
    }
    let mut members=Vec::<Vec<usize>>::new();
    let mut index=vec![NONE;num];
    for (v,&is_sharp) in sharp.iter().enumerate() {
        if !is_sharp {continue;}
        let c=cluster[v];
        if index[c]==NONE {index[c]=members.len();members.push(Vec::new());}
    }
    for pass in 0..3 {
        for (v,&c) in cluster.iter().enumerate() {
            if index[c]==NONE {continue;}
            let count=individual[v].len();
            if match pass {0=>count!=0&&count!=2,1=>count==2,_=>!sharp[v]} {members[index[c]].push(v);}
        }
    }
    let mut links=vec![BTreeSet::new();members.len()];
    for &[a,b] in &grid.ends {
        let (a,b)=(cluster[a],cluster[b]);
        if a!=b&&sharp_edges.contains(&topology::edge(a,b)) {
            links[index[a]].insert(index[b]);links[index[b]].insert(index[a]);
        }
    }
    let mut constraints=vec![None;field.p.len()];
    let mut seen=vec![false;members.len()];
    for i in 0..links.len() {
        if seen[i]||links[i].len()!=2 {continue;}
        let mut line=vec![i];seen[i]=true;
        let mut prev=NONE;
        let mut current=i;
        let mut closed=false;
        while links[current].len()==2 {
            let next=*links[current].iter().rev().find(|&&v|v!=prev).expect("two neighbors");
            if seen[next] {closed=true;break;}
            if links[next].len()==2 {seen[next]=true;}
            line.push(next);prev=current;current=next;
        }
        if !closed&&line.len()>1 {
            let mut rest=Vec::new();prev=line[1];current=i;
            while links[current].len()==2 {
                let next=*links[current].iter().rev().find(|&&v|v!=prev).expect("two neighbors");
                if seen[next] {closed=true;break;}
                if links[next].len()==2 {seen[next]=true;}
                rest.push(next);prev=current;current=next;
            }
            rest.reverse();rest.extend(line);line=rest;
        }
        if line.len()<3||line.iter().any(|&v|members[v].is_empty()){continue;}
        if closed{line.push(line[0]);}
        let mut points:Vec<_>=line.iter().map(|&m|field.o[members[m][0]]).collect();
        let mut result=points.clone();
        let n=line.len();
        for (i,&m) in line.iter().enumerate() {
            let dir=if closed {points[(i+1)%n]-points[(i+n-1)%n]}
                else if i>0&&i+1<n {points[i+1]-points[i-1]}
                else if links[m].len()==1 {if i==0{points[1]-points[0]}else{points[i]-points[i-1]}}
                else {DVec3::ZERO};
            for &v in &members[m] {constraints[v]=Some((points[i],math::normalized(dir)));}
        }
        let length: f64=points.windows(2).map(|ab|(ab[1]-ab[0]).length()).sum();
        let step=length/(n-1) as f64;
        let mut left=step;
        let mut curr=0;
        let mut remaining=(points[1]-points[0]).length();
        for o in &mut result[1..n-1] {
            while left>=remaining&&curr+2<n {
                left-=remaining;curr+=1;remaining=(points[curr+1]-points[curr]).length();
            }
            if remaining<=0.0{break;}
            *o=(points[curr+1]*left+points[curr]*(remaining-left))/remaining;
            points[curr]=*o;remaining-=left;left=step;
        }
        for (&m,&o) in line.iter().zip(&result) {for &v in &members[m] {field.o[v]=o;}}
    }
    (constraints,sharp)
}

struct System { rows:Vec<BTreeMap<usize,f64>>,rhs:Vec<f64> }
impl System {
    fn new(n:usize)->Self {Self{rows:vec![BTreeMap::new();n*2],rhs:vec![0.0;n*2]}}
    fn add(&mut self,a:usize,b:usize,weights:[DVec3;4],goal:DVec3) {
        let ids=[b*2,b*2+1,a*2,a*2+1];
        for i in 0..4 {
            for j in 0..4 {*self.rows[ids[i]].entry(ids[j]).or_default()+=weights[i].dot(weights[j]);}
            self.rhs[ids[i]]+=weights[i].dot(goal);
        }
    }
    fn solve(mut self,fixed:&[bool],x:&[f64],keep_empty:bool,pattern:Option<&mut Option<CholeskyPattern>>)->Vec<f64> {
        let n=x.len();
        let mut inverse=vec![1.0;n];
        let mut offsets=Vec::with_capacity(n+1);
        let mut entries=Vec::new();
        offsets.push(0);
        for (i,row) in self.rows.into_iter().enumerate() {
            if fixed[i]||row.is_empty()||row.get(&i).is_none_or(|&a|a<=0.0) {
                self.rhs[i]=if fixed[i]||keep_empty{x[i]}else{0.0};
                entries.push((i,1.0));
            } else {
                inverse[i]=1.0/row[&i];
                for (j,a) in row {
                    if fixed[j] {self.rhs[i]-=a*x[j];}
                    else {entries.push((j,a));}
                }
            }
            offsets.push(entries.len());
        }
        let solution = if let Some(cache) = pattern {
            if !cache.as_ref().is_some_and(|p| p.matches(&offsets, &entries)) {
                *cache = Some(CholeskyPattern::new(&offsets, &entries, true));
            }
            cache.as_ref().and_then(|p| p.solve(&entries, &self.rhs, 0.0))
        } else {
            CholeskyPattern::new(&offsets, &entries, false).solve(&entries, &self.rhs, 1e-12)
        };
        if let Some(solution) = solution { return solution; }
        // A singular fixed-grid solve leaves the cluster representatives
        // unshifted. CG would choose a different tangent-space translation.
        if !keep_empty { return vec![0.0; n]; }
        let mut residual=self.rhs;
        let mut y=vec![0.0;n];
        let mut direction:Vec<_>=residual.iter().zip(&inverse).map(|(&r,&m)|r*m).collect();
        let mut product=vec![0.0;n];
        let mut weight: f64=residual.iter().zip(&direction).map(|(a,b)|a*b).sum();
        let threshold=residual.iter().map(|x|x*x).sum::<f64>() * 1e-24;
        for _ in 0..n {
            for (i,p) in product.iter_mut().enumerate() {
                *p=entries[offsets[i]..offsets[i+1]].iter().map(|&(j,a)|a*direction[j]).sum();
            }
            let curvature:f64=product.iter().zip(&direction).map(|(a,b)|a*b).sum();
            if !(curvature>0.0)||weight==0.0 {break;}
            let alpha=weight/curvature;
            let mut error=0.0;
            let mut next_weight=0.0;
            for i in 0..n {
                y[i]+=alpha*direction[i];residual[i]-=alpha*product[i];
                let e=residual[i]*residual[i];error+=e;next_weight+=e*inverse[i];
            }
            if error<=threshold {break;}
            let ratio=next_weight/weight;
            for i in 0..n {direction[i]=residual[i]*inverse[i]+ratio*direction[i];}
            weight=next_weight;
        }
        for (i,v) in y.iter_mut().enumerate() { if fixed[i]||!v.is_finite(){*v=x[i];} }
        y
    }
}

struct CholeskyPattern {
    shape: Option<(Vec<usize>, Vec<usize>)>,
    order: Vec<usize>,
    ends: Vec<usize>,
    neighbors: Vec<usize>,
    back_order: Vec<usize>,
    diagonal: Vec<usize>,
    initial: Vec<Vec<(usize,usize)>>,
    incoming: Vec<Vec<(usize,usize)>>,
}

impl CholeskyPattern {
    fn new(offsets: &[usize], entries: &[(usize, f64)], cache: bool) -> Self {
        let (order, ends, adjacency) = elimination_order(offsets, entries);
        let n=order.len();
        let mut rank=vec![0;n];
        for (k,&v) in order.iter().enumerate() {rank[v]=k;}
        let mut initial=vec![Vec::new();n];
        let mut diagonal=vec![NONE;n];
        for v in 0..n {
            for at in offsets[v]..offsets[v+1] {
                let j=entries[at].0;
                if j==v {diagonal[v]=at;}
                else if j<v {
                    let (i,j)=if rank[j]>rank[v] {(v,j)} else {(j,v)};
                    initial[i].push((j,at));
                }
            }
        }
        let mut incoming=vec![Vec::new();n];
        let mut neighbors=Vec::with_capacity(adjacency.len());
        let mut back_order=vec![0;adjacency.len()];
        let mut row=Vec::new();
        for k in 0..n {
            let (start,end)=(ends[k],ends[k+1]);
            row.clear();
            row.extend(start..end);
            row.sort_unstable_by_key(|&at|rank[adjacency[at]]);
            for (at,&old_at) in (start..end).zip(&row) {
                let j=adjacency[old_at];
                neighbors.push(j);
                incoming[j].push((at,end));
                back_order[old_at]=at;
            }
        }
        Self {
            shape: cache.then(|| (offsets.to_vec(), entries.iter().map(|e| e.0).collect())),
            order,ends,neighbors,back_order,diagonal,initial,incoming,
        }
    }

    fn matches(&self,offsets:&[usize],entries:&[(usize,f64)])->bool {
        self.shape.as_ref().is_some_and(|(r, c)| r == offsets && c.iter().copied().eq(entries.iter().map(|e| e.0)))
    }

    fn solve(&self,entries:&[(usize,f64)],rhs:&[f64],pivot_tolerance:f64)->Option<Vec<f64>> {
        let mut solution=rhs.to_vec();
        let mut diagonal=vec![0.0;rhs.len()];
        let mut row=vec![0.0;rhs.len()];
        let mut coefficients=vec![0.0;self.neighbors.len()];
        for (k,&v) in self.order.iter().enumerate() {
            let initial=entries.get(self.diagonal[v]).map_or(0.0,|e|e.1);
            let mut d=initial;
            for &(j,at) in &self.initial[v] {row[j]=entries[at].1;}
            // Each earlier pivot contributes only to the remaining suffix.
            // Apply the contributions in the original elimination order.
            for &(at,end) in &self.incoming[v] {
                let a=coefficients[at];
                d-=a*a;
                let suffix=at+1..end;
                for (&j,&b) in self.neighbors[suffix.clone()].iter().zip(&coefficients[suffix]) {
                    row[j]-=a*b;
                }
            }
            if !(d>initial*pivot_tolerance)||!d.is_finite(){return None;}
            let root=d.sqrt();
            diagonal[v]=root;
            let value=solution[v]/root;
            solution[v]=value;
            for at in self.ends[k]..self.ends[k+1] {
                let j=self.neighbors[at];
                let a=std::mem::take(&mut row[j])/root;
                solution[j]-=a*value;
                coefficients[at]=a;
            }
        }
        for (k,&v) in self.order.iter().enumerate().rev() {
            let mut value=solution[v];
            for &at in &self.back_order[self.ends[k]..self.ends[k+1]] {
                value-=coefficients[at]*solution[self.neighbors[at]];
            }
            solution[v]=value/diagonal[v];
        }
        solution.iter().all(|x|x.is_finite()).then_some(solution)
    }
}

fn elimination_order(offsets: &[usize], entries: &[(usize, f64)]) -> (Vec<usize>, Vec<usize>, Vec<usize>) {
    let n = offsets.len() - 1;
    let mut rows = vec![Vec::<usize>::new(); n];
    for i in 0..n {
        // Upper entries are appended after the lower entries in each row.
        for &(j, _) in &entries[offsets[i]..offsets[i + 1]] {
            if j < i {
                rows[i].push(j);
                rows[j].push(i);
            }
        }
    }
    let mut order = Vec::with_capacity(n);
    let mut frontier: BTreeSet<_> = (0..n).map(|i| (rows[i].len(), i)).collect();
    let mut adjacency = Vec::with_capacity(entries.len() / 2);
    let mut ends = Vec::with_capacity(n + 1);
    let mut scratch = Vec::new();
    ends.push(0);
    while let Some((_, pivot)) = frontier.pop_first() {
        let group = std::mem::take(&mut rows[pivot]);
        // Elimination connects the remaining neighbors without changing the
        // input coefficients. Reuse this shape even when a weight becomes zero.
        for &i in &group {
            let row = &mut rows[i];
            let slot = row.binary_search(&pivot).unwrap();
            let head = &row[..slot];
            let tail = &row[slot + 1..];
            let mut old = head.iter().chain(tail).copied().peekable();
            scratch.clear();
            for &j in &group {
                if j == i { continue; }
                while old.peek().is_some_and(|&k| k < j) {
                    scratch.push(old.next().unwrap());
                }
                old.next_if_eq(&j);
                scratch.push(j);
            }
            scratch.extend(old);
            if scratch.len() != row.len() {
                frontier.remove(&(row.len(), i));
                frontier.insert((scratch.len(), i));
            }
            std::mem::swap(row, &mut scratch);
        }
        order.push(pivot);
        adjacency.extend(group);
        ends.push(adjacency.len());
    }
    (order, ends, adjacency)
}

#[cfg(test)]
mod tests {
    use super::CholeskyPattern;

    #[test]
    fn symbolic_fill_survives_zero_weight_between_iterations() {
        let offsets = [0, 3, 6, 9, 12];
        let mut matrix = [
            (0, 4.0), (1, 1.0), (3, 2.0),
            (0, 1.0), (1, 4.0), (2, 1.0),
            (1, 1.0), (2, 4.0), (3, 1.0),
            (0, 2.0), (2, 1.0), (3, 5.0),
        ];
        let pattern = CholeskyPattern::new(&offsets, &matrix, true);
        for rhs in [[-6.0, -4.0, 6.0, -15.0], [-4.0, -5.0, 6.0, -15.0]] {
            let x = pattern.solve(&matrix, &rhs, 0.0).unwrap();
            for (actual, expected) in x.into_iter().zip([1.0, -2.0, 3.0, -4.0]) {
                assert!((actual - expected).abs() < 1e-12);
            }
            matrix[1].1 = 0.0;
            matrix[3].1 = 0.0;
        }
    }
}

pub(super) fn fixed(field:&mut Field,grid:&Grid)->Constraints {
    let (n,cluster)=extract::clusters(field,grid);
    let (constraints,sharp)=sharp_constraints(field,grid,&cluster,n);
    let mut centers=vec![DVec3::ZERO;n];let mut counts=vec![0;n];
    for (i,&c) in cluster.iter().enumerate(){centers[c]+=field.o[i];counts[c]+=1;}
    for (i,c) in centers.iter_mut().enumerate(){*c/=counts[i] as f64;}
    let mut repr=vec![0;n];let mut dist=vec![1e30;n];
    for (i,&c) in cluster.iter().enumerate(){let d=(centers[c]-field.p[i]).length_squared();if d<dist[c]{dist[c]=d;repr[c]=i;}}
    for (v,&c) in cluster.iter().enumerate(){if sharp[v]{centers[c]=field.o[v];repr[c]=v;field.p[v]=field.o[v];}}
    let mut ideal=vec![BTreeMap::<usize,(u32,DVec3)>::new();n];
    for (&[u,v],&delta) in grid.ends.iter().zip(&grid.delta) {
        let (a,b)=(cluster[u],cluster[v]);
        let d=desired(field,u,v,delta)+field.p[repr[a]]-field.p[repr[b]];
        let entry=ideal[a].entry(b).or_default();entry.0+=1;entry.1+=d;
    }
    let basis:Vec<_>=repr.iter().map(|&v| {
        let q=constraints[v].filter(|&(_,d)|d!=DVec3::ZERO).map_or(field.q[v],|(_,d)|d);
        [q,field.n[v].cross(q)]
    }).collect();
    let mut system=System::new(n);
    for (a,row) in ideal.iter().enumerate(){for (&b,&(count,value)) in row {
        system.add(a,b,[basis[b][0],basis[b][1],-basis[a][0],-basis[a][1]],value/f64::from(count));
    }}
    let mut fixed=vec![false;n*2];let mut old=vec![0.0;n*2];
    for (i,&v) in repr.iter().enumerate(){
        if let Some((_,d))=constraints[v] {fixed[i*2+1]=true;fixed[i*2]=d==DVec3::ZERO;}
        let d=centers[i]-field.p[v];old[i*2]=d.dot(basis[i][0]);old[i*2+1]=d.dot(basis[i][1]);
    }
    let x=system.solve(&fixed,&old,false,None);
    for (v,&i) in cluster.iter().enumerate(){field.o[v]=field.p[repr[i]]+basis[i][0]*x[i*2]+basis[i][1]*x[i*2+1];}
    constraints
}

pub(super) fn dynamic(field:&Field,grid:&Grid,out:&mut Quads,sharp:&Constraints) {
    let n=out.positions.len();
    let mut inverse=vec![Vec::new();field.p.len()];
    let mut constraints=vec![None;n];
    for (i,vs) in out.sets.iter().enumerate(){
        for &v in vs{
            inverse[v].push(i);
            if let Some((_,dir))=sharp[v] {
                if constraints[i].is_none_or(|(_,d)|d!=DVec3::ZERO) {out.positions[i]=field.o[v];constraints[i]=Some((field.o[v],dir));}
            }
        }
    }
    let mut edges=BTreeMap::new();
    for (i,f) in out.faces.iter().enumerate(){for j in 0..4{edges.insert((f[j],f[(j+1)%4]),i*4+j);}}
    let mut delta=vec![DVec3::ZERO;out.faces.len()*4];let mut count=vec![0_u32;delta.len()];
    let mut adj=vec![Vec::new();field.p.len()];
    for (f,t) in field.triangles.iter().enumerate(){
        for j in 0..3{
            let (a,b)=(t[j],t[(j+1)%3]);adj[a].push(b);
            let e=grid.ids[f][j];let d=grid.delta[e];
            if grid.ends[e][0]!=a||d.x.abs()+d.y.abs()!=1||inverse[a].len()>1||inverse[b].len()>1{continue;}
            if let (Some(&u),Some(&v))=(inverse[a].first(),inverse[b].first()) {
                if let Some(&e)=edges.get(&(u,v)) {
                    let offset=desired(field,a,b,d);delta[e]+=offset;count[e]+=1;
                    if let Some(&f)=edges.get(&(v,u)){delta[f]-=offset;count[f]+=1;}
                }
            }
        }
    }
    for (f,t) in field.triangles.iter().enumerate(){
        let [a,b,_]=grid.face_delta(f);
        if math::det(a,b)>=0{continue;}
        for j in 0..3 {for &u in &inverse[t[j]]{for &v in &inverse[t[(j+1)%3]]{
            if let Some(&e)=edges.get(&(u,v)){count[e]=0;delta[e]=DVec3::ZERO;}
        }}}
    }
    for (d,c) in delta.iter_mut().zip(&mut count){if *c!=0{*d/=f64::from(*c);*c=1;}}
    let mut uncertain=vec![false;n];
    for (&(a,b),&e) in &edges{if count[e]==0{uncertain[a]=true;uncertain[b]=true;}}
    let top=Directed::new(&out.faces,n);
    let ring:Vec<_>=top.first.iter().map(|&e|extract::fan::<4>(e,&top.opp)).collect();
    let mut nearest=vec![NONE;n];
    let mut basis=vec![[DVec3::ZERO;2];n];let mut origins=vec![DVec3::ZERO;n];
    let mut fixed=vec![false;n*2];let mut x=vec![0.0;n*2];
    let cos=(10.0_f64/180.0*3.141592654).cos();
    let mut pattern=None;
    for _ in 0..10 {
        for (i,p) in out.positions.iter_mut().enumerate(){
            let mut v=nearest[i];
            if v==NONE {
                let mut best=1e30;
                for &a in &out.sets[i]{let d=(field.p[a]-*p).length_squared();if d<best{best=d;v=a;}}
                if v==NONE{continue;}
                *p-=(*p-field.p[v]).dot(field.n[v])*field.n[v];
            }else{
                let n=field.n[v];let mut best=(*p-field.p[v]).length_squared();
                loop{
                    let mut next=NONE;
                    for &a in &adj[v]{if field.n[a].dot(n)<cos{continue;}let d=(*p-field.p[a]).length_squared();if d<best{best=d;next=a;}}
                    if next==NONE{break;}
                    let axis=field.n[v].cross(field.n[next]);
                    let theta=axis.length().atan2(field.n[v].dot(field.n[next]));
                    let (s,c)=theta.sin_cos();
                    for &e in &ring[i] {let d=delta[e];delta[e]=d*c+axis.cross(d)*s+axis*axis.dot(d)*(1.0-c);}
                    v=next;
                }
            }
            nearest[i]=v;
        }
        infer_offsets(&edges,&ring,&top,field,&nearest,&mut delta,&mut count);
        for (i,&v) in nearest.iter().enumerate(){
            if v==NONE {continue;}
            let mut q=field.q[v];let mut p=field.p[v];
            if let Some((co,d))=constraints[i] {
                fixed[i*2+1]=true;
                if d.length()<0.5{fixed[i*2]=true;}else{q=d;p=co;}
            }
            basis[i]=[q,field.n[v].cross(q)];origins[i]=p;
            let d=out.positions[i]-p;x[i*2]=d.dot(basis[i][0]);x[i*2+1]=d.dot(basis[i][1]);
        }
        let mut system=System::new(n);
        for (i,ring) in ring.iter().enumerate(){
            for &e in ring {
                let j=out.faces[e/4][(e+1)%4];
                let d=delta[edges.get(&(i,j)).copied().unwrap_or(e)];
                system.add(i,j,[basis[j][0],basis[j][1],-basis[i][0],-basis[i][1]],d-(origins[j]-origins[i]));
            }
        }
        let values=system.solve(&fixed,&x,true,Some(&mut pattern));
        for (i,p) in out.positions.iter_mut().enumerate(){*p=origins[i]+basis[i][0]*values[i*2]+basis[i][1]*values[i*2+1];}
    }
    for _ in 0..5 {
        for i in 0..n {
            let around=&ring[i];
            if constraints[i].is_some()||around.is_empty()||(around.len()==4&&!uncertain[i]){continue;}
            let mut normal=DVec3::ZERO;let mut avg=DVec3::ZERO;
            let p=out.positions[i];
            for &e in around{
                let f=out.faces[e/4];let a=out.positions[f[(e+1)%4]];let b=out.positions[f[(e+3)%4]];
                normal+=(a-p).cross(b-p);avg+=a;
            }
            let normal=math::normalized(normal);let d=avg/around.len() as f64-p;
            out.positions[i]+=d-d.dot(normal)*normal;
        }
    }
}

fn infer_offsets(edges:&BTreeMap<(usize,usize),usize>,ring:&[Vec<usize>],top:&Directed,field:&Field,nearest:&[usize],delta:&mut [DVec3],count:&mut [u32]) {
    let mut unobserved:BTreeSet<_>=edges.iter().filter(|&(_, &e)|count[e]==0).map(|(&(a,_),_)|a).collect();
    loop{
        let mut progress=Vec::new();
        for &i in &unobserved{
            let r=&ring[i];let n=r.len();
            if nearest[i]==NONE {continue;}
            let mut known:Vec<_>=r.iter().map(|&e|count[e]!=0).collect();
            if known.iter().filter(|&&x|x).count()<=1{continue;}
            progress.push(i);
            let normal=field.n[nearest[i]];
            for j in 0..n {
                if known[j]{continue;}
                let mut a=(j+n-1)%n;let mut b=(j+1)%n;
                while !known[a]{a=(a+n-1)%n;}while !known[b]{b=(b+1)%n;}
                let (u,v)=(delta[r[a]],delta[r[b]]);let (l,m)=(u.length(),v.length());
                let (u,v)=(math::normalized(u),math::normalized(v));let cross=u.cross(v);
                let mut angle=cross.length().atan2(u.dot(v));
                if math::normalized(cross).dot(normal)<0.0{angle=2.0*3.141592654-angle;}
                let tangent=math::normalized(normal.cross(u));
                let span=(b+n-a)%n;
                for k in 1..span {
                    let t=k as f64/span as f64;let (s,c)=(angle*t).sin_cos();let j=(a+k)%n;
                    let e=r[j];known[j]=true;count[e]=2;delta[e]=(u*c+tangent*s)*(l+(m-l)*t);
                    let o=top.opp[e];if o!=NONE{count[o]=2;delta[o]=-delta[e];}
                }
            }
        }
        if progress.is_empty(){break;}
        for i in progress{unobserved.remove(&i);}
    }
}
