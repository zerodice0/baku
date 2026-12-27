use super::*;
use glam::Vec3;

impl NativeEngine {
    pub fn gp_object_display(&mut self, object: Handle, front: bool, lights: bool) -> Result<()> {
        let v = expected(self, object, "Object")?;
        self.writable(object)?;
        let dtx = (v.int("dtx") & !(64 | 1024))
            | (if front { 64 } else { 0 })
            | (if lights { 1024 } else { 0 });
        self.edit(|e| e.int(object.key, "dtx", dtx))
    }

    pub fn gp_object_material_slot(&mut self, object: Handle, index: usize) -> Result<()> {
        expected(self, object, "Object")?;
        self.writable(object)?;
        self.edit(|e| e.int(object.key, "actcol", index as i64 + 1))
    }

    pub fn gp_define_drawing(
        &mut self,
        drawing: Handle,
        offsets: &[usize],
        columns: &serde_json::Map<String, Json>,
        position_scale: f32,
    ) -> Result<()> {
        if !matches!(self.value(drawing)?.ty(), gp::DRAWING | "Curves") {
            return Err(ShimError::value("expected Grease Pencil Drawing or Curves"));
        }
        self.writable(drawing)?;
        let mut offsets = offsets;
        if offsets.is_empty() {
            offsets = &[0];
        }
        let count = offsets.len() - 1;
        let points = offsets[count];
        if offsets[0] != 0
            || count > gp::MAX_RECORDS
            || points > gp::MAX_POINTS
            || offsets.windows(2).any(|p| p[0] >= p[1])
        {
            return Err(ShimError::range("invalid Grease Pencil drawing offsets"));
        }
        self.edit(|e| {
            write_offsets(e, drawing.key, offsets)?;
            for (name, column) in columns {
                let a = column
                    .as_array()
                    .filter(|a| a.len() == 3)
                    .ok_or_else(|| ShimError::value("invalid attribute column"))?;
                let kind = AttrType::parse(str_in(&a[0])?)
                    .ok_or_else(|| ShimError::value("invalid attribute type"))?;
                let domain = match str_in(&a[1])? {
                    "POINT" => 0,
                    "CURVE" => 4,
                    _ => return Err(ShimError::value("invalid attribute domain")),
                };
                let n = if domain == 0 { points } else { count };
                let values = a[2]
                    .as_array()
                    .filter(|v| v.len() == n)
                    .ok_or_else(|| ShimError::range("Grease Pencil attribute column length"))?;
                let width = kind
                    .size()
                    .ok_or_else(|| ShimError::unsupported("attribute data type"))?;
                let mut bytes = Vec::with_capacity(n * width);
                for value in values {
                    if name == "position" && position_scale != 1. {
                        let value = json!(
                            vec_in(value, 3)?
                                .into_iter()
                                .map(|v| v * position_scale)
                                .collect::<Vec<_>>()
                        );
                        bytes.extend(attrs::encode(kind, &value)?);
                    } else {
                        bytes.extend(attrs::encode(kind, value)?);
                    }
                }
                attrs::store(e, drawing.key, gp::GEOMETRY, name, kind, domain, n, &bytes)?;
            }
            Ok(())
        })
    }
    pub fn gp_duplicate_layer(&mut self, layer: Handle, empty: bool) -> Result<Handle> {
        expected(self, layer, gp::LAYER)?;
        self.writable(layer)?;
        let id = self.gp_id(layer)?;
        let key = self.edit(|e| {
            let data = e.value(id.key)?;
            let source = e.value(layer.key)?;
            let root = root(data)?;
            let parent = current_node(source)?;
            let mut sibs: Vec<_> = parent
                .list("children")
                .take(gp::MAX_RECORDS)
                .map(Value::old)
                .collect();
            let pos = sibs
                .iter()
                .position(|&a| a == layer.old())
                .ok_or_else(|| ShimError::missing("source layer"))?;
            let key = e.add(id.old(), gp::LAYER, 1)?;
            e.bytes_mut(key)?.copy_from_slice(source.bytes());
            e.ptr(key, "runtime", 0)?;
            let name = cname(
                e,
                id.old(),
                &node_name(root, source.string("base.name"), 0)?,
            )?;
            e.ptr(key, "base.name", name)?;
            for path in ["parsubstr", "viewlayername"] {
                let address = if source.ptr(path) == 0 {
                    0
                } else {
                    cname(e, id.old(), source.string(path))?
                };
                e.ptr(key, path, address)?;
            }
            let mut masks = Vec::new();
            for mask in source.list("masks").take(gp::MAX_RECORDS) {
                let m = e.add(id.old(), gp::MASK, 1)?;
                let name = cname(e, id.old(), mask.string("layer_name"))?;
                e.ptr(m, "layer_name", name)?;
                e.int(m, "flag", mask.int("flag"))?;
                masks.push(m.old);
            }
            list(e, key, "masks", "", &masks)?;
            let mut addresses: Vec<_> = data
                .pointers("drawing_array")
                .take(
                    data.int("drawing_array_size")
                        .clamp(0, gp::MAX_RECORDS as i64) as usize,
                )
                .collect();
            let mut frames = Vec::new();
            for mut f in gp::frames(source) {
                if f.index >= 0 {
                    if addresses.len() >= gp::MAX_RECORDS {
                        return Err(ShimError::range("Grease Pencil drawing count"));
                    }
                    let src = if empty {
                        None
                    } else {
                        Some(
                            gp::drawing_at(data, f.index)
                                .ok_or_else(|| ShimError::missing("drawing to duplicate"))?,
                        )
                    };
                    let drawing = new_drawing(e, id.old(), src)?;
                    f.index = addresses.len() as i32;
                    addresses.push(drawing.old);
                }
                frames.push(f);
            }
            let addr = address_array(e, id.old(), &addresses)?;
            e.ptr(id.key, "drawing_array", addr)?;
            e.int(id.key, "drawing_array_size", addresses.len() as i64)?;
            write_frames(e, key, &frames)?;
            sibs.insert(pos + 1, key.old);
            list(e, data_key(layer, parent.old()), "children", "base.", &sibs)?;
            let order = order_with(root, &[(parent.old(), &sibs)], Some((key.old, false)));
            remap_layers(e, id.key, root, &order, Some((layer.old(), key.old)))?;
            e.ptr(id.key, "active_node", key.old)?;
            Ok(key)
        })?;
        self.handle(key)
    }
    pub fn gp_remove_data(&mut self, id: Handle, unlink: bool) -> Result<()> {
        expected(self, id, ID)?;
        self.writable(id)?;
        self.transaction(|e| {
            if unlink {
                for ob in e.items(Kind::Object) {
                    if e.value(ob)?.ptr("data") == id.old() {
                        e.remove_object_unlinking(ob)?;
                    }
                }
            }
            if !e.gp_materials(id)?.is_empty() {
                e.gp_edit_material(id, "clear", None, 0)?;
            }
            e.remove(id)
        })
    }
}

