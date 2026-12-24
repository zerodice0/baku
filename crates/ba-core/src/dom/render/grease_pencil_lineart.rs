use super::*;

pub(crate) const MODIFIER: &str = "GreasePencilLineartModifierData";
pub(crate) const BAKED: i64 = 1 << 3;

impl NativeEngine {
    pub(crate) fn grease_pencil_render_size(&self) -> Result<[u32; 2]> {
        let scene = self.value(self.active_scene()?)?;
        let percentage = scene.int("r.size").clamp(1, 100);
        Ok(["r.xsch", "r.ysch"].map(|axis| ((scene.int(axis) * percentage) / 100).max(1) as u32))
    }
}

pub(super) fn layer_strokes(
    engine: &NativeEngine,
    snapshot: &Snapshot,
    side: &BlendSidecar,
    object: Value<'_>,
    data: Value<'_>,
    layer: Value<'_>,
    mods: &[Value<'_>],
    model: Mat4,
    size: [u32; 2],
    groups: &mut Vec<String>,
    materials: &[Option<Value<'_>>],
    textures: &[[Option<Arc<material::Texture>>; 2]],
    warnings: &mut Vec<String>,
) -> HashMap<u64, Vec<Stroke>> {
    let mut generated = HashMap::new();
    for &m in mods.iter().filter(|m| {
        m.ty() == MODIFIER
            && m.int("flags") & BAKED == 0
            && m.string("target_layer") == layer.string("base.name")
            && m.ptr("target_material") != 0
    }) {
        let result = engine.evaluate_lineart(m, Some(object), size, snapshot, side, warnings);
        let add = match result {
            Ok(add) => add,
            Err(err) => {
                modifier_warning(warnings, object, m, &format!("Line Art: {err}"));
                continue;
            }
        };
        let world_to_object = model.inverse();
        if !world_to_object.is_finite() {
            modifier_warning(warnings, object, m, "Line Art object transform is singular");
            continue;
        }
        let curves = add
            .into_iter()
            .filter_map(|s| {
                if s.points.is_empty() {
                    return None;
                }
                let mat = if s.material == 0 {
                    m.ptr("target_material")
                } else {
                    s.material
                };
                let slot = data
                    .pointers("material_array")
                    .take(materials.len())
                    .position(|x| x == mat);
                let Some(slot) = slot else {
                    modifier_warning(
                        warnings,
                        object,
                        m,
                        "Line Art material has no slot on the target object",
                    );
                    return None;
                };
                let point_count = s.points.len();
                let mut weights = Vec::new();
                for (name, values) in s.vertex_groups {
                    if values.len() != point_count {
                        modifier_warning(
                            warnings,
                            object,
                            m,
                            "Line Art vertex group has a different point count",
                        );
                        continue;
                    }
                    let g = groups.iter().position(|x| *x == name).unwrap_or_else(|| {
                        groups.push(name);
                        groups.len() - 1
                    });
                    weights.push((g, values));
                }
                weights.sort_unstable_by_key(|(g, _)| *g);
                let points = s
                    .points
                    .into_iter()
                    .enumerate()
                    .map(|(i, xyz)| Point {
                        xyz: world_to_object.transform_point3(Vec3::from_array(xyz)),
                        radius: s.radius,
                        opacity: s.opacity,
                        color: Vec4::ZERO,
                        rotation: 0.,
                        miter: 0.,
                        u: 0.,
                        time: 0.,
                        origin: evaluated::Origin::None,
                        weights: weights
                            .iter()
                            .filter_map(|(g, w)| (w[i] > 0.).then_some((*g, w[i])))
                            .collect(),
                    })
                    .collect();
                let mut s = Stroke {
                    points,
                    cyclic: s.cyclic,
                    spline: Spline::Poly,
                    material_index: slot as i32,
                    fill_id: 0,
                    hidden: false,
                    shape: 0,
                    placement: stamps::Placement::Points,
                    random: stamps::Random::default(),
                    cap: [true; 2],
                    softness: 0.,
                    aspect: 1.,
                    fill: Vec4::ZERO,
                    line: Vec4::ZERO,
                    fill_vertex: Vec4::ZERO,
                    fill_opacity: 1.,
                    hide_material: false,
                    hold: [false; 2],
                    line_texture: None,
                    fill_texture: None,
                    fill_uv_rotation: 0.,
                    fill_uv_offset: Vec2::ZERO,
                    fill_uv_scale: Vec2::ONE,
                    u_scale: 1.,
                    u_translation: 0.,
                    closing_u: 0.,
                    alignment: 0,
                    alignment_rotation: 0.,
                    object_screen_x: Vec2::X,
                    overlap: false,
                    init_time: 0.,
                    source_curve: usize::MAX,
                };
                s.set_material(slot as i32, materials, textures);
                Some(s)
            })
            .collect::<Vec<_>>();
        generated.insert(m.old(), curves);
    }
    generated
}
