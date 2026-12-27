//! SDNA inputs shared by point-cache playback and explicit deformable bakes.

pub mod paint;

use ba_blend::{Blend, Value, mesh::Mesh, scene::Object};
use ba_softcpu::{cloth::{Cloth, ClothSettings, ClothVertex, Pressure}, contact::{Collider, Tree}, softbody::{self, SoftBody}};
use glam::{Mat4, Vec3};
use std::{collections::HashSet, path::Path};

pub enum Deformable {
    Cloth(Cloth),
    SoftBody(SoftBody),
}

pub fn collection_objects(collection: Value<'_>) -> HashSet<u64> {
    let mut visited = HashSet::new();
    let mut members = HashSet::new();
    let mut pending = vec![collection];
    while let Some(collection) = pending.pop() {
        if visited.insert(collection.old()) {
            members.extend(collection.list("gobject").map(|entry| entry.ptr("ob")));
            pending.extend(collection.list("children").filter_map(|entry| entry.follow("collection")));
        }
    }
    members
}

pub fn gravity(scene: Value<'_>, weights: Option<Value<'_>>) -> Vec3 {
    if scene.int("physics_settings.flag") & 1 != 0 {
        Vec3::from(scene.floats::<3>("physics_settings.gravity")) * weights.map_or(1., |w| w.float("global_gravity"))
    } else { Vec3::ZERO }
}

pub fn triangles(mesh: &Mesh) -> Option<Vec<[u32; 3]>> {
    let mut faces = Vec::new();
    let mut triangles = Vec::new();
    for i in 0..mesh.face_count() {
        let corners = mesh.face_verts(i)?;
        let coords = |i: usize| mesh.positions[corners[i] as usize];
        triangles.clear();
        ba_blend::triangulate::triangles(corners.len(), coords, &mut triangles).ok()?;
        faces.extend(triangles.iter().map(|t| t.map(|i| corners[i] as u32)));
    }
    Some(faces)
}

fn internal_springs(mesh: &Mesh, faces: &[[u32; 3]], limit: f32, angle: f32, check_normal: bool) -> Option<Vec<[usize; 2]>> {
    use ba_blend::hair::particle_birth::Rng;
    let points: Vec<_> = mesh.positions.iter().copied().map(Vec3::from).collect();
    let normals = ba_blend::mesh::vertex_normals(&mesh.positions, &mesh.corner_verts, &mesh.face_offsets, None).ok()?;
    let tree = Tree::new(&points, faces);
    let mut rng = Rng::from_random(0);
    let mut unique = HashSet::new();
    let mut out = Vec::new();
    let limit = if limit == 0. { f32::MAX } else { limit };
    for (i, (&p, &n)) in points.iter().zip(&normals).enumerate() {
        let offset = Vec3::new(0.5-rng.get_float(), 0.5-rng.get_float(), 0.5-rng.get_float());
        let direction = (offset.normalize_or_zero() * angle.sin() - Vec3::from(n)).normalize_or_zero();
        let Some((tri, _)) = tree.ray(&points, faces, p + direction * f32::EPSILON, direction, limit) else { continue; };
        let ids = faces[tri].map(|j| j as usize);
        if ids.contains(&i) { continue; }
        let [a, b, c] = ids.map(|j| points[j]);
        if check_normal && (b-a).cross(c-a).dot(direction) < 0. { continue; }
        // The Blender scan compares the ray hit distance for each triangle corner.
        let j = ids[0];
        let pair = [i.min(j), i.max(j)];
        if unique.insert(pair) { out.push(pair); }
    }
    Some(out)
}

fn weight(mesh: &Mesh, index: usize, group: i64, default: f32) -> f32 {
    if group <= 0 { return default; }
    assigned_weight(mesh, index, group).unwrap_or(0.)
}

fn assigned_weight(mesh: &Mesh, index: usize, group: i64) -> Option<f32> {
    if group <= 0 { return None; }
    mesh.weights.get(index).and_then(|w| w.iter().find_map(|&(i,w)| (i as i64 == group - 1).then_some(w)))
}

pub fn settings<'a>(object: Value<'a>, modifier: Value<'a>) -> Option<Value<'a>> {
    match modifier.ty() {
        "ClothModifierData" => modifier.follow("sim_parms"),
        "SoftbodyModifierData" => object.follow("soft"),
        _ => None,
    }
}

