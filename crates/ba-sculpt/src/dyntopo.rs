use glam::Vec3;
use std::collections::{BTreeMap,BTreeSet,HashMap};

#[derive(Clone,Copy)]
pub struct DyntopoVertex {
    pub point:[f32;3],
    pub mask:f32,
    pub hidden:bool,
}

#[derive(Clone,Copy)]
pub struct DyntopoFace {
    pub verts:[usize;3],
    pub source:usize,
    pub corners:[usize;3],
    pub weights:[[f32;3];3],
    pub hidden:bool,
}

#[derive(Clone,Copy)]
pub struct DyntopoDetail {
    pub flags:i64,
    pub constant:f32,
    pub percent:f32,
    pub relative:f32,
    pub scale:f32,
    pub pixels:f32,
}

impl DyntopoDetail {
    pub fn max_edge(self,radius:f32,pressure_size:f32)->f32 {
        if self.flags&(1<<13)!=0{(self.constant*self.scale).recip()}
        else if self.flags&(1<<14)!=0{radius*self.percent/100.}
        else{(radius/(self.pixels*pressure_size))*self.relative/0.4}
    }
}

pub struct DyntopoGeometry {
    pub vertices:Vec<DyntopoVertex>,
    pub faces:Vec<DyntopoFace>,
    pub edges:Vec<[i32;2]>,
    pub edits:Vec<DyntopoEdit>,
    pub vertex_map:Vec<usize>,
}

pub enum DyntopoEdit {
    Split { edge:[usize;2], vertex:usize },
    MergeEdge { source:[usize;2], target:[usize;2] },
    RemoveEdge([usize;2]),
}

#[derive(Clone,Copy)]
pub struct DyntopoDab {
    pub center:[f32;3],
    pub view:[f32;3],
    pub radius:f32,
    pub max_edge:f32,
    pub projected:bool,
    pub front_only:bool,
    pub subdivide:bool,
    pub collapse:bool,
}

type Edge=(usize,usize);
type Cell=[i32;3];
fn edge(a:usize,b:usize)->Edge {(a.min(b),a.max(b))}
fn edges([a,b,c]:[usize;3])->[Edge;3]{[edge(a,b),edge(b,c),edge(c,a)]}
fn face_key(mut f:[usize;3])->[usize;3]{f.sort_unstable();f}

// Blender's simple heap uses strict comparisons when promoting either a
// parent or a child. Ties are affected by the position of the last entry
// after a pop; neither a stable heap nor lexicographic edge order matches.
#[derive(Default)]
struct EdgeQueue {
    heap:Vec<(f32,Edge)>,
}

impl EdgeQueue {
    fn push(&mut self,priority:f32,ends:Edge) {
        let mut i=self.heap.len();
        self.heap.push((priority,ends));
        while i>0 {
            let parent=(i-1)/2;
            if self.heap[parent].0<=priority{break;}
            self.heap.swap(i,parent);
            i=parent;
        }
    }

    fn pop(&mut self)->Option<Edge> {
        if self.heap.is_empty(){return None;}
        let (_,ends)=self.heap.swap_remove(0);
        let mut i=0;
        while i*2+1<self.heap.len() {
            let left=i*2+1;
            let right=left+1;
            let mut child=if self.heap[left].0<self.heap[i].0{left}else{i};
            if right<self.heap.len() && self.heap[right].0<self.heap[child].0{child=right;}
            if child==i{break;}
            self.heap.swap(i,child);
            i=child;
        }
        Some(ends)
    }
}

struct Vertex {data:DyntopoVertex,faces:BTreeSet<usize>,disk:usize,slot:usize,redirect:Option<usize>,isolated:bool}
const NONE:usize=usize::MAX;
struct Face {
    data:DyntopoFace,lower:Cell,upper:Cell,node:usize,
    radial_next:[usize;3],radial_prev:[usize;3],
}
struct RadialEdge {
    ends:Edge,head:usize,len:usize,boundary:bool,slot:usize,queued:bool,
    disk_next:[usize;2],disk_prev:[usize;2],
}
impl RadialEdge {
    fn is_boundary(&self)->bool {self.boundary || self.len!=2}
}

/// Stable vertex and face slots while remeshing. Faces spanning an unusually
/// large number of cells are kept in their own list instead of fanning out.
pub struct DynamicTopology {
    vertices:Vec<Vertex>,
    initial_vertices:usize,
    vertex_slots:Vec<usize>,
    free_vertices:Vec<usize>,
    faces:Vec<Option<Face>>,
    free_faces:Vec<usize>,
    scale:f32,
    cells:HashMap<Cell,BTreeSet<usize>>,
    large:BTreeSet<usize>,
    edges:HashMap<Edge,RadialEdge>,
    edge_slots:Vec<Option<Edge>>,
    free_edges:Vec<usize>,
    face_lookup:HashMap<[usize;3],usize>,
    loose:Vec<Edge>,
    edits:Vec<DyntopoEdit>,
    pub changed:bool,
}

