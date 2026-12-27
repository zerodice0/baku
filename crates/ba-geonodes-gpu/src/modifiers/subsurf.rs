use crate::det::DetHashMap;
use std::{
    collections::{HashMap, hash_map::DefaultHasher},
    hash::{Hash, Hasher},
    sync::{Arc, LazyLock, Mutex, OnceLock},
};

use crate::{Buf, Engine, Mesh, Result, Topology, Vec2, Vec4, anyhow, check_size, ensure, gather};

const WGSL: &str = r#"
@group(0) @binding(0) var<storage, read> src_pos: array<vec4<f32>>;
@group(0) @binding(1) var<storage, read> src_uv: array<vec2<f32>>;
@group(0) @binding(2) var<storage, read> st_off: array<u32>;
@group(0) @binding(3) var<storage, read> st_id: array<u32>;
@group(0) @binding(4) var<storage, read> st_w: array<f32>;
@group(0) @binding(5) var<storage, read_write> dst_pos: array<vec4<f32>>;
@group(0) @binding(6) var<storage, read_write> dst_uv: array<vec2<f32>>;

@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let i = gid.x;
    if (i >= arrayLength(&dst_pos)) {
        return;
    }
    let start = st_off[i];
    let end = st_off[i + 1u];
    var p = vec4<f32>(0.0);
    var uv = vec2<f32>(0.0);
    for (var k = start; k < end; k = k + 1u) {
        let id = st_id[k];
        let w = st_w[k];
        p = p + src_pos[id] * w;
        uv = uv + src_uv[id] * w;
    }
    p.w = 1.0;
    dst_pos[i] = p;
    dst_uv[i] = uv;
}
"#;

#[derive(Clone, Debug)]
pub struct Subsurf {
    pub levels: u32,
    pub simple: bool,
}

struct EdgeRec {
    a: u32,
    b: u32,
    f0: u32,
    f1: u32,
    face_count: u32,
    first_forward: bool,
    flipped: bool,
}

struct Stencil {
    offsets: Vec<u32>,
    ids: Vec<u32>,
    weights: Vec<f32>,
}

impl Stencil {
    fn len(&self) -> usize { self.offsets.len() - 1 }

    fn apply<T>(&self, mut row: impl FnMut(&[u32], &[f32]) -> T, dst: &mut Vec<T>) {
        dst.clear();
        dst.reserve(self.len());
        for offsets in self.offsets.windows(2) {
            let range = offsets[0] as usize..offsets[1] as usize;
            dst.push(row(&self.ids[range.clone()], &self.weights[range]));
        }
    }
}

struct Plan {
    stencils: Vec<Stencil>,
    topology: Arc<Topology>,
    face_owner: Vec<u32>,
    vertex_count: usize,
    source_has_two_faces_per_edge: bool,
    cpu_topology: OnceLock<(Buf<u32>, Buf<u32>)>,
}

type PlanKey = (u64, usize, u32, bool);

struct CachedPlan {
    source: Arc<Topology>,
    plan: Arc<Plan>,
    bytes: usize,
    used: u64,
}

#[derive(Default)]
struct PlanCache {
    plans: HashMap<PlanKey, CachedPlan>,
    bytes: usize,
    clock: u64,
}

