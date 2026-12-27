use glam::Vec3;
use rayon::prelude::*;
use std::collections::HashSet;
use std::ops::Range;

pub struct Faces<'a> {
    pub offsets: &'a [i32],
    pub verts: &'a [i32],
}

impl Faces<'_> {
    pub fn len(&self) -> usize { self.offsets.len().saturating_sub(1) }

    pub fn corners(&self, face: usize) -> Range<usize> {
        self.offsets[face] as usize..self.offsets[face + 1] as usize
    }

    pub fn vertices(&self, face: usize) -> &[i32] { &self.verts[self.corners(face)] }
}

pub(super) struct Groups {
    offsets: Vec<usize>,
    indices: Vec<usize>,
}

impl Groups {
    pub(super) fn with_extra_neighbors(&self,extra:&[usize])->Self {
        let mut offsets=Vec::with_capacity(extra.len()+1);
        let mut indices=Vec::with_capacity(self.indices.len()+extra.iter().filter(|&&v|v!=usize::MAX).count());
        for (v,&next) in extra.iter().enumerate(){
            offsets.push(indices.len());
            indices.extend_from_slice(self.get(v));
            if next!=usize::MAX{indices.push(next);}
        }
        offsets.push(indices.len());
        Self{offsets,indices}
    }

    fn by_corner(faces: &Faces<'_>, keys: &[i32], count: usize) -> Self {
        let mut offsets = vec![0; count + 1];
        for &key in keys { offsets[key as usize + 1] += 1; }
        for i in 0..count { offsets[i + 1] += offsets[i]; }
        let mut indices = vec![0; keys.len()];
        for face in (0..faces.len()).rev() {
            for &key in &keys[faces.corners(face)] {
                let cursor = &mut offsets[key as usize + 1];
                *cursor -= 1;
                indices[*cursor] = face;
            }
        }
        offsets.copy_within(1.., 0);
        offsets[count] = keys.len();
        Self { offsets, indices }
    }
    pub(super) fn from_rows(count: usize, mut fill: impl FnMut(usize, &mut Vec<usize>)) -> Self {
        let mut offsets = Vec::with_capacity(count + 1);
        let mut indices = Vec::new();
        for i in 0..count {
            offsets.push(indices.len());
            fill(i, &mut indices);
        }
        offsets.push(indices.len());
        Self { offsets, indices }
    }

    pub(super) fn from_pairs<I:Iterator<Item=(usize,usize)>>(count:usize, pairs:impl Fn()->I)->Self {
        let mut offsets=vec![0;count+1];
        for (key,_) in pairs(){offsets[key+1]+=1;}
        for i in 0..count {offsets[i+1]+=offsets[i];}
        let mut indices=vec![0;offsets[count]];
        let mut cursor=offsets[..count].to_vec();
        for (key,id) in pairs(){
            indices[cursor[key]]=id;
            cursor[key]+=1;
        }
        Self{offsets,indices}
    }

    pub(super) fn get(&self, i: usize) -> &[usize] {
        &self.indices[self.offsets[i]..self.offsets[i + 1]]
    }
}

pub fn edit_face_sets(faces:Faces<'_>,points:usize,sets:&[i32],hidden:&[i32],active:i32,grow:bool,all:bool)->Vec<i32> {
    edit_face_sets_impl(faces, points, sets, hidden, active, grow, all, None)
}

pub(super) fn edit_face_sets_impl(
    faces: Faces<'_>, points: usize, sets: &[i32], hidden: &[i32], active: i32, grow: bool, all: bool,
    incident: Option<(&[u32], &[u32])>,
) -> Vec<i32> {
    if grow {
        let touches_active = if let Some((offsets, ids)) = incident {
            offsets.par_windows(2).with_min_len(4096)
                .map(|w| ids[w[0] as usize..w[1] as usize].iter().any(|&f| sets[f as usize] == active))
                .collect()
        } else {
            let mut marked = vec![false; points];
            for (f, &set) in sets.iter().enumerate() {
                if set == active {
                    for &v in faces.vertices(f) { marked[v as usize] = true; }
                }
            }
            marked
        };
        return sets.par_iter().with_min_len(4096).enumerate().map(|(f,&set)|{
            if set != active && (all || hidden.get(f).copied().unwrap_or(0) == 0)
                && faces.vertices(f).iter().any(|&v| touches_active[v as usize]) { active } else { set }
        }).collect();
    }
    let mut last_other=vec![active;points];
    for (face,&set) in sets.iter().enumerate() {
        if set!=active {
            for &v in faces.vertices(face) {last_other[v as usize]=set;}
        }
    }
    sets.par_iter().with_min_len(4096).enumerate().map(|(f,&set)| {
        if (!all && hidden.get(f).copied().unwrap_or(0)!=0) || set!=active{return set;}
        faces.vertices(f).iter().rev().map(|&v|last_other[v as usize]).find(|&other|other!=active).unwrap_or(set)
    }).collect()
}

