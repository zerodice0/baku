use super::properties::Property;
use super::*;

const NAMES: &[&str] = &[
    "",
    "FX_BLUR",
    "FX_FLIP",
    "",
    "FX_PIXEL",
    "FX_SWIRL",
    "FX_WAVE",
    "FX_RIM",
    "FX_COLORIZE",
    "FX_SHADOW",
    "FX_GLOW",
];
const TYPES: &[&str] = &[
    "",
    "BlurShaderFxData",
    "FlipShaderFxData",
    "",
    "PixelShaderFxData",
    "SwirlShaderFxData",
    "WaveShaderFxData",
    "RimShaderFxData",
    "ColorizeShaderFxData",
    "ShadowShaderFxData",
    "GlowShaderFxData",
];
const LIST: &str = "shader_fx";
const NAME: &str = "shaderfx.name";

pub(super) fn property(ty: &str, name: &str) -> Option<Property> {
    use Property::*;
    let id = TYPES.iter().position(|t| *t == ty && !t.is_empty())?;
    Some(match name {
        "name" => Text(NAME),
        "type" => Enum("shaderfx.type", NAMES),
        "show_viewport" => Bit("shaderfx.mode", 1, false),
        "show_render" => Bit("shaderfx.mode", 2, false),
        "show_in_editmode" => Bit("shaderfx.mode", 4, false),
        "show_expanded" => Bit("shaderfx.ui_expand_flag", 1, false),
        _ => match (id, name) {
            (1, "size") => Vec("radius", 2),
            (1 | 7 | 9 | 10, "samples") => Int("samples"),
            (1 | 9 | 10, "rotation") => Float("rotation"),
            (1, "use_dof_mode") => Bit("flag", 1, false),
            (2, "use_flip_x") => Bit("flag", 1, false),
            (2, "use_flip_y") => Bit("flag", 2, false),
            (4, "size") => IntPair("size"),
            (4, "use_antialiasing") => Bit("flag", 1, true),
            (5, "radius") => Int("radius"),
            (5, "angle") => Float("angle"),
            (5, "use_transparent") => Bit("flag", 1, false),
            (6 | 9, "amplitude") => Float("amplitude"),
            (6 | 9, "period") => Float("period"),
            (6 | 9, "phase") => Float("phase"),
            (6 | 9, "orientation") => Enum("orientation", &["HORIZONTAL", "VERTICAL"]),
            (7 | 9, "offset") => IntPair("offset"),
            (7 | 9, "blur") => IntPair("blur"),
            (7, "rim_color") => Vec("rim_rgb", 3),
            (7, "mask_color") => Vec("mask_rgb", 3),
            (7, "mode") => Enum(
                "mode",
                &["NORMAL", "OVERLAY", "ADD", "SUBTRACT", "MULTIPLY", "DIVIDE"],
            ),
            (8, "factor") => Factor("factor"),
            (8, "low_color") => Vec("low_color", 4),
            (8, "high_color") => Vec("high_color", 4),
            (8, "mode") => Enum(
                "mode",
                &["GRAYSCALE", "SEPIA", "DUOTONE", "CUSTOM", "TRANSPARENT"],
            ),
            (9, "scale") => Vec("scale", 2),
            (9, "shadow_color") => Vec("shadow_rgba", 4),
            (9, "use_object") => Bit("flag", 1, false),
            (9, "use_wave") => Bit("flag", 2, false),
            (10, "size") => Vec("blur", 2),
            (10, "glow_color") => Vec("glow_color", 3),
            (10, "opacity") => VectorElement("glow_color", 3),
            (10, "select_color") => Vec("select_color", 3),
            (10, "threshold") => Factor("threshold"),
            (10, "mode") => Enum("mode", &["LUMINANCE", "COLOR"]),
            (10, "use_glow_under") => Bit("flag", 1, false),
            (10, "blend_mode") => Enum(
                "blend_mode",
                &["REGULAR", "", "ADD", "SUBTRACT", "MULTIPLY", "DIVIDE"],
            ),
            _ => return None,
        },
    })
}

