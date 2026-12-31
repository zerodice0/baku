use super::{Edit, Key, int_if};
use crate::dom::{Handle, Kind, NativeEngine, Result, ShimError, unique_name};
use ba_blend::Value;
use serde_json::{Value as Json, json};
use std::collections::HashMap;

pub(in crate::dom) fn movieclip_path_field(v: Value<'_>) -> &'static str {
    if v.field("filepath").is_some() {
        "filepath"
    } else {
        "name"
    }
}

impl NativeEngine {
    /// A transient Main has SDNA and FileGlobal, but no startup datablocks.
    pub fn apidata_temporary(path: &str) -> Result<Self> {
        if path.contains('\0') {
            return Err(ShimError::value("NUL in temporary Main filepath"));
        }
        let mut engine = Self::new()?;
        let remove: Vec<_> = crate::dom::keys(engine.document())
            .filter(|key| {
                engine
                    .document()
                    .block(key.old)
                    .is_some_and(|b| b.code != *b"GLOB")
            })
            .collect();
        engine.edit(|e| {
            for key in remove.into_iter().rev() {
                e.delete(key)?;
            }
            Ok(())
        })?;
        engine.doc.path = path.into();
        Ok(engine)
    }
}

pub(super) fn init_text(e: &mut Edit<'_>, key: Key) -> Result<()> {
    e.int(key, "flags", (1 << 0) | (1 << 2))
}

pub(crate) fn kind_for_collection(name: &str) -> Option<Kind> {
    Some(match name {
        "annotations" => Kind::Annotation,
        "brushes" => Kind::Brush,
        "cache_files" => Kind::CacheFile,
        "grease_pencils" => Kind::GreasePencil,
        "lattices" => Kind::Lattice,
        "lightprobes" => Kind::LightProbe,
        "linestyles" => Kind::LineStyle,
        "masks" => Kind::Mask,
        "metaballs" => Kind::MetaBall,
        "movieclips" => Kind::MovieClip,
        "paint_curves" => Kind::PaintCurve,
        "palettes" => Kind::Palette,
        "particles" => Kind::ParticleSettings,
        "pointclouds" => Kind::PointCloud,
        "screens" => Kind::Screen,
        "sounds" => Kind::Sound,
        "speakers" => Kind::Speaker,
        "textures" => Kind::Texture,
        "window_managers" => Kind::WindowManager,
        "workspaces" => Kind::WorkSpace,
        _ => return None,
    })
}

pub(super) fn creatable(kind: Kind) -> bool {
    matches!(
        kind,
        Kind::Annotation
            | Kind::Brush
            | Kind::Lattice
            | Kind::LightProbe
            | Kind::MetaBall
            | Kind::MovieClip
            | Kind::Palette
            | Kind::Speaker
            | Kind::Texture
    )
}

fn id(v: Value<'_>) -> Option<Value<'_>> {
    if v.ty() == "ID" {
        Some(v)
    } else {
        // Only the embedded struct: `bNode.id` and similar are pointers to another ID.
        v.field("id").filter(|id| id.ty() == "ID" && id.bytes().len() > size_of::<u64>())
    }
}

pub(super) fn defaults(e: &mut Edit<'_>, kind: Kind, k: Key) -> Result<()> {
    match kind {
        Kind::Lattice => super::super::nested::apidata::init_lattice(e, k)?,
        Kind::MetaBall => {
            e.floats(k, "wiresize", &[0.4])?;
            e.floats(k, "rendersize", &[0.2])?;
            e.floats(k, "thresh", &[0.6])?;
        }
        Kind::LightProbe => {
            for (p, val) in [
                ("distinf", 2.5),
                ("distpar", 2.5),
                ("falloff", 0.2),
                ("clipsta", 0.8),
                ("clipend", 20.),
                ("intensity", 1.),
            ] {
                e.floats(k, p, &[val])?;
            }
        }
        Kind::Speaker => {
            for (p, val) in [
                ("volume", 1.),
                ("pitch", 1.),
                ("attenuation", 1.),
                ("volume_max", 1.),
                ("distance_max", f32::MAX),
                ("distance_reference", 1.),
                ("cone_angle_inner", 360.),
                ("cone_angle_outer", 360.),
                ("cone_volume_outer", 1.),
            ] {
                e.floats(k, p, &[val])?;
            }
        }
        Kind::Brush => {
            e.int(k, "size", 70)?;
            e.floats(k, "alpha", &[1.])?;
            e.int(k, "ob_mode", 2)?;
            e.int(k, "id.flag", 1 << 9)?;
            e.int(k, "id.us", 1)?;
        }
        Kind::Annotation => {
            int_if(e, k, kind.sdna(), "flag", 1 << 7)?;
        }
        Kind::Palette => {
            e.int(k, "active_color", -1)?;
            e.int(k, "id.flag", 1 << 9)?;
            e.int(k, "id.us", 1)?;
        }
        _ => {}
    }
    Ok(())
}

impl NativeEngine {
    /// Set the subtype and subtype-specific defaults of a newly created light probe.
    pub fn set_light_probe_subtype(&mut self, probe: Handle, kind: &str) -> Result<()> {
        if self.kind(probe)? != Kind::LightProbe { return Err(ShimError::value("expected a light probe")); }
        self.writable(probe)?;
        let (code, clip, influence) = match kind {
            "Sphere" => (0, 0.8, 2.5),
            "Plane" => (1, 0.001, 0.1),
            "Volume" => (2, 0.01, 0.3),
            _ => return Err(ShimError::value(format!("unknown light probe type {kind}"))),
        };
        self.edit(|e| {
            e.int(probe.key, "type", code)?;
            e.floats(probe.key, "clipsta", &[clip])?;
            e.floats(probe.key, "distinf", &[influence])
        })
    }

    pub fn apidata_ids(&self) -> Vec<Handle> {
        self.document()
            .blocks()
            .iter()
            .filter(|b| {
                !matches!(
                    &b.code,
                    b"DATA" | b"GLOB" | b"DNA1" | b"ENDB" | b"REND" | b"TEST"
                )
            })
            .filter_map(|b| {
                let h = self.handle(Key::id(b.old)).ok()?;
                let v = id(self.value(h).ok()?)?;
                (v.int("flag") & (1 << 10) == 0).then_some(h)
            })
            .collect()
    }

    pub fn apidata_id_get(&self, h: Handle, prop: &str) -> Result<Option<Json>> {
        let v = self.value(h)?;
        let Some(id) = id(v) else {
            return Ok(None);
        };
        let tag = id.int("tag");
        let lib = id.follow("lib");
        Ok(Some(match prop {
            "name_full" => json!(match lib {
                Some(lib) => format!("{} [{}]", v.id_name(), lib.id_name()),
                None => v.id_name().to_owned(),
            }),
            "is_embedded_data" => json!(id.int("flag") & (1 << 10) != 0 || h.owner() != h.old()),
            "is_library_indirect" => {
                json!(lib.is_some() && self.library_id_is_indirect(h))
            }
            "is_missing" => json!(tag & 8 != 0),
            "is_linked_packed" => json!(id.int("flag") & (1 << 15) != 0),
            "is_runtime_data" => json!(tag & (4 | (15 << 20)) != 0),
            // Blender gives these IDs a real user on load.
            // A lone EXTRAUSER_SET bit (never written by Blender) records an explicit clear.
            "use_extra_user" => json!(
                tag & 16 != 0
                    || (tag & 32 == 0 && matches!(v.ty(), "Scene" | "wmWindowManager" | "WorkSpace" | "Library"))
            ),
            "tag" => json!(tag & i64::from(i32::MIN) != 0),
            "deep_hash" => json!(id.field("deep_hash.data").map_or(&[0; 16][..], |a| a.bytes())),
            "library_weak_reference" => return Ok(None),
            _ => return Ok(None),
        }))
    }

    pub fn apidata_id_pointer(&self, h: Handle, field: &str) -> Result<Option<Handle>> {
        let old = id(self.value(h)?).map_or(0, |v| v.ptr(field));
        if old == 0 {
            Ok(None)
        } else {
            self.handle(Key::data(h.owner(), old)).map(Some)
        }
    }

    pub fn apidata_id_tag(&mut self, h: Handle, prop: &str, enable: bool) -> Result<()> {
        let v = self.value(h)?;
        let record = id(v).ok_or_else(|| ShimError::invalid("expected ID"))?;
        let path = if v.ty() == "ID" { "tag" } else { "id.tag" };
        let bit: i32 = match prop {
            "use_extra_user" => 16,
            "is_runtime_data" => 4,
            "tag" => i32::MIN,
            _ => return Err(ShimError::missing(prop)),
        };
        let before = record.int("tag") as i32;
        let implicit_user = matches!(v.ty(), "Scene" | "wmWindowManager" | "WorkSpace");
        if prop == "is_runtime_data" {
            self.writable(h)?;
            if before & (15 << 20) != 0 {
                return Err(ShimError::read_only(prop));
            }
        }
        let mut count_override = None;
        let after = if prop == "use_extra_user" {
            let users = self.doc.id_users(h.old());
            let fake = i64::from(record.int("flag") & (1 << 9) != 0);
            // Drop the explicit-clear marker before reading EXTRAUSER_SET.
            let tagged = if before & 16 == 0 { before & !32 } else { before };
            if enable {
                if users <= fake {
                    count_override = Some(fake + 1);
                    tagged | 16 | 32
                } else {
                    tagged | 16
                }
            } else {
                if tagged & 32 != 0 && users <= fake + 1 {
                    count_override = Some(fake.min(users));
                }
                (tagged & !(16 | 32)) | if implicit_user { 32 } else { 0 }
            }
        } else if enable {
            before | bit
        } else {
            before & !bit
        };
        if before != after {
            self.edit(|e| e.int(h.key, path, after.into()))?;
        }
        if let Some(users) = count_override {
            let expected = self.doc.id_users_computed(h.old());
            let overrides = std::sync::Arc::make_mut(&mut self.doc.apidata_cleared_users);
            if users == expected {
                overrides.remove(&h.old());
            } else {
                overrides.insert(h.old(), expected - users);
            }
        }
        Ok(())
    }

    /// Editor creation operators return a newly allocated ID with one initial user
    /// even when there is no property button to supply a real reference.
    pub fn apidata_add_initial_user(&mut self, h: Handle) -> Result<()> {
        self.writable(h)?;
        if h.old() != h.owner() || id(self.value(h)?).is_none() {
            return Err(ShimError::invalid("expected a top-level ID"));
        }
        let users = std::sync::Arc::make_mut(&mut self.doc.apidata_cleared_users);
        *users.entry(h.old()).or_default() -= 1;
        Ok(())
    }

    /// Extra users held by this session but not represented by an authored ID pointer.
    pub fn apidata_session_users(&self, old: u64) -> usize {
        self.doc.apidata_cleared_users.get(&old).map_or(0, |&n| n.saturating_neg().max(0) as usize)
    }

    /// Explicit session user overrides can change without editing SDNA.
    pub fn has_apidata_user_overrides(&self) -> bool {
        !self.doc.apidata_cleared_users.is_empty()
    }

    /// The "real user" Blender gives an image or sound it opens: without any pointer
    /// to it the datablock is still written by the session's saves.
    pub fn apidata_user_real(&mut self, h: Handle) -> Result<()> {
        self.value(h)?;
        if self.doc.id_users_computed(h.old()) == 0 {
            std::sync::Arc::make_mut(&mut self.doc.apidata_cleared_users).insert(h.old(), -1);
        }
        Ok(())
    }

    pub fn apidata_user_clear(&mut self, h: Handle) -> Result<()> {
        self.writable(h)?;
        let record = id(self.value(h)?).ok_or_else(|| ShimError::invalid("expected ID"))?;
        let flags = record.int("flag") & !(1 << 9);
        let prefix = if self.value(h)?.ty() == "ID" {
            ""
        } else {
            "id."
        };
        self.edit(|e| {
            e.int(h.key, &format!("{prefix}flag"), flags)?;
            e.int(h.key, &format!("{prefix}us"), 0)
        })?;
        let n = self.doc.id_users_computed(h.old());
        std::sync::Arc::make_mut(&mut self.doc.apidata_cleared_users).insert(h.old(), n);
        Ok(())
    }

    pub fn apidata_rename(&mut self, h: Handle, new: &str, mode: &str) -> Result<&'static str> {
        self.writable(h)?;
        if !matches!(mode, "NEVER" | "ALWAYS" | "SAME_ROOT") {
            return Err(ShimError::value(
                "rename: mode must be NEVER, ALWAYS or SAME_ROOT",
            ));
        }
        let v = self.value(h)?;
        let old = v.id_name();
        if new.is_empty() || old == new {
            return Ok("UNCHANGED");
        }
        let kind = self.kind(h)?;
        let fit: String = new
            .char_indices()
            .take_while(|(i, c)| i + c.len_utf8() <= 63)
            .map(|(_, c)| c)
            .collect();
        let root = |s: &str| {
            s.rsplit_once('.')
                .filter(|(_, n)| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()))
                .map_or(s.len(), |(b, _)| b.len())
        };
        let collision = self.items(kind).into_iter().find(|&other| {
            other != h
                && self
                    .value(other)
                    .is_ok_and(|v| v.ptr("id.lib") == 0 && v.id_name() == fit)
        });
        if let Some(other) = collision
            && (mode == "ALWAYS" || (mode == "SAME_ROOT" && old[..root(old)] == fit[..root(&fit)]))
        {
            let replacement = unique_name(self.document(), kind, &fit)?;
            let prefix = kind.code();
            self.edit(|e| {
                e.string(other.key, "id.name", &format!("{prefix}{replacement}"))?;
                e.string(h.key, "id.name", &format!("{prefix}{fit}"))
            })?;
            return Ok("RENAMED_COLLISION_FORCED");
        }
        self.set_json(h, "name", json!(new))?;
        let changed = self.value(h)?.id_name();
        Ok(if changed == fit {
            "RENAMED_NO_COLLISION"
        } else {
            "RENAMED_COLLISION_ADJUSTED"
        })
    }

    pub fn apidata_user_remap(&mut self, from: Handle, to: Handle) -> Result<()> {
        if from == to || self.kind(from)? != self.kind(to)? {
            return Ok(());
        }
        let replacements = HashMap::from([(from.old(), to.old())]);
        if let Some(blend) = ba_blend::linker::remap_local_document(self.document(), &replacements, false)? {
            self.replace_blend(blend, None)?;
        }
        Ok(())
    }

    pub fn apidata_user_graph(&self) -> Result<Vec<(Handle, Handle)>> {
        ba_blend::linker::apidata_references(self.document())?
            .into_iter()
            .map(|(src, dst)| Ok((self.handle(Key::id(src))?, self.handle(Key::id(dst))?)))
            .collect()
    }

    pub fn apidata_animation_clear(&mut self, h: Handle) -> Result<()> {
        self.writable(h)?;
        let root = self.value(h)?.ptr("adt");
        if root == 0 {
            return Ok(());
        }
        let data = ba_blend::linker::apidata_owned_subtree(self.document(), h.owner(), root)?;
        self.edit(|e| {
            e.ptr(h.key, "adt", 0)?;
            for old in data {
                e.delete(Key::data(h.owner(), old))?;
            }
            Ok(())
        })
    }

    pub fn apidata_preview(&mut self, h: Handle, ensure: bool) -> Result<Option<Handle>> {
        let v = self.value(h)?;
        if v.field("preview").is_none() {
            return Ok(None);
        }
        let old = v.ptr("preview");
        if old != 0 {
            return self.handle(Key::data(h.owner(), old)).map(Some);
        }
        if !ensure {
            return Ok(None);
        }
        self.writable(h)?;
        let k = self.edit(|e| {
            let k = e.add(h.owner(), "PreviewImage", 1)?;
            e.ptr(h.key, "preview", k.old)?;
            Ok(k)
        })?;
        self.handle(k).map(Some)
    }
    pub fn toggle_authored_object_mode(&mut self, object: Handle, mode: i32, back: bool) -> Result<()> {
        self.writable(object)?;
        let record = self.value(object)?;
        if record.ty() != "Object" {
            return Err(ShimError::value("expected an Object for a mode change"));
        }
        let old = record.int("mode");
        let restore = record.int("restore_mode");
        let mode = i64::from(mode);
        let next = if old == mode { if back { restore } else { 0 } } else { mode };
        let enters_vertex_paint = next == 4 && record.int("type") == 1;
        if old == 2 && next != 2 { self.finish_sculpt_mode(object)?; }
        self.edit(|e| {
            e.int(object.key, "mode", next)?;
            e.int(object.key, "restore_mode", old)
        })?;
        if enters_vertex_paint { self.mesh_ensure_active_color(object)?; }
        if next == 2 && old != 2 { self.prepare_sculpt_surface(object); }
        Ok(())
    }

    pub fn apidata_brush_mode(&mut self, h: Handle, mode: &str) -> Result<()> {
        let bits = match mode {
            "SCULPT" => 2,
            "VERTEX_PAINT" => 4,
            "WEIGHT_PAINT" => 8,
            "TEXTURE_PAINT" => 16,
            "PAINT_GREASE_PENCIL" => 1 << 8,
            "SCULPT_GREASE_PENCIL" => 1 << 9,
            "WEIGHT_GREASE_PENCIL" => 1 << 10,
            "VERTEX_GREASE_PENCIL" => 1 << 11,
            "SCULPT_CURVES" => 1 << 12,
            _ => return Err(ShimError::value("unknown brush paint mode")),
        };
        self.writable(h)?;
        self.edit(|e| e.int(h.key, "ob_mode", bits))
    }
    pub fn apidata_set_loaded_text(&mut self, h: Handle, internal: bool) -> Result<()> {
        let v = self.value(h)?;
        let flag = v.int("flags");
        self.edit(|e| e.int(h.key, "flags", (flag & !5) | if internal { 4 } else { 0 }))
    }
    pub fn apidata_movieclip(&mut self, name: &str, path: &str) -> Result<Handle> {
        self.transaction(|engine| {
            let h = engine.create(Kind::MovieClip, name)?;
            let field = movieclip_path_field(engine.value(h)?);
            engine.edit(|e| {
                e.string(h.key, field, path)?;
                e.int(h.key, "start_frame", 1)?;
                e.floats(h.key, "aspx", &[1.])?;
                e.floats(h.key, "aspy", &[1.])?;
                super::super::tracking_data::initialize(e, h.key)
            })?;
            Ok(h)
        })
    }
    pub fn apidata_sound(&mut self, name: &str, path: &str) -> Result<Handle> {
        let key = self.edit(|e| {
            let key = e.add_id(Kind::Sound, &unique_name(e.file, Kind::Sound, name)?)?;
            let dna = e.file.dna();
            let modern = dna
                .find("bSound")
                .and_then(|ty| dna.field(ty, "filepath"))
                .is_some();
            let field = if modern { "filepath" } else { "name" };
            e.string(key, field, path)?;
            Ok(key)
        })?;
        self.handle(key)
    }

    pub fn apidata_movieclip_filepath(&self, h: Handle) -> Result<&str> {
        let v = self.value(h)?;
        Ok(v.string(movieclip_path_field(v)))
    }

    pub fn apidata_global(&self, key: &str) -> Json {
        let global = self.document().ids("GLOB").next();
        let val = |name| global.map_or(0, |g| g.int(name));
        let v = self.document().header().version;
        match key {
            "version" => json!([v / 100, v % 100, val("subversion")]),
            "use_autopack" => json!(self.use_autopack()),
            key if key.starts_with("colorspace.") => crate::dom::properties::colorspace::blend_colorspace(
                self, &key["colorspace.".len()..], global.map_or("", |g| g.string("colorspace_scene_linear_name")),
            ),
            _ => Json::Null,
        }
    }

    pub fn apidata_set_autopack(&mut self, value: bool) -> Result<()> {
        self.set_use_autopack(value)
    }
}
