//! RNA properties with computed values or writes affecting multiple fields.
use super::{Handle, Key, NativeEngine, Record, Result, ShimError, Value, json};
use std::{collections::BTreeMap, sync::LazyLock};

type TreeMetadata = (String, String, String, bool);
type NodeMetadata = (String, f64, f64);
type Metadata = (
    BTreeMap<String, TreeMetadata>,
    BTreeMap<String, NodeMetadata>,
    BTreeMap<String, String>,
);
static METADATA: LazyLock<Metadata> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../nested/node_metadata53.json"))
        .expect("generated Blender node metadata")
});

// Blender 5.3's unconnected geometry sockets, indexed by node class, direction and identifier.
// Single-valued declarations are omitted. Load this only for an inferred-structure query.
static SOCKET_STRUCTURE: LazyLock<BTreeMap<String, [BTreeMap<String, String>; 2]>> =
    LazyLock::new(|| {
        serde_json::from_str(include_str!("../nested/socket_structure53.json"))
            .expect("generated Blender socket structures")
    });

const PREVIEW: i64 = 1;

impl NativeEngine {
    pub fn clear_preview_range(&mut self, scene: Handle) -> Result<()> {
        self.writable(scene)?;
        let record = self.value(scene)?;
        if record.ty() != "Scene" {
            return Err(ShimError::value("expected a Scene"));
        }
        let flags = record.int("r.flag") & !PREVIEW;
        self.edit(|e| {
            e.int(scene.key, "r.flag", flags)?;
            e.int(scene.key, "r.psfra", 0)?;
            e.int(scene.key, "r.pefra", 0)
        })
    }
}
const AUDIO_MUTE: i64 = 1;
const AUDIO_SYNC: i64 = 2;
const FRAME_DROP: i64 = 1 << 3;
const FIXED_THREADS: i64 = 1 << 19;

fn flag(old: i64, mask: i64, enabled: bool) -> i64 {
    if enabled { old | mask } else { old & !mask }
}

