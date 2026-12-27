use super::{archive_member, MAX_LUT, Result};
use super::transform::{self, Curve, LogChannel, Negative, Op, Rgba};
use quick_xml::{Reader, events::{BytesStart, Event}};
use std::{collections::HashMap, sync::{Arc, LazyLock}};

// OpenColorIO v2.6 registry profiles and serialized primitive parameters.
// The upstream BSD-3-Clause license is included in this archive.
pub(super) const REFERENCE: &[u8] = include_bytes!("reference.zip");

#[derive(Clone, Copy)]
struct InverseRange {
    start: usize,
    end: usize,
    increasing: bool,
}

impl InverseRange {
    fn new(values: &[f32], start: usize, end: usize, increasing: bool) -> Result<Self> {
        let span = &values[start..=end];
        if span.windows(2).any(|pair| {
            if increasing { !(pair[0] <= pair[1]) } else { !(pair[0] >= pair[1]) }
        }) {
            return Err("OpenColorIO inverse 1D LUT requires a monotonic table".into());
        }
        let first = span.partition_point(|&value| value == values[start]).saturating_sub(1);
        let last = span.partition_point(|&value| value != values[end]);
        let (start, end) = if first > last { (start, start) } else { (start + first, start + last) };
        Ok(Self { start, end, increasing })
    }

    fn interval(self, values: &[f32], x: f32) -> (usize, usize, f32) {
        if self.start == self.end { return (self.start, self.end, 0.); }
        let hi = self.start + values[self.start..self.end].partition_point(|&value| {
            if self.increasing { value < x } else { value > x }
        });
        let lo = hi.saturating_sub(1).max(self.start);
        (lo, hi, fraction(x, values[lo], values[hi]))
    }
}

const HALF_POS_END: usize = 0x7bff;
const HALF_NEG_START: usize = 0x8000;
const HALF_NEG_END: usize = HALF_NEG_START + HALF_POS_END;

pub(super) struct Lut1 {
    input: Option<[Vec<f32>; 3]>,
    table: [Vec<f32>; 3],
    min: [f32; 3],
    max: [f32; 3],
    nearest: bool,
    half: bool,
    inverse_ranges: Option<[[InverseRange; 2]; 3]>,
}

impl Lut1 {
    pub(super) fn gpu_half_table(&self) -> Option<[&[f32]; 3]> {
        (self.half && !self.nearest && self.inverse_ranges.is_none()).then(|| self.table.each_ref().map(Vec::as_slice))
    }

    fn regular(rows: impl IntoIterator<Item = [f32; 3]>, min: [f32; 3], max: [f32; 3], nearest: bool, half: bool) -> Result<Self> {
        let mut table: [Vec<f32>; 3] = Default::default();
        for row in rows { for i in 0..3 { table[i].push(row[i]); } }
        if table[0].len() < 2 || half && table[0].len() != 65536 || (0..3).any(|i| !(min[i] < max[i])) {
            return Err("invalid OCIO 1D LUT dimensions or domain".into());
        }
        Ok(Self { table, min, max, nearest, half, input: None, inverse_ranges: None })
    }

    fn prepare_inverse(&mut self) -> Result<()> {
        let channel = |table: &[f32]| -> Result<[InverseRange; 2]> {
            if self.half {
                let increasing = table[HALF_NEG_END] <= table[HALF_POS_END];
                Ok([InverseRange::new(table, 0, HALF_POS_END, increasing)?,
                    InverseRange::new(table, HALF_NEG_START, HALF_NEG_END, !increasing)?])
            } else {
                let end = table.len() - 1;
                let range = InverseRange::new(table, 0, end, table[0] <= table[end])?;
                Ok([range; 2])
            }
        };
        self.inverse_ranges = Some([channel(&self.table[0])?, channel(&self.table[1])?, channel(&self.table[2])?]);
        Ok(())
    }

