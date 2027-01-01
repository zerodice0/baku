use crate::dom::{
    Edit, Handle, Key, NativeEngine, Result, ShimError, ids::apidata::movieclip_path_field,
};
use serde_json::{Value, json};
use std::{borrow::Cow, collections::HashSet};

pub(super) fn items(engine: &NativeEngine, h: Handle, key: &str) -> Result<Option<Vec<Handle>>> {
    let ty = engine.value(h)?.ty();
    let list = match (ty, key) {
        ("Text", "lines") => "lines",
        ("Image", "tiles") => "tiles",
        ("Image", "packed_files") => "packedfiles",
        ("Image", "render_slots") => "renderslots",
        ("MetaBall", "elements") => "elems",
        ("Palette", "colors") => "colors",
        ("bGPdata", "layers") => "layers",
        ("Scene", "keying_sets") => "keyingsets",
        ("KeyingSet", "paths") => "paths",
        ("Collection", "exporters") => "exporters",
        ("CacheFile", "layers") => "layers",
        ("CacheFile", "object_paths") => "object_paths",
        _ => return Ok(None),
    };
    engine.paths_list_handles(h, list).map(Some)
}

pub(super) fn pointer(ty: &str, key: &str) -> Option<(&'static str, bool)> {
    Some(match (ty, key) {
        ("Text", "current_line") => ("curl", false),
        ("Text", "select_end_line") => ("sell", false),
        ("Tex", "image") => ("ima", true),
        ("Tex", "node_tree") => ("nodetree", false),
        ("Speaker", "sound") => ("sound", true),
        ("ToolSettings", "image_paint.palette") => ("imapaint.paint.palette", true),
        ("ImagePackedFile", "packed_file") => ("packedfile", false),
        ("Collection", "importer") => ("importer", false),
        _ => return None,
    })
}

type GraphInstance = (Handle, Option<Handle>, [f32; 16], u32, [i32; 8], bool, bool);

fn object_visibility(object: ba_blend::Value<'_>) -> i64 {
    if object.field("visibility_flag").is_some() {
        object.int("visibility_flag")
    } else {
        object.int("restrictflag")
    }
}

fn graph_base_enabled(visibility: i64, base_flags: i64) -> bool {
    visibility & 1 == 0 && base_flags & (1 << 6) != 0
}

fn preview_data(v: ba_blend::Value<'_>, i: usize) -> u64 {
    v.field("rect")
        .and_then(|a| a.at(i))
        .map_or(0, |p| p.ptr(""))
}

fn preview_len([w, h]: [u32; 2]) -> Result<usize> {
    let n = u64::from(w) * u64::from(h);
    if n > 16 * 1024 * 1024 {
        return Err(ShimError::range("preview is too large"));
    }
    Ok(n as usize * 4)
}

pub(in crate::dom) fn apidata_array_int(
    e: &mut Edit<'_>,
    h: Key,
    path: &str,
    index: usize,
    value: u64,
) -> Result<()> {
    let endian = e.file.header().endian;
    let bytes = e.field(h, path)?;
    let w = bytes.len() / 2;
    if index > 1 || !matches!(w, 2 | 4 | 8) {
        return Err(ShimError::value(path));
    }
    let dst = &mut bytes[index * w..(index + 1) * w];
    match endian {
        ba_blend::Endian::Little => dst.copy_from_slice(&value.to_le_bytes()[..w]),
        ba_blend::Endian::Big => dst.copy_from_slice(&value.to_be_bytes()[8 - w..]),
    }
    Ok(())
}

fn reorder(e: &mut crate::dom::Edit<'_>, parent: Key, list: &str, rows: &[Key]) -> Result<()> {
    e.ptr(
        parent,
        &format!("{list}.first"),
        rows.first().map_or(0, |k| k.old),
    )?;
    e.ptr(
        parent,
        &format!("{list}.last"),
        rows.last().map_or(0, |k| k.old),
    )?;
    for (i, &row) in rows.iter().enumerate() {
        e.ptr(row, "next", rows.get(i + 1).map_or(0, |k| k.old))?;
        e.ptr(row, "prev", i.checked_sub(1).map_or(0, |j| rows[j].old))?;
    }
    Ok(())
}

const EXPORTERS: &[(&str, &str)] = &[
    ("IO_FH_alembic", "Alembic"),
    ("IO_FH_fbx", "FBX"),
    ("IO_FH_gltf2", "glTF 2.0"),
    ("IO_FH_obj", "Wavefront OBJ"),
    ("IO_FH_ply", "Stanford PLY"),
    ("IO_FH_stl", "STL"),
    ("IO_FH_usd", "Universal Scene Description"),
];

fn owned(e: &NativeEngine, h: Handle, old: u64) -> Result<Option<Handle>> {
    if old == 0 {
        Ok(None)
    } else {
        e.handle(Key::data(h.owner(), old)).map(Some)
    }
}

impl NativeEngine {
    pub fn apidata_layer_collection(&self, layer: Handle) -> Result<Option<Handle>> {
        let v = self.value(layer)?;
        owned(
            self,
            layer,
            v.ptr("active_collection")
                .max(v.ptr("layer_collections.first") * u64::from(v.ptr("active_collection") == 0)),
        )
    }

    pub fn apidata_layer_visibility(
        &self,
        collection: Handle,
        layer: Handle,
        selected: bool,
    ) -> Result<bool> {
        let lc = self.value(collection)?;
        let direct = lc.int("flag") & (1 << 4) == 0
            && lc
                .follow("collection")
                .is_some_and(|v| v.ptr("gobject.first") != 0);
        if !selected {
            return Ok(direct);
        }
        let selected: HashSet<_> = self
            .apidata_context_objects(layer, "selected_objects")?
            .into_iter()
            .map(Handle::old)
            .collect();
        let mut stack = vec![lc];
        while let Some(node) = stack.pop() {
            let Some(c) = node.follow("collection") else {
                continue;
            };
            if c.int("flag") & 2 != 0 {
                continue;
            }
            if node.int("flag") & (1 << 4) == 0
                && c.list("gobject").any(|o| selected.contains(&o.ptr("ob")))
            {
                return Ok(true);
            }
            stack.extend(node.list("layer_collections"));
        }
        Ok(false)
    }

    pub fn apidata_layer_visible(&self, h: Handle) -> Result<bool> {
        if self.value(h)?.ty() != "LayerCollection" {
            return Err(ShimError::value("expected LayerCollection"));
        }
        let scene = self.value(self.handle(Key::id(h.owner()))?)?;
        for layer in scene.list("view_layers") {
            let mut stack: Vec<_> = layer.list("layer_collections").map(|c| (c, false)).collect();
            let mut seen = HashSet::new();
            while let Some((c, inherited_hidden)) = stack.pop() {
                if !seen.insert(c.old()) {
                    continue;
                }
                let Some(collection) = c.follow("collection") else { continue };
                let master = collection.int("flag") & (1 << 5) != 0;
                let hidden = inherited_hidden
                    || !master && (collection.int("flag") & 1 != 0 || c.int("flag") & (1 << 7) != 0);
                if c.old() == h.old() {
                    return Ok(!master && !hidden && c.int("flag") & (1 << 4) == 0);
                }
                // Restriction and hiding propagate; exclude is applied to each layer collection.
                stack.extend(c.list("layer_collections").map(|child| (child, hidden)));
            }
        }
        Ok(false)
    }

    pub fn apidata_frame(&mut self, h: Handle, set: Option<f64>, final_time: bool) -> Result<f64> {
        let v = self.value(h)?;
        if let Some(f) = set {
            self.writable(h)?;
            let f = (f as f32).clamp(0., 1048574.);
            let n = f as i64;
            self.edit(|e| {
                e.int(h.key, "r.cfra", n)?;
                e.floats(h.key, "r.subframe", &[f - n as f32])
            })?;
            return Ok(f.into());
        }
        let f = v.int("r.cfra") as f32 + v.float("r.subframe");
        let remap = v.float("r.framelen");
        Ok(f64::from(if final_time { f * remap } else { f }))
    }
    pub fn apidata_swap_link_ids(&mut self, a: Handle, b: Handle) -> Result<()> {
        self.writable(a)?;
        self.writable(b)?;
        let x = self.value(a)?;
        let y = self.value(b)?;
        if x.ty() != "bNodeLink"
            || y.ty() != "bNodeLink"
            || a.owner() != b.owner()
            || x.ptr("tosock") != y.ptr("tosock")
            || !x
                .follow("tosock")
                .is_some_and(|v| v.int("flag") & (1 << 11) != 0)
        {
            return Err(ShimError::value(
                "both links must connect to the same multi-input socket",
            ));
        }
        let x = x.int("multi_input_sort_id");
        let y = y.int("multi_input_sort_id");
        self.edit(|e| {
            e.int(a.key, "multi_input_sort_id", y)?;
            e.int(b.key, "multi_input_sort_id", x)
        })
    }