fn pair(e: &mut Edit<'_>, id: Key, field: &str, items: [i32; 2]) -> Result<()> {
    let endian = e.file.header().endian;
    let data = e.field(id, field)?;
    for (chunk, n) in data.chunks_exact_mut(4).zip(items) {
        chunk.copy_from_slice(&match endian {
            ba_blend::Endian::Little => n.to_le_bytes(),
            ba_blend::Endian::Big => n.to_be_bytes(),
        });
    }
    Ok(())
}
pub(super) fn set_pair(e: &mut Edit<'_>, id: Key, field: &str, j: &Json) -> Result<()> {
    let a = j
        .as_array()
        .filter(|v| v.len() == 2)
        .ok_or_else(|| ShimError::value("expected two integers"))?;
    let component = |i: usize| {
        i32::try_from(int_in(&a[i])?).map_err(|_| ShimError::range("shader effect integer"))
    };
    pair(e, id, field, [component(0)?, component(1)?])
}
pub(super) fn set_vector(e: &mut Edit<'_>, id: Key, field: &str, n: usize, j: &Json) -> Result<()> {
    let mut values = vec_in(j, n)?;
    if field == "glow_color" && n == 3 {
        values.push(e.value(id)?.floats::<4>(field)[3]);
    }
    e.floats(id, field, &values)
}

pub(super) fn set_name(e: &mut Edit<'_>, key: Key, requested: &str) -> Result<()> {
    let object = e.value(Key::id(key.owner))?;
    let exists = |name: &str| {
        object
            .list(LIST)
            .any(|fx| fx.old() != key.old && fx.string(NAME) == name)
    };
    fn prefix(s: &str, limit: usize) -> &str {
        if s.len() <= limit {
            return s;
        }
        let at = (0..=limit)
            .rev()
            .find(|&i| s.is_char_boundary(i))
            .unwrap_or(0);
        &s[..at]
    }
    let name = prefix(
        if requested.is_empty() {
            "ShaderFx"
        } else {
            requested
        },
        63,
    );
    if !exists(name) {
        return e.string(key, NAME, name);
    }
    let stem = name
        .rsplit_once('.')
        .filter(|(_, suffix)| suffix.len() == 3 && suffix.bytes().all(|i| i.is_ascii_digit()))
        .map_or(name, |(s, _)| s);
    for i in 1..=gp::MAX_RECORDS {
        let suffix = format!(".{i:03}");
        let name = format!("{}{suffix}", prefix(stem, 63 - suffix.len()));
        if !exists(&name) {
            return e.string(key, NAME, &name);
        }
    }
    Err(ShimError::range("too many duplicate shader effect names"))
}

fn segment_layout(e: &Edit<'_>, modifier: Key) -> Result<(&'static str, usize, i64, Key, usize)> {
    let value = e.value(modifier)?;
    let ty = match value.ty() {
        "GreasePencilDashModifierData" => "GreasePencilDashModifierSegment",
        "GreasePencilTimeModifierData" => "GreasePencilTimeModifierSegment",
        _ => return Err(ShimError::invalid("a Dash or Time modifier is required")),
    };
    let dna = e.file.dna();
    let stride = dna.find(ty).and_then(|id| dna.structure(id)).ok_or_else(|| ShimError::missing(ty))?.size;
    Ok((ty, value.int("segments_num").max(0) as usize, value.int("segment_active_index"),
        Key::data(modifier.owner, value.ptr("segments_array")), stride))
}

