use super::{gn_poisson::{FACE_NEIGHBORS, row_coord, voxel_index}, gn_volume::{FloatGrid, VoxelTile}, *};

#[derive(Clone)]
pub(super) struct TypedGrid {
    pub topology: FloatGrid,
    pub values: Data,
    pub background: Scalar,
}

pub(super) fn allocate(transform: Mat4, background: f32, min: [i32; 3], max: [i32; 3], budget: &mut usize) -> Result<FloatGrid> {
    let dims = std::array::from_fn(|i| (i64::from(max[i]) - i64::from(min[i]) + 1).max(0) as usize);
    let n = dims.into_iter().try_fold(1usize, usize::checked_mul).context("grid dimensions overflow")?;
    charge(budget, n)?;
    Ok(FloatGrid { dims, origin_ijk: min, transform, background, is_sdf: false, values: vec![background; n], active: vec![false; n], tiles: Vec::new() })
}

pub(super) fn grid_from_rows(
    source: &FloatGrid, background: Scalar, elements: &[VoxelTile], values: &Data, budget: &mut usize,
) -> Result<Value> {
    charge(budget, source.len())?;
    let mut topology = FloatGrid {
        dims: source.dims, origin_ijk: source.origin_ijk, transform: source.transform,
        background: 0.0, is_sdf: false, values: Vec::new(),
        active: source.active.clone(), tiles: source.tiles.clone(),
    };
    fn expand<T: Copy>(topology: &FloatGrid, elements: &[VoxelTile], values: &[T], background: T) -> Vec<T> {
        let mut out = vec![background; topology.len()];
        for (tile, &value) in elements.iter().zip(values) {
            for p in tile.coords() { out[voxel_index(topology, p).unwrap()] = value; }
        }
        out
    }
    let values = match (background, values) {
        (Scalar::Float(b), Data::Float(v)) => {
            topology.values = expand(&topology, elements, v, b);
            topology.background = b;
            return Ok(Value::Grid(Some(Rc::new(topology))));
        }
        (Scalar::Bool(b), Data::Bool(v)) => Data::Bool(expand(&topology, elements, v, b)),
        (Scalar::Int(b), Data::Int(v)) => Data::Int(expand(&topology, elements, v, b)),
        (Scalar::Vector(b), Data::Vector(v)) => Data::Vector(expand(&topology, elements, v, b)),
        _ => bail!("grid and field type mismatch"),
    };
    Ok(Value::TypedGrid(Rc::new(TypedGrid { topology, values, background })))
}

pub(super) fn grid_to_points(
    grid: &FloatGrid, data: Option<&Data>, prefix: &str, budget: &mut usize,
) -> Result<Geo> {
    let rows = grid_elements(grid, false, budget)?;
    if rows.is_empty() { return Ok(Geo::default()); }
    let positions = rows.iter().map(|row| grid.index_to_world(Vec3::from_array(row.origin.map(|v| v as f32))).to_array()).collect();
    let indices = || rows.iter().map(|row| voxel_index(grid, row.origin).unwrap());
    let values = match data {
        Some(Data::Bool(v)) => Data::Bool(indices().map(|i| v[i]).collect()),
        Some(Data::Int(v)) => Data::Int(indices().map(|i| v[i]).collect()),
        Some(Data::Vector(v)) => Data::Vector(indices().map(|i| v[i]).collect()),
        _ => Data::Float(indices().map(|i| grid.values[i]).collect()),
    };
    let mut geo = Geo { positions, cloud: true, complete: true, ..Geo::default() };
    let mut column = |name, data, storage| geo.set_attr(&format!("{prefix}{name}"), Domain::Point, data, storage);
    column("Value", values, Storage::Array);
    for (axis, name) in ["X", "Y", "Z"].into_iter().enumerate() {
        column(name, Data::Int(rows.iter().map(|row| row.origin[axis]).collect()), Storage::Array);
    }
    let tiles = rows[0].extent != 1;
    let uniform_extent = rows[0].extent == rows.last().unwrap().extent;
    column("Is Tile", Data::Bool(rows.iter().map(|row| row.extent != 1).collect()),
        if !tiles || rows.last().unwrap().extent > 1 { Storage::Single } else { Storage::Array });
    column("Extent", Data::Int(rows.iter().map(|row| row.extent).collect()),
        if uniform_extent { Storage::Single } else { Storage::Array });
    Ok(geo)
}

impl TypedGrid {
    pub(super) fn set_background(&mut self, background: Scalar, update: bool) {
        macro_rules! update_values {
            ($values:ident, $old:ident, $new:ident) => {
                for (value, &active) in $values.iter_mut().zip(&self.topology.active) {
                    if !active && (update || *value == $old) { *value = $new; }
                }
            };
        }
        match (&mut self.values, self.background, background) {
            (Data::Int(v), Scalar::Int(old), Scalar::Int(new)) => update_values!(v, old, new),
            (Data::Bool(v), Scalar::Bool(old), Scalar::Bool(new)) => update_values!(v, old, new),
            (Data::Vector(v), Scalar::Vector(old), Scalar::Vector(new)) => update_values!(v, old, new),
            _ => return,
        }
        self.background = background;
    }

