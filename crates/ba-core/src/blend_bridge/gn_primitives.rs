use super::super::{
    charge,
    mesh_nodes::{Data, Domain, Geo, Storage},
    surface_geometry::{FACES, ICO},
};
use anyhow::{Context, Result, ensure};
use glam::Vec3;
use std::collections::HashMap;

fn geometry() -> Geo {
    Geo {
        complete: true,
        materials: vec![0],
        ..Geo::default()
    }
}

pub(super) fn flat(mesh: &mut Geo) {
    let faces = mesh.face_count();
    if faces > 0 {
        mesh.set_attr(
            "sharp_face",
            Domain::Face,
            Data::Bool(vec![true; faces]),
            Storage::Single,
        );
    }
}

pub(super) fn face(mesh: &mut Geo, verts: &[i32], edges: &[i32]) {
    if mesh.face_offsets.is_empty() {
        mesh.face_offsets.push(0);
    }
    mesh.corner_verts.extend_from_slice(verts);
    mesh.corner_edges.extend_from_slice(edges);
    mesh.face_offsets.push(mesh.corner_verts.len() as i32);
}

pub(super) fn polygon(mesh: &mut Geo, edge_map: &mut HashMap<[i32; 2], i32>, verts: &[i32]) {
    if mesh.face_offsets.is_empty() {
        mesh.face_offsets.push(0);
    }
    mesh.corner_verts.extend_from_slice(verts);
    let edges = &mut mesh.edges;
    mesh.corner_edges.extend(
        verts
            .iter()
            .zip(verts.iter().cycle().skip(1))
            .map(|(&a, &b)| {
                let pair = [a.min(b), a.max(b)];
                *edge_map.entry(pair).or_insert_with(|| {
                    let id = edges.len() as i32;
                    edges.push(pair);
                    id
                })
            }),
    );
    mesh.face_offsets.push(mesh.corner_verts.len() as i32);
}

pub(super) fn circle_coords(resolution: usize, radius: f32) -> impl Iterator<Item = [f32; 3]> {
    let step = std::f32::consts::TAU / resolution as f32;
    (0..resolution).map(move |i| {
        let (s, c) = (step * i as f32).sin_cos();
        [c * radius, s * radius, 0.0]
    })
}

pub(super) fn line(count: i32, start: Vec3, delta: Vec3, budget: &mut usize) -> Result<Geo> {
    ensure!(
        count >= 0 && start.is_finite() && delta.is_finite(),
        "invalid mesh line"
    );
    charge(budget, count as usize)?;
    let mut mesh = geometry();
    mesh.positions = (0..count)
        .map(|i| (start + delta * i as f32).to_array())
        .collect();
    mesh.edges = (0..count - 1).map(|i| [i, i + 1]).collect();
    Ok(mesh)
}

pub(super) fn grid(
    n: [i32; 2],
    size: [f32; 2],
    uv: Option<&str>,
    budget: &mut usize,
) -> Result<Geo> {
    let [nx, ny] = n;
    let [sx, sy] = size;
    ensure!(
        nx >= 1 && ny >= 1 && sx.is_finite() && sy.is_finite(),
        "invalid grid size"
    );
    let (nx, ny) = (nx as usize, ny as usize);
    let (ex, ey) = (nx - 1, ny - 1);
    let verts = nx.checked_mul(ny).context("grid size overflow")?;
    let corners = ex
        .checked_mul(ey)
        .and_then(|v| v.checked_mul(4))
        .context("grid size overflow")?;
    charge(budget, verts.max(corners).max(nx * ey + ny * ex))?;
    let point = |x: usize, y: usize| (x * ny + y) as i32;
    let dy = if ey == 0 { 0.0 } else { sy / ey as f32 };
    let dx = if ex == 0 { 0.0 } else { sx / ex as f32 };
    let mut mesh = geometry();
    mesh.positions.reserve(verts);
    for x in 0..nx {
        for y in 0..ny {
            mesh.positions.push([
                (x as f32 - ex as f32 * 0.5) * dx,
                (y as f32 - ey as f32 * 0.5) * dy,
                0.0,
            ]);
        }
        for y in 0..ey {
            mesh.edges.push([point(x, y), point(x, y + 1)]);
        }
    }
    for y in 0..ny {
        for x in 0..ex {
            mesh.edges.push([point(x, y), point(x + 1, y)]);
        }
    }
    let mut uvs = if uv.is_some() {
        Vec::with_capacity(corners)
    } else {
        Vec::new()
    };
    for x in 0..ex {
        for y in 0..ey {
            let coords = [(x, y), (x + 1, y), (x + 1, y + 1), (x, y + 1)];
            let x0 = nx * ey + ex * y + x;
            face(
                &mut mesh,
                &coords.map(|(x, y)| point(x, y)),
                &[
                    x0 as i32,
                    ((x + 1) * ey + y) as i32,
                    (x0 + ex) as i32,
                    (x * ey + y) as i32,
                ],
            );
            if uv.is_some() {
                uvs.extend(coords.map(|(x, y)| {
                    [
                        if sx == 0.0 { 0.0 } else { x as f32 / ex as f32 },
                        if sy == 0.0 { 0.0 } else { y as f32 / ey as f32 },
                        0.0,
                    ]
                }));
            }
        }
    }
    if let Some(name) = uv {
        mesh.set_attr(name, Domain::Corner, Data::Vector(uvs), Storage::Array);
    }
    flat(&mut mesh);
    Ok(mesh)
}

