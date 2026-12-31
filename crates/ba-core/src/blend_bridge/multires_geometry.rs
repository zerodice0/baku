//! Multires modifier evaluation: real Catmull-Clark subdivision of the
//! authored cage followed by real `CD_MDISPS` tangent-space displacement
//! grids from the saved file.
//!
//! This module is included as a child module of `eval.rs` so it can reuse the
//! existing subdivision planner, limit projection and Blender vertex-order
//! restoration. It adds only the multires displacement layer on top.

use super::subdivision::{self, LimitTangents};
use super::{Step, evaluate};
use anyhow::Context;
use ba_blend::multires::{DisplacementGrids, MultiresSettings};
use ba_blend::{Blend, Value, mesh::Mesh, scene::ModifierSummary};
use ba_geonodes_gpu::{Modifier, Subsurf};
use glam::Vec3;
use std::collections::HashMap;

/// Decoded multires stage: settings from the modifier and, when present, the
/// real per-corner displacement grids from the source mesh.
#[derive(Debug, Clone)]
pub struct Multires {
    pub settings: MultiresSettings,
    pub grids: Option<DisplacementGrids>,
}

pub(crate) struct SculptGridView {
    pub mesh: Mesh,
    pub side: usize,
    pub vertices: Vec<usize>,
    pub displacement: Option<SculptDisplacementFrame>,
}

pub(crate) struct SculptDisplacementFrame {
    positions: Vec<[f32; 3]>,
    tangents: Option<LimitTangents>,
}

impl SculptDisplacementFrame {
    pub(crate) fn sample(&self, chart: &[usize], side: usize, i: usize, target: [f32; 3]) -> [f32; 3] {
        let (x, y, normal, _) = chart_frame(&self.positions, chart, side - 1, i % side, i / side, self.tangents.as_ref());
        inverse_frame((x, y, normal), Vec3::from(target) - Vec3::from(self.positions[chart[i]])).to_array()
    }
}

#[derive(Default)]
struct SculptGridPreparation {
    vertices: Vec<usize>,
    displacement: Option<SculptDisplacementFrame>,
}

impl Multires {
    /// Decode a `MULTIRES` modifier summary. Returns `Ok(None)` for other
    /// modifier kinds. A missing `CD_MDISPS` layer is valid and preserves
    /// pure subdivision behavior.
    pub fn decode(
        file: &Blend<'_>,
        mesh: &Mesh,
        m: &ModifierSummary,
    ) -> anyhow::Result<Option<Self>> {
        if m.kind != "MULTIRES" {
            return Ok(None);
        }
        let v: Value<'_> = file.get(m.old).context("missing multires modifier")?;
        let settings = MultiresSettings::read(v).context("invalid multires modifier")?;
        anyhow::ensure!(
            settings.boundary_smooth == 0,
            "unsupported multires boundary smoothing"
        );
        // Bit 4 (eMultiresModifierFlag_UseSculptBaseMesh) only affects
        // interactive sculpt mode, not object/render evaluation.
        let flags = settings.flags;
        anyhow::ensure!(
            flags & (1 << 3) == 0,
            "unsupported multires custom normal flag"
        );
        let grids = if settings.total_level == 0 {
            None
        } else {
            file.multires_displacements(mesh)?
        };
        Ok(Some(Self { settings, grids }))
    }

    /// Active evaluation level for render or viewport.
    #[must_use]
    pub fn level(&self, render: bool) -> u32 {
        self.settings.active_level(render)
    }

    /// Evaluate at the modifier's render/viewport level.
    pub fn evaluate(
        &self,
        source: &Mesh,
        render: bool,
        remaining: &mut usize,
    ) -> anyhow::Result<Mesh> {
        self.evaluate_level(source, self.level(render), remaining)
    }

    /// Evaluate at an explicit level, clamped to `total_level` for
    /// displacement sampling. Level 0 returns the authored cage unchanged,
    /// matching Blender's `resolution < 3` multires fast path.
    pub fn evaluate_level(
        &self,
        source: &Mesh,
        level: u32,
        remaining: &mut usize,
    ) -> anyhow::Result<Mesh> {
        self.evaluate_level_internal(source,level,remaining,None)
    }

    pub(crate) fn sculpt_grid_view(&self,source:&Mesh,level:u32,remaining:&mut usize)->anyhow::Result<SculptGridView> {
        let side=DisplacementGrids::side_for_level(level).context("invalid sculpt subdivision level")?;
        let mut grid = SculptGridPreparation::default();
        let mesh = self.evaluate_level_internal(source, level, remaining, Some(&mut grid))?;
        Ok(SculptGridView { mesh, side, vertices: grid.vertices, displacement: grid.displacement })
    }

