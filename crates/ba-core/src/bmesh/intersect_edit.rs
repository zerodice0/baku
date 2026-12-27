use super::*;
use super::intersect_exact::Groups;

mod cuts;
mod float_bvh;
mod float_net;
use cuts::{Cuts,dot,norm};
use float_bvh::{Hull,Tree};
use rayon::prelude::*;

#[derive(Clone, Copy)]
pub enum FloatIntersection {
    Knife { self_intersect: bool, separation: IntersectionSeparation },
    Intersect,
    Union,
    Difference,
}

#[derive(Clone, Copy)]
pub enum IntersectionSeparation { All, Cut, None }

struct Triangle {
    ids: [u32;3],
    face: u32,
}

impl Triangle {
    fn vertices(&self) -> [usize;3] { self.ids.map(|v| v as usize) }

    fn coordinates(&self, positions: &[Vec3]) -> [Vec3;3] {
        self.ids.map(|v| positions[v as usize])
    }
}

fn face_normal(face: &Face, positions: &[Vec3]) -> Vec3 {
    face_normal_with(face, |v| positions[v])
}

fn face_normal_with(face: &Face, point: impl Fn(usize) -> Vec3) -> Vec3 {
    let co = |i: usize| point(face.corners[i].vertex);
    match face.corners.len() {
        3 => norm((co(0)-co(1)).cross(co(1)-co(2))),
        4 => norm((co(0)-co(2)).cross(co(1)-co(3))),
        _ => {
            let mut n = Vec3::ZERO;
            let mut a = co(face.corners.len()-1);
            for corner in &face.corners {
                let b = point(corner.vertex);
                n += Vec3::new((a.y-b.y)*(a.z+b.z), (a.z-b.z)*(a.x+b.x), (a.x-b.x)*(a.y+b.y));
                a = b;
            }
            norm(n)
        }
    }
}

fn rotate_cost([a,b,c,d]: [Vec2;4]) -> (f32,f32) {
    let area = |a: Vec2,b: Vec2,c: Vec2| (b-a).perp_dot(c-a);
    let [abc,acd,bcd,bda] = [area(a,b,c),area(a,c,d),area(b,c,d),area(b,d,a)];
    let valid = |u: f32,v: f32| (u >= 0.0) == (v >= 0.0) && u.abs() > 1.0e-12 && v.abs() > 1.0e-12;
    let area = (bcd.abs()+bda.abs()+abc.abs()+acd.abs())*0.125;
    if !valid(abc,acd) { return (f32::MAX,area); }
    if !valid(bcd,bda) { return (-f32::MAX,area); }
    let [ab,bc,cd,da,ac,bd] = [(a,b),(b,c),(c,d),(d,a),(a,c),(b,d)].map(|(u,v)|u.distance(v));
    let before = bcd.abs()/(bc+cd+bd) + bda.abs()/(da+ab+bd);
    let after = abc.abs()/(ab+bc+ac) + acd.abs()/(cd+da+ac);
    (before-after,area)
}

fn beautify(coords: &[[f32;2]], tris: &mut [[usize;3]]) {
    const NONE: usize = usize::MAX;
    #[derive(Clone,Copy)]
    struct HalfEdge { v: usize, next: usize, radial: usize, base: usize }
    let mut half = Vec::with_capacity(tris.len()*3);
    let mut ordered = Vec::with_capacity(2*(tris.len()-1));
    for (t,tri) in tris.iter().enumerate() {
        for i in 0..3 {
            let j = (i+1)%3;
            half.push(HalfEdge { v:tri[i],next:t*3+j,radial:NONE,base:NONE });
            let [a,b] = key(tri[i],tri[j]);
            if a+1 != b && !(a == 0 && b+1 == coords.len()) {
                ordered.push(([a,b],t*3+i));
            }
        }
    }
    ordered.sort_unstable();
    let mut edge = Vec::new();
    for row in ordered.chunks_exact(2) {
        let [(a,i),(b,j)] = [row[0],row[1]];
        if a != b { return; }
        let base = edge.len();
        half[i].radial = j;
        half[j].radial = i;
        half[i].base = base;
        half[j].base = base;
        edge.push(j);
    }
    let cost = |half: &[HalfEdge], i: usize| {
        let a = half[i];
        let b = half[a.radial];
        let opposite = |e: HalfEdge| half[half[e.next].next].v;
        rotate_cost([opposite(a),a.v,opposite(b),b.v].map(|v| Vec2::from_array(coords[v])))
    };
    let mut heap = Heap::new(edge.len());
    for (i,h) in half.iter().enumerate() {
        if h.radial < i {
            let (cost,_) = cost(&half,i);
            if cost < 0.0 { heap.insert(h.base,cost); }
        }
    }
    while let Some(base) = heap.top(0.0) {
        heap.pop();
        let a = edge[base];
        let d = half[a].radial;
        let b = half[a].next;
        let c = half[b].next;
        let e = half[d].next;
        let f = half[e].next;
        for (i,next) in [(a,c),(b,d),(c,e),(d,f),(e,a),(f,b)] { half[i].next = next; }
        half[a].v = half[f].v;
        half[d].v = half[c].v;
        for i in [c,e,f,b] {
            let base = half[i].base;
            if base == NONE { continue; }
            let (cost,area) = cost(&half,i);
            if cost < -1e-6*area.max(1.0) {
                edge[base] = i;
                if heap.contains(base) { heap.update(base,cost); }
                else { heap.insert(base,cost); }
            } else { heap.remove(base); }
        }
    }
    let mut t = 0;
    for i in 0..half.len() {
        if half[i].v == NONE { continue; }
        let a = i;
        let b = half[a].next;
        let c = half[b].next;
        tris[t] = [a,b,c].map(|j| std::mem::replace(&mut half[j].v,NONE));
        t += 1;
    }
}