pub(super) fn cube(
    n: [i32; 3],
    size: [f32; 3],
    uv: Option<&str>,
    budget: &mut usize,
) -> Result<Geo> {
    ensure!(
        n.iter().all(|&n| n >= 1) && size.iter().all(|v| v.is_finite()),
        "invalid cube size"
    );
    let [x, y, z] = n;
    match (x > 1, y > 1, z > 1) {
        (false, false, false) => return line(1, Vec3::ZERO, Vec3::ZERO, budget),
        (true, false, false) | (false, true, false) | (false, false, true) => {
            let axis = n.iter().position(|&n| n > 1).expect("one nontrivial axis");
            let mut start = Vec3::ZERO;
            let mut delta = Vec3::ZERO;
            start[axis] = -size[axis] * 0.5;
            delta[axis] = size[axis] / (n[axis] - 1) as f32;
            return line(n[axis], start, delta, budget);
        }
        (true, true, false) => return grid([x, y], [size[0], size[1]], uv, budget),
        (true, false, true) => {
            let mut mesh = grid([x, z], [size[0], size[2]], uv, budget)?;
            for p in &mut mesh.positions {
                *p = [p[0], 0.0, p[1]];
            }
            return Ok(mesh);
        }
        (false, true, true) => {
            let mut mesh = grid([z, y], [size[2], size[1]], uv, budget)?;
            for p in &mut mesh.positions {
                *p = [0.0, p[1], -p[0]];
            }
            return Ok(mesh);
        }
        (true, true, true) => {}
    }
    let [nx, ny, nz] = n.map(|v| v as usize - 1);
    let quads = 2 * ((nx as u64) * ny as u64 + (ny as u64) * nz as u64 + (nz as u64) * nx as u64);
    let corners = usize::try_from(quads.checked_mul(4).context("cube size overflow")?)?;
    charge(budget, corners)?;
    let mut mesh = geometry();
    let mut index = HashMap::new();
    let delta = [
        size[0] / nx as f32,
        size[1] / ny as f32,
        size[2] / nz as f32,
    ];
    for z in 0..=nz {
        for y in 0..=ny {
            let full = z == 0 || z == nz || y == 0 || y == ny;
            let xs = (0..=if full { nx } else { 0 }).chain((!full).then_some(nx));
            for x in xs {
                index.insert([x, y, z], mesh.positions.len() as i32);
                mesh.positions.push(std::array::from_fn(|i| {
                    -size[i] * 0.5 + delta[i] * [x, y, z][i] as f32
                }));
            }
        }
    }
    let mut edges = HashMap::new();
    let mut tex = if uv.is_some() {
        Vec::with_capacity(corners)
    } else {
        Vec::new()
    };
    let mut add_side = |columns: usize, rows: usize, side: usize| {
        let reversed = matches!(side, 0 | 3 | 4);
        for j in 0..rows {
            for i in 0..columns {
                let quad = if reversed {
                    [(i, j), (i, j + 1), (i + 1, j + 1), (i + 1, j)]
                } else {
                    [(i, j), (i + 1, j), (i + 1, j + 1), (i, j + 1)]
                };
                let points = quad.map(|(a, b)| match side {
                    0 => [a, b, 0],
                    1 => [a, 0, b],
                    2 => [a, b, nz],
                    3 => [a, ny, b],
                    4 => [0, a, b],
                    _ => [nx, a, b],
                });
                let verts = points.map(|p| index[&p]);
                // Blender inserts each face's closing edge first.
                let [a, b] = [verts[3].min(verts[0]), verts[3].max(verts[0])];
                edges.entry([a, b]).or_insert_with(|| {
                    let i = mesh.edges.len() as i32;
                    mesh.edges.push([a, b]);
                    i
                });
                polygon(&mut mesh, &mut edges, &verts);
                if uv.is_some() {
                    tex.extend(quad.map(|(a, b)| {
                        let u = 0.25 * (a as f32 / columns as f32);
                        let v = 0.25 * (b as f32 / rows as f32);
                        match side {
                            0 => [0.25 + u, 0.375 - v, 0.0],
                            1 => [0.25 + u, 0.375 + v, 0.0],
                            2 => [0.25 + u, 0.625 + v, 0.0],
                            3 => [1.0 - u, 0.375 + v, 0.0],
                            4 => [0.25 - u, 0.375 + v, 0.0],
                            _ => [0.50 + u, 0.375 + v, 0.0],
                        }
                    }));
                }
            }
        }
    };
    for (side, (columns, rows)) in [(nx, ny), (nx, nz), (nx, ny), (nx, nz), (ny, nz), (ny, nz)]
        .into_iter()
        .enumerate()
    {
        add_side(columns, rows, side);
    }
    if let Some(uv) = uv {
        mesh.set_attr(uv, Domain::Corner, Data::Vector(tex), Storage::Array);
    }
    flat(&mut mesh);
    Ok(mesh)
}

