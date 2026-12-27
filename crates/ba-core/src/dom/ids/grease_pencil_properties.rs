use super::*;

#[derive(Clone, Copy)]
pub(super) enum Property {
    Float(&'static str),
    Factor(&'static str),
    Vec(&'static str, usize),
    IntPair(&'static str),
    VectorElement(&'static str, usize),
    Int(&'static str),
    Enum(&'static str, &'static [&'static str]),
    Bit(&'static str, i64, bool),
    Text(&'static str),
}
fn property(ty: &str, name: &str) -> Option<Property> {
    use Property::*;
    let result = match ty {
        ID => match name {
            "stroke_depth_order" => Enum("flag", &["2D", "", "", "", "3D"]),
            _ => return None,
        },
        gp::LAYER | gp::GROUP => match name {
            "name" => Text("base.name"),
            "hide" => Bit("base.flag", 1, false),
            "lock" => Bit("base.flag", 2, false),
            "select" => Bit("base.flag", 4, false),
            "use_onion_skinning" => Bit("base.flag", 32, true),
            "use_masks" => Bit("base.flag", 128, true),
            "use_lights" => Bit("base.flag", 16, false),
            "is_expanded" => Bit("base.flag", 64, false),
            "color_tag" if ty == gp::GROUP => Enum(
                "color_tag",
                &[
                    "NONE", "COLOR1", "COLOR2", "COLOR3", "COLOR4", "COLOR5", "COLOR6", "COLOR7",
                    "COLOR8",
                ],
            ),
            "channel_color" => Vec("base.color", 3),
            "opacity" => Factor("opacity"),
            "blend_mode" => Enum("blend_mode", BLEND),
            "translation" => Vec("translation", 3),
            "rotation" => Vec("rotation", 3),
            "scale" => Vec("scale", 3),
            "viewlayer_render" => Text("viewlayername"),
            "use_viewlayer_masks" => Bit("base.flag", 256, true),
            "parent_bone" => Text("parsubstr"),
            "active_mask_index" => Int("active_mask_index"),
            _ => return None,
        },
        gp::MASK => match name {
            "name" => Text("layer_name"),
            "hide" => Bit("flag", 1, false),
            "invert" => Bit("flag", 2, false),
            _ => return None,
        },
        STYLE => match name {
            "color" => Vec("stroke_rgba", 4),
            "fill_color" => Vec("fill_rgba", 4),
            "mix_color" => Vec("mix_rgba", 4),
            "mode" => Enum("mode", &["LINE", "DOTS", "BOX"]),
            "stroke_style" => Enum("stroke_style", &["SOLID", "TEXTURE"]),
            "use_randomization" => Bit("flag", 32768, false),
            "random_size_factor" => Factor("random_size_factor"),
            "random_strength_factor" => Factor("random_strength_factor"),
            "random_rotation_factor" => Factor("random_rotation_factor"),
            "random_hue_factor" => Factor("random_hue_factor"),
            "random_saturation_factor" => Factor("random_saturation_factor"),
            "random_value_factor" => Factor("random_value_factor"),
            "random_noise_scale" => Float("random_noise_scale"),
            "fill_style" => Enum("fill_style", &["SOLID", "GRADIENT", "", "TEXTURE"]),
            "alignment_mode" => Enum("alignment_mode", &["PATH", "OBJECT", "FIXED"]),
            "gradient_type" => Enum("gradient_type", &["LINEAR", "RADIAL"]),
            "placement_mode" => Enum("placement_mode", &["COUNT", "RADIUS", "DENSITY"]),
            "placement_count" => Int("placement_count"),
            "placement_radius_spacing" => Float("placement_radius_spacing"),
            "placement_density" => Float("placement_density"),
            "texture_scale" => Vec("texture_scale", 2),
            "texture_offset" => Vec("texture_offset", 2),
            "texture_angle" => Float("texture_angle"),
            "pixel_size" => Float("texture_pixsize"),
            "alignment_rotation" => Float("alignment_rotation"),
            "mix_factor" => Factor("mix_factor"),
            "mix_stroke_factor" => Factor("mix_stroke_factor"),
            "pass_index" => Int("index"),
            "hide" => Bit("flag", 2, false),
            "lock" => Bit("flag", 4, false),
            "show_stroke" => Bit("flag", 256, false),
            "show_fill" => Bit("flag", 512, false),
            "use_stroke_holdout" => Bit("flag", 8192, false),
            "use_fill_holdout" => Bit("flag", 16384, false),
            _ => return None,
        },
        _ => return super::effects::property(ty, name),
    };
    Some(result)
}
fn layer_index(id: Value<'_>, handle: Handle) -> Result<(usize, usize)> {
    let order = layer_order(root(id)?);
    Ok((
        order
            .iter()
            .position(|&x| x == handle.old())
            .ok_or_else(|| ShimError::removed("Grease Pencil layer"))?,
        order.len(),
    ))
}
fn style_or_node_pointer(ty: &str, name: &str) -> Option<(&'static str, bool, &'static str)> {
    match (ty, name) {
        ("Material", "grease_pencil") => Some(("gp_style", false, STYLE)),
        (STYLE, "stroke_image") => Some(("sima", true, "Image")),
        (STYLE, "fill_image") => Some(("ima", true, "Image")),
        ("ShadowShaderFxData" | "SwirlShaderFxData", "object") => Some(("object", true, "Object")),
        (gp::LAYER, "parent") => Some(("parent", true, "Object")),
        (gp::LAYER | gp::GROUP, "parent_group") => Some(("base.parent", false, gp::GROUP)),
        _ => None,
    }
}

impl NativeEngine {
    pub fn gp_get(&self, h: Handle, name: &str) -> Result<Json> {
        let v = self.value(h)?;
        if v.ty() == gp::LAYER
            && matches!(
                name,
                "tint_color" | "tint_factor" | "pass_index" | "radius_offset"
            )
        {
            let id = self.value(self.gp_id(h)?)?;
            let (i, _) = layer_index(id, h)?;
            let tint = || {
                gp::attr(id, gp::LAYER_ATTRIBUTES, "tint_color")
                    .and_then(|a| a.float::<4>(i))
                    .unwrap_or([0.; 4])
            };
            return Ok(match name {
                "tint_color" => json!(&tint()[..3]),
                "tint_factor" => json!(tint()[3]),
                "radius_offset" => json!(
                    gp::attr(id, gp::LAYER_ATTRIBUTES, name)
                        .and_then(|a| a.float::<1>(i))
                        .unwrap_or([0.])[0]
                ),
                _ => json!(
                    gp::attr(id, gp::LAYER_ATTRIBUTES, name)
                        .and_then(|a| a.int(i))
                        .unwrap_or(0)
                ),
            });
        }
        if v.ty() == STYLE && matches!(name, "is_stroke_visible" | "is_fill_visible") {
            let stroke = name == "is_stroke_visible";
            return Ok(json!(
                v.floats::<4>(if stroke { "stroke_rgba" } else { "fill_rgba" })[3] > 0.
            ));
        }
        let prop = property(v.ty(), name).ok_or_else(|| ShimError::missing(name))?;
        use Property::*;
        Ok(match prop {
            Float(f) | Factor(f) => json!(v.float(f)),
            Vec(f, n) => json!(&v.floats::<4>(f)[..n]),
            IntPair(f) => {
                json!([0, 1].map(|i| v.field(f).and_then(|a| a.at(i)).map_or(0, |a| a.int(""))))
            }
            VectorElement(f, i) => json!(v.floats::<4>(f)[i]),
            Text(f) => json!(v.string(f)),
            Int(f) => json!(v.int(f)),
            Enum(f, names) => enum_out(
                if f == "color_tag" {
                    v.int(f) + 1
                } else {
                    v.int(f) & if name == "stroke_depth_order" { 4 } else { -1 }
                },
                names,
            ),
            Bit(f, mask, invert) => json!(((v.int(f) & mask) != 0) ^ invert),
        })
    }
    pub fn gp_set(&mut self, h: Handle, name: &str, val: &Json) -> Result<()> {
        self.writable(h)?;
        let v = self.value(h)?;
        if v.ty() == gp::LAYER
            && matches!(
                name,
                "tint_color" | "tint_factor" | "pass_index" | "radius_offset"
            )
        {
            let id = self.gp_id(h)?;
            let idv = self.value(id)?;
            let (i, n) = layer_index(idv, h)?;
            let (name, kind, value) = if matches!(name, "tint_color" | "tint_factor") {
                let mut rgba = gp::attr(idv, gp::LAYER_ATTRIBUTES, "tint_color")
                    .and_then(|a| a.float::<4>(i))
                    .unwrap_or([0.; 4]);
                if name == "tint_factor" {
                    rgba[3] = float_in(val)?.clamp(0., 1.);
                } else {
                    for (x, y) in rgba.iter_mut().zip(vec_in(val, 3)?) {
                        *x = y.clamp(0., 1.);
                    }
                }
                ("tint_color", AttrType(10), json!(rgba))
            } else if name == "radius_offset" {
                (name, AttrType(5), json!(float_in(val)?))
            } else {
                (name, AttrType(3), json!(int_in(val)?.max(0)))
            };
            return self.edit(|e| {
                if gp::attr(e.value(id.key)?, gp::LAYER_ATTRIBUTES, name).is_some() {
                    attrs::set(e, id.key, gp::LAYER_ATTRIBUTES, name, i, n, &value)
                } else {
                    attrs::append_initialized(
                        e,
                        id.key,
                        gp::LAYER_ATTRIBUTES,
                        name,
                        kind,
                        6,
                        n,
                        &attrs::zero(kind),
                        Some((i, &value)),
                    )
                }
            });
        }
        let ty = v.ty();
        let is_style = ty == STYLE;
        let prop = property(ty, name).ok_or_else(|| ShimError::missing(name))?;
        self.edit(|e| {
            use Property::*;
            match prop {
                Float(f) => e.floats(h.key, f, &[float_in(val)?]),
                Factor(f) => e.floats(h.key, f, &[float_in(val)?.clamp(0., 1.)]),
                Vec(f, n) => super::effects::set_vector(e, h.key, f, n, val),
                IntPair(f) => super::effects::set_pair(e, h.key, f, val),
                VectorElement(f, i) => {
                    let mut a = e.value(h.key)?.floats::<4>(f);
                    a[i] = float_in(val)?.clamp(0., 1.);
                    e.floats(h.key, f, &a)
                }
                Int(f) => e.int(h.key, f, int_in(val)?),
                Bit(f, bit, invert) => set_bit(e, h.key, f, bit, bool_in(val)? ^ invert),
                Enum(f, names) => {
                    if f == "shaderfx.type" {
                        return Err(ShimError::read_only(name));
                    }
                    let value = if name == "mode"
                        && f == "mode"
                        && is_style
                        && val.as_str() == Some("SQUARES")
                    {
                        2
                    } else {
                        enum_in(val, names)? as i64
                    };
                    if names[value as usize].is_empty() {
                        return Err(ShimError::value("empty enum value"));
                    }
                    if f == "color_tag" {
                        e.int(h.key, f, value - 1)
                    } else if name == "stroke_depth_order" {
                        set_bit(e, h.key, f, 4, value == 4)
                    } else {
                        e.int(h.key, f, value)
                    }
                }
                Text(f) => {
                    let v = e.value(h.key)?;
                    if f == "shaderfx.name" {
                        super::effects::set_name(e, h.key, str_in(val)?)
                    } else if matches!(v.ty(), gp::LAYER | gp::GROUP) && name == "name" {
                        let r = root(e.value(Key::id(h.owner()))?)?;
                        let next = node_name(r, str_in(val)?, h.old())?;
                        let address = cname(e, h.owner(), &next)?;
                        e.ptr(h.key, f, address)?;
                        let old = v.string("base.name");
                        for layer in gp::nodes(r).into_iter().filter(|v| v.ty() == gp::LAYER) {
                            for mask in layer
                                .list("masks")
                                .take(gp::MAX_RECORDS)
                                .filter(|m| m.string("layer_name") == old)
                            {
                                // Separate string blocks are required; Blender frees each mask name independently.
                                let address = cname(e, h.owner(), &next)?;
                                e.ptr(data_key(h, mask.old()), "layer_name", address)?;
                            }
                        }
                        Ok(())
                    } else if name == "name" && v.ty() == gp::MASK {
                        Err(ShimError::read_only(name))
                    } else {
                        let addr = cname(e, h.owner(), str_in(val)?)?;
                        e.ptr(h.key, f, addr)
                    }
                }
            }
        })
    }
    pub fn gp_ptr_get(&self, h: Handle, name: &str) -> Result<Option<Handle>> {
        let v = self.value(h)?;
        let (path, is_id, _) =
            style_or_node_pointer(v.ty(), name).ok_or_else(|| ShimError::missing(name))?;
        let old = v.ptr(path);
        if old == 0 || name == "parent_group" && root(self.value(self.gp_id(h)?)?)?.old() == old {
            return Ok(None);
        }
        self.handle(if is_id {
            Key::id(old)
        } else {
            data_key(h, old)
        })
        .map(Some)
    }
    pub fn gp_ptr_set(&mut self, h: Handle, name: &str, target: Option<Handle>) -> Result<()> {
        let v = self.value(h)?;
        let (path, is_id, ty) =
            style_or_node_pointer(v.ty(), name).ok_or_else(|| ShimError::missing(name))?;
        if !is_id {
            return Err(ShimError::read_only(name));
        }
        if let Some(t) = target {
            let v = expected(self, t, ty)?;
            if name == "object" && t.old() == h.owner() {
                return Err(ShimError::value(
                    "shader effect cannot target its own object",
                ));
            }
            if name == "parent" && v.ptr("data") == h.owner() {
                return Err(ShimError::value("layer cannot parent to its own object"));
            }
        }
        self.writable(h)?;
        self.edit(|e| {
            e.ptr(h.key, path, target.map_or(0, Handle::old))?;
            if name == "parent" {
                e.floats(h.key, "parentinv", &IDENTITY)?;
            }
            Ok(())
        })
    }
}

fn built_in(domain: u8, prop: &str) -> Option<(&str, AttrType, Json)> {
    let (name, code, default) = match (domain, prop) {
        (0, "position") => (prop, 7, json!([0., 0., 0.])),
        (0, "radius") => (prop, 5, json!(0.01)),
        (0, "opacity") => (prop, 5, json!(1.)),
        (0, "rotation" | "delta_time") => (prop, 5, json!(0.)),
        (0, "vertex_color") => (prop, 10, json!([0., 0., 0., 0.])),
        (4, "cyclic" | "hide_stroke") => (prop, 0, json!(false)),
        (4, "material_index" | "fill_id") => (prop, 3, json!(0)),
        (4, "curve_type" | "start_cap" | "end_cap") => (prop, 1, json!(0)),
        (4, "softness" | "time_start") => (
            if prop == "time_start" {
                "init_time"
            } else {
                prop
            },
            5,
            json!(0.),
        ),
        (4, "aspect_ratio" | "fill_opacity") => (prop, 5, json!(1.)),
        (4, "fill_color") => (prop, 10, json!([0., 0., 0., 0.])),
        (_, "select") => (".selection", 0, json!(true)),
        _ => return None,
    };
    Some((name, AttrType(code), default))
}
fn domain_len(d: Value<'_>, domain: u8) -> Result<usize> {
    let (p, c) = gp::counts(d).ok_or_else(|| ShimError::range("Grease Pencil drawing size"))?;
    match domain {
        0 => Ok(p),
        4 => Ok(c),
        _ => Err(ShimError::value("expected POINT or CURVE domain")),
    }
}

impl NativeEngine {
    pub fn gp_offsets(&self, d: Handle) -> Result<Vec<usize>> {
        gp::offsets(expected(self, d, gp::DRAWING)?)
            .ok_or_else(|| ShimError::range("invalid Grease Pencil stroke offsets"))
    }
    pub fn gp_attribute_list(&self, d: Handle) -> Result<Json> {
        let v = expected(self, d, gp::DRAWING)?;
        Ok(json!(gp::attributes(v,gp::GEOMETRY).filter_map(|a| Some(json!({"name":a.name,"data_type":a.kind.name(),"domain":if a.domain==0 {"POINT"} else {"CURVE"},"length":domain_len(v,a.domain).ok()?}))).collect::<Vec<_>>()))
    }
    pub fn gp_attribute_new(
        &mut self,
        d: Handle,
        name: &str,
        kind: &str,
        domain: &str,
    ) -> Result<String> {
        let v = expected(self, d, gp::DRAWING)?;
        let kind = AttrType::parse(kind)
            .filter(|t| t.size().is_some())
            .ok_or_else(|| {
                ShimError::unsupported(format!("Grease Pencil attribute type {kind}"))
            })?;
        let domain = match domain {
            "POINT" => 0,
            "CURVE" => 4,
            _ => return Err(ShimError::value("expected POINT or CURVE domain")),
        };
        let n = domain_len(v, domain)?;
        let name = if gp::attr(v, gp::GEOMETRY, name).is_none() {
            name.to_owned()
        } else {
            (1..=gp::MAX_RECORDS)
                .map(|i| format!("{name}.{i:03}"))
                .find(|s| gp::attr(v, gp::GEOMETRY, s).is_none())
                .ok_or_else(|| ShimError::range("no free attribute name"))?
        };
        self.writable(d)?;
        self.edit(|e| {
            attrs::append(
                e,
                d.key,
                gp::GEOMETRY,
                &name,
                kind,
                domain,
                n,
                &attrs::zero(kind),
            )
        })?;
        Ok(name)
    }
    pub fn rna_id_geometry_attribute_remove(&mut self, id: Handle, name: &str) -> Result<()> {
        let path = match self.value(id)?.ty() {
            "Curves" => gp::GEOMETRY,
            "PointCloud" | "GreasePencil" => gp::LAYER_ATTRIBUTES,
            _ => return Err(ShimError::rna_type("expected Curves, PointCloud or GreasePencil")),
        };
        if name == "position" && self.value(id)?.ty() != "GreasePencil" {
            return Err(ShimError::read_only("Attribute is required and cannot be removed"));
        }
        self.writable(id)?;
        self.edit(|e| attrs::remove(e, id.key, path, name))
    }

    pub fn gp_attribute_remove(&mut self, d: Handle, name: &str) -> Result<()> {
        expected(self, d, gp::DRAWING)?;
        if name == "position" {
            return Err(ShimError::read_only(name));
        }
        self.writable(d)?;
        self.edit(|e| attrs::remove(e, d.key, gp::GEOMETRY, name))
    }
    pub fn gp_element(
        &self,
        d: Handle,
        domain: Option<u8>,
        prop: &str,
        index: usize,
    ) -> Result<Json> {
        let v = expected(self, d, gp::DRAWING)?;
        let defaults = domain.and_then(|domain| built_in(domain, prop));
        let name = defaults.as_ref().map_or(prop, |(name, _, _)| name);
        let attr = gp::attr(v, gp::GEOMETRY, name);
        let domain = domain
            .or(attr.map(|a| a.domain))
            .ok_or_else(|| ShimError::missing(name))?;
        if index >= domain_len(v, domain)? {
            return Err(ShimError::range("Grease Pencil attribute index"));
        }
        if let Some(a) = attr.filter(|a| a.domain == domain) {
            return attrs::get(a, index);
        }
        if prop == "select" && let Some(a) = attr {
            let (points, curves) = gp::counts(v).ok_or_else(|| ShimError::range("Grease Pencil drawing size"))?;
            let offsets = v.data("geometry.curve_offsets")
                .and_then(|bytes| bytes.get(..4 * (curves + 1)))
                .ok_or_else(|| ShimError::range("invalid Grease Pencil stroke offsets"))?
                .as_chunks::<4>().0;
            let offset = |bytes| v.header().endian.u32(bytes) as usize;
            let selected = if domain == 0 {
                let curve = offsets.partition_point(|&start| offset(start) <= index)
                    .checked_sub(1).filter(|&curve| curve < curves)
                    .ok_or_else(|| ShimError::range("point outside stroke offsets"))?;
                gp_point_selection(Some(a), curve, index)
            } else {
                let start = offset(offsets[index]);
                let end = offset(offsets[index + 1]);
                if start >= end || end > points {
                    return Err(ShimError::range("invalid Grease Pencil stroke offsets"));
                }
                (start..end).any(|point| gp_point_selection(Some(a), index, point))
            };
            return Ok(json!(selected));
        }
        defaults
            .map(|(_, _, value)| value)
            .ok_or_else(|| ShimError::missing(name))
    }
    pub fn gp_set_element(
        &mut self,
        d: Handle,
        domain: Option<u8>,
        prop: &str,
        index: usize,
        value: &Json,
    ) -> Result<()> {
        self.writable(d)?;
        let v = expected(self, d, gp::DRAWING)?;
        let defaults = domain.and_then(|domain| built_in(domain, prop));
        let name = defaults.as_ref().map_or(prop, |(name, _, _)| name);
        let attr = gp::attr(v, gp::GEOMETRY, name);
        let domain = domain
            .or(attr.map(|a| a.domain))
            .ok_or_else(|| ShimError::missing(name))?;
        let n = domain_len(v, domain)?;
        let exists = attr.is_some();
        if attr.is_some_and(|a| a.domain != domain) {
            return Err(ShimError::value("Grease Pencil attribute domain mismatch"));
        }
        self.edit(|e| {
            if exists {
                attrs::set(e, d.key, gp::GEOMETRY, name, index, n, value)
            } else {
                let (name, kind, default) = defaults.ok_or_else(|| ShimError::missing(name))?;
                attrs::append_initialized(
                    e,
                    d.key,
                    gp::GEOMETRY,
                    name,
                    kind,
                    domain,
                    n,
                    &default,
                    Some((index, value)),
                )
            }
        })
    }
    pub fn gp_strokes(
        &mut self,
        d: Handle,
        op: &str,
        sizes: &[usize],
        indices: Option<&[usize]>,
    ) -> Result<()> {
        self.writable(d)?;
        let offsets = self.gp_offsets(d)?;
        let count = offsets.len() - 1;
        let indices = indices.map_or_else(|| (0..count).collect(), <[usize]>::to_vec);
        if indices.iter().any(|&i| i >= count) {
            return Err(ShimError::range("Grease Pencil stroke index"));
        }
        let mut lengths: Vec<_> = offsets.windows(2).map(|o| o[1] - o[0]).collect();
        let mut curves: Vec<_> = (0..count).map(Some).collect();
        match op {
            "add" => {
                lengths.extend_from_slice(sizes);
                curves.resize(lengths.len(), None);
            }
            "remove" => {
                let gone: HashSet<_> = indices.into_iter().collect();
                curves.retain(|i| !gone.contains(&i.unwrap()));
                lengths = curves.iter().map(|idx| lengths[idx.unwrap()]).collect();
            }
            "resize" => {
                if sizes.len() != indices.len() {
                    return Err(ShimError::value(
                        "sizes and indices must have the same length",
                    ));
                }
                for (&i, &n) in indices.iter().zip(sizes) {
                    lengths[i] = n;
                }
            }
            "reorder" => {
                let unique: HashSet<_> = indices.iter().collect();
                if unique.len() != count || indices.len() != count {
                    return Err(ShimError::value("expected a permutation of stroke indices"));
                }
                lengths = indices.iter().map(|&i| lengths[i]).collect();
                curves = indices.into_iter().map(Some).collect();
            }
            _ => return Err(ShimError::value("invalid stroke edit operation")),
        }
        if lengths.len() > gp::MAX_RECORDS || lengths.contains(&0) {
            return Err(ShimError::range("stroke count or size out of range"));
        }
        let mut new = Vec::with_capacity(lengths.len() + 1);
        let mut total = 0usize;
        new.push(0);
        for &n in &lengths {
            total = total
                .checked_add(n)
                .filter(|x| *x <= gp::MAX_POINTS)
                .ok_or_else(|| ShimError::range("too many stroke points"))?;
            new.push(total);
        }
        let mut points = Vec::with_capacity(total);
        for (&curve, &length) in curves.iter().zip(&lengths) {
            let first = points.len();
            if let Some(i) = curve {
                points.extend((offsets[i]..offsets[i + 1]).take(length).map(Some));
            }
            points.resize(first + length, None);
        }
        self.edit(|e| {
            let v = e.value(d.key)?;
            attrs::remap(e, d.key, gp::GEOMETRY, &[(0, &points), (4, &curves)])?;
            if gp::attr(v, gp::GEOMETRY, "position").is_none() && total > 0 {
                attrs::append(
                    e,
                    d.key,
                    gp::GEOMETRY,
                    "position",
                    AttrType(7),
                    0,
                    total,
                    &json!([0, 0, 0]),
                )?;
            }
            if gp::attr(v, gp::GEOMETRY, "curve_type").is_none()
                && !curves.is_empty()
                && op == "add"
            {
                attrs::append(
                    e,
                    d.key,
                    gp::GEOMETRY,
                    "curve_type",
                    AttrType(1),
                    4,
                    curves.len(),
                    &json!(1),
                )?;
                // Unspecified types of pre-existing imported curves are Catmull-Rom.
                if count > 0 {
                    return Err(ShimError::unsupported(
                        "adding strokes to mixed implicit curve types",
                    ));
                }
            }
            write_offsets(e, d.key, &new)
        })
    }
    pub fn gp_set_curve_types(
        &mut self,
        d: Handle,
        ty: &str,
        indices: Option<&[usize]>,
    ) -> Result<()> {
        let kind = enum_in(&json!(ty), CURVE_TYPES)?;
        // Changing the type to/from Bézier or NURBS requires converting its control handles and knots.
        // Do not label unconverted geometry as the requested type.
        if kind > 1 {
            return Err(ShimError::unsupported(format!(
                "Grease Pencil set_types {ty}"
            )));
        }
        let count = self.gp_offsets(d)?.len() - 1;
        let items = indices.map_or_else(|| (0..count).collect(), <[usize]>::to_vec);
        if items.iter().any(|&i| i >= count) {
            return Err(ShimError::range("Grease Pencil stroke index"));
        }
        for i in items {
            self.gp_set_element(d, Some(4), "curve_type", i, &json!(kind))?;
        }
        Ok(())
    }
    pub fn gp_materials(&self, id: Handle) -> Result<Vec<Option<Handle>>> {
        let v = expected(self, id, ID)?;
        Ok(v.pointers("material_array")
            .take(v.int("material_array_size").max(0) as usize)
            .map(|old| self.handle(Key::id(old)).ok())
            .collect())
    }
    pub fn gp_edit_material(
        &mut self,
        id: Handle,
        action: &str,
        material: Option<Handle>,
        index: usize,
    ) -> Result<()> {
        self.writable(id)?;
        let mut materials = self.gp_materials(id)?;
        match action {
            "append" => {
                expected(
                    self,
                    material.ok_or_else(|| ShimError::value("expected material"))?,
                    "Material",
                )?;
                materials.push(material);
            }
            "pop" if index < materials.len() => {
                materials.remove(index);
            }
            "clear" => materials.clear(),
            _ => return Err(ShimError::value("invalid Grease Pencil material edit")),
        }
        self.gp_write_materials(id, &materials)
    }

    /// Install a data-block material table and keep user counts and data-linked slot counts.
    pub(super) fn gp_write_materials(&mut self, id: Handle, materials: &[Option<Handle>]) -> Result<()> {
        if materials.len() > i16::MAX as usize {
            return Err(ShimError::range("too many material slots"));
        }
        let old = self.gp_materials(id)?;
        let addresses: Vec<_> = materials.iter().map(|v| v.map_or(0, Handle::old)).collect();
        self.edit(|e| {
            let new = address_array(e, id.old(), &addresses)?;
            e.ptr(id.key, "material_array", new)?;
            e.int(id.key, "material_array_size", addresses.len() as i64)?;
            let mut delta = std::collections::HashMap::new();
            for mat in old.iter().flatten() {
                *delta.entry(mat.key).or_insert(0) -= 1;
            }
            for mat in materials.iter().flatten() {
                *delta.entry(mat.key).or_insert(0) += 1;
            }
            for (key, delta) in delta {
                if delta != 0 {
                    e.int(key, "id.us", e.value(key)?.int("id.us") + delta)?;
                }
            }
            // Update the count on data-linked objects, while leaving authored object overrides alone.
            for ob in e
                .file
                .ids("OB")
                .filter(|ob| ob.ptr("data") == id.old() && ob.ptr("mat") == 0)
            {
                e.int(Key::id(ob.old()), "totcol", addresses.len() as i64)?;
            }
            Ok(())
        })
    }
}
