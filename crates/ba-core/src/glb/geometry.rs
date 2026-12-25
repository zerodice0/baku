use super::{CustomAttributeNote, ExportOptions, MaterialNotes, MeshDeformationNote, MeshNote, compute_tangents, stats};
use anyhow::{Context, Result, ensure};
use ba_scene_graph::{Entity, Id, Mesh};
use glam::{DMat3, DVec3, Vec3};
use rustc_hash::{FxHashMap, FxHasher};
use serde_json::{Value, json};
use std::{collections::{BTreeMap, hash_map::Entry}, hash::Hasher, ops::Range};

pub(super) struct Accessor {
    pub name: Option<String>,
    pub morph: bool,
    pub len: usize,
    pub json: Value,
}

pub(super) struct Primitive {
    pub slot: usize,
    pub lines: bool,
    pub uv: bool,
    pub bytes: Range<usize>,
    pub accessors: Vec<Accessor>,
}

pub(super) struct Prepared {
    pub bytes: Vec<u8>,
    pub primitives: Vec<Primitive>,
    pub stats: stats::Stats,
}

pub(super) struct Work {
    pub geometry: Prepared,
    pub error: Option<anyhow::Error>,
}

impl Prepared {
    pub fn retained_bytes(&self) -> usize {
        self.bytes.capacity() + self.primitives.iter().map(|p| p.accessors.len() * 512).sum::<usize>()
    }
}

fn bits(x: f32) -> u32 {
    if x == 0. { 0 } else { x.to_bits() }
}

/// Geometry without per-object deformation or material-dependent textures can
/// share a prepared binary chunk even when its mesh and material IDs differ.
#[derive(Clone, Copy)]
pub(super) struct Reusable<'a> {
    mesh: &'a Mesh,
    uv_layers: &'a [ba_scene_graph::MeshArray<[f32; 2]>],
    transform: [u32; 12],
    slots: usize,
    fingerprint: u64,
}

impl<'a> Reusable<'a> {
    pub fn new(
        mesh: &'a Mesh, note: Option<&'a MeshNote>, slots: &[Id],
        materials: &MaterialNotes, transform: [f32; 12],
    ) -> Option<Self> {
        if note.is_some_and(|note| {
            note.lines.is_some() || !note.colors.is_empty() || !note.custom.is_empty()
                || !note.deformation.influences.is_empty() || !note.deformation.morphs.is_empty()
        }) || slots.iter().any(|id| materials.get(id).is_some_and(|m| m.textured() || m.normal.is_some())) {
            return None;
        }
        let uv_layers = note.map_or(&[][..], |note| note.uv_layers.as_slice());
        let transform = transform.map(f32::to_bits);
        // Sample the streams rather than reading all of them just to reject a
        // cache miss. A hit still compares every byte that can affect output.
        fn sample<const N: usize>(
            hash: &mut FxHasher, rows: &[[f32; N]],
        ) {
            hash.write_usize(rows.len());
            for row in [rows.first(), rows.get(rows.len() / 2), rows.last()].into_iter().flatten() {
                for value in row {
                    hash.write_u32(value.to_bits());
                }
            }
        }
        let mut hash = FxHasher::default();
        hash.write_usize(mesh.indices.len());
        if let Some(triangle) = mesh.indices.get(mesh.indices.len() / 2) {
            for &vertex in triangle {
                hash.write_u32(vertex);
            }
        }
        hash.write_usize(mesh.tri_material.len());
        hash.write_usize(uv_layers.len());
        sample(&mut hash, mesh.positions.as_slice());
        sample(&mut hash, mesh.normals.as_slice());
        sample(&mut hash, mesh.uv.as_slice());
        for layer in uv_layers {
            sample(&mut hash, layer);
        }
        Some(Self { mesh, uv_layers, transform, slots: slots.len(), fingerprint: hash.finish() })
    }

    pub fn matches(self, other: Self) -> bool {
        fn same_floats<const N: usize>(a: &[[f32; N]], b: &[[f32; N]]) -> bool {
            std::ptr::eq(a, b) || bytemuck::cast_slice::<f32, u8>(a.as_flattened())
                == bytemuck::cast_slice::<f32, u8>(b.as_flattened())
        }
        let (a, b) = (self.mesh, other.mesh);
        self.fingerprint == other.fingerprint && self.slots == other.slots && self.transform == other.transform
            && (std::ptr::eq(a, b)
                || (a.corner_normals == b.corner_normals && a.indices == b.indices
                    && a.tri_material == b.tri_material && same_floats(&a.positions, &b.positions)
                    && same_floats(&a.normals, &b.normals) && same_floats(&a.uv, &b.uv)))
            && (std::ptr::eq(self.uv_layers, other.uv_layers) || (self.uv_layers.len() == other.uv_layers.len()
                && self.uv_layers.iter().zip(other.uv_layers).all(|(a, b)| same_floats(a, b))))
    }
}