pub(super) fn get(
    engine: &NativeEngine,
    h: Handle,
    record: Record<'_>,
    path: &str,
) -> Option<Value> {
    Some(match (record.ty(), path) {
        ("Lamp", "temperature_color") => {
            let rgb = if record.int("mode") & (1 << 24) != 0 {
                crate::blend_bridge::light_temperature_rgb(record.float("temperature") as f32)
            } else {
                [1.0; 3]
            };
            json!(rgb)
        }
        ("Material", "is_grease_pencil") => json!(record.ptr("gp_style") != 0),
        ("Material", "blend_method") if record.field("surface_render_method").is_some() => {
            json!(if record.int("surface_render_method") == 1 { "BLEND" } else { "HASHED" })
        }
        ("Image", "is_multiview") => json!(
            record
                .list("views")
                .next()
                .is_some_and(|view| view.ptr("next") != 0 || !view.string("name").is_empty())
        ),
        ("Image", "is_stereo_3d") => {
            let mut left = false;
            let mut right = false;
            for view in record.list("views") {
                left |= view.string("name") == "left";
                right |= view.string("name") == "right";
            }
            json!(left && right)
        }
        ("ParticleSettings", "is_fluid") => json!((3..=12).contains(&record.int("type"))),
        ("ParticleSettings", "active_instanceweight_index") => json!(
            record
                .list("dupliweights")
                .position(|item| item.int("flag") & 1 != 0)
                .unwrap_or(0)
        ),
        ("ParticleSystem", "active_particle_target_index") => json!(
            record
                .list("targets")
                .position(|item| item.int("flag") & 1 != 0)
                .unwrap_or(0)
        ),
        ("ParticleSystem", "has_multiple_caches") => {
            json!(record.ptr("ptcaches.first") != record.ptr("ptcaches.last"))
        }
        ("ParticleSystem", "is_edited") => json!(
            record
                .follow("part")
                .is_some_and(|part| part.int("type") == 2)
                && record.int("flag") & (1 << 11) != 0
        ),
        ("ExplodeModifierData", "vertex_group") => {
            let name = record
                .int("vgroup")
                .checked_sub(1)
                .and_then(|index| usize::try_from(index).ok())
                .and_then(|index| {
                    engine
                        .handle(Key::id(h.owner()))
                        .ok()
                        .and_then(|object| engine.collection_items(object, "vertex_groups").ok())
                        .and_then(|groups| {
                            groups
                                .get(index)
                                .and_then(|&group| engine.value(group).ok())
                        })
                });
            json!(name.map_or("", |group| group.string("name")))
        }
        ("GreasePencilTimeModifierData", "frame_start" | "frame_end") => {
            json!(record.int(if path == "frame_start" {
                "sfra"
            } else {
                "efra"
            }))
        }
        ("GreasePencilOpacityModifierData", "color_factor") => json!(record.float("color_factor")),
        ("GreasePencilBuildModifierData", "time_mode") => json!(match record.int("time_mode") {
            1 => "PERCENTAGE",
            2 => "DRAWSPEED",
            _ => "FRAMES",
        }),
        ("MeshDeformModifierData", "is_bound") => json!(record.ptr("bindcagecos") != 0),
        ("SurfaceDeformModifierData", "is_bound") => json!(record.ptr("verts") != 0),
        ("CorrectiveSmoothModifierData", "is_bind") => json!(record.ptr("bind_coords") != 0),
        ("LaplacianDeformModifierData", "is_bind") => {
            json!(record.int("flag") & 1 != 0 && record.ptr("vertexco") != 0)
        }
        ("Scene", "use_preview_range") => json!(record.int("r.flag") & PREVIEW != 0),
        ("Scene", "frame_preview_start") => json!(record.int("r.psfra")),
        ("Scene", "frame_preview_end") => json!(record.int("r.pefra")),
        ("Scene", "use_audio") => json!(record.int("audio.flag") & AUDIO_MUTE == 0),
        ("Scene", "sync_mode") => json!(if record.int("audio.flag") & AUDIO_SYNC != 0 {
            "AUDIO_SYNC"
        } else if record.int("flag") & FRAME_DROP != 0 {
            "FRAME_DROP"
        } else {
            "NONE"
        }),
        ("Scene", "render.threads") => json!(if record.int("r.mode") & FIXED_THREADS != 0 {
            record.int("r.threads").max(1)
        } else {
            std::thread::available_parallelism().map_or(1, |n| n.get() as i64)
        }),
        ("Scene", "render.threads_mode") => json!(if record.int("r.mode") & FIXED_THREADS != 0 {
            "FIXED"
        } else {
            "AUTO"
        }),
        ("Scene", "render.use_spherical_stereo") => json!(record.string("r.engine") == "CYCLES"),
        ("Scene", "render.views_format") => json!(if record.int("r.views_format") == 1 {
            "MULTIVIEW"
        } else {
            "STEREO_3D"
        }),
        ("Scene", "render.views.active_index") => json!(record.int("r.actview")),
        ("bNodeTree", "bl_label" | "bl_description" | "bl_icon" | "bl_use_group_interface") => {
            let tags = METADATA.0.get(record.string("idname"))?;
            match path {
                "bl_label" => json!(tags.0),
                "bl_description" => json!(tags.1),
                "bl_icon" => json!(tags.2),
                _ => json!(tags.3),
            }
        }
        ("bNode", "color_tag") => {
            let id = record.string("idname");
            match id {
                "ShaderNodeMapRange" | "ShaderNodeMix" => {
                    let tag =
                        match super::super::generated_rna::get(record, h.owner(), "data_type")?
                            .ok()?
                            .as_str()
                        {
                            Some("VECTOR" | "FLOAT_VECTOR") => "VECTOR",
                            Some("RGBA" | "COLOR") if id == "ShaderNodeMix" => "COLOR",
                            _ => "CONVERTER",
                        };
                    json!(tag)
                }
                "CompositorNodeGroup" | "GeometryNodeGroup" | "ShaderNodeGroup" => {
                    if let Some(tree) = record.follow("id") {
                        let tag = super::super::generated_rna::get(tree, tree.old(), "color_tag")?
                            .ok()?;
                        if tag == "NONE" { json!("GROUP") } else { tag }
                    } else {
                        json!("GROUP")
                    }
                }
                _ => json!(METADATA.1.get(id)?.0),
            }
        }
        ("bNode", "height") => json!(record.float("height")),
        ("bNodeSocket", "bl_subtype_label") => json!(METADATA.2.get(record.string("idname"))?),
        ("bNodeSocket", "inferred_structure_type" | "is_icon_visible") => {
            let owner = record.file().get(h.owner())?;
            let tree = if owner.ty() == "bNodeTree" {
                owner
            } else {
                owner.follow("nodetree").or_else(|| owner.follow("compositing_node_group"))?
            };
            if path == "inferred_structure_type" {
                match tree.string("idname") {
                    "GeometryNodeTree" => (),
                    "CompositorNodeTree" => return Some(json!("SINGLE")),
                    _ => return Some(json!("DYNAMIC")),
                }
            }
            let output = record.int("in_out") == 2;
            let socket_owner = tree.list("nodes").find(|node| {
                node.list(if output { "outputs" } else { "inputs" })
                    .any(|socket| socket.old() == h.old())
            })?;
            let flags = record.int("flag");
            if path == "is_icon_visible" {
                json!(
                    flags & ((1 << 1) | (1 << 3)) == 0
                        && (socket_owner.int("flag") & (1 << 3) != 0 || flags & (1 << 14) == 0)
                )
            } else {
                let shape = record.int("display_shape");
                let id = record.string("identifier");
                let node = socket_owner.string("idname");
                let structure = match shape {
                    6 => "SINGLE",
                    0 | 2 | 7 | 8 if !tree.list("links").any(|link| {
                        [link.ptr("fromnode"), link.ptr("tonode")].contains(&socket_owner.old())
                    }) => {
                        if id == "__extend__" || matches!(node, "NodeGroupInput" | "NodeGroupOutput") {
                            "DYNAMIC"
                        } else {
                            SOCKET_STRUCTURE.get(node)
                                .and_then(|sides| sides[usize::from(output)].get(id))
                                .map_or("SINGLE", String::as_str)
                        }
                    }
                    // Dynamic socket structures depend on live node topology.
                    _ => return None,
                };
                json!(structure)
            }
        }
        ("bNode", "dimensions") => {
            // Blender computes this from the editor's runtime draw bounds, not the saved width.
            json!([0.0, 0.0])
        }
        (ty, "is_override_data") if ty.ends_with("ModifierData") => {
            json!(record.int("modifier.flag") & 1 == 0)
        }
        _ => return None,
    })
}

