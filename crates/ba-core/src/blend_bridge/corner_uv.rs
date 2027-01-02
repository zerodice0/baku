//! Carry face-varying UVs alongside the evaluator's shared vertices. Splitting
//! the cage on attribute seams would introduce open edges in Solidify/Bevel.
use anyhow::{Context, Result, bail, ensure};
use ba_geonodes_gpu::{Array, Bevel, BevelMode, Mat4, Mesh, Mirror, Modifier, Topology, Vec3, Vec4};
use std::{collections::{HashMap, HashSet}, sync::Arc};
use crate::blend_bridge::shared_plan::SharedPlans;

type Uv = [f32; 2];

fn lerp_n<const N: usize>(a: [f32; N], b: [f32; N], t: f32) -> [f32; N] {
    std::array::from_fn(|k| a[k] + (b[k] - a[k]) * t)
}

fn avg_n<const N: usize>(face: &[[f32; N]]) -> [f32; N] {
    let denom = face.len() as f32;
    std::array::from_fn(|k| face.iter().map(|v| v[k]).sum::<f32>() / denom)
}

/// Both topologies have already been checked by the modifier engine.
pub(super) fn remap(op: &Modifier, before: &Mesh, after: &Mesh, uv: &[Uv]) -> Result<Vec<Uv>> {
    remap_corners(op, before, after, uv)
}

pub(super) fn remap_corners<const N: usize>(
    op: &Modifier,
    before: &Mesh,
    after: &Mesh,
    uv: &[[f32; N]],
) -> Result<Vec<[f32; N]>> {
    remap_corners_uv(op, before, after, uv, None)
}

/// Subdivision interpolates corner normals bilinearly within each ptex patch.
pub(super) fn subdivide_normals(
    values: &[[f32; 3]], topology: &Topology, levels: u32,
) -> Result<Vec<[f32; 3]>> {
    ensure!(values.len() == topology.indices.len() && levels > 0, "invalid subdivision normal domain");
    let write_face = |face: &[[f32; 3]], next: &mut Vec<[f32; 3]>, normalize_ptex: bool| {
        let normalize = |n: [f32; 3]| {
            if normalize_ptex { Vec3::from(n).normalize_or_zero().to_array() } else { n }
        };
        let center = normalize(avg_n(face));
        for (i, &point) in face.iter().enumerate() {
            let forward = face[(i + 1) % face.len()];
            let backward = face[(i + face.len() - 1) % face.len()];
            next.extend([point, normalize(lerp_n(point, forward, 0.5)), center,
                normalize(lerp_n(point, backward, 0.5))]);
        }
    };
    let mut current = Vec::with_capacity(values.len() * 4);
    for w in topology.face_offsets.windows(2) {
        let face = &values[w[0] as usize..w[1] as usize];
        write_face(face, &mut current, face.len() != 4);
    }
    for _ in 1..levels {
        let mut next = Vec::with_capacity(current.len() * 4);
        for quad in current.as_chunks::<4>().0 {
            write_face(quad, &mut next, false);
        }
        current = next;
    }
    for normal in &mut current {
        *normal = Vec3::from(*normal).normalize_or_zero().to_array();
    }
    Ok(current)
}

#[derive(Clone, Copy)]
pub(super) struct SubsurfUv<'a> {
    pub smooth: u8,
    pub quality: u32,
    pub point_creases: &'a [f32],
}

struct UvKey {
    input: [u8; 32],
    topology: Arc<Topology>,
    corners: usize,
    levels: u32,
    settings: Option<(u8, u32)>,
}

static UV_VALUES: SharedPlans<UvKey, Option<Arc<Vec<Uv>>>> = SharedPlans::new(8 << 20, 16);

pub(super) fn remap_uv(
    op: &Modifier, before: &Mesh, after: &Mesh, uv: &[Uv], settings: Option<SubsurfUv<'_>>,
) -> Result<Arc<Vec<Uv>>> {
    let Modifier::Subsurf(s) = op else {
        return remap_corner_attributes(op, before, after, uv, settings).map(Arc::from);
    };
    let settings = if s.simple { None } else { settings };
    let mode = settings.map(|s| (s.smooth, s.quality));
    let mut hash = blake3::Hasher::new();
    hash.update(bytemuck::cast_slice(uv));
    if let Some(s) = settings {
        hash.update(bytemuck::cast_slice(s.point_creases));
    }
    let input = *hash.finalize().as_bytes();
    let corners = after.topology.indices.len();
    if let Some(values) = UV_VALUES.get(
        |key| key.input == input && key.levels == s.levels && key.settings == mode
            && key.corners == corners && key.topology == before.topology,
        || UvKey { input, topology: Arc::clone(&before.topology), corners, levels: s.levels, settings: mode },
        || {
            let values = remap_corner_attributes(op, before, after, uv, settings).ok();
            let bytes = size_of::<UvKey>() + size_of_val(before.topology.indices.as_slice())
                + size_of_val(before.topology.face_offsets.as_slice())
                + values.as_ref().map_or(0, |values| size_of_val(values.as_slice()));
            (values.map(Arc::from), bytes)
        },
    ) {
        return Ok(values);
    }
    remap_corner_attributes(op, before, after, uv, settings).map(Arc::from)
}

pub fn remap_corners_uv<const N: usize>(
    op: &Modifier,
    before: &Mesh,
    after: &Mesh,
    uv: &[[f32; N]],
    subsurf_uv: Option<(u8, u32)>,
) -> Result<Vec<[f32; N]>> {
    remap_corner_attributes(op, before, after, uv,
        subsurf_uv.map(|(smooth, quality)| SubsurfUv { smooth, quality, point_creases: &[] }))
}

