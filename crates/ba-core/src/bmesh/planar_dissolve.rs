use super::{Corner, Edge, EditSelection, Face, Heap, Mesh, Selection, attrs::{AttrElem,DomainAttr}, key};
use anyhow::{Result, ensure};
use glam::Vec3;
use serde_json::Value;
use std::collections::HashMap;

const INVALID: f32 = f32::INFINITY;

#[derive(Clone, Copy)]
struct Loop {
    corner: Corner,
    origin: (usize, usize),
    edge: usize,
}
struct Polygon {
    loops: Vec<Loop>,
    origin: usize,
    normal: Vec3,
    joined: bool,
}
impl Polygon {
    fn pairs(&self) -> impl Iterator<Item = (Loop, Loop)> + '_ {
        self.loops
            .iter()
            .copied()
            .zip(self.loops.iter().copied().cycle().skip(1))
    }
    fn normal(&mut self, positions: &[Vec3]) {
        self.normal = super::winding::face_normal(self.loops.len(), self.loops.iter().map(|l| positions[l.corner.vertex]));
    }
}
struct Radial {
    verts: Edge,
    faces: Vec<usize>,
    source: Edge,
    wire: bool,
    removed: bool,
}
impl Radial {
    fn other(&self, vertex: usize) -> usize {
        if self.verts[0] == vertex {
            self.verts[1]
        } else {
            self.verts[0]
        }
    }
}