pub(super) fn circle(n: i32, radius: f32, fill: i64, budget: &mut usize) -> Result<Geo> {
    ensure!(
        n >= 3 && radius.is_finite() && (0..=2).contains(&fill),
        "invalid mesh circle"
    );
    charge(budget, n as usize * if fill == 2 { 3 } else { 1 })?;
    let mut mesh = geometry();
    mesh.positions.extend(circle_coords(n as usize, radius));
    mesh.edges.extend((0..n).map(|i| [i, (i + 1) % n]));
    if fill == 1 {
        let indices: Vec<_> = (0..n).collect();
        face(&mut mesh, &indices, &indices);
    } else if fill == 2 {
        mesh.positions.push([0.0; 3]);
        mesh.edges.extend((0..n).map(|i| [i, n]));
        for i in 0..n {
            let j = (i + 1) % n;
            face(&mut mesh, &[i, j, n], &[i, n + j, n + i]);
        }
    }
    flat(&mut mesh);
    Ok(mesh)
}

// The icosahedron is unwrapped on a triangular lattice with a seam.
const ICO_U: [f32; 12] = [
    0.0, 0.090910, 0.181819, 0.272728, 0.363637, 0.454546,
    0.545455, 0.636364, 0.727273, 0.818182, 0.909091, 1.,
];
const ICO_UV: [[(usize, usize); 3]; 20] = [
    [(2,0),(3,1),(1,1)], [(3,1),(4,0),(5,1)], [(10,0),(11,1),(9,1)],
    [(8,0),(9,1),(7,1)], [(6,0),(7,1),(5,1)], [(3,1),(5,1),(4,2)],
    [(1,1),(3,1),(2,2)], [(9,1),(11,1),(10,2)], [(7,1),(9,1),(8,2)],
    [(5,1),(7,1),(6,2)], [(3,1),(4,2),(2,2)], [(1,1),(2,2),(0,2)],
    [(9,1),(10,2),(8,2)], [(7,1),(8,2),(6,2)], [(5,1),(6,2),(4,2)],
    [(2,2),(4,2),(3,3)], [(0,2),(2,2),(1,3)], [(8,2),(10,2),(9,3)],
    [(6,2),(8,2),(7,3)], [(4,2),(6,2),(5,3)],
];

