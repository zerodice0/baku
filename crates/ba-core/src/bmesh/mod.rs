//! Indexed polygon editing for `mesh.bmesh_ops`. The caller admits operations
//! against ba-spec. Edges retain input order; newly created edges follow
//! first loop use. Seams live on corners, not on shared positions.
use anyhow::{Context, Result, bail, ensure};
use glam::{Vec2, Vec3};
use serde_json::Value;
use rustc_hash::{FxHashMap, FxHashSet};
use std::collections::{BTreeMap, BTreeSet};
pub mod attrs;
/// Blender's polyfill beautify on the ear-clipped triangles of one face.
pub fn beautify_triangles(
    tris: &mut [[usize; 3]],
    position: impl Fn(usize) -> glam::Vec3,
    normal: glam::Vec3,
) {
    topology::improve(tris, position, normal);
}

mod bevel;
mod bridge_edit;
mod bullet_hull;
pub(crate) use bullet_hull::hull_faces;
mod circularize;
pub use circularize::CircularizeOptions;
mod deform;
mod edge_loop_edit;
mod edit_topology;
pub use edge_loop_edit::{
    AnnotationFit, CurveOptions, Elevation, curve_selected_loops, fit_annotation,
    relax_selected_edges, space_selected_edges,
};
mod editor_topology;
mod face_edgenet;
mod grid_fill_edit;
mod heap;
mod weld_normals;
pub(crate) mod winding;
pub(crate) use heap::Heap;
mod sculpt_trim;
mod intersect_edit;
mod intersect_exact;
pub(crate) use intersect_exact::{ExactBoolean,ExactOverlapCache};
pub use intersect_edit::{FloatIntersection, IntersectionSeparation};
pub(crate) use intersect_edit::{FloatMeshInput, FloatMeshOutput};
mod knife_edit;
pub use knife_edit::KnifeGesture;
mod mirror_edit;
mod rip_edit;
mod ring_subdivide;
mod planar_dissolve;
mod region;
mod script_faces;
mod script_connect;
mod script_laplacian;
mod script_reduce;
mod script_offset;
mod script_topology;
mod script_wireframe;
mod selection;
mod selection_region;
mod stock;
mod subdivide;
mod topology;
pub mod uv;
pub use attrs::MeshAttrs;
pub use script_faces::JoinTriangleLimits;
pub use script_wireframe::WireframeOptions;
pub use selection::EditSelection;
pub(crate) use selection::{LoopTopology, walk_loops};

