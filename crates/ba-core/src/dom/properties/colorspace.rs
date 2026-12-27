use super::{Handle, NativeEngine, Record, Result, ShimError, Value, json};
mod config;
mod gpu;

// Primary IDs in Blender's default OpenColorIO configuration. Display looks
// sharing the sRGB ID are deliberately not primary mappings.
const SPACES: &[(&str, &str)] = &[
    ("Linear CIE-XYZ D65", "lin_ciexyzd65_scene"),
    ("sRGB", "srgb_rec709_display"),
    ("Display P3", "srgb_p3d65_display"),
    ("Rec.1886", "g24_rec709_display"),
    ("Rec.709-A", "blender:g1961_rec709_display"),
    ("Rec.2020", "blender:g24_rec2020_display"),
    ("Rec.2100-PQ", "pq_rec2020_display"),
    ("Rec.2100-HLG", "hlg_rec2020_display"),
    ("Linear CIE-XYZ E", "blender:lin_ciexyze_scene"),
    ("Linear Rec.709", "lin_rec709_scene"),
    ("Linear DCI-P3 D65", "lin_p3d65_scene"),
    ("Linear Rec.2020", "lin_rec2020_scene"),
    ("Linear Adobe RGB", "lin_adobergb_scene"),
    ("ACES2065-1", "lin_ap0_scene"),
    ("ACEScg", "lin_ap1_scene"),
    ("Linear FilmLight E-Gamut", "blender:lin_egamut_scene"),
    ("Apple Log", "ocio:applelog_rec2020_scene"),
    ("Apple Log 2", "ocio:applelog_applewg_scene"),
    ("Linear Apple Wide Gamut", "ocio:linear_applewg_scene"),
    ("ARRI LogC3 (EI800)", "ocio:arrilogc3_awg3_scene"),
    ("Linear ARRI Wide Gamut 3", "ocio:lin_awg3_scene"),
    ("ARRI LogC4", "ocio:arrilogc4_awg4_scene"),
    ("Linear ARRI Wide Gamut 4", "ocio:lin_awg4_scene"),
    ("BMDFilm WideGamut Gen5", "ocio:bmdfilm5_wg5_scene"),
    ("Linear BMD WideGamut Gen5", "ocio:lin_bmdwg5_scene"),
    ("DaVinci Intermediate WideGamut", "ocio:davinci_dwg_scene"),
    ("Linear DaVinci WideGamut", "ocio:lin_dwg_scene"),
    ("CanonLog2 CinemaGamut D55", "ocio:canonlog2_cgamutd55_scene"),
    ("CanonLog3 CinemaGamut D55", "ocio:canonlog3_cgamutd55_scene"),
    ("Linear CinemaGamut D55", "ocio:lin_cgamutd55_scene"),
    ("D-Log D-Gamut", "ocio:djilog_dgamut_scene"),
    ("Linear D-Gamut", "ocio:lin_dgamut_scene"),
    ("V-Log V-Gamut", "ocio:vlog_vgamut_scene"),
    ("Linear V-Gamut", "ocio:lin_vgamut_scene"),
    ("Log3G10 REDWideGamutRGB", "ocio:redlog3g10_rwg_scene"),
    ("Linear REDWideGamutRGB", "ocio:lin_rwg_scene"),
    ("S-Log3 S-Gamut3", "ocio:slog3_sgamut3_scene"),
    ("S-Log3 S-Gamut3.Cine", "ocio:slog3_sgamut3cine_scene"),
    ("S-Log3 Venice S-Gamut3", "ocio:slog3_sgamut3venice_scene"),
    ("S-Log3 Venice S-Gamut3.Cine", "ocio:slog3_sgamut3cinevenice_scene"),
    ("Linear S-Gamut3", "ocio:lin_sgamut3_scene"),
    ("Linear S-Gamut3.Cine", "ocio:lin_sgamut3cine_scene"),
    ("Linear Venice S-Gamut3", "ocio:lin_sgamut3venice_scene"),
    ("Linear Venice S-Gamut3.Cine", "ocio:lin_sgamut3cinevenice_scene"),
    ("ADX10", "ocio:adx10_apd_scene"),
    ("ADX16", "ocio:adx16_apd_scene"),
    ("Non-Color", "data"),
    ("Filmic Log", "blender:filmiclog_rec709_scene"),
    ("Gamma 1.8 Encoded Rec.709", "g18_rec709_scene"),
    ("Gamma 2.2 Encoded Rec.709", "g22_rec709_scene"),
    ("Gamma 2.4 Encoded Rec.709", "g24_rec709_scene"),
    ("sRGB Encoded P3-D65", "srgb_p3d65_scene"),
    ("Gamma 2.2 Encoded AdobeRGB", "g22_adobergb_scene"),
    ("sRGB Encoded AP1", "srgb_ap1_scene"),
    ("Gamma 2.2 Encoded AP1", "g22_ap1_scene"),
    ("Luminance Compensation Rec.2020", "blender:luminancecompensation_rec2020_scene"),
    ("AgX Log", "blender:agxlog_rec2020_scene"),
    ("ACEScc", "ocio:acescc_ap1_scene"),
    ("ACEScct", "ocio:acescct_ap1_scene"),
];
const ALTERNATE: &[(&str, &str)] = &[
    ("sRGB", "srgb_rec709_scene"),
    ("Linear Rec.709", "lin_rec709_display"),
    ("Linear DCI-P3 D65", "lin_p3d65_display"),
    ("Linear Rec.2020", "lin_rec2020_display"),
    ("Gamma 2.2 Encoded Rec.709", "g22_rec709_display"),
];

