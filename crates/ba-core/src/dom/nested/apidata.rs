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

impl NativeEngine {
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

fn uniform_axis(n: usize) -> (f32, f32) {
    if n <= 1 {
        (0., 0.)
    } else {
        (-(n as f32 - 1.) / 2., 1.)
    }
}
fn write_lattice(
    e: &mut Edit<'_>,
    key: Key,
    ns: [usize; 3],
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
    for (axis, n) in ["u", "v", "w"].into_iter().zip(ns) {
        let (start, step) = uniform_axis(n);
        e.int(key, &format!("pnts{axis}"), n as i64)?;
        e.floats(key, &format!("f{axis}"), &[start])?;
        e.floats(key, &format!("d{axis}"), &[step])?;
    }
    e.int(key, "actbp", -1)?;
    e.ptr(key, "def", k.old)
}
fn coords(ns: [usize; 3], index: usize) -> [f32; 3] {
    let [u, v, _] = ns;
    let a = [index % u, index / u % v, index / (u * v)];
    std::array::from_fn(|i| {
        let (start, step) = uniform_axis(ns[i]);
        start + a[i] as f32 * step
    })
}

pub(crate) fn init_lattice(e: &mut Edit<'_>, k: Key) -> Result<()> {
    e.int(k, "flag", 1)?;
    for axis in ["u", "v", "w"] {
        e.int(k, &format!("type{axis}"), 2)?;
    }
    write_lattice(e, k, [2; 3], (0..8).map(|i| coords([2; 3], i)))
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
        let v = self.value(h)?;
        let old = v.ptr("def");
        self.edit(|e| {
            write_lattice(
                e,
                h.key,
                ns,
                (0..ns.into_iter().product()).map(|i| coords(ns, i)),
            )?;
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
            "co" => return Ok(json!(coords(ns, index))),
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
    pub fn apidata_mball_element(&mut self, h: Handle, ty: &str) -> Result<Handle> {
        self.writable(h)?;
        let (t, s) = match ty {
            "BALL" => (0, [1.; 3]),
            "TUBE" => (4, [1.; 3]),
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
