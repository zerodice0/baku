use super::{Handle, Key, Kind, NativeEngine, Result, ShimError, library};
use ba_blend::Value;
use std::{collections::HashSet, time::{Duration, Instant}};

pub(super) type ModeTransferView = (Handle, Instant, Duration, Option<[f32; 3]>);

impl NativeEngine {
    /// The most recent mode transfer's target, flash start and duration, and paint orbit pivot.
    /// A zero duration suppresses the flash; the pivot remains available after the flash ends.
    pub fn object_mode_transfer_view(&self) -> Option<(Handle, Instant, Duration, Option<[f32; 3]>)> {
        self.mode_transfer_view.filter(|(object, ..)| self.value(*object).is_ok())
    }

    pub fn object_record_mode_transfer_view(&mut self, object: Handle, flash: bool, pivot: Option<[f32; 3]>) {
        let duration = if flash { Duration::from_millis(550) } else { Duration::ZERO };
        self.mode_transfer_view = Some((object, Instant::now(), duration, pivot));
    }
    pub fn object_ocean_cached(&mut self, modifier: Handle, cached: bool) -> Result<()> {
        self.writable(modifier)?;
        self.edit(|edit| {
            edit.ptr(modifier.key, "ocean", 0)?;
            edit.ptr(modifier.key, "oceancache", 0)?;
            edit.int(modifier.key, "cached", i64::from(cached))
        })
    }

    pub fn object_ocean_times(&self, object: Handle, modifier: Handle, first: i32, last: i32) -> Result<Vec<f32>> {
        let frames = i64::from(last) - i64::from(first) + 1;
        if !(1..=100_000).contains(&frames) {
            return Err(ShimError::range("Ocean frame count limit"));
        }
        let row = self.value(modifier)?;
        let mut time = row.float("time");
        let Some(data) = ba_anim::action::anim_data(self.value(object)?) else {
            return Ok(vec![time; frames as usize]);
        };
        let file = self.document();
        let actions: Vec<_> = file.actions().collect();
        let stacks = ba_anim::fmodifier::stacks(file, &actions);
        let base = ba_anim::action::Values::new();
        let name = row.string("modifier.name").replace('\\', "\\\\").replace('"', "\\\"");
        let path = (format!("modifiers[\"{name}\"].time"), 0);
        (first..=last).map(|frame| {
            let values = ba_anim::action::evaluate_with(&data, &actions, frame as f32, &base, &stacks)
                .map_err(|err| ShimError::invalid(err.to_string()))?;
            if let Some(&sample) = values.get(&path) { time = sample; }
            Ok(time)
        }).collect()
    }

    pub fn object_lightprobe_cache_free(&mut self, objects: &[Handle]) -> Result<()> {
        let mut seen = HashSet::new();
        let objects = objects.iter().copied().filter(|&object| self.writable(object).is_ok() && seen.insert(object.old())).collect::<Vec<_>>();
        self.edit(|edit| {
            for object in objects {
                let Some(cache) = edit.value(object.key)?.follow("lightprobe_cache") else { continue; };
                let mut deleted = HashSet::new();
                if cache.int("shared") == 0 && let Some(grid) = cache.follow("grid_static_cache") {
                    for field in [
                        "block_infos", "baking.L0", "baking.L1_a", "baking.L1_b", "baking.L1_c",
                        "baking.validity", "baking.virtual_offset", "irradiance.L0", "irradiance.L1_a",
                        "irradiance.L1_b", "irradiance.L1_c", "visibility.L0", "visibility.L1_a",
                        "visibility.L1_b", "visibility.L1_c", "connectivity.validity", "surfels",
                    ] {
                        let old = grid.ptr(field);
                        if grid.local_block_meta(old).is_some() && deleted.insert(old) {
                            edit.delete(Key::data(object.old(), old))?;
                        }
                    }
                    edit.delete(Key::data(object.old(), grid.old()))?;
                }
                edit.delete(Key::data(object.old(), cache.old()))?;
                edit.ptr(object.key, "lightprobe_cache", 0)?;
            }
            Ok(())
        })
    }

