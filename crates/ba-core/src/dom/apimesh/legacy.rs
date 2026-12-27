use super::*;
use ba_blend::{Endian, Value as Record};
use glam::{Mat3, Quat};
use serde_json::{Value, json};

impl NativeEngine {
    fn legacy_skin_data(&self,object:Handle)->Result<Option<(Handle,Key,usize)>> {
        let mesh=self.value(object)?.follow("data").filter(|v|v.ty()=="Mesh")
            .ok_or_else(||ShimError::value("expected a mesh object"))?;
        let Some(layer)=mesh.array("vert_data.layers").chain(mesh.array("vdata.layers"))
            .find(|layer|layer.int("type")==36) else{return Ok(None);};
        let addr=layer.ptr("data");
        if addr==0 {return Ok(None);}
        let mesh=self.handle(Key::id(mesh.old()))?;
        let count=self.mesh_attribute_domain_count(mesh,crate::dom::MeshAttributeDomain::Point)?;
        Ok(Some((mesh,Key::data(mesh.old(),addr),count)))
    }

    /// Blender writes Skin modifier properties as MVertSkin even in current .blend files.
    pub fn edit_legacy_skin_vertices(
        &mut self, object: Handle, mut update: impl FnMut(usize, &mut [f32; 2], &mut u32),
    ) -> Result<bool> {
        let Some((mesh,key,count))=self.legacy_skin_data(object)? else{return Ok(false);};
        self.writable(mesh)?;
        self.edit(|edit| {
            let (stride, radius, _) = field_layout(edit.file, "MVertSkin", "radius")?;
            let (_, flag, _) = field_layout(edit.file, "MVertSkin", "flag")?;
            let endian = edit.file.header().endian;
            let data = edit.bytes_mut(key)?;
            if count > data.len() / stride { return Err(ShimError::invalid("truncated skin vertex data")); }
            for (i, row) in data.chunks_exact_mut(stride).take(count).enumerate() {
                let mut radii = [f32_at(row, radius, endian), f32_at(row, radius + 4, endian)];
                let mut flags = endian.u32(row[flag..flag + 4].try_into().unwrap());
                update(i, &mut radii, &mut flags);
                put_f32(row, radius, radii[0], endian);
                put_f32(row, radius + 4, radii[1], endian);
                row[flag..flag + 4].copy_from_slice(&match endian {
                    Endian::Little => flags.to_le_bytes(),
                    Endian::Big => flags.to_be_bytes(),
                });
            }
            Ok(true)
        })
    }

    /// Transform only the radius rows selected by the edit, leaving skin flags untouched.
    pub fn transform_legacy_skin_radii(
        &mut self,object:Handle,updates:&[(usize,[f32;2])],
        copies:impl Iterator<Item=(usize,usize)>,
    )->Result<bool> {
        let Some((mesh,key,count))=self.legacy_skin_data(object)? else{return Ok(false);};
        self.writable(mesh)?;
        self.edit(|edit| {
            let (stride,radius,_)=field_layout(edit.file,"MVertSkin","radius")?;
            let endian=edit.file.header().endian;
            let data=edit.bytes_mut(key)?;
            if count>data.len()/stride {return Err(ShimError::invalid("truncated skin vertex data"));}
            for &(i,factors) in updates {
                let a=i*stride+radius;
                for (c,f) in factors.into_iter().enumerate() {
                    let at=a+4*c;
                    let value=f32_at(data,at,endian)*f;
                    put_f32(data,at,value,endian);
                }
            }
            let copies=copies.map(|(dst,src)|{
                let a=src*stride+radius;
                (dst,< [u8;8] >::try_from(&data[a..a+8]).unwrap())
            }).collect::<Vec<_>>();
            for (dst,bytes) in copies {
                let a=dst*stride+radius;
                data[a..a+8].copy_from_slice(&bytes);
            }
            Ok(true)
        })
    }
}