pub(super) fn ico(level: i32, radius: f32, uv: Option<&str>, budget: &mut usize) -> Result<Geo> {
    let level = level.max(1);
    ensure!(
        level <= 12 && radius.is_finite(),
        "invalid icosphere resolution"
    );
    charge(budget, 60usize << ((level - 1) * 2))?;
    let mut mesh = geometry();
    mesh.positions
        .extend(ICO.map(|p| (Vec3::from_array(p) * (radius / 200.0)).to_array()));
    let key = |a: i32, b: i32| [a.min(b), a.max(b)];
    let mut faces = FACES.to_vec();
    let mut edges = Vec::new();
    let mut seen = HashMap::new();
    for &[a, b, c] in &faces {
        for (u, v) in [(c, a), (a, b), (b, c)] {
            seen.entry(key(u, v)).or_insert_with(|| {
                edges.push([u, v]);
            });
        }
    }
    let mut uvs = uv.map(|_| ICO_UV.map(|face| face.map(|(x, y)| {
        Vec3::new(ICO_U[x], [0., 0.157461, 0.314921, 0.472382][y], 0.)
    })).to_vec());
    fn split<T: Copy>([_,b,c]: [T;3], [d,e,f]: [T;3]) -> [[T;3];3] {
        [[f,e,c], [f,d,e], [d,b,e]]
    }
    for _ in 1..level {
        let mut midpoint = HashMap::with_capacity(edges.len());
        let mut opposite = Vec::with_capacity(edges.len());
        for edge in &mut edges {
            let [a,b] = *edge;
            let p = Vec3::from_array(mesh.positions[a as usize]) + Vec3::from_array(mesh.positions[b as usize]);
            let m = mesh.positions.len() as i32;
            mesh.positions.push((p.normalize_or_zero() * radius.abs()).to_array());
            midpoint.insert(key(a,b), m);
            *edge = [m,b];
            opposite.push([a,m]);
        }
        edges.extend(opposite);
        let count = faces.len();
        faces.reserve(count * 3);
        if let Some(uvs) = &mut uvs { uvs.reserve(count * 3); }
        for i in (0..count).rev() {
            let [a,b,c] = faces[i];
            let [d,e,f] = [(a,b),(b,c),(c,a)].map(|(u,v)| midpoint[&key(u,v)]);
            faces[i] = [a,d,f];
            faces.extend(split([a,b,c], [d,e,f]));
            edges.extend([[f,e], [d,f], [d,e]]);
            if let Some(uvs) = &mut uvs {
                let [a,b,c] = uvs[i];
                let [d,e,f] = [(a+b)*0.5, (b+c)*0.5, (c+a)*0.5];
                uvs[i] = [a,d,f];
                uvs.extend(split([a,b,c], [d,e,f]));
            }
        }
    }
    let mut indices = HashMap::with_capacity(edges.len());
    for (i, [a,b]) in edges.into_iter().enumerate() {
        indices.insert(key(a,b), i as i32);
        mesh.edges.push(key(a,b));
    }
    for triangle @ [a,b,c] in faces {
        face(&mut mesh, &triangle, &[(a,b),(b,c),(c,a)].map(|(u,v)| indices[&key(u,v)]));
    }
    if let (Some(name),Some(uvs)) = (uv, uvs) {
        mesh.set_attr(name, Domain::Corner, Data::Vector(uvs.into_iter().flatten()
            .map(|p| p.to_array()).collect()), Storage::Array);
    }
    for (name, domain) in [(".uv_select_edge", Domain::Corner),
        (".uv_select_face", Domain::Face), (".uv_select_vert", Domain::Corner)]
    {
        mesh.set_attr(name, domain, Data::Bool(vec![false; mesh.domain_size(domain)]), Storage::Single);
    }
    flat(&mut mesh);
    Ok(mesh)
}

