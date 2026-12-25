//! STL, binary and ASCII. Triangles in the file's own Z-up frame; a facet's
//! stored normal becomes the normal of its three corners.
use super::model::{Mesh, Model};
use glam::{DMat3, Vec3};
use std::{borrow::Cow, collections::HashMap, io::{self, Write}};

#[derive(Default)]
struct Triangulation {
    points: Vec<(f64, f64)>,
    indices: Vec<usize>,
    output: Vec<[u32; 3]>,
}

/// Ear-clipping triangulation for a polygon ring in 3D (handles concave n-gons
/// without producing inverted/overlapping fan triangles).
fn triangulate_ring<'a>(
    ring: &[u32],
    positions: &[[f32; 3]],
    scratch: &'a mut Triangulation,
) -> &'a [[u32; 3]] {
    let Triangulation { points: pts, indices: idx, output: out } = scratch;
    out.clear();
    let n = ring.len();
    if n < 3 {
        return out;
    }
    if n == 3 {
        out.push([ring[0], ring[1], ring[2]]);
        return out;
    }
    // Newell normal for projection plane.
    let mut normal = Vec3::ZERO;
    for i in 0..n {
        let a = Vec3::from_array(positions[ring[i] as usize]);
        let b = Vec3::from_array(positions[ring[(i + 1) % n] as usize]);
        normal.x += (a.y - b.y) * (a.z + b.z);
        normal.y += (a.z - b.z) * (a.x + b.x);
        normal.z += (a.x - b.x) * (a.y + b.y);
    }
    let abs = normal.abs();
    let project = |p: [f32; 3]| -> (f64, f64) {
        if abs.x >= abs.y && abs.x >= abs.z {
            if normal.x >= 0.0 {
                (f64::from(p[1]), f64::from(p[2]))
            } else {
                (f64::from(p[2]), f64::from(p[1]))
            }
        } else if abs.y >= abs.z {
            if normal.y >= 0.0 {
                (f64::from(p[2]), f64::from(p[0]))
            } else {
                (f64::from(p[0]), f64::from(p[2]))
            }
        } else if normal.z >= 0.0 {
            (f64::from(p[0]), f64::from(p[1]))
        } else {
            (f64::from(p[1]), f64::from(p[0]))
        }
    };
    pts.clear();
    pts.extend(ring.iter().map(|&v| project(positions[v as usize])));
    let cross = |a: (f64, f64), b: (f64, f64), c: (f64, f64)| {
        (b.0 - a.0) * (c.1 - a.1) - (b.1 - a.1) * (c.0 - a.0)
    };
    let in_tri = |p: (f64, f64), a: (f64, f64), b: (f64, f64), c: (f64, f64)| {
        let c1 = cross(a, b, p);
        let c2 = cross(b, c, p);
        let c3 = cross(c, a, p);
        c1 >= -1e-12 && c2 >= -1e-12 && c3 >= -1e-12
    };
    idx.clear();
    idx.extend(0..n);
    let mut guard = 0usize;
    while idx.len() > 3 && guard < idx.len() * idx.len() + 4 {
        guard += 1;
        let m = idx.len();
        let mut clipped = false;
        for i in 0..m {
            let ia = idx[(i + m - 1) % m];
            let ib = idx[i];
            let ic = idx[(i + 1) % m];
            if cross(pts[ia], pts[ib], pts[ic]) <= 1e-12 {
                continue;
            }
            let any_inside = idx
                .iter()
                .copied()
                .any(|k| k != ia && k != ib && k != ic && in_tri(pts[k], pts[ia], pts[ib], pts[ic]));
            if !any_inside {
                out.push([ring[ia], ring[ib], ring[ic]]);
                idx.remove(i);
                clipped = true;
                break;
            }
        }
        if !clipped {
            // Degenerate fallback: fan remaining vertices.
            for i in 1..idx.len() - 1 {
                out.push([ring[idx[0]], ring[idx[i]], ring[idx[i + 1]]]);
            }
            return out;
        }
    }
    if idx.len() == 3 {
        out.push([ring[idx[0]], ring[idx[1]], ring[idx[2]]]);
    }
    out
}