    pub(super) fn apply(&self, rgba: &mut Rgba) {
        for (i, x) in rgba[..3].iter_mut().enumerate() {
            let table = &self.table[i];
            let upper = table.len() - 1;
            let step = (self.max[i] - self.min[i]) / upper as f32;
            let grid = self.input.as_ref().map(|input| &input[i]);
            *x = if let Some(ranges) = &self.inverse_ranges {
                let positive = ranges[i][0];
                let negative = self.half && positive.increasing != (*x >= table[0]);
                let (lo, hi, t) = ranges[i][usize::from(negative)].interval(table, *x);
                if self.half {
                    let value = |index| half::f16::from_bits(index as u16).to_f32();
                    lerp(value(lo), value(hi), t)
                } else {
                    grid.map_or_else(|| self.min[i] + (lo as f32 + t) * step, |input| lerp(input[lo], input[hi], t))
                }
            } else if self.half {
                sample_half_domain(table, *x)
            } else if let Some(grid) = grid {
                let pos = grid.partition_point(|&point| point <= *x).clamp(1, upper);
                lerp(table[pos - 1], table[pos], fraction(*x, grid[pos - 1], grid[pos]))
            } else {
                let u = ((*x - self.min[i]) / step).clamp(0., upper as f32);
                if self.nearest { table[u.round() as usize] }
                else { let p = (u as usize).min(upper - 1); lerp(table[p], table[p + 1], u - p as f32) }
            };
        }
    }
}

fn sample_half_domain(table: &[f32], value: f32) -> f32 {
    let value = value.clamp(-65504., 65504.);
    let nearest = half::f16::from_f32(value);
    let i = usize::from(nearest.to_bits());
    if value.is_nan() { return table[i]; }
    let as_float = |bits| half::f16::from_bits(bits as u16).to_f32();
    let (lo, hi) = if nearest.to_f32().abs() > value.abs() {
        (i - 1, i)
    } else {
        let last = if nearest.is_sign_negative() { HALF_NEG_END } else { HALF_POS_END };
        (i, (i + 1).min(last))
    };
    // OCIO interpolates from the larger-magnitude code, regardless of which
    // endpoint was nearest when the input was rounded to half precision.
    lerp(table[hi], table[lo], 1. - fraction(value, as_float(lo), as_float(hi)))
}

#[path = "inverse_lut.rs"]
mod inverse_lut;

#[derive(Clone, Copy)]
enum Interpolation { Nearest, Linear, Tetrahedral }

pub(super) struct Lut3 {
    sizes: [usize; 3],
    table: Vec<[f32; 3]>,
    min: [f32; 3],
    max: [f32; 3],
    interpolate: Interpolation,
}

impl Lut3 {
    fn new(sizes: [usize; 3], table: Vec<[f32; 3]>, min: [f32; 3], max: [f32; 3], style: &str) -> Result<Self> {
        if sizes.iter().any(|&size| size < 2) || count(sizes)? != table.len() || (0..3).any(|i| !(min[i] < max[i])) {
            return Err("invalid OCIO 3D LUT dimensions or domain".into());
        }
        let interpolate = match style {
            "nearest" => Interpolation::Nearest, "linear" | "default" => Interpolation::Linear,
            "tetrahedral" | "best" => Interpolation::Tetrahedral,
            _ => return Err(format!("unsupported OCIO LUT interpolation {style:?}")),
        };
        Ok(Self { sizes, table, min, max, interpolate })
    }