impl DynamicTopology {
    pub fn new(vertices:Vec<DyntopoVertex>,faces:Vec<DyntopoFace>,mesh_edges:Vec<[i32;2]>,barriers:Vec<[i32;2]>,source_count:usize,cell_width:f32)->Self {
        let mut mesh=Self{
            initial_vertices:vertices.len(),
            vertex_slots:(0..vertices.len()).collect(),free_vertices:Vec::new(),
            scale:cell_width.recip(),cells:HashMap::new(),large:BTreeSet::new(),edges:HashMap::with_capacity(mesh_edges.len()),
            edge_slots:Vec::with_capacity(mesh_edges.len()),free_edges:Vec::new(),
            vertices:vertices.into_iter().enumerate().map(|(slot,data)|Vertex{data,faces:BTreeSet::new(),disk:NONE,slot,redirect:None,isolated:false}).collect(),
            faces:Vec::with_capacity(faces.len()),free_faces:Vec::new(),face_lookup:HashMap::with_capacity(faces.len()),
            loose:Vec::new(),
            edits:Vec::new(),changed:false,
        };
        for [a,b] in mesh_edges {mesh.ensure_edge((a as usize,b as usize));}
        for [a,b] in barriers {mesh.edges.get_mut(&edge(a as usize,b as usize)).unwrap().boundary=true;}
        for face in faces {mesh.insert_face_slot(face,0);}
        // Attach radials in triangulation order rather than face-slot order:
        // the new triangles link before the last triangle replaces the source slot.
        let mut appended=source_count;
        for i in 0..source_count {
            let source=mesh.faces[i].as_ref().unwrap().data.source;
            let mut j=appended;
            while j<mesh.faces.len() && mesh.faces[j].as_ref().unwrap().data.source==source {j+=1;}
            for f in appended..j {mesh.link_face(f);}
            appended=j;
            mesh.link_face(i);
        }
        mesh.loose.extend(mesh.edge_slots.iter().flatten().copied().filter(|e|mesh.edges[e].len==0));
        for v in &mut mesh.vertices {v.isolated=v.faces.is_empty();}
        mesh.assign_initial_nodes();
        mesh
    }

    fn cell(&self,p:Vec3)->Cell {(p*self.scale).to_array().map(|v|v.floor() as i32)}
    fn point(&self,i:usize)->Vec3 {Vec3::from(self.vertices[i].data.point)}
    fn resolve(&self,mut v:usize)->usize {
        while v!=NONE {
            let Some(next)=self.vertices[v].redirect else{break;};
            v=next;
        }
        v
    }

    fn release_vertex(&mut self,v:usize,redirect:usize) {
        let data=&mut self.vertices[v];
        let slot=data.slot;
        data.redirect=Some(redirect);
        self.vertex_slots[slot]=NONE;
        self.free_vertices.push(slot);
    }

    fn ensure_edge(&mut self,ends:Edge)->Edge {
        let key=edge(ends.0,ends.1);
        if self.edges.contains_key(&key){return key;}
        let slot=self.free_edges.pop().unwrap_or(self.edge_slots.len());
        if slot==self.edge_slots.len(){self.edge_slots.push(Some(key));}
        else{self.edge_slots[slot]=Some(key);}
        let mut disk_next=[slot;2];
        let mut disk_prev=[slot;2];
        for (side,v) in [key.0,key.1].into_iter().enumerate() {
            let head=self.vertices[v].disk;
            if head==NONE {
                self.vertices[v].disk=slot;
                continue;
            }
            let first=self.edge_slots[head].unwrap();
            let tail=self.edges[&first].disk_prev[usize::from(v==first.1)];
            let last=self.edge_slots[tail].unwrap();
            self.edges.get_mut(&first).unwrap().disk_prev[usize::from(v==first.1)]=slot;
            self.edges.get_mut(&last).unwrap().disk_next[usize::from(v==last.1)]=slot;
            disk_next[side]=head;
            disk_prev[side]=tail;
        }
        self.edges.insert(key,RadialEdge{ends,head:NONE,len:0,boundary:false,slot,queued:false,disk_next,disk_prev});
        key
    }