    fn evaluate_level_internal(
        &self, source: &Mesh, level: u32, remaining: &mut usize, mut grid: Option<&mut SculptGridPreparation>,
    )->anyhow::Result<Mesh> {
        if level == 0 {
            super::charge(
                remaining,
                source.positions.len().max(source.corner_verts.len()),
            )?;
            return Ok(source.clone());
        }
        anyhow::ensure!(!source.corner_verts.is_empty(), "empty multires cage");
        let (mut output, tangents) = subdivision_frame(source, self.settings, level, remaining)?;
        if let Some(grid) = grid.as_deref_mut() {
            let vertices = &mut grid.vertices;
            let last=1usize<<(level-1);
            let n=last+1;
            let (quads,tail)=output.corner_verts.as_chunks::<4>();
            anyhow::ensure!(tail.is_empty() && quads.len()==source.corner_verts.len()*last*last,
                "multires sculpt grid layout mismatch");
            vertices.resize(source.corner_verts.len()*n*n,0);
            for (block,out) in quads.chunks_exact(last*last).zip(vertices.chunks_exact_mut(n*n)) {
                chart_indices(out,block,level,last);
            }
        }
        let limit_positions = grid.as_ref().filter(|_| level == self.settings.total_level).map(|_| output.positions.clone());
        if let Some(grids) = &self.grids
            && grids.grids.iter().any(Option::is_some)
        {
            apply_displacements(
                source,
                &mut output,
                grids,
                self.settings.total_level,
                level,
                tangents.as_ref(),
            )?;
        }
        if let (Some(grid), Some(positions)) = (grid, limit_positions) {
            grid.displacement = Some(SculptDisplacementFrame { positions: positions.into_vec(), tangents });
        }
        subdivision::restore_loop_order(source, level, &mut output);
        if level == 1 {
            rebuild_level_one_edges(source, &mut output);
        }
        Ok(output)
    }
}

fn subdivision_frame(source: &Mesh, settings: MultiresSettings, level: u32, remaining: &mut usize) -> anyhow::Result<(Mesh, Option<LimitTangents>)> {
    let steps = [Step::SubdivisionUv(
        Modifier::Subsurf(Subsurf { levels: level, simple: settings.simple }),
        settings.quality.clamp(1, 10),
        settings.uv_smooth.clamp(0, 5) as u8,
    )];
    subdivision::begin_limit_tangents();
    let output = evaluate(source, &steps, remaining);
    let tangents = subdivision::take_limit_tangents();
    Ok((output?, tangents))
}

fn chart_indices(indices: &mut [usize], quads: &[[i32; 4]], level: u32, last: usize) {
    let n = last + 1;
    let offset = |c: usize| (usize::from(c == 1 || c == 2), usize::from(c >= 2));
    for (ordinal, quad) in quads.iter().enumerate() {
        let (mut start, mut u, mut v) = (0, 0, 0);
        for depth in (0..level - 1).rev() {
            start = (start + ((ordinal >> (2 * depth)) & 3)) & 3;
            let (du, dv) = offset(start);
            u = 2 * u + du;
            v = 2 * v + dv;
        }
        for (k, &id) in quad.iter().enumerate() {
            let (du, dv) = offset((start + k) & 3);
            // (0,0) is the face center, then axes toward the following and preceding edges.
            indices[(last - u - du) * n + last - v - dv] = id as usize;
        }
    }
}

fn chart_frame(
    positions: &[[f32; 3]], indices: &[usize], last: usize, x: usize, y: usize, tangents: Option<&LimitTangents>,
) -> (Vec3, Vec3, Vec3, bool) {
    let n = last + 1;
    let vertex = indices[y * n + x] as u32;
    let point = |x: usize, y: usize| Vec3::from(positions[indices[y * n + x]]);
    let lookup = |x: usize, y: usize| tangents.and_then(|t| t.lookup(vertex, indices[y * n + x] as u32));
    let limit_x = if x < last { lookup(x + 1, y) } else { lookup(x - 1, y).map(|v| -v) };
    let limit_y = if y < last { lookup(x, y + 1) } else { lookup(x, y - 1).map(|v| -v) };
    let dx = limit_x.unwrap_or_else(|| point((x + 1).min(last), y) - point(x.saturating_sub(1), y)).normalize_or_zero();
    let dy = limit_y.unwrap_or_else(|| point(x, (y + 1).min(last)) - point(x, y.saturating_sub(1))).normalize_or_zero();
    (dx, dy, dy.cross(dx).normalize_or_zero(), limit_x.is_some() && limit_y.is_some())
}