    pub(super) fn at(&self, p: [i32; 3]) -> Scalar {
        let Some(i) = voxel_index(&self.topology, p) else { return self.background; };
        match &self.values {
            Data::Bool(values) => Scalar::Bool(values[i]),
            Data::Int(values) => Scalar::Int(values[i]),
            Data::Vector(values) => Scalar::Vector(values[i]),
            _ => self.background,
        }
    }

    pub(super) fn world(&self, inverse: Mat4, p: [f32; 3], interpolation: i32) -> Scalar {
        let p = inverse.transform_point3(Vec3::from_array(p));
        if interpolation == 0 || matches!(self.background, Scalar::Bool(_)) {
            return self.at((p + Vec3::splat(0.5)).floor().as_ivec3().to_array());
        }
        let base = p.floor();
        let [x, y, z] = base.as_ivec3().to_array();
        let t = p - base;
        let vertex = |dx, dy, dz| self.at([x + dx, y + dy, z + dz]);
        let combine = |f: &dyn Fn(Scalar) -> f32| {
            if interpolation == 1 {
                let mix = |a: f32, b: f32, t: f32| a + (b - a) * t;
                let y = |dz| mix(mix(f(vertex(0, 0, dz)), f(vertex(1, 0, dz)), t.x),
                    mix(f(vertex(0, 1, dz)), f(vertex(1, 1, dz)), t.x), t.y);
                mix(y(0), y(1), t.z)
            } else {
                let center = if interpolation == 2 { (p + Vec3::splat(0.5)).floor() } else { base };
                let d = (center - base).as_ivec3();
                let (size, weights) = if interpolation == 2 {
                    (3, (p - center).to_array().map(|t| [0.5 * (0.5 - t).powi(2), 0.75 - t*t, 0.5 * (0.5 + t).powi(2), 0.0]))
                } else {
                    (4, t.to_array().map(|t| [(1.0 - t).powi(3) / 6.0, (3.0*t*t*t - 6.0*t*t + 4.0) / 6.0,
                        (-3.0*t*t*t + 3.0*t*t + 3.0*t + 1.0) / 6.0, t.powi(3) / 6.0]))
                };
                let [wx, wy, wz] = weights;
                let mut value = 0.0;
                for k in 0..size { for j in 0..size { for i in 0..size {
                    value += f(vertex(d.x+i as i32-1, d.y+j as i32-1, d.z+k as i32-1)) * wx[i] * wy[j] * wz[k];
                } } }
                value
            }
        };
        match self.background {
            Scalar::Int(_) => {
                let center = if interpolation == 2 { (p + Vec3::splat(0.5)).floor() } else { base };
                let d = (center - base).as_ivec3();
                let [tx, ty, tz] = (p - center).to_array();
                let (size, start) = match interpolation { 1 => (2, 0), 2 => (3, -1), _ => (4, -1) };
                // Blender evaluates each Z, Y and X kernel in the voxel's native type.
                let kernel = |v: [i32; 4], w: f32| {
                    let [a, b, c, d] = v.map(f64::from);
                    match interpolation {
                        1 => v[0].wrapping_add((w * v[1].wrapping_sub(v[0]) as f32) as i32),
                        2 => {
                            let quadratic = (0.5 * (a + c) - b) as i32;
                            let linear = (0.5 * (c - a)) as i32;
                            let constant = (0.125 * (a + c) + 0.75 * b) as i32;
                            (w * (w * quadratic as f32 + linear as f32) + constant as f32) as i32
                        }
                        _ => {
                            let cubic = ((d - a) / 6.0 + 0.5 * (b - c)) as i32;
                            let quadratic = (0.5 * (a + c) - b) as i32;
                            let linear = (0.5 * (c - a)) as i32;
                            let constant = ((a + 4.0 * b + c) / 6.0) as i32;
                            (w * (w * (w * cubic as f32 + quadratic as f32) + linear as f32) + constant as f32) as i32
                        }
                    }
                };
                let mut vx = [0; 4];
                for (i, x) in vx[..size].iter_mut().enumerate() {
                    let mut vy = [0; 4];
                    for (j, y) in vy[..size].iter_mut().enumerate() {
                        let mut vz = [0; 4];
                        for (k, z) in vz[..size].iter_mut().enumerate() {
                            if let Scalar::Int(v) = vertex(d.x+i as i32+start, d.y+j as i32+start, d.z+k as i32+start) {
                                *z = v;
                            }
                        }
                        *y = kernel(vz, tz);
                    }
                    *x = kernel(vy, ty);
                }
                Scalar::Int(kernel(vx, tx))
            }
            Scalar::Vector(_) => Scalar::Vector(std::array::from_fn(|i| combine(&|v| match v {
                Scalar::Vector(v) => v[i], _ => 0.0,
            }))),
            _ => self.background,
        }
    }

