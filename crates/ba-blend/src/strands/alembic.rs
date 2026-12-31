use super::{
    DEFAULT_RADIUS, DOMAIN_CURVE, DOMAIN_POINT, Mesh, NamedAttr, TUBE_SIDES, decode_bool,
    decode_f32, decode_f32x3, decode_i8, decode_i32, evaluate_curve, find_attr, int_field,
    position_and_radius, read_storage_attrs, tessellate_points, tessellate_ribbon,
    tessellate_strands,
};
use crate::{Blend, Value};

mod splines;
use splines::Point;

pub struct CurveControls {
    pub positions: Vec<Point>,
    pub radii: Vec<f32>,
    pub counts: Vec<u32>,
    pub kinds: Vec<i8>,
    pub cyclic: Vec<bool>,
    pub resolution: Vec<i32>,
    pub left: Vec<Point>,
    pub right: Vec<Point>,
    pub weights: Vec<f32>,
    pub orders: Vec<i8>,
    pub knot_modes: Vec<i8>,
    pub custom_knots: Vec<f32>,
}

fn spline_data(
    id: Value<'_>,
    positions: Vec<Point>,
    radii: Vec<f32>,
    counts: Vec<u32>,
    storage: &[NamedAttr<'_>],
) -> Option<CurveControls> {
    let endian = id.header().endian;
    let curve_count = counts.len();
    let point_count = positions.len();
    let curve_attr = |name| find_attr(storage, name, DOMAIN_CURVE);
    let point_attr = |name| find_attr(storage, name, DOMAIN_POINT);
    let read_i8 = |name, count, default| match curve_attr(name) {
        Some(attr) => decode_i8(attr, count),
        None => Some(vec![default; count]),
    };
    let kinds = read_i8("curve_type", curve_count, 0)?;
    let knot_modes = read_i8("knots_mode", curve_count, 0)?;
    let orders = read_i8("nurbs_order", curve_count, 4)?;
    let custom_knots = if knot_modes.contains(&4) {
        let n = usize::try_from(id.int("geometry.custom_knot_num")).ok()?;
        let bytes = id.data("geometry.custom_knots")?.get(..n.checked_mul(4)?)?;
        let values: Vec<_> = bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&b| endian.f32(b))
            .collect();
        let mut start = 0usize;
        for i in 0..curve_count {
            if kinds[i] == 3 && knot_modes[i] == 4 {
                let end =
                    start.checked_add(counts[i] as usize + usize::try_from(orders[i]).ok()?)?;
                if !valid_knots(values.get(start..end)?) {
                    return None;
                }
                start = end;
            }
        }
        if start != n {
            return None;
        }
        values
    } else {
        Vec::new()
    };
    let mut left = Vec::new();
    let mut right = Vec::new();
    if kinds.contains(&2) {
        left = decode_f32x3(point_attr("handle_left")?, point_count, endian)?;
        right = decode_f32x3(point_attr("handle_right")?, point_count, endian)?;
    }
    Some(CurveControls {
        positions,
        radii,
        counts,
        kinds,
        left,
        right,
        cyclic: match curve_attr("cyclic") {
            Some(attr) => decode_bool(attr, curve_count)?,
            None => vec![false; curve_count],
        },
        resolution: match curve_attr("resolution") {
            Some(attr) => decode_i32(attr, curve_count, endian)?,
            None => vec![12; curve_count],
        },
        weights: match point_attr("nurbs_weight") {
            Some(attr) => decode_f32(attr, point_count, endian)?,
            None => Vec::new(),
        },
        orders,
        knot_modes,
        custom_knots,
    })
}

pub fn authored(file: &Blend<'_>, old: u64) -> Option<CurveControls> {
    let id = file.get(old)?;
    if id.ty() != "Curves" {
        return None;
    }
    let point_count = usize::try_from(int_field(
        &id,
        &["geometry.point_num", "geometry.point_size"],
    )?)
    .ok()?;
    let curve_count = usize::try_from(int_field(
        &id,
        &["geometry.curve_num", "geometry.curve_size"],
    )?)
    .ok()?;
    if curve_count == 0 || curve_count > point_count {
        return None;
    }
    let endian = file.header().endian;
    let bytes = id
        .data("geometry.curve_offsets")?
        .get(..curve_count.checked_add(1)?.checked_mul(4)?)?;
    let mut offsets = bytes.as_chunks::<4>().0.iter().map(|&b| endian.u32(b));
    let mut prev = offsets.next()?;
    if prev != 0 {
        return None;
    }
    let counts = offsets
        .map(|next| {
            let n = next.checked_sub(prev).filter(|&n| n != 0)?;
            prev = next;
            Some(n)
        })
        .collect::<Option<Vec<_>>>()?;
    if prev as usize != point_count {
        return None;
    }
    let storage = read_storage_attrs(file, id.field("geometry.attribute_storage")?)?;
    let (positions, radii) = position_and_radius(file, &storage, point_count)?;
    spline_data(id, positions, radii, counts, &storage)
}