struct Dissolve<'a> {
    input: &'a Mesh,
    faces: Vec<Option<Polygon>>,
    edges: Vec<Radial>,
    free_faces: Vec<usize>,
    flags: u8,
}
impl Dissolve<'_> {
    fn face(&self, i: usize) -> &Polygon {
        self.faces[i].as_ref().unwrap()
    }
    fn remove_face(&mut self, face: usize) {
        for l in self.faces[face].take().unwrap().loops {
            self.edges[l.edge].faces.retain(|&other| other != face);
        }
        self.free_faces.push(face);
    }
    fn edge_cost(&self, edge: usize) -> f32 {
        let radial = &self.edges[edge];
        let &[a, b] = radial.faces.as_slice() else {
            return INVALID;
        };
        let (a, b) = (self.face(a), self.face(b));
        let (Some(al), Some(bl)) = (
            a.pairs().find(|(l, _)| l.edge == edge),
            b.pairs().find(|(l, _)| l.edge == edge),
        ) else {
            return INVALID;
        };
        let contiguous = al.0.corner.vertex != bl.0.corner.vertex;
        let marked = |name| {
            self.input.attrs.edge_attrs.iter().any(|attr| {
                attr.name == name && attr.values.get(&radial.source) == Some(&AttrElem::Bool(true))
            })
        };
        let uv_split=|| {
            let ([a,next_a],[b,next_b])=([al.0,al.1],if contiguous {[bl.1,bl.0]}else{[bl.0,bl.1]});
            if a.corner.uv!=b.corner.uv||next_a.corner.uv!=next_b.corner.uv {return true;}
            self.input.attrs.corner_attrs.iter().any(|layer| {
                if !matches!(layer.default,AttrElem::Float2(_)) {return false;}
                let read=|l:Loop|layer.values[l.origin.0][l.origin.1];
                read(a)!=read(b)||read(next_a)!=read(next_b)
            })
        };
        if (self.flags & 1 != 0 && !contiguous)
            || (self.flags & 2 != 0
                && self.input.faces[a.origin].material != self.input.faces[b.origin].material)
            || (self.flags & 4 != 0 && (marked("uv_seam") || marked(".uv_seam")))
            || (self.flags & 8 != 0 && marked("sharp_edge"))
            || (self.flags & 16 != 0 && uv_split())
        {
            return INVALID;
        }
        a.normal.dot(b.normal) * if contiguous { -1. } else { 1. }
    }
    fn join(&mut self, edge: usize) -> Option<usize> {
        let &[a, b] = self.edges[edge].faces.as_slice() else {
            return None;
        };
        let (pa, pb) = (self.face(a), self.face(b));
        let mut boundary = HashMap::with_capacity(pa.loops.len() + pb.loops.len());
        let mut first = None;
        let pair = |p: &Polygon| {
            p.loops
                .iter()
                .find(|l| l.edge == edge)
                .map(|l| l.corner.vertex)
        };
        let reverse_b = pair(pa) == pair(pb);
        for (p, reverse) in [(pa, false), (pb, reverse_b)] {
            for (l, end) in p.pairs().map(|(l, next)| {
                if reverse {
                    (
                        Loop {
                            edge: l.edge,
                            ..next
                        },
                        l.corner.vertex,
                    )
                } else {
                    (l, next.corner.vertex)
                }
            }) {
                let uses = &self.edges[l.edge].faces;
                let shared = uses.contains(&a) && uses.contains(&b);
                if shared {
                    if uses.len() > 2 {
                        return None;
                    }
                    continue;
                }
                if first.is_none() {
                    first = Some(l.corner.vertex);
                }
                if boundary.insert(l.corner.vertex, (l, end)).is_some() {
                    return None;
                }
            }
        }
        let start = first?;
        let mut loops = Vec::with_capacity(boundary.len());
        let mut vertex = start;
        while let Some((l, end)) = boundary.remove(&vertex) {
            loops.push(l);
            vertex = end;
        }
        if vertex != start || !boundary.is_empty() || loops.len() < 3 {
            return None;
        }
        let mut new = Polygon {
            loops,
            origin: pa.origin,
            normal: Vec3::ZERO,
            joined:true,
        };
        new.normal(&self.input.positions);
        let id = if let Some(i) = self.free_faces.pop() {
            self.faces[i] = Some(new);
            i
        } else {
            let i = self.faces.len();
            self.faces.push(Some(new));
            i
        };
        for l in &self.faces[id].as_ref().unwrap().loops {
            self.edges[l.edge].faces.insert(0, id);
        }
        for f in [a, b] {self.remove_face(f);}
        Some(id)
    }
    fn vertex_cost(&self, v: usize, disk: &[Vec<usize>]) -> f32 {
        let &[a, b] = disk[v].as_slice() else {
            return INVALID;
        };
        let side = |e: usize| {
            (self.input.positions[self.edges[e].other(v)] - self.input.positions[v])
                .normalize_or_zero()
        };
        let angle = (-side(a).dot(side(b))).clamp(-1., 1.).acos();
        let cost = self.edge_cost(a);
        if cost.is_finite() && self.edge_cost(b).is_finite() {
            angle * (-cost).clamp(-1., 1.).acos() / std::f32::consts::FRAC_PI_2
        } else {
            angle
        }
    }
    fn collapse(&mut self, v: usize, disk: &mut [Vec<usize>]) -> Option<[usize; 2]> {
        let &[kill, keep] = disk[v].as_slice() else {return None;};
        let target = self.edges[kill].other(v);
        let other = self.edges[keep].other(v);
        if target==other {return None;}
        let splice=disk[target].iter().copied().find(|&e|self.edges[e].other(target)==other);
        let radial=std::mem::take(&mut self.edges[kill].faces);
        for &fi in &radial {
            let f=self.faces[fi].as_mut().unwrap();
            let i=f.loops.iter().position(|l|l.edge==kill).unwrap();
            let next=(i+1)%f.loops.len();
            if f.loops[next].corner.vertex==v {
                f.loops[next].corner=f.loops[i].corner;
                f.loops[next].origin=f.loops[i].origin;
            }
            f.loops.remove(i);
        }
        self.edges[kill].removed=true;
        let endpoints=&mut self.edges[keep].verts;
        endpoints[usize::from(endpoints[0]!=v)]=target;
        disk[v].clear();
        disk[target].push(keep);
        disk[target].retain(|&e|e!=kill&&Some(e)!=splice);
        if let Some(splice)=splice {
            disk[other].retain(|&e|e!=splice);
            self.edges[splice].removed=true;
            let users=std::mem::take(&mut self.edges[splice].faces);
            for fi in users.into_iter().rev() {
                let f=self.faces[fi].as_mut().unwrap();
                for l in &mut f.loops {
                    if l.edge==splice {l.edge=keep;}
                }
                if !self.edges[keep].faces.contains(&fi) {self.edges[keep].faces.insert(0,fi);}
            }
        }
        for fi in radial.into_iter().rev() {
            let f=self.face(fi);
            let duplicate=self.edges[keep].faces.iter().copied().filter(|&other|other!=fi).any(|other| {
                let other=self.face(other);
                other.loops.len()==f.loops.len()&&f.loops.iter().all(|a|other.loops.iter().any(|b|a.edge==b.edge))
            });
            if f.loops.len()<3||duplicate {self.remove_face(fi);}
        }
        for &fi in &self.edges[keep].faces {
            self.faces[fi].as_mut().unwrap().normal(&self.input.positions);
        }
        Some([target,other])
    }
}