fn projected_fill(face: &Face, positions: &[Vec3], normal: Vec3, coords: &mut Vec<[f32;2]>, output: &mut Vec<[usize;3]>) -> Result<()> {
    let axis = float_net::basis(-normal);
    coords.clear();
    coords.extend(face.corners.iter().map(|c| float_net::project(axis,positions[c.vertex]).to_array()));
    output.clear();
    ensure!(crate::blend_bridge::polyfill_2d(coords,output).is_some(),"invalid Float polygon tessellation");
    Ok(())
}

fn face_triangles(face: &Face, positions: &[Vec3], beauty: bool, coords: &mut Vec<[f32;2]>, output: &mut Vec<[usize;3]>) -> Result<()> {
    let co = |i: usize| positions[face.corners[i].vertex];
    match face.corners.len() {
        3 => { output.clear(); output.push([0,1,2]); }
        4 => {
            let [a,b,c,d] = [0,1,2,3].map(co);
            let alternate = if beauty {
                let axis = float_net::basis(face_normal(face,positions));
                rotate_cost([a,b,c,d].map(|p| float_net::project(axis,p))).0 >= 0.0
            }
                else { dot((b-a).cross(c-a),(d-a).cross(c-a)) > 0.0 };
            output.clear();
            output.extend(if alternate { [[0,1,3],[1,2,3]] } else { [[0,1,2],[0,2,3]] });
        }
        _ => {
            projected_fill(face,positions,face_normal(face,positions),coords,output)?;
            if beauty { beautify(coords,output); }
        }
    }
    Ok(())
}

fn interior_point(face: &Face, positions: &[Vec3], normal: Vec3, coords: &mut Vec<[f32;2]>, scratch: &mut Vec<[usize;3]>) -> Result<Vec3> {
    let co = |i: usize| positions[face.corners[i].vertex];
    if face.corners.len() == 3 { return Ok((co(0)+co(1)+co(2))*(1.0/3.0)); }
    projected_fill(face,positions,normal,coords,scratch)?;
    let mut best = -1.0;
    let mut point = co(0);
    for &[a,b,c] in scratch.iter() {
        let [a,b,c] = [co(a),co(b),co(c)];
        let cross = (a-b).cross(b-c)*0.5;
        let area = dot(cross,cross);
        if area > best {
            best = area;
            point = (a+b+c)*(1.0/3.0);
        }
    }
    Ok(point)
}

fn contains_point(tree: &Tree, hulls: &[Hull], tris: &[Triangle], positions: &[Vec3], p: Vec3, depths: &mut Vec<f32>) -> bool {
    depths.clear();
    tree.ray(p,hulls,|t| {
        let [a,b,c] = tris[t].coordinates(positions).map(|v| v-p);
        let u = c.y*b.z-c.z*b.y;
        let v = a.y*c.z-a.z*c.y;
        let w = b.y*a.z-b.z*a.y;
        if u.min(v).min(w) < 0.0 && u.max(v).max(w) > 0.0 { return; }
        let det = u+v+w;
        if det == 0.0 || !det.is_finite() { return; }
        let t = (u*a.x+v*b.x+w*c.x)*(1.0/det);
        if t >= 0.0 { depths.push(t); }
    });
    depths.sort_unstable_by(f32::total_cmp);
    let mut last = f32::NEG_INFINITY;
    let mut inside = false;
    for &d in depths.iter() {
        if d-last > 10.0*f32::EPSILON {
            last = d;
            inside = !inside;
        }
    }
    inside
}

fn opposite([a,b]: Edge, v: usize) -> usize { if a == v { b } else { a } }

type LoadCornerLayers<'a> = dyn Fn(&mut MeshAttrs,usize,std::ops::Range<usize>) + 'a;

pub(crate) struct FloatMeshInput<'a> {
    pub positions: &'a [[f32;3]],
    pub offsets: &'a [i32],
    pub corner_verts: &'a [i32],
    pub corner_edges: &'a [i32],
    pub load_corner_layers: &'a LoadCornerLayers<'a>,
}

#[derive(Default)]
pub(crate) struct FloatMeshOutput {
    pub corner_edges: Vec<i32>,
    pub edge_source: Vec<u32>,
    pub vertex_remap: Option<Vec<usize>>,
    pub reversed: Vec<bool>,
}

struct FaceEdges<'a> {
    input: FloatMeshInput<'a>,
    dirty: Vec<bool>,
    reversed: Vec<bool>,
}

