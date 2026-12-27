use super::*;
use super::data_blocks::{operator_bool, operator_int, operator_string};
use ba_core::dom::vse::{NewStrip, bounds, content_length, fps};

mod select;
mod timeline;
pub(super) use files::relative_to_blend;
pub(super) use timeline::{place_added_strips, place_timeline_group, remove_gaps, resolve_transformed, ripple_delete, ripple_trim, split_at};
mod text;
mod modifiers;
mod files;
pub(super) use files::image_number;
pub(super) use select::{selected_preview_origins, selected_preview_shapes};
use select::preview_overlay;

/// `sequencer.retiming_transition_add` or `..._freeze_frame_add` on the selected retiming keys.
pub(super) fn retime_selection<const TRANSITION: bool>(e: &mut NativeEngine, duration: f64, t: &Targets, notes: &mut Vec<String>) -> Rna<&'static str> {
    let key = if TRANSITION { "SEQUENCER_OT_retiming_transition_add" } else { "SEQUENCER_OT_retiming_freeze_frame_add" };
    let mut p = Map::new();
    p.insert(key.into(), serde_json::json!({"duration": duration}));
    timeline::retime::<TRANSITION>(e, &p, t, notes)
}

/// The preview overlay of the sequencer `area` showing `sequencer_scene`.
pub(super) fn preview_overlay_data(e: &NativeEngine, sequencer_scene: Handle, area: Handle,
    jail: &crate::native_script_ops::fs::Jail) -> Rna<Value> {
    let t = Targets { sequencer_scene: Some(sequencer_scene), area: Some(area), ..Targets::default() };
    preview_overlay(e, &t, jail)
}
mod otio;
mod view;