pub(super) fn remap_corner_attributes<const N: usize>(
    op: &Modifier,
    before: &Mesh,
    after: &Mesh,
    uv: &[[f32; N]],
    subsurf_uv: Option<SubsurfUv<'_>>,
) -> Result<Vec<[f32; N]>> {
    let src = &before.topology;
    let dst = &after.topology;
    ensure!(uv.len() == src.indices.len(), "invalid UV domain");
    let mut out = Vec::with_capacity(dst.indices.len());
    let corners = || {
        src.face_offsets
            .windows(2)
            .map(|pair| &uv[pair[0] as usize..pair[1] as usize])
    };
    match op {
        Modifier::Array(_) | Modifier::Mirror(_) => {
            let (copies, mirror, flip) = match op {
                Modifier::Array(a) => (a.count as usize, false, a.object.determinant() < 0.),
                Modifier::Mirror(m) if !m.bisect => {
                    (1usize << m.axes.iter().filter(|&&v| v).count(), true, false)
                }
                _ => bail!("bisected UV domain"),
            };
            // Neither planner reorders faces during welding. Replay its
            // corner mapping only if a collapsed face actually lost loops.
            if src.indices.len().checked_mul(copies) != Some(dst.indices.len()) {
                let values = match op {
                    Modifier::Array(a) => welded_array(a, before, uv, |value, _| value)?.0,
                    Modifier::Mirror(m) if !m.bisect => welded_mirror(m, before, uv)?.0,
                    _ => bail!("bisected UV domain"),
                };
                ensure!(
                    values.len() == dst.indices.len(),
                    "weld changed face domain"
                );
                out = values;
            } else {
                if matches!(op, Modifier::Array(a) if a.merge.is_none())
                    || matches!(op, Modifier::Mirror(m) if m.merge.is_none())
                {
                    ensure!(
                        dst.indices.starts_with(&src.indices),
                        "changed source topology"
                    );
                }
                for i in 0..copies {
                    if (mirror && i.count_ones() % 2 == 1) || (flip && i % 2 == 1) {
                        for face in corners() {
                            out.extend(face.iter().rev().copied());
                        }
                    } else {
                        out.extend_from_slice(uv);
                    }
                }
            }
        }
        Modifier::Solidify(_) => {
            out.extend_from_slice(uv);
            for face in corners() {
                out.extend(face.iter().rev().copied());
            }
            if out.len() < dst.indices.len() {
                // Each rim quad starts and ends on the outer layer. Look up
                // the oriented edge so the UV comes from its owning face.
                let mut edges = HashMap::new();
                for (face, values) in src.faces().zip(corners()) {
                    for i in 0..face.len() {
                        let j = (i + 1) % face.len();
                        edges.insert((face[i], face[j]), (values[i], values[j]));
                    }
                }
                for face in dst.faces().skip(2 * src.face_count()) {
                    ensure!(face.len() == 4, "invalid solidify rim");
                    let &(a, b) = edges.get(&(face[0], face[3])).context("unmapped rim")?;
                    out.extend([a, a, b, b]);
                }
            }
        }
        Modifier::Subsurf(s) => {
            if let Some(settings) = subsurf_uv
                && !s.simple
                && s.levels > 0
                && (1..=5).contains(&settings.smooth)
            {
                out = subsurf_fvar(before, s.levels, settings, uv)?;
            } else {
                let mut values = uv.to_vec();
                for level in 0..s.levels {
                    let mut next = Vec::with_capacity(values.len() * 4);
                    let mut subdivide = |face: &[[f32; N]]| {
                        let center = avg_n(face);
                        for (i, &p) in face.iter().enumerate() {
                            let mid = |j: usize| lerp_n(p, face[j % face.len()], 0.5);
                            next.extend([p, mid(i + 1), center, mid(i + face.len() - 1)]);
                        }
                    };
                    if level == 0 {
                        corners().for_each(subdivide)
                    } else {
                        for quad in values.as_chunks::<4>().0 {
                            subdivide(quad);
                        }
                    }
                    values = next;
                }
                out = values;
            }
        }
        Modifier::Bevel(Bevel {
            mode: BevelMode::Edges,
            segments,
            ..
        }) => {
            // The first vertices are the inset face corners. Each following
            // strip runs from the original face's edge to its twin. Read
            // endpoints from the emitted quads, without rebuilding adjacency.
            let mut vertices = uv.to_vec();
            ensure!(
                vertices.len() <= after.vertex_count() && *segments > 0,
                "invalid inset"
            );
            vertices.resize(after.vertex_count(), [0.; N]);
            let mut faces = dst.faces().skip(src.face_count());
            let mut strip = Vec::with_capacity(*segments as usize);
            for _ in 0..uv.len() / 2 {
                strip.clear();
                for _ in 0..*segments {
                    let quad = faces.next().context("missing bevel strip")?;
                    ensure!(quad.len() == 4, "invalid bevel strip");
                    strip.push(quad);
                }
                let last = strip.last().context("empty bevel strip")?;
                for (a, b) in [(1, 2), (0, 3)] {
                    let start = *uv
                        .get(strip[0][a] as usize)
                        .context("missing bevel start")?;
                    let end = *uv.get(last[b] as usize).context("missing bevel end")?;
                    for (i, quad) in strip.iter().enumerate().skip(1) {
                        vertices[quad[a] as usize] =
                            lerp_n(start, end, i as f32 / *segments as f32);
                    }
                }
            }
            out.extend(dst.indices.iter().map(|&i| vertices[i as usize]));
        }
        Modifier::Displace(_) => out.extend_from_slice(uv),
        _ => bail!("unsupported corner transfer"),
    }
    ensure!(
        out.len() == dst.indices.len() && out.iter().flatten().all(|v| v.is_finite()),
        "invalid evaluated UV domain"
    );
    Ok(out)
}
fn add_n<const N: usize>(a: &mut [f32; N], b: [f32; N], scale: f32) {
    for k in 0..N {
        a[k] += b[k] * scale;
    }
}

