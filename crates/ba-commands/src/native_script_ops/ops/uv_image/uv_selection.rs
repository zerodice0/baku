use super::*;
use ba_blend::mesh::Mesh;
use ba_core::bmesh::{EditSelection, uv::editor_topology::{EditorTopology, NONE, chain}};
use glam::Vec2;
use std::ops::Range;

const VERT: &str = ".uv_select_vert";
const EDGE: &str = ".uv_select_edge";
const FACE: &str = ".uv_select_face";

pub(super) fn poll(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    space(e, t).is_some() && edit_poll(e, t, mode)
}

pub(super) fn edit_poll(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    space(e, t).is_none_or(|h| e.value(h).is_ok_and(|v| v.int("mode") == 3)
        && !e.ptr(h, "image").ok().flatten().and_then(|i| e.value(i).ok()).is_some_and(|v| v.int("source") == 5))
        && super::super::uv::edit_uv(e, t, mode)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Domain { Vertex, Edge, Face }

#[derive(Clone, Copy)]
pub(in super::super) struct Settings {
    pub sync: bool,
    pub(super) domain: Domain,
    pub island: bool,
    sticky: i64,
    mesh_sync: bool,
    mesh_mode: u8,
    pub(super) handle: Handle,
}
impl Settings {
    pub(super) fn without_sticky(self) -> Self { Self { sticky: 1, ..self } }
    pub(super) fn path_uses_raw_uv(self, cached: bool) -> bool {
        self.sync && !self.mesh_sync && !cached
    }

    pub(super) fn cached<'a>(self,e:&'a NativeEngine,handle:Handle,layer:&str,state:&EditSelection) -> Option<&'a [Vec<bool>;3]> {
        (self.sync&&!self.mesh_sync).then(||e.image_editor_uv_sync(handle,layer,self.mesh_mode,&state.flags)).flatten()
    }

    pub(in super::super) fn unwrap_corners(self,e:&NativeEngine,handle:Handle,mesh:&Mesh,layer:&str) -> Rna<Vec<bool>> {
        if !self.sync {return super::super::uv::flags(e,handle,VERT,mesh.corner_verts.len());}
        let state=e.mesh_edit_selection(handle)?;
        if let Some(cached)=self.cached(e,handle,layer,&state).filter(|v|v[0].len()==mesh.corner_verts.len()) {
            return Ok(cached[0].clone());
        }
        if self.mesh_mode==4&&self.sticky==1 {
            return Ok(mesh.face_offsets.windows(2).zip(&state.flags[2]).flat_map(|(ends,&yes)|
                std::iter::repeat_n(yes!=0,(ends[1]-ends[0]) as usize)).collect());
        }
        Ok(mesh.corner_verts.iter().map(|&v|state.flags[0][v as usize]!=0).collect())
    }
    pub fn read(e: &NativeEngine, t: &Targets) -> Rna<Self> {
        let h = e.ptr(t.scene(e)?, "tool_settings")?.ok_or_else(|| ShimError::missing("no tool settings"))?;
        let v = e.value(h)?;
        let flags = v.int("uv_flag");
        let sync = flags & 1 != 0;
        let mesh_mode = v.int("selectmode").max(1) as u8;
        let mode = if sync { mesh_mode } else { v.int("uv_selectmode") as u8 };
        let domain = if mode & 4 != 0 { Domain::Face } else if mode & 2 != 0 { Domain::Edge } else { Domain::Vertex };
        let sticky = v.int("uv_sticky");
        Ok(Self { sync, domain, island: !sync && flags & 4 != 0, sticky, mesh_sync: sync && sticky == 2, mesh_mode, handle: h })
    }
}

pub(super) struct Uv {
    pub mesh: Mesh,
    pub object: Handle,
    pub handle: Handle,
    pub topology: EditorTopology,
    pub uv: Vec<Vec2>,
    pub visible: Vec<bool>,
    pub v: Vec<bool>,
    pub edge: Vec<bool>,
    pub face: Vec<bool>,
    original: [Vec<bool>; 3],
    pub(super) state: EditSelection,
    pub(super) active: Option<(Domain, usize)>,
    pub layer: String,
}

pub(super) fn load(e: &NativeEngine, t: &Targets, s: Settings) -> Rna<Vec<Uv>> {
    let mut out = Vec::new();
    for ob in super::super::mesh_edit::edit_objects(e, t)? {
        let Some(handle) = e.ptr(ob, "data")? else { continue; };
        let mesh = e.mesh_read_columns(handle)?;
        let name = e.value(handle)?.string("active_uv_map_attribute");
        let Some(layer) = mesh.uv_map(name).or_else(|| mesh.uv_maps.first()) else { continue; };
        let uv: Vec<_> = layer.values.iter().copied().map(Vec2::from_array).collect();
        let layer = layer.name.clone();
        let state = e.mesh_edit_selection(handle)?;
        let visible = (0..mesh.face_count()).map(|i| state.hidden[2][i] == 0 && (s.sync || state.flags[2][i] != 0)).collect::<Vec<_>>();
        let get = |key, n| super::super::uv::flags(e, handle, key, n);
        let original = if s.sync {
            let cached = s.cached(e,handle,&layer,&state)
                .filter(|v| v[0].len() == uv.len() && v[1].len() == uv.len() && v[2].len() == mesh.face_count());
            cached.cloned().unwrap_or_else(|| {
                [mesh.corner_verts.iter().map(|&i| state.flags[0][i as usize] != 0).collect(),
                 mesh.corner_edges.iter().map(|&i| state.flags[1][i as usize] != 0).collect(),
                 state.flags[2].iter().map(|&n| n != 0).collect()]
            })
        } else { [get(VERT, uv.len())?, get(EDGE, uv.len())?, get(FACE, mesh.face_count())?] };
        let [v, edge, face] = original.clone();
        let topology = EditorTopology::new(&mesh.face_offsets, &mesh.corner_verts, &mesh.corner_edges, [mesh.positions.len(), mesh.edges.len()], &uv, &visible);
        out.push(Uv { mesh, object: ob, handle, topology, uv, visible, v, edge, face, original, state, active: None, layer });
    }
    Ok(out)
}

