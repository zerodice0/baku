use super::*;

#[derive(Clone)]
pub(super) enum Origin {
    None,
    One([(usize, f32); 1]),
    Mixed(Vec<(usize, f32)>),
}
impl Origin {
    fn as_slice(&self) -> &[(usize, f32)] {
        match self {
            Self::None => &[],
            Self::One(value) => value,
            Self::Mixed(values) => values,
        }
    }
    pub(super) fn accumulate(&mut self, other: &Self, weight: f32) {
        if weight == 0. {
            return;
        }
        for &(j, v) in other.as_slice() {
            let w = v * weight;
            match self {
                Self::None => *self = Self::One([(j, w)]),
                Self::One([(i, x)]) if *i == j => *x += w,
                Self::One([existing]) => *self = Self::Mixed(vec![*existing, (j, w)]),
                Self::Mixed(values) => {
                    if let Some(x) = values.iter_mut().find(|p| p.0 == j) {
                        x.1 += w;
                    } else {
                        values.push((j, w));
                    }
                }
            }
        }
    }
    pub(super) fn mix(&self, other: &Self, t: f32) -> Self {
        let mut dst = Self::None;
        dst.accumulate(self, 1. - t);
        dst.accumulate(other, t);
        dst
    }
    fn write(&self, a: gp::Attribute<'_>, out: &mut Vec<u8>) -> Option<()> {
        let width = a.kind.size()?;
        let weights = self.as_slice();
        if let [(i, _)] = weights {
            out.extend_from_slice(a.element(*i)?);
            return Some(());
        }
        let kind=a.kind.0;
        if kind==12 {
            out.resize(out.len()+width,0);
            return Some(());
        }
        let count = a.kind.components();
        let mut result = [0.; 16];
        for &(i, w) in weights {
            let d = a.element(i)?;
            for j in 0..count {
                let x = match kind {
                    0 | 9 => f32::from(d[j]),
                    1 => f32::from(d[j] as i8),
                    2 => f32::from(i16::from_le_bytes(d[2 * j..2 * j + 2].try_into().ok()?)),
                    3 | 4 => i32::from_le_bytes(d[4 * j..4 * j + 4].try_into().ok()?) as f32,
                    _ => f32::from_le_bytes(d[4 * j..4 * j + 4].try_into().ok()?),
                };
                result[j] += x * w;
            }
        }
        if kind == 11 {
            let q = Quat::from_xyzw(result[1], result[2], result[3], result[0]);
            let q = if q.length_squared() > 0. {
                q.normalize()
            } else {
                Quat::IDENTITY
            };
            result[..4].copy_from_slice(&[q.w, q.x, q.y, q.z]);
        }
        let begin = out.len();
        for &x in &result[..count] {
            match kind {
                0 => out.push(u8::from(x >= 0.5)),
                1 => out.push(x.round() as i8 as u8),
                2 => out.extend((x.round() as i16).to_le_bytes()),
                3 | 4 => out.extend((x.round() as i32).to_le_bytes()),
                9 => out.push(x.round() as u8),
                _ => out.extend(x.to_le_bytes()),
            }
        }
        debug_assert_eq!(out.len() - begin, width);
        Some(())
    }
}