const FINISHED: &str = "FINISHED";
const CANCELLED: &str = "CANCELLED";
macro_rules! op {
    ($id:literal, $poll:ident, $run:expr $(, $key:literal)* $(,)?) => {
        Op { id: $id, keys: &[$($key),*], poll: $poll, run: $run }
    }
}
pub(super) const OPS: &[Op] = &[
    op!("scene.new_sequencer", scene_strip, timeline::new_scene, "type"),
    op!("sequencer.add_strip_modifier_menu", strip_modifier_tab, modifiers::menu),
    op!("sequencer.box_blade", area_edit, timeline::blade, "xmin", "xmax", "ymin", "ymax", "mode", "type", "remove_gaps", "only_selected", "ignore_selection", "ignore_connections", "wait_for_input"),
    op!("sequencer.change_scene", scene_strip, timeline::change_scene, "scene"),
    op!("sequencer.effect_strip_add", area, timeline::add_effect, "type", "move_strips_after_add", "frame_start", "frame_end", "length", "channel", "input1", "input2", "replace_sel", "overlap", "overlap_mode", "skip_locked_or_muted_channels", "width", "height", "color"),
    op!("sequencer.connect", has_editor, timeline::connect::<true>, "toggle"),
    op!("sequencer.cursor_set", preview, view::cursor, "location"),
    op!("sequencer.disconnect", has_editor, timeline::connect::<false>),
    op!("sequencer.enable_proxies", has_editor, timeline::enable_proxies, "proxy_25", "proxy_50", "proxy_75", "proxy_100", "overwrite"),
    op!("sequencer.images_separate", has_editor, timeline::separate_images, "length"),
    op!("sequencer.mask_strip_add", area, timeline::add_mask, "mask", "move_strips_after_add", "frame_start", "channel", "replace_sel", "overlap", "overlap_mode", "skip_locked_or_muted_channels"),
    op!("sequencer.meta_toggle", has_editor, timeline::meta),
    op!("sequencer.movieclip_strip_add", area, timeline::add_movieclip, "clip", "move_strips_after_add", "frame_start", "channel", "replace_sel", "overlap", "overlap_mode", "skip_locked_or_muted_channels"),
    op!("sequencer.offset_clear", has_editor, timeline::offset_clear),
    op!("sequencer.refresh_all", area_edit, files::refresh),
    op!("sequencer.rename_channel", channel_region, view::rename_channel),
    op!("sequencer.rendersize", has_editor, timeline::rendersize),
    op!("sequencer.retiming_add_freeze_frame_slide", retiming_poll, timeline::retime::<false>, "SEQUENCER_OT_retiming_freeze_frame_add", "TRANSFORM_OT_seq_slide"),
    op!("sequencer.retiming_add_transition_slide", retiming_poll, timeline::retime::<true>, "SEQUENCER_OT_retiming_transition_add", "TRANSFORM_OT_seq_slide"),
    op!("sequencer.retiming_show", area_edit, timeline::retiming_show),
    op!("sequencer.scene_frame_range_update", scene_strip, timeline::deprecated_scene_range),
    op!("sequencer.scene_strip_add", area, timeline::add_scene, "scene", "move_strips_after_add", "frame_start", "channel", "replace_sel", "overlap", "overlap_mode", "skip_locked_or_muted_channels"),
    op!("sequencer.scene_strip_add_new", area, timeline::add_scene_new, "type", "move_strips_after_add", "frame_start", "channel", "replace_sel", "overlap", "overlap_mode", "skip_locked_or_muted_channels"),
    op!("sequencer.select_handle", area, select::select_handle, "wait_to_deselect_others", "use_select_on_click", "mouse_x", "mouse_y", "ignore_connections"),
    op!("sequencer.select_less", has_editor, select::adjacent::<1>),
    op!("sequencer.select_linked", has_editor, select::adjacent::<2>),
    op!("sequencer.select_linked_pick", area, select::adjacent::<3>, "extend"),
    op!("sequencer.select_more", has_editor, select::adjacent::<0>),
    op!("sequencer.select_side", has_editor, select::side, "side"),
    op!("sequencer.slip", has_editor, timeline::slip, "offset", "frame_offset", "slip_keyframes", "use_cursor_position", "ignore_connections"),
    op!("sequencer.split_multicam", multicam_poll, timeline::split_multicam, "camera"),
    op!("sequencer.strip_modifier_copy", active_poll, modifiers::copy, "type", "modifier"),
    op!("sequencer.strip_modifier_duplicate", active_poll, modifiers::duplicate, "modifier"),
    op!("sequencer.strip_modifier_equalizer_redefine", active_poll, modifiers::equalizer, "name", "graphs"),
    op!("sequencer.strip_modifier_move", active_poll, modifiers::move_step, "name", "direction"),
    op!("sequencer.strip_modifier_move_to_index", active_poll, modifiers::move_index, "modifier", "index"),
    op!("sequencer.strip_modifier_remove", active_poll, modifiers::remove, "name"),
    op!("sequencer.strip_modifier_set_active", active_poll, modifiers::set_active, "modifier"),
    op!("sequencer.strip_transform_clear", has_editor, timeline::transform_clear, "property"),
    op!("sequencer.strip_transform_fit", has_editor, timeline::transform_fit, "fit_method"),
    op!("sequencer.swap_data", area, timeline::swap_data),
    op!("sequencer.swap_inputs", swap_inputs_poll, timeline::swap_inputs),
    op!("sequencer.text_delete", text_editing, text::delete, "type"),
    op!("sequencer.text_deselect_all", text_editing, text::deselect),
    op!("sequencer.text_edit_copy", text_editing, text::copy::<false>),
    op!("sequencer.text_edit_cut", text_editing, text::copy::<true>),
    op!("sequencer.text_edit_mode_toggle", text_poll, text::toggle),
    op!("sequencer.text_edit_paste", text_editing, text::paste),
    op!("sequencer.text_insert", text_editing, text::insert::<false>, "string"),
    op!("sequencer.text_line_break", text_editing, text::insert::<true>),
    op!("sequencer.text_select_all", text_editing, text::select_all),
    op!("sequencer.view_all", area_edit, view::all),
    op!("sequencer.view_all_preview", area, view::all_preview),
    op!("sequencer.view_frame", area_edit, view::frame),
    op!("sequencer.view_ghost_border", preview, view::ghost, "xmin", "xmax", "ymin", "ymax", "wait_for_input"),
    op!("sequencer.view_zoom_ratio", area, view::zoom, "ratio"),
    op!("sound.update_animation_flags", any, files::flags),
    op!("sound.bake_animation", any, files::bake),
    op!("transform.seq_slide", area, timeline::slide, "value", "use_restore_handle_selection", "overlap_mode", "all_channels", "markers", "insert", "snap", "snap_elements", "use_snap_project", "snap_target", "use_snap_self", "use_snap_edit", "use_snap_nonedit", "use_snap_selectable", "snap_point", "snap_align", "snap_normal", "texture_space", "remove_on_cancel", "use_duplicated_keyframes", "view2d_edge_pan", "release_confirm", "use_accurate"),
];

