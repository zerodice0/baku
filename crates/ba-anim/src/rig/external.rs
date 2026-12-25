//! Bind external Copy targets once. The external pose is sampled at the
//! identical time, in its own armature space. It does not share bone IDs,
//! rest matrices or animation slots with the owner.
use super::{ObjectSpace, Rig};
use crate::armature::convert_local;
use crate::constraints::rig_constraints::{GeometryQuery, GeometryRequest};
use anyhow::{Context, Result, ensure};
use ba_blend::{
    Value,
    pose::Constraint,
};
use std::collections::HashMap;

struct Target {
    proxy: u64,
    bone: usize,
    space: i32,
    head_tail: f32,
    deform: bool,
}
struct Source {
    rig: Rig,
    targets: Vec<Target>,
}

struct Group {
    proxy: u64,
    object: u64,
    old: u64,
    name: String,
    space: i32,
}

#[derive(Default)]
pub(super) struct Sources {
    rigs: HashMap<u64, Source>,
    groups: Vec<Group>,
    count: u64,
}

impl Sources {
    pub(super) fn set_saved_frame(&mut self, frame: Option<f32>) {
        for source in self.rigs.values_mut() {
            source.rig.set_saved_frame(frame);
        }
    }

    pub(super) fn bind<'a>(
        &mut self,
        object: Value<'a>,
        c: &mut Constraint,
        resolve: &impl Fn(Value<'a>) -> Result<Value<'a>>,
    ) -> Result<()> {
        let proxy = self.bind_target(object, c.target, &c.subtarget, c.target_space,
            c.head_tail, false, resolve)?;
        if c.flags & (1 << 10) != 0 {
            let source = &self.rigs[&c.target];
            let target = source.targets.last().context("missing bound bone")?;
            ensure!(source.rig.pose().armature().bones[target.bone].segments <= 1,
                "unsupported B-Bone target shape");
        }
        c.target = proxy;
        c.head_tail = 0.;
        c.subtarget.clear();
        Ok(())
    }

    pub(super) fn bind_target<'a>(
        &mut self,
        object: Value<'a>,
        id: u64,
        name: &str,
        space: i32,
        head_tail: f32,
        deform: bool,
        resolve: &impl Fn(Value<'a>) -> Result<Value<'a>>,
    ) -> Result<u64> {
        ensure!(matches!(space, 0..=3 | 5), "unsupported external bone target space {space}");
        if let std::collections::hash_map::Entry::Vacant(entry) = self.rigs.entry(id) {
            // One level only: never recurse through a dependency cycle.
            let rig = Rig::bind_resolved(object.file(), object.id_name(), &[], resolve, false)?;
            entry.insert(Source {
                rig,
                targets: Vec::new(),
            });
        }
        let source = self
            .rigs
            .get_mut(&id)
            .context("missing source armature")?;
        let bone = *source
            .rig
            .pose()
            .names()
            .get(name)
            .context("missing external bone")?;
        let b = &source.rig.pose().armature().bones[bone];
        ensure!(!deform || (b.segments <= 1 && b.flag & (1 << 11) == 0),
            "unsupported Armature B-Bone deformation or envelope");
        // Scope allocates real object IDs up from 1; temporary constraint
        // targets count down from u64::MAX.
        let proxy = u64::MAX - self.count;
        self.count += 1;
        source.targets.push(Target {
            proxy,
            bone,
            space,
            head_tail,
            deform,
        });
        Ok(proxy)
    }

    pub(super) fn bind_group(&mut self, object: u64, old: u64, name: &str, space: i32) -> u64 {
        let proxy = u64::MAX - self.count;
        self.count += 1;
        self.groups.push(Group { proxy, object, old, name: name.to_owned(), space });
        proxy
    }

    pub(super) fn sample(
        &self,
        frame: f32,
        objects: &mut HashMap<u64, ObjectSpace>,
        geometry: Option<&GeometryQuery<'_>>,
        warnings: &mut Vec<String>,
    ) -> Result<()> {
        for group in &self.groups {
            let obj = objects.get(&group.object).context("missing vertex group target")?;
            let query = geometry.context("vertex group target requires evaluated mesh geometry")?;
            let world = query(GeometryRequest::VertexGroup { object: group.old, name: &group.name, world: obj.world })?;
            let value = if group.space == 1 { obj.local * obj.world.inverse() * world } else { world };
            objects.insert(group.proxy, ObjectSpace { world: value, local: value });
        }
        for source in self.rigs.values() {
            let sample = source.rig.evaluate_pose_with_geometry(frame, &[], geometry)?;
            warnings.extend(sample.warnings);
            let armature = source.rig.pose().armature();
            for target in &source.targets {
                let i = target.bone;
                let mut m = sample.bones[i];
                m.w_axis += m.y_axis * (target.head_tail * armature.bones[i].length);
                let rest = glam::Mat4::from_cols_array_2d(&armature.bones[i].rest);
                let value = if target.deform {
                    sample.world * m * rest.inverse() * sample.world.inverse()
                } else {
                    match target.space {
                        0 | 5 => sample.world * m,
                        1 => convert_local(armature, i, &sample.bones, m, true)?,
                        3 => rest.inverse() * m,
                        _ => m,
                    }
                };
                ensure!(value.is_finite(), "invalid external pose");
                objects.insert(
                    target.proxy,
                    ObjectSpace {
                        world: value,
                        local: value,
                    },
                );
            }
        }
        Ok(())
    }
}