pub(in crate::dom) struct Drawing<'a> {
    pub(in crate::dom) layer: Value<'a>,
    pub(in crate::dom) source: Value<'a>,
    pub(in crate::dom) curves: Vec<Stroke>,
    pub(in crate::dom) groups: Vec<String>,
    pub(in crate::dom) edit_hint:Option<Vec<Vec3>>,
}
impl Stroke {
    pub(in crate::dom) fn vertices(&self) -> impl Iterator<Item = ([f32; 3], &[(usize, f32)])> {
        self.points
            .iter()
            .map(|p| (p.xyz.to_array(), p.weights.as_slice()))
    }
    pub(in crate::dom) fn cyclic(&self) -> bool {
        self.cyclic
    }
    pub(in crate::dom) fn count(&self) -> usize {
        self.points.len()
    }
    pub(in crate::dom) fn into_spline(self) -> Spline { self.spline }
    pub(in crate::dom) fn is_bezier(&self) -> bool { matches!(self.spline, Spline::Bezier { .. }) }
    pub(in crate::dom) fn derived_attributes(
        &self,
    ) -> impl Iterator<Item = (&'static str, (gp::AttrType, u8))> {
        [
            (self.material_index != 0, "material_index", 3, 4),
            (self.fill_id != 0, "fill_id", 3, 4),
            (self.fill_opacity != 1., "fill_opacity", 5, 4),
            (self.fill_vertex != Vec4::ZERO, "fill_color", 10, 4),
            (self.softness != 0., "softness", 5, 4),
            (self.points.iter().any(|p| p.radius != 0.01), "radius", 5, 0),
            (self.points.iter().any(|p| p.opacity != 1.), "opacity", 5, 0),
            (
                self.points.iter().any(|p| p.rotation != 0.),
                "rotation",
                5,
                0,
            ),
            (self.points.iter().any(|p| p.time != 0.), "delta_time", 5, 0),
            (
                self.points.iter().any(|p| p.color != Vec4::ZERO),
                "vertex_color",
                10,
                0,
            ),
            (
                self.points.iter().any(|p| p.miter != 0.),
                "miter_angle",
                5,
                0,
            ),
        ]
        .into_iter()
        .filter_map(|(has, name, ty, domain)| has.then_some((name, (gp::AttrType(ty), domain))))
    }
    pub(in crate::dom) fn write_knots(&self, source: Value<'_>, out: &mut Vec<u8>) {
        if let Spline::Nurbs { order, knots, .. } = &self.spline
            && gp::attr(source, gp::GEOMETRY, "knots_mode").and_then(|a| a.int(self.source_curve))
                == Some(4)
            && let Some(k) = knots.get(..self.count() + order)
        {
            out.extend(k.iter().flat_map(|&x| x.to_le_bytes()));
        }
    }
    pub(in crate::dom) fn write_attr(
        &self,
        a: Option<gp::Attribute<'_>>,
        name: &str,
        kind: gp::AttrType,
        domain: u8,
        out: &mut Vec<u8>,
    ) -> Option<()> {
        let width = kind.size()?;
        if domain == 0 {
            let first=out.len()/width;
            for p in &self.points {
                match name {
                    "position" => {
                        out.extend(p.xyz.to_array().into_iter().flat_map(f32::to_le_bytes))
                    }
                    "radius" => out.extend(p.radius.to_le_bytes()),
                    "opacity" => out.extend(p.opacity.to_le_bytes()),
                    "rotation" => out.extend(p.rotation.to_le_bytes()),
                    "delta_time" => out.extend(p.time.to_le_bytes()),
                    "vertex_color" => {
                        out.extend(p.color.to_array().into_iter().flat_map(f32::to_le_bytes))
                    }
                    "miter_angle" => out.extend(p.miter.to_le_bytes()),
                    "handle_left" | "handle_right" if matches!(self.spline,Spline::Bezier{..}) => {
                        let Spline::Bezier {handles,..}=&self.spline else { unreachable!() };
                        let i=(out.len()/width).wrapping_sub(first);
                        let h=handles[i][usize::from(name=="handle_right")].0;
                        out.extend(h.to_array().into_iter().flat_map(f32::to_le_bytes));
                    },
                    _ => {
                        if let Some(a) = a {
                            p.origin.write(a, out)?;
                        } else {
                            out.resize(out.len() + width, 0);
                        }
                    }
                }
            }
        } else if domain == 4 {
            match name {
                "knots_mode" if !matches!(self.spline, Spline::Nurbs { .. }) => out.push(0),
                "curve_type" => out.push(match self.spline {
                    Spline::Catmull(_) => 0,
                    Spline::Poly => 1,
                    Spline::Bezier { .. } => 2,
                    Spline::Nurbs { .. } => 3,
                }),
                "cyclic" => out.push(u8::from(self.cyclic)),
                "material_index" => out.extend(self.material_index.to_le_bytes()),
                "fill_id" => out.extend(self.fill_id.to_le_bytes()),
                "fill_opacity" => out.extend(self.fill_opacity.to_le_bytes()),
                "fill_color" => out.extend(
                    self.fill_vertex
                        .to_array()
                        .into_iter()
                        .flat_map(f32::to_le_bytes),
                ),
                "softness" => out.extend(self.softness.to_le_bytes()),
                _ => {
                    if let Some(a) = a.filter(|_| self.source_curve != usize::MAX) {
                        out.extend_from_slice(a.element(self.source_curve)?);
                    } else {
                        out.resize(out.len() + width, 0);
                    }
                }
            }
        }
        Some(())
    }
}