pub(crate) fn reshape_grids(
    source: &Mesh, settings: MultiresSettings, grids: Option<DisplacementGrids>, level: u32, target: &[[f32; 3]],
) -> anyhow::Result<Option<DisplacementGrids>> {
    let total = settings.total_level;
    let Some(n) = DisplacementGrids::side_for_level(total) else { return Ok(None); };
    let Some(low) = DisplacementGrids::side_for_level(level).filter(|&low| low <= n) else { return Ok(None); };
    let mut budget = 64_000_000;
    let (surface, tangents) = subdivision_frame(source, settings, total, &mut budget)?;
    if total == level {
        if target.len() != surface.positions.len() { return Ok(None); }
        return write_object_grids(source, settings, &surface, tangents.as_ref(), |_, _, _, vertex, basis| {
            inverse_frame(basis, Vec3::from(target[vertex]) - Vec3::from(surface.positions[vertex]))
        }).map(Some);
    }
    let (mut coarse, coarse_tangents) = subdivision_frame(source, settings, level, &mut budget)?;
    if target.len() != coarse.positions.len() { return Ok(None); }
    if let Some(grids) = grids.as_ref().filter(|g| g.grids.iter().any(Option::is_some)) {
        apply_displacements(source, &mut coarse, grids, total, level, coarse_tangents.as_ref())?;
    }
    // The second limit evaluation uses the coarse displaced surface as a control
    // cage. Transport the original high-level detail in its local tangent frame.
    coarse.weights.clear();
    coarse.colors.clear();
    coarse.uvs = Default::default();
    coarse.uv_maps.clear();
    coarse.float2_attributes.clear();
    let extra = total - level;
    let (original, original_tangents) = subdivision_frame(&coarse, settings, extra, &mut budget)?;
    coarse.positions.copy_from_slice(target);
    let (edited, edited_tangents) = subdivision_frame(&coarse, settings, extra, &mut budget)?;
    let step = (n - 1) / (low - 1);
    let half = step / 2;
    let patch = half * half;
    let refined = original.corner_verts.as_chunks::<4>().0;
    let coarse_quads = (low - 1) * (low - 1);
    anyhow::ensure!(refined.len() == source.corner_verts.len() * coarse_quads * 4 * patch,
        "Multires refined chart topology mismatch");
    let mut map = vec![0; n * n];
    let mut local = vec![0; (half + 1) * (half + 1)];
    let mut write_map = |corner: usize, map: &mut [usize]| {
        for cy in 0..low - 1 {
            for cx in 0..low - 1 {
                let (ordinal, start) = coarse_quad(level, low - 1 - cy - 1, low - 1 - cx - 1);
                let face = (corner * coarse_quads + ordinal) * 4;
                for k in 0..4 {
                    let part = (face + ((k + 4 - start) & 3)) * patch;
                    chart_indices(&mut local, &refined[part..part + patch], extra, half);
                    for j in 0..=half {
                        for i in 0..=half {
                            let (x, y) = match k {
                                0 => (half + i, half + j),
                                1 => (half + j, half - i),
                                2 => (half - i, half - j),
                                _ => (half - j, half + i),
                            };
                            map[(cy * step + y) * n + cx * step + x] = local[j * (half + 1) + i];
                        }
                    }
                }
            }
        }
    };
    let mut mapped_corner = None;
    write_object_grids(source, settings, &surface, tangents.as_ref(), |corner, x, y, vertex, basis| {
        if mapped_corner != Some(corner) {
            write_map(corner, &mut map);
            mapped_corner = Some(corner);
        }
        let frame = |positions: &[[f32; 3]], tangents: Option<&LimitTangents>| {
            let (x, y, normal, _) = chart_frame(positions, &map, n - 1, x, y, tangents);
            (x, y, normal)
        };
        let refined_vertex = map[y * n + x];
        let base = Vec3::from(surface.positions[vertex]);
        let (dx, dy, normal) = basis;
        let [a, b, c] = grids.as_ref().map_or([0.0; 3], |g| g.sample(corner, x, y));
        let point = base + dx * a + dy * b + normal * c;
        let detail = inverse_frame(frame(&original.positions, original_tangents.as_ref()), point - Vec3::from(original.positions[refined_vertex]));
        let (dx, dy, normal) = frame(&edited.positions, edited_tangents.as_ref());
        let next = Vec3::from(edited.positions[refined_vertex]) + dx * detail.x + dy * detail.y + normal * detail.z;
        inverse_frame(basis, next - base)
    }).map(Some)
}

fn coarse_quad(level: u32, u: usize, v: usize) -> (usize, usize) {
    let (mut ordinal, mut start) = (0, 0);
    for depth in (0..level - 1).rev() {
        let (a, b) = ((u >> depth) & 1, (v >> depth) & 1);
        let next = if b == 0 { a } else { 3 - a };
        ordinal = 4 * ordinal + ((next + 4 - start) & 3);
        start = next;
    }
    (ordinal, start)
}

