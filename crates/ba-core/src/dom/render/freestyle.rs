//! Freestyle view-map evaluation and the shared Line Art stroke generator.
//! Stroke meshes are rendered in a separate transparent scene without running file-carried Python.
mod freestyle_curvature;
mod freestyle_noise;
mod freestyle_stroke;
#[cfg(test)]
mod freestyle_tests;
mod line_art;
mod stroke_mesh;
mod view_map;

use super::{
    NativeEngine, RenderOutput, Result, ShimError, affine_columns, snapshot_camera,
    snapshot_camera_by_id, transform_point,
};
use crate::blend_bridge::BlendSidecar;
use ba_blend::{
    Value,
    mesh::{AttributeValues, MeshDomain},
};
use ba_scene_graph::Snapshot;
use glam::Vec3;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use view_map::{Edge, Face, Options, Projector, Surface};

pub const PASS_NAME: &str = "Freestyle";

#[derive(Debug)]
pub struct FreestyleLayer {
    /// Scene-linear, top-left first, premultiplied RGBA.
    pub pixels: Vec<[f32; 4]>,
    pub separate: bool,
    pub warnings: Vec<String>,
}
impl FreestyleLayer {
    pub fn composite(self, image: &mut RenderOutput) {
        if self.pixels.is_empty() || self.separate {
            return;
        }
        if image.linear.is_empty() {
            image.linear = image
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .map(|p| {
                    let a = f32::from(p[3]) / 255.;
                    let c = |x: u8| {
                        let x = f32::from(x) / 255.;
                        a * if x <= 0.04045 {
                            x / 12.92
                        } else {
                            ((x + 0.055) / 1.055).powf(2.4)
                        }
                    };
                    [c(p[0]), c(p[1]), c(p[2]), a]
                })
                .collect();
        }
        for (dst, src) in image.linear.iter_mut().zip(self.pixels) {
            if src[3] > 0. {
                for i in 0..4 {
                    dst[i] = src[i] + dst[i] * (1. - src[3]);
                }
            }
        }
        image.rgba.clear();
    }
}

pub fn enabled(scene: Value<'_>, layer: Value<'_>) -> bool {
    scene.int("r.mode") & (1 << 25) != 0 && layer.int("flag") & 4 != 0
}
pub fn is_separate(scene: Value<'_>, layer: Value<'_>) -> bool {
    enabled(scene, layer) && layer.int("freestyle_config.flags") & 128 != 0
}

struct LineSet<'a> {
    data: Value<'a>,
    members: Option<HashSet<u64>>,
}
impl LineSet<'_> {
    fn accepts_kind(&self, kind: u16) -> bool {
        let selected = self.data.int("edge_types") as u16 & 0x3ef;
        if self.data.int("selection") & 2 == 0 || selected == 0 {
            return true;
        }
        let flags = self.data.int("flags");
        let matching = (kind ^ self.data.int("exclude_edge_types") as u16) & selected;
        let accepted = if flags & 8 != 0 {
            matching == selected
        } else {
            matching != 0
        };
        accepted != (flags & 4 != 0)
    }

    fn selects(&self, e: &Edge, object: u64, size: [u32; 2]) -> bool {
        let set = self.data;
        let flags = set.int("flags");
        let tests = set.int("selection");
        if tests & 1 != 0 {
            let accept = match set.int("qi") {
                1 => e.qi == 0,
                2 => e.qi > 0,
                3 => (set.int("qi_start")..=set.int("qi_end")).contains(&i64::from(e.qi)),
                _ => false,
            };
            if !accept {
                return false;
            }
        }
        if !self.accepts_kind(e.nature) {
            return false;
        }
        if let Some(members) = &self.members {
            if members.contains(&object) == (flags & 16 != 0) {
                return false;
            }
        }
        if tests & 8 != 0 {
            let a = e.points[0].image;
            let b = e.points[1].image;
            if a.x.max(b.x) < 0.
                || a.y.max(b.y) < 0.
                || a.x.min(b.x) > f64::from(size[0])
                || a.y.min(b.y) > f64::from(size[1])
            {
                return false;
            }
        }
        if tests & 16 != 0 {
            let marked = if flags & 64 != 0 {
                e.face_marks[0] && e.face_marks[1]
            } else {
                e.face_marks[0] || e.face_marks[1]
            };
            if marked == (flags & 32 != 0) {
                return false;
            }
        }
        true
    }
}

fn collection_objects(collection: Value<'_>) -> HashSet<u64> {
    let mut members = HashSet::new();
    let mut seen = HashSet::new();
    let mut pending = vec![collection];
    while let Some(c) = pending.pop() {
        if !seen.insert(c.old()) {
            continue;
        }
        members.extend(c.list("gobject").map(|link| link.ptr("ob")));
        pending.extend(
            c.list("children")
                .filter_map(|link| link.follow("collection")),
        );
    }
    members
}

enum Topology {
    Freestyle { smooth: bool },
    LineArt { loose: bool },
}