pub(super) fn set_packed(
    engine: &mut NativeEngine,
    h: Handle,
    row: usize,
    path: &str,
    value: &Value,
    index: Option<i32>,
) -> Result<()> {
    use crate::dom::{generated_rna, nested};
    if index.is_some_and(|index| index != 0) {
        return Err(ShimError::range("expected a scalar packed property"));
    }
    let owner = engine.handle(Key::id(h.owner()))?;
    let segment_type = match engine.value(h)?.ty() {
        "GreasePencilDashModifierSegment" => Some("GreasePencilDashModifierSegment"),
        "GreasePencilTimeModifierSegment" => Some("GreasePencilTimeModifierSegment"),
        _ => None,
    };
    if segment_type.is_some() && path == "name" {
        let name = value
            .as_str()
            .filter(|s| !s.contains('\0'))
            .ok_or_else(|| ShimError::value("expected text without NUL"))?;
        let name = &name[..name.floor_char_boundary(name.len().min(63))];
        let object = engine.value(owner)?;
        let modifier = object
            .list("modifiers")
            .find(|item| item.ptr("segments_array") == h.old())
            .ok_or_else(|| ShimError::removed("missing modifier for segment"))?;
        let names = modifier
            .array("segments_array")
            .enumerate()
            .filter(|(i, _)| *i != row)
            .map(|(_, item)| item.string("name").to_owned())
            .collect::<Vec<_>>();
        let name = nested::unique_child_name(name, 63, &names);
        engine.edit(|edit| {
            let ty = edit.value(h.key)?.ty();
            let (offset, len, stride) = nested::geometry::field_layout(edit, ty, "name")?;
            let at = row * stride + offset;
            let bytes = &mut edit.bytes_mut(h.key)?[at..at + len];
            bytes.fill(0);
            bytes[..name.len()].copy_from_slice(name.as_bytes());
            Ok(())
        })?;
    } else {
        engine.edit(|edit| {
            let file = edit.file;
            let record = file
                .get(h.owner())
                .and_then(|owner| owner.owned_at(h.old(), row))
                .ok_or_else(|| ShimError::removed("missing packed row"))?;
            generated_rna::write_inline(edit, h.key, record.ty(), row, "", record, path, value)
        })?;
    }
    if let Some(ty) = segment_type {
        engine.note_animated_write(h, path, -1);
        engine.warn_stored_rna(owner, &format!("{ty}.{path}"))?;
    }
    Ok(())
}