impl FaceEdges<'_> {
    fn range(&self, f: usize) -> std::ops::Range<usize> {
        self.input.offsets[f] as usize..self.input.offsets[f+1] as usize
    }

    fn load_ring(&self, face: &mut Face, f: usize) {
        face.corners.clear();
        face.corners.extend(self.input.corner_verts[self.range(f)].iter().map(|&v| Corner {
            vertex:v as usize,uv:Vec2::ZERO,
        }));
        if self.reversed[f] { face.corners[1..].reverse(); }
    }

    fn load(&self, mesh: &mut Mesh, f: usize) {
        if !mesh.faces[f].corners.is_empty() { return; }
        self.load_ring(&mut mesh.faces[f],f);
        (self.input.load_corner_layers)(&mut mesh.attrs,f,self.range(f));
        if self.reversed[f] {
            for layer in &mut mesh.attrs.corner_attrs { layer.values[f][1..].reverse(); }
        }
    }

    fn visit(&self, f: usize, face: &Face, cuts: &Cuts, mut visit: impl FnMut(usize)) {
        if self.dirty.get(f) == Some(&false) {
            let row = &self.input.corner_edges[self.range(f)];
            if self.reversed[f] {
                row.iter().rev().for_each(|&e| visit(e as usize));
            } else {
                row.iter().for_each(|&e| visit(e as usize));
            }
        } else {
            visit_face_edges(face,cuts,visit);
        }
    }
}

// Only vertices involved in the cut need a vertex-to-face index for
// duplicate-cycle checks. Record column-backed faces without loading them.
#[derive(Default)]
struct NearFaces(FxHashMap<usize,Vec<usize>>);

impl NearFaces {
    fn scan(mesh: &Mesh, cuts: &Cuts, input: Option<&FaceEdges<'_>>) -> Self {
        if cuts.disks.is_empty() { return Self::default(); }
        let mut result = Self(cuts.disks.keys().map(|&v| (v,Vec::new())).collect());
        let mut near = vec![false;mesh.positions.len()];
        for &v in cuts.disks.keys() { near[v] = true; }
        for (f,face) in mesh.faces.iter().enumerate() {
            if face.corners.is_empty() && let Some(input) = input {
                for &v in &input.input.corner_verts[input.range(f)] {
                    if near[v as usize] { result.0.get_mut(&(v as usize)).unwrap().push(f); }
                }
            } else {
                for c in &face.corners {
                    if near[c.vertex] { result.0.get_mut(&c.vertex).unwrap().push(f); }
                }
            }
        }
        result
    }

    fn add(&mut self, f: usize, face: &Face) {
        for c in &face.corners {
            if let Some(row) = self.0.get_mut(&c.vertex) && row.last() != Some(&f) { row.push(f); }
        }
    }

    fn contains(&self, mesh: &Mesh, input: Option<&FaceEdges<'_>>, ring: &[usize]) -> bool {
        self.0.get(&ring[0]).into_iter().flatten().copied().any(|f| {
            let face = &mesh.faces[f];
            if face.corners.is_empty() && let Some(input) = input {
                let vertices = &input.input.corner_verts[input.range(f)];
                same_ring(ring,vertices.len(),|i| vertices[i] as usize)
            } else {
                same_ring(ring,face.corners.len(),|i| face.corners[i].vertex)
            }
        })
    }
}

fn same_ring(ring: &[usize], len: usize, vertex: impl Fn(usize) -> usize) -> bool {
    if ring.len() != len { return false; }
    (0..len).any(|start| vertex(start) == ring[0] && [1,len-1].into_iter().any(|step| {
        let mut i = start;
        ring[1..].iter().all(|&v| {
            i = (i+step)%len;
            vertex(i) == v
        })
    }))
}

fn visit_face_edges(face: &Face, cuts: &Cuts, mut visit: impl FnMut(usize)) {
    for (a,b) in face.pairs() {
        if let Some(edge) = cuts.edge([a.vertex,b.vertex]) { visit(edge); }
    }
}

struct TransformInputs<'a> {
    first_vertices: usize,
    first_faces: usize,
    transforms: [(glam::Mat4,bool);2],
    modifier: bool,
    face_edges: FaceEdges<'a>,
    out: &'a mut FloatMeshOutput,
}

impl Mesh {
    pub fn intersect_edit_float(&mut self, state: &mut EditSelection, action: FloatIntersection, swap: bool, eps: f32, mode: u8) -> Result<bool> {
        let self_intersect = matches!(action,FloatIntersection::Knife { self_intersect:true,.. });
        let sides = state.flags[2].iter().zip(&state.hidden[2]).map(|(&s,&h)| {
            if h != 0 || (self_intersect && s == 0) { 2 } else { usize::from((s == 0) != swap) }
        }).collect();
        self.intersect_float_impl(sides,action,eps,Some((state,mode)),None,false)
    }

    pub(crate) fn intersect_evaluated_float(
        &mut self,
        sides: Vec<usize>,
        action: FloatIntersection,
        epsilon: f32,
        first_size: [usize;2],
        transforms: [(glam::Mat4,bool);2],
        modifier: bool,
        input: FloatMeshInput<'_>,
    ) -> Result<FloatMeshOutput> {
        let mut out = FloatMeshOutput::default();
        self.intersect_float_impl(sides,action,epsilon,None,Some(TransformInputs {
            first_vertices:first_size[0], first_faces:first_size[1], transforms, modifier,
            face_edges: FaceEdges {
                input,dirty:vec![false;self.faces.len()],
                reversed: (0..self.faces.len()).map(|f| transforms[usize::from(f>=first_size[1])].1).collect(),
            },
            out: &mut out,
        }),false)?;
        Ok(out)
    }

    pub(super) fn intersect_trim_float(&mut self, sides: Vec<usize>, action: FloatIntersection, eps: f32) -> Result<()> {
        self.intersect_float_impl(sides,action,eps,None,None,true)?;
        Ok(())
    }

