//! The polygon scene every exchange format is read into and written from.
//!
//! Coordinates are Blender's: right-handed, Z up, metres. Normals and UVs are
//! per face corner, so a format's own seams survive; UV v points up.
use glam::{DMat3, Mat4, Vec3};
use rayon::prelude::*;
use std::collections::BTreeMap;

pub const IDENTITY: [f32; 12] = [1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0.];

/// UV transform (KHR_texture_transform) on a material texture slot.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct UvTransform {
    pub offset: [f32; 2],
    pub rotation: f32,
    pub scale: [f32; 2],
}

impl Default for UvTransform {
    fn default() -> Self {
        Self {
            offset: [0.0, 0.0],
            rotation: 0.0,
            scale: [1.0, 1.0],
        }
    }
}

/// The values of one MTL material as Blender's OBJ importer reads them;
/// negative numbers were not written.
#[derive(Clone, Debug, PartialEq)]
pub struct Mtl {
    pub color: [f32; 3],
    pub ambient: [f32; 3],
    pub specular: [f32; 3],
    pub emission: [f32; 3],
    pub transmission: [f32; 3],
    pub spec_exponent: f32,
    pub ior: f32,
    pub alpha: f32,
    pub illum: i32,
    pub roughness: f32,
    pub metallic: f32,
    pub sheen: f32,
    pub coat: f32,
    pub coat_roughness: f32,
    pub anisotropy: f32,
    pub anisotropy_rotation: f32,
    pub bump: f32,
    /// Image maps in Blender's texture order.
    pub maps: Vec<MtlMap>,
    /// `mtl_name_collision_mode='REFERENCE_EXISTING'`.
    pub reuse_existing: bool,
}

impl Default for Mtl {
    fn default() -> Self {
        Self {
            color: [-1.; 3], ambient: [-1.; 3], specular: [-1.; 3], emission: [-1.; 3], transmission: [-1.; 3],
            spec_exponent: -1., ior: -1., alpha: -1., illum: -1, roughness: -1., metallic: -1., sheen: -1.,
            coat: -1., coat_roughness: -1., anisotropy: -1., anisotropy_rotation: -1., bump: -1., maps: Vec::new(),
            reuse_existing: false,
        }
    }
}

/// One `map_*` statement: the socket it feeds and the image it names.
#[derive(Clone, Debug, PartialEq)]
pub struct MtlMap {
    pub order: usize,
    pub socket: &'static str,
    pub path: String,
    pub offset: [f32; 3],
    pub scale: [f32; 3],
    pub sphere: bool,
    /// Pixel size of the resolved image; zero when the file is missing.
    pub size: [u32; 2],
}