pub(crate) fn rebuild_grids(
    mut source: Mesh, mut settings: MultiresSettings, existing: Option<DisplacementGrids>, once: bool,
) -> anyhow::Result<Option<(Mesh, DisplacementGrids, u32, [Vec<usize>; 4])>> {
    let mut coordinates = if settings.total_level == 0 {
        None
    } else {
        let level = settings.total_level;
        let mut budget = 64_000_000;
        let (mut surface, tangents) = subdivision_frame(&source, settings, level, &mut budget)?;
        if let Some(grids) = existing.as_ref().filter(|g| g.grids.iter().any(Option::is_some)) {
            apply_displacements(&source, &mut surface, grids, level, level, tangents.as_ref())?;
        }
        let n = DisplacementGrids::side_for_level(level).context("invalid Multires rebuild level")?;
        let length = (n - 1) * (n - 1);
        let (quads, tail) = surface.corner_verts.as_chunks::<4>();
        anyhow::ensure!(tail.is_empty() && quads.len() == source.corner_verts.len() * length, "multires chart topology mismatch");
        let mut map = vec![0; n * n];
        Some(quads.chunks_exact(length).map(|block| {
            chart_indices(&mut map, block, level, n - 1);
            map.iter().map(|&i| surface.positions[i]).collect()
        }).collect::<Vec<Vec<[f32; 3]>>>())
    };
    let mut added = 0;
    let mut domain_maps: Option<[Vec<usize>; 4]> = None;
    while DisplacementGrids::side_for_level(settings.total_level + 1).is_some() {
        let Some((base, corner_faces, mut maps)) = unsubdivide(&source) else { break; };
        if let Some(previous) = &domain_maps {
            for (map, previous) in maps.iter_mut().zip(previous) {
                for i in map { *i = previous[*i]; }
            }
        }
        domain_maps = Some(maps);
        let n = DisplacementGrids::side_for_level(settings.total_level + 1).context("invalid Multires rebuild level")?;
        anyhow::ensure!(corner_faces.len().saturating_mul(n * n) <= (256 << 20) / 12, "Multires displacement grids exceed the mesh edit limit");
        let coordinates_before = coordinates.take();
        let charts = corner_faces.into_iter().map(|(face, rotation)| {
            let old = &source.corner_verts[face * 4..][..4];
            let vertices: [[f32; 3]; 4] = std::array::from_fn(|i| source.positions[old[(i + rotation) & 3] as usize]);
            let Some(previous) = &coordinates_before else { return vec![vertices[2], vertices[1], vertices[3], vertices[0]]; };
            let half = (n - 1) / 2;
            let old_n = half + 1;
            let mut grid = vec![[0.0; 3]; n * n];
            let boundaries = [[n - 1, n - 1], [n - 1, 0], [0, 0], [0, n - 1]];
            for i in 0..4 {
                let old_chart = &previous[4 * face + ((i + rotation) & 3)];
                let [x, y] = boundaries[i];
                let [dx, dy] = [(x as isize - half as isize).signum(), (y as isize - half as isize).signum()];
                for v in 0..old_n { for u in 0..old_n {
                    let (u, v) = (u as isize, v as isize);
                    let (a, b) = if i % 2 == 0 { (u, v) } else { (v, u) };
                    let px = (half as isize + dx * a) as usize;
                    let py = (half as isize + dy * b) as usize;
                    grid[py * n + px] = old_chart[v as usize * old_n + u as usize];
                } }
            }
            grid
        }).collect();
        coordinates = Some(charts);
        source = base;
        settings.total_level += 1;
        added += 1;
        if once { break; }
    }
    if added == 0 { return Ok(None); }
    let positions = coordinates.context("missing rebuilt Multires grids")?;
    let mut budget = 64_000_000;
    let (surface, tangents) = subdivision_frame(&source, settings, settings.total_level, &mut budget)?;
    let n = DisplacementGrids::side_for_level(settings.total_level).context("invalid Multires rebuild level")?;
    let grids = write_object_grids(&source, settings, &surface, tangents.as_ref(), |corner, x, y, vertex, basis| {
        inverse_frame(basis, Vec3::from(positions[corner][y * n + x]) - Vec3::from(surface.positions[vertex]))
    })?;
    Ok(Some((source, grids, added, domain_maps.context("missing Multires domain remap")?)))
}