    pub fn apidata_owner_handle(&self, h: Handle) -> Result<Handle> {
        self.value(h)?;
        self.handle(Key::id(h.owner()))
    }
    pub fn apidata_clip_meta(
        &mut self,
        h: Handle,
        source: i64,
        size: [u32; 2],
        frames: u32,
    ) -> Result<()> {
        self.writable(h)?;
        let new_focal = self.value(h)?.float("tracking.camera.focal") == 0. && size[0] != 0;
        self.edit(|e| {
            e.int(h.key, "source", source)?;
            e.int(h.key, "len", frames.into())?;
            if new_focal {
                let sensor = e.value(h.key)?.float("tracking.camera.sensor_width");
                if sensor > 0. { e.floats(h.key, "tracking.camera.focal", &[24. * size[0] as f32 / sensor])?; }
            }
            apidata_array_int(e, h.key, "lastsize", 0, size[0].into())?;
            apidata_array_int(e, h.key, "lastsize", 1, size[1].into())
        })
    }
    pub fn apidata_image_movie_meta(&mut self, h: Handle) -> Result<()> {
        self.writable(h)?;
        self.edit(|e| {
            e.int(h.key, "source", 3)?;
            e.int(h.key, "lastframe", 1)?;
            e.int(h.key, "gen_depth", 24)?;
            Ok(())
        })
    }
    pub fn apidata_check_image_writable(&self, h: Handle) -> Result<()> {
        self.writable(h)
    }
    pub fn apidata_finish_tile_save(&mut self, h: Handle) -> Result<()> {
        self.writable(h)?;
        let pending: Vec<_> = self
            .value(h)?
            .list("tiles")
            .filter(|t| t.int("gen_flag") & 2 != 0)
            .map(|t| (Key::data(h.owner(), t.old()), t.int("gen_flag") & !2))
            .collect();
        if !pending.is_empty() {
            self.edit(|e| {
                for (key, flags) in pending {
                    e.int(key, "gen_flag", flags)?;
                }
                Ok(())
            })?;
        }
        Ok(())
    }
    pub fn apidata_image_item(
        &mut self,
        image: Handle,
        list: &str,
        selector: Option<Handle>,
        n: i64,
        name: &str,
    ) -> Result<Option<Handle>> {
        self.writable(image)?;
        let v = self.value(image)?;
        let (list, ty, label) = match list {
            "tiles" => ("tiles", "ImageTile", "label"),
            "render_slots" => ("renderslots", "RenderSlot", "name"),
            _ => return Err(ShimError::missing(list)),
        };
        if list == "tiles" && v.int("source") != 6 {
            return Err(ShimError::value("image is not tiled"));
        }
        if let Some(item) = selector {
            if !v.list(list).any(|v| v.old() == item.old()) {
                return Err(ShimError::value("not a member of this image"));
            }
            if list == "tiles" && v.list(list).take(2).count() < 2 {
                return Err(ShimError::value("cannot remove the last image tile"));
            }
            self.edit(|e| {
                e.unlink(image.key, list, item.key)?;
                e.delete(item.key)
            })?;
            return Ok(None);
        }
        if list == "tiles"
            && (!(1001..=2000).contains(&n) || v.list(list).any(|v| v.int("tile_number") == n))
        {
            return Err(ShimError::value("invalid or duplicate UDIM number"));
        }
        let mut tiles: Vec<_> = if list == "tiles" {
            v.list(list)
                .map(|tile| {
                    (
                        tile.int("tile_number"),
                        Key::data(image.owner(), tile.old()),
                    )
                })
                .collect()
        } else {
            Vec::new()
        };
        let key = self.edit(|e| {
            let k = e.add(image.owner(), ty, 1)?;
            e.string(k, label, name)?;
            if list == "tiles" {
                e.int(k, "tile_number", n)?;
                tiles.insert(tiles.partition_point(|(number, _)| *number < n), (n, k));
                reorder(
                    e,
                    image.key,
                    list,
                    &tiles.iter().map(|(_, key)| *key).collect::<Vec<_>>(),
                )?;
            } else {
                e.push(image.key, list, k)?;
            }
            Ok(k)
        })?;
        self.handle(key).map(Some)
    }