struct Layers<'a> {
    uv: Vec<&'a [[f32; 2]]>,
    colors: Vec<&'a [[f32; 4]]>,
    custom: Vec<&'a CustomAttributeNote>,
}

impl Layers<'_> {
    fn uv_at(layer: &[[f32; 2]], c: usize) -> [f32; 2] {
        let [u, v] = layer[c];
        [u, 1. - v]
    }

    fn color_at(layer: &[[f32; 4]], c: usize) -> [f32; 4] {
        layer[c].map(|v| if v.is_finite() { v.clamp(0., 1.) } else { 0. })
    }

    fn corner_words(&self, mesh: &Mesh, corner_normals: bool, c: usize, mut word: impl FnMut(u32)) {
        if corner_normals {
            mesh.normals[c].map(bits).into_iter().for_each(&mut word);
        }
        for layer in &self.uv {
            Self::uv_at(layer, c).map(bits).into_iter().for_each(&mut word);
        }
        for layer in &self.colors {
            Self::color_at(layer, c).map(bits).into_iter().for_each(&mut word);
        }
        for attr in &self.custom {
            let start = c * attr.width;
            attr.values[start..start + attr.width].iter().copied().map(bits).for_each(&mut word);
        }
    }

    #[inline]
    fn same_corner(&self, mesh: &Mesh, corner_normals: bool, a: usize, b: usize) -> bool {
        fn same<const N: usize>(a: [f32; N], b: [f32; N]) -> bool {
            (0..N).all(|i| a[i] == b[i] || a[i].to_bits() == b[i].to_bits())
        }
        (!corner_normals || same(mesh.normals[a], mesh.normals[b]))
            && self.uv.iter().all(|layer| same(Self::uv_at(layer, a), Self::uv_at(layer, b)))
            && self.colors.iter().all(|layer| same(Self::color_at(layer, a), Self::color_at(layer, b)))
            && self.custom.iter().all(|attr| {
                let a = a * attr.width;
                let b = b * attr.width;
                (0..attr.width).all(|i| bits(attr.values[a + i]) == bits(attr.values[b + i]))
            })
    }
}

struct Transform {
    linear: DMat3,
    normal_matrix: DMat3,
    translation: DVec3,
    order: [usize; 3],
}

fn attribute(
    bin: &mut Vec<u8>, name: Option<String>, values: impl IntoIterator<Item = f32>,
    count: usize, kind: &str, bounds: bool,
) -> Result<Accessor> {
    let start = bin.len();
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    for (i, v) in values.into_iter().enumerate() {
        ensure!(v.is_finite(), "non-finite GLB attribute");
        if bounds {
            let j = i % 3;
            min[j] = min[j].min(v);
            max[j] = max[j].max(v);
        }
        bin.extend_from_slice(&v.to_le_bytes());
    }
    let mut accessor = json!({"bufferView":0,"componentType":5126,"count":count,"type":kind});
    if bounds {
        accessor["min"] = json!(min);
        accessor["max"] = json!(max);
    }
    Ok(Accessor { morph: name.is_none(), name, len: bin.len() - start, json: accessor })
}

fn float_bytes(bin: &mut Vec<u8>, values: &[f32]) {
    #[cfg(target_endian = "little")]
    bin.extend_from_slice(bytemuck::cast_slice(values));
    #[cfg(target_endian = "big")]
    for &v in values {
        bin.extend_from_slice(&v.to_le_bytes());
    }
}

fn slice_attribute(
    bin: &mut Vec<u8>, name: String, values: &[f32], count: usize, kind: &str,
) -> Result<Accessor> {
    ensure!(values.iter().all(|v| v.is_finite()), "non-finite GLB attribute");
    float_bytes(bin, values);
    Ok(Accessor {
        morph: false, name: Some(name), len: size_of_val(values),
        json: json!({"bufferView":0,"componentType":5126,"count":count,"type":kind}),
    })
}