impl NativeEngine {
    pub fn gp_effects(&self, object: Handle) -> Result<Vec<Handle>> {
        let v = expected(self, object, "Object")?;
        v.list(LIST)
            .take(gp::MAX_RECORDS)
            .map(|fx| self.handle(Key::data(object.old(), fx.old())))
            .collect()
    }
    pub fn gp_add_effect(&mut self, object: Handle, name: &str, ty: &str) -> Result<Handle> {
        self.writable(object)?;
        if expected(self, object, "Object")?.int("type") != 30 {
            return Err(ShimError::unsupported(
                "shader effects require a Grease Pencil object",
            ));
        }
        let id = NAMES
            .iter()
            .position(|n| *n == ty && !n.is_empty())
            .ok_or_else(|| ShimError::value("unknown shader effect type"))?;
        let key = self.edit(|e| {
            let key = e.add(object.old(), TYPES[id], 1)?;
            set_name(e, key, name)?;
            e.int(key, "shaderfx.type", id as i64)?;
            e.int(key, "shaderfx.mode", 3)?;
            e.int(key, "shaderfx.flag", 1)?;
            e.int(key, "shaderfx.ui_expand_flag", 1)?;
            match id {
                1 => {
                    e.floats(key, "radius", &[50.; 2])?;
                    e.int(key, "samples", 8)?;
                }
                2 => e.int(key, "flag", 1)?,
                4 => {
                    pair(e, key, "size", [5, 5])?;
                    e.floats(key, "rgba", &[0., 0., 0., 0.9])?;
                }
                5 => {
                    e.int(key, "radius", 100)?;
                    e.floats(key, "angle", &[std::f32::consts::FRAC_PI_2])?;
                }
                7 => {
                    pair(e, key, "offset", [50, -100])?;
                    e.floats(key, "rim_rgb", &[1., 1., 0.5])?;
                    e.int(key, "mode", 1)?;
                    e.int(key, "samples", 2)?;
                }
                8 => {
                    e.floats(key, "low_color", &[0., 0., 0., 1.])?;
                    e.floats(key, "high_color", &[1.; 4])?;
                    e.floats(key, "factor", &[0.5])?;
                }
                9 => {
                    pair(e, key, "offset", [15, 20])?;
                    pair(e, key, "blur", [5, 5])?;
                    e.floats(key, "scale", &[1.; 2])?;
                    e.floats(key, "shadow_rgba", &[0., 0., 0., 0.8])?;
                    e.int(key, "samples", 2)?;
                }
                10 => {
                    e.floats(key, "glow_color", &[0.75, 1., 1., 1.])?;
                    e.floats(key, "blur", &[50.; 2])?;
                    e.floats(key, "threshold", &[0.1])?;
                    e.int(key, "samples", 8)?;
                }
                _ => {}
            }
            if id == 6 || id == 9 {
                e.floats(key, "amplitude", &[10.])?;
                e.floats(key, "period", &[20.])?;
                e.int(key, "orientation", 1)?;
            }
            e.push(object.key, LIST, key)?;
            Ok(key)
        })?;
        self.handle(key)
    }
    pub fn gp_copy_effect(&mut self, object: Handle, effect: Handle) -> Result<()> {
        self.writable(object)?;
        let effects = self.gp_effects(object)?;
        let at = effects.iter().position(|&h| h == effect).ok_or_else(|| ShimError::value("shader effect is not on this object"))?;
        let value = self.value(effect)?;
        let storage = value.ty().to_owned();
        let name = value.string(NAME).to_owned();
        self.edit(|e| {
            let key = e.add(object.old(), &storage, 1)?;
            let bytes = e.bytes(effect.key)?.to_vec();
            e.bytes_mut(key)?.copy_from_slice(&bytes);
            e.ptr(key, "shaderfx.prev", effect.old())?;
            e.ptr(key, "shaderfx.next", effects.get(at + 1).map_or(0, |h| h.old()))?;
            set_name(e, key, &name)?;
            e.ptr(effect.key, "shaderfx.next", key.old)?;
            if let Some(next) = effects.get(at + 1) {
                e.ptr(next.key, "shaderfx.prev", key.old)?;
            } else {
                e.ptr(object.key, "shader_fx.last", key.old)?;
            }
            Ok(())
        })
    }

    pub fn outliner_copy_effect(&mut self, object: Handle, effect: Handle) -> Result<()> {
        self.writable(object)?;
        if self.value(object)?.int("type") != 30 { return Err(ShimError::value("expected a Grease Pencil object")); }
        let v = self.value(effect)?;
        let ty = v.ty().to_owned();
        let reference = v.ptr("object");
        self.edit(|e| {
            let key = e.add(object.old(), &ty, 1)?;
            let bytes = e.bytes(effect.key)?.to_vec();
            e.bytes_mut(key)?.copy_from_slice(&bytes);
            for field in ["shaderfx.next", "shaderfx.prev", "shaderfx.error", "runtime.fx_sh", "runtime.fx_sh_b", "runtime.fx_sh_c"] {
                if e.value(key)?.field(field).is_some() { e.ptr(key, field, 0)?; }
            }
            if reference != 0 {
                let ref_key = Key::id(reference);
                let users = e.value(ref_key)?.int("id.us");
                e.int(ref_key, "id.us", users.saturating_add(1))?;
            }
            e.push(object.key, LIST, key)
        })
    }

    pub fn gp_move_effect(&mut self, object: Handle, from: usize, to: usize) -> Result<()> {
        self.writable(object)?;
        let mut effects = self.gp_effects(object)?;
        if from >= effects.len() || to >= effects.len() {
            return Err(ShimError::range("shader effect index out of range"));
        }
        if from == to { return Ok(()); }
        let effect = effects.remove(from);
        effects.insert(to, effect);
        self.edit(|e| {
            e.ptr(object.key, "shader_fx.first", effects[0].old())?;
            e.ptr(object.key, "shader_fx.last", effects[effects.len() - 1].old())?;
            for (i, effect) in effects.iter().enumerate() {
                e.ptr(effect.key, "shaderfx.prev", i.checked_sub(1).map_or(0, |p| effects[p].old()))?;
                e.ptr(effect.key, "shaderfx.next", effects.get(i + 1).map_or(0, |h| h.old()))?;
            }
            Ok(())
        })
    }

