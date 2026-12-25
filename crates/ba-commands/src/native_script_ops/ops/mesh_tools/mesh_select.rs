use super::*;
use std::{cmp::Ordering,collections::{BTreeMap, BTreeSet, VecDeque}};
use ba_core::bmesh::attrs::AttrElem;

type W = Vec<String>;

fn update(e: &mut NativeEngine,t: &Targets, f: impl Fn(&NativeEngine,Handle,&Mesh,&mut EditSelection,u8)->Rna<bool>) -> Rna<&'static str> {
    let mode=e.mesh_select_mode()?;
    let mut any=false;
    for o in edit_objects(e,t)? {
        let m=e.bmesh_read(o)?;
        let mut s=e.mesh_edit_selection(o)?;
        if f(e,o,&m,&mut s,mode)? {
            s.validate_history();
            e.mesh_write_edit_selection(o,&s)?;
            any=true;
        }
    }
    if any {DONE}else{CANCEL}
}

fn domain(mode:u8)->usize { if mode&1!=0 {0}else if mode&2!=0{1}else{2} }
pub(super) fn normals(m:&Mesh)->Vec<Vec3> {
    m.faces.iter().map(|f| {
        let orig=m.positions[f.corners[0].vertex];
        f.pairs().map(|(a,b)|(m.positions[a.vertex]-orig).cross(m.positions[b.vertex]-orig)).sum::<Vec3>()
    }).collect()
}

fn flush(s:&mut EditSelection,m:&Mesh,d:usize) {
    for i in 0..3 {if i!=d {s.flags[i].fill(0);}}
    s.reconcile(m,1<<d);
}

pub(super) fn axes(e:&mut NativeEngine,k:&Kw,t:&Targets,_:&mut W)->Rna<&'static str> {
    let orient=choice(k,"orientation","LOCAL",&["GLOBAL","LOCAL","NORMAL","GIMBAL","VIEW","CURSOR","PARENT"])?;
    if !matches!(orient,"GLOBAL"|"LOCAL"|"VIEW") {return Err(ShimError::unsupported(format!("'orientation={orient}' is not supported for select_axis")));}
    let axis=match choice(k,"axis","X",&["X","Y","Z"])? {"X"=>0,"Y"=>1,_=>2};
    let sign=choice(k,"sign","POS",&["POS","NEG","ALIGN"])?;
    let tol=number(k,"threshold",0.0001,0.,f32::MAX.into())?;
    update(e,t,|e,o,m,s,_| {
        let Some(&[0,active])=s.history.last()else{return Ok(false)};
        let xf=if orient=="LOCAL"{glam::DMat4::IDENTITY}else{object_world_dmat4(e,o)?};
        let projected=|p:Vec3|xf.transform_vector3(p.as_dvec3())[axis];
        let at=projected(m.positions[active]);
        for (i,&p) in m.positions.iter().enumerate() {
            let d=projected(p)-at;
            let hit=match sign {"NEG"=>d<=f64::from(tol),"ALIGN"=>d.abs()<=f64::from(tol),_=>d>=-f64::from(tol)};
            if hit && s.hidden[0][i]==0 {s.flags[0][i]=1;}
        }
        s.reconcile(m,1);
        Ok(true)
    })
}

pub(super) fn ungrouped(e:&mut NativeEngine,k:&Kw,t:&Targets,_:&mut W)->Rna<&'static str> {
    let extend=flag(k,"extend",false)?;
    update(e,t,|_,_,m,s,_| {
        if m.attrs.vertex_group_names.is_empty(){return Ok(false)}
        if !extend{s.flags[0].fill(0);}
        for (i,sel) in s.flags[0].iter_mut().enumerate() {
            if s.hidden[0][i]==0 && m.attrs.vertex_weights.get(i).is_none_or(Vec::is_empty) {*sel=1;}
        }
        flush(s,m,0);
        Ok(true)
    })
}