fn f32_at(bytes: &[u8], offset: usize, endian: Endian) -> f32 {
    f32::from_bits(endian.u32(bytes[offset..offset + 4].try_into().unwrap()))
}

fn put_f32(bytes: &mut [u8], offset: usize, value: f32, endian: Endian) {
    bytes[offset..offset + 4].copy_from_slice(&match endian {
        Endian::Little => value.to_le_bytes(),
        Endian::Big => value.to_be_bytes(),
    });
}

fn transform_point(bytes: &mut [u8], offset: usize, matrix: Mat4, endian: Endian) {
    let value = Vec3::from_array(std::array::from_fn(|i| {
        f32_at(bytes, offset + 4 * i, endian)
    }));
    for (i, v) in matrix
        .transform_point3(value)
        .to_array()
        .into_iter()
        .enumerate()
    {
        put_f32(bytes, offset + 4 * i, v, endian);
    }
}

fn field_layout(doc: &ba_blend::Blend<'_>, ty: &str, field: &str) -> Result<(usize, usize, usize)> {
    let dna = doc.dna();
    let type_index = dna.find(ty).ok_or_else(|| ShimError::missing(ty))?;
    let stride = dna
        .structure(type_index)
        .ok_or_else(|| ShimError::missing(ty))?
        .size;
    let f = dna
        .field(type_index, field)
        .ok_or_else(|| ShimError::missing(field))?;
    Ok((stride, f.offset, f.size))
}

fn curve_rows(curve: Record<'_>) -> Vec<(u64, bool, usize)> {
    curve
        .list("nurb")
        .map(|spline| {
            let bezier = spline.int("type") == 1;
            let (field, v) = if bezier {
                ("bezt", 1)
            } else {
                ("bp", spline.int("pntsv").max(0) as usize)
            };
            let count = (spline.int("pntsu").max(0) as usize).saturating_mul(v);
            (spline.ptr(field), bezier, count)
        })
        .collect()
}

pub(in crate::dom) fn curve_texspace(v: Record<'_>) -> ([f32; 3], [f32; 3]) {
    if v.int("texflag") & 1 == 0 || v.int("texflag") & 2 != 0 {
        return (v.floats("loc"), v.floats("size"));
    }
    let (mut min, mut max) = (Vec3::splat(f32::MAX), Vec3::splat(-f32::MAX));
    for spline in v.list("nurb") {
        let bezier = spline.int("type") == 1;
        let array = if bezier { "bezt" } else { "bp" };
        let count = (spline.int("pntsu").max(0) as usize).saturating_mul(if bezier {
            1
        } else {
            spline.int("pntsv").max(0) as usize
        });
        for point in spline.array(array).take(count) {
            let xyz = point.floats::<9>("vec");
            let offset = if bezier { 3 } else { 0 };
            let p = Vec3::new(xyz[offset], xyz[offset + 1], xyz[offset + 2]);
            let r = Vec3::splat(point.float("radius"));
            min = min.min(p - r).min(p + r);
            max = max.max(p - r).max(p + r);
            if bezier {
                let a = Vec3::new(xyz[0], xyz[1], xyz[2]);
                let b = Vec3::new(xyz[6], xyz[7], xyz[8]);
                min = min.min(a).min(b);
                max = max.max(a).max(b);
            }
        }
    }
    if v.int("type") == 4
        && min.x > max.x
        && let Some(splines) = ba_blend::font::text_splines(v, None)
    {
        for p in splines.iter().flatten().flat_map(|p| p.vectors) {
            let p = Vec3::from_array(p);
            min = min.min(p);
            max = max.max(p);
        }
    }
    if min.x > max.x {
        min = Vec3::splat(-f32::MAX);
        max = min;
    }
    let size = ((max - min) * 0.5)
        .to_array()
        .map(|s| if s == 0. { 1. } else { s.max(1e-5) });
    (((max + min) * 0.5).to_array(), size)
}