    fn sample(&self, rgb: [f32; 3]) -> [f32; 3] {
        let u: [f32; 3] = std::array::from_fn(|i| fraction(rgb[i], self.min[i], self.max[i]) * (self.sizes[i] - 1) as f32);
        let fetch = |[r, g, b]: [usize; 3]| self.table[(b * self.sizes[1] + g) * self.sizes[0] + r];
        if matches!(self.interpolate, Interpolation::Nearest) { return fetch(u.map(|x| x.round() as usize)); }
        let p: [usize; 3] = std::array::from_fn(|i| (u[i] as usize).min(self.sizes[i] - 2));
        let d: [f32; 3] = std::array::from_fn(|i| u[i] - p[i] as f32);
        if matches!(self.interpolate, Interpolation::Tetrahedral) {
            let mut axes = [0, 1, 2];
            axes.sort_unstable_by(|&a, &b| d[b].total_cmp(&d[a]));
            let mut p = p;
            let mut result = fetch(p);
            let mut previous = result;
            for axis in axes {
                p[axis] += 1;
                let next = fetch(p);
                for i in 0..3 { result[i] += (next[i] - previous[i]) * d[axis]; }
                previous = next;
            }
            return result;
        }
        let mix = |a: [f32; 3], b: [f32; 3], t: f32| {
            std::array::from_fn(|i| a[i] * (1. - t) + b[i] * t)
        };
        let blue = |r, g| mix(fetch([p[0] + r, p[1] + g, p[2]]),
            fetch([p[0] + r, p[1] + g, p[2] + 1]), d[2]);
        let green = |r| mix(blue(r, 0), blue(r, 1), d[1]);
        mix(green(0), green(1), d[0])
    }

    pub(super) fn apply(&self, rgba: &mut Rgba) {
        let [r, g, b, _] = *rgba;
        rgba[..3].copy_from_slice(&self.sample([r, g, b]));
    }
}

fn fraction(x: f32, a: f32, b: f32) -> f32 { if a == b { 0. } else { ((x - a) / (b - a)).clamp(0., 1.) } }
fn lerp(a: f32, b: f32, t: f32) -> f32 { a + t * (b - a) }
fn count(sizes: [usize; 3]) -> Result<usize> { sizes.into_iter().try_fold(1usize, |n, m| n.checked_mul(m)).filter(|&n| n < 16_777_216).ok_or_else(|| "OCIO LUT is too large".into()) }
fn number<T: std::str::FromStr>(word: &str) -> Result<T> { word.parse().map_err(|_| format!("invalid OCIO LUT number {word:?}")) }
fn values<T: std::str::FromStr>(input: &str) -> Result<Vec<T>> { input.split_ascii_whitespace().map(number).collect() }
fn size(input: &str) -> Result<Vec<usize>> { input.split_ascii_whitespace().map(number).collect() }
fn triplet(input: &str) -> Result<[f32; 3]> { values(input)?.try_into().map_err(|_| "expected an OCIO LUT RGB triple".into()) }
fn rows(input: &[f32], channels: usize) -> Result<impl Iterator<Item = [f32; 3]> + '_> {
    if !matches!(channels, 1 | 3) || !input.len().is_multiple_of(channels) { return Err("invalid OCIO LUT channel count".into()); }
    Ok(input.chunks_exact(channels).map(move |row| if channels == 1 { [row[0]; 3] } else { [row[0], row[1], row[2]] }))
}
fn one(mut lut: Lut1, invert: bool) -> Result<Op> {
    if invert { lut.prepare_inverse()?; }
    Ok(Op::Lut1(Arc::new(lut)))
}
fn three(mut lut: Lut3, invert: bool) -> Result<Op> {
    if invert {
        use rayon::prelude::*;
        if matches!(lut.interpolate, Interpolation::Nearest) {
            return Err("OpenColorIO inverse 3D LUT cannot use nearest interpolation".into());
        }
        // OCIO's default CPU and GPU processors bake the exact inverse onto
        // a forward, trilinear grid. The exact inverse is used only to bake it.
        let side = lut.sizes.into_iter().max().unwrap().max(48);
        let sizes = [side; 3];
        let step = 1. / (side - 1) as f32;
        let inverse = inverse_lut::InverseLut::new(lut.sizes, &lut.table);
        let table = (0..count(sizes)?).into_par_iter().map(|index| {
            let [r, g, b] = [index % side, index / side % side, index / (side * side)];
            inverse.sample([r, g, b].map(|i| i as f32 * step), lut.min, lut.max)
        }).collect();
        lut = Lut3::new(sizes, table, [0.; 3], [1.; 3], "linear")?;
    }
    Ok(Op::Lut3(Arc::new(lut)))
}

