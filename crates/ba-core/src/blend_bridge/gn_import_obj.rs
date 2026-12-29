//! Geometry-only OBJ import. Unlike scene import, it does not transform axes
//! or create material datablocks; the outputs are instances at identity.
use super::{charge, gn_curves, mesh_nodes::{Data, Domain, Geo, Instances, Storage}, simzone, Frame, Interp, Value};
use anyhow::{Context, Result, ensure};
use glam::{Mat4, Vec3};
use std::{borrow::Cow, collections::{HashMap, HashSet}, fs::File, io::Read, path::{Path, PathBuf}, rc::Rc};

#[derive(Clone, Copy)]
struct Corner { vertex: usize, uv: Option<usize>, normal: Option<usize> }

#[derive(Default)]
struct Element {
    corners: Vec<Corner>,
    ends: Vec<usize>,
    lines: Vec<[usize; 2]>,
    sharp: Vec<bool>,
    materials: Vec<i32>,
    curve: Option<Curve>,
}

#[derive(Default)]
struct Curve { points: Vec<usize>, knots: Vec<f32>, degree: usize }

impl Element {
    fn has_elements(&self) -> bool { !self.ends.is_empty() || !self.lines.is_empty() || self.curve.is_some() }
}

#[derive(Default)]
struct Vertices {
    positions: Vec<[f32; 3]>,
    uv: Vec<[f32; 2]>,
    normals: Vec<[f32; 3]>,
    rgb: HashMap<usize, [f32; 3]>,
    weights: HashMap<usize, f32>,
}

fn resolve(raw: &str, len: usize) -> Option<usize> {
    let index = raw.parse::<isize>().ok()?;
    let index = if index < 0 { len.checked_add_signed(index)? } else { usize::try_from(index).ok()?.checked_sub(1)? };
    (index < len).then_some(index)
}

fn corner(token: &str, vertices: &Vertices) -> Option<Corner> {
    let mut values = token.split('/');
    Some(Corner {
        vertex: resolve(values.next()?, vertices.positions.len())?,
        uv: values.next().and_then(|v| resolve(v, vertices.uv.len())),
        normal: values.next().and_then(|v| resolve(v, vertices.normals.len())),
    })
}

fn srgb(v: f32) -> f32 {
    if v < 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
}

pub(super) fn edges(geo: &mut Geo, explicit: impl ExactSizeIterator<Item = [i32; 2]>) {
    let mut edge_ids = HashMap::with_capacity(explicit.len() + geo.corner_verts.len() / 2);
    let mut add = |a, b| {
        let key = if a < b { [a, b] } else { [b, a] };
        *edge_ids.entry(key).or_insert_with(|| {
            let id = geo.edges.len() as i32;
            geo.edges.push(key);
            id
        })
    };
    for [a, b] in explicit { if a != b { add(a, b); } }
    for bounds in geo.face_offsets.windows(2) {
        let face = &geo.corner_verts[bounds[0] as usize..bounds[1] as usize];
        geo.corner_edges.extend(face.iter().zip(face.iter().cycle().skip(1)).map(|(&a,&b)| add(a,b)));
    }
}

fn mesh(element: Element, v: &Vertices, point_only: bool, remaining: &mut usize) -> Result<Option<Rc<Geo>>> {
    let mut points: Vec<usize> = if point_only {
        (0..v.positions.len()).collect()
    } else {
        let mut set = HashSet::new();
        set.extend(element.corners.iter().map(|c| c.vertex));
        set.extend(element.lines.iter().flatten().copied());
        set.into_iter().collect()
    };
    if points.is_empty() { return Ok(None); }
    charge(remaining, points.len().max(element.corners.len()).max(element.lines.len()))?;
    points.sort_unstable();
    let local: HashMap<usize, i32> = points.iter().enumerate().map(|(index, &global)| (global, index as i32)).collect();
    let mut geo = Geo {
        positions: points.iter().map(|&i| v.positions[i]).collect(),
        corner_verts: element.corners.iter().map(|c| local[&c.vertex]).collect(),
        face_offsets: if element.ends.is_empty() { Default::default() } else {
            std::iter::once(0).chain(element.ends.iter().map(|&n| n as i32)).collect()
        },
        complete: true,
        ..Geo::default()
    };
    edges(&mut geo, element.lines.iter().map(|&[a, b]| [local[&a], local[&b]]));
    if !points.is_empty() && points.iter().all(|i| v.rgb.contains_key(i)) {
        geo.set_attr(".ba_col_rgb.Color", Domain::Point, Data::Vector(points.iter().map(|i| v.rgb[i]).collect()), Storage::Array);
    }
    if element.corners.iter().any(|c| c.uv.is_some()) {
        geo.active_uv = Some("UVMap".into());
        let uv = element.corners.iter().map(|c| {
            let [u, v_coord] = c.uv.map_or([0.0; 2], |i| v.uv[i]);
            [u, v_coord, 0.0]
        }).collect();
        geo.set_attr(".ba_uv.UVMap", Domain::Corner, Data::Vector(uv), Storage::Array);
    }
    if element.corners.iter().any(|c| c.normal.is_some()) {
        let mut normals = Vec::with_capacity(element.corners.len());
        for bounds in geo.face_offsets.windows(2) {
            let face = &element.corners[bounds[0] as usize..bounds[1] as usize];
            let mut normal = Vec3::ZERO;
            for (a, b) in face.iter().zip(face.iter().cycle().skip(1)) {
                normal += Vec3::from_array(v.positions[a.vertex]).cross(Vec3::from_array(v.positions[b.vertex]));
            }
            let normal = normal.normalize_or_zero().to_array();
            normals.extend(face.iter().map(|c| c.normal.map_or(normal, |n| v.normals[n])));
        }
        geo.custom_normals = true;
        geo.set_attr("custom_normal", Domain::Corner, Data::Vector(normals), Storage::Array);
    } else if element.sharp.contains(&true) {
        geo.set_attr("sharp_face", Domain::Face, Data::Bool(element.sharp), Storage::Array);
    }
    if !element.materials.is_empty() {
        geo.set_attr("material_index", Domain::Face, Data::Int(element.materials), Storage::Array);
    }
    Ok(Some(Rc::new(geo)))
}