fn surfaces(
    snapshot: &Snapshot,
    sidecar: &BlendSidecar,
    marks: bool,
    topology: Topology,
    warnings: &mut Vec<String>,
) -> (Vec<Surface>, HashMap<u64, Vec3>) {
    let loose = matches!(topology, Topology::LineArt { loose: true });
    let file = sidecar.blend();
    let authored: HashMap<_, _> = file.ids("OB").map(|v| (v.id_name(), v)).collect();
    let mut out = Vec::new();
    let mut targets = HashMap::new();
    let mut attrs = HashMap::new();
    let lineart = matches!(topology, Topology::LineArt { .. });
    let active_materials = if lineart {
        file.ids("MA")
            .filter_map(|material| {
                let mask = if material.int("lineart.flags") & 1 != 0 {
                    // SDNA keeps the old name after the RNA field was renamed.
                    material.int(if material.field("lineart.material_mask_bits").is_some() {
                        "lineart.material_mask_bits"
                    } else {
                        "lineart.transparency_mask"
                    }) as u8
                } else {
                    0
                };
                let occlusion = material.int("lineart.mat_occlusion") as u8;
                if occlusion == 1 && mask == 0 {
                    return None;
                }
                Some((sidecar.material_id(material.id_name())?, (occlusion, mask)))
            })
            .collect::<HashMap<_, _>>()
    } else {
        HashMap::new()
    };
    for entity in crate::scene::entities(snapshot) {
        let Some(bytes) = snapshot.bytes(entity.name) else {
            continue;
        };
        let Ok(name) = crate::scene::decode_string(bytes, "line source") else {
            continue;
        };
        let object = authored.get(name.as_str()).copied();
        let old = object.map_or(0, |v| v.old());
        if old != 0 {
            targets
                .entry(old)
                .or_insert_with(|| transform_point(&entity.transform, [0.; 3]));
        }
        let origin_mesh = object
            .and_then(|v| v.follow("data"))
            .filter(|v| v.ty() == "Mesh");
        if loose
            && let Some(mesh) = origin_mesh
            && mesh.int("faces_num").max(mesh.int("totpoly")) == 0
            && mesh.int("edges_num").max(mesh.int("totedge")) > 0
            && snapshot.mesh_view(entity.geometry).is_none()
            && object.is_some_and(|o| (o.int("visibility_flag") | o.int("restrictflag")) & 4 == 0)
        {
            // The render graph omits wire-only meshes because Cycles cannot
            // consume them; retain their authored topology for Line Art.
            if object.is_some_and(|o| o.list("modifiers").next().is_some()) {
                warnings.push(format!("Object '{name}': Line Art loose-only mesh modifier topology is not represented in the render snapshot"));
            }
            if let Ok(mesh) = file.mesh(mesh.old()) {
                out.push(Surface {
                    name,
                    source: old,
                    points: mesh
                        .positions
                        .iter()
                        .map(|&p| transform_point(&entity.transform, p))
                        .collect(),
                    triangles: Vec::new(),
                    triangle_materials: Vec::new(),
                    faces: Vec::new(),
                    marked_edges: Vec::new(),
                    sharp_edges: Vec::new(),
                    loose_edges: mesh.edges.iter().map(|e| e.map(|v| v as u32)).collect(),
                });
            }
            continue;
        }
        // Line Art visits depsgraph geometry, independent of Cycles' camera ray mask.
        if entity.visibility == 0 || (!lineart && entity.visibility & 1 == 0) {
            continue;
        }
        let Some(view) = snapshot.mesh_view(entity.geometry) else {
            continue;
        };
        if view.indices.is_empty() && !loose {
            continue;
        }
        if view.positions.len() > 10_000_000 || view.indices.len() > 20_000_000 {
            warnings.push(format!(
                "Object '{name}': Freestyle/Line Art mesh exceeds the evaluation limit"
            ));
            continue;
        }
        let points: Vec<_> = (0..view.positions.len())
            .filter_map(|i| view.position(i))
            .map(|p| transform_point(&entity.transform, p))
            .collect();
        if points.len() != view.positions.len() || points.iter().any(|p| !p.is_finite()) {
            warnings.push(format!(
                "Object '{name}': invalid Freestyle/Line Art geometry"
            ));
            continue;
        }
        let source_materials: Vec<_> = origin_mesh
            .into_iter()
            .flat_map(|m| m.pointers("mat").take(32767))
            .collect();
        let object_materials: Vec<_> = object
            .into_iter()
            .flat_map(|o| o.pointers("mat").take(32767))
            .collect();
        let material = |index: usize| {
            object_materials
                .get(index)
                .copied()
                .filter(|x| *x != 0)
                .or_else(|| source_materials.get(index).copied())
                .unwrap_or(index as u64)
        };
        let slots = super::entity_slot_ids(snapshot, &entity, view.slots);
        if !slots.is_empty()
            && slots
                .iter()
                .all(|&id| super::is_volume_only_material(snapshot, id))
        {
            continue;
        }
        let columns = affine_columns(&entity.transform);
        let reflected = columns[0].dot(columns[1].cross(columns[2])) < 0.;
        let mut triangles = Vec::with_capacity(view.indices.len());
        let mut triangle_materials = if lineart {
            Vec::with_capacity(view.indices.len())
        } else {
            Vec::new()
        };
        for index in 0..view.indices.len() {
            if let Some(mut tri) = view.triangle(index)
                && tri.iter().all(|&v| (v as usize) < points.len())
            {
                if reflected {
                    tri.swap(1, 2);
                }
                triangles.push(tri);
                if lineart {
                    let slot =
                        view.tri_material
                            .get(index)
                            .map_or(0, |x| u32::from_le_bytes(*x)) as usize;
                    triangle_materials.push(
                        slots
                            .get(slot)
                            .and_then(|id| active_materials.get(id))
                            .copied()
                            .unwrap_or((1, 0)),
                    );
                }
            }
        }
        let mut face_marks = &[][..];
        let mut marked_edges = Vec::new();
        let mut sharp_edges = Vec::new();
        let mut loose_edges = Vec::new();
        if let Some(mesh) = origin_mesh
            && (marks || mesh.int("edges_num").max(mesh.int("totedge")) != 0)
        {
            let source = attrs.entry(mesh.old()).or_insert_with(|| {
                let m = file.mesh(mesh.old()).ok()?;
                let mut edge_marks = Vec::new();
                let mut face_marks = Vec::new();
                if marks && let Ok((named, _)) = file.generic_attributes(&m) {
                    for attr in named {
                        match (attr.name.as_str(), attr.domain, attr.values) {
                            ("freestyle_edge", MeshDomain::Edge, AttributeValues::Bool(v)) => {
                                edge_marks = v
                            }
                            ("freestyle_face", MeshDomain::Face, AttributeValues::Bool(v)) => {
                                face_marks = v
                            }
                            _ => {}
                        }
                    }
                }
                let sharp = m
                    .edges
                    .iter()
                    .zip(&m.sharp_edge)
                    .filter_map(|(e, v)| v.then_some(e.map(|v| v as u32)))
                    .collect::<Vec<_>>();
                let marked = m
                    .edges
                    .iter()
                    .zip(&edge_marks)
                    .filter_map(|(e, v)| v.then_some(e.map(|v| v as u32)))
                    .collect::<Vec<_>>();
                let loose_edges = if loose {
                    let used: HashSet<_> = m.corner_edges.iter().copied().collect();
                    m.edges
                        .iter()
                        .enumerate()
                        .filter(|(i, _)| !used.contains(&(*i as i32)))
                        .map(|(_, edge)| edge.map(|v| v as u32))
                        .collect()
                } else {
                    Vec::new()
                };
                Some((
                    m.corner_verts,
                    m.face_offsets,
                    marked,
                    sharp,
                    face_marks,
                    loose_edges,
                ))
            });
            if let Some((corners, offsets, edge, sharp, face, loose)) = source {
                if sidecar
                    .polygons(entity.geometry)
                    .is_some_and(|p| p.corner_verts == corners.as_slice() && p.face_offsets == offsets.as_slice())
                    || (corners.is_empty() && view.indices.is_empty())
                {
                    marked_edges.extend(edge.iter().copied());
                    sharp_edges.extend(sharp.iter().copied());
                    face_marks = face;
                    loose_edges.extend(loose.iter().copied());
                } else if !edge.is_empty() || face.iter().any(|&b| b) {
                    warnings.push(format!("Object '{name}': Freestyle edge/face marks could not be mapped through topology-changing evaluation"));
                }
            }
        }
        let polygons = sidecar
            .polygons(entity.geometry)
            .filter(|p| p.vertex_count == points.len() && p.face_offsets.len() >= 2);
        let faces = if let (Topology::LineArt { .. }, Some(poly)) = (&topology, polygons) {
            poly.face_offsets
                .windows(2)
                .enumerate()
                .filter_map(|(i, ab)| {
                    let [a, b] = [usize::try_from(ab[0]).ok()?, usize::try_from(ab[1]).ok()?];
                    let corners = poly.corner_verts.get(a..b)?;
                    if corners.len() < 3
                        || corners.iter().any(|&x| x < 0 || x as usize >= points.len())
                    {
                        return None;
                    }
                    let mut vertices = corners.iter().map(|&v| v as u32).collect::<Vec<_>>();
                    if reflected {
                        vertices.reverse();
                    }
                    Some(Face {
                        vertices,
                        normals: None,
                        smooth: !poly.sharp_face.get(i).copied().unwrap_or_default(),
                        marked: face_marks.get(i).copied().unwrap_or_default(),
                        material: material(
                            poly.material_indices
                                .get(i)
                                .copied()
                                .unwrap_or_default()
                                .max(0) as usize,
                        ),
                    })
                })
                .collect()
        } else {
            let corner_normals = if matches!(topology, Topology::Freestyle { smooth: true }) {
                view.normals
                    .filter(|rows| rows.len() >= points.len().min(triangles.len() * 3))
            } else {
                None
            };
            let normal_matrix = corner_normals.map(|_| {
                glam::Mat3::from_cols(columns[0], columns[1], columns[2])
                    .inverse()
                    .transpose()
            });
            let triangle_polygons = polygons.filter(|p| {
                p.face_offsets
                    .windows(2)
                    .map(|ab| {
                        usize::try_from(ab[1] - ab[0])
                            .unwrap_or_default()
                            .saturating_sub(2)
                    })
                    .sum::<usize>()
                    == triangles.len()
            });
            let mut polygon_index = 0;
            let mut polygon_end = 0;
            triangles
                .iter()
                .enumerate()
                .map(|(i, tri)| {
                    let mut marked = false;
                    if let Some(p) = triangle_polygons {
                        while i >= polygon_end && polygon_index + 1 < p.face_offsets.len() {
                            polygon_end = polygon_end.saturating_add(
                                usize::try_from(
                                    p.face_offsets[polygon_index + 1]
                                        - p.face_offsets[polygon_index],
                                )
                                .unwrap_or_default()
                                .saturating_sub(2),
                            );
                            polygon_index += 1;
                        }
                        marked = face_marks
                            .get(polygon_index.saturating_sub(1))
                            .copied()
                            .unwrap_or_default();
                    }
                    let smooth = view.tri_flags.get(i).is_none_or(|flag| flag & 1 != 0);
                    let normals = corner_normals
                        .zip(normal_matrix)
                        .filter(|_| smooth)
                        .and_then(|(rows, matrix)| {
                            let mut normals = [Vec3::ZERO; 3];
                            for j in 0..3 {
                                let corner = if reflected && j > 0 { 3 - j } else { j };
                                let row = if view.record.flags & 1 != 0 {
                                    i * 3 + corner
                                } else {
                                    tri[j] as usize
                                };
                                let bytes = rows.get(row)?;
                                let v = Vec3::from_array(std::array::from_fn(|k| {
                                    f32::from_le_bytes(
                                        bytes[k * 4..(k + 1) * 4].try_into().unwrap(),
                                    )
                                }));
                                normals[j] = (matrix * v).normalize_or_zero();
                            }
                            Some(normals)
                        });
                    Face {
                        vertices: tri.to_vec(),
                        normals,
                        smooth,
                        marked,
                        material: material(
                            view.tri_material
                                .get(i)
                                .map_or(0, |v| u32::from_le_bytes(*v))
                                as usize,
                        ),
                    }
                })
                .collect()
        };
        out.push(Surface {
            name,
            source: old,
            points,
            triangles,
            triangle_materials,
            faces,
            marked_edges,
            sharp_edges,
            loose_edges,
        });
    }
    (out, targets)
}

