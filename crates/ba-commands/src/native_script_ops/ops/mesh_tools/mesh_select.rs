use super::*;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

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
    let axis=match choice(k,"axis","X",&["X","Y","Z"])? {"X"=>0,"Y"=>1,_=>2};
    let sign=choice(k,"sign","POS",&["POS","NEG","ALIGN"])?;
    let tol=f64::from(number(k,"threshold",0.0001,0.,f32::MAX.into())?);
    let Some(object)=t.active(e) else {return CANCEL};
    let Some(&[0,active])=e.mesh_edit_selection(object)?.history.last() else {return CANCEL};
    let normal=super::super::transform::active_element_frame(e,t,object,orient)?.col(axis);
    let project=|xf:glam::DMat4,p:Vec3|normal.dot(xf.transform_point3(p.as_dvec3()));
    let at=project(object_world_dmat4(e,object)?,e.bmesh_read(object)?.positions[active]);
    let value=match sign {"NEG"=>at+tol,"POS"=>at-tol,_=>at};
    update(e,t,|e,o,m,s,_| {
        let xf=object_world_dmat4(e,o)?;
        let mut changed=false;
        for (i,&p) in m.positions.iter().enumerate() {
            if s.hidden[0][i]!=0 || s.flags[0][i]!=0 {continue;}
            let v=project(xf,p);
            if match sign {"NEG"=>v<value,"POS"=>v>value,_=>(v-value).abs()<tol} {
                s.flags[0][i]=1;
                changed=true;
            }
        }
        if changed {s.reconcile(m,1);}
        Ok(changed)
    })?;
    DONE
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
    let mode=e.mesh_select_mode()?;
    let d=domain(mode);
    fn face_key(mut ids:Vec<usize>)->Vec<usize> {
        if let Some((i,_))=ids.iter().enumerate().min_by_key(|(_,i)|*i) {
            ids.rotate_left(i);
            if ids[1]>ids[ids.len()-1] {ids[1..].reverse();}
        }
        ids
    }
    for o in edit_objects(e,t)? {
        let mut s=e.mesh_edit_selection(o)?;
        if s.domain_ids(0).next().is_none() {continue;}
        let m=e.bmesh_read(o)?;
        let h=e.ptr(o,"data")?.ok_or_else(||ShimError::missing("mesh"))?;
        let topology=e.value(h)?.int("editflag")&(1<<4)!=0;
        // Blender leaves its vertex mirror cache behind as a point attribute.
        let mut cache:Vec<i32>=m.attrs.point_attrs.iter().find(|a|a.name=="__mirror_index")
            .map_or_else(Vec::new,|layer|layer.values.iter().map(|&v|match v {ba_core::bmesh::attrs::AttrElem::Int(x)=>x,_=>0}).collect());
        let edge_ids=(d==1).then(||m.edges.iter().enumerate().map(|(i,&[a,b])|(edge(a,b),i)).collect::<BTreeMap<_,_>>());
        let face_ids=(d==2).then(||m.faces.iter().enumerate().map(|(i,f)|
            (face_key(f.corners.iter().map(|c|c.vertex).collect()),i)).collect::<BTreeMap<_,_>>());
        for (axis,on) in axes.into_iter().enumerate() {
            if !on {continue;}
            cache=m.edit_mirror_map(&s,axis,topology,2e-5,cache);
            let cache=&cache;
            let other=|i|usize::try_from(cache[i]).ok();
            let ids:Vec<_>=s.domain_ids(d).filter_map(|i| match d {
                0=>other(i),
                1=>{let [a,b]=m.edges[i];edge_ids.as_ref()?.get(&edge(other(a)?,other(b)?)).copied()},
                _=> {
                    let corners=m.faces[i].corners.iter().map(|c|other(c.vertex)).collect::<Option<Vec<_>>>()?;
                    face_ids.as_ref()?.get(&face_key(corners)).copied()
                }
            }).collect();
            if !extend {
                s.flags.iter_mut().for_each(|r|r.fill(0));
                s.history.clear();
            }
            for i in ids {if s.hidden[d][i]==0 {s.flags[d][i]=1;}}
            s.reconcile(&m,mode);
        }
        e.transaction(|e| {
            e.mesh_attribute_set(h,"__mirror_index",ba_core::dom::MeshAttributeDomain::Point,
                ba_core::dom::MeshAttributeType::Int,ba_core::dom::MeshAttributeValues::Ints(&cache))?;
            e.mesh_write_edit_selection(o,&s)
        })?;
    }
    DONE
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
            if s.hidden[1][i]==0 && n[f].normalize_or_zero().dot(n[g].normalize_or_zero())<limit {
                s.flags[1][i]=1;
                s.flags[0][a]=1;
                s.flags[0][b]=1;
            }
        }
        // Faces alone cannot hold an edge: every face touching a selected edge is taken.
        if mode&3==0 {
            let selected:std::collections::HashSet<_>=m.edges.iter().zip(&s.flags[1])
                .filter(|&(_,&on)|on!=0).map(|(&[a,b],_)|edge(a,b)).collect();
            for (i,face) in m.faces.iter().enumerate() {
                if s.hidden[2][i]==0 && face.pairs().any(|(a,b)|selected.contains(&edge(a.vertex,b.vertex))) {
                    s.flags[2][i]=1;
                }
            }
        }
        s.reconcile(m,mode);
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
    use super::super::mesh_edit::{EDGE_LOOP,loop_delimit};
    let delimit=loop_delimit(k,"delimit_edge_loop",&[],EDGE_LOOP)?;
    let mode=e.mesh_select_mode()?;
    let mut work=Vec::new();
    let mut has_boundary=false;
    for o in edit_objects(e,t)? {
        let m=e.bmesh_read(o)?;
        let mut s=e.mesh_edit_selection(o)?;
        let usage=m.edit_edge_uses();
        let seeds:Vec<_>=s.domain_ids(1).filter(|&i| {
            let [a,b]=m.edges[i];
            usage.get(&edge(a,b)).is_some_and(|u|u.len()==1)
        }).collect();
        has_boundary|=!seeds.is_empty();
        let members=s.loop_members(&m,&seeds,false,false,&delimit);
        if !extend {s.flags.iter_mut().for_each(|v|v.fill(0));}
        let changed=members.iter().any(|&i|s.flags[1][i]==0);
        if changed {
            for i in members {
                s.flags[1][i]=1;
                for v in m.edges[i] {s.flags[0][v]=1;}
            }
            s.reconcile(&m,mode|2);
        }
        if changed || !extend {s.validate_history();work.push((o,s));}
    }
    if !has_boundary {return Err(ShimError::value("At least one boundary edge is needed to make a boundary loop selection"));}
    e.transaction(|e| {
        for (o,s) in work {e.mesh_write_edit_selection(o,&s)?;}
        DONE
    })
}