fn spline(mut c: Curve, v: &Vertices, remaining: &mut usize) -> Result<Option<Rc<Geo>>> {
    if c.points.is_empty() { return Ok(None); }
    let order = c.degree.max(1).min(c.points.len().saturating_sub(1).max(1)).min(126) + 1;
    let count = c.points.len();
    let mut runs: Vec<usize> = Vec::new();
    let mut last = None;
    for knot in &c.knots {
        if last == Some(*knot) { *runs.last_mut().unwrap() += 1; } else { runs.push(1); last = Some(*knot); }
    }
    let degree = order - 1;
    let (mode, repeat) = if c.knots.is_empty() {
        (0,0)
    } else {
        ensure!(c.knots.len() == count+order && c.knots.iter().all(|x| x.is_finite())
            && c.knots.windows(2).all(|w| w[0] <= w[1]), "invalid OBJ NURBS knot vector");
        let clamped = |a: usize,b: Option<usize>| a == order || a == 1 && b == Some(degree);
        let first = runs[0];
        let last = *runs.last().unwrap();
        let endpoint = clamped(first,runs.get(1).copied()) && clamped(last,runs.iter().rev().nth(1).copied());
        let bezier = order > 2 && runs.len() >= 2
            && (first >= order || first == 1 && runs[1] >= degree)
            && if runs.len() == 2 { first == order } else {
                let penultimate = runs[runs.len()-2];
                (last == order || last != 1 || penultimate == degree)
                    && (last == order + (count-1)%degree || last == 1 && penultimate >= degree)
                    && runs[1..runs.len()-1].iter().all(|&n| n == degree)
            };
        let offset = if endpoint { 2*degree-usize::from(first==1)-usize::from(last==1) } else { 0 };
        let relative_eq = |a: f32,b: f32| (b-a).abs() < a*1e-4;
        let uniform = c.knots.len() == runs.len()+offset && {
            let core = c.knots.get(offset..c.knots.len().saturating_sub(offset)).unwrap_or(&[]);
            core.len() != 2 && core.windows(2).next().is_none_or(|w| {
                let first = w[1]-w[0];
                core.windows(2).skip(1).all(|w| relative_eq(w[1]-w[0],first))
            })
        };
        let mode = if bezier { 3 } else if !uniform { 4 } else { i32::from(endpoint) };
        let head = &c.knots[1..order];
        let multiplicity = head.iter().take_while(|&&k| k == head[0]).count();
        let repeat = order-multiplicity;
        let cyclic = mode != 4 && count > degree && count >= repeat && c.points[..repeat] == c.points[count-repeat..]
            && first <= order && last <= order && runs.iter().skip(1).take(runs.len().saturating_sub(2)).all(|&m| m <= degree)
            && (endpoint || c.knots.windows(2).zip(c.knots[c.knots.len()-(2*degree+1)..].windows(2))
                .all(|(head,tail)| relative_eq(head[1]-head[0],tail[1]-tail[0])));
        (mode, if cyclic { repeat } else { 0 })
    };
    let cyclic = repeat != 0;
    if cyclic { c.points.truncate(count - repeat); }
    charge(remaining, c.points.len())?;
    let mut geo = gn_curves::poly(c.points.iter().map(|&i| v.positions[i]).collect(), cyclic);
    geo.set_attr("curve_type", Domain::Face, Data::Int(vec![3]), Storage::Single);
    geo.set_attr("nurbs_order", Domain::Face, Data::Int(vec![order as i32]), Storage::Single);
    geo.set_attr("knots_mode", Domain::Face, Data::Int(vec![mode]), Storage::Single);
    if mode == 4 {
        charge(remaining,c.knots.len())?;
        geo.curves.as_mut().unwrap().knots.insert(0,Rc::from(c.knots));
    }
    geo.set_attr("resolution", Domain::Face, Data::Int(vec![12]), Storage::Single);
    let any_weight = c.points.iter().any(|i| v.weights.contains_key(i));
    let (weights, storage) = if any_weight {
        (c.points.iter().map(|i| v.weights.get(i).copied().unwrap_or(1.0)).collect(), Storage::Array)
    } else { (vec![1.0; c.points.len()], Storage::Single) };
    geo.set_attr("nurbs_weight", Domain::Point, Data::Float(weights), storage);
    Ok(Some(Rc::new(geo)))
}

