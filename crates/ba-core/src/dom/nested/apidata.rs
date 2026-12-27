use crate::dom::{Edit, Handle, Key, NativeEngine, Result, ShimError};
use serde_json::{Value, json};

pub(crate) type TextPos = [i64; 2];

fn offset(s: &str, char_index: i64) -> usize {
    s.char_indices()
        .nth(char_index.max(0) as usize)
        .map_or(s.len(), |(i, _)| i)
}
fn clamp_index(index: i64, len: usize, negative: bool) -> usize {
    let i = if index < 0 && negative {
        (len as i64).saturating_add(index)
    } else {
        index
    };
    i.clamp(0, len.saturating_sub(1) as i64) as usize
}
fn text_position(lines: &[String], [line, ch]: TextPos, negative: bool) -> (usize, usize) {
    let row = clamp_index(line, lines.len(), negative);
    let count = lines[row].chars().count() as i64;
    let ch = if ch < 0 && negative {
        count.saturating_add(ch).saturating_add(1)
    } else {
        ch
    };
    (row, offset(&lines[row], ch))
}

pub(in crate::dom) fn paint_radius_path(paint: ba_blend::Value<'_>) -> &'static str {
    if paint.field("unified_paint_settings.unprojected_size").is_some() {
        "unified_paint_settings.unprojected_size"
    } else {
        "unified_paint_settings.unprojected_radius"
    }
}

pub(in crate::dom) fn paint_curve_visibility(name: &str) -> Option<i64> {
    Some(1 << match name {
        "show_strength_curve" => 0,
        "show_size_curve" => 1,
        "show_jitter_curve" => 2,
        "show_hardness_curve" => 3,
        "show_auto_smooth_curve" => 4,
        "show_spacing_curve" => 5,
        _ => return None,
    })
}

pub(in crate::dom) fn paint_record<'a>(
    record: ba_blend::Value<'a>,
    path: &str,
) -> Option<(ba_blend::Value<'a>, &'static str)> {
    if record.ty() == "ToolSettings" && path.starts_with("image_paint.") {
        let paint = record.field("imapaint.paint")?;
        return Some((paint, "imapaint.paint"));
    }
    Some((record.field("paint").filter(|v| v.ty() == "Paint")?, "paint"))
}

impl NativeEngine {
    pub fn apidata_orientation_use(
        &mut self, scene: Handle, index: usize, set: Option<bool>,
    ) -> Result<bool> {
        let scene_record = self.value(scene)?;
        let slots = scene_record.field("orientation_slots")
            .ok_or_else(|| ShimError::missing("transform orientation slots"))?;
        let flag = slots.at(index).and_then(|slot| slot.field("flag"))
            .ok_or_else(|| ShimError::range("transform orientation slot index"))?;
        let old = flag.int("") as u8;
        let Some(enabled) = set else { return Ok(old & 1 != 0) };
        self.writable(scene)?;
        let offset = flag.offset() - slots.offset();
        self.edit(|edit| {
            edit.field(scene.key, "orientation_slots")?[offset] = (old & !1) | u8::from(enabled);
            Ok(())
        })?;
        Ok(enabled)
    }

    pub fn apidata_paint_pointer(&self, h: Handle, path: &str) -> Result<Option<Option<Handle>>> {
        let Some((paint, _)) = paint_record(self.value(h)?, path) else {
            return Ok(None);
        };
        let name = path.strip_prefix("image_paint.").unwrap_or(path);
        let field = match name {
            "brush" | "brush_asset_reference" | "cavity_curve" | "mesh_automasking_settings" | "palette" => name,
            _ => return Ok(None),
        };
        let address = paint.ptr(field);
        Ok(Some(if address == 0 {
            None
        } else if let Some(local) = paint.local_get(address) {
            Some(self.handle(Key::data(h.owner(), local.old()))?)
        } else {
            // A brush used as an asset is not written with the file: the paint keeps its
            // address and the asset reference.
            self.handle(Key::id(address)).ok()
        }))
    }