pub(super) fn pole_count(e:&mut NativeEngine,k:&Kw,t:&Targets,_:&mut W)->Rna<&'static str> {
    let n=count(k,"pole_count",4,0,i32::MAX as u32)?;
    let op=choice(k,"type","NOTEQUAL",&["EQUAL","NOTEQUAL","LESS","GREATER"])?;
    let extend=flag(k,"extend",false)?;
    let manifold=flag(k,"exclude_nonmanifold",true)?;
    update(e,t,|_,_,m,s,mode| {
        let mut counts=vec![0;m.positions.len()];
        let usage=manifold.then(||m.edit_edge_uses());
        let mut excluded=vec![false;m.positions.len()];
        for &[a,b] in &m.edges {
            counts[a]+=1; counts[b]+=1;
            if usage.as_ref().is_some_and(|u|u.get(&edge(a,b)).is_none_or(|x|x.len()!=2)) {excluded[a]=true; excluded[b]=true;}
        }
        let test=|v:usize| {
            !excluded[v] && (!manifold || counts[v]!=0) && match op {"EQUAL"=>counts[v]==n,"LESS"=>counts[v]<n,"GREATER"=>counts[v]>n,_=>counts[v]!=n}
        };
        let d=domain(mode);
        if !extend{s.flags[d].fill(0);}
        for (i,v) in s.flags[d].iter_mut().enumerate() {
            let hit=match d {0=>test(i),1=>m.edges[i].into_iter().any(test),_=>m.faces[i].corners.iter().any(|c|test(c.vertex))};
            if hit && s.hidden[d][i]==0 {*v=1;}
        }
        flush(s,m,d);
        Ok(true)
    })
}

pub(super) fn mirror(e:&mut NativeEngine,k:&Kw,t:&Targets,_:&mut W)->Rna<&'static str> {
    let mut axes=[true,false,false];
    if let Some(v)=k.get("axis") {
        axes=[false;3];
        for axis in v.as_array().ok_or_else(||ShimError::value(format!("'axis={v}' expects an enum flag set")))? {
            axes[match axis.as_str(){Some("X")=>0,Some("Y")=>1,Some("Z")=>2,_=>return Err(ShimError::value(format!("invalid mirror 'axis={axis}'")))}]=true;
        }
    }
    if !axes.into_iter().any(|v|v){return DONE}
    let extend=flag(k,"extend",false)?;
    update(e,t,|e,o,m,s,mode| {
        let h=e.ptr(o,"data")?.ok_or_else(||ShimError::missing("mesh"))?;
        if e.get_json(h,"use_mirror_topology").ok().and_then(|v|v.as_bool())==Some(true) {
            return Err(ShimError::unsupported("'use_mirror_topology=true' is not supported by mesh.select_mirror"));
        }
        let d=domain(mode);
        let edge_ids=(d==1).then(||m.edges.iter().enumerate().map(|(i,&[a,b])|(edge(a,b),i)).collect::<BTreeMap<_,_>>());
        let face_ids=(d==2).then(||m.faces.iter().enumerate().map(|(i,f)| {
            let mut verts:Vec<_>=f.corners.iter().map(|c|c.vertex).collect();verts.sort_unstable();(verts,i)
        }).collect::<BTreeMap<_,_>>());
        let mut order:Vec<_>=(0..m.positions.len()).collect();
        order.sort_by(|&a,&b|m.positions[a].x.total_cmp(&m.positions[b].x));
        for (axis,on) in axes.into_iter().enumerate() {
            if !on{continue}
            let other=|id:usize| {
                let mut expected=m.positions[id]; expected[axis]*=-1.;
                let lo=order.partition_point(|&j|m.positions[j].x<expected.x-2e-5);
                order[lo..].iter().copied().take_while(|&j|m.positions[j].x<=expected.x+2e-5)
                    .filter(|&j|s.hidden[0][j]==0 && expected.distance_squared(m.positions[j])<=4e-10)
                    .min_by(|&a,&b|expected.distance_squared(m.positions[a]).total_cmp(&expected.distance_squared(m.positions[b])))
            };
            let ids:Vec<_>=s.domain_ids(d).filter_map(|i| match d {
                0=>other(i),
                1=>{let [a,b]=m.edges[i];edge_ids.as_ref()?.get(&edge(other(a)?,other(b)?)).copied()},
                _=>{let mut corners=m.faces[i].corners.iter().map(|c|other(c.vertex)).collect::<Option<Vec<_>>>()?;
                    corners.sort_unstable(); face_ids.as_ref()?.get(&corners).copied()}
            }).collect();
            if !extend{s.flags[d].fill(0);}
            for i in ids {if s.hidden[d][i]==0 {s.flags[d][i]=1;}}
        }
        flush(s,m,d);
        Ok(true)
    })
}