fn buffer_size(size: [u32; 2]) -> Result<usize> {
    let n = size[0] as u64 * size[1] as u64;
    if n == 0 || n > 32 * 1024 * 1024 || size.iter().any(|&n| n > 16384) {
        return Err(ShimError::range("invalid Freestyle frame dimensions"));
    }
    Ok(n as usize)
}

fn style_warnings(style: Value<'_>, surface: &str, warnings: &mut Vec<String>) {
    for (list, available) in [
        ("geometry_modifiers", 0x0057dfe0u64),
        ("color_modifiers", 0x00b8001e),
        ("alpha_modifiers", 0x00b8001e),
        ("thickness_modifiers", 0x00b8201e),
    ] {
        for m in style
            .list(list)
            .filter(|m| m.int("modifier.flags") & 1 != 0)
        {
            let typ = m.int("modifier.type");
            if typ < 0 || typ >= 64 || available & (1 << typ) == 0 {
                warnings.push(format!(
                    "Object '{surface}': Freestyle {list} entry '{}' (type {typ}) is not evaluated",
                    m.string("modifier.name")
                ));
            }
            if typ == 3 && m.ptr("target") == 0 {
                warnings.push(format!("Object '{surface}': Freestyle distance-from-object modifier '{}' has no target",m.string("modifier.name")));
            }
        }
    }
}