impl Uv {
    pub fn loops(&self, f: usize) -> Range<usize> { self.mesh.face_offsets[f] as usize..self.mesh.face_offsets[f + 1] as usize }
    pub fn faces(&self) -> impl Iterator<Item = usize> + '_ { self.visible.iter().enumerate().filter_map(|(i, &b)| b.then_some(i)) }
    pub fn selected_uvs(&self) -> impl Iterator<Item = usize> + '_ { self.v.iter().enumerate().filter_map(|(i, &b)| (b && self.visible[self.topology.face[i]]).then_some(i)) }
    pub fn center(&self, f: usize) -> Vec2 {
        let r = self.loops(f);
        self.uv[r.clone()].iter().sum::<Vec2>() / r.len() as f32
    }
    pub fn selected(&self, d: Domain, i: usize) -> bool { match d { Domain::Vertex => self.v[i], Domain::Edge => self.edge[i], Domain::Face => self.face[i] } }
    pub(super) fn apply(&mut self, domain: Domain, ids: &[usize], on: bool, s: Settings) {
        let topo = &self.topology;
        if s.island {
            let mut active = vec![false; self.face.len()];
            for &i in ids { let f = if domain == Domain::Face { i } else { topo.face[i] }; active[topo.island[f]] = true; }
            for (f, &root) in topo.island.iter().enumerate() { if self.visible[f] && active[root] { self.face[f] = on; } }
            self.flush(Settings { domain: Domain::Face, ..s });
            return;
        }
        match domain {
            Domain::Vertex => {
                if s.sticky == 2 || s.mesh_sync {
                    let mut vertices = vec![false; self.mesh.positions.len()];
                    for &i in ids { vertices[self.mesh.corner_verts[i] as usize] = true; }
                    for (i, &v) in self.mesh.corner_verts.iter().enumerate() { if self.visible[topo.face[i]] && vertices[v as usize] { self.v[i] = on; } }
                } else if s.sticky == 0 {
                    for &i in ids { for j in topo.equivalent_vertex(i) { self.v[j] = on; } }
                } else { for &i in ids { self.v[i] = on; } }
            }
            Domain::Edge => {
                if s.sticky == 2 || s.mesh_sync {
                    let mut edges = vec![false; self.mesh.edges.len()];
                    for &i in ids { edges[self.mesh.corner_edges[i] as usize] = true; }
                    for (i, &v) in self.mesh.corner_edges.iter().enumerate() { if self.visible[topo.face[i]] && edges[v as usize] { self.edge[i] = on; } }
                } else if s.sticky == 0 {
                    for &i in ids { for j in topo.equivalent_edge(i) { self.edge[j] = on; } }
                } else { for &i in ids { self.edge[i] = on; } }
            }
            Domain::Face => for &f in ids { self.face[f] = on; },
        }
        self.flush(Settings { domain, ..s });
    }
    fn clear(&mut self) {
        for f in 0..self.face.len() {
            if self.visible[f] {
                let r = self.loops(f);
                self.face[f] = false;
                self.v[r.clone()].fill(false);
                self.edge[r].fill(false);
            }
        }
    }
    fn flush(&mut self, s: Settings) {
        for f in 0..self.face.len() {
            if !self.visible[f] { continue; }
            let r = self.loops(f);
            match s.domain {
                Domain::Vertex => {
                    for i in r.clone() { self.edge[i] = self.v[i] && self.v[self.topology.next[i]]; }
                    self.face[f] = self.v[r].iter().all(|&n| n);
                }
                Domain::Edge => {
                    for i in r.clone() { self.v[i] = self.edge[i] || self.edge[self.topology.prev[i]]; }
                    self.face[f] = self.edge[r].iter().all(|&n| n);
                }
                Domain::Face => {
                    self.edge[r.clone()].fill(self.face[f]);
                    self.v[r].fill(self.face[f]);
                }
            }
        }
        if matches!(s.domain, Domain::Edge | Domain::Face) && s.sticky != 1 {
            let topo = &self.topology;
            let mut selected = vec![false; if s.sticky == 2 { self.mesh.positions.len() } else { topo.vertex_rep.len() }];
            let group = |i: usize| if s.sticky == 2 { self.mesh.corner_verts[i] as usize } else { topo.vertex[i] };
            for i in 0..self.v.len() {
                if self.visible[topo.face[i]] && self.v[i] { selected[group(i)] = true; }
            }
            for i in 0..self.v.len() {
                if self.visible[topo.face[i]] { self.v[i] = selected[group(i)]; }
            }
        }
    }
    pub(super) fn store_initialized_sync(&self, e: &mut NativeEngine, s: Settings) -> Rna<()> {
        if !s.sync || s.mesh_sync { return Ok(()); }
        use MeshAttributeDomain::{Corner, Face};
        for (name, domain, next) in [(VERT, Corner, &self.v), (EDGE, Corner, &self.edge), (FACE, Face, &self.face)] {
            if super::super::uv::flags(e, self.handle, name, next.len())? != *next {
                super::super::uv::set_flags(e, self.handle, name, domain, next)?;
            }
        }
        Ok(())
    }