fn shared_plan(mesh: &Mesh, levels: u32, simple: bool) -> Result<Arc<Plan>> {
    const MAX_BYTES: usize = 64 << 20;
    static CACHE: LazyLock<Mutex<PlanCache>> = LazyLock::new(Mutex::default);
    let mut digest = DefaultHasher::new();
    mesh.topology.indices.hash(&mut digest);
    mesh.topology.face_offsets.hash(&mut digest);
    let key = (digest.finish(), mesh.vertex_count(), levels, simple);
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let PlanCache { plans, bytes, clock } = &mut *cache;
    *clock += 1;
    if let Some(entry) = plans.get_mut(&key)
        && entry.source == mesh.topology
    {
        entry.used = *clock;
        return Ok(Arc::clone(&entry.plan));
    }
    // Only topology affects the stencil. Publish once before another mesh
    // using it can start building the same plan on a different worker.
    let plan = Arc::new(build_plan(mesh, levels, simple)?);
    let plan_bytes = size_of::<Plan>() + size_of::<CachedPlan>()
        + plan.stencils.iter().map(|s| size_of::<Stencil>() +
            size_of::<u32>() * (s.offsets.capacity() + s.ids.capacity()) +
            size_of::<f32>() * s.weights.capacity()).sum::<usize>()
        + size_of::<u32>() * (plan.face_owner.capacity()
            + 2 * (plan.topology.indices.capacity() + plan.topology.face_offsets.capacity())
            + mesh.topology.indices.capacity() + mesh.topology.face_offsets.capacity());
    if plan_bytes <= MAX_BYTES {
        if let Some(old) = plans.remove(&key) {
            *bytes -= old.bytes;
        }
        if *bytes > MAX_BYTES - plan_bytes {
            let mut order: Vec<_> = plans.iter().map(|(&key, entry)| (entry.used,key)).collect();
            order.sort_unstable();
            for (_, key) in order {
                *bytes -= plans.remove(&key).unwrap().bytes;
                if *bytes <= MAX_BYTES - plan_bytes {
                    break;
                }
            }
        }
        *bytes += plan_bytes;
        plans.insert(key, CachedPlan {
            source: Arc::clone(&mesh.topology),
            plan: Arc::clone(&plan),
            bytes: plan_bytes,
            used: *clock,
        });
    }
    Ok(plan)
}

fn edge_key(a: u32, b: u32) -> (u32, u32) {
    if a < b { (a, b) } else { (b, a) }
}

fn add_contrib(atom: &mut Vec<(u32, f32)>, id: u32, w: f32) {
    atom.push((id, w));
}

fn normalize_atom(atom: &mut Vec<(u32, f32)>) {
    atom.sort_unstable_by_key(|&(id, _)| id);
    atom.dedup_by(|next, previous| {
        if next.0 != previous.0 {
            return false;
        }
        previous.1 += next.1;
        true
    });
}

impl Stencil {
    fn push(&mut self, atom: &[(u32, f32)]) -> Result<()> {
        let end = self.ids.len().checked_add(atom.len())
            .and_then(|n| u32::try_from(n).ok())
            .ok_or_else(|| anyhow!("subsurf: stencil table index overflow"))?;
        self.ids.extend(atom.iter().map(|&(id, _)| id));
        self.weights.extend(atom.iter().map(|&(_, w)| w));
        self.offsets.push(end);
        Ok(())
    }
}

fn validate_topology(t: &Topology) -> Result<()> {
    ensure!(!t.face_offsets.is_empty(), "subsurf: missing face offsets");
    ensure!(
        t.face_offsets[0] == 0,
        "subsurf: face offsets must start at zero"
    );
    let last = *t
        .face_offsets
        .last()
        .ok_or_else(|| anyhow!("subsurf: missing face offsets"))?;
    ensure!(
        last as usize == t.indices.len(),
        "subsurf: face offsets do not match indices"
    );
    for w in t.face_offsets.windows(2) {
        ensure!(w[0] <= w[1], "subsurf: face offsets must be nondecreasing");
    }
    Ok(())
}