    pub fn initialize_camera_view(
        &mut self, scene: Handle, viewport: Option<Handle>, object: Handle, camera: Handle,
    ) -> Result<()> {
        let row = self.value(scene)?;
        let unit = match row.int("unit.system") {
            1 => 1.0 / row.float("unit.scale_length"),
            2 => 0.3048 / row.float("unit.scale_length"),
            _ => 1.0,
        };
        let (scale, viewport_camera, scene_camera) = if let Some(space) = viewport {
            let view = self.value(space)?;
            (unit * view.float("grid"), (view.ptr("camera") == 0).then_some(space),
                view.int("scenelock") != 0 && row.ptr("camera") == 0)
        } else {
            (unit, None, false)
        };
        self.edit(|edit| {
            edit.floats(camera.key, "drawsize", &[scale])?;
            if let Some(view) = viewport_camera {
                edit.ptr(view.key, "camera", object.old())?;
            }
            if scene_camera {
                edit.ptr(scene.key, "camera", object.old())?;
            }
            Ok(())
        })
    }

    pub fn scale_new_light(&mut self, light: Handle, scale: f32) -> Result<()> {
        self.writable(light)?;
        self.edit(|edit| {
            let record = edit.value(light.key)?;
            for field in ["radius", "area_size", "area_sizey", "area_sizez"] {
                if record.field(field).is_some() {
                    edit.floats(light.key, field, &[record.float(field) * scale])?;
                }
            }
            Ok(())
        })
    }

    pub fn object_camera_update_osl(
        &mut self, camera: Handle, filename: &str, source: Option<&str>, precompiled: bool, internal: bool,
    ) -> Result<(String, Option<String>)> {
        use crate::blend_bridge::osl::compiler::{self, DefaultValue, Input};
        use serde_json::{Map, Value as J, json};
        self.writable(camera)?;
        let input = match source {
            Some(code) if precompiled => Input::Bytecode(code),
            Some(code) => Input::Source(code),
            None => Input::Module,
        };
        let compilation = compiler::compile(filename, input).map_err(ShimError::unsupported)?;
        let reply = compilation.reply().map_err(ShimError::value)?;
        let bytecode = if precompiled { source.unwrap_or(reply.bytecode) } else { reply.bytecode };
        let parameters = camera_osl_parameters(bytecode);
        let mut previous = self.idprop_get(camera, "cycles_custom").ok()
            .and_then(|v| if let J::Object(map) = v { Some(map) } else { None }).unwrap_or_default();
        let mut values = Map::new();
        let mut ui = Vec::new();
        for p in reply.parameters.iter().filter(|p| !p.output && p.kind != 1) {
            let boolean = matches!(p.widget, "boolean" | "checkBox");
            let param = parameters.get(p.name);
            let default = if let Some(default) = param.and_then(|param| camera_osl_aggregate_default(param.ty, param.defaults, boolean)) {
                default
            } else {
                match p.default {
                    DefaultValue::Int(v) if boolean => json!(v != 0),
                    DefaultValue::Int(v) => json!(v),
                    DefaultValue::Float(v) => json!(v),
                    DefaultValue::Triple(v) => json!(v),
                    DefaultValue::String(v) => json!(v),
                    DefaultValue::None => continue,
                }
            };
            let is_int = default.is_i64() || default.as_array().and_then(|a| a.first()).is_some_and(J::is_i64);
            let compatible = |candidate: &J| match (&default, candidate) {
                (J::Array(a), J::Array(b)) => a.len() == b.len() && a.iter().zip(b).all(|(a, b)|
                    a.is_f64() && b.is_f64() || a.is_i64() && b.is_i64() || a.is_boolean() && b.is_boolean()),
                (J::Number(a), J::Number(b)) => a.is_f64() == b.is_f64(),
                (J::String(_), J::String(_)) | (J::Bool(_), J::Bool(_)) => true,
                _ => false,
            };
            let value = previous.remove(p.name).filter(compatible).unwrap_or_else(|| default.clone());
            values.insert(p.name.to_owned(), value);
            let mut settings = Map::new();
            settings.insert("default".into(), default);
            let hints = param.map(|p| &p.hints);
            let unit = hints.and_then(|m| m.get("unit")).and_then(J::as_str);
            let kind = match param.map(|p| p.ty.split('[').next().unwrap_or(p.ty)) {
                Some("color") => 2, Some("point") => 3, Some("vector") => 4, Some("normal") => 5,
                Some("int") => 6, Some("float" | "matrix") => 7, Some("string") => 8, _ => p.kind,
            };
            let subtype = match (kind, unit) {
                (2, _) => "COLOR",
                (3, _) => "TRANSLATION",
                (5, _) => "DIRECTION",
                (8, _) if p.widget == "filename" => "FILE_PATH",
                (7, Some("radians")) => "ANGLE",
                (7, Some("m")) => "DISTANCE",
                (7, Some("mm")) => "DISTANCE_CAMERA",
                (7, Some("sec" | "s")) => "TIME_ABSOLUTE",
                _ if hints.and_then(|m| m.get("slider")).and_then(J::as_f64).is_some_and(|v| v != 0.0) => "FACTOR",
                _ => "NONE",
            };
            settings.insert("subtype".into(), json!(subtype));
            if let Some(hints) = hints {
                for (osl, rna) in [("help", "description"), ("digits", "precision"), ("min", "min"),
                    ("max", "max"), ("slidermin", "soft_min"), ("slidermax", "soft_max")] {
                    if let Some(value) = hints.get(osl) { settings.insert(rna.into(), value.clone()); }
                }
                if let Some(step) = hints.get("sensitivity").and_then(J::as_f64) {
                    let step = step * 100.0;
                    settings.insert("step".into(), if is_int { json!(step as i32) } else { json!(step) });
                }
            }
            let items = if is_int && subtype == "NONE" && p.widget == "mapper" {
                hints.and_then(|m| m.get("options")).and_then(J::as_str).map(camera_osl_mapper_items)
            } else { None };
            ui.push((p.name, settings, items));
        }
        self.transaction(|e| {
            e.idprop_set(camera, "cycles_custom", J::Object(values))?;
            for (name, settings, items) in &ui {
                e.idprop_group_ui_update(camera, "cycles_custom", name, settings)?;
                if let Some(items) = items { e.idprop_group_ui_enum(camera, "cycles_custom", name, items)?; }
            }
            if internal && !bytecode.is_empty() {
                e.edit(|edit| {
                    let old = edit.value(camera.key)?.ptr("custom_bytecode");
                    let code = edit.c_string(camera.owner(), bytecode)?;
                    edit.string(camera.key, "custom_bytecode_hash", &blender_osl_hash(bytecode.as_bytes()))?;
                    edit.ptr(camera.key, "custom_bytecode", code.old())?;
                    if old != 0 { edit.delete(Key::data(camera.owner(), old))?; }
                    Ok(())
                })?;
            }
            Ok(())
        })?;
        Ok((reply.messages.to_owned(), (!internal && !precompiled && source.is_some()).then(|| reply.bytecode.to_owned())))
    }