    pub fn apidata_set_vertex_weight(
        &mut self,
        mesh: Handle,
        vertex: usize,
        index: usize,
        value: &Value,
    ) -> Result<()> {
        self.writable(mesh)?;
        let record = self.value(mesh)?;
        if record.ty() != "Mesh" {
            return Err(ShimError::invalid("expected a Mesh"));
        }
        let dvert = record
            .field("vert_data")
            .or_else(|| record.field("vdata"))
            .and_then(|data| {
                data.array("layers")
                    .take(data.int("totlayer").max(0) as usize)
                    .find(|layer| layer.int("type") == 2)
            })
            .map_or_else(|| record.ptr("dvert"), |layer| layer.ptr("data"));
        let weight = value.as_f64().filter(|n| n.is_finite())
            .ok_or_else(|| ShimError::value("expected a finite vertex weight"))?.clamp(0., 1.) as f32;
        let owner = mesh.owner();
        self.edit(|e| {
            let mesh = e.value(mesh.key)?;
            let layout = |ty, field| super::geometry::field_layout(e, ty, field);
            let (ptr, width, stride) = layout("MDeformVert", "dw")?;
            let (count, _, _) = layout("MDeformVert", "totweight")?;
            let (field, _, weight_stride) = layout("MDeformWeight", "weight")?;
            let verts = mesh.local_block_meta(dvert)
                .filter(|b| b.count > vertex && e.file.dna().structure(b.sdna).is_some_and(|s| s.name == "MDeformVert"))
                .ok_or_else(|| ShimError::missing("vertex deform weights"))?;
            let data = e.bytes(Key::data(owner, verts.old))?;
            let row = data.get(vertex * stride..(vertex + 1) * stride)
                .ok_or_else(|| ShimError::range("vertex deform record"))?;
            let little = e.file.header().endian == ba_blend::Endian::Little;
            let count = row[count..count + 4].try_into().unwrap();
            let count = if little { i32::from_le_bytes(count) } else { i32::from_be_bytes(count) };
            if index >= count.max(0) as usize {
                return Err(ShimError::range("vertex weight index"));
            }
            let mut bytes = [0; 8];
            let target = if little { &mut bytes[..width] } else { &mut bytes[8 - width..] };
            target.copy_from_slice(&row[ptr..ptr + width]);
            let address = if little { u64::from_le_bytes(bytes) } else { u64::from_be_bytes(bytes) };
            let weights = mesh.local_block_meta(address)
                .filter(|b| b.count > index && e.file.dna().structure(b.sdna).is_some_and(|s| s.name == "MDeformWeight"))
                .ok_or_else(|| ShimError::missing("vertex group weight"))?;
            let offset = index * weight_stride + field;
            let dest = e.bytes_mut(Key::data(owner, weights.old))?.get_mut(offset..offset + 4)
                .ok_or_else(|| ShimError::range("vertex weight field"))?;
            let bytes = if little { weight.to_le_bytes() } else { weight.to_be_bytes() };
            dest.copy_from_slice(&bytes);
            Ok(())
        })
    }

    pub fn apidata_text_editor_set_text(&mut self, space: Handle, text: impl Into<Option<Handle>>) -> Result<()> {
        let text = text.into();
        if self.value(space)?.ty() != "SpaceText" {
            return Err(ShimError::rna_type("expected a Text Editor space"));
        }
        let users = if let Some(text) = text {
            let id = self.value(text)?;
            if id.ty() != "Text" {
                return Err(ShimError::rna_type("text expects a Text data-block"));
            }
            let minimum = 1 + i64::from(id.int("id.flag") & 512 != 0);
            (id.int("id.us") < minimum).then_some((text.key, minimum))
        } else { None };
        self.edit(|e| {
            if let Some((key, minimum)) = users { e.int(key, "id.us", minimum)?; }
            e.ptr(space.key, "text", text.map_or(0, Handle::old))?;
            e.int(space.key, "left", 0)?;
            e.int(space.key, "top", 0)
        })
    }

    pub fn apidata_text_search_open(&mut self, area: Handle) -> Result<()> {
        let record = self.value(area)?;
        if record.ty() != "ScrArea" { return Err(ShimError::value("expected a Text Editor area")); }
        let region = record.list("regionbase").find(|r| r.int("regiontype") == 4)
            .map(|region| (region.int("flag"), Key::data(area.owner(),region.old())));
        if let Some((flags, key)) = region {
            if flags & 1 == 0 { return Ok(()); }
            return self.edit(|edit| edit.int(key,"flag",flags & !1));
        }
        let Some(header) = record.list("regionbase").find(|r| r.int("regiontype") == 1) else { return Ok(()); };
        let next = header.ptr("next");
        let header = Key::data(area.owner(),header.old());
        self.edit(|edit| {
            let panel = edit.add(area.owner(),"ARegion",1)?;
            edit.int(panel,"regiontype",4)?;
            edit.int(panel,"alignment",3)?;
            edit.ptr(panel,"prev",header.old())?;
            edit.ptr(panel,"next",next)?;
            edit.ptr(header,"next",panel.old())?;
            if next == 0 { edit.ptr(area.key,"regionbase.last",panel.old())?; }
            else { edit.ptr(Key::data(area.owner(),next),"prev",panel.old())?; }
            Ok(())
        })
    }