pub(super) fn set(engine: &mut NativeEngine, h: Handle, path: &str, value: &Value) -> Result<bool> {
    let record = engine.value(h)?;
    let boolean = || {
        value
            .as_bool()
            .ok_or_else(|| ShimError::value("expected a boolean"))
    };
    let integer = || {
        value
            .as_i64()
            .ok_or_else(|| ShimError::value("expected an integer"))
    };
    let key = h.key;
    match (record.ty(), path) {
        ("MeshAutomaskingSettings", "use_automasking_cavity" | "use_automasking_cavity_inverted") => {
            let mask = if path == "use_automasking_cavity" { 1 << 4 } else { 1 << 5 };
            let old = record.int("flags");
            let updated = if boolean()? { (old & !(3 << 4)) | mask } else { old & !mask };
            engine.edit(|edit| edit.int(key, "flags", updated))?;
        }
        ("Object", "animation_visualization.motion_path.frame_start" | "animation_visualization.motion_path.frame_end") => {
            const MAX: i64 = 1_048_574 / 2;
            let frame = integer()?.clamp(-MAX, MAX);
            let (start, end) = if path.ends_with("frame_start") {
                let start = frame.min(MAX - 1);
                (start, record.int("avs.path_ef").clamp(start + 1, MAX))
            } else {
                (record.int("avs.path_sf").min(frame - 1), frame)
            };
            engine.edit(|edit| {
                edit.int(key, "avs.path_sf", start)?;
                edit.int(key, "avs.path_ef", end)
            })?;
        }
        ("bNode", "height") => {
            let (_, min, max) = METADATA
                .1
                .get(record.string("idname"))
                .ok_or_else(|| ShimError::missing("node height limits"))?;
            let height = value
                .as_f64()
                .filter(|n| n.is_finite())
                .ok_or_else(|| ShimError::value("expected a finite height"))?
                .clamp(*min, *max);
            engine.edit(|edit| edit.floats(key, "height", &[height as f32]))?;
        }
        ("bNodeTree", "color_tag") => {
            let id = record.string("idname");
            let allowed = match value.as_str() {
                Some("ATTRIBUTE" | "GEOMETRY") => id == "GeometryNodeTree",
                Some("SHADER" | "SCRIPT") => id == "ShaderNodeTree",
                Some("DISTORT" | "FILTER" | "MATTE") => id == "CompositorNodeTree",
                Some("PATTERN" | "INTERFACE" | "GROUP") => false,
                _ => true,
            };
            if !allowed {
                return Err(ShimError::value(
                    "color tag is not available in this node tree type",
                ));
            }
            return Ok(false);
        }
        ("Scene", "use_preview_range") => {
            let enabled = boolean()?;
            let flags = flag(record.int("r.flag"), PREVIEW, enabled);
            let init = enabled && record.int("r.psfra") == 0 && record.int("r.pefra") == 0;
            let (start, end) = (record.int("r.sfra"), record.int("r.efra"));
            engine.edit(|edit| {
                if init {
                    edit.int(key, "r.psfra", start)?;
                    edit.int(key, "r.pefra", end)?;
                }
                edit.int(key, "r.flag", flags)
            })?;
        }
        ("Scene", "frame_preview_start" | "frame_preview_end") => {
            let frame = integer()?.clamp(-1_048_574, 1_048_574);
            let preview = record.int("r.flag") & PREVIEW != 0;
            let (start, end) = if path == "frame_preview_start" {
                (
                    frame,
                    record
                        .int(if preview { "r.pefra" } else { "r.efra" })
                        .max(frame),
                )
            } else {
                (
                    record
                        .int(if preview { "r.psfra" } else { "r.sfra" })
                        .min(frame),
                    frame,
                )
            };
            engine.edit(|edit| {
                edit.int(key, "r.psfra", start)?;
                edit.int(key, "r.pefra", end)
            })?;
        }
        ("Scene", "use_audio") => {
            let flags = flag(record.int("audio.flag"), AUDIO_MUTE, !boolean()?);
            engine.edit(|edit| edit.int(key, "audio.flag", flags))?;
        }
        ("Scene", "sync_mode") => {
            let (audio, drop) = match value.as_str() {
                Some("AUDIO_SYNC") => (true, record.int("flag") & FRAME_DROP != 0),
                Some("FRAME_DROP") => (false, true),
                Some("NONE") => (false, false),
                _ => return Err(ShimError::value("expected NONE, FRAME_DROP or AUDIO_SYNC")),
            };
            let audio = flag(record.int("audio.flag"), AUDIO_SYNC, audio);
            let flags = flag(record.int("flag"), FRAME_DROP, drop);
            engine.edit(|edit| {
                edit.int(key, "audio.flag", audio)?;
                edit.int(key, "flag", flags)
            })?;
        }
        ("Scene", "render.views_format") => {
            let format = match value.as_str() {
                Some("STEREO_3D") => 0,
                Some("MULTIVIEW") => 1,
                _ => return Err(ShimError::value("expected STEREO_3D or MULTIVIEW")),
            };
            let clamp =
                format == 0 && record.int("r.views_format") == 1 && record.int("r.actview") > 1;
            engine.edit(|edit| {
                if clamp {
                    edit.int(key, "r.actview", 1)?;
                }
                edit.int(key, "r.views_format", format)
            })?;
            engine.warn_stored_rna(h, path)?;
        }
        ("Scene", "render.views.active_index") => {
            let last = record.list("r.views").count().saturating_sub(1) as i64;
            let index = integer()?.clamp(0, last);
            engine.edit(|edit| edit.int(key, "r.actview", index))?;
        }
        ("SceneRenderView", "name") => {
            let name = value
                .as_str()
                .filter(|name| !name.contains('\0'))
                .ok_or_else(|| ShimError::value("expected a render view name"))?;
            let name = if name.is_empty() { "RenderView" } else { name };
            let name = &name[..name.floor_char_boundary(name.len().min(63))];
            let scene = engine.value(engine.handle(Key::id(h.owner()))?)?;
            let names = scene
                .list("r.views")
                .filter(|item| item.old() != h.old())
                .map(|item| item.string("name"))
                .collect();
            let name = super::super::ids::view_layers::unique_name(&names, name).into_owned();
            engine.edit(|edit| edit.string(key, "name", &name))?;
        }
        ("ParticleSettings", "active_instanceweight_index")
        | ("ParticleSystem", "active_particle_target_index") => {
            let field = if path == "active_instanceweight_index" {
                "dupliweights"
            } else {
                "targets"
            };
            let index =
                integer()?.clamp(0, record.list(field).count().saturating_sub(1) as i64) as usize;
            let flags = record
                .list(field)
                .enumerate()
                .map(|(slot, item)| {
                    (
                        Key::data(h.owner(), item.old()),
                        flag(item.int("flag"), 1, slot == index),
                    )
                })
                .collect::<Vec<_>>();
            engine.edit(|edit| {
                for (key, flags) in flags {
                    edit.int(key, "flag", flags)?;
                }
                Ok(())
            })?;
        }
        ("Material", "blend_method") if record.field("surface_render_method").is_some() => {
            let method = match value.as_str() {
                Some("OPAQUE" | "CLIP" | "HASHED") => 0,
                Some("BLEND") => 1,
                _ => return Err(ShimError::value("unknown material blend method")),
            };
            engine.edit(|edit| edit.int(key, "surface_render_method", method))?;
        }
        ("Material", "use_transparent_shadow") => {
            let enable = boolean()?;
            let flags = flag(record.int("blend_flag"), 1 << 6, enable);
            engine.edit(|edit| {
                edit.int(key, "blend_flag", flags)?;
                edit.int(key, "blend_shadow", if enable { 3 } else { 1 })
            })?;
            engine.warn_stored_rna(h, path)?;
        }
        ("ExplodeModifierData", "vertex_group") => {
            let name = value
                .as_str()
                .ok_or_else(|| ShimError::value("expected a group name"))?;
            let owner = engine.handle(Key::id(h.owner()))?;
            let index = engine
                .collection_items(owner, "vertex_groups")?
                .iter()
                .position(|&group| {
                    engine
                        .value(group)
                        .is_ok_and(|group| group.string("name") == name)
                })
                .map_or(0, |index| index as i64 + 1);
            engine.edit(|edit| edit.int(key, "vgroup", index))?;
            engine.warn_stored_rna(owner, "Explode.vertex_group")?;
        }
        ("GreasePencilTimeModifierData", "frame_start" | "frame_end") => {
            let frame = integer()?.clamp(-1048574, 1048574);
            let (start, end) = (record.int("sfra"), record.int("efra"));
            engine.edit(|edit| {
                if path == "frame_start" {
                    edit.int(key, "sfra", frame)?;
                    if frame >= end {
                        edit.int(key, "efra", frame)?;
                    }
                } else {
                    edit.int(key, "efra", frame)?;
                    if start >= frame {
                        edit.int(key, "sfra", frame.max(0))?;
                    }
                }
                Ok(())
            })?;
            engine.warn_stored_rna(engine.handle(Key::id(h.owner()))?, path)?;
        }
        ("GreasePencilOpacityModifierData", "color_factor") => {
            let max = if record.int("flag") & 2 != 0 { 1. } else { 2. };
            let factor = value
                .as_f64()
                .filter(|n| n.is_finite())
                .ok_or_else(|| ShimError::value("expected a finite color factor"))?
                .clamp(0., max) as f32;
            engine.edit(|edit| edit.floats(key, "color_factor", &[factor]))?;
            engine.warn_stored_rna(engine.handle(Key::id(h.owner()))?, path)?;
        }
        ("GreasePencilBuildModifierData", "time_mode") => {
            let mode = match value.as_str() {
                Some("FRAMES") => 0,
                Some("PERCENTAGE") => 1,
                Some("DRAWSPEED") if record.int("mode") != 1 => 2,
                _ => return Err(ShimError::value("invalid Grease Pencil Build timing mode")),
            };
            engine.edit(|edit| edit.int(key, "time_mode", mode))?;
            engine.warn_stored_rna(engine.handle(Key::id(h.owner()))?, path)?;
        }
        (ty, "is_active") if ty.ends_with("ModifierData") => {
            if boolean()? {
                let owner = engine.handle(Key::id(h.owner()))?;
                engine.set_active_modifier(owner, Some(h))?;
            }
        }
        (ty, "use_pin_to_last") if ty.ends_with("ModifierData") => {
            engine.set_modifier_pin_last(h, boolean()?)?;
        }
        _ => return Ok(false),
    }
    Ok(true)
}

