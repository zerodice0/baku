use crate::dom::{Handle, Key, LegacyEditSpline, NativeEngine, Result, ShimError, Value, animation::put_f32};
use ba_blend::grease_pencil as gp;
use glam::{DMat3, DMat4, DQuat, DVec3, Vec3};

mod transverts;
mod values;

pub use values::ValueTarget;

#[derive(Clone, Copy)]
pub struct GeometryPoint {
    pub position: [f32; 3],
    pub selected: bool,
    pub hidden: bool,
    pub center: bool,
}

pub struct Geometry {
    pub points: Vec<GeometryPoint>,
    pub local_to_object: DMat4,
    storage: Storage,
}

impl Geometry {
    /// A trackball turn leaves the selected automatic Bezier handles aligned.
    pub fn align_auto_handles(&mut self) {
        let Storage::Spline { spline, bezier: true, retyped, .. } = &mut self.storage else { return; };
        for point in &mut spline.points {
            for side in 0..2 {
                if point.selection[side * 2] && matches!(point.handle_types[side], 1 | 4) {
                    point.handle_types[side] = 3;
                    *retyped = true;
                }
            }
        }
    }

    /// The point whose position a selected point contributes to the pivot, if any.
    pub fn center_source(&self, index: usize) -> Option<usize> {
        match &self.storage {
            // Handles of a selected control point count at that control point.
            Storage::Spline { spline, bezier: true, .. } => {
                Some(if index % 3 != 1 && spline.points[index / 3].selection[1] { index - index % 3 + 1 } else { index })
            }
            Storage::Attribute { .. } => Some(index),
            _ => self.points[index].center.then_some(index),
        }
    }

    pub fn alignment_axis(&self, engine: &NativeEngine, point: usize) -> Result<Option<DMat3>> {
        let Storage::Bones(bones) = &self.storage else { return Ok(None); };
        let m = engine.api_edit_bone_matrix(bones[point / 2].0)?;
        let columns = [m.x_axis, m.y_axis, m.z_axis].map(|v| v.truncate().as_dvec3());
        Ok(Some(DMat3::from_cols(columns[0], columns[1], columns[2])))
    }
}

enum Storage {
    /// `retyped` marks handle types changed by the transform itself.
    Spline { data: Handle, handle: Handle, spline: LegacyEditSpline, bezier: bool, retyped: bool },
    Lattice(Handle),
    Attribute { owner: Handle, payload: u64, handle: bool },
    Meta(Vec<Handle>),
    Bones(Vec<(Handle, f32)>),
}

fn point(position: [f32; 3], selected: bool) -> GeometryPoint {
    GeometryPoint { position, selected, hidden: false, center: true }
}

fn attribute_row(value: gp::Attribute<'_>, i: usize) -> bool {
    value.int(i).is_some_and(|v| v != 0) || value.float::<1>(i).is_some_and(|v| v[0] != 0.)
}