#[derive(PartialEq, Eq)]
struct CacheKey {
    document: u64,
    snapshot: [u8; 32],
    layer: u64,
    size: [u32; 2],
}

struct RenderViewMap {
    objects: Vec<(String, u64)>,
    targets: HashMap<u64, Vec3>,
    edges: Vec<Edge>,
    eye: Vec3,
    warnings: Vec<String>,
}

#[derive(Default)]
pub(in crate::dom) struct ViewMapCache(Mutex<Option<(CacheKey, Arc<RenderViewMap>)>>);

fn render_view_map(
    snapshot: &Snapshot,
    sidecar: &BlendSidecar,
    layer: Value<'_>,
    size: [u32; 2],
    marks: bool,
    options: Options,
) -> Result<RenderViewMap> {
    let mut warnings = Vec::new();
    let (mut surfaces, targets) = surfaces(
        snapshot,
        sidecar,
        marks,
        Topology::Freestyle {
            smooth: options.smooth,
        },
        &mut warnings,
    );
    // The depsgraph iterator visits view-layer bases in their saved order.
    // Preserve that order for style stacks which don't call Operators.sort.
    let base_order = layer
        .list("object_bases")
        .enumerate()
        .map(|(i, base)| (base.ptr("object"), i))
        .collect::<HashMap<_, _>>();
    surfaces.sort_by_key(|surface| {
        base_order
            .get(&surface.source)
            .copied()
            .unwrap_or(usize::MAX)
    });
    let camera = snapshot_camera(snapshot, size[0], size[1])?;
    let projection = Projector::new(camera, size);
    let edges = view_map::build(&surfaces, &projection, options, None);
    let objects = surfaces.into_iter().map(|s| (s.name, s.source)).collect();
    Ok(RenderViewMap {
        objects,
        targets,
        edges,
        eye: camera.eye,
        warnings,
    })
}

