//! Ownership and lifecycle of Blender's rigid-body world, bodies and joints.
use super::{Edit, Handle, Key, NativeEngine, Result, ShimError};
use crate::dom::Kind;

fn users(e: &mut Edit<'_>, old: u64, change: i64) -> Result<()> {
    if old != 0 {
        let key = Key::id(old);
        let value = e.value(key)?;
        let users = value.int("id.us");
        e.int(key, "id.us", (users + change).max(0))?;
    }
    Ok(())
}

fn record(e: &mut Edit<'_>, object: Key, joint: bool, kind: i64) -> Result<Key> {
    let owner = object.old();
    let field = if joint {
        "rigidbody_constraint"
    } else {
        "rigidbody_object"
    };
    if let Some(old) = e.value(object)?.follow(field).map(|v| v.old()) {
        let data = Key::data(owner, old);
        e.int(data, "type", kind)?;
        return Ok(data);
    }
    let data = e.add(owner, if joint { "RigidBodyCon" } else { "RigidBodyOb" }, 1)?;
    e.ptr(object, field, data.old())?;
    e.int(data, "type", kind)?;
    if joint {
        e.int(data, "flag", 7)?;
        e.int(data, "spring_type", 1)?;
        e.int(data, "num_solver_iterations", 10)?;
        e.floats(data, "breaking_threshold", &[10.])?;
        for axis in ["x", "y", "z"] {
            for (group, range) in [("lin", 1.), ("ang", std::f32::consts::FRAC_PI_4)] {
                e.floats(data, &format!("limit_{group}_{axis}_lower"), &[-range])?;
                e.floats(data, &format!("limit_{group}_{axis}_upper"), &[range])?;
            }
            for suffix in [axis.to_owned(), format!("ang_{axis}")] {
                e.floats(data, &format!("spring_damping_{suffix}"), &[0.5])?;
                e.floats(data, &format!("spring_stiffness_{suffix}"), &[10.])?;
            }
        }
        for axis in ["lin", "ang"] {
            e.floats(data, &format!("motor_{axis}_max_impulse"), &[1.])?;
            e.floats(data, &format!("motor_{axis}_target_velocity"), &[1.])?;
        }
    } else {
        // Blender recreates the runtime-only shared shape and body on file load.
        e.int(data, "flag", 6)?;
        e.int(data, "shape", if kind == 0 { 5 } else { 6 })?;
        e.int(data, "mesh_source", 1)?;
        e.int(data, "col_groups", 1)?;
        for (prop, value) in [
            ("mass", 1.),
            ("friction", 0.5),
            ("margin", 0.04),
            ("lin_sleep_thresh", 0.4),
            ("ang_sleep_thresh", 0.5),
            ("lin_damping", 0.04),
            ("ang_damping", 0.1),
        ] {
            e.floats(data, prop, &[value])?;
        }
        let (q, p) =
            e.file
                .object_world(owner)
                .map_or((glam::Quat::IDENTITY, glam::Vec3::ZERO), |m| {
                    let m = glam::Mat4::from_cols_array_2d(&m);
                    let (_, q, p) = m.to_scale_rotation_translation();
                    (q, p)
                });
        e.floats(data, "orn", &[q.w, q.x, q.y, q.z])?;
        e.floats(data, "pos", &p.to_array())?;
    }
    Ok(data)
}

pub(in crate::dom) fn linked_object(
    e: &mut Edit<'_>,
    scene: Key,
    collection: Key,
    object: Key,
) -> Result<()> {
    let Some(world) = e.value(scene)?.follow("rigidbody_world") else {
        return Ok(());
    };
    let mut changed = false;
    let (group, constraints) = (world.ptr("group"), world.ptr("constraints"));
    let cache = world
        .follow("shared")
        .and_then(|shared| shared.follow("pointcache"))
        .or_else(|| world.follow("pointcache"))
        .map(|cache| (cache.old(), cache.int("flag")));
    let raw = e.value(object)?;
    let (body, constraint) = (
        raw.int("type") == 1 && raw.ptr("rigidbody_object") == 0,
        raw.ptr("rigidbody_constraint") == 0,
    );
    if collection.old() == group && body {
        record(e, object, false, 0)?;
        changed = true;
    }
    if collection.old() == constraints && constraint {
        record(e, object, true, 8)?;
        changed = true;
    }
    if changed && let Some((old, flag)) = cache {
        e.int(Key::data(scene.old(), old), "flag", (flag & !(1 | 4)) | 2)?;
    }
    Ok(())
}