    pub fn store(mut self, e: &mut NativeEngine, s: Settings) -> Rna<()> {
        use MeshAttributeDomain::{Corner, Face};
        let changed = [&self.v, &self.edge, &self.face].into_iter().zip(&self.original).any(|(next, old)| next != old);
        if !s.sync {
            e.image_editor_clear_uv_sync(self.handle);
            for ((key, domain, next), original) in [(VERT, Corner, &self.v), (EDGE, Corner, &self.edge), (FACE, Face, &self.face)].into_iter().zip(&self.original) {
                if next != original { super::super::uv::set_flags(e, self.handle, key, domain, next)?; }
            }
        }
        if let Some((d @ (Domain::Vertex | Domain::Edge), i)) = self.active {
            e.set_uv_editor_active_loop(self.handle, d == Domain::Edge, i);
        }
        if (s.sync && (changed || self.active.is_some())) || matches!(self.active, Some((Domain::Face, _))) {
            let before = self.state.clone();
            if s.sync && changed {
                for f in 0..self.face.len() {
                    if !self.visible[f] { continue; }
                    for i in self.loops(f) {
                        self.state.flags[0][self.mesh.corner_verts[i] as usize] = 0;
                        self.state.flags[1][self.mesh.corner_edges[i] as usize] = 0;
                    }
                }
                for f in 0..self.face.len() {
                    if !self.visible[f] { continue; }
                    self.state.flags[2][f] = i32::from(self.face[f]);
                    for i in self.loops(f) {
                        self.state.flags[0][self.mesh.corner_verts[i] as usize] |= i32::from(self.v[i]);
                        self.state.flags[1][self.mesh.corner_edges[i] as usize] |= i32::from(self.edge[i]);
                    }
                }
                self.state.reconcile(&e.bmesh_read(self.handle)?, s.mesh_mode);
            }
            if let Some((d, i)) = self.active {
                let (domain, index) = match d { Domain::Vertex => (0, self.mesh.corner_verts[i] as usize), Domain::Edge => (1, self.mesh.corner_edges[i] as usize), Domain::Face => (2, i) };
                if d == Domain::Face { self.state.active_face = Some(i); }
                if s.sync && self.state.flags[domain][index] != 0 {
                    self.state.history.retain(|a| *a != [domain, index]);
                    self.state.history.push([domain, index]);
                }
            }
            if self.state != before { e.mesh_write_edit_selection(self.handle, &self.state)?; }
        }
        if s.sync && changed {
            if s.mesh_sync { e.image_editor_clear_uv_sync(self.handle); }
            else { e.image_editor_store_uv_sync(self.handle, self.layer, s.mesh_mode, self.state.flags, [self.v, self.edge, self.face]); }
        }
        Ok(())
    }
    pub(super) fn store_unflushed_path(&self, e: &mut NativeEngine, domain: Domain, ids: &[usize], on: bool) -> Rna<()> {
        let n = self.uv.len();
        let (mut verts, mut edges, mut faces) = match domain {
            Domain::Vertex => (super::super::uv::flags(e, self.handle, VERT, n)?, Vec::new(), Vec::new()),
            Domain::Edge => (super::super::uv::flags(e, self.handle, VERT, n)?,
                super::super::uv::flags(e, self.handle, EDGE, n)?, Vec::new()),
            Domain::Face => (super::super::uv::flags(e, self.handle, VERT, n)?,
                super::super::uv::flags(e, self.handle, EDGE, n)?,
                super::super::uv::flags(e, self.handle, FACE, self.face.len())?),
        };
        for &i in ids {
            match domain {
                Domain::Vertex => verts[i] = on,
                Domain::Edge => {
                    edges[i] = on;
                    verts[i] = on;
                    verts[self.topology.next[i]] = on;
                }
                Domain::Face => {
                    faces[i] = on;
                    let r = self.loops(i);
                    verts[r.clone()].fill(on);
                    edges[r].fill(on);
                }
            }
        }
        use MeshAttributeDomain::{Corner, Face};
        for (name, domain, flags) in [(VERT, Corner, verts), (EDGE, Corner, edges), (FACE, Face, faces)] {
            if !flags.is_empty() {
                super::super::uv::set_flags(e, self.handle, name, domain, &flags)?;
            }
        }
        Ok(())
    }
    pub fn store_uv(&self, e: &mut NativeEngine) -> Rna<()> {
        let data: Vec<_> = self.uv.iter().flat_map(|p| p.to_array()).collect();
        e.foreach_set_floats(self.handle, "uv_layers", &format!("{}.uv", self.layer), &data)
    }
}