impl NativeEngine {
    #[cfg(test)]
    fn freestyle_layer(&self, size: [u32; 2]) -> Result<Option<FreestyleLayer>> {
        self.freestyle_layer_for_render(size,None,0,"CPU")
    }

    pub fn freestyle_layer_for_render(&self, size: [u32; 2], engine: Option<&str>, samples: u32,
        device: &str,
    ) -> Result<Option<FreestyleLayer>> {
        let scene = self.value(self.active_scene()?)?;
        if scene.int("r.mode") & (1 << 25) == 0 {
            return Ok(None);
        }
        let layer = self.value(self.view_layer()?)?;
        if !enabled(scene, layer) {
            return Ok(None);
        }
        let separate = is_separate(scene, layer);
        let config = layer
            .field("freestyle_config")
            .ok_or_else(|| ShimError::missing("Freestyle settings"))?;
        let mut warnings = Vec::new();
        let n = buffer_size(size)?;
        let (snapshot, sidecar) = self.preview_snapshot_and_sidecar();
        if config.int("mode") == 1 {
            let names: Vec<_> = config
                .list("modules")
                .filter(|v| v.int("is_displayed") & 1 != 0)
                .filter_map(|v| v.follow("script"))
                .map(|v| v.id_name())
                .collect();
            for object in crate::scene::entities(&snapshot)
                .into_iter()
                .filter(|e| e.visibility & 1 != 0 && e.geometry != [0; 16])
            {
                let name = snapshot
                    .bytes(object.name)
                    .and_then(|b| crate::scene::decode_string(b, "line source").ok())
                    .unwrap_or_default();
                warnings.push(format!(
                    "Object '{name}': Freestyle Python style modules are not executed ({})",
                    names.join(", ")
                ));
            }
            if warnings.is_empty() {
                warnings.push(format!(
                    "View layer '{}': Freestyle Python style modules are not executed",
                    layer.string("name")
                ));
            }
            return Ok(Some(FreestyleLayer {
                pixels: if separate {
                    vec![[0.; 4]; n]
                } else {
                    Vec::new()
                },
                separate,
                warnings,
            }));
        }
        let sets = config
            .list("linesets")
            .filter(|s| s.int("flags") & 2 != 0)
            .map(|data| LineSet {
                members: if data.int("selection") & 4 != 0 {
                    data.follow("group").map(collection_objects)
                } else {
                    None
                },
                data,
            })
            .collect::<Vec<_>>();
        if sets.is_empty() {
            return Ok(separate.then(|| FreestyleLayer {
                pixels: vec![[0.; 4]; n],
                separate,
                warnings,
            }));
        }
        let mut extra = 0;
        let mut marks = false;
        for s in &sets {
            let selector = s.data.int("selection");
            let edge_types = s.data.int("edge_types") as u16 & 0x3ef;
            for kind in [view_map::RIDGE, view_map::SUGGESTIVE, view_map::MATERIAL] {
                if s.accepts_kind(kind) {
                    extra |= kind;
                }
            }
            extra |= edge_types & (view_map::CONTOUR | view_map::EXTERNAL);
            marks |= selector & 16 != 0
                || s.data.int("edge_types") & (view_map::MARK as i64) != 0
                || selector & 2 == 0;
        }
        let flags = config.int("flags");
        if flags & 1 != 0 {
            extra |= view_map::SUGGESTIVE;
        }
        if flags & 2 != 0 {
            extra |= view_map::RIDGE;
        }
        if flags & 4 != 0 {
            extra |= view_map::MATERIAL;
        }
        let options = Options {
            crease: config.float("crease_angle"),
            smooth: flags & 8 != 0,
            cull: flags & 32 != 0,
            extra,
            sphere_radius: config.float("sphere_radius"),
            derivative_epsilon: config.float("dkr_epsilon"),
            lineart: false,
        };
        let compute = || render_view_map(&snapshot, &sidecar, layer, size, marks, options);
        let shared;
        let local;
        let map = if flags & 64 != 0 {
            let key = CacheKey {
                document: self.doc_generation(),
                snapshot: snapshot.root(),
                layer: layer.old(),
                size,
            };
            let mut cache = self
                .freestyle_view_map
                .0
                .lock()
                .map_err(|_| ShimError::invalid("Freestyle view map cache is unavailable"))?;
            shared = match cache.as_ref().filter(|(held, _)| held == &key) {
                Some((_, map)) => Arc::clone(map),
                None => {
                    let map = Arc::new(compute()?);
                    *cache = Some((key, Arc::clone(&map)));
                    map
                }
            };
            &*shared
        } else {
            local = compute()?;
            &local
        };
        warnings.extend(map.warnings.iter().cloned());
        let thickness_scale = if scene.int("r.line_thickness_mode") == 2 {
            size[1] as f32 / 480.
        } else {
            scene.float("r.unit_line_thickness") * scene.int("r.size") as f32 / 100.
        };
        let input = freestyle_stroke::Inputs {
            file: sidecar.blend(),
            eye: map.eye,
            targets: &map.targets,
            thickness_scale,
            frame_height: size[1] as f32,
        };
        let is_cycles = engine.unwrap_or_else(|| scene.string("r.engine")).eq_ignore_ascii_case("CYCLES");
        let mut target = ba_scene_graph::Scene::default();
        crate::blend_bridge::freestyle_graph::render_settings(sidecar.blend(),&mut target)?;
        let document = self.file_path();
        let dir = std::path::Path::new(&document).parent().unwrap_or(std::path::Path::new("."));
        let mut strokes = stroke_mesh::StrokeMeshes::default();
        let mut randomness = freestyle_stroke::Randomness::default();
        let mut shaders = HashMap::new();
        let mut slots = Vec::new();
        for set in sets {
            let selected = map
                .edges
                .iter()
                .filter(|e| set.selects(e, map.objects[e.object].1, size))
                .collect::<Vec<_>>();
            let Some(style) = set.data.follow("linestyle") else {
                for i in selected
                    .iter()
                    .map(|e| e.object)
                    .collect::<std::collections::BTreeSet<_>>()
                {
                    warnings.push(format!(
                        "Object '{}': Freestyle line set '{}' has no line style",
                        map.objects[i].0,
                        set.data.string("name")
                    ));
                }
                continue;
            };
            for i in selected
                .iter()
                .map(|e| e.object)
                .collect::<std::collections::BTreeSet<_>>()
            {
                style_warnings(style, &map.objects[i].0, &mut warnings);
            }
            if selected.is_empty() {
                continue;
            }
            let (slot,textured) = *match shaders.entry(style.old()) {
                std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::hash_map::Entry::Vacant(entry) => {
                    let (material,textured) = crate::blend_bridge::freestyle_graph::material(
                        sidecar.blend(),style,&mut target,dir,is_cycles,&mut warnings,
                    )?;
                    let slot = u32::try_from(slots.len()).map_err(|e| ShimError::invalid(e.to_string()))?;
                    let mut id = [0x72;16];
                    id[..4].copy_from_slice(&slot.to_le_bytes());
                    slots.push(id);
                    target.materials.insert(id,material);
                    entry.insert((slot,textured))
                }
            };
            let spacing = style.float("texstep");
            let geometry = freestyle_stroke::geometry(style);
            for chain in freestyle_stroke::ordered(&selected, style) {
                for stroke in
                    freestyle_stroke::shade(chain, style, &geometry, &input, &mut randomness)
                {
                    strokes.push(stroke,slot,textured,spacing,size[1]);
                }
            }
        }
        let pixels = if strokes.pack(&mut target,size,slots)? {
            let samples = if samples != 0 { samples } else if is_cycles {
                self.render_cycles_samples(self.active_scene()?)?
            } else { scene.int("eevee.taa_render_samples").max(1) as u32 };
            stroke_mesh::render(self,target,size,samples,is_cycles,device,&sidecar,scene)?
        } else {
            vec![[0.;4]; n]
        };
        Ok(Some(FreestyleLayer { pixels,separate,warnings }))
    }
}

