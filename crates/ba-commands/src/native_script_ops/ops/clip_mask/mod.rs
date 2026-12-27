use super::*;
use super::data_blocks::{operator_bool,operator_int,operator_string};
use ba_core::dom::{TrackEdit,TrackingMarker as Marker,session_jobs::{JobControl,JobPoll,SessionJob}};
use std::sync::{Arc,mpsc};

mod image;
pub use image::clip_preview_frame;
pub(super) mod markers;
mod scene;
pub(super) mod view;

const FINISHED:&str="FINISHED";
const CANCELLED:&str="CANCELLED";
macro_rules! op {
    ($id:literal,$poll:expr,$run:expr $(,$key:literal)*)=>{Op{id:concat!("clip.",$id),keys:&[$($key),*],poll:$poll,run:$run}};
}
macro_rules! run {
    ($id:literal,$poll:expr,$body:expr $(,$key:literal)*)=>{RunOp::new(concat!("clip.",$id),&[$($key),*],$poll,$body)};
}
pub(super) const OPS:&[Op]=&[
    op!("add_marker_at_click",tracking,markers::add::<0>),
    op!("add_marker_move",tracking,markers::macro_add::<false>,"CLIP_OT_add_marker","TRANSFORM_OT_translate"),
    op!("add_marker_slide",tracking,markers::macro_add::<true>,"CLIP_OT_add_marker","TRANSFORM_OT_translate"),
    op!("apply_solution_scale",scene::camera_solution,scene::scale::<2>,"distance"),
    op!("average_tracks",tracking,average,"keep_original"),
    op!("bundles_to_mesh",loaded,scene::bundles),
    op!("clean_tracks",tracking,edit::<9>,"frames","error","action"),
    op!("constraint_to_fcurve",scene::has_scene,scene::constraint_to_fcurve),
    op!("clear_solution",tracking,scene::clear_solution),
    op!("clear_track_path",tracking,edit::<5>,"action","clear_active"),
    op!("copy_tracks",tracking,clipboard::<false>),
    op!("create_plane_track",tracking,markers::create_plane),
    op!("cursor_set",loaded,view::cursor,"location"),
    op!("delete_marker",tracking,edit::<1>,"confirm"),
    op!("delete_track",tracking,edit::<0>,"confirm"),
    op!("disable_markers",tracking,edit::<2>,"action"),
    op!("dopesheet_select_channel",view::dopesheet_channels,view::dopesheet_select,"location","extend"),
    op!("dopesheet_view_all",view::dopesheet,view::graph_view_all::<true>),
    op!("filter_tracks",loaded,markers::filter,"track_threshold"),
    op!("frame_jump",view::frame_jump_poll,view::frame_jump,"position"),
    op!("graph_center_current_frame",view::graph,view::graph_center),
    op!("graph_delete_curve",view::graph_knots,view::graph_delete_curve,"confirm"),
    op!("graph_delete_knot",view::graph_knots,view::graph_markers::<3>),
    op!("graph_disable_markers",view::graph,view::graph_markers::<4>,"action"),
    op!("graph_select",view::graph_knots,view::graph_markers::<0>,"location","extend"),
    op!("graph_select_all_markers",view::graph_knots,view::graph_markers::<1>,"action"),
    op!("graph_select_box",view::graph_knots,view::graph_markers::<2>,"xmin","xmax","ymin","ymax","wait_for_input","deselect","extend"),
    op!("graph_view_all",view::graph,view::graph_view_all::<false>),
    op!("hide_tracks",tracking,edit::<3>,"unselected"),
    op!("hide_tracks_clear",tracking,edit::<4>),
    op!("join_tracks",tracking,join),
    op!("keyframe_delete",tracking,markers::plane_key::<false>),
    op!("keyframe_insert",tracking,markers::plane_key::<true>),
    op!("lock_selection_toggle",loaded,view::lock_selection),
    op!("lock_tracks",tracking,edit::<6>,"action"),
    op!("mode_set",loaded,view::mode,"mode"),
    op!("paste_tracks",paste_poll,clipboard::<true>),
    op!("select_box",tracking,markers::select_area::<1>,"xmin","xmax","ymin","ymax","wait_for_input","mode"),
    op!("select_circle",tracking,markers::select_area::<2>,"x","y","radius","wait_for_input","mode"),
    op!("select_grouped",tracking,markers::grouped,"group"),
    op!("select_lasso",tracking,markers::select_area::<3>,"path","mode","use_smooth_stroke","smooth_stroke_factor","smooth_stroke_radius"),
    op!("set_axis",scene::orientation_poll,scene::orient::<2>,"axis"),
    op!("set_origin",scene::orientation_poll,scene::orient::<0>,"use_median"),
    op!("set_plane",scene::orientation_poll,scene::orient::<1>,"plane"),
    op!("set_scale",scene::orientation_poll,scene::scale::<0>,"distance"),
    op!("set_scene_frames",view::clip_view,view::scene_frames),
    op!("set_solution_scale",scene::object_solution,scene::scale::<1>,"distance"),
    op!("set_solver_keyframe",tracking,solver_keyframe,"keyframe"),
    op!("set_viewport_background",loaded,scene::viewport_background),
    op!("setup_tracking_scene",scene::setup_poll,scene::setup),
    op!("slide_marker",tracking,markers::slide,"offset"),
    op!("slide_plane_marker",tracking,markers::slide_plane),
    op!("stabilize_2d_add",camera_tracking,stab::<256,0>),
    op!("stabilize_2d_remove",camera_tracking,stab::<256,1>),
    op!("stabilize_2d_rotation_add",camera_tracking,stab::<4096,0>),
    op!("stabilize_2d_rotation_remove",camera_tracking,stab::<4096,1>),
    op!("stabilize_2d_rotation_select",camera_tracking,stab::<4096,2>),
    op!("stabilize_2d_select",camera_tracking,stab::<256,2>),
    op!("track_copy_color",tracking,edit::<7>),
    op!("track_settings_as_default",scene::active_track_poll,markers::settings::<true>),
    op!("track_settings_to_track",scene::active_track_poll,markers::settings::<false>),
    op!("track_to_empty",loaded,scene::track_to_empty),
    op!("tracking_object_new",tracking,object::<true>),
    op!("tracking_object_remove",tracking,object::<false>),
    op!("view_all",view::clip_view_region,view::view_all,"fit_view"),
    op!("view_center_cursor",view::mask_edit,view::view_center_cursor),
    op!("view_ndof",view::clip_view_region,view::ndof),
    op!("view_pan",view::clip_view,view::pan,"offset"),
    op!("view_selected",view::clip_view_region,view::view_selected),
    op!("view_zoom",view::clip_view_region,view::zoom::<0>,"factor","use_cursor_init"),
    op!("view_zoom_in",view::clip_view_region,view::zoom::<1>,"location"),
    op!("view_zoom_out",view::clip_view_region,view::zoom::<2>,"location"),
    op!("view_zoom_ratio",view::clip_view_region,view::zoom::<3>,"ratio"),
];
pub(super) const RUN_OPS:&[RunOp]=&[
    run!("delete_proxy",loaded,image::delete_proxy),
    run!("detect_features",tracking,image::detect,"placement","margin","threshold","min_distance"),
    run!("new_image_from_plane_marker",image::plane_image_poll::<false>,image::plane_image::<false>),
    run!("open",always,image::open,"directory","files","relative_path","filemode","display_type","sort_method","hide_props_region","check_existing","show_multiview","use_multiview","filter_blender","filter_backup","filter_image","filter_movie","filter_python","filter_font","filter_sound","filter_text","filter_archive","filter_btx","filter_alembic","filter_usd","filter_obj","filter_volume","filter_folder","filter_blenlib"),
    run!("prefetch",view::select_poll,image::prefetch),
    run!("rebuild_proxy",loaded,image::rebuild_proxy),
    run!("select",view::select_poll,markers::select,"extend","deselect_all","location"),
    run!("refine_markers",tracking,image::track::<true>,"backwards"),
    run!("solve_camera",tracking,scene::solve),
    run!("reload",always,image::reload),
    run!("track_markers",tracking,image::track::<false>,"backwards","sequence"),
    run!("update_image_from_plane_marker",image::plane_image_poll::<true>,image::plane_image::<true>),
];

