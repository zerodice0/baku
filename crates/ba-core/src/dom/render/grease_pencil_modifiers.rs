use super::*;

pub(super) fn blend_vertex(color: Vec4, tint: Vec4) -> Vec4 {
    color * (1. - tint.w) + tint * tint.w
}

pub(super) fn limitation(m: Value<'_>) -> Option<&'static str> {
    match m.ty() {
        "GreasePencilOpacityModifierData"
        | "GreasePencilColorModifierData"
        | "GreasePencilThickModifierData"
        | "GreasePencilTintModifierData"
        | "GreasePencilOffsetModifierData"
        | "GreasePencilSmoothModifierData"
        | "GreasePencilSimplifyModifierData"
        | "GreasePencilLengthModifierData"
        | "GreasePencilMirrorModifierData"
        | "GreasePencilDashModifierData"
        | "GreasePencilBuildModifierData"
        | "GreasePencilOutlineModifierData" => None,
        "GreasePencilSubdivModifierData" if m.int("level") <= 16 => None,
        "GreasePencilSubdivModifierData" => Some("subdivision level above 16"),
        "GreasePencilArrayModifierData" if m.int("count") <= gp::MAX_RECORDS as i64 => None,
        "GreasePencilArrayModifierData" => Some("array copies exceed drawing budget"),
        "GreasePencilMultiModifierData" if m.int("duplications") <= 256 => None,
        "GreasePencilMultiModifierData" => Some("more than 256 copies"),
        "GreasePencilNoiseModifierData" => None,
        "GreasePencilHookModifierData" => None,
        "GreasePencilLatticeModifierData"
            if m.follow("object").is_none_or(|o| {
                o.list("modifiers")
                    .filter(|m| m.int("modifier.mode") & 1 != 0)
                    .all(|m| m.ty() == "HookModifierData")
            }) =>
        {
            None
        }
        "GreasePencilLatticeModifierData" => Some("lattice cage with its own modifiers"),
        "GreasePencilArmatureModifierData" => None,
        lineart::MODIFIER | time::TYPE => None,
        _ => Some("modifier evaluation"),
    }
}

fn hsv(rgb: Vec3, f: Vec3) -> Vec3 {
    let max = rgb.max_element();
    let min = rgb.min_element();
    let d = max - min;
    let h = if d == 0. {
        0.
    } else if max == rgb.x {
        (rgb.y - rgb.z) / d
    } else if max == rgb.y {
        2. + (rgb.z - rgb.x) / d
    } else {
        4. + (rgb.x - rgb.y) / d
    };
    let h = (h / 6. + f.x + 0.5).rem_euclid(1.) * 6.;
    let s = (if max == 0. { 0. } else { d / max } * f.y).clamp(0., 1.);
    let v = max * f.z;
    let z = v * (1. - s);
    let a = v * (1. - s * (h - h.floor()));
    let b = v * (1. - s * (1. - (h - h.floor())));
    Vec3::from_array(match h as u8 {
        0 => [v, b, z],
        1 => [a, v, z],
        2 => [z, v, b],
        3 => [z, a, v],
        4 => [b, z, v],
        _ => [v, z, a],
    })
}
fn hsv_color(src: Vec4, material: Vec4, f: Vec3) -> Vec4 {
    let base = if src.w == 0. && material.w > 0. {
        material.with_w(1.)
    } else {
        src
    };
    hsv(base.truncate(), f).extend(base.w)
}
fn tint(src: Vec4, material: Vec4, tint: Vec3, f: f32) -> Vec4 {
    let base = if src.w == 0. && material.w > 0. {
        material
    } else {
        src
    };
    base.truncate().lerp(tint, f).extend(base.w)
}
fn subdivide(s: &mut Stroke, steps: usize, smooth: bool) {
    let n = s.points.len();
    if n <= 1 || steps <= 1 {
        return;
    }
    let segments = n - 1 + usize::from(s.cyclic);
    let mut next = Vec::with_capacity(segments * steps + 1);
    for i in 0..segments {
        for j in 0..steps {
            next.push(s.points[i].mix(&s.points[(i + 1) % n], j as f32 / steps as f32));
        }
    }
    if !s.cyclic {
        next.push(s.points[n - 1].clone());
    }
    if smooth && next.len() > 2 {
        let n = next.len();
        let first = next[0].xyz;
        let mut prev = next[n - 1].xyz;
        for j in 0..n {
            let p = next[j].xyz;
            if s.cyclic || (j > 0 && j + 1 < n) {
                let q = if j + 1 < n { next[j + 1].xyz } else { first };
                next[j].xyz = p * 0.5 + (prev + q) * 0.25;
            }
            prev = p;
        }
    }
    s.points = next;
}
fn simplify(s: &mut Stroke, step: i64) {
    let stride = 1usize << (step.clamp(0, 30) as usize);
    let last = s.points.len().saturating_sub(1);
    let mut i = 0;
    s.points.retain(|_| {
        let keep = i % stride == 0 || i == last;
        i += 1;
        keep
    });
}
pub(super) fn changes_control_points(
    m: Value<'_>,
    layer: Value<'_>,
    data: Value<'_>,
    idx: usize,
) -> bool {
    allow_layer(m, layer, data, idx)
        && matches!(
            m.ty(),
            "GreasePencilArmatureModifierData"
                | "GreasePencilLatticeModifierData"
                | "GreasePencilHookModifierData"
                | "GreasePencilOffsetModifierData"
                | "GreasePencilNoiseModifierData"
                | "GreasePencilSmoothModifierData"
                | "GreasePencilLengthModifierData"
                | "GreasePencilBuildModifierData"
                | "GreasePencilDashModifierData"
                | "GreasePencilSimplifyModifierData"
        )
}
pub(super) fn allow_layer(m: Value<'_>, layer: Value<'_>, data: Value<'_>, idx: usize) -> bool {
    let flags = m.int("influence.flag");
    let filter = m.string("influence.layer_name");
    if !filter.is_empty() {
        let mut matched = layer.string("base.name") == filter;
        if flags & 256 != 0 {
            let mut p = layer.follow("base.parent");
            for _ in 0..gp::MAX_RECORDS {
                let Some(v) = p else { break };
                if v.string("base.name") == filter {
                    matched = true;
                    break;
                }
                p = v.follow("base.parent");
            }
        }
        if matched == (flags & 1 != 0) {
            return false;
        }
    }
    if flags & 2 != 0 {
        let pass = gp::attr(data, gp::LAYER_ATTRIBUTES, "pass_index")
            .and_then(|a| a.int(idx))
            .unwrap_or(0);
        if (i64::from(pass) == m.int("influence.layer_pass")) == (flags & 4 != 0) {
            return false;
        }
    }
    true
}
fn smooth(
    stroke: &mut Stroke,
    iterations: i64,
    factor: f32,
    flags: i64,
    weight: impl Fn(&Point) -> f32,
) {
    let n = stroke.points.len();
    if n <= 1 || iterations <= 0 || factor <= 0. {
        return;
    }
    let original = stroke.points.clone();
    let r = iterations.clamp(1, 100) as usize;
    for (i, p) in stroke.points.iter_mut().enumerate() {
        let factor = factor * weight(p);
        if factor == 0. || !stroke.cyclic && flags & 32 == 0 && (i == 0 || i + 1 == n) {
            continue;
        }
        let iteration = |keep| {
            gp::smooth_weights(
                r,
                n as isize,
                i as isize,
                stroke.cyclic,
                flags & 32 != 0,
                keep,
            )
        };
        if flags & 1 != 0 {
            let mut total = 0.;
            let mut xyz = Vec3::ZERO;
            for (j, w) in iteration(flags & 16 != 0) {
                xyz += (original[j].xyz - p.xyz) * w as f32;
                total += w;
            }
            p.xyz += xyz * factor / total as f32;
        }
        let mut sum = 0.;
        let mut radius = 0.;
        let mut opacity = 0.;
        let mut rotation = 0.;
        if flags & 14 == 0 {
            continue;
        }
        for (j, w) in iteration(false) {
            let a = &original[j];
            let wf = w as f32;
            radius += (a.radius - p.radius) * wf;
            opacity += (a.opacity - p.opacity) * wf;
            rotation += (a.rotation - p.rotation) * wf;
            sum += w;
        }
        if flags & 2 != 0 {
            p.opacity += opacity * factor / sum as f32;
        }
        if flags & 4 != 0 {
            p.radius += radius * factor / sum as f32;
        }
        if flags & 8 != 0 {
            p.rotation += rotation * factor / sum as f32;
        }
    }
}

fn outline(
    modifier: Value<'_>,
    model: Mat4,
    view: Mat4,
    target: Option<Vec3>,
    source: Option<Value<'_>>,
    strokes: &mut Vec<Stroke>,
    filter: impl Fn(&Stroke) -> bool,
    mut assign_material: impl FnMut(&mut Stroke),
) -> Result<()> {
    use crate::dom::{ShimError, ids::grease_pencil::outline_perimeter};
    let inverse = view.inverse();
    if !inverse.is_finite() {
        return Ok(());
    }
    let directions = |m: Mat4| [m.x_axis.truncate(), m.y_axis.truncate(), m.z_axis.truncate()];
    let [x, y, z] = directions(model);
    let object_scale = ((x + y + z) * 0.5773502691896258).length();
    let radius = (modifier.int("thickness") as f32 * object_scale).max(1.) / 2000.;
    let offset = if modifier.int("flag") & 1 != 0 { -radius } else { 0. };
    let subdiv = modifier.int("subdiv").clamp(0, 10) as u32;
    let [x, y, z] = directions(view);
    let scale = (x.length() + y.length() + z.length()) / 3.;
    let sample_length = modifier.float("sample_length");
    let knots_mode = source.and_then(|d| gp::attr(d, gp::GEOMETRY, "knots_mode"));
    let mut output = Vec::new();
    let mut total = 0usize;
    let mut next_fill = 1;
    let mut fill_ids = HashMap::new();
    for original in strokes.iter_mut().filter(|s| filter(s)) {
        let mut converted;
        let stroke = if matches!(original.spline, Spline::Bezier { .. }) {
            converted = original.clone();
            evaluated_polyline(&mut converted);
            &mut converted
        } else {
            original
        };
        let points = std::mem::take(&mut stroke.points);
        let spline = std::mem::replace(&mut stroke.spline, Spline::Poly);
        let projected: Vec<_> = points.iter().map(|p| view.transform_point3(p.xyz)).collect();
        let result = outline_perimeter(
            &projected,
            |i, miter| if miter { points[i].miter } else { points[i].radius },
            stroke.cyclic,
            stroke.cap.map(|round| !round),
            scale,
            offset,
            subdiv,
            |mut perimeter| {
                if perimeter.is_empty() {
                    return Ok(());
                }
                if output.len() == gp::MAX_RECORDS || total + perimeter.len() > gp::MAX_POINTS {
                    return Err(ShimError::range("Grease Pencil outline exceeds the drawing budget"));
                }
                for (_, xyz) in &mut perimeter {
                    *xyz = inverse.transform_point3(*xyz);
                }
                if let Some(target) = target {
                    let distance = |p: Vec3| p.distance_squared(target);
                    let start = perimeter.iter().enumerate().min_by(|(_, a), (_, b)|
                        distance(a.1).total_cmp(&distance(b.1))).unwrap().0;
                    perimeter.rotate_left(start);
                }
                let mut boundary = stroke.clone();
                boundary.spline = match &spline {
                    Spline::Nurbs { order, resolution, weights, .. } => {
                        let mode = knots_mode.and_then(|a| a.int(stroke.source_curve)).unwrap_or(0);
                        Spline::Nurbs {
                            order: *order,
                            resolution: *resolution,
                            knots: crate::dom::grease_pencil_splines::knots(
                                perimeter.len(), *order, if mode == 4 { 0 } else { mode }, true,
                            ),
                            weights: if weights.is_empty() { Vec::new() } else {
                                perimeter.iter().map(|&(i, _)| weights[i]).collect()
                            },
                        }
                    }
                    Spline::Catmull(resolution) => Spline::Catmull(*resolution),
                    _ => Spline::Poly,
                };
                boundary.points = perimeter.into_iter().map(|(i, xyz)| {
                    let mut point = points[i].clone();
                    point.xyz = xyz;
                    point.radius = radius;
                    point
                }).collect();
                boundary.cyclic = true;
                boundary.fill_id = if stroke.fill_id == 0 {
                    let id = next_fill;
                    next_fill += 1;
                    id
                } else {
                    *fill_ids.entry(stroke.fill_id).or_insert_with(|| {
                        let id = next_fill;
                        next_fill += 1;
                        id
                    })
                };
                assign_material(&mut boundary);
                if sample_length > 0. {
                    resample_outline(&mut boundary, sample_length, gp::MAX_POINTS - total)?;
                }
                total += boundary.points.len();
                output.push(boundary);
                Ok(())
            },
        );
        stroke.points = points;
        stroke.spline = spline;
        result?;
    }
    *strokes = output;
    Ok(())
}

fn resample_outline(stroke: &mut Stroke, step: f32, budget: usize) -> Result<()> {
    evaluated_polyline(stroke);
    let points = &stroke.points;
    let n = points.len();
    let mut length = 0.;
    let lengths: Vec<_> = (0..n).map(|i| {
        length += points[i].xyz.distance(points[(i + 1) % n].xyz);
        length
    }).collect();
    let count = (length / step) as usize;
    if count >= budget {
        return Err(crate::dom::ShimError::range("Grease Pencil outline resampling exceeds the drawing budget"));
    }
    let count = count + 1;
    let mut segment = 0;
    stroke.points = (0..count).map(|i| {
        let distance = length * (i as f32 / count as f32);
        while segment + 1 < n && lengths[segment] < distance {
            segment += 1;
        }
        let start = if segment == 0 { 0. } else { lengths[segment - 1] };
        let span = lengths[segment] - start;
        let weight = if span > 0. { (distance - start) / span } else { 0. };
        points[segment].mix(&points[(segment + 1) % n], weight)
    }).collect();
    Ok(())
}

pub(super) fn evaluate(
    modifiers: &[Value<'_>],
    layer: Value<'_>,
    data: Value<'_>,
    layer_index: usize,
    frame: i32,
    timeline: &time::Timeline,
    object: Value<'_>,
    model: Mat4,
    outline_view: Option<Mat4>,
    driver: impl Fn(u64) -> Option<Mat4>,
    poses: &mut deform::PoseCache<'_>,
    groups: &[&str],
    has_weights: bool,
    material_ids: &[u64],
    materials: &[Option<Value<'_>>],
    textures: &[[Option<Arc<material::Texture>>; 2]],
    line_art: &mut HashMap<u64, Vec<Stroke>>,
    strokes: &mut Vec<Stroke>,
    mut armature_hint:impl FnMut(&[Stroke],bool),
    mut warn: impl FnMut(Value<'_>, &str),
) {
    let layer_count = gp::nodes(data.follow("root_group_ptr").unwrap_or(layer))
        .iter()
        .filter(|l| l.ty() == gp::LAYER)
        .count();
    let mut changes = timeline.changes.iter().peekable();
    let mut time = timeline.original;
    let final_drawing = timeline.finish().key.map(|f| f.index);
    for &m in modifiers {
        if m.ty() == time::TYPE {
            if let Some((_, after)) = changes.next_if(|(modifier, _)| *modifier == m.old()) {
                time = *after;
            }
            continue;
        }
        if time.key.map(|f| f.index) != final_drawing {
            if m.ty() == lineart::MODIFIER && line_art.contains_key(&m.old()) {
                warn(
                    m,
                    "multiple drawing keys affect Line Art across a later Time modifier",
                );
            }
            continue;
        }
        if m.ty() == lineart::MODIFIER {
            if let Some(mut curves) = line_art.remove(&m.old()) {
                let count = strokes
                    .iter()
                    .chain(&curves)
                    .map(|s| s.points.len())
                    .sum::<usize>();
                if count > gp::MAX_POINTS || strokes.len() + curves.len() > gp::MAX_RECORDS {
                    warn(m, "Line Art exceeds the drawing budget");
                } else {
                    strokes.append(&mut curves);
                }
            }
            continue;
        }
        let armature=m.ty()=="GreasePencilArmatureModifierData";
        if armature {armature_hint(strokes,false);}
        if limitation(m).is_some() || !allow_layer(m, layer, data, layer_index) {
            continue;
        }
        let flag = m.int("flag");
        let influence = m.int("influence.flag");
        let group_name = m.string("influence.vertex_group_name");
        let group = groups.iter().position(|&g| g == group_name);
        let curve = if influence & 128 != 0 {
            m.follow("influence.custom_curve")
                .and_then(super::influence::Curve::read)
        } else {
            None
        };
        let curve_factor = |i: usize, n: usize| {
            curve
                .as_ref()
                .map_or(1., |c| c.at(i as f32 / n.saturating_sub(1).max(1) as f32))
        };
        let weight = |p: &Point| {
            if group_name.is_empty() {
                return 1.;
            }
            let x = group
                .and_then(|g| p.weights.binary_search_by_key(&g, |x| x.0).ok())
                .map_or(0., |i| p.weights[i].1);
            if influence & 64 != 0 { 1. - x } else { x }
        };
        let mat_ptr = m.ptr("influence.material");
        let mat_pass = m.int("influence.material_pass");
        let filtered = |s: &Stroke| {
            let slot = s.material_index.max(0) as usize;
            let material = material_ids.get(slot).copied().unwrap_or(0);
            if mat_ptr != 0 && (material == mat_ptr) == (influence & 8 != 0) {
                return false;
            }
            let pass = materials.get(slot).copied().flatten().map_or(0, |v| v.int("index"));
            influence & 16 == 0 || (mat_pass == pass) != (influence & 32 != 0)
        };
        match m.ty() {
            "GreasePencilOutlineModifierData" => {
                if let Some(view) = outline_view {
                    let material = m.ptr("outline_material");
                    let slot = (material != 0)
                        .then(|| material_ids.iter().position(|&id| id == material)).flatten();
                    let target = m.follow("object").map(|o| Vec3::from_array(o.floats("loc")));
                    let source = time.key.and_then(|key| gp::drawing_at(data, key.index));
                    if let Err(error) = outline(m, model, view, target, source, strokes, filtered, |s| {
                        if let Some(slot) = slot {
                            s.set_material(slot as i32, materials, textures);
                        }
                    }) {
                        warn(m, &error.to_string());
                    }
                }
                continue;
            }
            "GreasePencilLatticeModifierData" => {
                let target = m.ptr("object");
                if target != 0
                    && driver(target)
                        .and_then(|world| {
                            if m.follow("object").is_some_and(|object| object.int("type") == 22) {
                                for stroke in strokes.iter_mut() {
                                    if matches!(stroke.spline, Spline::Bezier { .. }) {
                                        evaluated_polyline(stroke);
                                    }
                                }
                            }
                            deform::lattice(
                                strokes, m, model, world, &driver, poses, filtered, weight,
                            )
                        })
                        .is_none()
                {
                    warn(
                        m,
                        "lattice cage, target or transform could not be evaluated",
                    );
                }
                continue;
            }
            "GreasePencilArmatureModifierData" => {
                let target = m.ptr("object");
                if target != 0
                    && has_weights
                    && driver(target)
                        .and_then(|world| {
                            poses.deform(strokes, m, groups, model, world, filtered, weight)
                        })
                        .is_none()
                {
                    warn(
                        m,
                        "armature pose, weights or transform could not be evaluated",
                    );
                }
                armature_hint(strokes,true);
                continue;
            }
            "GreasePencilBuildModifierData" => {
                build::evaluate(
                    m,
                    data,
                    frame,
                    time,
                    driver(m.ptr("object")).map(|w| w.w_axis.truncate()),
                    groups,
                    strokes,
                    filtered,
                );
                continue;
            }
            "GreasePencilDashModifierData" => {
                topology::dash(m, strokes, filtered, |s, i| {
                    s.set_material(i, materials, textures)
                });
                continue;
            }
            "GreasePencilMultiModifierData" => {
                let scale = (model.x_axis.length_squared()
                    + model.y_axis.length_squared()
                    + model.z_axis.length_squared())
                .sqrt();
                topology::multiply(m, scale, strokes, filtered);
                continue;
            }
            _ => {}
        }
        let mode = m.int("color_mode");
        let stroke_mode = mode == 0 || mode == 2;
        let fill_mode = mode == 1 || mode == 2;
        if matches!(
            m.ty(),
            "GreasePencilMirrorModifierData" | "GreasePencilArrayModifierData"
        ) {
            let before = strokes.len();
            let mirror = m.ty() == "GreasePencilMirrorModifierData";
            let target = driver(m.ptr("object"));
            if m.ptr("object") != 0 && target.is_none() {
                warn(m, "reference object is not evaluated");
                continue;
            }
            let transform: Vec<Mat4> = if mirror {
                let space = target.map_or(Mat4::IDENTITY, |w| w.inverse() * model);
                let inverse = space.inverse();
                let mut out = Vec::new();
                for x in 0..=usize::from(flag & 1 != 0) {
                    for y in 0..=usize::from(flag & 2 != 0) {
                        for z in 0..=usize::from(flag & 4 != 0) {
                            if x | y | z != 0 {
                                out.push(
                                    inverse
                                        * Mat4::from_scale(Vec3::new(
                                            1. - 2. * x as f32,
                                            1. - 2. * y as f32,
                                            1. - 2. * z as f32,
                                        ))
                                        * space,
                                );
                            }
                        }
                    }
                }
                out
            } else {
                let translation = if flag & 128 != 0 {
                    Vec3::from_array(m.floats("offset"))
                } else {
                    Vec3::ZERO
                };
                let relative = if flag & 256 != 0 {
                    let mut lo = Vec3::splat(f32::INFINITY);
                    let mut hi = Vec3::splat(f32::NEG_INFINITY);
                    for p in strokes
                        .iter()
                        .filter(|s| filtered(s))
                        .flat_map(|s| &s.points)
                    {
                        lo = lo.min(p.xyz - Vec3::splat(p.radius));
                        hi = hi.max(p.xyz + Vec3::splat(p.radius));
                    }
                    (hi - lo).max(Vec3::splat(0.01)) * Vec3::from_array(m.floats("shift"))
                } else {
                    Vec3::ZERO
                };
                let offset = target.filter(|_| flag & 512 != 0).map(|world| {
                    let mut constant = Mat4::from_translation(translation);
                    if flag & 128 != 0 {
                        // Blender 5.3 adds four components to the translation
                        // column here; offset[3] is adjacent to shift[0] in SDNA.
                        constant.w_axis.w += m.floats::<3>("shift")[0];
                    }
                    constant * model.inverse() * world
                });
                let random =
                    ["rnd_offset", "rnd_rot", "rnd_scale"].map(|p| Vec3::from_array(m.floats(p)));
                let mut current = Mat4::IDENTITY;
                (1..m.int("count"))
                    .map(|i| {
                        current = if let Some(t) = offset {
                            current * t
                        } else {
                            Mat4::from_translation(translation * i as f32)
                        };
                        if flag & 256 != 0 {
                            current.w_axis += (relative * i as f32).extend(1.);
                        }
                        if random != [Vec3::ZERO; 3] {
                            let [loc, rot, scale] = super::influence::rand_components(
                                m,
                                object.id_name(),
                                i as usize,
                                flag & 1024 != 0,
                            );
                            current *= super::influence::trs(
                                random[0] * loc,
                                random[1] * rot,
                                Vec3::ONE + random[2] * scale,
                            );
                        }
                        current
                    })
                    .collect()
            };
            let mut points: usize = strokes.iter().map(|s| s.points.len()).sum();
            let mut next_fill = strokes.iter().map(|s| s.fill_id).max().unwrap_or(0);
            'copies: for t in transform {
                if !t.is_finite() {
                    warn(m, "reference transform is singular");
                    break;
                }
                let mut fill_ids = HashMap::new();
                for i in 0..before {
                    if !filtered(&strokes[i]) {
                        continue;
                    }
                    if strokes.len() >= gp::MAX_RECORDS
                        || points + strokes[i].points.len() > gp::MAX_POINTS
                    {
                        warn(m, "copies exceed the drawing budget");
                        break 'copies;
                    }
                    let mut s = strokes[i].clone();
                    if !mirror && m.int("mat_rpl") > 0 {
                        s.set_material((m.int("mat_rpl") - 1) as i32, materials, textures);
                    }
                    if s.fill_id > 0 {
                        s.fill_id = *fill_ids.entry(s.fill_id).or_insert_with(|| {
                            next_fill = next_fill.saturating_add(1);
                            next_fill
                        });
                    }
                    for p in &mut s.points {
                        p.xyz = (t * p.xyz.extend(1.)).truncate();
                    }
                    if let Spline::Bezier { handles, .. } = &mut s.spline {
                        for (p, _) in handles.iter_mut().flatten() {
                            *p = (t * p.extend(1.)).truncate();
                        }
                    }
                    points += s.points.len();
                    strokes.push(s);
                }
            }
            continue;
        }
        let mut points: usize = strokes.iter().map(|s| s.points.len()).sum();
        let count = strokes.len();
        let target = if m.ty() == "GreasePencilHookModifierData" {
            let id = m.ptr("object");
            let target = driver(id).and_then(|world| {
                let bone = m.string("subtarget");
                if bone.is_empty() {
                    Some(world)
                } else {
                    poses.bone(id, bone).map(|p| world * p)
                }
            });
            if id != 0 && target.is_none() {
                warn(m, "reference object or bone is not evaluated");
            }
            target
        } else {
            None
        };
        let tint_ramp = if m.ty() == "GreasePencilTintModifierData" && m.int("tint_mode") == 1 {
            m.follow("color_ramp")
                .and_then(material::ramp)
                .zip(driver(m.ptr("object")).map(|w| w.inverse() * model))
        } else {
            None
        };
        for (i, s) in strokes.iter_mut().enumerate().filter(|(_, s)| filtered(s)) {
            match m.ty() {
                "GreasePencilNoiseModifierData" => {
                    let keyframe = time.key.map_or(frame, |k| k.number);
                    deform::noise(s, i, m, object.id_name(), frame, keyframe, |p, i, n| {
                        weight(p) * curve_factor(i, n)
                    })
                }
                "GreasePencilHookModifierData" => {
                    if let Some(target) = target
                        && deform::hook(s, m, model, target, weight).is_none()
                    {
                        warn(m, "hook transform or custom falloff could not be evaluated");
                    }
                }
                "GreasePencilOpacityModifierData" => {
                    let f = m.float("color_factor");
                    if stroke_mode {
                        let n = s.points.len();
                        for (i, p) in s.points.iter_mut().enumerate() {
                            let w = weight(p);
                            if w <= 0. {
                                continue;
                            }
                            let c = curve_factor(i, n);
                            p.opacity = (if flag & 2 != 0 {
                                f * c
                            } else if flag & 1 != 0 {
                                w * c
                            } else {
                                p.opacity + (f * c - 1.) * w
                            })
                            .clamp(0., 1.);
                        }
                    }
                    if fill_mode {
                        let w = s.points.first().map_or(0., weight);
                        if flag & 1 != 0 {
                            s.fill_opacity = if w <= 0. { 1. } else { w.clamp(0., 1.) };
                        } else if w > 0. {
                            s.fill_opacity = (f * w).clamp(0., 1.);
                        }
                    }
                    if mode == 3 {
                        s.softness =
                            1. - ((1. - s.softness) * m.float("hardness_factor")).clamp(0., 1.);
                    }
                }
                "GreasePencilColorModifierData" => {
                    let f = Vec3::from_array(m.floats("hsv"));
                    if stroke_mode {
                        for p in &mut s.points {
                            p.color = hsv_color(p.color, s.line, f);
                        }
                    }
                    if fill_mode {
                        s.fill_vertex = hsv_color(s.fill_vertex, s.fill, f);
                    }
                }
                "GreasePencilTintModifierData" => {
                    let f = if flag & 1 != 0 { 1. } else { m.float("factor") };
                    let c = Vec3::from_array(m.floats("color"));
                    let shade = |old: Vec4, base: Vec4, xyz: Vec3, w: f32| {
                        if let Some((ramp, transform)) = &tint_ramp {
                            let rad = m.float("radius");
                            let t = if rad > 0. {
                                (transform.transform_point3(xyz).length() / rad).clamp(0., 1.)
                            } else {
                                0.
                            };
                            let col = Vec4::from_array(ramp.sample(t));
                            tint(old, base, col.truncate(), m.float("factor") * col.w).with_w(w)
                        } else if m.int("tint_mode") == 0 {
                            tint(old, base, c, w)
                        } else {
                            old
                        }
                    };
                    let n = s.points.len();
                    for (i, p) in s.points.iter_mut().enumerate() {
                        let w = weight(p) * f;
                        if f > 1. {
                            p.opacity = (p.opacity + f - 1.).clamp(0., 1.);
                        }
                        if stroke_mode {
                            p.color = shade(
                                p.color,
                                s.line,
                                p.xyz,
                                if tint_ramp.is_some() {
                                    w
                                } else {
                                    (w * curve_factor(i, n)).clamp(0., 1.)
                                },
                            );
                        }
                    }
                    if fill_mode && let Some(p) = s.points.first() {
                        let w = weight(p) * f;
                        s.fill_vertex = shade(s.fill_vertex, s.fill, p.xyz, w.clamp(0., 1.));
                    }
                }
                "GreasePencilThickModifierData" => {
                    let n = s.points.len();
                    for (i, p) in s.points.iter_mut().enumerate() {
                        let w = weight(p);
                        if w <= 0. {
                            continue;
                        }
                        let c = curve_factor(i, n);
                        p.radius = (if flag & 1 != 0 {
                            p.radius + (m.float("thickness") * c - p.radius) * w
                        } else if flag & 2 != 0 {
                            p.radius * w
                        } else {
                            p.radius * (1. + (m.float("thickness_fac") * c - 1.) * w)
                        })
                        .max(0.);
                    }
                }
                "GreasePencilOffsetModifierData" => {
                    super::influence::offset(
                        m,
                        object.id_name(),
                        s,
                        i,
                        count,
                        layer_index,
                        layer_count,
                        materials.len(),
                        weight,
                    );
                }
                "GreasePencilSmoothModifierData" => {
                    smooth(s, m.int("step"), m.float("factor"), flag, weight)
                }
                "GreasePencilSubdivModifierData" => {
                    let level = m.int("level").clamp(0, 16) as usize;
                    let smooth = m.int("type") == 0;
                    let steps = if smooth {
                        1 << level
                    } else {
                        level * level + 1
                    };
                    let old = s.points.len();
                    let total =
                        old.saturating_sub(usize::from(!s.cyclic)) * steps + usize::from(!s.cyclic);
                    if points - old + total <= gp::MAX_POINTS {
                        if smooth {
                            for _ in 0..level {
                                subdivide(s, 2, true);
                            }
                        } else {
                            subdivide(s, steps, false);
                        }
                        points = points - old + s.points.len();
                    } else {
                        warn(m, "subdivision exceeds the drawing budget");
                    }
                }
                "GreasePencilSimplifyModifierData" => {
                    let old = s.points.len();
                    match m.int("mode") {
                        0 => simplify(s, m.int("step")),
                        1 => topology::simplify_more(
                            s,
                            1,
                            m.float("factor"),
                            gp::MAX_POINTS.saturating_sub(points),
                        ),
                        2 => topology::simplify_more(
                            s,
                            2,
                            m.float("length"),
                            gp::MAX_POINTS.saturating_sub(points),
                        ),
                        3 => topology::simplify_more(
                            s,
                            3,
                            m.float("distance"),
                            gp::MAX_POINTS.saturating_sub(points),
                        ),
                        _ => {}
                    }
                    points = points - old + s.points.len();
                }
                "GreasePencilLengthModifierData" => {
                    let old = s.points.len();
                    topology::length(
                        s,
                        m,
                        i,
                        object.id_name(),
                        frame,
                        gp::MAX_POINTS.saturating_sub(points),
                    );
                    points = points - old + s.points.len();
                }
                _ => {}
            }
        }
        strokes.retain(|s| !s.points.is_empty());
    }
}
