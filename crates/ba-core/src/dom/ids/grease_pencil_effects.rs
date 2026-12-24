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