impl NativeEngine {
    /// Apply an origin correction to the explicitly stored positions and handles.
    pub fn api_origin_attribute_transform(&mut self,h:Handle,matrix:Mat4)->Result<()> {
        self.writable(h)?;
        let value=self.value(h)?;
        let mut columns=Vec::new();
        let mut add=|v:Record<'_>,field:&str,handles:bool| {
            for layer in v.array(field) {
                let name=layer.string("name");
                if layer.int("data_type")!=7
                    ||!(name=="position"||handles&&matches!(name,"handle_left"|"handle_right")) {continue;}
                if let Some(storage)=layer.follow("data")&&storage.ptr("data")!=0 {
                    columns.push(Key::data(h.owner(),storage.ptr("data")));
                }
            }
        };
        match value.ty() {
            "Curves"=>add(value,"geometry.attribute_storage.dna_attributes",true),
            "PointCloud"=>add(value,"attribute_storage.dna_attributes",false),
            "GreasePencil"=>{
                for drawing in value.pointers("drawing_array").filter_map(|p|value.get(p))
                    .filter(|d|d.ty()==ba_blend::grease_pencil::DRAWING)
                {
                    add(drawing,"geometry.attribute_storage.dna_attributes",true);
                }
            }
            _=>return Err(ShimError::value("data does not use point-position attributes")),
        }
        if columns.is_empty() {return Ok(());}
        columns.sort_unstable_by_key(|key| key.old);
        columns.dedup();
        let endian=value.header().endian;
        self.edit(|e| {
            for column in columns {
                for row in e.bytes_mut(column)?.chunks_exact_mut(12) {
                    transform_point(row,0,matrix,endian);
                }
            }
            Ok(())
        })
    }
}