    pub fn apidata_text_editor_unlink(&mut self, space: Handle, text: Handle) -> Result<()> {
        if self.value(space)?.ty() != "SpaceText" || self.value(text)?.ty() != "Text" {
            return Err(ShimError::value("expected a text editor and Text data-block"));
        }
        if self.value(space)?.ptr("text") == text.old() {
            self.edit(|e| e.ptr(space.key, "text", 0))?;
        }
        self.remove_unlinking(text).map(|_| ())
    }

    pub fn apidata_text_make_internal(&mut self, h: Handle) -> Result<()> {
        let record = self.value(h)?;
        if record.ty() != "Text" {
            return Err(ShimError::value("expected Text data-block"));
        }
        let flags = record.int("flags") | 5; // TXT_ISDIRTY | TXT_ISMEM
        self.transaction(|engine| {
            engine.set_text_filepath(h, "")?;
            engine.edit(|e| e.int(h.key, "flags", flags))
        })
    }

    pub fn apidata_text_positions(&self, h: Handle) -> Result<[TextPos; 2]> {
        let v = self.value(h)?;
        let mut pairs = [[0, 0]; 2];
        for (i, field) in ["curl", "sell"].into_iter().enumerate() {
            let cursor = v.ptr(field);
            if let Some((line, row)) = v.list("lines").enumerate().find(|(_, v)| v.old() == cursor)
            {
                let n = v.int(if i == 0 { "curc" } else { "selc" }).max(0) as usize;
                let data = row.data("line").unwrap_or(&[]);
                let full_len = usize::try_from(row.int("len")).unwrap_or(0).min(data.len());
                let n = n.min(full_len);
                let chars = data[..n].iter().filter(|b| **b & 0xC0 != 0x80).count();
                pairs[i] = [line as i64, chars as i64];
            }
        }
        Ok(pairs)
    }

    pub fn apidata_text_cursor(
        &mut self,
        h: Handle,
        from: TextPos,
        to: TextPos,
        negative: bool,
    ) -> Result<()> {
        self.writable(h)?;
        let v = self.value(h)?;
        let mut lines = self.text_lines(h)?;
        if lines.is_empty() {
            lines.push(String::new());
        }
        let (line_a, ch_a) = text_position(&lines, from, negative);
        let (line_b, ch_b) = text_position(&lines, to, negative);
        let a = v.list("lines").nth(line_a).map_or(0, |v| v.old());
        let b = v.list("lines").nth(line_b).map_or(0, |v| v.old());
        self.edit(|e| {
            e.ptr(h.key, "curl", a)?;
            e.ptr(h.key, "sell", b)?;
            e.int(h.key, "curc", ch_a as i64)?;
            e.int(h.key, "selc", ch_b as i64)
        })
    }

    pub fn apidata_text_line(&mut self, h: Handle, body: Option<&str>) -> Result<String> {
        let v = self.value(h)?;
        if v.ty() != "TextLine" {
            return Err(ShimError::value("expected TextLine"));
        }
        if let Some(body) = body {
            self.writable(h)?;
            if body.contains('\0') || body.len() > i32::MAX as usize {
                return Err(ShimError::value("invalid TextLine body"));
            }
            let old = [v.ptr("line"), v.ptr("format")];
            self.edit(|e| {
                let mut data = body.as_bytes().to_vec();
                data.push(0);
                let new = e.raw(h.owner(), &data)?;
                e.ptr(h.key, "line", new.old)?;
                e.int(h.key, "len", body.len() as i64)?;
                e.ptr(h.key, "format", 0)?;
                for addr in old.into_iter().filter(|&v| v != 0) {
                    e.delete(Key::data(h.owner(), addr))?;
                }
                Ok(())
            })?;
            return Ok(String::new());
        }
        let raw = v.data("line").unwrap_or(&[]);
        let len = usize::try_from(v.int("len")).unwrap_or(0);
        let data = if len == 0 {
            &[]
        } else {
            raw.get(..len)
                .ok_or_else(|| ShimError::invalid("truncated TextLine body"))?
        };
        String::from_utf8(data.to_vec()).map_err(|e| ShimError::invalid(e.to_string()))
    }