impl NativeEngine {
    pub fn add_render_view(&mut self, scene: Handle, name: &str) -> Result<Handle> {
        self.create_render_view(scene, name, false)
    }

    pub fn add_active_render_view(&mut self, scene: Handle) -> Result<Handle> {
        self.create_render_view(scene, "RenderView", true)
    }

    fn create_render_view(&mut self, scene: Handle, name: &str, make_active: bool) -> Result<Handle> {
        self.writable(scene)?;
        if name.contains('\0') || self.value(scene)?.ty() != "Scene" {
            return Err(ShimError::value("expected a scene and render view name"));
        }
        let name = if name.is_empty() { "RenderView" } else { name };
        let name = &name[..name.floor_char_boundary(name.len().min(63))];
        let new = self.edit(|edit| {
            let record = edit.value(scene.key)?;
            let names: std::collections::HashSet<_> = record
                .list("r.views")
                .map(|view| view.string("name"))
                .collect();
            let index = names.len() as i64;
            let name = super::super::ids::view_layers::unique_name(&names, name).into_owned();
            let new = edit.add(scene.owner(), "SceneRenderView", 1)?;
            edit.string(new, "name", &name)?;
            edit.push(scene.key, "r.views", new)?;
            if make_active {
                edit.int(scene.key, "r.actview", index)?;
            }
            Ok(new)
        })?;
        self.handle(new)
    }

    pub fn active_removable_render_view(&self, scene: Handle) -> Result<Option<Handle>> {
        let record = self.value(scene)?;
        let index = record.int("r.actview");
        if index < 2 {
            return Ok(None);
        }
        record.list("r.views").nth(index as usize)
            .map(|v| self.handle(Key::data(scene.owner(), v.old())))
            .transpose()
    }

    pub fn remove_render_view(&mut self, scene: Handle, view: Handle) -> Result<()> {
        self.writable(scene)?;
        let record = self.value(scene)?;
        if record.ty() != "Scene"
            || view.owner() != scene.owner()
            || !record.list("r.views").any(|item| item.old() == view.old())
            || record.list("r.views").nth(1).is_none()
        {
            return Err(ShimError::value("cannot remove this render view"));
        }
        self.edit(|edit| {
            edit.unlink(scene.key, "r.views", view.key)?;
            edit.delete(view.key)?;
            edit.int(scene.key, "r.actview", 0)
        })
    }
}