impl NativeEngine {
    /// The five-point endpoint NURBS created by Blender's Curve Guide operator.
    pub fn rigid_guide_curve(&mut self, name: &str, radius: f32) -> Result<Handle> {
        let key = self.edit(|e| {
            let dna = e.file.dna();
            let schema = |ty| {
                dna.find(ty)
                    .ok_or_else(|| ShimError::missing(format!("{ty} schema")))
            };
            let sdna = schema("Curve")?;
            let bpoint = schema("BPoint")?;
            let stride = dna.structure(sdna).unwrap().size;
            let bstride = dna.structure(bpoint).unwrap().size;
            let offsets = ["vec", "radius", "weight", "f1"]
                .map(|field| dna.field(bpoint, field).map(|field| field.offset));
            let [Some(vec), Some(rad), Some(weight), Some(select)] = offsets else {
                return Err(ShimError::missing("BPoint guide fields"));
            };
            let endian = e.file.header().endian;
            let bytes = |v: f32| match endian {
                ba_blend::Endian::Little => v.to_le_bytes(),
                ba_blend::Endian::Big => v.to_be_bytes(),
            };
            let mut unique = name.to_owned();
            for suffix in 1..=10_000 {
                if !e.file.ids("CU").any(|curve| curve.id_name() == unique) {
                    break;
                }
                unique = format!("{name}.{suffix:03}");
            }
            let curve = e.add_raw_id(*b"CU\0\0", sdna, 1, stride, &vec![0; stride])?;
            e.string(curve, "id.name", &format!("CU{unique}"))?;
            let ob_type = if e.file.dna().field(sdna, "type").is_some() {
                "type"
            } else {
                "ob_type"
            };
            e.int(curve, ob_type, 2)?;
            for (field, value) in [
                ("flag", 1 | 8),
                ("resolu", 12),
                ("resolv", 12),
                ("pathlen", 100),
            ] {
                e.int(curve, field, value)?;
            }
            let nurb = e.add(curve.old(), "Nurb", 1)?;
            let points = e.add(curve.old(), "BPoint", 5)?;
            for (i, row) in e.bytes_mut(points)?.chunks_exact_mut(bstride).enumerate() {
                for (component, v) in [(i as f32 - 2.) * radius, 0., 0., 1.]
                    .into_iter()
                    .enumerate()
                {
                    let at = vec + component * 4;
                    row[at..at + 4].copy_from_slice(&bytes(v));
                }
                row[rad..rad + 4].copy_from_slice(&bytes(1.));
                row[weight..weight + 4].copy_from_slice(&bytes(1.));
                row[select] = 1;
            }
            let knots = e.raw(
                curve.old(),
                &[bytes(0.); 5]
                    .into_iter()
                    .chain([bytes(1.); 5])
                    .flatten()
                    .collect::<Vec<_>>(),
            )?;
            for (field, value) in [
                ("type", 4),
                ("pntsu", 5),
                ("pntsv", 1),
                ("orderu", 5),
                ("flagu", 2),
                ("resolu", 12),
            ] {
                e.int(nurb, field, value)?;
            }
            e.ptr(nurb, "bp", points.old())?;
            e.ptr(nurb, "knotsu", knots.old())?;
            e.push(curve, "nurb", nurb)?;
            Ok(curve)
        })?;
        self.handle(key)
    }

    pub(crate) fn rigid_field_texture_set(
        &mut self,
        field: Handle,
        target: Option<Handle>,
    ) -> Result<()> {
        if let Some(target) = target
            && self.value(target)?.ty() != "Tex"
        {
            return Err(ShimError::value(
                "FieldSettings.texture needs a Texture datablock",
            ));
        }
        let old = self.value(field)?.ptr("tex");
        let address = target.map_or(0, Handle::old);
        if old == address {
            return Ok(());
        }
        self.edit(|e| {
            users(e, old, -1)?;
            users(e, address, 1)?;
            e.ptr(field.key, "tex", address)
        })
    }