pub fn collision_group<'a>(object: Value<'a>, modifier: Value<'a>) -> Option<Value<'a>> {
    match modifier.ty() {
        "ClothModifierData" => modifier.follow("coll_parms")?.follow("group"),
        "SoftbodyModifierData" => object.follow("soft")?.follow("collision_group"),
        _ => None,
    }
}

pub fn pins(mesh: &Mesh, object: Value<'_>, modifier: Value<'_>) -> Vec<f32> {
    let Some(s) = settings(object, modifier) else { return Vec::new(); };
    let group = s.int(if modifier.ty() == "ClothModifierData" { "vgroup_mass" } else { "vertgroup" });
    (0..mesh.positions.len()).map(|i| weight(mesh,i,group,0.)).collect()
}

impl Deformable {
    pub fn new(scene: Value<'_>, object: Value<'_>, modifier: Value<'_>, mesh: &Mesh, targets: &[[f32;3]], rest_shape: Option<Vec<[f32;3]>>, world: Mat4) -> Option<Self> {
        let s = settings(object, modifier)?;
        if mesh.positions.len() != targets.len() || targets.is_empty() { return None; }
        let weights = s.follow("effector_weights");
        let g = gravity(scene, weights);
        let edges: Vec<_> = mesh.edges.iter().map(|e| e.map(|i| i as u32)).collect();
        let f = |key| s.float(key);
        let i = |key| s.int(key);
        if modifier.ty() == "ClothModifierData" {
            let coll = modifier.follow("coll_parms")?;
            let flags = i("flags");
            let coll_flags = coll.int("flags");
            let group = i("vgroup_mass");
            let default_goal = if group > 0 { f("defgoal") } else { 0. };
            let vertices = (0..targets.len()).map(|j| {
                let goal = assigned_weight(mesh, j, group).map(|w| {
                    let squared = w*w;
                    squared*squared
                });
                ClothVertex {
                goal: goal.unwrap_or(default_goal),
                pinned: goal.is_some_and(|w| w >= 0.999),
                shrink: weight(mesh,j,i("vgroup_shrink"),0.),
                structural: weight(mesh,j,i("vgroup_struct"),0.),
                internal: weight(mesh,j,i("vgroup_intern"),0.),
                shear: weight(mesh,j,i("vgroup_shear"),0.),
                bending: weight(mesh,j,i("vgroup_bend"),0.),
                pressure: weight(mesh,j,i("vgroup_pressure"),1.),
                no_object_contact: weight(mesh,j,coll.int("vgroup_objcol"),0.) > 0.,
                no_self_contact: weight(mesh,j,coll.int("vgroup_selfcol"),0.) > 0.,
                }
            }).collect();
            let settings = ClothSettings {
                mass: f("mass"), gravity: g, time_scale: f("time_scale"), frame_length: scene.float("r.framelen"),
                substeps: i("stepsPerFrame") as u32,
                air_damping: f("Cvi") * 0.01,
                tension: [f("tension"), f("max_tension")], compression: [f("compression"), f("max_compression")],
                internal_tension: [f("internal_tension"), f("max_internal_tension")],
                internal_compression: [f("internal_compression"), f("max_internal_compression")],
                shear: [f("shear"), f("max_shear")], bending: [f("bending"), f("max_bend")],
                damping: [f("tension_damp"),f("compression_damp"),f("shear_damp"),f("bending_damping")],
                goal_spring: f("goalspring"), goal_friction: f("goalfrict") * 0.01,
                angular: i("bending_model") == 1, resist_compression: flags & (1 << 13) != 0,
                sewing: flags & (1 << 14) != 0, sewing_force: f("max_sewing"), shrink: [f("shrink_min"),f("shrink_max")],
                dynamic_mesh: flags & (1 << 15) != 0,
                pressure: (flags & (1 << 5) != 0).then(|| Pressure {
                    uniform: f("uniform_pressure_force"), factor: f("pressure_factor"),
                    volume: (flags & (1 << 6) != 0).then(|| f("target_volume")), density: f("fluid_density"),
                }),
                contact: ba_softcpu::contact::Settings {
                    object_distance: (coll_flags & 2 != 0 && flags & 4 == 0).then(|| coll.float("epsilon")),
                    self_distance: (coll_flags & 4 != 0 && flags & 4 == 0).then(|| coll.float("selfepsilon")),
                    self_friction: coll.float("self_friction") * 0.01,
                    object_clamp: coll.float("clamp"), self_clamp: coll.float("self_clamp"), loops: coll.int("loop_count") as u32,
                },
            };
            let faces = triangles(mesh)?;
            let internal = if flags & (1 << 7) != 0 && !faces.is_empty() {
                internal_springs(mesh, &faces, f("internal_spring_max_length"), f("internal_spring_max_diversion"), flags & (1 << 9) != 0)?
            } else { Vec::new() };
            let rest = rest_shape.filter(|v| v.len() == targets.len())
                .map(|keys| keys.into_iter().map(|p| world.transform_point3(p.into())).collect());
            Some(Self::Cloth(Cloth::new(targets,rest,&edges,&mesh.corner_verts,&mesh.face_offsets,&faces,&internal,vertices,settings)))
        } else {
            let flags = object.int("softflag");
            let goal = flags & 2 != 0;
            let named_group = |key| mesh.vertex_groups.iter().position(|n| n == s.string(key)).map_or(0, |j| j as i64 + 1);
            let mass_group = named_group("namedVG_Mass");
            let spring_group = named_group("namedVG_Spring_K");
            let vertices = (0..targets.len()).map(|j| softbody::Vertex {
                mass: weight(mesh,j,mass_group,1.), spring: weight(mesh,j,spring_group,1.),
                goal: if goal { (f("mingoal") + f("defgoal") * weight(mesh,j,i("vertgroup"),1.) * (f("maxgoal")-f("mingoal")).abs()).powi(4) } else { 0. },
            }).collect();
            let rest: Vec<_> = mesh.positions.iter().map(|&x| world.transform_point3(x.into()).to_array()).collect();
            let settings = softbody::Settings {
                gravity: g, mass: f("nodemass"), speed: f("physics_speed"), damping: f("mediafrict"),
                goal, goal_stiffness: f("goalspring"), goal_damping: f("goalfrict"), edges: flags & 4 != 0, quads: flags & 8 != 0,
                pull: f("inspring"), push: f("inpush"), friction: f("infrict"), shear: f("shearstiff"), bending: f("secondspring"),
                preload: if i("springpreload") == 0 { 1. } else { i("springpreload") as f32 / 100. }, plastic: i("plastic") as f32,
                self_collision: flags & (1<<9) != 0, ball_mode: i("sbc_mode"), ball_size: f("colball"), ball_stiffness: f("ballstiff"),
                face_collision: flags & (1<<10) != 0, edge_collision: flags & (1<<11) != 0,
                aero: i("aeroedge") as f32, aero_angle: flags & (1<<14) != 0,
                ball_damping: f("balldamp"), choke: i("choke") as f32, error: f("rklimit"), fuzziness: i("fuzzyness").max(1) as f32,
                min_steps: i("minloops") as u32, max_steps: i("maxloops") as u32, old_error: i("solverflags") & 2 != 0,
                preserve_velocity: i("solver_ID") == 1,
            };
            let faces = if settings.face_collision { triangles(mesh)? } else { Vec::new() };
            Some(Self::SoftBody(SoftBody::new(targets,&rest,&edges,&mesh.corner_verts,&mesh.face_offsets,faces,vertices,settings)))
        }
    }