pub(super) fn parse(name: &str, bytes: &[u8], interpolate: &str, invert: bool) -> Result<Vec<Op>> {
    let (_, extension) = name.rsplit_once('.').ok_or("OpenColorIO LUT filename has no extension")?;
    let text = std::str::from_utf8(bytes).map_err(|error| format!("OpenColorIO LUT {name:?}: {error}"))?;
    let lines = || text.lines().map(|line| line.split_once('#').map_or(line, |(before, _)| before).trim()).filter(|line| !line.is_empty());
    match extension.to_ascii_lowercase().as_str() {
        "spi1d" => {
            let mut min = 0.; let mut max = 1.; let mut length = 0usize; let mut channels = 0; let mut data = Vec::new(); let mut body = false;
            for line in lines() {
                if body { if line == "}" { break; } data.extend(values::<f32>(line)?); }
                else if let Some(value) = line.strip_prefix("From ") {
                    let endpoints: [f32; 2] = values(value)?.try_into().map_err(|_| "invalid SPI1D From")?;
                    [min, max] = endpoints;
                } else if let Some(value) = line.strip_prefix("Length ") { length = number(value.trim())?; }
                else if let Some(value) = line.strip_prefix("Components ") { channels = number(value.trim())?; }
                else if line == "{" { body = true; }
            }
            if length.checked_mul(channels) != Some(data.len()) { return Err("SPI1D length does not match values".into()); }
            Ok(vec![one(Lut1::regular(rows(&data, channels)?, [min; 3], [max; 3], interpolate == "nearest", false)?, invert)?])
        }
        "spi3d" => {
            let mut lines = lines();
            if lines.next() != Some("SPILUT 1.0") || lines.next() != Some("3 3") { return Err("invalid SPI3D header".into()); }
            let sizes: [usize; 3] = size(lines.next().ok_or("missing SPI3D sizes")?)?.try_into().map_err(|_| "invalid SPI3D sizes")?;
            let mut table = vec![[f32::NAN; 3]; count(sizes)?];
            for line in lines {
                let mut parts = line.split_ascii_whitespace();
                let mut coordinate = || number(parts.next().ok_or("missing SPI3D coordinates")?);
                let [r, g, b]: [usize; 3] = [coordinate()?, coordinate()?, coordinate()?];
                if r >= sizes[0] || g >= sizes[1] || b >= sizes[2] { return Err("SPI3D index out of range".into()); }
                let row = &mut table[(b * sizes[1] + g) * sizes[0] + r];
                for x in row { *x = number(parts.next().ok_or("missing SPI3D values")?)?; }
            }
            if table.iter().flatten().any(|v| !v.is_finite()) { return Err("SPI3D table is incomplete".into()); }
            Ok(vec![three(Lut3::new(sizes, table, [0.; 3], [1.; 3], interpolate)?, invert)?])
        }
        "spimtx" => {
            let data = lines().map(values).collect::<Result<Vec<_>>>()?.into_iter().flatten().collect::<Vec<_>>();
            Ok(vec![matrix_rows(&data, if data.len() == 12 { 3 } else { 4 }, 4, 1., 1., invert)?])
        }
        "cube" => cube(lines(), interpolate, invert),
        "csp" => csp(lines(), interpolate, invert),
        "clf" | "ctf" => xml_ops(text, interpolate, invert, None),
        other => Err(format!("unsupported OpenColorIO LUT format {other:?}")),
    }
}