impl NativeEngine {
    pub fn api_legacy_transform(
        &mut self,
        h: Handle,
        matrix: Mat4,
        shape_keys: bool,
    ) -> Result<()> {
        self.writable(h)?;
        if !matrix.is_finite() {
            return Err(ShimError::value("matrix must be finite"));
        }
        let v = self.value(h)?;
        let scale = matrix
            .transform_vector3(Vec3::splat(1. / 3.0f32.sqrt()))
            .length();
        let endian = v.header().endian;
        match v.ty() {
            "MetaBall" => {
                let (_, _, _, rotation, _) =
                    super::super::properties::decompose_matrix(&matrix, 1)?;
                let elems: Vec<_> = v
                    .list("elems")
                    .map(|m| {
                        let pos = matrix.transform_point3(Vec3::new(
                            m.float("x"),
                            m.float("y"),
                            m.float("z"),
                        ));
                        let [w, x, y, z] = m.floats::<4>("quat");
                        let rotation = rotation * Quat::from_xyzw(x, y, z, w);
                        let dimension_scale = if m.int("type") == 6 {
                            scale.sqrt()
                        } else {
                            scale
                        };
                        (
                            Key::data(h.owner(), m.old()),
                            pos,
                            rotation,
                            m.float("rad") * scale,
                            [m.float("expx"), m.float("expy"), m.float("expz")]
                                .map(|s| s * dimension_scale),
                        )
                    })
                    .collect();
                self.edit(|edit| {
                    for (key, pos, rot, radius, size) in elems {
                        for (axis, value) in ["x", "y", "z"].into_iter().zip(pos.to_array()) {
                            edit.floats(key, axis, &[value])?;
                        }
                        edit.floats(key, "quat", &[rot.w, rot.x, rot.y, rot.z])?;
                        edit.floats(key, "rad", &[radius])?;
                        for (axis, value) in ["expx", "expy", "expz"].into_iter().zip(size) {
                            edit.floats(key, axis, &[value])?;
                        }
                    }
                    Ok(())
                })
            }
            "Curve" | "Lattice" => {
                let curve = v.ty() == "Curve";
                let rows = if curve {
                    curve_rows(v)
                } else {
                    let count =
                        ["pntsu", "pntsv", "pntsw"]
                            .into_iter()
                            .try_fold(1usize, |n, field| {
                                n.checked_mul(v.int(field).max(0) as usize)
                                    .ok_or_else(|| ShimError::range("lattice point count"))
                            })?;
                    vec![(v.ptr("def"), false, count)]
                };
                let keys: Vec<_> = if shape_keys {
                    v.follow("key")
                        .into_iter()
                        .flat_map(|k| k.list("block"))
                        .map(|k| (k.ptr("data"), k.int("totelem").max(0) as usize))
                        .collect()
                } else {
                    Vec::new()
                };
                let basis = Mat3::from_mat4(matrix);
                let norm = basis.x_axis.length_squared();
                let uniform = [
                    basis.y_axis,
                    basis.z_axis,
                    basis.row(0),
                    basis.row(1),
                    basis.row(2),
                ]
                .iter()
                .all(|axis| (axis.length_squared() - norm).abs() <= 1e-7);
                let bezier_splines: Vec<_> = if curve {
                    v.list("nurb")
                        .filter(|spline| spline.int("type") == 1)
                        .map(|spline| Key::data(h.owner(), spline.old()))
                        .collect()
                } else {
                    Vec::new()
                };
                self.edit(|e| {
                    for &(old, bezier, count) in &rows {
                        if count == 0 {
                            continue;
                        }
                        let ty = if bezier { "BezTriple" } else { "BPoint" };
                        let (stride, vec_offset, _) = field_layout(e.file, ty, "vec")?;
                        let (_, rad_offset, _) = field_layout(e.file, ty, "radius")?;
                        let handles = if bezier && !uniform {
                            Some([
                                field_layout(e.file, ty, "h1")?.1,
                                field_layout(e.file, ty, "h2")?.1,
                            ])
                        } else {
                            None
                        };
                        let data = e.bytes_mut(Key::data(h.owner(), old))?;
                        if count > data.len() / stride {
                            return Err(ShimError::invalid("truncated legacy curve points"));
                        }
                        for row in data.chunks_exact_mut(stride).take(count) {
                            let n = if bezier { 3 } else { 1 };
                            for i in 0..n {
                                transform_point(row, vec_offset + i * 12, matrix, endian);
                            }
                            if curve {
                                let radius = f32_at(row, rad_offset, endian) * scale;
                                put_f32(row, rad_offset, radius, endian);
                            }
                            if let Some([a, b]) = handles
                                && (matches!(row[a], 1 | 4) || matches!(row[b], 1 | 4))
                            {
                                row[a] = 3;
                                row[b] = 3;
                            }
                        }
                    }
                    for spline in bezier_splines {
                        super::super::legacy_curves::recalc_handles(e, spline)?;
                    }
                    for (old, mut entries) in keys {
                        if entries == 0 {
                            continue;
                        }
                        let bytes = e.bytes_mut(Key::data(h.owner(), old))?;
                        if !curve {
                            if entries > bytes.len() / 12 {
                                return Err(ShimError::invalid("truncated lattice shape key"));
                            }
                            for row in bytes.chunks_exact_mut(12).take(entries) {
                                transform_point(row, 0, matrix, endian);
                            }
                            continue;
                        }
                        let mut at = 0;
                        for &(_, bezier, count) in &rows {
                            let (step, offset) = if bezier { (4, 10) } else { (2, 4) };
                            let n = count.min(entries / step);
                            entries -= n * step;
                            for _ in 0..n {
                                let row = bytes.get_mut(at..at + 12 * step).ok_or_else(|| {
                                    ShimError::invalid("truncated curve shape key")
                                })?;
                                for i in 0..if bezier { 3 } else { 1 } {
                                    transform_point(row, i * 12, matrix, endian);
                                }
                                let r = f32_at(row, offset * 4, endian);
                                put_f32(row, offset * 4, r * scale, endian);
                                at += 12 * step;
                            }
                        }
                    }
                    Ok(())
                })
            }
            _ => Err(ShimError::value("expected a Curve, MetaBall, or Lattice")),
        }
    }