    pub(super) fn sample_index(self: Rc<Self>, coords: [Rc<Field>; 3]) -> Rc<Field> {
        let kind = self.values.kind();
        gn_math::map_field(kind, Vec::from(coords), move |args, _| {
            let (Data::Int(x), Data::Int(y), Data::Int(z)) = (&*args[0], &*args[1], &*args[2]) else { bail!("invalid grid coordinates"); };
            let samples = x.iter().zip(y).zip(z).map(|((&x, &y), &z)| self.at([x, y, z]));
            Ok(collect_values(kind, samples))
        })
    }

    pub(super) fn sample(self: Rc<Self>, position: Rc<Field>, interpolation: i32) -> Rc<Field> {
        let kind = self.values.kind();
        let inverse = self.topology.transform.inverse();
        gn_math::map_field(kind, vec![position], move |args, _| {
            let sample = |p| self.world(inverse, p, interpolation);
            let positions = vectors(&args[0])?;
            Ok(match kind {
                Kind::Bool => Data::Bool(positions.iter().map(|&p| matches!(sample(p), Scalar::Bool(true))).collect()),
                Kind::Int => Data::Int(positions.iter().map(|&p| match sample(p) { Scalar::Int(v) => v, _ => 0 }).collect()),
                Kind::Vector => Data::Vector(positions.iter().map(|&p| match sample(p) { Scalar::Vector(v) => v, _ => [0.0; 3] }).collect()),
                _ => unreachable!(),
            })
        })
    }
}

fn collect_values(kind: Kind, values: impl Iterator<Item = Scalar>) -> Data {
    match kind {
        Kind::Bool => Data::Bool(values.map(|v| match v { Scalar::Bool(v) => v, _ => unreachable!() }).collect()),
        Kind::Int => Data::Int(values.map(|v| match v { Scalar::Int(v) => v, _ => unreachable!() }).collect()),
        Kind::Float => Data::Float(values.map(|v| match v { Scalar::Float(v) => v, _ => unreachable!() }).collect()),
        Kind::Vector => Data::Vector(values.map(|v| match v { Scalar::Vector(v) => v, _ => unreachable!() }).collect()),
        Kind::Matrix => unreachable!(),
    }
}

fn typed_remap(source: &TypedGrid, mut topology: FloatGrid, get: impl Fn([i32; 3], usize) -> Scalar) -> Value {
    topology.values = Vec::new();
    let values = collect_values(source.values.kind(), (0..topology.active.len()).map(|i| get(row_coord(&topology, i), i)));
    Value::TypedGrid(Rc::new(TypedGrid { topology, values, background: source.background }))
}

pub(super) fn map_topology(source: Value, f: impl FnOnce(&FloatGrid) -> Result<FloatGrid>) -> Result<Value> {
    match source {
        Value::Grid(Some(g)) => Ok(Value::Grid(Some(Rc::new(f(&g)?)))),
        Value::TypedGrid(g) => {
            let mut topology = g.topology.clone();
            topology.values.resize(topology.active.len(), 0.0);
            let out = f(&topology)?;
            Ok(typed_remap(&g, out, |p, _| g.at(p)))
        }
        _ => Ok(Value::Grid(None)),
    }
}

fn end(grid: &FloatGrid) -> [i32; 3] {
    std::array::from_fn(|i| grid.origin_ijk[i].saturating_add(grid.dims[i] as i32 - 1))
}

fn block(p: [i32; 3], extent: i32) -> [i32; 3] {
    p.map(|i| i.div_euclid(extent) * extent)
}

pub(super) fn boxes(lo: [i32; 3], hi: [i32; 3], extent: i32) -> impl Iterator<Item = [i32; 3]> {
    let [x, y, z] = block(lo, extent);
    let [xx, yy, zz] = block(hi, extent);
    let e = extent as usize;
    (x..=xx).step_by(e).flat_map(move |x| (y..=yy).step_by(e).flat_map(move |y|
        (z..=zz).step_by(e).map(move |z| [x, y, z])))
}

pub(super) fn openvdb_key(p: [i32; 3]) -> ([i32; 3], [i32; 3], [i32; 3], [i32; 3]) {
    (block(p, 4096), block(p, 128), block(p, 8), p)
}

