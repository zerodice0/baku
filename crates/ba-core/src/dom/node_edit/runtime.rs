use super::*;
use crate::dom::{media::ImagePixels, render::RenderOutput};
use std::{borrow::Cow, cell::RefCell, sync::Arc, time::Duration};

#[derive(Default)]
pub(in crate::dom) struct NodeEditorRuntime {
    insert_offsets: HashMap<(Handle, Handle), [Handle; 3]>,
    render_layers: HashMap<(Handle, Handle), HashMap<String, CachedRender>>,
    viewer: Option<(Handle, u64, Arc<ImagePixels>)>,
    samples: HashMap<Handle, (u32, u32, [f32; 4])>,
    node_color_preset: Option<String>,
    geometry_profile: Option<(u64, NodeProfile)>,
    compositor_profile: Option<(u64, NodeProfile)>,
}

#[derive(Default)]
pub struct NodeExecution {
    pub elapsed: Duration,
    pub warnings: Vec<String>,
}

pub type NodeProfile = HashMap<(u64, i64), NodeExecution>;

thread_local! {
    static GEOMETRY_PROFILE: RefCell<Option<NodeProfile>> = const { RefCell::new(None) };
}

pub(crate) fn captures_geometry_profile() -> bool {
    GEOMETRY_PROFILE.with(|profile| profile.borrow().is_some())
}

pub(crate) fn record_geometry_node(tree: u64, identifier: i64, elapsed: Duration, warning: Option<String>) {
    GEOMETRY_PROFILE.with(|profile| {
        if let Some(profile) = profile.borrow_mut().as_mut() {
            let entry = profile.entry((tree, identifier)).or_default();
            entry.elapsed += elapsed;
            if let Some(warning) = warning && !entry.warnings.contains(&warning) {
                entry.warnings.push(warning);
            }
        }
    });
}

#[derive(Default)]
struct CachedRender {
    size: [u32; 2],
    linear: Vec<[f32; 4]>,
    rgba: Vec<u8>,
    passes: HashMap<String, Vec<[f32; 4]>>,
}

impl NativeEngine {
    pub fn editor_geometry_timing_enabled(&self) -> bool {
        self.document().ids("SR").flat_map(|screen| screen.list("areabase"))
            .filter_map(|area| area.follow("spacedata.first"))
            .any(|space| space.ty() == "SpaceNode" && space.string("tree_idname") == "GeometryNodeTree"
                && space.int("overlay.flag") & (1 << 3) != 0)
    }

    pub fn editor_profile_geometry(&mut self) -> Result<()> {
        self.editor_measure_geometry(Self::depsgraph_update)
    }

    pub(in crate::dom) fn editor_measure_geometry<T>(
        &mut self, run: impl FnOnce(&mut NativeEngine) -> Result<T>,
    ) -> Result<T> {
        struct Capture;
        impl Drop for Capture {
            fn drop(&mut self) {
                GEOMETRY_PROFILE.with(|slot| { slot.take(); });
            }
        }
        if captures_geometry_profile() {
            return Err(ShimError::value("geometry node profiling is already active"));
        }
        GEOMETRY_PROFILE.with(|slot| slot.replace(Some(NodeProfile::new())));
        let _capture = Capture;
        let outcome = run(self);
        let profile = GEOMETRY_PROFILE.with(|slot| slot.take()).unwrap_or_default();
        self.node_editor_runtime.geometry_profile = Some((self.doc.plan_rev, profile));
        outcome
    }

    pub fn editor_set_compositor_profile(&mut self, profile: NodeProfile) {
        self.node_editor_runtime.compositor_profile = Some((self.doc.plan_rev, profile));
    }

    pub fn editor_node_execution(&self, node: Handle) -> Result<Option<&NodeExecution>> {
        let record = self.value(node)?;
        let tree = super::super::nested::geometry::node_tree(self, node)?;
        let (slot, key) = if self.value(tree)?.string("idname") == "CompositorNodeTree" {
            (&self.node_editor_runtime.compositor_profile, (0, record.offset() as i64))
        } else {
            (&self.node_editor_runtime.geometry_profile, (tree.old(), record.int("identifier")))
        };
        Ok(slot.as_ref().filter(|(revision, _)| *revision == self.doc.plan_rev)
            .and_then(|(_, profile)| profile.get(&key)))
    }