    pub fn gp_remove_effect(&mut self, object: Handle, effect: Handle) -> Result<()> {
        self.writable(object)?;
        if !self.gp_effects(object)?.contains(&effect) {
            return Err(ShimError::value("shader effect is not on this object"));
        }
        self.edit(|e| {
            e.unlink(object.key, LIST, effect.key)?;
            e.delete(effect.key)
        })
    }
    pub fn gp_modifier_segment_insert(&mut self, modifier: Handle) -> Result<()> {
        self.writable(modifier)?;
        self.edit(|e| {
            let (ty, len, active, old, stride) = segment_layout(e, modifier.key)?;
            let index = (active + 1).clamp(0, len as i64) as usize;
            let key = e.add(modifier.owner(), ty, len + 1)?;
            if len > 0 {
                let bytes = e.bytes(old)?.to_vec();
                let dest = e.bytes_mut(key)?;
                dest[..index * stride].copy_from_slice(&bytes[..index * stride]);
                dest[(index + 1) * stride..].copy_from_slice(&bytes[index * stride..]);
            }
            let endian = e.file.header().endian;
            let dna = e.file.dna();
            let sdna = dna.find(ty).ok_or_else(|| ShimError::missing(ty))?;
            let offset = |name| dna.field(sdna, name).map(|f| f.offset).ok_or_else(|| ShimError::missing(name));
            let name = offset("name")?;
            const ONE: i32 = 1.0f32.to_bits() as i32;
            let fields = if ty == "GreasePencilDashModifierSegment" {
                [("dash", 2_i32), ("gap", 1), ("mat_nr", -1), ("radius", ONE), ("opacity", ONE)].as_slice()
            } else {
                [("segment_start", 1), ("segment_end", 2), ("segment_repeat", 1)].as_slice()
            };
            let data = &mut e.bytes_mut(key)?[index * stride..(index + 1) * stride];
            data[name..name + 7].copy_from_slice(b"Segment");
            for &(field, value) in fields {
                let start = offset(field)?;
                data[start..start + 4].copy_from_slice(&match endian {
                    ba_blend::Endian::Little => value.to_le_bytes(),
                    ba_blend::Endian::Big => value.to_be_bytes(),
                });
            }
            e.ptr(modifier.key, "segments_array", key.old)?;
            e.int(modifier.key, "segments_num", (len + 1) as i64)?;
            e.int(modifier.key, "segment_active_index", index as i64)?;
            if old.old != 0 { e.delete(old)?; }
            Ok(())
        })
    }

    pub fn gp_modifier_segment_remove(&mut self, modifier: Handle) -> Result<()> {
        self.writable(modifier)?;
        self.edit(|e| {
            let (ty, len, active, old, stride) = segment_layout(e, modifier.key)?;
            if active < 0 || active as usize >= len { return Err(ShimError::range("invalid active segment")); }
            let index = active as usize;
            let address = if len == 1 { 0 } else {
                let key = e.add(modifier.owner(), ty, len - 1)?;
                let bytes = e.bytes(old)?.to_vec();
                let dest = e.bytes_mut(key)?;
                dest[..index * stride].copy_from_slice(&bytes[..index * stride]);
                dest[index * stride..].copy_from_slice(&bytes[(index + 1) * stride..]);
                key.old
            };
            e.ptr(modifier.key, "segments_array", address)?;
            e.int(modifier.key, "segments_num", (len - 1) as i64)?;
            e.int(modifier.key, "segment_active_index", active.min(len as i64 - 2))?;
            e.delete(old)
        })
    }

    pub fn gp_modifier_segment_move(&mut self, modifier: Handle, to: usize) -> Result<()> {
        self.writable(modifier)?;
        self.edit(|e| {
            let (_, len, active, old, stride) = segment_layout(e, modifier.key)?;
            if active < 0 || active as usize >= len || to >= len { return Err(ShimError::range("invalid segment index")); }
            let from = active as usize;
            let data = e.bytes_mut(old)?;
            for i in 0..stride { data.swap(from * stride + i, to * stride + i); }
            e.int(modifier.key, "segment_active_index", to as i64)
        })
    }

    pub fn gp_clear_effects(&mut self, object: Handle) -> Result<()> {
        self.writable(object)?;
        let effects = self.gp_effects(object)?;
        if effects.is_empty() {
            return Ok(());
        }
        self.edit(|e| {
            e.ptr(object.key, "shader_fx.first", 0)?;
            e.ptr(object.key, "shader_fx.last", 0)?;
            for effect in effects {
                e.delete(effect.key)?;
            }
            Ok(())
        })
    }
}