/// Per-mesh OBJ data the polygon model has no place for.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ObjData {
    /// Vertex group names and their vertices.
    pub groups: Vec<Vec<(String, Vec<u32>)>>,
    /// Colours per vertex, when every vertex of the mesh has one.
    pub point_colors: Vec<Option<Vec<[f32; 4]>>>,
    /// File normals on vertices, converted to packed Blender corner normals when installed.
    pub point_normals: Vec<Option<Vec<[f32; 3]>>>,
    /// Point attributes per mesh: name, components and the flattened values.
    pub attributes: Vec<Vec<(String, usize, Vec<f32>)>>,
    pub curves: Vec<ObjCurve>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ObjCurve {
    pub name: String,
    pub points: Vec<[f32; 4]>,
    pub order: u16,
    pub flags: u8,
    pub knots: Vec<f32>,
    pub transform: Mat4,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Material {
    pub name: String,
    pub mtl: Option<Box<Mtl>>,
    pub base_color: [f32; 4],
    /// The colour attribute of the meshes that is multiplied into the base colour.
    pub vertex_color: Option<String>,
    pub metallic: f32,
    pub roughness: f32,
    pub emissive: [f32; 3],
    /// Index into [`Model::textures`] of the base colour image.
    pub texture: Option<usize>,
    /// Whether the base colour image's alpha is the surface's.
    pub alpha_texture: bool,
    /// The image holding roughness in green and metallic in blue.
    pub metallic_roughness_texture: Option<usize>,
    /// Standalone roughness / metallic / bump / alpha maps (OBJ .mtl / FBX).
    pub roughness_texture: Option<usize>,
    pub metallic_texture: Option<usize>,
    pub bump_texture: Option<usize>,
    pub alpha_map_texture: Option<usize>,
    /// The tangent-space normal map and how strongly it bends the normal.
    pub normal_texture: Option<usize>,
    pub normal_scale: f32,
    pub occlusion_texture: Option<usize>,
    pub occlusion_strength: f32,
    pub emissive_texture: Option<usize>,
    pub alpha_mode: String,
    pub alpha_cutoff: f32,
    pub double_sided: bool,
    /// Per-slot KHR_texture_transform keyed by slot name ("base_color", "normal", etc.).
    pub uv_transforms: BTreeMap<String, UvTransform>,
    pub(super) fbx_texture_mapping: BTreeMap<&'static str, [[f32; 3]; 3]>,
    /// Per-slot TEXCOORD_n index keyed by slot name.
    pub tex_coords: BTreeMap<String, u32>,
    /// Explicit named UV layer for a material texture slot.
    pub uv_names: BTreeMap<String, String>,
    /// Explicit Blender image extension mode for a texture slot.
    pub uv_wrap: BTreeMap<String, String>,
    /// Explicit scalar output of an image (`r`, `g`, `b`, or `a`).
    pub image_channels: BTreeMap<String, &'static str>,
    /// KHR_materials_* extensions
    pub unlit: bool,
    pub ior: Option<f32>,
    pub clearcoat_factor: Option<f32>,
    pub clearcoat_roughness: Option<f32>,
    pub clearcoat_texture: Option<usize>,
    pub clearcoat_roughness_texture: Option<usize>,
    pub clearcoat_normal_texture: Option<usize>,
    pub transmission_factor: Option<f32>,
    pub transmission_texture: Option<usize>,
    pub sheen_color: Option<[f32; 3]>,
    pub sheen_roughness: Option<f32>,
    pub sheen_color_texture: Option<usize>,
    pub sheen_roughness_texture: Option<usize>,
    pub specular_factor: Option<f32>,
    pub specular_color: Option<[f32; 3]>,
    pub specular_texture: Option<usize>,
    pub specular_color_texture: Option<usize>,
    pub volume_thickness: Option<f32>,
    pub volume_attenuation_distance: Option<f32>,
    pub volume_attenuation_color: Option<[f32; 3]>,
    pub anisotropy_strength: Option<f32>,
    pub anisotropy_rotation: Option<f32>,
    pub iridescence_factor: Option<f32>,
    pub iridescence_ior: Option<f32>,
    pub iridescence_thickness_min: Option<f32>,
    pub iridescence_thickness_max: Option<f32>,
    pub dispersion: Option<f32>,
}

impl Material {
    pub fn named(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            mtl: None,
            base_color: [0.8, 0.8, 0.8, 1.0],
            vertex_color: None,
            metallic: 0.0,
            roughness: 0.5,
            emissive: [0.0; 3],
            texture: None,
            alpha_texture: false,
            metallic_roughness_texture: None,
            roughness_texture: None,
            metallic_texture: None,
            bump_texture: None,
            alpha_map_texture: None,
            normal_texture: None,
            normal_scale: 1.0,
            occlusion_texture: None,
            occlusion_strength: 1.0,
            emissive_texture: None,
            alpha_mode: "OPAQUE".into(),
            alpha_cutoff: 0.5,
            double_sided: true,
            uv_transforms: BTreeMap::new(),
            fbx_texture_mapping: BTreeMap::new(),
            tex_coords: BTreeMap::new(),
            uv_names: BTreeMap::new(),
            uv_wrap: BTreeMap::new(),
            image_channels: BTreeMap::new(),
            unlit: false,
            ior: None,
            clearcoat_factor: None,
            clearcoat_roughness: None,
            clearcoat_texture: None,
            clearcoat_roughness_texture: None,
            clearcoat_normal_texture: None,
            transmission_factor: None,
            transmission_texture: None,
            sheen_color: None,
            sheen_roughness: None,
            sheen_color_texture: None,
            sheen_roughness_texture: None,
            specular_factor: None,
            specular_color: None,
            specular_texture: None,
            specular_color_texture: None,
            volume_thickness: None,
            volume_attenuation_distance: None,
            volume_attenuation_color: None,
            anisotropy_strength: None,
            anisotropy_rotation: None,
            iridescence_factor: None,
            iridescence_ior: None,
            iridescence_thickness_min: None,
            iridescence_thickness_max: None,
            dispersion: None,
        }
    }

    /// Every image the material samples.
    pub fn images(&self) -> impl Iterator<Item = usize> {
        [
            self.texture,
            self.metallic_roughness_texture,
            self.roughness_texture,
            self.metallic_texture,
            self.bump_texture,
            self.alpha_map_texture,
            self.normal_texture,
            self.occlusion_texture,
            self.emissive_texture,
            self.clearcoat_texture,
            self.clearcoat_roughness_texture,
            self.clearcoat_normal_texture,
            self.transmission_texture,
            self.sheen_color_texture,
            self.sheen_roughness_texture,
            self.specular_texture,
            self.specular_color_texture,
        ]
        .into_iter()
        .flatten()
    }
}

/// An encoded image (PNG, JPEG or WebP) as the source file held it.
#[derive(Clone, Debug, PartialEq)]
pub struct Texture {
    pub name: String,
    pub bytes: Vec<u8>,
}