    pub fn object_relative_file_path(&self, path: &str, relative: bool) -> String {
        library::storage_path(&self.file_path(), path, relative)
    }

    pub fn object_initialize_image_empty(&mut self, object: Handle, background: bool, perspective: bool) -> Result<()> {
        self.writable(object)?;
        self.edit(|e| {
            e.int(object.key, "empty_drawtype", 8)?;
            e.floats(object.key, "empty_drawsize", &[5.0])?;
            if background {
                e.int(object.key, "empty_image_depth", 2)?;
                e.int(object.key, "empty_image_visibility_flag", 4 | i64::from(!perspective))?;
            }
            Ok(())
        })
    }

    pub fn object_nodes_set_display_flags(&mut self, modifier: Handle, hide_datablock: bool, hide_manage: bool) -> Result<()> {
        self.writable(modifier)?;
        let flag = self.value(modifier)?.int("flag") & !3;
        self.edit(|e| e.int(modifier.key, "flag", flag | i64::from(hide_datablock) | (i64::from(hide_manage) << 1)))
    }

    pub fn collection_import_ids(&self) -> HashSet<Handle> {
        const KINDS: &[Kind] = &[
            Kind::Object, Kind::Mesh, Kind::Material, Kind::ShaderNodeTree, Kind::Camera,
            Kind::Light, Kind::Armature, Kind::Action, Kind::Image, Kind::Collection,
            Kind::CacheFile, Kind::Curve, Kind::Curves, Kind::PointCloud, Kind::ShapeKey,
        ];
        KINDS.iter().flat_map(|&kind| self.items(kind)).collect()
    }