fn bundled_interop_id(name: &str) -> Option<&'static str> {
    SPACES.iter().find(|&&(space, _)| space == name).map(|&(_, id)| id)
}

fn fields(ty: &str, path: &str) -> Option<(&'static str, &'static str, &'static str)> {
    match ty {
        "Image" | "MovieClip" => Some((path.strip_prefix("colorspace_settings.").and_then(property)?,
            "colorspace_settings.name", "colorspace_settings.interop_id")),
        "Scene" => Some((path.strip_prefix("render.image_settings.linear_colorspace_settings.").and_then(property)?,
            "r.im_format.linear_colorspace_settings.name", "r.im_format.linear_colorspace_settings.interop_id")),
        _ => None,
    }
}
fn property(leaf: &str) -> Option<&'static str> {
    match leaf {
        "name" => Some("name"),
        "is_data" => Some("is_data"),
        "interop_id" => Some("interop_id"),
        _ => None,
    }
}

pub(super) fn get(e: &NativeEngine, record: Record<'_>, path: &str) -> Option<Value> {
    let (leaf, name, id) = fields(record.ty(), path)?;
    if record.field(name).is_none() {
        return None;
    }
    let name = record.string(name);
    let old = record.string(id);
    let active = config::active(e);
    if let Some(config) = active.config {
        let space = config.named(name);
        return match leaf {
            "name" => space.map(|space| json!(space.name)),
            "is_data" => Some(json!(space.is_some_and(|space| space.is_data))),
            "interop_id" => Some(json!(space.and_then(|space| config.interop(space, old)).unwrap_or("NONE"))),
            _ => None,
        };
    }
    match leaf {
        "is_data" => Some(json!(name == "Non-Color")),
        "interop_id" => {
            let alternate = ALTERNATE.iter().find(|&&(n, i)| n == name && i == old).map(|&(_, id)| id);
            Some(json!(alternate.or_else(|| bundled_interop_id(name)).unwrap_or("NONE")))
        }
        _ => None,
    }
}

pub(super) fn scene_linear(e: &NativeEngine) -> (String, String) {
    let active = config::active(e);
    active.config.as_ref().and_then(|config| config.role("scene_linear"))
        .map_or_else(|| ("Linear Rec.709".into(), "lin_rec709_scene".into()),
            |space| (space.name.clone(), space.interop.clone()))
}