    pub fn apidata_text_region(
        &mut self,
        h: Handle,
        range: Option<[TextPos; 2]>,
        replacement: Option<&str>,
        write: bool,
    ) -> Result<String> {
        let mut lines = self.text_lines(h)?;
        if lines.is_empty() {
            lines.push(String::new());
        }
        if let Some([start, end]) = range.filter(|_| replacement.is_none()) {
            self.apidata_text_cursor(h, start, end, true)?;
        }
        let [start, end] = match range {
            Some(range) => range,
            None => self.apidata_text_positions(h)?,
        };
        let mut a = text_position(&lines, start, true);
        let mut b = text_position(&lines, end, true);
        if a > b {
            std::mem::swap(&mut a, &mut b);
        }
        let ((i, a), (j, b)) = (a, b);
        if let Some(body) = replacement {
            let prefix = &lines[i][..a];
            let suffix = &lines[j][b..];
            let new = format!("{prefix}{body}{suffix}");
            let rows = new.split('\n').map(str::to_owned);
            lines.splice(i..=j, rows);
            let end_pos = if write {
                [
                    (lines.len() - 1) as i64,
                    lines.last().unwrap().chars().count() as i64,
                ]
            } else {
                let row = i + body.bytes().filter(|&b| b == b'\n').count();
                let ch = if row == i {
                    a + body.len()
                } else {
                    body.rsplit('\n').next().unwrap().len()
                };
                [row as i64, lines[row][..ch].chars().count() as i64]
            };
            self.transaction(|engine| {
                engine.set_text_lines(h, &lines)?;
                engine.apidata_text_cursor(h, end_pos, end_pos, false)
            })?;
            return Ok(String::new());
        }
        if i == j {
            return Ok(lines[i][a..b].to_owned());
        }
        let mut out = lines[i][a..].to_owned();
        for row in &lines[i + 1..j] {
            out.push('\n');
            out.push_str(row);
        }
        out.push('\n');
        out.push_str(&lines[j][..b]);
        Ok(out)
    }
}

fn lattice_axes(ns: [usize; 3], linked: bool, grid: bool) -> [(f32, f32); 3] {
    ns.map(|n| match n {
        0 | 1 => (0., 0.),
        _ if linked => (-0.5, 1. / (n - 1) as f32),
        _ if grid => (-0.5 * (n - 1) as f32, 1.),
        _ => (-1., 2. / (n - 1) as f32),
    })
}

fn saved_lattice_axes(v: ba_blend::Value<'_>) -> [(f32, f32); 3] {
    [("fu", "du"), ("fv", "dv"), ("fw", "dw")].map(|(f, d)| (v.float(f), v.float(d)))
}
fn write_lattice(
    e: &mut Edit<'_>,
    key: Key,
    ns: [usize; 3],
    axes: [(f32, f32); 3],
    points: impl Iterator<Item = [f32; 3]>,
) -> Result<()> {
    let dna = e.file.dna();
    let sdna = dna
        .find("BPoint")
        .ok_or_else(|| ShimError::missing("BPoint"))?;
    let size = dna.structure(sdna).unwrap().size;
    let offset = dna
        .field(sdna, "vec")
        .ok_or_else(|| ShimError::missing("BPoint.vec"))?
        .offset;
    let k = e.add(key.old, "BPoint", ns.into_iter().product())?;
    for (point, v) in e.bytes_mut(k)?.chunks_exact_mut(size).zip(points) {
        for (i, f) in v.into_iter().enumerate() {
            point[offset + i * 4..offset + i * 4 + 4].copy_from_slice(&f.to_le_bytes());
        }
    }
    for ((axis, n), (start, step)) in ["u", "v", "w"].into_iter().zip(ns).zip(axes) {
        e.int(key, &format!("pnts{axis}"), n as i64)?;
        e.floats(key, &format!("f{axis}"), &[start])?;
        e.floats(key, &format!("d{axis}"), &[step])?;
    }
    e.int(key, "actbp", -1)?;
    e.ptr(key, "def", k.old)
}
fn coords(ns: [usize; 3], axes: [(f32, f32); 3], index: usize) -> [f32; 3] {
    let [u, v, _] = ns;
    let a = [index % u, index / u % v, index / (u * v)];
    std::array::from_fn(|i| axes[i].0 + a[i] as f32 * axes[i].1)
}

fn sample_lattice(
    mut co: [f32; 3],
    dims: [usize; 3],
    axes: [(f32, f32); 3],
    offsets: &[[f32; 3]],
) -> [f32; 3] {
    let weights: [[(usize, f32); 2]; 3] = std::array::from_fn(|i| {
        let (start, step) = axes[i];
        let idx = if step == 0.0 { 0.0 } else { (co[i] - start) / step };
        let idx = idx.clamp(0.0, (dims[i] - 1) as f32);
        let lo = idx as usize;
        let frac = idx - lo as f32;
        [(lo, 1. - frac), ((lo + 1).min(dims[i] - 1), frac)]
    });
    for (w, wz) in weights[2] {
        for (v, wy) in weights[1] {
            for (u, wx) in weights[0] {
                let amount = wx * wy * wz;
                let offset = offsets[(w * dims[1] + v) * dims[0] + u];
                for (c, delta) in co.iter_mut().zip(offset) {
                    *c += amount * delta;
                }
            }
        }
    }
    co
}