// Color the quads of a subdivided mesh with coarse vertices, edge midpoints, and
// face centers. Shared edges fix a neighbor's rotation; a disconnected island
// has four possible seeds, preferring a valence-three extraordinary vertex.
fn unsubdivide(mesh: &Mesh) -> Option<(Mesh, Vec<(usize, usize)>, [Vec<usize>; 4])> {
    let (faces, tail) = mesh.corner_verts.as_chunks::<4>();
    if faces.is_empty() || !tail.is_empty() || mesh.face_offsets.iter().enumerate().any(|(i, &offset)| offset as usize != i * 4) {
        return None;
    }
    let n = mesh.positions.len();
    let edge = |a: i32, b: i32| (a.min(b), a.max(b));
    let mut incidence = HashMap::<_, [usize; 2]>::new();
    let mut valence = vec![0usize; n];
    let mut boundary = vec![false; n];
    for (i, face) in faces.iter().enumerate() {
        for c in 0..4 {
            let a = face[c];
            let b = face[(c + 1) & 3];
            if a < 0 || b < 0 || a as usize >= n || b as usize >= n || a == b { return None; }
            let uses = incidence.entry(edge(a, b)).or_insert([usize::MAX; 2]);
            if uses[0] == usize::MAX {
                uses[0] = i;
                valence[a as usize] += 1;
                valence[b as usize] += 1;
            } else if uses[1] == usize::MAX {
                uses[1] = i;
            } else { return None; }
        }
    }
    if mesh.edges.len() != incidence.len() || valence.contains(&0) { return None; }
    for (&(a, b), uses) in &incidence {
        if uses[1] == usize::MAX { boundary[a as usize] = true; boundary[b as usize] = true; }
    }
    let mut adjacent = vec![[usize::MAX; 4]; faces.len()];
    for (i, face) in faces.iter().enumerate() {
        for c in 0..4 {
            let [a, b] = incidence[&edge(face[c], face[(c + 1) & 3])];
            adjacent[i][c] = if a == i { b } else { a };
        }
    }
    let mut labels = vec![0u8; n];
    let mut rotations = vec![usize::MAX; faces.len()];
    let mut marked = vec![false; faces.len()];
    let mut component = Vec::new();
    let mut queue = Vec::new();
    for start in 0..faces.len() {
        if marked[start] { continue; }
        component.clear();
        component.push(start);
        marked[start] = true;
        let mut j = 0;
        while j < component.len() {
            let f = component[j];
            j += 1;
            for &next in &adjacent[f] {
                if next < faces.len() && !marked[next] { marked[next] = true; component.push(next); }
            }
        }
        let pole = component.iter().find_map(|&f| faces[f].iter().position(|&v| !boundary[v as usize] && valence[v as usize] == 3).map(|c| (f,c)));
        let seeds = pole.into_iter().chain((0..4).map(|rot| (start, rot)));
        let mut success = false;
        for (seed, rotation) in seeds {
            queue.clear();
            queue.push(seed);
            rotations[seed] = rotation;
            let mut j = 0;
            let mut valid = true;
            while j < queue.len() && valid {
                let f = queue[j];
                j += 1;
                let rotation = rotations[f];
                for (offset, category) in [1, 2, 3, 2].into_iter().enumerate() {
                    let v = faces[f][(rotation + offset) & 3] as usize;
                    if labels[v] != 0 && labels[v] != category || category == 3 && boundary[v] {
                        valid = false;
                        break;
                    }
                    labels[v] = category;
                }
                if !valid { break; }
                for &next in &adjacent[f] {
                    if next == usize::MAX || rotations[next] != usize::MAX { continue; }
                    let turn = (0..4).find(|rot| [1,2,3,2].into_iter().enumerate().all(|(offset, category)| {
                        let v = faces[next][(rot + offset) & 3] as usize;
                        (labels[v] == 0 || labels[v] == category) && (category != 3 || !boundary[v])
                    }));
                    let Some(turn) = turn else { valid = false; break; };
                    rotations[next] = turn;
                    queue.push(next);
                }
            }
            if valid && queue.len() == component.len() {
                success = true;
                break;
            }
            for &f in &component {
                rotations[f] = usize::MAX;
                for &v in &faces[f] { labels[v as usize] = 0; }
            }
        }
        if !success { return None; }
    }
    let mut vertices = vec![-1; n];
    let mut point_map = Vec::new();
    for (i, _) in labels.iter().enumerate().filter(|&(_, &l)| l == 1) {
        vertices[i] = point_map.len() as i32;
        point_map.push(i);
    }
    let mut by_center = HashMap::<i32, usize>::new();
    let mut groups: Vec<Vec<usize>> = Vec::new();
    for (f, face) in faces.iter().enumerate() {
        let center = face[(rotations[f] + 2) & 3];
        let group = *by_center.entry(center).or_insert_with(|| { groups.push(Vec::new()); groups.len() - 1 });
        groups[group].push(f);
    }
    let mut base = Mesh { old: mesh.old, name: mesh.name.clone(), positions: point_map.iter().map(|&i| mesh.positions[i]).collect(),
        face_offsets: vec![0].into(), vertex_groups: mesh.vertex_groups.clone(), ..Default::default() };
    if mesh.weights.len() == n { base.weights = point_map.iter().map(|&i| &mesh.weights[i]).collect(); }
    if mesh.crease_vertices.len() == n { base.crease_vertices = point_map.iter().map(|&i| mesh.crease_vertices[i]).collect(); }
    let mut corners = Vec::with_capacity(faces.len());
    let mut face_map = Vec::with_capacity(groups.len());
    let mut corner_map = Vec::with_capacity(faces.len());
    let mut edge_map = Vec::new();
    let mut edge_ids = HashMap::new();
    let mut by_incoming = HashMap::new();
    let authored_edges: HashMap<_, _> = mesh.edges.iter().enumerate().map(|(i, &[a,b])| (edge(a,b), i)).collect();
    for group in groups {
        if group.len() < 3 { return None; }
        by_incoming.clear();
        for &f in &group {
            let key = faces[f][(rotations[f] + 3) & 3];
            if by_incoming.insert(key, f).is_some() { return None; }
        }
        let first = group[0];
        let mut f = first;
        for i in 0..group.len() {
            let r = rotations[f];
            let point = faces[f][r];
            let midpoint = faces[f][(r + 1) & 3];
            let next = *by_incoming.get(&midpoint)?;
            if next == first && i + 1 != group.len() { return None; }
            let (a, b) = (vertices[point as usize], vertices[faces[next][rotations[next]] as usize]);
            let id = *edge_ids.entry(edge(a, b)).or_insert_with(|| {
                let id = base.edges.len() as i32;
                base.edges.push([a,b]);
                edge_map.push(authored_edges[&edge(point, midpoint)]);
                id
            });
            base.corner_verts.push(a);
            base.corner_edges.push(id);
            corner_map.push(f * 4 + r);
            corners.push((f,r));
            f = next;
        }
        if f != first { return None; }
        face_map.push(first);
        base.face_offsets.push(base.corner_verts.len() as i32);
    }
    let map = |domain| match domain {
        ba_blend::mesh::MeshDomain::Point => &point_map,
        ba_blend::mesh::MeshDomain::Edge => &edge_map,
        ba_blend::mesh::MeshDomain::Face => &face_map,
        ba_blend::mesh::MeshDomain::Corner | ba_blend::mesh::MeshDomain::Other => &corner_map,
    };
    base.uvs = remap(&mesh.uvs, &corner_map).into();
    base.sharp_edge = remap(&mesh.sharp_edge, &edge_map).into();
    base.crease_edges = remap(&mesh.crease_edges, &edge_map).into();
    base.sharp_face = remap(&mesh.sharp_face, &face_map).into();
    base.material_indices = remap(&mesh.material_indices, &face_map).into();
    base.float2_attributes = mesh.float2_attributes.iter().cloned().map(|mut layer| {
        layer.values = remap(&layer.values, map(layer.domain)).into();
        layer
    }).collect();
    base.uv_maps = mesh.uv_maps.iter().cloned().map(|mut layer| {
        layer.values = remap(&layer.values, &corner_map).into();
        layer
    }).collect();
    base.colors = mesh.colors.iter().cloned().map(|mut layer| {
        layer.values = remap(&layer.values, map(layer.domain));
        layer
    }).collect();
    Some((base, corners, [point_map, edge_map, face_map, corner_map]))
}