fn curve_bool(d: Value<'_>, name: &str, i: usize, default: bool) -> bool {
    gp::attr(d, gp::GEOMETRY, name)
        .and_then(|a| a.int(i))
        .map_or(default, |x| x != 0)
}
fn point_selected(d: Value<'_>, curve: usize, point: usize) -> bool {
    gp::attr(d, gp::GEOMETRY, ".selection")
        .and_then(|a| a.int(if a.domain == 4 { curve } else { point }))
        .is_none_or(|x| x != 0)
}
fn positions(d: Value<'_>) -> Result<Vec<Vec3>> {
    let n = gp::counts(d)
        .ok_or_else(|| ShimError::range("drawing sizes"))?
        .0;
    let a = gp::attr(d, gp::GEOMETRY, "position");
    (0..n)
        .map(|i| {
            a.and_then(|a| a.float(i))
                .map(Vec3::from_array)
                .ok_or_else(|| ShimError::range("truncated stroke positions"))
        })
        .collect()
}
fn lerp_bytes(a: gp::Attribute<'_>, x: usize, y: usize, t: f32) -> Result<Vec<u8>> {
    let get = |i| {
        a.element(i)
            .ok_or_else(|| ShimError::range("truncated drawing attribute"))
    };
    let p = get(x)?;
    if x == y || t == 0. {
        return Ok(p.to_vec());
    }
    let q = get(y)?;
    if a.kind.floats() {
        Ok(p.as_chunks::<4>()
            .0
            .iter()
            .zip(q.as_chunks::<4>().0)
            .flat_map(|(&a, &b)| {
                let a = f32::from_le_bytes(a);
                let b = f32::from_le_bytes(b);
                (a + (b - a) * t).to_le_bytes()
            })
            .collect())
    } else if a.kind.0 == 9 {
        Ok(p.iter()
            .zip(q)
            .map(|(&a, &b)| (a as f32 + (b as f32 - a as f32) * t).round() as u8)
            .collect())
    } else {
        Ok(if t < 0.5 { p } else { q }.to_vec())
    }
}
fn adaptive(points: &[Vec3], epsilon: f32) -> Vec<bool> {
    let mut keep = vec![true; points.len()];
    if points.len() < 3 {
        return keep;
    }
    let mut ranges = vec![(0, points.len() - 1)];
    while let Some((a, b)) = ranges.pop() {
        if b <= a + 1 {
            continue;
        }
        let delta = points[b] - points[a];
        let norm = delta.length_squared();
        let (i, d) = (a + 1..b)
            .map(|i| {
                let p = points[i] - points[a];
                let t = if norm > 0. {
                    (p.dot(delta) / norm).clamp(0., 1.)
                } else {
                    0.
                };
                (i, (p - delta * t).length_squared())
            })
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .unwrap();
        if d > epsilon * epsilon {
            ranges.push((a, i));
            ranges.push((i, b));
        } else {
            keep[a + 1..b].fill(false);
        }
    }
    keep
}