pub(crate) fn init_lattice(e: &mut Edit<'_>, k: Key) -> Result<()> {
    e.int(k, "flag", 1)?;
    for axis in ["u", "v", "w"] {
        e.int(k, &format!("type{axis}"), 2)?;
    }
    let axes = lattice_axes([2; 3], false, true);
    write_lattice(e, k, [2; 3], axes, (0..8).map(|i| coords([2; 3], axes, i)))
}

impl NativeEngine {
    pub fn apidata_lattice_dims(&self, h: Handle) -> Result<[usize; 3]> {
        let v = self.value(h)?;
        let n = ["pntsu", "pntsv", "pntsw"].map(|a| v.int(a));
        if n.iter().any(|x| !(1..=64).contains(x)) {
            return Err(ShimError::range("invalid lattice dimensions"));
        }
        Ok(n.map(|x| x as usize))
    }
    pub fn apidata_lattice_resize(&mut self, h: Handle, mut ns: [usize; 3]) -> Result<()> {
        self.writable(h)?;
        if ns.iter().any(|x| !(1..=64).contains(x)) {
            return Err(ShimError::range("lattice dimensions must be 1–64"));
        }
        while ns.iter().product::<usize>() > 32_000 {
            let [u, v, w] = ns;
            ns[if u >= v && u >= w {
                0
            } else if v >= u && v >= w {
                1
            } else {
                2
            }] -= 1;
        }
        let dims = self.apidata_lattice_dims(h)?;
        if ns == dims {
            return Ok(());
        }
        let v = self.value(h)?;
        let old = v.ptr("def");
        let linked = self.document().ids("OB").any(|ob| ob.ptr("data") == h.old());
        let axes = lattice_axes(ns, linked, v.int("flag") & 1 != 0);
        let previous_axes = saved_lattice_axes(v);
        let offsets = if linked {
            let count = dims.into_iter().product();
            let offsets: Vec<_> = v.array("def").take(count).enumerate().map(|(i, point)| {
                let base = coords(dims, previous_axes, i);
                let deformed = point.floats::<3>("vec");
                std::array::from_fn(|axis| deformed[axis] - base[axis])
            }).collect();
            if offsets.len() != count {
                return Err(ShimError::range("truncated lattice points"));
            }
            offsets
        } else {
            Vec::new()
        };
        self.edit(|e| {
            let points = (0..ns.into_iter().product()).map(|i| {
                let co = coords(ns, axes, i);
                if linked { sample_lattice(co, dims, previous_axes, &offsets) } else { co }
            });
            write_lattice(e, h.key, ns, axes, points)?;
            if old != 0 {
                e.delete(Key::data(h.owner(), old))?;
            }
            Ok(())
        })
    }
    pub fn apidata_lattice_point(
        &mut self,
        h: Handle,
        index: usize,
        prop: &str,
        set: Option<Value>,
    ) -> Result<Value> {
        let ns = self.apidata_lattice_dims(h)?;
        if index >= ns.into_iter().product() {
            return Err(ShimError::range("lattice point index"));
        }
        let v = self.value(h)?;
        let loc = self
            .value(h)?
            .array("def")
            .nth(index)
            .ok_or_else(|| ShimError::missing("lattice point"))?;
        if prop == "groups" {
            let row = v.array("dvert").nth(index);
            if let Some(set) = set {
                self.writable(h)?;
                let row = row.ok_or_else(|| ShimError::missing("lattice point groups"))?;
                let group_index = set
                    .get("index")
                    .and_then(Value::as_u64)
                    .and_then(|i| usize::try_from(i).ok())
                    .filter(|&i| i < row.int("totweight").max(0) as usize)
                    .ok_or_else(|| ShimError::range("lattice group index"))?;
                let weight = set
                    .get("weight")
                    .ok_or_else(|| ShimError::value("expected a weight"))?;
                let key = Key::data(h.owner(), row.ptr("dw"));
                self.edit(|e| {
                    let elem = e
                        .value(h.key)?
                        .array("dvert")
                        .nth(index)
                        .and_then(|r| r.array("dw").nth(group_index))
                        .ok_or_else(|| ShimError::missing("lattice weight"))?;
                    super::super::generated_rna::write_inline(
                        e,
                        key,
                        "MDeformWeight",
                        group_index,
                        "",
                        elem,
                        "weight",
                        weight,
                    )
                })?;
                return Ok(Value::Null);
            }
            let groups: Vec<_> = row
                .into_iter()
                .flat_map(|r| r.array("dw").take(r.int("totweight").max(0) as usize))
                .map(|w| (w.int("def_nr"), w.float("weight")))
                .collect();
            return Ok(json!(groups));
        }
        let (field, len) = match prop {
            "co" => return Ok(json!(coords(ns, saved_lattice_axes(v), index))),
            "co_deform" => ("vec", 3),
            "weight_softbody" => ("weight", 1),
            "select" => ("f1", 0),
            _ => return Err(ShimError::missing(prop)),
        };
        if let Some(value) = set {
            self.writable(h)?;
            let k = Key::data(h.owner(), v.ptr("def"));
            let dna = self.document().dna();
            let sdna = dna
                .find("BPoint")
                .ok_or_else(|| ShimError::missing("BPoint"))?;
            let f = dna
                .field(sdna, field)
                .ok_or_else(|| ShimError::missing(field))?;
            let off = index * dna.structure(sdna).unwrap().size + f.offset;
            let w = f.size;
            let flag = loc.int("f1") as u16;
            self.edit(|e| {
                let data = e
                    .bytes_mut(k)?
                    .get_mut(off..off + w)
                    .ok_or_else(|| ShimError::range("truncated lattice points"))?;
                if len == 0 {
                    let f = (flag & !1)
                        | u16::from(value.as_bool().ok_or_else(|| ShimError::value(prop))?);
                    data.copy_from_slice(&f.to_le_bytes()[..w]);
                } else {
                    let numbers = if len == 1 {
                        vec![value]
                    } else {
                        value
                            .as_array()
                            .filter(|v| v.len() == len)
                            .cloned()
                            .ok_or_else(|| ShimError::value(prop))?
                    };
                    for (dst, n) in data.chunks_exact_mut(4).zip(numbers) {
                        let mut v = n
                            .as_f64()
                            .map(|x| x as f32)
                            .filter(|v| v.is_finite())
                            .ok_or_else(|| ShimError::value(prop))?;
                        if len == 1 {
                            v = v.clamp(0.01, 100.);
                        }
                        dst.copy_from_slice(&v.to_le_bytes());
                    }
                }
                Ok(())
            })?;
            return Ok(Value::Null);
        }
        Ok(match len {
            0 => json!(loc.int(field) & 1 != 0),
            1 => json!(loc.float(field)),
            _ => json!(loc.floats::<3>(field)),
        })
    }
    pub fn lattice_make_regular(&mut self, h:Handle)->Result<()>{
        self.writable(h)?;
        let dims=self.apidata_lattice_dims(h)?;
        let v=self.value(h)?;
        if v.ptr("key")!=0{return Err(ShimError::unsupported("regularizing a lattice with shape keys is not supported"))}
        let axes=lattice_axes(dims,false,v.int("flag")&1!=0);
        let previous=v.ptr("def");
        self.edit(|edit|{
            write_lattice(edit,h.key,dims,axes,(0..dims.into_iter().product()).map(|i|coords(dims,axes,i)))?;
            edit.delete(Key::data(h.owner(),previous))
        })
    }