    pub fn api_validate_material_indices(&mut self, h: Handle) -> Result<bool> {
        self.writable(h)?;
        let v = self.value(h)?;
        let slots = v.int("totcol").max(0);
        match v.ty() {
            "Mesh" => {
                let mut materials = self.mesh_read(h)?.material_indices;
                let limit = slots.max(1) as i32;
                let mut changed = false;
                for m in &mut materials {
                    if !(0..limit).contains(m) {
                        *m = 0;
                        changed = true;
                    }
                }
                if changed {
                    self.mesh_attribute_set(
                        h,
                        "material_index",
                        Domain::Face,
                        Type::Int,
                        MeshAttributeValues::Ints(&materials),
                    )?;
                }
                Ok(changed)
            }
            "Curve" if v.int("type") != 4 => {
                let limit = (slots - 1).max(0);
                let invalid: Vec<_> = v
                    .list("nurb")
                    .filter(|r| r.int("mat_nr") > limit)
                    .map(|r| Key::data(h.owner(), r.old()))
                    .collect();
                if invalid.is_empty() {
                    return Ok(false);
                }
                self.edit(|e| {
                    for k in invalid {
                        e.int(k, "mat_nr", 0)?;
                    }
                    Ok(())
                })?;
                Ok(true)
            }
            "Curve" => {
                let count = v.int("len_wchar").max(0) as usize;
                let (stride, offset, width) = field_layout(self.document(), "CharInfo", "mat_nr")?;
                let invalid: Vec<_> = v
                    .array("strinfo")
                    .take(count)
                    .enumerate()
                    .filter_map(|(i, row)| (row.int("mat_nr") > slots).then_some(i))
                    .collect();
                if invalid.is_empty() {
                    return Ok(false);
                }
                let key = Key::data(h.owner(), v.ptr("strinfo"));
                self.edit(|e| {
                    let bytes = e.bytes_mut(key)?;
                    for i in invalid {
                        let at = i * stride + offset;
                        bytes[at..at + width].fill(0);
                    }
                    Ok(())
                })?;
                Ok(true)
            }
            _ => Err(ShimError::value("expected a Curve or Mesh")),
        }
    }

    pub(in crate::dom) fn api_curve_set_bevel_mode(&mut self, h: Handle, mode: i64) -> Result<()> {
        self.writable(h)?;
        let v = self.value(h)?;
        let build = mode == 2 && v.ptr("bevel_profile") == 0;
        let segments = v.int("bevresol") + 1;
        if !build {
            return self.edit(|e| e.int(h.key, "bevel_mode", mode));
        }
        let (stride, x_at, _) = field_layout(self.document(), "CurveProfilePoint", "x")?;
        let (_, y_at, _) = field_layout(self.document(), "CurveProfilePoint", "y")?;
        let (_, h1, _) = field_layout(self.document(), "CurveProfilePoint", "h1")?;
        let (_, h2, _) = field_layout(self.document(), "CurveProfilePoint", "h2")?;
        let endian = v.header().endian;
        self.edit(|e| {
            e.int(h.key, "bevel_mode", mode)?;
            let profile = e.add(h.owner(), "CurveProfile", 1)?;
            let path = e.add(h.owner(), "CurveProfilePoint", 2)?;
            e.ptr(profile, "path", path.old)?;
            e.int(profile, "path_len", 2)?;
            e.int(profile, "segments_len", segments)?;
            e.int(profile, "flag", 1)?;
            for rect in ["view_rect", "clip_rect"] {
                e.floats(profile, &format!("{rect}.xmax"), &[1.])?;
                e.floats(profile, &format!("{rect}.ymax"), &[1.])?;
            }
            let bytes = e.bytes_mut(path)?;
            put_f32(bytes, x_at, 1., endian);
            put_f32(bytes, stride + y_at, 1., endian);
            for i in [h1, h2, stride + h1, stride + h2] {
                bytes[i] = 1;
            }
            e.ptr(h.key, "bevel_profile", profile.old)
        })
    }

