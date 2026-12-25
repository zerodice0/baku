//! Native authoring of Freestyle's serialized ListBase records.
use crate::dom::{Edit, Handle, Key, Kind, NativeEngine, Result, ShimError};

pub(in crate::dom) const LINESETS: &str = "freestyle_config.linesets";
pub(in crate::dom) const MODULES: &str = "freestyle_config.modules";
pub(in crate::dom) const MODIFIER_LISTS: [&str; 4] = [
    "geometry_modifiers",
    "color_modifiers",
    "alpha_modifiers",
    "thickness_modifiers",
];

const KINDS: &[(&str, &str, i64, &str)] = &[
    ("ALONG_STROKE", "AlongStroke", 1, "Along Stroke"),
    (
        "DISTANCE_FROM_CAMERA",
        "DistanceFromCamera",
        2,
        "Distance from Camera",
    ),
    (
        "DISTANCE_FROM_OBJECT",
        "DistanceFromObject",
        3,
        "Distance from Object",
    ),
    ("MATERIAL", "Material", 4, "Material"),
    ("SAMPLING", "Sampling", 5, "Sampling"),
    ("BEZIER_CURVE", "BezierCurve", 6, "Bézier Curve"),
    (
        "SINUS_DISPLACEMENT",
        "SinusDisplacement",
        7,
        "Sinus Displacement",
    ),
    ("SPATIAL_NOISE", "SpatialNoise", 8, "Spatial Noise"),
    ("PERLIN_NOISE_1D", "PerlinNoise1D", 9, "Perlin Noise 1D"),
    ("PERLIN_NOISE_2D", "PerlinNoise2D", 10, "Perlin Noise 2D"),
    (
        "BACKBONE_STRETCHER",
        "BackboneStretcher",
        11,
        "Backbone Stretcher",
    ),
    ("TIP_REMOVER", "TipRemover", 12, "Tip Remover"),
    ("CALLIGRAPHY", "Calligraphy", 13, "Calligraphy"),
    ("POLYGONIZATION", "Polygonalization", 14, "Polygonization"),
    ("GUIDING_LINES", "GuidingLines", 15, "Guiding Lines"),
    ("BLUEPRINT", "Blueprint", 16, "Blueprint"),
    ("2D_OFFSET", "2DOffset", 17, "2D Offset"),
    ("2D_TRANSFORM", "2DTransform", 18, "2D Transform"),
    ("TANGENT", "Tangent", 19, "Tangent"),
    ("NOISE", "Noise", 20, "Noise"),
    ("CREASE_ANGLE", "CreaseAngle", 21, "Crease Angle"),
    ("SIMPLIFICATION", "Simplification", 22, "Simplification"),
    ("CURVATURE_3D", "Curvature_3D", 23, "Curvature 3D"),
];

pub(super) fn lineart_defaults(e: &mut Edit<'_>, key: Key) -> Result<()> {
    e.int(key, "edge_types", 0x37)?;
    let thickness = if super::has_field(e, "GreasePencilLineartModifierData", "thickness_legacy") {
        "thickness_legacy"
    } else {
        "thickness"
    };
    e.int(key, thickness, 25)?;
    e.int(
        key,
        "calculation_flags",
        (1 << 2) | (1 << 4) | (1 << 8) | (1 << 16) | (1 << 18),
    )?;
    for (field, value) in [
        ("overscan", 0.1),
        ("shadow_camera_size", 200.),
        ("shadow_camera_near", 0.1),
        ("shadow_camera_far", 200.),
        ("opacity", 1.),
        ("radius", 0.0025),
        ("crease_threshold", 140f32.to_radians()),
        ("chaining_image_threshold", 0.001),
        ("stroke_depth_offset", 0.05),
    ] {
        e.floats(key, field, &[value])?;
    }
    Ok(())
}