    fn disk_edges(&self,v:usize)->impl Iterator<Item=Edge>+'_ {
        let head=self.vertices[v].disk;
        let mut next=head;
        std::iter::from_fn(move||{
            let key=self.edge_slots.get(next).copied().flatten()?;
            next=self.edges[&key].disk_next[usize::from(v==key.1)];
            if next==head {next=NONE;}
            Some(key)
        })
    }

    fn vertex_faces_in_disk_order(&self,v:usize)->Vec<usize> {
        let mut faces=Vec::with_capacity(self.vertices[v].faces.len());
        for key in self.disk_edges(v) {
            let head=self.edges[&key].head;
            if head==NONE{continue;}
            let mut l=head;
            loop {
                if self.faces[l/3].as_ref().unwrap().data.verts[l%3]==v {
                    faces.push(l/3);
                }
                l=self.radial_next(l);
                if l==head{break;}
            }
        }
        faces
    }

    fn radial_next(&self,l:usize)->usize {self.faces[l/3].as_ref().unwrap().radial_next[l%3]}

    fn link_face(&mut self,face:usize) {
        let [a,b,c]=self.faces[face].as_ref().unwrap().data.verts;
        for (i,ends) in [(a,b),(b,c),(c,a)].into_iter().enumerate() {
            let key=self.ensure_edge(ends);
            let l=face*3+i;
            let head=self.edges[&key].head;
            let next=if head==NONE{l}else{self.radial_next(head)};
            let prev=if head==NONE{l}else{head};
            self.faces[l/3].as_mut().unwrap().radial_next[l%3]=next;
            self.faces[l/3].as_mut().unwrap().radial_prev[l%3]=prev;
            self.faces[next/3].as_mut().unwrap().radial_prev[next%3]=l;
            self.faces[prev/3].as_mut().unwrap().radial_next[prev%3]=l;
            let edge=self.edges.get_mut(&key).unwrap();
            edge.head=l;
            edge.len+=1;
        }
    }

    fn unlink_face(&mut self,i:usize) {
        let face=self.faces[i].as_ref().unwrap();
        let keys=edges(face.data.verts);
        let next=face.radial_next;
        let prev=face.radial_prev;
        for j in 0..3 {
            let edge=self.edges.get_mut(&keys[j]).unwrap();
            edge.len-=1;
            if edge.len==0 {
                edge.head=NONE;
            }else{
                if edge.head==i*3+j {edge.head=next[j];}
                self.faces[next[j]/3].as_mut().unwrap().radial_prev[next[j]%3]=prev[j];
                self.faces[prev[j]/3].as_mut().unwrap().radial_next[prev[j]%3]=next[j];
            }
        }
    }

    fn kill_wire(&mut self,e:Edge) {
        if self.edges.get(&e).is_some_and(|e|e.len==0) {
            let edge=self.edges.remove(&e).unwrap();
            for (i,v) in [e.0,e.1].into_iter().enumerate() {
                let (prev,next)=(edge.disk_prev[i],edge.disk_next[i]);
                if self.vertices[v].disk==edge.slot {
                    self.vertices[v].disk=if next==edge.slot {NONE}else{next};
                }
                if next!=edge.slot {
                    let before=self.edge_slots[prev].unwrap();
                    let after=self.edge_slots[next].unwrap();
                    self.edges.get_mut(&before).unwrap().disk_next[usize::from(v==before.1)]=next;
                    self.edges.get_mut(&after).unwrap().disk_prev[usize::from(v==after.1)]=prev;
                }
            }
            self.edge_slots[edge.slot]=None;
            self.free_edges.push(edge.slot);
        }
    }

    fn assign_initial_nodes(&mut self) {
        fn split(ids:&mut [(usize,Vec3)],index:usize,next:&mut usize,faces:&mut [Option<Face>]) {
            if ids.len()<=400 {
                for &(i,_) in ids.iter() {faces[i].as_mut().unwrap().node=index;}
                return;
            }
            let (lo,hi)=ids.iter().fold((Vec3::splat(f32::INFINITY),Vec3::splat(f32::NEG_INFINITY)),
                |(lo,hi),&(_,c)|(lo.min(c),hi.max(c)));
            let d=hi-lo;
            let axis=if d.x>d.y && d.x>d.z{0}else if d.y>d.z{1}else{2};
            let center=(hi[axis]+lo[axis])*0.5;
            let (mut a,mut b)=(0,ids.len());
            while a<b {
                if ids[a].1[axis]<=center {a+=1;continue;}
                b-=1;
                while a<b && ids[b].1[axis]>center {b-=1;}
                if a<b {ids.swap(a,b);a+=1;}
            }
            let (left,right)=ids.split_at_mut(a.clamp(1,ids.len()-1));
            let children=*next;
            *next+=2;
            split(left,children,next,faces);
            split(right,children+1,next,faces);
        }
        let mut ids=(0..self.faces.len()).map(|i|{
            let [a,b,c]=self.faces[i].as_ref().unwrap().data.verts.map(|v|self.point(v));
            (i,(a.min(b).min(c)+a.max(b).max(c))*0.5)
        }).collect::<Vec<_>>();
        let mut next=1;
        split(&mut ids,0,&mut next,&mut self.faces);
    }

    fn insert_face(&mut self,data:DyntopoFace,node:usize)->usize {
        let i=self.insert_face_slot(data,node);
        self.link_face(i);
        i
    }

    fn insert_face_slot(&mut self,data:DyntopoFace,node:usize)->usize {
        let i=self.free_faces.pop().unwrap_or(self.faces.len());
        let [a,b,c]=data.verts.map(|v|self.point(v));
        let lower=self.cell(a.min(b).min(c));
        let upper=self.cell(a.max(b).max(c));
        if volume(lower,upper)<=64 {
            for cell in cells(lower,upper){self.cells.entry(cell).or_default().insert(i);}
        }else{self.large.insert(i);}
        for v in data.verts{self.vertices[v].faces.insert(i);}
        self.face_lookup.entry(face_key(data.verts)).or_insert(i);
        let face=Some(Face{data,lower,upper,node,radial_next:[NONE;3],radial_prev:[NONE;3]});
        if i==self.faces.len(){self.faces.push(face);}else{self.faces[i]=face;}
        i
    }

    fn remove_face(&mut self,i:usize)->DyntopoFace {
        self.unlink_face(i);
        let f=self.faces[i].take().expect("live face");
        self.free_faces.push(i);
        if volume(f.lower,f.upper)<=64 {
            for cell in cells(f.lower,f.upper){
                let bucket=self.cells.get_mut(&cell).expect("indexed face");
                bucket.remove(&i);
                if bucket.is_empty(){self.cells.remove(&cell);}
            }
        }else{self.large.remove(&i);}
        for v in f.data.verts{self.vertices[v].faces.remove(&i);}
        let key=face_key(f.data.verts);
        if self.face_lookup.get(&key)==Some(&i){
            if let Some(other)=self.vertices[key[0]].faces.iter().copied().find(|&j|
                face_key(self.faces[j].as_ref().unwrap().data.verts)==key) {
                self.face_lookup.insert(key,other);
            }else{self.face_lookup.remove(&key);}
        }
        f.data
    }

    fn eligible(&self,(a,b):Edge)->bool {
        let (a,b)=(self.vertices[a].data,self.vertices[b].data);
        !a.hidden && !b.hidden && (a.mask<1. || b.mask<1.)
    }

    fn boundary(&self,v:usize)->bool {
        self.disk_edges(v).any(|e|self.edges[&e].is_boundary())
    }

    fn merge_edge_data(&mut self,source:Edge,target:Edge) {
        let boundary=self.edges[&edge(source.0,source.1)].boundary;
        self.edges.get_mut(&edge(target.0,target.1)).unwrap().boundary|=boundary;
        self.edits.push(DyntopoEdit::MergeEdge{source:[source.0,source.1],target:[target.0,target.1]});
    }

    fn merge_outer_flap(&mut self,tri:[usize;3]) {
        let mut outer=(0..3).filter(|&i|self.vertices[tri[i]].faces.len()==1);
        let Some(i)=outer.next() else{return;};
        if outer.next().is_some(){return;}
        let (tip,a,b)=(tri[i],tri[(i+1)%3],tri[(i+2)%3]);
        self.merge_edge_data((tip,b),(a,b));
        self.merge_edge_data((tip,a),(a,b));
    }

    fn collapse_edge(&mut self,(a,b):Edge,original:Option<&mut BTreeMap<usize,[f32;3]>>) {
        let keep=if self.boundary(a){a}else if self.boundary(b) || self.vertices[a].data.mask<self.vertices[b].data.mask {b}else{a};
        let dead=if keep==a{b}else{a};
        let removed=self.vertex_faces_in_disk_order(dead);
        let mut dissolve=Vec::new();
        let mut replace=Vec::new();
        for i in removed {
            let slot=self.faces[i].as_ref().unwrap();
            let (mut f,node)=(slot.data,slot.node);
            if f.verts.contains(&keep){continue;}
            let corner=f.verts.iter().position(|&v|v==dead).unwrap();
            f.verts.rotate_left(corner);
            f.weights.rotate_left(corner);
            f.verts[0]=keep;
            let [_,a,b]=f.verts;
            dissolve.push(i);
            if let Some(&duplicate)=self.face_lookup.get(&face_key(f.verts)){
                dissolve.push(duplicate);
                let (a,b)=self.edges[&edge(a,b)].ends;
                let (base,adjacent)=if self.face_lookup.contains_key(&face_key([a,keep,dead])){(b,a)}else{(a,b)};
                for source in [(a,b),(adjacent,keep),(base,dead),(adjacent,dead)] {
                    self.merge_edge_data(source,(base,keep));
                }
            }else{
                replace.push((f,node));
            }
        }
        let key=edge(a,b);
        let mut wires=Vec::new();
        while let Some(radial)=self.edges.get(&key).filter(|r|r.len!=0) {
            let face=self.remove_face(radial.head/3);
            wires.extend(edges(face.verts));
        }
        self.kill_wire(key);
        self.edits.push(DyntopoEdit::RemoveEdge([a,b]));
        for (data,node) in replace {
            self.insert_face(data,node);
            for other in [data.verts[1],data.verts[2]] {
                self.merge_edge_data((dead,other),(keep,other));
            }
        }
        for i in dissolve {
            if let Some(slot)=&self.faces[i] {
                self.merge_outer_flap(slot.data.verts);
                let face=self.remove_face(i);
                for (a,b) in edges(face.verts) {
                    if self.edges.get(&(a,b)).is_some_and(|e|e.len==0) {
                        self.kill_wire((a,b));
                        self.edits.push(DyntopoEdit::RemoveEdge([a,b]));
                    }
                }
                for v in face.verts {
                    if v!=dead && self.vertices[v].disk==NONE && self.vertices[v].redirect.is_none(){
                        self.release_vertex(v,NONE);
                    }
                }
            }
        }
        if !self.vertices[keep].faces.is_empty() && !self.boundary(keep){
            if keep<self.initial_vertices && let Some(rows)=original {
                rows.entry(keep).or_insert(self.vertices[keep].data.point);
            }
            self.vertices[keep].data.point=((self.point(keep)+self.point(dead))*0.5).to_array();
            let incident=self.vertices[keep].faces.iter().copied().collect::<Vec<_>>();
            self.reindex_faces(incident);
        }
        // Edges of faces incident to the collapsed edge can become wires before
        // the replacement faces are linked. Keep them until all replacements exist.
        for (a,b) in wires {
            if self.edges.get(&(a,b)).is_some_and(|e|e.len==0) {
                self.kill_wire((a,b));
                self.edits.push(DyntopoEdit::RemoveEdge([a,b]));
            }
        }
        let target=self.resolve(keep);
        self.release_vertex(dead,target);
        self.changed=true;
    }

    fn split_edge(&mut self,(a,b):Edge,mut queue_face:impl FnMut(&mut Self,usize,Option<usize>)) {
        let key=edge(a,b);
        let id=self.vertices.len();
        let point=((self.point(a)+self.point(b))*0.5).to_array();
        let mask=(self.vertices[a].data.mask+self.vertices[b].data.mask)*0.5;
        let slot=self.free_vertices.pop().unwrap_or(self.vertex_slots.len());
        if slot==self.vertex_slots.len(){self.vertex_slots.push(id);}else{self.vertex_slots[slot]=id;}
        self.vertices.push(Vertex{data:DyntopoVertex{point,mask,hidden:false},faces:BTreeSet::new(),disk:NONE,slot,redirect:None,isolated:false});
        self.edits.push(DyntopoEdit::Split{edge:[a,b],vertex:id});
        while let Some(radial)=self.edges.get(&key).filter(|e|e.len!=0){
            let (i,j,boundary)=(radial.head/3,radial.head%3,radial.boundary);
            let slot=self.faces[i].as_ref().unwrap();
            let (f,node)=(slot.data,slot.node);
            let (a,b,c)=(f.verts[j],f.verts[(j+1)%3],f.verts[(j+2)%3]);
            let (wa,wb,wc)=(f.weights[j],f.weights[(j+1)%3],f.weights[(j+2)%3]);
            let mid=std::array::from_fn(|i|(wa[i]+wb[i])*0.5);
            let f1=DyntopoFace{verts:[a,id,c],weights:[wa,mid,wc],..f};
            let f2=DyntopoFace{verts:[id,b,c],weights:[mid,wb,wc],..f};
            let first=self.insert_face(f1,node);
            self.edges.get_mut(&edge(a,id)).unwrap().boundary|=boundary;
            queue_face(self,first,None);
            let second=self.insert_face(f2,node);
            self.edges.get_mut(&edge(b,id)).unwrap().boundary|=boundary;
            queue_face(self,second,None);
            self.remove_face(i);
            queue_face(self,second,Some(c));
        }
        self.kill_wire(key);
        self.edits.push(DyntopoEdit::RemoveEdge([a,b]));
        self.changed=true;
    }

    fn face_in_dab(&self,i:usize,dab:DyntopoDab)->bool{
        let f=self.faces[i].as_ref().unwrap().data;
        if f.hidden{return false;}
        let center=Vec3::from(dab.center);
        let view=Vec3::from(dab.view);
        let [a,b,c]=f.verts.map(|v|self.point(v));
        if dab.front_only && (b-a).cross(c-a).dot(view)<0.{return false;}
        let (center, [a,b,c]) = if dab.projected {
            let proj = |p:Vec3| p - view * p.dot(view);
            (proj(center), [proj(a),proj(b),proj(c)])
        } else { (center, [a,b,c]) };
        center.distance_squared(super::stroke::closest_on_triangle(center,a,b,c))<=dab.radius*dab.radius
    }

    fn candidate_faces(&self,dab:DyntopoDab)->BTreeSet<usize> {
        let center=Vec3::from(dab.center);
        let view=Vec3::from(dab.view);
        let away=|p:Vec3|if dab.projected{p-view*p.dot(view)}else{p};
        let (low,high)=(self.cell(center-Vec3::splat(dab.radius)),self.cell(center+Vec3::splat(dab.radius)));
        let mut faces=self.large.clone();
        if !dab.projected && volume(low,high)<self.cells.len() as u64 {
            for cell in cells(low,high){if let Some(ids)=self.cells.get(&cell){faces.extend(ids);}}
        }else{
            for (&cell,ids) in &self.cells{
                let mid=Vec3::from_array(cell.map(|i|(i as f32+0.5)/self.scale));
                if away(mid-center).length()<=dab.radius+0.867/self.scale{faces.extend(ids);}
            }
        }
        faces.retain(|&f|self.face_in_dab(f,dab));
        faces
    }

    fn edge_length_squared(&self,(a,b):Edge)->f32 {
        (self.point(a)-self.point(b)).length_squared()
    }

    fn queue_edge(&mut self,e:Edge,priority:f32,queue:&mut EdgeQueue) {
        if !self.eligible(e){return;}
        let radial=self.edges.get_mut(&e).unwrap();
        if !std::mem::replace(&mut radial.queued,true) {queue.push(priority,radial.ends);}
    }

    fn queue_long_face(&mut self,face:usize,dab:DyntopoDab,queue:&mut EdgeQueue){
        if !self.face_in_dab(face,dab){return;}
        let verts=self.faces[face].as_ref().unwrap().data.verts;
        for e in edges(verts){
            let len=self.edge_length_squared(e);
            if len>dab.max_edge*dab.max_edge{
                self.queue_long_recursive(face,e,len,dab.max_edge,dab,queue);
            }
        }
    }

    fn queue_long_recursive(&mut self,face:usize,e:Edge,len:f32,limit:f32,dab:DyntopoDab,queue:&mut EdgeQueue){
        let ring=edges(self.faces[face].as_ref().unwrap().data.verts);
        let stop=face*3+ring.iter().position(|&other|other==e).unwrap();
        let mut l=self.radial_next(stop);
        if dab.front_only {
            let [a,b,c]=self.faces[l/3].as_ref().unwrap().data.verts.map(|v|self.point(v));
            if (b-a).cross(c-a).dot(Vec3::from(dab.view))<0.{return;}
        }
        self.queue_edge(e,-len,queue);
        let limit=limit*1.6;
        let threshold=(len*1.2).max(limit*limit);
        while l!=stop {
            let adjacent=l/3;
            let ring=edges(self.faces[adjacent].as_ref().unwrap().data.verts);
            for other in [ring[(l%3+1)%3],ring[(l%3+2)%3]] {
                let length=self.edge_length_squared(other);
                if length>threshold {self.queue_long_recursive(adjacent,other,length,limit,dab,queue);}
            }
            l=self.radial_next(l);
        }
    }

    /// Apply a brush-local edit; the spatial map and incident faces are
    /// maintained as edges change. `work` is shared across all dabs.
    pub fn dab(&mut self,dab:DyntopoDab,work:&mut usize)->bool {
        self.dab_with_original(dab,work,None)
    }

    pub(super) fn dab_with_original(&mut self,dab:DyntopoDab,work:&mut usize,
        mut original:Option<&mut BTreeMap<usize,[f32;3]>>)->bool {
        if !(dab.radius>0. && dab.max_edge>0.) || !(dab.collapse || dab.subdivide){return true;}
        static TRACE: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| std::env::var_os("BAKU_TRACE_DYNTOPO").is_some());
        let trace = *TRACE;
        if trace {
            eprintln!("[dyntopo] dab center={:?} radius={:.9} edge={:.9}", dab.center, dab.radius, dab.max_edge);
        }
        for collapse in [true,false]{
            if if collapse{!dab.collapse}else{!dab.subdivide}{continue;}
            let limit=if collapse{(dab.max_edge*0.4).powi(2)}else{dab.max_edge.powi(2)};
            let qualify=|len:f32|if collapse{len<limit}else{len>limit};
            let mut queue=EdgeQueue::default();
            let mut faces:Vec<_>=self.candidate_faces(dab).into_iter().collect();
            faces.sort_unstable_by_key(|&i|(self.faces[i].as_ref().unwrap().node,i));
            for i in faces {
                if collapse {
                    for e in edges(self.faces[i].as_ref().unwrap().data.verts){
                        let len=self.edge_length_squared(e);
                        if !qualify(len) || self.edges[&e].queued{continue;}
                        let mul=if self.edges[&e].is_boundary(){1.5}else if self.boundary(e.0) || self.boundary(e.1){1.25}else{1.};
                        self.queue_edge(e,len*mul,&mut queue);
                    }
                }else{self.queue_long_face(i,dab,&mut queue);}
            }
            if trace {
                eprintln!("[dyntopo] {} queue={}", if collapse { "collapse" } else { "split" }, queue.heap.len());
            }
            while let Some((a,b))=queue.pop(){
                let e=(self.resolve(a),self.resolve(b));
                let Some(radial)=self.edges.get_mut(&edge(e.0,e.1)) else {
                    if trace { eprintln!("[dyntopo] pop {a} {b} removed"); }
                    continue;
                };
                radial.queued=false;
                if radial.len==0 { continue; }
                let length = self.edge_length_squared(e);
                let apply = qualify(length);
                if trace {
                    eprintln!("[dyntopo] pop {a} {b} -> {} {} len²={length:.9} apply={apply}", e.0,e.1);
                }
                if !apply{continue;}
                let cost=self.vertices[e.0].faces.len()+self.vertices[e.1].faces.len()+1;
                let Some(left)=work.checked_sub(cost)else{return false;};
                *work=left;
                if collapse {self.collapse_edge(e,original.as_deref_mut());}
                else{
                    self.split_edge(e,|mesh,face,opposite|{
                        if let Some(v)=opposite {
                            if mesh.disk_edges(v).take(9).count()<9{return;}
                            let edges=mesh.disk_edges(v).collect::<Vec<_>>();
                            for edge in edges {
                                let length=mesh.edge_length_squared(edge);
                                if qualify(length){mesh.queue_edge(edge,-length,&mut queue);}
                            }
                        }else{mesh.queue_long_face(face,dab,&mut queue);}
                    });
                }
            }
        }
        true
    }

    pub(super) fn update_samples(&mut self,dirty:&mut Vec<usize>,points:&[[f32;3]],mask:&[f32]) {
        dirty.sort_unstable();
        dirty.dedup();
        let mut faces=BTreeSet::new();
        for v in dirty.drain(..) {
            if self.vertices[v].redirect.is_some(){continue;}
            let data=&mut self.vertices[v].data;
            data.mask=mask.get(v).copied().unwrap_or(0.);
            if data.point==points[v]{continue;}
            data.point=points[v];
            faces.extend(self.vertices[v].faces.iter().copied());
        }
        self.reindex_faces(faces);
    }

    fn reindex_faces(&mut self,faces:impl IntoIterator<Item=usize>){
        for i in faces {
            let face=self.faces[i].as_ref().unwrap();
            let [a,b,c]=face.data.verts.map(|v|self.point(v));
            let lower=self.cell(a.min(b).min(c));
            let upper=self.cell(a.max(b).max(c));
            if face.lower==lower && face.upper==upper{continue;}
            if volume(face.lower,face.upper)<=64 {
                for cell in cells(face.lower,face.upper){
                    let bucket=self.cells.get_mut(&cell).unwrap();
                    bucket.remove(&i);
                    if bucket.is_empty(){self.cells.remove(&cell);}
                }
            }else{self.large.remove(&i);}
            if volume(lower,upper)<=64{
                for cell in cells(lower,upper){self.cells.entry(cell).or_default().insert(i);}
            }else{self.large.insert(i);}
            let face=self.faces[i].as_mut().unwrap();
            face.lower=lower;
            face.upper=upper;
        }
    }

    pub(super) fn as_surface(&self)->(crate::SculptSurface,Vec<usize>) {
        let n=self.vertices.len();
        let positions=self.vertices.iter().map(|v|v.data.point).collect();
        let hidden=self.vertices.iter().map(|v|i32::from(v.data.hidden || v.redirect.is_some() || (v.faces.is_empty()&&!v.isolated))).collect();
        let mask=self.vertices.iter().map(|v|v.data.mask).collect();
        let mut edges:Vec<_>=self.edges.keys().copied().chain(self.loose.iter().map(|&(a,b)|edge(self.resolve(a),self.resolve(b))))
            .filter(|&(a,b)|a!=b && b!=NONE).map(|(a,b)|[a as i32,b as i32]).collect();
        edges.sort_unstable();
        edges.dedup();
        let mut triangles=Vec::new();
        let mut corners=Vec::new();
        let mut starts=Vec::new();
        let mut sources=Vec::new();
        for f in self.faces.iter().flatten(){
            let f=f.data;
            let v=f.verts.map(|v|v as i32);
            starts.push(triangles.len());
            if !f.hidden{triangles.push(v);}
            corners.extend(v);
            sources.push(f.source);
        }
        starts.push(triangles.len());
        let offsets=(0..=sources.len()).map(|f|(f*3) as i32).collect();
        debug_assert!(corners.iter().all(|&v|(v as usize)<n));
        (crate::SculptSurface::new(positions,offsets,corners,hidden,mask,triangles,starts,edges),sources)
    }

    pub(super) fn boundary_links(&self) -> crate::stroke::stroke_boundary::BMeshBoundaryLinks {
        let n = self.vertices.len();
        let mut boundary = vec![false; n];
        let neighbors = crate::mesh::Groups::from_rows(n, |v, rows| {
            boundary[v] = self.disk_edges(v).any(|e| self.edges[&e].len == 1);
            for f in self.vertex_faces_in_disk_order(v) {
                let face = &self.faces[f].as_ref().unwrap().data;
                let i = face.verts.iter().position(|&w| w == v).unwrap();
                rows.extend([face.verts[(i + 2) % 3], face.verts[(i + 1) % 3]]);
            }
        });
        crate::stroke::stroke_boundary::BMeshBoundaryLinks { boundary, neighbors: std::sync::Arc::new(neighbors) }
    }

    pub(super) fn refresh_original(&self, rows:&mut BTreeMap<usize,[f32;3]>) {
        // New BMesh vertices don't have entries in the original-position log.
        rows.retain(|&v,_|v<self.initial_vertices && self.vertices[v].redirect.is_none() && !self.vertices[v].faces.is_empty());
    }

    pub fn into_geometry(self)->DyntopoGeometry {
        let mut remap=vec![NONE;self.vertices.len()];
        let mut verts=Vec::new();
        let mut faces=Vec::new();
        let loose=self.loose.iter().map(|&(a,b)|edge(self.resolve(a),self.resolve(b)))
            .filter(|&(a,b)|a!=b && b!=NONE && self.edges.get(&(a,b)).is_none_or(|e|e.len==0)).collect::<BTreeSet<_>>();
        for &(a,b) in &loose{remap[a]=0;remap[b]=0;}
        for i in self.vertex_slots.into_iter().filter(|&v|v!=NONE) {
            let v=&self.vertices[i];
            if !v.faces.is_empty() || remap[i]==0 || v.isolated {
                remap[i]=verts.len();
                verts.push(v.data);
            }
        }
        for face in self.faces.into_iter().flatten(){
            faces.push(DyntopoFace{verts:face.data.verts.map(|v|remap[v]),..face.data});
        }
        let mut edges:Vec<_>=self.edge_slots.iter().flatten().filter_map(|e|{
            let &RadialEdge{ends:(a,b),len,..}=&self.edges[e];
            (len!=0 || loose.contains(e)).then_some([remap[a] as i32,remap[b] as i32])
        }).collect();
        edges.extend(loose.into_iter().filter(|e|!self.edges.contains_key(e)).map(|(a,b)|[remap[a] as i32,remap[b] as i32]));
        DyntopoGeometry{vertices:verts,faces,edges,edits:self.edits,vertex_map:remap}
    }
}