/// OpenSubdiv Catmull-Clark Face-Varying UV subdivision (`FVarLinearInterpolation`
/// mapped from Blender's `eSubsurfUVSmooth` 1..=5) evaluated to the limit surface.
fn subsurf_fvar<const N: usize>(
    before: &Mesh,
    levels: u32,
    settings: SubsurfUv<'_>,
    uv: &[[f32; N]],
) -> Result<Vec<[f32; N]>> {
    use super::eval::alembic_subd::{decay_after, sharpness};
    let SubsurfUv { smooth: uv_smooth, quality, point_creases } = settings;
    let src = &before.topology;
    let n_corners = src.indices.len();
    if n_corners == 0 {
        return Ok(Vec::new());
    }

    // 3D edge manifoldness: an FVar edge is smooth only if its underlying 3D
    // edge is also shared by two oppositely-oriented faces.
    let mut edge3d_info: HashMap<(u32, u32), (u32, i32)> = HashMap::new();
    for face in src.faces() {
        let m = face.len();
        for i in 0..m {
            let a = face[i];
            let b = face[(i + 1) % m];
            let entry = edge3d_info.entry(edge_key(a, b)).or_insert((0, 0));
            entry.0 += 1;
            entry.1 += if a < b { 1 } else { -1 };
        }
    }

    // Build initial FVar control cage welded by (3D vertex, exact UV bits).
    let mut fvar_lookup: HashMap<(u32, [u32; N]), u32> = HashMap::new();
    let mut cur_vals: Vec<[f32; N]> = Vec::new();
    let mut fvar_v3d: Vec<u32> = Vec::new();
    let mut v3d_charts: HashMap<u32, u32> = HashMap::new();
    let mut cur_indices: Vec<u32> = Vec::with_capacity(n_corners);
    for (c, &v3d) in src.indices.iter().enumerate() {
        let val = uv[c];
        let bits: [u32; N] =
            std::array::from_fn(|k| (if val[k] == 0.0 { 0.0f32 } else { val[k] }).to_bits());
        let fv = *fvar_lookup.entry((v3d, bits)).or_insert_with(|| {
            let id = cur_vals.len() as u32;
            cur_vals.push(val);
            fvar_v3d.push(v3d);
            *v3d_charts.entry(v3d).or_insert(0) += 1;
            id
        });
        cur_indices.push(fv);
    }
    let orig_fv = cur_vals.len();
    let corner_sharpness: Vec<_> = if point_creases.is_empty() { Vec::new() } else {
        fvar_v3d.iter().map(|&v| sharpness(point_creases.get(v as usize).copied().unwrap_or(0.0))).collect()
    };

    // Pin disconnected fans (bow-ties) and, for uv_smooth in 2..=3, 3D vertices
    // where >= 3 UV charts meet (junctions / darts).
    let mut pins = vec![false; orig_fv];
    {
        let mut parent: Vec<usize> = (0..n_corners).collect();
        fn root(parent: &mut [usize], mut i: usize) -> usize {
            while parent[i] != i {
                parent[i] = parent[parent[i]];
                i = parent[i];
            }
            i
        }
        let mut halves: HashMap<(u32, u32), usize> = HashMap::new();
        for pair in src.face_offsets.windows(2) {
            let start = pair[0] as usize;
            let face = &cur_indices[start..pair[1] as usize];
            let m = face.len();
            for (i, &v) in face.iter().enumerate() {
                for w in [face[(i + m - 1) % m], face[(i + 1) % m]] {
                    if let Some(&other) = halves.get(&(v, w)) {
                        let ra = root(&mut parent, start + i);
                        let rb = root(&mut parent, other);
                        parent[ra] = rb;
                    } else {
                        halves.insert((v, w), start + i);
                    }
                }
            }
        }
        let mut seen = vec![None; orig_fv];
        for (i, &fv) in cur_indices.iter().enumerate() {
            let comp = root(&mut parent, i);
            if let Some(old) = seen[fv as usize].replace(comp)
                && old != comp
            {
                pins[fv as usize] = true;
            }
        }
        if uv_smooth == 4 && point_creases.iter().all(|&crease| crease == 0.0)
            && edge3d_info.values().all(|&(count, balance)| count == 2 && balance == 0)
            && src.face_offsets.windows(2).all(|pair| pair[1] - pair[0] == 4)
        {
            // A single authored value can belong to several disconnected UV
            // fans. They share the value, not the patch's control topology.
            let mut split = HashMap::new();
            let faces = cur_indices.chunks_exact(4).enumerate().map(|(face, corners)| {
                corners.iter().enumerate().map(|(i, &fv)| {
                    if !pins[fv as usize] { return fv; }
                    let fan = root(&mut parent, face * 4 + i);
                    if seen[fv as usize] == Some(fan) { return fv; }
                    *split.entry((fv, fan)).or_insert_with(|| {
                        let id = cur_vals.len() as u32;
                        cur_vals.push(cur_vals[fv as usize]);
                        id
                    })
                }).collect()
            }).collect();
            if let Some(values) = super::eval::osd_limit::project_linear_boundary_fvar(
                src, faces, &cur_vals, levels, quality,
            ) {
                return Ok(values);
            }
            cur_vals.truncate(orig_fv);
        }
    }
    let orig_vals = cur_vals.clone();
    let mut cur_offsets = src.face_offsets.clone();
    if matches!(uv_smooth, 2 | 3) {
        for (fv, &v3d) in fvar_v3d.iter().enumerate() {
            if v3d_charts.get(&v3d).copied().unwrap_or(0) >= 3 {
                pins[fv] = true;
            }
        }
    }

    struct FvEdge {
        a: u32,
        b: u32,
        f0: u32,
        f1: u32,
        face_count: u32,
        first_forward: bool,
        flipped: bool,
        sharp_3d: bool,
    }

    for level in 0..levels {
        let cur_v = cur_vals.len();
        let f_count = cur_offsets.len().saturating_sub(1);
        let mut edge_map: HashMap<(u32, u32), u32> = HashMap::new();
        let mut edges: Vec<FvEdge> = Vec::new();
        for (fi, pair) in cur_offsets.windows(2).enumerate() {
            let face = &cur_indices[pair[0] as usize..pair[1] as usize];
            let m = face.len();
            let fi_u = fi as u32;
            for i in 0..m {
                let a = face[i];
                let b = face[(i + 1) % m];
                let key = edge_key(a, b);
                let ei = *edge_map.entry(key).or_insert_with(|| {
                    let id = edges.len() as u32;
                    let sharp_3d = level == 0
                        && edge3d_info
                            .get(&edge_key(
                                fvar_v3d[key.0 as usize],
                                fvar_v3d[key.1 as usize],
                            ))
                            .is_none_or(|&(cnt, bal)| cnt != 2 || bal != 0);
                    edges.push(FvEdge {
                        a: key.0,
                        b: key.1,
                        f0: u32::MAX,
                        f1: u32::MAX,
                        face_count: 0,
                        first_forward: a < b,
                        flipped: false,
                        sharp_3d,
                    });
                    id
                });
                let ed = &mut edges[ei as usize];
                if ed.face_count == 0 {
                    ed.f0 = fi_u;
                } else if ed.face_count == 1 {
                    ed.f1 = fi_u;
                    ed.flipped = ed.first_forward == (a < b);
                }
                ed.face_count += 1;
            }
        }

        let e_count = edges.len();
        let mut face_pts = Vec::with_capacity(f_count);
        for pair in cur_offsets.windows(2) {
            let face = &cur_indices[pair[0] as usize..pair[1] as usize];
            let mut acc = [0.0f32; N];
            for &fv in face {
                add_n(&mut acc, cur_vals[fv as usize], 1.0);
            }
            let inv = 1.0 / face.len() as f32;
            for v in &mut acc {
                *v *= inv;
            }
            face_pts.push(acc);
        }

        let mut edge_pts = Vec::with_capacity(e_count);
        for ed in &edges {
            let smooth_edge = ed.face_count == 2 && !ed.flipped && !ed.sharp_3d;
            if smooth_edge {
                let mut acc = [0.0f32; N];
                add_n(&mut acc, cur_vals[ed.a as usize], 0.25);
                add_n(&mut acc, cur_vals[ed.b as usize], 0.25);
                add_n(&mut acc, face_pts[ed.f0 as usize], 0.25);
                add_n(&mut acc, face_pts[ed.f1 as usize], 0.25);
                edge_pts.push(acc);
            } else {
                edge_pts.push(lerp_n(
                    cur_vals[ed.a as usize],
                    cur_vals[ed.b as usize],
                    0.5,
                ));
            }
        }

        let mut vert_edges = vec![Vec::<u32>::new(); cur_v];
        for (ei, ed) in edges.iter().enumerate() {
            vert_edges[ed.a as usize].push(ei as u32);
            vert_edges[ed.b as usize].push(ei as u32);
        }
        let mut vert_faces = vec![Vec::<u32>::new(); cur_v];
        for (fi, pair) in cur_offsets.windows(2).enumerate() {
            for &fv in &cur_indices[pair[0] as usize..pair[1] as usize] {
                vert_faces[fv as usize].push(fi as u32);
            }
        }

        let mut next_vals = Vec::with_capacity(cur_v + e_count + f_count);
        for vi in 0..cur_v {
            let p = cur_vals[vi];
            let crease = decay_after(corner_sharpness.get(vi).copied().unwrap_or(0.0), level).min(1.0);
            let blend = |q: [f32; N]| if crease == 0.0 { q } else if crease == 1.0 { p } else {
                std::array::from_fn(|k| p[k] + (1.0 - crease) * (q[k] - p[k]))
            };
            if pins.get(vi) == Some(&true) {
                next_vals.push(p);
                continue;
            }
            let inc_e = &vert_edges[vi];
            let inc_f = &vert_faces[vi];
            if inc_e.is_empty() || inc_f.is_empty() {
                next_vals.push(p);
                continue;
            }
            let mut boundary = Vec::new();
            let mut non_manifold = 0usize;
            for &ei in inc_e {
                let ed = &edges[ei as usize];
                let nm = ed.face_count > 2 || ed.flipped || ed.sharp_3d;
                non_manifold += usize::from(nm);
                if ed.face_count != 2 || ed.flipped || ed.sharp_3d {
                    boundary.push(if ed.a == vi as u32 { ed.b } else { ed.a });
                }
            }
            if !boundary.is_empty() {
                if uv_smooth == 4
                    || (uv_smooth != 5 && inc_f.len() == 1)
                    || boundary.len() != 2
                    || non_manifold == 1
                {
                    next_vals.push(p);
                } else {
                    let mut acc = [0.0f32; N];
                    add_n(&mut acc, p, 0.75);
                    add_n(&mut acc, cur_vals[boundary[0] as usize], 0.125);
                    add_n(&mut acc, cur_vals[boundary[1] as usize], 0.125);
                    next_vals.push(blend(acc));
                }
            } else {
                let n_e = inc_e.len() as f32;
                let n_f = inc_f.len() as f32;
                let mut acc = [0.0f32; N];
                add_n(&mut acc, p, (n_e - 2.0) / n_e);
                let wf = 1.0 / (n_e * n_f);
                for &fi in inc_f {
                    add_n(&mut acc, face_pts[fi as usize], wf);
                }
                let we = 1.0 / (n_e * n_e);
                for &ei in inc_e {
                    let ed = &edges[ei as usize];
                    let nbr = if ed.a == vi as u32 { ed.b } else { ed.a };
                    add_n(&mut acc, cur_vals[nbr as usize], we);
                }
                next_vals.push(blend(acc));
            }
        }
        next_vals.extend(edge_pts);
        next_vals.extend(face_pts);

        let cur_v_u = cur_v as u32;
        let e_count_u = e_count as u32;
        let mut next_indices = Vec::with_capacity(cur_indices.len() * 4);
        let mut next_offsets = Vec::with_capacity(cur_indices.len() + 1);
        next_offsets.push(0);
        for (fi, pair) in cur_offsets.windows(2).enumerate() {
            let face = &cur_indices[pair[0] as usize..pair[1] as usize];
            let fp = cur_v_u + e_count_u + fi as u32;
            let m = face.len();
            for i in 0..m {
                let v = face[i];
                let e_next = edge_map[&edge_key(v, face[(i + 1) % m])];
                let e_prev = edge_map[&edge_key(face[(i + m - 1) % m], v)];
                next_indices.extend_from_slice(&[v, cur_v_u + e_next, fp, cur_v_u + e_prev]);
                next_offsets.push(next_indices.len() as u32);
            }
        }
        cur_vals = next_vals;
        cur_indices = next_indices;
        cur_offsets = next_offsets;
    }

    // Project level-`levels` all-quad FVar cage to the Catmull-Clark limit surface.
    let nv = cur_vals.len();
    let mut valence = vec![0u32; nv];
    let mut neighbors = vec![[0.0f32; N]; nv];
    let mut diagonals = vec![[0.0f32; N]; nv];
    let mut boundary_sum = vec![[0.0f32; N]; nv];
    let mut ends = vec![0u32; nv];
    let mut non_manifold = vec![0u32; nv];
    let mut incidence: HashMap<(u32, u32), (u32, i32)> = HashMap::new();
    for quad in cur_indices.as_chunks::<4>().0 {
        for i in 0..4 {
            let a = quad[i];
            let b = quad[(i + 1) % 4];
            let d = quad[(i + 2) % 4];
            valence[a as usize] += 1;
            add_n(&mut neighbors[a as usize], cur_vals[b as usize], 1.0);
            add_n(&mut diagonals[a as usize], cur_vals[d as usize], 1.0);
            let entry = incidence.entry(edge_key(a, b)).or_insert((0, 0));
            entry.0 += 1;
            entry.1 += if a < b { 1 } else { -1 };
        }
    }
    for ((a, b), (cnt, bal)) in incidence {
        if cnt == 2 && bal == 0 {
            continue;
        }
        for (v, w) in [(a, b), (b, a)] {
            ends[v as usize] += 1;
            non_manifold[v as usize] += u32::from(cnt >= 2);
            add_n(&mut boundary_sum[v as usize], cur_vals[w as usize], 1.0);
        }
    }
    let corner_iso_weight = 0.25f32.powi(quality as i32);
    let mut limit_vals = Vec::with_capacity(nv);
    for i in 0..nv {
        let p = cur_vals[i];
        let val = valence[i];
        let n = val as f32;
        let pt = if pins.get(i) == Some(&true) {
            p
        } else if ends[i] == 0 && val >= 3 {
            let denom = n * (n + 5.0);
            std::array::from_fn(|k| {
                (p[k] * (n * n) + 4.0 * neighbors[i][k] + diagonals[i][k]) / denom
            })
        } else if ends[i] == 2
            && non_manifold[i] != 1
            && uv_smooth != 4
            && !(uv_smooth != 5 && val == 1)
        {
            let lim: [f32; N] = std::array::from_fn(|k| (4.0 * p[k] + boundary_sum[i][k]) / 6.0);
            if uv_smooth == 5 && val == 1
                && let Some(&orig) = orig_vals.get(i)
            {
                if let Some(&authored) = corner_sharpness.get(i).filter(|&&w| w > 0.0) {
                    // Gregory endcaps at a single-face corner interpolate
                    // the isolation cage, not the smooth boundary limit.
                    let mut point = p;
                    let mut neighbors = boundary_sum[i];
                    for level in levels..quality {
                        let smooth = 0.125 * (1.0 - decay_after(authored, level).min(1.0));
                        let prev = point;
                        point = std::array::from_fn(|k| prev[k] + smooth * (neighbors[k] - 2.0 * prev[k]));
                        neighbors = std::array::from_fn(|k| 0.5 * neighbors[k] + prev[k]);
                    }
                    point
                } else {
                    std::array::from_fn(|k| lim[k] + (orig[k] - lim[k]) * corner_iso_weight)
                }
            } else {
                lim
            }
        } else {
            p
        };
        limit_vals.push(pt);
    }

    Ok(cur_indices
        .iter()
        .map(|&fv| limit_vals[fv as usize])
        .collect())
}