fn attributes(owner: Handle, raw: Value<'_>, path: &str, count: usize, local_to_object: DMat4, styles: &[i64]) -> Result<Vec<Geometry>> {
    if count == 0 { return Ok(Vec::new()); }
    let search = |names: &[&str]| gp::attributes(raw, path).find(|a| names.contains(&a.name));
    let position = search(&["position"]).ok_or_else(|| ShimError::missing("position attribute"))?;
    let selection = search(&[".selection"]);
    let hidden = search(&[".hide", ".hide_vert", ".hide_point", ".hide_curve"]);
    let handles = [search(&["handle_left"]), search(&["handle_right"])];
    let curve_type = search(&["curve_type"]);
    let material = search(&["material_index"]);
    let per_curve = [selection, hidden].into_iter().flatten().any(|attr| attr.domain != 0)
        || handles.iter().any(Option::is_some) || !styles.is_empty();
    let offsets = if per_curve { gp::offsets(raw).ok_or_else(|| ShimError::invalid("curve offsets"))? } else { Vec::new() };
    let mut groups = Vec::new();
    for (column, handles_select, handle) in [(Some(position), None, false),
        (handles[0], search(&[".selection_handle_left"]), true), (handles[1], search(&[".selection_handle_right"]), true)] {
        let Some(column) = column else { continue; };
        if column.single() { return Err(ShimError::unsupported("single-valued position attribute")); }
        let payload = if column.record.ty() == "CustomDataLayer" { column.record.ptr("data") }
            else { column.data().map_or(0, |value| value.ptr("data")) };
        if payload == 0 { return Err(ShimError::missing("position attribute payload")); }
        let mut curve = 0;
        let points = (0..count).map(|i| {
            if per_curve {
                while offsets.get(curve + 1).is_some_and(|&next| next <= i) { curve += 1; }
            }
            let test = |attr: gp::Attribute<'_>| attribute_row(attr, if attr.domain == 0 { i } else { curve });
            let position = column.float(i).ok_or_else(|| ShimError::invalid("truncated position attribute"))?;
            let knot = selection.is_none_or(test);
            let mat = material.and_then(|a| a.int(curve)).unwrap_or(0).max(0) as usize;
            let locked = styles.get(mat).is_some_and(|flag| flag & 6 != 0);
            let hidden = locked || hidden.is_some_and(test) || handle && curve_type.and_then(|a| a.int(curve)) != Some(2);
            let selected = knot || handle && handles_select.is_none_or(test);
            Ok(GeometryPoint { position, selected, hidden, center: !handle || !knot })
        }).collect::<Result<Vec<_>>>()?;
        groups.push(Geometry { points, local_to_object, storage: Storage::Attribute { owner, payload, handle } });
    }
    Ok(groups)
}

/// Shortest distances along one curve from its zero-distance points.
fn relax_curve(positions: &[DVec3], distances: &mut [f64], cyclic: bool) {
    let n = positions.len();
    let passes = if cyclic { 2 } else { 1 };
    for _ in 0..passes {
        for i in 0..n {
            if i == 0 && !cyclic { continue; }
            let previous = (i + n - 1) % n;
            distances[i] = distances[i].min(distances[previous] + positions[i].distance(positions[previous]));
        }
        for i in (0..n).rev() {
            if i + 1 == n && !cyclic { continue; }
            let next = (i + 1) % n;
            distances[i] = distances[i].min(distances[next] + positions[i].distance(positions[next]));
        }
    }
}

impl NativeEngine {
    /// Distances along each curve from its selected points (`T_PROP_CONNECTED`), one row per
    /// group and infinite on a curve without selection. `None` for geometry whose points are not
    /// joined into curves. `spaces` maps each group's positions into the measuring space of
    /// legacy curves; new curves are measured in their own space.
    pub fn transform_connected_distances(&self, groups: &[&Geometry], spaces: &[DMat3]) -> Result<Vec<Option<Vec<f64>>>> {
        let mut out: Vec<Option<Vec<f64>>> = vec![None; groups.len()];
        let at = |p: [f32; 3]| DVec3::from_array(p.map(f64::from));
        let mut done = 0;
        while done < groups.len() {
            let first = done;
            match &groups[first].storage {
                Storage::Spline { spline, bezier, .. } => {
                    let group = groups[first];
                    let rows: Vec<_> = (0..group.points.len()).filter(|&i| !group.points[i].hidden).collect();
                    let positions: Vec<_> = rows.iter()
                        .map(|&i| spaces[first] * at(group.points[if *bezier { group.center_source(i).unwrap_or(i) } else { i }].position))
                        .collect();
                    let mut distances: Vec<_> = rows.iter()
                        .map(|&i| if group.points[i].selected { 0. } else { f64::INFINITY }).collect();
                    relax_curve(&positions, &mut distances, spline.flags[0] & 1 != 0);
                    let mut row = vec![f64::INFINITY; group.points.len()];
                    for (i, d) in rows.into_iter().zip(distances) { row[i] = d; }
                    out[first] = Some(row);
                    done += 1;
                }
                Storage::Attribute { owner, .. } => {
                    let owner = *owner;
                    while done < groups.len() && matches!(&groups[done].storage, Storage::Attribute { owner: o, .. } if *o == owner) {
                        done += 1;
                    }
                    let raw = self.value(owner)?;
                    let Some(offsets) = gp::offsets(raw) else { continue; };
                    let cyclic = gp::attributes(raw, gp::GEOMETRY).find(|a| a.name == "cyclic");
                    let kind = gp::attributes(raw, gp::GEOMETRY).find(|a| a.name == "curve_type");
                    let set = &groups[first..done];
                    for (slot, group) in out[first..done].iter_mut().zip(set) {
                        *slot = Some(vec![f64::INFINITY; group.points.len()]);
                    }
                    for (curve, range) in offsets.windows(2).enumerate() {
                        // Handle columns follow the position column and only join Bezier curves.
                        let bezier = set.len() == 3 && kind.and_then(|a| a.int(curve)) == Some(2);
                        let columns: &[usize] = if bezier { &[1, 0, 2] } else { &[0] };
                        let rows: Vec<_> = (range[0]..range[1]).flat_map(|i| columns.iter().map(move |&c| (c, i)))
                            .filter(|&(c, i)| set[c].points.get(i).is_some_and(|p| !p.hidden)).collect();
                        let positions: Vec<_> = rows.iter().map(|&(c, i)| at(set[c].points[i].position)).collect();
                        let mut distances: Vec<_> = rows.iter()
                            .map(|&(c, i)| if set[c].points[i].selected { 0. } else { f64::INFINITY }).collect();
                        relax_curve(&positions, &mut distances, cyclic.is_some_and(|a| attribute_row(a, curve)));
                        for ((c, i), d) in rows.into_iter().zip(distances) {
                            if let Some(row) = &mut out[first + c] { row[i] = d; }
                        }
                    }
                }
                _ => done += 1,
            }
        }
        Ok(out)
    }