pub fn boundary_mask(
    faces: Faces<'_>, edges: &[[i32;2]], corner_edges: &[i32], hide_face: &[i32],
    sets: Option<&[i32]>, mesh_boundary: bool, steps: usize, result: &mut [f32],
) {
    boundary_mask_for_topology(faces, edges, corner_edges, hide_face, sets, mesh_boundary,
        steps, false, result);
}

pub(super) fn boundary_mask_for_topology(
    faces: Faces<'_>, edges: &[[i32;2]], corner_edges: &[i32], hide_face: &[i32],
    sets: Option<&[i32]>, mesh_boundary: bool, steps: usize, bmesh: bool, result: &mut [f32],
) {
    let mut initial = vec![false;result.len()];
    let mut queue = Vec::new();
    let adjacent = (steps>1).then(||visible_neighbors(&faces,result.len(),hide_face));
    if mesh_boundary {
        let mut counts=vec![0_u8;edges.len()];
        for &e in corner_edges {
            let n=&mut counts[e as usize];
            *n=(*n+1).min(2);
        }
        for (&[a,b],count) in edges.iter().zip(counts) {
            if count == 1 || (count == 0 && !bmesh) {
                initial[a as usize]=true; initial[b as usize]=true;
            }
        }
        for (f,&hidden) in hide_face.iter().enumerate() {
            if hidden!=0 {
                for &v in faces.vertices(f) {initial[v as usize]=true;}
            }
        }
        boundary_propagate(&initial,adjacent.as_ref(),steps,result,&mut queue);
    }
    if let Some(sets)=sets {
        initial.fill(false);
        let mut first=vec![-1;result.len()];
        for (f,&set) in sets.iter().enumerate() {
            for &v in faces.vertices(f) {
                let v=v as usize;
                if first[v]==-1 {first[v]=set;}
                else if first[v]!=set {initial[v]=true;}
            }
        }
        boundary_propagate(&initial,adjacent.as_ref(),steps,result,&mut queue);
    }
}

fn boundary_propagate(initial:&[bool],neighbors:Option<&Groups>,steps:usize,result:&mut [f32],queue:&mut Vec<usize>) {
    queue.clear();
    for (i,&seed) in initial.iter().enumerate() {
        if seed { result[i]=1.; queue.push(i); }
    }
    let Some(neighbors)=neighbors else {return;};
    let mut seen=initial.to_vec();
    let mut start=0;
    for depth in 1..steps {
        let end=queue.len();
        if start==end {break;}
        let p=1.-(depth as f32/steps as f32);
        let retain=1.-p*p;
        for i in start..end {
            for &v in neighbors.get(queue[i]) {
                if seen[v] {continue;}
                seen[v]=true;
                result[v]=1.-(1.-result[v])*retain;
                queue.push(v);
            }
        }
        start=end;
    }
}

fn connected_neighbors(faces:&Faces<'_>,incident:&Groups,hidden:&[i32],vertex:usize,mut visit:impl FnMut(usize)) {
    visit_connected_neighbors(faces, incident.get(vertex).iter().copied(), hidden, vertex, &mut visit);
}