/// A relative shape key / morph target: per-position delta vectors and default weight.
#[derive(Clone, Debug, PartialEq)]
pub struct MorphTarget {
    pub name: String,
    /// One [dx, dy, dz] displacement per mesh position.
    pub deltas: Vec<[f32; 3]>,
    pub default_weight: f32,
}

pub(super) fn normal_transform(linear: DMat3, mirrored: bool) -> DMat3 {
    // The cofactor is the inverse transpose without its division, so a
    // millimetre scale does not underflow.
    let (x, y, z) = (linear.x_axis, linear.y_axis, linear.z_axis);
    DMat3::from_cols(y.cross(z), z.cross(x), x.cross(y)) * if mirrored { -1.0 } else { 1.0 }
}

pub(super) fn transform_normal(transform: DMat3, normal: [f32; 3]) -> [f32; 3] {
    (transform * Vec3::from_array(normal).as_dvec3()).normalize_or_zero().as_vec3().to_array()
}

pub(super) fn normalize_import_normal(normal: [f32; 3]) -> [f32; 3] {
    Vec3::from_array(normal).as_dvec3().normalize_or_zero().as_vec3().to_array()
}

#[derive(Clone, Debug, PartialEq)]
pub struct Mesh {
    pub name: String,
    /// Object to world, three rows of four.
    pub transform: [f32; 12],
    pub positions: Vec<[f32; 3]>,
    /// Explicit loose/line edges (for glTF LINES/LINE_LOOP/LINE_STRIP).
    pub edges: Vec<[u32; 2]>,
    /// One more entry than faces; empty for a mesh without faces.
    pub face_offsets: Vec<u32>,
    pub corners: Vec<u32>,
    /// Per corner, or empty.
    pub normals: Vec<[f32; 3]>,
    /// Face shading as authored by a format with an explicit policy.
    pub sharp_faces: Option<Vec<bool>>,
    /// Per corner, or empty.
    pub uvs: Vec<[f32; 2]>,
    /// Additional UV sets (TEXCOORD_1+) per corner: (name, values).
    pub extra_uvs: Vec<(String, Vec<[f32; 2]>)>,
    /// Vertex color attributes (COLOR_0+) per corner: (name, RGBA).
    pub colors: Vec<(String, Vec<[f32; 4]>)>,
    /// Custom per-corner float attributes (_ATTR): (name, width, flattened floats).
    pub custom_attrs: Vec<(String, usize, Vec<f32>)>,
    /// Slot per face, or empty when every face uses slot 0.
    pub face_slots: Vec<u32>,
    /// Index into [`Model::materials`] per slot.
    pub slots: Vec<Option<usize>>,
    /// Index into [`Model::skins`] of the skin that deforms the mesh.
    pub skin: Option<usize>,
    /// Per position, the joints that hold it and by how much; empty for a
    /// mesh without a skin.
    pub weights: Weights,
    /// Written meshes only: index into [`Model::rigs`] of the armature that
    /// deforms the mesh; `weights` then name that rig's joints. The mesh's
    /// positions and normals are the ones it has with the rig at rest.
    pub rig: Option<usize>,
    /// Exported meshes only: evaluated shape keys and their sampled weights,
    /// relative to this mesh with every key at zero.
    pub morphs: Vec<Morph>,
    /// Imported meshes only: relative shape-key deltas and default weights.
    /// Animation is indexed separately in [`Model::morph_motions`].
    pub morph_targets: Vec<MorphTarget>,
    pub variant_materials: Vec<VariantMapping>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VariantMapping {
    pub slot: usize,
    pub material: Option<usize>,
    pub variants: Vec<usize>,
}

impl Mesh {
    pub fn named(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            transform: IDENTITY,
            positions: Vec::new(),
            edges: Vec::new(),
            face_offsets: Vec::new(),
            corners: Vec::new(),
            normals: Vec::new(),
            sharp_faces: None,
            uvs: Vec::new(),
            extra_uvs: Vec::new(),
            colors: Vec::new(),
            custom_attrs: Vec::new(),
            face_slots: Vec::new(),
            slots: Vec::new(),
            skin: None,
            weights: Vec::new(),
            rig: None,
            morphs: Vec::new(),
            morph_targets: Vec::new(),
            variant_materials: Vec::new(),
        }
    }

    pub fn face_count(&self) -> usize {
        self.face_offsets.len().saturating_sub(1)
    }