fn adjacency(m:&Mesh,d:usize)->Vec<Vec<usize>> {
    let mut graph=vec![Vec::new();[m.positions.len(),m.edges.len(),m.faces.len()][d]];
    let mut link=|a:usize,b:usize| {if a!=b {graph[a].push(b);graph[b].push(a);}};
    match d {
        0=>{for &[a,b] in &m.edges{link(a,b);}}
        1=>{
            let mut incident=vec![Vec::new();m.positions.len()];
            for (i,&[a,b]) in m.edges.iter().enumerate(){incident[a].push(i);incident[b].push(i);}
            for incident in incident {for (i,&a) in incident.iter().enumerate(){for &b in &incident[i+1..]{link(a,b);}}}
        }
        _=>{for uses in m.edit_edge_uses().into_values(){for (i,&(a,_)) in uses.iter().enumerate(){for &(b,_) in &uses[i+1..]{link(a,b);}}}}
    }
    graph
}

fn interval(k:&Kw,default_skip:u32)->Rna<(usize,usize,i64)> {
    let skip=count(k,"skip",default_skip,0,i32::MAX as u32)?;
    let nth=count(k,"nth",1,1,i32::MAX as u32)?;
    let v=k.get("offset").map_or(Some(0.),Value::as_f64).filter(|x|x.fract()==0. && (i32::MIN as f64..=i32::MAX as f64).contains(x))
        .ok_or_else(||ShimError::value("'offset' expects an integer"))?;
    Ok((skip,nth,v as i64))
}

pub(super) fn nth(e:&mut NativeEngine,k:&Kw,t:&Targets,_:&mut W)->Rna<&'static str> {
    let (skip,nth,offset)=interval(k,1)?;
    update(e,t,|_,_,m,s,mode| {
        let d=domain(mode);
        let active=s.history.iter().rev().find(|p|p[0]==d).map(|p|p[1]).or_else(||s.domain_ids(d).next());
        let Some(active)=active else{return Ok(false)};
        let graph=adjacency(m,d);
        let mut depth=vec![usize::MAX;graph.len()];
        let mut queue=VecDeque::from([active]);depth[active]=0;
        while let Some(i)=queue.pop_front() {
            for &j in &graph[i] {
                if depth[j]==usize::MAX && s.flags[d][j]!=0 && s.hidden[d][j]==0 {depth[j]=depth[i]+1;queue.push_back(j);}
            }
            if (depth[i] as i64+offset).rem_euclid((skip+nth) as i64)<skip as i64{s.flags[d][i]=0;}
        }
        flush(s,m,d);
        Ok(true)
    })
}

pub(super) fn sharp(e:&mut NativeEngine,k:&Kw,t:&Targets,_:&mut W)->Rna<&'static str> {
    let limit=number(k,"sharpness",std::f64::consts::PI/6.,0.,std::f64::consts::PI+1e-6)?.cos();
    update(e,t,|_,_,m,s,mode| {
        let n=normals(m);let usage=m.edit_edge_uses();
        for (i,&[a,b]) in m.edges.iter().enumerate() {
            let Some(&[(f,_),(g,_)])=usage.get(&edge(a,b)).map(Vec::as_slice)else{continue};
            if s.hidden[1][i]==0 && n[f].normalize_or_zero().dot(n[g].normalize_or_zero())<limit {s.flags[1][i]=1;}
        }
        s.reconcile(m,mode|2);
        Ok(true)
    })
}

pub(super) fn interior_faces(e:&mut NativeEngine,_:&Kw,t:&Targets,_:&mut W)->Rna<&'static str> {
    update(e,t,|_,_,m,s,mode| {
        let incidence=m.edit_edge_uses();
        for (i,face) in m.faces.iter().enumerate() {
            if s.hidden[2][i]==0 && face.pairs().all(|(a,b)|incidence[&edge(a.vertex,b.vertex)].len()>2) {
                s.flags[2][i]=1;
            }
        }
        s.reconcile(m,mode|4);
        Ok(true)
    })
}