fn visit_connected_neighbors(
    faces: &Faces<'_>, incident: impl Iterator<Item = usize>, hidden: &[i32], vertex: usize, mut visit: impl FnMut(usize),
) {
    for f in incident {
        if hidden.get(f).is_some_and(|&h|h!=0){continue;}
        let verts=faces.vertices(f);
        let c=verts.iter().position(|&v|v as usize==vertex).unwrap();
        visit(verts[if c==0 {verts.len()-1}else{c-1}] as usize);
        visit(verts[if c+1==verts.len(){0}else{c+1}] as usize);
    }
}

pub(super) fn visible_neighbors(faces: &Faces<'_>, count: usize, hidden_faces: &[i32]) -> Groups {
    let incident = Groups::by_corner(faces, faces.verts, count);
    let mut offsets = Vec::with_capacity(count + 1);
    let mut indices = Vec::with_capacity(faces.verts.len());
    let mut seen = vec![usize::MAX; count];
    for vertex in 0..count {
        offsets.push(indices.len());
        connected_neighbors(faces,&incident,hidden_faces,vertex,|n|{
            if seen[n]!=vertex {
                seen[n]=vertex;
                indices.push(n);
            }
        });
    }
    offsets.push(indices.len());
    Groups { offsets, indices }
}

pub(super) fn smooth_neighbors(faces:Faces<'_>,count:usize,edges:&[[i32;2]],face_tris:&[usize])->Groups {
    let edge_key=|a:i32,b:i32| (a.min(b),a.max(b));
    let mut counts=std::collections::HashMap::with_capacity(edges.len());
    for &[a,b] in edges {counts.insert(edge_key(a,b),0_u8);}
    for face in 0..faces.len() {
        let points=faces.vertices(face);
        for (&a,&b) in points.iter().zip(points.iter().cycle().skip(1)) {
            let c=counts.entry(edge_key(a,b)).or_default();
            *c=(*c+1).min(2);
        }
    }
    counts.retain(|_,n|*n<2);
    let mut boundary=vec![false;count];
    for &(a,b) in counts.keys() {boundary[a as usize]=true;boundary[b as usize]=true;}
    let hidden:Vec<_>=face_tris.windows(2).map(|w|i32::from(w[0]==w[1])).collect();
    let mut neighbors=visible_neighbors(&faces,count,&hidden);
    let mut end=0;
    for (v,boundary) in boundary.into_iter().enumerate() {
        let start=neighbors.offsets[v];
        let last=neighbors.offsets[v+1];
        neighbors.offsets[v]=end;
        if boundary && last-start==2 {continue;}
        for i in start..last {
            let n=neighbors.indices[i];
            if boundary && !counts.contains_key(&edge_key(v as i32,n as i32)) {continue;}
            neighbors.indices[end]=n;
            end+=1;
        }
    }
    neighbors.offsets[count]=end;
    neighbors.indices.truncate(end);
    neighbors
}

pub fn color_mask(
    faces:Faces<'_>, colors:&[[f32;4]], hidden_face:&[i32], hidden:&[i32], seed:usize,
    threshold:f32, contiguous:bool, invert:bool, preserve:bool, mask:&mut [f32],
) {
    let color=|i|glam::Vec4::from(colors.get(i).copied().unwrap_or([1.;4])).truncate();
    let source=color(seed);
    let delta=|i|color(i).distance(source)/3.0_f32.sqrt();
    let from_distance=|d:f32|{
        let t=if d<threshold-0.25{1.}else if d>=threshold{0.}else{(threshold-d)/0.25};
        if invert {1.-t}else{t}
    };
    let save=|mask:&mut f32,new:f32|{
        *mask=if !preserve{new}else if invert{mask.min(new)}else{mask.max(new)};
    };
    if !contiguous {
        for (i,(m,&hide)) in mask.iter_mut().zip(hidden).enumerate() {
            if hide==0 {save(m,from_distance(delta(i)));}
        }
        return;
    }
    let neighbors=visible_neighbors(&faces,mask.len(),hidden_face);
    let mut new=vec![if invert{1.}else{0.};mask.len()];
    let mut queued=vec![false;mask.len()];
    let mut queue=vec![seed];
    let mut i=0;
    while i<queue.len() {
        for &v in neighbors.get(queue[i]) {
            if queued[v] || hidden[v]!=0 {continue;}
            queued[v]=true;
            let d=delta(v);
            new[v]=from_distance(d);
            if d<=threshold {queue.push(v);}
        }
        i+=1;
    }
    for ((m,&hide),v) in mask.iter_mut().zip(hidden).zip(new) {
        if hide==0 { save(m,v); }
    }
}