fn remap<T: Copy>(values: &[T], map: &[usize]) -> Vec<T> {
    if values.is_empty() { Vec::new() } else { map.iter().map(|&i| values[i]).collect() }
}

fn inverse_frame((x, y, n): (Vec3, Vec3, Vec3), delta: Vec3) -> Vec3 {
    let det = x.dot(y.cross(n));
    if det.abs() <= f32::EPSILON { return Vec3::ZERO; }
    Vec3::new(delta.dot(y.cross(n)), delta.dot(n.cross(x)), delta.dot(x.cross(y))) / det
}

fn write_object_grids(
    source: &Mesh, settings: MultiresSettings, surface: &Mesh, tangents: Option<&LimitTangents>,
    mut sample: impl FnMut(usize, usize, usize, usize, (Vec3, Vec3, Vec3)) -> Vec3,
) -> anyhow::Result<DisplacementGrids> {
    let level = settings.total_level;
    let n = DisplacementGrids::side_for_level(level).context("invalid Multires level")?;
    let length = (n - 1) * (n - 1);
    anyhow::ensure!(source.corner_verts.len().saturating_mul(n * n) <= (256 << 20) / 12, "Multires displacement grids exceed the mesh edit limit");
    let (quads, tail) = surface.corner_verts.as_chunks::<4>();
    anyhow::ensure!(tail.is_empty() && quads.len() == source.corner_verts.len() * length, "multires chart topology mismatch");
    let mut map = vec![0; n * n];
    let mut grids = Vec::with_capacity(source.corner_verts.len());
    for (corner, block) in quads.chunks_exact(length).enumerate() {
        chart_indices(&mut map, block, level, n - 1);
        let mut grid = Vec::with_capacity(n * n);
        for y in 0..n { for x in 0..n {
            let (dx,dy,normal,_) = chart_frame(&surface.positions, &map, n - 1, x, y, tangents);
            let value = sample(corner, x, y, map[y * n + x], (dx,dy,normal));
            anyhow::ensure!(value.is_finite(), "non-finite Multires displacement");
            grid.push(value.to_array());
        } }
        grids.push(Some(grid));
    }
    Ok(DisplacementGrids { grid_size: n, grids })
}

// Each source loop owns a contiguous block of final quads. Their base-4
// ordinals encode the rotated child at each level (as in restore_level_order).
// Reading the final corner indices avoids a second coarse-edge permutation.
fn center_weight(index: usize, arity: usize) -> f32 {
    if arity <= 1 {
        1.0
    } else if index <= 1 {
        0.5f32.powi((arity - 1) as i32)
    } else {
        0.5f32.powi((arity - index) as i32)
    }
}

