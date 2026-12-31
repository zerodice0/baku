use super::{CommandError, NativeEngine, RenderOutput, compositor, invalid, io_err, render_err};
use ba_core::{
    cycles_live::LiveConfig,
    dom::{
        Handle,
        render::{CyclesRenderPass, LAYER_PASSES},
    },
};
use serde_json::Value;
use std::{cell::RefCell, collections::BTreeSet, time::Duration};

#[derive(Clone, Default)]
enum Selection {
    #[default]
    Active,
    Named(String),
    All,
}

thread_local! {
    static SELECTION: RefCell<Selection> = RefCell::default();
    static WARNINGS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    static RENDERED_LAYERS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

pub(super) struct SelectionGuard(Selection);
impl SelectionGuard {
    pub(super) fn render_operator(layer: Option<&str>) -> Self {
        let selection = layer.map_or(Selection::All, |name| Selection::Named(name.to_owned()));
        Self::install(selection)
    }

    pub(super) fn apply(params: &Value, multilayer: bool) -> Result<Self, CommandError> {
        let name = super::get_str(params, "view_layer")?;
        let all = super::get_bool(params, "all_view_layers")?.unwrap_or(false);
        if name.is_some_and(str::is_empty) || (name.is_some() && all) {
            return Err(invalid(
                "Invalid view layer selection",
                "Pass a non-empty view_layer or all_view_layers, not both.",
            ));
        }
        if all && !multilayer {
            return Err(invalid(
                "All view layers require multilayer EXR output",
                "Pass file_format: OPEN_EXR_MULTILAYER.",
            ));
        }
        let selection = if all {
            Selection::All
        } else if let Some(name) = name {
            Selection::Named(name.to_owned())
        } else {
            Selection::Active
        };
        Ok(Self::install(selection))
    }

    fn install(selection: Selection) -> Self {
        WARNINGS.with(|slot| slot.borrow_mut().clear());
        RENDERED_LAYERS.with(|slot| slot.borrow_mut().clear());
        Self(SELECTION.with(|slot| slot.replace(selection)))
    }
}
impl Drop for SelectionGuard {
    fn drop(&mut self) {
        SELECTION.with(|slot| slot.replace(std::mem::take(&mut self.0)));
        WARNINGS.with(|slot| slot.borrow_mut().clear());
        RENDERED_LAYERS.with(|slot| slot.borrow_mut().clear());
    }
}

pub(super) fn warn(message: impl Into<String>) {
    let message = message.into();
    WARNINGS.with(|slot| {
        let mut warnings = slot.borrow_mut();
        if !warnings.contains(&message) {
            warnings.push(message);
        }
    });
}
pub(super) fn append_warnings(to: &mut Vec<String>) {
    WARNINGS.with(|slot| {
        for message in slot.borrow().iter() {
            if !to.contains(message) {
                to.push(message.clone());
            }
        }
    });
}

pub(super) fn note_layers(names: &[String]) {
    RENDERED_LAYERS.with(|slot| {
        let mut list = slot.borrow_mut();
        list.clear();
        list.extend_from_slice(names);
    });
}
pub(super) fn rendered_layers() -> Vec<String> {
    RENDERED_LAYERS.with(|slot| std::mem::take(&mut *slot.borrow_mut()))
}

pub(super) fn requires_full_pipeline(engine: &NativeEngine) -> bool {
    has_compositor(engine)
        || engine
            .active_scene()
            .ok()
            .and_then(|h| engine.value(h).ok())
            .is_some_and(|scene| scene.int("r.im_format.imtype") == 28)
}

pub(super) fn has_compositor(engine: &NativeEngine) -> bool {
    engine
        .active_scene()
        .ok()
        .and_then(|h| engine.value(h).ok())
        .is_some_and(ba_core::compositor::scene_has_active_compositor)
}

#[derive(Clone)]
pub(super) struct Pass {
    pub(super) name: String,
    pub(super) kind: &'static str,
    pub(super) channels: &'static str,
    pub(super) data: bool,
    pub(super) configured: bool,
}
impl Pass {
    fn standard(spec: &ba_core::dom::render::LayerPass) -> Self {
        Self {
            name: spec.name.into(),
            kind: spec.kind,
            channels: spec.channels,
            data: spec.data,
            configured: true,
        }
    }
}

pub(super) type AovSpec = (&'static str, &'static str);

fn explicit_pass((kind, name): AovSpec) -> Pass {
    let (kind, channels, data) = match kind {
        "depth" => ("depth", "Z", true),
        "normal" => ("normal", "RGB", true),
        "albedo" => ("diffuse_color", "RGB", false),
        "alpha" | "transmittance" | "holdout" => (kind, "V", true),
        _ => (kind, "RGB", false),
    };
    Pass { name: name.into(), kind, channels, data, configured: true }
}

fn layer_has_holdout(engine: &NativeEngine, handle: Handle) -> bool {
    let Ok(layer) = engine.value(handle) else { return false };
    if layer.list("object_bases").filter_map(|base| base.follow("object")).any(|object| {
        object.field("visibility_flag").or_else(|| object.field("restrictflag"))
            .is_some_and(|value| value.int("") & (1 << 9) != 0)
    }) {
        return true;
    }
    let mut pending: Vec<_> = layer.list("layer_collections").map(|child| (child, false)).collect();
    let mut visited = BTreeSet::new();
    while let Some((child, inherited)) = pending.pop() {
        if child.int("flag") & (1 << 4) != 0 || !visited.insert(child.old()) {
            continue;
        }
        let Some(collection) = child.follow("collection") else { continue };
        if collection.int("flag") & (1 << 3) != 0 {
            continue;
        }
        let holdout = inherited || child.int("flag") & (1 << 5) != 0;
        if holdout && collection.list("gobject").next().is_some() {
            return true;
        }
        pending.extend(child.list("layer_collections").map(|child| (child, holdout)));
    }
    false
}

struct Layer {
    handle: Handle,
    name: String,
    enabled: bool,
    export: bool,
    passes: Vec<Pass>,
}

impl Layer {
    fn load(&mut self, engine: &NativeEngine, backend: &str) -> Result<(), CommandError> {
        let layer = engine.value(self.handle).map_err(render_err)?;
        let name = self.name.as_str();
        let flags = layer.int("passflag");
        let eevee = matches!(backend, "BLENDER_EEVEE" | "BLENDER_EEVEE_NEXT");
        let workbench = backend == "BLENDER_WORKBENCH";
        let storm = backend == super::STORM;
        let mut passes = LAYER_PASSES
            .iter()
            .filter(|p| p.flag & flags != 0 || p.kind == "combined")
            .filter(|p| {
                if workbench || storm { return matches!(p.kind, "combined" | "depth"); }
                !eevee || matches!(p.kind, "combined" | "depth" | "mist" | "position" | "normal" | "vector" |
                    "diffuse_direct" | "diffuse_color" | "glossy_direct" | "glossy_color" | "emission" | "environment" | "ao")
            })
            .map(Pass::standard)
            .collect::<Vec<_>>();
        if workbench || storm {
            if storm && let Some(combined) = passes.first_mut() {
                combined.configured = flags & 1 != 0;
            }
            self.passes = passes;
            return Ok(());
        }
        if eevee {
            let render = layer.int("eevee.render_passes");
            let denoise = layer.int("eevee.denoising_pass_flags") & 1 != 0;
            for (enabled, name, kind, channels, data) in [
                (flags & (1 << 5) != 0, "Shadow", "shadow", "RGB", false),
                (render & (1 << 9) != 0, "Volume Direct", "volume_direct", "RGB", false),
                (render & (1 << 20) != 0, "Transparent", "transparent", "RGBA", false),
                (denoise, "Denoising Depth", "denoising_depth", "X", true),
                (denoise, "Denoising Normal", "denoising_normal", "XYZ", true),
                (denoise, "Denoising Roughness", "denoising_roughness", "X", true),
                (denoise, "Denoising Diffuse Albedo", "denoising_diffuse_albedo", "RGB", false),
                (denoise, "Denoising Specular Albedo", "denoising_specular_albedo", "RGB", false),
            ] {
                if enabled { passes.push(Pass { name: name.into(), kind, channels, data, configured: true }); }
            }
        }
        if !eevee {
            let scene = engine.active_scene().map_err(render_err)?;
            let enabled = |handle, key, default| engine.scene_cycles_setting(handle, key).ok().flatten()
                .and_then(|v| v.as_bool().or_else(|| v.as_i64().map(|n| n != 0))).unwrap_or(default);
            let catcher = enabled(self.handle, "use_pass_shadow_catcher", false);
            let denoise = enabled(scene, "use_denoising", true) && enabled(self.handle, "use_denoising", true);
            let guides = enabled(self.handle, "denoising_store_passes", false);
            let motion = super::rna_bool(engine, "scene.render.use_motion_blur") == Some(true)
                && layer.int("layflag") & (1 << 9) != 0;
            let vectors = guides && !motion && enabled(self.handle, "denoising_store_motion_passes", false);
            for (show, name, kind, channels, data) in [
                (enabled(self.handle, "use_pass_volume_direct", false), "Volume Direct", "volume_direct", "RGB", false),
                (enabled(self.handle, "use_pass_volume_indirect", false), "Volume Indirect", "volume_indirect", "RGB", false),
                (enabled(self.handle, "use_pass_volume_scatter", false), "Volume Scatter", "volume_scatter", "RGB", false),
                (enabled(self.handle, "use_pass_volume_transmit", false), "Volume Transmit", "volume_transmit", "RGB", false),
                (enabled(self.handle, "use_pass_volume_majorant", false), "Volume Majorant", "volume_majorant", "Z", true),
                (catcher, "Shadow Catcher", "shadow_catcher", "RGB", false),
                (enabled(self.handle, "pass_debug_sample_count", false), "Debug Sample Count", "debug_sample_count", "X", true),
                (enabled(self.handle, "pass_render_time", false) && super::rna_str(engine, "scene.cycles.device").as_deref() == Some("CPU"),
                    "Render Time", "render_time", "X", true),
                (denoise, "Noisy Image", "noisy_image", "RGBA", false),
                (denoise && catcher, "Noisy Shadow Catcher", "noisy_shadow", "RGB", false),
                (guides, "Denoising Albedo", "denoising_albedo", "RGB", false),
                (guides, "Denoising Specular Albedo", "denoising_specular_albedo", "RGB", false),
                (guides, "Denoising Normal", "denoising_normal", "XYZ", true),
                (guides, "Denoising Roughness", "denoising_roughness", "X", true),
                (guides, "Denoising Depth", "denoising_depth", "Z", true),
                (vectors, "Denoising Backward Motion", "denoising_backward_motion", "XYZ", true),
                (vectors, "Denoising Specular Motion", "denoising_specular_motion", "XYZ", true),
            ] {
                if show { passes.push(Pass { name: name.into(), kind, channels, data, configured: true }); }
            }
        }
        for aov in layer.list("aovs") {
            if eevee && aov.int("flag") & 1 != 0 { continue; }
            let pass = aov.string("name");
            let color = match aov.int("type") {
                0 => false,
                1 => true,
                n => {
                    return Err(pass_error(
                        name,
                        format!("'{pass}' has invalid AOV type {n}"),
                    ));
                }
            };
            passes.push(Pass {
                name: pass.into(),
                kind: if color { "aov_color" } else { "aov_value" },
                channels: if color { "RGBA" } else { "X" },
                data: !color,
                configured: true,
            });
        }
        for group in layer.list("lightgroups").filter(|_| !eevee) {
            passes.push(Pass {
                name: format!("Combined_{}", group.string("name")),
                kind: "lightgroup",
                channels: "RGB",
                data: false,
                configured: true,
            });
        }
        if layer.int("cryptomatte_flag") & 7 != 0 {
            let count = layer.int("cryptomatte_levels").clamp(0, 16).div_euclid(2)
                + layer.int("cryptomatte_levels").clamp(0, 16).rem_euclid(2);
            for (i, (name, kind)) in [
                ("CryptoObject", "crypto_object"),
                ("CryptoMaterial", "crypto_material"),
                ("CryptoAsset", "crypto_asset"),
            ].into_iter().enumerate() {
                if layer.int("cryptomatte_flag") & (1 << i) == 0 { continue; }
                for rank in 0..count {
                    passes.push(Pass { name: format!("{name}{rank:02}"), kind, channels: "rgba", data: true, configured: true });
                }
            }
        }
        let mut names = BTreeSet::new();
        for pass in &passes {
            if pass.name.is_empty() || !names.insert(&pass.name) {
                return Err(pass_error(
                    name,
                    format!("invalid or duplicate pass name '{}'", pass.name),
                ));
            }
        }
        self.passes = passes;
        Ok(())
    }
}

fn pass_error(layer: &str, message: impl std::fmt::Display) -> CommandError {
    invalid(
        format!("View layer '{layer}': {message}"),
        "Check the render pass settings for this view layer.",
    )
}

pub(super) struct ExportPass {
    pub layer: String,
    pub(super) pass: Pass,
    pub(super) pixel: Vec<[f32; 4]>,
    /// EXR header entries describing this pass (Cryptomatte manifests).
    pub(super) metadata: Vec<(String, String)>,
}
struct Inputs<'a> {
    layers: &'a [ExportPass],
    primary: &'a str,
    combined: &'a [[f32; 4]],
}
impl compositor::PassSource for Inputs<'_> {
    fn pass(&self, layer: &str, pass: &str) -> Option<&[[f32; 4]]> {
        let layer = if layer.is_empty() {
            self.primary
        } else {
            layer
        };
        if layer == self.primary && pass == "Combined" {
            Some(self.combined)
        } else {
            self.layers
                .iter()
                .find(|p| p.layer == layer && p.pass.name == pass)
                .map(|p| p.pixel.as_slice())
        }
    }
}

