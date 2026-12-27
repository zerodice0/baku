use ba_blend::Value;
use ba_track::{Distortion,Intrinsics};
use glam::{DMat3,DVec2,DVec3,Mat4,Vec2,Vec3};
use std::path::{Path,PathBuf};

#[path = "mask_cdt.rs"]
mod mask_cdt;
pub use mask_cdt::mask_cdt;

pub fn sequence_frame_path(base:&Path,index:i32)->Option<PathBuf>{
    let name=base.file_name()?.to_str()?;
    let end=name.rfind('.').unwrap_or(name.len());
    let start=name.as_bytes()[..end].iter().rposition(|b|!b.is_ascii_digit()).map_or(0,|i|i+1);
    if start==end{return (index==0).then(||base.to_owned());}
    let n=name[start..end].parse::<i64>().ok()?.checked_add(i64::from(index))?;
    (n>=0).then(||base.with_file_name(format!("{}{:0width$}{}",&name[..start],n,&name[end..],width=end-start)))
}

pub fn stabilization(clip:Value<'_>,frame:i32,size:[f32;2])->[f32;4]{
    super::stabilization::evaluate(clip,frame,size)
}

/// Convert the stabilizer's pixel-space transform to normalized clip coordinates.
pub fn stabilization_matrix(clip:Value<'_>,frame:i32)->Mat4 {
    let size=clip_extent(clip).map(|x|x as f32);
    if size.into_iter().any(|x|x<=0.) {return Mat4::IDENTITY;}
    let [x,y,scale,angle]=stabilization(clip,frame,size);
    let w=size[0]*clip.float("tracking.camera.pixel_aspect").max(f32::EPSILON);
    let dimensions=Vec3::new(w,size[1],1.);
    let center=Vec3::new(0.5,0.5,0.);
    Mat4::from_translation(center+Vec3::new(x/w,y/size[1],0.))
        *Mat4::from_scale(dimensions.recip())
        *Mat4::from_rotation_z(angle)
        *Mat4::from_scale(dimensions*Vec3::new(scale,scale,1.))
        *Mat4::from_translation(-center)
}