/// STL uses only positions and face winding. Transform the position array
/// once when necessary, without touching any other mesh attribute.
fn facets(model: &Model, mut emit: impl FnMut([Vec3; 4]) -> io::Result<()>) -> io::Result<()> {
    let mut scratch = Triangulation::default();
    let mut reversed = Vec::new();
    for mesh in &model.meshes {
        let transform = mesh.matrix();
        let mirrored = DMat3::from_mat4(transform.as_dmat4()).determinant() < 0.;
        let positions: Cow<'_, [[f32; 3]]> = if mesh.transform == ba_scene_graph::IDENTITY {
            Cow::Borrowed(&mesh.positions)
        } else {
            Cow::Owned(mesh.positions.iter().map(|&p| transform.transform_point3(p.into()).to_array()).collect())
        };
        for face in mesh.faces() {
            let mut ring = &mesh.corners[face];
            if mirrored && ring.len() > 1 {
                reversed.clear();
                reversed.push(ring[0]);
                reversed.extend(ring[1..].iter().rev().copied());
                ring = &reversed;
            }
            for tri in triangulate_ring(ring, &positions, &mut scratch) {
                let [a, b, c] = tri.map(|v| Vec3::from_array(positions[v as usize]));
                let normal = (b - a).cross(c - a).normalize_or_zero();
                emit([normal, a, b, c])?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
pub fn write(model: &Model) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    write_binary_to(model, &mut out).map_err(|e| e.to_string())?;
    Ok(out)
}

/// Binary STL of every mesh in world space. Polygons are triangulated.
pub fn write_binary_to(model: &Model, mut out: impl Write) -> io::Result<()> {
    let count = u32::try_from(model.triangle_count()).map_err(|_| io::Error::new(
        io::ErrorKind::InvalidInput, "an STL file holds at most 4294967295 triangles",
    ))?;
    let mut header = [0u8; 84];
    header[..15].copy_from_slice(b"Baku binary STL");
    header[80..].copy_from_slice(&count.to_le_bytes());
    out.write_all(&header)?;
    facets(model, |vertices| {
        let mut wire = [0; 50];
        for (slot, value) in wire[..48].as_chunks_mut::<4>().0.iter_mut()
            .zip(vertices.iter().flat_map(Vec3::to_array))
        {
            *slot = value.to_le_bytes();
        }
        out.write_all(&wire)
    })
}

/// ASCII STL of every mesh in world space.
pub fn write_ascii_to(model: &Model, solid_name: &str, mut out: impl Write) -> io::Result<()> {
    let clean = solid_name.chars().map(|c| if c.is_control() { '_' } else { c }).collect::<String>();
    let name = if clean.trim().is_empty() { "Baku" } else { clean.trim() };
    writeln!(out, "solid {name}")?;
    facets(model, |[n, a, b, c]| {
        writeln!(out, "  facet normal {:e} {:e} {:e}\n    outer loop", n.x, n.y, n.z)?;
        for v in [a, b, c] {
            writeln!(out, "      vertex {:e} {:e} {:e}", v.x, v.y, v.z)?;
        }
        out.write_all(b"    endloop\n  endfacet\n")
    })?;
    writeln!(out, "endsolid {name}")
}

struct Soup {
    mesh: Mesh,
    seen: HashMap<[u32; 3], u32>,
}

impl Soup {
    fn new(name: &str) -> Self {
        Self {
            mesh: Mesh::named(name),
            seen: HashMap::new(),
        }
    }

    fn triangle(&mut self, _normal: [f32; 3], corners: [[f32; 3]; 3]) {
        let ring = corners.map(|p| {
            let key = p.map(|v| if v == 0. { 0 } else { v.to_bits() });
            let next = self.mesh.positions.len() as u32;
            *self.seen.entry(key).or_insert_with(|| {
                self.mesh.positions.push(p);
                next
            })
        });
        // Match Blender 5.3 wm.stl_import default (use_facet_normal = false):
        // do not attach stored facet normals as custom split normals.
        self.mesh.push_face(&ring);
    }
}

fn binary(bytes: &[u8], name: &str) -> Result<Model, String> {
    let count = u32::from_le_bytes(bytes[80..84].try_into().unwrap()) as usize;
    let body = &bytes[84..];
    if body.len() / 50 < count {
        return Err(format!(
            "the STL header declares {count} triangles but the file holds {}",
            body.len() / 50
        ));
    }
    let mut soup = Soup::new(name);
    for record in body.as_chunks::<50>().0.iter().take(count) {
        let mut values = [0f32; 12];
        for (value, chunk) in values.iter_mut().zip(record.as_chunks::<4>().0) {
            *value = f32::from_le_bytes(*chunk);
        }
        let v = |i: usize| [values[i], values[i + 1], values[i + 2]];
        soup.triangle(v(0), [v(3), v(6), v(9)]);
    }
    Ok(Model {
        meshes: vec![soup.mesh],
        ..Default::default()
    })
}

fn ascii(text: &str, name: &str) -> Result<Model, String> {
    let mut model = Model::default();
    let mut soup = Soup::new(name);
    let mut normal = [0.0; 3];
    let mut ring: Vec<[f32; 3]> = Vec::new();
    let triple = |fields: &[&str], line: usize| -> Result<[f32; 3], String> {
        let mut out = [0.0; 3];
        if fields.len() < 3 {
            return Err(format!("STL line {line}: expected three numbers"));
        }
        for (slot, field) in out.iter_mut().zip(fields) {
            *slot = field
                .parse()
                .map_err(|_| format!("STL line {line}: '{field}' is not a number"))?;
        }
        Ok(out)
    };
    for (number, line) in text.lines().enumerate() {
        let number = number + 1;
        // Keywords are written in either case.
        let lower = line.to_ascii_lowercase();
        let keys: Vec<&str> = lower.split_whitespace().collect();
        let fields: Vec<&str> = line.split_whitespace().collect();
        match (keys.as_slice(), fields.as_slice()) {
            (["solid", ..], [_, rest @ ..]) => {
                if soup.mesh.face_count() > 0 {
                    model
                        .meshes
                        .push(std::mem::replace(&mut soup, Soup::new(name)).mesh);
                }
                soup.mesh.name = if rest.is_empty() {
                    name.to_owned()
                } else {
                    rest.join(" ")
                };
            }
            (["facet", "normal", ..], [_, _, rest @ ..]) => normal = triple(rest, number)?,
            (["vertex", ..], [_, rest @ ..]) => ring.push(triple(rest, number)?),
            (["endloop", ..], _) => {
                // A loop of more than three vertices is fanned, as its facet is planar.
                for i in 1..ring.len().saturating_sub(1) {
                    soup.triangle(normal, [ring[0], ring[i], ring[i + 1]]);
                }
                ring.clear();
            }
            _ => {}
        }
    }
    if soup.mesh.face_count() > 0 {
        model.meshes.push(soup.mesh);
    }
    Ok(model)
}

/// Read a binary or ASCII STL; one mesh per solid, vertices welded by position.
pub fn read(bytes: &[u8], name: &str) -> Result<Model, String> {
    // A binary file may begin with "solid" too: its length decides.
    let binary_len = (bytes.len() >= 84)
        .then(|| 84 + u64::from(u32::from_le_bytes(bytes[80..84].try_into().unwrap())) * 50);
    let text = bytes
        .trim_ascii_start()
        .get(..5)
        .is_some_and(|head| head.eq_ignore_ascii_case(b"solid"))
        && !bytes.contains(&0);
    let mut model = if binary_len == Some(bytes.len() as u64) || !text {
        if bytes.len() < 84 {
            return Err("the STL file is shorter than its 84-byte header".into());
        }
        binary(bytes, name)?
    } else {
        ascii(&String::from_utf8_lossy(bytes), name)?
    };
    if model.meshes.iter().all(|mesh| mesh.face_count() == 0) {
        return Err("the STL file has no triangles".into());
    }
    model.sanitize()?;
    model.meshes.retain(|mesh| mesh.face_count() > 0);
    if model.meshes.is_empty() {
        return Err("the STL file has only degenerate triangles".into());
    }
    Ok(model)
}