pub(super) struct Products {
    pub image: RenderOutput,
    pub exr_passes: Vec<ExportPass>,
    pub layers: Vec<String>,
}

impl Products {
    pub(super) fn sequencer(image: RenderOutput, export: bool) -> Self {
        let exr_passes = if export {
            let spec = LAYER_PASSES
                .iter()
                .find(|p| p.kind == "combined")
                .expect("Combined pass");
            vec![ExportPass {
                layer: "Sequencer".into(),
                pass: Pass::standard(spec),
                pixel: image.linear.clone(),
                metadata: Vec::new(),
            }]
        } else {
            Vec::new()
        };
        Self {
            image,
            exr_passes,
            layers: Vec::new(),
        }
    }
}

pub(super) fn renders_active_layer() -> bool {
    SELECTION.with(|slot| matches!(*slot.borrow(), Selection::Active))
}

/// This is the shared linear pass boundary for final frames, sequences and tiles.
pub(super) fn render(
    engine: &mut NativeEngine,
    config: Option<&LiveConfig>,
    backend: &str,
    size: [u32; 2],
    timeout: Duration,
    export: bool,
    explicit: Option<&[AovSpec]>,
    editor: Option<super::NodeEditorRender>,
    mut draw: impl FnMut(&mut NativeEngine, &[ba_core::dom::render::RealtimePassSpec<'_>]) -> Result<(RenderOutput, ba_core::dom::render::RealtimePasses), CommandError>,
) -> Result<Products, CommandError> {
    let plan = match editor {
        Some(super::NodeEditorRender::Viewer(tree)) => compositor::plan_viewer_tree(engine, tree)?,
        Some(super::NodeEditorRender::Layer) => None,
        None => match compositor::plan(engine) {
            Ok(plan) => plan,
            Err(err) => {
                warn(format!("Compositor: {}", err.message));
                None
            }
        },
    };
    let selection = SELECTION.with(|slot| slot.borrow().clone());
    // An image-only compositor graph does not need a camera or render-engine buffers.
    if !export && explicit.is_none() && matches!(selection, Selection::Active)
        && let Some(plan) = plan.as_ref().filter(|p| p.required_passes().is_empty() && p.has_composite_output())
    {
        struct NoPasses;
        impl compositor::PassSource for NoPasses {
            fn pass(&self, _: &str, _: &str) -> Option<&[[f32; 4]]> { None }
        }
        let started = std::time::Instant::now();
        let mut profile = matches!(editor, Some(super::NodeEditorRender::Viewer(_)))
            .then(ba_core::dom::NodeProfile::new);
        let result = super::timed_render_phase("evaluate_including_decode", || {
            plan.apply_all(&NoPasses, size[0], size[1], profile.as_mut(), true, || {
                super::scene_display_view(engine).map(|(view, _)| view).map_err(render_err)
            })
        })?;
        if let Some(composite) = result.composite {
            if let Some(profile) = profile {
                engine.editor_set_compositor_profile(profile);
            }
            for message in result.warnings {
                warn(format!("Compositor: {message}"));
            }
            let layers = engine.view_layer().ok().and_then(|layer| engine.value(layer).ok())
                .map(|layer| layer.string("name").to_owned()).into_iter().collect();
            return Ok(Products {
                image: RenderOutput {
                    width: composite.width,
                    height: composite.height,
                    rgba: Vec::new(),
                    depth: Vec::new(),
                    linear: composite.pixels,
                    frame: engine.frame(),
                    revision: engine.published_scene_revision(),
                    samples: 0,
                    render_ms: 0.,
                    elapsed_ms: started.elapsed().as_secs_f64() * 1e3,
                    engine: backend.to_owned(),
                    preview_backend: None,
                },
                exr_passes: Vec::new(),
                layers,
            });
        }
    }
    if !export
        && plan.is_none()
        && matches!(selection, Selection::Active)
        && !(config.is_some() && engine.has_grease_pencil_render())
    {
        let layers: Vec<_> = engine
            .view_layer()
            .ok()
            .and_then(|h| engine.value(h).ok())
            .map(|layer| layer.string("name").to_owned())
            .into_iter()
            .collect();
        let (mut image, _) = draw(engine, &[])?;
        super::freestyle::apply(
            engine,
            &mut image,
            layers.first().map_or("", String::as_str),
            false,
            false,
        )?;
        engine.editor_cache_render_layer(engine.active_scene().map_err(render_err)?, engine.view_layer().map_err(render_err)?, &image);
        return Ok(Products {
            image,
            exr_passes: Vec::new(),
            layers,
        });
    }
    let original = engine.view_layer().map_err(render_err)?;
    let scene = engine.active_scene().map_err(render_err)?;
    let mut layers = engine
        .collection_items(scene, "view_layers")
        .map_err(render_err)?
        .into_iter()
        .map(|handle| {
            let value = engine.value(handle).map_err(render_err)?;
            Ok(Layer {
                handle,
                name: value.string("name").to_owned(),
                enabled: value.int("flag") & 1 != 0,
                export: false,
                passes: Vec::new(),
            })
        })
        .collect::<Result<Vec<_>, CommandError>>()?;
    let primary = match &selection {
        Selection::Active => layers.iter().position(|l| l.handle == original),
        Selection::Named(name) => layers.iter().position(|l| &l.name == name),
        Selection::All => layers
            .iter()
            .position(|l| l.handle == original && l.enabled)
            .or_else(|| layers.iter().position(|l| l.enabled)),
    }
    .ok_or_else(|| {
        invalid(
            "No matching render view layer",
            "Choose a view layer in the active scene, or enable at least one layer.",
        )
    })?;
    let primary_name = layers[primary].name.clone();
    for (i, layer) in layers.iter_mut().enumerate() {
        layer.export = export
            && if matches!(selection, Selection::All) {
                layer.enabled
            } else {
                i == primary
            };
    }
    let mut requested = BTreeSet::new();
    if let Some(plan) = &plan {
        for (layer, pass) in plan.required_passes() {
            let layer = if layer.is_empty() {
                &primary_name
            } else {
                layer
            };
            requested.insert((layer.as_str(), pass.as_str()));
        }
    }
    let motion_blur = super::rna_bool(engine, "scene.render.use_motion_blur") == Some(true);
    for (index, layer) in layers.iter_mut().enumerate() {
        if index != primary
            && !(matches!(selection, Selection::All) && layer.enabled)
            && !layer.export
            && !requested.iter().any(|(name, _)| *name == layer.name)
        {
            continue;
        }
        layer.load(engine, backend)?;
        if let Some(explicit) = explicit.filter(|_| layer.export) {
            for pass in layer.passes.iter_mut().skip(1) {
                pass.configured = false;
            }
            for &spec in explicit {
                let pass = explicit_pass(spec);
                if matches!(pass.kind, "alpha" | "transmittance" | "holdout") {
                    continue;
                }
                if let Some(existing) = layer.passes.iter_mut().find(|p| p.name == pass.name) {
                    *existing = pass;
                } else {
                    layer.passes.push(pass);
                }
            }
        }
        for &(name, pass) in &requested {
            if name != layer.name || layer.passes.iter().any(|p| p.name == pass) {
                continue;
            }
            if let Some(spec) = LAYER_PASSES.iter().find(|p| p.name == pass) {
                let mut pass = Pass::standard(spec);
                pass.configured = false;
                layer.passes.push(pass);
            }
        }
        if motion_blur && backend != "CYCLES" {
            if layer.passes.iter().any(|p| {
                p.kind == "vector"
                    && (layer.export || requested.contains(&(layer.name.as_str(), p.name.as_str())))
            }) {
                warn(format!(
                    "View layer '{}': Vector pass is unavailable with motion blur enabled",
                    layer.name
                ));
            }
            layer.passes.retain(|p| p.kind != "vector");
        }
    }
    let mut composite_inputs = Vec::new();
    let mut exr_passes = Vec::new();
    let mut out = None;
    let mut rendered_layers = Vec::new();
    let mut render_ms = 0.;
    let mut elapsed_ms = 0.;
    let mut checkpoint = None;
    let receipt: Result<(), CommandError> = (|| {
        for (i, layer) in layers.iter().enumerate() {
            let needed =
                |pass: &Pass| requested.contains(&(layer.name.as_str(), pass.name.as_str()));
            if i != primary
                && !layer.export
                && !requested.iter().any(|(name, _)| *name == layer.name)
            {
                continue;
            }
            if layer.handle != original && checkpoint.is_none() {
                checkpoint = Some(engine.checkpoint());
            }
            engine.set_view_layer(layer.handle).map_err(render_err)?;
            rendered_layers.push(layer.name.clone());
            let mut selected: Vec<_> = layer
                .passes
                .iter()
                .enumerate()
                .filter(|(j, p)| *j == 0 || (layer.export && p.configured) || needed(p))
                .map(|(_, p)| p)
                .collect();
            let gp_depth = (config.is_some() && engine.has_grease_pencil_render()).then(|| Pass {
                name: "Depth".into(),
                kind: "depth",
                channels: "Z",
                data: true,
                configured: false,
            });
            if let Some(depth) = &gp_depth
                && !selected.iter().any(|p| p.kind == "depth")
            {
                selected.push(depth);
            }
            // Blender keeps the registered Vector plane in its result, but
            // Cycles skips writing it on a layer that renders with blur.
            // Do not request it from the worker: that disables beauty blur.
            let blank_vector = if backend == "CYCLES"
                && motion_blur
                && engine.value(layer.handle).map_err(render_err)?.int("layflag") & (1 << 9) != 0
            {
                selected.iter().position(|pass| pass.kind == "vector")
                    .map(|index| (index, selected.remove(index)))
            } else {
                None
            };
            let mut planes = Vec::new();
            let mut image =
                if let Some(config) = config.filter(|_| selected.len() > 1 || plan.is_some()) {
                    let worker = selected
                        .iter()
                        .map(|pass| CyclesRenderPass {
                            kind: pass.kind,
                            name: if pass.kind == "lightgroup" {
                                pass.name.strip_prefix("Combined_").unwrap()
                            } else {
                                &pass.name
                            },
                            channels: pass.channels,
                        })
                        .collect::<Vec<_>>();
                    let token = engine.cancel_token();
                    super::super::jobs::install_render_cancel(move || token.cancel());
                    let frame = engine
                        .render_cycles_passes(
                            config,
                            &worker,
                            timeout,
                            super::super::jobs::cancel_check(),
                        )
                        .map_err(render_err)?;
                    planes = decode(&frame.exr, size, &selected)?;
                    let mut image = RenderOutput {
                        width: size[0],
                        height: size[1],
                        rgba: Vec::new(),
                        linear: std::mem::take(&mut planes[0]),
                        depth: Vec::new(),
                        frame: frame.frame,
                        revision: frame.revision,
                        samples: frame.samples,
                        render_ms: frame.elapsed_ms,
                        elapsed_ms: frame.elapsed_ms,
                        engine: "CYCLES".into(),
                        preview_backend: None,
                    };
                    if gp_depth.is_some()
                        && let Some(i) = selected.iter().position(|p| p.kind == "depth")
                    {
                        image.depth = planes[i].iter().map(|p| p[0]).collect();
                        let mut ink_warnings = Vec::new();
                        engine
                            .composite_grease_pencil(&mut image, &mut ink_warnings)
                            .map_err(render_err)?;
                        for warning in ink_warnings {
                            warn(warning);
                        }
                        if selected[i].configured || needed(selected[i]) {
                            for (plane, z) in planes[i].iter_mut().zip(&image.depth) {
                                plane[0] = *z;
                            }
                        }
                    }
                    image
                } else {
                    let specs: Vec<_> = selected.iter().skip(1).map(|pass| (pass.kind, pass.name.as_str())).collect();
                    let (image, mut realtime) = draw(engine, &specs)?;
                    if selected.len() > 1 { planes.push(Vec::new()); }
                    for (index, pass) in selected.iter().skip(1).enumerate() {
                        let plane = if pass.kind == "depth" && image.depth.len() == image.pixel_count() {
                            image.depth.iter()
                                .map(|&z| [if z.is_finite() { z } else { 1.0e10 }, 0., 0., 1.])
                                .collect()
                        } else if let Some((_, plane)) = realtime.iter_mut().find(|(key, _)| *key == index) {
                            std::mem::take(plane)
                        } else if layer.export && pass.configured {
                            return Err(pass_error(&layer.name, format!("'{}' is not supported by {}", pass.name, image.engine)));
                        } else {
                            Vec::new()
                        };
                        planes.push(plane);
                    }
                    image
                };
            if let Some((index, pass)) = blank_vector {
                if planes.is_empty() {
                    planes.push(Vec::new());
                }
                selected.insert(index, pass);
                planes.insert(index, vec![[0.; 4]; image.pixel_count()]);
            }
            let derived = (layer.export.then_some(explicit).flatten().unwrap_or_default().iter())
                .filter_map(|&spec| {
                    let transmittance = |a: f32| if a.is_finite() { (1.0 - a).clamp(0.0, 1.0) } else { 0.0 };
                    let sample: fn(f32) -> f32 = match spec.0 {
                        "alpha" => |a| if a.is_finite() { a.clamp(0.0, 1.0) } else { 0.0 },
                        "transmittance" => transmittance,
                        "holdout" if layer_has_holdout(engine, layer.handle) => transmittance,
                        "holdout" => |_| 0.0,
                        _ => return None,
                    };
                    let pixel = if image.linear.len() == image.pixel_count() {
                        image.linear.iter().map(|p| [sample(p[3]), 0., 0., 1.]).collect()
                    } else {
                        image.rgba.as_chunks::<4>().0.iter()
                            .map(|p| [sample(f32::from(p[3]) / 255.0), 0., 0., 1.]).collect()
                    };
                    Some(ExportPass { layer: layer.name.clone(), pass: explicit_pass(spec), pixel, metadata: Vec::new() })
                })
                .collect::<Vec<_>>();
            if let Some(plane) = super::freestyle::apply(
                engine,
                &mut image,
                &layer.name,
                layer.export,
                requested.contains(&(
                    layer.name.as_str(),
                    ba_core::dom::render::freestyle::PASS_NAME,
                )),
            )? {
                if layer.export {
                    exr_passes.push(plane);
                } else {
                    composite_inputs.push(plane);
                }
            }
            render_ms += image.render_ms;
            elapsed_ms += image.elapsed_ms;
            if image.linear.is_empty() && (layer.export || plan.is_some()) {
                image.linear = image
                    .rgba
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|p| {
                        let a = f32::from(p[3]) / 255.;
                        [
                            super::srgb_to_linear(p[0]) * a,
                            super::srgb_to_linear(p[1]) * a,
                            super::srgb_to_linear(p[2]) * a,
                            a,
                        ]
                    })
                    .collect();
            }
            engine.editor_cache_render_layer(scene, layer.handle, &image);
            let mut crypto_metadata = std::collections::HashMap::new();
            for (j, pass) in selected.into_iter().enumerate() {
                if j > 0 && let Some(plane) = planes.get(j).filter(|p| !p.is_empty()) {
                    engine.editor_cache_render_pass(scene, layer.handle, &pass.name, plane);
                }
                let comp = needed(pass) && !(i == primary && j == 0);
                let export_pass = layer.export && pass.configured;
                if !export_pass && !comp {
                    continue;
                }
                let pixels = if j != 0 {
                    std::mem::take(&mut planes[j])
                } else if i != primary {
                    std::mem::take(&mut image.linear)
                } else {
                    image.linear.clone()
                };
                if pixels.is_empty() {
                    continue;
                }
                let metadata = if export_pass && pass.kind.starts_with("crypto_") {
                    match crypto_metadata.entry(pass.kind) {
                        std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                        std::collections::hash_map::Entry::Vacant(entry) => {
                            let name = format!("{}.{}", layer.name, pass.name.trim_end_matches(|c: char| c.is_ascii_digit()));
                            entry.insert(engine.cryptomatte_metadata(&name).map_err(render_err)?)
                        }
                    }.to_vec()
                } else {
                    Vec::new()
                };
                let product = ExportPass {
                    layer: layer.name.clone(),
                    pass: pass.clone(),
                    pixel: pixels,
                    metadata,
                };
                if export_pass {
                    exr_passes.push(product);
                } else {
                    composite_inputs.push(product);
                }
            }
            exr_passes.extend(derived);
            if i == primary {
                out = Some(image);
            }
        }
        Ok(())
    })();
    let restored = checkpoint
        .as_ref()
        .map(|checkpoint| engine.restore(checkpoint))
        .transpose()
        .map_err(render_err);
    receipt?;
    restored?;
    let mut image = out.expect("primary view layer always rendered");
    image.render_ms = render_ms;
    image.elapsed_ms = elapsed_ms;
    if let Some(plan) = plan {
        composite_inputs.append(&mut exr_passes);
        let inputs = Inputs {
            layers: &composite_inputs,
            primary: &primary_name,
            combined: &image.linear,
        };
        let mut profile = matches!(editor, Some(super::NodeEditorRender::Viewer(_)))
            .then(ba_core::dom::NodeProfile::new);
        let products = plan.apply_all(
            &inputs,size[0],size[1],profile.as_mut(),false,|| super::scene_display_view(engine).map(|(view,_)| view).map_err(render_err),
        );
        if let Some(profile) = profile {
            engine.editor_set_compositor_profile(profile);
        }
        let compositor::Products { composite, warnings } = products?;
        for message in warnings {
            warn(format!("Compositor: {message}"));
        }
        if let Some(composite) = composite {
                if [composite.width, composite.height] != size
                    || composite.pixels.len() != image.pixel_count()
                {
                    return Err(io_err(
                        "Compositor output does not match the render canvas",
                        "",
                    ));
                }
                image.linear = composite.pixels;
                image.rgba.clear();
                if export {
                    exr_passes.push(ExportPass {
                        layer: "Composite".into(),
                        pass: Pass::standard(&LAYER_PASSES[0]),
                        pixel: image.linear.clone(),
                        metadata: Vec::new(),
                    });
                }
        }
        for plane in composite_inputs {
            if plane.pass.configured
                && layers
                    .iter()
                    .any(|layer| layer.name == plane.layer && layer.export)
            {
                exr_passes.push(plane);
            }
        }
    }
    Ok(Products {
        image,
        exr_passes,
        layers: rendered_layers,
    })
}

pub(crate) fn load_node_editor_exr(
    engine: &mut NativeEngine, scene: Handle, bytes: &[u8], heap: u64,
) -> Result<(), CommandError> {
    use exr::{meta::MetaData, prelude::{ReadChannels, ReadLayers}};
    use std::io::Cursor;
    let error = |message: &str| io_err(format!("Invalid Blender render cache: {message}"), "Recreate the Blender render cache.");
    let meta = MetaData::read_from_buffered(Cursor::new(bytes), false).map_err(|e| error(&e.to_string()))?;
    let mut budget = heap.saturating_sub(bytes.len() as u64);
    for header in &meta.headers {
        let dims = header.data_window().size;
        // Space for the EXR's scalar planes and repacking those planes into RGBA.
        let extent = (dims.x() as u64).checked_mul(dims.y() as u64)
            .and_then(|n| n.checked_mul(header.channels.list.len() as u64))
            .and_then(|n| n.checked_mul(20));
        budget = extent.and_then(|n| budget.checked_sub(n)).ok_or_else(|| error("decoded image exceeds script memory limit"))?;
    }
    let image = exr::prelude::read().no_deep_data().largest_resolution_level()
        .all_channels().all_layers().all_attributes().from_buffered(Cursor::new(bytes))
        .map_err(|e| error(&e.to_string()))?;
    let scene_record = engine.value(scene).map_err(render_err)?;
    let mut views = Vec::new();
    let mut add_view = |name: String| {
        if !name.is_empty() && !views.contains(&name) { views.push(name); }
    };
    for header in &meta.headers {
        if let Some(names) = &header.own_attributes.multi_view_names {
            for name in names { add_view(name.to_string()); }
        }
        if let Some(name) = &header.own_attributes.view_name { add_view(name.to_string()); }
    }
    if scene_record.int("r.scemode") & (1 << 21) != 0 {
        for view in scene_record.list("r.views").filter(|v| v.int("viewflag") & 1 == 0) {
            add_view(view.string("name").to_owned());
        }
    }
    if views.is_empty() { views.push(String::new()); }
    let layer_count = scene_record.list("view_layers").count();
    let backend = scene_record.string("r.engine").to_owned();
    let layers = engine.collection_items(scene, "view_layers").map_err(render_err)?;
    engine.editor_clear_render_passes(scene);
    for handle in layers {
        let name = engine.value(handle).map_err(render_err)?.string("name").to_owned();
        let mut layer = Layer { handle, name, passes: Vec::new(), enabled: true, export: false };
        layer.load(engine, &backend)?;
        for (index, view) in views.iter().enumerate() {
        let mut planes = std::collections::HashMap::new();
        let mut frame_size = None;
        for pass in &layer.passes {
            let key = format!("{}.{}", layer.name, pass.name);
            let key_view = (!view.is_empty()).then(|| format!("{key}.{view}"));
            let part_view = (!view.is_empty()).then(|| format!("{key}-{view}"));
            let mut pixels = None;
            for source in &image.layer_data {
                let [w, h] = [source.size.width(), source.size.height()];
                let size = [w as u32, h as u32];
                if frame_size.is_some_and(|s| s != size) { continue; }
                let part = source.attributes.layer_name.as_ref();
                let part_eye = source.attributes.view_name.as_ref();
                if part_eye.is_some_and(|name| !name.eq(view.as_str())) { continue; }
                let plain = index == 0 || part_eye.is_some();
                let multipart = part.is_some_and(|p| {
                    (plain && p.eq(key.as_str())) ||
                        key_view.as_ref().is_some_and(|v| p.eq(v.as_str())) ||
                        part_view.as_ref().is_some_and(|v| p.eq(v.as_str()))
                });
                let mut channels = [None; 4];
                for (index, ch) in pass.channels.chars().enumerate() {
                    let mut letter_buf = [0; 4];
                    let letter: &str = ch.encode_utf8(&mut letter_buf);
                    let full = format!("{key}.{ch}");
                    let full_view = key_view.as_ref().map(|v| format!("{v}.{ch}"));
                    let short_view = (layer_count == 1 && !view.is_empty()).then(|| format!("{}.{view}.{ch}", pass.name));
                    let unnamed = (plain && layer_count == 1).then(|| format!("{}.{ch}", pass.name));
                    channels[index] = source.channel_data.list.iter().find(|c| {
                        full_view.as_ref().is_some_and(|s| c.name.eq(s.as_str())) ||
                            short_view.as_ref().is_some_and(|s| c.name.eq(s.as_str()))
                    }).or_else(|| source.channel_data.list.iter().find(|c| {
                        (plain && c.name.eq(full.as_str())) || (multipart && c.name.eq(letter)) ||
                            unnamed.as_ref().is_some_and(|s| c.name.eq(s.as_str()))
                    }));
                }
                if !channels[..pass.channels.len()].iter().all(|c| c.is_some_and(|c| c.sample_data.len() == w * h)) { continue; }
                let mut decoded = vec![[0., 0., 0., 1.]; w * h];
                for (i, c) in channels.into_iter().enumerate() {
                    if let Some(c) = c {
                        for (pixel, value) in decoded.iter_mut().zip(c.sample_data.values_as_f32()) { pixel[i] = value; }
                    }
                }
                frame_size = Some(size);
                pixels = Some(decoded);
                break;
            }
            if let Some(pixels) = pixels { planes.insert(pass.name.clone(), pixels); }
        }
        if let Some(size) = frame_size { engine.editor_replace_render_passes(scene, handle, view, size, planes); }
        }
    }
    Ok(())
}

fn decode(
    bytes: &[u8],
    [w, h]: [u32; 2],
    passes: &[&Pass],
) -> Result<Vec<Vec<[f32; 4]>>, CommandError> {
    use exr::prelude::{ReadChannels, ReadLayers};
    let error = |message: &str| {
        io_err(
            format!("Invalid Cycles pass EXR: {message}"),
            "Use the Cycles worker from the same Baku build.",
        )
    };
    let image = exr::prelude::read()
        .no_deep_data()
        .largest_resolution_level()
        .all_channels()
        .first_valid_layer()
        .all_attributes()
        .from_buffered(std::io::Cursor::new(bytes))
        .map_err(|e| error(&e.to_string()))?;
    if image.layer_data.size.width() != w as usize || image.layer_data.size.height() != h as usize {
        return Err(error("dimensions differ from the render"));
    }
    let channels = &image.layer_data.channel_data.list;
    if channels.len() != passes.iter().map(|p| p.channels.len()).sum::<usize>() {
        return Err(error("unexpected number of channels"));
    }
    passes
        .iter()
        .enumerate()
        .map(|(index, pass)| {
            let len = w as usize * h as usize;
            let mut pixels = vec![[0., 0., 0., 1.]; len];
            for (component, channel) in pass.channels.chars().enumerate() {
                let key = format!("p{index}.{channel}");
                let data = channels
                    .iter()
                    .find(|ch| ch.name.eq(key.as_str()))
                    .ok_or_else(|| {
                        error(&format!(
                            "pass '{}' is missing channel {channel}",
                            pass.name
                        ))
                    })?;
                if data.sample_data.len() != len {
                    return Err(error("wrong channel length"));
                }
                for (pixel, sample) in pixels.iter_mut().zip(data.sample_data.values_as_f32()) {
                    pixel[component] = sample;
                }
            }
            Ok(pixels)
        })
        .collect()
}

pub(super) fn apply_combined_color_mode(planes: &mut [ExportPass], mode: &str) {
    for plane in planes.iter_mut().filter(|plane| plane.pass.kind == "combined") {
        match mode {
            "BW" => {
                plane.pass.channels = "Y";
                for p in &mut plane.pixel {
                    p[0] = 0.2126 * p[0] + 0.7152 * p[1] + 0.0722 * p[2];
                }
            }
            "RGB" => plane.pass.channels = "RGB",
            _ => {}
        }
    }
}

fn multilayer_attrs(bounds:exr::prelude::IntegerBounds) -> exr::prelude::ImageAttributes {
    use exr::prelude::*;
    let mut attrs=ImageAttributes::new(bounds);
    attrs.chromaticities=Some(ba_imaging::rec709_chromaticities());
    attrs.other.insert(Text::from("BlenderMultiChannel"),AttributeValue::Text(Text::from("Blender V2.55.1 and newer")));
    attrs
}

type FlatChannels=exr::prelude::AnyChannels<exr::prelude::FlatSamples>;

fn exr_part(
    size:(usize,usize),origin:[i32;2],name:&str,view:Option<&str>,data:bool,
    codec:ba_imaging::ExrCodec,channels:FlatChannels,
) -> exr::prelude::Layer<FlatChannels> {
    use exr::prelude::*;
    let mut attrs=LayerAttributes::named(Text::from_slice_unchecked(name.as_bytes()));
    attrs.layer_position=Vec2(origin[0],origin[1]);
    attrs.view_name=view.map(|view|Text::from_slice_unchecked(view.as_bytes()));
    attrs.other.insert(Text::from("colorInteropID"),AttributeValue::Text(Text::from(if data {"data"}else{"lin_rec709_scene"})));
    let compression=if data&&matches!(codec,ba_imaging::ExrCodec::Dwaa|ba_imaging::ExrCodec::Dwab) {
        Compression::ZIP16
    }else{codec.to_exr_compression()};
    Layer::new(size,attrs,Encoding {compression,..Encoding::SMALL_LOSSLESS},channels)
}

fn write_multilayer(
    attrs:exr::prelude::ImageAttributes,layers:exr::prelude::Layers<FlatChannels>,
) -> Result<Vec<u8>,CommandError> {
    use exr::prelude::*;
    if layers.is_empty() {return Err(io_err("Multilayer EXR requires at least one pass",""));}
    ba_imaging::encode_exr_flat_layers(&Image::from_layers(attrs, layers))
        .map_err(|e|io_err(format!("Multilayer EXR encode: {e}"),""))
}

pub(super) fn encode_editor_exr(
    passes:&[ba_core::dom::media::EditorRenderPass],
    depth:ba_imaging::ExrDepth,codec:ba_imaging::ExrCodec,only_view:Option<&str>,
) -> Result<Vec<u8>,CommandError> {
    use exr::prelude::*;
    use ba_core::dom::media::{EditorRenderPass,RenderChannel};
    let Some(first)=passes.first() else {return Err(io_err("No render passes to save",""));};
    let [width,height]=first.display_size.map(|x|x as usize);
    let [x,y]=first.display_origin;
    let attrs=multilayer_attrs(IntegerBounds {position:Vec2(x,y),size:Vec2(width,height)});
    let mut layers=Layers::new();
    for EditorRenderPass {layer,pass,view,pixels,channels,data_origin,data,..} in passes {
        if only_view.is_some_and(|only|!view.is_empty()&&view!=only) {continue;}
        let size=(pixels.width as usize,pixels.height as usize);
        let half=depth==ba_imaging::ExrDepth::Half&&!*data;
        let label=if layer.is_empty(){pass.to_owned()}else{format!("{layer}.{pass}")};
        let mut names=SmallVec::new();
        for (component,channel) in channels {
            let collect=|values:&mut dyn Iterator<Item=f32>|if half {
                FlatSamples::F16(values.map(f16::from_f32).collect())
            }else{FlatSamples::F32(values.collect())};
            let samples=match channel {
                RenderChannel::Rgba(index)=>collect(&mut pixels.rgba.chunks_exact(size.0*4).rev()
                    .flat_map(|row|row.chunks_exact(4).map(move|pixel|pixel[*index]))),
                RenderChannel::Plane(data)=>collect(&mut data.iter().copied()),
                RenderChannel::Unsigned(data)=>FlatSamples::U32(data.clone()),
            };
            let channel=if only_view.is_none()&&!view.is_empty() {
                format!("{label}.{view}.{component}")
            }else{format!("{label}.{component}")};
            let mut channel=AnyChannel::new(Text::from_slice_unchecked(channel.as_bytes()),samples);
            channel.quantize_linearly=false;
            names.push(channel);
        }
        let part=if only_view.is_none()&&!view.is_empty(){format!("{label}.{view}")}else{label};
        let view=(only_view.is_none()&&!view.is_empty()).then_some(view.as_str());
        layers.push(exr_part(size,*data_origin,&part,view,*data,codec,AnyChannels::sort(names)));
    }
    write_multilayer(attrs,layers)
}

pub(super) fn encode_exr(
    passes: Vec<ExportPass>,
    canvas: [u32; 2],
    crop: Option<[u32; 4]>,
    data_window: Option<[u32; 4]>,
    depth: ba_imaging::ExrDepth,
    codec: ba_imaging::ExrCodec,
) -> Result<Vec<u8>, CommandError> {
    encode_exr_borrowed(passes.iter().map(|plane| ("", plane)), &[], canvas, crop, data_window, depth, codec, None)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn encode_exr_borrowed<'a>(
    passes: impl IntoIterator<Item = (&'a str, &'a ExportPass)>,
    views: &[String],
    canvas: [u32; 2],
    crop: Option<[u32; 4]>,
    data_window: Option<[u32; 4]>,
    depth: ba_imaging::ExrDepth,
    codec: ba_imaging::ExrCodec,
    simple_color_mode: Option<&str>,
) -> Result<Vec<u8>, CommandError> {
    use exr::prelude::*;
    let [x, y, w, h] = crop.or(data_window).unwrap_or([0, 0, canvas[0], canvas[1]]);
    let window = if crop.is_some() { [w, h] } else { canvas };
    let bounds = IntegerBounds::from_dimensions((window[0] as usize, window[1] as usize));
    let simple = simple_color_mode.is_some();
    let mut attrs = if simple {
        let mut attrs = ImageAttributes::new(bounds);
        attrs.chromaticities = Some(ba_imaging::rec709_chromaticities());
        attrs
    } else { multilayer_attrs(bounds) };
    let mut groups = Vec::<(String, bool, SmallVec<[AnyChannel<FlatSamples>; 4]>)>::new();
    let mut index = std::collections::HashMap::new();
    let mut seen_views = std::collections::HashSet::new();
    for (view, plane) in passes {
        if simple && (plane.pass.kind != "combined" || !seen_views.insert(view)) { continue; }
        for (key, value) in &plane.metadata {
            attrs.other.insert(Text::from_slice_unchecked(key.as_bytes()), AttributeValue::Text(Text::from_slice_unchecked(value.as_bytes())));
        }
        let label = if simple { String::new() } else { format!("{}.{}", plane.layer, plane.pass.name) };
        let half = depth == ba_imaging::ExrDepth::Half && !plane.pass.data;
        let i = *index.entry(label.clone()).or_insert_with(|| {
            let i = groups.len();
            groups.push((label.clone(), plane.pass.data, SmallVec::new()));
            i
        });
        let channels = &mut groups[i].2;
        let channel_names = match simple_color_mode {
            Some("BW") => "Y",
            Some("RGB") => "RGB",
            _ => plane.pass.channels,
        };
        for (channel, name) in channel_names.chars().enumerate() {
            let samples = (y..y + h).flat_map(|row| {
                let start = (row as usize * canvas[0] as usize) + x as usize;
                plane.pixel[start..start + w as usize]
                    .iter()
                    .map(move |p| if simple_color_mode == Some("BW") { 0.2126 * p[0] + 0.7152 * p[1] + 0.0722 * p[2] } else { p[channel] })
            });
            let samples = if half {
                FlatSamples::F16(samples.map(f16::from_f32).collect())
            } else {
                FlatSamples::F32(samples.collect())
            };
            let name = if simple {
                if views.first().is_some_and(|name| name == view) { name.to_string() } else { format!("{view}.{name}") }
            } else if view.is_empty() {
                format!("{label}.{name}")
            } else {
                format!("{label}.{view}.{name}")
            };
            let mut channel = AnyChannel::new(Text::from_slice_unchecked(name.as_bytes()), samples);
            channel.quantize_linearly = false;
            channels.push(channel);
        }
    }
    let mut layers = Layers::new();
    let view_names: Option<Vec<Text>> = (!views.is_empty()).then(|| views.iter()
        .map(|name| Text::from_slice_unchecked(name.as_bytes())).collect());
    let origin = if crop.is_none() { [x as i32, y as i32] } else { [0, 0] };
    for (label, data, channels) in groups {
        let mut part = exr_part((w as usize, h as usize), origin, &label, None, data, codec, AnyChannels::sort(channels));
        part.attributes.multi_view_names = view_names.clone();
        layers.push(part);
    }
    write_multilayer(attrs,layers)
}

#[cfg(test)]
mod tests {
    use super::*;
    use exr::prelude::{ReadChannels, ReadLayers};

    #[test]
    fn parity_render_named_layer_does_not_change_active_layer() {
        use ba_core::dom::Kind;
        use serde_json::json;

        let mut engine = NativeEngine::new().unwrap();
        let scene = engine.active_scene().unwrap();
        let camera = engine.create(Kind::Camera, "Parity Camera").unwrap();
        let camera = engine.create_object("Parity Camera", Some(camera)).unwrap();
        engine.set_ptr(scene, "camera", Some(camera)).unwrap();
        engine.set_vec(camera, "location", &[0., 0., 5.]).unwrap();
        let original = engine.view_layer().unwrap();
        let secondary = engine.new_view_layer(scene, "Secondary").unwrap();
        engine.set_bool(secondary, "use", false).unwrap();
        let _selection = SelectionGuard::apply(&json!({"view_layer": "Secondary"}), false).unwrap();
        let saved = engine.checkpoint();
        let products = render(
            &mut engine,
            None,
            "BLENDER_WORKBENCH",
            [8, 8],
            Duration::from_secs(1),
            false,
            None,
            None,
            |engine, _| engine.render_workbench(8, 8).map(|image| (image, Vec::new())).map_err(render_err),
        )
        .unwrap();
        assert_eq!(products.layers, ["Secondary"]);
        assert_eq!(products.image.pixel_count(), 64);
        assert_eq!(engine.view_layer().unwrap(), original);
        assert_eq!(engine.exact_save(), saved.exact_save());
    }

    #[test]
    fn cycles_motion_blur_preserves_zero_vector_plane() {
        use ba_core::dom::Kind;
        let mut engine = NativeEngine::new().unwrap();
        let scene = engine.active_scene().unwrap();
        let layer = engine.view_layer().unwrap();
        let camera = engine.create(Kind::Camera, "Camera").unwrap();
        let camera = engine.create_object("Camera", Some(camera)).unwrap();
        engine.set_ptr(scene, "camera", Some(camera)).unwrap();
        engine.set_vec(camera, "location", &[0., 0., 5.]).unwrap();
        engine.set_bool(scene, "render.use_motion_blur", true).unwrap();
        // The stand-in draw below returns only a beauty image, not Cycles denoising passes.
        engine.set_bool(scene, "cycles.use_denoising", false).unwrap();
        engine.set_bool(layer, "use_pass_vector", true).unwrap();
        let products = render(
            &mut engine, None, "CYCLES", [2, 2], Duration::from_secs(1), true, None, None,
            |engine, passes| {
                assert!(passes.iter().all(|(kind, _)| *kind != "vector"));
                engine.render_workbench(2, 2).map(|image| (image, Vec::new())).map_err(render_err)
            },
        ).unwrap();
        let vector = products.exr_passes.iter().find(|pass| pass.pass.name == "Vector").unwrap();
        assert_eq!(vector.pass.channels, "XYZW");
        assert_eq!(vector.pixel, [[0.; 4]; 4]);
    }

    #[test]
    fn parity_render_stock_layer_pass_names_precision_and_pixels() {
        let passes = vec![
            ExportPass {
                layer: "Primary".into(),
                pass: Pass::standard(&LAYER_PASSES[0]),
                pixel: vec![[0.574026, 0.574026, 0.574026, 1.], [0.; 4]],
                metadata: Vec::new(),
            },
            ExportPass {
                layer: "Secondary".into(),
                pass: Pass::standard(&LAYER_PASSES[1]),
                pixel: vec![[9.845387, 0., 0., 1.], [1.0e10, 0., 0., 1.]],
                metadata: Vec::new(),
            },
            ExportPass {
                layer: "Primary".into(),
                pass: Pass {
                    name: "Tint".into(),
                    kind: "aov_color",
                    channels: "RGBA",
                    data: false,
                    configured: true,
                },
                pixel: vec![[0.25, 0.5, 0.75, 1.], [0.; 4]],
                metadata: Vec::new(),
            },
            ExportPass {
                layer: "Primary".into(),
                pass: Pass {
                    name: "Scalar".into(),
                    kind: "aov_value",
                    channels: "X",
                    data: true,
                    configured: true,
                },
                pixel: vec![[0.375, 0., 0., 1.], [0.; 4]],
                metadata: Vec::new(),
            },
        ];
        let exr = encode_exr(
            passes,
            [2, 1],
            None,
            Some([0, 0, 1, 1]),
            ba_imaging::ExrDepth::Half,
            ba_imaging::ExrCodec::Zip,
        )
        .unwrap();
        let image = exr::prelude::read()
            .no_deep_data()
            .largest_resolution_level()
            .all_channels()
            .all_layers()
            .all_attributes()
            .from_buffered(std::io::Cursor::new(exr))
            .unwrap();
        let samples = |part: usize, part_name: &str, channel: &str| {
            let layer = &image.layer_data[part];
            assert!(layer.attributes.layer_name.as_ref().unwrap().eq(part_name));
            assert_eq!(layer.encoding.blocks, exr::prelude::Blocks::ScanLines);
            &layer
                .channel_data
                .list
                .iter()
                .find(|ch| ch.name.eq(channel))
                .unwrap()
                .sample_data
        };
        let depth = samples(1, "Secondary.Depth", "Secondary.Depth.Z");
        assert!(matches!(depth, exr::prelude::FlatSamples::F32(_)));
        assert_eq!(depth.values_as_f32().collect::<Vec<_>>(), [9.845387]);
        let tint = samples(2, "Primary.Tint", "Primary.Tint.B");
        assert!(matches!(tint, exr::prelude::FlatSamples::F16(_)));
        assert_eq!(tint.values_as_f32().collect::<Vec<_>>(), [0.75]);
        let scalar = samples(3, "Primary.Scalar", "Primary.Scalar.X");
        assert_eq!(scalar.values_as_f32().collect::<Vec<_>>(), [0.375]);
    }
}