fn position_attribute(bin: &mut Vec<u8>, positions: &[[f32; 3]]) -> Result<Accessor> {
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    for &[x, y, z] in positions {
        ensure!(x.is_finite() && y.is_finite() && z.is_finite(), "non-finite GLB attribute");
        min = [min[0].min(x), min[1].min(y), min[2].min(z)];
        max = [max[0].max(x), max[1].max(y), max[2].max(z)];
    }
    float_bytes(bin, positions.as_flattened());
    Ok(Accessor {
        morph: false, name: Some("POSITION".into()), len: size_of_val(positions),
        json: json!({"bufferView":0,"componentType":5126,"count":positions.len(),"type":"VEC3","min":min,"max":max}),
    })
}

struct Input<'a> {
    mesh: &'a Mesh,
    layers: Layers<'a>,
    transform: Transform,
    normals: bool,
    tangents: bool,
    deformation: Option<&'a MeshDeformationNote>,
    joint_sets: usize,
    joint_short: bool,
}

impl Input<'_> {
    fn primitive(
        &self, out: &mut Prepared, weld: Option<&mut stats::Weld>, slot: usize,
        faces: impl ExactSizeIterator<Item = usize>, has_normal_texture: bool, tangent_uv: usize,
    ) -> Result<Primitive> {
        let Self { mesh, layers, transform, normals: push_normals, tangents, .. } = self;
        let corners = faces.len() * 3;
        let capacity = corners.min(mesh.positions.len());
        let mut positions = Vec::with_capacity(capacity);
        let mut normals = Vec::with_capacity(if *push_normals { capacity } else { 0 });
        let mut uvs_out: Vec<Vec<[f32; 2]>> = layers.uv.iter().map(|_| Vec::with_capacity(capacity)).collect();
        let mut colors_out: Vec<Vec<[f32; 4]>> = layers.colors.iter().map(|_| Vec::with_capacity(capacity)).collect();
        let mut custom_out: Vec<Vec<f32>> = layers.custom.iter().map(|a| Vec::with_capacity(capacity * a.width)).collect();
        let mut indices = Vec::with_capacity(corners);
        let mut sources = Vec::with_capacity(if self.deformation.is_some() { capacity } else { 0 });
        let corner_normals = *push_normals && mesh.corner_normals;
        let seams = corner_normals || !layers.uv.is_empty() || !layers.colors.is_empty() || !layers.custom.is_empty();
        let mut seen = FxHashMap::<(u32, u64), u32>::default();
        let mut representatives = Vec::<(usize, u32)>::with_capacity(if seams { capacity } else { 0 });
        let mut vertices = if mesh.positions.len() > corners.saturating_mul(4) {
            seen.reserve(capacity);
            Vec::new()
        } else {
            vec![u32::MAX; mesh.positions.len()]
        };
        const MISSING: u32 = u32::MAX;
        for face in faces {
            for i in transform.order {
                let v = mesh.indices[face][i];
                let c = 3 * face + i;
                let first = vertices.get_mut(v as usize);
                let first_vertex = first.as_deref().copied().filter(|&v| v != MISSING);
                let mut insert = |head: u32, representatives: &mut Vec<(usize, u32)>| -> Result<u32> {
                    let index = u32::try_from(positions.len())?;
                    let world = if let Some(first) = first_vertex {
                        positions[first as usize]
                    } else {
                        let p = mesh.positions.get(v as usize).context("invalid triangle index")?;
                        (transform.linear * DVec3::from_array(p.map(f64::from)) + transform.translation)
                            .as_vec3().to_array()
                    };
                    positions.push(world);
                    if self.deformation.is_some() {
                        sources.push(v as usize);
                    }
                    if *push_normals {
                        let normal = if let Some(first) = first_vertex.filter(|_| !corner_normals) {
                            normals[first as usize]
                        } else {
                            let n = mesh.normals[if corner_normals { c } else { v as usize }];
                            let n = transform.normal_matrix * DVec3::from_array(n.map(f64::from));
                            ensure!(n.is_finite(), "invalid normal");
                            n.try_normalize().map_or(Vec3::Y, |n| n.as_vec3()).to_array()
                        };
                        normals.push(normal);
                    }
                    for (layer, out) in layers.uv.iter().zip(&mut uvs_out) {
                        out.push(Layers::uv_at(layer, c));
                    }
                    for (layer, out) in layers.colors.iter().zip(&mut colors_out) {
                        out.push(Layers::color_at(layer, c));
                    }
                    for (attr, out) in layers.custom.iter().zip(&mut custom_out) {
                        let start = c * attr.width;
                        out.extend_from_slice(&attr.values[start..start + attr.width]);
                    }
                    if seams {
                        representatives.push((c, head));
                    }
                    Ok(index)
                };
                let mut direct = None;
                if let Some(first) = first {
                    if *first == MISSING {
                        *first = insert(MISSING, &mut representatives)?;
                        direct = Some(*first);
                    } else if !seams {
                        direct = Some(*first);
                    } else {
                        // Most positions split into only a few corners. Use
                        // their existing representatives as a short list and
                        // retain the hash table for high-valence cases.
                        let mut tail = *first;
                        const DIRECT_SEAMS: usize = 4;
                        for depth in 1..=DIRECT_SEAMS {
                            let (old, next) = representatives[tail as usize];
                            if layers.same_corner(mesh, corner_normals, c, old) {
                                direct = Some(tail);
                                break;
                            }
                            if next == MISSING {
                                if depth < DIRECT_SEAMS {
                                    let index = insert(MISSING, &mut representatives)?;
                                    representatives[tail as usize].1 = index;
                                    direct = Some(index);
                                }
                                break;
                            }
                            tail = next;
                        }
                    }
                }
                let index = if let Some(index) = direct {
                    index
                } else {
                    let mut hash = FxHasher::default();
                    if seams {
                        layers.corner_words(mesh, corner_normals, c, |v| hash.write_u32(v));
                    }
                    match seen.entry((v, hash.finish())) {
                        Entry::Occupied(mut entry) if seams => {
                            let head = *entry.get();
                            let mut candidate = head;
                            loop {
                                let (old, next) = representatives[candidate as usize];
                                if layers.same_corner(mesh, corner_normals, c, old) {
                                    break candidate;
                                }
                                if next == MISSING {
                                    let index = insert(head, &mut representatives)?;
                                    entry.insert(index);
                                    break index;
                                }
                                candidate = next;
                            }
                        }
                        Entry::Occupied(entry) => *entry.get(),
                        Entry::Vacant(entry) => *entry.insert(insert(MISSING, &mut representatives)?),
                    }
                };
                indices.push(index);
            }
        }
        drop((seen, representatives, vertices));
        if let Some(weld) = weld {
            let posed = self.deformation
                .filter(|d| d.posed.len() == mesh.positions.len())
                .map(|d| sources.iter().map(|&v| {
                    (transform.linear * DVec3::from_array(d.posed[v].map(f64::from)) + transform.translation)
                        .as_vec3().to_array()
                }).collect::<Vec<_>>());
            out.stats.primitive(weld, posed.as_deref().unwrap_or(&positions), &indices);
        }
        let start = out.bytes.len();
        let mut accessors = Vec::with_capacity(4 + uvs_out.len() + colors_out.len() + custom_out.len());
        let tan = (*tangents || has_normal_texture) && !normals.is_empty() && !uvs_out.is_empty();
        accessors.push(position_attribute(&mut out.bytes, &positions)?);
        if !normals.is_empty() {
            accessors.push(slice_attribute(&mut out.bytes, "NORMAL".into(), normals.as_flattened(), normals.len(), "VEC3")?);
        }
        for (i, layer) in uvs_out.iter().enumerate().filter(|(_, l)| !l.is_empty()) {
            accessors.push(slice_attribute(&mut out.bytes, format!("TEXCOORD_{i}"), layer.as_flattened(), layer.len(), "VEC2")?);
        }
        for (i, layer) in colors_out.iter().enumerate().filter(|(_, l)| !l.is_empty()) {
            accessors.push(slice_attribute(&mut out.bytes, format!("COLOR_{i}"), layer.as_flattened(), layer.len(), "VEC4")?);
        }
        for (attr, values) in layers.custom.iter().zip(&custom_out).filter(|(_, v)| !v.is_empty()) {
            let kind = ["SCALAR", "VEC2", "VEC3", "VEC4"][attr.width - 1];
            accessors.push(slice_attribute(&mut out.bytes, attr.name.clone(), values, values.len() / attr.width, kind)?);
        }
        if tan && let Some(uvs) = uvs_out.get(tangent_uv) && uvs.len() == positions.len() {
            let tangents = compute_tangents(&positions, &normals, uvs, &indices);
            accessors.push(slice_attribute(&mut out.bytes, "TANGENT".into(), tangents.as_flattened(), tangents.len(), "VEC4")?);
        }
        if let Some(deformation) = self.deformation {
            for set in 0..self.joint_sets {
                let start = out.bytes.len();
                let pairs = |v: usize| {
                    (set * 4..set * 4 + 4)
                        .map(move |i| deformation.influences[v].get(i).copied().unwrap_or_default())
                };
                for (joint, _) in sources.iter().flat_map(|&v| pairs(v)) {
                    if self.joint_short {
                        out.bytes.extend_from_slice(&(joint as u16).to_le_bytes());
                    } else {
                        out.bytes.push(joint as u8);
                    }
                }
                let component = if self.joint_short { 5123 } else { 5121 };
                accessors.push(Accessor {
                    name: Some(format!("JOINTS_{set}")),
                    morph: false,
                    len: out.bytes.len() - start,
                    json: json!({"bufferView":0,"componentType":component,"count":sources.len(),"type":"VEC4"}),
                });
                accessors.push(attribute(
                    &mut out.bytes, Some(format!("WEIGHTS_{set}")),
                    sources.iter().flat_map(|&v| pairs(v).map(|(_, weight)| weight)),
                    sources.len(), "VEC4", false,
                )?);
            }
            // Vertices only weld with the same source position index, so every
            // split corner inherits that position's weights and key offsets.
            for offsets in &deformation.morphs {
                accessors.push(attribute(
                    &mut out.bytes, None,
                    sources.iter().flat_map(|&v| {
                        (transform.linear * DVec3::from_array(offsets[v].map(f64::from))).as_vec3().to_array()
                    }),
                    sources.len(), "VEC3", true,
                )?);
            }
        }
        #[cfg(target_endian = "little")]
        out.bytes.extend_from_slice(bytemuck::cast_slice(&indices));
        #[cfg(target_endian = "big")]
        for i in &indices {
            out.bytes.extend_from_slice(&i.to_le_bytes());
        }
        accessors.push(Accessor { name: None, morph: false, len: size_of_val(indices.as_slice()), json: json!({"bufferView":0,"componentType":5125,"count":indices.len(),"type":"SCALAR"}) });
        Ok(Primitive { slot, lines: false, uv: !uvs_out.is_empty(), bytes: start..out.bytes.len(), accessors })
    }
}