// Find vertices where two separate fans touch but share no edge. A
// boundary chain meeting a closed fan is a corner, not a smooth rim.
// Only the original vertex IDs can have disconnected fans: each refined
// edge and face point belongs to a connected neighborhood.
pub fn subdivision_junctions(mesh: &Mesh) -> Result<Vec<bool>> {
    let topology = &mesh.topology;
    validate_topology(topology)?;
    let vertices = mesh.vertex_count();
    let mut offsets = vec![0u32; vertices + 1];
    for &v in &topology.indices {
        *offsets.get_mut(v as usize + 1).ok_or_else(|| anyhow!("subsurf: invalid vertex"))? += 1;
    }
    for i in 0..vertices { offsets[i + 1] += offsets[i]; }
    let mut cursor = offsets[..vertices].to_vec();
    let mut neighbors = vec![[0; 2]; topology.indices.len()];
    for face in topology.faces() {
        let n = face.len();
        for (i, &v) in face.iter().enumerate() {
            let dst = &mut cursor[v as usize];
            neighbors[*dst as usize] = [face[(i + n - 1) % n], face[(i + 1) % n]];
            *dst += 1;
        }
    }
    drop(cursor);

    fn root(parent: &mut [usize], mut i: usize) -> usize {
        while parent[i] != i {
            parent[i] = parent[parent[i]];
            i = parent[i];
        }
        i
    }
    let mut parent = Vec::new();
    let mut local = Vec::<(u32, usize)>::new();
    let mut high_valence = DetHashMap::default();
    let pins = offsets.windows(2).map(|w| {
        let arcs = &neighbors[w[0] as usize..w[1] as usize];
        let mut components = arcs.len();
        if components < 2 { return false; }
        parent.clear();
        parent.extend(0..components);
        local.clear();
        high_valence.clear();
        for (i, pair) in arcs.iter().enumerate() {
            for &neighbor in pair {
                let other = if arcs.len() > 16 {
                    *high_valence.entry(neighbor).or_insert(i)
                } else if let Some(&(_, j)) = local.iter().find(|&&(v, _)| v == neighbor) {
                    j
                } else {
                    local.push((neighbor, i));
                    i
                };
                let a = root(&mut parent, i);
                let b = root(&mut parent, other);
                if a != b {
                    parent[a] = b;
                    components -= 1;
                }
            }
        }
        components > 1
    }).collect();
    Ok(pins)
}