    /// The visualization settings an object keeps for its motion path; `last` is inclusive.
    pub fn set_object_motion_path_settings(&mut self, object: Handle, display: i32, range: i32, first: i32, last: i32) -> Result<()> {
        self.writable(object)?;
        self.edit(|e| {
            e.int(object.key, "avs.path_type", display.into())?;
            e.int(object.key, "avs.path_range", range.into())?;
            e.int(object.key, "avs.path_sf", first.into())?;
            e.int(object.key, "avs.path_ef", last.into())
        })
    }

    /// Store an object's sampled world-space or camera-NDC positions as a Blender motion path.
    pub fn store_object_motion_path(&mut self, object: Handle, start: i32, samples: &[[f32; 3]], camera: bool) -> Result<()> {
        self.writable(object)?;
        let ob = self.value(object)?;
        let flags = ob.int("avs.path_bakeflag");
        let current = self.ptr(object, "motion_path")?;
        let existing = current.and_then(|h| self.value(h).ok());
        let previous_points = existing.map_or(0, |p| p.ptr("points"));
        let reuse_points = previous_points != 0 && existing.is_some_and(|p| p.int("length") == samples.len() as i64);
        let old_flags = existing.map_or(8 | i64::from(flags & 2 != 0), |path| path.int("flag"));
        let (stride, co, _) = field_layout(self.document(), "bMotionPathVert", "co")?;
        let endian = self.document().header().endian;
        let end = i64::from(start) + samples.len() as i64;
        self.edit(|e| {
            let path = match current { Some(p) => p.key, None => e.add(object.old(), "bMotionPath", 1)? };
            let points = if reuse_points { Key::data(object.old(), previous_points) } else {
                let points = e.add(object.old(), "bMotionPathVert", samples.len())?;
                e.ptr(path, "points", points.old)?;
                if previous_points != 0 { e.delete(Key::data(object.old(), previous_points))?; }
                e.int(path, "line_thickness", 2)?;
                e.floats(path, "color", &[1.0, 0.0, 0.0])?;
                e.floats(path, "color_post", &[0.1, 1.0, 0.1])?;
                points
            };
            e.int(path, "flag", (old_flags & !(1 << 4)) | (i64::from(camera) << 4))?;
            for (bytes, sample) in e.bytes_mut(points)?.chunks_exact_mut(stride).zip(samples) {
                for (i, &coordinate) in sample.iter().enumerate() { put_f32(bytes, co + 4 * i, coordinate, endian); }
            }
            e.int(path, "start_frame", start.into())?;
            e.int(path, "end_frame", end)?;
            e.int(path, "length", samples.len() as i64)?;
            e.ptr(object.key, "mpath", path.old)?;
            e.int(object.key, "avs.path_bakeflag", flags | 4)?;
            Ok(())
        })
    }

    pub fn clear_object_motion_path(&mut self, object: Handle) -> Result<()> {
        let Some(path) = self.ptr(object, "motion_path")? else { return Ok(()); };
        self.writable(object)?;
        let points = self.value(path)?.ptr("points");
        let flags = self.value(object)?.int("avs.path_bakeflag");
        self.edit(|e| {
            e.ptr(object.key, "mpath", 0)?;
            e.int(object.key, "avs.path_bakeflag", flags & !4)?;
            if points != 0 { e.delete(Key::data(object.old(), points))?; }
            e.delete(path.key)
        })
    }

    pub fn api_motion_path_len(&self, h: Handle) -> Result<usize> {
        let path = self.value(h)?;
        if path.ty() != "bMotionPath" {
            return Err(ShimError::value("expected a MotionPath"));
        }
        Ok(path.int("length").max(0) as usize)
    }