fn uf_find(parent: &mut [u32], mut x: u32) -> u32 {
    while parent[x as usize] != x {
        let p = parent[x as usize];
        parent[x as usize] = parent[p as usize];
        x = p;
    }
    x
}

fn uf_union(parent: &mut [u32], rank: &mut [u8], a: u32, b: u32) {
    let mut ra = uf_find(parent, a);
    let mut rb = uf_find(parent, b);
    if ra == rb {
        return;
    }
    let ia = ra as usize;
    let ib = rb as usize;
    if rank[ia] < rank[ib] {
        std::mem::swap(&mut ra, &mut rb);
    }
    parent[rb as usize] = ra;
    if rank[ia] == rank[ib] {
        rank[ia] = rank[ia].saturating_add(1);
    }
}

fn welded_array_roots(a: &Array, before: &Mesh) -> Result<(usize, usize, Vec<u32>)> {
    let threshold = a.merge.context("missing array merge")?;
    ensure!(
        threshold.is_finite() && threshold > 0.0,
        "array merge threshold must be positive"
    );
    let n = before.vertex_count();
    if n == 0 {
        return Ok((0, a.count as usize, Vec::new()));
    }
    let count = a.count as usize;
    let pos = before.positions.cpu()?;
    let mut lo = Vec3::new(f32::INFINITY, f32::INFINITY, f32::INFINITY);
    let mut hi = Vec3::new(f32::NEG_INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY);
    for p in pos {
        let v = p.truncate();
        lo = lo.min(v);
        hi = hi.max(v);
    }
    let size = hi - lo;
    let base_offset = a.constant + a.relative * size;
    let step = Mat4::from_translation(base_offset) * a.object;
    let mut out_pos = Vec::with_capacity(pos.len() * count);
    let mut xf = Mat4::IDENTITY;
    for _ in 0..count {
        out_pos.extend(pos.iter().map(|p| xf * *p));
        xf *= step;
    }
    let total = out_pos.len();
    let mut parent: Vec<u32> = (0..total as u32).collect();
    let mut rank = vec![0u8; total];
    let th2 = threshold * threshold;
    for copy in 0..count.saturating_sub(1) {
        let prev_base = copy * n;
        let next_base = prev_base + n;
        let mut grid: HashMap<(i64, i64, i64), Vec<u32>> = HashMap::new();
        for (j, p) in out_pos[prev_base..prev_base + n].iter().enumerate() {
            let key = (
                (p.x / threshold).floor() as i64,
                (p.y / threshold).floor() as i64,
                (p.z / threshold).floor() as i64,
            );
            grid.entry(key).or_default().push((prev_base + j) as u32);
        }
        for (j, p) in out_pos[next_base..next_base + n].iter().enumerate() {
            let cx = (p.x / threshold).floor() as i64;
            let cy = (p.y / threshold).floor() as i64;
            let cz = (p.z / threshold).floor() as i64;
            for dx in -1i64..=1 {
                for dy in -1i64..=1 {
                    for dz in -1i64..=1 {
                        let key = (
                            cx.saturating_add(dx),
                            cy.saturating_add(dy),
                            cz.saturating_add(dz),
                        );
                        if let Some(cell) = grid.get(&key) {
                            for &prev_idx in cell {
                                let q = out_pos[prev_idx as usize];
                                let d = *p - q;
                                if d.length_squared() <= th2 {
                                    uf_union(
                                        &mut parent,
                                        &mut rank,
                                        prev_idx,
                                        (next_base + j) as u32,
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    let mut remap = vec![0u32; total];
    for (old, slot) in remap.iter_mut().enumerate() {
        *slot = uf_find(&mut parent, old as u32);
    }
    Ok((n, count, remap))
}

pub(super) fn array_uv(
    op: &Modifier, before: &Mesh, after: &Mesh, uv: &[Uv], offset: Uv,
) -> Result<Vec<Uv>> {
    let Modifier::Array(array) = op else { unreachable!() };
    let translate = |[u, v]: Uv, copy: usize| {
        if copy == 0 { [u, v] } else { [u + offset[0] * copy as f32, v + offset[1] * copy as f32] }
    };
    if uv.len().checked_mul(array.count as usize) == Some(after.topology.indices.len()) {
        let mut values = remap_corners(op, before, after, uv)?;
        if !uv.is_empty() {
            for (copy, values) in values.chunks_exact_mut(uv.len()).enumerate().skip(1) {
                for uv in values { *uv = translate(*uv, copy); }
            }
        }
        Ok(values)
    } else {
        let (values, _) = welded_array(array, before, uv, translate)?;
        ensure!(values.len() == after.topology.indices.len(), "weld changed face domain");
        Ok(values)
    }
}

/// For each output point of a welded Array the source point it copies, and the
/// output point of every copied point.
pub(super) fn welded_array_points(a: &Array, before: &Mesh) -> Result<(Vec<usize>, Vec<u32>)> {
    let (n, _, roots) = welded_array_roots(a, before)?;
    let mut ids = vec![u32::MAX; roots.len()];
    let mut sources = Vec::new();
    let mut output = Vec::with_capacity(roots.len());
    for (i, &root) in roots.iter().enumerate() {
        let id = &mut ids[root as usize];
        if *id == u32::MAX {
            *id = sources.len() as u32;
            sources.push(i % n);
        }
        output.push(*id);
    }
    Ok((sources, output))
}

fn welded_array<const N: usize>(
    a: &Array,
    before: &Mesh,
    uv: &[[f32; N]],
    transform: impl Fn([f32; N], usize) -> [f32; N],
) -> Result<(Vec<[f32; N]>, Vec<u32>)> {
    let (n, count, remap) = welded_array_roots(a, before)?;
    if n == 0 {
        return Ok((Vec::new(), Vec::new()));
    }
    let src_corners: Vec<&[[f32; N]]> = src_corners(before, uv);
    let flip = a.object.determinant() < 0.0;
    let mut out = Vec::with_capacity(uv.len() * count);
    let mut sources = Vec::new();
    for copy in 0..count {
        let v_off = (copy * n) as u32;
        let reversed = copy % 2 == 1 && flip;
        for (fi, face) in before.topology.faces().enumerate() {
            let values = src_corners[fi];
            let len = face.len();
            let mut seen = HashSet::new();
            let mut kept = Vec::with_capacity(len);
            for k in 0..len {
                let j = if reversed { len - 1 - k } else { k };
                let root = remap[(v_off + face[j]) as usize];
                if seen.insert(root) {
                    kept.push(transform(values[j], copy));
                }
            }
            if kept.len() >= 3 {
                out.extend(kept);
                sources.push(fi as u32);
            }
        }
    }
    Ok((out, sources))
}

fn welded_mirror_state(m: &Mirror, before: &Mesh) -> Result<(usize, Vec<u32>)> {
    let threshold = m.merge.context("missing mirror merge")?;
    ensure!(
        threshold.is_finite() && threshold >= 0.0,
        "mirror merge threshold must be non-negative"
    );
    let active: Vec<usize> = m
        .axes
        .iter()
        .enumerate()
        .filter_map(|(i, &on)| on.then_some(i))
        .collect();
    let n = before.vertex_count();
    if active.is_empty() {
        return Ok((0, Vec::new()));
    }
    if n == 0 {
        return Ok((1, Vec::new()));
    }
    let copies = 1usize << active.len();
    let pos = before.positions.cpu()?;
    let mut out_pos = Vec::with_capacity(n * copies);
    for copy in 0..copies {
        let mut signs = [1.0f32; 3];
        for (bit, &ax) in active.iter().enumerate() {
            if (copy >> bit) & 1 == 1 {
                signs[ax] = -1.0;
            }
        }
        for p in pos {
            out_pos.push(Vec4::new(
                p.x * signs[0],
                p.y * signs[1],
                p.z * signs[2],
                p.w,
            ));
        }
    }
    let mut seam = vec![false; out_pos.len()];
    for (i, p) in out_pos.iter_mut().enumerate() {
        for &ax in &active {
            let c = match ax {
                0 => p.x,
                1 => p.y,
                _ => p.z,
            };
            if c.abs() <= threshold {
                match ax {
                    0 => p.x = 0.0,
                    1 => p.y = 0.0,
                    _ => p.z = 0.0,
                }
                seam[i] = true;
            }
        }
    }
    let key = |p: Vec4| {
        let bits = |x: f32| {
            if x == 0.0 {
                0.0f32.to_bits()
            } else {
                x.to_bits()
            }
        };
        [bits(p.x), bits(p.y), bits(p.z), bits(p.w)]
    };
    let mut map: HashMap<[u32; 4], u32> = HashMap::new();
    let mut remap: Vec<u32> = (0..out_pos.len() as u32).collect();
    for i in 0..out_pos.len() {
        if seam[i] {
            let k = key(out_pos[i]);
            if let Some(&root) = map.get(&k) {
                remap[i] = root;
            } else {
                map.insert(k, i as u32);
            }
        }
    }
    Ok((copies, remap))
}

fn welded_mirror<const N: usize>(
    m: &Mirror,
    before: &Mesh,
    uv: &[[f32; N]],
) -> Result<(Vec<[f32; N]>, Vec<u32>)> {
    let active: Vec<usize> = m
        .axes
        .iter()
        .enumerate()
        .filter_map(|(i, &on)| on.then_some(i))
        .collect();
    let n = before.vertex_count();
    if active.is_empty() || n == 0 {
        return Ok((
            if active.is_empty() {
                uv.to_vec()
            } else {
                Vec::new()
            },
            if active.is_empty() {
                (0..before.topology.face_count() as u32).collect()
            } else {
                Vec::new()
            },
        ));
    }
    let (copies, remap) = welded_mirror_state(m, before)?;
    let src_corners = src_corners(before, uv);
    let mut out = Vec::new();
    let mut sources = Vec::new();
    for copy in 0..copies {
        let base = (copy * n) as u32;
        let odd = copy.count_ones() % 2 == 1;
        for (fi, face) in before.topology.faces().enumerate() {
            let values = src_corners[fi];
            let len = face.len();
            let mut roots = Vec::with_capacity(len);
            let mut kept = Vec::with_capacity(len);
            for k in 0..len {
                let j = if odd { len - 1 - k } else { k };
                let r = remap[(base + face[j]) as usize];
                if !roots.contains(&r) {
                    roots.push(r);
                    kept.push(values[j]);
                }
            }
            if roots.len() > 1 && roots.first() == roots.last() {
                roots.pop();
                kept.pop();
            }
            if roots.len() >= 3 {
                out.extend(kept);
                sources.push(fi as u32);
            }
        }
    }
    Ok((out, sources))
}

fn src_corners<'a, const N: usize>(before: &'a Mesh, uv: &'a [[f32; N]]) -> Vec<&'a [[f32; N]]> {
    before
        .topology
        .face_offsets
        .windows(2)
        .map(|pair| &uv[pair[0] as usize..pair[1] as usize])
        .collect()
}

fn edge_key(a: u32, b: u32) -> (u32, u32) {
    if a < b { (a, b) } else { (b, a) }
}

#[allow(clippy::type_complexity)]
pub(super) fn subsurf_step_topology(
    cur_v: usize,
    indices: &[u32],
    face_offsets: &[u32],
) -> (Vec<(u32, u32)>, Vec<u32>, Vec<u32>, usize) {
    let face_count = face_offsets.len().saturating_sub(1);
    let mut edges = Vec::new();
    let mut edge_map = HashMap::new();
    for pair in face_offsets.windows(2) {
        let face = &indices[pair[0] as usize..pair[1] as usize];
        let n = face.len();
        for i in 0..n {
            let key = edge_key(face[i], face[(i + 1) % n]);
            edge_map.entry(key).or_insert_with(|| {
                let id = edges.len() as u32;
                edges.push(key);
                id
            });
        }
    }
    let e_count = edges.len();
    let cur_v_u = cur_v as u32;
    let e_count_u = e_count as u32;
    let mut new_indices = Vec::with_capacity(indices.len() * 4);
    let mut new_offsets = Vec::with_capacity(indices.len() + 1);
    new_offsets.push(0);
    for (fi, pair) in face_offsets.windows(2).enumerate() {
        let face = &indices[pair[0] as usize..pair[1] as usize];
        let fp = cur_v_u + e_count_u + fi as u32;
        let n = face.len();
        for i in 0..n {
            let v = face[i];
            let e_next = edge_map[&edge_key(v, face[(i + 1) % n])];
            let e_prev = edge_map[&edge_key(face[(i + n - 1) % n], v)];
            new_indices.extend_from_slice(&[v, cur_v_u + e_next, fp, cur_v_u + e_prev]);
            new_offsets.push(new_indices.len() as u32);
        }
    }
    (
        edges,
        new_indices,
        new_offsets,
        cur_v + e_count + face_count,
    )
}

pub(super) fn remap_points<const N: usize>(
    op: &Modifier,
    before: &Mesh,
    after: &Mesh,
    pts: &[[f32; N]],
) -> Result<Vec<[f32; N]>> {
    ensure!(pts.len() == before.vertex_count(), "invalid point domain");
    let out = match op {
        Modifier::Displace(_) => pts.to_vec(),
        Modifier::Solidify(_) => [pts, pts].concat(),
        Modifier::Array(a) => {
            let copies = a.count as usize;
            ensure!(
                before.vertex_count().checked_mul(copies) == Some(after.vertex_count()),
                "welded array point transfer"
            );
            let mut v = Vec::with_capacity(after.vertex_count());
            for _ in 0..copies {
                v.extend_from_slice(pts);
            }
            v
        }
        Modifier::Subsurf(s) => {
            let mut values = pts.to_vec();
            let mut cur_v = before.vertex_count();
            let mut cur_indices = before.topology.indices.clone();
            let mut cur_offsets = before.topology.face_offsets.clone();
            for _ in 0..s.levels {
                let (edges, next_indices, next_offsets, next_v) =
                    subsurf_step_topology(cur_v, &cur_indices, &cur_offsets);
                let mut next = Vec::with_capacity(next_v);
                next.extend_from_slice(&values);
                for &(a, b) in &edges {
                    next.push(lerp_n(values[a as usize], values[b as usize], 0.5));
                }
                for pair in cur_offsets.windows(2) {
                    let face = &cur_indices[pair[0] as usize..pair[1] as usize];
                    let denom = face.len() as f32;
                    next.push(std::array::from_fn(|k| {
                        face.iter().map(|&vi| values[vi as usize][k]).sum::<f32>() / denom
                    }));
                }
                values = next;
                cur_v = next_v;
                cur_indices = next_indices;
                cur_offsets = next_offsets;
            }
            values
        }
        _ => bail!("unsupported point transfer"),
    };
    ensure!(
        out.len() == after.vertex_count() && out.iter().flatten().all(|v| v.is_finite()),
        "invalid evaluated point domain"
    );
    Ok(out)
}

fn solidify_face_sources(before: &Mesh) -> Vec<u32> {
    let faces = before.topology.face_count();
    let mut counts: HashMap<(u32, u32), u32> = HashMap::new();
    for face in before.topology.faces() {
        let n = face.len();
        if n < 2 {
            continue;
        }
        for i in 0..n {
            let a = face[i];
            let b = face[(i + 1) % n];
            if a != b {
                *counts.entry(edge_key(a, b)).or_default() += 1;
            }
        }
    }
    let mut sources = Vec::with_capacity(faces * 2);
    for f in 0..faces as u32 {
        sources.push(f);
    }
    for f in 0..faces as u32 {
        sources.push(f);
    }
    for (f, face) in before.topology.faces().enumerate() {
        let n = face.len();
        if n < 2 {
            continue;
        }
        for i in 0..n {
            let a = face[i];
            let b = face[(i + 1) % n];
            if a != b && counts.get(&edge_key(a, b)) == Some(&1) {
                sources.push(f as u32);
            }
        }
    }
    sources
}

fn welded_array_face_sources(a: &Array, before: &Mesh) -> Result<Vec<u32>> {
    let (n, count, remap) = welded_array_roots(a, before)?;
    if n == 0 {
        return Ok(Vec::new());
    }
    let flip = a.object.determinant() < 0.0;
    let mut sources = Vec::new();
    for copy in 0..count {
        let v_off = (copy * n) as u32;
        let reversed = copy % 2 == 1 && flip;
        for (fi, face) in before.topology.faces().enumerate() {
            let len = face.len();
            let mut seen = HashSet::new();
            let mut kept = 0usize;
            for k in 0..len {
                let j = if reversed { len - 1 - k } else { k };
                let root = remap[(v_off + face[j]) as usize];
                if seen.insert(root) {
                    kept += 1;
                }
            }
            if kept >= 3 {
                sources.push(fi as u32);
            }
        }
    }
    Ok(sources)
}

fn welded_mirror_face_sources(m: &Mirror, before: &Mesh) -> Result<Vec<u32>> {
    let active: Vec<usize> = m
        .axes
        .iter()
        .enumerate()
        .filter_map(|(i, &on)| on.then_some(i))
        .collect();
    let n = before.vertex_count();
    if active.is_empty() {
        return Ok((0..before.topology.face_count() as u32).collect());
    }
    if n == 0 {
        return Ok(Vec::new());
    }
    let (copies, remap) = welded_mirror_state(m, before)?;
    let mut sources = Vec::new();
    for copy in 0..copies {
        let base = (copy * n) as u32;
        let odd = copy.count_ones() % 2 == 1;
        for (fi, face) in before.topology.faces().enumerate() {
            let len = face.len();
            let mut roots = Vec::new();
            for k in 0..len {
                let j = if odd { len - 1 - k } else { k };
                let r = remap[(base + face[j]) as usize];
                if !roots.contains(&r) {
                    roots.push(r);
                }
            }
            if roots.len() > 1 && roots.first() == roots.last() {
                roots.pop();
            }
            if roots.len() >= 3 {
                sources.push(fi as u32);
            }
        }
    }
    Ok(sources)
}

pub(super) fn remap_faces<const N: usize>(
    op: &Modifier,
    before: &Mesh,
    after: &Mesh,
    faces: &[[f32; N]],
) -> Result<Vec<[f32; N]>> {
    ensure!(
        faces.len() == before.topology.face_count(),
        "invalid face domain"
    );
    let sources: Vec<u32> = match op {
        Modifier::Displace(_) => (0..faces.len() as u32).collect(),
        Modifier::Solidify(_) => solidify_face_sources(before),
        Modifier::Subsurf(s) => s.face_owner(before)?,
        Modifier::Array(a) => {
            if a.merge.is_none() {
                let mut sources = Vec::with_capacity(faces.len() * a.count as usize);
                for _ in 0..a.count {
                    sources.extend(0..faces.len() as u32);
                }
                sources
            } else {
                welded_array_face_sources(a, before)?
            }
        }
        Modifier::Mirror(m) if !m.bisect => {
            if m.merge.is_some() {
                welded_mirror_face_sources(m, before)?
            } else {
                let copies = 1usize << m.axes.iter().filter(|&&axis| axis).count();
                let mut sources = Vec::with_capacity(faces.len() * copies);
                for _ in 0..copies {
                    sources.extend(0..faces.len() as u32);
                }
                sources
            }
        }
        _ => bail!("unsupported face transfer"),
    };
    let mut out = Vec::with_capacity(sources.len());
    for source in sources {
        let value = *faces
            .get(source as usize)
            .context("missing face source")?;
        out.push(value);
    }
    ensure!(
        out.len() == after.topology.face_count() && out.iter().flatten().all(|v| v.is_finite()),
        "invalid evaluated face domain"
    );
    Ok(out)
}

fn mix_weight_lists(lists: &[&[(u32, f32)]], mixed: &mut Vec<(u32, f32)>) {
    let factor = 1.0 / lists.len() as f32;
    let start = mixed.len();
    for list in lists {
        for &(group, w) in *list {
            if w == 0.0 {
                continue;
            }
            if let Some(slot) = mixed[start..].iter_mut().find(|(g, _)| *g == group) {
                slot.1 += w * factor;
            } else {
                mixed.push((group, w * factor));
            }
        }
    }
    let mut end = start;
    for i in start..mixed.len() {
        if mixed[i].1 != 0. {
            mixed[end] = mixed[i];
            end += 1;
        }
    }
    mixed.truncate(end);
}

pub(super) fn remap_weights(
    op: &Modifier,
    before: &Mesh,
    after: &Mesh,
    weights: &ba_blend::mesh::DeformWeights,
) -> Result<ba_blend::mesh::DeformWeights> {
    ensure!(
        weights.len() == before.vertex_count(),
        "invalid weight domain"
    );
    let out = match op {
        Modifier::Displace(_) => weights.clone(),
        Modifier::Solidify(_) => weights.iter().chain(weights.iter()).collect(),
        Modifier::Array(a) => {
            let copies = a.count as usize;
            ensure!(
                before.vertex_count().checked_mul(copies) == Some(after.vertex_count()),
                "welded array weight transfer"
            );
            ba_blend::mesh::DeformWeights::from_rows(
                after.vertex_count(), weights.entry_count().saturating_mul(copies),
                |i, out| out.extend_from_slice(&weights[i % weights.len()]),
            )
        }
        Modifier::Subsurf(s) => {
            let mut values = weights.clone();
            let mut cur_v = before.vertex_count();
            let mut cur_indices = before.topology.indices.clone();
            let mut cur_offsets = before.topology.face_offsets.clone();
            let coarse_groups = cur_offsets.windows(2).map(|pair| {
                let mut groups = cur_indices[pair[0] as usize..pair[1] as usize].iter()
                    .flat_map(|&i| weights[i as usize].iter().map(|&(g, _)| g)).collect::<Vec<_>>();
                groups.sort_unstable();
                groups.dedup();
                groups
            }).collect::<Vec<_>>();
            let mut parent = (0..coarse_groups.len()).collect::<Vec<_>>();
            for level in 0..s.levels {
                let (edges, next_indices, next_offsets, next_v) =
                    subsurf_step_topology(cur_v, &cur_indices, &cur_offsets);
                // Blender evaluates deform weights in the original ptex face.
                // Its interpolator keeps groups even at zero coefficient. The
                // first face visiting an edge supplies that edge's membership.
                let mut owner = vec![usize::MAX; next_v - cur_v];
                let mut children = Vec::with_capacity(if level + 1 < s.levels { cur_indices.len() } else { 0 });
                for (&face, range) in parent.iter().zip(cur_offsets.windows(2)) {
                    for i in range[0] as usize..range[1] as usize {
                        if level + 1 < s.levels { children.push(face); }
                        for &point in &next_indices[i * 4 + 1..i * 4 + 3] {
                            let point = point as usize;
                            if owner[point - cur_v] == usize::MAX {
                                owner[point - cur_v] = face;
                            }
                        }
                    }
                }
                parent = children;
                let mut scratch = Vec::new();
                let next = ba_blend::mesh::DeformWeights::from_rows(next_v, values.entry_count(), |i, out| {
                    let start = out.len();
                    if i < cur_v {
                        out.extend_from_slice(&values[i]);
                        return;
                    }
                    let added = i - cur_v;
                    if let Some(&(a, b)) = edges.get(added) {
                        mix_weight_lists(&[&values[a as usize], &values[b as usize]], out);
                    } else {
                        let face = added - edges.len();
                        scratch.clear();
                        for &vi in &cur_indices[cur_offsets[face] as usize..cur_offsets[face + 1] as usize] {
                            scratch.push(&values[vi as usize]);
                        }
                        mix_weight_lists(&scratch, out);
                    }
                    if let Some(groups) = coarse_groups.get(owner[added]) {
                        for &group in groups {
                            if !out[start..].iter().any(|&(g, _)| g == group) {
                                out.push((group, 0.0));
                            }
                        }
                    }
                });
                drop(scratch);
                values = next;
                cur_v = next_v;
                cur_indices = next_indices;
                cur_offsets = next_offsets;
            }
            values
        }
        _ => bail!("unsupported weight transfer"),
    };
    ensure!(
        out.len() == after.vertex_count(),
        "invalid evaluated weight domain"
    );
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ba_geonodes_gpu::{
        Armature, Array, Direction, Displace, Engine, Mat4, Mirror, Solidify, Subsurf, Texture,
        Topology, Vec2, Vec3,
    };

    fn make_mesh(faces: &[&[u32]], positions: &[Vec3]) -> Mesh {
        let engine = Engine::cpu();
        let mut topology = Topology::default();
        for face in faces {
            topology.push(face);
        }
        let uvs = vec![Vec2::ZERO; positions.len()];
        Mesh::new(&engine, positions, topology, &uvs).unwrap()
    }

    #[test]
    fn subsurf_smooth_all_inherits_semisharp_vertex_creases() -> Result<()> {
        let mesh = make_mesh(&[&[0, 1, 2, 3]], &[Vec3::ZERO, Vec3::X, Vec3::X + Vec3::Y, Vec3::Y]);
        let rows = subsurf_fvar(&mesh, 1, SubsurfUv {
            smooth: 5, quality: 3, point_creases: &[0.4, 0., 0., 0.],
        }, &[[1., 0.], [0., 1.], [0., 0.], [0., 0.]])?;
        // Blender 5.3.1, one isolated quad. Corner, boundary midpoint, center.
        let expected = [[0.9, 0.05], [25./48., 11./24.], [37./144., 71./288.]];
        for (actual, reference) in rows.iter().zip(expected) {
            assert!(actual.iter().zip(reference).all(|(&a, b)| (a - b).abs() < 1e-6), "{actual:?} != {reference:?}");
        }
        Ok(())
    }

    #[test]
    fn array_and_mirror_reverse_odd_copies_and_reject_mismatch() -> Result<()> {
        let engine = Engine::cpu();
        let positions = [
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(1.0, 0.0, 0.0),
            Vec3::new(0.0, 1.0, 0.0),
        ];
        let before = make_mesh(&[&[0, 1, 2]], &positions);
        let uv = [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]];
        let array = Modifier::Array(Array {
            count: 2,
            constant: Vec3::ZERO,
            relative: Vec3::ZERO,
            object: Mat4::from_scale(Vec3::new(-1.0, 1.0, 1.0)),
            merge: None,
        });
        let after = array.apply(&engine, &before)?;
        let out = remap(&array, &before, &after, &uv)?;
        assert_eq!(out, vec![uv[0], uv[1], uv[2], uv[2], uv[1], uv[0]]);

        let mirror = Modifier::Mirror(Mirror {
            axes: [true, false, false],
            bisect: false,
            merge: None,
        });
        let after = mirror.apply(&engine, &before)?;
        let out = remap(&mirror, &before, &after, &uv)?;
        assert_eq!(out, vec![uv[0], uv[1], uv[2], uv[2], uv[1], uv[0]]);

        let other = make_mesh(&[&[0, 2, 1]], &positions);
        let after = array.apply(&engine, &before)?;
        assert!(remap(&array, &other, &after, &uv).is_err());
        Ok(())
    }

    #[test]
    fn solidify_layers_and_rim() -> Result<()> {
        let engine = Engine::cpu();
        let positions = [
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(1.0, 0.0, 0.0),
            Vec3::new(0.0, 1.0, 0.0),
        ];
        let before = make_mesh(&[&[0, 1, 2]], &positions);
        let uv = [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]];
        let op = Modifier::Solidify(Solidify {
            thickness: 0.1,
            offset: 0.5,
            rim: true,
        });
        let after = op.apply(&engine, &before)?;
        let out = remap(&op, &before, &after, &uv)?;
        let expected = vec![
            uv[0], uv[1], uv[2], uv[2], uv[1], uv[0], uv[0], uv[0], uv[1], uv[1], uv[1], uv[1],
            uv[2], uv[2], uv[2], uv[2], uv[0], uv[0],
        ];
        assert_eq!(out, expected);
        Ok(())
    }

    #[test]
    fn subsurf_bilinear_facevarying_multiple_levels() -> Result<()> {
        let engine = Engine::cpu();
        let positions = [
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(1.0, 0.0, 0.0),
            Vec3::new(1.0, 1.0, 0.0),
            Vec3::new(0.0, 1.0, 0.0),
        ];
        let before = make_mesh(&[&[0, 1, 2, 3]], &positions);
        let uv = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
        let op = Modifier::Subsurf(Subsurf {
            levels: 1,
            simple: true,
        });
        let after = op.apply(&engine, &before)?;
        let out = remap(&op, &before, &after, &uv)?;
        let center = [0.5, 0.5];
        let expected: Vec<[f32; 2]> = [
            [uv[0], [0.5, 0.0], center, [0.0, 0.5]],
            [uv[1], [1.0, 0.5], center, [0.5, 0.0]],
            [uv[2], [0.5, 1.0], center, [1.0, 0.5]],
            [uv[3], [0.0, 0.5], center, [0.5, 1.0]],
        ]
        .into_iter()
        .flatten()
        .collect();
        assert_eq!(out, expected);

        let op = Modifier::Subsurf(Subsurf {
            levels: 2,
            simple: true,
        });
        let after = op.apply(&engine, &before)?;
        let out = remap(&op, &before, &after, &uv)?;
        assert_eq!(out.len(), after.topology.indices.len());
        assert_eq!(out.len(), 64);
        assert_eq!(out[0], uv[0]);
        assert!(out.iter().all(|u| u[0].is_finite() && u[1].is_finite()));
        Ok(())
    }

    #[test]
    fn subsurf_face_owner_and_point_bilinear_transfer() -> Result<()> {
        let engine = Engine::cpu();
        let positions = [
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(1.0, 0.0, 0.0),
            Vec3::new(1.0, 1.0, 0.0),
            Vec3::new(0.0, 1.0, 0.0),
        ];
        let before = make_mesh(&[&[0, 1, 2, 3]], &positions);
        let points = [[0.0f32], [1.0], [1.0], [0.0]];
        for levels in [1u32, 2] {
            let op = Modifier::Subsurf(Subsurf {
                levels,
                simple: false,
            });
            let after = op.apply(&engine, &before)?;
            let faces = remap_faces(&op, &before, &after, &[[7.0f32]])?;
            assert_eq!(faces.len(), after.topology.face_count());
            assert!(faces.iter().all(|value| value[0] == 7.0));
            let values = remap_points(&op, &before, &after, &points)?;
            assert_eq!(values.len(), after.vertex_count());
            assert!(values.iter().all(|value| value[0].is_finite()));
            assert_eq!(&values[..4], &points);
            if levels == 1 {
                assert!((values[8][0] - 0.5).abs() < 1e-6);
            }
        }
        let array = Modifier::Array(Array {
            count: 3,
            constant: Vec3::ZERO,
            relative: Vec3::ZERO,
            object: Mat4::IDENTITY,
            merge: None,
        });
        let after = array.apply(&engine, &before)?;
        let faces = remap_faces(&array, &before, &after, &[[2.0f32]])?;
        assert_eq!(faces, vec![[2.0], [2.0], [2.0]]);
        let solid = Modifier::Solidify(Solidify {
            thickness: 0.1,
            offset: 0.5,
            rim: true,
        });
        let after = solid.apply(&engine, &before)?;
        let faces = remap_faces(&solid, &before, &after, &[[4.0f32]])?;
        assert_eq!(faces.len(), after.topology.face_count());
        assert!(faces.iter().all(|value| value[0] == 4.0));
        let displace = Modifier::Displace(Displace {
            texture: Texture::Voronoi { scale: 1.0 },
            direction: Direction::X,
            strength: 0.1,
            midlevel: 0.5,
        });
        let after = displace.apply(&engine, &before)?;
        assert_eq!(
            remap_faces(&displace, &before, &after, &[[8.0f32]])?,
            vec![[8.0]]
        );
        Ok(())
    }

    #[test]
    fn bevel_edges_uses_corner_seams_and_rejects_vertex_mode() -> Result<()> {
        let engine = Engine::cpu();
        let positions = [
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(1.0, 0.0, 0.0),
            Vec3::new(0.0, 1.0, 0.0),
            Vec3::new(0.0, 0.0, 1.0),
        ];
        let before = make_mesh(
            &[&[0, 2, 1], &[0, 1, 3], &[0, 3, 2], &[1, 2, 3]],
            &positions,
        );
        let mut uv = Vec::new();
        for face in before.topology.faces() {
            for (i, &v) in face.iter().enumerate() {
                uv.push([v as f32 * 10.0 + i as f32, -(v as f32) - i as f32 * 0.25]);
            }
        }
        let op = Modifier::Bevel(Bevel::edges(0.1, 2));
        let after = op.apply(&engine, &before)?;
        let out = remap(&op, &before, &after, &uv)?;
        assert_eq!(out.len(), after.topology.indices.len());
        for i in 0..4 {
            let start = i * 3;
            assert_eq!(&out[start..start + 3], &uv[start..start + 3]);
        }
        assert!(out.iter().all(|u| u[0].is_finite() && u[1].is_finite()));

        let op = Modifier::Bevel(Bevel::vertices(0.1, 1));
        let after = op.apply(&engine, &before)?;
        assert!(remap(&op, &before, &after, &uv).is_err());
        Ok(())
    }

    #[test]
    fn displace_is_passthrough_and_armature_is_rejected() -> Result<()> {
        let engine = Engine::cpu();
        let positions = [
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(1.0, 0.0, 0.0),
            Vec3::new(0.0, 1.0, 0.0),
        ];
        let before = make_mesh(&[&[0, 1, 2]], &positions);
        let uv = [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]];
        let op = Modifier::Displace(Displace {
            texture: Texture::Voronoi { scale: 1.0 },
            direction: Direction::X,
            strength: 0.25,
            midlevel: 0.5,
        });
        let after = op.apply(&engine, &before)?;
        assert_eq!(remap(&op, &before, &after, &uv)?, uv.to_vec());

        let arm = Modifier::Armature(Armature {
            bones: vec![],
            weights: vec![].into(),
            dual_quaternion: false,
        });
        assert!(remap(&arm, &before, &before, &uv).is_err());
        Ok(())
    }
}