impl NativeEngine {
    pub fn gp_edit_strokes(
        &mut self,
        drawing: Handle,
        op: &str,
        k: &serde_json::Map<String, Json>,
    ) -> Result<()> {
        let d = expected(self, drawing, gp::DRAWING)?;
        self.writable(drawing)?;
        let offsets = gp::offsets(d).ok_or_else(|| ShimError::range("invalid drawing offsets"))?;
        if offsets.len() == 1 {
            return Ok(());
        }
        if matches!(op, "set_curve_type" | "convert_curve_type") {
            return self.gp_change_curve_type(drawing, k, op == "convert_curve_type");
        }
        let coords = positions(d)?;
        let total = coords.len();
        let mut next = vec![0];
        let mut map: Vec<(usize, usize, f32)> = Vec::new();
        let mut cyclic = Vec::new();
        let mut merged = std::collections::HashMap::<usize, std::ops::Range<usize>>::new();
        let flag = |p: &str, default| k.get(p).and_then(Json::as_bool).unwrap_or(default);
        let int = |p: &str, default: i64| k.get(p).and_then(Json::as_i64).unwrap_or(default);
        let float = |p: &str, default: f32| {
            k.get(p)
                .and_then(Json::as_f64)
                .map_or(default, |v| v as f32)
        };
        let text =
            |p: &str, default: &'static str| k.get(p).and_then(Json::as_str).unwrap_or(default);
        let append = |map: &mut Vec<_>, entry| -> Result<()> {
            if map.len() >= gp::MAX_POINTS {
                return Err(ShimError::range("Grease Pencil edit exceeds point limit"));
            }
            map.push(entry);
            Ok(())
        };
        let smooth_only = op == "stroke_smooth";
        if !smooth_only {
            for (c, w) in offsets.windows(2).enumerate() {
                let [a, b] = [w[0], w[1]];
                let selected = (a..b).any(|p| point_selected(d, c, p));
                let old_cycle = curve_bool(d, "cyclic", c, false);
                let new_cycle = if op == "cyclical_set" && selected {
                    match text("type", "TOGGLE") {
                        "CLOSE" => true,
                        "OPEN" => false,
                        "TOGGLE" => !old_cycle,
                        _ => return Err(ShimError::value("invalid cyclic action")),
                    }
                } else {
                    old_cycle
                };
                let mode = text("mode", "FIXED");
                let step = 1usize << int("steps", 1).clamp(0, 30);
                let mask = if op == "stroke_simplify" && selected && mode == "ADAPTIVE" {
                    Some(adaptive(&coords[a..b], float("factor", 0.01).max(0.)))
                } else {
                    None
                };
                let cuts = int("number_cuts", 1).clamp(1, 32) as usize;
                if op == "stroke_simplify" && selected {
                    match mode {
                        "SAMPLE" if float("length", 0.05) > 0. => {
                            let mut length = vec![0.];
                            for n in a..b - 1 + usize::from(old_cycle) {
                                length.push(
                                    length.last().copied().unwrap()
                                        + coords[n]
                                            .distance(coords[if n + 1 == b { a } else { n + 1 }]),
                                );
                            }
                            let total = *length.last().unwrap();
                            let limit = gp::MAX_POINTS.saturating_sub(map.len());
                            let n = (total / float("length", 0.05)) as usize;
                            if n >= limit {
                                return Err(ShimError::range("Grease Pencil stroke sample budget"));
                            }
                            let denom = (n + usize::from(old_cycle)).max(1) as f32;
                            let mut index = 0;
                            for j in 0..=n {
                                let at = total * j as f32 / denom;
                                while index + 1 < length.len() - 1 && length[index + 1] < at {
                                    index += 1;
                                }
                                let item = if length.len() < 2 {
                                    (a, a, 0.)
                                } else {
                                    let lo = length[index];
                                    let hi = length[index + 1];
                                    (
                                        a + index,
                                        if a + index + 1 == b { a } else { a + index + 1 },
                                        if hi == lo { 0. } else { (at - lo) / (hi - lo) },
                                    )
                                };
                                append(&mut map, item)?;
                            }
                            next.push(map.len());
                            cyclic.push(old_cycle);
                            continue;
                        }
                        "MERGE" if b - a >= 3 => {
                            let distance = float("distance", 0.01);
                            // Arc length from the first point, accumulated like Blender's lengths.
                            let lengths = std::iter::once(0.)
                                .chain((a + 1..b).scan(0_f32, |sum, n| {
                                    *sum += coords[n - 1].distance(coords[n]);
                                    Some(*sum)
                                }))
                                .collect::<Vec<_>>();
                            let mut p = a + 1;
                            append(&mut map, (a, a, 0.))?;
                            while p < b - 1 {
                                let mut q = p + 1;
                                while q < b - 1 {
                                    let gap = lengths[q - a] - lengths[p - a];
                                    // Blender's kd-tree prunes a point at `from + distance` itself.
                                    if gap * gap > distance * distance || lengths[p - a] + distance <= lengths[q - a] {
                                        break;
                                    }
                                    q += 1;
                                }
                                if q > p + 1 {
                                    merged.insert(map.len(), p..q);
                                }
                                append(&mut map, (p, p, 0.))?;
                                p = q;
                            }
                            append(&mut map, (b - 1, b - 1, 0.))?;
                            next.push(map.len());
                            cyclic.push(old_cycle);
                            continue;
                        }
                        "SAMPLE" | "MERGE" | "FIXED" | "ADAPTIVE" => {}
                        _ => {
                            return Err(ShimError::value(format!("Grease Pencil simplify {mode}")));
                        }
                    }
                }
                for p in a..b {
                    if op == "stroke_simplify"
                        && selected
                        && match mode {
                            "FIXED" => p != b - 1 && (p - a) % step != 0,
                            "ADAPTIVE" => !mask.as_ref().unwrap()[p - a],
                            _ => false,
                        }
                    {
                        continue;
                    }
                    append(&mut map, (p, p, 0.))?;
                    let q = if p + 1 < b { p + 1 } else { a };
                    if op == "stroke_subdivide"
                        && (p + 1 < b || old_cycle)
                        && (!flag("only_selected", true)
                            || point_selected(d, c, p) && point_selected(d, c, q))
                    {
                        for i in 1..=cuts {
                            append(&mut map, (p, q, i as f32 / (cuts + 1) as f32))?;
                        }
                    }
                }
                if op == "cyclical_set"
                    && !old_cycle
                    && new_cycle
                    && flag("subdivide_cyclic_segment", true)
                    && b - a > 2
                {
                    let len: f32 = coords[a..b].windows(2).map(|v| v[0].distance(v[1])).sum();
                    let average = len / (b - a - 1) as f32;
                    if average > 0. {
                        let n = (coords[a].distance(coords[b - 1]) * (b - a) as f32 / len)
                            .clamp(0., (gp::MAX_POINTS - 1) as f32)
                            as usize
                            + 1;
                        for i in 1..n {
                            append(&mut map, (b - 1, a, i as f32 / n as f32))?;
                        }
                    }
                }
                next.push(map.len());
                cyclic.push(new_cycle);
            }
        }
        self.edit(|e| {
            let d = e.value(drawing.key)?;
            if smooth_only {
                let steps = int("iterations", 10).clamp(1, 100) as usize;
                let fac = float("factor", 1.).clamp(0., 1.);
                for (name, enabled) in [
                    ("position", flag("smooth_position", true)),
                    ("radius", flag("smooth_radius", true)),
                    ("opacity", flag("smooth_opacity", false)),
                ] {
                    if !enabled {
                        continue;
                    }
                    let Some(a) = gp::attr(d, gp::GEOMETRY, name) else {
                        continue;
                    };
                    let n = a.kind.components();
                    let mut bytes = Vec::with_capacity(total * n * 4);
                    for (c, w) in offsets.windows(2).enumerate() {
                        let clip_to_selection = flag("clip_to_selection", false);
                        let mut run_start = w[0];
                        let mut run_end = if clip_to_selection { w[0] } else { w[1] };
                        for p in w[0]..w[1] {
                            let center = a
                                .element(p)
                                .ok_or_else(|| ShimError::range("truncated smoothing attribute"))?;
                            let selected = point_selected(d, c, p);
                            if clip_to_selection && selected && p >= run_end {
                                run_start = p;
                                run_end = (p + 1..w[1]).find(|&q| !point_selected(d, c, q)).unwrap_or(w[1]);
                            }
                            let cyclic = curve_bool(d, "cyclic", c, false) && run_start == w[0] && run_end == w[1];
                            let ends = flag("smooth_ends", false);
                            if !selected
                                || !cyclic && !ends && (p == run_start || p == run_end - 1)
                                || run_end - run_start == 1
                            {
                                bytes.extend_from_slice(center);
                                continue;
                            }
                            let keep = flag("keep_shape", false) && name == "position";
                            let mut sum = [0.; 3];
                            let mut total = 0f64;
                            let len = (run_end - run_start) as isize;
                            let idx = (p - run_start) as isize;
                            let base = center.as_chunks::<4>().0;
                            for (q, weight) in
                                gp::smooth_weights(steps, len, idx, cyclic, ends, keep)
                            {
                                let other = a.element(run_start + q).ok_or_else(|| {
                                    ShimError::range("truncated smoothing attribute")
                                })?;
                                for (i, &value) in other.as_chunks::<4>().0.iter().enumerate() {
                                    sum[i] += (f32::from_le_bytes(value)
                                        - f32::from_le_bytes(base[i]))
                                        * weight as f32;
                                }
                                total += weight;
                            }
                            for (&x, v) in base.iter().zip(sum) {
                                bytes.extend_from_slice(
                                    &(f32::from_le_bytes(x) + fac * v / total as f32).to_le_bytes(),
                                );
                            }
                        }
                    }
                    attrs::store(e, drawing.key, gp::GEOMETRY, name, a.kind, 0, total, &bytes)?;
                }
            } else {
                for a in gp::attributes(d, gp::GEOMETRY).filter(|a| a.domain == 0) {
                    let size = a.kind.size().ok_or_else(|| {
                        ShimError::unsupported(format!("cannot edit {} attribute", a.kind.name()))
                    })?;
                    let mut bytes = Vec::with_capacity(map.len() * size);
                    for (i, &(x, y, t)) in map.iter().enumerate() {
                        if let Some(group) = merged.get(&i).filter(|_| a.kind.floats()) {
                            let mut average = [0.; 16];
                            for j in group.clone() {
                                let raw = a.element(j).ok_or_else(|| {
                                    ShimError::range("truncated drawing attribute")
                                })?;
                                for (sum, val) in average.iter_mut().zip(raw.as_chunks::<4>().0) {
                                    *sum += f32::from_le_bytes(*val);
                                }
                            }
                            bytes.extend(
                                average[..size / 4]
                                    .iter()
                                    .flat_map(|&v| (v / group.len() as f32).to_le_bytes()),
                            );
                        } else {
                            bytes.extend(lerp_bytes(a, x, y, t)?);
                        }
                    }
                    attrs::store(
                        e,
                        drawing.key,
                        gp::GEOMETRY,
                        a.name,
                        a.kind,
                        0,
                        map.len(),
                        &bytes,
                    )?;
                }
                if op == "cyclical_set" {
                    attrs::store(
                        e,
                        drawing.key,
                        gp::GEOMETRY,
                        "cyclic",
                        AttrType(0),
                        4,
                        cyclic.len(),
                        &cyclic.iter().copied().map(u8::from).collect::<Vec<_>>(),
                    )?;
                }
                write_offsets(e, drawing.key, &next)?;
            }
            Ok(())
        })
    }
}