impl NativeEngine {
    pub fn compositor_gpu_color(
        processor: &ba_imaging::ocio::Processor, size: [u32; 2], pixels: &[[f32; 4]],
    ) -> Option<Vec<[f32; 4]>> {
        gpu::evaluate(processor, size, pixels)
    }

    /// Build a CPU processor using the active profile's spaces, aliases and roles.
    pub fn ocio_color_transform(&self, from: &str, to: &str) -> Result<ba_imaging::ocio::ColorProcessor> {
        use ba_imaging::{ocio::ColorProcessor, view::ColorTransform};
        let active = config::active(self);
        if let Some(error) = active.error { return Err(ShimError::value(error)); }
        if let Some(native) = active.config.as_ref().and_then(|config| config.native.as_ref()) {
            fn role(name: &str) -> &str {
                if name.is_empty() { "scene_linear" } else { name }
            }
            return native.convert(role(from), role(to), active.resolve)
                .map(ColorProcessor::Custom).map_err(ShimError::value);
        }
        ColorTransform::new(from, to).map(ColorProcessor::Bundled).ok_or_else(|| {
            ShimError::unsupported(format!("the bundled OCIO processor does not provide {from:?} → {to:?}"))
        })
    }

    /// The processor the active OpenColorIO profile itself defines, for
    /// operations whose pixels are the result rather than a preview.
    pub fn ocio_exact_transform(&self, from: &str, to: &str) -> Result<ba_imaging::ocio::ColorProcessor> {
        use ba_imaging::ocio::ColorProcessor;
        let active = config::active(self);
        let native = active.config.as_ref().and_then(|config| config.native.as_ref());
        if active.error.is_none() && native.is_none()
            && let Some(config) = bundled_profile()
            && let Ok(processor) = config.convert(from, to, |path| Ok(path.to_path_buf()))
        {
            return Ok(ColorProcessor::Custom(processor));
        }
        self.ocio_color_transform(from, to)
    }

    /// Use the node's display and view without the render preview's exposure or dithering.
    pub fn ocio_exact_display(
        &self, display: &str, view: &str, look: &str, inverse: bool,
    ) -> Result<ba_imaging::ocio::Processor> {
        let active = config::active(self);
        if let Some(error) = active.error { return Err(ShimError::value(error)); }
        let from = self.saved_working_color_space();
        let from = if from.is_empty() { "scene_linear" } else { from };
        if let Some(native) = active.config.as_ref().and_then(|config| config.native.as_ref()) {
            return native.display_direction(from, display, view, look, inverse, active.resolve)
                .map_err(ShimError::value);
        }
        bundled_profile().ok_or_else(|| ShimError::missing("bundled OpenColorIO display profile"))?
            .display_direction(from, display, view, look, inverse, |path| Ok(path.to_owned()))
            .map_err(ShimError::value)
    }

    pub fn ocio_scene_linear_spaces(&self) -> Result<Vec<(String, String)>> {
        let active = config::active(self);
        if let Some(error) = active.error { return Err(ShimError::value(error)); }
        if let Some(config) = active.config.as_ref() {
            return Ok(config.scene_linear_spaces());
        }
        Ok(SPACES.iter().filter(|(name, _)| name.starts_with("Linear ") || matches!(*name, "ACES2065-1" | "ACEScg"))
            .map(|(name, interop)| (name.to_string(), interop.to_string())).collect())
    }

