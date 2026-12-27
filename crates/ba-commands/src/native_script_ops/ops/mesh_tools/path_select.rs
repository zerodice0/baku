use super::*;
use super::super::{mesh_topology::view,viewport::Viewport};
use std::collections::{BTreeMap,VecDeque};
use glam::Vec2;

const NONE:usize=usize::MAX;
const EDGE_MODES:[&str;6]=["SELECT","SEAM","SHARP","CREASE","BEVEL","FREESTYLE"];

#[derive(Clone,Copy)]
struct Distance(f32,usize);

struct Queue(Vec<Distance>);
impl Queue {
    fn push(&mut self,value:Distance) {
        let mut i=self.0.len();
        self.0.push(value);
        while i>0 {
            let p=(i-1)/2;
            if value.0>=self.0[p].0 {break;}
            self.0[i]=self.0[p];i=p;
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

fn edge(a:usize,b:usize)->[usize;2] {[a.min(b),a.max(b)]}
fn other(e:[usize;2],v:usize)->usize {e[usize::from(e[0]==v)]}

struct Paths<'a> {
    mesh:&'a Mesh,
    disk:Vec<Vec<usize>>,
    faces:Vec<Vec<(usize,usize)>>,
    radial:BTreeMap<[usize;2],Vec<(usize,usize)>>,
    centers:Vec<Vec3>,
    ids:BTreeMap<[usize;2],usize>,
}

fn edge_center(a:Vec3,b:Vec3,p:Vec3,q:Vec3)->Vec3 {
    let u=b-a;let v=q-p;let w=a-p;
    let (aa,bb,cc)=(u.length_squared(),u.dot(v),v.length_squared());
    let denom=aa*cc-bb*bb;
    if denom<=f32::EPSILON {return (a+b)*0.5;}
    a+u*((bb*v.dot(w)-cc*u.dot(w))/denom).clamp(0.,1.)
}

fn turn(a:Vec3,b:Vec3,c:Vec3,skip_a:bool,skip_b:bool)->f32 {
    let p=b-a;let q=c-b;
    let cost=(if skip_a {0.}else{p.length()})+(if skip_b {0.}else{q.length()});
    cost*(1.+0.5*(2.-p.normalize_or_zero().dot(q.normalize_or_zero()).abs().sqrt()))
}

impl<'a> Paths<'a> {
    fn new(mesh:&'a Mesh,d:usize,step:bool,topology:bool,fill:bool)->Self {
        let mut disk=if d<2||fill {vec![Vec::new();mesh.positions.len()]}else{Vec::new()};
        if !disk.is_empty() {for (i,&[a,b]) in mesh.edges.iter().enumerate() {disk[a].push(i);disk[b].push(i);}}
        let mut faces=if step && d!=1 && !fill {vec![Vec::new();mesh.positions.len()]}else{Vec::new()};
        if !faces.is_empty() {for (i,f) in mesh.faces.iter().enumerate() {for (j,c) in f.corners.iter().enumerate() {faces[c.vertex].push((i,j));}}}
        let radial=if (d==1&&step)||d==2||fill {mesh.edit_edge_uses()}else{BTreeMap::new()};
        let centers=if !fill && !topology && (d==2||(d==1&&step)) {mesh.faces.iter().map(|face| {
            let (mut sum,mut total)=(Vec3::ZERO,0.);
            for (a,b) in face.pairs() {
                let [a,b]=[mesh.positions[a.vertex],mesh.positions[b.vertex]];
                let w=a.distance(b);
                sum+=(a+b)*w;total+=w;
            }
            if total==0. {Vec3::ZERO}else{sum*(0.5/total)}
        }).collect()}else{Vec::new()};
        let ids=if d==1&&step&&!fill {mesh.edges.iter().enumerate().map(|(i,&[a,b])|(edge(a,b),i)).collect()}else{BTreeMap::new()};
        Self {mesh,disk,faces,radial,centers,ids}
    }

    fn path(&self,d:usize,source:usize,goal:usize,hidden:&[i32],step:bool,topology:bool)->Vec<usize> {
        let m=self.mesh;
        let p=&m.positions;
        let mut seen=vec![false;hidden.len()];
        let mut visited=if d==1 {vec![false;p.len()]}else{Vec::new()};
        let mut prev=vec![NONE;hidden.len()];
        let mut distance=vec![f32::INFINITY;hidden.len()];
        let mut queue=Queue(vec![Distance(0.,source)]);
        distance[source]=0.;
        let mut found=false;
        while let Some(Distance(cost,i))=queue.pop() {
            if i==goal {found=true;break;}
            if seen[i] {continue;}
            seen[i]=true;
            let previous=prev[i];
            let mut add=|j:usize,step_cost:&dyn Fn()->f32| {
                if seen[j]||hidden[j]!=0 {return;}
                let new=cost+if topology {1.}else{step_cost()};
                if new<distance[j] {prev[j]=i;distance[j]=new;queue.push(Distance(new,j));}
            };
            match d {
                0=> {
                    for &e in &self.disk[i] {let j=other(m.edges[e],i);add(j,&||p[i].distance(p[j]));}
                    if step {
                        for &(f,k) in &self.faces[i] {
                            let row=&m.faces[f].corners;
                            for n in 2..row.len()-1 {
                                let j=row[(k+n)%row.len()].vertex;
                                add(j,&||p[i].distance(p[j]));
                            }
                        }
                    }
                },
                1=> {
                    let [a,b]=m.edges[i];visited[a]=true;visited[b]=true;
                    if let Some(radial)=step.then(||self.radial.get(&edge(a,b))).flatten() {
                        for &(f,k) in radial.iter().take(1).chain(radial.iter().skip(1).rev()) {
                            let row=&m.faces[f].corners;
                            for n in 1..row.len() {
                                let x=row[(k+n)%row.len()].vertex;
                                let y=row[(k+n+1)%row.len()].vertex;
                                let j=self.ids[&edge(x,y)];
                                add(j,&||turn(p[a],p[m.edges[j][0]],self.centers[f],false,false));
                            }
                        }
                    }else{
                        for v in [a,b] {
                            if previous!=NONE && m.edges[previous].contains(&v) {continue;}
                            for &j in &self.disk[v] {
                                let w=other(m.edges[j],v);
                                if !visited[w] {add(j,&||turn(p[other(m.edges[i],v)],p[v],p[w],false,false));}
                            }
                        }
                    }
                },
                _=> {
                    let f=&m.faces[i];
                    for (a,b) in f.pairs() {
                        let k=edge(a.vertex,b.vertex);
                        let radial=&self.radial[&k];
                        let found=radial.iter().position(|&(j,_)|j==i).unwrap();
                        for &(j,_) in radial[found+1..].iter().chain(&radial[..found]) {
                            add(j,&|| {
                                let [u,v]=[self.centers[i],self.centers[j]];
                                turn(u,edge_center(p[a.vertex],p[b.vertex],u,v),v,i==source,j==goal)
                            });
                        }
                    }
                    if step {
                        for (k,c) in f.corners.iter().enumerate() {
                            let v=c.vertex;
                            let a=f.corners[(k+f.corners.len()-1)%f.corners.len()].vertex;
                            let b=f.corners[(k+1)%f.corners.len()].vertex;
                            for &(j,l) in &self.faces[v] {
                                let row=&m.faces[j].corners;
                                let x=row[(l+row.len()-1)%row.len()].vertex;
                                let y=row[(l+1)%row.len()].vertex;
                                if x!=a&&x!=b&&y!=a&&y!=b {add(j,&||turn(self.centers[i],p[v],self.centers[j],i==source,j==goal));}
                            }
                        }
                    }
                },
            }
        }
        if !found {return Vec::new();}
        let mut path=vec![goal];
        let mut i=goal;
        while i!=source {i=prev[i];path.push(i);}
        path.reverse();path
    }

    fn region(&self,d:usize,src:usize,dst:usize,hidden:&[i32])->Vec<usize> {
        let m=self.mesh;
        let members=|i:usize|match d {0=>vec![i],1=>m.edges[i].to_vec(),_=>m.faces[i].corners.iter().map(|c|c.vertex).collect()};
        let [a,b]=[members(src),members(dst)];
        let mut visible=vec![false;m.positions.len()];
        for (i,&h) in hidden.iter().enumerate() {
            if h!=0 {continue;}
            match d {0=>visible[i]=true,1=>{for v in m.edges[i] {visible[v]=true;}},_=>{for c in &m.faces[i].corners {visible[c.vertex]=true;}}}
        }
        let manifold:Vec<_>=self.disk.iter().map(|row|row.len()==2&&row.iter().all(|&i| {
            let [a,b]=m.edges[i];self.radial.get(&edge(a,b)).is_some_and(|r|r.len()==2)
        })).collect();
        let ends=|i:usize|->Option<[usize;2]> {
            if !manifold[i] {return None;}
            let mut out=[i;2];
            for (j,&e) in self.disk[i].iter().enumerate() {
                let mut edge=e;
                let mut v=other(m.edges[e],i);
                while v!=i && manifold[v] {
                    edge=self.disk[v][usize::from(self.disk[v][0]==edge)];v=other(m.edges[edge],v);
                }
                if v==i {return None;}
                out[j]=v;
            }
            Some(out)
        };
        let depth=|from:&[usize],to:&[usize]|->Option<(Vec<usize>,usize)> {
            let mut depths=vec![NONE;m.positions.len()];
            let mut queue=VecDeque::new();
            for &v in from {
                depths[v]=0;
                if visible[v]&&!self.disk[v].is_empty() {queue.push_back(v);}
            }
            if d<2 {for &v in from {if let Some(ends)=ends(v) {for e in ends {
                if depths[e]!=NONE {continue;} depths[e]=0;if visible[e] {queue.push_back(e);}
            }}}}
            while let Some(v)=queue.pop_front() {
                let pass=depths[v]+1;
                for &e in &self.disk[v] {
                    let mut w=other(m.edges[e],v);
                    let mut j=e;
                    while depths[w]==NONE&&manifold[w] {
                        depths[w]=pass;
                        j=self.disk[w][usize::from(self.disk[w][0]==j)];w=other(m.edges[j],w);
                    }
                    if depths[w]==NONE {depths[w]=pass;if visible[w] {queue.push_back(w);}}
                }
                if queue.front().is_none_or(|&i|depths[i]>=pass)&&to.iter().all(|&i|depths[i]!=NONE) {
                    return Some((depths,pass+1));
                }
            }
            None
        };
        let Some(((from,_),(to,pass)))=depth(&a,&b).zip(depth(&b,&a)) else {return Vec::new();};
        let has=|i|from[i]!=NONE&&to[i]!=NONE&&from[i]+to[i]<pass;
        let full=|i|has(i)||ends(i).is_some_and(|p|p.into_iter().all(has));
        hidden.iter().enumerate().rev().filter_map(|(i,&h)| {
            if h!=0 {return None;}
            let hit=match d {
                0=>full(i),
                1=>m.edges[i].into_iter().all(full),
                _=>m.faces[i].corners.iter().filter(|c|!full(c.vertex)).take(2).count()<=usize::from(m.faces[i].corners.len()>3),
            };
            hit.then_some(i)
        }).collect()
    }
}

fn face_under_cursor(
    e:&NativeEngine,viewport:&Viewport,m:&Mesh,s:&EditSelection,points:&[(Vec3,Option<Vec2>)],mouse:Vec2,
) -> Rna<Option<(usize,f32,f32)>> {
    use ba_core::dom::geom::bvh::ray_triangle;
    let Some((origin,end))=viewport.clipped_ray(mouse) else{return Ok(None);};
    let dir=(end-origin).as_dvec3().to_array();
    let start=origin.as_dvec3().to_array();
    let mut tris=Vec::new();
    let mut result=None;
    let mut min_t=1.;
    for (i,f) in m.faces.iter().enumerate() {
        if s.hidden[2][i]!=0 {continue;}
        let mut lo=Vec2::splat(f32::INFINITY);
        let mut hi=Vec2::splat(f32::NEG_INFINITY);
        let mut all_projected=true;
        for c in &f.corners {
            if let Some(p)=points[c.vertex].1 {lo=lo.min(p);hi=hi.max(p);}
            else {all_projected=false;break;}
        }
        if all_projected&&(mouse.cmplt(lo).any()||mouse.cmpgt(hi).any()) {continue;}
        let p=|c:usize|points[f.corners[c].vertex].0;
        ba_blend::triangulate::triangles(f.corners.len(),|c|p(c).to_array(),&mut tris)
            .map_err(|err|ShimError::invalid(err.to_string()))?;
        for tri in &tris {
            let Some((t,_,_))=ray_triangle(start,dir,tri.map(|c|p(c).as_dvec3().to_array())) else{continue;};
            if t>=min_t {continue;}
            let hit=origin.lerp(end,t as f32);
            if !viewport.visible(e,hit)? {continue;}
            let center=f.corners.iter().map(|c|points[c.vertex].0).sum::<Vec3>()/f.corners.len() as f32;
            let dist=viewport.project(center).map_or(f32::INFINITY,|p|(p-mouse).abs().element_sum());
            min_t=t;
            result=Some((i,dist,t as f32));
        }
    }
    Ok(result)
}

fn pick_at(e:&NativeEngine,viewport:&Viewport,m:&Mesh,s:&EditSelection,o:Handle,mode:u8,xy:Vec2)->Rna<Option<(f32,usize,usize)>> {
    let world=object_world_dmat4(e,o)?.as_mat4();
    let source=e.mesh_read_columns(o)?;
    let cage=e.object_edit_cage_positions(o,&source)?;
    let xyz=cage.as_deref().unwrap_or(&source.positions);
    let points:Vec<_>=xyz.iter().map(|p| {
        let p=world.transform_point3(Vec3::from_array(*p));
        (p,viewport.project(p))
    }).collect();
    let face=if mode&4!=0&&!viewport.xray {face_under_cursor(e,viewport,m,s,&points,xy)?}else{None};
    let mut best=face.map(|(i,_,depth)|(200.+depth,2,i));
    let limit=face.map_or(75.,|(_,dist,_)|dist.min(37.5));
    for d in (0..3).rev() {
        if mode&(1<<d)==0 || (d==2&&!viewport.xray) {continue;}
        let mut nearest=None::<(f32,usize,usize)>;
        let max_dist=if d==0&&best.is_some_and(|(_,kind,_)|kind==1) {
            (best.unwrap().0-100.).clamp(0.,37.5)
        }else{limit};
        for (i,&h) in s.hidden[d].iter().enumerate() {
            if h!=0 {continue;}
            let (p,sample)=match d {
                0=>points[i],
                1=> {
                    let [(a,sa),(b,sb)]=m.edges[i].map(|v|points[v]);
                    let (Some(sa),Some(sb))=(sa,sb) else {continue};
                    let delta=sb-sa;
                    let t=if delta.length_squared()>0. {((xy-sa).dot(delta)/delta.length_squared()).clamp(0.,1.)}else{0.};
                    (a.lerp(b,t),Some(sa.lerp(sb,t)))
                },
                _=> {
                    let f=&m.faces[i];
                    let p=f.corners.iter().map(|c|points[c.vertex].0).sum::<Vec3>()/f.corners.len() as f32;
                    (p,viewport.project(p))
                },
            };
            let Some(sample)=sample else{continue};
            let dist=(sample-xy).abs().element_sum();
            let bias=if viewport.xray&&s.flags[d][i]!=0 {5.}else{0.};
            if dist+bias>=max_dist {continue;}
            let score=100.*d as f32+dist+bias;
            if nearest.is_none_or(|(old,_,_)|score<old)&&viewport.visible(e,p)? {nearest=Some((score,d,i));}
        }
        if nearest.is_some() {best=nearest;}
    }
    Ok(best)
}

fn invalidate_uv(e:&mut NativeEngine,o:Handle)->Rna<()> {
    if let Some(mesh)=e.ptr(o,"data")? {e.image_editor_clear_uv_sync(mesh);}
    Ok(())
}

fn tagged(e:&NativeEngine,o:Handle,m:&Mesh,mode:&str)->Rna<Vec<f32>> {
    match mode {
        "SEAM"|"SHARP"=> {
            let name=if mode=="SEAM" {"use_seam"}else{"use_edge_sharp"};
            Ok(e.foreach_get_ints(o,"edges",name,1)?.into_iter().map(|v|v as f32).collect())
        },
        _=> {
            use ba_core::bmesh::attrs::AttrElem;
            let name=match mode {"CREASE"=>"crease_edge","BEVEL"=>"bevel_weight_edge",_=>"freestyle_edge"};
            let Some(attr)=m.attrs.edge_attrs.iter().find(|a|a.name==name) else {return Ok(vec![0.;m.edges.len()]);};
            Ok(m.edges.iter().map(|&[a,b]|match attr.values.get(&edge(a,b)) {
                Some(AttrElem::Float(x))=>*x,
                Some(AttrElem::Bool(x))=>u8::from(*x) as f32,
                _=>0.,
            }).collect())
        },
    }
}

fn write_flags(e:&mut NativeEngine,o:Handle,mode:&str,values:&[f32])->Rna<()> {
    if matches!(mode,"SEAM"|"SHARP") {
        let key=if mode=="SEAM" {"use_seam"}else{"use_edge_sharp"};
        e.foreach_set_ints(o,"edges",key,&values.iter().map(|&v|i32::from(v!=0.)).collect::<Vec<_>>())
    }else{
        let h=e.ptr(o,"data")?.ok_or_else(||ShimError::missing("mesh"))?;
        match mode {
            "CREASE"=>e.mesh_attribute_set(h,"crease_edge",Domain::Edge,Ty::Float,Values::Floats(values)),
            "BEVEL"=>e.mesh_attribute_set(h,"bevel_weight_edge",Domain::Edge,Ty::Float,Values::Floats(values)),
            _=>e.mesh_attribute_set(h,"freestyle_edge",Domain::Edge,Ty::Bool,Values::Ints(&values.iter().map(|&v|i32::from(v!=0.)).collect::<Vec<_>>())),
        }
    }
}

pub(super) fn shortest(e:&mut NativeEngine,k:&Kw,t:&Targets,pick:bool,warnings:&mut Vec<String>)->Rna<&'static str> {
    let index=if pick {k.get("index").map(|v|v.as_i64().ok_or_else(||ShimError::value(format!("'index={v}' expects an integer")))).transpose()?}else{None};
    let mouse=if pick&&t.invoked()&&index.is_none() {view::mouse(t,false)}else{None};
    if pick&&mouse.is_none()&&index.is_none_or(|i|i<0) {return CANCEL;}
    let tools=e.ptr(t.scene(e)?,"tool_settings")?.ok_or_else(||ShimError::missing("Scene.tool_settings"))?;
    let default=EDGE_MODES.get(e.value(tools)?.int("edge_mode") as usize).copied().unwrap_or("SELECT");
    let edge_mode=choice(k,"edge_mode",default,&EDGE_MODES)?;
    let step=flag(k,"use_face_step",false)?;
    let topology=flag(k,"use_topology_distance",false)?;
    let fill=flag(k,"use_fill",false)?;
    let skip=count(k,"skip",0,0,i32::MAX as u32)? as i64;
    let nth=count(k,"nth",1,1,i32::MAX as u32)? as i64;
    let offset=k.get("offset").map_or(Some(0),Value::as_i64).ok_or_else(||ShimError::value("'offset' expects an integer"))?.rem_euclid(skip+nth);
    let mode=e.mesh_select_mode()?;
    let active_object=t.active(e);
    let mut found=false;
    let viewport=mouse.map(|_|Viewport::from_context(e,t)).transpose()?;
    let mut picked=None::<(Handle,Mesh,EditSelection,(f32,usize,usize))>;
    let objects=if let Some((mouse,viewport))=mouse.zip(viewport.as_ref()) {
        let candidates=edit_objects(e,t)?;
        let mut fallback=true;
        if mode==4&&!viewport.xray&&candidates.iter().all(|&o|e.value(o).is_ok_and(|v| {
            v.list("modifiers").next().is_none()&&v.follow("data").is_some_and(|m|m.ptr("key")==0)
        })) {
            if let Some((start,end))=viewport.clipped_ray(mouse) {
                let ray=end-start;
                let scene=t.scene(e)?;
                let layer=e.view_layer().ok().filter(|h|h.owner()==scene.old())
                    .or_else(||e.collection_items(scene,"view_layers").ok()?.into_iter().next());
                if let Some(layer)=layer {
                    fallback=false;
                    if let Some(hit)=e.scene_ray_cast_layer_view(layer,viewport.view_visibility(),
                        start.to_array(),ray.to_array(),ray.length())?
                        && candidates.contains(&hit.object)
                        && let Ok(face)=usize::try_from(hit.polygon)
                    {
                        let o=hit.object;
                        let mut hidden=[0];
                        e.mesh_int_row(o,"polygons","hide",face,&mut hidden)?;
                        if hidden[0]==0 {
                            picked=Some((o,e.bmesh_read(o)?,e.mesh_edit_selection(o)?,(0.,2,face)));
                        }else{fallback=true;}
                    }
                }
            }
        }
        if fallback {
            for o in candidates {
                let m=e.bmesh_read(o)?;
                let s=e.mesh_edit_selection(o)?;
                let hit=pick_at(e,viewport,&m,&s,o,mode,mouse)?;
                if let Some(hit)=hit && picked.as_ref().is_none_or(|p|hit.0<p.3.0) {
                    picked=Some((o,m,s,hit));
                }
            }
        }
        if let Some((o,_,_,_))=&picked {vec![*o]}else{Vec::new()}
    }else if pick {active_object.into_iter().collect()}else{edit_objects(e,t)?};
    for o in objects {
        let (m,mut s,hit)=if let Some((_,m,s,hit))=picked.take() {(m,s,Some(hit))}
            else{(e.bmesh_read(o)?,e.mesh_edit_selection(o)?,None)};
        let mut track=pick;
        let active=s.history.last().copied().or_else(||s.active_face.filter(|&i|s.flags[2][i]!=0).map(|i|[2,i]));
        let [d,src,dst]=if let Some(index)=index {
            let Ok(mut i)=usize::try_from(index) else {continue;};
            let Some([want,src])=active else {continue;};
            let Some(d)=(0..3).find(|&d| {if i<s.flags[d].len() {true}else{i-=s.flags[d].len();false}}) else {continue;};
            if d!=want {continue;}
            [d,src,i]
        } else if let Some((mouse,viewport))=mouse.zip(viewport.as_ref()) {
            let (_,kind,nearest)=hit.expect("invoke picked an edit element");
            if s.domain_ids(0).next().is_none() {
                s.select_element(&m,kind,nearest,true).map_err(invalid)?;
                s.reconcile(&m,mode);
                e.mesh_write_edit_selection(o,&s)?;
                invalidate_uv(e,o)?;
                if Some(o)!=active_object {
                    let layer=e.view_layer()?;
                    e.set_view_layer_active_object(layer,Some(o))?;
                }
                return DONE;
            }
            let d=active.map_or(1,|[d,_]|d);
            if mode&(1<<d)==0 {continue;}
            let i=if d==kind {nearest}
                else if let Some((_,_,i))=pick_at(e,viewport,&m,&s,o,1<<d,mouse)? {i}else{continue;};
            if let Some([_,src])=active {[d,src,i]}
            else if d==1&&edge_mode!="SELECT" {track=false;[d,i,i]}
            else {continue;}
        } else if let [..,[d,dst],[d2,src]]=s.history.as_slice() && d==d2 {[*d,*src,*dst]}
        else if let Some(pair)=(0..3).filter(|&d|mode&(1<<d)!=0).find_map(|d| {
            let mut selection=s.domain_ids(d);
            Some([d,selection.next()?,selection.next()?])
        }) {pair}else{continue;};
        if t.invoked()&&k.contains_key("edge_mode") && !found {
            let tag=EDGE_MODES.iter().position(|&name|name==edge_mode).unwrap() as i32;
            e.set_i32(tools,"edge_mode",tag)?;
        }
        let mut path=if src!=dst || d==2 {
            let search=Paths::new(&m,d,step,topology,fill);
            if fill {search.region(d,src,dst,&s.hidden[d])}
            else {search.path(d,src,dst,&s.hidden[d],step,topology)}
        }else{Vec::new()};
        let ordered=!fill&&!path.is_empty();
        if !path.is_empty() && track && src!=dst {s.history.retain(|&v|v!=[d,src]);}
        if path.is_empty() {path.push(dst);}
        let tag=d==1&&edge_mode!="SELECT";
        let mut flags=if tag {tagged(e,o,&m,edge_mode)?}else{Vec::new()};
        let on=!path.iter().all(|&i|if tag {flags[i]!=0.}else{s.flags[d][i]!=0});
        let mut last=dst;
        let mut seam_changes=Vec::new();
        for (depth,i) in path.into_iter().enumerate() {
            if ordered&&skip!=0&&(offset+depth as i64-1)%(skip+nth)<skip {continue;}
            if tag {
                let value=if on {1.}else{0.};
                if edge_mode=="SEAM"&&flags[i]!=value {seam_changes.push(i);}
                flags[i]=value;
            }else{s.flags[d][i]=i32::from(on);}
            if ordered {last=i;}
        }
        if tag {
            if track {s.flags[d][src]=0;s.flags[d][last]=1;}
            write_flags(e,o,edge_mode,&flags)?;
        }
        s.reconcile(&m,mode);
        if track {
            s.history.retain(|&v|v!=[d,last]);
            if s.flags[d][last]!=0 {s.history.push([d,last]);}
            if d==2 {s.active_face=Some(last);}
        }
        s.validate_history();
        e.mesh_write_edit_selection(o,&s)?;
        invalidate_uv(e,o)?;
        if !seam_changes.is_empty() {super::super::uv::live_unwrap(e,t,o,&seam_changes,warnings)?;}
        if mouse.is_some()&&Some(o)!=active_object {
            let layer=e.view_layer()?;
            e.set_view_layer_active_object(layer,Some(o))?;
        }
        found=true;
    }
    if found {DONE}else if mouse.is_some() {Ok("PASS_THROUGH")}else{CANCEL}
}