pub(in super::super) fn rip(e:&mut NativeEngine,t:&Targets,mut cursor:Vec2,delta:Vec2, reports: Option<&mut Vec<String>>) -> Rna<&'static str> {
    let s=Settings::read(e,t)?;
    if s.sticky==2 {return Err(ShimError::value("Rip is not compatible with vertex sticky selection"));}
    if let Some(p)=event_position(t)? && let Ok((x,y))=axes(e,t) { cursor=Vec2::new(x.view(p[0]),y.view(p[1])); }
    let aspect=super::view::aspect(e,t);
    let mut work=load(e,t,s)?;
    let mut changed=false;
    let mut edge_error=false;
    let mut vert_error=false;
    for m in &mut work {
        let top=&m.topology;
        let all:Vec<_>=m.visible.iter().enumerate().map(|(f,&vis)|
            vis && m.loops(f).all(|i|m.v[i] && m.edge[i])).collect();
        if all.contains(&true) {
            for (f,&selected) in all.iter().enumerate() {
                if m.visible[f] && !selected {
                    for i in m.loops(f) {
                        changed |= m.v[i] || m.edge[i];
                        m.v[i]=false;
                        m.edge[i]=false;
                    }
                }
            }
            m.flush(Settings {domain:Domain::Vertex,..s.without_sticky()});
            continue;
        }

        let mut remove=vec![false;m.v.len()];
        let mut touched=vec![false;top.vertex_rep.len()];
        for &rep in &top.edge_rep {
            let mut selected=top.equivalent_edge(rep).filter(|&i|m.edge[i] && m.v[i] && m.v[top.next[i]]);
            let Some(first)=selected.next() else {continue;};
            let endpoints=[first,top.next[first]];
            for i in endpoints {touched[top.vertex[i]]=true;}
            let score=|i| {
                let segment=(m.uv[first]+m.uv[top.next[first]])*0.5;
                let side=(m.center(top.face[i])-segment)*aspect;
                side.normalize_or_zero().dot(((cursor-segment)*aspect).normalize_or_zero())
            };
            let keep=selected.fold(first,|prior,i|if score(i)>score(prior) {i} else {prior});
            let mut paired=false;
            for i in top.equivalent_edge(rep).filter(|&i|i!=keep && m.edge[i] && m.v[i] && m.v[top.next[i]]) {
                remove[i]=true;
                remove[top.next[i]]=true;
                paired=true;
            }
            edge_error |= !paired;
        }

        let mut fan=Vec::new();
        let mut used=vec![false;m.v.len()];
        for &rep in &top.vertex_rep {
            if touched[top.vertex[rep]] || !top.equivalent_vertex(rep).any(|i|m.v[i]) {continue;}
            let p=m.uv[rep];
            let dir=((p-cursor)*aspect).try_normalize().unwrap_or(Vec2::Y);
            let mut best_corner=(f32::NEG_INFINITY,rep);
            let mut best_edge=(f32::NEG_INFINITY,rep);
            let mut count=0;
            for i in top.equivalent_vertex(rep) {
                count+=1;
                let prev=top.prev[i];
                let next=top.next[i];
                let a=((p-m.uv[prev])*aspect).normalize_or_zero();
                let b=((p-m.uv[next])*aspect).normalize_or_zero();
                let diff=(a-b).normalize_or_zero();
                let f=top.face[i];
                let winding=m.loops(f).map(|l|m.uv[l].perp_dot(m.uv[top.next[l]])).sum::<f32>();
                let ortho=Vec2::new(diff.y,-diff.x)*if winding>0. {-1.} else {1.};
                let corner=ortho.dot(dir);
                if corner>best_corner.0 {best_corner=(corner,i);}
                let (edge,side)=if a.dot(dir)>b.dot(dir) {(a.dot(dir),prev)} else {(b.dot(dir),i)};
                if edge.max(corner)>best_edge.0 {best_edge=(edge.max(corner),side);}
            }
            if count<2 {vert_error=true;continue;}
            fan.clear();
            fan.push(best_corner.1);
            used[best_corner.1]=true;
            let mut at=0;
            while let Some(&i)=fan.get(at) {
                at+=1;
                for edge in [i,top.prev[i]] {
                    let mut radial=top.equivalent_edge(edge).filter(|&other|other!=edge);
                    let Some(other)=radial.next() else {continue;};
                    if radial.next().is_some() {continue;}
                    let j=if top.vertex[other]==top.vertex[rep] {other} else {top.next[other]};
                    if !used[j] && top.vertex[j]==top.vertex[rep] {used[j]=true;fan.push(j);}
                }
            }
            if fan.len()==count {
                for &i in &fan {used[i]=false;}
                if count<=2 {used[best_corner.1]=true;}
                else {
                    for side in top.equivalent_edge(best_edge.1) {
                        let i=if top.vertex[side]==top.vertex[rep] {side} else {top.next[side]};
                        used[i]=true;
                    }
                }
            }
            for i in top.equivalent_vertex(rep) {
                if !used[i] {remove[i]=true;}
                used[i]=false;
            }
        }
        for (i,remove) in remove.into_iter().enumerate() {
            if remove && m.v[i] {m.v[i]=false;changed=true;}
        }
        m.flush(Settings {domain:Domain::Vertex,..s.without_sticky()});
    }
    if !changed {
        let message = if edge_error { Some("Edge must have connected edges") }
            else if vert_error { Some("Vertex must have connected vertices") } else { None };
        if let Some(message) = message {
            if let Some(reports) = reports { reports.push(message.into()); }
            else { return Err(ShimError::value(message)); }
        }
        return Ok("CANCELLED");
    }
    for mut m in work {
        if delta!=Vec2::ZERO {
            for i in 0..m.uv.len() {if m.visible[m.topology.face[i]] && m.v[i] {m.uv[i]+=delta;} }
            m.store_uv(e)?;
        }
        m.store(e,s)?;
    }
    Ok("FINISHED")
}