fn parse(text: &str, remaining: &mut usize) -> Result<Geo> {
    let mut vertices = Vertices::default();
    let mut elements = Vec::new();
    let mut state = Element::default();
    let mut materials = HashMap::new();
    let mut material = 0;
    let mut smooth = false;
    let mut mrgb_index = 0;
    let mut mrgb_continued = false;
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        let mut logical = Cow::Borrowed(line.trim_end());
        while logical.ends_with('\\') {
            let Some(next) = lines.next() else { break; };
            let buffer = logical.to_mut();
            buffer.pop();
            buffer.push(' ');
            buffer.push_str(next.trim_end());
        }
        let line = logical.trim();
        if let Some(mrgb) = line.strip_prefix("#MRGB") {
            let mrgb = mrgb.trim().as_bytes();
            let count = mrgb.len() / 8;
            if !mrgb_continued { mrgb_index = vertices.rgb.keys().filter(|&&i| i < vertices.positions.len()).count(); }
            for chunk in mrgb.chunks_exact(8).take(vertices.positions.len().saturating_sub(mrgb_index)) {
                let rgb = std::str::from_utf8(chunk).ok().and_then(|s| u32::from_str_radix(s, 16).ok());
                if let Some(rgb) = rgb {
                    let rgb = [16, 8, 0].map(|shift| srgb(((rgb >> shift) & 255) as f32 / 255.0));
                    vertices.rgb.insert(mrgb_index, rgb);
                }
                mrgb_index += 1;
            }
            mrgb_continued = count > 0;
            continue;
        }
        if !line.starts_with('#') { mrgb_continued = false; }
        let mut fields = line.split('#').next().unwrap_or_default().split_whitespace();
        let Some(command) = fields.next() else { continue; };
        match command {
            "v" => {
                let mut number = || fields.next().and_then(|s| s.parse::<f32>().ok());
                let point = std::array::from_fn(|_| number().unwrap_or(0.0));
                let index = vertices.positions.len();
                vertices.positions.push(point);
                if let Some(a) = number() {
                    if let (Some(b), Some(c)) = (number(), number()) {
                        if a >= 0.0 && b >= 0.0 && c >= 0.0 { vertices.rgb.insert(index, [a,b,c].map(srgb)); }
                    } else if a > 0.0 { vertices.weights.insert(index, a); }
                }
            }
            "vt" | "vn" => {
                let mut number = || fields.next().and_then(|s| s.parse::<f32>().ok()).unwrap_or(0.0);
                let x = number();
                let y = number();
                if command == "vt" { vertices.uv.push([x, y]); }
                else { vertices.normals.push(Vec3::new(x,y,number()).normalize_or_zero().to_array()); }
            }
            "o" => {
                if state.has_elements() { elements.push(std::mem::take(&mut state)); materials.clear(); }
                material = 0;
                smooth = false;
            }
            "s" => smooth = fields.next().is_some_and(|s| !matches!(s, "0" | "off")),
            "usemtl" => {
                let name = line[command.len()..].trim();
                material = if let Some(&index) = materials.get(name) { index } else {
                    let index = materials.len() as i32;
                    materials.insert(name.to_owned(), index);
                    index
                };
            }
            "f" => {
                let start = state.corners.len();
                for token in fields {
                    let Some(corner) = corner(token, &vertices) else { state.corners.truncate(start); break; };
                    state.corners.push(corner);
                }
                state.corners.dedup_adjacent_by_vertex(start);
                match state.corners.len() - start {
                    2 => {
                        state.lines.push([state.corners[start].vertex, state.corners[start+1].vertex]);
                        state.corners.truncate(start);
                    }
                    3.. => {
                        state.ends.push(state.corners.len());
                        state.sharp.push(!smooth);
                        state.materials.push(material);
                    }
                    _ => state.corners.truncate(start),
                }
            }
            "l" => {
                let mut last = None;
                for token in fields {
                    let next = corner(token, &vertices).map(|c| c.vertex);
                    if let (Some(a),Some(b)) = (last,next) { state.lines.push([a,b]); }
                    last = next;
                }
            }
            "cstype" => {
                if matches!(fields.next(), Some("bspline")) || line.ends_with("rat bspline") {
                    if state.has_elements() { elements.push(std::mem::take(&mut state)); }
                    state.curve = Some(Curve { degree: 3, ..Curve::default() });
                }
            }
            "deg" => if let Some(c) = &mut state.curve {
                c.degree = fields.next().and_then(|s| s.parse().ok()).unwrap_or(3);
            },
            "curv" => if let Some(c) = &mut state.curve {
                c.points.extend(fields.skip(2).filter_map(|s| resolve(s, vertices.positions.len())));
            },
            "parm" => if let Some(c) = &mut state.curve && fields.next() == Some("u") {
                c.knots.extend(fields.filter_map(|s| s.parse::<f32>().ok()));
            },
            _ => (),
        }
    }
    let point_only = elements.is_empty() && !state.has_elements();
    elements.push(state);
    let mut references = Vec::with_capacity(elements.len());
    for mut element in elements {
        references.push(match element.curve.take() {
            Some(curve) => spline(curve, &vertices, remaining)?,
            None => mesh(element, &vertices, point_only, remaining)?,
        });
    }
    let instances = Instances {
        handles: (0..references.len() as i32).collect(),
        transforms: vec![Mat4::IDENTITY; references.len()],
        references,
        attrs: Vec::new(),
    };
    Ok(Geo { instances: Some(instances), complete: true, ..Geo::default() })
}