    pub fn step(&mut self, targets: &[[f32;3]], effectors: &mut Effectors<'_>, colliders: &[Collider<'_>]) {
        let soft = matches!(self, Self::SoftBody(_));
        let has_fields = effectors.0.has_effectors();
        let mut sample = |i,p,v| effectors.0.sample(i,p,v,soft);
        match self {
            Self::Cloth(s) => s.step(targets, has_fields, &mut sample, colliders),
            Self::SoftBody(s) => s.step(targets, has_fields, &mut sample, colliders),
        }
    }

    pub fn positions(&self) -> &[Vec3] {
        match self { Self::Cloth(s) => &s.x, Self::SoftBody(s) => &s.positions }
    }

    pub fn velocities(&self) -> &[Vec3] {
        match self { Self::Cloth(s) => &s.v, Self::SoftBody(s) => &s.velocities }
    }
}

pub struct Effectors<'a>(crate::blend_bridge::DeformableFields<'a>);

/// Shared animated poses for all deformable fields in a bake.
pub struct EffectorAnimation<'a> {
    file: &'a Blend<'a>,
    history: crate::blend_bridge::PhysicsHistory<'a>,
}

impl<'a> EffectorAnimation<'a> {
    pub fn new(file: &'a Blend<'a>, dir: &'a Path) -> Self {
        Self { file, history: crate::blend_bridge::PhysicsHistory::new(file, dir) }
    }

