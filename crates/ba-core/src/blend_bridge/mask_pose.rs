use super::motion_tracking::{mask_parent_transform, mask_point_handles};
use ba_blend::Value;
use glam::DVec2;

pub struct MaskShape<'a> {
    before: &'a [u8],
    after: &'a [u8],
    fraction: f32,
}

#[derive(Clone, Copy)]
pub struct MaskVertex {
    pub handles: [[f32; 2]; 3],
    pub weight: f32,
}

impl<'a> MaskShape<'a> {
    pub fn evaluate(layer: Value<'a>, frame: f32, count: usize) -> Option<Self> {
        let bytes = count.checked_mul(32)?;
        let (mut before, mut after) = (None, None);
        for shape in layer.list("splines_shapes") {
            if shape.int("tot_vert") as usize != count { continue; }
            let Some(data) = shape.data("data").and_then(|data| data.get(..bytes)) else { continue; };
            let time = shape.int("frame") as f32;
            if time <= frame && before.is_none_or(|(old, _)| old < time) { before = Some((time, data)); }
            if time >= frame && after.is_none_or(|(old, _)| old > time) { after = Some((time, data)); }
        }
        let (lo, before) = before.or(after)?;
        let (hi, after) = after.or(Some((lo, before)))?;
        let fraction = if hi == lo { 0. } else { (frame-lo)/(hi-lo) };
        Some(Self {before, after, fraction})
    }

    pub fn row(shape: Option<&Self>, index: usize, point: Value<'_>) -> [f32; 8] {
        if let Some(shape) = shape.filter(|shape|index<shape.before.len()/32) {
            let offset = index * 32;
            let word = |data: &[u8], j: usize| f32::from_le_bytes(data[j..j+4].try_into().unwrap());
            return std::array::from_fn(|j| {
                let low = word(shape.before, offset+4*j);
                low + (word(shape.after, offset+4*j)-low)*shape.fraction
            });
        }
        let [ax,ay,_,bx,by,_,cx,cy,_] = point.floats::<9>("bezt.vec");
        [ax,ay,bx,by,cx,cy,point.float("bezt.weight"),point.float("bezt.radius")]
    }

    pub fn spline<'p>(shape: Option<&Self>, base: usize, spline: Value<'p>, frame: f32)
        -> Vec<(MaskVertex, Value<'p>)>
    {
        let count = spline.int("tot_point").max(0) as usize;
        let cyclic = spline.int("flag") & 2 != 0;
        let mut points: Vec<_> = spline.array("points").take(count).enumerate().map(|(i, point)| {
            let [ax,ay,bx,by,cx,cy,weight,_] = Self::row(shape,base+i,point);
            (MaskVertex {handles: [[ax,ay],[bx,by],[cx,cy]],weight},point)
        }).collect();
        recalculate(&mut points,cyclic,false);
        let mut parented = false;
        for (vertex, point) in &mut points {
            if point.ptr("parent.id") != 0 && let Some(matrix) = mask_parent_transform(*point,frame) {
                parented = true;
                for handle in &mut vertex.handles {
                    let q = matrix * DVec2::from_array(handle.map(f64::from)).extend(1.);
                    if q.z.abs() > f64::EPSILON { *handle = (q.truncate()/q.z).as_vec2().to_array(); }
                }
            }
        }
        if parented { recalculate(&mut points,cyclic,true); }
        points
    }
}

fn recalculate(points: &mut [(MaskVertex, Value<'_>)], cyclic: bool, deformed: bool) {
    let count = points.len();
    if count == 0 || count == 1 && !cyclic { return; }
    for i in 0..count {
        let (vertex, point) = points[i];
        let types = [point.int("bezt.h1"),point.int("bezt.h2")];
        if deformed && !matches!(types[0],1|2) { continue; }
        let prev = i.checked_sub(1).or_else(||cyclic.then_some(count-1));
        let next = if i+1 < count { Some(i+1) } else { cyclic.then_some(0) };
        let center_at = |at: usize| points[at].0.handles[1];
        let mut handles = vertex.handles;
        mask_point_handles(prev.map(center_at), next.map(center_at), types,
            point.int("bezt.f1") & 1 != 0, &mut handles);
        points[i].0.handles = handles;
    }
}
