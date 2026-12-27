use super::*;
use super::super::edge_slide::{Directions, MeshRails, Plan, Rail, Slide};
use glam::Vec3;
use std::collections::{HashMap, VecDeque};

pub(in crate::native_script_ops::ops::transform) struct UvSlidePlan {
    pub plan: Plan,
    pub aspect: DVec2,
    pub pivot: DVec3,
    targets: Vec<(Handle, String)>,
}

pub(in crate::native_script_ops::ops::transform) fn slide_uv(e: &mut NativeEngine, k: &Kw, t: &Targets, space: Handle, kind: Slide) -> Rna<&'static str> {
    let Some(plan) = UvSlidePlan::read(e, k, t, space, kind, None)? else { return CANCELLED; };
    let direction = DVec3::from_array(array(k, "direction", [0.; 3])?) * plan.aspect.extend(1.);
    let positions = plan.positions(plan.plan.clamp_value(scalar(k, "value", 0.)?), direction)?;
    plan.write(e, &positions)
}

impl UvSlidePlan {
    pub fn read(e: &NativeEngine, k: &Kw, t: &Targets, space: Handle, kind: Slide, cursor: Option<DVec3>) -> Rna<Option<Self>> {
        let aspect = uv_aspect(e, t, space)?;
        let settings = uv_edit::Settings::read(e)?;
        let single = kind == Slide::Edge && flag(k, "single_side")?;
        let mut objects = HashMap::new();
        for object in edit_objects(e, t)? {
            if let Some(mesh) = e.ptr(object, "data")? { objects.insert(mesh, object); }
        }
        let mut targets = Vec::new();
        let mut plans = Vec::new();
        let mut center = Centers::default();
        for mesh in uv_edit::load(e, t, settings)? {
            let handle = mesh.transform_mesh_handle();
            let Some(&object) = objects.get(&handle) else { continue; };
            let rails = rails(&mesh, settings, aspect, kind, single);
            if rails.is_empty() { continue; }
            let point = |r: &Rail| (mesh.coords[r.vertex] * aspect).extend(0.);
            for rail in &rails { center.add(point(rail)); }
            let cursor_ref = cursor.map(|p| p * aspect.extend(1.)).and_then(|p| rails.iter().enumerate().min_by(|(_, a), (_, b)| {
                point(a).distance_squared(p).total_cmp(&point(b).distance_squared(p))
            }).map(|(i, _)| i)).unwrap_or(0);
            let original = mesh.coords.iter().flat_map(|p| [((p.x * aspect.x) as f32), ((p.y * aspect.y) as f32), 0.]).collect();
            plans.push(MeshRails { object, mesh: handle, world: DMat4::IDENTITY, original, rails, cursor_ref, mirror: None });
            targets.push((handle, mesh.transform_uv_target().1.to_owned()));
        }
        let Some(plan) = Plan::from_uv(k, kind, plans)? else { return Ok(None); };
        Ok(Some(Self { plan, aspect, pivot: center.sum / center.count as f64 / aspect.extend(1.), targets }))
    }

    pub fn positions(&self, value: f64, direction: DVec3) -> Rna<Vec<(u64, Vec<(usize, [f32; 2])>)>> {
        self.plan.positions(value, direction).map(|meshes| meshes.into_iter().map(|(object, rows)| {
            let rows = rows.into_iter().map(|(i, [x, y, _])| {
                (i, [(f64::from(x) / self.aspect.x) as f32, (f64::from(y) / self.aspect.y) as f32])
            }).collect();
            (object, rows)
        }).collect())
    }

    pub fn write(self, e: &mut NativeEngine, positions: &[(u64, Vec<(usize, [f32; 2])>)]) -> Rna<&'static str> {
        e.transaction(|e| {
            for ((mesh, layer), (_, rows)) in self.targets.into_iter().zip(positions) {
                if !rows.is_empty() { e.mesh_patch_uvs(mesh, &layer, rows)?; }
            }
            FINISHED
        })
    }
}