fn cube<'a>(lines: impl Iterator<Item = &'a str>, interpolation: &str, invert: bool) -> Result<Vec<Op>> {
    let mut min = [0.; 3]; let mut max = [1.; 3];
    let mut first: Option<(f32, f32)> = None;
    let mut second: Option<(f32, f32)> = None;
    let mut n1 = 0; let mut n3 = 0;
    let mut data = Vec::new();
    for line in lines {
        let (key, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        match key {
            "TITLE" => (), "DOMAIN_MIN" => min = triplet(rest)?, "DOMAIN_MAX" => max = triplet(rest)?,
            "LUT_1D_SIZE" => n1 = number(rest.trim())?, "LUT_3D_SIZE" => n3 = number(rest.trim())?,
            "LUT_1D_INPUT_RANGE" | "LUT_3D_INPUT_RANGE" => {
                let [a, b] = values(rest)?.try_into().map_err(|_| "invalid CUBE input range")?;
                if key == "LUT_1D_INPUT_RANGE" { first = Some((a, b)); } else { second = Some((a, b)); }
            }
            _ => data.push(triplet(line)?),
        }
    }
    if n1 + count([n3; 3])? != data.len() || n1 == 0 && n3 == 0 { return Err("CUBE table length does not match sizes".into()); }
    let mut op = Vec::with_capacity(2);
    if n1 != 0 {
        let (min, max) = first.map_or((min, max), |(min, max)| ([min; 3], [max; 3]));
        op.push(one(Lut1::regular(data.drain(..n1), min, max, interpolation == "nearest", false)?, invert)?);
    }
    if n3 != 0 {
        let (min, max) = second.map_or(if n1 == 0 { (min, max) } else { ([0.; 3], [1.; 3]) }, |(min, max)| ([min; 3], [max; 3]));
        op.push(three(Lut3::new([n3; 3], data, min, max, interpolation)?, invert)?);
    }
    if invert { op.reverse(); }
    Ok(op)
}

fn csp<'a>(mut lines: impl Iterator<Item = &'a str>, interpolation: &str, invert: bool) -> Result<Vec<Op>> {
    if lines.next() != Some("CSPLUTV100") { return Err("invalid CSP header".into()); }
    let dimension = lines.next().ok_or("missing CSP dimension")?;
    let mut tokens = lines.scan(false, |metadata, line| {
        if line == "BEGIN METADATA" { *metadata = true; return Some(None); }
        if line == "END METADATA" { *metadata = false; return Some(None); }
        Some((!*metadata).then_some(line))
    }).flatten().flat_map(str::split_ascii_whitespace);
    let mut input: [Vec<f32>; 3] = Default::default();
    let mut table: [Vec<f32>; 3] = Default::default();
    for (input, table) in input.iter_mut().zip(table.iter_mut()) {
        let len: usize = number(tokens.next().ok_or("missing CSP shaper length")?)?;
        if len <= 1 {
            if len == 1 { tokens.next().ok_or("missing CSP shaper input")?; tokens.next().ok_or("missing CSP shaper output")?; }
            input.extend([0., 1.]); table.extend([0., 1.]);
        } else {
            for _ in 0..len { input.push(number(tokens.next().ok_or("missing CSP shaper input")?)?); }
            for _ in 0..len { table.push(number(tokens.next().ok_or("missing CSP shaper output")?)?); }
            if input.windows(2).any(|r| r[0] >= r[1]) { return Err("unordered CSP shaper inputs".into()); }
        }
    }
    let mut ops = vec![one(Lut1 { input: Some(input), table, min: [0.; 3], max: [1.; 3], nearest: false, half: false, inverse_ranges: None }, invert)?];
    let next_size = |x: Option<&str>| number::<usize>(x.ok_or("missing CSP table size")?);
    let size = next_size(tokens.next())?;
    let sizes = if dimension == "3D" { [size, next_size(tokens.next())?, next_size(tokens.next())?] } else { [size, 1, 1] };
    let data = tokens.map(number).collect::<Result<Vec<f32>>>()?;
    let rows = rows(&data, 3)?;
    if rows.size_hint().0 != count(sizes)? { return Err("CSP table length does not match sizes".into()); }
    if dimension == "3D" { ops.push(three(Lut3::new(sizes, rows.collect(), [0.; 3], [1.; 3], interpolation)?, invert)?); }
    else if dimension == "1D" { ops.push(one(Lut1::regular(rows, [0.; 3], [1.; 3], interpolation == "nearest", false)?, invert)?); }
    else { return Err(format!("unknown CSP dimension {dimension:?}")); }
    if invert { ops.reverse(); }
    Ok(ops)
}