    pub fn faces(&self) -> impl Iterator<Item = std::ops::Range<usize>> + '_ {
        self.face_offsets
            .windows(2)
            .map(|pair| pair[0] as usize..pair[1] as usize)
    }

    pub fn slot_of(&self, face: usize) -> u32 {
        self.face_slots.get(face).copied().unwrap_or(0)
    }

    /// Triangles a fan triangulation draws.
    pub fn triangle_count(&self) -> usize {
        self.faces().map(|face| face.len().saturating_sub(2)).sum()
    }

    pub fn push_face(&mut self, corners: &[u32]) {
        if self.face_offsets.is_empty() {
            self.face_offsets.push(0);
        }
        self.corners.extend_from_slice(corners);
        self.face_offsets.push(self.corners.len() as u32);
    }

    pub fn matrix(&self) -> Mat4 {
        let t = &self.transform;
        Mat4::from_cols_array(&[
            t[0], t[4], t[8], 0., t[1], t[5], t[9], 0., t[2], t[6], t[10], 0., t[3], t[7], t[11],
            1.,
        ])
    }

    pub fn set_matrix(&mut self, m: Mat4) {
        let c = m.to_cols_array();
        self.transform = [
            c[0], c[4], c[8], c[12], c[1], c[5], c[9], c[13], c[2], c[6], c[10], c[14],
        ];
    }

    /// Move the transform into the vertices, leaving the identity.
    pub fn bake(&mut self) {
        if self.transform == IDENTITY {
            return;
        }
        self.apply(self.matrix());
        self.transform = IDENTITY;
    }

    /// Transform positions and normals in place. A mirroring matrix reverses
    /// each face so its winding still faces outward.
    pub fn apply(&mut self, m: Mat4) {
        for p in &mut self.positions {
            *p = m.transform_point3(Vec3::from_array(*p)).to_array();
        }
        for target in &mut self.morph_targets {
            for d in &mut target.deltas {
                *d = m.transform_vector3(Vec3::from_array(*d)).to_array();
            }
        }
        let linear = DMat3::from_mat4(m.as_dmat4());
        let mirrored = linear.determinant() < 0.;
        if !self.normals.is_empty() {
            let transform = normal_transform(linear, mirrored);
            for n in &mut self.normals {
                *n = transform_normal(transform, *n);
            }
        }
        if mirrored {
            for face in self.face_offsets.windows(2) {
                let (start, end) = (face[0] as usize + 1, face[1] as usize);
                if start < end {
                    self.corners[start..end].reverse();
                    if !self.normals.is_empty() {
                        self.normals[start..end].reverse();
                    }
                    if !self.uvs.is_empty() {
                        self.uvs[start..end].reverse();
                    }
                    for (_, uvs) in &mut self.extra_uvs {
                        if uvs.len() == self.corners.len() {
                            uvs[start..end].reverse();
                        }
                    }
                    for (_, cols) in &mut self.colors {
                        if cols.len() == self.corners.len() {
                            cols[start..end].reverse();
                        }
                    }
                    for (_, width, values) in &mut self.custom_attrs {
                        if *width != 0 && values.len() == self.corners.len() * *width {
                            for i in 0..(end - start) / 2 {
                                let a = (start + i) * *width;
                                let b = (end - 1 - i) * *width;
                                for c in 0..*width {
                                    values.swap(a + c, b + c);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    /// Geometric normal of a face (Newell), unit length or zero.
    pub fn face_normal(&self, face: std::ops::Range<usize>) -> Vec3 {
        let ring = &self.corners[face];
        let mut n = Vec3::ZERO;
        for (i, &a) in ring.iter().enumerate() {
            let a = Vec3::from_array(self.positions[a as usize]);
            let b = Vec3::from_array(self.positions[ring[(i + 1) % ring.len()] as usize]);
            n += Vec3::new(
                (a.y - b.y) * (a.z + b.z),
                (a.z - b.z) * (a.x + b.x),
                (a.x - b.x) * (a.y + b.y),
            );
        }
        n.normalize_or_zero()
    }

    /// Reject what no format may carry and drop what no mesh may hold: a face
    /// with fewer than three distinct vertices.
    pub fn sanitize(&mut self) -> Result<usize, String> {
        self.sanitize_mesh(false)
    }

    fn sanitize_mesh(&mut self, normals_normalized: bool) -> Result<usize, String> {
        if self.positions.iter().flatten().any(|v| !v.is_finite()) {
            return Err(format!("mesh '{}' has a non-finite position", self.name));
        }
        if self.transform.iter().any(|v| !v.is_finite()) {
            return Err(format!("mesh '{}' has a non-finite transform", self.name));
        }
        if self.normals.iter().flatten().any(|v| !v.is_finite()) {
            return Err(format!("mesh '{}' has a non-finite normal", self.name));
        }
        if self.slots.is_empty() {
            self.face_slots.clear();
        } else if let Some(slot) = self
            .face_slots
            .iter()
            .find(|&&slot| slot as usize >= self.slots.len())
        {
            return Err(format!(
                "mesh '{}' uses material slot {slot} of {}",
                self.name,
                self.slots.len()
            ));
        }
        // OBJ installs its file normals with Blender's single f32 normalization.
        // The other readers use the normalized model rows directly.
        if self.sharp_faces.is_none() && !normals_normalized {
            for n in &mut self.normals {
                *n = normalize_import_normal(*n);
            }
        }
        if self.face_offsets.is_empty() && !self.corners.is_empty() {
            return Err(format!("mesh '{}' has corners without faces", self.name));
        }
        if self.face_offsets.first().is_some_and(|&first| first != 0)
            || self.face_offsets.windows(2).any(|pair| pair[1] < pair[0])
            || self
                .face_offsets
                .last()
                .is_some_and(|&end| end as usize != self.corners.len())
        {
            return Err(format!("mesh '{}' has invalid face offsets", self.name));
        }
        if self
            .corners
            .iter()
            .any(|&v| v as usize >= self.positions.len())
        {
            return Err(format!(
                "mesh '{}' indexes a vertex it has not got",
                self.name
            ));
        }
        for (what, len) in [("normal", self.normals.len()), ("UV", self.uvs.len())] {
            if len != 0 && len != self.corners.len() {
                return Err(format!(
                    "mesh '{}' has {len} {what}s for {} corners",
                    self.name,
                    self.corners.len()
                ));
            }
        }
        if !self.face_slots.is_empty() && self.face_slots.len() != self.face_count() {
            return Err(format!(
                "mesh '{}' has material indices for another face count",
                self.name
            ));
        }
        if self.uvs.iter().flatten().any(|v| !v.is_finite()) {
            return Err(format!("mesh '{}' has a non-finite UV", self.name));
        }
        let count = self.face_count();
        let (mut kept, mut next) = (0, 0);
        let mut seen = rustc_hash::FxHashSet::default();
        for index in 0..count {
            let from = self.face_offsets[index] as usize..self.face_offsets[index + 1] as usize;
            let ring = &self.corners[from.clone()];
            let distinct = match ring {
                [] | [_] | [_, _] => false,
                [a, b, c] => a != b && b != c && c != a,
                _ if ring.len() > 32 => {
                    seen.clear();
                    ring.iter().all(|v| seen.insert(*v))
                }
                _ => ring.iter().enumerate().all(|(i, v)| !ring[..i].contains(v)),
            };
            if !distinct { continue; }
            let len = from.len();
            if kept != index {
                self.corners.copy_within(from.clone(), next);
                if !self.normals.is_empty() { self.normals.copy_within(from.clone(), next); }
                if !self.uvs.is_empty() { self.uvs.copy_within(from, next); }
                if !self.face_slots.is_empty() { self.face_slots[kept] = self.face_slots[index]; }
                if let Some(sharp) = self.sharp_faces.as_mut() { sharp[kept] = sharp[index]; }
                self.face_offsets[kept] = next as u32;
            }
            kept += 1;
            next += len;
        }
        if kept != count {
            self.face_offsets[kept] = next as u32;
            self.face_offsets.truncate(kept + 1);
            self.corners.truncate(next);
            self.normals.truncate(next);
            self.uvs.truncate(next);
            self.face_slots.truncate(kept);
            if let Some(sharp) = &mut self.sharp_faces { sharp.truncate(kept); }
            self.extra_uvs.clear();
            self.colors.clear();
            self.custom_attrs.clear();
        }
        Ok(count - kept)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Projection {
    /// The vertical field of view in radians.
    Perspective { yfov: f32 },
    /// Half the view's width and height.
    Orthographic { xmag: f32, ymag: f32 },
}

/// A camera looking down its local -Z with +Y up, as glTF and Blender agree.
#[derive(Clone, Debug, PartialEq)]
pub struct Camera {
    pub name: String,
    /// Object to world, three rows of four.
    pub transform: [f32; 12],
    pub projection: Projection,
    pub near: f32,
    pub far: Option<f32>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LightKind {
    Point,
    Sun,
    /// Cone half-angles in radians.
    Spot {
        inner: f32,
        outer: f32,
    },
    /// A lit surface; only FBX carries one.
    Area,
}

/// A light shining down its local -Z.
#[derive(Clone, Debug, PartialEq)]
pub struct Light {
    pub name: String,
    /// Object to world, three rows of four.
    pub transform: [f32; 12],
    pub kind: LightKind,
    pub color: [f32; 3],
    /// Candela for a point or spot light, lux for a sun.
    pub intensity: f32,
    pub range: Option<f32>,
}

/// Per position of a mesh, the joints that hold it and by how much.
pub type Weights = Vec<Vec<(u32, f32)>>;

/// A bone of an imported skin. Its rest basis is in armature space.
#[derive(Clone, Debug, PartialEq)]
pub struct Joint {
    pub name: String,
    pub head: [f32; 3],
    pub tail: [f32; 3],
    pub rest_rotation: glam::Quat,
    /// Default pose, relative to the parent's posed basis (or the armature).
    pub pose_local: Mat4,
    /// Index of the parent joint in the skin.
    pub parent: Option<usize>,
    /// The joint's own axes at rest, where they are not those of the bone.
    pub axes: Option<[f32; 4]>,
}

impl Joint {
    pub(super) fn from_rest(
        name: String,
        parent: Option<usize>,
        rest: Mat4,
        length: f32,
        pose_local: Mat4,
    ) -> Self {
        let (_, rotation, head) = rest.to_scale_rotation_translation();
        Self {
            name,
            head: head.to_array(),
            tail: (head + rotation * Vec3::Y * length).to_array(),
            rest_rotation: rotation,
            pose_local,
            parent,
            axes: None,
        }
    }
}

/// The joints a skinned mesh's weights name by index.
#[derive(Clone, Debug, PartialEq)]
pub struct Skin {
    pub name: String,
    pub joints: Vec<Joint>,
    /// The armature object's default local transform. Skin meshes are in its space.
    pub transform: Mat4,
    pub(super) parent: Option<usize>,
    pub motions: Vec<ArmatureMotion>,
}

/// An empty node, stored before its children with a parent-relative transform.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct ImportParent {
    pub name: String,
    pub transform: Mat4,
    pub parent: Option<usize>,
    pub motions: Vec<ArmatureMotion>,
}

/// The movement of the imported armature object or one of its ancestors.
#[derive(Clone, Debug, PartialEq)]
pub struct ArmatureMotion {
    pub animation: usize,
    pub first_frame: i32,
    pub transforms: Vec<[f32; 12]>,
}

/// A shape key of a written mesh.
#[derive(Clone, Debug, PartialEq)]
pub struct Morph {
    pub name: String,
    /// Per position, where the key at 1 moves it, in the mesh's own space.
    pub offsets: Vec<[f32; 3]>,
    /// The key's value at the current frame.
    pub weight: f32,
    /// The key's value at each frame of [`Model::rig_frames`]; empty when it
    /// does not change.
    pub weights: Vec<f32>,
}

/// A bone of a [`Rig`]. Its matrices are world space, Z up, bone +Y along the
/// bone, as Blender's `object.matrix_world @ bone.matrix`.
#[derive(Clone, Debug, PartialEq)]
pub struct RigJoint {
    pub name: String,
    /// Index of the parent joint in the rig; a parent comes before its children.
    pub parent: Option<usize>,
    pub length: f32,
    /// At rest, with the armature object where the current frame puts it.
    pub rest: Mat4,
    /// At the current frame.
    pub pose: Mat4,
    /// At each frame of [`Model::rig_frames`]; empty when no animation is written.
    pub frames: Vec<Mat4>,
}

/// An armature object as it is written: every bone, posed.
#[derive(Clone, Debug, PartialEq)]
pub struct Rig {
    /// The armature object's name.
    pub name: String,
    /// The armature object's world transform at the current frame.
    pub world: Mat4,
    /// Its world transform at each frame; empty when no animation is written.
    pub frames: Vec<Mat4>,
    pub joints: Vec<RigJoint>,
}

/// The object a motion moves, by its index in the model.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Target {
    Mesh(usize),
    Camera(usize),
    Light(usize),
}

/// An object's world transform at each whole frame from `first_frame` on.
#[derive(Clone, Debug, PartialEq)]
pub struct Motion {
    /// Index into [`Model::animations`].
    pub animation: usize,
    pub target: Target,
    pub first_frame: i32,
    /// Object to world, three rows of four, one per frame.
    pub transforms: Vec<[f32; 12]>,
}

/// One imported bone's parent-relative pose, sampled at the take's frames.
#[derive(Clone, Debug, PartialEq)]
pub struct BoneMotion {
    pub animation: usize,
    pub skin: usize,
    pub joint: usize,
    pub first_frame: i32,
    pub transforms: Vec<[f32; 12]>,
}

/// One imported morph target's weights, sampled at the take's frames.
#[derive(Clone, Debug, PartialEq)]
pub struct MorphMotion {
    pub animation: usize,
    pub mesh: usize,
    pub target: usize,
    pub first_frame: i32,
    pub weights: Vec<f32>,
}

/// Three rows of four from a column-major matrix.
pub fn rows(m: Mat4) -> [f32; 12] {
    let c = m.to_cols_array();
    [
        c[0], c[4], c[8], c[12], c[1], c[5], c[9], c[13], c[2], c[6], c[10], c[14],
    ]
}

/// Additional basis/scale requested by a mesh exchange operator. Each codec
/// keeps its own default basis; the adjustment is relative to that basis.
pub(super) fn exchange_transform(
    engine:&ba_core::dom::NativeEngine, params:&serde_json::Value, obj:bool, export:bool,
) -> Result<Mat4,ba_protocol::CommandError> {
    let error=|message:String|super::invalid(message,"Use different forward and up axes and a positive scale.");
    let axis=|key:&str,default:&str| {
        let value=params.get(key).map_or(Ok(default),|v|v.as_str().ok_or_else(||error(format!("{key} must be an axis"))))?;
        Ok::<_,ba_protocol::CommandError>(match value {"NEGATIVE_X"=>"-X","NEGATIVE_Y"=>"-Y","NEGATIVE_Z"=>"-Z",s=>s}.to_owned())
    };
    let (forward,up)=if obj {("-Z","Y")} else {("Y","Z")};
    let mut scale=match params.get("global_scale") {
        None=>1.0,
        Some(value)=>value.as_f64().filter(|x|x.is_finite() && *x>0.0 && *x<=1e6)
            .ok_or_else(||error("global_scale must be positive and finite".into()))?,
    };
    if super::flag(params,"use_scene_unit",false)? {
        let scene=engine.value(engine.active_scene()?)?;
        if scene.int("unit.system")!=0 {
            let units=f64::from(scene.float("unit.scale_length"));
            if units>0.0 && units.is_finite() {scale *= if export {units} else {units.recip()};}
        }
    }
    let axes=super::bvh::axis_conversion(&axis("forward_axis",forward)?,&axis("up_axis",up)?).map_err(error)?.as_mat4();
    let default=if obj {y_up_to_z_up()} else {Mat4::IDENTITY};
    let basis=if export {default*axes.inverse()} else {axes*default.inverse()};
    Ok(basis*Mat4::from_scale(Vec3::splat(scale as f32)))
}

/// The column-major matrix of three rows of four.
pub fn matrix(t: &[f32; 12]) -> Mat4 {
    Mat4::from_cols_array(&[
        t[0], t[4], t[8], 0., t[1], t[5], t[9], 0., t[2], t[6], t[10], 0., t[3], t[7], t[11], 1.,
    ])
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct BoneKeys {
    /// Sample indices corresponding to the authored keys rather than the bake grid.
    pub samples: Vec<usize>,
    pub step: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct GltfData {
    pub cubic_bone_locations: std::collections::BTreeMap<(usize, usize, usize), Vec<(f32, [[f32; 3]; 3])>>,
    pub bone_channels: std::collections::HashMap<(usize, usize, usize), [bool; 3]>,
    pub bone_keys: std::collections::HashMap<(usize, usize, usize), [Option<BoneKeys>; 3]>,
    pub node_extras: std::collections::HashMap<Target, serde_json::Map<String, serde_json::Value>>,
    pub mesh_extras: std::collections::HashMap<usize, serde_json::Map<String, serde_json::Value>>,
    pub material_extras: std::collections::HashMap<usize, serde_json::Map<String, serde_json::Value>>,
    pub image_extras: std::collections::HashMap<usize, serde_json::Map<String, serde_json::Value>>,
    pub armature_extras: std::collections::HashMap<usize, serde_json::Map<String, serde_json::Value>>,
    pub bone_extras: std::collections::HashMap<usize, std::collections::HashMap<usize, serde_json::Map<String, serde_json::Value>>>,
    pub optic_parents: std::collections::HashMap<Target, usize>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Model {
    pub(super) gltf: GltfData,
    pub obj: ObjData,
    pub meshes: Vec<Mesh>,
    pub cameras: Vec<Camera>,
    pub lights: Vec<Light>,
    pub skins: Vec<Skin>,
    /// Written models only: armatures and their bind and pose data.
    pub rigs: Vec<Rig>,
    /// The first and last whole frame the rigs and shape keys are sampled at.
    pub rig_frames: Option<(i32, i32)>,
    /// The name of each animation the motions belong to; the first is the
    /// one the objects play.
    pub animations: Vec<String>,
    /// Imported takes can begin/end between frames; keep authored times as well
    /// as whole-frame samples. Exported motions use their integer frame range.
    pub(super) import_frames: Vec<Vec<f32>>,
    /// FBX supplies a scene rate; glTF seconds use the scene's current rate.
    pub(super) import_fps: Option<f64>,
    pub(super) import_parents: Vec<ImportParent>,
    /// FBX object transforms are parent-relative when an empty node owns them.
    pub(super) fbx_parents: std::collections::HashMap<Target, usize>,
    pub(super) fbx_rig_parents: std::collections::HashMap<Target, super::fbx::RigParent>,
    pub(super) fbx_camera_optics: Vec<super::fbx::CameraOptics>,
    pub(super) fbx_add_leaf_bones: bool,
    pub(super) fbx_takes: Vec<super::fbx::takes::Take>,
    pub(super) fbx_force_startend: bool,
    pub motions: Vec<Motion>,
    pub bone_motions: Vec<BoneMotion>,
    pub morph_motions: Vec<MorphMotion>,
    pub variants: Vec<String>,
    pub materials: Vec<Material>,
    pub textures: Vec<Texture>,
    pub warnings: Vec<String>,
    /// Material index by name, for [`Model::material`].
    pub(super) by_name: std::collections::HashMap<String, usize>,
}

/// The authored times plus integral samples inside the take.
pub(super) fn take_frames(
    first: f64,
    last: f64,
    keys: impl Iterator<Item = f64>,
) -> Result<Vec<f32>, String> {
    // Blender keys are float and cannot distinguish frames past 2^24.
    const LIMIT: f64 = 16_777_215.;
    if !first.is_finite() || !last.is_finite() || last < first
        || first < -LIMIT || last > LIMIT || last - first > 100_000.
    {
        return Err("animation exceeds the supported bake range".into());
    }
    let mut frames = Vec::with_capacity((last - first) as usize + 2);
    frames.extend([first as f32, last as f32]);
    frames.extend((first.ceil() as i32..=last.floor() as i32).map(|frame| frame as f32));
    for key in keys {
        if !key.is_finite() || key < first || key > last {
            return Err("animation has a key outside its take".into());
        }
        frames.push(key as f32);
    }
    for frame in &mut frames {
        let rounded = frame.round();
        if (*frame - rounded).abs() < 2e-5 {
            *frame = rounded;
        }
    }
    frames.sort_unstable_by(f32::total_cmp);
    frames.dedup();
    Ok(frames)
}

impl Model {
    pub(super) fn import_parent(
        &mut self,
        source: usize,
        mapping: &mut std::collections::BTreeMap<usize, usize>,
        mut read: impl FnMut(usize) -> (String, Mat4, Option<usize>),
    ) -> usize {
        let mut node = Some(source);
        let mut missing = Vec::new();
        while let Some(index) = node {
            if mapping.contains_key(&index) {
                break;
            }
            let (name, transform, parent) = read(index);
            missing.push((index, name, transform));
            node = parent;
        }
        let mut parent = node.and_then(|node| mapping.get(&node).copied());
        while let Some((source, name, transform)) = missing.pop() {
            let index = self.import_parents.len();
            mapping.insert(source, index);
            self.import_parents.push(ImportParent {
                name, transform, parent, motions: Vec::new(),
            });
            parent = Some(index);
        }
        mapping[&source]
    }

    pub(super) fn motion_frame(&self, animation: usize, first: i32, index: usize) -> f64 {
        self.import_frames.get(animation).and_then(|frames| frames.get(index))
            .map_or_else(|| f64::from(first) + index as f64, |&frame| f64::from(frame))
    }
    /// The material's index, added when the name is new.
    pub fn material(&mut self, name: &str) -> usize {
        // Materials are also pushed directly: the index follows them.
        if self.by_name.len() != self.materials.len() {
            self.by_name.clear();
            for (index, material) in self.materials.iter().enumerate() {
                self.by_name.entry(material.name.clone()).or_insert(index);
            }
        }
        if let Some(&index) = self.by_name.get(name) {
            return index;
        }
        self.materials.push(Material::named(name));
        self.by_name
            .insert(name.to_owned(), self.materials.len() - 1);
        self.materials.len() - 1
    }

    pub fn triangle_count(&self) -> usize {
        self.meshes.iter().map(Mesh::triangle_count).sum()
    }

    pub fn vertex_count(&self) -> usize {
        self.meshes.iter().map(|mesh| mesh.positions.len()).sum()
    }

    pub fn sanitize(&mut self) -> Result<(), String> {
        self.sanitize_models(false)
    }

    pub(super) fn sanitize_with_normalized_normals(&mut self) -> Result<(), String> {
        self.sanitize_models(true)
    }

    fn sanitize_models(&mut self, normals_normalized: bool) -> Result<(), String> {
        if let Some(material) = self
            .materials
            .iter()
            .find(|m| m.images().any(|t| t >= self.textures.len()))
        {
            return Err(format!(
                "material '{}' names a texture the file has not got",
                material.name
            ));
        }
        let dropped: Vec<_> = self.meshes.par_iter_mut()
            .map(|mesh| mesh.sanitize_mesh(normals_normalized)).collect();
        for (mesh, dropped) in self.meshes.iter().zip(dropped) {
            let dropped = dropped?;
            if dropped > 0 {
                self.warnings.push(format!(
                    "{}: dropped {dropped} face(s) with fewer than three distinct vertices",
                    mesh.name
                ));
            }
            if let Some(slot) = mesh
                .slots
                .iter()
                .flatten()
                .find(|&&m| m >= self.materials.len())
            {
                return Err(format!(
                    "mesh '{}' names material {slot}, which the file has not got",
                    mesh.name
                ));
            }
        }
        Ok(())
    }
}

/// glTF, OBJ and FBX Y-up to Blender Z-up: (x, y, z) becomes (x, -z, y).
pub fn y_up_to_z_up() -> Mat4 {
    Mat4::from_cols_array(&[
        1., 0., 0., 0., 0., 0., 1., 0., 0., -1., 0., 0., 0., 0., 0., 1.,
    ])
}

/// Blender Z-up to Y-up: (x, y, z) becomes (x, z, -y).
pub fn z_up_to_y_up() -> Mat4 {
    y_up_to_z_up().transpose()
}
