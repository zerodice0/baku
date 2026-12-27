use super::{camera::Camera,tools::{self,Gesture,Tool},transport::{Detail,Scene}};
use ba_core::{bmesh::{EditSelection,Face,KnifeGesture,Mesh,attrs::{AttrElem,DomainAttr,EdgeDomainAttr}},dom::geom::bvh::TriBvh};
use ba_ui_rpc::bku2::H;
use egui::Pos2;
use glam::{Mat4,Vec2,Vec3,Vec4};
use serde_json::json;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Arc,Mutex};

fn pair(mut e: [usize; 2]) -> [usize; 2] { e.sort_unstable(); e }

fn indices(bytes: &[u8]) -> impl Iterator<Item = usize> + '_ {
    bytes.as_chunks::<4>().0.iter().map(|&n| u32::from_le_bytes(n) as usize)
}

struct Incidence {
    offsets:Vec<usize>,
    faces:Vec<usize>,
}

impl Incidence {
    fn new(count:usize)->Self {
        Self {offsets:vec![0;count+1],faces:Vec::new()}
    }
    fn count(&mut self,key:usize)->Option<()> {
        *self.offsets.get_mut(key+1)?+=1;
        Some(())
    }
    fn allocate(&mut self) {
        for i in 1..self.offsets.len() { self.offsets[i]+=self.offsets[i-1]; }
        self.faces.resize(self.offsets.last().copied().unwrap_or_default(),0);
    }
    fn push(&mut self,key:usize,face:usize) {
        let slot=&mut self.offsets[key];
        self.faces[*slot]=face;
        *slot+=1;
    }
    fn finish(&mut self) {
        self.offsets.rotate_right(1);
        self.offsets[0]=0;
    }
    fn faces(&self,key:usize)->&[usize] {
        &self.faces[self.offsets[key]..self.offsets[key+1]]
    }
}

pub(super) struct Index {
    edge_faces: Incidence,
    face_edges: Vec<usize>,
    vertex_faces: Incidence,
    offsets: Vec<usize>,
    surface:Mutex<Option<([H;3],Arc<KnifeSurface>)>>,
}

impl Index {
    pub fn new(detail: &Detail) -> Option<Self> {
        let offsets: Vec<_> = indices(&detail.columns[2]).collect();
        let edges = detail.columns[1].as_chunks::<8>().0;
        let by_pair: HashMap<_, _> = edges.iter().enumerate().map(|(i, &b)| (pair(edge(b)), i)).collect();
        let mut index = Self { edge_faces:Incidence::new(edges.len()),face_edges:Vec::with_capacity(detail.columns[3].len()/4),
            vertex_faces:Incidence::new(detail.columns[0].len()/12),offsets,surface:Mutex::default() };
        for ends in index.offsets.windows(2) {
            let corners = detail.columns[3].get(4*ends[0]..4*ends[1])?.as_chunks::<4>().0;
            for (&a, &b) in corners.iter().zip(corners.iter().cycle().skip(1)) {
                let [a,b] = [a,b].map(|n|u32::from_le_bytes(n) as usize);
                index.vertex_faces.count(a)?;
                let i=by_pair.get(&pair([a,b])).copied().unwrap_or(usize::MAX);
                if i!=usize::MAX {index.edge_faces.count(i)?;}
                index.face_edges.push(i);
            }
        }
        drop(by_pair);
        index.vertex_faces.allocate();
        index.edge_faces.allocate();
        for (face,ends) in index.offsets.windows(2).enumerate() {
            let corners=&detail.columns[3][4*ends[0]..4*ends[1]];
            for (vertex,&edge) in indices(corners).zip(&index.face_edges[ends[0]..ends[1]]) {
                index.vertex_faces.push(vertex,face);
                if edge!=usize::MAX {index.edge_faces.push(edge,face);}
            }
        }
        index.vertex_faces.finish();
        index.edge_faces.finish();
        Some(index)
    }

    fn surface(&self,d:&Detail)->Arc<KnifeSurface> {
        let key=[0,6,8].map(|i|d.object.columns[i].hash);
        let mut cache=self.surface.lock().unwrap();
        if let Some((_,surface))=cache.as_ref().filter(|(old,_)|*old==key) {return surface.clone();}
        let surface=Arc::new(KnifeSurface::build(d));
        *cache=Some((key,surface.clone()));
        surface
    }

