use super::*;
use crate::dom::{
    render::freestyle::LineArtStroke as Line,
    render::grease_pencil::{entity_matrix, lineart},
};
use glam::{Mat4, Vec3};
use std::collections::HashMap;

struct Target {
    object: Handle,
    data: Handle,
    modifier: Handle,
    layer: Handle,
    material: u64,
    mode: i64,
    flags: i64,
}

impl NativeEngine {
    fn gp_lineart_targets(&self, active: Handle, all: bool) -> Result<Vec<Target>> {
        let objects = if all {
            self.items(Kind::Object)
        } else {
            vec![active]
        };
        let evaluated = all.then(|| self.preview_snapshot_and_sidecar());
        let mut result = Vec::new();
        for object in objects {
            if self.value(object)?.int("type") != 30
                || evaluated.as_ref().is_some_and(|(snapshot, side)| {
                    snapshot
                        .entity(side.gp_object_id(object.old()))
                        .is_none_or(|e| e.visibility & 1 == 0)
                })
            {
                continue;
            }
            let Some(data) = self.ptr(object, "data")? else {
                continue;
            };
            let layers = self.gp_nodes(data, None, gp::LAYER)?;
            for modifier in self.modifiers(object)? {
                let md = self.value(modifier)?;
                if md.ty() != lineart::MODIFIER {
                    continue;
                }
                let name = md.string("target_layer");
                let Some(layer) = layers
                    .iter()
                    .copied()
                    .find(|&l| self.value(l).is_ok_and(|v| v.string("base.name") == name))
                else {
                    continue;
                };
                result.push(Target {
                    object,
                    data,
                    modifier,
                    layer,
                    material: md.ptr("target_material"),
                    mode: md.int("modifier.mode"),
                    flags: md.int("flags"),
                });
            }
        }
        Ok(result)
    }

    pub fn gp_lineart_clear(&mut self, active: Handle, all: bool) -> Result<bool> {
        let targets = self.gp_lineart_targets(active, all)?;
        if targets.is_empty() {
            return Ok(false);
        }
        self.transaction(|e| {
            e.defer_evaluation(|e| {
                let mut layers = HashSet::new();
                for t in targets {
                    if layers.insert(t.layer) {
                        let frames = gp::frames(e.value(t.layer)?)
                            .map(|f| f.number)
                            .collect::<Vec<_>>();
                        for frame in frames {
                            e.gp_edit_frame(t.layer, "remove", frame, 0, false)?;
                        }
                        e.gp_edit_frame(t.layer, "new", 0, 0, false)?;
                    }
                    e.edit(|e| {
                        e.int(t.modifier.key, "flags", t.flags & !lineart::BAKED)?;
                        e.int(t.modifier.key, "modifier.mode", t.mode | 3)
                    })?;
                }
                Ok(true)
            })
        })
    }

    pub fn gp_lineart_bake(
        &mut self,
        active: Handle,
        all: bool,
        warnings: &mut Vec<String>,
    ) -> Result<bool> {
        let targets = self.gp_lineart_targets(active, all)?;
        let targets = targets
            .into_iter()
            .filter(|t| t.mode & 3 != 0 && t.material != 0)
            .collect::<Vec<_>>();
        if targets.is_empty() {
            return Ok(false);
        }
        let scene = self.value(self.active_scene()?)?;
        let start = scene.int("r.sfra") as i32;
        let end = scene.int("r.efra") as i32;
        let step = scene.int("r.frame_step").max(1) as usize;
        let frame_count = (i64::from(end) - i64::from(start)).max(0) as usize / step + 1;
        if frame_count.saturating_mul(targets.len()) > gp::MAX_RECORDS {
            return Err(ShimError::range("Line Art bake exceeds frame budget"));
        }
        let size = self.grease_pencil_render_size()?;
        let (original_frame, subframe) = (self.frame(), self.subframe());
        self.transaction(|e| {
            e.defer_evaluation(|e| {
                for frame in (start..=end).step_by(step) {
                    e.frame_set(frame)?;
                    let flushed = e.doc.dirty.then(|| e.doc.flush_document()).transpose()?;
                    let evaluated = flushed.as_deref().unwrap_or(&e.doc);
                    let (snap, side) = (&evaluated.graph, evaluated.evaluated());
                    let mut layers: HashMap<Handle, (Handle, Vec<(Line, Mat4)>)> = HashMap::new();
                    for t in &targets {
                        let lines = e.lineart_strokes_at(t.modifier, size, snap, side, warnings)?;
                        let model = entity_matrix(side, snap, t.object.old())
                            .ok_or_else(|| ShimError::missing("Line Art object transform"))?
                            .inverse();
                        if !model.is_finite() {
                            return Err(ShimError::invalid(
                                "Line Art object transform is singular",
                            ));
                        }
                        let entry = &mut layers
                            .entry(t.layer)
                            .or_insert_with(|| (t.data, Vec::new()))
                            .1;
                        entry.extend(lines.into_iter().filter(|s| !s.points.is_empty()).map(
                            |mut s| {
                                if s.material == 0 {
                                    s.material = t.material;
                                }
                                (s, model)
                            },
                        ));
                    }
                    for (layer, (data, lines)) in layers {
                        e.gp_write_lineart_frame(data, layer, frame, lines)?;
                    }
                }
                e.edit(|edit| {
                    for t in &targets {
                        edit.int(t.modifier.key, "flags", t.flags | lineart::BAKED)?;
                    }
                    Ok(())
                })?;
                e.frame_set_subframe(original_frame, subframe)?;
                Ok(true)
            })
        })
    }

