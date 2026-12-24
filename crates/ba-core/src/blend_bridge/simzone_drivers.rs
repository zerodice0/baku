//! Resolve external animation drivers without mutating the saved scene.
use super::*;
use crate::blend_bridge::animation;

fn transform_path(path: &str) -> bool {
    matches!(
        path.strip_prefix("delta_").unwrap_or(path),
        "location" | "rotation_euler" | "rotation_quaternion" | "rotation_axis_angle" | "scale"
    )
}

impl Interp<'_, '_> {
    pub(in crate::blend_bridge) fn simulation_world(
        &mut self,
        object: u64,
        base: Mat4,
    ) -> Result<Mat4> {
        self.simulation_world_at(object, base, 0)
    }

    fn simulation_world_at(&mut self, object: u64, base: Mat4, depth: usize) -> Result<Mat4> {
        ensure!(
            depth < 64,
            "simulation transform parent cycle or depth limit"
        );
        let step = self.simulation.as_ref().expect("simulation world context");
        if let Some(&world) = step.worlds.get(&object) {
            return Ok(world);
        }
        let frame = step.frame;
        let raw = self
            .file
            .get(object)
            .context("missing simulation transform target")?;
        let (parent, original_parent) = if let Some(p) = raw.follow("parent") {
            let old = p.old();
            let authored = self
                .context
                .and_then(|c| c.worlds.get(&old).copied())
                .or_else(|| {
                    self.file
                        .object_world(old)
                        .map(|m| Mat4::from_cols_array_2d(&m))
                })
                .context("missing simulation parent transform")?;
            (
                self.simulation_world_at(old, authored, depth + 1)?,
                authored,
            )
        } else {
            (Mat4::IDENTITY, Mat4::IDENTITY)
        };
        let driven = raw.follow("adt").is_some_and(|a| {
            a.list("drivers")
                .any(|d| transform_path(d.string("rna_path")))
        });
        let world = if driven {
            ensure!(
                raw.ptr("parent") == 0 || raw.int("partype") & 15 == 0,
                "unsupported driver on a non-object-parented simulation dependency '{}'",
                raw.id_name()
            );
            ensure!(
                raw.ptr("constraints.first") == 0,
                "unsupported constrained transform driver on simulation dependency '{}'",
                raw.id_name()
            );
            let object = self.file.object(object).context("missing driven object")?;
            let (mut values, channels) =
                animation::eval_owner_channels(self.file, raw, frame).unwrap_or_default();
            for curve in raw.follow("adt").expect("active drivers").list("drivers") {
                let path = curve.string("rna_path");
                if transform_path(path) {
                    ensure!(
                        channels.contains_key(&(path.to_owned(), curve.int("array_index") as i32)),
                        "unsupported transform driver '{path}' on '{}'",
                        raw.id_name()
                    );
                }
            }
            values.extend(channels);
            values.retain(|(path, _), _| transform_path(path));
            let (local, changed) = animation::local_matrix(raw, &object, Some(&values))
                .context("invalid driven simulation transform")?;
            ensure!(
                changed,
                "no transform channel was produced by drivers on '{}'",
                raw.id_name()
            );
            parent * local
        } else if parent != original_parent {
            ensure!(
                original_parent.determinant().abs() > 1e-20,
                "singular simulation parent transform"
            );
            parent * original_parent.inverse() * base
        } else {
            base
        };
        ensure!(world.is_finite(), "non-finite simulation transform");
        self.simulation
            .as_mut()
            .expect("simulation world context")
            .worlds
            .insert(object, world);
        Ok(world)
    }
}