    fn span(&self, f:usize) -> std::ops::Range<usize> { self.offsets[f]..self.offsets[f+1] }
    fn corners<'a>(&self,d:&'a Detail,f:usize)->impl Iterator<Item=usize>+'a {
        let span=self.span(f);
        indices(&d.columns[3][span.start*4..span.end*4])
    }

    fn ring(&self,seed:usize)->BTreeSet<usize> {
        let mut visited=HashSet::from([seed]);
        let mut faces=BTreeSet::new();
        let mut pending=vec![seed];
        while let Some(e)=pending.pop() {
            let links=self.edge_faces.faces(e);
            faces.extend(links);
            if links.len()>2 {continue;}
            for &f in links {
                let ring=&self.face_edges[self.span(f)];
                if ring.len()!=4 {continue;}
                let opposite=ring[(ring.iter().position(|&id|id==e).unwrap()+2)%4];
                if opposite!=usize::MAX && visited.insert(opposite) { pending.push(opposite); }
            }
        }
        faces
    }
}

fn edge(bytes:[u8;8])->[usize;2] {bytes.as_chunks::<4>().0.first_chunk::<2>().unwrap().map(|p|u32::from_le_bytes(p) as usize)}

#[derive(Clone,Copy)]
enum Domain { Vert, Edge, Face }
impl Domain {
    fn key(self)->&'static str {match self {Self::Vert=>"verts",Self::Edge=>"edges",Self::Face=>"faces"}}
}

pub(super) struct Mask {
    pub object:u64,
    pub faces:Vec<u32>,
    pub edges:Vec<u32>,
    pub points:Vec<u32>,
}

#[repr(C)]
#[derive(Clone,Copy,bytemuck::Pod,bytemuck::Zeroable)]
pub(super) struct Dot {
    position:[f32;3],
    selected:u32,
}

pub(super) struct Patch {
    pub mask:Arc<Mask>,
    pub vertices:Vec<[f32;3]>,
    pub face_end:u32,
    pub dots:[Vec<Dot>;2],
}

pub(super) type Draft=Vec<Patch>;

impl Patch {
    fn new(mask:Arc<Mask>,mesh:&Mesh,world:Mat4,state:Option<&EditSelection>)->Option<Self> {
        let owned;
        let state=if let Some(state)=state {state} else {
            owned=EditSelection::from_mesh(mesh);
            &owned
        };
        let set=|flags:&[i32],i:usize|flags.get(i).is_some_and(|&flag|flag!=0);
        let mut dots=[Vec::with_capacity(mesh.positions.len()),Vec::with_capacity(mesh.faces.len())];
        dots[0].extend(mesh.positions.iter().enumerate().filter(|&(i,_)|!set(&state.hidden[0],i))
            .map(|(i,&p)|Dot {position:world.transform_point3(p).to_array(),selected:u32::from(set(&state.flags[0],i))}));
        let mut vertices=Vec::with_capacity(mesh.edges.len()*2+mesh.faces.len()*6);
        let mut scratch=Vec::new();
        for (i,face) in mesh.faces.iter().enumerate() {
            if set(&state.hidden[2],i) {continue;}
            if !face.corners.is_empty() {
                let center=face.corners.iter().fold(Vec3::ZERO,|p,c|p+mesh.positions[c.vertex])/face.corners.len() as f32;
                dots[1].push(Dot {position:world.transform_point3(center).to_array(),selected:u32::from(set(&state.flags[2],i))});
            }
            let point=|i:usize|mesh.positions[face.corners[i].vertex].to_array();
            ba_blend::triangulate::triangles(face.corners.len(),point,&mut scratch).ok()?;
            vertices.extend(scratch.iter().flatten().map(|&i|world.transform_point3(Vec3::from_array(point(i))).to_array()));
        }
        let face_end=u32::try_from(vertices.len()).ok()?;
        for (i,&edge) in mesh.edges.iter().enumerate() {
            if set(&state.hidden[1],i) {continue;}
            vertices.extend(edge.map(|v|world.transform_point3(mesh.positions[v]).to_array()));
        }
        Some(Self {mask,vertices,face_end,dots})
    }
}

pub(super) struct Cage {
    mesh: Mesh,
    domain: Domain,
    selection: Vec<usize>,
    world: Mat4,
    mask: Arc<Mask>,
    slide_axis: Option<[Pos2;2]>,
}