pub type Edge = [usize; 2];
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Corner {
    pub vertex: usize,
    pub uv: Vec2,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Face {
    pub corners: Vec<Corner>,
    pub material: u32,
    pub smooth: bool,
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Mesh {
    pub positions: Vec<Vec3>,
    /// Includes loose edges. Omitted polygon edges are inferred at entry.
    pub edges: Vec<Edge>,
    pub faces: Vec<Face>,
    /// Preserved & interpolated CustomData/AttributeStorage layers, vertex groups, and shape keys.
    pub attrs: MeshAttrs,
}

fn key(a: usize, b: usize) -> Edge {
    [a.min(b), a.max(b)]
}

/// The two orthonormal projection axes perpendicular to a unit normal.
pub(crate) fn ortho_basis(n: Vec3) -> [Vec3; 2] {
    let f = n.x * n.x + n.y * n.y;
    if f > f32::EPSILON {
        let d = 1. / f.sqrt();
        let x = Vec3::new(n.y * d, -n.x * d, 0.);
        [x, Vec3::new(-n.z * x.y, n.z * x.x, n.x * x.y - n.y * x.x)]
    } else {
        [Vec3::new(if n.z < 0. { -1. } else { 1. }, 0., 0.), Vec3::Y]
    }
}

// BMesh index limits keep each endpoint within 32 bits.
fn packed_edge([a, b]: Edge) -> u64 {
    ((a as u64) << 32) | b as u64
}

impl Face {
    pub fn new(vertices: impl IntoIterator<Item = usize>) -> Self {
        Self {
            corners: vertices
                .into_iter()
                .map(|vertex| Corner {
                    vertex,
                    uv: Vec2::ZERO,
                })
                .collect(),
            material: 0,
            smooth: false,
        }
    }
    fn child(&self, corners: impl Into<Vec<Corner>>) -> Self {
        Self {
            corners: corners.into(),
            material: self.material,
            smooth: self.smooth,
        }
    }
    pub fn pairs(&self) -> impl Iterator<Item = (Corner, Corner)> + '_ {
        self.corners
            .iter()
            .copied()
            .zip(self.corners.iter().copied().cycle().skip(1))
    }
    pub(crate) fn area(&self, p: &[Vec3]) -> Vec3 {
        let origin = p[self.corners[0].vertex];
        self.pairs()
            .map(|(a, b)| (p[a.vertex] - origin).cross(p[b.vertex] - origin))
            .sum()
    }
}

fn number(op: &Value, name: &str, default: f32) -> f32 {
    op[name].as_f64().map_or(default, |x| x as f32)
}
fn vector(op: &Value, name: &str, default: Vec3) -> Result<Vec3> {
    let Some(v) = op.get(name) else {
        return Ok(default);
    };
    if name == "scale"
        && let Some(x) = v.as_f64()
    {
        return Ok(Vec3::splat(x as f32));
    }
    Ok(Vec3::from_array(serde_json::from_value(v.clone())?))
}
// The command validator also accepts integral JS numbers (e.g. 2.0).
fn integer(value: &Value) -> Result<i64> {
    if let Some(n) = value.as_i64() {
        return Ok(n);
    }
    let n = value.as_f64().context("expected integer")?;
    ensure!(
        n.fract() == 0. && ((i64::MIN as f64)..-(i64::MIN as f64)).contains(&n),
        "invalid integer"
    );
    Ok(n as i64)
}
fn seed(op: &Value) -> Result<u32> {
    Ok(op.get("seed").map(integer).transpose()?.unwrap_or_default() as u32)
}
fn count(op: &Value, name: &str, default: usize, max: usize) -> Result<usize> {
    let n = op
        .get(name)
        .map(integer)
        .transpose()?
        .unwrap_or(default as i64);
    ensure!((1..=max as i64).contains(&n), "invalid {name}");
    Ok(n as usize)
}
fn flag(op: &Value, name: &str, default: bool) -> bool {
    op[name].as_bool().unwrap_or(default)
}

#[derive(Clone, Copy, PartialEq, PartialOrd)]
enum Domain {
    Vert,
    Edge,
    Face,
}
struct Selection {
    domain: Domain,
    ids: BTreeSet<usize>,
}

pub(crate) const LIMIT: usize = 8_000_000;

pub const MESH_DELIMIT_FLAGS: [&str; 5] = ["NORMAL", "MATERIAL", "SEAM", "SHARP", "UV"];

impl Mesh {
    /// Transactional: a bad step (including a selection invalidated by an
    /// earlier edit) never writes a partial mesh back to the caller.
    pub fn apply(&self, ops: &[Value]) -> Result<Self> {
        self.validate()?;
        self.clone().apply_owned(ops)
    }

    /// Apply to an owned, validated input cage without copying it for rollback.
    pub fn apply_owned(mut self, ops: &[Value]) -> Result<Self> {
        ensure!(
            (1..=128).contains(&ops.len()),
            "expected 1..128 mesh operations"
        );
        self.rebuild(&FxHashSet::default());
        for (i, op) in ops.iter().enumerate() {
            self.step(op)
                .and_then(|_| self.validate())
                .with_context(|| format!("ops[{i}] {}", op["op"]))?;
        }
        Ok(self)
    }
    pub fn validate(&self) -> Result<()> {
        let n = self.positions.len();
        ensure!(
            n <= LIMIT && self.faces.len() <= LIMIT && self.edges.len() <= LIMIT * 3,
            "mesh budget exceeded"
        );
        ensure!(
            self.positions.iter().all(|p| p.is_finite()),
            "nonfinite position"
        );
        let mut edges = FxHashSet::with_capacity_and_hasher(self.edges.len(), Default::default());
        for &[a, b] in &self.edges {
            ensure!(
                a < n && b < n && a != b && edges.insert(packed_edge(key(a, b))),
                "invalid or duplicate edge"
            );
        }
        let mut used = FxHashSet::default();
        for f in &self.faces {
            let corners = &f.corners;
            ensure!(
                corners.len() >= 3 && corners.iter().all(|c| c.vertex < n && c.uv.is_finite()),
                "invalid face"
            );
            let unique = if corners.len() <= 8 {
                corners.iter().enumerate().all(|(i, c)| {
                    !corners[..i].iter().any(|prev| prev.vertex == c.vertex)
                })
            } else {
                used.clear();
                corners.iter().all(|c| used.insert(c.vertex))
            };
            ensure!(unique, "invalid face");
        }
        Ok(())
    }
    fn face_edges(&self) -> FxHashSet<Edge> {
        self.faces
            .iter()
            .flat_map(|f| f.pairs().map(|(a, b)| key(a.vertex, b.vertex)))
            .collect()
    }
    fn rebuild(&mut self, old: &FxHashSet<Edge>) {
        if !old.is_empty() {
            self.rebuild_pruning_old_edges(old);
            return;
        }
        let mut seen = FxHashSet::with_capacity_and_hasher(self.edges.len(), Default::default());
        self.edges.retain(|&[a, b]| seen.insert(packed_edge(key(a, b))));
        for f in &self.faces {
            for (a, b) in f.pairs() {
                if seen.insert(packed_edge(key(a.vertex, b.vertex))) {
                    self.edges.push([a.vertex, b.vertex]);
                }
            }
        }
        for attr in &mut self.attrs.edge_attrs {
            attr.values.retain(|&k,_| seen.contains(&packed_edge(k)));
        }
    }

    fn rebuild_pruning_old_edges(&mut self, old: &FxHashSet<Edge>) {
        use std::collections::hash_map::Entry;

        let mut slots = FxHashMap::with_capacity_and_hasher(self.edges.len(), Default::default());
        let mut keep = vec![false; self.edges.len()];
        for (i, &[a, b]) in self.edges.iter().enumerate() {
            let edge = key(a, b);
            if let Entry::Vacant(slot) = slots.entry(packed_edge(edge)) {
                slot.insert(i);
                keep[i] = !old.contains(&edge);
            }
        }
        // Mark surviving polygon edges and append missing ones in loop order.
        // Only the original slots need flags; appended slots are all retained.
        for face in &self.faces {
            for (a, b) in face.pairs() {
                match slots.entry(packed_edge(key(a.vertex, b.vertex))) {
                    Entry::Occupied(slot) => {
                        if let Some(flag) = keep.get_mut(*slot.get()) {
                            *flag = true;
                        }
                    }
                    Entry::Vacant(slot) => {
                        slot.insert(self.edges.len());
                        self.edges.push([a.vertex, b.vertex]);
                    }
                }
            }
        }
        let mut flags = keep.iter().copied();
        self.edges.retain(|_| flags.next().unwrap_or(true));
        for attr in &mut self.attrs.edge_attrs {
            attr.values.retain(|&edge, _| {
                slots.get(&packed_edge(edge)).is_some_and(|&i| keep.get(i).copied().unwrap_or(true))
            });
        }
    }

    fn add_copy(&mut self, src: usize, p: Vec3) -> usize {
        self.positions.push(p);
        self.attrs.push_vert_copy(src);
        self.positions.len() - 1
    }
    fn add_lerp(&mut self, a: usize, b: usize, t: f32, p: Vec3) -> usize {
        self.positions.push(p);
        self.attrs.push_vert_lerp(a, b, t);
        self.positions.len() - 1
    }
    fn add_bary(&mut self, sources: &[(usize, f32)], p: Vec3) -> usize {
        self.positions.push(p);
        self.attrs.push_vert_bary(sources);
        self.positions.len() - 1
    }
    fn select(&self, op: &Value, want: Domain) -> Result<Selection> {
        let mut domain = want;
        let selection = op.get("selection");
        let list = match selection {
            None => None,
            Some(s) if s == "all" => None,
            Some(s) => {
                let map = s.as_object().context("invalid selection")?;
                ensure!(map.len() == 1, "one selection domain required");
                let (kind, values) = map.iter().next().unwrap();
                domain = match kind.as_str() {
                    "verts" => Domain::Vert,
                    "edges" => Domain::Edge,
                    "faces" => Domain::Face,
                    "indices" => want,
                    _ => bail!("invalid domain"),
                };
                Some(values.as_array().context("selection indices")?)
            }
        };
        let n = match domain {
            Domain::Vert => self.positions.len(),
            Domain::Edge => self.edges.len(),
            Domain::Face => self.faces.len(),
        };
        let mut ids = BTreeSet::new();
        if let Some(items) = list {
            for id in items {
                let i = usize::try_from(integer(id)?).context("negative selection index")?;
                ensure!(i < n, "index {i} outside 0..{n}");
                ids.insert(i);
            }
        } else {
            ids.extend(0..n);
        }
        if op["op"] == "extrude" {
            return Ok(Selection { domain, ids });
        }
        ensure!(domain >= want, "selection cannot map upward");
        if domain == Domain::Face && want != domain {
            let edges = self.face_edges_for(&ids);
            ids = self
                .edges
                .iter()
                .enumerate()
                .filter_map(|(i, &[a, b])| edges.contains(&key(a, b)).then_some(i))
                .collect();
            domain = Domain::Edge;
        }
        if domain == Domain::Edge && want == Domain::Vert {
            ids = ids.into_iter().flat_map(|i| self.edges[i]).collect();
        }
        Ok(Selection { domain: want, ids })
    }
    fn face_edges_for(&self, ids: &BTreeSet<usize>) -> FxHashSet<Edge> {
        ids.iter()
            .flat_map(|&i| self.faces[i].pairs().map(|(a, b)| key(a.vertex, b.vertex)))
            .collect()
    }
    fn check_growth(&self, name: &str, op: &Value, sel: &Selection) -> Result<()> {
        let mut faces = self.faces.len();
        let mut verts = self.positions.len();
        match name {
            "subdivide" => {
                let n = count(op, "cuts", 1, 64)? + 1;
                verts += sel.ids.len() * (n - 1);
                // The entry rebuild ensures every face has all of its edges.
                let edges: Option<FxHashSet<_>> = (sel.ids.len() != self.edges.len()).then(|| {
                    sel.ids
                        .iter()
                        .map(|&i| {
                            let [a, b] = self.edges[i];
                            packed_edge(key(a, b))
                        })
                        .collect()
                });
                for f in &self.faces {
                    let len = f.corners.len();
                    let cuts = edges.as_ref().map_or(len, |edges| {
                        f.pairs()
                            .filter(|(a, b)| edges.contains(&packed_edge(key(a.vertex, b.vertex))))
                            .count()
                    });
                    if cuts == 0 {
                        continue;
                    }
                    if cuts == len && len <= 4 && flag(op, "use_grid_fill", true) {
                        faces += n * n - 1;
                        verts += if len == 4 {
                            (n - 1) * (n - 1)
                        } else {
                            (n - 1) * (n - 2) / 2
                        };
                    } else {
                        faces += len + cuts * (n - 1) - 1;
                        verts += 1;
                    }
                }
            }
            "bevel" => {
                let n = count(op, "segments", 2, 32)?;
                if sel.domain == Domain::Edge {
                    faces += sel.ids.len() * (n + 2);
                    verts += sel.ids.len() * (n + 1) * 2;
                } else {
                    let degree = self
                        .faces
                        .iter()
                        .flat_map(|f| &f.corners)
                        .filter(|c| sel.ids.contains(&c.vertex))
                        .count();
                    verts += degree * (n + 1);
                    faces += sel.ids.len();
                }
            }
            "triangulate" => {
                faces += sel
                    .ids
                    .iter()
                    .map(|&i| self.faces[i].corners.len() - 3)
                    .sum::<usize>()
            }
            _ if sel.domain == Domain::Face => {
                let loops = sel
                    .ids
                    .iter()
                    .map(|&i| self.faces[i].corners.len())
                    .sum::<usize>();
                faces += loops + sel.ids.len();
                verts += loops;
            }
            _ => {
                faces += sel.ids.len();
                verts += 2 * sel.ids.len();
            }
        }
        ensure!(
            faces <= LIMIT && verts <= LIMIT,
            "{name} exceeds mesh budget"
        );
        Ok(())
    }
    fn step(&mut self, op: &Value) -> Result<()> {
        let name = op["op"].as_str().context("missing op")?;
        let domain = match name {
            "extrude" | "inset" | "set_smooth_shading" | "triangulate" | "recalc_normals"
            | "flip_normals" | "dissolve_faces" | "solidify" => Domain::Face,
            "bevel" if op["affect"] == "VERTICES" => Domain::Vert,
            "subdivide" | "bevel" | "dissolve_edges" | "bridge_loops" | "fill"
            | "grid_fill" | "loop_cut" | "triangle_fill" => Domain::Edge,
            "delete" => match op["type"].as_str().unwrap_or("VERT") {
                "VERT" => Domain::Vert,
                "EDGE" | "EDGE_FACE" | "ONLY_EDGE" => Domain::Edge,
                "FACE" | "ONLY_FACE" => Domain::Face,
                kind => bail!("unsupported delete type '{kind}'"),
            },
            "merge_by_distance" | "weld_verts" | "merge" | "bisect" | "dissolve_verts"
            | "dissolve_limited" | "dissolve_degenerate" | "spin" | "symmetrize"
            | "smooth" | "noise_displace" | "scale_verts" | "transform" | "gaussian_deform" => Domain::Vert,
            _ => bail!("unknown bmesh op {name}"),
        };
        let sel = self.select(op, domain)?;
        if sel.ids.is_empty() && name != "weld_verts" {
            return Ok(());
        }
        // Bound topology amplification before allocating chains or panels,
        // particularly a second high-cut subdivision in the same pipeline.
        if matches!(
            name,
            "subdivide" | "bevel" | "inset" | "extrude" | "triangulate"
        ) {
            self.check_growth(name, op, &sel)?;
        }
        match name {
            "set_smooth_shading" => {
                for i in sel.ids {
                    self.faces[i].smooth = flag(op, "smooth", true);
                }
            }
            "recalc_normals" => {
                // The edit operator follows Blender's outermost-face rule and loop order.
                if flag(op, "bmesh", false) {
                    let faces: Vec<usize> = sel.ids.iter().copied().collect();
                    self.apply_bm(crate::blend_bridge::BmEditOp::RecalcNormals { faces: &faces })?;
                } else {
                    self.orient(&sel.ids)?;
                }
                if flag(op, "inside", false) {
                    self.flip_faces(&sel.ids);
                }
            }
            "flip_normals" => self.flip_faces(&sel.ids),
            "merge_by_distance" => {
                let anchors: Option<BTreeSet<usize>> = flag(op, "use_unselected", false)
                    .then(|| (0..self.positions.len()).filter(|v| !sel.ids.contains(v)).collect());
                let verts: Vec<_> = if anchors.is_some() {
                    (0..self.positions.len()).collect()
                } else {
                    sel.ids.iter().copied().collect()
                };
                // Custom normals travel through the weld as object space vectors.
                let sharpen = flag(op, "sharp_from_normals", false) && self.normals_to_vectors()?.is_some();
                self.weld(
                    &verts,
                    number(op, "distance", 0.0001),
                    flag(op, "use_centroid", false),
                    anchors.as_ref(),
                )?;
                if sharpen {
                    self.normals_from_vectors(true)?;
                }
            }
            "weld_verts" => self.weld_explicit(op)?,
            "merge" => self.merge_selected(op, &sel.ids)?,
            "triangle_fill" => self.triangle_fill_edit(flag(op, "use_beauty", true), &sel.ids)?,
            "delete" => self.delete_selected(op, &sel)?,
            "dissolve_edges" | "dissolve_faces" | "dissolve_limited" | "dissolve_verts" => {
                self.dissolve(op, &sel)?;
            }
            "dissolve_degenerate" => self.dissolve_degenerate(op, &sel.ids)?,
            "bisect" => self.bisect(op, &sel.ids)?,
            "bridge_loops" | "fill" | "grid_fill" => self.connect_loops(op, &sel.ids)?,
            "loop_cut" => self.loop_cut(op, &sel.ids)?,
            "solidify" | "spin" | "symmetrize" => self.edit_duplicate(op, &sel)?,
            "subdivide" => {
                let loose = self.loose();
                self.subdivide(op, &sel.ids)?;
                // Every old face boundary survives, with split edges already
                // replaced by their segments. There are no obsolete old edges.
                self.rebuild(&FxHashSet::default());
                self.remove_unused(loose);
            }
            "extrude" | "inset" | "triangulate" | "bevel" => {
                let old = self.face_edges();
                let loose = self.loose();
                match name {
                    "triangulate" => self.triangulate(op, &sel.ids)?,
                    "bevel" => self.bevel(op, &sel)?,
                    _ => self.region(op, &sel)?,
                }
                self.rebuild(&old);
                self.remove_unused(loose);
            }
            _ => self.deform(name, op, &sel.ids)?,
        }
        Ok(())
    }
    /// Append disconnected geometry and merge its custom-data layout by domain, type and name.
    pub fn append_geometry(&mut self, mut input: Mesh) -> Result<()> {
        ensure!(self.positions.len() + input.positions.len() <= LIMIT
            && self.faces.len() + input.faces.len() <= LIMIT
            && self.edges.len() + input.edges.len() <= LIMIT * 3, "mesh append exceeds budget");
        input.validate()?;
        let start = self.positions.len();
        let mut data = std::mem::take(&mut input.attrs);
        self.attrs.append_mesh(&mut data, start, &self.faces, &input.positions, &input.faces);
        self.positions.extend(input.positions);
        self.edges.extend(input.edges.into_iter().map(|[a,b]| [start+a,start+b]));
        self.faces.extend(input.faces.into_iter().map(|mut face| {
            for corner in &mut face.corners { corner.vertex += start; }
            face
        }));
        self.rebuild(&FxHashSet::default());
        Ok(())
    }

    pub(crate) fn normals(&self) -> Vec<Vec3> {
        let mut normals = vec![Vec3::ZERO; self.positions.len()];
        for face in &self.faces {
            let n = face.corners.len();
            if n < 3 {
                continue;
            }
            let fnorm = winding::face_normal(n, face.corners.iter().map(|corner| self.positions[corner.vertex]));
            if fnorm == Vec3::ZERO {
                continue;
            }
            for i in 0..n {
                let prev = self.positions[face.corners[(i + n - 1) % n].vertex];
                let curr = self.positions[face.corners[i].vertex];
                let next = self.positions[face.corners[(i + 1) % n].vertex];
                let e1 = (prev - curr).normalize_or_zero();
                let e2 = (next - curr).normalize_or_zero();
                let angle = crate::blend_bridge::corner_angle(e1.dot(e2));
                normals[face.corners[i].vertex] += fnorm * angle;
            }
        }
        for (normal, position) in normals.iter_mut().zip(&self.positions) {
            *normal = normal.try_normalize().unwrap_or_else(|| position.normalize_or_zero());
        }
        normals
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn plane() -> Mesh {
        Mesh {
            positions: vec![Vec3::ZERO, Vec3::X, Vec3::X + Vec3::Y, Vec3::Y],
            edges: vec![],
            faces: vec![Face::new([0, 1, 2, 3])],
            attrs: MeshAttrs::default(),
        }
    }
    #[test]
    fn selection_tracks_new_indices_and_rolls_back() {
        let input = plane();
        let extrude = json!({"op":"extrude","selection":{"verts":[2]},"offset":[0,0,1]});
        let translate = json!({"op":"transform","selection":{"indices":[4]},"translate":[1,0,0]});
        let out = input.apply(&[extrude.clone(), translate]).unwrap();
        assert_eq!(out.positions[4], Vec3::new(2., 1., 1.));
        assert!(out.edges.contains(&[2, 4]));
        assert!(
            input
                .apply(&[extrude, json!({"op":"inset","selection":{"faces":[1]}})])
                .is_err()
        );
        assert_eq!(input, plane());
        assert!(
            input
                .apply(&[json!({"op":"triangulate","selection":{"edges":[0]}})])
                .is_err()
        );
    }

    #[test]
    fn subdivision_keeps_loop_seams_materials_and_shading() {
        let mut mesh = plane();
        mesh.faces = vec![Face::new([0, 1, 2]), Face::new([0, 2, 3])];
        mesh.faces[1].material = 7;
        mesh.faces[1].smooth = true;
        for f in &mut mesh.faces {
            for c in &mut f.corners {
                c.uv = mesh.positions[c.vertex].truncate() + Vec2::splat(f.material as f32);
            }
        }
        let out = mesh.apply(&[json!({"op":"subdivide","cuts":3})]).unwrap();
        assert_eq!(out.positions.len(), 25);
        assert_eq!(out.faces.len(), 32);
        for f in out.faces {
            assert_eq!(f.smooth, f.material == 7);
            for c in f.corners {
                assert_eq!(
                    c.uv,
                    out.positions[c.vertex].truncate() + Vec2::splat(f.material as f32)
                );
            }
        }
    }

    #[test]
    fn rebuild_prunes_only_obsolete_polygon_edges_in_existing_order() {
        use attrs::{AttrElem::Int, EdgeDomainAttr};

        let mut mesh = Mesh {
            positions: vec![Vec3::ZERO; 5],
            edges: vec![[1, 0], [2, 1], [0, 2], [0, 4], [1, 2]],
            faces: vec![Face::new([2, 1, 3]), Face::new([3, 1, 4])],
            ..Default::default()
        };
        mesh.attrs.edge_attrs.push(EdgeDomainAttr {
            name: "id".into(),
            data_type: 11,
            default: Int(0),
            values: [([0, 1], Int(1)), ([0, 4], Int(2)), ([1, 2], Int(3)), ([3, 4], Int(4))].into(),
        });
        mesh.rebuild(&[[0, 1], [1, 2], [0, 2]].into_iter().collect());

        assert_eq!(mesh.edges, [[2, 1], [0, 4], [1, 3], [3, 2], [1, 4], [4, 3]]);
        assert_eq!(mesh.attrs.edge_attrs[0].values, [
            ([0, 4], Int(2)), ([1, 2], Int(3)), ([3, 4], Int(4)),
        ].into());
    }

    #[test]
    fn triangulation_keeps_duplicate_face_order_and_original_corner_data() {
        use attrs::{AttrElem::Int, CornerDomainAttr, DomainAttr};
        let mut mesh = plane();
        mesh.faces.push(Face::new([0, 1, 2]));
        mesh.attrs.face_attrs.push(DomainAttr {
            name: "face id".into(), data_type: 11, values: vec![Int(15), Int(32)],
        });
        mesh.attrs.corner_attrs.push(CornerDomainAttr {
            name: "corner id".into(), data_type: 11, default: Int(-1),
            values: vec![vec![Int(10), Int(20), Int(30), Int(40)], vec![Int(1), Int(2), Int(3)]],
        });

        let output = mesh.apply(&[json!({"op":"triangulate","quad_method":"FIXED"})]).unwrap();
        assert_eq!(output.faces, [Face::new([0, 2, 3]), Face::new([0, 1, 2])]);
        assert_eq!(output.attrs.face_attrs[0].values, [Int(15), Int(32)]);
        assert_eq!(output.attrs.corner_attrs[0].values, [
            vec![Int(10), Int(30), Int(40)], vec![Int(1), Int(2), Int(3)],
        ]);
    }

    #[test]
    fn region_has_one_interior_and_four_side_walls() {
        let mut mesh = plane();
        mesh.faces = vec![Face::new([0, 1, 2]), Face::new([0, 2, 3])];
        let inset = mesh
            .apply(&[json!({"op":"inset","thickness":0.25})])
            .unwrap();
        assert_eq!(inset.faces.len(), 6);
        // Blender 5.3.1's even-offset shell correction rounds one ULP below 0.25.
        assert_eq!(
            inset.positions[4].to_array().map(f32::to_bits),
            [0x3e7f_ffff, 0x3e7f_ffff, 0]
        );
        let raised = mesh
            .apply(&[json!({"op":"extrude","offset":[0,0,1]})])
            .unwrap();
        assert_eq!(raised.faces.len(), 8);
        assert_eq!(raised.edges.len(), 14);
        let strip = mesh
            .apply(&[json!({"op":"extrude","selection":{"edges":[0]}})])
            .unwrap();
        assert_eq!(strip.faces.len(), 3);
    }
    #[test]
    fn inset_interpolates_uv_and_selected_winding_uses_neighbors() {
        let mut mesh = plane();
        for c in &mut mesh.faces[0].corners {
            c.uv = mesh.positions[c.vertex].truncate();
        }
        let inset = mesh
            .apply(&[json!({"op":"inset","thickness":0.125})])
            .unwrap();
        for f in inset.faces {
            for c in f.corners {
                assert_eq!(c.uv, inset.positions[c.vertex].truncate());
            }
        }
        mesh.faces = vec![Face::new([0, 1, 2]), Face::new([3, 2, 0])];
        let fixed = mesh
            .apply(&[json!({"op":"recalc_normals","selection":{"indices":[1]}})])
            .unwrap();
        assert_eq!(fixed.faces[1], Face::new([0, 2, 3]));
    }
}