fn rails(mesh: &uv_edit::Uv, settings: uv_edit::Settings, aspect: DVec2, kind: Slide, single: bool) -> Vec<Rail> {
    let (offsets, verts) = mesh.transform_topology();
    let mut ids = vec![usize::MAX; verts.len()];
    let mut groups = HashMap::new();
    let mut representative = Vec::new();
    for l in mesh.selected_loops(settings) {
        let [u, v] = mesh.coords[l].to_array();
        ids[l] = *groups.entry((verts[l], (u + 0.).to_bits(), (v + 0.).to_bits())).or_insert_with(|| {
            let i = representative.len();
            representative.push(l);
            i
        });
    }
    let point = |l: usize| mesh.coords[l] * aspect;
    let direction = |from, to| (point(to) - point(from)).extend(0.).as_vec3();
    let mut neighbors = if kind == Slide::Vertex { vec![Vec::new(); representative.len()] } else { Vec::new() };
    let mut links = if kind == Slide::Edge { vec![Vec::<(usize, Vec3, Vec3)>::new(); representative.len()] } else { Vec::new() };
    for range in offsets.windows(2) {
        let start = range[0] as usize;
        let end = range[1] as usize;
        let n = end - start;
        if n < 3 { continue; }
        let corner = |i| start + i % n;
        for j in 0..n {
            let l = corner(j);
            if ids[l] == usize::MAX { continue; }
            if kind == Slide::Vertex {
                for other in [corner(j + n - 1), corner(j + 1)] {
                    let delta = direction(l, other);
                    if !neighbors[ids[l]].iter().any(|d: &Vec3| d.abs_diff_eq(delta, f32::EPSILON)) {
                        neighbors[ids[l]].push(delta);
                    }
                }
                continue;
            }
            let r = corner(j + 1);
            if ids[r] == usize::MAX || ids[l] == ids[r] || !mesh.transform_edge_selected(settings, l) { continue; }
            let p = corner(j + n - 1);
            let q = corner(j + 2);
            let across = |j, near| {
                let l = corner(j);
                if ids[near] == usize::MAX { return direction(l, near); }
                if n == 4 { return direction(l, corner(j + 2)); }
                let d = opposite(point, start, n, j);
                d.extend(0.).as_vec3()
            };
            let [a, b] = [across(j, p), across(j + 1, q)];
            links[ids[l]].push((ids[r], a, b));
            links[ids[r]].push((ids[l], b, a));
        }
    }
    let directions: Vec<_> = if kind == Slide::Vertex {
        neighbors.into_iter().map(Directions::Vertex).collect()
    } else {
        if links.iter().any(|row| {
            let Some(&(first, ..)) = row.first() else { return true; };
            let second = row.iter().find(|&&(neighbor, ..)| neighbor != first).map(|&(n, ..)| n);
            second.is_some_and(|s| row.iter().any(|&(n, ..)| n != first && n != s))
        }) { return Vec::new(); }
        let mut visited = vec![false; links.len()];
        let mut sides = vec![[None; 2]; links.len()];
        let mut queue = VecDeque::new();
        let mut component = Vec::new();
        for seed in 0..links.len() {
            if visited[seed] { continue; }
            visited[seed] = true;
            queue.push_back(seed);
            while let Some(i) = queue.pop_front() {
                if single { component.push(i); }
                for &(n, a, b) in &links[i] {
                    let matches = |slot: Option<Vec3>, d: Vec3| slot.is_some_and(|v| v.abs_diff_eq(d, f32::EPSILON));
                    let side = (0..2).find(|&s| matches(sides[i][s], a) && (sides[n][s].is_none() || matches(sides[n][s], b)))
                        .or_else(|| (0..2).find(|&s| matches(sides[n][s], b) && sides[i][s].is_none()))
                        .or_else(|| (0..2).find(|&s| sides[i][s].is_none() && sides[n][s].is_none()))
                        .unwrap_or_else(|| usize::from(sides[i][1].unwrap_or(Vec3::ZERO).normalize_or_zero().dot(a) > sides[i][0].unwrap_or(Vec3::ZERO).normalize_or_zero().dot(a)));
                    sides[i][side].get_or_insert(a);
                    sides[n][side].get_or_insert(b);
                    if !visited[n] { visited[n] = true; queue.push_back(n); }
                }
            }
            if single {
                let length = component.iter().fold([0.; 2], |[a, b], &i| [
                    a + sides[i][0].map_or(0., Vec3::length),
                    b + sides[i][1].map_or(0., Vec3::length),
                ]);
                let side = usize::from(length[1] > length[0]);
                for i in component.drain(..) { sides[i] = [sides[i][side], None]; }
            }
        }
        sides.into_iter().map(|s| Directions::Edge(s.map(|d| d.unwrap_or(Vec3::ZERO)))).collect()
    };
    ids.into_iter().enumerate().filter_map(|(vertex, i)| {
        let directions = match directions.get(i)? {
            Directions::Edge(rail) => Directions::Edge(*rail),
            Directions::Vertex(rail) if !rail.is_empty() => Directions::Vertex(rail.clone()),
            _ => return None,
        };
        Some(Rail { vertex, directions })
    }).collect()
}

fn opposite(point: impl Fn(usize) -> DVec2, start: usize, len: usize, i: usize) -> DVec2 {
    let at = |i| point(start + i % len);
    let origin = at(i);
    let prev = at(i + len - 1);
    let next = at(i + 1);
    let axis = (next - prev).perp();
    (1..len - 1).filter_map(|j| {
        let a = at(i + j);
        let segment = at(i + j + 1) - a;
        let cross = axis.perp_dot(segment);
        if cross.abs() <= f64::EPSILON { return None; }
        let v = a - origin;
        let t = v.perp_dot(axis) / cross;
        (0. ..=1.).contains(&t).then(|| axis * (v.perp_dot(segment) / cross))
    }).min_by(|a, b| a.length_squared().total_cmp(&b.length_squared())).unwrap_or((prev + next) * 0.5 - origin)
}