    pub fn needs_cloth_rest(modifier: Value<'_>) -> bool {
        crate::blend_bridge::cloth_rest_index(modifier).is_some()
    }

    pub fn cloth_rest(&mut self, object: u64, modifier: Value<'_>, frame: f32) -> anyhow::Result<Option<Vec<[f32; 3]>>> {
        self.history.sample(frame)?.cloth_rest(self.file, object, modifier)
    }

    pub fn prepare<'b>(
        &mut self,
        fields: impl Iterator<Item = &'b mut Effectors<'a>>,
        frame: f32,
    ) -> anyhow::Result<()> where 'a: 'b {
        let pose = self.history.sample(frame)?;
        for field in fields {
            field.prepare_at(self.file, &pose, frame)?;
        }
        Ok(())
    }
}

impl<'a> Effectors<'a> {
    pub fn new(file: &'a Blend<'a>, object: Value<'a>, modifier: Value<'a>, objects: impl Iterator<Item = Object>, dir: &'a Path, warnings: &mut Vec<String>) -> Self {
        Self(crate::blend_bridge::DeformableFields::new(file, object.old(), settings(object,modifier).and_then(|s| s.follow("effector_weights")), objects, dir, warnings))
    }

    pub fn prepare(&mut self, frame: f32) -> anyhow::Result<()> { self.0.prepare(frame) }

    pub fn animated(&self, file: &Blend<'_>) -> bool { self.0.animated(file) }

    pub(crate) fn prepare_at(&mut self, file: &Blend<'_>, pose: &crate::blend_bridge::PhysicsFrame, frame: f32) -> anyhow::Result<()> {
        self.0.prepare_at(file, pose, frame)
    }
}

pub struct CollisionMesh {
    pub previous: Vec<Vec3>,
    pub current: Vec<Vec3>,
    pub faces: Vec<[u32;3]>,
    tree: Tree,
    moving: bool,
}

impl CollisionMesh {
    pub fn new(mesh: &Mesh, world: Mat4) -> Option<Self> {
        let mut faces = triangles(mesh)?;
        if world.determinant() < 0. { for f in &mut faces { f.swap(1,2); } }
        let current: Vec<_> = mesh.positions.iter().map(|&x| world.transform_point3(x.into())).collect();
        let tree = Tree::new(&current,&faces);
        Some(Self { previous: current.clone(), current, faces, tree, moving: false })
    }

    pub fn update(&mut self, positions: &[[f32;3]], world: Mat4) -> bool {
        if self.current.len() != positions.len() { return false; }
        std::mem::swap(&mut self.previous,&mut self.current);
        let mut moving = false;
        for ((x, &old), &p) in self.current.iter_mut().zip(&self.previous).zip(positions) {
            *x = world.transform_point3(p.into());
            moving |= *x != old;
        }
        if moving || self.moving { self.tree.refit(&self.previous,&self.current,&self.faces); }
        self.moving = moving;
        true
    }

    pub fn collider(&self, pd: Value<'_>) -> Collider<'_> {
        let flags = pd.int("flag");
        Collider {
            current: &self.current, previous: if self.moving { &self.previous } else { &self.current },
            faces: &self.faces, tree: &self.tree,
            margin: pd.float("pdef_sboft"), inner_margin: pd.float("pdef_sbift"), damping: pd.float("pdef_sbdamp"),
            friction: pd.float("pdef_cfrict") * 0.01, culling: flags & (1 << 19) != 0, normal: flags & (1 << 20) != 0,
        }
    }
}