    pub fn transform_bbone_width(&mut self, object: Handle, world: DMat3, change: super::Affine, basis: DMat3) -> Result<bool> {
        let Some(data) = self.ptr(object, "data")? else { return Ok(false); };
        if self.value(data)?.ty() != "bArmature" { return Ok(false); }
        let armature = change.linear(basis, 1.);
        let mut updates = Vec::new();
        for bone in self.bones(data)? {
            let v = self.value(bone)?;
            let flags = v.int("flag");
            if flags & 1 == 0 || flags & ((1 << 6) | (1 << 10) | (1 << 19)) != 0 || !self.bone_visible_in_collections(bone)? { continue; }
            let m = self.api_edit_bone_matrix(bone)?;
            let rest = world * DMat3::from_cols(m.x_axis.truncate().as_dvec3(), m.y_axis.truncate().as_dvec3(), m.z_axis.truncate().as_dvec3());
            let scale = rest.inverse() * armature * rest;
            updates.push((bone, [
                v.float("xwidth") * scale.x_axis.length() as f32,
                v.float("zwidth") * scale.z_axis.length() as f32,
            ]));
        }
        if updates.is_empty() { return Ok(false); }
        for &(h, _) in &updates { self.writable(h)?; }
        self.edit(|edit| {
            for (bone, [x, z]) in updates {
                edit.floats(bone.key, "xwidth", &[x])?;
                edit.floats(bone.key, "zwidth", &[z])?;
            }
            Ok(())
        })?;
        Ok(true)
    }

    pub fn transform_mask_feather(&mut self, spline: Handle, points: &[(usize, f32)]) -> Result<()> {
        if points.is_empty() { return Ok(()); }
        self.writable(spline)?;
        let raw = self.value(spline)?;
        let storage = Key::data(spline.owner(), raw.ptr("points"));
        let count = raw.int("tot_point").max(0) as usize;
        self.edit(|edit| {
            let dna = edit.file.dna();
            let point = dna.find("MaskSplinePoint").ok_or_else(|| ShimError::missing("MaskSplinePoint schema"))?;
            let bez = dna.find("BezTriple").ok_or_else(|| ShimError::missing("BezTriple schema"))?;
            let stride = dna.structure(point).ok_or_else(|| ShimError::missing("MaskSplinePoint schema"))?.size;
            let offset = dna.field(point, "bezt").ok_or_else(|| ShimError::missing("mask control point"))?.offset
                + dna.field(bez, "weight").ok_or_else(|| ShimError::missing("mask feather weight"))?.offset;
            let endian = edit.file.header().endian;
            let bytes = edit.bytes_mut(storage)?;
            for &(i, weight) in points {
                if i >= count || !weight.is_finite() { return Err(ShimError::value("invalid mask feather row")); }
                put_f32(bytes, i * stride + offset, weight, endian)?;
            }
            Ok(())
        })
    }