pub fn mix_mask_value(before:f32,generated:f32,mode:&str,strength:f32)->f32 {
    let target=match mode {
        "MULTIPLY"=>before*generated,
        "DIVIDE"=>if generated>0.00001{before/generated}else{0.},
        "ADD"=>before+generated,
        "SUBTRACT"=>before-generated,
        _=>generated,
    }.clamp(0.,1.);
    before+(target-before)*strength
}

pub fn cavity_mask(
    faces: Faces<'_>, positions:&[[f32;3]], normals:&[[f32;3]], hide_face:&[i32],
    hidden:&[i32], blur:usize, contrast:f32, invert:bool, remap:impl Fn(f32)->f32,
) -> Vec<f32> {
    let neighbors=visible_neighbors(&faces,positions.len(),hide_face);
    let mut visited=vec![usize::MAX;positions.len()];
    let mut queue=Vec::new();
    let mut out=vec![0.;positions.len()];
    for (start,mask) in out.iter_mut().enumerate() {
        if hidden[start]!=0 {continue;}
        queue.clear();
        queue.push(start);
        visited[start]=start;
        let pos=Vec3::from(positions[start]);
        let mut sum=Vec3::ZERO;
        let mut distance=0.;
        let mut n=Vec3::ZERO;
        let mut i=0;
        let mut inner=Vec3::ZERO;
        let mut inner_count=0;
        for depth in 0..=blur+1 {
            let end=queue.len();
            if i==end {break;}
            while i<end {
                let v=queue[i];
                let p=Vec3::from(positions[v]);
                sum+=p;
                distance+=p.distance(pos);
                if depth<=blur {
                    n+=Vec3::from(normals[v]);
                    for &neighbor in neighbors.get(v) {
                        if visited[neighbor]!=start {
                            visited[neighbor]=start;
                            queue.push(neighbor);
                        }
                    }
                }
                i+=1;
            }
            if depth<=blur {inner=sum;inner_count=end;}
        }
        let n=n.try_normalize().unwrap_or(Vec3::from(normals[start]));
        let d=distance/queue.len() as f32;
        let v=sum/queue.len() as f32-inner/inner_count as f32;
        let f=if d==0.{0.}else{v.dot(n)/d};
        let t=(f.abs()*contrast*50.*f.signum()*0.5+0.5).clamp(0.,1.);
        let color=remap(t);
        *mask=if invert {color}else{1.-color};
    }
    out
}

fn filtered_mask_value(mask:&[f32],kind:&str,i:usize,ns:&[usize])->f32 {
    let base=mask[i];
    match kind {
        "GROW"=>ns.iter().fold(base,|a,&n|a.max(mask[n])),
        "SHRINK"=>ns.iter().fold(base,|a,&n|a.min(mask[n])),
        _=>{
            let average=if ns.is_empty(){0.}else{
                let factor=(ns.len() as f32).recip();
                ns.iter().map(|&n|mask[n]*factor).sum()
            };
            if kind=="SHARPEN" {
                (base+if base>0.5{0.05}else{-0.05}+(average-base)*0.5).clamp(0.,1.)
            }else{average}
        }
    }
}

pub fn filter_mask(faces: Faces<'_>, hidden_face: &[i32], hidden_vert: &[i32], mask: &mut Vec<f32>, kind: &str, steps: usize) {
    filter_mask_impl(faces, hidden_face, hidden_vert, mask, kind, steps, None)
}