/// OpenVDB NodeManager visits the internal levels before reading the leaves.
pub(super) fn grid_elements(grid: &FloatGrid, include_root: bool, budget: &mut usize) -> Result<Vec<VoxelTile>> {
    if grid.is_empty() { return Ok(Vec::new()); }
    let count = grid.active.iter().filter(|&&on| on).count();
    let covered = grid.tiles.iter().map(|t| (t.extent as usize).pow(3)).sum::<usize>();
    charge(budget, count.saturating_sub(covered).saturating_add(grid.tiles.len()))?;
    let mask: HashSet<_> = grid.tiles.iter().copied().collect();
    let mut rows: Vec<_> = grid.tiles.iter().filter(|t| include_root || t.extent < 4096).copied().collect();
    rows.reserve(count.saturating_sub(covered));
    rows.sort_unstable_by_key(|t| (std::cmp::Reverse(t.extent), openvdb_key(t.origin)));
    let end = end(grid);
    let lo = grid.origin_ijk;
    let bounds = |origin: [i32; 3], extent| {
        let tile = VoxelTile { origin, extent };
        let hi = tile.end();
        (std::array::from_fn(|i| origin[i].max(lo[i])), std::array::from_fn(|i| hi[i].min(end[i])))
    };
    for root in boxes(lo, end, 4096) {
        if mask.contains(&VoxelTile { origin: root, extent: 4096 }) { continue; }
        let (l, h) = bounds(root, 4096);
        for internal in boxes(l, h, 128) {
            if mask.contains(&VoxelTile { origin: internal, extent: 128 }) { continue; }
            let (l,h) = bounds(internal, 128);
            for leaf in boxes(l, h, 8) {
                if mask.contains(&VoxelTile { origin: leaf, extent: 8 }) { continue; }
                let ([x, y, z], [xx, yy, zz]) = bounds(leaf, 8);
                for x in x..=xx { for y in y..=yy { for z in z..=zz {
                    let origin = [x, y, z];
                    if grid.active[voxel_index(grid, origin).unwrap()] { rows.push(VoxelTile { origin, extent: 1 }); }
                } } }
            }
        }
    }
    Ok(rows)
}

fn active_tile(grid: &FloatGrid, tile: VoxelTile) -> bool {
    voxel_index(grid, tile.origin).is_some() && voxel_index(grid, tile.end()).is_some()
        && tile.coords().all(|p| grid.active[voxel_index(grid, p).unwrap()])
}

fn preserve_tiles(out: &mut FloatGrid, candidates: &[VoxelTile]) {
    for &tile in candidates {
        if active_tile(out, tile) { out.tiles.push(tile); }
    }
}


pub(super) fn topology_boolean(a: Value, b: Value, operation: i32, budget: &mut usize) -> Result<Value> {
    let apply = |a: &FloatGrid, b: &FloatGrid, budget: &mut usize| {
        let (lo, hi) = if operation == 1 && !b.is_empty() {
            if a.is_empty() { (b.origin_ijk, end(b)) } else {
                let ae = end(a);
                let be = end(b);
                (std::array::from_fn(|i| a.origin_ijk[i].min(b.origin_ijk[i])), std::array::from_fn(|i| ae[i].max(be[i])))
            }
        } else { (a.origin_ijk, end(a)) };
        let mut out = allocate(a.transform, a.background, lo, hi, budget)?;
        out.is_sdf = a.is_sdf;
        for i in 0..out.len() {
            let p = row_coord(&out, i);
            let ai = voxel_index(a, p);
            let bi = voxel_index(b, p);
            let on_a = ai.is_some_and(|i| a.active[i]);
            let on_b = bi.is_some_and(|i| b.active[i]);
            let keep = match operation { 0 => on_a && on_b, 1 => on_a || on_b, _ => on_a && !on_b };
            out.active[i] = keep;
        }
        let active_leaves = if operation == 1 { HashSet::new() } else {
            out.active.iter().enumerate().filter(|&(_, &active)| active)
                .map(|(i, _)| block(row_coord(&out, i), 8)).collect()
        };
        // Intersection and difference only prune entirely inactive leaves.
        // Values of deactivated voxels in any remaining leaf are still sampled.
        let keeps_value = |p| operation == 1 || active_leaves.contains(&block(p, 8));
        if !a.values.is_empty() {
            for i in 0..out.len() {
                let p = row_coord(&out, i);
                if keeps_value(p) && let Some(ai) = voxel_index(a, p) {
                    out.values[i] = a.values[ai];
                }
            }
        }
        Ok::<_, anyhow::Error>((out, active_leaves))
    };
    Ok(match (a,b) {
        (Value::Grid(Some(a)), Value::Grid(Some(b))) => Value::Grid(Some(Rc::new(apply(&a, &b, budget)?.0))),
        (Value::TypedGrid(a), Value::TypedGrid(b)) if a.values.kind() == b.values.kind() => {
            let (out, active_leaves) = apply(&a.topology, &b.topology, budget)?;
            typed_remap(&a, out, |p, _| {
                if operation == 1 || active_leaves.contains(&block(p, 8)) { a.at(p) } else { a.background }
            })
        }
        (a, _) => a,
    })
}