    fn gp_write_lineart_frame(
        &mut self,
        data: Handle,
        layer: Handle,
        frame: i32,
        lines: Vec<(Line, Mat4)>,
    ) -> Result<()> {
        let mut material_slots = self.gp_materials(data)?;
        let mut offsets = vec![0];
        let mut positions = Vec::new();
        let mut radii = Vec::new();
        let mut opacity = Vec::new();
        let mut cyclic = Vec::new();
        let mut materials = Vec::new();
        let mut group_names = Vec::<String>::new();
        let mut weights = Vec::<Vec<(usize, f32)>>::new();
        for (s, model) in lines {
            let n = s.points.len();
            if offsets.len() > gp::MAX_RECORDS || positions.len() + n > gp::MAX_POINTS {
                return Err(ShimError::range("Line Art drawing budget"));
            }
            let slot = if let Some(i) = material_slots
                .iter()
                .position(|m| m.is_some_and(|m| m.old() == s.material))
            {
                i
            } else {
                let m = self.handle(Key::id(s.material))?;
                self.gp_edit_material(data, "append", Some(m), 0)?;
                let i = material_slots.len();
                material_slots.push(Some(m));
                i
            };
            weights.resize_with(positions.len() + n, Vec::new);
            for (name, values) in s.vertex_groups {
                if values.len() != n {
                    return Err(ShimError::range("Line Art vertex group length"));
                }
                let id = group_names
                    .iter()
                    .position(|g| *g == name)
                    .unwrap_or_else(|| {
                        group_names.push(name);
                        group_names.len() - 1
                    });
                for (j, v) in values.into_iter().enumerate().filter(|(_, w)| *w > 0.) {
                    weights[positions.len() + j].push((id, v));
                }
            }
            positions.extend(
                s.points
                    .into_iter()
                    .map(|p| model.transform_point3(Vec3::from_array(p)).to_array()),
            );
            radii.extend(std::iter::repeat_n(s.radius, n));
            opacity.extend(std::iter::repeat_n(s.opacity, n));
            offsets.push(positions.len());
            cyclic.push(s.cyclic);
            materials.push(slot);
        }
        if gp::frames(self.value(layer)?).any(|f| f.number == frame) {
            self.gp_edit_frame(layer, "remove", frame, 0, false)?;
        }
        self.gp_edit_frame(layer, "new", frame, 0, false)?;
        let d = self
            .gp_frame_drawing(layer, frame)?
            .ok_or_else(|| ShimError::missing("Line Art drawing"))?;
        let cols = json!({"position":["FLOAT_VECTOR","POINT",positions],"radius":["FLOAT","POINT",radii],"opacity":["FLOAT","POINT",opacity],"cyclic":["BOOLEAN","CURVE",cyclic],"material_index":["INT","CURVE",materials],"curve_type":["INT8","CURVE",vec![1;cyclic.len()]]});
        self.gp_define_drawing(d, &offsets, cols.as_object().unwrap(), 1.)?;
        if !group_names.is_empty() {
            let names = group_names.iter().map(String::as_str).collect::<Vec<_>>();
            self.edit(|e| grease_pencil_weights::store(e, d.key, false, &names, &weights))?;
        }
        Ok(())
    }
}