    pub fn transform_bone_scalar(&mut self, object: Handle, mode: &str, factor: f32) -> Result<bool> {
        let Some(armature) = self.ptr(object, "data")? else { return Ok(false); };
        let raw = self.value(armature)?;
        if raw.ty() != "bArmature" { return Ok(false); }
        let mirror = raw.int("flag") & (1 << 8) != 0;
        let roll = mode == "BONE_ROLL";
        let pose = self.value(object)?.int("mode") == 64;
        if pose && mode != "BONE_ENVELOPE_DIST" { return Ok(false); }
        if mirror && !pose { return Err(ShimError::unsupported("mirrored armature scalar transform")); }
        let fields: &[(&str, i64)] = match mode {
            "BONE_ENVELOPE" => &[("rad_head", 2), ("rad_tail", 4)],
            "BONE_ENVELOPE_DIST" => &[("dist", 1)],
            "BONE_ROLL" => &[("roll", 1)],
            _ => return Err(ShimError::invalid("unknown bone scalar transform")),
        };
        let mut rows = Vec::new();
        let bones = if pose { self.selected_pose_rest_bones(object, armature)? } else { self.bones(armature)? };
        for bone in bones {
            let raw = self.value(bone)?;
            // Pose selection was resolved from the channels above.
            let flags = if pose { 1 } else { raw.int("flag") };
            if !pose && (flags & ((1 << 6) | (1 << 10) | (1 << 19)) != 0 || !self.bone_visible_in_collections(bone)?) { continue; }
            for &(field, selection) in fields {
                if flags & selection == 0 { continue; }
                let previous = raw.float(field);
                let value = if roll { previous - factor } else if previous == 0. { factor } else { previous * factor };
                rows.push((bone, field, previous, value));
            }
        }
        if rows.is_empty() { return Ok(false); }
        for &(bone, _, _, _) in &rows { self.writable(bone)?; }
        if rows.iter().any(|r| r.2 != r.3) {
            self.edit(|edit| {
                for (bone, field, previous, value) in rows {
                    if previous != value { edit.floats(bone.key, field, &[value])?; }
                }
                Ok(())
            })?;
        }
        Ok(true)
    }

