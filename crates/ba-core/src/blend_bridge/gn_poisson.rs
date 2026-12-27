use super::{gn_volume::FloatGrid, *};

pub(super) const FACE_NEIGHBORS: [[i32; 3]; 6] = [[-1, 0, 0], [0, -1, 0], [0, 0, -1], [0, 0, 1], [0, 1, 0], [1, 0, 0]];

fn offset(p: [i32; 3], d: [i32; 3]) -> [i32; 3] {
    std::array::from_fn(|axis| p[axis].saturating_add(d[axis]))
}

pub(super) fn row_coord(grid: &FloatGrid, row: usize) -> [i32; 3] {
    let [nx, ny, _] = grid.dims;
    let local = [row % nx, row / nx % ny, row / (nx * ny)];
    std::array::from_fn(|i| grid.origin_ijk[i] + local[i] as i32)
}

pub(super) fn voxel_index(grid: &FloatGrid, p: [i32; 3]) -> Option<usize> {
    let local = std::array::from_fn::<_, 3, _>(|i| i64::from(p[i]) - i64::from(grid.origin_ijk[i]));
    local.iter().zip(grid.dims).all(|(&i, len)| i >= 0 && (i as usize) < len)
        .then(|| grid.idx(local[0] as usize, local[1] as usize, local[2] as usize))
}

struct Boundary {
    rows: Vec<[i32; 3]>,
    indices: HashMap<[i32; 3], usize>,
}

impl Boundary {
    fn new(source: &FloatGrid) -> Self {
        let mut rows = Vec::new();
        let mut indices = HashMap::new();
        for (i, &active) in source.active.iter().enumerate() {
            if !active { continue; }
            let ijk = row_coord(source, i);
            for direction in FACE_NEIGHBORS {
                let p = offset(ijk, direction);
                if voxel_index(source, p).is_some_and(|v| source.active[v]) { continue; }
                indices.entry(p).or_insert_with(|| { let i = rows.len(); rows.push(p); i });
            }
        }
        Self { rows, indices }
    }

    fn field(&self, interp: &mut Interp<'_, '_>, transform: Mat4, field: &Rc<Field>) -> Result<Rc<Data>> {
        super::gn_volume_nodes::evaluate_voxels(interp, transform, &self.rows, field)
    }
}

#[derive(Default)]
pub(super) struct Poisson {
    pub iterations: i32,
    pub success: bool,
    pub absolute: f32,
    pub relative: f32,
    pub solution: Option<Rc<FloatGrid>>,
}

struct Row {
    neighbors: [usize; 6],
    diagonal: f64,
}

fn solve(x: &mut [f64], r: &mut [f64], rows: &[Row], max_iterations: i32,
    relative_threshold: f64, absolute_threshold: f64, remaining: &mut usize) -> Result<Poisson> {
    if rows.is_empty() { return Ok(Poisson::default()); }
    let infinity = |values: &[f64]| values.iter().map(|x| x.abs()).fold(0.0, f64::max);
    let dot = |a: &[f64], b: &[f64]| a.iter().zip(b).map(|(x, y)| x * y).sum::<f64>();
    let rhs_norm = infinity(r);
    let normalize = if rhs_norm == 0.0 { 1.0 } else { rhs_norm };
    let mut absolute = rhs_norm;
    let mut relative = absolute / normalize;
    let mut result = Poisson::default();
    if relative <= relative_threshold {
        result.success = true;
    } else {
        charge(remaining, rows.len().saturating_mul(2))?;
        let mut direction = vec![0.0; rows.len()];
        let mut applied = vec![0.0; rows.len()];
        let mut previous_dot = 1.0;
        let mut best_l2 = f64::MAX;
        for iteration in 0..max_iterations {
            charge(remaining, rows.len())?;
            result.iterations = iteration + 1;
            let r_dot_z = r.iter().zip(rows).map(|(&v, row)| v * (v / row.diagonal)).sum::<f64>();
            let beta = if iteration == 0 { 0.0 } else { r_dot_z / previous_dot };
            previous_dot = r_dot_z;
            for ((d, &v), row) in direction.iter_mut().zip(r.iter()).zip(rows) {
                *d = beta * *d + v / row.diagonal;
            }
            for (i, (output, row)) in applied.iter_mut().zip(rows).enumerate() {
                let mut v = row.diagonal * direction[i];
                for index in row.neighbors { if index != usize::MAX { v -= direction[index]; } }
                *output = v;
            }
            let alpha = r_dot_z / dot(&direction, &applied);
            for i in 0..rows.len() {
                x[i] += alpha * direction[i];
                r[i] -= alpha * applied[i];
            }
            absolute = infinity(r);
            relative = absolute / normalize;
            let l2 = dot(r, r).sqrt();
            best_l2 = best_l2.min(l2);
            if l2 > 2.0 * best_l2 || !absolute.is_finite() { break; }
            if absolute <= absolute_threshold || relative <= relative_threshold {
                result.success = true;
                break;
            }
        }
    }
    if absolute == 0.0 && x.iter().any(|v| !v.is_finite()) {
        result.success = false;
        absolute = f64::INFINITY;
        relative = f64::INFINITY;
    }
    result.absolute = absolute as f32;
    result.relative = relative as f32;
    Ok(result)
}