impl Cage {
    pub fn new(d:&Detail,index:&Index,tool:Tool,camera:Camera,start:Pos2)->Option<Self> {
        let selected=|col:usize|d.columns[col].iter().enumerate().filter_map(|(i,&flag)|(flag&3==1).then_some(i));
        let edge_values=d.columns[1].as_chunks::<8>().0;
        let world=Mat4::from_cols_array(&d.object.world);
        let mut slide_axis=None;
        let (domain,selected,patch):(Domain,_,BTreeSet<usize>)=match tool {
            Tool::Loop=>{
                let i=tools::nearest_edge(d,camera,start)?;
                let [a,b]=edge(edge_values[i]).map(|v|tools::position(&d.columns[0],v).and_then(|p|camera.project(world.transform_point3(p))));
                slide_axis=Some([a?,b?]);
                (Domain::Edge,vec![i],index.ring(i))
            }
            Tool::Bevel=>{
                let edges:Vec<_>=selected(5).collect();
                let patch=edges.iter().flat_map(|&e|edge(edge_values[e])).flat_map(|v|index.vertex_faces.faces(v).iter().copied()).collect();
                (Domain::Edge,edges,patch)
            }
            Tool::Inset|Tool::Extrude=>{
                let faces:Vec<_>=selected(6).collect();
                if !faces.is_empty() {
                    let patch=faces.iter().flat_map(|&f|index.corners(d,f)).flat_map(|v|index.vertex_faces.faces(v).iter().copied()).collect();
                    (Domain::Face,faces,patch)
                } else if tool==Tool::Extrude {
                    let edges:Vec<_>=selected(5).collect();
                    if edges.is_empty() {
                        let verts:Vec<_>=selected(4).collect();
                        let patch=verts.iter().flat_map(|&v|index.vertex_faces.faces(v).iter().copied()).collect();
                        (Domain::Vert,verts,patch)
                    } else {
                        let patch=edges.iter().flat_map(|&e|index.edge_faces.faces(e).iter().copied()).collect();
                        (Domain::Edge,edges,patch)
                    }
                } else {return None;}
            }
            _=>return None,
        };
        if selected.is_empty() {return None;}
        let (mesh,selection,mask)=patch_mesh(d,index,&patch,domain,&selected)?;
        Some(Self {mesh,domain,selection,world,mask:Arc::new(mask),slide_axis})
    }

    pub fn slide(&self,gesture:&Gesture)->f32 {
        let Some([a,b])=self.slide_axis else {return 0.0;};
        let axis=b-a;
        (2.0*(gesture.end-gesture.start).dot(axis)/axis.length_sq().max(f32::EPSILON)).clamp(-1.0,1.0)
    }

    pub fn preview(&self,gesture:&Gesture,camera:Camera)->Option<Patch> {
        let mut op=match gesture.tool {
            Tool::Bevel|Tool::Inset=>{
                let distance=gesture.distance(camera);
                if distance==0.0 {return None;}
                if gesture.tool==Tool::Bevel {json!({"op":"bevel","offset":distance,"segments":1,"clamp_overlap":false,"loop_slide":true})}
                else {json!({"op":"inset","thickness":distance,"individual":false})}
            }
            Tool::Extrude=>{
                let offset=self.world.inverse().transform_vector3(gesture.preview(camera).w_axis.truncate());
                if offset==Vec3::ZERO {return None;}
                json!({"op":"extrude","offset":offset.to_array(),"individual":false})
            }
            Tool::Loop=>json!({"op":"loop_cut","cuts":1,"smoothness":0,"smooth_falloff":"INVERSE_SQUARE","use_smooth_even":true,"slide":self.slide(gesture)}),
            _=>return None,
        };
        op["selection"]=json!({(self.domain.key()):&self.selection});
        let result=self.mesh.clone().apply_owned(&[op]).ok()?;
        Patch::new(self.mask.clone(),&result,self.world,None)
    }
}