    pub fn editor_nodes_modifier_warnings(&self, modifier: Handle) -> Result<Vec<&str>> {
        let modifier = self.value(modifier)?;
        if modifier.ty() != "NodesModifierData" {
            return Err(ShimError::rna_type("expected a NodesModifier"));
        }
        let Some((_, profile)) = self.node_editor_runtime.geometry_profile.as_ref()
            .filter(|(revision, _)| *revision == self.doc.plan_rev) else { return Ok(Vec::new()); };
        let mut pending = modifier.follow("node_group").into_iter().collect::<Vec<_>>();
        let mut seen = std::collections::HashSet::new();
        let mut warnings = Vec::new();
        while let Some(tree) = pending.pop() {
            if !seen.insert(tree.old()) { continue; }
            for node in tree.list("nodes") {
                if let Some(execution) = profile.get(&(tree.old(), node.int("identifier"))) {
                    warnings.extend(execution.warnings.iter().map(String::as_str));
                }
                if let Some(group) = node.follow("id").filter(|group| group.ty() == "bNodeTree") {
                    pending.push(group);
                }
            }
        }
        Ok(warnings)
    }

    pub fn editor_node_timings(&self) -> impl Iterator<Item = (String, Duration)> + '_ {
        let revision = self.doc.plan_rev;
        let runtime = &self.node_editor_runtime;
        [(&runtime.geometry_profile, "Geometry"), (&runtime.compositor_profile, "Compositor")]
            .into_iter()
            .filter_map(move |(profile, label)| profile.as_ref().filter(|(rev, _)| *rev == revision)
                .map(|(_, profile)| (profile, label)))
            .flat_map(|(profile, label)| profile.iter().map(move |(&(tree, node), time)| {
                (format!("{label} {tree:x}:{node}"), time.elapsed)
            }))
    }

    pub fn editor_active_node_color_preset(&self) -> Option<&str> {
        self.node_editor_runtime.node_color_preset.as_deref()
    }

    pub fn editor_set_active_node_color_preset(&mut self, name: Option<String>) {
        self.node_editor_runtime.node_color_preset = name;
    }

    pub fn editor_set_insert_offset(&mut self, space: Handle, tree: Handle, nodes: [Handle; 3]) {
        self.node_editor_runtime.insert_offsets.insert((space, tree), nodes);
    }

    pub fn editor_take_insert_offset(&mut self, space: Handle, tree: Handle) -> Option<[Handle; 3]> {
        self.node_editor_runtime.insert_offsets.remove(&(space, tree))
    }

    pub fn editor_translate_local_nodes(&mut self, deltas: &[(Handle, [f32; 2])]) -> Result<()> {
        if deltas.is_empty() { return Ok(()); }
        self.edit(|edit| {
            for &(node, [dx, dy]) in deltas {
                let [x, y] = edit.value(node.key)?.floats::<2>("location");
                edit.floats(node.key, "location", &[x + dx, y + dy])?;
            }
            Ok(())
        })
    }

    pub fn editor_cache_render_layer(&mut self, scene: Handle, layer: Handle, frame: &RenderOutput) {
        self.editor_invalidate_viewer();
        let view = crate::dom::render::active_render_view(self.value(scene).ok()).unwrap_or("").to_owned();
        let cached = self.node_editor_runtime.render_layers.entry((scene, layer)).or_default().entry(view).or_default();
        cached.size = [frame.width, frame.height];
        cached.passes.clear();
        if frame.linear.is_empty() {
            cached.rgba.clone_from(&frame.rgba);
            cached.linear = Vec::new();
        } else {
            cached.linear.clone_from(&frame.linear);
            cached.rgba = Vec::new();
        }
    }

    pub fn editor_clear_render_passes(&mut self, scene: Handle) {
        self.node_editor_runtime.render_layers.retain(|(owner, _), _| *owner != scene);
        self.editor_invalidate_viewer();
    }

    pub fn editor_replace_render_passes(&mut self, scene: Handle, layer: Handle, view: &str, size: [u32; 2], mut passes: HashMap<String, Vec<[f32; 4]>>) {
        let linear = passes.remove("Combined").unwrap_or_default();
        self.node_editor_runtime.render_layers.entry((scene, layer)).or_default()
            .insert(view.to_owned(), CachedRender { size, linear, rgba: Vec::new(), passes });
    }

    pub fn editor_cache_render_pass(&mut self, scene: Handle, layer: Handle, name: &str, pixels: &[[f32; 4]]) {
        let view = crate::dom::render::active_render_view(self.value(scene).ok()).unwrap_or("").to_owned();
        if let Some(cached) = self.node_editor_runtime.render_layers.get_mut(&(scene, layer)).and_then(|views| views.get_mut(view.as_str())) {
            cached.passes.insert(name.to_owned(), pixels.to_vec());
        }
    }

    pub fn editor_cached_render_pass(&self, scene: Handle, layer: Handle, pass: &str) -> Option<([u32; 2], Cow<'_, [[f32; 4]]>)> {
        let view = crate::dom::render::active_render_view(self.value(scene).ok()).unwrap_or("");
        self.editor_cached_render_pass_for_view(scene, layer, view, pass)
    }

    pub fn editor_cached_render_pass_for_view(&self, scene: Handle, layer: Handle, view: &str, pass: &str) -> Option<([u32; 2], Cow<'_, [[f32; 4]]>)> {
        let frame = self.node_editor_runtime.render_layers.get(&(scene, layer))?.get(view)?;
        if pass != "Combined" {
            return Some((frame.size, Cow::Borrowed(frame.passes.get(pass)?.as_slice())));
        }
        let linear = if frame.linear.is_empty() {
            if frame.rgba.is_empty() { return None; }
            Cow::Owned(frame.rgba.chunks_exact(4).map(|p| {
                let a = f32::from(p[3]) / 255.;
                let linear = |c: u8| {
                    let c = f32::from(c) / 255.;
                    (if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }) * a
                };
                [linear(p[0]), linear(p[1]), linear(p[2]), a]
            }).collect())
        } else { Cow::Borrowed(frame.linear.as_slice()) };
        Some((frame.size, linear))
    }

    pub fn editor_viewer_size(&self) -> Option<(f32, f32)> {
        let (_, revision, image) = self.node_editor_runtime.viewer.as_ref()?;
        (*revision == self.doc.plan_rev).then_some((image.width as f32, image.height as f32))
    }

    pub fn editor_current_viewer_pixels(&self) -> Option<Arc<ImagePixels>> {
        let (_, revision, image) = self.node_editor_runtime.viewer.as_ref()?;
        (*revision == self.doc.plan_rev).then(|| Arc::clone(image))
    }

    pub fn editor_viewer_pixels(&self, tree: Handle) -> Option<Arc<ImagePixels>> {
        let (stored, revision, image) = self.node_editor_runtime.viewer.as_ref()?;
        (*stored == tree && *revision == self.doc.plan_rev).then(|| Arc::clone(image))
    }

    pub fn editor_set_viewer_pixels(&mut self, tree: Handle, image: ImagePixels) -> Arc<ImagePixels> {
        let image = Arc::new(image);
        self.node_editor_runtime.viewer = Some((tree, self.doc.plan_rev, Arc::clone(&image)));
        image
    }

    pub fn editor_invalidate_viewer(&mut self) {
        self.node_editor_runtime.viewer = None;
        self.node_editor_runtime.samples.clear();
    }

    pub fn editor_set_viewer_sample(&mut self, space: Handle, sample: Option<(u32, u32, [f32; 4])>) {
        if let Some(sample) = sample { self.node_editor_runtime.samples.insert(space, sample); }
        else { self.node_editor_runtime.samples.remove(&space); }
    }

    pub fn editor_viewer_sample(&self, space: Handle) -> Option<(u32, u32, [f32; 4])> {
        self.node_editor_runtime.samples.get(&space).copied()
    }
}
