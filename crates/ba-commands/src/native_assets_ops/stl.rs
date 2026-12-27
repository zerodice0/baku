//! STL, binary and ASCII. Triangles in the file's own Z-up frame; a facet's
//! stored normal becomes the normal of its three corners.
use super::model::{Mesh, Model};
use glam::Vec3;
use rustc_hash::{FxHashMap, FxHashSet};

/// A reader's model as binary STL in world space.
pub fn write(model: &Model) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    super::mesh_export::model_stl(model, &mut out).map_err(|e| e.to_string())?;
    Ok(out)
}

struct Soup {
    mesh: Mesh,
    seen: FxHashMap<[u32; 3], u32>,
    face_heads: Vec<u32>,
    face_next: Vec<u32>,
    overflow_faces: FxHashSet<[u32; 3]>,
    previous: [([u32; 3], u32); 3],
    facet_normals: bool,
}

impl Soup {
    fn new(name:&str,facet_normals:bool)->Self {
        Self {
            mesh: Mesh::named(name),
            seen: FxHashMap::default(),
            face_heads: Vec::new(),
            face_next: Vec::new(),
            overflow_faces: FxHashSet::default(),
            previous: [([0; 3], u32::MAX); 3],
            facet_normals,
        }
    }

    fn triangle(&mut self, normal: [f32; 3], corners: [[f32; 3]; 3]) {
        // Consecutive facets usually share vertices, so try last facet's
        // indices before looking them up in the full vertex table.
        self.previous = corners.map(|p| {
            let key = p.map(|v| if v == 0. { 0 } else { v.to_bits() });
            let cached = self.previous.iter().find(|&&(point, index)| point == key && index != u32::MAX);
            let index = cached.map_or_else(|| {
                let next = self.mesh.positions.len() as u32;
                *self.seen.entry(key).or_insert_with(|| {
                    self.mesh.positions.push(p);
                    self.face_heads.push(u32::MAX);
                    next
                })
            }, |&(_, index)| index);
            (key, index)
        });
        let ring = self.previous.map(|(_, index)| index);
        let [a, b, c] = ring;
        if a == b || a == c || b == c {
            return;
        }
        // A vertex normally starts only a handful of triangles. Keep those
        // in the already ordered corner column instead of a mesh-wide hash.
        let head = &mut self.face_heads[a as usize];
        let mut next = *head;
        let mut scanned = 0;
        while next != u32::MAX && scanned < 8 {
            let index = next as usize;
            if self.mesh.corners[3 * index + 1..3 * index + 3] == [b, c] {
                return;
            }
            next = self.face_next[index];
            scanned += 1;
        }
        if scanned < 8 {
            let index = self.face_next.len() as u32;
            self.face_next.push(*head);
            *head = index;
        } else if self.overflow_faces.insert(ring) {
            self.face_next.push(u32::MAX);
        } else {
            return;
        }
        self.mesh.push_face(&ring);
        if self.facet_normals {
            self.mesh.sharp_faces.get_or_insert_with(Vec::new).push(true);
            self.mesh.normals.extend([Vec3::from_array(normal).normalize_or_zero().to_array(); 3]);
        }
    }
}

fn binary(bytes:&[u8],name:&str,facet_normals:bool)->Result<Model,String> {
    let count = u32::from_le_bytes(bytes[80..84].try_into().unwrap()) as usize;
    let body = &bytes[84..];
    if body.len() / 50 < count {
        return Err(format!(
            "the STL header declares {count} triangles but the file holds {}",
            body.len() / 50
        ));
    }
    let mut soup = Soup::new(name, facet_normals);
    if let Some(corners) = count.checked_mul(3) {
        soup.mesh.corners.reserve(corners);
        if facet_normals {
            soup.mesh.normals.reserve(corners);
        }
    }
    soup.mesh.face_offsets.reserve(count.saturating_add(1));
    soup.face_next.reserve(count);
    for record in &body.as_chunks::<50>().0[..count] {
        let words = record.as_chunks::<4>().0;
        let xyz = |i: usize| [words[i], words[i + 1], words[i + 2]].map(f32::from_le_bytes);
        let normal = if facet_normals { xyz(0) } else { [0.; 3] };
        soup.triangle(normal, [xyz(3), xyz(6), xyz(9)]);
    }
    Ok(Model {
        meshes: vec![soup.mesh],
        ..Default::default()
    })
}

fn ascii(text:&str,name:&str,facet_normals:bool)->Result<Model,String> {
    let mut model = Model::default();
    let mut soup=Soup::new(name,facet_normals);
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
                        .push(std::mem::replace(&mut soup,Soup::new(name,facet_normals)).mesh);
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

#[test]
fn parity_files_stl_deduplicates_dense_vertex_fans_in_file_order() {
    let facet = |a: usize, b: usize| {
        format!("facet normal 0 0 1\nouter loop\nvertex 0 0 0\nvertex {a} 1 0\nvertex {b} 0 0\nendloop\nendfacet\n")
    };
    let mut source = "solid Fan\n".to_owned();
    for n in 1..=12 {
        source.push_str(&facet(n, n));
    }
    source.push_str(&facet(12, 12));
    source.push_str(&facet(1, 1));
    let model = read_with_facets(source.as_bytes(), "Fan", true).unwrap();
    let mesh = &model.meshes[0];
    assert_eq!(mesh.face_count(), 12);
    assert_eq!(mesh.corners[..3], [0, 1, 2]);
    assert_eq!(mesh.corners[33..], [0, 23, 24]);
    assert_eq!(mesh.normals[35], [0., 0., 1.]);
}

/// Read a binary or ASCII STL; one mesh per solid, vertices welded by position.
pub fn read(bytes:&[u8],name:&str)->Result<Model,String> {
    read_with_facets(bytes,name,false)
}

pub(super) fn read_with_facets(bytes:&[u8],name:&str,facet_normals:bool)->Result<Model,String> {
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
        binary(bytes,name,facet_normals)?
    } else {
        ascii(&String::from_utf8_lossy(bytes),name,facet_normals)?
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