fn patch_mesh(d:&Detail,index:&Index,patch:&BTreeSet<usize>,domain:Domain,selected:&[usize])->Option<(Mesh,Vec<usize>,Mask)> {
    let edge_values=d.columns[1].as_chunks::<8>().0;
    let mut included_edges=BTreeSet::new();
    let mut included_verts=BTreeSet::new();
    for &f in patch {
        included_verts.extend(index.corners(d,f));
        included_edges.extend(index.face_edges[index.span(f)].iter().copied().filter(|&e|e!=usize::MAX));
    }
    match domain {
        Domain::Edge=>included_edges.extend(selected.iter().copied()),
        Domain::Vert=>included_verts.extend(selected.iter().copied()),
        Domain::Face=>{}
    }
    for &e in &included_edges {included_verts.extend(edge(edge_values[e]));}
    let local:HashMap<_,_>=included_verts.iter().enumerate().map(|(i,&v)|(v,i)).collect();
    let mut mesh=Mesh {
        positions:included_verts.iter().map(|&v|tools::position(&d.columns[0],v)).collect::<Option<Vec<_>>>()?,
        edges:included_edges.iter().map(|&e|edge(edge_values[e]).map(|v|local[&v])).collect(),
        faces:patch.iter().map(|&f|Face::new(index.corners(d,f).map(|v|local[&v]))).collect(),
        ..Mesh::default()
    };
    let mapped=match domain {Domain::Vert=>&included_verts,Domain::Edge=>&included_edges,Domain::Face=>patch};
    let mut carry=mapped.iter().enumerate().peekable();
    let selection=selected.iter().map(|&id| {
        while carry.peek().is_some_and(|&(_, &value)|value<id) {carry.next();}
        let (i,value)=carry.next()?;
        (*value==id).then_some(i)
    }).collect::<Option<Vec<_>>>()?;
    let hidden=|col:usize,id:usize|d.columns[col].get(id).is_some_and(|f|f&2!=0);
    for (col,ids,attrs,name) in [(4,&included_verts,&mut mesh.attrs.point_attrs,".hide_vert"),
        (6,patch,&mut mesh.attrs.face_attrs,".hide_poly")] {
        if ids.iter().any(|&id|hidden(col,id)) {
            attrs.push(DomainAttr {name:name.into(),data_type:0,values:ids.iter().map(|&id|AttrElem::Bool(hidden(col,id))).collect()});
        }
    }
    if included_edges.iter().any(|&id|hidden(5,id)) {
        mesh.attrs.edge_attrs.push(EdgeDomainAttr {name:".hide_edge".into(),data_type:0,default:AttrElem::Bool(false),
            values:included_edges.iter().zip(&mesh.edges).filter_map(|(&id,&edge)|hidden(5,id).then_some((pair(edge),AttrElem::Bool(true)))).collect()});
    }
    let mask=Mask {object:d.object.id,faces:patch.iter().map(|&i|i as u32).collect(),
        edges:included_edges.into_iter().map(|i|i as u32).collect(),points:included_verts.into_iter().map(|i|i as u32).collect()};
    Some((mesh,selection,mask))
}

struct KnifeSurface {bvh:TriBvh,faces:Vec<usize>}

impl KnifeSurface {
    fn build(d:&Detail)->Self {
        let mut tris=Vec::new();
        let mut faces=Vec::new();
        for triangle in d.columns[8].as_chunks::<16>().0 {
            let [a,b,c,f]=triangle.as_chunks::<4>().0.first_chunk::<4>().unwrap().map(u32::from_le_bytes);
            if d.columns[6].get(f as usize).is_some_and(|flag|flag&2!=0) {continue;}
            tris.push([a,b,c]);
            faces.push(f as usize);
        }
        let xyz:Vec<[f64;3]>=d.columns[0].as_chunks::<12>().0.iter().take(if tris.is_empty(){0}else{usize::MAX}).map(|p|
            p.as_chunks::<4>().0.first_chunk::<3>().unwrap().map(|p|f64::from(f32::from_le_bytes(p)))).collect();
        Self {bvh:TriBvh::build(&xyz,&tris),faces}
    }
}

struct KnifeTarget<'a> {
    detail:&'a Detail,
    index:&'a Index,
    surface:Arc<KnifeSurface>,
    world:Mat4,
    inverse:Mat4,
    projection:Mat4,
}

impl<'a> KnifeTarget<'a> {
    fn new(detail:&'a Detail,camera:Camera)->Option<Self> {
        let index=detail.edit_index()?;
        let world=Mat4::from_cols_array(&detail.object.world);
        let inverse=world.inverse();
        if !inverse.is_finite() {return None;}
        let surface=index.surface(detail);
        if surface.bvh.is_empty() {return None;}
        Some(Self {detail,index,surface,world,inverse,projection:camera.vp*world})
    }