    /// Give `weight` in `group` to the selected lattice points, creating deform rows as needed.
    pub fn lattice_assign_selected_weights(&mut self, lattice: Handle, group: u32, weight: f32) -> Result<()> {
        self.writable(lattice)?;
        let data=self.value(lattice)?;
        let data=data.follow("editlatt").and_then(|edit|edit.follow("latt")).unwrap_or(data);
        let key=if data.old()==lattice.old(){lattice.key}else{Key::data(lattice.owner(),data.old())};
        let n=(data.int("pntsu")*data.int("pntsv")*data.int("pntsw")).max(0) as usize;
        let selected:Vec<usize>=data.array("def").take(n).enumerate()
            .filter(|(_,p)|p.int("f1")&1!=0&&p.int("hide")==0).map(|(i,_)|i).collect();
        if selected.is_empty(){return Ok(());}
        let address=data.ptr("dvert");
        let rows:Vec<(usize,u64,usize,Option<usize>)>=selected.into_iter().map(|i|{
            let Some(row)=(address!=0).then(||data.array("dvert").nth(i)).flatten() else{return (i,0,0,None);};
            let count=row.int("totweight").max(0) as usize;
            let at=row.array("dw").take(count).position(|w|w.int("def_nr")==i64::from(group));
            (i,row.ptr("dw"),count,at)
        }).collect();
        self.edit(|e|{
            let owner=lattice.owner();
            let dna=e.file.dna();
            let schema=dna.find("MDeformWeight").ok_or_else(||ShimError::missing("MDeformWeight layout"))?;
            let width=dna.structure(schema).ok_or_else(||ShimError::missing("MDeformWeight layout"))?.size;
            let number=dna.field(schema,"def_nr").ok_or_else(||ShimError::missing("MDeformWeight.def_nr"))?.offset;
            let value=dna.field(schema,"weight").ok_or_else(||ShimError::missing("MDeformWeight.weight"))?.offset;
            let little=e.file.header().endian==ba_blend::Endian::Little;
            let group_bytes=if little{group.to_le_bytes()}else{group.to_be_bytes()};
            let weight_bytes=if little{weight.to_le_bytes()}else{weight.to_be_bytes()};
            let dvert=if address!=0{Key::data(owner,address)}else{
                let rows=e.add(owner,"MDeformVert",n)?;
                e.ptr(key,"dvert",rows.old)?;
                rows
            };
            use crate::dom::authoring::write_array_elem_uint as put;
            for (i,old,count,at) in rows {
                if let Some(at)=at {
                    let bytes=e.bytes_mut(Key::data(owner,old))?;
                    let start=at*width+value;
                    bytes.get_mut(start..start+4).ok_or_else(||ShimError::range("truncated lattice deform weights"))?
                        .copy_from_slice(&weight_bytes);
                    continue;
                }
                let previous=if count==0{Vec::new()}else{
                    e.bytes_mut(Key::data(owner,old))?.get(..count*width)
                        .ok_or_else(||ShimError::range("truncated lattice deform weights"))?.to_vec()
                };
                let next=e.add(owner,"MDeformWeight",count+1)?;
                let bytes=e.bytes_mut(next)?;
                bytes[..previous.len()].copy_from_slice(&previous);
                let base=count*width;
                bytes[base+number..base+number+4].copy_from_slice(&group_bytes);
                bytes[base+value..base+value+4].copy_from_slice(&weight_bytes);
                put(e,dvert,"MDeformVert",i,"dw",next.old)?;
                put(e,dvert,"MDeformVert",i,"totweight",count as u64+1)?;
                if count>0{e.delete(Key::data(owner,old))?;}
            }
            Ok(())
        })
    }