    pub fn apidata_media_field(
        &mut self,
        h: Handle,
        field: &str,
        value: Option<Value>,
    ) -> Result<Value> {
        let v = self.value(h)?;
        let p = match (v.ty(), field) {
            ("Image" | "ImageTile", "generated_width") => "gen_x",
            ("Image" | "ImageTile", "generated_height") => "gen_y",
            ("Image" | "ImageTile", "generated_type") => "gen_type",
            ("Image" | "ImageTile", "generated_color") => "gen_color",
            ("Image" | "ImageTile", "use_generated_float" | "is_generated_tile") => "gen_flag",
            ("ImageTile", "number") => "tile_number",
            ("ImageTile", "label") => "label",
            ("RenderSlot", "name") => "name",
            ("ImagePackedFile", "filepath") => "filepath",
            ("Image", "active_tile_index") => "active_tile_index",
            ("Image", "active_render_slot_index") => "render_slot",
            _ => return Err(ShimError::missing(field)),
        };
        let is_gen = field.starts_with("generated_") || field == "use_generated_float";
        let tile = v.follow("tiles.first");
        let item = if is_gen { tile.unwrap_or(v) } else { v };
        let is_image = v.ty() == "Image";
        if let Some(val) = value {
            self.writable(h)?;
            let k = if item.old() != h.old() {
                Key::data(h.owner(), item.old())
            } else {
                h.key
            };
            let flags = item.int("gen_flag");
            let text = |s: &Value| {
                s.as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| ShimError::value(field))
            };
            let int = |s: &Value| s.as_i64().ok_or_else(|| ShimError::value(field));
            let boolean = |s: &Value| s.as_bool().ok_or_else(|| ShimError::value(field));
            if field == "number" {
                let n = int(&val)?.clamp(1001, 2000);
                let image = self.value(self.handle(Key::id(h.owner()))?)?;
                if image.int("source") != 6
                    || image.list("tiles").any(|tile| tile.int("tile_number") == n)
                {
                    return Ok(Value::Null);
                }
                let old = v.int("tile_number");
                let packed: Vec<_> = image
                    .list("packedfiles")
                    .filter(|packed| packed.int("tile_number") == old)
                    .map(|p| Key::data(h.owner(), p.old()))
                    .collect();
                self.edit(|e| {
                    e.int(k, p, n)?;
                    for key in packed {
                        e.int(key, "tile_number", n)?;
                    }
                    Ok(())
                })?;
                return Ok(Value::Null);
            }
            self.edit(|e| {
                let keys = [Some(k), (is_gen && is_image && k != h.key).then_some(h.key)];
                if field == "generated_color" {
                    let c = val
                        .as_array()
                        .filter(|c| c.len() == 4)
                        .ok_or_else(|| ShimError::value(field))?;
                    let f = [0, 1, 2, 3].map(|i| c[i].as_f64().unwrap_or(0.).max(0.) as f32);
                    for key in keys.into_iter().flatten() {
                        e.floats(key, p, &f)?;
                    }
                } else if matches!(field, "label" | "name" | "filepath") {
                    e.string(k, p, &text(&val)?)?;
                } else {
                    let n = match field {
                        "use_generated_float" | "is_generated_tile" => {
                            let bit = if field == "use_generated_float" { 1 } else { 2 };
                            (flags & !bit) | if boolean(&val)? { bit } else { 0 }
                        }
                        "generated_type" => match text(&val)?.as_str() {
                            "BLANK" => 0,
                            "UV_GRID" => 1,
                            "COLOR_GRID" => 2,
                            _ => return Err(ShimError::value(field)),
                        },
                        "generated_width" | "generated_height" => int(&val)?.clamp(1, 65536),
                        _ => int(&val)?,
                    };
                    for key in keys.into_iter().flatten() {
                        e.int(key, p, n)?;
                    }
                }
                Ok(())
            })?;
            if is_gen && is_image {
                self.image_clear_dirty(h, true);
            }
            return Ok(Value::Null);
        }
        Ok(match field {
            "generated_color" => json!(item.floats::<4>(p)),
            "label" => json!(if item.string(p).is_empty() {
                item.int("tile_number").to_string()
            } else {
                item.string(p).to_owned()
            }),
            "name" | "filepath" => json!(item.string(p)),
            "generated_type" => json!(match item.int(p) {
                1 => "UV_GRID",
                2 => "COLOR_GRID",
                _ => "BLANK",
            }),
            "use_generated_float" => json!(item.int(p) & 1 != 0),
            "is_generated_tile" => json!(item.int(p) & 2 != 0),
            _ => json!(item.int(p)),
        })
    }

    pub fn apidata_remove_owned(&mut self, h: Handle, item: Handle, list: &str) -> Result<()> {
        self.writable(h)?;
        let v = self.value(h)?;
        if !v.list(list).any(|v| v.old() == item.old()) {
            return Err(ShimError::value("not a member of this collection"));
        }
        self.edit(|e| {
            e.unlink(h.key, list, item.key)?;
            e.delete(item.key)
        })
    }

    pub fn apidata_node_for_socket(&self, h: Handle) -> Result<Option<Handle>> {
        let v = self.value(h)?;
        if v.ty() != "bNodeSocket" {
            return Err(ShimError::value("expected a node socket"));
        }
        let owner = self.value(self.handle(Key::id(h.owner()))?)?;
        let tree = if owner.ty() == "bNodeTree" {
            Some(owner)
        } else {
            owner.follow("nodetree")
        };
        for node in tree.into_iter().flat_map(|v| v.list("nodes")) {
            if node
                .list("inputs")
                .chain(node.list("outputs"))
                .any(|s| s.old() == h.old())
            {
                return owned(self, h, node.old());
            }
        }
        Ok(None)
    }
    pub fn apidata_meta_vector(
        &mut self,
        h: Handle,
        prop: &str,
        set: Option<Value>,
    ) -> Result<Value> {
        let v = self.value(h)?;
        if v.ty() != "MetaElem" {
            return Err(ShimError::value("expected MetaElement"));
        }
        let fields = ["x", "y", "z"];
        if let Some(value) = set {
            self.writable(h)?;
            match prop {
                "co" => {
                    let p: [f32; 3] =
                        serde_json::from_value(value).map_err(|_| ShimError::value(prop))?;
                    self.edit(|e| {
                        for (name, x) in fields.into_iter().zip(p) {
                            e.floats(h.key, name, &[x])?;
                        }
                        Ok(())
                    })?;
                }
                "rotation" => {
                    let q: [f32; 4] =
                        serde_json::from_value(value).map_err(|_| ShimError::value(prop))?;
                    let q = glam::Quat::from_xyzw(q[1], q[2], q[3], q[0]);
                    let q = if q.is_finite() && q.length_squared() > 0. {
                        q.normalize()
                    } else {
                        glam::Quat::IDENTITY
                    };
                    self.edit(|e| e.floats(h.key, "quat", &[q.w, q.x, q.y, q.z]))?;
                }
                _ => return Err(ShimError::missing(prop)),
            }
            return Ok(Value::Null);
        }
        Ok(match prop {
            "co" => json!(fields.map(|p| v.float(p))),
            "rotation" => json!(v.floats::<4>("quat")),
            _ => return Err(ShimError::missing(prop)),
        })
    }

    pub fn apidata_owned_ptr(&self, h: Handle, field: &str) -> Result<Option<Handle>> {
        let v = self.value(h)?;
        match (v.ty(), field) {
            (
                "ViewLayer",
                "active_collection"
                | "active_aov"
                | "active_lightgroup"
                | "layer_collections.first",
            )
            | ("Text", "curl" | "sell")
            | ("bNode", "parent")
            | ("CollectionObject", "ob")
            | ("CollectionChild", "collection")
            | ("ViewLayer", "object_bases.first")
            | ("Scene", "gpd" | "master_collection")
            | ("bScreen", "workspace")
            | ("wmWindowManager", "windows.first")
            | ("wmWindow", "parent" | "scene" | "workspace_hook")
            | ("WorkSpaceInstanceHook", "active" | "act_layout")
            | ("WorkSpaceLayout", "screen")
            | ("KS_Path", "id")
            | ("Library", "packedfile" | "archive_parent_library") => {
                let a = v.ptr(field);
                if a == 0 {
                    Ok(None)
                } else {
                    self.paths_pointer_target_handle(h.owner(), a).map(Some)
                }
            }
            _ => Err(ShimError::missing(field)),
        }
    }

    pub fn apidata_raw(&mut self, h: Handle, p: &str, set: Option<Value>) -> Result<Option<Value>> {
        let v = self.value(h)?;
        if set.is_none() && v.ty() == "ScrArea" && matches!(p, "x" | "y" | "winx" | "winy") {
            if v.int("winx") > 0 && v.int("winy") > 0 {
                let field = match p {
                    "x" => "totrct.xmin",
                    "y" => "totrct.ymin",
                    size => size,
                };
                return Ok(Some(json!(v.int(field))));
            }
            let axis = if matches!(p, "x" | "winx") { "vec.x" } else { "vec.y" };
            let mut corners = ["v1", "v2", "v3", "v4"].into_iter()
                .filter_map(|key| v.follow(key).map(|vertex| vertex.int(axis)));
            if let Some(first) = corners.next() {
                let (min, max) = corners.fold((first, first), |(lo, hi), n| (lo.min(n), hi.max(n)));
                return Ok(Some(json!(if matches!(p, "x" | "y") { min } else { max - min + 1 })));
            }
        }
        let (field, ty) = match (v.ty(), p) {
            ("ScrArea", "winx" | "winy") => (p, "int"),
            ("ARegion", "regiontype") => ("regiontype", "int"),
            ("SpaceFile", "browse_mode") => ("browse_mode", "int"),
            ("SpaceImage", "cursor_location") => ("cursor", "vec2"),
            ("TransformOrientation", "matrix") => ("mat", "mat3"),
            ("bNode", "flag") => ("flag", "int"),
            ("bNode", "type_legacy") => ("type_legacy", "int"),
            ("bNodeSocket", "flag") => ("flag", "int"),
            ("bNodeSocket", "limit") => ("limit", "int"),
            ("bNodeTree", "tree_type") => ("type", "int"),
            ("bNode", "output_target") => ("custom1", "int"),
            ("Image", "source") => ("source", "int"),
            ("Image", "image_type") => ("type", "int"),
            ("Image", "alpha_mode") => ("alpha_mode", "int"),
            ("Image", "aspx") => ("aspx", "float"),
            ("Image", "aspy") => ("aspy", "float"),
            ("Tex", "iuser_frames") => ("iuser.frames", "int"),
            ("Tex", "iuser_start") => ("iuser.sfra", "int"),
            ("Tex", "iuser_offset") => ("iuser.offset", "int"),
            ("Tex", "iuser_current") => ("iuser.framenr", "int"),
            ("Tex", "iuser_cyclic") => ("iuser.cycl", "bool"),
            ("Tex", "iuser_refresh") => ("iuser.flag", "int"),
            ("Text", "flags") => ("flags", "int"),
            ("PackedFile", "size") => ("size", "int"),
            ("ImagePackedFile", "tile_number") => ("tile_number", "int"),
            ("ImagePackedFile", "view") => ("view", "int"),
            ("LibraryWeakReference", "library_filepath") => ("library_filepath", "text"),
            ("LibraryWeakReference", "library_id_name") => ("library_id_name", "text"),
            ("Scene", "cursor_rotation_mode") => ("cursor.rotation_mode", "int"),
            ("Scene", "cursor_rotation_euler") => ("cursor.rotation_euler", "vec3"),
            ("Scene", "cursor_rotation_quaternion") => ("cursor.rotation_quaternion", "vec4"),
            ("Scene", "cursor_rotation_axis") => ("cursor.rotation_axis", "vec3"),
            ("Scene", "cursor_rotation_angle") => ("cursor.rotation_angle", "float"),
            ("MovieClip", "filepath") => (movieclip_path_field(v), "text"),
            ("MovieClip", "frame_duration") => ("len", "int"),
            ("MovieClip", "frame_start") => ("start_frame", "int"),
            ("MovieClip", "size") => ("lastsize", "vec2i"),
            ("wmWindowManager", "name") => ("id.name", "text"),
            ("Scene", "active_keyingset") => ("active_keyingset", "int"),
            ("KeyingSet", "bl_label") => ("name", "text"),
            ("KeyingSet", "bl_idname") => ("idname", "text"),
            ("KeyingSet", "bl_description") => ("description", "text"),
            ("KeyingSet", "active_path") => ("active_path", "int"),
            ("KeyingSet" | "KS_Path", "flag") => ("flag", "int"),
            ("KeyingSet" | "KS_Path", "keyingflag") => ("keyingflag", "int"),
            ("KeyingSet" | "KS_Path", "keyingoverride") => ("keyingoverride", "int"),
            ("KS_Path", "array_index") => ("array_index", "int"),
            ("KS_Path", "group") => ("group", "text"),
            ("KS_Path", "groupmode") => ("groupmode", "int"),
            ("wmWindow", "view_layer_name") => ("view_layer_name", "text"),
            ("RegionView3D", "camdx" | "camdy") => (p, "float"),
            ("PointCache", "flag" | "startframe" | "endframe" | "step" | "index") => (p, "int"),
            ("PointCache", "name" | "path") => (p, "text"),
            ("FreestyleLineStyle", "texact") => (p, "int"),
            ("RegionView3D", "view") | ("View3D", "object_type_exclude_viewport" | "object_type_exclude_select") => (p, "int"),
            ("wmWindowManager", "xr_session_settings.object_type_exclude_viewport") => ("xr.session_settings.object_type_exclude_viewport", "int"),
            ("WorkSpace", "asset_library_type") => ("asset_library_ref.type", "int"),
            ("Scene", "display.shading.studio_light" | "display.shading.matcap" | "display.shading.lookdev_light")
            | ("View3D", "shading.studio_light" | "shading.matcap" | "shading.lookdev_light") => (p, "text"),
            ("ToolSettings", "image_paint.missing_data") => ("imapaint.missing_data", "int"),
            ("Brush", "texture_slot.r") => ("mtex.r", "float"),
            ("Brush", "texture_slot.g") => ("mtex.g", "float"),
            ("Brush", "texture_slot.b") => ("mtex.b", "float"),
            ("Brush", "mask_texture_slot.r") => ("mask_mtex.r", "float"),
            ("Brush", "mask_texture_slot.g") => ("mask_mtex.g", "float"),
            ("Brush", "mask_texture_slot.b") => ("mask_mtex.b", "float"),
            ("wmWindow", "posx" | "posy" | "sizex" | "sizey") => (p, "int"),
            ("ImagePaintSettings", "missing_data") => ("missing_data", "int"),
            ("Collection", "active_exporter_index") => ("active_exporter_index", "int"),
            ("CollectionExport", "name") => ("name", "text"),
            ("CollectionExport", "fh_idname") => ("fh_idname", "text"),
            ("CollectionExport", "is_open") => ("flag", "bool"),
            ("PaletteColor", "color") => ("color", "vec3"),
            ("PaletteColor", "value") => ("value", "float"),
            _ => return Ok(None),
        };
        if let Some(set) = set {
            self.writable(h)?;
            if v.ty() == "PaletteColor" {
                return self.edit(|e| {
                    if field == "color" {
                        let color: [f32; 3] =
                            serde_json::from_value(set).map_err(|_| ShimError::value(p))?;
                        let color = color.map(|x| x.clamp(0., 1.));
                        let srgb = color.map(|x| {
                            if x < 0.0031308 {
                                x * 12.92
                            } else {
                                1.055 * x.powf(1. / 2.4) - 0.055
                            }
                        });
                        e.floats(h.key, "color", &color)?;
                        e.floats(h.key, "rgb", &srgb)?;
                    } else {
                        let w = set
                            .as_f64()
                            .ok_or_else(|| ShimError::value(p))?
                            .clamp(0., 1.) as f32;
                        e.floats(h.key, "value", &[w])?;
                    }
                    Ok(Some(Value::Null))
                });
            }
            self.edit(|e| match ty {
                "int" => e.int(
                    h.key,
                    field,
                    set.as_i64().ok_or_else(|| ShimError::value(p))?,
                ),
                "bool" => e.int(
                    h.key,
                    field,
                    i64::from(set.as_bool().ok_or_else(|| ShimError::value(p))?),
                ),
                "float" => e.floats(
                    h.key,
                    field,
                    &[set.as_f64().ok_or_else(|| ShimError::value(p))? as f32],
                ),
                "vec2" | "vec3" | "vec4" => e.floats(
                    h.key,
                    field,
                    &serde_json::from_value::<Vec<f32>>(set).map_err(|_| ShimError::value(p))?,
                ),
                "text" => e.string(
                    h.key,
                    field,
                    set.as_str().ok_or_else(|| ShimError::value(p))?,
                ),
                _ => Err(ShimError::read_only(p)),
            })?;
            return Ok(Some(Value::Null));
        }
        Ok(Some(match ty {
            "int" => json!(v.int(field)),
            "bool" => json!(v.int(field) != 0),
            "float" => json!(v.float(field)),
            "text" => json!(v.string(field)),
            "vec2" => json!(v.floats::<2>(field)),
            "mat3" => json!(v.floats::<9>(field)),
            "vec3" => json!(v.floats::<3>(field)),
            "vec4" => json!(v.floats::<4>(field)),
            "vec2i" => json!(v.field(field).map(|f| [
                f.at(0).map_or(0, |a| a.int("")),
                f.at(1).map_or(0, |a| a.int(""))
            ])),
            _ => Value::Null,
        }))
    }
    pub fn apidata_pass_active(
        &mut self,
        h: Handle,
        list: &str,
        index: Option<i64>,
    ) -> Result<Option<Handle>> {
        let v = self.value(h)?;
        let field = match list {
            "aovs" => "active_aov",
            "lightgroups" => "active_lightgroup",
            _ => return Err(ShimError::missing(list)),
        };
        let old = if let Some(i) = index {
            self.writable(h)?;
            let old = usize::try_from(i)
                .ok()
                .and_then(|i| v.list(list).nth(i))
                .map_or(0, |p| p.old());
            self.edit(|e| e.ptr(h.key, field, old))?;
            old
        } else {
            v.ptr(field)
        };
        if old == 0 {
            Ok(None)
        } else {
            owned(self, h, old)
        }
    }
    /// A visible direct root is a graph member without walking its dependency closure.
    /// Objects excluded from the layer may still enter as dependencies.
    pub fn apidata_graph_object_root(&self, layer: Handle, object: Handle) -> Result<bool> {
        let ob = self.value(object)?;
        if ob.ty() != "Object" {
            return Ok(false);
        }
        let layer_value = self.value(layer)?;
        if layer_value.ty() != "ViewLayer" {
            return Err(ShimError::value("expected a ViewLayer"));
        }
        let visibility = object_visibility(ob);
        if visibility & 1 != 0 {
            return Ok(false);
        }
        let cached = self.doc.cache.inner.lock().unwrap_or_else(|e| e.into_inner())
            .views.get(&layer.key).cloned();
        let enabled = |base: ba_blend::Value<'_>| graph_base_enabled(visibility, base.int("flag"));
        // A visible head is already proof of membership. Cold reads of the
        // first object do not need the complete index of view-layer bases.
        if cached.is_none() && layer_value.follow("object_bases.first")
            .is_some_and(|base| base.ptr("object") == object.old() && enabled(base))
        {
            return Ok(true);
        }
        let view = cached.unwrap_or_else(|| crate::dom::view_data(Some(&self.doc.cache), layer.key, layer_value));
        Ok(view.bases_for(object.old()).iter().any(|&base| {
            layer_value.local_get(base).is_some_and(enabled)
        }))
    }

    pub fn apidata_context_objects(&self, layer: Handle, filter: &str) -> Result<Vec<Handle>> {
        let v = self.value(layer)?;
        if v.ty() != "ViewLayer" {
            return Err(ShimError::value("expected a ViewLayer"));
        }
        let dna = self.doc.blend().dna();
        let object_layout = dna.find("Object").and_then(|sdna| {
            let visibility = dna.path_layout(sdna, "visibility_flag")
                .or_else(|| dna.path_layout(sdna, "restrictflag"))?;
            let lib = dna.path_layout(sdna, "id.lib")?;
            let override_library = dna.path_layout(sdna, "id.override_library")?;
            Some((visibility.0, visibility.1, lib.0, override_library.0))
        });
        if matches!(filter, "selected_objects" | "selected_editable_objects") {
            let view = crate::dom::view_data(Some(&self.doc.cache), layer.key, v);
            let mut base_layout = None;
            let mut out = Vec::with_capacity(view.selected.len());
            for &base_old in view.selected.values() {
                let Some(b) = v.local_get(base_old) else { continue; };
                let (flag, object) = match base_layout {
                    Some((object_offset, flag_offset, flag_size)) => {
                        (b.uint_at(flag_offset, flag_size) as i64, b.ptr_at(object_offset))
                    }
                    None => {
                        let layout = b.path_offset("object").and_then(|(object, _)| {
                            b.path_layout("flag").map(|(flag, size, _)| (object, flag, size))
                        });
                        if let Some((object_offset, flag_offset, flag_size)) = layout {
                            base_layout = Some((object_offset, flag_offset, flag_size));
                            (b.uint_at(flag_offset, flag_size) as i64, b.ptr_at(object_offset))
                        } else {
                            (b.int("flag"), b.ptr("object"))
                        }
                    }
                };
                if object == 0 || flag & 1 == 0 {
                    continue;
                }
                let Some(ob) = self.doc.blend().get(object) else { continue; };
                let (visibility, editable) = match object_layout.filter(|_| ob.ty() == "Object") {
                    Some((visibility_offset, visibility_size, lib_offset, override_offset)) => (
                        ob.uint_at(visibility_offset, visibility_size) as i64,
                        ob.ptr_at(lib_offset) == 0 || ob.ptr_at(override_offset) != 0,
                    ),
                    None => (
                        object_visibility(ob),
                        ob.ptr("id.lib") == 0 || ob.ptr("id.override_library") != 0,
                    ),
                };
                let visible = graph_base_enabled(visibility, flag) && flag & (1 << 8) == 0;
                if visible && (filter == "selected_objects" || editable) {
                    out.push(self.handle(Key::id(ob.old()))?);
                }
            }
            return Ok(out);
        }
        let mut base_layout = None;
        let mut out = Vec::new();
        for b in v.list("object_bases") {
            let (flag, object) = match base_layout {
                Some((object_offset, flag_offset, flag_size)) => {
                    (b.uint_at(flag_offset, flag_size) as i64, b.ptr_at(object_offset))
                }
                None => {
                    let layout = b.path_offset("object").and_then(|(object, _)| {
                        b.path_layout("flag").map(|(flag, size, _)| (object, flag, size))
                    });
                    if let Some((object_offset, flag_offset, flag_size)) = layout {
                        base_layout = Some((object_offset, flag_offset, flag_size));
                        (b.uint_at(flag_offset, flag_size) as i64, b.ptr_at(object_offset))
                    } else {
                        (b.int("flag"), b.ptr("object"))
                    }
                }
            };
            if object == 0 {
                continue;
            }
            let Some(ob) = self.doc.blend().get(object) else {
                continue;
            };
            let (visibility, editable) = match object_layout.filter(|_| ob.ty() == "Object") {
                Some((visibility_offset, visibility_size, lib_offset, override_offset)) => (
                    ob.uint_at(visibility_offset, visibility_size) as i64,
                    ob.ptr_at(lib_offset) == 0 || ob.ptr_at(override_offset) != 0,
                ),
                None => (
                    object_visibility(ob),
                    ob.ptr("id.lib") == 0 || ob.ptr("id.override_library") != 0,
                ),
            };
            let enabled = graph_base_enabled(visibility, flag);
            let visible = enabled && flag & (1 << 8) == 0;
            let include = match filter {
                "selected_objects" => visible && flag & 1 != 0,
                "selected_editable_objects" => visible && flag & 1 != 0 && editable,
                "visible_objects" => visible,
                "selectable_objects" => visible && visibility & 2 == 0 && flag & 4 != 0,
                "editable_objects" => visible && editable,
                "depsgraph" => enabled,
                _ => true,
            };
            if include {
                out.push(self.handle(Key::id(ob.old()))?);
            }
        }
        Ok(out)
    }
    pub fn apidata_graph_instances(&self, layer: Handle) -> Result<Vec<GraphInstance>> {
        let roots = self.apidata_context_objects(layer, "depsgraph")?;
        let mut out = Vec::with_capacity(roots.len());
        let mut parents = HashSet::new();
        for h in roots {
            let v = self.value(h)?;
            let flags = if v.field("visibility_flag").is_some() {
                v.int("visibility_flag")
            } else {
                v.int("restrictflag")
            };
            if flags & 1 != 0 {
                continue;
            }
            let mat = self.get_json(h, "matrix_world")?;
            let a = serde_json::from_value(mat)
                .map_err(|_| ShimError::invalid("invalid object matrix"))?;
            let show_self = v.int("transflag") & ((1 << 4) | (1 << 8) | (1 << 9) | (1 << 11)) == 0
                || v.field("duplicator_visibility_flag").is_none()
                || v.int("duplicator_visibility_flag") & 1 != 0;
            out.push((
                h,
                None,
                a,
                0,
                [0; 8],
                show_self,
                v.ptr("particlesystem.first") != 0,
            ));
            if v.int("transflag") & (1 << 8) != 0 {
                parents.insert(h);
            }
            // A legacy curve or text mesh is a separate geometry-set component.
            if v.follow("data").is_some_and(|curve| match v.int("type") {
                2 | 3 => curve.list("nurb").next().is_some() && (v.int("type") == 3
                    || curve.float("ext1") != 0.0 || curve.float("ext2") != 0.0
                    || curve.ptr("bevobj") != 0 || curve.int("flag") & 6 != 0),
                4 => curve.int("len") != 0,
                _ => false,
            }) {
                let mut persistent = [i32::MAX; 8];
                persistent[0] = 0;
                out.push((h, Some(h), a, 0, persistent, true, false));
            }
        }
        out.extend(self.object_collection_instances(parents)?);
        Ok(out)
    }

    pub fn object_particle_instances(&self, emitter: Handle) -> Result<Vec<(Handle, [f32; 16], [i32; 8])>> {
        if self.value(emitter)?.ptr("particlesystem.first") == 0 { return Ok(Vec::new()); }
        let (snapshot, side) = self.preview_snapshot_and_sidecar();
        let scene = snapshot.root_record();
        let dir = self.doc.path.parent().unwrap_or_else(|| std::path::Path::new("."));
        crate::blend_bridge::viewport_particle_placements(side.blend(), dir, emitter.old(), scene.frame as f32 + scene.subframe)?
            .into_iter().map(|(id, world, path)| Ok((self.handle(Key::id(id))?, world, path))).collect()
    }

    pub fn object_collection_instances(&self, roots: impl IntoIterator<Item = Handle>) -> Result<Vec<GraphInstance>> {
        let parents: HashSet<_> = roots.into_iter().map(Handle::old).collect();
        let mut out = Vec::new();
        if !parents.is_empty() {
            let file = self.document();
            let all: Vec<_> = file.objects().collect();
            for item in file.collection_instances_with(
                &all,
                &parents,
                ba_blend::scene::InstanceMode::Viewport,
                Default::default(),
            )? {
                if item.visibility.hide_viewport {
                    continue;
                }
                let h = self.handle(Key::id(item.object_old()))?;
                let parent = item
                    .path
                    .first()
                    .copied()
                    .and_then(|old| self.handle(Key::id(old)).ok());
                let root = parent
                    .and_then(|p| self.value(p).ok())
                    .map_or("", |p| p.id_name());
                let id =
                    crate::blend_bridge::instance_random_id(&item.object.name, &item.indices, root);
                let mut persistent = [i32::MAX; 8];
                for (p, i) in persistent.iter_mut().zip(item.indices.into_iter().rev()) {
                    *p = i as i32;
                }
                out.push((
                    h,
                    parent,
                    *item
                        .matrix
                        .as_flattened()
                        .first_chunk::<16>()
                        .expect("4x4 matrix"),
                    id,
                    persistent,
                    true,
                    self.value(h)?.ptr("particlesystem.first") != 0,
                ));
            }
        }
        Ok(out)
    }

    pub fn apidata_graph_ids(&self, layer: Handle, references: &[(u64, u64)]) -> Result<Vec<Handle>> {
        let file = self.document();
        let scene = self.handle(Key::id(layer.owner()))?;
        let scene_value = self.value(scene)?;
        let layer_value = self.value(layer)?;
        let root = scene_value.ptr("master_collection");
        let mut roots: Vec<_> = self.apidata_context_objects(layer, "depsgraph")?
            .into_iter().map(|object| (object, false)).collect();
        let mut visit: Vec<_> = layer_value.list("layer_collections").collect();
        visit.reverse();
        while let Some(row) = visit.pop() {
            let Some(collection) = row.follow("collection") else { continue; };
            if collection.int("flag") & 1 != 0 {
                continue;
            }
            if row.int("flag") & (1 << 4) == 0 {
                let old = collection.old();
                let key = if old == root { Key::data(scene.old(), old) } else { Key::id(old) };
                roots.push((self.handle(key)?, false));
            }
            let from = visit.len();
            visit.extend(row.list("layer_collections"));
            visit[from..].reverse();
        }
        let id = |old| self.handle(Key::id(old)).ok();
        roots.extend(id(scene_value.ptr("camera")).map(|h| (h, false)));
        roots.extend(
            scene_value.follow("rigidbody_world").and_then(|world| id(world.ptr("group"))).map(|h| (h, true)),
        );
        roots.extend([
            scene_value.follow("adt").map_or(0, |a| a.ptr("action")),
            scene_value.ptr("world"),
        ].into_iter().filter_map(id).map(|h| (h, false)));
        for kind in [crate::dom::Kind::CacheFile, crate::dom::Kind::Mask, crate::dom::Kind::MovieClip] {
            roots.extend(crate::dom::RnaRef::Ids(kind).items(self)?.into_iter().map(|h| (h, false)));
        }
        roots.extend([
            layer_value.ptr("mat_override"),
            layer_value.ptr("world_override"),
        ].into_iter().filter_map(id).map(|h| (h, false)));
        for line in layer_value.list("freestyle_config.linesets") {
            roots.extend(id(line.ptr("group")).map(|h| (h, true)));
            roots.extend(id(line.ptr("linestyle")).map(|h| (h, false)));
        }
        if let Some(editor) = scene_value.follow("ed") {
            for (_, strip) in crate::dom::nested::vse::tree(editor) {
                let dependencies = [strip.ptr("sound"), strip.ptr("scene"),
                    strip.follow("effectdata").map_or(0, |data| data.ptr("node_group"))]
                    .into_iter().chain(strip.list("modifiers").map(|modifier| modifier.ptr("node_group")));
                roots.extend(dependencies.filter_map(id).map(|h| (h, false)));
            }
        }
        if let Some(tree) = scene_value.follow("compositing_node_group")
            && let Ok(tree) = self.handle(Key::id(tree.old()))
        {
            roots.push((tree, false));
        }
        let mut stack = roots;
        stack.reverse();
        let mut seen = HashSet::from([scene]);
        let mut visited_instance_collections = HashSet::new();
        let mut refs = std::collections::HashMap::<u64, Vec<u64>>::new();
        for &(a, b) in references {
            refs.entry(a).or_default().push(b);
        }
        let mut ids = vec![scene];
        while let Some((h, instance)) = stack.pop() {
            let v = self.value(h)?;
            let first = seen.insert(h);
            let expand_instance =
                instance && v.ty() == "Collection" && visited_instance_collections.insert(h);
            if !first && !expand_instance {
                continue;
            }
            if matches!(
                v.ty(),
                "Library" | "wmWindowManager" | "WorkSpace" | "bScreen" | "VFont"
            ) {
                continue;
            }
            if first {
                ids.push(h);
            }
            if v.ty() == "Collection" {
                if expand_instance {
                    let from = stack.len();
                    stack.extend(v.list("gobject").filter_map(|node| id(node.ptr("ob"))).map(|h| (h, false)));
                    stack.extend(v.list("children").filter_map(|node| id(node.ptr("collection"))).map(|h| (h, true)));
                    stack[from..].reverse();
                }
            } else if v.ty() != "Scene" {
                let instance_collection = if v.ty() == "Object" { v.ptr("instance_collection") } else { 0 };
                let parent = if v.ty() == "Object" { v.ptr("parent") } else { 0 };
                let data = if v.ty() == "Object" { v.ptr("data") } else { 0 };
                let dependencies = refs.get(&h.old()).map_or(&[][..], Vec::as_slice);
                let id = |old| self.handle(Key::id(old)).ok();
                if let Some(collection) = id(instance_collection) {
                    stack.push((collection, true));
                }
                // Build an object's transform and modifier dependencies before its data.
                let modifier_dependencies: HashSet<_> = if v.ty() == "Object" {
                    ["modifiers", "greasepencil_modifiers", "shader_fx", "constraints"]
                        .into_iter().flat_map(|list| v.list(list))
                        .flat_map(|item| {
                            ["object", "target", "tar", "ob", "ob_source", "object_from", "object_to",
                                "node_group", "texture", "collection", "mirror_ob", "origin"]
                                .into_iter().map(move |field| item.ptr(field))
                        }).filter(|&address| address != 0).collect()
                } else {
                    HashSet::new()
                };
                let shape_key = v.ptr("key");
                let action = v.follow("adt").map_or(0, |a| a.ptr("action"));
                let material = |old| file.get(old).is_some_and(|record| record.ty() == "Material");
                stack.extend(dependencies.iter().rev().copied()
                    .filter(|old| ![instance_collection, parent, data, shape_key, action].contains(old)
                        && !modifier_dependencies.contains(old) && !material(*old))
                    .filter_map(id).map(|dep| (dep, false)));
                stack.extend(dependencies.iter().rev().copied().filter(|old| material(*old))
                    .filter(|old| !modifier_dependencies.contains(old))
                    .filter_map(id).map(|dep| (dep, false)));
                stack.extend(id(shape_key).map(|h| (h, false)));
                stack.extend(id(action).map(|h| (h, false)));
                if let Some(data) = id(data) {
                    stack.push((data, false));
                }
                stack.extend(dependencies.iter().rev().copied()
                    .filter(|old| modifier_dependencies.contains(old))
                    .filter_map(id).map(|dep| (dep, false)));
                if let Some(parent) = id(parent) {
                    stack.push((parent, false));
                }
            }
            if let Some(tree) = v.follow("nodetree").filter(|t| t.ty() == "bNodeTree") {
                stack.push((self.handle(Key::data(h.owner(), tree.old()))?, false));
            }
        }
        Ok(ids)
    }

    pub fn apidata_system_props(
        &mut self,
        h: Handle,
        embedded: Option<&str>,
        child: Option<&str>,
        create: bool,
    ) -> Result<(Value, bool)> {
        use super::super::custom::{init_record_system_group, init_record_system_root, prop_to_json};
        let record = self.value(h)?;
        let field = if let Some(path) = embedded {
            if !record.field(path).is_some_and(|v| v.ty() == "View3DShading") {
                return Ok((Value::Null, false));
            }
            Cow::Owned(format!("{path}.prop"))
        } else {
            let path = match record.ty() {
                "bNodeSocket" | "View3DShading" => "prop",
                "bNodeTreeInterfaceSocket" => "properties",
                _ if record.field("id.system_properties").is_some() => "id.system_properties",
                _ if record.field("modifier.system_properties").is_some() => "modifier.system_properties",
                _ => "system_properties",
            };
            Cow::Borrowed(path)
        };
        if record.field(&field).is_none() {
            return Ok((Value::Null, false));
        }
        let lookup = |v: ba_blend::Value<'_>| -> Result<Option<Value>> {
            let group = v.follow(&field).and_then(|root| {
                if let Some(name) = child {
                    root.list("data.group").find(|item| item.string("name") == name)
                } else {
                    Some(root)
                }
            });
            group.map(|group| prop_to_json(group, 0)).transpose()
        };
        if let Some(group) = lookup(record)? {
            return Ok((group, false));
        }
        if !create {
            return Ok((Value::Null, false));
        }
        self.writable(h)?;
        self.edit(|edit| {
            if let Some(name) = child {
                init_record_system_group(edit, h.key, &field, name, &Value::Object(Default::default()))
            } else {
                init_record_system_root(edit, h.key, &field).map(|_| ())
            }
        })?;
        Ok((lookup(self.value(h)?)?.unwrap_or(Value::Null), true))
    }
    pub fn apidata_preview_field(&self, h: Handle, prop: &str) -> Result<Value> {
        if prop == "icon_id" {
            return Ok(json!(0));
        }
        let v = self.value(h)?;
        let i = usize::from(!prop.starts_with("icon_") && prop != "is_icon_custom");
        let field = |name| v.field(name).and_then(|a| a.at(i)).map_or(0, |v| v.int(""));
        let (w, ht) = (field("w"), field("h"));
        if prop.ends_with("_custom") {
            return Ok(json!(field("flag") & 2 != 0));
        }
        if prop.ends_with("_size") {
            return Ok(json!([w, ht]));
        }
        let count = usize::try_from(w.checked_mul(ht).unwrap_or(0))
            .unwrap_or(0)
            .min(16 * 1024 * 1024);
        let data = v
            .block(preview_data(v, i))
            .map_or(&[][..], |b| self.document().payload(b));
        let rgba = data.chunks_exact(4).take(count);
        Ok(if prop.ends_with("_float") {
            json!(
                rgba.flatten()
                    .map(|&b| f32::from(b) / 255.)
                    .collect::<Vec<_>>()
            )
        } else {
            json!(
                rgba.map(|p| u32::from_le_bytes(p.try_into().unwrap()) as i32)
                    .collect::<Vec<_>>()
            )
        })
    }

    pub fn apidata_set_preview_field(&mut self, h: Handle, prop: &str, value: Value) -> Result<()> {
        self.writable(h)?;
        let v = self.value(h)?;
        let i = usize::from(!prop.starts_with("icon_") && prop != "is_icon_custom");
        let field = |name| v.field(name).and_then(|a| a.at(i)).map_or(0, |v| v.int(""));
        let flag = field("flag");
        let data = preview_data(v, i);
        if prop.ends_with("_custom") {
            let custom = value.as_bool().ok_or_else(|| ShimError::value(prop))?;
            if custom != (flag & 2 != 0) {
                self.apidata_replace_preview(
                    h,
                    i,
                    [0, 0],
                    &[],
                    (flag & !2) | 1 | if custom { 2 } else { 0 },
                )?;
            }
            return Ok(());
        }
        if prop.ends_with("_size") {
            let size: [u32; 2] =
                serde_json::from_value(value).map_err(|_| ShimError::value(prop))?;
            let len = preview_len(size)?;
            self.apidata_replace_preview(h, i, size, &vec![0; len], flag | 3)?;
            return Ok(());
        }
        let size = [field("w") as u32, field("h") as u32];
        let len = preview_len(size)?;
        let floats = prop.ends_with("_float");
        let values = value
            .as_array()
            .filter(|v| v.len() == len / if floats { 1 } else { 4 })
            .ok_or_else(|| ShimError::value("preview pixel length does not match size"))?;
        if data == 0 {
            return Ok(());
        }
        self.edit(|e| {
            let dest = e
                .bytes_mut(Key::data(h.owner(), data))?
                .get_mut(..len)
                .ok_or_else(|| ShimError::range("truncated preview pixels"))?;
            if floats {
                for (byte, v) in dest.iter_mut().zip(values) {
                    *byte = (v
                        .as_f64()
                        .ok_or_else(|| ShimError::value(prop))?
                        .clamp(0., 1.)
                        * 255.)
                        .round() as u8;
                }
            } else {
                for (bytes, v) in dest.chunks_exact_mut(4).zip(values) {
                    let v = v
                        .as_i64()
                        .filter(|v| (i32::MIN as i64..=i32::MAX as i64).contains(v))
                        .ok_or_else(|| ShimError::value(prop))?;
                    bytes.copy_from_slice(&(v as i32).to_le_bytes());
                }
            }
            apidata_array_int(e, h.key, "flag", i, (flag | 2) as u64)
        })
    }

    fn apidata_replace_preview(
        &mut self,
        h: Handle,
        i: usize,
        mut size: [u32; 2],
        rgba: &[u8],
        flag: i64,
    ) -> Result<()> {
        let data = preview_data(self.value(h)?, i);
        if rgba.is_empty() {
            size = [0, 0];
        }
        self.edit(|e| {
            let at = if rgba.is_empty() {
                0
            } else {
                e.raw(h.owner(), rgba)?.old
            };
            for (key, val) in [
                ("w", size[0] as u64),
                ("h", size[1] as u64),
                ("flag", flag as u64),
                ("rect", at),
            ] {
                apidata_array_int(e, h.key, key, i, val)?;
            }
            if data != 0 {
                e.delete(Key::data(h.owner(), data))?;
            }
            Ok(())
        })
    }

    pub fn apidata_store_asset_preview(&mut self, id: Handle, rgba: &[u8]) -> Result<()> {
        let Some(preview) = self.apidata_preview(id, true)? else {
            return Ok(());
        };
        self.apidata_replace_preview(preview, 0, [0, 0], &[], 1)?;
        self.apidata_replace_preview(preview, 1, [128; 2], rgba, 0)
    }

    pub fn apidata_generate_image_preview(
        &mut self,
        image: Handle,
        pixels: &crate::dom::media::ImagePixels,
    ) -> Result<()> {
        let v = self.value(image)?;
        let data = matches!(v.string("colorspace_settings.name"), "Non-Color" | "Raw");
        let associated = v.int("alpha_mode") == 1;
        let size = 128;
        let major = pixels.width.max(pixels.height);
        let w = (pixels.width * size / major).max(1);
        let ht = (pixels.height * size / major).max(1);
        let top = (size - ht) / 2;
        let left = (size - w) / 2;
        let mut rgba = vec![0; (size * size * 4) as usize];
        let step =
            |src: u32, dest: u32| ((u64::from(src) << 16) + u64::from(dest / 2)) / u64::from(dest);
        let sx = step(pixels.width, w);
        let sy = step(pixels.height, ht);
        for y in 0..ht {
            for x in 0..w {
                let px = (u64::from(x) * sx >> 16) as usize;
                let py = (u64::from(y) * sy >> 16) as usize;
                let src = (py * pixels.width as usize + px) * 4;
                let dest = ((top + y) * size + left + x) as usize * 4;
                let alpha = pixels.rgba[src + 3];
                for c in 0..4 {
                    let mut p = pixels.rgba[src + c];
                    if c < 3 && pixels.depth > 32 && !data {
                        if associated && alpha > 0. {
                            p /= alpha;
                        }
                        p = if p < 0.0031308 {
                            12.92 * p
                        } else {
                            1.055 * p.powf(1. / 2.4) - 0.055
                        };
                    }
                    rgba[dest + c] = (p.clamp(0., 1.) * 255.).round() as u8;
                }
            }
        }
        self.apidata_store_asset_preview(image, &rgba)
    }
    pub fn apidata_file_paths(
        &self,
        h: Handle,
        libs: bool,
        skip_packed: bool,
        weak: bool,
    ) -> Result<Vec<String>> {
        let v = self.value(h)?;
        let mut out = Vec::new();
        let mut add = |path: &str| {
            if !path.is_empty() && !out.iter().any(|p| p == path) {
                out.push(path.to_owned());
            }
        };
        match v.ty() {
            "Image" => {
                if !skip_packed || self.image_packed_bytes(h)?.is_none() {
                    add(&self.image_filepath(h)?);
                }
            }
            "Text" => add(&self.text_filepath(h)?),
            "VFont" => {
                if !skip_packed || v.ptr("packedfile") == 0 {
                    add(&self.font_filepath(h)?);
                }
            }
            "Volume" => add(&self.volume_filepath(h)?),
            "Library" => {
                if libs {
                    add(&self.library_path(h)?);
                }
            }
            "MovieClip" => add(v.string(movieclip_path_field(v))),
            "CacheFile" | "bSound" => {
                if !skip_packed || v.ptr("packedfile") == 0 {
                    add(v.string("filepath"));
                }
            }
            "Scene" => {
                add(v.string("r.pic"));
                add(v.string("r.bake.filepath"));
            }
            "Object" => {
                for m in v.list("modifiers") {
                    if m.ty() == "OceanModifierData" {
                        add(m.string("cachepath"));
                    }
                }
            }
            _ => {}
        }
        if libs && let Some(lib) = v.follow("id.lib") {
            add(lib.string("filepath"));
        }
        if weak && let Some(reference) = v.follow("id.library_weak_reference") {
            add(reference.string("library_filepath"));
        }
        Ok(out)
    }

    pub fn apidata_change_path(&mut self, h: Handle, old: &str, new: &str) -> Result<()> {
        self.writable(h)?;
        let v = self.value(h)?;
        match v.ty() {
            "Image" => self.set_image_filepath(h, new),
            "Text" => self.set_text_filepath(h, new),
            "VFont" => self.set_font_filepath(h, new),
            "Volume" => self.set_volume_filepath(h, new),
            "Library" => self.library_set_path(h, new),
            "MovieClip" => {
                let field = movieclip_path_field(v);
                self.edit(|e| e.string(h.key, field, new))
            }
            "CacheFile" | "bSound" => self.edit(|e| e.string(h.key, "filepath", new)),
            "Scene" => {
                let paths = ["r.pic", "r.bake.filepath"]
                    .into_iter()
                    .filter(|p| v.string(p) == old)
                    .collect::<Vec<_>>();
                self.edit(|e| {
                    for p in paths {
                        e.string(h.key, p, new)?;
                    }
                    Ok(())
                })
            }
            _ => Err(ShimError::read_only("file path")),
        }
    }

    pub fn apidata_keying_set_new(
        &mut self,
        scene: Handle,
        id: &str,
        label: &str,
    ) -> Result<Handle> {
        self.writable(scene)?;
        let v = self.value(scene)?;
        let unique = |s: &str, f: &str, d: &str| {
            let names = v
                .list("keyingsets")
                .map(|k| k.string(f))
                .collect::<HashSet<_>>();
            let s = if s.is_empty() { d } else { s };
            let s = &s[..s.floor_char_boundary(63)];
            crate::dom::ids::view_layers::unique_name(&names, s).into_owned()
        };
        let (id, name) = (
            unique(id, "idname", "KeyingSet"),
            unique(label, "name", "Keying Set"),
        );
        let len = v.list("keyingsets").count();
        let key = self.edit(|e| {
            let k = e.add(scene.owner(), "KeyingSet", 1)?;
            e.string(k, "idname", &id)?;
            e.string(k, "name", &name)?;
            e.int(k, "flag", 2)?;
            e.push(scene.key, "keyingsets", k)?;
            e.int(scene.key, "active_keyingset", (len + 1) as i64)?;
            Ok(k)
        })?;
        self.handle(key)
    }

    pub fn apidata_keying_path_new(
        &mut self,
        set: Handle,
        id: Handle,
        path: &str,
        index: i64,
        group_mode: &str,
        group: &str,
    ) -> Result<Option<Handle>> {
        self.writable(set)?;
        let v = self.value(set)?;
        let kind = self.kind(id)?.code().as_bytes();
        let id_type = i64::from(u16::from_le_bytes(
            kind.try_into()
                .map_err(|_| ShimError::value("expected an ID data-block"))?,
        ));
        if path.contains('\0') || path.len() > 256 || !(-1..=i32::MAX as i64).contains(&index) {
            return Err(ShimError::value("invalid keying set path"));
        }
        let mode = match group_mode {
            "NAMED" => 0,
            "NONE" => 1,
            "KEYINGSET" => 2,
            _ => return Err(ShimError::value("unknown keying set group method")),
        };
        let n = index.max(0);
        let equal = |p: ba_blend::Value<'_>| {
            p.block(p.ptr("rna_path")).is_some_and(|b| {
                self.document().payload(b).split(|&c| c == 0).next() == Some(path.as_bytes())
            })
        };
        let len = v.list("paths").count();
        if v.list("paths").any(|p| {
            p.ptr("id") == id.old()
                && p.int("array_index") == n
                && p.int("groupmode") == mode
                && (mode != 0 || p.string("group") == group)
                && equal(p)
        }) {
            self.edit(|e| e.int(set.key, "active_path", len as i64))?;
            return Ok(None);
        }
        let mut raw = path.as_bytes().to_vec();
        raw.push(0);
        let key = self.edit(|e| {
            let k = e.add(set.owner(), "KS_Path", 1)?;
            let data = e.raw(set.owner(), &raw)?;
            e.ptr(k, "id", id.old())?;
            e.int(k, "idtype", id_type)?;
            e.ptr(k, "rna_path", data.old)?;
            e.int(k, "array_index", n)?;
            e.int(k, "flag", i64::from(index == -1))?;
            e.int(k, "groupmode", mode)?;
            e.string(k, "group", group)?;
            e.push(set.key, "paths", k)?;
            e.int(set.key, "active_path", (len + 1) as i64)?;
            Ok(k)
        })?;
        self.handle(key).map(Some)
    }

    pub fn apidata_keying_path_remove(&mut self, set: Handle, item: Option<Handle>) -> Result<()> {
        self.remove_keying_paths(set, item, 0)
    }

    fn remove_keying_paths(&mut self, set: Handle, item: Option<Handle>, next_active: i64) -> Result<()> {
        self.writable(set)?;
        let v = self.value(set)?;
        let rows = v
            .list("paths")
            .filter(|p| item.is_none_or(|h| h.owner() == set.owner() && h.old() == p.old()))
            .map(|p| (Key::data(set.owner(), p.old()), p.ptr("rna_path")))
            .collect::<Vec<_>>();
        if item.is_some() && rows.is_empty() {
            return Err(ShimError::value("path does not belong to this keying set"));
        }
        self.edit(|e| {
            for (k, s) in rows {
                e.unlink(set.key, "paths", k)?;
                if s != 0 {
                    e.delete(Key::data(set.owner(), s))?;
                }
                e.delete(k)?;
            }
            e.int(set.key, "active_path", next_active)
        })
    }

    pub fn apidata_active_keying_set(&self, scene: Handle) -> Result<Option<Handle>> {
        let record = self.value(scene)?;
        if record.ty() != "Scene" {
            return Err(ShimError::value("expected Scene"));
        }
        let index = record.int("active_keyingset");
        if index <= 0 {
            return Ok(None);
        }
        record.list("keyingsets").nth(index as usize - 1)
            .map(|set| self.handle(Key::data(scene.owner(), set.old())))
            .transpose()
    }

    pub fn apidata_keying_set_remove_active(&mut self, scene: Handle) -> Result<()> {
        let set = self.apidata_active_keying_set(scene)?
            .ok_or_else(|| ShimError::missing("no active keying set"))?;
        let next_active = self.value(scene)?.int("active_keyingset") - 1;
        self.transaction(|engine| {
            engine.apidata_keying_path_remove(set, None)?;
            engine.edit(|e| {
                e.unlink(scene.key, "keyingsets", set.key)?;
                e.delete(set.key)?;
                e.int(scene.key, "active_keyingset", next_active)
            })
        })
    }

    pub fn apidata_keying_path_add_empty(&mut self, set: Handle) -> Result<()> {
        self.writable(set)?;
        let record = self.value(set)?;
        if record.ty() != "KeyingSet" {
            return Err(ShimError::value("expected Keying Set"));
        }
        let index = record.list("paths").count() as i64 + 1;
        self.edit(|e| {
            let path = e.add(set.owner(), "KS_Path", 1)?;
            e.int(path, "idtype", i64::from(u16::from_le_bytes(*b"OB")))?;
            e.int(path, "flag", 1)?; // KSP_FLAG_WHOLE_ARRAY
            e.int(path, "groupmode", 2)?; // KSP_GROUP_KSNAME
            e.push(set.key, "paths", path)?;
            e.int(set.key, "active_path", index)
        })
    }

    pub fn apidata_keying_path_remove_active(&mut self, set: Handle) -> Result<()> {
        let record = self.value(set)?;
        let index = record.int("active_path");
        let offset = usize::try_from(index - 1)
            .map_err(|_| ShimError::missing("no active keying set path"))?;
        let path = record.list("paths").nth(offset)
            .ok_or_else(|| ShimError::missing("no active keying set path"))?;
        self.remove_keying_paths(set, Some(self.handle(Key::data(set.owner(), path.old()))?), index - 1)
    }

    pub fn transform_orientation_matrix(&self, scene: Handle, name: &str) -> Result<Option<[f32; 9]>> {
        Ok(self.value(scene)?.list("transform_spaces").find(|x| x.string("name") == name)
            .map(|x| x.floats("mat")))
    }

    pub fn create_transform_orientation(&mut self, scene:Handle, name:&str, mat:&[f32;9], overwrite:bool, activate:bool) -> Result<()> {
        self.writable(scene)?;
        let record=self.value(scene)?;
        let name=&name[..name.floor_char_boundary(63)];
        let previous=overwrite.then(||record.list("transform_spaces").find(|x|x.string("name")==name)).flatten()
            .map(|v|Key::data(scene.owner(),v.old()));
        let name=if overwrite {name.to_owned()}else{
            let used=record.list("transform_spaces").map(|x|x.string("name")).collect::<HashSet<_>>();
            crate::dom::ids::view_layers::unique_name(&used,name).into_owned()
        };
        self.transaction(|this| {
            this.edit(|e| {
                let k=if let Some(k)=previous {k}else{
                    let k=e.add(scene.owner(),"TransformOrientation",1)?;
                    e.string(k,"name",&name)?;
                    e.push(scene.key,"transform_spaces",k)?;
                    k
                };
                e.floats(k,"mat",mat)
            })?;
            if activate {this.apidata_orientation(scene,0,Some(&name))?;}
            Ok(())
        })
    }

    pub fn can_delete_transform_orientation(&self, scene: Handle) -> Result<bool> {
        let record=self.value(scene)?;
        let slot=record.field("orientation_slots").and_then(|v|v.at(0)).ok_or_else(||ShimError::missing("transform orientation slot"))?;
        Ok(slot.int("type")==1024 && slot.int("index_custom")>=0)
    }

    pub fn delete_transform_orientation(&mut self,scene:Handle)->Result<()> {
        self.writable(scene)?;
        let record=self.value(scene)?;
        let slots=record.field("orientation_slots").ok_or_else(||ShimError::missing("transform orientation slots"))?;
        let index=slots.at(0).ok_or_else(||ShimError::missing("transform orientation slot"))?.int("index_custom");
        let old=record.list("transform_spaces").nth(index as usize).ok_or_else(||ShimError::missing("active transform orientation"))?.old();
        let updates=(0..4).filter_map(|i|{
            let slot=slots.at(i)?;
            let which=slot.field("index_custom")?;
            let ty=slot.field("type")?;
            (ty.int("")==1024 && which.int("")>=index).then_some((
                ty.offset()-slots.offset(),which.offset()-slots.offset(),which.int("")
            ))
        }).collect::<Vec<_>>();
        self.edit(|e| {
            let k=Key::data(scene.owner(),old);
            e.unlink(scene.key,"transform_spaces",k)?;
            e.delete(k)?;
            let dst=e.field(scene.key,"orientation_slots")?;
            for (ty,idx,value) in updates {
                let next=if value==index {dst[ty..ty+4].fill(0);-1}else{value-1};
                dst[idx..idx+4].copy_from_slice(&(next as i32).to_le_bytes());
            }
            Ok(())
        })
    }

    pub fn apidata_orientation(
        &mut self,
        scene: Handle,
        index: usize,
        set: Option<&str>,
    ) -> Result<(String, Option<Handle>)> {
        let v = self.value(scene)?;
        let slot = v
            .field("orientation_slots")
            .and_then(|f| f.at(index))
            .ok_or_else(|| ShimError::range("transform orientation slot index"))?;
        const BUILTIN: [&str; 7] = [
            "GLOBAL", "LOCAL", "NORMAL", "VIEW", "GIMBAL", "CURSOR", "PARENT",
        ];
        let custom = v
            .list("transform_spaces")
            .nth(slot.int("index_custom").max(0) as usize);
        let ty = slot.int("type");
        let flag = slot.int("flag");
        if let Some(new) = set {
            self.writable(scene)?;
            let (ty, custom, flag) = if index != 0 && new == "DEFAULT" {
                (ty, slot.int("index_custom"), flag & !1)
            } else if let Some(i) = BUILTIN.iter().position(|&n| n == new) {
                (i as i64, 0, flag | i64::from(index != 0))
            } else if let Some(i) = v
                .list("transform_spaces")
                .position(|x| x.string("name") == new)
            {
                (1024, i as i64, flag | i64::from(index != 0))
            } else {
                return Err(ShimError::value("unknown transform orientation"));
            };
            let dna = self.document().dna();
            let sdna = dna
                .find("TransformOrientationSlot")
                .ok_or_else(|| ShimError::missing("TransformOrientationSlot"))?;
            let offsets = ["type", "index_custom", "flag"]
                .map(|n| dna.field(sdna, n).map(|f| f.offset).unwrap_or(usize::MAX));
            let len = slot.bytes().len();
            self.edit(|e| {
                let dst = e
                    .field(scene.key, "orientation_slots")?
                    .get_mut(index * len..(index + 1) * len)
                    .ok_or_else(|| ShimError::range("orientation slot"))?;
                for (off, value) in offsets[..2].iter().zip([ty as i32, custom as i32]) {
                    dst.get_mut(*off..off.saturating_add(4))
                        .ok_or_else(|| ShimError::range("orientation slot field"))?
                        .copy_from_slice(&value.to_le_bytes());
                }
                *dst.get_mut(offsets[2])
                    .ok_or_else(|| ShimError::range("orientation slot flag"))? = flag as u8;
                Ok(())
            })?;
            return self.apidata_orientation(scene, index, None);
        }
        let ptr = if ty >= 1024 {
            custom.map(|c| c.old()).unwrap_or(0)
        } else {
            0
        };
        let name = if index != 0 && flag & 1 == 0 {
            "DEFAULT"
        } else if ty >= 1024 {
            custom.map_or("GLOBAL", |c| c.string("name"))
        } else {
            BUILTIN.get(ty as usize).copied().unwrap_or("GLOBAL")
        };
        Ok((name.to_owned(), owned(self, scene, ptr)?))
    }

    pub fn apidata_exporter_new(
        &mut self,
        collection: Handle,
        ty: &str,
        name: Option<&str>,
    ) -> Result<Handle> {
        self.writable(collection)?;
        let v = self.value(collection)?;
        let (_, label) = EXPORTERS
            .iter()
            .find(|(id, _)| id == &ty)
            .ok_or_else(|| ShimError::unsupported(format!("name={ty:?}: unsupported collection export file handler")))?;
        let name = name.unwrap_or(label);
        let name = &name[..name.floor_char_boundary(63)];
        let used = v
            .list("exporters")
            .map(|r| r.string("name"))
            .collect::<HashSet<_>>();
        let name = crate::dom::ids::view_layers::unique_name(&used, name);
        let index = used.len();
        let key = self.edit(|e| {
            let k = e.add(collection.owner(), "CollectionExport", 1)?;
            let p = e.add(collection.owner(), "IDProperty", 1)?;
            e.int(p, "type", 6)?;
            e.string(p, "name", "export_properties")?;
            e.string(k, "fh_idname", ty)?;
            e.string(k, "name", &name)?;
            e.int(k, "flag", 1)?;
            e.ptr(k, "export_properties", p.old)?;
            e.push(collection.key, "exporters", k)?;
            e.int(collection.key, "active_exporter_index", index as i64)?;
            Ok(k)
        })?;
        self.handle(key)
    }

    pub fn add_collection_importer(&mut self, collection: Handle, name: &str, filepath: &str) -> Result<()> {
        self.writable(collection)?;
        if !EXPORTERS.iter().any(|&(id, _)| id == name) {
            return Err(ShimError::unsupported(format!("name={name:?}: unsupported collection import file handler")));
        }
        let key = self.edit(|e| {
            let importer = e.add(collection.owner(), "CollectionImport", 1)?;
            let properties = e.add(collection.owner(), "IDProperty", 1)?;
            e.int(properties, "type", 6)?;
            e.string(properties, "name", "import_properties")?;
            e.string(importer, "fh_idname", name)?;
            e.int(importer, "flag", 1)?;
            e.ptr(importer, "import_properties", properties.old)?;
            e.ptr(collection.key, "importer", importer.old)?;
            Ok(importer)
        })?;
        if !filepath.is_empty() {
            self.idprop_set(self.handle(key)?, "filepath", json!(filepath))?;
        }
        Ok(())
    }

    pub fn collection_importer_path(&self, collection: Handle) -> Result<String> {
        let old = self.value(collection)?.ptr("importer");
        let Some(importer) = owned(self, collection, old)? else { return Ok(String::new()); };
        let Some(root) = self.value(importer)?.follow("import_properties") else { return Ok(String::new()); };
        Ok(root.list("data.group").find(|p| p.string("name") == "filepath")
            .map_or_else(String::new, |p| p.string("data.pointer").to_owned()))
    }

    pub fn edit_pending_collection_importer(&mut self, collection: Handle, remove: bool) -> Result<()> {
        self.writable(collection)?;
        let record = self.value(collection)?;
        let old = record.ptr("importer");
        if record.list("gobject").next().is_some() {
            return Err(ShimError::unsupported(format!(
                "filepath={:?}: editing a collection importer with an archived library is not supported",
                self.collection_importer_path(collection)?
            )));
        }
        if !remove { return Ok(()); }
        let importer = owned(self, collection, old)?.ok_or_else(|| ShimError::missing("collection importer"))?;
        for key in self.idprop_keys(importer)? { self.idprop_remove(importer, &key)?; }
        let properties = self.value(importer)?.ptr("import_properties");
        self.edit(|e| {
            e.ptr(collection.key, "importer", 0)?;
            if properties != 0 { e.delete(Key::data(collection.owner(), properties))?; }
            e.delete(importer.key)
        })
    }

    pub fn apidata_exporter_move(
        &mut self,
        collection: Handle,
        from: usize,
        to: usize,
    ) -> Result<()> {
        self.writable(collection)?;
        let mut rows = self
            .value(collection)?
            .list("exporters")
            .map(|r| Key::data(collection.owner(), r.old()))
            .collect::<Vec<_>>();
        if from == to || from >= rows.len() || to >= rows.len() {
            return Err(ShimError::range("invalid collection exporter move"));
        }
        let element = rows.remove(from);
        rows.insert(to, element);
        self.edit(|e| reorder(e, collection.key, "exporters", &rows))
    }

    pub fn apidata_exporter_remove(&mut self, collection: Handle, exporter: Handle) -> Result<()> {
        self.writable(collection)?;
        self.writable(exporter)?;
        let v = self.value(collection)?;
        if collection.owner() != exporter.owner()
            || !v.list("exporters").any(|r| r.old() == exporter.old())
        {
            return Err(ShimError::value(
                "exporter does not belong to this collection",
            ));
        }
        self.transaction(|e| {
            for k in e.idprop_keys(exporter)? {
                e.idprop_remove(exporter, &k)?;
            }
            let count = e.value(collection)?.list("exporters").count();
            let active = e
                .value(collection)?
                .int("active_exporter_index")
                .clamp(0, count.saturating_sub(2) as i64);
            let p = e.value(exporter)?.ptr("export_properties");
            let states = e
                .value(exporter)?
                .list("layout_panel_states")
                .map(|r| (r.old(), r.ptr("idname")))
                .collect::<Vec<_>>();
            e.edit(|e| {
                for (r, n) in states {
                    if n != 0 {
                        e.delete(Key::data(collection.owner(), n))?;
                    }
                    e.delete(Key::data(collection.owner(), r))?;
                }
                if p != 0 {
                    e.delete(Key::data(collection.owner(), p))?;
                }
                e.unlink(collection.key, "exporters", exporter.key)?;
                e.delete(exporter.key)?;
                e.int(collection.key, "active_exporter_index", active)
            })
        })
    }

    pub fn apidata_palette_reorder(&mut self, palette: Handle, sorted: &[Handle]) -> Result<()> {
        self.writable(palette)?;
        let original = self.collection_items(palette, "colors")?;
        self.edit(|e| {
            for h in original { e.unlink(palette.key, "colors", h.key)?; }
            for h in sorted { e.push(palette.key, "colors", h.key)?; }
            e.int(palette.key, "active_color", -1)
        })
    }

    pub fn apidata_palette_color(
        &mut self,
        palette: Handle,
        op: &str,
        option: Option<Handle>,
    ) -> Result<Option<Handle>> {
        let v = self.value(palette)?;
        let n = v.int("active_color");
        if op == "active" {
            return owned(
                self,
                palette,
                v.list("colors").nth(n as usize).map_or(0, |c| c.old()),
            );
        }
        self.writable(palette)?;
        if op == "new" {
            let k = self.edit(|e| {
                let k = e.add(palette.owner(), "PaletteColor", 1)?;
                e.push(palette.key, "colors", k)?;
                Ok(k)
            })?;
            return self.handle(k).map(Some);
        }
        let cs = v
            .list("colors")
            .map(|c| Key::data(palette.owner(), c.old()))
            .collect::<Vec<_>>();
        let idx = option.and_then(|h| cs.iter().position(|k| *k == h.key));
        match op {
            "set_active" => {
                self.edit(|e| e.int(palette.key, "active_color", idx.map_or(-1, |i| i as i64)))?
            }
            "clear" => self.edit(|e| {
                for k in cs {
                    e.unlink(palette.key, "colors", k)?;
                    e.delete(k)?;
                }
                e.int(palette.key, "active_color", 0)
            })?,
            "remove" => {
                let k = cs[idx.ok_or_else(|| ShimError::value("color is not in this palette"))?];
                let new = n - i64::from((0..=cs.len() as i64).contains(&n));
                let new = if cs.len() > 1 { new.max(0) } else { new };
                self.edit(|e| {
                    e.unlink(palette.key, "colors", k)?;
                    e.delete(k)?;
                    e.int(palette.key, "active_color", new)
                })?;
            }
            _ => return Err(ShimError::missing(op)),
        }
        Ok(None)
    }
    pub fn apidata_empty_owned(&mut self, h: Handle, ls: &str) -> Result<()> {
        self.writable(h)?;
        let v = self.value(h)?;
        let items: Vec<_> = v.list(ls).map(|v| Key::data(h.owner(), v.old())).collect();
        self.edit(|e| {
            for item in items {
                e.unlink(h.key, ls, item)?;
                e.delete(item)?;
            }
            Ok(())
        })
    }
}
