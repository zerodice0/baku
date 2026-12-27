use super::*;

pub(super) fn names(v: Value<'_>, mesh: bool) -> Vec<&str> {
    v.list(if mesh {
        "vertex_group_names"
    } else {
        "geometry.vertex_group_names"
    })
    .take(gp::MAX_RECORDS)
    .map(|g| g.string("name"))
    .collect()
}

pub(super) fn read(
    v: Value<'_>,
    mesh: bool,
    count: usize,
    groups: usize,
) -> Vec<Vec<(usize, f32)>> {
    read_range(v, mesh, 0..count, groups)
}

pub(super) fn read_range(
    v: Value<'_>, mesh: bool, points: std::ops::Range<usize>, groups: usize,
) -> Vec<Vec<(usize, f32)>> {
    let count = points.len();
    let mut weights = Vec::with_capacity(count);
    if let Some(data) = v.field(if mesh { "vdata" } else { "geometry.point_data" })
        && let Some(layer) = data
            .array("layers")
            .take(data.int("totlayer").max(0) as usize)
            .find(|l| l.int("type") == 2)
    {
        let address = layer.ptr("data");
        weights.extend(points.map(|i| {
            let Some(entry) = layer.owned_at(address, i) else { return Vec::new(); };
            entry
                .array("dw")
                .take(entry.int("totweight").max(0) as usize)
                .filter_map(|w| {
                    let i = usize::try_from(w.int("def_nr")).ok()?;
                    (i < groups).then(|| (i, w.float("weight")))
                })
                .collect()
        }));
    }
    weights.resize_with(count, Vec::new);
    weights
}

pub(super) fn store(
    e: &mut Edit<'_>,
    id: Key,
    mesh: bool,
    groups: &[&str],
    weights: &[Vec<(usize, f32)>],
) -> Result<()> {
    let mut prev = None;
    let mut first = 0;
    for &name in groups {
        let key = e.add(id.owner, "bDeformGroup", 1)?;
        e.string(key, "name", name)?;
        if let Some(old) = prev {
            e.ptr(key, "prev", old)?;
            e.ptr(Key::data(id.owner, old), "next", key.old)?;
        } else {
            first = key.old;
        }
        prev = Some(key.old);
    }
    let base = if mesh {
        "vertex_group_names"
    } else {
        "geometry.vertex_group_names"
    };
    e.ptr(id, &format!("{base}.first"), first)?;
    e.ptr(id, &format!("{base}.last"), prev.unwrap_or(0))?;
    if weights.iter().all(Vec::is_empty) {
        return Ok(());
    }
    let dv = e.add(id.owner, "MDeformVert", weights.len())?;
    for (i, weights) in weights.iter().enumerate() {
        if weights.is_empty() {
            continue;
        }
        let row = e.add(id.owner, "MDeformWeight", weights.len())?;
        for (j, &(group, w)) in weights.iter().enumerate() {
            field(e, row, "MDeformWeight", j, "def_nr", group as u64)?;
            field(e, row, "MDeformWeight", j, "weight", u64::from(w.to_bits()))?;
        }
        field(e, dv, "MDeformVert", i, "dw", row.old)?;
        field(e, dv, "MDeformVert", i, "totweight", weights.len() as u64)?;
    }
    let layer = e.add(id.owner, "CustomDataLayer", 1)?;
    e.string(layer, "name", "MDeformVert")?;
    e.int(layer, "type", 2)?;
    e.ptr(layer, "data", dv.old)?;
    let base = if mesh { "vdata" } else { "geometry.point_data" };
    e.ptr(id, &format!("{base}.layers"), layer.old)?;
    e.int(id, &format!("{base}.totlayer"), 1)?;
    e.int(id, &format!("{base}.maxlayer"), 1)?;
    let name = format!("{base}.typemap");
    if let Ok(buf) = e.field(id, &name) {
        buf.fill(255);
        if let Some(v) = buf.get_mut(8..12) {
            v.fill(0);
        }
    }
    Ok(())
}