fn build_plan(m: &Mesh, levels: u32, simple: bool) -> Result<Plan> {
    let orig_v = m.vertex_count();
    let orig_faces = m.topology.face_count();
    validate_topology(&m.topology)?;
    ensure!(orig_v <= u32::MAX as usize, "subsurf: too many vertices");
    ensure!(orig_faces <= u32::MAX as usize, "subsurf: too many faces");

    let pins = if simple {
        Vec::new()
    } else {
        subdivision_junctions(m)?
    };
    let mut cur_v = orig_v;
    let mut cur_faces = orig_faces;
    let mut cur_indices = m.topology.indices.clone();
    let mut cur_face_offsets = m.topology.face_offsets.clone();
    let mut cur_owner: Vec<u32> = (0..orig_faces).map(|i| i as u32).collect();

    let mut stencils = Vec::with_capacity(levels as usize);
    let mut atom = Vec::new();
    let mut source_has_two_faces_per_edge = false;

    for level in 0..levels {
        let topo = Topology {
            indices: cur_indices,
            face_offsets: cur_face_offsets,
        };
        let faces: Vec<&[u32]> = topo.faces().collect();
        ensure!(
            faces.len() == cur_faces,
            "subsurf: inconsistent topology face count"
        );

        let mut edge_map: DetHashMap<(u32, u32), u32> = DetHashMap::default();
        let mut edges: Vec<EdgeRec> = Vec::with_capacity(topo.indices.len() / 2);
        let mut corner_edges = Vec::with_capacity(topo.indices.len());
        for (fi, face) in faces.iter().enumerate() {
            ensure!(
                face.len() >= 3,
                "subsurf: face {} has fewer than three vertices",
                fi
            );
            for &v in face.iter() {
                ensure!((v as usize) < cur_v, "subsurf: vertex {} out of range", v);
            }
            let fi_u = u32::try_from(fi).map_err(|_| anyhow!("subsurf: too many faces"))?;
            for i in 0..face.len() {
                let a = face[i];
                let b = face[(i + 1) % face.len()];
                ensure!(a != b, "subsurf: degenerate edge");
                let key = edge_key(a, b);
                let idx = if let Some(&idx) = edge_map.get(&key) {
                    idx
                } else {
                    let idx = u32::try_from(edges.len())
                        .map_err(|_| anyhow!("subsurf: too many edges"))?;
                    edge_map.insert(key, idx);
                    edges.push(EdgeRec {
                        a: key.0,
                        b: key.1,
                        f0: u32::MAX,
                        f1: u32::MAX,
                        face_count: 0,
                        first_forward: a < b,
                        flipped: false,
                    });
                    idx
                };
                corner_edges.push(idx);
                let ed = edges
                    .get_mut(idx as usize)
                    .ok_or_else(|| anyhow!("subsurf: invalid edge index"))?;
                if ed.face_count == 0 {
                    ed.f0 = fi_u;
                } else if ed.face_count == 1 {
                    ed.f1 = fi_u;
                    ed.flipped = ed.first_forward == (a < b);
                }
                ed.face_count = ed
                    .face_count
                    .checked_add(1)
                    .ok_or_else(|| anyhow!("subsurf: edge face count overflow"))?;
            }
        }

        if level == 0 {
            source_has_two_faces_per_edge = edges.iter().all(|e| e.face_count == 2);
        }
        let e_count = edges.len();
        let f_count = faces.len();
        let new_v = cur_v
            .checked_add(e_count)
            .and_then(|x| x.checked_add(f_count))
            .ok_or_else(|| anyhow!("subsurf: vertex count overflow"))?;
        check_size(new_v)?;

        let new_face_count = faces.iter().try_fold(0usize, |acc, f| {
            acc.checked_add(f.len())
                .ok_or_else(|| anyhow!("subsurf: face count overflow"))
        })?;
        check_size(new_face_count)?;
        let new_idx_len = new_face_count
            .checked_mul(4)
            .ok_or_else(|| anyhow!("subsurf: index count overflow"))?;
        check_size(new_idx_len)?;

        let cur_v_u = u32::try_from(cur_v).map_err(|_| anyhow!("subsurf: too many vertices"))?;
        let e_count_u = u32::try_from(e_count).map_err(|_| anyhow!("subsurf: too many edges"))?;

        let mut vert_edge_offsets = vec![0u32; cur_v + 1];
        for ed in &edges {
            vert_edge_offsets[ed.a as usize + 1] += 1;
            vert_edge_offsets[ed.b as usize + 1] += 1;
        }
        for i in 0..cur_v {
            vert_edge_offsets[i + 1] += vert_edge_offsets[i];
        }
        let mut vert_edge_cursor = vert_edge_offsets[..cur_v].to_vec();
        let mut vert_edges = vec![0u32; vert_edge_offsets[cur_v] as usize];
        for (ei, ed) in edges.iter().enumerate() {
            let ei_u = u32::try_from(ei).map_err(|_| anyhow!("subsurf: too many edges"))?;
            for v in [ed.a, ed.b] {
                let dst = &mut vert_edge_cursor[v as usize];
                vert_edges[*dst as usize] = ei_u;
                *dst += 1;
            }
        }
        let mut vert_face_offsets = vec![0u32; cur_v + 1];
        for face in &faces {
            for &v in face.iter() {
                vert_face_offsets[v as usize + 1] += 1;
            }
        }
        for i in 0..cur_v {
            vert_face_offsets[i + 1] += vert_face_offsets[i];
        }
        let mut vert_face_cursor = vert_face_offsets[..cur_v].to_vec();
        let mut vert_faces = vec![0u32; vert_face_offsets[cur_v] as usize];
        for (fi, face) in faces.iter().enumerate() {
            let fi_u = u32::try_from(fi).map_err(|_| anyhow!("subsurf: too many faces"))?;
            for &v in face.iter() {
                let dst = &mut vert_face_cursor[v as usize];
                vert_faces[*dst as usize] = fi_u;
                *dst += 1;
            }
        }
        let mut stencil = Stencil {
            offsets: Vec::with_capacity(new_v + 1),
            ids: Vec::new(),
            weights: Vec::new(),
        };
        stencil.offsets.push(0);

        for vi in 0..cur_v {
            let v = vi as u32;
            atom.clear();
            if simple || pins.get(vi) == Some(&true) {
                atom.push((v, 1.0));
            } else {
                let inc_edges =
                    &vert_edges[vert_edge_offsets[vi] as usize..vert_edge_offsets[vi + 1] as usize];
                if inc_edges.is_empty() {
                    add_contrib(&mut atom, v, 1.0);
                } else {
                    let mut boundary = [0; 2];
                    let mut boundary_count = 0;
                    let mut non_manifold = 0;
                    for &ei in inc_edges {
                        let ed = edges
                            .get(ei as usize)
                            .ok_or_else(|| anyhow!("subsurf: invalid edge"))?;
                        // OpenSubdiv treats a non-manifold edge as an
                        // infinitely sharp crease, just like a boundary.
                        non_manifold += usize::from(ed.face_count > 2 || ed.flipped);
                        if ed.face_count != 2 || ed.flipped {
                            if let Some(edge) = boundary.get_mut(boundary_count) {
                                *edge = if ed.a == v { ed.b } else { ed.a };
                            }
                            boundary_count += 1;
                        }
                    }
                    if boundary_count != 0 {
                        if boundary_count == 2 && non_manifold != 1 {
                            add_contrib(&mut atom, v, 6.0 / 8.0);
                            add_contrib(&mut atom, boundary[0], 1.0 / 8.0);
                            add_contrib(&mut atom, boundary[1], 1.0 / 8.0);
                        } else if boundary_count == 1 && non_manifold == 0 {
                            add_contrib(&mut atom, v, 3.0 / 4.0);
                            add_contrib(&mut atom, boundary[0], 1.0 / 4.0);
                        } else {
                            add_contrib(&mut atom, v, 1.0);
                        }
                    } else {
                        let inc_faces = &vert_faces
                            [vert_face_offsets[vi] as usize..vert_face_offsets[vi + 1] as usize];
                        if inc_faces.is_empty() {
                            add_contrib(&mut atom, v, 1.0);
                        } else {
                            let n = inc_edges.len();
                            let n_f = n as f32;
                            let nf_f = inc_faces.len() as f32;
                            add_contrib(&mut atom, v, (n_f - 3.0) / n_f);
                            for &fi in inc_faces {
                                let face = faces
                                    .get(fi as usize)
                                    .ok_or_else(|| anyhow!("subsurf: invalid face"))?;
                                let w = 1.0 / (n_f * nf_f * face.len() as f32);
                                for &u in face.iter() {
                                    add_contrib(&mut atom, u, w);
                                }
                            }
                            let w_edge = 1.0 / (n_f * n_f);
                            for &ei in inc_edges {
                                let ed = edges
                                    .get(ei as usize)
                                    .ok_or_else(|| anyhow!("subsurf: invalid edge"))?;
                                add_contrib(&mut atom, ed.a, w_edge);
                                add_contrib(&mut atom, ed.b, w_edge);
                            }
                        }
                    }
                }
                normalize_atom(&mut atom);
            }
            stencil.push(&atom)?;
        }

        for ei in 0..e_count {
            let ed = edges
                .get(ei)
                .ok_or_else(|| anyhow!("subsurf: invalid edge"))?;
            atom.clear();
            if !simple && ed.face_count == 2 && !ed.flipped {
                atom.extend([(ed.a, 0.25), (ed.b, 0.25)]);
                let f0 = ed.f0 as usize;
                let f1 = ed.f1 as usize;
                for &fi in &[f0, f1] {
                    let face = faces
                        .get(fi)
                        .ok_or_else(|| anyhow!("subsurf: invalid adjacent face"))?;
                    let w = 0.25 / face.len() as f32;
                    for &u in face.iter() {
                        add_contrib(&mut atom, u, w);
                    }
                }
                normalize_atom(&mut atom);
            } else {
                atom.extend([(ed.a, 0.5), (ed.b, 0.5)]);
            }
            stencil.push(&atom)?;
        }

        for face in faces.iter() {
            let w = 1.0 / face.len() as f32;
            atom.clear();
            atom.extend(face.iter().map(|&v| (v, w)));
            normalize_atom(&mut atom);
            stencil.push(&atom)?;
        }
        ensure!(
            stencil.len() == new_v,
            "subsurf: stencil offset count mismatch"
        );

        let mut new_indices = Vec::with_capacity(new_idx_len);
        let mut new_face_offsets = Vec::with_capacity(new_face_count + 1);
        new_face_offsets.push(0);
        let mut new_owner = Vec::with_capacity(new_face_count);
        for (fi, face) in faces.iter().enumerate() {
            let owner = *cur_owner
                .get(fi)
                .ok_or_else(|| anyhow!("subsurf: missing face owner"))?;
            let fi_u = u32::try_from(fi).map_err(|_| anyhow!("subsurf: too many faces"))?;
            let fp = cur_v_u + e_count_u + fi_u;
            let start = topo.face_offsets[fi] as usize;
            let face_edges = &corner_edges[start..start + face.len()];
            let mut e_prev = *face_edges.last().unwrap();
            for (&v, &e_next) in face.iter().zip(face_edges) {
                new_indices.extend_from_slice(&[v, cur_v_u + e_next, fp, cur_v_u + e_prev]);
                new_face_offsets.push(
                    u32::try_from(new_indices.len())
                        .map_err(|_| anyhow!("subsurf: index overflow"))?,
                );
                new_owner.push(owner);
                e_prev = e_next;
            }
        }
        ensure!(
            new_indices.len() == new_idx_len,
            "subsurf: index count mismatch"
        );
        ensure!(
            new_owner.len() == new_face_count,
            "subsurf: face owner count mismatch"
        );

        cur_v = new_v;
        cur_faces = new_face_count;
        cur_indices = new_indices;
        cur_face_offsets = new_face_offsets;
        cur_owner = new_owner;
        stencils.push(stencil);
    }

    Ok(Plan {
        stencils,
        topology: Arc::new(Topology {
            indices: cur_indices,
            face_offsets: cur_face_offsets,
        }),
        face_owner: cur_owner,
        vertex_count: cur_v,
        source_has_two_faces_per_edge,
        cpu_topology: OnceLock::new(),
    })
}