    pub fn collection_import_archive(&self, collection: Handle) -> Result<Option<Handle>> {
        let old = self.value(collection)?.list("gobject").next()
            .and_then(|link| link.follow("ob")).map_or(0, |ob| ob.ptr("id.lib"));
        if old == 0 { return Ok(None); }
        let lib = self.handle(Key::id(old))?;
        Ok((self.value(lib)?.int("flag") & 3 == 3).then_some(lib))
    }

    pub fn collection_import_attach(&mut self, collection: Handle, before: &HashSet<Handle>, absolute: &str) -> Result<bool> {
        let created = self.collection_import_ids().into_iter().filter(|h| !before.contains(h)).collect::<Vec<_>>();
        let mut objects = self.items(Kind::Object);
        objects.retain(|h| !before.contains(h));
        if objects.is_empty() { return Ok(false); }
        let scene_collections = self.items(Kind::Collection).into_iter()
            .chain(self.items(Kind::Scene).into_iter().filter_map(|s| self.ptr(s, "collection").ok().flatten()))
            .filter(|&c| c != collection).collect::<Vec<_>>();
        for &object in &objects {
            if !self.collection_contains_object(collection, object)? {
                self.link_object(collection, object)?;
            }
            for &previous in &scene_collections {
                if self.collection_contains_object(previous, object)? { self.unlink_object(previous, object)?; }
            }
        }
        let keep = self.items(Kind::Library).into_iter().find(|&h| {
            self.value(h).is_ok_and(|v| v.int("flag") & 3 == 2)
                && self.library_path(h).is_ok_and(|path| path == absolute)
        });
        let base_name = std::path::Path::new(absolute).file_name().and_then(|p| p.to_str()).unwrap_or("Library");
        let names = self.items(Kind::Library);
        let used = names.iter().map(|&h| Ok(self.value(h)?.id_name())).collect::<Result<HashSet<_>>>()?;
        let parent_name = super::ids::view_layers::unique_name(&used, base_name).into_owned();
        let mut used = used;
        used.insert(parent_name.as_str());
        let archive_name = super::ids::view_layers::unique_name(&used, base_name).into_owned();
        let stored = library::storage_path(&self.file_path(), absolute, true);
        self.edit(|e| {
            let parent = if let Some(existing) = keep { existing.key } else {
                let parent = e.add_id(Kind::Library, &parent_name)?;
                e.int(parent, "id.us", 1)?;
                e.int(parent, "flag", 2)?;
                e.string(parent, "filepath", &stored)?;
                parent
            };
            let archive = e.add_id(Kind::Library, &archive_name)?;
            e.int(archive, "id.us", 1)?;
            e.int(archive, "flag", 3)?;
            e.ptr(archive, "archive_parent_library", parent.old())?;
            e.string(archive, "filepath", &stored)?;
            for id in &created { e.ptr(id.key, "id.lib", archive.old())?; }
            Ok(())
        })?;
        Ok(true)
    }

    pub fn collection_import_clear_archive(&mut self, collection: Handle) -> Result<bool> {
        let Some(archive) = self.collection_import_archive(collection)? else { return Ok(false); };
        let parent = self.ptr(archive, "archive_parent_library")?;
        let mut ids = self.collection_import_ids().into_iter().filter(|&id| {
            self.value(id).is_ok_and(|v| v.ptr("id.lib") == archive.old())
        }).collect::<Vec<_>>();
        ids.sort_unstable_by_key(|&id| self.kind(id).map_or(2, |k| match k {
            Kind::Collection => 0, Kind::Object => 1, _ => 2,
        }));
        self.edit(|e| {
            for id in &ids { e.ptr(id.key, "id.lib", 0)?; }
            Ok(())
        })?;
        for id in ids {
            if self.value(id).is_ok() { self.remove_unlinking(id)?; }
        }
        self.remove_unlinking(archive)?;
        if let Some(parent) = parent && !self.items(Kind::Library).into_iter().any(|lib| {
            self.value(lib).is_ok_and(|v| v.ptr("archive_parent_library") == parent.old())
        }) {
            self.remove_unlinking(parent)?;
        }
        Ok(true)
    }