fn prune_columns<T: Copy + PartialEq>(
    grid: &mut FloatGrid, values: &mut [T], background: T, mode: i32,
    compare: impl Fn(&T, &T) -> std::cmp::Ordering, close: impl Fn(T, T) -> bool,
    inactive_value: impl Fn(T) -> T,
) {
    if grid.is_empty() { return; }
    let hi = end(grid);
    if mode != 1 {
        for origin in boxes(grid.origin_ijk, hi, 8) {
            let tile = VoxelTile { origin, extent: 8 };
            let indices = || tile.coords().filter_map(|p| voxel_index(grid, p));
            if indices().any(|i| grid.active[i]) { continue; }
            let replacement = if mode == 0 { background } else {
                indices().next().map_or(background, |i| inactive_value(values[i]))
            };
            for i in indices() { values[i] = replacement; }
        }
        return;
    }
    let mut tiles = HashSet::new();
    let mut samples = Vec::new();
    for (extent, child) in [(8, 1), (128, 8), (4096, 128)] {
        for origin in boxes(grid.origin_ijk, hi, extent) {
            let tile = VoxelTile { origin, extent };
            if voxel_index(grid, origin).is_none() || voxel_index(grid, tile.end()).is_none() { continue; }
            let children = || boxes(tile.origin, tile.end(), child);
            if child == 1 {
                if !active_tile(grid, tile) { continue; }
            } else if !children().all(|origin| tiles.contains(&VoxelTile { origin, extent: child })) {
                continue;
            }
            samples.clear();
            samples.extend(children().map(|p| values[voxel_index(grid, p).unwrap()]));
            let Some((&lo, &hi)) = samples.iter().min_by(|a,b| compare(a,b)).zip(samples.iter().max_by(|a,b| compare(a,b))) else { continue; };
            if !close(lo, hi) || !samples.iter().all(|&v| close(lo, v) && close(v, hi)) { continue; }
            let median = (samples.len() - 1) / 2;
            let value = *samples.select_nth_unstable_by(median, &compare).1;
            if lo != hi {
                for p in tile.coords() { values[voxel_index(grid, p).unwrap()] = value; }
            }
            if child != 1 {
                for origin in children() { tiles.remove(&VoxelTile { origin, extent: child }); }
            }
            tiles.insert(tile);
        }
    }
    grid.tiles = tiles.into_iter().collect();
    grid.tiles.sort_unstable_by_key(|t| (std::cmp::Reverse(t.extent), openvdb_key(t.origin)));
}

pub(super) fn prune(source: Value, mode: i32, threshold: Scalar, budget: &mut usize) -> Result<Value> {
    match source {
        Value::Grid(Some(mut g)) => {
            charge(budget, g.len())?;
            let g_mut = Rc::make_mut(&mut g);
            let mut values = std::mem::take(&mut g_mut.values);
            let t = match threshold { Scalar::Float(t) => t.max(0.0), _ => 0.0 };
            let b = g_mut.background;
            prune_columns(g_mut, &mut values, b, mode, f32::total_cmp, |a,b| (a-b).abs() <= t,
                |v| if v < 0.0 { -b } else { b });
            g_mut.values = values;
            Ok(Value::Grid(Some(g)))
        }
        Value::TypedGrid(mut g) => {
            charge(budget, g.topology.active.len())?;
            let g_mut = Rc::make_mut(&mut g);
            match (&mut g_mut.values, g_mut.background, threshold) {
                (Data::Bool(v), Scalar::Bool(b), _) =>
                    prune_columns(&mut g_mut.topology, v, b, mode, bool::cmp, |a,b| a == b, |_| b),
                (Data::Int(v), Scalar::Int(b), Scalar::Int(t)) =>
                    prune_columns(&mut g_mut.topology, v, b, mode, i32::cmp, |a,b| i64::from(a.abs_diff(b)) <= i64::from(t), |_| b),
                (Data::Vector(v), Scalar::Vector(b), Scalar::Vector(t)) => {
                    let cmp = |a: &[f32;3], b: &[f32;3]| (0..3).map(|i| a[i].total_cmp(&b[i]))
                        .find(|x| !x.is_eq()).unwrap_or(std::cmp::Ordering::Equal);
                    prune_columns(&mut g_mut.topology, v, b, mode, cmp,
                        |a,b| (0..3).all(|i| (a[i]-b[i]).abs() <= t[i]), |_| b);
                }
                _ => {},
            }
            Ok(Value::TypedGrid(g))
        }
        value => Ok(value),
    }
}

pub(super) fn filter_value(source: Value, width: i32, iterations: i32, median: bool, budget: &mut usize) -> Result<Value> {
    match source {
        Value::Grid(Some(g)) => Ok(Value::Grid(Some(Rc::new(filter(&g, width, iterations, median, budget)?)))),
        Value::TypedGrid(g) => {
            let (kind, components) = match g.background {
                Scalar::Vector(_) => (Kind::Vector, 3),
                Scalar::Int(_) => (Kind::Int, 1),
                _ => return Ok(Value::TypedGrid(g)),
            };
            let mut results = Vec::with_capacity(components);
            for axis in 0..components {
                let (values, background) = match (&g.values, g.background) {
                    (Data::Vector(v), Scalar::Vector(b)) => (v.iter().map(|v| v[axis]).collect(), b[axis]),
                    (Data::Int(v), Scalar::Int(b)) => (v.iter().map(|&v| v as f32).collect(), b as f32),
                    _ => unreachable!(),
                };
                let source = FloatGrid { values, background, ..g.topology.clone() };
                results.push(filter(&source, width, iterations, median, budget)?.values);
            }
            let values = if kind == Kind::Int { Data::Int(results.pop().unwrap().into_iter().map(|v| v as i32).collect()) }
                else { Data::Vector((0..g.topology.active.len()).map(|i| std::array::from_fn(|axis| results[axis][i])).collect()) };
            Ok(Value::TypedGrid(Rc::new(TypedGrid { topology: g.topology.clone(), values, background: g.background })))
        }
        _ => Ok(Value::Grid(None)),
    }
}