#[derive(Default)]
struct Element {
    name: String,
    attributes: HashMap<String, String>,
    text: String,
    children: Vec<Element>,
}

impl Element {
    fn read(start: &BytesStart<'_>) -> Result<Self> {
        let name = start.name().as_ref().to_owned();
        let mut attributes = HashMap::new();
        for attribute in start.attributes() {
            let attr = attribute.map_err(|e| e.to_string())?;
            let key = attr.key.as_ref().to_owned();
            let val = attr.value.into_owned();
            attributes.insert(key, val);
        }
        Ok(Self { name, attributes, ..Self::default() })
    }
    fn attr(&self, key: &str) -> Option<&str> { self.attributes.get(key).map(String::as_str) }
    fn scalar(&self, key: &str) -> Result<Option<f32>> { self.attr(key).map(number).transpose() }
    fn child(&self, key: &str) -> Option<&Element> { self.children.iter().find(|child| child.name == key) }
    fn content(&self, key: &str) -> Option<&str> { self.child(key).map(|child| child.text.trim()) }
}

fn matrix_rows(data: &[f64], rows: usize, columns: usize, input: f32, output: f32, inverse: bool) -> Result<Op> {
    if !(3..=4).contains(&rows) || !(rows..=rows + 1).contains(&columns) || rows * columns != data.len() { return Err("invalid OCIO LUT matrix dimensions".into()); }
    let mut matrix = transform::identity();
    let mut offset = [0.; 4];
    let (input, output) = (f64::from(input), f64::from(output));
    for r in 0..rows {
        for c in 0..rows { matrix[r][c] = data[r * columns + c] * input / output; }
        if columns > rows { offset[r] = data[r * columns + rows] / output; }
    }
    transform::matrix(matrix, offset, inverse)
}

fn bitdepth(input: Option<&str>) -> Result<f32> {
    Ok(match input { None | Some("16f" | "32f") => 1., Some("8i") => 255., Some("10i") => 1023., Some("12i") => 4095., Some("16i") => 65535.,
        Some(value) => return Err(format!("unsupported CLF bit depth {value:?}")) })
}

fn xml_ops(text: &str, interpolation: &str, inverse: bool, builtin: Option<&str>) -> Result<Vec<Op>> {
    let mut reader = Reader::from_str(text);
    let mut stack = vec![Element::default()];
    loop {
        match reader.read_event().map_err(|e| format!("OpenColorIO CLF: {e}"))? {
            Event::Start(start) => {
                if stack.len() == 32 { return Err("OpenColorIO CLF nesting limit".into()); }
                stack.push(Element::read(&start)?);
            }
            Event::Empty(start) => stack.last_mut().unwrap().children.push(Element::read(&start)?),
            Event::End(_) => {
                if stack.len() == 1 { return Err("unbalanced OpenColorIO CLF".into()); }
                let element = stack.pop().unwrap();
                stack.last_mut().unwrap().children.push(element);
            }
            Event::Text(text) => stack.last_mut().unwrap().text.push_str(text.as_ref()),
            Event::Eof => break,
            Event::DocType(_) => return Err("DOCTYPE is not supported in OCIO CLF".into()),
            _ => (),
        }
    }
    let root = stack[0].child("ProcessList").ok_or("missing OCIO CLF ProcessList")?;
    let mut ops = Vec::new();
    for i in 0..root.children.len() {
        let node = &root.children[if inverse { root.children.len() - 1 - i } else { i }];
        if let Some(op) = xml_op(node, interpolation, inverse, builtin)? { ops.push(op); }
    }
    Ok(ops)
}