    fn hit(&self,origin:Vec3,dir:Vec3,limit:f32,accept:impl Fn(usize)->bool)->Option<(f32,usize)> {
        let origin=self.inverse.transform_point3(origin);
        let local=self.inverse.transform_vector3(dir);
        let scale=local.length();
        if scale==0.0 {return None;}
        let hit=self.surface.bvh.raycast_where(origin.to_array().map(f64::from),(local/scale).to_array().map(f64::from),
            f64::from(limit)*f64::from(scale),|tri|accept(self.surface.faces[tri as usize]))?;
        Some(((hit.t/f64::from(scale)) as f32,self.surface.faces[hit.triangle as usize]))
    }

    fn clip(&self,p:Vec3)->Vec4 {self.projection*p.extend(1.0)}

    fn project(&self,camera:Camera,p:Vec3)->Vec2 {screen(camera,self.clip(p))}

    fn snap(&self,camera:Camera,face:usize,p:Vec2,midpoint:bool,axis:Option<[Vec2;2]>)->Vec2 {
        let span=self.index.span(face);
        let row=self.detail.columns[3][4*span.start..4*span.end].as_chunks::<4>().0;
        let mut best=100.0;
        let mut nearest=p;
        for (&a,&b) in row.iter().zip(row.iter().cycle().skip(1)) {
            let [Some(a),Some(b)]=[a,b].map(|id|tools::position(&self.detail.columns[0],u32::from_le_bytes(id) as usize)) else {continue;};
            let [s,t]=[a,b].map(|p|self.project(camera,p));
            let edge=t-s;
            if edge.length_squared()==0.0 {continue;}
            let t_edge=if let Some([origin,dir])=axis {
                let denominator=dir.perp_dot(edge);
                if denominator.abs()<=f32::EPSILON {continue;}
                (s-origin).perp_dot(dir)/denominator
            } else {((p-s).dot(edge)/edge.length_squared()).clamp(0.0,1.0)};
            if !(0.0..=1.0).contains(&t_edge) {continue;}
            let q=s+edge*t_edge;
            let score=p.distance_squared(q);
            if score<best {
                best=score;
                let q=if midpoint {self.project(camera,a.lerp(b,0.5))} else {q};
                nearest=[(s,a),(t,b)].into_iter().filter(|&(s,p)|s.distance_squared(q)<81.0 && visible_clip(self.clip(p))
                    && axis.is_none_or(|[origin,dir]|(s-origin).perp_dot(dir).abs()<=0.5))
                    .min_by(|(s,_),(t,_)|s.distance_squared(q).total_cmp(&t.distance_squared(q))).map_or(q,|(s,_)|s);
            }
        }
        nearest
    }

    fn affected(&self,camera:Camera,path:&[Vec2])->BTreeSet<usize> {
        let mut affected=BTreeSet::new();
        for line in path.windows(2) {
            let [a,b]=[line[0],line[1]];
            let lo=a.min(b);let hi=a.max(b);
            let overlaps=|points:&[Vec3]| {
                let mut lower=Vec2::splat(f32::INFINITY);
                let mut upper=Vec2::splat(f32::NEG_INFINITY);
                for &p in points {
                    let q=self.clip(p);
                    if q.w<=0.0 {return true;}
                    let p=screen(camera,q);
                    lower=lower.min(p);upper=upper.max(p);
                }
                (lo-upper).max_element()<=0.0&&(lower-hi).max_element()<=0.0
            };
            self.surface.bvh.visit_bounds(|min,max| {
                let bounds:[Vec3;8]=std::array::from_fn(|bits|Vec3::from_array(
                    std::array::from_fn(|i|if bits&(1<<i)==0 {min[i] as f32} else {max[i] as f32})));
                overlaps(&bounds)
            },|triangle,points| {
                if overlaps(&(*points).map(|p|Vec3::from_array(p.map(|v|v as f32)))) {
                    affected.insert(self.surface.faces[triangle as usize]);
                }
            });
        }
        let index=self.index;
        let neighbors:BTreeSet<_>=affected.iter().flat_map(|&f|index.face_edges[index.span(f)].iter().copied())
            .filter(|&e|e!=usize::MAX).flat_map(|e|index.edge_faces.faces(e).iter().copied()).collect();
        affected.extend(neighbors);
        affected
    }
}