fn at_offset(p: [i32; 3], d: [i32; 3]) -> [i32; 3] {
    std::array::from_fn(|a| p[a].saturating_add(d[a]))
}

pub(super) fn clip(source: &FloatGrid, min: [i32; 3], max: [i32; 3], budget: &mut usize) -> Result<FloatGrid> {
    let lo = std::array::from_fn(|i| min[i].max(source.origin_ijk[i]));
    let hi = std::array::from_fn(|i| max[i].min(source.origin_ijk[i].saturating_add(source.dims[i] as i32 - 1)));
    let mut out = allocate(source.transform, source.background, lo, hi, budget)?;
    out.is_sdf = source.is_sdf;
    for i in 0..out.len() {
        let p = row_coord(&out, i);
        let input = voxel_index(source, p).unwrap();
        out.active[i] = source.active[input];
        out.values[i] = source.values[input];
    }
    preserve_tiles(&mut out, &source.tiles);
    Ok(out)
}

pub(super) fn morphology(source: &FloatGrid, steps: i32, connectivity: i32, tile_policy: i32, budget: &mut usize) -> Result<FloatGrid> {
    let dilate = steps > 0;
    let mut neighbors = Vec::new();
    for x in -1i32..=1 { for y in -1i32..=1 { for z in -1i32..=1 {
        if (1..=1+connectivity).contains(&(x.abs() + y.abs() + z.abs())) { neighbors.push([x, y, z]); }
    } } }
    let (lo, hi) = if dilate {
        (source.origin_ijk.map(|x| x.saturating_sub(steps)), std::array::from_fn(|i| {
            source.origin_ijk[i].saturating_add(source.dims[i] as i32 - 1).saturating_add(steps)
        }))
    } else { (source.origin_ijk, std::array::from_fn(|i| source.origin_ijk[i] + source.dims[i] as i32 - 1)) };
    let mut out = allocate(source.transform, source.background, lo, hi, budget)?;
    out.is_sdf = source.is_sdf;
    for i in 0..out.len() {
        let p = row_coord(&out, i);
        if let Some(k) = voxel_index(source, p) {
            out.active[i] = source.active[k];
            out.values[i] = source.values[k];
        }
    }
    let ignore = if tile_policy == 0 && !source.tiles.is_empty() {
        let mut skip = vec![false; out.len()];
        for &tile in &source.tiles {
            for p in tile.coords() { if let Some(i) = voxel_index(&out, p) { skip[i] = true; } }
        }
        skip
    } else { Vec::new() };
    let mut next = out.active.clone();
    for _ in 0..steps.unsigned_abs() {
        charge(budget, out.len())?;
        for (i, next) in next.iter_mut().enumerate() {
            if ignore.get(i) == Some(&true) { *next = out.active[i]; continue; }
            if out.active[i] == dilate { *next = dilate; continue; }
            let p = row_coord(&out, i);
            *next = neighbors.iter().any(|&d| {
                let active = voxel_index(&out, at_offset(p, d)).is_some_and(|k|
                    if ignore.get(k) == Some(&true) { !dilate } else { out.active[k] });
                active == dilate
            }) == dilate;
        }
        std::mem::swap(&mut out.active, &mut next);
    }
    if tile_policy != 1 { preserve_tiles(&mut out, &source.tiles); }
    Ok(out)
}

pub(super) fn filter(source: &FloatGrid, width: i32, iterations: i32, median: bool, budget: &mut usize) -> Result<FloatGrid> {
    let side = (width as usize).saturating_mul(2).saturating_add(1);
    let work = if median { side.saturating_pow(3) } else { side.saturating_mul(3) };
    charge(budget, source.active.iter().filter(|&&on| on).count()
        .saturating_mul(iterations as usize).saturating_mul(work))?;
    charge(budget, source.len())?;
    let mut grid = source.clone();
    let mut next = grid.values.clone();
    let mut filter_median = Vec::new();
    for _ in 0..iterations {
        for axis in 0..if median { 1 } else { 3 } {
            charge(budget, grid.len())?;
            for (i, value) in next.iter_mut().enumerate() {
                if !grid.active[i] { continue; }
                let xyz = row_coord(&grid, i);
                if median {
                    filter_median.clear();
                    for x in -width..=width { for y in -width..=width { for z in -width..=width {
                        let [x,y,z] = at_offset(xyz, [x,y,z]);
                        filter_median.push(grid.get_ijk(x,y,z));
                    } } }
                    let mid = filter_median.len() / 2;
                    *value = *filter_median.select_nth_unstable_by(mid, f32::total_cmp).1;
                } else {
                    *value = (-width..=width).map(|d| {
                        let mut p = xyz;
                        p[axis] = p[axis].saturating_add(d);
                        grid.get_ijk(p[0],p[1],p[2])
                    }).sum::<f32>() / (2.0 * width as f32 + 1.0);
                }
            }
            std::mem::swap(&mut grid.values, &mut next);
        }
    }
    Ok(grid)
}