pub(super) fn prepare(
    entity: &Entity, mesh: &Mesh, slots: &[Id], note: Option<&MeshNote>,
    options: &ExportOptions, notes: &MaterialNotes, with_stats: bool,
) -> Result<Work> {
    let triangles = mesh.indices.len();
    let corners = triangles.checked_mul(3).context("too many triangles")?;
    ensure!(mesh.uv.is_empty() || mesh.uv.len() == corners, "invalid corner UV count");
    ensure!(mesh.normals.is_empty() || mesh.normals.len() == if mesh.corner_normals { corners } else { mesh.positions.len() }, "invalid normal count");
    ensure!(mesh.tri_material.is_empty() || mesh.tri_material.len() == triangles, "invalid triangle material count");
    let fallback_uv;
    let layers = Layers {
        uv: if !options.texcoords { Vec::new() }
            else if let Some(note) = note.filter(|n| !n.uv_layers.is_empty()) {
                note.uv_layers.iter().filter(|l| l.len() == corners).map(ba_scene_graph::MeshArray::as_slice).collect()
            } else if !mesh.uv.is_empty() { vec![mesh.uv.as_slice()] }
            else if slots.iter().any(|id| notes.get(id).is_some_and(|note| note.textured())) {
                fallback_uv = vec![[0.; 2]; corners];
                vec![fallback_uv.as_slice()]
            } else { Vec::new() },
        colors: note.into_iter().flat_map(|n| &n.colors).filter(|l| l.len() == corners).map(Vec::as_slice).collect(),
        custom: note.into_iter().flat_map(|n| &n.custom).filter(|a| {
            (1..=4).contains(&a.width) && a.values.len() == corners.saturating_mul(a.width) && !a.name.is_empty()
        }).collect(),
    };
    let deformation = note.map(|note| &note.deformation)
        .filter(|d| !d.influences.is_empty() || !d.morphs.is_empty());
    let (mut joint_sets, mut joint_short) = (0, false);
    if let Some(d) = deformation {
        ensure!(d.influences.is_empty() || d.influences.len() == mesh.positions.len(), "invalid skin weight count");
        ensure!(d.morphs.iter().all(|morph| morph.len() == mesh.positions.len()), "invalid morph vertex count");
        for weights in &d.influences {
            joint_sets = joint_sets.max(weights.len().div_ceil(4));
            for &(joint, _) in weights {
                ensure!(joint <= u32::from(u16::MAX), "glTF skin exceeds 65,536 joints");
                joint_short |= joint > u32::from(u8::MAX);
            }
        }
    }
    let single = mesh.tri_material.is_empty() || mesh.tri_material.iter().all(|&s| s == mesh.tri_material[0]);
    let mut groups = BTreeMap::<u32, Vec<usize>>::new();
    let single_slot = mesh.tri_material.first().copied().unwrap_or_default();
    if !single {
        for (face, &slot) in mesh.tri_material.iter().enumerate() {
            groups.entry(slot).or_default().push(face);
        }
    }
    // Blender buckets by the authored index, then resolves missing indices
    // to the last slot without merging primitives. With no slots, omit material.
    let resolve_slot = |slot: u32| (slot as usize).min(slots.len().saturating_sub(1));
    let t = entity.transform.map(f64::from);
    let col = |i: usize| DVec3::new(t[i], if options.y_up { t[i + 8] } else { t[i + 4] }, if options.y_up { -t[i + 4] } else { t[i + 8] });
    let linear = DMat3::from_cols(col(0), col(1), col(2));
    let det = linear.determinant();
    ensure!(det.is_finite() && det != 0., "invalid GLB transform");
    let push_normals = options.normals && !mesh.normals.is_empty();
    let vertex_stride = 12 + 12 * usize::from(push_normals) + layers.uv.len() * 8 + layers.colors.len() * 16 + layers.custom.iter().map(|a| a.width * 4).sum::<usize>();
    let capacity = corners.saturating_mul(4).saturating_add(mesh.positions.len().min(corners).saturating_mul(vertex_stride));
    let mut out = Prepared { bytes: Vec::with_capacity(capacity), primitives: Vec::with_capacity(groups.len().max(1)), stats: stats::Stats::default() };
    let input = Input {
        mesh, layers, normals: push_normals, tangents: options.tangents, deformation, joint_sets, joint_short,
        transform: Transform { linear, normal_matrix: linear.inverse().transpose(), translation: col(3), order: if det < 0. { [0, 2, 1] } else { [0, 1, 2] } },
    };
    let mut weld = with_stats.then(|| stats::Weld::new(mesh.positions.len().min(corners)));
    let tangent = |s: usize| {
        let texture = slots.get(s).and_then(|id| notes.get(id)).and_then(|note| note.normal.as_ref());
        (texture.is_some_and(|texture| texture.bytes.is_some()), texture.map(|t| t.tex_coord as usize).filter(|&i| i < input.layers.uv.len()).unwrap_or(0))
    };
    let mut error = None;
    if triangles > 0 && single {
        let s = resolve_slot(single_slot);
        let (has_normal_texture, uv) = tangent(s);
        match input.primitive(&mut out, weld.as_mut(), s, 0..triangles, has_normal_texture, uv) {
            Ok(prim) => out.primitives.push(prim),
            Err(e) => error = Some(e),
        }
    } else {
        for (slot, faces) in groups {
            let s = resolve_slot(slot);
            let (has_normal_texture, uv) = tangent(s);
            match input.primitive(&mut out, weld.as_mut(), s, faces.into_iter(), has_normal_texture, uv) {
                Ok(prim) => out.primitives.push(prim),
                Err(e) => { error = Some(e); break; }
            }
        }
    }
    if let Some(lines) = note.and_then(|m| m.lines.as_ref()) {
        let start = out.bytes.len();
        let transform = &input.transform;
        let positions = attribute(
            &mut out.bytes, Some("POSITION".into()), lines.positions.iter().flat_map(|p| {
                (transform.linear * DVec3::from_array(p.map(f64::from)) + transform.translation).as_vec3().to_array()
            }), lines.positions.len(), "VEC3", true,
        )?;
        let count = lines.edges.len() * 2;
        for &i in lines.edges.iter().flatten() {
            ensure!((i as usize) < lines.positions.len(), "invalid line vertex index");
            out.bytes.extend_from_slice(&i.to_le_bytes());
        }
        let indices = Accessor { name: None, morph: false, len: count * 4,
            json: json!({"bufferView":0,"componentType":5125,"count":count,"type":"SCALAR"}) };
        out.primitives.push(Primitive { slot: 0, lines: true, uv: false, bytes: start..out.bytes.len(), accessors: vec![positions, indices] });
    }
    if let Some(weld) = weld { out.stats.node(weld); }
    Ok(Work { geometry: out, error })
}
