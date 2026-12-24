use ba_blend::{
    Value,
    material::{ColorRamp, RampStop},
};
pub(crate) fn instance_random_id(member: &str, indices: &[u32], root: &str) -> u32 {
    super::eval::nonmesh::collection_geometry::random_id(member, indices, root, member == root)
}

pub(crate) fn apidata_colorband(b: Value<'_>, x: f32) -> Option<[f32; 4]> {
    let a = b.field("data")?;
    let stops = (0..b.int("tot").clamp(0, 32) as usize)
        .filter_map(|i| {
            let v = a.at(i)?;
            let pos = v.float("pos");
            Some(RampStop {
                pos,
                position: pos,
                color: [v.float("r"), v.float("g"), v.float("b"), v.float("a")],
            })
        })
        .collect();
    let band = ColorRamp {
        old: b.old(),
        name: String::new(),
        storage_old: b.old(),
        interpolation: b.int("ipotype") as u8,
        hue_interpolation: b.int("ipotype_hue") as u8,
        color_mode: b.int("color_mode") as u8,
        active: 0,
        stops,
    };
    super::ramp::Evaluator::new(&band).ok().map(|e| e.sample(x))
}