    /// Probe the scene-linear primary vectors, not a display view or look.
    pub fn ocio_scene_linear_to_xyz(&self, name: &str) -> Result<[[f32; 3]; 3]> {
        use ba_imaging::view::ColorTransform;
        let active = config::active(self);
        if let Some(error) = active.error { return Err(ShimError::value(error)); }
        let input = [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]];
        let columns = if let Some(native) = active.config.as_ref().and_then(|config| config.native.as_ref()) {
            let xyz = ColorTransform::new("ACES2065-1", "Linear CIE-XYZ D65").unwrap();
            let ap0 = native.convert(name, "aces_interchange", active.resolve).map_err(ShimError::value)?;
            input.map(|value| xyz.apply(ap0.apply(value)))
        } else {
            let xyz = self.ocio_color_transform(name, "Linear CIE-XYZ D65")?;
            input.map(|value| xyz.apply(value))
        };
        Ok(std::array::from_fn(|row| columns.map(|column| column[row])))
    }

    fn saved_working_color_space(&self) -> &str {
        self.document().ids("GLOB").next().map_or("", |global| global.string("colorspace_scene_linear_name"))
    }

    /// Resolve the storage space of an image before drawing its RGB channels.
    /// A missing input describes pixels already in the project's working space.
    /// A missing processor means the source is data and must bypass the view.
    pub fn ocio_image_color_transform(
        &self, input: Option<(&str, &str, bool)>, with_view: bool,
    ) -> Result<Option<ba_imaging::ocio::ColorProcessor>> {
        use ba_imaging::{ocio::ColorProcessor, view::ColorTransform};
        let active = config::active(self);
        if let Some(error) = active.error { return Err(ShimError::value(error)); }
        let saved = self.saved_working_color_space();
        if let Some(config) = active.config.as_ref()
            && let Some(native) = config.native.as_ref()
        {
            let working = config.named(saved).map_or("scene_linear", |space| space.name.as_str());
            let from = match input {
                Some((name, _, _)) if !name.is_empty() => name,
                Some((_, path, float)) => {
                    let role = if float { "default_float" } else { "default_byte" };
                    let fallback = if float { working } else { "texture_paint" };
                    (!path.is_empty()).then(|| native.file_color_space(path)).flatten()
                        .or_else(|| config.role(role).map(|space| space.name.as_str()))
                        .unwrap_or(fallback)
                }
                None => working,
            };
            if config.named(from).is_some_and(|space| space.is_data) { return Ok(None); }
            let to = if with_view { working } else if config.role("color_picking").is_some() {
                "color_picking"
            } else {
                "texture_paint"
            };
            return native.convert(from, to, active.resolve).map(ColorProcessor::Custom).map(Some).map_err(ShimError::value);
        }
        let working = if saved.is_empty() { "scene_linear" } else { saved };
        let from = match input {
            Some((name, _, _)) if !name.is_empty() => name,
            Some((_, _, false)) => "texture_paint",
            _ => working,
        };
        if from.eq_ignore_ascii_case("Non-Color") || from == "data" { return Ok(None); }
        let to = if with_view { "scene_linear" } else { "color_picking" };
        ColorTransform::new(from, to).map(ColorProcessor::Bundled).map(Some).ok_or_else(|| {
            ShimError::unsupported(format!("the bundled OCIO processor does not provide {from:?} → {to:?}"))
        })
    }

    /// Native display processing for custom configs. The built-in Blender
    /// display tables remain the fast path and do not require OpenColorIO.
    pub fn ocio_display_view(
        &self, display: &str, view: &str, look: &str, exposure: f32, gamma: f32,
    ) -> Result<Option<ba_imaging::view::DisplayView>> {
        let active = config::active(self);
        if let Some(error) = active.error { return Err(ShimError::value(error)); }
        let Some(native) = active.config.as_ref().and_then(|config| config.native.as_ref()) else { return Ok(None); };
        let working = active.config.as_ref().and_then(|config| config.named(self.saved_working_color_space()))
            .map_or("scene_linear", |space| space.name.as_str());
        let processor = native.display(working, display, view, look, active.resolve).map_err(ShimError::value)?;
        Ok(Some(ba_imaging::view::DisplayView::with_ocio(processor, exposure, gamma)))
    }
}