    /// Select or deselect the visible lattice points weighted in `group`.
    pub fn lattice_select_group(&mut self, lattice: Handle, group: usize, on: bool) -> Result<()> {
        self.writable(lattice)?;
        let data=self.value(lattice)?;
        let data=data.follow("editlatt").and_then(|edit|edit.follow("latt")).unwrap_or(data);
        let n=(data.int("pntsu")*data.int("pntsv")*data.int("pntsw")).max(0) as usize;
        if data.ptr("dvert")==0{return Ok(());}
        let marks:Vec<bool>=data.array("def").zip(data.array("dvert")).take(n).map(|(point,row)|
            point.int("hide")==0&&row.array("dw").take(row.int("totweight").max(0) as usize)
                .any(|w|w.int("def_nr")==group as i64)).collect();
        let address=data.ptr("def");
        self.edit(|edit|{
            let dna=edit.file.dna();
            let schema=dna.find("BPoint").ok_or_else(||ShimError::missing("BPoint schema"))?;
            let size=dna.structure(schema).ok_or_else(||ShimError::missing("BPoint schema"))?.size;
            let flag=dna.field(schema,"f1").ok_or_else(||ShimError::missing("BPoint.f1"))?;
            let byte=flag.offset+if edit.file.header().endian==ba_blend::Endian::Little{0}else{flag.size-1};
            for (row,mark) in edit.bytes_mut(Key::data(lattice.owner(),address))?.chunks_exact_mut(size).zip(marks){
                if mark { row[byte]=(row[byte]&!1)|u8::from(on); }
            }
            Ok(())
        })
    }

    pub fn lattice_clear_vertex_weights(
        &mut self, lattice: Handle, group: Option<usize>, selected_only: bool,
    ) -> Result<bool> {
        self.writable(lattice)?;
        let data=self.value(lattice)?;
        let data=data.follow("editlatt").and_then(|edit|edit.follow("latt")).unwrap_or(data);
        let address=data.ptr("dvert");
        if address==0{return Ok(false);}
        let n=(data.int("pntsu")*data.int("pntsv")*data.int("pntsw")).max(0) as usize;
        let mut visited=false;
        let mut changes=Vec::new();
        for (i,(point,row)) in data.array("def").zip(data.array("dvert")).take(n).enumerate() {
            if selected_only&&point.int("f1")&1==0{continue;}
            visited=true;
            let count=row.int("totweight").max(0) as usize;
            if count==0{continue;}
            let at=group.and_then(|g|row.array("dw").take(count).position(|w|w.int("def_nr")==g as i64));
            if group.is_none()||at.is_some(){changes.push((i,row.ptr("dw"),count,at));}
        }
        if changes.is_empty(){return Ok(visited);}
        self.edit(|e|{
            let owner=lattice.owner();
            let rows=Key::data(owner,address);
            let width=e.file.dna().find("MDeformWeight").and_then(|id|e.file.dna().structure(id))
                .ok_or_else(||ShimError::missing("MDeformWeight layout"))?.size;
            use crate::dom::authoring::write_array_elem_uint as put;
            for (i,address,count,at) in changes {
                let key=Key::data(owner,address);
                let left=if at.is_some(){count-1}else{0};
                if left==0 {
                    put(e,rows,"MDeformVert",i,"dw",0)?;
                    e.delete(key)?;
                } else if let Some(at)=at.filter(|&j|j!=left){
                    let bytes=e.bytes_mut(key)?;
                    if bytes.len()<count*width{return Err(ShimError::range("truncated lattice deform weights"));}
                    bytes.copy_within(left*width..count*width,at*width);
                }
                put(e,rows,"MDeformVert",i,"totweight",left as u64)?;
            }
            Ok(())
        })?;
        Ok(visited)
    }