fn screen(camera:Camera,q:Vec4)->Vec2 {
    let p=q.truncate()/q.w;
    Vec2::new(camera.rect.center().x+p.x*camera.rect.width()*0.5,camera.rect.center().y-p.y*camera.rect.height()*0.5)
}

fn visible_clip(q:Vec4)->bool {q.is_finite()&&q.w>0.0&&q.z>=0.0&&q.z<=q.w}

fn knife_ray(camera:Camera,p:Vec2)->(Vec3,Vec3,f32) {
    let p=Pos2::new(p.x,p.y);
    let start=camera.unproject(p,0.0);
    let delta=camera.unproject(p,1.0)-start;
    (start,delta.normalize_or_zero(),delta.length())
}

pub(super) fn knife_draft(scene:&Scene,gesture:&Gesture,camera:Camera)->Option<Draft> {
    let input=gesture.knife.paths.iter().filter(|path|path.len()>1);
    if input.clone().next().is_none() {return None;}
    let targets:Vec<_>=scene.details.iter().filter_map(|detail|KnifeTarget::new(detail,camera)).collect();
    if targets.is_empty() {return None;}
    let snap=|p:Vec2,midpoint:bool,axis:Option<[Vec2;2]>| {
        let (origin,dir,mut limit)=knife_ray(camera,p);
        let mut hit=None;
        for target in &targets {
            if let Some((depth,face))=target.hit(origin,dir,limit,|_|true) {
                limit=depth;
                hit=Some((target,face));
            }
        }
        hit.map_or(p,|(target,face)|target.snap(camera,face,p,midpoint,axis))
    };
    let mut paths=Vec::new();
    let mut midpoints=Vec::new();
    let step=30.0f32.to_radians();
    for path in input {
        let mut points:Vec<Vec2>=Vec::with_capacity(path.len());
        for point in path {
            let [x,y]=camera.region(point.pos);
            let mut p=Vec2::new(camera.rect.left()+x as f32,camera.rect.bottom()-y as f32);
            let mut axis=None;
            if gesture.knife.angle!=0 && let Some(&origin)=points.last() {
                let delta=p-origin;
                let base=match gesture.knife.angle {
                    1=>Some(0.),
                    2 if points.len()>1=>Some((origin-points[points.len()-2]).to_angle()),
                    _=>None,
                };
                if delta!=Vec2::ZERO && let Some(base)=base {
                    let dir=Vec2::from_angle(base+((delta.to_angle()-base)/step).round()*step);
                    p=origin+dir*delta.length();
                    axis=Some([origin,dir]);
                }
            }
            points.push(if point.bypass {p}else{snap(p,point.midpoint,axis)});
        }
        paths.push(points);
        midpoints.push(path.iter().map(|p|p.midpoint).collect());
    }
    let mut draft=Vec::new();
    for target in &targets {
        let affected=paths.iter().flat_map(|path|target.affected(camera,path)).collect::<BTreeSet<_>>();
        if affected.is_empty() {continue;}
        let (mut mesh,_,mask)=patch_mesh(target.detail,target.index,&affected,Domain::Face,&[])?;
        let mut state=EditSelection::from_mesh(&mesh);
        let visible=|p:Vec3,xy:Vec2,skip:&dyn Fn(usize)->bool| {
            if !visible_clip(target.clip(p)) {return false;}
            if gesture.xray {return true;}
            let (origin,dir,_)=knife_ray(camera,xy);
            let t=(target.world.transform_point3(p)-origin).dot(dir);
            let margin=32.0*f32::EPSILON*t.abs().max(1.0);
            t>margin && !targets.iter().any(|other|other.hit(origin,dir,t-margin,|face|
                !std::ptr::eq(other,target) || mask.faces.binary_search(&(face as u32)).map_or(true,|i|!skip(i))
            ).is_some())
        };
        let changed=mesh.knife_cut(&mut state,KnifeGesture {paths:&paths,midpoint_flags:Some(&midpoints),
            coordinates:None,only_selected:false,tag_inside:false,select_mode:scene.select_mode,
            project:|p|target.project(camera,p),
            ray:|xy| {
                let (o,d,_)=knife_ray(camera,xy);
                (target.inverse.transform_point3(o),target.inverse.transform_vector3(d))
            },visible}).ok()?;
        if changed {draft.push(Patch::new(Arc::new(mask),&mesh,target.world,Some(&state))?);}
    }
    (!draft.is_empty()).then_some(draft)
}
