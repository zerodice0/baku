use super::*;
use super::uv_selection::{Settings, load};
use ba_core::bmesh::uv::editor_topology::NONE;
use glam::Vec2;

pub(super) fn snap(e: &mut NativeEngine, k: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let mode = choice(k, "target", "PIXELS", &["PIXELS", "CURSOR", "CURSOR_OFFSET", "ADJACENT_UNSELECTED"])?;
    let s = Settings::read(e, t)?;
    let work = load(e, t, s)?;
    let space = space(e,t).ok_or_else(|| ShimError::missing("no UV editor"))?;
    let v = e.value(space)?;
    let cursor = Vec2::from_array(v.floats("cursor"));
    let size = super::view::image_size(e, t);
    let offset = if mode == "CURSOR_OFFSET" {
        let mut n = 0;
        let (mut sum, mut lo, mut hi) = (Vec2::ZERO, Vec2::splat(f32::INFINITY), Vec2::splat(f32::NEG_INFINITY));
        for m in &work {
            for i in m.selected_uvs() { let p = m.uv[i]; sum += p; lo = lo.min(p); hi = hi.max(p); n += 1; }
        }
        if n == 0 { return Ok("CANCELLED"); }
        cursor - if v.int("around") == 0 { (lo + hi) * 0.5 } else { sum / n as f32 }
    } else { Vec2::ZERO };
    let mut any = false;
    for mut m in work {
        let ids: Vec<_> = m.selected_uvs().collect();
        if ids.is_empty() { continue; }
        let neighbors = if mode == "ADJACENT_UNSELECTED" {
            let mut positions = vec![(Vec2::ZERO, 0u32); m.mesh.positions.len()];
            for f in m.faces() {
                for i in m.loops(f) {
                    if !m.v[i] {
                        let (sum, n) = &mut positions[m.mesh.corner_verts[i] as usize];
                        *sum += m.uv[i]; *n += 1;
                    }
                }
            }
            positions
        } else { Vec::new() };
        let mut changed = false;
        for i in ids {
            let xy = match mode {
                "PIXELS" => (m.uv[i] * size).round() / size,
                "CURSOR" => cursor,
                "CURSOR_OFFSET" => m.uv[i] + offset,
                _ => {
                    let (sum, n) = neighbors[m.mesh.corner_verts[i] as usize];
                    if n == 0 { continue; }
                    sum / n as f32
                }
            };
            changed |= m.uv[i] != xy;
            m.uv[i] = xy;
            any = true;
        }
        if changed { m.store_uv(e)?; }
    }
    Ok(if any { "FINISHED" } else { "CANCELLED" })
}

fn root(roots: &mut [usize], mut f: usize) -> usize {
    while f != roots[f] { roots[f] = roots[roots[f]]; f = roots[f]; }
    f
}

pub(super) fn arrange(e: &mut NativeEngine, k: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let initial = choice(k,"initial_position","BOUNDING_BOX", &["BOUNDING_BOX", "UV_GRID", "ACTIVE_UDIM", "CURSOR"])?;
    let axis = usize::from(choice(k,"axis","Y", &["X","Y"])? == "Y");
    let align = choice(k,"align","MIN", &["MIN","MAX","CENTER","NONE"])?;
    let order = choice(k,"order","LARGE_TO_SMALL", &["LARGE_TO_SMALL","SMALL_TO_LARGE","Fixed"])?;
    let margin = number(k,"margin",0.05)?.clamp(0., 1.);
    let other = 1 - axis;
    let s = Settings::read(e, t)?;
    let space=space(e,t);
    let work=load(e,t,s)?;
    let mut pos = Vec2::ZERO;
    let (mut lo, mut hi) = (Vec2::ZERO, Vec2::ONE);
    match initial {
        "BOUNDING_BOX" => {
            lo = Vec2::splat(f32::INFINITY);
            hi = Vec2::splat(f32::NEG_INFINITY);
            for m in &work { for i in m.selected_uvs() { lo = lo.min(m.uv[i]); hi = hi.max(m.uv[i]); } }
            if !lo.is_finite() { return Ok("FINISHED"); }
        }
        "UV_GRID" => if let Some(h)=space {
            let v=e.value(h)?;
            let dim=|i|v.field("tile_grid_shape").and_then(|v|v.at(i)).map_or(1.,|v|v.int("") as f32);
            hi=Vec2::new(dim(0),dim(1));
        },
        "ACTIVE_UDIM" => if let Some(ima)=space.map(|h|e.ptr(h,"image")).transpose()?.flatten() {
            let v = e.value(ima)?;
            if v.int("source") == 6 {
                let i = v.int("active_tile_index");
                lo = Vec2::new((i % 10) as f32, (i / 10) as f32);
                hi = lo + Vec2::ONE;
            }
        },
        _ => if let Some(h)=space {pos=Vec2::from_array(e.value(h)?.floats("cursor"));},
    }
    if initial != "CURSOR" {
        pos[axis] = lo[axis];
        pos[other] = match align { "MIN" => lo[other], "CENTER" => (lo[other] + hi[other]) * 0.5, _ => hi[other] };
    }
    for mut m in work {
        let mut roots: Vec<_> = (0..m.visible.len()).collect();
        let seams=super::super::uv::flags(e,m.handle,"uv_seam",m.mesh.edges.len())?;
        for (i, &j) in m.topology.edge_next.iter().enumerate() {
            if j == NONE || seams[m.mesh.corner_edges[i] as usize] { continue; }
            let next = &m.topology.next;
            let group = &m.topology.vertex;
            let matching = |u: usize, v: usize| m.v[u] && m.v[v] && group[u] == group[v];
            if matching(i, j) || matching(i, next[j]) || matching(next[i], j) || matching(next[i], next[j]) {
                let a = root(&mut roots, m.topology.face[i]);
                let b = root(&mut roots, m.topology.face[j]);
                roots[a.max(b)] = a.min(b);
            }
        }
        let mut groups = Vec::new();
        let mut keys = vec![NONE; roots.len()];
        let mut ids = Vec::new();
        for i in m.selected_uvs() {
            let r = root(&mut roots, m.topology.face[i]);
            if keys[r] == NONE {
                keys[r] = groups.len();
                groups.push((keys[r], m.uv[i], m.uv[i]));
            }
            let group = keys[r];
            let (_, lo, hi) = &mut groups[group];
            *lo = lo.min(m.uv[i]); *hi = hi.max(m.uv[i]);
            ids.push((i, group));
        }
        groups.sort_by(|&(_, a, b), &(_, c, d)| {
            let area = |s: Vec2| s.x * s.y;
            match order {
                "Fixed" => a[axis].total_cmp(&c[axis]),
                "LARGE_TO_SMALL" => area(d - c).total_cmp(&area(b - a)),
                _ => area(b - a).total_cmp(&area(d - c)),
            }
        });
        let mut offset = vec![Vec2::ZERO; groups.len()];
        for (id, lo, hi) in groups {
            let shift = &mut offset[id];
            shift[axis] = pos[axis] - lo[axis];
            shift[other] = match align {
                "MIN" => pos[other] - lo[other], "MAX" => pos[other] - hi[other],
                "CENTER" => pos[other] - (lo[other] + hi[other]) * 0.5, _ => 0.,
            };
            pos[axis] += (hi[axis] - lo[axis]) + margin;
        }
        let mut changed = false;
        for (i, group) in ids {
            let p = m.uv[i] + offset[group];
            changed |= p != m.uv[i];
            m.uv[i] = p;
        }
        if changed { m.store_uv(e)?; }
    }
    Ok("FINISHED")
}