pub(super) fn filter_mask_impl(
    faces: Faces<'_>, hidden_face: &[i32], hidden_vert: &[i32], mask: &mut Vec<f32>, kind: &str, steps: usize,
    cached: Option<(&[u32], &[u32])>,
) {
    if matches!(kind, "CONTRAST_INCREASE" | "CONTRAST_DECREASE") {
        let contrast = if kind == "CONTRAST_INCREASE" { 0.1 } else { -0.1 };
        let gain = if contrast > 0. { 1. / (1. - contrast) } else { 1. - contrast };
        let offset = gain * (-contrast * 0.5);
        if hidden_vert.is_empty() {
            mask.par_iter_mut().with_min_len(4096).for_each(|v| {
                for _ in 0..steps { *v = (gain * *v + offset).clamp(0., 1.); }
            });
        } else {
            mask.par_iter_mut().with_min_len(4096).zip(hidden_vert).for_each(|(v, &hidden)| {
                if hidden == 0 {
                    for _ in 0..steps { *v = (gain * *v + offset).clamp(0., 1.); }
                }
            });
        }
        return;
    }
    let mut next=vec![0.;mask.len()];
    if steps==1 {
        let incident = cached.is_none().then(|| Groups::by_corner(&faces, faces.verts, mask.len()));
        next.par_chunks_mut(4096).enumerate().for_each_init(Vec::new,|ns,(chunk,rows)|{
            for (local,v) in rows.iter_mut().enumerate() {
                let i=chunk*4096+local;
                if hidden_vert.get(i).copied().unwrap_or(0) != 0 { *v=mask[i]; continue; }
                ns.clear();
                let add = |n| { if !ns.contains(&n) { ns.push(n); } };
                if let Some((offsets, ids)) = cached {
                    let connected = ids[offsets[i] as usize..offsets[i + 1] as usize].iter().map(|&f| f as usize);
                    visit_connected_neighbors(&faces, connected, hidden_face, i, add);
                } else {
                    connected_neighbors(&faces, incident.as_ref().unwrap(), hidden_face, i, add);
                }
                *v=filtered_mask_value(mask,kind,i,ns);
            }
        });
        *mask=next;
        return;
    }
    let neighbors=visible_neighbors(&faces,mask.len(),hidden_face);
    for _ in 0..steps {
        next.par_iter_mut().with_min_len(4096).enumerate().for_each(|(i,v)|{
            *v=if hidden_vert.get(i).copied().unwrap_or(0)!=0{mask[i]}else{filtered_mask_value(mask,kind,i,neighbors.get(i))};
        });
        std::mem::swap(mask,&mut next);
    }
}

pub fn filter_visibility(faces: Faces<'_>, hidden_face: &mut [i32], hidden_vert: &mut Vec<i32>, grow: bool, iterations: usize) {
    let value = i32::from(!grow);
    let mut next = hidden_vert.clone();
    for _ in 0..iterations {
        next.copy_from_slice(hidden_vert);
        for (i, &hidden) in hidden_face.iter().enumerate() {
            if hidden == 0 { continue; }
            let verts = faces.vertices(i);
            for c in 0..verts.len() {
                if hidden_vert[verts[c] as usize] == value {
                    next[verts[(c + verts.len() - 1) % verts.len()] as usize] = value;
                    next[verts[(c + 1) % verts.len()] as usize] = value;
                }
            }
        }
        for (i, hidden) in hidden_face.iter_mut().enumerate() {
            *hidden = i32::from(faces.vertices(i).iter().any(|&v| next[v as usize] != 0));
        }
        std::mem::swap(hidden_vert, &mut next);
    }
}

pub fn select_vertices_step(faces: Faces<'_>, corner_edges: &[i32], edges: &[[i32; 2]],
                            hidden_edge: &[i32], hidden_face: &[i32], selection: &mut [i32], more: bool, face_step: bool) {
    let original = selection.to_vec();
    let incident = face_step.then(|| Groups::by_corner(&faces, corner_edges, edges.len()));
    let mode = i32::from(more);
    for (i, &[a,b]) in edges.iter().enumerate() {
        let [a,b] = [a as usize,b as usize];
        if if more { hidden_edge[i] != 0 || (original[a] == 0 && original[b] == 0) }
           else { hidden_edge[i] == 0 && original[a] != 0 && original[b] != 0 } { continue; }
        selection[a] = mode;
        selection[b] = mode;
        if let Some(incident) = &incident {
            for &f in incident.get(i) {
                if hidden_face[f] == 0 {
                    for &v in faces.vertices(f) { selection[v as usize] = mode; }
                }
            }
        }
    }
}