pub(super) fn advanced(
    id: Value<'_>,
    positions: Vec<Point>,
    radii: Vec<f32>,
    offsets: &[i32],
    storage: &[NamedAttr<'_>],
    proxy: bool,
    max_work: usize,
) -> crate::Result<Option<Mesh>> {
    let counts = offsets.windows(2).map(|w| (w[1] - w[0]) as u32).collect();
    let curves = spline_data(id, positions, radii, counts, storage)
        .ok_or(crate::Error::Invalid("invalid curves spline data"))?;
    Ok(sampled_mesh(&curves, proxy, max_work))
}

pub(crate) fn sampled_mesh(curves: &CurveControls, proxy: bool, limit: usize) -> Option<Mesh> {
    let spans = curves
        .counts
        .iter()
        .enumerate()
        .try_fold(0usize, |sum, (i, &count)| {
            let steps = if curves.kinds[i] == 1 {
                1
            } else {
                curves.resolution[i].max(1) as usize
            };
            sum.checked_add((count as usize).checked_mul(steps)?.checked_add(1)?)
        })?;
    if spans.checked_mul(6 * TUBE_SIDES)? > limit.min(i32::MAX as usize) {
        return None;
    }
    let mut points = Vec::new();
    let mut radii = Vec::new();
    let mut offsets = vec![0];
    let mut cyclic = Vec::new();
    let mut start = 0;
    let mut knot_start = 0;
    for (i, &count) in curves.counts.iter().enumerate() {
        let end = start + count as usize;
        let ps = curves.positions.get(start..end)?;
        let rs = curves.radii.get(start..end)?;
        let closed = curves.cyclic[i];
        let steps = curves.resolution[i].max(1) as usize;
        let order = curves.orders[i].max(0) as usize;
        let custom = if curves.kinds[i] == 3 && curves.knot_modes[i] == 4 {
            let stop = knot_start + ps.len() + order;
            let values = curves.custom_knots.get(knot_start..stop)?;
            knot_start = stop;
            values
        } else {
            &[]
        };
        match curves.kinds[i] {
            0 => {
                let (p, r) = evaluate_curve(ps, rs, 0, steps as i32, closed)?;
                points.extend_from_slice(&p);
                radii.extend_from_slice(&r);
            }
            2 => splines::bezier(
                ps,
                rs,
                &curves.left[start..end],
                &curves.right[start..end],
                closed,
                steps,
                &mut points,
                &mut radii,
            ),
            3 => splines::nurbs(
                ps,
                rs,
                curves.weights.get(start..end).unwrap_or_default(),
                order,
                curves.knot_modes[i] as u8,
                custom,
                closed,
                steps,
                &mut points,
                &mut radii,
            ),
            _ => {
                points.extend_from_slice(ps);
                radii.extend_from_slice(rs);
            }
        }
        if points.len() as i32 > *offsets.last()? {
            offsets.push(points.len() as i32);
            cyclic.push(closed);
        }
        start = end;
    }
    if proxy {
        let counts = super::sampled_ribbon_counts(&radii, &offsets, &cyclic, limit).ok()?;
        tessellate_ribbon(&points, &radii, &offsets, &cyclic, counts).ok().flatten()
    } else {
        tessellate_strands(
            &points,
            &radii,
            &offsets,
            &vec![1; cyclic.len()],
            &vec![1; cyclic.len()],
            &cyclic,
        )
    }
}

pub struct ArchiveControls {
    pub indices: Vec<usize>,
    pub counts: Vec<u32>,
    pub left: Vec<Point>,
    pub right: Vec<Point>,
    pub orders: Vec<i8>,
}

/// Map Alembic's implicit handle and periodic-overlap layout to Blender controls.
pub fn archive_controls(
    positions: &[Point],
    counts: &[u32],
    kind: i8,
    orders: &[u8],
    cyclic: bool,
) -> Option<ArchiveControls> {
    let mut out = ArchiveControls {
        indices: Vec::new(),
        counts: Vec::new(),
        left: Vec::new(),
        right: Vec::new(),
        orders: Vec::new(),
    };
    let mut start = 0usize;
    for (i, &n) in counts.iter().enumerate() {
        let end = start.checked_add(n as usize)?;
        let points = positions.get(start..end)?;
        let order = orders.get(i).copied().unwrap_or(2);
        let mut keep = points.len();
        if cyclic && kind != 2 {
            let look = keep.min(order as usize);
            let overlap = points
                .iter()
                .zip(&points[keep - look..])
                .take_while(|(a, b)| a == b)
                .count();
            if overlap != 0 && overlap < keep {
                keep -= overlap;
            } else if keep > 2 && overlap == 0 && points.first() == points.last() {
                keep -= 1;
            }
        }
        if kind == 2 && keep % 3 != usize::from(!cyclic) {
            return None;
        }
        let step = if kind == 2 { 3 } else { 1 };
        out.counts.push(keep.div_ceil(step) as u32);
        out.orders.push(order as i8);
        for j in (0..keep).step_by(step) {
            out.indices.push(start + j);
            if kind == 2 {
                let p = points[j];
                let a = j.checked_sub(1).map(|k| points[k]);
                let b = points.get(j + 1).copied();
                let reflect = |v: Point| std::array::from_fn(|k| 2. * p[k] - v[k]);
                out.left.push(a.unwrap_or_else(|| b.map_or(p, reflect)));
                out.right.push(b.unwrap_or_else(|| a.map_or(p, reflect)));
            }
        }
        start = end;
    }
    (start == positions.len()).then_some(out)
}

fn valid_knots(knots: &[f32]) -> bool {
    knots.iter().all(|v| v.is_finite()) && knots.windows(2).all(|w| w[0] <= w[1])
}

/// Alembic custom knots are flattened per spline. For padded periodic
/// splines, Blender's storage omits the repeated control points and knot tail.
pub fn import_knots(
    knots: &[f32],
    archive_counts: &[u32],
    counts: &[u32],
    orders: &[i8],
) -> Option<Vec<f32>> {
    if knots.is_empty() {
        return Some(Vec::new());
    }
    let mut out = Vec::new();
    let mut start = 0usize;
    for ((&archive, &count), &order) in archive_counts.iter().zip(counts).zip(orders) {
        let k = usize::try_from(order).ok()?;
        if k < 2 || k > count as usize {
            return None;
        }
        let end = start.checked_add(archive as usize + k)?;
        let values = knots.get(start..end)?;
        let trimmed = &values[..(count as usize + k)];
        if !valid_knots(values) || trimmed[k - 1] >= trimmed[count as usize] {
            return None;
        }
        out.extend_from_slice(trimmed);
        start = end;
    }
    (start == knots.len()).then_some(out)
}

pub fn export_knots(src: &CurveControls) -> Option<Vec<f32>> {
    if !src.knot_modes.iter().any(|&mode| mode != 0) {
        return Some(Vec::new());
    }
    let mut out = Vec::new();
    let mut start = 0usize;
    for (i, &n) in src.counts.iter().enumerate() {
        let n = n as usize;
        let k = usize::try_from(src.orders[i]).ok()?;
        if k < 2 || n < k {
            return None;
        }
        let cyclic = src.cyclic[i];
        let mode = src.knot_modes[i] as u8;
        if mode == 4 {
            let end = start.checked_add(n + k)?;
            out.extend_from_slice(src.custom_knots.get(start..end)?);
            start = end;
        } else {
            let knots = splines::knots(n, k, cyclic, mode);
            out.extend_from_slice(&knots[..n + k]);
        }
    }
    Some(out)
}

pub fn archive_splines(
    positions: &[Point],
    counts: &[u32],
    radii: &[f32],
    weights: &[f32],
    orders: &[u8],
    knots: &[f32],
    basis: [u8; 4],
    proxy: bool,
) -> Option<(Mesh, bool)> {
    if positions.is_empty() {
        return Some((
            Mesh {
                face_offsets: vec![0].into(),
                ..Default::default()
            },
            knots.is_empty(),
        ));
    }
    let [ty, wrap, basis, _] = basis;
    let cyclic = wrap == 1;
    let kind = match basis {
        1 => 2,
        2 => 3,
        3 => 0,
        _ => 1,
    };
    let default_order;
    let orders = if ty == 2 {
        orders
    } else {
        default_order = vec![if ty == 0 { 4 } else { 2 }; counts.len()];
        &default_order
    };
    let controls = archive_controls(positions, counts, kind, orders, cyclic)?;
    let radii = if radii.len() == positions.len() {
        controls.indices.iter().map(|&i| radii[i]).collect()
    } else if radii.len() == controls.indices.len() {
        radii.to_vec()
    } else {
        vec![DEFAULT_RADIUS; controls.indices.len()]
    };
    let custom_knots = if kind == 3 {
        import_knots(knots, counts, &controls.counts, &controls.orders)
    } else {
        knots.is_empty().then(Vec::new)
    };
    let knots_valid = custom_knots.is_some();
    let custom_knots = custom_knots.unwrap_or_default();
    let knot_mode = if custom_knots.is_empty() {
        i8::from(ty == 0)
    } else {
        4
    };
    let curves = CurveControls {
        positions: controls.indices.iter().map(|&i| positions[i]).collect(),
        radii,
        counts: controls.counts,
        kinds: vec![kind; counts.len()],
        cyclic: vec![cyclic; counts.len()],
        resolution: vec![12; counts.len()],
        left: controls.left,
        right: controls.right,
        weights: if weights.len() == positions.len() {
            controls.indices.iter().map(|&i| weights[i]).collect()
        } else {
            Vec::new()
        },
        orders: controls.orders,
        knot_modes: vec![knot_mode; counts.len()],
        custom_knots,
    };
    Some((sampled_mesh(&curves, proxy, 64_000_000)?, knots_valid))
}

pub fn points(positions: &[[f32; 3]], radii: &[f32]) -> Option<Mesh> {
    if positions.is_empty() {
        return Some(Mesh {
            face_offsets: vec![0].into(),
            ..Default::default()
        });
    }
    if positions.len() > 64_000_000 / 24 {
        return None;
    }
    let defaults;
    let radii = if radii.is_empty() {
        defaults = vec![DEFAULT_RADIUS; positions.len()];
        &defaults
    } else {
        radii
    };
    tessellate_points(positions, radii)
}