pub fn clip_extent(clip:Value<'_>)->[f64;2]{
    let size=clip.field("lastsize");
    std::array::from_fn(|i|size.and_then(|s|s.at(i)).map_or(0.,|v|v.int("") as f64))
}
pub fn coefficients(d:Distortion)->(&'static [&'static str],&'static [&'static str]){
    match d{
        Distortion::Polynomial=>(&["k1","k2","k3"],&[]),
        Distortion::Division=>(&["division_k1","division_k2"],&[]),
        Distortion::Nuke=>(&["nuke_k1","nuke_k2"],&["nuke_p1","nuke_p2"]),
        Distortion::Brown=>(&["brown_k1","brown_k2","brown_k3","brown_k4"],&["brown_p1","brown_p2"]),
    }
}
pub fn lens(clip:Value<'_>)->Option<Intrinsics>{
    let v=clip.field("tracking.camera")?;
    let [w,h]=clip_extent(clip);
    let size=[w,h/f64::from(v.float("pixel_aspect")).max(1e-6)];
    let distortion=match v.int("distortion_model"){1=>Distortion::Division,2=>Distortion::Nuke,3=>Distortion::Brown,_=>Distortion::Polynomial};
    let (radial,tangential)=coefficients(distortion);
    let p=v.floats::<2>("principal_point");
    Some(Intrinsics{focal:f64::from(v.float("focal")),aspect:1.,principal:std::array::from_fn(|i|size[i]*0.5*(1.+f64::from(p[i]))),
        image_size:size.map(|v|v as usize),distortion,
        radial:std::array::from_fn(|i|radial.get(i).map_or(0.,|k|f64::from(v.float(k)))),
        tangential:std::array::from_fn(|i|tangential.get(i).map_or(0.,|k|f64::from(v.float(k))))})
}
pub(crate) fn reconstructed(object:Value<'_>,frame:f32)->Option<Mat4>{
    let mut cameras=object.array("reconstruction.cameras");
    let mut left=cameras.next()?;
    let mut result=Mat4::from_cols_array(&left.floats("mat"));
    for right in cameras{
        let time=left.int("framenr") as f32;
        let next=right.int("framenr") as f32;
        if frame<next{
            if frame!=time && next>time{
                let end=Mat4::from_cols_array(&right.floats("mat"));
                result=ba_anim::constraints::interp_m4_m4m4(result,end,(frame-time)/(next-time));
            }
            break;
        }
        left=right;
        result=Mat4::from_cols_array(&left.floats("mat"));
    }
    if object.int("flag")&1==0{result*=Mat4::from_scale(Vec3::splat(1./object.float("scale")));}
    (result.is_finite() && result.determinant()!=0.).then_some(result)
}
pub(crate) fn marker(track:Value<'_>,frame:f32)->Option<Vec2>{
    let mut markers=track.array("markers");
    let mut left=markers.next()?;
    let integer=frame.trunc();
    let mut p=Vec2::from_array(left.floats("pos"));
    for right in markers{
        if right.int("framenr") as f32>integer{
            if right.int("framenr")==left.int("framenr")+1{p=p.lerp(Vec2::from_array(right.floats("pos")),frame-integer);}
            break;
        }
        left=right;
        p=Vec2::from_array(left.floats("pos"));
    }
    Some(p+Vec2::from_array(track.floats("offset")))
}
/// `BKE_nurb_handle_calc` for one 2D mask point: `handles` is left, center,
/// right; `types` the two `eBezTriple_Handle` values; `left_selected` is
/// `bezt.f1 & SELECT`, which decides the order aligned handles are solved in.
pub fn mask_point_handles(
    previous: Option<[f32; 2]>, next: Option<[f32; 2]>, types: [i64; 2], left_selected: bool,
    handles: &mut [[f32; 2]; 3],
) {
    if types == [0, 0] || previous.is_none() && next.is_none() { return; }
    let p = Vec2::from_array(handles[1]);
    let before = previous.map(|q| p - Vec2::from_array(q));
    let after = next.map(|q| Vec2::from_array(q) - p);
    let a = before.or(after).unwrap_or_default();
    let b = after.or(before).unwrap_or_default();
    let nonzero = |l: f32| if l == 0. { 1. } else { l };
    let mut left = Vec2::from_array(handles[0]);
    let mut right = Vec2::from_array(handles[2]);
    if types.iter().any(|t| matches!(t, 1 | 4)) {
        let (mut la, mut lb) = (nonzero(a.length()), nonzero(b.length()));
        let tangent = a / la + b / lb;
        let length = tangent.length() * 2.5614;
        if length != 0. {
            la = la.min(5. * lb);
            lb = lb.min(5. * la);
            if matches!(types[0], 1 | 4) { left = p - tangent * (la / length); }
            if matches!(types[1], 1 | 4) { right = p + tangent * (lb / length); }
            // Auto clamped handles stay level at an extremum and within the
            // neighbours' heights elsewhere.
            if let (Some(before), Some(after)) = (before, after) {
                if (before.y >= 0. && after.y <= 0.) || (before.y <= 0. && after.y >= 0.) {
                    if types[0] == 4 { left.y = p.y; }
                    if types[1] == 4 { right.y = p.y; }
                } else {
                    let rising = before.y >= 0.;
                    let (mut left_clamped, mut right_clamped) = (false, false);
                    if types[0] == 4 {
                        let bound = p.y - before.y;
                        let y = if rising { left.y.max(bound) } else { left.y.min(bound) };
                        left_clamped = y != left.y;
                        left.y = y;
                    }
                    if types[1] == 4 {
                        let bound = p.y + after.y;
                        let y = if rising { right.y.min(bound) } else { right.y.max(bound) };
                        right_clamped = y != right.y;
                        right.y = y;
                    }
                    // A clamped handle turns the other one onto its line.
                    if left.x != p.x && right.x != p.x {
                        if left_clamped {
                            right.y = p.y + (left.y - p.y) / (left.x - p.x) * (right.x - p.x);
                        } else if right_clamped {
                            left.y = p.y + (right.y - p.y) / (right.x - p.x) * (left.x - p.x);
                        }
                    }
                }
            }
        }
    }
    if types[0] == 2 { left = p - a / 3.; }
    if types[1] == 2 { right = p + b / 3.; }
    if !types.contains(&0) && types.iter().any(|t| matches!(t, 3 | 5)) {
        let la = nonzero(p.distance(left));
        let lb = nonzero(p.distance(right));
        let align_right = |left: Vec2, right: &mut Vec2| {
            if matches!(types[1], 3 | 5) && la > 1e-5 { *right = p + (p - left) * (lb / la); }
        };
        let align_left = |right: Vec2, left: &mut Vec2| {
            if matches!(types[0], 3 | 5) && lb > 1e-5 { *left = p + (p - right) * (la / lb); }
        };
        if left_selected {
            align_right(left, &mut right);
            align_left(right, &mut left);
        } else {
            align_left(right, &mut left);
            align_right(left, &mut right);
        }
    }
    handles[0] = left.to_array();
    handles[2] = right.to_array();
}
pub fn mask_clip_extent(clip: Value<'_>) -> DVec2 {
    let [width, height] = clip_extent(clip);
    DVec2::new(width, height * f64::from(clip.float("aspy")) / f64::from(clip.float("aspx")))
}