pub(in crate::dom) fn drawing<'a>(
    engine: &NativeEngine,
    side: &'a BlendSidecar,
    snapshot: &Snapshot,
    object_old: u64,
    mesh: bool,
    warnings: &mut Vec<String>,
) -> Option<Vec<Drawing<'a>>> {
    layer_drawings(engine,side,snapshot,object_old,mesh,false,false,warnings)
}

pub(in crate::dom) fn layer_drawings<'a>(
    engine: &NativeEngine, side:&'a BlendSidecar, snapshot:&Snapshot,
    object_old:u64,mesh:bool,include_hidden:bool,edit_hints:bool,warnings:&mut Vec<String>,
)->Option<Vec<Drawing<'a>>> {
    let file = side.blend();
    let obj = file.get(object_old)?;
    let data = obj.follow("data")?;
    let root = data.follow("root_group_ptr")?;
    let root_record = snapshot.root_record();
    let frame = root_record.frame;
    let model = entity_matrix(side, snapshot, object_old)?;
    let driver = |old| entity_matrix(side, snapshot, old);
    let outline_view = engine.active_scene().ok().and_then(|h| engine.value(h).ok())
        .and_then(|scene| driver(scene.ptr("camera")))
        .map(|camera| camera.inverse()).filter(|m| m.is_finite());
    let inv = model.inverse();
    let dir = engine.doc.path.parent().unwrap_or_else(|| std::path::Path::new("."));
    let mut poses = deform::PoseCache::new(file, dir, frame as f32 + root_record.subframe);
    let mods = obj
        .list("modifiers")
        .filter(|m| m.int("modifier.mode") & 1 != 0)
        .take(gp::MAX_RECORDS)
        .collect::<Vec<_>>();
    let material_ids = crate::dom::shader_slots::object_materials_value(file, obj);
    let mats = material_ids.iter()
        .map(|&o| file.get(o).and_then(|m| m.follow("gp_style")))
        .collect::<Vec<_>>();
    let mut output = Vec::new();
    for (index, layer) in gp::nodes(root)
        .into_iter()
        .filter(|l| l.ty() == gp::LAYER)
        .enumerate()
    {
        let mut parent = Some(layer);
        for _ in 0..gp::MAX_RECORDS {
            let Some(node) = parent else { break };
            if node.int("base.flag") & 1 != 0 {
                break;
            }
            parent = node.follow("base.parent");
        }
        if !include_hidden && parent.is_some() {
            continue;
        }
        let timeline = time::frame_at(
            layer,
            data,
            index,
            &mods,
            engine.value(engine.active_scene().ok()?).ok()?,
            frame,
            |m, detail| modifier_warning(warnings, obj, m, detail),
        );
        let raw = timeline
            .finish()
            .key
            .and_then(|k| gp::drawing_at(data, k.index))
            .filter(|d| d.ty() == gp::DRAWING);
        let source = raw.unwrap_or(data);
        let groups = source
            .list("geometry.vertex_group_names")
            .take(gp::MAX_RECORDS)
            .map(|g| g.string("name"))
            .collect::<Vec<_>>();
        let weight_layer = match raw.map(gp::deform_layer).transpose() {
            Ok(layer) => layer.flatten(),
            Err(error) => {
                super::push_warning(warnings, obj, error);
                return None;
            }
        };
        let mut curves = if let Some(source) = raw {
            let mut curves = strokes(source, weight_layer, groups.len())?.curves;
            let mut index = 0;
            for curve in &mut curves {
                curve.set_material(curve.material_index, &mats, &[]);
                for point in &mut curve.points {
                    point.origin = Origin::One([(index, 1.)]);
                    index += 1;
                }
            }
            curves
        } else {
            Vec::new()
        };
        let tint=Vec4::from_array(gp::attr(data,gp::LAYER_ATTRIBUTES,"tint_color").and_then(|a|a.float(index)).unwrap_or([0.;4]));
        let radius=gp::attr(data,gp::LAYER_ATTRIBUTES,"radius_offset").and_then(|a|a.float::<1>(index)).map_or(0.,|a|a[0]);
        if radius!=0. || tint.w!=0. {
            for curve in &mut curves {
                curve.fill_vertex=curve.fill_vertex*(1.-tint.w)+tint*tint.w;
                for point in &mut curve.points {
                    point.radius+=radius;
                    point.color=point.color*(1.-tint.w)+tint*tint.w;
                }
            }
        }
        let mut group_names = groups.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let mut lineart = HashMap::new();
        if mods.iter().any(|m| {
            m.ty() == lineart::MODIFIER && m.string("target_layer") == layer.string("base.name")
        }) {
            lineart = lineart::layer_strokes(
                engine,
                snapshot,
                side,
                obj,
                layer,
                &mods,
                model,
                engine.grease_pencil_render_size().ok()?,
                &mut group_names,
                &material_ids,
                &mats,
                &[],
                warnings,
            );
        }
        if curves.is_empty() && lineart.values().all(Vec::is_empty) && !(include_hidden && raw.is_some()) {
            continue;
        }
        let groups = group_names.iter().map(String::as_str).collect::<Vec<_>>();
        // Blender turns Beziers into polyline control geometry before deformers
        // that would otherwise invalidate the tangent handles.
        let first_deformer=mods.iter().find(|&&m|modifiers::changes_control_points(m,layer,data,index));
        let use_edit_controls=edit_hints && first_deformer.is_some_and(|m|m.ty()=="GreasePencilArmatureModifierData");
        if first_deformer.is_some() && !use_edit_controls {
            for s in &mut curves {
                if matches!(s.spline, Spline::Bezier { .. }) {
                    evaluated_polyline(s);
                }
            }
        }
        let outline_view = outline_view.filter(|_| mods.iter().any(|m|
            m.ty() == "GreasePencilOutlineModifierData" && modifiers::allow_layer(*m, layer, data, index)));
        let layer_transform = (mesh || outline_view.is_some()).then(|| {
            let parent = layer.ptr("parent");
            driver(parent).map_or(Mat4::IDENTITY, |w| {
                inv * w
                    * poses.bone(parent, layer.string("parsubstr")).unwrap_or(Mat4::IDENTITY)
                    * Mat4::from_cols_array(&layer.floats("parentinv"))
            }) * record_transform(layer, "translation", "rotation", "scale")
        });
        let original_count=timeline.original.key.and_then(|k|gp::drawing_at(data,k.index))
            .and_then(gp::counts).map_or(0,|(points,_)|points);
        let mut hint:Option<Vec<Vec3>>=None;
        modifiers::evaluate(
            &mods,
            layer,
            data,
            index,
            frame,
            &timeline,
            obj,
            model,
            outline_view.zip(layer_transform).map(|(camera, layer)| camera * model * layer),
            driver,
            &mut poses,
            &groups,
            weight_layer.is_some() || !lineart.is_empty() && !groups.is_empty(),
            &material_ids,
            &mats,
            &[],
            &mut lineart,
            &mut curves,
            |strokes,after| {
                if !edit_hints {return;}
                if !after && hint.is_none() {
                    hint=Some(if strokes.iter().map(Stroke::count).sum::<usize>()==original_count {
                        strokes.iter().flat_map(|s|s.points.iter().map(|p|p.xyz)).collect()
                    }else{Vec::new()});
                }else if after && let Some(positions)=&mut hint && !positions.is_empty()
                    && strokes.iter().map(Stroke::count).sum::<usize>()==positions.len() {
                    for (p,q) in positions.iter_mut().zip(strokes.iter().flat_map(|s|&s.points)) {*p=q.xyz;}
                }
            },
            |m, detail| modifier_warning(warnings, obj, m, detail),
        );
        if let Some(to_object) = layer_transform.filter(|_| mesh) {
            if !to_object.is_finite() {
                return None;
            }
            for s in &mut curves {
                for p in &mut s.points {
                    p.xyz = to_object.transform_point3(p.xyz);
                }
                if let Spline::Bezier { handles, .. } = &mut s.spline {
                    for (p, _) in handles.iter_mut().flatten() {
                        *p = to_object.transform_point3(*p);
                    }
                }
                evaluated_polyline(s);
            }
        }
        output.push(Drawing {
            layer,
            source,
            curves,
            groups: group_names,
            edit_hint:hint,
        });
    }
    Some(output)
}