pub(super) fn set_sharpness(e:&mut NativeEngine,k:&Kw,t:&Targets,_:&mut W)->Rna<&'static str> {
    let cos=number(k,"angle",std::f64::consts::PI/6.,0.,std::f64::consts::PI+1e-6)?.cos();
    let extend=flag(k,"extend",false)?;
    for o in edit_objects(e,t)? {
        let Some(h)=e.ptr(o,"data")?else{continue;};
        let m=e.bmesh_read(o)?;
        let s=e.mesh_edit_selection(o)?;
        let normals=normals(&m);
        let usage=m.edit_edge_uses();
        let mut flags=e.foreach_get_ints(h,"edges","use_edge_sharp",1)?;
        let mut changed=false;
        for i in s.domain_ids(1) {
            let [a,b]=m.edges[i];
            let Some(&[(f,_),(g,_)])=usage.get(&edge(a,b)).map(Vec::as_slice) else {continue;};
            let sharp=normals[f].normalize_or_zero().dot(normals[g].normalize_or_zero())<cos;
            let v=i32::from(sharp || (extend && flags[i]!=0));
            changed|=flags[i]!=v;
            flags[i]=v;
        }
        if changed {
            let source=e.mesh_read(h)?;
            let normals=ba_core::dom::api_mesh_normals(&source,"CORNER")?;
            e.foreach_set_ints(h,"edges","use_edge_sharp",&flags)?;
            let updated=e.mesh_read(h)?;
            write_normals(e,o,&updated,&normals)?;
        }
    }
    DONE
}

pub(super) fn flat(e:&mut NativeEngine,k:&Kw,t:&Targets,_:&mut W)->Rna<&'static str> {
    let limit=number(k,"sharpness",std::f64::consts::PI/180.,0.,std::f64::consts::PI+1e-6)?.cos();
    update(e,t,|_,_,m,s,mode| {
        let n:Vec<_>=normals(m).into_iter().map(Vec3::normalize_or_zero).collect();
        let graph=adjacency(m,2);
        let mut queue:VecDeque<_>=s.domain_ids(2).collect();
        while let Some(i)=queue.pop_front(){
            for &j in &graph[i]{if s.flags[2][j]==0 && s.hidden[2][j]==0 && n[i].dot(n[j])>=limit{s.flags[2][j]=1;queue.push_back(j);}}
        }
        s.reconcile(m,mode|4);
        Ok(true)
    })
}

pub(super) fn boundary(e:&mut NativeEngine,k:&Kw,t:&Targets,_:&mut W)->Rna<&'static str> {
    let extend=flag(k,"extend",true)?;
    unsupported(k,"delimit_edge_loop",json!([]))?;
    update(e,t,|_,_,m,s,_| {
        let usage=m.edit_edge_uses();
        let mut by_vertex=vec![Vec::new();m.positions.len()];
        let mut boundary=vec![false;m.edges.len()];
        for (i,&[a,b]) in m.edges.iter().enumerate() {
            if s.hidden[1][i]==0 && usage.get(&edge(a,b)).is_some_and(|u|u.len()==1) {
                boundary[i]=true;
                by_vertex[a].push(i);by_vertex[b].push(i);
            }
        }
        let mut queue:VecDeque<_>=s.domain_ids(1).filter(|&i|boundary[i]).collect();
        if queue.is_empty(){return Err(ShimError::value("At least one boundary edge is needed to make a boundary loop selection"));}
        if !extend{s.flags.iter_mut().for_each(|v|v.fill(0));}
        let mut seen=vec![false;m.edges.len()];
        while let Some(i)=queue.pop_front() {
            if std::mem::replace(&mut seen[i],true){continue}
            s.flags[1][i]=1;
            for v in m.edges[i]{s.flags[0][v]=1; if by_vertex[v].len()==2 {queue.extend(by_vertex[v].iter().copied());}}
        }
        Ok(true)
    })
}