pub fn mask_parent_transform(point: Value<'_>, frame: f32) -> Option<DMat3> {
    let parent = point.field("parent")?;
    let clip = parent.follow("id").filter(|clip| clip.ty() == "MovieClip")?;
    let object = clip.list("tracking.objects").find(|o| o.string("name") == parent.string("parent"))?;
    let size = mask_clip_extent(clip);
    if !size.is_finite() || size.min_element() <= 0. { return None; }
    let name = parent.string("sub_parent");
    if parent.int("type") == 0 {
        let track = object.list("tracks").find(|t| t.string("name") == name)?;
        let clip_frame = frame - clip.int("start_frame") as f32 + 1.;
        let position = (marker(track, clip_frame)?.as_dvec2() - 0.5) * size / size.max_element() + 0.5;
        let origin = Vec2::from_array(parent.floats("parent_orig")).as_dvec2();
        return Some(DMat3::from_translation(position - origin));
    }
    let track = object.list("plane_tracks").find(|t| t.string("name") == name)?;
    let mut markers = track.array("markers");
    let mut left = markers.next()?;
    let mut corners = left.floats::<8>("corners").map(f64::from);
    for right in markers {
        if right.int("framenr") as f32 > frame.trunc() {
            if right.int("framenr") == left.int("framenr") + 1 {
                let end = right.floats::<8>("corners").map(f64::from);
                corners = std::array::from_fn(|i| corners[i] + (end[i] - corners[i]) * f64::from(frame.fract()));
            }
            break;
        }
        left = right;
        corners = left.floats::<8>("corners").map(f64::from);
    }
    let start = parent.floats::<8>("parent_corners_orig").map(f64::from);
    let quad = |a: [f64; 8]| std::array::from_fn::<_, 4, _>(|i| [a[2*i], a[2*i+1]]);
    let transform = ba_track::homography(&quad(start), &quad(corners))?;
    let homography = DMat3::from_cols_array_2d(&transform).transpose();
    let ratio = size.y / size.x;
    let scale = if size.x < size.y { DVec2::new(ratio, 1.) } else { DVec2::new(1., ratio) };
    let from_clip = DMat3::from_cols(DVec3::new(scale.x, 0., 0.), DVec3::new(0., scale.y, 0.),
        ((DVec2::ONE - scale) * 0.5).extend(1.));
    Some(from_clip * homography * from_clip.inverse())
}
pub(super) fn targets(data:Value<'_>,scene:Option<Value<'_>>)->[u64;2]{
    let camera=data.ptr("camera");
    [if camera==0{scene.map_or(0,|s|s.ptr("camera"))}else{camera},data.ptr("depth_ob")]
}
pub(super) fn constraint(
    scene:Option<Value<'_>>, raw:Value<'_>, frame:f32, owner:Mat4,
    world:impl Fn(u64)->Option<Mat4>,
    authored:impl Fn(u64)->Option<Mat4>,
    depth:impl Fn(u64,Vec3,Vec3)->Option<Vec3>,
)->Option<Mat4>{
    let data=raw.follow("data")?;
    let flags=data.int("flag");
    let clip=if flags&1!=0{scene?.follow("clip")?}else{data.follow("clip")?};
    let frame=frame-clip.int("start_frame") as f32+1.;
    let kind=raw.int("type");
    let name=if kind==27{""}else{data.string("object")};
    let track_object=clip.list("tracking.objects").find(|v|if !name.is_empty(){v.string("name")==name}else{kind!=28&&v.int("flag")&1!=0})?;
    if kind==27{return Some(owner*reconstructed(track_object,frame).unwrap_or(Mat4::IDENTITY));}
    let [cam,z]=targets(data,scene);let camera=world(cam)?;
    if kind==28{
        if flags & super::constraints::OBJECT_SOLVER_SET_INVERSE != 0 { return Some(owner); }
        let par=camera*reconstructed(track_object,frame).unwrap_or(Mat4::IDENTITY).inverse();
        let result=par*Mat4::from_cols_array(&data.floats("invmat"))*owner;
        return result.is_finite().then_some(result);
    }
    let track=track_object.list("tracks").find(|v|v.string("name")==data.string("track"))?;
    if flags&2!=0{
        if track.int("flag")&2==0{return None;}
        let base=if track_object.int("flag")&1!=0{authored(cam).unwrap_or(camera)}else{
            camera*reconstructed(track_object,frame).unwrap_or(Mat4::IDENTITY).inverse()
        };
        return Some(owner*base*Mat4::from_translation(Vec3::from_array(track.floats("bundle_pos"))));
    }
    let scene=scene?;
    let camera_raw=raw.get(cam)?.follow("data").filter(|v|v.ty()=="Camera")?;
    let s=authored(cam).unwrap_or(camera);
    let axis=s.z_axis.truncate().try_normalize()?;
    let distance=(owner.w_axis.truncate()-s.w_axis.truncate()).dot(axis).abs();
    if distance<f32::EPSILON{return None;}
    let aspect=scene.int("r.xsch") as f32*scene.float("r.xasp")/(scene.int("r.ysch") as f32*scene.float("r.yasp"));
    let mut p=marker(track,frame)?;
    let [w,h]=clip_extent(clip);
    if flags&4!=0 && let Some(camera)=lens(clip).filter(|v|v.focal>0.&&w>0.&&h>0.){
        let size=DVec2::new(w,h/f64::from(clip.float("tracking.camera.pixel_aspect")).max(1e-6));
        p=((camera.unproject(p.as_dvec2()*size)*camera.focal+DVec2::from_array(camera.principal))/size).as_vec2();
    }
    let method=data.int("frame_method");
    if method!=0&&w>0.&&h>0. {
        let src=w as f32*clip.float("aspx")/(h as f32*clip.float("aspy"));
        if (src>aspect)==(method==2){p.x=(p.x-0.5)*src/aspect+0.5;}else{p.y=(p.y-0.5)*aspect/src+0.5;}
    }
    p+=Vec2::new(camera_raw.float("shiftx")-0.5,camera_raw.float("shifty")-0.5);
    p*=if camera_raw.int("type")==1{camera_raw.float("ortho_scale")}else{distance*camera_raw.float("sensor_x")/camera_raw.float("lens")};
    if aspect>1.{p.y/=aspect;}else{p.x*=aspect;}
    let from=camera.w_axis.truncate();
    let p=camera.transform_point3(p.extend(-distance));
    let evaluated=owner*Mat4{w_axis:glam::Vec4::W,..camera};
    let p=if z!=0{depth(z,from,p).unwrap_or(p)}else{p};
    Some(Mat4{w_axis:p.extend(1.),..evaluated})
}