pub(super) fn loop_region(e:&mut NativeEngine,k:&Kw,t:&Targets,_:&mut W)->Rna<&'static str> {
    let big=flag(k,"select_bigger",false)?;
    update(e,t,|_,_,m,s,mode| {
        if s.domain_ids(1).next().is_none() {return Ok(false);}
        let usage=m.edit_edge_uses();
        // Radial order: the last face first, then the others as built.
        let faces_of=|[a,b]:[usize;2]| {
            let mut faces:Vec<usize>=usage.get(&edge(a,b)).map_or_else(Vec::new,|u|u.iter().map(|&(f,_)|f).collect());
            if !faces.is_empty() {faces.rotate_right(1);}
            faces
        };
        let mut selected:Vec<usize>=s.domain_ids(1).collect();
        selected.sort_by_key(|&i|usage.get(&edge(m.edges[i][0],m.edges[i][1])).map_or(0,Vec::len));
        let edge_row:BTreeMap<_,_>=m.edges.iter().enumerate().map(|(i,&[a,b])|(edge(a,b),i)).collect();
        let face_edges=|f:usize|m.faces[f].pairs().map(|(a,b)|edge_row[&edge(a.vertex,b.vertex)]).collect::<Vec<_>>();
        let regions=|bigger:bool,tagged:&mut Vec<bool>| {
            let mut open=vec![false;m.edges.len()];
            for &i in &selected {open[i]=true;}
            let mut visited=BTreeSet::new();
            let mut count=0;
            for &e in &selected {
                if !open[e] {continue;}
                let mut best:Option<Vec<usize>>=None;
                for seed in faces_of(m.edges[e]) {
                    if !visited.insert(seed) {continue;}
                    let mut stack=vec![seed];
                    let mut region=Vec::new();
                    while let Some(f)=stack.pop() {
                        region.push(f);
                        for i in face_edges(f) {
                            if s.flags[1][i]!=0 {continue;}
                            for other in faces_of(m.edges[i]) {
                                if !tagged[other] && visited.insert(other) {stack.push(other);}
                            }
                        }
                    }
                    let size=best.as_ref().map_or(0,Vec::len);
                    if best.is_none() || if bigger {region.len()>=size} else {region.len()<size} {best=Some(region);}
                }
                if let Some(region)=best {
                    for &f in &region {
                        tagged[f]=true;
                        for i in face_edges(f) {open[i]=false;}
                    }
                    count+=region.len();
                }
            }
            count
        };
        let mut tagged=vec![false;m.faces.len()];
        let first=regions(big,&mut tagged);
        let second=regions(!big,&mut tagged);
        tagged.fill(false);
        regions(if (first<=second)!=big {big} else {!big},&mut tagged);
        s.flags.iter_mut().for_each(|v|v.fill(0));
        for (f,&on) in tagged.iter().enumerate() {
            if !on || s.hidden[2][f]!=0 {continue;}
            s.flags[2][f]=1;
            for (a,b) in m.faces[f].pairs() {
                s.flags[0][a.vertex]=1;
                s.flags[1][edge_row[&edge(a.vertex,b.vertex)]]=1;
            }
        }
        s.reconcile(m,mode);
        Ok(true)
    })
    .map(|_|"FINISHED")
}