    /// Collect native edit geometry. Object/space selection, pivots, and writeback timing
    /// are supplied by the editor that owns the transform.
    pub fn transform_geometry(&self, object: Handle, scene: Handle) -> Result<Vec<Geometry>> {
        let Some(data) = self.ptr(object, "data")? else { return Ok(Vec::new()); };
        let raw = self.value(data)?;
        let local_to_object = DMat4::IDENTITY;
        match raw.ty() {
            "Curve" => self.collection_items(data, "splines")?.into_iter().map(|handle| {
                let spline = self.legacy_edit_spline(handle)?;
                let bezier = spline.kind == 1;
                let mut points = Vec::with_capacity(spline.points.len() * if bezier { 3 } else { 1 });
                for p in &spline.points {
                    if bezier {
                        let tied = p.selection[1] && p.handle_types.iter().all(|typ| matches!(typ, 1 | 3));
                        points.extend([p.handles[0], p.co, p.handles[1]].into_iter().enumerate().map(|(i, co)| {
                            GeometryPoint { position: co.to_array(), selected: p.selection[i] || tied, hidden: p.hidden, center: i == 1 || !p.selection[1] }
                        }));
                    } else { points.push(GeometryPoint { hidden: p.hidden, ..point(p.co.to_array(), p.selection[0]) }); }
                }
                Ok(Geometry { points, local_to_object, storage: Storage::Spline { data, handle, spline, bezier, retyped: false } })
            }).collect(),
            "Lattice" => {
                let count = ["pntsu", "pntsv", "pntsw"].into_iter().map(|k| raw.int(k).max(0) as usize).product::<usize>();
                let points = raw.array("def").take(count).map(|v| GeometryPoint { hidden: v.int("hide") != 0, ..point(v.floats("vec"), v.int("f1") & 1 != 0) }).collect::<Vec<_>>();
                if points.len() != count { return Err(ShimError::invalid("truncated lattice points")); }
                Ok(vec![Geometry { points, local_to_object, storage: Storage::Lattice(data) }])
            }
            "MetaBall" => {
                let elements: Vec<_> = raw.list("elems").collect();
                let points = elements.iter().map(|v| GeometryPoint { hidden: v.int("flag") & 8 != 0, ..point([v.float("x"), v.float("y"), v.float("z")], v.int("flag") & 1 != 0) }).collect();
                let handles = elements.into_iter().map(|v| self.handle(Key::data(data.old(), v.old()))).collect::<Result<Vec<_>>>()?;
                Ok(vec![Geometry { points, local_to_object, storage: Storage::Meta(handles) }])
            }
            "bArmature" => {
                let mut handles = Vec::new();
                let mut points = Vec::new();
                for bone in self.bones(data)? {
                    let v = self.value(bone)?;
                    let flag = v.int("flag");
                    if flag & ((1 << 10) | (1 << 19)) != 0 || !self.bone_visible_in_collections(bone)? { continue; }
                    let (head, tail, roll, _, connected, parent) = self.edit_bone_info(bone)?;
                    let shared = connected && parent.is_some_and(|p| self.value(p).is_ok_and(|r| r.int("flag") & 4 != 0));
                    points.push(GeometryPoint { center: !shared, ..point(head, flag & 3 != 0 || shared) });
                    points.push(point(tail, flag & 5 != 0));
                    handles.push((bone, roll));
                }
                Ok(vec![Geometry { points, local_to_object, storage: Storage::Bones(handles) }])
            }
            "PointCloud" => attributes(data, raw, "attribute_storage", self.pointcloud_point_count(data)?, local_to_object, &[]),
            "Curves" => attributes(data, raw, gp::GEOMETRY, self.curves_point_count(data)?, local_to_object, &[]),
            "GreasePencil" => {
                let styles = self.material_slots(object)?.into_iter().map(|m| {
                    m.map_or(Ok(0), |h| Ok(self.value(h)?.follow("gp_style").map_or(0, |s| s.int("flag"))))
                }).collect::<Result<Vec<_>>>()?;
                let mut groups = Vec::new();
                for (layer, drawing) in self.gp_edit_drawings(data, scene, "EDIT")? {
                    let drawing_record = self.value(drawing)?;
                    let count = gp::counts(drawing_record).map_or(0, |(n, _)| n);
                    let matrix = crate::dom::render::grease_pencil::record_transform(self.value(layer)?, "translation", "rotation", "scale");
                    let matrix = DMat4::from_cols_array(&matrix.to_cols_array().map(f64::from));
                    groups.extend(attributes(drawing, drawing_record, gp::GEOMETRY, count, matrix, &styles)?);
                }
                Ok(groups)
            }
            _ => Ok(Vec::new()),
        }
    }