/// Renderer-independent Line Art output. Point coordinates are in world space;
/// the caller transforms them into the target object's drawing space.
#[derive(Clone, Debug, PartialEq)]
pub struct LineArtStroke {
    pub points: Vec<[f32; 3]>,
    pub radius: f32,
    pub opacity: f32,
    pub material: u64,
    pub cyclic: bool,
    /// Destination vertex group names and one weight per point, when requested.
    pub vertex_groups: Vec<(String, Vec<f32>)>,
}

impl NativeEngine {
    /// Evaluate the Line Art modifier without touching any drawing or datablock.
    pub fn lineart_strokes(
        &self,
        modifier: crate::dom::Handle,
        size: [u32; 2],
        warnings: &mut Vec<String>,
    ) -> Result<Vec<LineArtStroke>> {
        self.value(modifier)?;
        let (snapshot, sidecar) = self.preview_snapshot_and_sidecar();
        self.lineart_strokes_at(modifier, size, &snapshot, &sidecar, warnings)
    }

    pub(crate) fn lineart_strokes_at(
        &self,
        modifier: crate::dom::Handle,
        size: [u32; 2],
        snapshot: &Snapshot,
        sidecar: &BlendSidecar,
        warnings: &mut Vec<String>,
    ) -> Result<Vec<LineArtStroke>> {
        let m = modifier.key.value(sidecar.blend())?;
        let owner = sidecar.blend().get(modifier.owner());
        self.evaluate_lineart(m, owner, size, snapshot, sidecar, warnings)
    }