pub(super) fn loop_region(e:&mut NativeEngine,k:&Kw,t:&Targets,_:&mut W)->Rna<&'static str> {
    let big=flag(k,"select_bigger",false)?;
    update(e,t,|_,_,m,s,mode| {
        let usage=m.edit_edge_uses();
        let mut barriers=BTreeSet::new();
        let mut seeds=BTreeSet::new();
        let mut degree=vec![0;m.positions.len()];
        for i in s.domain_ids(1) {
            let [a,b]=m.edges[i];let key=edge(a,b);
            let Some(&[(f,_),(g,_)])=usage.get(&key).map(Vec::as_slice)else{
                if usage.get(&key).is_some_and(|u|u.len()==1) {continue;} else {return Err(ShimError::unsupported(format!("'select_bigger={big}' on a non-manifold loop")));}
            };
            degree[a]+=1;degree[b]+=1;seeds.extend([f,g]);barriers.insert(key);
        }
        if barriers.is_empty(){return Ok(true)}
        let mut graph=vec![Vec::new();m.faces.len()];
        for (edge,use_) in usage {
            if barriers.contains(&edge){continue}
            if let [(f,_),(g,_)]=use_.as_slice(){graph[*f].push(*g);graph[*g].push(*f);}
        }
        let mut groups=Vec::new();
        while let Some(i)=seeds.pop_first(){
            let mut seen=BTreeSet::from([i]);let mut queue=VecDeque::from([i]);
            while let Some(j)=queue.pop_front(){for &x in &graph[j]{if s.hidden[2][x]==0 && seen.insert(x){seeds.remove(&x);queue.push_back(x);}}}
            groups.push(seen);
        }
        if groups.len()!=2 {return Err(ShimError::unsupported(format!("'select_bigger={big}' cannot resolve a loop that does not divide two regions")));}
        let order=groups[0].len().cmp(&groups[1].len());
        let chosen=if order==Ordering::Equal{1}else if (order==Ordering::Greater)==big{0}else{1};
        s.flags.iter_mut().for_each(|v|v.fill(0));
        for &i in &groups[chosen]{s.flags[2][i]=1;}
        s.reconcile(m,mode|4);
        Ok(true)
    })
}

fn element_center(m:&Mesh,d:usize,i:usize)->Vec3 {
    match d {
        0=>m.positions[i],
        1=>{let [a,b]=m.edges[i];(m.positions[a]+m.positions[b])*0.5},
        _=>m.faces[i].corners.iter().map(|c|m.positions[c.vertex]).sum::<Vec3>()/m.faces[i].corners.len() as f32,
    }
}

#[derive(Clone,Copy)]
struct Distance(f32,usize);

// Blender's minimum heap leaves equal priorities in place during sift-up
// and sift-down, so some equal-length paths depend on insertion order.
struct PathQueue(Vec<Distance>);
impl PathQueue {
    fn push(&mut self,value:Distance) {
        let mut i=self.0.len();
        self.0.push(value);
        while i>0 {
            let parent=(i-1)/2;
            if value.0>=self.0[parent].0 {break;}
            self.0[i]=self.0[parent];i=parent;
        }
        self.0[i]=value;
    }
    fn pop(&mut self)->Option<Distance> {
        if self.0.is_empty(){return None;}
        let result=self.0.swap_remove(0);
        if !self.0.is_empty(){
            let value=self.0[0];
            let mut i=0;
            while i*2+1<self.0.len(){
                let left=i*2+1;
                let mut next=left;
                if let Some(right)=self.0.get(left+1) && right.0<self.0[left].0 {next=left+1;}
                if value.0<=self.0[next].0 {break;}
                self.0[i]=self.0[next];i=next;
            }
            self.0[i]=value;
        }
        Some(result)
    }
}

pub(super) fn shortest_path(e:&mut NativeEngine,k:&Kw,t:&Targets,_:&mut W)->Rna<&'static str> {
    shortest_path_edit(e,k,t,false)
}