    /// `positions` supplies only the points changed by the transform.
    pub fn write_transform_geometry(&mut self, data: Geometry, positions: &[Option<[f32; 3]>], linear: Option<(DMat3, super::Affine, bool)>) -> Result<()> {
        if positions.len() != data.points.len() { return Err(ShimError::invalid("transform geometry point count")); }
        let transform_frames = linear.is_some_and(|(m, _, _)| m != DMat3::IDENTITY) && matches!(&data.storage, Storage::Meta(_) | Storage::Bones(_));
        let retyped = matches!(data.storage, Storage::Spline { retyped: true, .. });
        if !transform_frames && !retyped && positions.iter().all(Option::is_none) { return Ok(()); }
        match data.storage {
            Storage::Spline { data, handle, mut spline, bezier, .. } => {
                if bezier {
                    for (point, positions) in spline.points.iter_mut().zip(positions.chunks_exact(3)) {
                        if let Some(co) = positions[0] { point.handles[0] = Vec3::from_array(co); }
                        if let Some(co) = positions[1] { point.co = Vec3::from_array(co); }
                        if let Some(co) = positions[2] { point.handles[1] = Vec3::from_array(co); }
                    }
                } else {
                    for (point, co) in spline.points.iter_mut().zip(positions) {
                        if let Some(co) = co { point.co = Vec3::from_array(*co); }
                    }
                }
                self.legacy_write_edit_spline(data, Some(handle), &spline, bezier).map(|_| ())
            }
            Storage::Lattice(lattice) => {
                let points: Vec<_> = positions.iter().zip(data.points).map(|(&next, old)| (next, old.selected)).collect();
                self.lattice_write_edit_points(lattice, &points)
            }
            Storage::Attribute { owner, payload, .. } => {
                self.writable(owner)?;
                self.edit(|edit| {
                    let endian = edit.file.header().endian;
                    let bytes = edit.bytes_mut(Key::data(owner.owner(), payload))?;
                    for (i, next) in positions.iter().enumerate() {
                        if let Some(co) = next {
                            for (axis, value) in co.iter().copied().enumerate() { put_f32(bytes, i * 12 + axis * 4, value, endian)?; }
                        }
                    }
                    Ok(())
                })
            }
            Storage::Meta(handles) => {
                for &handle in &handles { self.writable(handle)?; }
                self.edit(|edit| {
                    for (i, (&handle, next)) in handles.iter().zip(positions).enumerate() {
                        if let Some(co) = next {
                            for (field, value) in ["x", "y", "z"].into_iter().zip(co) { edit.floats(handle.key, field, &[*value])?; }
                        }
                        let p = data.points[i];
                        if p.hidden || !p.selected || !transform_frames { continue; }
                        let (matrix, change, constrained) = linear.unwrap();
                        let value = edit.value(handle.key)?;
                        match change {
                            super::Affine::Rotate(..) => {
                                let [w, x, y, z] = value.floats::<4>("quat").map(f64::from);
                                let q = DQuat::from_xyzw(x, y, z, w).normalize();
                                let mut axis = DMat3::from_cols(matrix.x_axis.normalize(), matrix.y_axis.normalize(), matrix.z_axis.normalize());
                                if axis.determinant() < 0. { axis = -axis; }
                                let q = (DQuat::from_mat3(&axis) * q).normalize();
                                edit.floats(handle.key, "quat", &[q.w as f32,q.x as f32,q.y as f32,q.z as f32])?;
                            }
                            super::Affine::Scale(..) => {
                                if constrained {
                                    let values = ["expx", "expy", "expz"].map(|k| value.float(k));
                                    for (i, field) in ["expx", "expy", "expz"].into_iter().enumerate() {
                                        edit.floats(handle.key, field, &[values[i] * matrix.col(i).length() as f32])?;
                                    }
                                } else {
                                    let field = if value.int("flag") & 16 != 0 { "rad" } else { "s" };
                                    let v = value.float(field) * matrix.x_axis.length() as f32;
                                    edit.floats(handle.key, field, &[v])?;
                                }
                            }
                            super::Affine::Move(_) => (),
                        }
                    }
                    Ok(())
                })
            }
            Storage::Bones(handles) => {
                for (i, (handle, roll)) in handles.into_iter().enumerate() {
                    let a = data.points[2 * i];
                    let b = data.points[2 * i + 1];
                    if positions[2 * i].is_none() && positions[2 * i + 1].is_none() && !(transform_frames && (a.selected || b.selected)) { continue; }
                    let head = positions[2 * i].unwrap_or(a.position);
                    let tail = positions[2 * i + 1].unwrap_or(b.position);
                    let mut next_roll = roll;
                    if let Some((matrix, super::Affine::Rotate(..), _)) = linear {
                        let direction = Vec3::from_array(tail) - Vec3::from_array(head);
                        if direction != Vec3::ZERO {
                            let basis = self.api_edit_bone_matrix(handle)?;
                            let m = glam::Mat3::from_mat4(basis);
                            let transformed = matrix.as_mat3() * m;
                            next_roll = crate::dom::apimesh::api_axis_roll(transformed, Some(direction)).1;
                        }
                    }
                    self.set_edit_bone_geometry(handle, head, tail, next_roll)?;
                }
                Ok(())
            }
        }
    }
}