impl Mesh {
    pub(super) fn dissolve_planar(&mut self, op: &Value, sel: &Selection) -> Result<()> {
        let angle = super::number(op, "angle_limit", 5_f32.to_radians());
        ensure!(
            (0. ..=std::f32::consts::PI).contains(&angle),
            "invalid dissolve angle"
        );
        let angle = angle.min(std::f32::consts::FRAC_PI_2);
        let boundaries=super::flag(op,"use_dissolve_boundaries",false);
        if sel.ids.is_empty()||(angle==0.&&!boundaries) {return Ok(());}
        let mode=op["edit_mode"].as_u64();
        let mut state=mode.map(|_|EditSelection::from_mesh(self));
        let mut flags = 0;
        for (i, name) in super::MESH_DELIMIT_FLAGS.iter().enumerate() {
            if op["delimit"]
                .as_array()
                .is_some_and(|items| items.iter().any(|v| v == *name))
            {
                flags |= 1 << i;
            }
        }
        let indices: HashMap<_, _> = self
            .edges
            .iter()
            .enumerate()
            .map(|(i, &[a, b])| (key(a, b), i))
            .collect();
        let mut edges: Vec<_> = self
            .edges
            .iter()
            .map(|&[a, b]| Radial {
                verts: [a, b],
                faces: Vec::new(),
                source: key(a, b),
                wire: false,
                removed: false,
            })
            .collect();
        let mut faces = Vec::with_capacity(self.faces.len() + 1);
        for (i, f) in self.faces.iter().enumerate() {
            let loops = f
                .pairs()
                .enumerate()
                .map(|(j, (a, b))| {
                    let edge = indices[&key(a.vertex, b.vertex)];
                    edges[edge].faces.insert(0, i);
                    Loop {
                        corner: a,
                        origin: (i, j),
                        edge,
                    }
                })
                .collect();
            let mut face = Polygon {
                loops,
                origin: i,
                normal: Vec3::ZERO,
                joined:false,
            };
            face.normal(&self.positions);
            faces.push(Some(face));
        }
        for (id,edge) in edges.iter_mut().enumerate() {
            edge.wire = edge.faces.is_empty();
            if mode==Some(4)&&let Some(s)=&mut state
                &&edge.faces.iter().any(|&f|s.flags[2][f]==0)
            {
                s.flags[1][id]=0;
                for v in edge.verts {s.flags[0][v]=0;}
            }
        }
        let mut work = Dissolve {
            input: self,
            faces,
            edges,
            free_faces: Vec::new(),
            flags,
        };
        let mut changed = false;
        let mut heap = Heap::new(work.edges.len());
        for (id, edge) in work.edges.iter().enumerate() {
            if state.as_ref().map_or_else(||edge.verts.iter().all(|v|sel.ids.contains(v)),
                |s|s.flags[1][id]!=0&&s.hidden[1][id]==0)
            {
                heap.insert(id, work.edge_cost(id));
            }
        }
        while let Some(edge) = heap.top(-angle.cos()) {
            if let Some(f) = work.join(edge) {
                changed = true;
                heap.pop();
                for l in &work.face(f).loops {
                    heap.update(l.edge, work.edge_cost(l.edge));
                }
            } else {
                heap.update(edge, INVALID);
            }
        }
        let mut disk = vec![Vec::new(); self.positions.len()];
        let mut keep = vec![true; self.positions.len()];
        for (i, edge) in work.edges.iter_mut().enumerate() {
            if edge.wire || !edge.faces.is_empty() {
                for v in edge.verts {
                    disk[v].push(i);
                }
            } else {
                edge.removed = true;
            }
        }
        for edge in work.edges.iter().filter(|e| e.removed) {
            for v in edge.verts {
                if disk[v].is_empty() {
                    keep[v] = false;
                }
            }
        }
        let input_vertices=sel.ids.iter().copied().filter(|&v|state.as_ref().is_none_or(|s|s.flags[0][v]!=0&&s.hidden[0][v]==0));
        if boundaries {
            for v in input_vertices {
                if work.collapse(v,&mut disk).is_some() {changed=true;keep[v]=false;}
            }
        }else{
            heap = Heap::new(disk.len());
            for v in input_vertices {
                if !disk[v].is_empty() {
                    heap.insert(v, work.vertex_cost(v, &disk));
                }
            }
            while let Some(v) = heap.top(angle) {
                if let Some([a, b]) = work.collapse(v, &mut disk) {
                    changed = true;
                    keep[v] = false;
                    heap.pop();
                    for v in [a, b] {
                        heap.update(v, work.vertex_cost(v, &disk));
                    }
                } else {
                    heap.update(v, INVALID);
                }
            }
        }
        if !changed {
            return Ok(());
        }
        let faces: Vec<_> = work.faces.into_iter().flatten().collect();
        let edges = work.edges;
        let map: Vec<_> = keep
            .iter()
            .scan(0usize, |next, &keep| {
                let result = *next;
                *next += usize::from(keep);
                Some(result)
            })
            .collect();
        let mut i = 0;
        self.positions.retain(|_| {
            let live = keep[i];
            i += 1;
            live
        });
        self.attrs.compact_verts(&keep);
        let mut selection=mode.is_some()&&faces.iter().any(|f|f.joined);
        for attr in &mut self.attrs.face_attrs {
            let selected=mode.is_some()&&attr.name==".select_poly";
            attr.values=faces.iter().map(|f|if selected&&f.joined {AttrElem::Bool(true)}else{attr.values[f.origin]}).collect();
            selection&=!selected;
        }
        if selection {
            self.attrs.face_attrs.push(DomainAttr {name:".select_poly".into(),data_type:0,
                values:faces.iter().map(|f|AttrElem::Bool(f.joined)).collect()});
        }
        for attr in &mut self.attrs.corner_attrs {
            attr.values = faces
                .iter()
                .map(|f| {
                    f.loops
                        .iter()
                        .map(|l| attr.values[l.origin.0][l.origin.1])
                        .collect()
                })
                .collect();
        }
        for attr in &mut self.attrs.edge_attrs {
            attr.values = edges
                .iter()
                .filter(|e| !e.removed)
                .filter_map(|e| {
                    let [a, b] = e.verts;
                    attr.values
                        .get(&e.source)
                        .map(|&v| (key(map[a], map[b]), v))
                })
                .collect();
        }
        self.edges = edges
            .into_iter()
            .filter(|e| !e.removed)
            .map(|e| e.verts.map(|v| map[v]))
            .collect();
        self.faces = faces
            .into_iter()
            .map(|f| Face {
                corners: f
                    .loops
                    .into_iter()
                    .map(|l| Corner {
                        vertex: map[l.corner.vertex],
                        ..l.corner
                    })
                    .collect(),
                material: self.faces[f.origin].material,
                smooth: self.faces[f.origin].smooth,
            })
            .collect();
        Ok(())
    }
}