pub(super) fn shortest_path_edit(e:&mut NativeEngine,k:&Kw,t:&Targets,pick:bool)->Rna<&'static str> {
    let goal = if pick {
        let index = k.get("index").map_or(Ok(-1), |v| v.as_i64().ok_or_else(|| ShimError::value(format!("'index={v}' expects an integer"))))?;
        if index < 0 { return CANCEL; }
        Some(index as usize)
    } else {None};
    let active = t.active(e);
    let edge_mode=choice(k,"edge_mode","SELECT",&["SELECT","SEAM","SHARP","CREASE","BEVEL","FREESTYLE"])?;
    unsupported(k,"use_fill",json!(false))?;
    let face_step=flag(k,"use_face_step",false)?;
    let topology=flag(k,"use_topology_distance",false)?;
    let (skip,nth,offset)=interval(k,0)?;
    update(e,t,|_,o,m,s,mode| {
        let d=domain(mode);
        if d!=0 && face_step {return Err(ShimError::unsupported("'use_face_step=true' for edge/face shortest path"));}
        if edge_mode!="SELECT" {return Err(ShimError::unsupported(format!("'edge_mode={edge_mode}' is not supported by shortest path")));}
        let history = || s.history.iter().rev().filter(|[p,_]| *p == d).map(|p|p[1]);
        let (goal,start) = if let Some(i)=goal {
            if Some(o)!=active || s.hidden[d].get(i)!=Some(&0) { return Ok(false); }
            let Some(a)=history().next().or(if d==2 {s.active_face} else {None}) else {
                s.select_element(m,d,i,true).map_err(invalid)?;
                return Ok(true);
            };
            if i==a { return Ok(false); }
            (i,a)
        } else {
            let pair=history().take(2).collect::<Vec<_>>();
            let pair=if pair.len()==2 {pair}else{s.domain_ids(d).take(3).collect()};
            let &[goal,start]=pair.as_slice() else {return Ok(false)};
            (goal,start)
        };
        let mut graph=adjacency(m,d);
        if face_step {
            for face in &m.faces {
                for c in &face.corners { graph[c.vertex].extend(face.corners.iter().filter(|p|p.vertex!=c.vertex).map(|p|p.vertex)); }
            }
        }
        let mut prev=vec![usize::MAX;graph.len()];
        let mut distance=vec![f32::INFINITY;graph.len()];
        let mut queue=PathQueue(vec![Distance(0.,start)]);
        distance[start]=0.;
        while let Some(Distance(cost,i))=queue.pop(){
            if i==goal {break}
            if cost>distance[i]{continue}
            for &next in &graph[i] {
                if s.hidden[d][next]!=0{continue}
                let step=if topology{1.}else{element_center(m,d,i).distance(element_center(m,d,next))};
                let cost=cost+step;
                if cost<distance[next]{prev[next]=i;distance[next]=cost;queue.push(Distance(cost,next));}
            }
        }
        if prev[goal]==usize::MAX{return Ok(false)}
        let mut current=goal;let mut path=vec![goal];
        while current!=start{current=prev[current];path.push(current);}
        let on=i32::from(!path.iter().all(|&i|s.flags[d][i]!=0));
        for (length,i) in path.into_iter().rev().enumerate(){if (length as i64+offset).rem_euclid((skip+nth) as i64)>=skip as i64{s.flags[d][i]=on;}}
        if pick && s.flags[d][goal]!=0 {
            s.history.retain(|&p| p != [d,goal]);
            s.history.push([d,goal]);
            if d==2 { s.active_face=Some(goal); }
        }
        flush(s,m,d);
        Ok(true)
    })
}