type ClipJobResult=Rna<Box<dyn FnOnce(&mut NativeEngine)->Rna<()>+Send>>;
struct ClipJob {
    control:Arc<JobControl>,
    receiver:mpsc::Receiver<ClipJobResult>,
}
impl SessionJob for ClipJob {
    fn poll(&mut self,engine:&mut NativeEngine)->Rna<JobPoll>{
        if self.control.cancelled(){return Ok(JobPoll::Finished);}
        match self.receiver.try_recv(){
            Ok(result)=>{
                let apply=result?;
                apply(engine)?;
                Ok(JobPoll::Finished)
            }
            Err(mpsc::TryRecvError::Empty)=>Ok(JobPoll::Running),
            Err(mpsc::TryRecvError::Disconnected)=>Err(ShimError::invalid("clip worker exited without a result")),
        }
    }
}
fn start_job(
    e:&mut NativeEngine,id:&'static str,work:impl FnOnce(&dyn Fn(f32)->bool)->ClipJobResult+Send+'static,
)->Rna<bool>{
    if e.session_job_running(id){return Ok(false);}
    let control=Arc::new(JobControl::default());
    let worker=control.clone();
    let (sender,receiver)=mpsc::sync_channel(1);
    std::thread::Builder::new().name(id.into()).spawn(move ||{
        let result=work(&|value|{
            worker.set_progress(value.clamp(worker.progress(),1.));
            !worker.cancelled()
        });
        if !worker.cancelled(){let _=sender.send(result);}
    }).map_err(|e|ShimError::invalid(format!("could not start {id}: {e}")))?;
    e.session_job_start(id,control.clone(),Box::new(ClipJob{control,receiver}));
    Ok(true)
}
fn cancel_job(e:&mut NativeEngine,operator:&str){
    let id=e.session_jobs().find(|j|j.operator==operator).map(|j|j.id);
    if let Some(id)=id{e.session_job_cancel(id);}
}
fn job_event(run:&mut Run<'_>,t:&Targets,id:&str,warnings:&mut Vec<String>)->Option<&'static str>{
    if !t.invoked(){return None;}
    let event=t.member_value("event")?.get("type")?.as_str()?;
    match event {
        "ESC"|"CANCEL"=>{
            if !run.policy.rollback{cancel_job(run.engine,id);}
            Some(CANCELLED)
        }
        "TIMER"=>{
            if !run.policy.rollback&&let Err(e)=run.engine.session_jobs_poll(){warnings.push(e.message);}
            Some(if run.engine.session_job_running(id){"RUNNING_MODAL"}else{"FINISHED|PASS_THROUGH"})
        }
        _=>None,
    }
}

fn always(_: &NativeEngine,_:&Targets,_:&str)->bool{true}
pub(super) fn space(e:&NativeEngine,t:&Targets)->Rna<Handle>{
    t.member("space_data").filter(|&h|e.value(h).is_ok_and(|v|v.ty()=="SpaceClip"))
        .or_else(||t.area_space(e).filter(|(ty,_)|*ty==20).map(|(_,h)|h))
        .ok_or_else(||ShimError::missing("no Movie Clip Editor"))
}
pub(super) fn clip(e:&NativeEngine,t:&Targets)->Rna<Handle>{
    t.member("edit_movieclip").or(t.member("movieclip")).filter(|&h|e.kind(h).ok()==Some(Kind::MovieClip))
        .or_else(||e.ptr(space(e,t).ok()?,"clip").ok().flatten()).ok_or_else(||ShimError::missing("no movie clip"))
}
fn context_clip(e:&NativeEngine,t:&Targets)->Option<Handle>{
    t.member("edit_movieclip").filter(|&h|e.kind(h).ok()==Some(Kind::MovieClip))
        .or_else(||t.invoked().then(||clip(e,t).ok()).flatten())
}
fn loaded(e:&NativeEngine,t:&Targets,_:&str)->bool {space(e,t).is_ok()&&clip(e,t).is_ok()}
fn tracking(e:&NativeEngine,t:&Targets,m:&str)->bool {loaded(e,t,m)&&space(e,t).and_then(|s|e.value(s)).is_ok_and(|s|s.int("mode")==0)}
pub(super) fn active(e:&NativeEngine,c:Handle)->Rna<Handle> {e.tracking_active(c)?.ok_or_else(||ShimError::missing("active tracking object"))}
fn camera_tracking(e:&NativeEngine,t:&Targets,m:&str)->bool{tracking(e,t,m)&&clip(e,t).and_then(|c|active(e,c)).and_then(|o|e.value(o)).is_ok_and(|o|o.int("flag")&1!=0)}
pub(super) fn current(e:&NativeEngine,t:&Targets)->Rna<i32>{
    Ok(e.value(space(e,t)?)?.int("user.framenr") as i32)
}
pub(super) fn frame(e:&NativeEngine,t:&Targets,c:Handle)->Rna<i32>{Ok(current(e,t)?-e.value(c)?.int("start_frame") as i32+1)}
fn flags(e:&NativeEngine,t:&Targets)->Rna<(bool,bool)>{
    let flag=e.value(space(e,t)?)?.int("flag");Ok((flag&1!=0,flag&2!=0))
}
fn status(yes:bool)->&'static str{if yes{FINISHED}else{CANCELLED}}
fn number(k:&Map<String,Value>,key:&str,d:f64)->Rna<f64>{
    if let Some(v)=k.get(key){v.as_f64().filter(|v|v.is_finite()).ok_or_else(||ShimError::value(format!("{key} expects a number")))}else{Ok(d)}
}
pub(super) fn vector(k:&Map<String,Value>,key:&str,d:[f32;2])->Rna<[f32;2]>{
    let Some(v)=k.get(key)else{return Ok(d);};
    serde_json::from_value(v.clone()).map_err(|_|ShimError::value(format!("{key} expects two coordinates")))
}
fn en(k:&Map<String,Value>,key:&str,variants:&[&str])->Rna<i64>{
    let v=operator_string(k,key,variants[0])?;
    variants.iter().position(|&x|x==v).map(|i|i as i64).ok_or_else(||ShimError::value(format!("invalid {key}: {v}")))
}
fn edit<const A:u8>(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let c=clip(e,t)?;let f=frame(e,t,c)?;let (pat,search)=flags(e,t)?;
    if A<=1 && t.invoked() && operator_bool(k,"confirm",true)?{return Ok("INTERFACE");}
    let action=match A {
        0=>TrackEdit::Delete,1=>TrackEdit::DeleteMarker,
        2=>TrackEdit::Disable(en(k,"action",&["DISABLE","ENABLE","TOGGLE"])?),
        3=>TrackEdit::Hide(operator_bool(k,"unselected",false)?),4=>TrackEdit::Show,
        5=>{let a=operator_string(k,"action","REMAINED")?;TrackEdit::Clear(match a{"UPTO"=>0,"REMAINED"=>1,"ALL"=>2,_=>return Err(ShimError::value("invalid path action"))},operator_bool(k,"clear_active",false)?)},
        6=>TrackEdit::Lock(en(k,"action",&["LOCK","UNLOCK","TOGGLE"])?),7=>TrackEdit::Color,
        _=>{
            let v=e.value(c)?;let invoke=t.invoked();
            let frames=operator_int(k,"frames",if invoke{v.int("tracking.settings.clean_frames") as i32}else{0})?.max(0) as usize;
            let error=number(k,"error",if invoke{f64::from(v.float("tracking.settings.clean_error"))}else{0.})? as f32;
            let mut mode=if invoke&&!k.contains_key("action"){v.int("tracking.settings.clean_action")}else{en(k,"action",&["SELECT","DELETE_TRACK","DELETE_SEGMENTS"])?};
            if error!=0.&&mode==2{mode=1;}
            TrackEdit::Clean(frames,error,mode)
        }
    };
    Ok(status(e.tracking_edit(c,f,pat,search,action)?))
}
fn average(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let c=clip(e,t)?;let keep=operator_bool(k,"keep_original",!t.invoked()||markers::selected(e,t,c)?.len()!=1)?;
    Ok(status(e.tracking_average(c,keep)?))
}
fn join(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let (p,s)=flags(e,t)?;let c=clip(e,t)?;let f=frame(e,t,c)?;let o=active(e,c)?;
    let Some(dst)=e.ptr(o,"tracks.active")?else{return Err(ShimError::value("No active track to join to"));};
    let selected=markers::selected(e,t,c)?.into_iter().filter(|&h|h!=dst).collect::<Vec<_>>();
    let planes=markers::affected_planes(e,o,&selected)?;
    e.transaction(|e|{
        if !e.tracking_join(c,p,s)?{return Ok(CANCELLED);}
        for plane in planes{markers::retrack_affected(e,o,plane,f)?;}
        Ok(FINISHED)
    })
}
fn stab<const BIT:i64,const MODE:i64>(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let (p,s)=flags(e,t)?;let c=clip(e,t)?;Ok(status(e.tracking_edit(c,0,p,s,TrackEdit::Stab(BIT,MODE))?))
}
fn solver_keyframe(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let c=clip(e,t)?;let f=frame(e,t,c)?;e.tracking_set_keyframe(c,en(k,"keyframe",&["KEYFRAME_A","KEYFRAME_B"])?==0,f)?;Ok(FINISHED)
}
fn object<const ADD:bool>(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let c=clip(e,t)?;if ADD{e.tracking_object_new(c,"Object")?;Ok(FINISHED)}else{let o=active(e,c)?;Ok(status(e.tracking_object_remove(c,o)?))}
}
fn paste_poll(e:&NativeEngine,t:&Targets,m:&str)->bool{tracking(e,t,m)&&e.tracking_has_clipboard()}
fn clipboard<const PASTE:bool>(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let c=clip(e,t)?;if PASTE{Ok(status(e.tracking_paste(c)?))}else{let(p,s)=flags(e,t)?;e.tracking_copy(c,p,s)?;Ok(FINISHED)}
}