fn xml_op(node: &Element, interpolation: &str, inverse: bool, builtin: Option<&str>) -> Result<Option<Op>> {
    let input = bitdepth(node.attr("inBitDepth"))?;
    let output = bitdepth(node.attr("outBitDepth"))?;
    let style = node.attr("style").unwrap_or("");
    let array = || node.child("Array").ok_or("missing OCIO CLF Array");
    let dims = |element: &Element| size(element.attr("dim").unwrap_or(""));
    let op = match node.name.as_str() {
        "Info" | "Description" | "InputDescriptor" | "OutputDescriptor" => return Ok(None),
        "Matrix" => {
            let array = array()?;
            let dimensions = dims(array)?;
            let [r, c, ..] = dimensions.as_slice() else { return Err("missing CLF matrix sizes".into()); };
            matrix_rows(&values(&array.text)?, *r, *c, input, output, inverse)?
        }
        "Range" => {
            let endpoint = |tag, scale| -> Result<Option<f32>> { Ok(node.content(tag).map(number::<f32>).transpose()?.map(|value| value / scale)) };
            transform::range((endpoint("minInValue", input)?, endpoint("minOutValue", output)?),
                (endpoint("maxInValue", input)?, endpoint("maxOutValue", output)?), style != "noClamp", inverse)?
        }
        "LUT1D" | "InvLUT1D" => {
            let array = array()?;
            let dimensions = dims(array)?;
            let [size, channels] = dimensions.as_slice() else { return Err("missing CLF LUT1D dimensions".into()); };
            let mut values = values(&array.text)?;
            if *size * *channels != values.len() { return Err("invalid CLF LUT1D row count".into()); }
            let raw = node.attr("rawHalfs") == Some("true");
            for x in &mut values { *x = if raw { half::f16::from_bits(*x as u16).to_f32() } else { *x / output }; }
            one(Lut1::regular(rows(&values, *channels)?, [0.; 3], [1.; 3], node.attr("interpolation") == Some("nearest"),
                node.attr("halfDomain") == Some("true"))?, inverse ^ (node.name == "InvLUT1D"))?
        }
        "LUT3D" | "InvLUT3D" => {
            let array = array()?;
            let dimensions = dims(array)?;
            let [r, g, b, 3] = dimensions.as_slice() else { return Err("missing CLF LUT3D dimensions".into()); };
            let values = values(&array.text)?;
            let mut table = vec![[0.; 3]; count([*r, *g, *b])?];
            if values.len() != 3 * table.len() { return Err("invalid CLF LUT3D row count".into()); }
            for (index, row) in rows(&values, 3)?.enumerate() {
                let (red, green, blue) = (index / (g * b), (index / b) % g, index % b);
                table[(blue * g + green) * r + red] = row.map(|value| value / output);
            }
            three(Lut3::new([*r, *g, *b], table, [0.; 3], [1.; 3], node.attr("interpolation").unwrap_or(interpolation))?, inverse ^ (node.name == "InvLUT3D"))?
        }
        "Gamma" | "Exponent" => {
            let (mut gamma, mut offset) = ([1.; 4], [0.; 4]);
            for param in &node.children {
                if !matches!(param.name.as_str(), "GammaParams" | "ExponentParams") { continue; }
                let value = param.scalar("gamma")?.or(param.scalar("exponent")?).unwrap_or(1.);
                let toe = param.scalar("offset")?.unwrap_or(0.);
                for i in channel(param.attr("channel"))? { gamma[i] = value; offset[i] = toe; }
            }
            let inverse = inverse ^ style.ends_with("Rev");
            let negative = if style.contains("Mirror") { Negative::Mirror } else if style.contains("PassThru") { Negative::Pass }
                else if style.starts_with("monCurve") { Negative::Linear } else { Negative::Clamp };
            if style.starts_with("monCurve") { Op::MonCurve { gamma, offset, negative, inverse } }
            else { Op::Exponent { powers: gamma.map(|x| if inverse { x.recip() } else { x }), negative } }
        }
        "Log" => {
            let mut params = [LogChannel { base: if style.ends_with("10") { 10. } else { 2. }, log_slope: 1., log_offset: 0., lin_slope: 1., lin_offset: 0., toe: None }; 3];
            for param in &node.children {
                if param.name != "LogParams" { continue; }
                for i in channel(param.attr("channel"))?.filter(|&i| i < 3) {
                    let mut p = params[i];
                    p.base = param.scalar("base")?.unwrap_or(p.base);
                    p.log_slope = param.scalar("logSideSlope")?.unwrap_or(p.log_slope);
                    p.log_offset = param.scalar("logSideOffset")?.unwrap_or(p.log_offset);
                    p.lin_slope = param.scalar("linSideSlope")?.unwrap_or(p.lin_slope);
                    p.lin_offset = param.scalar("linSideOffset")?.unwrap_or(p.lin_offset);
                    if let Some(split) = param.scalar("linSideBreak")? { p = p.with_toe(split, param.scalar("linearSlope")?)?; }
                    params[i] = p;
                }
            }
            Op::Log(params, inverse ^ (style.starts_with("antiLog") || style.ends_with("LogToLin") || style == "logToLin"))
        }
        "ASC_CDL" => {
            let sop = node.child("SOPNode");
            let val = |key, default| -> Result<_> { sop.and_then(|sop| sop.content(key)).map(triplet).transpose().map(|value| value.unwrap_or(default)) };
            let saturation = node.child("SatNode").and_then(|sat| sat.content("Saturation")).map(number).transpose()?.unwrap_or(1.);
            Op::Cdl { slope: val("Slope", [1.; 3])?, offset: val("Offset", [0.; 3])?, power: val("Power", [1.; 3])?, saturation,
                clamp: !style.ends_with("NoClamp"), inverse: inverse ^ style.starts_with("Rev") }
        }
        "GradingRGBCurve" => {
            let mut curves = Vec::with_capacity(4);
            for name in ["Red", "Green", "Blue", "Master"] {
                let curve = node.child(name);
                let points = curve.and_then(|curve| curve.content("ControlPoints")).map(values).transpose()?.unwrap_or_else(|| vec![0., 0., 1., 1.]);
                let (points, remainder) = points.as_chunks::<2>();
                if !remainder.is_empty() { return Err("invalid CLF grading curve points".into()); }
                let slopes = curve.and_then(|curve| curve.content("Slopes")).map(values).transpose()?;
                curves.push(Curve::new(points.to_vec(), slopes)?);
            }
            let reverse = style.ends_with("Rev");
            let logarithmic = transform::grading_curve_logarithmic(style.trim_end_matches("Rev"))?
                && node.attr("lintologBypass") != Some("true");
            Op::Curve { curves: Arc::new(curves.try_into().ok().unwrap()), logarithmic, inverse: inverse ^ reverse }
        }
        "FixedFunction" => transform::fixed(style, &values(node.attr("params").unwrap_or(""))?, inverse, builtin)?,
        other => return Err(format!("unsupported OpenColorIO CLF operation {other}")),
    };
    Ok(Some(op))
}