pub(super) fn bounds(e: &NativeEngine, t: &Targets) -> Rna<Option<(Vec2, Vec2)>> {
    let s = Settings::read(e, t)?;
    let work = load(e, t, s)?;
    let bounds = work.iter().flat_map(|m| m.selected_uvs().map(|i| m.uv[i])).fold(None, |b: Option<(Vec2, Vec2)>, p| Some(b.map_or((p, p), |(lo, hi)| (lo.min(p), hi.max(p)))));
    Ok(bounds)
}

pub(super) fn distance_to_segment(p: Vec2, a: Vec2, b: Vec2) -> f32 {
    let ab = b - a;
    let len = ab.length_squared();
    let t = if len == 0. { 0. } else { (ab.dot(p - a) / len).clamp(0., 1.) };
    p.distance_squared(a + t * ab)
}
fn inside_polygon(p: Vec2, mut sides: impl Iterator<Item = (Vec2, Vec2)>) -> bool {
    let mut inside = false;
    sides.any(|(a, b)| {
        if distance_to_segment(p, a, b) == 0. { return true; }
        if (a.y > p.y) != (b.y > p.y) && p.x < (b.x - a.x) * (p.y - a.y) / (b.y - a.y) + a.x { inside = !inside; }
        false
    }) || inside
}
pub(super) fn nearest(work: &[Uv], p: Vec2, scale: Vec2, domain: Domain, radius: f32, island: bool, penalty: f32) -> Option<(usize, usize)> {
    if !scale.is_finite() {return None;}
    let mut result = None;
    let mut best = radius * radius;
    let mut fallback = None;
    let mut fallback_distance = f32::INFINITY;
    for (obj, m) in work.iter().enumerate() {
        for f in m.faces() {
            if domain == Domain::Face || island {
                let d = ((m.center(f) - p) * scale).length_squared();
                if domain == Domain::Face && d < best { result = Some((obj, f)); best = d; }
                if d < fallback_distance && inside_polygon(p, m.loops(f).map(|i| (m.uv[i], m.uv[m.topology.next[i]]))) {
                    fallback = Some((obj, if domain == Domain::Face { f } else { m.loops(f).start }));
                    fallback_distance = d;
                }
            }
            if domain == Domain::Face { continue; }
            for i in m.loops(f) {
                let a = (m.uv[i] - p) * scale;
                let mut d = if domain == Domain::Vertex { a.length_squared() } else { distance_to_segment(Vec2::ZERO, a, (m.uv[m.topology.next[i]] - p) * scale) };
                if m.selected(domain, i) && penalty > 0. { d = (d.sqrt() + penalty).powi(2); }
                if d < best { best = d; result = Some((obj, i)); }
            }
        }
    }
    result.or(fallback)
}

pub(super) fn scale(e: &NativeEngine, t: &Targets) -> Vec2 {
    let Some(region)=t.region.and_then(|r|e.value(r).ok()) else {return Vec2::ONE;};
    Vec2::new(
        (region.int("v2d.mask.xmax")-region.int("v2d.mask.xmin")) as f32/(region.float("v2d.cur.xmax")-region.float("v2d.cur.xmin")),
        (region.int("v2d.mask.ymax")-region.int("v2d.mask.ymin")) as f32/(region.float("v2d.cur.ymax")-region.float("v2d.cur.ymin")),
    )
}

fn opposite_radial(m: &Uv, i: usize) -> usize {
    let mut loops = m.topology.equivalent_edge(i).filter(|&j| j != i);
    match (loops.next(), loops.next()) { (Some(j), None) => j, _ => NONE }
}

fn boundary_loop(m: &Uv, start: usize, all: bool) -> Vec<usize> {
    let top = &m.topology;
    let vertex = |i| m.mesh.corner_verts[i];
    let mut seen = vec![false; m.uv.len()];
    let mut out = vec![start];
    seen[start] = true;
    let mut fan = vec![false; m.uv.len()];
    for pivot in [vertex(start), vertex(top.next[start])] {
        let (mut i, mut pivot) = (start, pivot);
        loop {
            let next_pivot = if vertex(i) == pivot { vertex(top.next[i]) } else { vertex(i) };
            let adjacent = |j: usize| if vertex(j) == next_pivot { top.prev[j] } else { top.next[j] };
            let mut j = adjacent(i);
            let mut trace = Vec::new();
            while !fan[j] {
                trace.push(j);
                fan[j] = true;
                let radial = opposite_radial(m, j);
                if radial == NONE { break; }
                j = adjacent(radial);
            }
            let closed_fan = trace.last().copied() != Some(j);
            for k in trace { fan[k] = false; }
            if closed_fan || seen[j] || (!all && top.face[i] == top.face[j]) { break; }
            out.push(j);
            seen[j] = true;
            i = j;
            pivot = next_pivot;
        }
    }
    out
}

