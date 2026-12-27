use super::{Handle, Key, NativeEngine, Result, ShimError};
use ba_blend::Value as Record;
use serde_json::{Value, json};
use std::{collections::HashMap, sync::Arc};

const WINDOW_REGION: i64 = 0;
const PANEL_CATEGORIES: &str = "panels_category_active";
const QUAD_REGION: i64 = 8;
const CLIPPED: i32 = 12000;
const RECT: [&str; 4] = ["xmin", "xmax", "ymin", "ymax"];
const IMAGE_PIVOTS: [&str; 5] = ["BOUNDING_BOX_CENTER", "CURSOR", "INDIVIDUAL_ORIGINS", "MEDIAN_POINT", "ACTIVE_ELEMENT"];

enum FileParam {
    Text(bool),
    Integer(i64, i64),
    Flag(i64, bool),
    Enum(&'static [(i64, &'static str)]),
}

fn file_param(ty: &str, name: &str) -> Option<(&'static str, &'static str, FileParam)> {
    use FileParam::*;
    let prefix = match ty {
        "FileSelectParams" => "",
        "FileAssetSelectParams" => "base_params.",
        _ => return None,
    };
    let (field, kind) = match name {
        "title" => ("title", Text(false)),
        "directory" => ("dir", Text(true)),
        "filename" => ("file", Text(true)),
        "filter_search" => ("filter_search", Text(true)),
        "filter_glob" => ("filter_glob", Text(true)),
        "display_type" => ("display", Enum(&[(1, "LIST_VERTICAL"), (2, "LIST_HORIZONTAL"), (3, "THUMBNAIL")])),
        "sort_method" => ("sort", Enum(&[(1, "FILE_SORT_ALPHA"), (2, "FILE_SORT_EXTENSION"), (3, "FILE_SORT_TIME"),
            (4, "FILE_SORT_SIZE"), (5, "ASSET_CATALOG")])),
        "recursion_level" => ("recursion_level", Enum(&[(0, "NONE"), (1, "BLEND"), (2, "ALL_1"),
            (3, "ALL_2"), (4, "ALL_3")])),
        "display_size" => ("thumbnail_size", Integer(16, 256)),
        "display_size_discrete" => ("thumbnail_size", Enum(&[(32, "TINY"), (64, "SMALL"), (96, "NORMAL"),
            (128, "BIG"), (192, "LARGE")])),
        "list_display_size" => ("list_thumbnail_size", Integer(16, 128)),
        "list_column_size" => ("list_column_size", Integer(32, 750)),
        "show_details_size" => ("details_flags", Flag(1, false)),
        "show_details_datetime" => ("details_flags", Flag(2, false)),
        "show_hidden" => ("flag", Flag(1 << 3, true)),
        "use_filter" => ("flag", Flag(1 << 8, false)),
        "use_sort_invert" => ("flag", Flag(1 << 11, false)),
        "use_filter_asset_only" => ("flag", Flag(1 << 14, false)),
        "use_filter_blender" => ("filter", Flag(1 << 2, false)),
        "use_filter_backup" => ("filter", Flag(1 << 3, false)),
        "use_filter_image" => ("filter", Flag(1 << 4, false)),
        "use_filter_movie" => ("filter", Flag(1 << 5, false)),
        "use_filter_script" => ("filter", Flag(1 << 6, false)),
        "use_filter_font" => ("filter", Flag(1 << 7, false)),
        "use_filter_sound" => ("filter", Flag(1 << 8, false)),
        "use_filter_text" => ("filter", Flag(1 << 9, false)),
        "use_filter_volume" => ("filter", Flag(1 << 19, false)),
        "use_filter_folder" => ("filter", Flag(1 << 11, false)),
        "use_filter_blendid" => ("filter", Flag(i64::from(i32::MIN), false)),
        "import_method" if !prefix.is_empty() => return Some(("", "import_method", Enum(&[
            (3, "FOLLOW_PREFS"), (0, "LINK"), (1, "APPEND"), (2, "APPEND_REUSE"), (4, "PACK"),
        ]))),
        "asset_catalog_visibility" if !prefix.is_empty() => return Some(("", "asset_catalog_visibility", Enum(&[
            (0, "ALL"), (1, "CATALOG"), (2, "UNASSIGNED"),
        ]))),
        "instance_collections_on_link" if !prefix.is_empty() => return Some(("", "import_flags", Flag(1, false))),
        "instance_collections_on_append" if !prefix.is_empty() => return Some(("", "import_flags", Flag(2, false))),
        _ => return None,
    };
    Some((prefix, field, kind))
}