    pub fn object_collection_contains_collection(&self, root: Handle, collection: Handle) -> Result<bool> {
        let mut visited = HashSet::new();
        let mut pending = vec![self.value(root)?];
        while let Some(current) = pending.pop() {
            if current.old() == collection.old() { return Ok(true); }
            if visited.insert(current.old()) {
                pending.extend(current.list("children").filter_map(|c| c.follow("collection")));
            }
        }
        Ok(false)
    }

    pub fn object_collection_dependency_cycle(&self, object: Handle, collection: Handle) -> Result<bool> {
        fn cyclic(object: Value<'_>, destination: u64, active: &mut HashSet<u64>) -> bool {
            let Some(instance) = object.follow("instance_collection") else { return false; };
            if instance.old() == destination || !active.insert(instance.old()) { return true; }
            let mut pending = vec![instance];
            let mut visited = HashSet::new();
            while let Some(collection) = pending.pop() {
                if !visited.insert(collection.old()) { continue; }
                for child in collection.list("gobject").filter_map(|link| link.follow("ob")) {
                    if cyclic(child, instance.old(), active) { return true; }
                }
                pending.extend(collection.list("children").filter_map(|link| link.follow("collection")));
            }
            active.remove(&instance.old());
            false
        }
        Ok(cyclic(self.value(object)?, collection.old(), &mut HashSet::new()))
    }

    pub fn object_shape_key_retime(&mut self, object: Handle) -> Result<bool> {
        self.writable(object)?;
        let Some(key) = self.value(object)?.follow("data").and_then(|d| d.follow("key")) else { return Ok(false); };
        self.writable(self.handle(Key::id(key.old()))?)?;
        let mut time = 0.0f32;
        let mut changed = Vec::new();
        let mut exists = false;
        for block in key.list("block") {
            exists = true;
            if block.float("pos") != time {
                changed.push((Key::data(key.old(), block.old()), time));
            }
            time += 0.1;
        }
        self.edit(|e| {
            for &(key, value) in &changed { e.floats(key, "pos", &[value])?; }
            Ok(())
        })?;
        Ok(exists)
    }

    pub fn object_explode_refresh(&mut self, modifier: Handle) -> Result<()> {
        self.writable(modifier)?;
        let flag = self.value(modifier)?.int("flag");
        self.edit(|e| e.int(modifier.key, "flag", flag | 1))
    }
}

// OSLQuery exposes these hints as typed parameter metadata. The shared worker
// transports label/widget explicitly; the remaining hints are in its bytecode.
struct CameraOslParameter<'a> {
    ty: &'a str,
    defaults: &'a str,
    hints: serde_json::Map<String, serde_json::Value>,
}

fn camera_osl_parameters(code: &str) -> std::collections::HashMap<&str, CameraOslParameter<'_>> {
    use serde_json::Value;
    let mut out = std::collections::HashMap::new();
    for line in code.lines() {
        let mut fields = line.trim_start().splitn(2, char::is_whitespace);
        if fields.next() != Some("param") { continue; }
        let Some(tail) = fields.next() else { continue; };
        let mut fields = tail.trim_start().splitn(2, char::is_whitespace);
        let (Some(ty), Some(tail)) = (fields.next(), fields.next()) else { continue; };
        let mut fields = tail.trim_start().splitn(2, char::is_whitespace);
        let Some(name) = fields.next() else { continue; };
        let mut text = fields.next().unwrap_or("");
        let defaults = text.split_once('%').map_or(text, |(defaults, _)| defaults);
        let mut hints = serde_json::Map::new();
        while let Some((_, tail)) = text.split_once("%meta{") {
            let mut quoted = false;
            let mut escaped = false;
            let Some(end) = tail.char_indices().find_map(|(i, c)| {
                if escaped { escaped = false; return None; }
                if quoted && c == '\\' { escaped = true; }
                if c == '"' { quoted = !quoted; }
                (c == '}' && !quoted).then_some(i)
            }) else { break; };
            text = &tail[end + 1..];
            let mut hint = tail[..end].splitn(3, ',').map(str::trim);
            let (Some(kind), Some(key), Some(value)) = (hint.next(), hint.next(), hint.next()) else { continue; };
            let value = match kind {
                "int" => value.parse::<i32>().ok().map(Value::from),
                "float" => value.parse::<f64>().ok().filter(|v| v.is_finite()).map(Value::from),
                "string" => serde_json::from_str::<String>(value).ok().map(Value::from),
                _ => None,
            };
            if let Some(value) = value { hints.insert(key.to_owned(), value); }
        }
        out.insert(name, CameraOslParameter { ty, defaults, hints });
    }
    out
}