pub fn select_faces_step(faces: Faces<'_>, corner_edges: &[i32], edges: &[[i32;2]], hidden_face: &[i32],
                         selected_vertices: &[i32], selection: &mut [i32], more: bool, face_step: bool) {
    let mut marked = Vec::new();
    let vertices = if more { selected_vertices } else {
        marked.resize(selected_vertices.len(), 0);
        for (i, &s) in selection.iter().enumerate() {
            if s == 0 { for &v in faces.vertices(i) { marked[v as usize] = 1; } }
        }
        &marked
    };
    let mode = i32::from(more);
    for (i, s) in selection.iter_mut().enumerate() {
        if *s == mode || hidden_face[i] != 0 { continue; }
        if corner_edges[faces.corners(i)].iter().any(|&edge| {
            let [a,b] = edges[edge as usize].map(|v| vertices[v as usize] != 0);
            if face_step { a || b } else { a && b }
        }) { *s = mode; }
    }
}

struct Islands(Vec<usize>);

impl Islands {
    fn new(count: usize) -> Self { Self((0..count).collect()) }
    fn root(&mut self, mut i: usize) -> usize {
        while self.0[i] != i {
            self.0[i] = self.0[self.0[i]];
            i = self.0[i];
        }
        i
    }
    fn join(&mut self, a: usize, b: usize) {
        let a = self.root(a);
        let b = self.root(b);
        self.0[a.max(b)] = a.min(b);
    }
}

pub fn select_linked_vertices(edges: &[[i32; 2]], selected: &mut [i32]) {
    let mut islands = Islands::new(selected.len());
    for &[a,b] in edges { islands.join(a as usize, b as usize); }
    let mut roots = vec![false; selected.len()];
    for (i, &s) in selected.iter().enumerate() {
        if s != 0 { roots[islands.root(i)] = true; }
    }
    for (i, s) in selected.iter_mut().enumerate() {
        if roots[islands.root(i)] { *s = 1; }
    }
}

pub fn select_linked_faces(faces: Faces<'_>, corner_edges: &[i32], seams: &[i32], selected: &mut [i32], hidden: &[i32]) {
    let mut islands = Islands::new(seams.len());
    for (i, &h) in hidden.iter().enumerate() {
        if h != 0 { continue; }
        let mut edges = corner_edges[faces.corners(i)].iter().map(|&e| e as usize).filter(|&e| seams[e] == 0);
        if let Some(first) = edges.next() {
            for e in edges { islands.join(first, e); }
        }
    }
    let mut roots = vec![false; seams.len()];
    for (i, &s) in selected.iter().enumerate() {
        if s == 0 { continue; }
        for &e in &corner_edges[faces.corners(i)] {
            if seams[e as usize] == 0 { roots[islands.root(e as usize)] = true; }
        }
    }
    for (i, s) in selected.iter_mut().enumerate() {
        if corner_edges[faces.corners(i)].iter().any(|&e| roots[islands.root(e as usize)]) { *s = 1; }
    }
}

pub fn group_faces(faces: Faces<'_>, corner_edges: &[i32], edge_count: usize, hidden: &[i32], sets: &mut [i32], allow: impl Fn(usize, usize, usize) -> bool) {
    let incident = Groups::by_corner(&faces, corner_edges, edge_count);
    let hidden_sets: HashSet<_> = sets.iter().zip(hidden).filter_map(|(&id,&h)| (h != 0).then_some(id)).collect();
    let mut visited = vec![false; sets.len()];
    let mut queue = Vec::new();
    let mut id = 1;
    for f in 0..sets.len() {
        if visited[f] || hidden[f] != 0 { continue; }
        while hidden_sets.contains(&id) { id += 1; }
        queue.clear();
        queue.push(f);
        visited[f] = true;
        sets[f] = id;
        let mut cursor = 0;
        while cursor < queue.len() {
            let current = queue[cursor];
            cursor += 1;
            for &edge in &corner_edges[faces.corners(current)] {
                let edge = edge as usize;
                for &other in incident.get(edge) {
                    if visited[other] || hidden[other] != 0 || !allow(current, edge, other) { continue; }
                    visited[other] = true;
                    sets[other] = id;
                    queue.push(other);
                }
            }
        }
        id += 1;
    }
}