    fn intersect_float_impl(
        &mut self,
        mut sides: Vec<usize>,
        action: FloatIntersection,
        eps: f32,
        edit: Option<(&mut EditSelection,u8)>,
        mut transform: Option<TransformInputs<'_>>,
        trim: bool,
    ) -> Result<bool> {
        let separation = match action { FloatIntersection::Knife { separation,.. } => Some(separation), _ => None };
        let self_intersect = matches!(action,FloatIntersection::Knife { self_intersect:true,.. });
        let orig_faces = self.faces.len();
        ensure!(orig_faces < (1 << 31) && self.positions.len() <= u32::MAX as usize && self.edges.len() < u32::MAX as usize,
            "Float Boolean mesh index overflow");
        let loose_vertices = self.loose();
        let mut ring = Face::new([]);
        let mut indices = Vec::new();
        let mut projected = Vec::new();
        let mut tris = Vec::with_capacity(orig_faces);
        let mut ids = [Vec::new(),Vec::new()];
        for (i,(face,&side)) in self.faces.iter().zip(&sides).enumerate() {
            if side == 2 { continue; }
            let face = if let Some(input) = &transform {
                let vertices = &input.face_edges.input.corner_verts[input.face_edges.range(i)];
                if let &[a,b,c] = vertices {
                    let (b,c) = if input.face_edges.reversed[i] { (c,b) } else { (b,c) };
                    ids[side].push(tris.len() as u32);
                    tris.push(Triangle { ids:[a as u32,b as u32,c as u32],face:i as u32 });
                    continue;
                }
                input.face_edges.load_ring(&mut ring,i);
                &ring
            } else { face };
            face_triangles(face,&self.positions,edit.is_none(),&mut projected,&mut indices)?;
            for t in &indices {
                ids[side].push(tris.len() as u32);
                tris.push(Triangle { ids:t.map(|j| face.corners[j].vertex as u32), face:i as u32 });
            }
        }
        ensure!(tris.len() < 1 << 31,"triangle index overflow");
        if let Some(input) = &transform {
            let (a,b) = self.positions.split_at_mut(input.first_vertices);
            for ((matrix,_),positions) in input.transforms.into_iter().zip([a,b]) {
                if matrix == glam::Mat4::IDENTITY { continue; }
                let apply = |p: &mut Vec3| *p = matrix.transform_point3(*p);
                if positions.len() > 4096 { positions.par_iter_mut().for_each(apply); }
                else { positions.iter_mut().for_each(apply); }
            }
        }
        let margin = (2.0*eps*10.0).max(f32::EPSILON);
        let hull = |t: &Triangle| Hull::triangle(t.coordinates(&self.positions),margin);
        let hulls: Vec<_> = if tris.len() > 2048 {
            tris.par_iter().map(hull).collect()
        } else {
            tris.iter().map(hull).collect()
        };
        let [zero,one] = ids;
        let (tree0,tree1) = if tris.len() > 2048 {
            rayon::join(|| Tree::new(zero,&hulls),|| Tree::new(one,&hulls))
        } else { (Tree::new(zero,&hulls),Tree::new(one,&hulls)) };
        let pairs = tree0.pairs(if self_intersect { &tree0 } else { &tree1 },&hulls);
        if let Some(input) = &transform {
            for &t in pairs.iter().flatten().flatten() {
                input.face_edges.load(self,tris[t as usize].face as usize);
            }
        }
        let mut cuts = Cuts::new(self,eps,edit.is_some(),transform.is_some(),trim);
        if let Some((state,_)) = &edit {
            // Boolean keeps the caller's selection on a no-op and selects only
            // cut edges when it changes topology. Knife separation can carry it.
            state.attach_domains(self,if separation.is_some() { 7 } else { 0 });
        }
        cuts.intersect(self,&tris,pairs,separation.is_some());
        let normal_transforms = transform.as_ref().map(|input| {
            input.transforms.map(|(matrix,flip)| {
                let normal = if input.modifier { matrix.inverse().transpose() } else { matrix };
                let negative = if input.modifier { flip } else { matrix.determinant() < 0.0 };
                (matrix != glam::Mat4::IDENTITY).then_some((normal,negative))
            })
        });
        let source_normal = |positions: &[Vec3], input: Option<&TransformInputs<'_>>, f, face: &Face| {
            let Some(input) = input else { return face_normal(face,positions); };
            let n = face_normal_with(face,|v| Vec3::from_array(input.face_edges.input.positions[v]));
            let Some((matrix,negative)) = normal_transforms.unwrap()[usize::from(f>=input.first_faces)]
                else { return n; };
            let n = matrix.transform_vector3(n);
            norm(if negative { -n } else { n })
        };
        let mut split_normals: Vec<_> = cuts.net_faces().map(|f|
            (f,source_normal(&self.positions,transform.as_ref(),f,&self.faces[f]))).collect();
        split_normals.sort_unstable_by_key(|&(f,_)| f);
        cuts.splices(self,transform.as_mut().map(|input| &mut input.face_edges));
        let mut changed = cuts.has_net();
        let mut nets = cuts.nets();
        if separation.is_some() { self.dissolve_knife_wires(&mut cuts,&mut nets); }
        let mut near = if !nets.is_empty() || !cuts.dissolve.is_empty() {
            NearFaces::scan(self,&cuts,transform.as_ref().map(|t| &t.face_edges))
        } else { NearFaces::default() };
        let mut appended_normals = Vec::new();
        for (f,net) in nets {
            let n = split_normals[split_normals.binary_search_by_key(&f,|&(id,_)| id).unwrap()].1;
            let start = self.faces.len();
            let input = transform.as_ref().map(|t| &t.face_edges);
            let added = float_net::split(self,&mut cuts,f,&net,n,separation.is_some(),
                |mesh,path| near.contains(mesh,input,path));
            near.add(f,&self.faces[f]);
            for i in start..start+added { near.add(i,&self.faces[i]); }
            cuts.modified_faces.push(f);
            cuts.modified_faces.extend(start..start+added);
            if let Some(input) = &mut transform {
                input.face_edges.dirty[f] = true;
            }
            sides.extend(std::iter::repeat_n(sides[f],added));
            if separation.is_none() { appended_normals.extend(std::iter::repeat_n(n,added)); }
        }
        let mut remove_edges = Vec::new();
        if separation.is_none() {
            let mut groups = Groups::new(self.faces.len());
            const NONE: u32 = u32::MAX;
            const SEAM: u32 = u32::MAX - 1;
            let mut radial = vec![[NONE;2];self.edges.len()];
            let mut non_manifold = Vec::new();
            let mut used = vec![false;self.edges.len()];
            for &e in &cuts.wire { radial[e][0] = SEAM; }
            for (f,(face,&side)) in self.faces.iter().zip(&sides).enumerate() {
                let record = |e: usize| {
                    used[e] = true;
                    let [first,second] = radial[e];
                    if side == 2 || first == SEAM { return; }
                    if first == NONE { radial[e][0] = f as u32; }
                    else if sides[first as usize] != side { radial[e][0] = SEAM; }
                    else if second == NONE { radial[e][1] = f as u32; }
                    else { non_manifold.push((e,f)); }
                };
                if let Some(input) = &transform { input.face_edges.visit(f,face,&cuts,record); }
                else { visit_face_edges(face,&cuts,record); }
            }
            for &(e,f) in &non_manifold {
                let first = radial[e][0];
                if first != SEAM { groups.join(f,first as usize); }
            }
            for [first,second] in radial {
                if first != SEAM && second != NONE { groups.join(second as usize,first as usize); }
            }
            let mut keep = vec![true;self.faces.len()];
            let mut depths = Vec::new();
            let mut normal_ring = Face::new([]);
            for (f,(face,&side)) in self.faces.iter().zip(&sides).enumerate() {
                if side == 2 { continue; }
                let root = groups.find(f);
                keep[f] = if root != f { keep[root] } else {
                    let face = if face.corners.is_empty() && let Some(input) = &transform {
                        input.face_edges.load_ring(&mut ring,f);
                        &ring
                    } else { face };
                    // BMesh splits inherit the pre-intersection face normal.
                    let n = if face.corners.len() == 3 { Vec3::ZERO }
                        else if f >= orig_faces { appended_normals[f-orig_faces] }
                        else if let Ok(i) = split_normals.binary_search_by_key(&f,|&(id,_)| id) {
                            split_normals[i].1
                        } else if let Some(input) = &transform && input.face_edges.dirty[f] {
                            input.face_edges.load_ring(&mut normal_ring,f);
                            source_normal(&self.positions,Some(input),f,&normal_ring)
                        } else {
                            source_normal(&self.positions,transform.as_ref(),f,face)
                        };
                    let center = interior_point(face,&self.positions,n,&mut projected,&mut indices)?;
                    let tree = if side == 0 { &tree1 } else { &tree0 };
                    let inside = contains_point(tree,&hulls,&tris,&self.positions,center,&mut depths);
                    match action {
                        FloatIntersection::Intersect => inside,
                        FloatIntersection::Union => !inside,
                        FloatIntersection::Difference => inside == (side == 0),
                        FloatIntersection::Knife { .. } => unreachable!(),
                    }
                };
            }
            drop((tree0,tree1,hulls,tris,groups,depths));
            if matches!(action,FloatIntersection::Difference) {
                for (f,(&keep,&side)) in keep.iter().zip(&sides).enumerate() {
                    if keep && side == 0 {
                        changed = true;
                        if !self.faces[f].corners.is_empty() { self.flip_face(f); }
                        if let Some(input) = &mut transform
                            && let Some(reversed) = input.face_edges.reversed.get_mut(f)
                        {
                            *reversed = !*reversed;
                        }
                    }
                }
            }
            self.dissolve_boolean_verts(&mut cuts,&mut used,&near,transform.as_mut().map(|input| &mut input.face_edges));
            let removed = keep.contains(&false);
            changed |= removed;
            if removed || transform.is_some() {
                for (f,face) in self.faces.iter().enumerate() {
                    if !keep[f] { continue; }
                    if let Some(input) = &mut transform {
                        input.face_edges.visit(f,face,&cuts,|e| {
                            used[e] = false;
                            input.out.corner_edges.push(e as i32);
                        });
                    } else {
                        visit_face_edges(face,&cuts,|e| used[e] = false);
                    }
                }
                remove_edges = used;
            }
            if removed { self.retain_faces(|f| keep[f]); }
        }
        drop(near);
        let mut selected = Vec::new();
        for &i in &cuts.dead {
            if i < remove_edges.len() { remove_edges[i] = true; }
        }
        let retain_edge = |i: usize| if remove_edges.is_empty() { !cuts.dead.contains(&i) }
            else { !remove_edges[i] };
        if let Some((_,mode)) = &edit && (separation.is_some() || mode & 3 != 0) {
            selected.extend((0..self.edges.len()).filter(|&i| retain_edge(i)).map(|i| cuts.wire.contains(&i)));
        }
        if let Some(input) = &mut transform {
            let mut edge_remap = vec![-1;self.edges.len()];
            self.retain_edges(|i,_| {
                if !retain_edge(i) { return false; }
                edge_remap[i] = input.out.edge_source.len() as i32;
                input.out.edge_source.push(cuts.source(i));
                true
            });
            for edge in &mut input.out.corner_edges { *edge = edge_remap[*edge as usize]; }
        } else if !cuts.dead.is_empty() || !remove_edges.is_empty() {
            self.retain_edges(|i,_| retain_edge(i));
        }
        drop(cuts);
        let remap = if separation.is_some() || changed { self.compact_vertices(loose_vertices) }
            else { None };
        if let Some(input) = transform {
            input.out.vertex_remap = remap;
            input.out.reversed = input.face_edges.reversed;
        }
        if let Some((state,mode)) = edit {
            if separation.is_none() && !changed { return Ok(false); }
            let select_cuts = changed;
            let mut after = EditSelection::from_mesh(self);
            if matches!(separation,Some(IntersectionSeparation::All)) {
                changed |= self.separate_float_wire(&mut after,&mut selected);
            } else if matches!(separation,Some(IntersectionSeparation::Cut)) {
                if changed {
                    for (i,&on) in selected.iter().enumerate() { after.flags[1][i] = i32::from(on); }
                }
                let before = after.flags[1].len();
                if self.separate_side(&sides,changed,&mut after,&mut Vec::new()) {
                    selected.extend(after.flags[1][before..].iter().map(|&flag| flag != 0));
                    changed = true;
                }
            }
            if select_cuts {
                after.flags.iter_mut().for_each(|f| f.fill(0));
                if mode & 3 != 0 {
                    for (i,(&[a,b],on)) in self.edges.iter().zip(selected).enumerate() {
                        if on && after.hidden[1][i] == 0 { after.flags[1][i] = 1; after.flags[0][a] = 1; after.flags[0][b] = 1; }
                    }
                    after.reconcile(self,mode);
                }
            }
            *state = after;
        }
        Ok(changed)
    }

    fn dissolve_boolean_verts(&mut self, cuts: &mut Cuts, used: &mut [bool], near: &NearFaces, mut original: Option<&mut FaceEdges<'_>>) {
        let mut incident=FxHashMap::<usize,Vec<usize>>::default();
        for &v in &cuts.dissolve { incident.insert(v,Vec::new()); }
        if incident.is_empty() { return; }
        cuts.modified_faces.sort_unstable();
        cuts.modified_faces.dedup();
        for &f in &cuts.modified_faces {
            for c in &self.faces[f].corners {
                if let Some(row) = incident.get_mut(&c.vertex) { row.push(f); }
            }
        }
        let mut collapse = Vec::new();
        for k in (0..cuts.dissolve.len()).rev() {
            let v = cuts.dissolve[k];
            let (Some(e0),Some(e1),None) = ({
                let mut disk = cuts.disk(v);
                (disk.next(),disk.next(),disk.next())
            }) else { continue; };
            let [a,b] = [e0,e1].map(|e| opposite(self.edges[e],v));
            if a == b { continue; }
            let row = &incident[&v];
            if row.iter().any(|&f| self.faces[f].corners.len() <= 3) { continue; }
            let duplicate = cuts.edge([a,b]);
            if duplicate.is_some() && row.iter().any(|&f| {
                collapse.clear();
                collapse.extend(self.faces[f].corners.iter().filter_map(|c| (c.vertex != v).then_some(c.vertex)));
                near.contains(self,original.as_deref(),&collapse)
            }) { continue; }
            for &f in row {
                let face = &mut self.faces[f];
                let Some(i) = face.corners.iter().position(|c| c.vertex == v) else { continue; };
                if let Some(input) = original.as_deref_mut() && let Some(dirty) = input.dirty.get_mut(f) {
                    *dirty = true;
                }
                let prev = (i+face.corners.len()-1)%face.corners.len();
                let remove = if face.corners[prev].vertex == a {
                    face.corners[i] = face.corners[prev];
                    for layer in &mut self.attrs.corner_attrs {
                        layer.values[f][i] = layer.values[f][prev];
                    }
                    prev
                } else { i };
                face.corners.remove(remove);
                for layer in &mut self.attrs.corner_attrs { layer.values[f].remove(remove); }
            }
            cuts.kill_edge(self,e0);
            if let Some(e) = duplicate { cuts.kill_edge(self,e); used[e1] |= used[e]; }
            cuts.move_endpoint(self,e1,v,a);
            used[e1] |= used[e0];
        }
    }

    fn dissolve_knife_wires(&mut self, cuts: &mut Cuts, nets: &mut [(usize,Vec<usize>)]) {
        let mut candidates: FxHashSet<_> = cuts.dissolve.iter().copied().filter(|v|
            cuts.disks.get(v).is_some_and(|row| row.len() == 2)).collect();
        if candidates.is_empty() { return; }
        for c in cuts.modified_faces.iter().flat_map(|&f| &self.faces[f].corners) { candidates.remove(&c.vertex); }
        let mut remove = FxHashSet::default();
        let mut splice = Vec::new();
        for &v in cuts.dissolve.iter().rev() {
            if !candidates.contains(&v) { continue; }
            let [e0,e1] = [cuts.disks[&v][0],cuts.disks[&v][1]];
            if [e0,e1].into_iter().any(|e| remove.contains(&e) || !cuts.wire.contains(&e)) { continue; }
            let [a,b] = [e0,e1].map(|e| opposite(self.edges[e],v));
            let interior = [a,b].map(|v| candidates.contains(&v));
            let (keep,mut next) = match interior {
                [true,true] => continue,
                [true,false] => (e1,e0),
                _ => (e0,e1),
            };
            let mut current = v;
            loop {
                remove.insert(next);
                let w = opposite(self.edges[next],current);
                if !candidates.contains(&w) {
                    splice.push((keep,v,w));
                    break;
                }
                let disk = &cuts.disks[&w];
                (current,next) = (w,if disk[0] == next { disk[1] } else { disk[0] });
            }
        }
        for e in remove { cuts.kill_edge(self,e); }
        for (e,v,w) in splice {
            if !cuts.dead.contains(&e) && v != w
                && cuts.edge([opposite(self.edges[e],v),w]).is_none()
            { cuts.move_endpoint(self,e,v,w); }
        }
        for (_,edges) in nets { edges.retain(|e| !cuts.dead.contains(e)); }
    }

    fn separate_float_wire(&mut self, state: &mut EditSelection, tagged: &mut Vec<bool>) -> bool {
        if !tagged.contains(&true) { return false; }
        let radial = self.uses();
        let mut incident = FxHashMap::<usize,Vec<usize>>::default();
        for (&[a,b],&tag) in self.edges.iter().zip(tagged.iter()) {
            if tag { for v in [a,b] { incident.entry(v).or_default(); } }
        }
        let mut wire = FxHashMap::<usize,Vec<usize>>::default();
        for (i,&[a,b]) in self.edges.iter().enumerate() {
            if (incident.contains_key(&a) || incident.contains_key(&b))
                && !radial.contains_key(&key(a,b))
            {
                for v in [a,b] {
                    if incident.contains_key(&v) { wire.entry(v).or_default().push(i); }
                }
            }
        }
        for (i,face) in self.faces.iter().enumerate() {
            for c in &face.corners {
                if let Some(row) = incident.get_mut(&c.vertex) { row.push(i); }
            }
        }
        let rows: FxHashMap<_,_> = self.edges.iter().copied().zip(state.hidden[1].iter().copied())
            .zip(tagged.iter().copied()).map(|(([a,b],h),t)| (key(a,b),(h,t))).collect();
        let mut originals = Vec::new();
        let mut partitions = FxHashMap::default();
        let mut wire_partitions = FxHashMap::default();
        let mut queue = Vec::new();
        let verts: BTreeSet<_> = incident.keys().copied().collect();
        for v in verts {
            let faces = &incident[&v];
            let mut seen = FxHashSet::default();
            let mut first = true;
            for &seed in faces {
                if !seen.insert(seed) { continue; }
                let copy = if first { first=false; v } else {
                    let copy = self.add_copy(v,self.positions[v]);
                    originals.push((copy,v));
                    copy
                };
                queue.push(seed);
                while let Some(f) = queue.pop() {
                    partitions.insert((f,v),copy);
                    for (a,b) in self.faces[f].pairs() {
                        if a.vertex != v && b.vertex != v { continue; }
                        let edge = key(a.vertex,b.vertex);
                        if rows[&edge].1 { continue; }
                        for &(other,_) in &radial[&edge] {
                            if seen.insert(other) { queue.push(other); }
                        }
                    }
                }
            }
            // With no radial loop, each incident wire is a fan of its own.
            for &edge in wire.get(&v).into_iter().flatten() {
                if first { first = false; continue; }
                let copy = self.add_copy(v,self.positions[v]);
                originals.push((copy,v));
                wire_partitions.insert((edge,v),copy);
            }
        }
        if originals.is_empty() { return false; }
        let mut appended = Vec::new();
        for i in 0..self.edges.len() {
            let old = self.edges[i];
            let k = key(old[0],old[1]);
            let Some(uses) = radial.get(&k) else {
                let new = old.map(|v| wire_partitions.get(&(i,v)).copied().unwrap_or(v));
                if new != old {
                    self.edges[i] = new;
                    for attr in &mut self.attrs.edge_attrs {
                        if let Some(&value) = attr.values.get(&k) { attr.values.insert(key(new[0],new[1]),value); }
                    }
                }
                continue;
            };
            let mut replacement = None;
            let mut copies = Vec::new();
            for &(f,_) in uses {
                let e = old.map(|v| partitions.get(&(f,v)).copied().unwrap_or(v));
                if replacement.is_none() { replacement = Some(e); }
                if !copies.contains(&e) { copies.push(e); }
            }
            if let Some(e) = replacement { self.edges[i] = e; }
            for (j,e) in copies.into_iter().enumerate() {
                for attr in &mut self.attrs.edge_attrs {
                    if let Some(&value) = attr.values.get(&k) { attr.values.insert(key(e[0],e[1]),value); }
                }
                if j != 0 { appended.push((e,rows[&k])); }
            }
        }
        for ((f,v),copy) in partitions {
            if let Some(c) = self.faces[f].corners.iter_mut().find(|c| c.vertex == v) { c.vertex = copy; }
        }
        for (e,(h,t)) in appended {
            self.edges.push(e);
            state.flags[1].push(0);
            state.hidden[1].push(h);
            tagged.push(t);
        }
        for (_,v) in originals {
            state.flags[0].push(0);
            state.hidden[0].push(state.hidden[0][v]);
        }
        true
    }

    /// Blender's `BM_mesh_separate_faces`: faces on side 0 get their own copies of the verts
    /// and edges they share with the others. The copies start unselected; when
    /// `selection` holds the cuts of an intersection, a duplicated cut edge is selected
    /// like the one it copies. `sources` receives the vert each added one copies.
    pub(super) fn separate_side(&mut self, sides: &[usize], cuts: bool, selection: &mut EditSelection, sources: &mut Vec<usize>) -> bool {
        let mut others = vec![false; self.positions.len()];
        let mut other_edges = FxHashSet::default();
        for (face, _) in self.faces.iter().zip(sides).filter(|&(_, &side)| side != 0) {
            for (a, b) in face.pairs() {
                others[a.vertex] = true;
                other_edges.insert(key(a.vertex, b.vertex));
            }
        }
        let side_edges: FxHashSet<_> = self.faces.iter().zip(sides).filter(|&(_, &side)| side == 0)
            .flat_map(|(face, _)| face.pairs().map(|(a, b)| key(a.vertex, b.vertex))).collect();
        let mut copies = FxHashMap::<usize, usize>::default();
        for (i, &side) in sides.iter().enumerate().take(self.faces.len()) {
            if side != 0 { continue; }
            for j in 0..self.faces[i].corners.len() {
                let v = self.faces[i].corners[j].vertex;
                if v >= others.len() || !others[v] { continue; }
                let copy = match copies.get(&v) {
                    Some(&copy) => copy,
                    None => {
                        let copy = self.add_copy(v, self.positions[v]);
                        selection.flags[0].push(0);
                        selection.hidden[0].push(selection.hidden[0][v]);
                        copies.insert(v, copy);
                        sources.push(v);
                        copy
                    }
                };
                self.faces[i].corners[j].vertex = copy;
            }
        }
        if copies.is_empty() { return false; }
        // Blender makes an edge copy when it splits the first of its ends, going
        // round that vert's edges. The copies are numbered in split order.
        let mut split = Vec::new();
        for i in 0..self.edges.len() {
            let [a, b] = self.edges[i];
            if !side_edges.contains(&key(a, b)) { continue; }
            let Some(first) = [a, b].iter().filter_map(|v| copies.get(v).copied()).min() else { continue };
            let row = [a, b].map(|v| copies.get(&v).copied().unwrap_or(v));
            for attr in &mut self.attrs.edge_attrs {
                if let Some(&value) = attr.values.get(&key(a, b)) { attr.values.insert(key(row[0], row[1]), value); }
            }
            if other_edges.contains(&key(a, b)) {
                split.push((first, i, row));
            } else {
                self.edges[i] = row;
            }
        }
        split.sort_unstable_by_key(|&(first, i, _)| (first, i));
        for (_, i, row) in split {
            // A selected edge between two shared verts is one of the cuts.
            let cut = cuts && selection.flags[1][i] != 0 && self.edges[i].iter().all(|v| copies.contains_key(v));
            self.edges.push(row);
            selection.flags[1].push(i32::from(cut));
            selection.hidden[1].push(selection.hidden[1][i]);
            if cut { for v in row { selection.flags[0][v] = 1; } }
        }
        self.rebuild(&FxHashSet::default());
        selection.flags[1].resize(self.edges.len(), 0);
        selection.hidden[1].resize(self.edges.len(), 0);
        selection.attach(self);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn float_difference_selects_existing_edge_at_contact() -> Result<()> {
        let corners = [[-1.,-1.,-1.],[1.,-1.,-1.],[1.,1.,-1.],[-1.,1.,-1.],
                       [-1.,-1.,1.],[1.,-1.,1.],[1.,1.,1.],[-1.,1.,1.]].map(Vec3::from_array);
        let rings = [[0,3,2,1],[4,5,6,7],[0,1,5,4],[1,2,6,5],[2,3,7,6],[3,0,4,7]];
        let edges = [[0,1],[0,3],[2,3],[1,2],[4,7],[4,5],[5,6],[6,7],[0,4],[1,5],[2,6],[3,7]];
        let mut mesh = Mesh::default();
        for (i,shift) in [Vec3::ZERO,Vec3::new(2.,2.,0.)].into_iter().enumerate() {
            mesh.positions.extend(corners.map(|p| p+shift));
            mesh.edges.extend(edges.map(|e| e.map(|v| v+8*i)));
            mesh.faces.extend(rings.map(|f| Face::new(f.map(|v| v+8*i))));
        }
        let mut state = EditSelection::from_mesh(&mesh);
        state.flags[0][8..].fill(1);
        state.flags[1][12..].fill(1);
        state.flags[2][6..].fill(1);
        assert!(mesh.intersect_edit_float(&mut state,FloatIntersection::Difference,false,1e-6,2)?);
        assert_eq!(mesh.positions,corners);
        assert_eq!(mesh.edges,edges);
        assert_eq!(mesh.faces.iter().map(|f| f.corners.iter().map(|c| c.vertex).collect::<Vec<_>>()).collect::<Vec<_>>(),rings);
        assert_eq!(state.domain_ids(0).collect::<Vec<_>>(),[2,6]);
        assert_eq!(state.domain_ids(1).collect::<Vec<_>>(),[10]);
        assert_eq!(state.domain_ids(2).count(),0);
        Ok(())
    }
}