fn channel(name: Option<&str>) -> Result<std::ops::Range<usize>> {
    Ok(match name { None => 0..3, Some("R" | "r") => 0..1, Some("G" | "g") => 1..2, Some("B" | "b") => 2..3,
        Some("A" | "a") => 3..4, Some(other) => return Err(format!("unknown CLF channel {other:?}")) })
}

pub(super) fn builtin(style: &str, inverse: bool) -> Result<Vec<Op>> {
    static INDEX: LazyLock<HashMap<String, String>> = LazyLock::new(|| {
        archive_member(REFERENCE, "styles.tsv", 1 << 20).ok().and_then(|bytes| String::from_utf8(bytes).ok())
            .map_or_else(HashMap::new, |text| text.lines().filter_map(|line| line.split_once('\t')).map(|(index, style)| (style.to_owned(), index.to_owned())).collect())
    });
    let number = INDEX.get(style).ok_or_else(|| format!("unsupported OpenColorIO BuiltinTransform style {style:?}"))?;
    let bytes = archive_member(REFERENCE, &format!("builtin/{number}.ctf"), MAX_LUT)?;
    let text = std::str::from_utf8(&bytes).map_err(|e| e.to_string())?;
    xml_ops(text, "default", inverse, Some(number)).map_err(|e| format!("OpenColorIO BuiltinTransform {style:?}: {e}"))
}