    pub fn api_motion_path_point(
        &mut self,
        h: Handle,
        i: usize,
        property: &str,
        value: Option<Value>,
    ) -> Result<Value> {
        if i >= self.api_motion_path_len(h)? {
            return Err(ShimError::range("motion path point index"));
        }
        if let Some(value) = value {
            self.writable(h)?;
            let key = Key::data(h.owner(), self.value(h)?.ptr("points"));
            self.edit(|e| {
                let row = e
                    .value(h.key)?
                    .array("points")
                    .nth(i)
                    .ok_or_else(|| ShimError::missing("motion path point"))?;
                super::super::generated_rna::write_inline(
                    e,
                    key,
                    "bMotionPathVert",
                    i,
                    "",
                    row,
                    property,
                    &value,
                )
            })?;
            return Ok(Value::Null);
        }
        let row = self
            .value(h)?
            .array("points")
            .nth(i)
            .ok_or_else(|| ShimError::missing("motion path point"))?;
        super::super::generated_rna::get(row, h.owner(), property)
            .unwrap_or_else(|| Err(ShimError::missing(property)))
    }

    pub fn api_text_format_len(&self, h: Handle, name: &str) -> Result<usize> {
        let v = self.value(h)?;
        Ok(match name {
            "text_boxes" => v.int("totbox").max(0) as usize,
            "body_format" => v.int("len_wchar").max(0) as usize,
            _ => return Err(ShimError::missing(name)),
        })
    }

    pub fn api_text_format(
        &mut self,
        h: Handle,
        name: &str,
        index: usize,
        path: &str,
        set: Option<Value>,
    ) -> Result<Value> {
        let v = self.value(h)?;
        let (ty, field, inline) = match name {
            "text_boxes" => ("TextBox", "tb", false),
            "body_format" => ("CharInfo", "strinfo", false),
            "edit_format" => ("CharInfo", "curinfo", true),
            _ => return Err(ShimError::missing(name)),
        };
        let row = if inline {
            v.field(field)
        } else if index < self.api_text_format_len(h, name)? {
            v.array(field).nth(index)
        } else {
            None
        }
        .ok_or_else(|| ShimError::missing("text format record"))?;
        if path == "material_index" && ty == "CharInfo" {
            if let Some(value) = set {
                self.writable(h)?;
                let m = value
                    .as_i64()
                    .ok_or_else(|| ShimError::value("expected integer material index"))?
                    .clamp(0, v.int("totcol").saturating_sub(1).max(0));
                let (stride, offset, width) = field_layout(self.document(), ty, "mat_nr")?;
                let at = index * stride + offset;
                let endian = v.header().endian;
                let key = Key::data(h.owner(), v.ptr(field));
                self.edit(|e| {
                    if inline {
                        e.int(h.key, "curinfo.mat_nr", m)
                    } else {
                        let dest = e
                            .bytes_mut(key)?
                            .get_mut(at..at + width)
                            .ok_or_else(|| ShimError::invalid("truncated text format"))?;
                        super::super::generated_rna::store(dest, m as u64, endian);
                        Ok(())
                    }
                })?;
                return Ok(Value::Null);
            }
            // Blender reports the stored value, -1 for text typed without a slot.
            return Ok(json!(row.int("mat_nr")));
        }
        if let Some(value) = set {
            self.writable(h)?;
            let key = if inline {
                h.key
            } else {
                Key::data(h.owner(), v.ptr(field))
            };
            self.edit(|e| {
                let owner = e.value(h.key)?;
                let row = if inline {
                    owner.field(field)
                } else {
                    owner.array(field).nth(index)
                }
                .ok_or_else(|| ShimError::missing("text format record"))?;
                super::super::generated_rna::write_inline(
                    e,
                    key,
                    if inline { "Curve" } else { ty },
                    index,
                    if inline { "curinfo" } else { "" },
                    row,
                    path,
                    &value,
                )
            })?;
            return Ok(Value::Null);
        }
        super::super::generated_rna::get(row, h.owner(), path)
            .unwrap_or_else(|| Err(ShimError::missing(path)))
    }
}
