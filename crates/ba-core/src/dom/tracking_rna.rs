use super::{Handle,Key,NativeEngine,Result,ShimError};
use super::{tracking_data::{self as track,TrackingMarker}, tracking_edit::PlaneMarker};
use ba_blend::Value;
use serde_json::{Value as Json,json};

const MOTION:&[&str]=&["Loc","LocRot","LocScale","LocRotScale","Affine","Perspective"];
const MATCH:&[&str]=&["KEYFRAME","PREV_FRAME"];
const DISTORTION:&[&str]=&["POLYNOMIAL","DIVISION","NUKE","BROWN"];
const SPEED:&[(&str,i64)]=&[("FASTEST",0),("DOUBLE",5),("REALTIME",1),("HALF",2),("QUARTER",4)];

#[derive(Clone,Copy)]
enum Prop { Int(&'static str,i64,i64),Float(&'static str,f32,f32),Bit(&'static str,i64,bool),Enum(&'static str,&'static [&'static str]),EnumValues(&'static str,&'static [(&'static str,i64)]),Vec(&'static str,usize),Text(&'static str),Readonly(&'static str,usize) }
const MAX:f32=f32::MAX;
fn map(ty:&str,p:&str)->Option<Prop> {
    use Prop::*;
    Some(match (ty,p) {
        ("SpaceClip","mode")=>EnumValues("mode",&[("TRACKING",0),("MASK",3)]),
        ("SpaceClip","view")=>Enum("view",&["CLIP","GRAPH","DOPESHEET"]),
        ("SpaceClip","pivot_point")=>Enum("around",&["BOUNDING_BOX_CENTER","CURSOR","INDIVIDUAL_ORIGINS","MEDIAN_POINT"]),
        ("SpaceClip","annotation_source")=>Enum("gpencil_src",&["CLIP","TRACK"]),
        ("SpaceClip","cursor_location")=>Vec("cursor",2),
        ("SpaceClip","path_length")=>Int("path_length",0,i64::from(i32::MAX)),
        ("SpaceClip","show_gizmo")=>Bit("gizmo_flag",1,true),
        ("SpaceClip","show_gizmo_navigate")=>Bit("gizmo_flag",2,true),
        ("SpaceClip","show_red_channel")=>Bit("postproc_flag",1,true),
        ("SpaceClip","show_green_channel")=>Bit("postproc_flag",2,true),
        ("SpaceClip","show_blue_channel")=>Bit("postproc_flag",4,true),
        ("SpaceClip","use_grayscale_preview")=>Bit("postproc_flag",8,false),
        ("SpaceClip","show_disabled")=>Bit("flag",1<<7,true),
        ("SpaceClip","show_marker_pattern")=>Bit("flag",1,false),
        ("SpaceClip","show_marker_search")=>Bit("flag",1<<1,false),
        ("SpaceClip","lock_selection")=>Bit("flag",1<<2,false),
        ("SpaceClip","show_tiny_markers")=>Bit("flag",1<<3,false),
        ("SpaceClip","show_track_path")=>Bit("flag",1<<4,false),
        ("SpaceClip","show_bundles")=>Bit("flag",1<<5,false),
        ("SpaceClip","use_mute_footage")=>Bit("flag",1<<6,false),
        ("SpaceClip","show_names")=>Bit("flag",1<<8,false),
        ("SpaceClip","show_grid")=>Bit("flag",1<<9,false),
        ("SpaceClip","show_stable")=>Bit("flag",1<<10,false),
        ("SpaceClip","use_manual_calibration")=>Bit("flag",1<<11,false),
        ("SpaceClip","show_annotation")=>Bit("flag",1<<12,false),
        ("SpaceClip","show_filters")=>Bit("flag",1<<13,false),
        ("SpaceClip","show_graph_frames")=>Bit("flag",1<<14,false),
        ("SpaceClip","show_graph_tracks_motion")=>Bit("flag",1<<15,false),
        ("SpaceClip","lock_time_cursor")=>Bit("flag",1<<17,false),
        ("SpaceClip","show_seconds")=>Bit("flag",1<<18,false),
        ("SpaceClip","show_graph_only_selected")=>Bit("flag",1<<19,false),
        ("SpaceClip","show_graph_hidden")=>Bit("flag",1<<20,false),
        ("SpaceClip","show_graph_tracks_error")=>Bit("flag",1<<21,false),
        ("SpaceClip","show_metadata")=>Bit("flag",1<<22,false),
        ("SpaceClipOverlay","show_overlays")=>Bit("flag",1,false),
        ("SpaceClipOverlay","show_cursor")=>Bit("flag",2,false),
        ("SpaceClip"|"SpaceImage","mask_display_type")=>Enum("mask_info.draw_type",&["OUTLINE","DASH","BLACK","WHITE"]),
        ("SpaceClip"|"SpaceImage","mask_overlay_mode")=>Enum("mask_info.overlay_mode",&["ALPHACHANNEL","COMBINED"]),
        ("SpaceClip"|"SpaceImage","show_mask_spline")=>Bit("mask_info.draw_flag",4,false),
        ("SpaceClip"|"SpaceImage","show_mask_overlay")=>Bit("mask_info.draw_flag",2,false),
        ("SpaceClip"|"SpaceImage","blend_factor")=>Float("mask_info.blend_factor",0.,1.),
        ("ToolSettings","use_proportional_edit_mask")=>Bit("proportional_mask",1,false),
        ("ToolSettings","use_proportional_connected")=>Bit("proportional_edit",2,false),
        ("ToolSettings","proportional_edit_falloff")=>Enum("prop_mode",&["SMOOTH","SPHERE","ROOT","SHARP","LINEAR","CONSTANT","RANDOM","INVERSE_SQUARE"]),
        ("MovieClip","use_proxy")=>Bit("flag",1,false),
        ("MovieClip","use_proxy_custom_directory")=>Bit("flag",2,false),
        ("MovieClip","display_aspect")=>Vec("aspx",2),
        ("MovieClipProxy","directory")=>Text("dir"),
        ("MovieClipProxy","quality")=>Int("quality",1,100),
        ("MovieClipProxy","build_25")=>Bit("build_size_flag",1,false),
        ("MovieClipProxy","build_50")=>Bit("build_size_flag",2,false),
        ("MovieClipProxy","build_75")=>Bit("build_size_flag",4,false),
        ("MovieClipProxy","build_100")=>Bit("build_size_flag",8,false),
        ("MovieClipProxy","build_undistorted_25")=>Bit("build_size_flag",16,false),
        ("MovieClipProxy","build_undistorted_50")=>Bit("build_size_flag",32,false),
        ("MovieClipProxy","build_undistorted_75")=>Bit("build_size_flag",64,false),
        ("MovieClipProxy","build_undistorted_100")=>Bit("build_size_flag",128,false),
        ("MovieClipUser","frame_current")=>Int("framenr",-1048574,1048574),
        ("MovieClipUser","proxy_render_size")=>Enum("render_size",&["FULL","PROXY_25","PROXY_50","PROXY_75","PROXY_100"]),
        ("MovieClipUser","use_render_undistorted")=>Bit("render_flag",1,false),
        ("MovieTracking","active_object_index")=>Int("objectnr",0,i64::from(i32::MAX)),
        ("MovieTrackingObject","keyframe_a")=>Int("keyframe1",-1048574,1048574),
        ("MovieTrackingObject","keyframe_b")=>Int("keyframe2",-1048574,1048574),
        ("MovieTrackingObject","scale")=>Float("scale",0.0001,10000.),
        ("MovieTrackingObject","is_camera")=>Readonly("flag",0),
        ("MovieTrackingCamera","focal_length_pixels"|"focal_length")=>Float("focal",0.0001,MAX),
        ("MovieTrackingCamera","sensor_width")=>Float("sensor_width",0.,500.),
        ("MovieTrackingCamera","pixel_aspect")=>Float("pixel_aspect",0.1,5000.),
        ("MovieTrackingCamera","principal_point"|"principal_point_pixels")=>Vec("principal_point",2),
        ("MovieTrackingCamera","units")=>Enum("units",&["PIXELS","MILLIMETERS"]),
        ("MovieTrackingCamera","distortion_model")=>Enum("distortion_model",DISTORTION),
        ("MovieTrackingCamera","k1")=>Float("k1",-MAX,MAX),
        ("MovieTrackingCamera","k2")=>Float("k2",-MAX,MAX),
        ("MovieTrackingCamera","k3")=>Float("k3",-MAX,MAX),
        ("MovieTrackingCamera","division_k1")=>Float("division_k1",-MAX,MAX),
        ("MovieTrackingCamera","division_k2")=>Float("division_k2",-MAX,MAX),
        ("MovieTrackingCamera","nuke_k1")=>Float("nuke_k1",-MAX,MAX),
        ("MovieTrackingCamera","nuke_k2")=>Float("nuke_k2",-MAX,MAX),
        ("MovieTrackingCamera","nuke_p1")=>Float("nuke_p1",-MAX,MAX),
        ("MovieTrackingCamera","nuke_p2")=>Float("nuke_p2",-MAX,MAX),
        ("MovieTrackingCamera","brown_k1")=>Float("brown_k1",-MAX,MAX),
        ("MovieTrackingCamera","brown_k2")=>Float("brown_k2",-MAX,MAX),
        ("MovieTrackingCamera","brown_k3")=>Float("brown_k3",-MAX,MAX),
        ("MovieTrackingCamera","brown_k4")=>Float("brown_k4",-MAX,MAX),
        ("MovieTrackingCamera","brown_p1")=>Float("brown_p1",-MAX,MAX),
        ("MovieTrackingCamera","brown_p2")=>Float("brown_p2",-MAX,MAX),
        ("MovieTrackingSettings","speed")=>EnumValues("speed",SPEED),
        ("MovieTrackingSettings","use_tripod_solver")=>Bit("motion_flag",1,false),
        ("MovieTrackingSettings","use_keyframe_selection")=>Bit("reconstruction_flag",2,false),
        ("MovieTrackingSettings","refine_intrinsics_focal_length")=>Bit("refine_camera_intrinsics",1,false),
        ("MovieTrackingSettings","refine_intrinsics_principal_point")=>Bit("refine_camera_intrinsics",2,false),
        ("MovieTrackingSettings","refine_intrinsics_radial_distortion")=>Bit("refine_camera_intrinsics",4,false),
        ("MovieTrackingSettings","refine_intrinsics_tangential_distortion")=>Bit("refine_camera_intrinsics",8,false),
        ("MovieTrackingSettings","default_motion_model")=>Enum("default_motion_model",MOTION),
        ("MovieTrackingSettings","default_pattern_match")=>Enum("default_pattern_match",MATCH),
        ("MovieTrackingSettings","default_frames_limit")=>Int("default_frames_limit",0,32767),
        ("MovieTrackingSettings","default_pattern_size")=>Int("default_pattern_size",5,1000),
        ("MovieTrackingSettings","default_search_size")=>Int("default_search_size",5,1000),
        ("MovieTrackingSettings","default_margin")=>Int("default_margin",0,300),
        ("MovieTrackingSettings","default_correlation_min")=>Float("default_minimum_correlation",0.,1.),
        ("MovieTrackingSettings","default_weight")=>Float("default_weight",0.,1.),
        ("MovieTrackingSettings","object_distance")=>Float("object_distance",0.001,10000.),
        ("MovieTrackingSettings","distance")=>Float("dist",0.001,10000.),
        ("MovieTrackingSettings","use_default_brute")=>Bit("default_algorithm_flag",1,false),
        ("MovieTrackingSettings","use_default_mask")=>Bit("default_algorithm_flag",8,false),
        ("MovieTrackingSettings","use_default_normalization")=>Bit("default_algorithm_flag",4,false),
        ("MovieTrackingSettings","use_default_red_channel")=>Bit("default_flag",4,true),
        ("MovieTrackingSettings","use_default_green_channel")=>Bit("default_flag",8,true),
        ("MovieTrackingSettings","use_default_blue_channel")=>Bit("default_flag",16,true),
        ("MovieTrackingSettings","clean_frames")=>Int("clean_frames",0,i64::from(i32::MAX)),
        ("MovieTrackingSettings","clean_error")=>Float("clean_error",0.,MAX),
        ("MovieTrackingSettings","clean_action")=>Enum("clean_action",&["SELECT","DELETE_TRACK","DELETE_SEGMENTS"]),
        ("MovieTrackingTrack","frames_limit")=>Int("frames_limit",0,32767),
        ("MovieTrackingTrack","margin")=>Int("margin",0,300),
        ("MovieTrackingTrack","pattern_match")=>Enum("pattern_match",MATCH),
        ("MovieTrackingTrack","motion_model")=>Enum("motion_model",MOTION),
        ("MovieTrackingTrack","correlation_min")=>Float("minimum_correlation",0.,1.),
        ("MovieTrackingTrack","use_brute")=>Bit("algorithm_flag",1,false),
        ("MovieTrackingTrack","use_normalization")=>Bit("algorithm_flag",4,false),
        ("MovieTrackingTrack","use_mask")=>Bit("algorithm_flag",8,false),
        ("MovieTrackingTrack","use_red_channel")=>Bit("flag",4,true),
        ("MovieTrackingTrack","use_green_channel")=>Bit("flag",8,true),
        ("MovieTrackingTrack","use_blue_channel")=>Bit("flag",16,true),
        ("MovieTrackingTrack","use_grayscale_preview")=>Bit("flag",512,false),
        ("MovieTrackingTrack","use_alpha_preview")=>Bit("flag",2048,false),
        ("MovieTrackingTrack","has_bundle")=>Readonly("flag",0),
        ("MovieTrackingTrack","bundle")=>Readonly("bundle_pos",3),
        ("MovieTrackingTrack","select_anchor"|"select")=>Bit("flag",1,false),
        ("MovieTrackingTrack","select_pattern")=>Bit("pat_flag",1,false),
        ("MovieTrackingTrack","select_search")=>Bit("search_flag",1,false),
        ("MovieTrackingTrack","hide")=>Bit("flag",32,false),
        ("MovieTrackingTrack","lock")=>Bit("flag",64,false),
        ("MovieTrackingTrack","use_custom_color")=>Bit("flag",128,false),
        ("MovieTrackingTrack","color")=>Vec("color",3),
        ("MovieTrackingTrack","offset")=>Vec("offset",2),
        ("MovieTrackingTrack","weight")=>Float("weight",0.,1.),
        ("MovieTrackingTrack","weight_stab")=>Float("weight_stab",0.,1.),
        ("MovieTrackingTrack"|"MovieTrackingReconstruction"|"MovieReconstructedCamera","average_error")=>Readonly("error",1),
        ("MovieTrackingMarker","co")=>Vec("pos",2),
        ("MovieTrackingMarker","search_min")=>Vec("search_min",2),
        ("MovieTrackingMarker","search_max")=>Vec("search_max",2),
        ("MovieTrackingMarker","pattern_corners")=>Vec("pattern_corners",8),
        ("MovieTrackingMarker","is_keyed")=>Bit("flag",2,true),
        ("MovieTrackingMarker"|"MovieTrackingPlaneMarker","mute")=>Bit("flag",1,false),
        ("MovieTrackingMarker"|"MovieTrackingPlaneMarker","frame")=>Int("framenr",-1048574,1048574),
        ("MovieTrackingPlaneMarker","corners")=>Vec("corners",8),
        ("MovieTrackingPlaneTrack","select")=>Bit("flag",1,false),
        ("MovieTrackingPlaneTrack","use_auto_keying")=>Bit("flag",8,false),
        ("MovieTrackingPlaneTrack","image_opacity")=>Float("image_opacity",0.,1.),
        ("MovieTrackingReconstruction","is_valid")=>Readonly("flag",0),
        ("MovieReconstructedCamera","frame")=>Readonly("framenr",0),
        ("MovieReconstructedCamera","matrix")=>Readonly("mat",16),
        ("MovieTrackingStabilization","use_2d_stabilization")=>Bit("flag",1,false),
        ("MovieTrackingStabilization","use_autoscale")=>Bit("flag",2,false),
        ("MovieTrackingStabilization","use_stabilize_rotation")=>Bit("flag",4,false),
        ("MovieTrackingStabilization","use_stabilize_scale")=>Bit("flag",8,false),
        ("MovieTrackingStabilization","show_tracks_expanded")=>Bit("flag",32,false),
        ("MovieTrackingStabilization","active_track_index")=>Int("act_track",-1,i64::from(i32::MAX)),
        ("MovieTrackingStabilization","active_rotation_track_index")=>Int("act_rot_track",-1,i64::from(i32::MAX)),
        ("MovieTrackingStabilization","anchor_frame")=>Int("anchor_frame",-1048574,1048574),
        ("MovieTrackingStabilization","target_position")=>Vec("target_pos",2),
        ("MovieTrackingStabilization","target_rotation")=>Float("target_rot",-MAX,MAX),
        ("MovieTrackingStabilization","target_scale")=>Float("scale",0.,MAX),
        ("MovieTrackingStabilization","scale_max")=>Float("maxscale",0.,MAX),
        ("MovieTrackingStabilization","influence_location")=>Float("locinf",0.,1.),
        ("MovieTrackingStabilization","influence_scale")=>Float("scaleinf",0.,1.),
        ("MovieTrackingStabilization","influence_rotation")=>Float("rotinf",0.,1.),
        ("MovieTrackingStabilization","filter_type")=>Enum("filter",&["NEAREST","BILINEAR","BICUBIC"]),
        ("MovieTrackingDopesheet","sort_method")=>Enum("sort_method",&["NAME","LONGEST","TOTAL","AVERAGE_ERROR","START","END"]),
        ("MovieTrackingDopesheet","use_invert_sort")=>Bit("flag",1,false),
        ("MovieTrackingDopesheet","show_only_selected")=>Bit("flag",2,false),
        ("MovieTrackingDopesheet","show_hidden")=>Bit("flag",4,false),
        _=>return None,
    })
}
fn pattern_bounds(corners:[[f32;2];4])->[[f32;2];2] {
    [
        std::array::from_fn(|i|corners.iter().map(|p|p[i]).fold(f32::INFINITY,f32::min)),
        std::array::from_fn(|i|corners.iter().map(|p|p[i]).fold(f32::NEG_INFINITY,f32::max)),
    ]
}

fn resolve<'a,'p>(v:Value<'a>,key:&'p str)->Option<(Value<'a>,&'p str,&'p str)> {
    let Some((prefix,p))=key.rsplit_once('.') else{return Some((v,"",key));};
    let check=match v.ty() {
        "MovieClip"=>matches!(prefix,"proxy"|"tracking"|"tracking.camera"|"tracking.settings"|"tracking.stabilization"|"tracking.dopesheet"|"tracking.reconstruction"),
        "SpaceClip"=>matches!(prefix,"user"|"overlay"),
        "MovieTrackingObject"=>prefix=="reconstruction",_=>false,
    };
    if !check{return None;}
    let row=if prefix=="tracking.reconstruction" {track::camera(v)?.field("reconstruction")?}else{v.field(prefix)?};
    Some((row,prefix,p))
}
pub(super) fn get(_: &NativeEngine,_h:Handle,v:Value<'_>,key:&str)->Result<Option<Json>> {
    let Some((data,_,p))=resolve(v,key) else{return Ok(None);};
    if data.ty()=="MovieTrackingMarker"&&p=="pattern_bound_box" {
        return Ok(Some(json!(pattern_bounds(TrackingMarker::read(data).corners))));
    }
    let value=match map(data.ty(),p) {
        None=>return Ok(None),
        Some(Prop::Int(f,_,_))=>json!(data.int(f)),
        Some(Prop::Float(f,_,_))=>{
            let mut value=data.float(f);
            let w=track::clip_size(v)[0];
            if p=="focal_length"&&w!=0{value*=data.float("sensor_width")/w as f32;}
            json!(value)
        }
        Some(Prop::Bit(f,bit,invert))=>{
            let on=if p=="select"&&data.ty()=="MovieTrackingTrack" {
                ["flag","pat_flag","search_flag"].into_iter().any(|f|data.int(f)&1!=0)
            }else{data.int(f)&bit!=0};
            json!(on!=invert)
        }
        Some(Prop::Enum(f,names))=>json!(names.get(data.int(f) as usize).copied().unwrap_or(names[0])),
        Some(Prop::EnumValues(f,items))=>json!(items.iter().find(|item|item.1==data.int(f)).unwrap_or(&items[0]).0),
        Some(Prop::Text(f))=>json!(data.string(f)),
        Some(Prop::Vec(_,2)) if data.ty()=="MovieClip"&&p=="display_aspect"=>json!([data.float("aspx"),data.float("aspy")]),
        Some(Prop::Vec(f,2))=>{
            let a=data.floats::<2>(f);
            let size=track::clip_size(v);
            json!(if p=="principal_point_pixels"{std::array::from_fn(|i|(a[i]+1.)*size[i] as f32*0.5)}else{a})
        }
        Some(Prop::Vec(f,3)|Prop::Readonly(f,3))=>json!(data.floats::<3>(f)),
        Some(Prop::Vec(f,8))=>{let a=data.floats::<8>(f);json!(a.as_chunks::<2>().0)},
        Some(Prop::Readonly(f,16))=>{
            let col=data.floats::<16>(f);
            let row:[[f32;4];4]=std::array::from_fn(|r|std::array::from_fn(|c|col[c*4+r]));
            json!(row)
        },
        Some(Prop::Readonly(f,1))=>json!(data.float(f)),
        Some(Prop::Readonly(f,0))=>if f=="framenr"{json!(data.int(f))}else{json!(data.int(f)&(if p=="has_bundle"{2}else{1})!=0)},
        _=>return Ok(None),
    };
    Ok(Some(value))
}

fn floats<const N:usize>(arg:&Json,key:&str)->Result<[f32;N]> {
    let array=arg.as_array().ok_or_else(||ShimError::value(format!("{key} expects coordinates")))?;
    let mut dst=[0.;N]; let mut n=0;
    for v in array.iter().flat_map(|v|v.as_array().map_or(std::slice::from_ref(v),|v|v.as_slice())) {
        let f=v.as_f64().map(|v|v as f32).filter(|v|v.is_finite()).ok_or_else(||ShimError::value(key))?;
        *dst.get_mut(n).ok_or_else(||ShimError::value(key))?=f;n+=1;
    }
    if n!=N{return Err(ShimError::value(key));}
    Ok(dst)
}

pub(super) fn set(e:&mut NativeEngine,h:Handle,key:&str,arg:&Json)->Result<bool> {
    let v=e.value(h)?;
    let Some((data,prefix,p))=resolve(v,key) else{return Ok(false);};
    if p=="name" && matches!(data.ty(),"MovieTrackingObject"|"MovieTrackingTrack"|"MovieTrackingPlaneTrack") {
        let name=arg.as_str().ok_or_else(||ShimError::value("tracking name expects a string"))?;
        let clip=v.get(h.owner()).ok_or_else(||ShimError::missing("movie clip"))?;
        let unique=if data.ty()=="MovieTrackingObject" {
            track::unique(name,"Object",clip.list("tracking.objects").filter(|o|o.old()!=v.old()).map(|o|o.string("name")))
        }else{
            let is_point=data.ty()=="MovieTrackingTrack";
            let list=if is_point{"tracks"}else{"plane_tracks"};
            let object=clip.list("tracking.objects").find(|o|o.list(list).any(|t|t.old()==v.old())).ok_or_else(||ShimError::missing("track object"))?;
            track::unique(name,if is_point{"Track"}else{"Plane Track"},object.list(list).filter(|t|t.old()!=v.old()).map(|t|t.string("name")))
        };
        e.edit(|edit|edit.string(h.key,"name",&unique))?;
        return Ok(true);
    }
    let Some(prop)=map(data.ty(),p) else {return Ok(false);};
    let ty=data.ty().to_owned();
    let size=track::clip_size(v);let sensor=data.float("sensor_width");
    let path=|f:&str|if prefix.is_empty(){f.to_owned()}else{format!("{prefix}.{f}")};
    let int=["tracking.settings.default_pattern_size","tracking.settings.default_search_size"];
    let clip=Key::id(h.owner());
    // Tool and space settings share this table; only a clip owns a cached dope sheet.
    let owns_dopesheet=v.get(h.owner()).is_some_and(|c|c.ty()=="MovieClip");
    match prop {
        Prop::Readonly(..)=>return Err(ShimError::read_only(key)),
        Prop::Bit(f,bit,inverted)=>{
            let b=arg.as_bool().ok_or_else(||ShimError::value(key))?!=inverted;
            let bits=|f|data.int(f)&!bit|if b{bit}else{0};
            let n=bits(f);
            let selection=(p=="select" && ty=="MovieTrackingTrack").then(||[bits("pat_flag"),bits("search_flag")]);
            let f=path(f);
            e.edit(|e|{
                if let Some(row)=h.row {track::write_int(e,h.key,&ty,row,&f,n as i32)?;}else{e.int(h.key,&f,n)?;}
                if let Some([a,b])=selection{e.int(h.key,"pat_flag",a)?;e.int(h.key,"search_flag",b)?;}
                if owns_dopesheet{e.int(clip,"tracking.dopesheet.ok",0)?;}
                Ok(())
            })?;
        }
        Prop::Int(f,min,max)=>{
            let mut a=arg.as_i64().ok_or_else(||ShimError::value(key))?.clamp(min,max);
            if p=="active_object_index"{a=a.min((data.int("tot_object")-1).max(0));}
            let f=path(f);
            if p=="frame" && matches!(ty.as_str(),"MovieTrackingMarker"|"MovieTrackingPlaneMarker") {
                let c=v.get(h.owner()).ok_or_else(||ShimError::missing("movie clip"))?;
                let plane=ty=="MovieTrackingPlaneMarker";
                let list=if plane{"plane_tracks"}else{"tracks"};
                let track=c.list("tracking.objects").flat_map(|o|o.list(list)).find(|t|t.ptr("markers")==h.old())
                    .ok_or_else(||ShimError::missing("marker track"))?;
                let handle=e.handle(Key::data(h.owner(),track.old()))?;
                let row=h.row.ok_or_else(||ShimError::value("expected marker row"))?;
                if plane {
                    let mut markers=track.array("markers").map(PlaneMarker::read).collect::<Vec<_>>();
                    let mut m=markers.remove(row);
                    m.frame=a as i32;
                    match markers.binary_search_by_key(&m.frame,|p|p.frame) {
                        Ok(i)=>markers[i]=m, Err(i)=>markers.insert(i,m),
                    }
                    e.tracking_plane_set(handle,&markers)?;
                } else {
                    let mut markers=track.array("markers").map(TrackingMarker::read).collect::<Vec<_>>();
                    let mut m=markers.remove(row);
                    m.frame=a as i32;TrackingMarker::insert(&mut markers,m);
                    e.tracking_markers_set(handle,&markers)?;
                }
            }else{
                let pattern=v.int(int[0]);let search=v.int(int[1]);
                e.edit(|e|{
                    if let Some(row)=h.row {return track::write_int(e,h.key,&ty,row,&f,a as i32);}
                    e.int(h.key,&f,a)?;
                    if f==int[0]&&a>search{e.int(h.key,int[1],a)?;}
                    if f==int[1]&&a<pattern{e.int(h.key,int[0],a)?;}
                    Ok(())
                })?;
            }
        }
        Prop::Enum(f,names)=>{
            let s=arg.as_str().ok_or_else(||ShimError::value(key))?;
            let val=names.iter().position(|n|*n==s).ok_or_else(||ShimError::value(format!("invalid {key}: {s}")))?;
            e.edit(|e|e.int(h.key,&path(f),val as i64))?;
        }
        Prop::EnumValues(f,items)=>{
            let name=arg.as_str().ok_or_else(||ShimError::value(key))?;
            let &(_,value)=items.iter().find(|item|item.0==name)
                .ok_or_else(||ShimError::value(format!("invalid {key}: {name}")))?;
            e.edit(|e|e.int(h.key,&path(f),value))?;
        }
        Prop::Text(f)=>{
            let value=arg.as_str().ok_or_else(||ShimError::value(key))?;
            e.edit(|e|e.string(h.key,&path(f),value))?;
        }
        Prop::Float(f,a,b)=>{
            let mut val=arg.as_f64().ok_or_else(||ShimError::value(key))? as f32;
            val=val.clamp(a,b);
            if p=="focal_length" && size[0]!=0 && sensor>0.{val*=size[0] as f32/sensor;}
            e.edit(|e|e.floats(h.key,&path(f),&[val]))?;
        }
        Prop::Vec(f,n)=>{
            let f=path(f);
            if ty=="MovieTrackingMarker" && matches!(p,"pattern_corners"|"search_min"|"search_max") {
                let mut marker=TrackingMarker::read(data);
                let row=h.row.ok_or_else(||ShimError::value("expected marker row"))?;
                let corners=if p=="pattern_corners" {
                    let box_coords=floats::<8>(arg,key)?;
                    marker.corners=std::array::from_fn(|i| [box_coords[2*i],box_coords[2*i+1]]);
                    Some(box_coords)
                } else {
                    let extent=floats::<2>(arg,key)?;
                    if p=="search_min"{marker.search_min=extent;}else{marker.search_max=extent;}
                    None
                };
                let [lo,hi]=pattern_bounds(marker.corners);
                let lo=std::array::from_fn::<_,2,_>(|i|lo[i].min(marker.search_min[i]));
                let hi=std::array::from_fn::<_,2,_>(|i|hi[i].max(marker.search_max[i]));
                e.edit(|e| {
                    if let Some(corners)=corners { track::write_floats(e,h.key,&ty,row,&f,corners)?; }
                    track::write_floats(e,h.key,&ty,row,"search_min",lo)?;
                    track::write_floats(e,h.key,&ty,row,"search_max",hi)
                })?;
                return Ok(true);
            }
            match n {
                2=>{
                    let mut a=floats::<2>(arg,key)?;
                    if p=="display_aspect" && ty=="MovieClip" {
                        return e.edit(|e| {
                            e.floats(h.key,"aspx",&[a[0].max(0.1)])?;
                            e.floats(h.key,"aspy",&[a[1].max(0.1)])
                        }).map(|()|true);
                    }
                    if p=="principal_point_pixels"{for i in 0..2{if size[i]>0{a[i]=a[i]*2./size[i] as f32-1.;}}}
                    e.edit(|e|if let Some(row)=h.row {track::write_floats(e,h.key,&ty,row,&f,a)}else{e.floats(h.key,&f,&a)})?;
                }
                3=>{let a=floats::<3>(arg,key)?;e.edit(|e|e.floats(h.key,&f,&a))?;}
                8=>{let a=floats::<8>(arg,key)?;let row=h.row.ok_or_else(||ShimError::value("expected marker row"))?;e.edit(|e|track::write_floats(e,h.key,&ty,row,&f,a))?;}
                _=>return Ok(false),
            }
        }
    }
    Ok(true)
}

pub(super) fn items(e:&NativeEngine,h:Handle,v:Value<'_>,key:&str)->Result<Option<Vec<Handle>>> {
    let list=|parent:Value<'_>,field:&str,mask:i64| -> Result<Option<Vec<Handle>>> {
        parent.list(field).filter(|x|mask==0||x.int("flag")&mask!=0).map(|x|e.handle(Key::data(h.owner(),x.old())))
            .collect::<Result<Vec<_>>>().map(Some)
    };
    let array=|parent:Value<'_>,field:&str| -> Result<Option<Vec<Handle>>> {
        let address=parent.ptr(field);
        if address==0{return Ok(Some(Vec::new()));}
        let base=e.handle(Key::data(h.owner(),address))?;
        Ok(Some(parent.array(field).enumerate().map(|(row,_)|Handle{row:Some(row),..base}).collect()))
    };
    match (v.ty(),key) {
        ("MovieClip","tracking.objects")=>list(v,"tracking.objects",0),
        ("MovieClip","tracking.tracks"|"tracking.plane_tracks"|"tracking.stabilization.tracks"|"tracking.stabilization.rotation_tracks")=>{
            let Some(c)=track::camera(v)else{return Ok(Some(Vec::new()));};
            list(c,if key=="tracking.plane_tracks"{"plane_tracks"}else{"tracks"},
                match key {"tracking.stabilization.tracks"=>256,"tracking.stabilization.rotation_tracks"=>4096,_=>0})
        }
        ("MovieClip","tracking.reconstruction.cameras")=>{
            if let Some(c)=track::camera(v){array(c,"reconstruction.cameras")}else{Ok(Some(Vec::new()))}
        }
        ("MovieTrackingObject","tracks"|"plane_tracks")=>list(v,key,0),
        ("MovieTrackingObject","reconstruction.cameras")=>array(v,"reconstruction.cameras"),
        ("MovieTrackingTrack"|"MovieTrackingPlaneTrack","markers")=>array(v,"markers"),
        _=>Ok(None),
    }
}