pub(super) fn cone(
    n: i32,
    sides: i32,
    caps: i32,
    top: f32,
    bottom: f32,
    depth: f32,
    centered: bool,
    fill: i64,
    names: [Option<&str>; 3],
    uv_name: Option<&str>,
    budget: &mut usize,
) -> Result<Geo> {
    ensure!(
        n >= 3 && sides >= 1 && caps >= 1 && (0..=2).contains(&fill),
        "invalid cone resolution or fill"
    );
    ensure!(
        top >= 0.0 && bottom >= 0.0 && [top, bottom, depth].iter().all(|v| v.is_finite()),
        "invalid cone dimensions"
    );
    let z_top = if centered { depth * 0.5 } else { depth };
    let z_bottom = z_top - depth;
    if top == 0.0 && bottom == 0.0 {
        return line(
            sides + 1,
            Vec3::Z * z_top,
            Vec3::NEG_Z * (depth / sides as f32),
            budget,
        );
    }
    // The rings run from the top cap to the bottom cap, with one vertex at a pole.
    let count = (sides as usize + 1 + (caps as usize - 1) * 2)
        .checked_mul(n as usize)
        .and_then(|n| n.checked_mul(6))
        .context("cone size overflow")?;
    charge(budget, count)?;
    let mut mesh = geometry();
    let mut rings = Vec::new();
    let ring = |mesh: &mut Geo, rings: &mut Vec<(i32, bool)>, radius: f32, z: f32| {
        let start = mesh.positions.len() as i32;
        if radius == 0.0 {
            mesh.positions.push([0.0, 0.0, z]);
        } else {
            mesh.positions
                .extend(circle_coords(n as usize, radius).map(|[x, y, _]| [x, y, z]));
        }
        rings.push((start, radius == 0.0));
    };
    if fill != 0 && top > 0.0 {
        if fill == 2 {
            ring(&mut mesh, &mut rings, 0.0, z_top);
        }
        for i in 1..caps {
            ring(&mut mesh, &mut rings, top * i as f32 / caps as f32, z_top);
        }
    }
    let side_start = rings.len();
    for i in 0..=sides {
        let t = i as f32 / sides as f32;
        let radius = if i == sides {
            bottom
        } else {
            top + t * (bottom - top)
        };
        ring(&mut mesh, &mut rings, radius, z_top - t * depth);
    }
    let side_end = rings.len() - 1;
    if fill != 0 && bottom > 0.0 {
        for i in (1..caps).rev() {
            ring(
                &mut mesh,
                &mut rings,
                bottom * i as f32 / caps as f32,
                z_bottom,
            );
        }
        if fill == 2 {
            ring(&mut mesh, &mut rings, 0.0, z_bottom);
        }
    }
    let mut edge_map = HashMap::new();
    let mut cell = |mesh: &mut Geo, a: i32, b: i32| {
        edge_map.insert([a.min(b), a.max(b)], mesh.edges.len() as i32);
        mesh.edges.push([a, b]);
    };
    for (r, &(a, pole)) in rings.iter().enumerate() {
        if !pole {
            for i in 0..n {
                cell(&mut mesh, a + i, a + (i + 1) % n);
            }
        }
        if let Some(&(b, next_pole)) = rings.get(r + 1) {
            for i in 0..n {
                cell(
                    &mut mesh,
                    a + if pole { 0 } else { i },
                    b + if next_pole { 0 } else { i },
                );
            }
        }
    }
    let mut mask = Vec::new();
    if fill == 1 && !rings[0].1 {
        polygon(&mut mesh, &mut edge_map, &(0..n).collect::<Vec<_>>());
        mask.push(0);
    }
    for (r, pair) in rings.windows(2).enumerate() {
        let [(a, ap), (b, bp)] = [pair[0], pair[1]];
        for i in 0..n {
            let j = (i + 1) % n;
            if ap {
                polygon(&mut mesh, &mut edge_map, &[b + i, b + j, a]);
            } else if bp {
                polygon(&mut mesh, &mut edge_map, &[a + i, b, a + j]);
            } else {
                polygon(&mut mesh, &mut edge_map, &[a + i, b + i, b + j, a + j]);
            }
            mask.push(if r < side_start {
                0
            } else if r >= side_end {
                1
            } else {
                2
            });
        }
    }
    if fill == 1
        && let Some(&(b, false)) = rings.last()
    {
        polygon(
            &mut mesh,
            &mut edge_map,
            &(b..b + n).rev().collect::<Vec<_>>(),
        );
        mask.push(1);
    }
    for (class, name) in names.into_iter().enumerate() {
        if let Some(name) = name {
            let point_selection = match class {
                0 if top == 0.0 || fill == 0 => Some(rings[0].0 as usize..rings[0].0 as usize + if top == 0.0 {1} else {n as usize}),
                1 if bottom == 0.0 || fill == 0 => {
                    let start = rings.last().unwrap().0 as usize;
                    Some(start..start + if bottom == 0.0 {1} else {n as usize})
                }
                _ => None,
            };
            let (domain, values) = if let Some(range) = point_selection {
                let mut values = vec![false; mesh.positions.len()];
                values[range].fill(true);
                (Domain::Point, values)
            } else {
                (Domain::Face, mask.iter().map(|&x| x == class).collect())
            };
            mesh.set_attr(name, domain, Data::Bool(values), Storage::Array);
        }
    }
    if let Some(name) = uv_name {
        let mut uv = Vec::with_capacity(mesh.corner_verts.len());
        let c: Vec<_> = circle_coords(n as usize, 0.225).collect();
        let disk = |x: f32, radius: f32, i: i32| {
            let [u,v,_] = c[(i % n) as usize];
            [x + u * radius, 0.25 + v * radius, 0.]
        };
        if top > 0.0 && fill == 1 {
            uv.extend((0..n).map(|i| disk(0.25, 1./caps as f32, i)));
        }
        for (r, pair) in rings.windows(2).enumerate() {
            let (pole, next_pole) = (pair[0].1,pair[1].1);
            let left = (r < side_start) || (r < side_end && top == 0.0);
            let right = (r >= side_end) || (r >= side_start && bottom == 0.0);
            for i in 0..n {
                if left {
                    let (a,b) = if top == 0.0 { (r as f32/sides as f32, (r+1) as f32/sides as f32) } else {
                        let lower = r + usize::from(fill != 2);
                        (lower as f32/caps as f32,(lower+1) as f32/caps as f32)
                    };
                    if pole {
                        uv.extend([disk(0.25,b,i),disk(0.25,b,i+1),disk(0.25,0.,i)]);
                    } else {
                        uv.extend([disk(0.25,a,i),disk(0.25,b,i),disk(0.25,b,i+1),disk(0.25,a,i+1)]);
                    }
                } else if right {
                    let (a,b) = if bottom == 0.0 {
                        (1.0-(r-side_start) as f32/sides as f32,1.0-(r-side_start+1) as f32/sides as f32)
                    } else {
                        (1.0-(r-side_end) as f32/caps as f32,1.0-(r-side_end+1) as f32/caps as f32)
                    };
                    if next_pole {
                        uv.extend([disk(0.75,a,i),disk(0.75,0.,i),disk(0.75,a,i+1)]);
                    } else {
                        uv.extend([disk(0.75,a,i),disk(0.75,b,i),disk(0.75,b,i+1),disk(0.75,a,i+1)]);
                    }
                } else {
                    let x = i as f32/n as f32;
                    let y = if fill == 0 {0.0} else {0.5};
                    let step = (1.-y)/sides as f32;
                    let y = y + (r-side_start) as f32*step;
                    let next = (i+1) as f32/n as f32;
                    uv.extend([[x,y,0.],[x,y+step,0.],[next,y+step,0.],[next,y,0.]]);
                }
            }
        }
        if bottom > 0.0 && fill == 1 {
            uv.extend((0..n).rev().map(|i| disk(0.75, 1./caps as f32, i)));
        }
        debug_assert_eq!(uv.len(), mesh.corner_verts.len());
        mesh.set_attr(name, Domain::Corner, Data::Vector(uv), Storage::Array);
    }
    flat(&mut mesh);
    Ok(mesh)
}