fn volume(low:Cell,high:Cell)->u64{
    (0..3).fold(1u64,|n,i|n.saturating_mul((i64::from(high[i])-i64::from(low[i])+1).max(0) as u64))
}
fn cells(low:Cell,high:Cell)->impl Iterator<Item=Cell>{
    (low[0]..=high[0]).flat_map(move|x|(low[1]..=high[1]).flat_map(move|y|(low[2]..=high[2]).map(move|z|[x,y,z])))
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dyntopo_stroke_reuses_collapsed_vertex_slot_without_reusing_its_identity() {
        let points=[[0.,0.,0.],[1.,0.,0.],[0.,1.,0.],[1.,1.,0.]];
        let vertices=points.into_iter().map(|point|DyntopoVertex{point,mask:0.,hidden:false}).collect();
        let faces=[[0,1,2],[2,1,3]].into_iter().enumerate().map(|(source,verts)|DyntopoFace{
            verts,source,corners:[0,1,2],weights:[[1.,0.,0.],[0.,1.,0.],[0.,0.,1.]],hidden:false,
        }).collect();
        let mut mesh=DynamicTopology::new(vertices,faces,vec![[0,1],[1,2],[2,0],[1,3],[2,3]],vec![],2,1.);
        mesh.collapse_edge((0,1),None);
        mesh.split_edge((2,3),|_,_,_|{});
        let out=mesh.into_geometry();
        assert_eq!(out.vertex_map,[0,NONE,2,3,1]);
        assert_eq!(out.vertices.iter().map(|v|v.point).collect::<Vec<_>>(),[points[0],[0.5,1.,0.],points[2],points[3]]);
        assert!(out.faces.iter().all(|face|face.verts.contains(&1)));
    }
}