pub(super) fn pointer(e:&NativeEngine,h:Handle,v:Value<'_>,key:&str)->Result<Option<Option<Handle>>> {
    let resolve=|old:u64|if old==0{Ok(None)}else{e.handle(Key::data(h.owner(),old)).map(Some)};
    match (v.ty(),key) {
        ("MovieClip","tracking.objects.active")=>Ok(Some(e.tracking_active(h)?)),
        ("MovieClip","tracking.tracks.active"|"tracking.plane_tracks.active")=>Ok(Some(resolve(track::active(v).map_or(0,|c|
            c.ptr(if key=="tracking.tracks.active"{"active_track"}else{"active_plane_track"})))?)),
        ("MovieTrackingObject","tracks.active")=>{
            let clip=e.value(e.handle(Key::id(h.owner()))?)?;
            Ok(Some(resolve(track::active(clip).map_or(0,|o|o.ptr("active_track")))?))
        }
        ("MovieTrackingObject","plane_tracks.active")=>Ok(Some(resolve(v.ptr("active_plane_track"))?)),
        _=>Ok(None),
    }
}

pub(super) fn set_pointer(e:&mut NativeEngine,h:Handle,key:&str,target:Option<Handle>)->Result<bool> {
    let v=e.value(h)?;
    if v.ty()=="MovieClip" && key=="tracking.objects.active" {
        let id=target.ok_or_else(||ShimError::value("active tracking object may not be null"))?;
        let index=v.list("tracking.objects").position(|o|o.old()==id.old()&&id.owner()==h.owner()).ok_or_else(||ShimError::value("tracking object belongs to another clip"))?;
        e.writable(h)?;e.edit(|e|e.int(h.key,"tracking.objectnr",index as i64))?;
        return Ok(true);
    }
    let (parent,field,list)=match (v.ty(),key) {
        ("MovieTrackingObject","tracks.active")=>(v,"active_track","tracks"),
        ("MovieTrackingObject","plane_tracks.active")=>(v,"active_plane_track","plane_tracks"),
        ("MovieClip","tracking.tracks.active"|"tracking.plane_tracks.active")=>{
            let Some(c)=track::active(v) else{return Err(ShimError::missing("active tracking object"));};
            if key=="tracking.tracks.active"{(c,"active_track","tracks")}else{(c,"active_plane_track","plane_tracks")}
        }
        _=>return Ok(false),
    };
    if let Some(id)=target && (id.owner()!=h.owner() || !parent.list(list).any(|x|x.old()==id.old())) {return Err(ShimError::value("track belongs to another tracking object"));}
    let k=Key::data(h.owner(),parent.old());
    e.writable(h)?;e.edit(|e|e.ptr(k,field,target.map_or(0,Handle::old)))?;
    Ok(true)
}