fn apply_displacements(
    source: &Mesh,
    output: &mut Mesh,
    grids: &DisplacementGrids,
    total: u32,
    level: u32,
    tangents: Option<&LimitTangents>,
) -> anyhow::Result<()> {
    let corners = source.corner_verts.len();
    anyhow::ensure!(
        grids.len() == corners
            && total >= level
            && Some(grids.grid_size) == DisplacementGrids::side_for_level(total),
        "multires grid layout mismatch"
    );
    let mut corner_index = vec![0u32; corners];
    let mut face_arity = vec![0u32; corners];
    for fi in 0..source.face_count() {
        let face = source
            .face_verts(fi)
            .context("missing multires source face")?;
        let start = source.face_offsets[fi] as usize;
        let n = face.len();
        anyhow::ensure!(start + n <= corners, "multires corner layout mismatch");
        for c in 0..n {
            corner_index[start + c] = c as u32;
            face_arity[start + c] = n as u32;
        }
    }
    let last = 1usize << (level - 1);
    let step = 1usize << (total - level);
    let n = last + 1;
    let (quads, tail) = output.corner_verts.as_chunks::<4>();
    anyhow::ensure!(
        tail.is_empty() && quads.len() == corners * last * last,
        "multires subdivision layout mismatch"
    );
    let mut indices = vec![0; n * n];
    // Tangential and analytic-frame offsets, then the normals and heights
    // of charts without limit tangents, then the weight.
    let mut sums = vec![(Vec3::ZERO, Vec3::ZERO, 0f32, 0f32); output.positions.len()];
    for (corner, block) in quads.chunks_exact(last * last).enumerate() {
        chart_indices(&mut indices, block, level, last);
        for y in 0..n {
            for x in 0..n {
                let id = indices[y * n + x];
                let [a, b, c] = grids.sample(corner, x * step, y * step);
                let (dx, dy, normal, analytic) = chart_frame(&output.positions, &indices, last, x, y, tangents);
                let weight = if x == 0 && y == 0 {
                    center_weight(
                        corner_index.get(corner).copied().unwrap_or(0) as usize,
                        face_arity.get(corner).copied().unwrap_or(4) as usize,
                    )
                } else {
                    1.0
                };
                let slot = &mut sums[id];
                slot.0 += (dx * a + dy * b) * weight;
                if analytic {
                    // Every chart at this vertex shares the limit plane.
                    slot.0 += normal * c * weight;
                } else {
                    // One-sided chords tilt per chart: an open boundary,
                    // a pinned junction or a very large fan. Average the
                    // frame normals before applying the height.
                    slot.1 += normal * weight;
                    slot.2 += c * weight;
                }
                slot.3 += weight;
            }
        }
    }
    for (p, (sum, normals, height, weight)) in output.positions.iter_mut().zip(sums) {
        if weight == 0.0 {
            continue;
        }
        let q = Vec3::from(*p) + (sum + normals.normalize_or_zero() * height) / weight;
        anyhow::ensure!(q.is_finite(), "non-finite multires position");
        *p = q.to_array();
    }
    Ok(())
}