fn camera_osl_aggregate_default(ty: &str, defaults: &str, boolean: bool) -> Option<serde_json::Value> {
    use serde_json::{Value, json};
    let (base, count) = match ty.split_once('[') {
        Some((base, size)) => (base, size.strip_suffix(']')?.parse::<usize>().ok()?),
        None if ty == "matrix" => (ty, 1),
        _ => return None,
    };
    let width: usize = match base {
        "int" | "float" => 1, "color" | "point" | "vector" | "normal" => 3, "matrix" => 16, _ => return None,
    };
    let mut values = defaults.split_whitespace().map(|value| if base == "int" {
        let n = value.parse::<i32>().ok()?;
        Some(if boolean { json!(n != 0) } else { json!(n) })
    } else {
        let n = value.parse::<f32>().ok().filter(|n| n.is_finite())?;
        Some(json!(n))
    }).collect::<Option<Vec<_>>>()?;
    if values.len() != count.checked_mul(width)? || values.is_empty() { return None; }
    if values.len() == 1 { values.pop() } else { Some(Value::Array(values)) }
}

fn camera_osl_mapper_items(options: &str) -> Vec<(String, String)> {
    options.split('|').filter_map(|option| {
        let (label, id) = option.split_once(':')?;
        id.trim().parse::<i32>().ok()?;
        let name = label.rsplit(['/', '\\']).next()?;
        let stem = name.rsplit_once('.').filter(|(stem, _)| !stem.is_empty()).map_or(name, |(stem, _)| stem);
        let label = stem.replace("_colon_", ":").replace("_plus_", "+").replace("_slash_", "/").replace('_', " ");
        let label = label.trim_start_matches(' ');
        let name = if label.chars().any(char::is_lowercase) && !label.chars().any(char::is_uppercase) {
            let mut after_separator = true;
            let mut title = String::new();
            for c in label.chars() {
                if after_separator { title.extend(c.to_uppercase()); } else { title.push(c); }
                after_separator = !c.is_alphabetic();
            }
            title
        } else { label.to_owned() };
        (!id.contains('\0') && !name.contains('\0')).then(|| (id.to_owned(), name))
    }).collect()
}

// Blender stores an MD5 identifier for internal OSL bytecode. This is part of
// its file format, not an authentication or integrity check.
fn blender_osl_hash(bytes: &[u8]) -> String {
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501,
        0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821,
        0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8,
        0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed, 0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a,
        0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70,
        0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665,
        0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
    ];
    const SHIFT: [[u32; 4]; 4] = [[7, 12, 17, 22], [5, 9, 14, 20], [4, 11, 16, 23], [6, 10, 15, 21]];
    let mut hash = [0x67452301u32, 0xefcdab89, 0x98badcfe, 0x10325476];
    let mut block = |chunk: &[u8; 64]| {
        let words = std::array::from_fn::<_, 16, _>(|i| u32::from_le_bytes(chunk[i * 4..][..4].try_into().unwrap()));
        let [mut a, mut b, mut c, mut d] = hash;
        for (i, k) in K.into_iter().enumerate() {
            let (f, g) = match i / 16 {
                0 => ((b & c) | (!b & d), i),
                1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                2 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let next = b.wrapping_add(a.wrapping_add(f).wrapping_add(k).wrapping_add(words[g]).rotate_left(SHIFT[i / 16][i % 4]));
            [a, b, c, d] = [d, next, b, c];
        }
        for (h, v) in hash.iter_mut().zip([a, b, c, d]) { *h = h.wrapping_add(v); }
    };
    let (chunks, rest) = bytes.as_chunks::<64>();
    for chunk in chunks { block(chunk); }
    let mut tail = [0u8; 64];
    tail[..rest.len()].copy_from_slice(rest);
    tail[rest.len()] = 128;
    if rest.len() >= 56 { block(&tail); tail.fill(0); }
    tail[56..].copy_from_slice(&(bytes.len() as u64).wrapping_mul(8).to_le_bytes());
    block(&tail);
    let mut hex = String::with_capacity(32);
    for byte in hash.into_iter().flat_map(u32::to_le_bytes) {
        use std::fmt::Write;
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}