impl Subsurf {
    pub fn apply(&self, e: &Engine, m: &Mesh) -> Result<Mesh> {
        self.apply_with_source_domain(e, m).map(|(mesh, _)| mesh)
    }

    /// Also report whether every used source edge has exactly two faces,
    /// a necessary condition for closed-manifold limit patch evaluation.
    pub fn apply_with_source_domain(&self, e: &Engine, m: &Mesh) -> Result<(Mesh, bool)> {
        m.validate()?;
        let orig_v = m.vertex_count();
        if self.levels == 0 || orig_v == 0 || m.topology.face_count() == 0 {
            return Ok((m.clone(), false));
        }
        ensure!(
            m.uvs.is_empty() || m.uvs.len() == orig_v,
            "subsurf: uv count does not match vertex count"
        );

        let mut out_faces = m.topology.indices.len();
        for _ in 1..self.levels {
            check_size(out_faces)?;
            out_faces *= 4;
        }
        check_size(out_faces)?;
        let plan = shared_plan(m, self.levels, self.simple)?;

        let (out_pos, out_uv) = if e.is_gpu() {
            let mut pos = m.positions.clone();
            let mut uv = if m.uvs.is_empty() {
                e.upload_owned(vec![Vec2::ZERO; orig_v])?
            } else {
                m.uvs.clone()
            };
            for stencil in &plan.stencils {
                let off = e.upload(&stencil.offsets)?;
                let ids = e.upload(&stencil.ids)?;
                let weights = e.upload(&stencil.weights)?;
                let next_pos = e.alloc::<Vec4>(stencil.len())?;
                let next_uv = e.alloc::<Vec2>(stencil.len())?;
                e.dispatch("subsurf", WGSL, stencil.len(),
                    &[&pos, &uv, &off, &ids, &weights, &next_pos, &next_uv])?;
                pos = next_pos;
                uv = next_uv;
            }
            (pos, uv)
        } else {
            let source_pos = m.positions.cpu()?;
            let source_uv = m.uvs.cpu()?;
            let (mut pos, mut next_pos) = (Vec::new(), Vec::new());
            let (mut uv, mut next_uv) = (Vec::new(), Vec::new());
            for (level, stencil) in plan.stencils.iter().enumerate() {
                let src = if level == 0 { source_pos } else { &pos };
                stencil.apply(|ids, weights| {
                    let mut p = Vec4::ZERO;
                    for (&i, &w) in ids.iter().zip(weights) {
                        p += src[i as usize] * w;
                    }
                    p.w = 1.;
                    p
                }, &mut next_pos);
                std::mem::swap(&mut pos, &mut next_pos);
                if !source_uv.is_empty() {
                    let src = if level == 0 { source_uv } else { &uv };
                    stencil.apply(|ids, weights| {
                        let mut p = Vec2::ZERO;
                        for (&i, &w) in ids.iter().zip(weights) {
                            p += src[i as usize] * w;
                        }
                        p
                    }, &mut next_uv);
                    std::mem::swap(&mut uv, &mut next_uv);
                }
            }
            (e.upload_owned(pos)?, e.upload_owned(uv)?)
        };

        let out_materials = gather(e, &m.materials, &plan.face_owner)?;
        let out_smooth = gather(e, &m.smooth, &plan.face_owner)?;
        let topology_buffers = (!e.is_gpu()).then(|| {
            plan.cpu_topology.get_or_init(|| (
                Buf::from_cpu(plan.topology.indices.clone()),
                Buf::from_cpu(plan.topology.face_offsets.clone()),
            )).clone()
        });
        let mesh = Mesh::from_parts_with_topology(
            e, out_pos, out_uv, Arc::clone(&plan.topology), out_materials, out_smooth, topology_buffers,
            !m.normals.is_empty(),
        )?;
        Ok((mesh, plan.source_has_two_faces_per_edge))
    }