// Blender's subdiv_to_mesh edge order: first the source edge chains in
// authored edge order, then per source face the center-to-edge links in
// corner order. Keep this topology available to a following modifier
// because restore_level_order depends on the authored edge order.
fn rebuild_level_one_edges(source: &Mesh, output: &mut Mesh) {
    let v = source.positions.len();
    let e = source.edges.len();
    let f = source.face_count();
    if output.positions.len() != v + e + f
        || output.face_offsets.len() != source.corner_verts.len() + 1
    {
        return;
    }
    let mut source_edges = HashMap::with_capacity(e);
    for (ei, &[a, b]) in source.edges.iter().enumerate() {
        if a < 0 || b < 0 {
            return;
        }
        source_edges.insert((a.min(b), a.max(b)), ei);
    }
    let mut edges = Vec::with_capacity(e * 2 + source.corner_verts.len());
    for (ei, &[a, b]) in source.edges.iter().enumerate() {
        let mid = (v + ei) as i32;
        edges.push([a, mid]);
        edges.push([mid, b]);
    }
    for fi in 0..f {
        let Some(face) = source.face_verts(fi) else {
            return;
        };
        let center = (v + e + fi) as i32;
        for c in 0..face.len() {
            let a = face[c];
            let b = face[(c + 1) % face.len()];
            let Some(&ei) = source_edges.get(&(a.min(b), a.max(b))) else {
                return;
            };
            edges.push([(v + ei) as i32, center]);
        }
    }
    let mut edge_ids = HashMap::with_capacity(edges.len());
    for (ei, &[a, b]) in edges.iter().enumerate() {
        if edge_ids.insert((a.min(b), a.max(b)), ei as i32).is_some() {
            return;
        }
    }
    let (quads, tail) = output.corner_verts.as_chunks::<4>();
    if !tail.is_empty() || quads.len() + 1 != output.face_offsets.len() {
        return;
    }
    let mut corner_edges = Vec::with_capacity(output.corner_verts.len());
    for quad in quads {
        for k in 0..4 {
            let a = quad[k];
            let b = quad[(k + 1) % 4];
            let Some(&ei) = edge_ids.get(&(a.min(b), a.max(b))) else {
                return;
            };
            corner_edges.push(ei);
        }
    }
    // Both halves of an authored sharp edge stay sharp. The links to a
    // face center are new and smooth.
    if source.sharp_edge.contains(&true) {
        let mut sharp = vec![false; edges.len()];
        for (ei, &flag) in source.sharp_edge.iter().enumerate().take(e) {
            sharp[2 * ei] = flag;
            sharp[2 * ei + 1] = flag;
        }
        output.sharp_edge = sharp.into();
    }
    if output.layers.iter().any(|layer| layer.domain == ba_blend::mesh::MeshDomain::Edge) {
        let identity: Vec<usize> = (0..output.positions.len()).collect();
        let map = super::layer_maps::edges_by_points(&output.edges, &edges, &identity);
        for layer in output.layers.iter_mut().filter(|layer| layer.domain == ba_blend::mesh::MeshDomain::Edge) {
            *layer = layer.gather(&map);
        }
    }
    output.edges = edges.into();
    output.corner_edges = corner_edges.into();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quad_mesh() -> Mesh {
        Mesh {
            positions: vec![[0., 0., 0.], [1., 0., 0.], [1., 1., 0.], [0., 1., 0.]].into(),
            edges: vec![[0, 1], [1, 2], [2, 3], [3, 0]].into(),
            corner_verts: vec![0, 1, 2, 3].into(),
            corner_edges: vec![0, 1, 2, 3].into(),
            face_offsets: vec![0, 4].into(),
            material_indices: vec![0].into(),
            sharp_face: vec![false].into(),
            ..Mesh::default()
        }
    }

    fn settings(level: u32, total: u32) -> MultiresSettings {
        MultiresSettings {
            level,
            sculpt_level: level,
            render_level: level,
            total_level: total,
            quality: 4,
            flags: 1 | (1 << 2),
            boundary_smooth: 0,
            uv_smooth: 0,
            simple: false,
        }
    }

    #[test]
    fn subdivides_and_applies_constant_normal_displacement() {
        let source = quad_mesh();
        let grids = DisplacementGrids {
            grid_size: 2,
            grids: (0..4).map(|_| Some(vec![[0., 0., 1.]; 4])).collect(),
        };
        let stage = Multires {
            settings: settings(1, 1),
            grids: Some(grids),
        };
        let mut budget = 10_000;
        let out = stage.evaluate(&source, true, &mut budget).unwrap();
        assert_eq!(out.positions.len(), 9);
        assert_eq!(out.face_count(), 4);
        for p in out.positions {
            assert!((p[2] - 1.0).abs() < 1e-5, "p={p:?}");
        }
    }

    #[test]
    fn missing_grids_match_pure_catmull_clark_subdivision() {
        let source = quad_mesh();
        let stage = Multires {
            settings: settings(1, 1),
            grids: None,
        };
        let mut budget = 10_000;
        let out = stage.evaluate(&source, true, &mut budget).unwrap();
        assert_eq!(out.positions.len(), 9);
        assert_eq!(out.face_count(), 4);
        assert!(
            out.positions
                .iter()
                .any(|p| (p[0] - 0.5).abs() < 1e-5 && (p[1] - 0.5).abs() < 1e-5)
        );
        assert!(out.positions.iter().all(|p| p[2].abs() < 1e-6));
    }

    #[test]
    fn sparse_sculpt_displacements_round_trip_across_chart_seams() {
        let mut source = quad_mesh();
        source.positions[2][2] = 0.24;
        let mut stage = Multires {
            settings: settings(2, 2),
            grids: Some(DisplacementGrids {
                grid_size: 3,
                grids: (0..4).map(|_| Some(vec![[0.01, -0.02, 0.07]; 9])).collect(),
            }),
        };
        let view = stage.sculpt_grid_view(&source, 2, &mut 20_000).unwrap();
        let vertex = view.vertices[0];
        assert_eq!(view.vertices.iter().filter(|&&v| v == vertex).count(), 4);
        let mut expected = view.mesh.positions;
        let sample = expected[vertex];
        expected[vertex] = [sample[0] + 0.013, sample[1] - 0.017, sample[2] + 0.042];

        let frame = view.displacement.unwrap();
        let stored = stage.grids.as_mut().unwrap();
        for (chart, values) in view.vertices.chunks_exact(9).zip(&mut stored.grids) {
            for (i, value) in values.as_mut().unwrap().iter_mut().enumerate() {
                if chart[i] == vertex {
                    *value = frame.sample(chart, 3, i, expected[vertex]);
                }
            }
        }

        let rebuilt = stage.evaluate_level(&source, 2, &mut 20_000).unwrap();
        for (actual, expected) in rebuilt.positions.into_iter().zip(expected) {
            assert!(Vec3::from(actual).distance(Vec3::from(expected)) < 2e-6);
        }
    }

    #[test]
    fn level_zero_returns_authored_cage() {
        let source = quad_mesh();
        let stage = Multires {
            settings: settings(0, 1),
            grids: None,
        };
        let mut budget = 10_000;
        let out = stage.evaluate(&source, true, &mut budget).unwrap();
        assert_eq!(out.positions, source.positions);
        assert_eq!(out.corner_verts, source.corner_verts);
    }
}