impl Interp<'_, '_> {
    pub(super) fn solve_poisson(&mut self, frame: &Rc<Frame>, index: usize,
        source: &FloatGrid, out: &Socket) -> Result<Value> {
        let mode = self.int_input(frame, index, "Boundary")?;
        let field = |this: &mut Self, required: bool, name: &str, fallback: Scalar| -> Result<Rc<Field>> {
            if required { this.field(frame, index, &[name]) }
            else { Ok(Rc::new(Field::Const(fallback))) }
        };
        let input = field(self, mode != 1, "Boundary Value", Scalar::Float(0.0))?;
        let gradient = field(self, mode != 0, "Boundary Gradient", Scalar::Vector([0.0; 3]))?;
        let factor = field(self, mode == 2, "Boundary Factor", Scalar::Float(if mode == 1 { 1.0 } else { 0.0 }))?;
        if matches!(out.name.as_str(), "Debug Boundary Value" | "Debug Boundary Gradient" | "Debug Boundary Factor") {
            let f = match out.name.as_str() {
                "Debug Boundary Value" if mode != 1 => input,
                "Debug Boundary Gradient" if mode != 0 => gradient,
                "Debug Boundary Factor" if mode == 2 => factor,
                _ => return Ok(Value::Grid(None)),
            };
            let constant = self.is_const(&f);
            let background = if constant { self.constant(&f)? } else { match f.kind() {
                Kind::Vector => Scalar::Vector([0.0; 3]),
                _ => Scalar::Float(0.0),
            }};
            let boundary = if constant { None } else { Some(Boundary::new(source)) };
            let coords = boundary.as_ref().map_or(&[][..], |b| b.rows.as_slice());
            let (lo, hi) = coords.iter().fold(([i32::MAX;3], [i32::MIN;3]), |(lo,hi), p| (
                std::array::from_fn(|i| lo[i].min(p[i])), std::array::from_fn(|i| hi[i].max(p[i])),
            ));
            let mut topology = super::gn_grid_ops::allocate(source.transform, 0.0, lo, hi, self.remaining)?;
            let rows: Vec<_> = coords.iter().map(|&origin| {
                let i = voxel_index(&topology, origin).unwrap();
                topology.active[i] = true;
                gn_volume::VoxelTile { origin, extent: 1 }
            }).collect();
            let values = if let Some(boundary) = boundary { boundary.field(self, source.transform, &f)? }
                else { Rc::new(Data::zeros(f.kind(),0)) };
            return super::gn_grid_ops::grid_from_rows(&topology, background, &rows, &values, self.remaining);
        }
        let key = (frame.id, index);
        if !self.poisson.contains_key(&key) {
            let max_iterations = self.int_input(frame, index, "Max Iterations")?;
            let threshold_mode = self.int_input(frame, index, "Threshold Mode")?;
            let threshold = f64::from(self.float_input(frame, index, "Error Threshold")?);
            let scale = source.transform.x_axis.truncate().length().powi(2);
            let inverse = source.transform.inverse();
            charge(self.remaining, source.len())?;
            let boundary = Boundary::new(source);
            let values = boundary.field(self, source.transform, &input)?;
            let gradients = boundary.field(self, source.transform, &gradient)?;
            let factors = boundary.field(self, source.transform, &factor)?;
            let values = floats(&values)?;
            let gradients = vectors(&gradients)?;
            let factors = floats(&factors)?;
            let mut row_by_voxel = vec![usize::MAX; source.len()];
            let mut count = 0;
            for (row, &active) in row_by_voxel.iter_mut().zip(&source.active) {
                if active { *row = count; count += 1; }
            }
            charge(self.remaining, count.saturating_mul(3))?;
            let mut rows = Vec::with_capacity(count);
            let mut rhs = Vec::with_capacity(count);
            for (i, &active) in source.active.iter().enumerate() {
                if !active { continue; }
                let ijk = row_coord(source, i);
                let mut row = Row { neighbors: [usize::MAX; 6], diagonal: 0.0 };
                let mut b = -f64::from(source.values[i]);
                for (j, delta) in FACE_NEIGHBORS.into_iter().enumerate() {
                    let p = offset(ijk, delta);
                    if let Some(k) = voxel_index(source, p) && source.active[k] {
                        row.neighbors[j] = row_by_voxel[k];
                        row.diagonal += 1.0;
                    } else {
                        let k = boundary.indices[&p];
                        let factor = factors[k];
                        row.diagonal += f64::from(1.0 - factor);
                        let boundary_value = values[k] / scale;
                        let boundary_gradient = inverse.transform_vector3(Vec3::from_array(gradients[k]));
                        let boundary_gradient = boundary_gradient.dot(Vec3::from_array(delta.map(|d| d as f32)));
                        b += f64::from(boundary_value * (1.0 - factor) + boundary_gradient * factor);
                    }
                }
                rows.push(row);
                rhs.push(b);
            }
            let mut x = vec![0.0; count];
            let (relative, absolute) = if threshold_mode == 0 { (threshold, 0.0) }
                else { (0.0, threshold / f64::from(scale)) };
            let mut result = solve(&mut x, &mut rhs, &rows, max_iterations, relative, absolute, self.remaining)?;
            result.absolute *= scale;
            let mut grid = source.clone();
            grid.background = 0.0;
            grid.is_sdf = false;
            for (value, i) in grid.values.iter_mut().zip(row_by_voxel) {
                *value = if i == usize::MAX { 0.0 } else { x[i] as f32 * scale };
            }
            result.solution = Some(Rc::new(grid));
            self.poisson.insert(key, result);
        }
        let result = &self.poisson[&key];
        Ok(match out.name.as_str() {
            "Solution" => Value::Grid(result.solution.clone()),
            "Iterations" => literal(Scalar::Int(result.iterations)),
            "Success" => literal(Scalar::Bool(result.success)),
            "Absolute Error" => literal(Scalar::Float(result.absolute)),
            "Relative Error" => literal(Scalar::Float(result.relative)),
            _ => return default_value(out),
        })
    }
}