macro_rules! filesel {
    ($($key:literal),* $(,)?) => {
        &["filepath", "check_existing", "filter_blender", "filter_backup", "filter_image", "filter_movie",
          "filter_python", "filter_font", "filter_sound", "filter_text", "filter_archive", "filter_btx",
          "filter_alembic", "filter_usd", "filter_obj", "filter_volume", "filter_folder", "filter_blenlib",
          "filemode", "display_type", "sort_method", $($key),*]
    }
}
const SOUND_OPEN: &[&str] = filesel!("relative_path", "hide_props_region", "show_multiview", "use_multiview", "cache", "mono");
const MIXDOWN: &[&str] = filesel!("relative_path", "accuracy", "container", "codec", "channels", "format", "mixrate", "bitrate", "split_channels");
pub(super) const RUN_OPS: &[RunOp] = &[
    RunOp::new("sequencer.add_scene_strip_from_scene_asset", &["asset_library_type", "asset_library_identifier", "relative_asset_identifier", "move_strips_after_add", "frame_start", "channel", "replace_sel", "overlap", "overlap_mode", "skip_locked_or_muted_channels"], area, files::scene_asset),
    RunOp::new("sequencer.change_path", filesel!("directory", "files", "relative_path", "hide_props_region", "use_sequence_detection", "use_placeholders"), files::path_poll, files::change_path),
    RunOp::new("sequencer.export_subtitles", filesel!("filter_glob", "hide_props_region"), files::subtitle_poll, files::export_subtitles),
    RunOp::new("sequencer.rebuild_proxy", &[], area_edit, files::rebuild_proxy),
    RunOp::new("sequencer.reload", &["adjust_length"], area_edit, files::reload),
    RunOp::new("sequencer.sample", &["size"], sample_poll, view::sample),
    RunOp::new("sequencer.select", &["wait_to_deselect_others", "use_select_on_click", "mouse_x", "mouse_y", "extend", "deselect", "toggle", "deselect_all", "select_passthrough", "center", "linked_handle", "linked_time", "side_of_frame", "ignore_connections"], area, select::select),
    RunOp::new("sequencer.select_box", &["xmin", "xmax", "ymin", "ymax", "mode", "tweak", "include_handles", "ignore_connections", "wait_for_input"], area, select::gesture::<0>),
    RunOp::new("sequencer.select_circle", &["x", "y", "radius", "wait_for_input", "mode", "ignore_connections"], area, select::gesture::<1>),
    RunOp::new("sequencer.select_lasso", &["path", "use_smooth_stroke", "smooth_stroke_factor", "smooth_stroke_radius", "mode"], area, select::gesture::<2>),
    RunOp::new("sequencer.view_selected", &[], area_edit, view::selected),
    RunOp::new("sequencer.text_cursor_move", &["type", "select_text"], text_editing, text::move_cursor),
    RunOp::new("sequencer.text_cursor_set", &["select_text"], text_editing,text::set_cursor),
    RunOp::new("sequencer.text_strip_add", filesel!("directory", "files", "relative_path", "hide_props_region", "move_strips_after_add", "frame_start", "length", "channel", "replace_sel", "overlap", "overlap_mode", "skip_locked_or_muted_channels", "text"), area, files::add_text),
    RunOp::new("sound.mixdown", MIXDOWN, any, files::mixdown),
    RunOp::new("sound.open", SOUND_OPEN, any, files::open::<false>),
    RunOp::new("sound.open_mono", SOUND_OPEN, any, files::open::<true>),
    RunOp::new("sound.pack", &[], files::sound_poll, files::pack),
    RunOp::new("sound.unpack", &["method", "id"], files::sound_poll, files::unpack),
    RunOp::new("wm.otio_export", filesel!("filter_glob", "use_resolve_metadata"), otio::export_poll, otio::export),
    RunOp::new("wm.otio_import", filesel!("directory", "files", "filter_glob", "hide_props_region"), any, otio::import),
];