fn interior_loop(m: &Uv, start: usize, other: usize) -> Vec<usize> {
    let top = &m.topology;
    let vertex = |i| m.mesh.corner_verts[i];
    let mut seen = vec![false; m.uv.len()];
    let mut out = vec![start, other];
    seen[start] = true;
    seen[other] = true;
    for pivot in [vertex(start), vertex(top.next[start])] {
        let (mut a, mut b, mut pivot) = (start, other, pivot);
        while m.loops(top.face[a]).len() == 4 && m.loops(top.face[b]).len() == 4 {
            let next_pivot = if vertex(a) == pivot { vertex(top.next[a]) } else { vertex(a) };
            let advance = |i| {
                let over = if vertex(i) == pivot { top.next[i] } else { top.prev[i] };
                let radial = opposite_radial(m, over);
                if radial == NONE { NONE }
                else if vertex(radial) == next_pivot { top.prev[radial] } else { top.next[radial] }
            };
            a = advance(a);
            b = advance(b);
            if a == NONE || b == NONE || seen[a] || seen[b] || opposite_radial(m, a) != b { break; }
            seen[a] = true;
            seen[b] = true;
            out.extend([a, b]);
            pivot = next_pivot;
        }
    }
    out
}

pub(super) fn walk<const RING: bool>(e: &mut NativeEngine, k: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let s = Settings::read(e, t)?;
    let extend = operator_bool(k, "extend", false)?;
    let p = if let Some([x, y]) = event_position(t)? {
        let Ok(axes)=axes(e,t) else {return Ok("CANCELLED");};
        Vec2::new(axes.0.view(x), axes.1.view(y))
    } else { Vec2::from_array(vector(k, "location", [0.; 2])?) };
    let mut work = load(e, t, s)?;
    let Some((obj, start)) = nearest(&work, p, scale(e, t), Domain::Edge, f32::INFINITY, false, 0.) else { return Ok("CANCELLED"); };
    let m = &work[obj];
    let top = &m.topology;
    let test_domain = if !RING && s.domain == Domain::Face { Domain::Face } else { Domain::Edge };
    let select = !extend || !m.selected(test_domain, if test_domain == Domain::Face { top.face[start] } else { start });
    let other = opposite_radial(m, start);
    let mut ids = if RING || s.domain == Domain::Face {
        let mut seen = vec![false; m.uv.len()];
        let mut out = Vec::new();
        for mut i in [start, other] {
            while i != NONE && !seen[i] {
                seen[i] = true;
                out.push(i);
                if m.loops(top.face[i]).len() != 4 { break; }
                let next = top.next[top.next[i]];
                let radial = opposite_radial(m, next);
                if RING && radial == NONE { if !seen[next] { out.push(next); } break; }
                i = radial;
            }
        }
        out
    } else if other == NONE {
        let short = boundary_loop(m, start, false);
        if short.iter().all(|&i| m.edge[i] == select) {
            let all = boundary_loop(m, start, true);
            if all.iter().all(|&i| m.edge[i] == select) { short } else { all }
        } else { short }
    } else { interior_loop(m, start, other) };
    if s.domain == Domain::Face {
        for i in &mut ids { *i = top.face[*i]; }
    } else if s.domain == Domain::Vertex {
        let n = ids.len();
        ids.reserve(n);
        for j in 0..n { ids.push(top.next[ids[j]]); }
    }
    if !extend { work.iter_mut().for_each(Uv::clear); }
    work[obj].apply(s.domain, &ids, select, s);
    for m in work { m.store(e, s)?; }
    Ok("FINISHED")
}

pub(super) fn pick(e: &mut NativeEngine, k: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let s = Settings::read(e, t)?;
    let p=if let Some([x,y])=event_position(t)?{
        axes(e,t).ok().map(|(a,b)|Vec2::new(a.view(x),b.view(y)))
    }else{
        Some(Vec2::from_array(vector(k,"location",[0.;2])?))
    };
    let extend = operator_bool(k, "extend", false)?;
    let deselect = operator_bool(k, "deselect", false)?;
    let toggle = operator_bool(k, "toggle", false)?;
    let deselect_all = operator_bool(k, "deselect_all", false)?;
    let passthrough = operator_bool(k, "select_passthrough", false)?;
    let replace = !(extend || deselect || toggle);
    let mut work = load(e, t, s)?;
    let hit=p.and_then(|p|nearest(&work,p,scale(e,t),s.domain,if t.region.is_some(){75.}else{f32::INFINITY},s.island,3.));
    if let Some((obj, i)) = hit {
        let selected = work[obj].selected(s.domain, i);
        if replace && selected && passthrough { return Ok("CANCELLED|PASS_THROUGH"); }
        if replace { work.iter_mut().for_each(Uv::clear); }
        let m = &mut work[obj];
        m.active = Some((s.domain, i));
        m.apply(s.domain, &[i], !deselect && !(toggle && selected), s);
    } else if replace && deselect_all { work.iter_mut().for_each(Uv::clear); }
    else { return Ok("CANCELLED|PASS_THROUGH"); }
    for m in work { m.store(e, s)?; }
    Ok("FINISHED|PASS_THROUGH")
}

fn intersect(a: Vec2, b: Vec2, c: Vec2, d: Vec2) -> bool {
    if a.min(b).cmpgt(c.max(d)).any() || c.min(d).cmpgt(a.max(b)).any() { return false; }
    let orient = |p: Vec2, q: Vec2, r: Vec2| (q - p).perp_dot(r - p);
    orient(a, b, c) * orient(a, b, d) <= 0. && orient(c, d, a) * orient(c, d, b) <= 0.
}