pub(in crate::dom) fn color_ramp_field(v: ba_blend::Value<'_>) -> Result<&'static str> {
    if v.ty() == "bNode"
        && matches!(
            v.string("idname"),
            "ShaderNodeValToRGB" | "TextureNodeValToRGB"
        )
    {
        Ok("storage")
    } else if v.ty() == "Tex" {
        Ok("coba")
    } else if v.ty() == "MaterialGPencilStyle" {
        Ok("gradient")
    } else if v.ty().starts_with("LineStyleColorModifier_") && v.field("color_ramp").is_some() {
        Ok("color_ramp")
    } else {
        Err(ShimError::invalid(
            "expected a color-ramp node, texture or Freestyle color modifier",
        ))
    }
}

pub(in crate::dom) fn curve_mapping_field(v: ba_blend::Value<'_>) -> &'static str {
    if v.ty().starts_with("LineStyle") && v.field("curve").is_some() {
        "curve"
    } else {
        "storage"
    }
}

pub(in crate::dom) fn modifier_type(n: i64) -> Option<&'static str> {
    KINDS.iter().find(|item| item.2 == n).map(|item| item.0)
}

pub(in crate::dom) fn style_defaults(e: &mut Edit<'_>, style: Key) -> Result<()> {
    for (field, n) in [
        ("thickness_position", 1),
        ("flag", 10242),
        ("caps", 1),
        ("chaining", 1),
        ("rounds", 3),
        ("chain_count", 10),
        ("sort_key", 1),
        ("integration_type", 1),
        ("panel", 1),
    ] {
        e.int(style, field, n)?;
    }
    for (field, x) in [
        ("alpha", 1.),
        ("thickness", 3.),
        ("thickness_ratio", 0.5),
        ("split_length", 100.),
        ("max_length", 10000.),
        ("texstep", 1.),
    ] {
        e.floats(style, field, &[x])?;
    }
    let sampling = e.add(style.old, "LineStyleGeometryModifier_Sampling", 1)?;
    e.string(sampling, "modifier.name", "Sampling")?;
    e.int(sampling, "modifier.type", 5)?;
    e.int(sampling, "modifier.flags", 3)?;
    e.floats(sampling, "modifier.influence", &[1.])?;
    e.floats(sampling, "sampling", &[10.])?;
    e.push(style, "geometry_modifiers", sampling)?;
    Ok(())
}

fn add_style(e: &mut Edit<'_>, name: &str) -> Result<Key> {
    let name = crate::dom::unique_name(e.file, Kind::LineStyle, name)?;
    let key = e.add_id(Kind::LineStyle, &name)?;
    style_defaults(e, key)?;
    Ok(key)
}

fn style_members(e: &Edit<'_>, layer: Key, list: &str) -> Result<Vec<Key>> {
    Ok(e.value(layer)?
        .list(list)
        .map(|v| Key::data(layer.owner, v.old()))
        .collect())
}

fn set_active(e: &mut Edit<'_>, members: &[Key], active: Option<Key>) -> Result<()> {
    for &item in members {
        let flags = e.value(item)?.int("flags");
        let next = (flags & !1) | i64::from(Some(item) == active);
        if next != flags {
            e.int(item, "flags", next)?;
        }
    }
    Ok(())
}

fn add_lineset(e: &mut Edit<'_>, layer: Key, name: &str) -> Result<Key> {
    let v = e.value(layer)?;
    if v.ty() != "ViewLayer" {
        return Err(ShimError::value("expected a view layer"));
    }
    let names: Vec<_> = v
        .list(LINESETS)
        .map(|item| item.string("name").to_owned())
        .collect();
    let name = super::unique_child_name(if name.is_empty() { "LineSet" } else { name }, 63, &names);
    let members = style_members(e, layer, LINESETS)?;
    let item = e.add(layer.owner, "FreestyleLineSet", 1)?;
    let style = add_style(e, "LineStyle")?;
    e.string(item, "name", &name)?;
    for (property, value) in [
        ("flags", 3),
        ("selection", 11),
        ("qi", 1),
        ("qi_end", 100),
        ("edge_types", 7),
    ] {
        e.int(item, property, value)?;
    }
    e.ptr(item, "linestyle", style.old)?;
    e.int(style, "id.us", 1)?;
    set_active(e, &members, None)?;
    e.push(layer, LINESETS, item)?;
    Ok(item)
}

pub(in crate::dom) fn init_config(e: &mut Edit<'_>, layer: Key) -> Result<()> {
    if super::has_field(e, "ViewLayer", "freestyle_config.mode") {
        e.int(layer, "freestyle_config.mode", 2)?;
        e.floats(layer, "freestyle_config.sphere_radius", &[0.1])?;
        e.floats(
            layer,
            "freestyle_config.crease_angle",
            &[134.43f32.to_radians()],
        )?;
    }
    Ok(())
}

fn add_modifier(e: &mut Edit<'_>, style: Key, list: &str, name: &str, kind: &str) -> Result<Key> {
    let style_v = e.value(style)?;
    let Some((_, spelling, n, default_name)) = KINDS.iter().find(|entry| entry.0 == kind).copied()
    else {
        return Err(ShimError::value(format!(
            "unknown Freestyle modifier type {kind}"
        )));
    };
    let (class, allowed) = match list {
        "geometry_modifiers" => ("Geometry", matches!(n, 5..=12 | 14..=18 | 22)),
        "color_modifiers" => ("Color", matches!(n, 1..=4 | 19..=21 | 23)),
        "alpha_modifiers" => ("Alpha", matches!(n, 1..=4 | 19..=21 | 23)),
        "thickness_modifiers" => ("Thickness", matches!(n, 1..=4 | 13 | 19..=21 | 23)),
        _ => return Err(ShimError::value("not a Freestyle modifier collection")),
    };
    if style_v.ty() != "FreestyleLineStyle" || !allowed {
        return Err(ShimError::value(format!(
            "{kind} is not a {class} modifier"
        )));
    }
    let names: Vec<_> = style_v
        .list(list)
        .map(|v| v.string("modifier.name").to_owned())
        .collect();
    let name = super::unique_child_name(
        if name.is_empty() { default_name } else { name },
        63,
        &names,
    );
    let sdna = format!("LineStyle{class}Modifier_{spelling}");
    let item = e.add(style.old, &sdna, 1)?;
    e.string(item, "modifier.name", &name)?;
    e.int(item, "modifier.type", n)?;
    e.int(item, "modifier.flags", 3)?;
    e.floats(item, "modifier.influence", &[1.])?;
    if super::has_field(e, &sdna, "color_ramp") {
        let ramp = e.add(style.old, "ColorBand", 1)?;
        e.int(ramp, "tot", 2)?;
        let dna = e.file.dna();
        let layout = dna
            .find("CBData")
            .ok_or_else(|| ShimError::missing("CBData"))?;
        let stride = dna
            .structure(layout)
            .ok_or_else(|| ShimError::missing("CBData size"))?
            .size;
        let fields = ["a", "r", "g", "b", "pos"].map(|f| dna.field(layout, f).map(|f| f.offset));
        let [Some(alpha), Some(r), Some(g), Some(b), Some(pos)] = fields else {
            return Err(ShimError::missing("CBData fields"));
        };
        let unit = match e.file.header().endian {
            ba_blend::Endian::Little => 1f32.to_le_bytes(),
            ba_blend::Endian::Big => 1f32.to_be_bytes(),
        };
        let bytes = e.field(ramp, "data")?;
        for offset in [
            alpha,
            stride + r,
            stride + g,
            stride + b,
            stride + alpha,
            stride + pos,
        ] {
            bytes
                .get_mut(offset..offset + 4)
                .ok_or_else(|| ShimError::invalid("invalid CBData layout"))?
                .copy_from_slice(&unit);
        }
        e.ptr(item, "color_ramp", ramp.old)?;
    }
    if super::has_field(e, &sdna, "curve") {
        super::modifiers::init_falloff_curve(e, item, &sdna, "curve")?;
    }
    let floats: &[(&str, f32)] = match n {
        2 | 3 => &[(
            "range_max",
            if class == "Thickness" { 1000. } else { 10000. },
        )],
        5 => &[("sampling", 10.)],
        6 | 14 => &[("error", 10.)],
        7 => &[("wavelength", 20.), ("amplitude", 5.)],
        8 => &[("amplitude", 5.), ("scale", 20.)],
        9 | 10 => &[
            ("frequency", 10.),
            ("amplitude", 10.),
            ("angle", std::f32::consts::FRAC_PI_4),
        ],
        11 | 16 => &[("backbone_length", 10.)],
        12 => &[("tip_length", 10.)],
        13 => &[("orientation", std::f32::consts::FRAC_PI_3)],
        18 => &[("scale_x", 1.), ("scale_y", 1.), ("pivot_u", 0.5)],
        20 => &[("amplitude", 10.), ("period", 10.)],
        21 => &[("max_angle", std::f32::consts::PI)],
        22 => &[("tolerance", 0.1)],
        23 => &[("max_curvature", 0.5)],
        _ => &[],
    };
    for (field, x) in floats {
        e.floats(item, field, &[*x])?;
    }
    let ints: &[(&str, i64)] = match n {
        4 => &[("mat_attr", if class == "Alpha" { 15 } else { 11 })],
        8 => &[("octaves", 4), ("flags", 3)],
        9 | 10 => &[("octaves", 4)],
        16 => &[
            ("flags", 1),
            ("rounds", 1),
            ("random_radius", 3),
            ("random_center", 5),
            ("random_backbone", 5),
        ],
        18 => &[("pivot", 1)],
        20 if class == "Thickness" => &[("seed", 512), ("flags", 1)],
        20 => &[("seed", 512)],
        _ => &[],
    };
    for (field, x) in ints {
        e.int(item, field, *x)?;
    }
    if class == "Thickness" {
        if matches!(n, 1..=4) {
            e.floats(item, "value_max", &[1.])?;
        }
        if matches!(n, 13 | 19 | 21 | 23) {
            e.floats(item, "min_thickness", &[1.])?;
            e.floats(item, "max_thickness", &[10.])?;
        }
    }
    e.push(style, list, item)?;
    Ok(item)
}

const COPIED_FIELDS: [&str; 7] = [
    "flags",
    "selection",
    "qi",
    "qi_start",
    "qi_end",
    "edge_types",
    "exclude_edge_types",
];
pub(in crate::dom) struct LineSetClipboard {
    name: String,
    values: [i64; 7],
    style: Option<Handle>,
    collection: Option<Handle>,
}

impl NativeEngine {
    pub fn new_freestyle_lineset(&mut self, layer: Handle, name: &str) -> Result<Handle> {
        self.writable(layer)?;
        let key = self.edit(|e| add_lineset(e, layer.key, name))?;
        self.refresh_compositor_render_layers()?;
        self.handle(key)
    }

    pub fn new_freestyle_module(&mut self, layer: Handle) -> Result<Handle> {
        self.writable(layer)?;
        let key = self.edit(|e| {
            let item = e.add(layer.owner(), "FreestyleModuleConfig", 1)?;
            e.int(item, "is_displayed", 1)?;
            e.push(layer.key, MODULES, item)?;
            Ok(item)
        })?;
        self.handle(key)
    }

    pub fn new_freestyle_modifier(
        &mut self,
        style: Handle,
        list: &str,
        name: &str,
        kind: &str,
    ) -> Result<Handle> {
        self.writable(style)?;
        let key = self.edit(|e| add_modifier(e, style.key, list, name, kind))?;
        self.handle(key)
    }

    pub fn remove_freestyle_item(
        &mut self,
        parent: Handle,
        collection: &str,
        item: Handle,
    ) -> Result<()> {
        self.writable(parent)?;
        if !self.collection_items(parent, collection)?.contains(&item) {
            return Err(ShimError::value(
                "not a member of this Freestyle collection",
            ));
        }
        let list = match collection {
            "freestyle_settings.linesets" => LINESETS,
            "freestyle_settings.modules" => MODULES,
            _ => collection,
        };
        self.edit(|e| {
            let record = e.value(item.key)?;
            if list == LINESETS {
                for field in ["linestyle", "group"] {
                    let key = Key::id(record.ptr(field));
                    if let Ok(value) = e.value(key) {
                        e.int(key, "id.us", (value.int("id.us") - 1).max(0))?;
                    }
                }
            }
            e.unlink(parent.key, list, item.key)?;
            e.delete(item.key)?;
            if list == LINESETS {
                let mut members = style_members(e, parent.key, list)?;
                members.retain(|key| *key != item.key);
                set_active(e, &members, members.first().copied())?;
            }
            Ok(())
        })
    }

    pub fn move_freestyle_item(
        &mut self,
        parent: Handle,
        collection: &str,
        item: Handle,
        step: i32,
    ) -> Result<bool> {
        self.writable(parent)?;
        let members = self.collection_items(parent, collection)?;
        let from = members
            .iter()
            .position(|h| *h == item)
            .ok_or_else(|| ShimError::value("not a member of this Freestyle collection"))?;
        let Some(to) = from
            .checked_add_signed(step as isize)
            .filter(|&i| i < members.len())
        else {
            return Ok(false);
        };
        let list = match collection {
            "freestyle_settings.linesets" => LINESETS,
            "freestyle_settings.modules" => MODULES,
            _ => collection,
        };
        self.edit(|e| {
            for h in &members {
                e.unlink(parent.key, list, h.key)?;
            }
            let mut keys = members.into_iter().map(|h| h.key).collect::<Vec<_>>();
            let moved = keys.remove(from);
            keys.insert(to, moved);
            for key in keys {
                e.push(parent.key, list, key)?;
            }
            Ok(())
        })?;
        Ok(true)
    }

    pub fn copy_freestyle_modifier(
        &mut self,
        style: Handle,
        list: &str,
        item: Handle,
    ) -> Result<Handle> {
        self.writable(style)?;
        if !MODIFIER_LISTS.contains(&list) || !self.collection_items(style, list)?.contains(&item) {
            return Err(ShimError::value(
                "not a member of this Freestyle modifier collection",
            ));
        }
        self.transaction(|engine| {
            let source = engine.value(item)?;
            let name = source.string("modifier.name").to_owned();
            let kind = modifier_type(source.int("modifier.type"))
                .ok_or_else(|| ShimError::unsupported("unknown Freestyle modifier"))?;
            let made = engine.new_freestyle_modifier(style, list, &name, kind)?;
            engine.edit(|e| {
                let src = e.value(item.key)?;
                let bytes = src.bytes().to_vec();
                let color = src.follow("color_ramp").map(|v| v.bytes().to_vec());
                let curve = src.follow("curve").map(|v| {
                    let n = v.int("cm.totpoint").clamp(0, 4096) as usize;
                    (
                        v.bytes().to_vec(),
                        v.array("cm.curve")
                            .take(n)
                            .flat_map(|p| p.bytes().iter().copied())
                            .collect::<Vec<_>>(),
                        n,
                    )
                });
                let dst = e.value(made.key)?;
                let name = dst.string("modifier.name").to_owned();
                let [next, prev, color_old, curve_old] =
                    ["modifier.next", "modifier.prev", "color_ramp", "curve"].map(|p| dst.ptr(p));
                let points_old = e
                    .value(Key::data(style.old(), curve_old))
                    .ok()
                    .map_or(0, |v| v.ptr("cm.curve"));
                e.bytes_mut(made.key)?.copy_from_slice(&bytes);
                e.string(made.key, "modifier.name", &name)?;
                e.ptr(made.key, "modifier.next", next)?;
                e.ptr(made.key, "modifier.prev", prev)?;
                if let Some(color) = color {
                    e.bytes_mut(Key::data(style.old(), color_old))?
                        .copy_from_slice(&color);
                    e.ptr(made.key, "color_ramp", color_old)?;
                }
                if let Some((curve, points, n)) = curve {
                    let mapping = Key::data(style.old(), curve_old);
                    let new_points = e.add(style.old(), "CurveMapPoint", n)?;
                    if e.bytes_mut(new_points)?.len() != points.len() {
                        return Err(ShimError::invalid("invalid Freestyle curve points"));
                    }
                    e.bytes_mut(new_points)?.copy_from_slice(&points);
                    e.bytes_mut(mapping)?.copy_from_slice(&curve);
                    e.ptr(mapping, "cm.curve", new_points.old)?;
                    e.ptr(mapping, "cm.table", 0)?;
                    e.delete(Key::data(style.old(), points_old))?;
                    e.ptr(made.key, "curve", curve_old)?;
                }
                Ok(())
            })?;
            Ok(made)
        })
    }

    pub fn copy_freestyle_lineset(&mut self, item: Handle) -> Result<()> {
        let value = self.value(item)?;
        if value.ty() != "FreestyleLineSet" {
            return Err(ShimError::value("expected a Freestyle line set"));
        }
        self.freestyle_clipboard = Some(std::sync::Arc::new(LineSetClipboard {
            name: value.string("name").into(),
            values: COPIED_FIELDS.map(|field| value.int(field)),
            style: self.ptr(item, "linestyle")?,
            collection: self.ptr(item, "collection")?,
        }));
        Ok(())
    }

    pub fn paste_freestyle_lineset(&mut self, layer: Handle, item: Handle) -> Result<()> {
        self.writable(layer)?;
        self.writable(item)?;
        let Some(copy) = self.freestyle_clipboard.clone() else {
            return Ok(());
        };
        let style = copy.style.filter(|h| self.value(*h).is_ok());
        let collection = copy.collection.filter(|h| self.value(*h).is_ok());
        let names = self
            .value(layer)?
            .list(LINESETS)
            .filter(|value| value.old() != item.old())
            .map(|v| v.string("name").to_owned())
            .collect::<Vec<_>>();
        let name = super::unique_child_name(&copy.name, 63, &names);
        self.transaction(|engine| {
            engine.set_ptr(item, "linestyle", style)?;
            engine.set_ptr(item, "collection", collection)?;
            engine.edit(|e| {
                e.string(item.key, "name", &name)?;
                for (field, value) in COPIED_FIELDS.into_iter().zip(copy.values) {
                    e.int(
                        item.key,
                        field,
                        if field == "flags" { value | 1 } else { value },
                    )?;
                }
                Ok(())
            })
        })
    }

    pub fn freestyle_active_index(&self, layer: Handle) -> Result<i32> {
        Ok(self
            .value(layer)?
            .list(LINESETS)
            .position(|v| v.int("flags") & 1 != 0)
            .map_or(-1, |n| n as i32))
    }

    pub fn set_freestyle_active_index(&mut self, layer: Handle, index: i32) -> Result<()> {
        self.writable(layer)?;
        self.edit(|e| {
            let members = style_members(e, layer.key, LINESETS)?;
            let active = usize::try_from(index)
                .ok()
                .and_then(|i| members.get(i))
                .copied();
            set_active(e, &members, active)
        })
    }

    pub(in crate::dom) fn set_freestyle_pass_flag(
        &mut self,
        layer: Handle,
        path: &str,
        enabled: bool,
    ) -> Result<()> {
        let (field, bit) = if path == "use_freestyle" {
            ("flag", 4)
        } else {
            ("freestyle_config.flags", 128)
        };
        let flags = self.value(layer)?.int(field);
        self.edit(|e| {
            e.int(
                layer.key,
                field,
                (flags & !bit) | if enabled { bit } else { 0 },
            )
        })?;
        self.refresh_compositor_render_layers()
    }

    pub(in crate::dom) fn set_scene_freestyle(
        &mut self,
        scene: Handle,
        enabled: bool,
    ) -> Result<()> {
        self.transaction(|engine| {
            engine.edit(|e| {
                let mode = e.value(scene.key)?.int("r.mode");
                e.int(
                    scene.key,
                    "r.mode",
                    (mode & !(1 << 25)) | if enabled { 1 << 25 } else { 0 },
                )?;
                if enabled && e.value(scene.key)?.int("r.line_thickness_mode") == 0 {
                    e.int(scene.key, "r.line_thickness_mode", 1)?;
                    e.floats(scene.key, "r.unit_line_thickness", &[1.])?;
                }
                Ok(())
            })?;
            if enabled {
                for layer in engine.collection_items(scene, "view_layers")? {
                    engine.edit(|e| {
                        let v = e.value(layer.key)?;
                        if v.int("freestyle_config.mode") == 0 {
                            init_config(e, layer.key)?;
                        }
                        if v.list(LINESETS).next().is_none() {
                            add_lineset(e, layer.key, "LineSet")?;
                        }
                        Ok(())
                    })?;
                }
            }
            engine.refresh_compositor_render_layers()
        })
    }
}