    /// Source face index of every face produced by this subdivision.
    pub fn face_owner(&self, m: &Mesh) -> Result<Vec<u32>> {
        m.validate()?;
        let faces = m.topology.face_count();
        if self.levels == 0 || m.vertex_count() == 0 || faces == 0 {
            return Ok((0..faces as u32).collect());
        }
        let subdivisions = 4usize.checked_pow(self.levels - 1).ok_or_else(|| anyhow!("subsurf: too many faces"))?;
        let count = m.topology.indices.len().checked_mul(subdivisions).ok_or_else(|| anyhow!("subsurf: too many faces"))?;
        check_size(count)?;
        let mut owners = Vec::with_capacity(count);
        for (face, vertices) in m.topology.faces().enumerate() {
            owners.extend(std::iter::repeat_n(face as u32, vertices.len() * subdivisions));
        }
        Ok(owners)
    }

    /// Apply the subdivision vertex stencil to arbitrary per-point values.
    pub fn interpolate_points<const N: usize>(
        &self,
        m: &Mesh,
        values: &[[f32; N]],
    ) -> Result<Vec<[f32; N]>> {
        m.validate()?;
        ensure!(
            values.len() == m.vertex_count(),
            "subsurf: point value count does not match vertex count"
        );
        if self.levels == 0 || values.is_empty() || m.topology.face_count() == 0 {
            return Ok(values.to_vec());
        }
        let plan = shared_plan(m, self.levels, self.simple)?;
        let (mut out, mut next) = (Vec::new(), Vec::new());
        for (level, stencil) in plan.stencils.iter().enumerate() {
            let src = if level == 0 { values } else { &out };
            stencil.apply(|ids, weights| {
                let mut acc = [0.; N];
                for (&id, &weight) in ids.iter().zip(weights) {
                    for (slot, component) in acc.iter_mut().zip(src[id as usize]) {
                        *slot += component * weight;
                    }
                }
                acc
            }, &mut next);
            std::mem::swap(&mut out, &mut next);
        }
        ensure!(out.iter().flatten().all(|v| v.is_finite()), "subsurf: non-finite interpolated point");
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Engine;
    use crate::Vec3;

    fn quad() -> (Engine, Mesh) {
        let engine = Engine::cpu();
        let mut topology = Topology::default();
        topology.push(&[0, 1, 2, 3]);
        let positions = [
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(1.0, 0.0, 0.0),
            Vec3::new(1.0, 1.0, 0.0),
            Vec3::new(0.0, 1.0, 0.0),
        ];
        let mesh = Mesh::new(&engine, &positions, topology, &[]).unwrap();
        (engine, mesh)
    }

    #[test]
    fn subdivision_pins_only_disconnected_vertex_fans() -> Result<()> {
        let engine = Engine::cpu();
        let mut topology = Topology::default();
        let mut positions = vec![Vec3::ZERO];
        for i in 0..17u32 {
            let theta = i as f32 * std::f32::consts::TAU / 17.;
            positions.push(Vec3::new(theta.cos(), theta.sin(), 0.));
            topology.push(&[0, i + 1, (i + 1) % 17 + 1]);
        }
        let connected = Mesh::new(&engine, &positions, topology.clone(), &[])?;
        assert!(!subdivision_junctions(&connected)?.contains(&true));

        positions.extend([Vec3::Z, Vec3::X + Vec3::Z]);
        topology.push(&[0, 18, 19]);
        let disconnected = Mesh::new(&engine, &positions, topology, &[])?;
        let mut expected = vec![false; positions.len()];
        expected[0] = true;
        assert_eq!(subdivision_junctions(&disconnected)?, expected);
        Ok(())
    }

    #[test]
    fn point_stencils_and_face_owners_match_refinement() -> Result<()> {
        let (engine, mesh) = quad();
        let op = Subsurf {
            levels: 1,
            simple: false,
        };
        let out = op.apply(&engine, &mesh)?;
        let cage = Mesh::subdivision_cage(
            &engine, mesh.positions.clone(), (*mesh.topology).clone(),
            mesh.materials.clone(), mesh.smooth.clone(),
        )?;
        let polygon = op.apply(&engine, &cage)?;
        assert_eq!(polygon.positions.cpu()?, out.positions.cpu()?);
        assert!(Arc::ptr_eq(&polygon.topology, &out.topology));
        assert_eq!(polygon.materials.cpu()?, out.materials.cpu()?);
        assert_eq!(polygon.smooth.cpu()?, out.smooth.cpu()?);
        assert!(polygon.uvs.is_empty() && polygon.normals.is_empty());
        let scalar = [[0.0f32], [1.0], [1.0], [0.0]];
        let values = op.interpolate_points(&mesh, &scalar)?;
        assert_eq!(values.len(), out.vertex_count());
        let positions: Vec<_> = out
            .positions
            .cpu()?
            .iter()
            .map(|p| p.x)
            .collect();
        for (value, x) in values.iter().zip(positions) {
            assert!((value[0] - x).abs() < 1e-6);
        }
        let owners = op.face_owner(&mesh)?;
        assert_eq!(owners, vec![0; 4]);

        let shifted = mesh.with_positions(&engine, engine.upload_owned(
            mesh.positions.cpu()?.iter().map(|&p| p + Vec4::new(2., 0., 0., 0.)).collect(),
        )?)?;
        let shifted = op.apply(&engine, &shifted)?;
        assert!(Arc::ptr_eq(&out.topology, &shifted.topology));
        assert!(std::ptr::eq(out.indices.cpu()?, shifted.indices.cpu()?));
        assert!(std::ptr::eq(out.face_offsets.cpu()?, shifted.face_offsets.cpu()?));
        for (a, b) in out.positions.cpu()?.iter().zip(shifted.positions.cpu()?) {
            assert!((b.x - a.x - 2.).abs() < 1e-6);
        }

        let op2 = Subsurf {
            levels: 2,
            simple: false,
        };
        let out2 = op2.apply(&engine, &mesh)?;
        let values2 = op2.interpolate_points(&mesh, &scalar)?;
        assert_eq!(values2.len(), out2.vertex_count());
        let owners2 = op2.face_owner(&mesh)?;
        assert_eq!(owners2.len(), out2.topology.face_count());
        assert!(owners2.iter().all(|&owner| owner == 0));

        let simple = Subsurf {
            levels: 2,
            simple: true,
        };
        let simple_values = simple.interpolate_points(&mesh, &scalar)?;
        let simple_out = simple.apply(&engine, &mesh)?;
        assert_eq!(simple_values.len(), simple_out.vertex_count());
        assert!(simple_values.iter().all(|value| value[0].is_finite()));
        assert_eq!(simple_values[0], [0.0]);
        assert_eq!(simple_values[1], [1.0]);
        let simple_owners = simple.face_owner(&mesh)?;
        assert_eq!(simple_owners.len(), simple_out.topology.face_count());
        assert!(simple_owners.iter().all(|&owner| owner == 0));
        Ok(())
    }
}