fn node_subtype_field(value: Record<'_>) -> &'static str {
    if value.field("node_tree_sub_type").is_some() { "node_tree_sub_type" } else { "geometry_nodes_type" }
}

fn node_subtypes(value: Record<'_>) -> [&'static str; 2] {
    if value.string("tree_idname") == "GeometryNodeTree" { ["MODIFIER", "TOOL"] } else { ["SCENE", "SEQUENCER"] }
}

pub(super) fn set_node_tree_type(edit: &mut super::edit::Edit<'_>, key: Key, name: &str) -> Result<()> {
    let value = edit.value(key)?;
    let subtype = node_subtype_field(value);
    let selected = if value.field("selected_node_group").is_some() { "selected_node_group" } else { "geometry_nodes_tool_tree" };
    edit.string(key, "tree_idname", name)?;
    edit.int(key, subtype, 0)?;
    edit.ptr(key, selected, 0)
}

struct View2D {
    cur: [f32; 4],
    mask: [i32; 4],
}

impl View2D {
    fn from_region(region: Record<'_>) -> Result<Self> {
        let view = region.field("v2d").ok_or_else(|| ShimError::missing("Region.view2d"))?;
        let cur = view.field("cur").ok_or_else(|| ShimError::missing("View2D.cur"))?;
        let mask = view.field("mask").ok_or_else(|| ShimError::missing("View2D.mask"))?;
        Ok(Self { cur: RECT.map(|k| cur.float(k)), mask: RECT.map(|k| mask.int(k) as i32) })
    }

    fn region_to_view(&self, xy: [f32; 2]) -> [f32; 2] {
        std::array::from_fn(|i| {
            let a = i * 2;
            let span = self.cur[a + 1] - self.cur[a];
            let pixels = (i64::from(self.mask[a + 1]) - i64::from(self.mask[a])) as f32;
            self.cur[a] + span * (xy[i] - self.mask[a] as f32) / pixels
        })
    }

    fn view_to_region(&self, xy: [f32; 2], clip: bool) -> [i32; 2] {
        let scaled: [f32; 2] = std::array::from_fn(|i| {
            let a = i * 2;
            (xy[i] - self.cur[a]) / (self.cur[a + 1] - self.cur[a])
        });
        if clip && scaled.iter().any(|v| !(0. ..=1.).contains(v)) {
            return [CLIPPED; 2];
        }
        std::array::from_fn(|i| {
            let a = i * 2;
            let pixels = (i64::from(self.mask[a + 1]) - i64::from(self.mask[a])) as f32;
            (self.mask[a] as f32 + scaled[i] * pixels) as i32
        })
    }
}

fn space_regions<'a>(space: Record<'a>, screen: Record<'a>) -> Option<Record<'a>> {
    let area = screen.list("areabase").find(|area| area.list("spacedata").any(|s| s.old() == space.old()))?;
    Some(if area.ptr("spacedata.first") == space.old() { area } else { space })
}

fn region_3d(region: Record<'_>) -> Option<u64> {
    let data = region.follow("regiondata").filter(|v| v.ty() == "RegionView3D")?;
    (region.int("regiontype") == WINDOW_REGION).then(|| data.old())
}

fn is_space_node(value: Record<'_>) -> Result<()> {
    if value.ty() == "SpaceNode" { Ok(()) } else { Err(ShimError::rna_type("expected a SpaceNodeEditor")) }
}

/// Region toggles every editor shares (`rna_Space_show_region_*`): region type and the flag
/// that hides it.
fn region_toggle(key: &str) -> Option<(i64, i64)> {
    const HIDDEN: i64 = 1;
    Some(match key {
        "show_region_header" => (1, HIDDEN),
        "show_region_channels" => (2, HIDDEN),
        "show_region_ui" => (4, HIDDEN),
        "show_region_toolbar" => (5, HIDDEN),
        "show_region_tool_props" => (6, HIDDEN),
        "show_region_hud" => (8, 1 << 7),
        "show_region_footer" => (11, HIDDEN),
        "show_region_tool_header" => (12, HIDDEN),
        "show_region_asset_shelf" => (14, HIDDEN),
        _ => return None,
    })
}

fn is_space(value: Record<'_>) -> bool {
    let ty = value.ty();
    (ty.starts_with("Space") || ty == "View3D") && value.field("spacetype").is_some()
}

/// The region of `region_type` belonging to a space: the area's while the space is shown, the
/// space's own stored region otherwise.
fn space_region<'a>(engine: &'a NativeEngine, h: Handle, space: Record<'a>, region_type: i64) -> Result<Option<Record<'a>>> {
    let screen = engine.value(engine.handle(Key::id(h.owner()))?)?;
    Ok(space_regions(space, screen).and_then(|r| r.list("regionbase").find(|r| r.int("regiontype") == region_type)))
}

/// Boolean editor settings Blender computes from a bit field.
enum SpaceBit {
    /// `field & mask != 0`, inverted when the flag stores the hidden state.
    Flag(&'static str, i64, bool),
}

fn space_bit(ty: &str, key: &str) -> Option<SpaceBit> {
    use SpaceBit::Flag;
    if matches!(ty, "SpaceProperties" | "SpaceButs") {
        // Bit numbers are the `BCONTEXT_*` of each tab.
        let bit = match key.strip_prefix("show_properties_")? {
            "render" => 0, "scene" => 1, "world" => 2, "object" => 3, "data" => 4, "material" => 5,
            "texture" => 6, "particles" => 7, "physics" => 8, "bone" => 9, "modifiers" => 10,
            "constraints" => 11, "bone_constraints" => 12, "view_layer" => 13, "tool" => 14,
            "effects" => 15, "output" => 16, "collection" => 17, "strip" => 18, "strip_modifier" => 19,
            "compositor" => 20,
            _ => return None,
        };
        return Some(Flag("visible_tabs", 1 << bit, false));
    }
    if ty == "View3D" {
        let (field, kind) = key.strip_prefix("show_object_viewport_").map(|k| ("object_type_exclude_viewport", k))
            .or_else(|| key.strip_prefix("show_object_select_").map(|k| ("object_type_exclude_select", k)))?;
        // Bit numbers are the `OB_*` object types.
        let bit = match kind {
            "empty" => 0, "mesh" => 1, "curve" => 2, "surf" => 3, "font" => 4, "meta" => 5,
            "light" => 10, "camera" => 11, "speaker" => 12, "light_probe" => 13, "lattice" => 22,
            "armature" => 25, "curves" => 27, "pointcloud" => 28, "volume" => 29, "grease_pencil" => 30,
            _ => return None,
        };
        return Some(Flag(field, 1 << bit, true));
    }
    if matches!(ty, "SpaceAction") {
        return Some(match key {
            "overlays.show_overlays" => Flag("overlays.flag", 1, false),
            "overlays.show_scene_strip_range" => Flag("overlays.flag", 2, false),
            _ => return None,
        });
    }
    None
}

/// `View3DShading.type` as stored (`OB_WIRE`..`OB_RENDER`).
const SHADING_TYPES: [(i64, &str); 4] = [(2, "WIREFRAME"), (3, "SOLID"), (4, "MATERIAL"), (6, "RENDERED")];

/// The studio light a viewport's shading mode reads (`rna_View3DShading_studio_light_get_storage`).
fn studio_light_field(value: Record<'_>) -> &'static str {
    match (value.int("shading.type"), value.int("shading.light")) {
        (3, 2) => "shading.matcap",
        (3, _) => "shading.studio_light",
        _ => "shading.lookdev_light",
    }
}

/// `ED_space_image_show_*`: which of render, paint, UV editing and mask editing an image
/// editor is in.
fn image_editor_shows(engine: &NativeEngine, space: Record<'_>, path: &str) -> Result<bool> {
    let image = space.ptr("image");
    let render = image != 0 && matches!(engine.value(engine.handle(Key::id(image))?)?.int("type"), 4 | 5);
    let mode = space.int("mode");
    if path == "show_render" || render {
        return Ok(path == "show_render" && render);
    }
    if path == "show_paint" {
        return Ok(mode == 1);
    }
    // UV editing needs an edit mesh with a UV map (`EDBM_uv_check`).
    let mut uvedit = false;
    if mode == 3 && let Some(object) = engine.active_object() {
        let object = engine.value(object)?;
        if object.int("type") == 1 && object.int("mode") & 1 != 0 && object.ptr("data") != 0 {
            let mesh = engine.value(engine.handle(Key::id(object.ptr("data")))?)?;
            uvedit = !mesh.string("active_uv_map_attribute").is_empty();
        }
    }
    Ok(match path {
        "show_uvedit" => uvedit,
        _ => !uvedit && mode == 2,
    })
}

fn space_get(engine: &NativeEngine, h: Handle, value: Record<'_>, path: &str) -> Result<Option<Value>> {
    if !is_space(value) {
        return Ok(None);
    }
    if value.ty() == "SpaceImage" && matches!(path, "show_render" | "show_paint" | "show_uvedit" | "show_maskedit") {
        return Ok(Some(json!(image_editor_shows(engine, value, path)?)));
    }
    if path=="studio_asset_shelf_unseen" {
        let unseen=space_region(engine,h,value,14)?.is_some_and(|region|
            region.int("flag")&((1<<7)|1)==1 &&
            region.follow("regiondata").is_none_or(|data|data.ptr("active_shelf")==0));
        return Ok(Some(json!(unseen)));
    }
    if let Some((region_type, mask)) = region_toggle(path) {
        let region = space_region(engine, h, value, region_type)?;
        return Ok(Some(json!(region.is_none_or(|r| r.int("flag") & mask == 0))));
    }
    if path == "has_ghost_curves" && matches!(value.ty(), "SpaceGraph" | "SpaceIpo") {
        let list = if value.field("runtime.ghost_curves").is_some() { "runtime.ghost_curves" } else { "ghost_curves" };
        return Ok(Some(json!(value.list(list).next().is_some())));
    }
    if path == "show_locked_time" {
        let region_type = if value.ty() == "SpaceClip" { 7 } else { WINDOW_REGION };
        let region = space_region(engine, h, value, region_type)?;
        return Ok(Some(json!(region.is_some_and(|r| r.int("v2d.flag") & 1 != 0))));
    }
    if let Some(SpaceBit::Flag(field, mask, hidden)) = space_bit(value.ty(), path) {
        return Ok(Some(json!((value.int(field) & mask != 0) != hidden)));
    }
    Ok(match (value.ty(), path) {
        ("SpaceProperties" | "SpaceButs" | "SpaceUserPref", "tab_search_results") => {
            // One entry per tab; nothing is highlighted without a search.
            let tabs = if value.ty() == "SpaceUserPref" { 17 } else { 20 };
            Some(json!(vec![false; tabs]))
        }
        ("SpaceProperties" | "SpaceButs" | "SpaceUserPref", "search_filter") => {
            let region = engine.screen_space_window_region(h)?;
            Some(json!(region.map_or("", |region| engine.screen_region_search(region))))
        }
        ("View3D", "use_local_camera") => Some(json!(value.int("scenelock") & 1 == 0)),
        ("View3D", "shading.type") => {
            let stored = value.int("shading.type");
            SHADING_TYPES.iter().find(|item| item.0 == stored).map(|item| json!(item.1))
        }
        ("View3D", "shading.studio_light") => Some(json!(value.string(studio_light_field(value)))),
        _ => None,
    })
}

fn space_set(engine: &mut NativeEngine, h: Handle, path: &str, value: &Value) -> Result<bool> {
    let record = engine.value(h)?;
    if !is_space(record) {
        return Ok(false);
    }
    let flag = |v: &Value| v.as_bool().ok_or_else(|| ShimError::rna_type(format!("{path} requires a bool")));
    if let Some((region_type, mask)) = region_toggle(path) {
        let shown = flag(value)?;
        // Hiding the header hides the tool header with it; showing it restores what the user chose.
        let mut targets = vec![(region_type, shown)];
        if path == "show_region_header" {
            let tool = space_region(engine, h, record, 12)?;
            let restore = tool.is_some_and(|r| r.int("flag") & (1 << 7) == 0);
            targets.push((12, shown && restore));
        }
        let mut writes = Vec::with_capacity(targets.len());
        for (region_type, shown) in targets {
            if let Some(region) = space_region(engine, h, record, region_type)?
                && region.int("alignment") != 0
            {
                let flags = region.int("flag");
                let user_hidden=if region_type==14{1<<7}else{0};
                let next=if shown {flags&!(mask|user_hidden)} else {flags|mask|user_hidden};
                writes.push((Key::data(h.owner(), region.old()),next));
            }
        }
        engine.edit_view_state(|edit| writes.iter().try_for_each(|&(key, flags)| edit.int(key, "flag", flags)))?;
        return Ok(true);
    }
    if path == "show_locked_time" {
        let sync = flag(value)?;
        let region_type = if record.ty() == "SpaceClip" { 7 } else { WINDOW_REGION };
        if let Some(region) = space_region(engine, h, record, region_type)? {
            let key = Key::data(h.owner(), region.old());
            let flags = region.int("v2d.flag");
            engine.edit_view_state(|edit| edit.int(key, "v2d.flag", if sync { flags | 1 } else { flags & !1 }))?;
        }
        return Ok(true);
    }
    if let Some(SpaceBit::Flag(field, mask, hidden)) = space_bit(record.ty(), path) {
        let on = flag(value)?;
        let bits = record.int(field);
        let next = if on != hidden { bits | mask } else { bits & !mask };
        engine.edit(|edit| edit.int(h.key, field, next))?;
        return Ok(true);
    }
    match (record.ty(), path) {
        ("SpaceProperties" | "SpaceButs" | "SpaceUserPref", "search_filter") => {
            let search = value.as_str().ok_or_else(|| ShimError::rna_type("search_filter requires a string"))?.to_owned();
            if let Some(region) = engine.screen_space_window_region(h)? {
                engine.screen_set_region_search(region, search);
            }
        }
        ("View3D", "use_local_camera") => {
            let local = flag(value)?;
            let lock = record.int("scenelock");
            engine.edit(|edit| edit.int(h.key, "scenelock", if local { lock & !1 } else { lock | 1 }))?;
        }
        ("View3D", "shading.type") => {
            let next = value.as_str().and_then(|name| SHADING_TYPES.iter().find(|item| item.1 == name))
                .ok_or_else(|| ShimError::value("shading.type expects WIREFRAME, SOLID, MATERIAL or RENDERED"))?.0;
            let previous = record.int("shading.type");
            engine.edit(|edit| {
                if next == 6 && previous != 6 {
                    edit.int(h.key, "shading.prev_type", previous)?;
                }
                edit.int(h.key, "shading.type", next)
            })?;
        }
        ("View3D", "shading.studio_light") => {
            let name = value.as_str().ok_or_else(|| ShimError::rna_type("studio_light requires a name"))?;
            let field = studio_light_field(record);
            engine.edit(|edit| edit.string(h.key, field, name))?;
        }
        _ => return Ok(false),
    }
    Ok(true)
}

fn image_grid_field(path: &str) -> (&'static str, [i64; 2]) {
    match path {
        "uv_editor.tile_grid_shape" => ("tile_grid_shape", [10, 100]),
        _ => ("custom_grid_subdiv", [5000, 5000]),
    }
}

pub(super) fn get(engine: &NativeEngine, h: Handle, value: Record<'_>, path: &str) -> Result<Option<Value>> {
    if let Some((prefix, field, kind)) = file_param(value.ty(), path) {
        let record = if prefix.is_empty() { value } else { value.field("base_params").unwrap_or(value) };
        return Ok(Some(match kind {
            FileParam::Text(_) => json!(record.string(field)),
            FileParam::Integer(..) => json!(record.int(field)),
            FileParam::Flag(mask, invert) => json!((record.int(field) & mask != 0) ^ invert),
            FileParam::Enum(items) => {
                let n = record.int(field);
                json!(items.iter().find(|item| item.0 == n).unwrap_or(&items[0]).1)
            }
        }));
    }
    if let Some(found) = space_get(engine, h, value, path)? {
        return Ok(Some(found));
    }
    Ok(Some(match (value.ty(), path) {
        ("ARegion", "active_panel_category") => {
            let available = engine.screen_panel_categories(h);
            let active = value.list(PANEL_CATEGORIES).map(|item| item.string("idname"))
                .find(|name| available.is_none_or(|categories| categories.iter().any(|category| category == name)))
                .or_else(|| available.and_then(|categories| categories.first()).map(String::as_str));
            json!(active.unwrap_or("UNSUPPORTED"))
        }
        ("ARegion", "alignment") => json!([
            "NONE", "TOP", "BOTTOM", "LEFT", "RIGHT", "HORIZONTAL_SPLIT", "VERTICAL_SPLIT", "FLOAT", "QUAD_SPLIT",
        ].get((value.int("alignment") & 15) as usize).copied()),
        ("SpaceNode", "tree_type") => json!(value.string("tree_idname")),
        ("SpaceNode", "node_tree_sub_type") => json!(node_subtypes(value)[usize::from(value.int(node_subtype_field(value)) == 1)]),
        ("SpaceNode", "backdrop_offset") => json!([value.float("xof"), value.float("yof")]),
        ("SpaceImage", "pivot_point") => json!(IMAGE_PIVOTS.get(value.int("around") as usize)),
        ("SpaceImage", "uv_editor.custom_grid_subdivisions" | "uv_editor.tile_grid_shape") => {
            let (field, _) = image_grid_field(path);
            let Some(field) = value.field(field) else { return Ok(None); };
            json!([field.at(0).map_or(0, |v| v.int("")), field.at(1).map_or(0, |v| v.int(""))])
        }
        ("bNodeTreePath", "name") => json!(value.string("display_name")),
        ("SpaceText", "show_word_wrap") => json!(value.int("wordwrap") != 0),
        ("FileAssetSelectParams", "catalog_id") => json!(super::assets::catalog_id(value)),
        ("FileAssetSelectParams", "asset_library_reference") => {
            let name = match value.int("asset_library_ref.type") {
                2 => "ALL".into(),
                3 => "ESSENTIALS".into(),
                4 => "ONLINE_ESSENTIALS".into(),
                100.. => engine.with_user_preferences(|prefs| Ok(
                    usize::try_from(value.int("asset_library_ref.custom_library_index")).ok()
                        .and_then(|i| prefs.list(prefs.root(), "asset_libraries").nth(i))
                        .and_then(|lib| prefs.text(lib, "name")).unwrap_or("LOCAL").to_owned()
                ))?,
                _ => "LOCAL".into(),
            };
            json!(name)
        }
        ("WorkSpace", "_studio_order") => json!(value.int("order")),
        // The view pivot and rotation are stored negated and inverted.
        ("RegionView3D", "view_location") => json!(value.floats::<3>("ofs").map(|v| -v)),
        ("RegionView3D", "view_rotation") => json!(invert_quat(value.floats("viewquat"))),
        _ => return Ok(None),
    }))
}

pub(super) fn set(engine: &mut NativeEngine, h: Handle, path: &str, value: &Value) -> Result<bool> {
    if space_set(engine, h, path, value)? {
        return Ok(true);
    }
    let record = engine.value(h)?;
    if let Some((prefix, field, kind)) = file_param(record.ty(), path) {
        let base = if prefix.is_empty() { record } else { record.field("base_params").unwrap_or(record) };
        let key = format!("{prefix}{field}");
        let invalid = || ShimError::rna_type(format!("invalid value for {path}"));
        let n = match kind {
            FileParam::Text(false) => return Err(ShimError::value(format!("{path} is read-only"))),
            FileParam::Text(true) => {
                engine.file_browser_edit_fields(h, &[(&key, value.as_str().ok_or_else(invalid)?)], &[])?;
                return Ok(true);
            }
            FileParam::Integer(min, max) => value.as_i64().ok_or_else(invalid)?.clamp(min, max),
            FileParam::Flag(mask, invert) => {
                let flags = base.int(field);
                if value.as_bool().ok_or_else(invalid)? ^ invert { flags | mask } else { flags & !mask }
            }
            FileParam::Enum(items) => items.iter().find(|item| value.as_str() == Some(item.1)).map(|item| item.0).ok_or_else(invalid)?,
        };
        engine.file_browser_edit_fields(h, &[], &[(&key, n)])?;
        return Ok(true);
    }
    match (record.ty(), path) {
        ("ARegion", "active_panel_category") => {
            let name = value.as_str().ok_or_else(|| ShimError::rna_type("active_panel_category expects an enum identifier"))?;
            if !matches!(record.int("regiontype"), 4 | 5) && record.ptr("panels_category_active.first") == 0 {
                return Err(ShimError::value("this region does not support panel categories"));
            }
            engine.screen_set_panel_category(h, name)?;
        }
        ("FileAssetSelectParams", "asset_library_reference") => {
            let name = value.as_str().ok_or_else(|| ShimError::rna_type("asset_library_reference expects an enum identifier"))?;
            let (kind, index) = match name {
                "LOCAL" => (1, -1),
                "ALL" => (2, -1),
                "ESSENTIALS" => (3, -1),
                "ONLINE_ESSENTIALS" => (4, -1),
                _ => {
                    let index = engine.with_user_preferences(|prefs| Ok(
                        prefs.list(prefs.root(), "asset_libraries").position(|lib|
                            prefs.text(lib, "name") == Some(name) && prefs.int(lib, "flag").unwrap_or(0) & 2 == 0)
                    ))?.ok_or_else(|| ShimError::value(format!("unknown asset library {name:?}")))?;
                    (100, index as i64)
                }
            };
            engine.file_browser_edit_fields(h, &[], &[
                ("asset_library_ref.type", kind), ("asset_library_ref.custom_library_index", index),
            ])?;
        }
        ("SpaceNode", "tree_type") => {
            let tree_type = value.as_str().filter(|s| matches!(*s,
                "ShaderNodeTree" | "CompositorNodeTree" | "GeometryNodeTree" | "TextureNodeTree"))
                .ok_or_else(|| ShimError::value("expected a registered node tree type"))?;
            engine.edit(|e| set_node_tree_type(e, h.key, tree_type))?;
        }
        ("SpaceNode", "node_tree_sub_type") => {
            let next = node_subtypes(record).iter().position(|&name| value.as_str() == Some(name))
                .ok_or_else(|| ShimError::value("invalid node tree sub-type for this editor"))?;
            let field = node_subtype_field(record);
            let flags = record.int("flag");
            engine.edit(|e| {
                e.int(h.key, field, next as i64)?;
                if next == 1 { e.int(h.key, "flag", flags & !(1 << 12))?; }
                Ok(())
            })?;
        }
        ("SpaceNode", "backdrop_offset") => {
            let [x, y] = components::<2>(value, path)?;
            engine.edit_view_state(|e| {
                e.floats(h.key, "xof", &[x])?;
                e.floats(h.key, "yof", &[y])
            })?;
        }
        ("SpaceImage", "pivot_point") => {
            let items = if record.int("mode") == 1 { &IMAGE_PIVOTS[..] } else { &IMAGE_PIVOTS[..4] };
            let index = items.iter().position(|&name| value.as_str() == Some(name))
                .ok_or_else(|| ShimError::value("invalid image pivot point"))?;
            engine.edit_view_state(|e| e.int(h.key, "around", index as i64))?;
        }
        ("SpaceImage", "uv_editor.custom_grid_subdivisions" | "uv_editor.tile_grid_shape") => {
            let (field, max) = image_grid_field(path);
            let Some(items) = value.as_array().filter(|items| items.len() == 2) else {
                return Err(ShimError::rna_type(format!("{path} expects two integers")));
            };
            let [Some(x), Some(y)] = [items[0].as_i64(), items[1].as_i64()] else {
                return Err(ShimError::rna_type(format!("{path} expects two integers")));
            };
            let endian = record.header().endian;
            engine.edit_view_state(|e| {
                let bytes = e.field(h.key, field)?;
                let Some((x_out, y_out)) = bytes.split_at_mut_checked(4) else {
                    return Err(ShimError::value(format!("invalid {field} DNA")));
                };
                super::edit::write_uint(endian, x_out, x.clamp(1, max[0]) as u64)?;
                super::edit::write_uint(endian, y_out, y.clamp(1, max[1]) as u64)
            })?;
        }
        ("SpaceText", "show_word_wrap") => {
            let wrap = value.as_bool().ok_or_else(|| ShimError::rna_type("show_word_wrap requires a bool"))?;
            engine.edit(|e| {
                e.int(h.key, "wordwrap", i64::from(wrap))?;
                e.int(h.key, "left", 0)
            })?;
        }
        ("RegionView3D", "view_location") => {
            let ofs = components::<3>(value, path)?.map(|v| -v);
            engine.edit(|e| e.floats(h.key, "ofs", &ofs))?;
        }
        ("RegionView3D", "view_rotation") => {
            let quat = invert_quat(components::<4>(value, path)?);
            set_view_rotation(engine, h, quat)?;
        }
        ("RegionView3D", "view_matrix") => {
            // `ED_view3d_from_m4` of the inverse keeps the view distance.
            let world = glam::Mat4::from_cols_array(&components::<16>(value, path)?).inverse();
            let distance = engine.value(h)?.float("dist");
            let [x, y, z] = [world.x_axis, world.y_axis, world.z_axis].map(|a| a.truncate().normalize_or_zero());
            let ofs = (-world.w_axis.truncate() + z * distance).to_array();
            let q = glam::Quat::from_mat3(&glam::Mat3::from_cols(x, y, z)).normalize().conjugate();
            engine.edit(|e| e.floats(h.key, "ofs", &ofs))?;
            set_view_rotation(engine, h, [q.w, q.x, q.y, q.z])?;
        }
        _ => return Ok(false),
    }
    Ok(true)
}

fn components<const N: usize>(value: &Value, path: &str) -> Result<[f32; N]> {
    let mut out = [0f32; N];
    let items = value.as_array().filter(|items| items.len() == N)
        .ok_or_else(|| ShimError::value(format!("{path} expects {N} numbers")))?;
    for (out, item) in out.iter_mut().zip(items) {
        *out = item.as_f64().ok_or_else(|| ShimError::value(format!("{path} expects {N} numbers")))? as f32;
    }
    Ok(out)
}

/// `invert_qt_qt` on a `[w, x, y, z]` quaternion.
fn invert_quat([w, x, y, z]: [f32; 4]) -> [f32; 4] {
    let length = w * w + x * x + y * y + z * z;
    let scale = if length == 0. { 0. } else { length.recip() };
    [w * scale, -x * scale, -y * scale, -z * scale]
}

/// A rotation other than the stored one leaves an axis-aligned view.
fn set_view_rotation(engine: &mut NativeEngine, h: Handle, quat: [f32; 4]) -> Result<()> {
    let old = engine.value(h)?.floats::<4>("viewquat");
    let turned = old.iter().zip(quat).any(|(a, b)| (a - b).abs() > 1e-6);
    engine.edit(|e| {
        e.floats(h.key, "viewquat", &quat)?;
        if turned { e.int(h.key, "view", 0)?; }
        Ok(())
    })
}

impl NativeEngine {
    pub fn screen_view2d_region_to_view(&self, region: Handle, xy: [f32; 2]) -> Result<[f32; 2]> {
        Ok(View2D::from_region(self.value(region)?)?.region_to_view(xy))
    }

    pub fn screen_view2d_view_to_region(&self, region: Handle, xy: [f32; 2], clip: bool) -> Result<[i32; 2]> {
        Ok(View2D::from_region(self.value(region)?)?.view_to_region(xy, clip))
    }

    pub fn screen_view2d_bounds(&self, region: Handle, name: &str) -> Result<Value> {
        let value = self.value(region)?;
        let view = value.field("v2d").ok_or_else(|| ShimError::missing("Region.view2d"))?;
        let bounds = view.field(name).ok_or_else(|| ShimError::missing("View2D bounds"))?;
        if name == "mask" {
            let [xmin, xmax, ymin, ymax] = RECT.map(|k| bounds.int(k));
            Ok(json!({"xmin": xmin, "xmax": xmax, "ymin": ymin, "ymax": ymax}))
        } else {
            let [xmin, xmax, ymin, ymax] = RECT.map(|k| bounds.float(k));
            Ok(json!({"xmin": xmin, "xmax": xmax, "ymin": ymin, "ymax": ymax}))
        }
    }

    pub fn screen_panel_category_history(&self, region: Handle) -> Result<impl Iterator<Item = &str>> {
        let record = self.value(region)?;
        if record.ty() != "ARegion" {
            return Err(ShimError::rna_type("expected a Region"));
        }
        Ok(record.list(PANEL_CATEGORIES).map(|item| item.string("idname")))
    }

    fn screen_set_panel_category(&mut self, region: Handle, name: &str) -> Result<()> {
        if name.is_empty() || name.len() >= 64 || name.contains('\0') {
            return Err(ShimError::value("invalid panel category identifier"));
        }
        let previous = {
            let value = self.value(region)?;
            let mut items = value.list(PANEL_CATEGORIES);
            if items.next().is_some_and(|item| item.string("idname") == name) {
                return Ok(());
            }
            items.find(|item| item.string("idname") == name)
                .map(|item| Key::data(region.owner(), item.old()))
        };
        self.edit(|edit| {
            let item = if let Some(item) = previous {
                edit.unlink(region.key, PANEL_CATEGORIES, item)?;
                item
            } else {
                let item = edit.add(region.owner(), "PanelCategoryStack", 1)?;
                edit.string(item, "idname", name)?;
                item
            };
            edit.prepend(region.key, PANEL_CATEGORIES, item)
        })
    }

    pub fn screen_project_section(&mut self, space: Handle, set: Option<&str>) -> Result<&'static str> {
        const SECTIONS: &[&str] = &["General", "Variables", "Asset Libraries"];
        let value = self.value(space)?;
        if value.ty() != "SpaceProject" {
            return Err(ShimError::rna_type("expected SpaceProject"));
        }
        let region = self.screen_space_window_region(space)?
            .ok_or_else(|| ShimError::missing("Project window region"))?;
        let current = self.value(region)?.list(PANEL_CATEGORIES).find_map(|row| {
            SECTIONS.iter().copied().find(|&section| row.string("idname") == section)
        }).unwrap_or(SECTIONS[0]);
        let Some(name) = set else { return Ok(current); };
        let name = SECTIONS.iter().copied().find(|&section| section == name)
            .ok_or_else(|| ShimError::value("unknown Project section"))?;
        if name != current {
            self.screen_set_panel_category(region, name)?;
        }
        Ok(name)
    }

    pub fn screen_space_window_region(&self, space: Handle) -> Result<Option<Handle>> {
        let value = self.value(space)?;
        let screen = self.value(self.handle(Key::id(space.owner()))?)?;
        space_regions(value, screen).and_then(|r| r.list("regionbase").find(|r| r.int("regiontype") == WINDOW_REGION))
            .map(|r| self.handle(Key::data(space.owner(), r.old()))).transpose()
    }

    pub(super) fn screen_rna_pointer(&self, h: Handle, value: Record<'_>, key: &str) -> Result<Option<Option<Handle>>> {
        let address = match (value.ty(), key) {
            ("ARegion", "data") => {
                let active = self.screen_active(None).is_some_and(|screen| screen.old() == h.owner());
                if active { region_3d(value).unwrap_or(0) } else { 0 }
            }
            ("ScrArea", "spaces.active") => value.ptr("spacedata.first"),
            ("View3D", "region_3d") => {
                let screen = self.value(self.handle(Key::id(h.owner()))?)?;
                space_regions(value, screen).and_then(|r| r.follow("regionbase.last"))
                    .and_then(region_3d).unwrap_or(0)
            }
            ("SpaceNode", "node_tree" | "edit_tree") => {
                let stored = value.ptr(if key == "edit_tree" { "edittree" } else { "nodetree" });
                if stored == 0 && value.string("tree_idname") == "ShaderNodeTree" && value.int("flag") & (1 << 12) == 0 {
                    let target = match value.int("shaderfrom") {
                        0 => if let Some(object) = self.active_object() {
                            let ob = self.value(object)?;
                            if ob.int("type") == 10 {
                                self.ptr(object, "data")?
                            } else {
                                let index = ob.int("actcol").saturating_sub(1).max(0) as usize;
                                self.material_slots(object).ok().and_then(|slots| slots.get(index).copied().flatten())
                            }
                        } else {
                            None
                        },
                        1 => self.ptr(self.active_scene()?, "world")?,
                        _ => None,
                    };
                    match target { Some(id) => self.value(id)?.ptr("nodetree"), None => 0 }
                } else {
                    stored
                }
            }
            ("SpaceGraph" | "SpaceIpo", "dopesheet") => value.ptr("ads"),
            ("SpaceProperties" | "SpaceButs", "pin_id") => value.ptr("pinid"),
            ("SpaceFile", "params") => value.ptr(if value.int("browse_mode") == 1 { "asset_params" } else { "params" }),
            _ => return Ok(None),
        };
        Ok(Some((address != 0).then(|| self.paths_pointer_target_handle(h.owner(), address)).transpose()?))
    }

    pub(super) fn screen_quad_views(&self, h: Handle) -> Result<Vec<Handle>> {
        let space = self.value(h)?;
        let screen = self.value(self.handle(Key::id(h.owner()))?)?;
        let Some(owner) = space_regions(space, screen) else { return Ok(Vec::new()); };
        let Some(last) = owner.follow("regionbase.last").filter(|r| r.int("alignment") == QUAD_REGION)
        else { return Ok(Vec::new()); };
        let mut regions = [last; 4];
        for i in (0..3).rev() {
            let Some(prev) = regions[i + 1].follow("prev") else { return Ok(Vec::new()); };
            regions[i] = prev;
        }
        regions.into_iter().filter_map(region_3d)
            .map(|old| self.handle(Key::data(h.owner(), old))).collect()
    }

    pub fn screen_node_cursor(&mut self, space: Handle, set: Option<[f32; 2]>) -> Result<[f32; 2]> {
        is_space_node(self.value(space)?)?;
        if let Some(value) = set {
            self.writable(space)?;
            Arc::make_mut(self.doc.node_editor_cursors.get_or_insert_with(|| Arc::new(HashMap::new())))
                .insert(space, value);
            return Ok(value);
        }
        Ok(self.doc.node_editor_cursors.as_ref().and_then(|cursors| cursors.get(&space).copied()).unwrap_or([0.; 2]))
    }

    pub fn screen_node_view_bounds(&mut self, space: Handle, set: Option<[f32; 4]>, size: Option<[i32; 2]>) -> Result<[f32; 4]> {
        let value = self.value(space)?;
        is_space_node(value)?;
        let region = self.screen_space_window_region(space)?
            .ok_or_else(|| ShimError::missing("node editor window region"))?;
        let view = View2D::from_region(self.value(region)?)?;
        let current = view.cur;
        let path = value.follow("treepath.last");
        let tree = path.and_then(|p| p.follow("nodetree")).or_else(|| value.follow("edittree"));
        let Some(bounds) = set else {
            if let Some(saved) = path.or(tree) {
                let width = saved.float("view_width");
                if width > 0. {
                    let [x,y] = saved.floats::<2>("view_center");
                    let old_width = current[1]-current[0];
                    let old_height = current[3]-current[2];
                    let half_height = if old_width>0. && old_height>0. { width*old_height/old_width*0.5 } else { width*0.5 };
                    return Ok([x-width*0.5,x+width*0.5,y-half_height,y+half_height]);
                }
            }
            return Ok(current);
        };
        let [left,right,bottom,top] = bounds;
        if !bounds.iter().all(|v|v.is_finite()) || left>=right || bottom>=top {
            return Err(ShimError::range("node editor view bounds"));
        }
        let mask=size.map(|[w,h]|[0,(w-1).max(1),0,(h-1).max(1)]);
        if current == bounds && mask.is_none_or(|m| m == view.mask) {
            return Ok(bounds);
        }
        self.writable(space)?;
        let path = path.map(|p| Key::data(space.owner(),p.old()));
        let tree=self.ptr(space,"edit_tree")?.filter(|&tree|self.writable(tree).is_ok());
        let center = [left+(right-left)*0.5,bottom+(top-bottom)*0.5];
        let width = right-left;
        self.edit_layout_state(|edit| {
            for (field,v) in [
                ("v2d.cur.xmin",left),("v2d.cur.xmax",right),("v2d.cur.ymin",bottom),("v2d.cur.ymax",top),
            ] {
                edit.floats(region.key,field,&[v])?;
            }
            if let Some(mask)=mask {
                for (field,v) in [
                    ("v2d.mask.xmin",mask[0]),("v2d.mask.xmax",mask[1]),
                    ("v2d.mask.ymin",mask[2]),("v2d.mask.ymax",mask[3]),
                ] {
                    edit.int(region.key,field,i64::from(v))?;
                }
            }
            for key in path.into_iter().chain(tree.map(|t|t.key)) {
                edit.floats(key,"view_center",&center)?;
                edit.floats(key,"view_width",&[width])?;
            }
            Ok(())
        })?;
        Ok(bounds)
    }

    pub fn screen_node_tree_path_start(&mut self, space: Handle, tree: Option<Handle>) -> Result<()> {
        self.writable(space)?;
        is_space_node(self.value(space)?)?;
        if let Some(tree) = tree {
            if self.value(tree)?.ty() != "bNodeTree" {
                return Err(ShimError::rna_type("expected a NodeTree"));
            }
            let region = self.screen_space_window_region(space)?;
            self.editor_node_path_start(space, region, tree)
        } else {
            self.screen_reset_node_path(space)
        }
    }

    pub(super) fn screen_rna_set_pointer(&mut self, space: Handle, key: &str, target: Option<Handle>) -> Result<bool> {
        match (self.value(space)?.ty(), key) {
            ("SpaceText", "text") => {
                self.apidata_text_editor_set_text(space, target)?;
                return Ok(true);
            }
            ("SpaceNode", "node_tree") => {}
            _ => return Ok(false),
        }
        if let Some(tree) = target {
            let space_value = self.value(space)?;
            let tree = self.value(tree)?;
            if tree.ty() != "bNodeTree" || tree.string("idname") != space_value.string("tree_idname") {
                return Err(ShimError::rna_type("node tree does not match the editor tree type"));
            }
            if tree.string("idname") == "GeometryNodeTree" {
                let flag = if space_value.int(node_subtype_field(space_value)) == 0 { 1 << 6 } else { 1 };
                if tree.follow("geometry_node_asset_traits").is_none_or(|traits| traits.int("flag") & flag == 0) {
                    return Err(ShimError::value("geometry node group does not support this editor usage"));
                }
            }
        }
        self.screen_node_tree_path_start(space, target)?;
        Ok(true)
    }

    fn screen_reset_node_path(&mut self, space: Handle) -> Result<()> {
        let owner = space.owner();
        self.edit(|edit| {
            for p in edit.value(space.key)?.list("treepath") {
                edit.delete(Key::data(owner, p.old()))?;
            }
            edit.ptr(space.key, "treepath.first", 0)?;
            edit.ptr(space.key, "treepath.last", 0)?;
            edit.ptr(space.key, "nodetree", 0)?;
            edit.ptr(space.key, "edittree", 0)
        })
    }
}