pub(super) fn sphere_uvs(segments: usize, rings: usize) -> Vec<[f32; 3]> {
    let mut out = Vec::with_capacity(segments * (rings*4 - 2));
    let s = 1.0 / segments as f32;
    let dy = 1.0 / rings as f32;
    for i in 0..segments {
        let i = i as f32;
        out.extend([[(i+0.5)*s,0.,0.],[i*s,dy,0.],[(i+1.0)*s,dy,0.]]);
    }
    for r in 1..rings-1 {
        let y = r as f32 / rings as f32;
        let next = (r+1) as f32 / rings as f32;
        for i in 0..segments {
            let x = i as f32 * s;
            let u = (i+1) as f32 * s;
            out.extend([[x,y,0.],[x,next,0.],[u,next,0.],[u,y,0.]]);
        }
    }
    for i in 0..segments {
        let i = i as f32;
        out.extend([[(i+0.5)*s,1.,0.],[(i+1.0)*s,1.-dy,0.],[i*s,1.-dy,0.]]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parity_geometry_cube_axis_divisions() {
        let mesh = cube([3, 2, 2], [1.0; 3], None, &mut 1000).unwrap();
        assert_eq!(
            mesh.positions[0..3],
            [[-0.5, -0.5, -0.5], [0.0, -0.5, -0.5], [0.5, -0.5, -0.5]]
        );
        assert_eq!(
            (mesh.positions.len(), mesh.edges.len(), mesh.face_count()),
            (12, 20, 10)
        );
        assert_eq!(&mesh.corner_verts[mesh.face(8)], &[0, 6, 9, 3]);
    }
}