fn bundled_profile() -> Option<&'static ba_imaging::ocio::Config> {
    use ba_imaging::ocio::Config;
    static BUNDLED: std::sync::LazyLock<Option<Config>> = std::sync::LazyLock::new(|| {
        Config::open(&crate::cycles_live::bundled_ocio_config()?).ok()
    });
    BUNDLED.as_ref()
}

pub(in crate::dom) fn blend_colorspace(e: &NativeEngine, key: &str, saved: &str) -> Value {
    let active = config::active(e);
    let config = active.config.as_deref();
    let space = config.and_then(|config| {
        if saved.is_empty() { config.role("scene_linear") } else { config.named(saved) }
    });
    let name = if saved.is_empty() { "Linear Rec.709" } else { saved };
    match key {
        "working_space" => json!(space.map_or(name, |space| space.name.as_str())),
        "working_space_interop_id" => json!(match config {
            Some(_) => space.map_or("", |space| space.interop.as_str()),
            None => bundled_interop_id(name).unwrap_or(""),
        }),
        "ocio_config_source" => json!(active.source),
        "ocio_config_path" => json!(active.path.map(|path| path.to_string_lossy().into_owned()).unwrap_or_default()),
        "is_failed_opencolorio_config" => json!(active.failed),
        "is_missing_opencolorio_config" => json!(active.failed || config.is_some_and(|config| {
            space.is_none()
                || e.document().ids("SC").any(|scene| {
                    let display = scene.string("display_settings.display_device");
                    scene.ptr("id.lib") == 0 && !display.is_empty()
                        && !config.has_view(display, scene.string("view_settings.view_transform"))
                })
                || e.document().ids("IM").any(|image| {
                    let name = image.string("colorspace_settings.name");
                    image.ptr("id.lib") == 0 && !name.is_empty() && config.named(name).is_none()
                })
                || e.document().ids("MC").any(|clip| {
                    let name = clip.string("colorspace_settings.name");
                    clip.ptr("id.lib") == 0 && !name.is_empty() && config.named(name).is_none()
                })
        })),
        _ => Value::Null,
    }
}

pub(super) fn set(e: &mut NativeEngine, h: Handle, path: &str, value: &Value) -> Result<bool> {
    let record = e.value(h)?;
    let Some((leaf, field, id_field)) = fields(record.ty(), path) else { return Ok(false); };
    if record.field(field).is_none() {
        return Ok(false);
    }
    let text = || value.as_str().ok_or_else(|| ShimError::rna_type("expected a color space identifier"));
    let active = config::active(e);
    let config = active.config.as_deref();
    let (name, id) = match leaf {
        "name" => {
            let name = text()?;
            if let Some(config) = config {
                let space = config.named(name).ok_or_else(|| ShimError::value(format!("unknown OCIO color space {name:?}")))?;
                (space.name.as_str(), space.interop.as_str())
            } else {
                (name, bundled_interop_id(name).unwrap_or(""))
            }
        }
        "interop_id" => {
            let id = text()?;
            if id == "NONE" {
                return Ok(true);
            }
            let name = if let Some(config) = config {
                config.space_for_interop(id).map(|space| space.name.as_str())
            } else {
                SPACES.iter().chain(ALTERNATE).find(|&&(_, code)| code == id).map(|&(name, _)| name)
            }.ok_or_else(|| ShimError::rna_type("unknown color space interop ID"))?;
            (name, id)
        }
        "is_data" => {
            if !value.as_bool().ok_or_else(|| ShimError::value("expected a boolean"))? {
                return Ok(true);
            }
            if let Some(config) = config {
                let space = config.role("data").ok_or_else(|| ShimError::missing("OCIO profile has no data role"))?;
                (space.name.as_str(), space.interop.as_str())
            } else {
                ("Non-Color", "data")
            }
        }
        _ => return Ok(false),
    };
    let write_id = record.field(id_field).is_some();
    e.edit(|edit| {
        edit.string(h.key, field, name)?;
        if write_id {
            edit.string(h.key, id_field, id)?;
        }
        Ok(())
    })?;
    Ok(true)
}