    pub fn rigid_field_add(&mut self, object: Handle, kind: i64) -> Result<()> {
        self.writable(object)?;
        self.edit(|e| {
            let field = e.add(object.old(), "PartDeflect", 1)?;
            e.ptr(object.key, "pd", field.old())?;
            e.int(field, "forcefield", kind)?;
            e.int(field, "flag", (1 << 14) | (1 << 15) | (1 << 19))?;
            e.int(field, "shape", i64::from(matches!(kind, 2 | 4)))?;
            for (attr, val) in [
                ("pdef_sbdamp", 0.1),
                ("pdef_sbift", 0.2),
                ("pdef_sboft", 0.02),
                ("pdef_cfrict", 5.),
                ("f_strength", 1.),
                ("f_damp", 1.),
            ] {
                e.floats(field, attr, &[val])?;
            }
            if matches!(kind, 4 | 13) {
                e.floats(field, "f_flow", &[1.])?;
            }
            if kind == 4 {
                e.floats(field, "f_wind_factor", &[1.])?;
            }
            if kind == 6 {
                e.floats(field, "f_size", &[1.])?;
            }
            Ok(())
        })
    }

    pub fn rigid_world_add(&mut self, scene: Handle) -> Result<Handle> {
        self.writable(scene)?;
        let v = self.value(scene)?;
        if v.ty() != "Scene" || v.ptr("rigidbody_world") != 0 {
            return Err(ShimError::value(
                "expected a scene without a rigid-body world",
            ));
        }
        let frame = if v.int("r.flag") & 1 != 0 {
            v.int("r.psfra")
        } else {
            v.int("r.sfra")
        };
        let key = self.edit(|e| {
            let world = e.add(scene.old(), "RigidBodyWorld", 1)?;
            let shared = e.add(scene.old(), "RigidBodyWorld_Shared", 1)?;
            let weights = e.add(scene.old(), "EffectorWeights", 1)?;
            let cache = e.add(scene.old(), "PointCache", 1)?;
            e.ptr(scene.key, "rigidbody_world", world.old())?;
            e.ptr(world, "shared", shared.old())?;
            e.ptr(world, "effector_weights", weights.old())?;
            e.ptr(shared, "pointcache", cache.old())?;
            e.push(shared, "ptcaches", cache)?;
            // Stock Blender writes these compatibility pointers as aliases.
            e.ptr(world, "pointcache", cache.old())?;
            e.ptr(world, "ptcaches.first", cache.old())?;
            e.ptr(world, "ptcaches.last", cache.old())?;
            e.floats(world, "ltime", &[frame as f32])?;
            e.floats(world, "time_scale", &[1.])?;
            e.floats(weights, "global_gravity", &[1.])?;
            e.floats(weights, "weight", &[1.; 14])?;
            // Blender aliases this member to substeps_per_frame in memory.
            e.int(world, "steps_per_second", 10)?;
            e.int(world, "num_solver_iterations", 10)?;
            e.int(cache, "startframe", 1)?;
            e.int(cache, "endframe", 250)?;
            e.int(cache, "step", 1)?;
            e.int(cache, "index", -1)?;
            Ok(world)
        })?;
        self.handle(key)
    }

    pub fn rigid_world_remove(&mut self, scene: Handle) -> Result<()> {
        self.writable(scene)?;
        let world = self
            .ptr(scene, "rigidbody_world")?
            .ok_or_else(|| ShimError::missing("no rigid-body world"))?;
        let v = self.value(world)?;
        let shared = v.follow("shared").unwrap_or(v);
        let owned = shared
            .list("ptcaches")
            .flat_map(|cache| {
                super::rigid_cache::owned_frames(cache)
                    .into_iter()
                    .chain(std::iter::once(cache.old()))
            })
            .chain([v.ptr("effector_weights"), v.ptr("shared")])
            .filter(|old| *old != 0)
            .collect::<Vec<_>>();
        let collections = [
            v.ptr("group"),
            v.ptr("constraints"),
            v.follow("effector_weights").map_or(0, |w| w.ptr("group")),
        ];
        self.edit(|e| {
            for old in collections {
                users(e, old, -1)?;
            }
            e.ptr(scene.key, "rigidbody_world", 0)?;
            for old in owned {
                e.delete(Key::data(scene.old(), old))?;
            }
            e.delete(world.key)
        })
    }

