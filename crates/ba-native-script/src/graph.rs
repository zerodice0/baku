//! Project a native authoring document into a validated BSG1 snapshot.

use crate::{
    Document, Material, Transform,
    mesh::Mesh,
    studio::{self, Uv},
};
use anyhow::Context;
use ba_blend::writer::Shader;
use ba_scene_graph as bsg;
use bsg::shader::{Link, Node, Value};
use rayon::prelude::*;
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    sync::{Arc, Mutex},
};

const OBJECT_ID: u8 = 0x10;
const CAMERA_ID: u8 = 0x20;
const LIGHT_ID: u8 = 0x30;
const GEOMETRY_ID: u8 = 0x40;
const MATERIAL_ID: u8 = 0x50;
const DEFAULT_MATERIAL_ID: bsg::Id = [0x51, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];

pub(crate) fn stable_id(prefix: u8, index: u32) -> bsg::Id {
    let mut id = [0u8; 16];
    id[0] = prefix;
    id[1..5].copy_from_slice(&index.to_be_bytes());
    id
}

/// Row-major 3x4 affine from the authoring transform's column-major matrix.
pub(crate) fn transform_affine(transform: &Transform) -> bsg::Affine {
    let m = transform.matrix().to_cols_array_2d();
    [
        m[0][0], m[1][0], m[2][0], m[3][0], m[0][1], m[1][1], m[2][1], m[3][1], m[0][2], m[1][2],
        m[2][2], m[3][2],
    ]
}

/// Procedural material: noise scale -> bump strength -> principled normal.
fn material_graph(material: &Shader) -> bsg::MaterialGraph {
    let bsdf = BTreeMap::from([
        (
            "base_color",
            Value::F3([
                material.base_color[0],
                material.base_color[1],
                material.base_color[2],
            ]),
        ),
        ("alpha", Value::F32(material.base_color[3])),
        ("metallic", Value::F32(material.metallic)),
        ("roughness", Value::F32(material.roughness)),
        ("ior", Value::F32(1.5)),
        ("coat", Value::F32(0.0)),
        ("emission_color", Value::F3(material.emission_color)),
        ("emission_strength", Value::F32(material.emission_strength)),
        ("transmission", Value::F32(material.transmission)),
    ]);
    let noise = BTreeMap::from([
        ("detail", Value::F32(2.0)),
        ("dimensions", Value::Enum("3D".to_owned())),
        ("scale", Value::F32(material.noise_scale)),
    ]);
    let bump = BTreeMap::from([("strength", Value::F32(material.bump_strength))]);
    let nodes = BTreeMap::from([
        (
            1,
            Node {
                ty: "principled_bsdf",
                params: bsdf,
            },
        ),
        (
            2,
            Node {
                ty: "noise_texture",
                params: noise,
            },
        ),
        (
            3,
            Node {
                ty: "bump",
                params: bump,
            },
        ),
    ]);
    let links = vec![
        Link {
            src: 2,
            out: "fac",
            dst: 3,
            inlet: "height",
        },
        Link {
            src: 3,
            out: "normal",
            dst: 1,
            inlet: "normal",
        },
        Link {
            src: 1,
            out: "BSDF",
            dst: 0,
            inlet: "surface",
        },
    ];
    bsg::MaterialGraph { nodes, links }
}