pub(super) fn advect(input: Value, velocity: &TypedGrid, dt: f32, scheme: i32, limiter: i32, budget: &mut usize) -> Result<Value> {
    let (source, typed) = match &input {
        Value::Grid(Some(g)) => (&**g, None),
        Value::TypedGrid(g) if g.values.kind() != Kind::Bool => (&g.topology, Some(&**g)),
        _ => return Ok(Value::Grid(None)),
    };
    let [sx, sy, sz] = [source.transform.x_axis, source.transform.y_axis, source.transform.z_axis].map(|v| v.truncate().length());
    if source.is_empty() || (sx - sy).abs() > sx * 1e-6 || (sx - sz).abs() > sx * 1e-6 {
        return Ok(input);
    }
    let (Data::Vector(velocities), Scalar::Vector(background)) = (&velocity.values, velocity.background) else { return Ok(input); };
    let speed = velocities.iter().fold(Vec3::from_array(background).length(), |s, &v| s.max(Vec3::from_array(v).length()));
    let radius = (speed * dt.abs() / sx).ceil() as i32;
    let inverse_velocity = velocity.topology.transform.inverse();
    let inverse_source = source.transform.inverse();
    let v = |p: Vec3| match velocity.world(inverse_velocity, p.to_array(), 1) {
        Scalar::Vector(v) => Vec3::from_array(v),
        _ => Vec3::ZERO,
    };
    let trace = |p: Vec3, dt: f32| {
        let a = v(p) * dt;
        match scheme {
            1 => p + v(p + a * 0.5) * dt,
            2 => {
                let b = v(p + a * 0.5) * dt;
                let c = v(p - a + 2.0 * b) * dt;
                p + (a + 4.0*b + c) / 6.0
            }
            3 => {
                let b = v(p + a * 0.5) * dt;
                let c = v(p + b * 0.5) * dt;
                let d = v(p + c) * dt;
                p + (a + 2.0*(b+c) + d) / 6.0
            }
            _ => p + a,
        }
    };
    let mut mask = source.clone();
    if typed.is_some() { mask.values.resize(mask.active.len(), 0.0); }
    let mut mask = if radius == 0 { mask } else { morphology(&mask, radius, 0, 1, budget)? };
    mask.tiles.clear();
    charge(budget, mask.len())?;
    let positions: Vec<_> = (0..mask.len()).map(|i| {
        if !mask.active[i] { return Vec3::ZERO; }
        source.transform.transform_point3(Vec3::from_array(row_coord(&mask, i).map(|x| x as f32)))
    }).collect();
    let integrate = |grid: &FloatGrid, dt, budget: &mut usize| -> Result<FloatGrid> {
        charge(budget, mask.len())?;
        let values = positions.iter().zip(&mask.active).map(|(&p, &on)| {
            if on { grid.sample_index_space(inverse_source.transform_point3(trace(p, dt)), 1) }
            else { grid.background }
        }).collect();
        Ok(FloatGrid { values, background: grid.background, ..mask.clone() })
    };
    let run = |source: &FloatGrid, budget: &mut usize| -> Result<FloatGrid> {
        let mut out = integrate(source, -dt, budget)?;
        if scheme >= 4 {
            let back = integrate(&out, dt, budget)?;
            for (i, &active) in mask.active.iter().enumerate() {
                if !active { continue; }
                let [x, y, z] = row_coord(&mask, i);
                let original = source.get_ijk(x, y, z);
                let correction = 0.5 * (original - back.values[i]);
                out.values[i] = (if scheme == 4 { out.values[i] } else { original }) + correction;
            }
            if scheme == 5 { out = integrate(&out, -dt, budget)?; }
            if limiter != 0 {
                for (i, &active) in mask.active.iter().enumerate() {
                    if !active { continue; }
                    let p = inverse_source.transform_point3(trace(positions[i], -dt));
                    let [x, y, z] = p.floor().as_ivec3().to_array();
                    let mut lo = f32::INFINITY;
                    let mut hi = f32::NEG_INFINITY;
                    for dx in 0..2 { for dy in 0..2 { for dz in 0..2 {
                        let v = source.get_ijk(x+dx, y+dy, z+dz);
                        lo = lo.min(v);
                        hi = hi.max(v);
                    } } }
                    let v = out.values[i];
                    out.values[i] = if limiter == 1 { v.clamp(lo, hi) }
                        else if v < lo || v > hi { source.sample_index_space(p, 1) }
                        else { v };
                }
            }
        }
        Ok(out)
    };
    let Some(typed) = typed else {
        let mut out = run(source, budget)?;
        for (active, value) in out.active.iter_mut().zip(&mut out.values) {
            if (*value - source.background).abs() <= 1e-5 { *active = false; *value = source.background; }
        }
        return Ok(Value::Grid(Some(Rc::new(out))));
    };
    let mut columns = Vec::new();
    for axis in 0..if typed.values.kind() == Kind::Vector { 3 } else { 1 } {
        let (values, background) = match (&typed.values, typed.background) {
            (Data::Int(v), Scalar::Int(b)) => (v.iter().map(|&v| v as f32).collect(), b as f32),
            (Data::Vector(v), Scalar::Vector(b)) => (v.iter().map(|v| v[axis]).collect(), b[axis]),
            _ => unreachable!(),
        };
        columns.push(run(&FloatGrid { values, background, ..source.clone() }, budget)?.values);
    }
    let mut topology = mask;
    topology.values = Vec::new();
    let values = match typed.background {
        Scalar::Int(b) => Data::Int(columns.pop().unwrap().into_iter().zip(&mut topology.active).map(|(v, active)| {
            let v = v as i32;
            if v == b { *active = false; }
            v
        }).collect()),
        Scalar::Vector(b) => Data::Vector(topology.active.iter_mut().enumerate().map(|(i, active)| {
            let v = std::array::from_fn(|axis| columns[axis][i]);
            if v.iter().zip(b).all(|(&v, b)| (v-b).abs() <= 1e-5) { *active = false; b } else { v }
        }).collect()),
        _ => unreachable!(),
    };
    Ok(Value::TypedGrid(Rc::new(TypedGrid { topology, values, background: typed.background })))
}