    pub fn rigid_member_add(&mut self, object: Handle, joint: bool, kind: i64) -> Result<()> {
        self.writable(object)?;
        let scene = self.active_scene()?;
        let world = match self.ptr(scene, "rigidbody_world")? {
            Some(world) => world,
            None => self.rigid_world_add(scene)?,
        };
        let (prop, name) = if joint {
            ("constraints", "RigidBodyConstraints")
        } else {
            ("collection", "RigidBodyWorld")
        };
        let collection = match self.ptr(world, prop)? {
            Some(collection) => collection,
            None => {
                let collection = self.create(Kind::Collection, name)?;
                self.set_ptr(world, prop, Some(collection))?;
                collection
            }
        };
        self.edit(|e| record(e, object.key, joint, kind))?;
        if !self
            .collection_items(collection, "all_objects")?
            .contains(&object)
        {
            self.link_object(collection, object)?;
        }
        self.rigid_invalidate(world)
    }

    pub fn rigid_member_remove(&mut self, object: Handle, joint: bool) -> Result<()> {
        self.writable(object)?;
        let scene = self.active_scene()?;
        if let Some(world) = self.ptr(scene, "rigidbody_world")? {
            if !joint && let Some(collection) = self.ptr(world, "constraints")? {
                for member in self.collection_items(collection, "all_objects")? {
                    if let Some(constraint) = self.ptr(member, "rigid_body_constraint")? {
                        for field in ["object1", "object2"] {
                            if self.ptr(constraint, field)? == Some(object) {
                                self.set_ptr(constraint, field, None)?;
                            }
                        }
                    }
                }
            }
            let field = if joint { "constraints" } else { "collection" };
            if let Some(collection) = self.ptr(world, field)? {
                let mut pending = vec![collection];
                let mut seen = std::collections::HashSet::new();
                while let Some(collection) = pending.pop() {
                    if !seen.insert(collection) {
                        continue;
                    }
                    pending.extend(self.collection_items(collection, "children")?);
                    if self
                        .collection_items(collection, "objects")?
                        .contains(&object)
                    {
                        self.unlink_object(collection, object)?;
                    }
                }
                if !self.collection_items(scene, "objects")?.contains(&object) {
                    if let Some(master) = self.ptr(scene, "collection")? {
                        self.link_object(master, object)?;
                    }
                }
            }
            self.rigid_invalidate(world)?;
        }
        let (prop, dna) = if joint {
            ("rigid_body_constraint", "rigidbody_constraint")
        } else {
            ("rigid_body", "rigidbody_object")
        };
        if let Some(settings) = self.ptr(object, prop)? {
            // A saved file keeps the runtime address of `shared` without the block.
            let shared = self
                .value(settings)?
                .follow("shared")
                .map_or(0, |v| v.old());
            self.edit(|e| {
                e.ptr(object.key, dna, 0)?;
                if shared != 0 {
                    e.delete(Key::data(object.old(), shared))?;
                }
                e.delete(settings.key)
            })?;
        }
        Ok(())
    }

    pub(super) fn rigid_invalidate(&mut self, world: Handle) -> Result<()> {
        if let Some(cache) = self.ptr(world, "point_cache")? {
            let flag = self.value(cache)?.int("flag");
            let next = (flag & !(1 | 4)) | 2;
            if flag != next {
                self.edit(|e| e.int(cache.key, "flag", next))?;
            }
        }
        Ok(())
    }

    pub(in crate::dom) fn rigid_collection_set(
        &mut self,
        owner: Handle,
        field: &str,
        target: Option<Handle>,
    ) -> Result<()> {
        let previous = self.value(owner)?.ptr(field);
        let next = target.map_or(0, Handle::old);
        if previous == next {
            return Ok(());
        }
        self.edit(|e| {
            e.ptr(owner.key, field, next)?;
            users(e, previous, -1)?;
            users(e, next, 1)
        })?;
        if self.value(owner)?.ty() == "RigidBodyWorld" {
            let joint = field == "constraints";
            if let Some(collection) = target {
                let missing = self
                    .collection_items(collection, "all_objects")?
                    .into_iter()
                    .filter(|object| {
                        self.value(*object).is_ok_and(|v| {
                            (joint || v.int("type") == 1)
                                && v.ptr(if joint {
                                    "rigidbody_constraint"
                                } else {
                                    "rigidbody_object"
                                }) == 0
                        })
                    })
                    .collect::<Vec<_>>();
                if !missing.is_empty() {
                    self.edit(|e| {
                        for object in missing {
                            record(e, object.key, joint, if joint { 8 } else { 0 })?;
                        }
                        Ok(())
                    })?;
                }
            }
            self.rigid_invalidate(owner)?;
        }
        Ok(())
    }
}