// Form smooth fans at each vertex, cutting adjacency at sharp and boundary
// edges. A fan is transitive: e.g. four shallow bevel segments can span
// more than the threshold angle without introducing a shading seam.
pub(crate) fn split_normals(g: &Mesh, angle: f32) -> anyhow::Result<Vec<[f32; 3]>> {
    use glam::Vec3;
    anyhow::ensure!(
        (0.0..=std::f32::consts::PI).contains(&angle),
        "invalid smooth angle"
    );
    let count = g
        .indices
        .len()
        .checked_mul(3)
        .context("corner count overflow")?;
    let mut parent = (0..u32::try_from(count)?).collect::<Vec<_>>();
    let face_data = |face: &[u32; 3]| {
        let p = face.map(|v| Vec3::from_array(g.positions[v as usize]));
        let normal = (p[1] - p[0]).cross(p[2] - p[0]).normalize_or_zero();
        let weighted: [Vec3; 3] = std::array::from_fn(|j| {
            let a = (p[(j + 1) % 3] - p[j]).normalize_or_zero();
            let b = (p[(j + 2) % 3] - p[j]).normalize_or_zero();
            // acos is the corner's weight, not the smoothing predicate.
            a.dot(b).clamp(-1., 1.).acos() * normal
        });
        (normal, weighted)
    };
    let parallel = g.indices.len() >= crate::topology::PARALLEL_MESH;
    let normals: Vec<_> = if parallel {
        g.indices.par_iter().with_min_len(4096).map(face_data).collect()
    } else {
        g.indices.iter().map(face_data).collect()
    };
    fn root(p: &mut [u32], mut c: u32) -> u32 {
        while p[c as usize] != c {
            p[c as usize] = p[p[c as usize] as usize];
            c = p[c as usize];
        }
        c
    }
    let threshold = angle.cos();
    let next = |i: u32| i / 3 * 3 + (i + 1) % 3;
    for &[i, j] in &g.index_topology().smooth_pairs {
        if normals[i as usize / 3].0.dot(normals[j as usize / 3].0) < threshold {
            continue;
        }
        for (x, y) in [(i, next(j)), (next(i), j)] {
            let a = root(&mut parent, x);
            let b = root(&mut parent, y);
            parent[b as usize] = a;
        }
    }
    let mut totals = vec![Vec3::ZERO; count];
    // Accumulate in the original face/corner order; worker partitioning must
    // not reassociate any of the sums.
    for (i, n) in normals.into_iter().flat_map(|(_, weighted)| weighted).enumerate() {
        let fan = root(&mut parent, i as u32);
        parent[i] = fan;
        totals[fan as usize] += n;
    }

    let normalize = |(i, (&fan, total)): (usize, (&u32, &mut Vec3))| {
        if i == fan as usize {
            *total = total.try_normalize().unwrap_or(Vec3::Z);
        }
    };
    if parallel {
        parent.par_iter().zip(&mut totals).with_min_len(12_288).enumerate().for_each(normalize);
    } else {
        parent.iter().zip(&mut totals).enumerate().for_each(normalize);
    }
    Ok(parent.into_iter().map(|fan| totals[fan as usize].to_array()).collect())
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct MeshKey {
    pub smooth: bool,
    pub angle: Option<u32>,
    pub uv: Uv,
}

impl MeshKey {
    pub(crate) fn new(mesh: &Mesh, meta: Option<&serde_json::Value>) -> Self {
        let smooth = meta.is_some_and(|o| o["smooth"] == true);
        let angle = if smooth {
            meta.and_then(|m| m["angle"].as_f64()).map(|a| (a as f32).to_bits())
        } else {
            None
        };
        Self { smooth, angle, uv: Uv::mode(meta, mesh) }
    }

    pub(crate) fn build(self, mesh: &Mesh, slots: Vec<bsg::Id>) -> anyhow::Result<bsg::Mesh> {
        let triangles = mesh.indices.len();
        let normals = self.angle.map(|angle| crate::export::split_normals_cached(mesh, angle))
            .transpose()?.map_or_else(Vec::new, |normals| normals.to_vec());
        Ok(bsg::Mesh {
            positions: mesh.positions.clone().into(),
            indices: mesh.indices.clone().into(),
            uv: self.uv.get(mesh).to_vec().into(),
            tri_material: vec![0; triangles].into(),
            tri_flags: vec![u8::from(self.smooth); triangles].into(),
            corner_normals: !normals.is_empty(),
            normals: normals.into(),
            slots,
            ..Default::default()
        })
    }

    fn prepare(self, mesh: &Mesh) -> anyhow::Result<bsg::PreparedMesh> {
        let mut cache = mesh.derived().projection.lock().unwrap();
        if let Some((_, prepared)) = cache.iter().find(|(key, _)| *key == self) {
            return Ok(prepared.clone());
        }
        let prepared = bsg::PreparedMesh::new(self.build(mesh, Vec::new())?)
            .map_err(|error| anyhow::anyhow!("invalid projected scene: {error}"))?;
        if cache.len() == 4 {
            cache.remove(0);
        }
        cache.push((self, prepared.clone()));
        Ok(prepared)
    }
}

type Json = serde_json::Value;
struct MaterialEntry {
    factors: [u32; 8],
    raw: Option<Json>,
    images: Option<Arc<Json>>,
    material: bsg::PreparedMaterial,
}

static MATERIALS: Mutex<VecDeque<MaterialEntry>> = Mutex::new(VecDeque::new());

fn lower_material(
    material: &Material,
    raw: Option<&Json>,
    studio: &Json,
    scene: &mut bsg::Scene,
) -> anyhow::Result<bsg::MaterialGraph> {
    if let Some(raw) = raw && raw["use_nodes"] == true {
        crate::shader::compile(&raw["tree"], &studio["images"], scene)
    } else {
        Ok(material_graph(&crate::export::shader(material, raw)?))
    }
}

fn prepare_material(
    material: &Material,
    raw: Option<&Json>,
    studio: &Arc<Json>,
) -> anyhow::Result<bsg::PreparedMaterial> {
    let [r, g, b, a] = material.base_color;
    let factors = [r, g, b, a, material.roughness, material.metallic, material.noise_scale,
        material.bump_strength].map(f32::to_bits);
    let mut cache = MATERIALS.lock().unwrap();
    let depends_on_images = raw.is_some_and(|m| m["use_nodes"] == true);
    if let Some(i) = cache.iter().position(|entry| {
        entry.factors == factors && entry.raw.as_ref() == raw
            && entry.images.as_ref().is_none_or(|previous| {
                Arc::ptr_eq(previous, studio) || previous["images"] == studio["images"]
            })
    }) {
        let entry = cache.remove(i).unwrap();
        let result = entry.material.clone();
        cache.push_back(entry);
        return Ok(result);
    }
    let mut scene = bsg::Scene::default();
    let graph = lower_material(material, raw, studio, &mut scene)?;
    let prepared = bsg::PreparedMaterial::new(&graph, scene.resources, scene.assets)
        .map_err(|error| anyhow::anyhow!("invalid projected scene: {error}"))?;
    if cache.len() == 32 {
        cache.pop_front();
    }
    cache.push_back(MaterialEntry {
        factors, raw: raw.cloned(),
        images: depends_on_images.then(|| Arc::clone(studio)),
        material: prepared.clone(),
    });
    Ok(prepared)
}

fn scene(doc: &Document, incremental: bool) -> anyhow::Result<bsg::Scene> {
    scene_with_export(doc, incremental, None)
}

type ExportMeshes = BTreeMap<bsg::Id, Arc<bsg::Mesh>>;

fn scene_with_export(
    doc: &Document,
    incremental: bool,
    mut export: Option<&mut ExportMeshes>,
) -> anyhow::Result<bsg::Scene> {
    let mut scene = bsg::Scene::default();
    let mut materials = HashMap::new();
    let material_meta = studio::index(&doc.studio["materials"]);
    let objects = studio::index(&doc.studio["objects"]);
    let visibility = studio::Visibility::new(&doc.studio, "hide_render");
    let mut prepared = Vec::new();
    for (index, material) in doc.materials.iter().enumerate() {
        let index = u32::try_from(index).context("too many materials")?;
        let id = stable_id(MATERIAL_ID, index);
        let raw = material_meta.get(material.name.as_str()).copied();
        if incremental {
            prepare_material(material, raw, &doc.studio)?.insert(&mut scene, id)?;
        } else {
            let graph = lower_material(material, raw, &doc.studio, &mut scene)?;
            scene.materials.insert(id, graph);
        }
        materials.insert(material.name.as_str(), id);
    }
    if doc.meshes.iter().any(|object| object.material.is_none()) {
        let default = material_graph(&Shader { bump_strength: 0., ..Default::default() });
        scene.materials.insert(DEFAULT_MATERIAL_ID, default);
    }

    for (index, object) in doc.meshes.iter().enumerate() {
        let index = u32::try_from(index).context("too many objects")?;
        let entity_id = stable_id(OBJECT_ID, index);
        let geometry_id = stable_id(GEOMETRY_ID, index);
        let material_id = match &object.material {
            Some(name) => *materials.get(name.as_str()).with_context(|| {
                format!(
                    "object {:?} references missing material {name:?}",
                    object.name
                )
            })?,
            None => DEFAULT_MATERIAL_ID,
        };
        let meta = objects.get(object.name.as_str()).copied();
        let key = MeshKey::new(&object.geometry, meta);
        let slots = vec![material_id];
        if incremental {
            prepared.push((geometry_id, key.prepare(&object.geometry)?));
            scene.meshes.insert(geometry_id, bsg::Mesh { slots, ..Default::default() });
        } else if let Some(export) = export.as_deref_mut() {
            export.insert(geometry_id, crate::export::model_mesh(&object.geometry, key, meta)?);
            scene.meshes.insert(geometry_id, bsg::Mesh { slots, ..Default::default() });
        } else {
            scene.meshes.insert(geometry_id, key.build(&object.geometry, slots)?);
        }
        let mut entity = bsg::Entity::new(entity_id);
        entity.geometry = geometry_id;
        if meta.is_some_and(|r| visibility.hidden(r)) {
            entity.visibility = 0;
        }
        entity.transform = transform_affine(&object.transform);
        if !object.name.is_empty() {
            entity.name = scene.resources.string(&object.name)?;
        }
        scene.entities.insert(entity_id, entity);
    }

    if let Some(camera) = &doc.camera {
        let entity_id = stable_id(CAMERA_ID, 0);
        let mut entity = bsg::Entity::new(entity_id);
        entity.transform = transform_affine(&camera.transform);
        entity.name = scene.resources.string("Camera")?;
        scene.entities.insert(entity_id, entity);
        scene.cameras.insert(
            entity_id,
            bsg::Camera {
                entity: entity_id,
                projection: 1,
                fit: 0,
                lens_mm: camera.lens,
                sensor_x_mm: 36.0,
                sensor_y_mm: 24.0,
                shift_x: 0.0,
                shift_y: 0.0,
                ortho_scale: 1.0,
                near: 0.1,
                far: 1000.0,
                focus_m: 10.0,
                fstop: 2.8,
                aperture_ratio: 1.0,
                blade_rotation: 0.0,
                blades: 0,
                options: bsg::NULL,
            },
        );
        scene.render.camera = entity_id;
    }

    if let Some(light) = &doc.light {
        let (kind, size_x, size_y, radius, sun_angle) = match light.kind.as_str() {
            "POINT" => (1, 0.0, 0.0, light.size, 0.0),
            "SUN" => (2, 0.0, 0.0, 0.0, light.size),
            "AREA" => (4, light.size, light.size, 0.0, 0.0),
            other => anyhow::bail!(crate::FallbackRequired {
                reason: format!("light kind {other:?} is not supported"),
            }),
        };
        let entity_id = stable_id(LIGHT_ID, 0);
        let mut entity = bsg::Entity::new(entity_id);
        entity.transform = transform_affine(&light.transform);
        entity.name = scene.resources.string("Light")?;
        scene.entities.insert(entity_id, entity);
        scene.lights.insert(
            entity_id,
            bsg::Light {
                entity: entity_id,
                kind,
                flags: 0,
                rgb: light.color,
                energy: light.energy,
                size_x,
                size_y,
                radius,
                spot_angle: std::f32::consts::PI,
                blend: 0.0,
                sun_angle,
                shader: bsg::NULL,
                options: bsg::NULL,
            },
        );
    }

    if !doc.studio.is_null() {
        crate::settings::project(&doc.studio, &mut scene)?;
    }
    for (id, prepared) in prepared {
        if let Some(mesh) = scene.meshes.remove(&id) {
            prepared.insert(&mut scene, id, mesh.slots)?;
        }
    }
    Ok(scene)
}

/// Model export retains corner normals, UV seams and camera optics. The
/// studio ground is a render aid, not part of the authored model. Use the
/// base PBR value for procedural color inputs glTF cannot represent.
#[cfg(test)]
pub(crate) fn model(doc: &Document) -> anyhow::Result<bsg::Scene> {
    model_scene(doc, None)
}

pub(crate) fn model_shared(doc: &Document) -> anyhow::Result<(bsg::Scene, ExportMeshes)> {
    let mut meshes = ExportMeshes::new();
    let scene = model_scene(doc, Some(&mut meshes))?;
    Ok((scene, meshes))
}

fn model_scene(doc: &Document, meshes: Option<&mut ExportMeshes>) -> anyhow::Result<bsg::Scene> {
    let mut model = scene_with_export(doc, false, meshes)?;
    let objects = studio::index(&doc.studio["objects"]);
    let materials = studio::index(&doc.studio["materials"]);
    for (index, object) in doc.meshes.iter().enumerate() {
        if objects.get(object.name.as_str()).is_some_and(|r| r["studioRig"] == true)
        {
            model.entities.remove(&stable_id(OBJECT_ID, index as u32));
        }
    }
    for (index, material) in doc.materials.iter().enumerate() {
        let raw = materials.get(material.name.as_str()).copied();
        if raw.is_some_and(|m| m["shape_sig"].is_string()) {
            let shader = crate::export::shader(material, raw)?;
            model.materials.insert(
                stable_id(MATERIAL_ID, index as u32),
                material_graph(&shader),
            );
        }
    }
    Ok(model)
}

pub(crate) fn session(doc: &Document) -> anyhow::Result<bsg::Snapshot> {
    scene(doc, true)?.build().map_err(|error| anyhow::anyhow!("invalid projected scene: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Camera, Geometry, Light, Object};

    fn quad() -> Geometry {
        Geometry {
            positions: vec![
                [0.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                [1.0, 1.0, 0.0],
                [0.0, 1.0, 0.0],
            ],
            indices: vec![[0, 1, 2], [0, 2, 3]],
        }
    }

    fn reference_split(g: &Geometry, angle: f32) -> Vec<[f32; 3]> {
        use glam::Vec3;
        let count = g.indices.len() * 3;
        let mut parent = (0..count as u32).collect::<Vec<_>>();
        let mut edges = Vec::with_capacity(count);
        let mut normals = Vec::with_capacity(g.indices.len());
        for (i, face) in g.indices.iter().enumerate() {
            let [a, b, c] = face.map(|v| Vec3::from_array(g.positions[v as usize]));
            normals.push((b - a).cross(c - a).normalize_or_zero());
            for j in 0..3 {
                let (x, y) = (face[j], face[(j + 1) % 3]);
                edges.push((x.min(y), x.max(y), (3 * i + j) as u32));
            }
        }
        edges.sort_unstable();
        fn root(p: &mut [u32], mut c: u32) -> u32 {
            while p[c as usize] != c {
                p[c as usize] = p[p[c as usize] as usize];
                c = p[c as usize];
            }
            c
        }
        let threshold = angle.cos();
        let next = |i: u32| i / 3 * 3 + (i + 1) % 3;
        for group in edges.chunk_by(|a, b| a.0 == b.0 && a.1 == b.1) {
            let &[(_, _, i), (_, _, j)] = group else {
                continue;
            };
            if normals[i as usize / 3].dot(normals[j as usize / 3]) < threshold
                || g.indices[i as usize / 3][i as usize % 3] == g.indices[j as usize / 3][j as usize % 3]
            {
                continue;
            }
            for (x, y) in [(i, next(j)), (next(i), j)] {
                let a = root(&mut parent, x);
                let b = root(&mut parent, y);
                parent[b as usize] = a;
            }
        }
        let mut totals = vec![Vec3::ZERO; count];
        for (i, face) in g.indices.iter().enumerate() {
            let p = face.map(|v| Vec3::from_array(g.positions[v as usize]));
            for j in 0..3 {
                let a = (p[(j + 1) % 3] - p[j]).normalize_or_zero();
                let b = (p[(j + 2) % 3] - p[j]).normalize_or_zero();
                let weight = a.dot(b).clamp(-1., 1.).acos();
                let fan = root(&mut parent, (3 * i + j) as u32);
                totals[fan as usize] += weight * normals[i];
            }
        }
        (0..count)
            .map(|i| {
                let fan = root(&mut parent, i as u32);
                totals[fan as usize].try_normalize().unwrap_or(Vec3::Z).to_array()
            })
            .collect()
    }

    #[test]
    fn shared_corner_adjacency_preserves_normal_bits() {
        use serde_json::json;
        use std::f32::consts::{FRAC_PI_2, PI};
        let (_, sphere) = crate::commands::primitive(
            "mesh.primitive_uv_sphere_add",
            &json!({"radius": 1.1, "segments": 100, "ring_count": 96}),
        ).unwrap();
        assert!(sphere.indices.len() >= crate::topology::PARALLEL_MESH);
        let (_, cube) = crate::commands::primitive("mesh.primitive_cube_add", &json!({"size": 1.})).unwrap();
        let mut non_manifold = quad();
        non_manifold.positions.push([1., 0.5, 0.5]);
        non_manifold.indices.push([0, 2, 4]);
        let mut collapsed = quad();
        collapsed.indices.push([0, 1, 0]);
        for (kind, geometry) in [("sphere", sphere), ("cube", cube), ("open", quad()),
            ("non-manifold", non_manifold), ("collapsed", collapsed)]
        {
            let mesh = Mesh::from(geometry);
            for angle in [0., 0.01, 0.63, FRAC_PI_2, 2.4, PI] {
                let expected = reference_split(&mesh, angle);
                let actual = split_normals(&mesh, angle).unwrap();
                assert_eq!(expected.len(), actual.len());
                for (i, (a, b)) in expected.into_iter().zip(actual).enumerate() {
                    assert_eq!(a.map(f32::to_bits), b.map(f32::to_bits), "{kind}, {angle}, corner {i}");
                }
            }
        }
    }

    fn slab_string(snapshot: &bsg::Snapshot, hash: bsg::H) -> String {
        let bytes = snapshot.bytes(hash).unwrap();
        assert_eq!(u32::from_le_bytes(bytes[..4].try_into().unwrap()), 1);
        let len = usize::try_from(u32::from_le_bytes(bytes[4..8].try_into().unwrap())).unwrap();
        std::str::from_utf8(&bytes[8..8 + len]).unwrap().to_owned()
    }

    #[test]
    fn projects_mesh_material_camera_and_light() {
        let doc = Document {
            warnings: Vec::new(),
            active: None,
            revision: 9,
            bulk: Default::default(),
            studio: serde_json::json!({"materials":[{"name":"Paint","emission_color":[1.,0.5,0.],"emission_strength":4.,"transmission":0.25}]}).into(),
            meshes: vec![Object {
                name: "Cube".into(),
                transform: Transform {
                    location: [1.0, 2.0, 3.0],
                    rotation: [0.0, 0.0, std::f32::consts::FRAC_PI_2],
                    scale: [2.0, 1.0, 1.0],
                },
                geometry: quad().into(),
                material: Some("Paint".into()),
            }],
            materials: vec![crate::Material {
                name: "Paint".into(),
                base_color: [0.2, 0.4, 0.6, 0.8],
                roughness: 0.3,
                metallic: 0.7,
                bump_strength: 0.25,
                noise_scale: 4.0,
            }],
            camera: Some(Camera {
                transform: Transform {
                    location: [0.0, 0.0, 5.0],
                    ..Default::default()
                },
                lens: 35.0,
            }),
            light: Some(Light {
                transform: Transform::default(),
                kind: "AREA".into(),
                color: [1.0, 0.8, 0.6],
                energy: 250.0,
                size: 1.5,
            }),
        };
        let snapshot = session(&doc).unwrap();
        assert_eq!(snapshot.revision(), 0);

        let object_id = stable_id(OBJECT_ID, 0);
        let entity = snapshot.entity(object_id).unwrap();
        assert_eq!(slab_string(&snapshot, entity.name), "Cube");
        assert_eq!(entity.geometry, stable_id(GEOMETRY_ID, 0));
        let [a, _, _, x, d, _, _, y, g, _, _, z] = entity.transform;
        assert!((x - 1.0).abs() < 1e-5 && (y - 2.0).abs() < 1e-5 && (z - 3.0).abs() < 1e-5);
        assert!(a.abs() < 1e-5 && (d - 2.0).abs() < 1e-5 && g.abs() < 1e-5);

        let view = snapshot.mesh_view(entity.geometry).unwrap();
        assert_eq!(view.positions.len(), 4);
        assert_eq!(view.triangle(1), Some([0, 2, 3]));
        assert_eq!(view.slots.len(), 1);
        assert_eq!(view.slots[0], stable_id(MATERIAL_ID, 0));

        let graph = snapshot.material(view.slots[0]).unwrap();
        assert_eq!(graph.nodes.len(), 3);
        assert_eq!(graph.nodes[&1].ty, "principled_bsdf");
        assert_eq!(graph.nodes[&2].ty, "noise_texture");
        assert_eq!(graph.nodes[&3].ty, "bump");
        assert_eq!(
            graph.nodes[&1].params.get("base_color"),
            Some(&Value::F3([0.2, 0.4, 0.6]))
        );
        assert_eq!(graph.nodes[&1].params.get("alpha"), Some(&Value::F32(0.8)));
        assert_eq!(
            graph.nodes[&1].params["emission_color"],
            Value::F3([1., 0.5, 0.])
        );
        assert_eq!(graph.nodes[&1].params["emission_strength"], Value::F32(4.));
        assert_eq!(graph.nodes[&1].params["transmission"], Value::F32(0.25));
        assert_eq!(graph.nodes[&2].params.get("scale"), Some(&Value::F32(4.0)));
        assert_eq!(
            graph.nodes[&3].params.get("strength"),
            Some(&Value::F32(0.25))
        );
        assert!(graph.links.iter().any(|link| {
            link.src == 2 && link.out == "fac" && link.dst == 3 && link.inlet == "height"
        }));
        assert!(graph.links.iter().any(|link| {
            link.src == 3 && link.out == "normal" && link.dst == 1 && link.inlet == "normal"
        }));

        let camera_id = stable_id(CAMERA_ID, 0);
        let camera_entity = snapshot.entity(camera_id).unwrap();
        assert_eq!(slab_string(&snapshot, camera_entity.name), "Camera");
        assert_eq!(camera_entity.transform[11], 5.0);
        assert_eq!(snapshot.camera(camera_id).unwrap().lens_mm, 35.0);
        assert_eq!(snapshot.render_settings().camera, camera_id);

        let light_id = stable_id(LIGHT_ID, 0);
        assert_eq!(
            slab_string(&snapshot, snapshot.entity(light_id).unwrap().name),
            "Light"
        );
        let light = snapshot.light(light_id).unwrap();
        assert_eq!(light.kind, 4);
        assert_eq!(light.rgb, [1.0, 0.8, 0.6]);
        assert_eq!(light.energy, 250.0);
        assert_eq!((light.size_x, light.size_y), (1.5, 1.5));
    }

    #[test]
    fn missing_optional_material_uses_default_slot() {
        let doc = Document {
            meshes: vec![Object {
                name: "Plain".into(),
                geometry: quad().into(),
                material: None,
                ..Default::default()
            }],
            ..Default::default()
        };
        let snapshot = session(&doc).unwrap();
        let view = snapshot
            .mesh_view(snapshot.entity(stable_id(OBJECT_ID, 0)).unwrap().geometry)
            .unwrap();
        assert_eq!(view.slots, &[DEFAULT_MATERIAL_ID][..]);
        assert!(snapshot.material(DEFAULT_MATERIAL_ID).is_some());
    }

    #[test]
    fn incremental_root_matches_full_mesh_projection() {
        let mut doc = Document {
            meshes: vec![
                Object { name: "First".into(), geometry: quad().into(), ..Default::default() },
                Object { name: "Second".into(), geometry: quad().into(), ..Default::default() },
            ],
            materials: vec![Material { name: "Paint".into(), ..Default::default() }],
            studio: serde_json::json!({
                "objects": [
                    {"name":"First","type":"MESH","shape":true,"smooth":true,"angle":0.5},
                    {"name":"Second","type":"MESH","primitive":"plane"}
                ]
            }).into(),
            ..Default::default()
        };
        let check = |doc: &Document| {
            let incremental = session(doc).unwrap();
            let full = scene(doc, false).unwrap().build().unwrap();
            assert_eq!(incremental.root(), full.root());
            assert_eq!(incremental.descriptor(), full.descriptor());
            incremental
        };
        let original = check(&doc);
        let mesh = original.mesh(stable_id(GEOMETRY_ID, 0)).unwrap();
        doc.meshes[0].transform.location[1] = 1.0;
        let translated = check(&doc);
        assert_ne!(original.root(), translated.root());
        assert!(std::ptr::eq(original.slab(mesh.positions).unwrap(), translated.slab(mesh.positions).unwrap()));
        doc.meshes[0].material = Some("Paint".into());
        doc.materials[0].roughness = 0.2;
        let painted = check(&doc);
        assert_ne!(painted.root(), translated.root());
        assert!(std::ptr::eq(painted.slab(mesh.positions).unwrap(), translated.slab(mesh.positions).unwrap()));
        doc.meshes[0].geometry.positions[0][2] = 0.25;
        let edited = check(&doc);
        assert_ne!(edited.root(), painted.root());
        doc.meshes.remove(0);
        assert_ne!(check(&doc).root(), edited.root());
    }

    #[test]
    fn unsupported_light_kind_requires_fallback() {
        let doc = Document {
            light: Some(Light {
                kind: "SPOT".into(),
                ..Default::default()
            }),
            ..Default::default()
        };
        let error = match session(&doc) {
            Ok(_) => panic!("expected fallback"),
            Err(error) => error,
        };
        assert!(error.downcast_ref::<crate::FallbackRequired>().is_some());
    }
}