fn scene(e:&NativeEngine,t:&Targets)->Rna<Handle> {t.sequencer_scene.map_or_else(||t.scene(e),Ok)}
fn editor(e:&NativeEngine,t:&Targets)->Rna<Handle> {e.ptr(scene(e,t)?,"sequence_editor")?.ok_or_else(||ShimError::missing("no sequence editor"))}
fn parent(e:&NativeEngine,t:&Targets)->Rna<Handle> {e.vse_current_parent(editor(e,t)?)}
fn active(e:&NativeEngine,t:&Targets)->Rna<Option<Handle>> {e.ptr(editor(e,t)?,"active_strip")}
fn any(_: &NativeEngine,_:&Targets,_:&str)->bool {true}
fn has_editor(e:&NativeEngine,t:&Targets,_:&str)->bool {editor(e,t).is_ok()}
fn area(e:&NativeEngine,t:&Targets,_:&str)->bool {t.area_space(e).is_some_and(|(ty,_)|ty==8) && scene(e,t).is_ok()}
fn area_edit(e:&NativeEngine,t:&Targets,m:&str)->bool {area(e,t,m)&&has_editor(e,t,m)}
fn channel_region(e:&NativeEngine,t:&Targets,m:&str)->bool {
    area_edit(e,t,m)&&t.region.and_then(|h|e.value(h).ok()).is_some_and(|r|r.int("regiontype")==2)
}
fn active_poll(e:&NativeEngine,t:&Targets,_:&str)->bool {active(e,t).is_ok_and(|h|h.is_some())}
/// The strip modifier tab of a properties editor, where the menu's shortcut lives.
fn strip_modifier_tab(e:&NativeEngine,t:&Targets,_:&str)->bool {
    t.area_space(e).filter(|&(ty,_)|ty==4).and_then(|(_,h)|e.value(h).ok()).is_some_and(|s|s.int("mainb")==19)
}
fn multicam_poll(e:&NativeEngine,t:&Targets,_:&str)->bool {
    active(e,t).ok().flatten().is_some_and(|h|e.value(h).is_ok_and(|s|s.int("type")==30))
}
fn scene_strip(e:&NativeEngine,t:&Targets,_:&str)->bool {active(e,t).ok().flatten().is_some_and(|h|e.value(h).is_ok_and(|s|s.int("type")==2))}
pub(super) fn retiming_poll(e:&NativeEngine,t:&Targets,_:&str)->bool {
    let Ok(scene)=scene(e,t) else {return false;};
    let Ok(editor)=editor(e,t) else {return false;};
    let Ok(Some(strip))=e.ptr(editor,"active_strip") else {return false;};
    let (Ok(v),Ok(view))=(e.value(strip),e.value(scene)) else {return false;};
    matches!(v.int("type"),0|1|2|3|4|6|7) && content_length(v,fps(view))>1
}
fn swap_inputs_poll(e:&NativeEngine,t:&Targets,m:&str)->bool {
    if !area_edit(e,t,m) {return false;}
    let Ok(Some(strip))=active(e,t) else {return false;};
    let Ok(v)=e.value(strip) else {return false;};
    let ty=v.int("type");
    let count=if ty==16 {
        usize::from(v.ptr("input1")!=0)+usize::from(v.ptr("input2")!=0)
    } else {
        match ty {8..=15|25|42=>2,26|27|29|40=>1,_=>0}
    };
    if count!=2 {return false;}
    if matches!(ty,8|13|25|16) {
        let (a,b)=(v.ptr("input1"),v.ptr("input2"));
        if a==0||b==0 {return false;}
        let (Some(va),Some(vb))=(e.document().get(a),e.document().get(b)) else {return false;};
        let Ok(view)=scene(e,t).and_then(|s|e.value(s)) else {return false;};
        if bounds(va,fps(view))!=bounds(vb,fps(view)) {return false;}
    }
    true
}
fn preview(e:&NativeEngine,t:&Targets,m:&str)->bool {area(e,t,m)&&t.area_space(e).and_then(|(_,h)|e.value(h).ok()).is_some_and(|s|matches!(s.int("view"),2|3))}
fn preview_only(e:&NativeEngine,t:&Targets)->bool {t.area_space(e).and_then(|(_,h)|e.value(h).ok()).is_some_and(|s|s.int("view")==2)}
fn sample_poll(e:&NativeEngine,t:&Targets,m:&str)->bool {
    area_edit(e,t,m)&&t.region.and_then(|h|e.value(h).ok()).is_some_and(|v|v.int("regiontype")==7)
        &&t.area_space(e).and_then(|(_,h)|e.value(h).ok()).is_some_and(|v|v.int("mainb")==1)
}
fn text_poll(e:&NativeEngine,t:&Targets,m:&str)->bool {
    area_edit(e,t,m) && active(e,t).ok().flatten().is_some_and(|h| {
        let Ok(v)=e.value(h) else {return false;};
        let Ok(scene)=scene(e,t).and_then(|s|e.value(s)) else {return false;};
        let [a,b]=bounds(v,fps(scene));
        v.int("type")==41 && (a..b).contains(&(scene.int("r.cfra") as i32)) && v.follow("effectdata").is_some_and(|text|text.float("text_size")>0.)
    })
}
fn text_editing(e:&NativeEngine,t:&Targets,m:&str)->bool {
    text_poll(e,t,m) && active(e,t).ok().flatten().is_some_and(|h|e.value(h).is_ok_and(|v|v.int("flag")&64!=0))
}
struct Strip {h:Handle,range:[i32;2],flag:i64,ty:i64,ch:i64,locked:bool}
impl Strip {
    fn rect(&self)->[f64;4] {[f64::from(self.range[0]),f64::from(self.range[1]),self.ch as f64+0.05,self.ch as f64+0.95]}
    fn selected(&self)->bool {self.flag&1!=0}
}
fn strips(e:&NativeEngine,t:&Targets)->Rna<Vec<Strip>> {
    let owner=parent(e,t)?;
    let fps=fps(e.value(scene(e,t)?)?);
    let mut locked=[false;129];
    for c in e.value(owner)?.list("channels") {
        if let Some(v)=locked.get_mut(c.int("index") as usize){*v=c.int("flag")&1!=0;}
    }
    e.collection_items(owner,"strips")?.into_iter().map(|h| {
        let v=e.value(h)?;
        let flag=v.int("flag");let ch=v.int("channel");
        Ok(Strip{h,range:bounds(v,fps),flag,ty:v.int("type"),ch,locked:flag&(1<<14)!=0||locked.get(ch as usize).copied().unwrap_or(false)})
    }).collect()
}
fn region(e:&NativeEngine,t:&Targets,kind:Option<i64>)->Rna<Handle> {
    if let Some(h)=t.region && kind.is_none_or(|ty|e.value(h).is_ok_and(|r|r.int("regiontype")==ty)) {return Ok(h);}
    let area=t.area.ok_or_else(||ShimError::missing("no sequencer area"))?;
    let wanted=kind.unwrap_or(if preview_only(e,t){7}else{0});
    e.collection_items(area,"regions")?.into_iter().find(|&h|e.value(h).is_ok_and(|r|r.int("regiontype")==wanted)).ok_or_else(||ShimError::missing("no sequencer region"))
}
#[derive(Clone,Copy)]
struct View {base:[f64;2],per_pixel:[f64;2],preview:bool}
impl View {
    fn get(e:&NativeEngine,t:&Targets)->Rna<Self> {
        Ok(Self::from_region(e.value(region(e,t,None)?)?))
    }
    fn from_region(r: ba_blend::Value<'_>) -> Self {
        let min=[f64::from(r.float("v2d.cur.xmin")),f64::from(r.float("v2d.cur.ymin"))];
        let max=[f64::from(r.float("v2d.cur.xmax")),f64::from(r.float("v2d.cur.ymax"))];
        let mask_min=[r.int("v2d.mask.xmin"),r.int("v2d.mask.ymin")];
        let mask_max=[r.int("v2d.mask.xmax"),r.int("v2d.mask.ymax")];
        let per_pixel=std::array::from_fn(|i|if max[i]>min[i] {(max[i]-min[i])/(mask_max[i]-mask_min[i]).max(1) as f64}else{1.});
        Self{base:std::array::from_fn(|i|min[i]-mask_min[i] as f64*per_pixel[i]),per_pixel,preview:r.int("regiontype")==7}
    }
    fn to_view(self,p:[f64;2])->[f64;2] {std::array::from_fn(|i|self.base[i]+p[i]*self.per_pixel[i])}
}
fn event_point(t:&Targets,end:bool)->Option<[f64;2]> {
    let event=t.member_value("event")?;
    let (x,y)=if end{("end_mouse_region_x","end_mouse_region_y")}else{("mouse_region_x","mouse_region_y")};
    Some([event.get(x)?.as_f64()?,event.get(y)?.as_f64()?])
}
fn vec2(v:&Value)->Option<[f64;2]> {let a=v.as_array()?;Some([a.first()?.as_f64()?,a.get(1)?.as_f64()?])}
fn box_rect(view:View,p:&Map<String,Value>)->Rna<[f64;4]> {
    let a=view.to_view([operator_int(p,"xmin",0)? as f64,operator_int(p,"ymin",0)? as f64]);
    let b=view.to_view([operator_int(p,"xmax",0)? as f64,operator_int(p,"ymax",0)? as f64]);
    Ok([a[0].min(b[0]),a[0].max(b[0]),a[1].min(b[1]),a[1].max(b[1])])
}