    pub fn lattice_write_edit_points(
        &mut self,
        h:Handle,
        points:&[(Option<[f32;3]>,bool)],
    )->Result<()> {
        self.writable(h)?;
        if self.apidata_lattice_dims(h)?.into_iter().product::<usize>()!=points.len() {
            return Err(ShimError::range("lattice point count mismatch"));
        }
        let address=self.value(h)?.ptr("def");
        self.edit(|edit|{
            let dna=edit.file.dna();
            let schema=dna.find("BPoint").ok_or_else(||ShimError::missing("BPoint schema"))?;
            let size=dna.structure(schema).unwrap().size;
            let flag=dna.field(schema,"f1").ok_or_else(||ShimError::missing("BPoint.f1"))?;
            let vector=dna.field(schema,"vec").ok_or_else(||ShimError::missing("BPoint.vec"))?.offset;
            let endian=edit.file.header().endian;
            let byte=flag.offset+if endian==ba_blend::Endian::Little{0}else{flag.size-1};
            for (row,(pos,on)) in edit.bytes_mut(Key::data(h.owner(),address))?.chunks_exact_mut(size).zip(points){
                row[byte]=(row[byte]&!1)|u8::from(*on);
                if let Some(pos)=pos {
                    for (i,f) in pos.iter().enumerate() {
                        row[vector+i*4..vector+(i+1)*4].copy_from_slice(&match endian {
                            ba_blend::Endian::Little=>f.to_le_bytes(),
                            ba_blend::Endian::Big=>f.to_be_bytes(),
                        });
                    }
                }
            }
            Ok(())
        })
    }

    pub fn mball_edit_elements(
        &mut self,
        h:Handle,
        changes:&[(Handle,i64)],
        removes:&[Handle],
        duplicates:&[(Handle,[f32;3])],
    )->Result<()> {
        self.writable(h)?;
        self.edit(|edit|{
            for &(element,flag) in changes {edit.int(element.key,"flag",flag)?;}
            for &element in removes {
                if edit.value(h.key)?.ptr("lastelem")==element.old() {
                    edit.ptr(h.key,"lastelem",0)?;
                }
                edit.unlink(h.key,"elems",element.key)?;
                edit.delete(element.key)?;
            }
            for &(element,delta) in duplicates {
                let data=edit.bytes(element.key)?.to_vec();
                let value=edit.value(element.key)?;
                let position=["x","y","z"].map(|field|value.float(field));
                let flag=value.int("flag");
                let copy=edit.add(h.owner(),"MetaElem",1)?;
                edit.bytes_mut(copy)?.copy_from_slice(&data);
                edit.ptr(copy,"next",0)?;
                edit.ptr(copy,"prev",0)?;
                for (i,field) in ["x","y","z"].into_iter().enumerate(){
                    edit.floats(copy,field,&[position[i]+delta[i]])?;
                }
                edit.int(copy,"flag",flag|1)?;
                edit.push(h.key,"elems",copy)?;
                if edit.value(h.key)?.field("lastelem").is_some() {
                    edit.ptr(h.key,"lastelem",copy.old)?;
                }
            }
            Ok(())
        })
    }

    pub fn apidata_mball_element(&mut self, h: Handle, ty: &str) -> Result<Handle> {
        self.writable(h)?;
        let (t, s) = match ty {
            "BALL" => (0, [1.; 3]),
            "CAPSULE" => (4, [1.; 3]),
            "PLANE" => (5, [1.; 3]),
            "ELLIPSOID" => (6, [1.2, 0.8, 1.]),
            "CUBE" => (7, [1.; 3]),
            _ => return Err(ShimError::value("unknown MetaElement type")),
        };
        let key = self.edit(|e| {
            let k = e.add(h.owner(), "MetaElem", 1)?;
            e.int(k, "type", t)?;
            e.int(k, "flag", 16)?;
            e.floats(k, "quat", &[1., 0., 0., 0.])?;
            e.floats(k, "rad", &[2.])?;
            e.floats(k, "s", &[2.])?;
            for (p, v) in ["expx", "expy", "expz"].into_iter().zip(s) {
                e.floats(k, p, &[v])?;
            }
            e.push(h.key, "elems", k)?;
            Ok(k)
        })?;
        self.handle(key)
    }
}