pub(super) fn gesture<const MODE: u8>(e: &mut NativeEngine, k: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let s = Settings::read(e, t)?;
    let kind = choice(k, "mode", "SET", &["SET", "ADD", "SUB"])?;
    let on = kind != "SUB";
    let pinned = MODE == 0 && operator_bool(k, "pinned", false)?;
    if pinned && s.domain!=Domain::Vertex {return Err(ShimError::value("Pinned vertices can be selected in Vertex Mode only"));}
    let event=t.invoked().then(||t.member_value("event").and_then(Value::as_object)).flatten();
    let path=k.get("path").or_else(||event.and_then(|e|e.get("path")));
    if MODE==2 && path.is_none() {return Ok("PASS_THROUGH");}
    if MODE==1 && !t.invoked() && !k.contains_key("x") && !k.contains_key("y") {return Ok("CANCELLED");}
    let mut poly = Vec::new();
    let mut center = Vec2::ZERO;
    let mut radius = 1.;
    let mut factor = Vec2::ONE;
    let mut rect = [0.; 4];
    if MODE == 0 {
        let [a,b,c,d]=if let Some(event)=event
            && let Some([a,c])=event_position(t)?
            && event.contains_key("end_mouse_region_x") && event.contains_key("end_mouse_region_y")
        {
            let map=region_mapping(e,t)?;
            let b=number(event,"end_mouse_region_x",a)?;
            let d=number(event,"end_mouse_region_y",c)?;
            let [a,c]=map([a,c]);
            let [b,d]=map([b,d]);
            [a.min(b),a.max(b),c.min(d),c.max(d)]
        } else {region_border(e,k,t)?};
        rect=[a,b,c,d];
        poly.extend([Vec2::new(a,c), Vec2::new(a,d), Vec2::new(b,d), Vec2::new(b,c)]);
    } else {
        let Ok((x,y))=axes(e,t) else {return Ok("CANCELLED");};
        if MODE == 1 {
            let [sx,sy]=if let Some(p)=event_position(t)? {p}
                else {[operator_int(k,"x",0)? as f32,operator_int(k,"y",0)? as f32]};
            center=Vec2::new(x.view(sx),y.view(sy));
            factor = Vec2::new(x.pixel(1.) - x.pixel(0.), y.pixel(1.) - y.pixel(0.));
            radius = operator_int(k, "radius", 25)?.max(1) as f32;
        } else {
            let Some(path)=path else {return Ok("PASS_THROUGH");};
            for p in path.as_array().ok_or_else(|| ShimError::value("path expects a list"))? {
                let row = p.as_object().ok_or_else(|| ShimError::value("path expects mouse records"))?;
                let [a,b]=if row.contains_key("loc") {vector(row,"loc",[0.;2])?}
                    else {[number(row,"x",0.)?,number(row,"y",0.)?]};
                poly.push(Vec2::new(x.view(a), y.view(b)));
            }
            if poly.len() < 3 { return Ok("CANCELLED"); }
        }
    }
    let sides = || poly.iter().copied().zip(poly.iter().copied().cycle().skip(1));
    let hit = |p: Vec2| match MODE {
        0 => !(p.x < rect[0] || p.x > rect[1] || p.y < rect[2] || p.y > rect[3]),
        1 => ((p - center) * factor).length_squared() < radius * radius,
        _ => inside_polygon(p, sides()),
    };
    let edge_hit = |a,b| if MODE == 1 { distance_to_segment(Vec2::ZERO, (a-center)*factor, (b-center)*factor) < radius*radius } else { sides().any(|(p,q)| intersect(a,b,p,q)) };
    let mut changed = kind == "SET";
    for mut m in load(e, t, s)? {
        if kind == "SET" { m.clear(); }
        let pins = if pinned { Some(super::super::uv::flags(e, m.handle, &format!(".pn.{}", m.layer), m.uv.len())?) } else { None };
        let mut ids = Vec::new();
        match s.domain {
            Domain::Face => ids.extend(m.faces().filter(|&f| hit(m.center(f)))),
            Domain::Vertex => for f in m.faces() { ids.extend(m.loops(f).filter(|&i| pins.as_ref().is_none_or(|v| v[i]) && hit(m.uv[i]))); },
            Domain::Edge => {
                for f in m.faces() { ids.extend(m.loops(f).filter(|&i| hit(m.uv[i]) && hit(m.uv[m.topology.next[i]]))); }
                if MODE == 1 || ids.is_empty() {
                    ids.clear();
                    for f in m.faces() { ids.extend(m.loops(f).filter(|&i| edge_hit(m.uv[i], m.uv[m.topology.next[i]]))); }
                }
            }
        }
        changed |= !ids.is_empty() || (MODE == 0 && s.domain == Domain::Vertex);
        if !ids.is_empty() { m.apply(s.domain, &ids, on, s); }
        m.store(e, s)?;
    }
    Ok(if changed { "FINISHED" } else { "CANCELLED" })
}

