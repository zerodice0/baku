use super::*;

#[derive(Clone, Copy)]
pub enum GpSelectionEdit {
    Select(bool),
    Invert,
    Alternate { deselect_ends: bool },
    Ends { start: usize, end: usize },
    Thickness(f32),
    DeletePoints,
    DeleteStrokes,
    DeleteFills,
    DissolvePoints,
    DissolveBetween,
    DissolveUnselected,
    Duplicate([f32; 3]),
    Extrude([f32; 3]),
}

fn selection(d: Value<'_>) -> Option<gp::Attribute<'_>> { gp::attr(d, gp::GEOMETRY, ".selection") }

fn save_selection(e: &mut Edit<'_>, drawing: Key, domain: u8, flags: &[u8]) -> Result<()> {
    attrs::store_on_domain(e, drawing, gp::GEOMETRY, ".selection", AttrType(0), domain, flags)
}

struct StrokeMap {
    offsets: Vec<usize>,
    points: Vec<Option<usize>>,
    curves: Vec<Option<usize>>,
    selected: Vec<u8>,
    cyclic: Vec<u8>,
}

impl StrokeMap {
    fn new(count: usize) -> Self {
        Self { offsets: vec![0], points: Vec::new(), curves: Vec::with_capacity(count), selected: Vec::new(), cyclic: Vec::with_capacity(count) }
    }
    fn point(&mut self, index: usize, selected: bool) {
        self.points.push(Some(index));
        self.selected.push(u8::from(selected));
    }
    fn translated_point(&mut self, index: usize) {
        self.points.push(Some(index));
        self.selected.push(3);
    }

    fn finish(&mut self, curve: usize, cyclic: bool) {
        if self.offsets.last() != Some(&self.points.len()) {
            self.offsets.push(self.points.len());
            self.curves.push(Some(curve));
            self.cyclic.push(u8::from(cyclic));
        }
    }
}

impl NativeEngine {
    pub fn gp_random_selection(
        &mut self,
        data: Handle,
        drawing: Handle,
        stroke: bool,
        segment: bool,
        mut choose: impl FnMut() -> bool,
    ) -> Result<()> {
        let d = expected(self, drawing, gp::DRAWING)?;
        self.writable(drawing)?;
        let offsets = self.gp_offsets(drawing)?;
        let materials = self.gp_operation_material_flags(data)?;
        let material_index = gp::attr(d, gp::GEOMETRY, "material_index");
        let sel = selection(d);
        let mut flags = Vec::with_capacity(if stroke { offsets.len().saturating_sub(1) } else { *offsets.last().unwrap_or(&0) });
        for (curve, span) in offsets.windows(2).enumerate() {
            let start = span[0];
            let end = span[1];
            let editable = material_flags(&materials, material_index, curve) & 6 == 0;
            if stroke {
                flags.push(u8::from(if editable { choose() } else {
                    (start..end).any(|point| gp_point_selection(sel, curve, point))
                }));
                continue;
            }
            for point in start..end {
                flags.push(u8::from(if editable { choose() } else { gp_point_selection(sel, curve, point) }));
            }
            if editable && segment && end - start >= 2 {
                let last = flags.len() - 1;
                let selected = flags[last - 1] | flags[last];
                flags[last - 1] = selected;
                flags[last] = selected;
            }
        }
        self.edit(|e| save_selection(e, drawing.key, if stroke { 4 } else { 0 }, &flags))
    }

    pub fn gp_selected_in_editable(&self, data: Handle, drawing: Handle) -> Result<bool> {
        let d = self.value(drawing)?;
        let offsets = self.gp_offsets(drawing)?;
        let materials = self.gp_operation_material_flags(data)?;
        let material_index = gp::attr(d, gp::GEOMETRY, "material_index");
        let sel = selection(d);
        Ok(offsets.windows(2).enumerate().any(|(curve, w)| {
            material_flags(&materials, material_index, curve) & 6 == 0 &&
            (w[0]..w[1]).any(|p| gp_point_selection(sel, curve, p))
        }))
    }

    fn gp_operation_material_flags(&self, data: Handle) -> Result<Vec<i64>> {
        self.gp_materials(data)?.into_iter().map(|mat| {
            mat.map_or(Ok(0), |h| Ok(self.value(h)?.follow("gp_style").map_or(0, |style| style.int("flag"))))
        }).collect()
    }

    pub fn gp_selection_edit(&mut self, data: Handle, drawing: Handle, edit: GpSelectionEdit) -> Result<()> {
        let d = expected(self, drawing, gp::DRAWING)?;
        self.writable(drawing)?;
        let offsets = self.gp_offsets(drawing)?;
        let count = offsets.len() - 1;
        if count == 0 { return Ok(()); }
        let sel = selection(d);
        let selected = |c, p| gp_point_selection(sel, c, p);
        let materials = self.gp_operation_material_flags(data)?;
        let material_index = gp::attr(d, gp::GEOMETRY, "material_index");
        let flags = |i| material_flags(&materials, material_index, i);
        let editable = |i| flags(i) & 6 == 0;
        let cyclic_attr = gp::attr(d, gp::GEOMETRY, "cyclic");
        let keep_cyclic = cyclic_attr.is_some();
        let cyclic = |c| cyclic_attr.and_then(|a| a.int(c)).is_some_and(|v| v != 0);

        if let GpSelectionEdit::Thickness(radius) = edit {
            let old = gp::attr(d, gp::GEOMETRY, "radius");
            let mut bytes = Vec::with_capacity(offsets[count] * 4);
            let mut changed = false;
            for (c, w) in offsets.windows(2).enumerate() {
                let update = editable(c) && (w[0]..w[1]).any(|i| selected(c, i));
                changed |= update;
                for p in w[0]..w[1] {
                    let value = if update { radius } else { old.and_then(|a| a.float::<1>(p)).map_or(0.01, |v| v[0]) };
                    bytes.extend(value.to_le_bytes());
                }
            }
            if changed { self.edit(|e| attrs::store(e, drawing.key, gp::GEOMETRY, "radius", AttrType(5), 0, offsets[count], &bytes))?; }
            return Ok(());
        }

        if matches!(edit, GpSelectionEdit::Select(_) | GpSelectionEdit::Invert | GpSelectionEdit::Alternate { .. } | GpSelectionEdit::Ends { .. }) {
            let mut next = Vec::with_capacity(offsets[count]);
            let curve_domain = sel.is_some_and(|a| a.domain == 4) && matches!(edit, GpSelectionEdit::Select(_) | GpSelectionEdit::Invert);
            for (c, w) in offsets.windows(2).enumerate() {
                let [a, b] = [w[0], w[1]];
                let any = (a..b).any(|i| selected(c, i));
                for p in a..if curve_domain { a + 1 } else { b } {
                    let previous = selected(c, p);
                    next.push(u8::from(if !editable(c) { previous } else {
                        match edit {
                            GpSelectionEdit::Select(v) => v,
                            GpSelectionEdit::Invert => !previous,
                            GpSelectionEdit::Alternate { deselect_ends } => if any {
                                (p - a) % 2 == usize::from(deselect_ends) && (!deselect_ends || p + 1 != b)
                            } else { previous },
                            GpSelectionEdit::Ends { start, end } => p - a < start || b - 1 - p < end,
                            _ => unreachable!(),
                        }
                    }));
                }
            }
            return self.edit(|e| save_selection(e, drawing.key, if curve_domain { 4 } else { 0 }, &next));
        }

        let mut map = StrokeMap::new(count);
        let mut extras = StrokeMap::new(count);
        let mut changed = false;
        for (c, w) in offsets.windows(2).enumerate() {
            let [a, b] = [w[0], w[1]];
            let first = editable(c).then(|| (a..b).find(|&p| selected(c, p))).flatten();
            let Some(first) = first else {
                for p in a..b { map.point(p, selected(c, p)); }
                map.finish(c, cyclic(c));
                continue;
            };
            let cycle = cyclic(c);
            match edit {
                GpSelectionEdit::DeleteStrokes => { changed = true; }
                GpSelectionEdit::DeleteFills => {
                    if flags(c) & 512 != 0 {
                        return Err(ShimError::unsupported("'mode'=FILLS with a visible fill material is not supported"));
                    }
                    for p in a..b { map.point(p, selected(c, p)); }
                    map.finish(c, cycle);
                }
                GpSelectionEdit::DeletePoints => {
                    changed = true;
                    let start = if cycle { first + 1 } else { a };
                    for p in (start..b).chain(a..start) {
                        if selected(c, p) { map.finish(c, false); }
                        else { map.point(p, false); }
                    }
                    map.finish(c, false);
                }
                GpSelectionEdit::DissolvePoints | GpSelectionEdit::DissolveBetween | GpSelectionEdit::DissolveUnselected => {
                    let last = (first..b).rev().find(|&p| selected(c, p)).unwrap_or(first);
                    for p in a..b {
                        let was = selected(c, p);
                        let remove = match edit {
                            GpSelectionEdit::DissolvePoints => was,
                            GpSelectionEdit::DissolveBetween => !was && first < p && p < last,
                            _ => !was,
                        };
                        changed |= remove;
                        if !remove { map.point(p, was); }
                    }
                    map.finish(c, cycle);
                }
                GpSelectionEdit::Duplicate(_) => {
                    changed = true;
                    for p in a..b { map.point(p, false); }
                    map.finish(c, cycle);
                    let split = cycle.then(|| (a..b).find(|&p| !selected(c, p))).flatten();
                    let start = split.map_or(a, |p| p + 1);
                    for p in (start..b).chain(a..start) {
                        if selected(c, p) { extras.translated_point(p); }
                        else { extras.finish(c, false); }
                    }
                    extras.finish(c, cycle && split.is_none());
                }
                GpSelectionEdit::Extrude(_) => {
                    changed = true;
                    if !cycle && selected(c, a) { map.translated_point(a); }
                    for p in a..b { map.point(p, false); }
                    if !cycle && b - a > 1 && selected(c, b - 1) { map.translated_point(b - 1); }
                    map.finish(c, cycle);
                    let range = if cycle { a..b } else { (a+1).min(b)..b-1 };
                    for p in range.filter(|&p| selected(c, p)) {
                        extras.point(p, false);
                        extras.translated_point(p);
                        extras.finish(c, false);
                    }
                }
                _ => unreachable!(),
            }
        }
        if !changed { return Ok(()); }
        let base = map.points.len();
        map.points.extend(extras.points);
        map.offsets.extend(extras.offsets.into_iter().skip(1).map(|offset| base + offset));
        map.curves.extend(extras.curves);
        map.cyclic.extend(extras.cyclic);
        map.selected.extend(extras.selected);
        let delta = match edit { GpSelectionEdit::Duplicate(d) | GpSelectionEdit::Extrude(d) => d, _ => [0.; 3] };
        let positions = if delta != [0.; 3] {
            let attr = gp::attr(d, gp::GEOMETRY, "position").ok_or_else(|| ShimError::missing("position"))?;
            let mut bytes = Vec::with_capacity(map.points.len() * 12);
            for (&point, &select) in map.points.iter().zip(&map.selected) {
                let p = attr.float::<3>(point.unwrap()).ok_or_else(|| ShimError::range("drawing position"))?;
                for i in 0..3 { bytes.extend((p[i] + if select & 2 != 0 { delta[i] } else { 0. }).to_le_bytes()); }
            }
            Some(bytes)
        } else { None };
        for selected in &mut map.selected { *selected &= 1; }
        self.edit(|e| {
            attrs::remap(e, drawing.key, gp::GEOMETRY, &[(0, &map.points), (4, &map.curves)])?;
            write_offsets(e, drawing.key, &map.offsets)?;
            save_selection(e, drawing.key, 0, &map.selected)?;
            if keep_cyclic || map.cyclic.contains(&1) {
                attrs::store(e, drawing.key, gp::GEOMETRY, "cyclic", AttrType(0), 4, map.cyclic.len(), &map.cyclic)?;
            }
            if let Some(bytes) = positions {
                attrs::store(e, drawing.key, gp::GEOMETRY, "position", AttrType(7), 0, map.points.len(), &bytes)?;
            }
            Ok(())
        })
    }

    pub fn gp_selection_to_curves(&mut self, drawing: Handle) -> Result<()> {
        let d = expected(self, drawing, gp::DRAWING)?;
        let Some(sel) = selection(d).filter(|a| a.domain == 0) else { return Ok(()); };
        let offsets = self.gp_offsets(drawing)?;
        let flags = offsets.windows(2).enumerate().map(|(i, w)| {
            u8::from((w[0]..w[1]).any(|p| gp_point_selection(Some(sel), i, p)))
        }).collect::<Vec<_>>();
        self.writable(drawing)?;
        self.edit(|e| save_selection(e, drawing.key, 4, &flags))
    }

    pub fn gp_layer_local_delta(&self, layer: Handle, delta: [f32; 3]) -> Result<[f32; 3]> {
        let v = expected(self, layer, gp::LAYER)?;
        let mat = crate::dom::render::grease_pencil::record_transform(v, "translation", "rotation", "scale");
        if mat.determinant() == 0. {
            return Err(ShimError::unsupported("'TRANSFORM_OT_translate.value' cannot be applied to a singular layer transform"));
        }
        Ok(mat.inverse().transform_vector3(glam::Vec3::from_array(delta)).to_array())
    }

    pub fn gp_clean_duplicate_frames(&mut self, layer: Handle, selected_only: bool) -> Result<()> {
        self.writable(layer)?;
        let mut frames = Vec::new();
        let mut previous = None;
        let id = self.value(self.gp_id(layer)?)?;
        let old = expected(self, layer, gp::LAYER)?;
        for key in gp::frames(old) {
            let drawing = gp::drawing_at(id, key.index);
            let duplicate = (!selected_only || key.flag & 1 != 0) && match (previous, drawing) {
                (Some(a), Some(b)) => drawings_match(a, b),
                _ => false,
            };
            if !duplicate {
                previous = if !selected_only || key.flag & 1 != 0 { drawing } else { None };
                frames.push(key);
            }
        }
        if frames.len() == gp::frames(old).count() { return Ok(()); }
        self.edit(|e| write_frames(e, layer.key, &frames))
    }
}

fn material_flags(flags: &[i64], attr: Option<gp::Attribute<'_>>, curve: usize) -> i64 {
    let index = attr.and_then(|a| a.int(curve)).unwrap_or(0).max(0) as usize;
    flags.get(index).copied().unwrap_or(0)
}

fn drawings_match(a: Value<'_>, b: Value<'_>) -> bool {
    if a.old() == b.old() { return true; }
    let Some(offsets) = gp::offsets(a) else { return false; };
    if gp::offsets(b).as_ref() != Some(&offsets) { return false; }
    let attributes_a = gp::attributes(a, gp::GEOMETRY).filter(|p| p.name != ".selection");
    let num_attributes_b = gp::attributes(b, gp::GEOMETRY).filter(|p| p.name != ".selection").count();
    gp::attributes(a, gp::GEOMETRY).filter(|p| p.name != ".selection").count() == num_attributes_b
        && attributes_a.into_iter().all(|p| {
        gp::attr(b, gp::GEOMETRY, p.name).is_some_and(|q| {
            p.kind == q.kind && p.domain == q.domain &&
                (0..if p.domain == 4 { offsets.len() - 1 } else { *offsets.last().unwrap_or(&0) }).all(|i| p.element(i) == q.element(i))
        })
    })
}