    // Reuse the exact evaluated mesh/camera snapshot of the enclosing operation.
    // In particular, do not flush the document while evaluating a GP drawing.
    pub(super) fn evaluate_lineart(
        &self,
        m: Value<'_>,
        owner: Option<Value<'_>>,
        size: [u32; 2],
        snapshot: &Snapshot,
        sidecar: &BlendSidecar,
        warnings: &mut Vec<String>,
    ) -> Result<Vec<LineArtStroke>> {
        buffer_size(size)?;
        if m.ty() != "GreasePencilLineartModifierData" {
            return Err(ShimError::value("expected a Line Art modifier"));
        }
        let active_camera = snapshot_camera(snapshot, size[0], size[1])?;
        let flags = m.int("calculation_flags");
        let name = owner.map_or("", |v| v.id_name());
        let camera = if flags & (1 << 17) != 0 {
            let custom = m.follow("source_camera").and_then(|object| {
                let root = snapshot.root_record();
                crate::scene::ids(snapshot, root.cameras).find(|&id| {
                    snapshot
                        .camera(id)
                        .and_then(|c| snapshot.entity(c.entity))
                        .and_then(|e| snapshot.bytes(e.name))
                        .and_then(|b| crate::scene::decode_string(b, "camera").ok())
                        .is_some_and(|n| n == object.id_name())
                })
            });
            let Some(custom) = custom else {
                warnings.push(format!(
                    "Object '{name}': Line Art custom camera is not in the evaluated scene"
                ));
                return Ok(Vec::new());
            };
            snapshot_camera_by_id(snapshot, custom, size[0], size[1])?
        } else {
            active_camera
        };
        let projector = Projector::new(camera, size);
        let offset_view = Projector::new(
            if m.int("flags") & (1 << 5) == 0 {
                active_camera
            } else {
                camera
            },
            size,
        );
        let depth_offset = if owner.is_some_and(|v| v.int("dtx") & (1 << 6) != 0) {
            0.
        } else {
            m.float("stroke_depth_offset")
        };
        let types = m.int("edge_types");
        let (mut surfaces, _) = surfaces(
            snapshot,
            sidecar,
            types & 1 != 0 || flags & (1 << 9) != 0,
            Topology::LineArt {
                loose: types & 32 != 0 || flags & (1 << 6) != 0,
            },
            warnings,
        );
        let settings = self
            .value(self.active_scene()?)?
            .follow("master_collection")
            .map(line_art::object_options)
            .unwrap_or_default();
        surfaces.retain(|s| settings.get(&s.source).is_none_or(|opts| opts.usage != 4));
        let source_type = m.int("source_type");
        let invert_collection = source_type == 0 && m.int("flags") & (1 << 6) != 0;
        let source = match m.int("source_type") {
            0 => Some(
                m.follow("source_collection")
                    .map(collection_objects)
                    .unwrap_or_default(),
            ),
            1 => Some(HashSet::from([m.ptr("source_object")])),
            _ => None,
        };
        let accepts = |i: usize| {
            source
                .as_ref()
                .is_none_or(|members| members.contains(&surfaces[i].source) != invert_collection)
        };
        let mut nature = 0;
        for (bit, feature) in [
            (1, view_map::MARK),
            (2, view_map::CONTOUR),
            (4, view_map::CREASE),
            (8, view_map::MATERIAL),
            (16, view_map::INTERSECTION),
            (32, view_map::LOOSE),
            (64, view_map::LIGHT_CONTOUR),
            (256, view_map::PROJECTED_SHADOW),
        ] {
            if types & bit != 0 {
                nature |= feature;
            }
        }
        let other = types & !0x17f;
        let shadow_selection = m.int("shadow_selection");
        let silhouette = m.int("silhouette_selection");
        let light_needed = types & (64 | 256) != 0 || shadow_selection != 0;
        let light = if light_needed {
            m.follow("light_contour_object").and_then(|l| {
                line_art::Light::find(snapshot, l.id_name(), m.float("shadow_camera_far"))
            })
        } else {
            None
        };
        let opts = line_art::ViewOptions {
            settings: &settings,
            flags,
            light,
            shadows: types & 256 != 0,
            light_contours: types & 64 != 0,
            shadow_selection,
            classify_backdrop: silhouette != 0,
        };
        let extras = flags & ((1 << 0) | (1 << 1) | (1 << 6));
        for (_, s) in surfaces.iter().enumerate().filter(|(i, _)| accepts(*i)) {
            if light_needed && light.is_none() {
                warnings.push(format!("Object '{}': Line Art light contour and shadow options require a light in the evaluated scene",s.name));
            }
            if other != 0 || m.int("fill_strokes") != 0 {
                warnings.push(format!(
                    "Object '{}': Line Art auxiliary edge types or fill are not fully evaluated",
                    s.name
                ));
            }
        }
        let mut extra = nature & (view_map::MATERIAL | view_map::INTERSECTION | view_map::LOOSE);
        if extras & 1 != 0 {
            extra |= view_map::INTERSECTION;
        }
        if extras & (1 << 6) != 0 {
            extra |= view_map::LOOSE;
        }
        let edges = view_map::build(
            &surfaces,
            &projector,
            Options {
                crease: m.float("crease_threshold"),
                smooth: false,
                cull: flags & (1 << 20) != 0,
                extra,
                sphere_radius: 0.,
                derivative_epsilon: 0.,
                lineart: true,
            },
            Some(&opts),
        );
        let min = m.int("level_start");
        let max = if m.int("use_multiple_levels") != 0 {
            m.int("level_end")
        } else {
            min
        };
        let selected = edges
            .into_iter()
            .filter_map(|mut e| {
                let mut kind = e.nature;
                if extras & 2 != 0
                    || (extras & 1 != 0 && kind & view_map::INTERSECTION != 0)
                    || (extras & (1 << 6) != 0 && kind & view_map::LOOSE != 0)
                {
                    kind |= view_map::CONTOUR;
                }
                if flags & (1 << 9) != 0
                    && (flags & (1 << 18) == 0 || kind & view_map::CONTOUR == 0)
                {
                    let [a, b] = e.face_marks;
                    let selected = if flags & (1 << 11) != 0 {
                        a != b
                    } else {
                        a || b
                    };
                    if selected == (flags & (1 << 10) != 0) {
                        return None;
                    }
                }
                let mask_flags = m.int("mask_switches");
                if mask_flags & 1 != 0
                    && !line_art::mask_matches(
                        e.occlusion_mask,
                        m.int("material_mask_bits") as u8,
                        mask_flags & 2 != 0,
                    )
                {
                    return None;
                }
                let imask = m.int("intersection_mask") as u8;
                if kind & view_map::INTERSECTION != 0
                    && (imask != 0 || mask_flags & 4 != 0)
                    && !line_art::mask_matches(e.intersection_mask, imask, mask_flags & 4 != 0)
                {
                    return None;
                }
                if !e.shadow_selected {
                    return None;
                }
                if silhouette != 0 && kind & view_map::CONTOUR != 0 {
                    let selected = if silhouette == 2 || source_type == 1 {
                        e.backdrop != Some(e.object)
                    } else {
                        e.backdrop.is_none_or(|o| source_type == 0 && !accepts(o))
                    };
                    if selected == (m.int("flags") & (1 << 7) != 0) {
                        return None;
                    }
                }
                if kind & nature == 0
                    || !(min..=max).contains(&i64::from(e.qi))
                    || !(accepts(e.object) || (source_type == 1 && accepts(e.other_object)))
                {
                    return None;
                }
                e.nature = kind & nature;
                Some(e)
            })
            .collect::<Vec<_>>();
        let chains = line_art::chains(&selected, m, size);
        let group_source = m.string("source_vertex_group");
        let output = m.string("vgname");
        let target_names: HashSet<_> = owner
            .and_then(|o| o.follow("data"))
            .into_iter()
            .flat_map(|data| data.list("vertex_group_names"))
            .map(|g| g.string("name"))
            .collect();
        let weight_sources = if group_source.is_empty() || target_names.is_empty() {
            HashMap::new()
        } else {
            let mut weights = HashMap::new();
            for (i, s) in surfaces.iter().enumerate().filter(|(i, _)| accepts(*i)) {
                let Ok(handle) = self.handle(crate::dom::Key::id(s.source)) else {
                    continue;
                };
                let authored = self.value(handle).ok().and_then(|ob| ob.follow("data"));
                if !authored.is_some_and(|mesh| {
                    mesh.list("vertex_group_names")
                        .any(|g| g.string("name").starts_with(group_source))
                }) {
                    continue;
                }
                let dir = self
                    .doc
                    .path
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .unwrap_or(std::path::Path::new("."));
                let mesh = crate::blend_bridge::evaluate_polygon_mesh(
                    sidecar.blend(),
                    dir,
                    s.source,
                    warnings,
                );
                let Some(mesh) = mesh.ok().filter(|mesh| {
                    mesh.positions.len() == s.points.len() && mesh.weights.len() == s.points.len()
                }) else {
                    warnings.push(format!("Object '{}': Line Art vertex group prefix '{group_source}' has no matching evaluated weight domain",s.name));
                    continue;
                };
                let mut row = HashMap::<String, Vec<f32>>::new();
                for (group, name) in mesh
                    .vertex_groups
                    .iter()
                    .enumerate()
                    .filter(|(_, n)| n.starts_with(group_source))
                {
                    let dest = if flags & (1 << 8) != 0 {
                        name.as_str()
                    } else {
                        output
                    };
                    if !target_names.contains(dest) {
                        continue;
                    }
                    let values = row
                        .entry(dest.to_owned())
                        .or_insert_with(|| vec![0.; s.points.len()]);
                    for (value, weights) in values.iter_mut().zip(&mesh.weights) {
                        if let Some(&(_, weight)) =
                            weights.iter().find(|&&(g, _)| g as usize == group)
                        {
                            *value = value.max(weight);
                        }
                    }
                }
                if !row.is_empty() {
                    weights.insert(i, row);
                }
            }
            weights
        };
        Ok(chains
            .into_iter()
            .map(|points| {
                let first = points.iter().find_map(|k| k.p.vertex.map(|v| v.0));
                let mut vertex_groups = first
                    .and_then(|o| weight_sources.get(&o))
                    .into_iter()
                    .flat_map(|src| src.iter())
                    .map(|(name, values)| {
                        let out = points
                            .iter()
                            .map(|k| {
                                let value =
                                    k.p.vertex
                                        .filter(|x| Some(x.0) == first)
                                        .and_then(|(_, v)| values.get(v as usize))
                                        .copied()
                                        .unwrap_or(0.);
                                if flags & (1 << 7) != 0 {
                                    1. - value
                                } else {
                                    value
                                }
                            })
                            .collect();
                        (name.clone(), out)
                    })
                    .collect::<Vec<_>>();
                vertex_groups.sort_unstable_by(|a, b| a.0.cmp(&b.0));
                LineArtStroke {
                    points: points
                        .iter()
                        .map(|k| {
                            if depth_offset > f32::EPSILON {
                                offset_view.offset_toward_camera(k.p, depth_offset)
                            } else {
                                k.p.world
                            }
                            .to_array()
                        })
                        .collect(),
                    radius: m.float("radius") * 0.5,
                    opacity: m.float("opacity"),
                    material: m.ptr("target_material"),
                    cyclic: false,
                    vertex_groups,
                }
            })
            .collect())
    }
}