trait FaceCorners {
    fn dedup_adjacent_by_vertex(&mut self, start: usize);
}

impl FaceCorners for Vec<Corner> {
    fn dedup_adjacent_by_vertex(&mut self, start: usize) {
        if self.len() == start { return; }
        let mut write = start + 1;
        for read in write..self.len() {
            if self[read].vertex != self[write-1].vertex {
                self[write] = self[read];
                write += 1;
            }
        }
        if write > start + 1 && self[start].vertex == self[write-1].vertex { write -= 1; }
        self.truncate(write);
    }
}

impl Interp<'_, '_> {
    pub(super) fn geometry_path(&self, input: &str) -> Result<PathBuf> {
        ensure!(simzone::external_reads_allowed(), "external geometry access is disabled in file scripts");
        let relative = input.strip_prefix("//");
        let path = Path::new(relative.unwrap_or(input));
        ensure!(relative.is_none() || !path.is_absolute(), "invalid Blender-relative geometry path");
        Ok(if path.is_absolute() { path.into() } else {
            self.context.and_then(|c| c.simzone_dir)
                .context("relative geometry path requires a saved scene directory")?.join(path)
        })
    }

    pub(super) fn open_geometry(&self, path: &Path) -> Result<File> {
        crate::blend_bridge::note_external_lookup();
        let canonical = path.canonicalize().with_context(|| format!("cannot open geometry '{}'", path.display()))?;
        ensure!(self.file.root_bound().is_none_or(|root| canonical.starts_with(root)), "geometry input is outside the authorized file root");
        let file = File::open(&canonical).with_context(|| format!("cannot open geometry '{}'", path.display()))?;
        ensure!(file.metadata()?.is_file(), "geometry input is not a regular file");
        Ok(file)
    }

    pub(super) fn import_obj(&mut self, frame: &Rc<Frame>, index: usize) -> Result<Value> {
        let input = self.text(frame, index, "Path")?;
        if input.is_empty() { return Ok(Value::Geo(None)); }
        let path = self.geometry_path(&input)?;
        if let Some(geo) = self.obj_imports.get(&path) { return Ok(Value::Geo(Some(geo.clone()))); }
        let file = self.open_geometry(&path)?;
        let limit = self.remaining.saturating_mul(48).min(512 * 1024 * 1024);
        let mut bytes = Vec::new();
        file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
        ensure!(bytes.len() <= limit, "OBJ exceeds the evaluation work limit");
        charge(self.remaining, bytes.len().div_ceil(48))?;
        let text = String::from_utf8_lossy(&bytes);
        let geo = Rc::new(parse(&text, self.remaining)?);
        self.obj_imports.insert(path, geo.clone());
        Ok(Value::Geo(Some(geo)))
    }
}