pub fn adjust_hsv(rgba: &mut [f32; 4], adjust: [f32; 3]) {
    let [mut r, mut g, mut b, _] = *rgba;
    let mut k = 0.;
    if g < b {
        std::mem::swap(&mut g, &mut b);
        k = -1.;
    }
    let mut min_gb = b;
    if r < g {
        std::mem::swap(&mut r, &mut g);
        k = -2. / 6. - k;
        min_gb = g.min(b);
    }
    let chroma = r - min_gb;
    let mut h = (k + (g - b) / (6. * chroma + 1e-20)).abs() + (adjust[0] - 0.5);
    if h > 1. { h -= 1.; }
    if h < 0. { h += 1.; }
    let s = (chroma / (r + 1e-20)) * adjust[1];
    let v = r * adjust[2];
    let h6 = h * 6.;
    let rgb = [(h6 - 3.).abs() - 1., 2. - (h6 - 2.).abs(), 2. - (h6 - 4.).abs()];
    for (channel, scaled) in rgba.iter_mut().zip(rgb) {
        *channel = ((scaled.clamp(0., 1.) - 1.) * s + 1.) * v;
    }
}

pub fn vertex_normals(positions: &[[f32;3]], offsets: &[i32], corner_verts: &[i32]) -> Vec<[f32;3]> {
    let faces = Faces { offsets, verts: corner_verts };
    let mut normals = vec![Vec3::ZERO;positions.len()];
    let mut has_face = vec![false;positions.len()];
    for f in 0..faces.len() {
        let vs = faces.vertices(f);
        let neighbors = |c: usize|Vec3::from(positions[vs[c] as usize]);
        let mut n = Vec3::ZERO;
        let mut prev = neighbors(vs.len()-1);
        for c in 0..vs.len() {
            let p = neighbors(c);
            n += prev.cross(p);
            prev = p;
        }
        let n = n.try_normalize().unwrap_or(Vec3::Z);
        for (c,&v) in vs.iter().enumerate() {
            let p = neighbors(c);
            let a = (neighbors((c+vs.len()-1)%vs.len())-p).normalize_or_zero();
            let b = (neighbors((c+1)%vs.len())-p).normalize_or_zero();
            let x = a.dot(b);
            let m = 1. - (1. - x.abs().min(1.));
            let angle = (1. - m).sqrt() * (1.5707963267 + m*(-0.213300989 + m*(0.077980478 - m*0.02164095)));
            let angle = if x<0. { std::f32::consts::PI - angle } else { angle };
            normals[v as usize] += n * angle;
            has_face[v as usize] = true;
        }
    }
    normals.into_iter().enumerate().map(|(i,n)| {
        let n = if has_face[i] { n } else { Vec3::from(positions[i]) };
        n.normalize_or_zero().to_array()
    }).collect()
}

pub fn visible_face_islands(faces: Faces<'_>, hidden: &[i32], vertices: usize) -> Vec<u8> {
    let mut groups = Islands::new(vertices);
    for (f, &hide) in hidden.iter().enumerate() {
        if hide != 0 { continue; }
        if let Some((&first, remaining)) = faces.vertices(f).split_first() {
            for &v in remaining { groups.join(first as usize, v as usize); }
        }
    }
    let mut labels = vec![usize::MAX; vertices];
    let mut next = 0usize;
    (0..vertices).map(|v| {
        let label = &mut labels[groups.root(v)];
        if *label == usize::MAX {
            *label = next;
            next += 1;
        }
        *label as u8
    }).collect()
}

pub fn hash_int(seed: u32) -> u32 {
    let mut b = 0xdeadbf04u32;
    let mut c = b;
    let mut a = b.wrapping_add(seed);
    c = (c ^ b).wrapping_sub(b.rotate_left(14));
    a = (a ^ c).wrapping_sub(c.rotate_left(11));
    b = (b ^ a).wrapping_sub(a.rotate_left(25));
    c = (c ^ b).wrapping_sub(b.rotate_left(16));
    a = (a ^ c).wrapping_sub(c.rotate_left(4));
    b = (b ^ a).wrapping_sub(a.rotate_left(14));
    (c ^ b).wrapping_sub(b.rotate_left(24))
}