pub(super) fn derivative(source: &FloatGrid, gradient: bool, budget: &mut usize) -> Result<Value> {
    let inverse = source.transform.inverse().transpose();
    let voxel = [source.transform.x_axis, source.transform.y_axis, source.transform.z_axis].map(|v| v.truncate().length());
    let sample = |p: [i32; 3]| source.get_ijk(p[0], p[1], p[2]);
    charge(budget, source.len())?;
    if gradient {
        let mut topology = source.clone();
        topology.values = Vec::new();
        topology.background = 0.0;
        topology.is_sdf = false;
        let values = source.active.iter().enumerate().map(|(i, &on)| {
            if !on { return [0.0; 3]; }
            let p = row_coord(source, i);
            let dx = std::array::from_fn(|axis| {
                let mut d = [0; 3];
                d[axis] = 1;
                0.5 * (sample(at_offset(p, d)) - sample(at_offset(p, d.map(|v| -v))))
            });
            inverse.transform_vector3(Vec3::from_array(dx)).to_array()
        }).collect();
        Ok(Value::TypedGrid(Rc::new(TypedGrid { topology, values: Data::Vector(values), background: Scalar::Vector([0.0; 3]) })))
    } else {
        let mut out = source.clone();
        out.background = 0.0;
        out.is_sdf = false;
        for (i, v) in out.values.iter_mut().enumerate() {
            *v = if source.active[i] {
                let p = row_coord(source, i);
                FACE_NEIGHBORS.into_iter().map(|delta| {
                    let axis = delta.iter().position(|&v| v != 0).unwrap();
                    (sample(at_offset(p, delta)) - source.values[i]) / (voxel[axis] * voxel[axis])
                }).sum()
            } else { 0.0 };
        }
        Ok(Value::Grid(Some(Rc::new(out))))
    }
}

pub(super) fn vector_derivative(source: &TypedGrid, curl: bool, budget: &mut usize) -> Result<Value> {
    let topology = &source.topology;
    let inverse_transpose = topology.transform.inverse().transpose();
    charge(budget, topology.active.len())?;
    let gradients = |i| {
        let p = row_coord(topology, i);
        let mut by_axis = [[0.0; 3]; 3];
        for (axis, rows) in by_axis.iter_mut().enumerate() {
            let mut d = [0; 3];
            d[axis] = 1;
            let (Scalar::Vector(a), Scalar::Vector(b)) = (source.at(at_offset(p, d)), source.at(at_offset(p, d.map(|v| -v)))) else {
                return [Vec3::ZERO; 3];
            };
            *rows = std::array::from_fn(|j| 0.5 * (a[j] - b[j]));
        }
        std::array::from_fn(|i| inverse_transpose.transform_vector3(Vec3::new(by_axis[0][i], by_axis[1][i], by_axis[2][i])))
    };
    let mut out = topology.clone();
    if curl {
        let values = topology.active.iter().enumerate().map(|(i, &on)| {
            if !on { return [0.0; 3]; }
            let [x, y, z] = gradients(i);
            [z.y - y.z, x.z - z.x, y.x - x.y]
        }).collect();
        Ok(Value::TypedGrid(Rc::new(TypedGrid { topology: out, values: Data::Vector(values), background: Scalar::Vector([0.0; 3]) })))
    } else {
        out.values = topology.active.iter().enumerate().map(|(i, &on)| {
            if !on { return 0.0; }
            let [x, y, z] = gradients(i);
            x.x + y.y + z.z
        }).collect();
        Ok(Value::Grid(Some(Rc::new(out))))
    }
}