pub(super) fn similar(e:&mut NativeEngine,k:&Kw,t:&Targets,_:&mut W)->Rna<&'static str> {
    let compare=choice(k,"compare","EQUAL",&["EQUAL","GREATER","LESS"])?;
    let threshold=number(k,"threshold",0.,0.,f32::MAX.into())?;
    let kind=choice(k,"type","VERT_NORMAL",&["VERT_NORMAL","VERT_FACES","VERT_GROUPS","VERT_EDGES","VERT_CREASE","EDGE_LENGTH","EDGE_DIR","EDGE_FACES","EDGE_FACE_ANGLE","EDGE_CREASE","EDGE_BEVEL","EDGE_SEAM","EDGE_SHARP","EDGE_FREESTYLE","FACE_MATERIAL","FACE_AREA","FACE_SIDES","FACE_PERIMETER","FACE_NORMAL","FACE_COPLANAR","FACE_SMOOTH","FACE_FREESTYLE"])?;
    update(e,t,|_,_,m,s,mode| {
        let d=if kind.starts_with("VERT_"){0}else if kind.starts_with("EDGE_"){1}else{2};
        let source:Vec<_>=s.domain_ids(d).collect();
        if source.is_empty(){return Ok(true)}
        let normals=normals(m);
        let uses=m.edit_edge_uses();
        let point_attr=|i,name|m.attrs.point_attrs.iter().find(|a|a.name==name).and_then(|a|a.values.get(i)).copied();
        let edge_attr=|i:usize,name|{let [a,b]=m.edges[i];m.attrs.edge_attrs.iter().find(|layer|layer.name==name).and_then(|layer|layer.values.get(&edge(a,b))).copied()};
        let attr_num=|a:Option<AttrElem>|match a {Some(AttrElem::Float(x))=>x,Some(AttrElem::Bool(on))=>f32::from(u8::from(on)),_=>0.};
        let scalar=|i:usize|match kind {
            "VERT_FACES"=>m.faces.iter().filter(|f|f.corners.iter().any(|c|c.vertex==i)).count() as f32,
            "VERT_EDGES"=>m.edges.iter().filter(|edge|edge.contains(&i)).count() as f32,
            "VERT_CREASE"=>attr_num(point_attr(i,"crease_vert")),
            "EDGE_LENGTH"=>{let [a,b]=m.edges[i];m.positions[a].distance(m.positions[b])},
            "EDGE_FACES"=>{let [a,b]=m.edges[i];uses.get(&edge(a,b)).map_or(0,Vec::len) as f32},
            "EDGE_FACE_ANGLE"=>{let [a,b]=m.edges[i];match uses.get(&edge(a,b)).map(Vec::as_slice){Some(&[(f,_),(g,_)])=>normals[f].normalize_or_zero().angle_between(normals[g].normalize_or_zero()),_=>0.}},
            "EDGE_CREASE"=>attr_num(edge_attr(i,"crease_edge")),
            "EDGE_BEVEL"=>attr_num(edge_attr(i,"bevel_weight_edge")),
            "EDGE_SEAM"=>attr_num(edge_attr(i,"uv_seam").or_else(||edge_attr(i,".uv_seam"))),
            "EDGE_SHARP"=>attr_num(edge_attr(i,"sharp_edge")),
            "EDGE_FREESTYLE"=>attr_num(edge_attr(i,"freestyle_edge")),
            "FACE_MATERIAL"=>m.faces[i].material as f32,
            "FACE_AREA"=>normals[i].length()*0.5,
            "FACE_SIDES"=>m.faces[i].corners.len() as f32,
            "FACE_PERIMETER"=>m.faces[i].pairs().map(|(a,b)|m.positions[a.vertex].distance(m.positions[b.vertex])).sum(),
            "FACE_SMOOTH"=>f32::from(u8::from(m.faces[i].smooth)),
            "FACE_FREESTYLE"=>attr_num(m.attrs.face_attrs.iter().find(|a|a.name=="freestyle_face").map(|a|a.values[i])),
            _=>0.,
        };
        let matches=|x:f32,y:f32|match compare{"GREATER"=>x-y>threshold,"LESS"=>y-x>threshold,_=>(x-y).abs()<=threshold};
        let angular=|x:Vec3,y:Vec3,unsigned| {
            let dot=x.normalize_or_zero().dot(y.normalize_or_zero());
            let angle=(if unsigned {dot.abs()}else{dot}).clamp(-1.,1.).acos();
            matches(angle,0.)
        };
        let mut vert_normals=Vec::new();
        if kind=="VERT_NORMAL" {
            vert_normals.resize(m.positions.len(),Vec3::ZERO);
            for (i,f) in m.faces.iter().enumerate() {
                for c in &f.corners {vert_normals[c.vertex]+=normals[i].normalize_or_zero();}
            }
        }
        let dir=|i|{let [a,b]=m.edges[i];m.positions[b]-m.positions[a]};
        let groups=|i|m.attrs.vertex_weights.get(i).map_or(&[][..],Vec::as_slice);
        for i in 0..s.flags[d].len() {
            if s.flags[d][i]!=0 || s.hidden[d][i]!=0 {continue}
            if source.iter().any(|&j|match kind {
                "VERT_NORMAL"=>angular(vert_normals[i],vert_normals[j],false),
                "EDGE_DIR"=>angular(dir(i),dir(j),true),
                "FACE_NORMAL"=>angular(normals[i],normals[j],false),
                "FACE_COPLANAR"=>angular(normals[i],normals[j],false) && matches(normals[j].normalize_or_zero().dot(element_center(m,2,i)-element_center(m,2,j)),0.),
                "VERT_GROUPS"=>groups(i).iter().any(|(g,_)|groups(j).iter().any(|(h,_)|g==h)),
                _=>matches(scalar(i),scalar(j)),
            }) {s.flags[d][i]=1;}
        }
        if d==domain(mode) {
            s.reconcile(m,mode);
        } else {
            flush(s,m,d);
        }
        Ok(true)
    })
}

pub(super) fn similar_region(_: &mut NativeEngine,_:&Kw,_:&Targets,_:&mut W)->Rna<&'static str> {
    Err(ShimError::unsupported("select_similar_region requires Blender's face-region topology matching"))
}