fn grow_mesh<const MORE: bool>(e: &mut NativeEngine, mut m: Uv, mode: u8) -> Rna<()> {
    let mut changed = false;
    if mode == 4 {
        let mut boundary = vec![false; m.mesh.positions.len()];
        for f in 0..m.face.len() {
            if m.face[f] == MORE && (!MORE || m.visible[f]) {
                for i in m.loops(f) { boundary[m.mesh.corner_verts[i] as usize] = true; }
            }
        }
        for f in 0..m.face.len() {
            if m.visible[f] && m.face[f] != MORE && m.loops(f).any(|i| boundary[m.mesh.corner_verts[i] as usize]) {
                m.state.flags[2][f] = i32::from(MORE);
                changed = true;
            }
        }
    } else {
        let [verts, edges, faces] = &m.state.flags;
        let mut boundary = vec![false; verts.len()];
        let mut wire = vec![true; edges.len()];
        for &edge in &m.mesh.corner_edges { wire[edge as usize] = false; }
        let mut next_verts = verts.clone();
        let mut next_edges = edges.clone();
        let mut next_faces = faces.clone();
        for (i, &[a,b]) in m.mesh.edges.iter().enumerate() {
            if edges[i] == 0 && ((MORE && m.state.hidden[1][i] == 0) || (!MORE && wire[i])) {
                for v in [a as usize, b as usize] { boundary[v] |= verts[v] != 0; }
            }
        }
        if MORE {
            for f in m.faces() {
                let loops = m.loops(f);
                if !loops.clone().any(|i| boundary[m.mesh.corner_verts[i] as usize]) { continue; }
                next_faces[f] = 1;
                for i in loops {
                    next_verts[m.mesh.corner_verts[i] as usize] = 1;
                    next_edges[m.mesh.corner_edges[i] as usize] = 1;
                }
            }
            for (i, &[a,b]) in m.mesh.edges.iter().enumerate() {
                let [a,b] = [a as usize,b as usize];
                if wire[i] && m.state.hidden[1][i] == 0 && (boundary[a] || boundary[b]) {
                    next_edges[i] = 1;
                    next_verts[a] = 1;
                    next_verts[b] = 1;
                }
            }
        } else {
            for (f, &selected) in faces.iter().enumerate() {
                if selected == 0 {
                    for i in m.loops(f) {
                        let v = m.mesh.corner_verts[i] as usize;
                        boundary[v] |= verts[v] != 0;
                    }
                }
            }
            for (v, on) in boundary.iter().enumerate() { if *on { next_verts[v] = 0; } }
            for (i, &[a,b]) in m.mesh.edges.iter().enumerate() {
                if boundary[a as usize] || boundary[b as usize] { next_edges[i] = 0; }
            }
            for (f, selected) in next_faces.iter_mut().enumerate() {
                if *selected != 0 && m.loops(f).any(|i| boundary[m.mesh.corner_verts[i] as usize]) { *selected = 0; }
            }
        }
        let next = [next_verts, next_edges, next_faces];
        changed = next != m.state.flags;
        m.state.flags = next;
    }
    if changed {
        m.state.reconcile(&e.bmesh_read(m.handle)?, mode);
        e.mesh_write_edit_selection(m.handle, &m.state)?;
    }
    e.image_editor_clear_uv_sync(m.handle);
    Ok(())
}

pub(super) fn grow<const MORE: bool>(e: &mut NativeEngine, _: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let s = Settings::read(e, t)?;
    for mut m in load(e, t, s)? {
        if s.mesh_sync {
            grow_mesh::<MORE>(e, m, s.mesh_mode)?;
            continue;
        }
        let mut ids = Vec::new();
        if s.domain == Domain::Face {
            if MORE {
                ids.extend(m.faces().filter(|&f| m.loops(f).any(|i| m.v[i])
                    && m.loops(f).any(|i| !m.v[i] || !m.edge[i])));
            } else {
                let mut boundary = vec![false; m.topology.vertex_rep.len()];
                for f in m.faces().filter(|&f| !m.face[f]) {
                    for i in m.loops(f) { boundary[m.topology.vertex[i]] = true; }
                }
                ids.extend(m.faces().filter(|&f| m.face[f] && m.loops(f).any(|i| boundary[m.topology.vertex[i]])));
            }
            if !ids.is_empty() { m.apply(Domain::Face, &ids, MORE, Settings { island: false, ..s }); }
        } else {
            for f in m.faces() {
                for i in m.loops(f) {
                    if m.v[i] != MORE && (m.v[m.topology.next[i]] == MORE || m.v[m.topology.prev[i]] == MORE) { ids.push(i); }
                }
            }
            if !ids.is_empty() { m.apply(Domain::Vertex, &ids, MORE, Settings { island: false, ..s }); }
        }
        m.store(e, s)?;
    }
    Ok("FINISHED")
}

pub(super) fn mode(e: &mut NativeEngine, k: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let next = choice(k, "type", "VERTEX", &["VERTEX", "EDGE", "FACE"])?;
    let mut s = Settings::read(e, t)?;
    let raw = e.value(s.handle)?.int("uv_selectmode");
    let bit = match next { "FACE" => 4, "EDGE" => 2, _ => 1 };
    if s.sync && t.invoked() { return Ok("PASS_THROUGH"); }
    if raw == bit { return Ok("CANCELLED"); }
    e.set_json(s.handle, "uv_select_mode", json!(next))?;
    if !s.sync {
        s.domain = match bit { 4 => Domain::Face, 2 => Domain::Edge, _ => Domain::Vertex };
        for mut m in load(e, t, s)? {
            let ids: Vec<_> = match s.domain {
                Domain::Vertex => m.selected_uvs().collect(),
                Domain::Edge => m.edge.iter().enumerate().filter_map(|(i, &on)| (on && m.visible[m.topology.face[i]]).then_some(i)).collect(),
                Domain::Face => m.faces().filter(|&f| m.face[f]).collect(),
            };
            m.apply(s.domain, &ids, true, Settings { island: false, ..s });
            m.store(e, s)?;
        }
    }
    Ok("FINISHED")
}

pub(super) fn custom_region(e: &mut NativeEngine, k: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let s = Settings::read(e, t)?;
    e.uv_editor_custom_region(s.handle, region_border(e, k, t)?)?;
    Ok("FINISHED")
}
