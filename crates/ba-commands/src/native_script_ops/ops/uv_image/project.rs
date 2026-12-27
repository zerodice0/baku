use super::*;
use crate::handlers::assets::{Journal, SessionFiles};
use crate::native_assets_ops::files::{FileHost, Output};
use crate::native_script_ops::rna::{apidata, render::image_user_pixels, resolve_caller_media_path};
use ba_core::dom::media::{EditorRenderPass,ImagePixels,decode_bounded_image_pixels};
use glam::{Mat4, Vec2, Vec3, Vec4};
use super::super::viewport::Viewport;
use std::{collections::HashMap, path::{Path, PathBuf}, process::{Command, Stdio}, sync::Arc};

pub(super) fn external_edit(run: &mut Run<'_>, k: &Kw, t: &Targets, reports: &mut Vec<String>) -> Rna<&'static str> {
    let raw = operator_string(k, "filepath", "")?;
    let path;
    let raw = if t.invoked() {
        let Some(h) = active_image(run.engine,t) else { return Ok("CANCELLED"); };
        let v = run.engine.value(h)?;
        if v.ptr("packedfiles.first") != 0 && !run.engine.image_is_ephemeral_packed(h) {
            reports.push("Image is packed, unpack before editing".into());
            return Ok("CANCELLED");
        }
        let frame = space(run.engine,t).and_then(|s| run.engine.value(s).ok()).map_or(1, |s| s.int("iuser.framenr").max(1));
        let tile = run.engine.apidata_tile_active(h)?.and_then(|h| run.engine.value(h).ok()).map(|tile| tile.int("tile_number"));
        path = apidata::image_raw_path(run.engine,h,frame,tile)?;
        &path
    } else { raw };
    if raw.is_empty() { return Ok("CANCELLED"); }
    if !Path::new(raw).extension().and_then(|e| e.to_str()).is_some_and(|e|
        matches!(e.to_ascii_lowercase().as_str(), "bmp" | "exr" | "hdr" | "jpeg" | "jpg" | "png" | "tga" | "tif" | "tiff" | "webp")) {
        return Err(ShimError::unsupported("external image editor accepts only supported image files"));
    }
    if run.policy.rollback || run.policy.confined() {
        return Err(ShimError::unsupported("external image editing cannot run in an atomic or file-carried script"));
    }
    let file = match resolve_caller_media_path(run,raw,"external image edit") {
        Ok(p) => p.canonicalize()?,
        Err(error) => { reports.push(error.message); return Ok("CANCELLED"); }
    };
    decode_bounded_image_pixels(&apidata::read_bounded(&file)?)?;
    match launch(&file) {
        Ok(()) => Ok("FINISHED"),
        Err(message) => { reports.push(message); Ok("CANCELLED") }
    }
}

fn launch(path: &Path) -> Result<(), String> {
    let mut command = if let Some(editor) = std::env::var_os("BA_IMAGE_EDITOR").filter(|p| !p.is_empty()) {
        let editor = PathBuf::from(editor);
        if !editor.is_absolute() { return Err("BA_IMAGE_EDITOR must be an absolute application path".into()); }
        if cfg!(target_os = "macos") && editor.extension().is_some_and(|ext| ext == "app") {
            let mut open = Command::new("/usr/bin/open");
            open.arg("-a").arg(editor);
            open
        } else { Command::new(editor) }
    } else if cfg!(target_os = "macos") {
        Command::new("/usr/bin/open")
    } else if cfg!(windows) {
        let root = std::env::var_os("SystemRoot").ok_or("Windows system directory is not set")?;
        Command::new(PathBuf::from(root).join("explorer.exe"))
    } else {
        Command::new("/usr/bin/gimp")
    };
    let mut child = command.arg(path).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()
        .map_err(|e| format!("Image editor could not be launched: {e}"))?;
    std::thread::spawn(move || { let _ = child.wait(); });
    Ok(())
}

#[derive(Clone, Copy)]
pub(in super::super) struct Camera {
    pub projection:Mat4, pub view:Mat4, pub near:f32, pub far:f32, pub ortho:bool,
}
impl Camera {
    pub(in super::super) fn from_view(view:Viewport) -> Self {
        Self { projection:view.window,view:view.view,near:view.clip_range[0],far:view.clip_range[1],ortho:!view.is_perspective }
    }
    fn data(self) -> Vec<f32> {
        self.projection.to_cols_array().into_iter().chain(self.view.to_cols_array())
            .chain([self.near,self.far,if self.ortho {1.} else {0.}]).collect()
    }
    fn from_data(v: &[Value]) -> Option<Self> {
        if v.len() != 35 { return None; }
        let f: Vec<_> = v.iter().map(|v| v.as_f64().map(|f| f as f32)).collect::<Option<_>>()?;
        f.iter().all(|v| v.is_finite()).then(|| Self {
            projection: Mat4::from_cols_array(f[..16].try_into().unwrap()), view: Mat4::from_cols_array(f[16..32].try_into().unwrap()),
            near:f[32], far:f[33], ortho:f[34] != 0.,
        })
    }
}

fn dims(region: ba_blend::Value<'_>) -> [u32;2] {
    [(region.int("winrct.xmax") - region.int("winrct.xmin") + 1).max(1) as u32,
     (region.int("winrct.ymax") - region.int("winrct.ymin") + 1).max(1) as u32]
}
fn view_in_area(e:&NativeEngine,area:Handle) -> Option<(Handle,ba_blend::Value<'_>)> {
    let space=e.ptr(area,"spacedata.first").ok().flatten()?;
    if e.value(space).ok()?.ty()!="View3D" {return None;}
    let region=e.value(area).ok()?.list("regionbase")
        .find(|r|r.int("regiontype")==0&&r.follow("regiondata").is_some_and(|v|v.ty()=="RegionView3D"))?;
    Some((space,region))
}
fn viewport<'a>(e: &'a NativeEngine,t: &Targets) -> Option<(Handle,ba_blend::Value<'a>)> {
    let screen=t.member("screen").or_else(||t.member("window").and_then(|h|e.ptr(h,"screen").ok().flatten()));
    if let Some(screen)=screen && let Ok(areas)=e.collection_items(screen,"areas")
        && let Some(view)=areas.into_iter().filter_map(|area|view_in_area(e,area))
            .max_by_key(|(_,r)|{let [w,h]=dims(*r);u64::from(w)*u64::from(h)})
    {
        return Some(view);
    }
    let (_,space)=t.area_space(e).filter(|(ty,_)|*ty==1)?;
    let region=e.value(t.region?).ok()?;
    region.follow("regiondata").filter(|v|v.ty()=="RegionView3D")?;
    Some((space,region))
}

#[derive(Clone, Copy)]
pub(in super::super) struct Corner {
    pub clip:Vec4, pub uv:Vec2, pub stencil:Vec2, pub camera_pos:Vec3, pub normal:Vec3, pub cavity:f32,
    pub index:Option<usize>,
}
#[derive(Clone, Copy)]
pub(in super::super) struct Triangle {
    pub corners:[Corner;3], pub image:Option<Handle>, pub face:usize, pub source_face:Option<usize>, pub seams:[bool;3],
    pub corner_indices:[usize;3], pub material:Option<Handle>,
}

fn vertex_cavities(mesh:&ba_blend::mesh::Mesh)->Vec<f32> {
    let mut sums=vec![(Vec3::ZERO,0u32);mesh.positions.len()];
    for &[a,b] in &mesh.edges {
        let (a,b)=(a as usize,b as usize);
        let edge=(Vec3::from_array(mesh.positions[a])-Vec3::from_array(mesh.positions[b])).normalize_or_zero();
        sums[a].0-=edge;
        sums[a].1+=1;
        sums[b].0+=edge;
        sums[b].1+=1;
    }
    sums.into_iter().enumerate().map(|(i,(sum,n))| {
        if n==0 {return 0.;}
        let normal=mesh.normals.get(i).copied().map_or(Vec3::ZERO,Vec3::from_array);
        (10.*normal.dot(sum)/n as f32).clamp(-1.,1.).acos()*std::f32::consts::FRAC_1_PI
    }).collect()
}

pub(in super::super) fn triangle_list(e:&NativeEngine,h:Handle,camera:Camera,canvas:Option<Handle>,face_mask:bool,cavity:bool,bleed:bool) -> Rna<Vec<Triangle>> {
    let ob = e.value(h)?;
    if ob.int("type") != 1 { return Ok(Vec::new()); }
    let mesh_h = e.ptr(h,"data")?.ok_or_else(|| ShimError::missing("mesh data"))?;
    let mut slots = Vec::new();
    let Some(read) = e.object_polygon_columns(h,true,&mut Vec::new(),Some(&mut slots))? else { return Ok(Vec::new()); };
    let mesh = &*read.mesh;
    let world = Mat4::from_cols_array(&e.object_world_matrix(h)?);
    let view = camera.view*world;
    let project = camera.projection*view;
    let uv = mesh.uvs.as_ref();
    let stencil_name=e.value(mesh_h)?.string("stencil_uv_map_attribute");
    let stencil=mesh.uv_map(stencil_name).map_or(uv,|layer|layer.values.as_ref());
    let materials: Vec<_> = slots.iter().copied().map(|slot| {
        let mut tex = None;
        if canvas.is_none() && let Some(slot) = slot && let Ok(v) = e.value(slot) {
            if let Some(tree) = v.follow("nodetree") {
                let valid = |n:&ba_blend::Value<'_>| n.string("idname") == "ShaderNodeTexImage" && n.ptr("id") != 0;
                if let Some(node) = tree.list("nodes").find(|n| valid(n) && n.int("flag") & (1<<14) != 0)
                    .or_else(|| tree.list("nodes").find(valid)) {
                    tex = node.follow("id").and_then(|v| e.find(Kind::Image,v.id_name()).ok());
                }
            }
        }
        canvas.or(tex)
    }).collect();
    let state = e.mesh_edit_selection(mesh_h)?;
    use ba_blend::mesh::MeshDomain;
    let face_attr=|name|mesh.colors.iter().find(|c|c.domain==MeshDomain::Face && c.name==name && c.values.len()==mesh.face_count());
    let original=face_attr(".ba_pi..projection_face");
    let direct_faces=read.authored || (original.is_none() && state.flags[2].len()==mesh.face_count()
        && e.mesh_read_columns(mesh_h).is_ok_and(|original|original.corner_verts==mesh.corner_verts && original.face_offsets==mesh.face_offsets));
    let selected=face_attr(".ba_pb..select_poly");
    let hidden=face_attr(".ba_pb..hide_poly");
    let cavities=cavity.then(||vertex_cavities(mesh));
    let slot_for=|f:usize|mesh.material_indices.get(f).copied().unwrap_or(0) as usize;
    let image_for=|f:usize|materials.get(slot_for(f)).copied().unwrap_or(canvas);
    let mut borders=if bleed && uv.len()==mesh.corner_verts.len() {vec![true;uv.len()]}else{Vec::new()};
    if !borders.is_empty() {
        let bits=|v:f32|if v==0. {0}else{v.to_bits()};
        let mut edges=HashMap::new();
        for f in 0..mesh.face_count() {
            let r=mesh.face_offsets[f] as usize..mesh.face_offsets[f+1] as usize;
            for (a,b) in r.clone().zip(r.clone().skip(1).chain(std::iter::once(r.start))) {
                let ends=|i:usize|(mesh.corner_verts[i],uv[i].map(bits));
                let (va,vb)=(ends(a),ends(b));
                let key=(image_for(f),va.min(vb),va.max(vb));
                if let Some(&l)=edges.get(&key) {borders[l]=false;borders[a]=false;}
                else {edges.insert(key,a);}
            }
        }
    }
    let clip: Vec<_> = mesh.positions.iter().map(|p| project * Vec3::from_array(*p).extend(1.)).collect();
    let mut faces = Vec::new();
    let mut triangles = Vec::new();
    let camera_normal = view.inverse().transpose();
    for face in 0..mesh.face_count() {
        let orig=if direct_faces {Some(face)}else{original.and_then(|a|{
            let i=(a.values[face][0].to_bits() as usize).checked_sub(1)?;
            (i<state.flags[2].len()).then_some(i)
        })};
        let hidden=orig.map_or_else(||hidden.is_some_and(|a|a.values[face][0]!=0.),
            |i|state.hidden[2].get(i).is_some_and(|&flag|flag!=0));
        if hidden {continue;}
        let begin = mesh.face_offsets[face] as usize;
        let count = mesh.face_offsets[face+1] as usize - begin;
        let position = |i| mesh.positions[mesh.corner_verts[begin+i] as usize];
        ba_blend::triangulate::triangles(count,position,&mut triangles)?;
        let image=image_for(face);
        let material=slots.get(slot_for(face)).copied().flatten();
        for &[a,b,c] in &triangles {
            let [p,q,r] = [a,b,c].map(|i| Vec3::from_array(position(i)));
            let n = camera_normal.transform_vector3((q-p).cross(r-p)).normalize_or_zero();
            let corners = [a,b,c].map(|i| {
                let j=mesh.corner_verts[begin+i] as usize;
                let normal=(!mesh.sharp_face.get(face).copied().unwrap_or(false)).then(||mesh.normals.get(j)).flatten()
                    .map_or(n,|no|camera_normal.transform_vector3(Vec3::from_array(*no)).normalize_or_zero());
                Corner { clip:clip[j],uv:uv.get(begin+i).copied().map_or(Vec2::ZERO,Vec2::from_array),
                    stencil:stencil.get(begin+i).copied().map_or(Vec2::ZERO,Vec2::from_array),
                    camera_pos:view.transform_point3(Vec3::from_array(mesh.positions[j])),normal,
                    cavity:cavities.as_ref().map_or(1.,|v|v[j]),index:Some(begin+i) }
            });
            let selected=orig.map_or_else(||original.is_none()&&selected.is_some_and(|a|a.values[face][0]!=0.),
                |i|state.flags[2].get(i).is_some_and(|&flag|flag!=0));
            let image = if uv.is_empty() || (face_mask && !selected) { None } else { image };
            let local=[a,b,c];
            let seams=std::array::from_fn(|i|{
                let (x,y)=(local[i],local[(i+1)%3]);
                let side=if (x+1)%count==y {x}else if (y+1)%count==x {y}else{return false;};
                borders.get(begin+side).copied().unwrap_or(false)
            });
            faces.push(Triangle { corners,image,face,source_face:orig,seams,
                corner_indices:local.map(|i|begin+i),material });
        }
    }
    Ok(faces)
}

pub(in super::super) fn raster(points:[Vec2;3], size:[u32;2], mut pixel: impl FnMut(usize,[f32;3])) {
    let [a,b,c] = points;
    let det = (b-a).perp_dot(c-a);
    if !det.is_finite() || det.abs() < 1e-12 { return; }
    let reciprocal = det.recip();
    let min = a.min(b).min(c).floor().max(Vec2::ZERO);
    let max = a.max(b).max(c).ceil().min(Vec2::new(size[0] as f32,size[1] as f32));
    for y in min.y as usize..max.y as usize {
        for x in min.x as usize..max.x as usize {
            let p = Vec2::new(x as f32+0.5,y as f32+0.5)-a;
            let v = p.perp_dot(c-a)*reciprocal;
            let w = (b-a).perp_dot(p)*reciprocal;
            let u = 1.-v-w;
            if u >= -1e-6 && v >= -1e-6 && w >= -1e-6 { pixel(y * size[0] as usize + x,[u,v,w]); }
        }
    }
}
pub(in super::super) fn raster_bleed(points:[Vec2;3],seams:[bool;3],size:[u32;2],radius:f32,mut paint:impl FnMut(usize,f32,[f32;3])) {
    let max=Vec2::new(size[0] as f32,size[1] as f32);
    for i in 0..3 {
        if !seams[i] {continue;}
        let j=(i+1)%3;
        let k=(i+2)%3;
        let (a,b,c)=(points[i],points[j],points[k]);
        let edge=b-a;
        let len=edge.length_squared();
        if len<=1e-10 {continue;}
        let side=edge.perp_dot(c-a);
        if side.abs()<=1e-10 {continue;}
        let lo=(a.min(b)-radius).floor().max(Vec2::ZERO);
        let hi=(a.max(b)+radius).ceil().min(max);
        for y in lo.y as usize..hi.y as usize {
            for x in lo.x as usize..hi.x as usize {
                let p=Vec2::new(x as f32+0.5,y as f32+0.5)-a;
                if edge.perp_dot(p)*side>0. {continue;}
                let t=(p.dot(edge)/len).clamp(0.,1.);
                let distance=(p-edge*t).length_squared();
                if distance>radius*radius {continue;}
                let inside=(0.5*len.sqrt()/side.abs()).min(0.25);
                let mut bary=[0.;3];
                bary[i]=(1.-t)*(1.-inside);
                bary[j]=t*(1.-inside);
                bary[k]=inside;
                paint(y*size[0] as usize+x,distance,bary);
            }
        }
    }
}

fn blend_pixel(image:&mut Arc<ImagePixels>,i:usize,fg:[f32;4]) -> bool {
    let buf=&image.rgba[4*i..4*i+4];
    let back=buf[3]*(1.-fg[3]);
    let a=fg[3]+back;
    if fg[3]<=0.||a<=0. {return false;}
    let rgba:[f32;4]=std::array::from_fn(|c|if c==3 {a}else{(fg[c]*fg[3]+buf[c]*back)/a});
    if buf==rgba.as_slice() {return false;}
    Arc::make_mut(image).rgba[4*i..4*i+4].copy_from_slice(&rgba);
    true
}

const STATE_PAGE:usize=4096;
const INTERIOR:u64=1;
const PAINTED:u64=2;
struct SeamBleed {
    state:Vec<Option<Box<[u64;STATE_PAGE/32]>>>,
    candidates:HashMap<usize,(f32,[f32;4])>,
}

impl SeamBleed {
    fn new(pixels:usize)->Self {
        Self {state:(0..pixels.div_ceil(STATE_PAGE)).map(|_|None).collect(),candidates:HashMap::new()}
    }
    fn state(&self,i:usize)->u64 {
        self.state[i/STATE_PAGE].as_ref().map_or(0,|page|page[i%STATE_PAGE/32]>>(i%32*2)&3)
    }
    fn mark(&mut self,i:usize,flag:u64) {
        let page=self.state[i/STATE_PAGE].get_or_insert_with(||Box::new([0;STATE_PAGE/32]));
        page[i%STATE_PAGE/32]|=flag<<(i%32*2);
    }
}

fn projection_sample(image:&ImagePixels,p:Vec2)->[f32;4] {
    fn axis(p:f32,len:usize)->([usize;4],[f32;4]) {
        let p=p.clamp(0.,len as f32);
        let i=p.floor();
        let t=p-i;
        let s=1.-t;
        let weights=[s*s*s,(3.*t-6.)*t*t+4.,(3.*s-6.)*s*s+4.,t*t*t];
        (std::array::from_fn(|n|(i as i64+n as i64-1).clamp(0,len as i64-1) as usize),
            weights.map(|w|w/6.))
    }
    let w=image.width as usize;
    let (xs,xw)=axis(p.x,w);
    let (ys,yw)=axis(p.y,image.height as usize);
    let mut color=Vec4::ZERO;
    for (&y,&v) in ys.iter().zip(&yw) {
        let mut row=Vec4::ZERO;
        for (&x,&u) in xs.iter().zip(&xw) {
            let i=(y*w+x)*4;
            row+=Vec4::from_slice(&image.rgba[i..i+4])*u;
        }
        color+=row*v;
    }
    color.to_array()
}

pub(in super::super) fn sample(image:&ImagePixels,uv:Vec2) -> [f32;4] {
    let [w,h] = [image.width as usize,image.height as usize];
    let p = (uv*Vec2::new(w as f32,h as f32)-0.5).clamp(Vec2::ZERO,Vec2::new((w-1) as f32,(h-1) as f32));
    let [x,y] = [p.x as usize,p.y as usize];
    let [s,t] = [p.x-x as f32,p.y-y as f32];
    let i = (y*w+x)*4;
    let j = (y*w+(x+1).min(w-1))*4;
    let k = ((y+1).min(h-1)*w+x)*4;
    let l = ((y+1).min(h-1)*w+(x+1).min(w-1))*4;
    std::array::from_fn(|c| (image.rgba[i+c]*(1.-s)+image.rgba[j+c]*s)*(1.-t)+(image.rgba[k+c]*(1.-s)+image.rgba[l+c]*s)*t)
}
fn ndc(p:Vec4) -> Vec3 { p.truncate()/p.w }
fn screen(p:Vec3,size:[u32;2]) -> Vec2 { (p.truncate()*0.5+0.5)*Vec2::new(size[0] as f32,size[1] as f32) }
pub(in super::super) fn raster_screen(tri:Triangle,size:[u32;2],scratch:&mut [Vec<Corner>;2],mut apply:impl FnMut(usize,f32,Vec2)) {
    let [a,b] = scratch;
    a.clear();
    b.clear();
    a.extend(tri.corners);
    for plane in 0..6 {
        if a.is_empty() { return; }
        let distance = |c:Corner| c.clip.w + if plane & 1 == 0 { c.clip[plane/2] } else { -c.clip[plane/2] };
        let mut previous = *a.last().unwrap();
        for current in a.drain(..) {
            let p = distance(previous);
            let q = distance(current);
            if (p>=0.) != (q>=0.) {
                let t = p/(p-q);
                b.push(Corner { clip:previous.clip.lerp(current.clip,t),uv:previous.uv.lerp(current.uv,t),
                    stencil:previous.stencil.lerp(current.stencil,t),camera_pos:previous.camera_pos.lerp(current.camera_pos,t),
                    normal:previous.normal.lerp(current.normal,t),cavity:previous.cavity+(current.cavity-previous.cavity)*t,index:None });
            }
            if q>=0. { b.push(current); }
            previous = current;
        }
        std::mem::swap(a,b);
    }
    for i in 1..a.len().saturating_sub(1) {
        let corners = [a[0],a[i],a[i+1]];
        if corners.iter().any(|c| c.clip.w<=0.) { continue; }
        let n = corners.map(|c| ndc(c.clip));
        raster(n.map(|p|screen(p,size)),size,|i,b| {
            let f = std::array::from_fn::<_,3,_>(|j| b[j]/corners[j].clip.w);
            let uv = (corners[0].uv*f[0]+corners[1].uv*f[1]+corners[2].uv*f[2])/(f[0]+f[1]+f[2]);
            apply(i,n[0].z*b[0]+n[1].z*b[1]+n[2].z*b[2],uv);
        });
    }
}

pub(in super::super) fn render_snapshot(run:&mut Run<'_>,camera:Camera,size:[u32;2],shading:i64) -> Rna<ImagePixels> {
    snapshot_pixels(run,camera,size,shading,None)
}

fn snapshot_pixels(run:&mut Run<'_>,camera:Camera,size:[u32;2],shading:i64,space:Option<Handle>) -> Rna<ImagePixels> {
    let [w,h] = size;
    if shading==2 {
        use ba_core::preview_raster::{Settings,Preset,render_view};
        let settings=Settings { width:w as usize,height:h as usize,preset:Preset::Wireframe,
            background:if space.is_some() { [0;4] } else { Settings::default().background },
            ..Settings::default() };
        let frame=render_view(&run.engine.preview_mesh_polygons()?,camera.view,camera.projection,settings)
            .map_err(|e|ShimError::value(e.to_string()))?;
        let rgba=frame.rgba.chunks_exact(w as usize).rev().flat_map(|row|row.iter().flatten().map(|&c|f32::from(c)/255.)).collect();
        return ImagePixels::new(w,h,rgba);
    }
    let frame=crate::handlers::render::paint_view_snapshot(run.engine,run.config,camera.view,camera.projection,
        [camera.near,camera.far],size,camera.ortho,shading,space).map_err(|e|ShimError::value(e.message))?;
    let rgba=frame.rgba.chunks_exact(w as usize*4).rev().flatten().map(|&v|f32::from(v)/255.).collect();
    ImagePixels::new(w,h,rgba)
}

pub(in super::super) fn projection_canvas(e:&NativeEngine,scene:Handle) -> Rna<Option<Handle>> {
    let Some(settings)=e.ptr(scene,"tool_settings")? else {return Ok(None);};
    if e.value(settings)?.int("imapaint.mode")==1 {e.ptr(settings,"image_paint.canvas")}
    else {Ok(None)}
}

pub(super) fn from_view_poll(e:&NativeEngine,t:&Targets,_:&str)->bool {viewport(e,t).is_some()}

fn capture(run:&mut Run<'_>,t:&Targets) -> Rna<Option<(Camera,ImagePixels)>> {
    let Some((space_handle,region))=viewport(run.engine,t) else {return Ok(None);};
    let space=run.engine.value(space_handle)?;
    let scene = t.scene(run.engine)?;
    let settings = run.engine.value(scene)?.follow("toolsettings");
    let [w,h] = dims(region);
    let raw_size = settings.and_then(|ts| ts.field("imapaint.screen_grab_size"));
    let size = [0,1].map(|i| raw_size.and_then(|a| a.at(i)).map_or(0, |v| v.int("")).try_into().ok()
        .filter(|&n| n>0).unwrap_or(if i==0 {w} else {h}));
    let (projection, view, [near, far], ortho) = super::super::viewport::offscreen_matrices(
        run.engine, t, space, region, Vec2::new(size[0] as f32, size[1] as f32),
    )?;
    let mut camera = Camera { projection, view, near, far, ortho };
    let shading=space.int("shading.type");
    let pixels=snapshot_pixels(run,camera,size,shading,Some(space_handle))?;
    if camera.ortho {
        let factor = 2. / (camera.far - camera.near);
        camera.near *= factor;
        camera.far *= factor;
    }
    Ok(Some((camera,pixels)))
}

pub(super) fn from_view(run:&mut Run<'_>,k:&Kw,t:&Targets,reports:&mut Vec<String>)->Rna<&'static str> {
    let Some((camera,pixels))=capture(run,t)? else {
        reports.push("No 3D viewport found to create image from".into());
        return Ok("CANCELLED");
    };
    let raw=operator_string(k,"filepath","")?;
    let bytes=super::image::encoded(&pixels,"PNG",8)?;
    let image=run.engine.create_packed_image("image_view",raw,&bytes)?;
    run.engine.idprop_set(image,"view_data",json!(camera.data()))?;
    run.engine.apidata_remember_pixels(image,0,None,pixels);
    Ok("FINISHED")
}

pub(super) fn project_edit(run: &mut Run<'_>, _: &Kw, t: &Targets, reports:&mut Vec<String>) -> Rna<&'static str> {
    if run.policy.confined() || run.policy.rollback { return Err(ShimError::unsupported("project editing requires caller file and application access")); }
    let Some((camera,pixels))=capture(run,t)? else {
        reports.push("No 3D viewport found to create image from".into());
        return Ok("CANCELLED");
    };
    let size=[pixels.width,pixels.height];
    let bytes=super::image::encoded(&pixels,"PNG",8)?;
    let blend = run.engine.file_path();
    let path = Path::new(&blend);
    let (dir,stem) = if blend.is_empty() {
        let dir = run.policy.root.as_deref().or_else(||run.commands.private_tempdir()).ok_or_else(|| ShimError::missing("no writable session storage for the projection image"))?;
        (dir.to_path_buf(),"project_edit")
    } else { (path.parent().unwrap_or(Path::new(".")).to_path_buf(),path.file_stem().and_then(|s|s.to_str()).unwrap_or("project_edit")) };
    let prefix = t.active(run.engine).and_then(|h|run.engine.value(h).ok()).map_or_else(||stem.to_owned(),|v| {
        format!("{stem}_{}",v.id_name().replace(|c:char| !c.is_alphanumeric() && !matches!(c,'_'|'-'|'.'),"_"))
    });
    let mut file = dir.join(format!("{prefix}.png"));
    for n in 0.. {
        if !file.try_exists()? { break; }
        file = dir.join(format!("{prefix}{n:03}.png"));
    }
    let filename = file.file_name().and_then(|s|s.to_str()).unwrap_or("project_edit.png");
    let image = run.engine.create(Kind::Image,filename)?;
    let stored = if blend.is_empty() { file.to_string_lossy().into_owned() } else { format!("//{filename}") };
    run.engine.set_image_external_meta(image,&stored,size[0],size[1])?;
    run.engine.idprop_set(image,"view_data",json!(camera.data()))?;
    let mut files = SessionFiles::new(Journal::Run(run.commands.files()),Some(&run.jail));
    let dest = files.destination(&file).map_err(|e| ShimError::value(e.message))?;
    files.publish(vec![Output::bytes(dest.clone(),bytes)]).map_err(|e| ShimError::value(e.message))?;
    run.engine.image_editor_set_projection(image);
    if let Err(message) = launch(&dest) { reports.push(message); }
    Ok("FINISHED")
}

pub(super) fn project_apply(run: &mut Run<'_>, _: &Kw, t: &Targets, reports:&mut Vec<String>) -> Rna<&'static str> {
    let Some(image) = run.engine.image_editor_projection() else { return Err(ShimError::missing("Could not find image ''")); };
    let raw=run.engine.image_filepath(image)?;
    let path = resolve_caller_media_path(run,&raw,"image.project_apply")?;
    let source=decode_bounded_image_pixels(&apidata::read_bounded(&path)?)?;
    let status=project_pixels(run,t,image,&source,reports)?;
    run.engine.apidata_remember_pixels(image,0,Some(path),source);
    Ok(status)
}

pub(super) fn paint_project(run:&mut Run<'_>,k:&Kw,t:&Targets,reports:&mut Vec<String>)->Rna<&'static str> {
    if t.invoked() && !k.contains_key("image") {return Ok("INTERFACE");}
    let image=if let Some(name)=k.get("image").and_then(Value::as_str) {
        run.engine.find(Kind::Image,name)?
    } else {
        let Some(image)=run.engine.items(Kind::Image).into_iter().next() else {return Ok("CANCELLED");};
        image
    };
    let Ok(source)=image_user_pixels(run,image,None,None) else {
        reports.push("Image data could not be found".into());
        return Ok("CANCELLED");
    };
    project_pixels(run,t,image,&source,reports)
}

fn project_pixels(run:&mut Run<'_>,t:&Targets,image:Handle,source:&ImagePixels,reports:&mut Vec<String>)->Rna<&'static str> {
    let Some(object)=t.active(run.engine).filter(|&h|run.engine.value(h).is_ok_and(|v|v.int("type")==1)) else {
        return Err(ShimError::missing("No active mesh object"));
    };
    let scene=t.scene(run.engine)?;
    let size=[source.width,source.height];
    let data = match run.engine.idprop_get(image, "view_data") {
        Ok(data) => data,
        Err(error) if error.code == ba_core::dom::BA_ERR_NOT_FOUND => Value::Null,
        Err(error) => return Err(error),
    };
    let camera = if let Some(v) = data.as_array() {
        Camera::from_data(v).ok_or_else(|| ShimError::value("Image project data invalid"))?
    } else if run.engine.ptr(scene, "camera")?.is_some() {
        Camera::from_view(Viewport::camera_for_image(run.engine, run.engine.value(scene)?, size)?)
    } else {
        return Err(ShimError::missing("No active camera set"));
    };
    let settings = run.engine.value(scene)?.follow("toolsettings");
    let flags = settings.map_or(0,|v|v.int("imapaint.flag"));
    let angle = settings.map_or(80.,|v|v.int("imapaint.normal_angle") as f32);
    let inner = angle.to_radians();
    let outer = ((angle+90.)*0.5).to_radians();
    let stencil = if flags & (1<<8)!=0 {
        run.engine.ptr(scene,"tool_settings")?.map(|h|run.engine.ptr(h,"imapaint.stencil"))
            .transpose()?.flatten().map(|image|image_user_pixels(run,image,None,None)).transpose()?
    } else { None };
    let mask = run.engine.ptr(object,"data")?.and_then(|h|run.engine.value(h).ok()).is_some_and(|v|v.int("editflag") & (1<<3) != 0);
    let canvas = projection_canvas(run.engine,scene)?;
    let cavity_enabled=settings.is_some_and(|v|v.int("imapaint.paint.flags")&8!=0);
    let cavity_curve=settings.and_then(|v|v.follow("imapaint.paint.cavity_curve")).and_then(ba_core::blend_bridge::paint_cavity_curve);
    let bleed=settings.map_or(0.,|v|v.int("imapaint.seam_bleed").max(0) as f32);
    let tris=triangle_list(run.engine,object,camera,canvas,mask,cavity_enabled,bleed>0.)?;
    if !tris.iter().any(|t|t.image.is_some()) { reports.push("No paintable image and UV map on the active object".into()); return Ok("CANCELLED"); }
    let mut depth = if flags & (1<<4) == 0 { vec![(f32::INFINITY,usize::MAX);source.rgba.len()/4] } else { Vec::new() };
    if !depth.is_empty() {
        let mut scratch = [Vec::with_capacity(9),Vec::with_capacity(9)];
        for &tri in &tris {
            raster_screen(tri,size,&mut scratch,|i,z,_| if z < depth[i].0 { depth[i] = (z,tri.face); });
        }
    }
    let mut edited=HashMap::<(Handle,Option<i64>),(Arc<ImagePixels>,bool,SeamBleed)>::new();
    // A projected texel is mixed against the original buffer. Walk overlaps in
    // reverse mesh order so the last accepted interior hit owns the texel.
    for tri in tris.into_iter().rev() {
        let Some(dst) = tri.image else { continue; };
        let buf = run.engine.value(dst)?;
        if buf.int("type")==1 || !matches!(buf.int("source"),1|4|6) || run.engine.apidata_check_image_writable(dst).is_err() { continue; }
        let coords = tri.corners.map(|c| c.uv);
        let xy = tri.corners.map(|c| ndc(c.clip));
        if flags & (1<<5)==0 && (xy[1]-xy[0]).truncate().perp_dot((xy[2]-xy[0]).truncate()) <= 0. { continue; }
        if !coords.iter().all(|p|p.is_finite()) {continue;}
        let tile=if buf.int("source")==6 {
            let number=1001+10*i64::from(coords[0].y as i32)+i64::from(coords[0].x as i32);
            if !buf.list("tiles").any(|v|v.int("tile_number")==number){continue;}
            Some(number)
        }else{None};
        let (px,dirty,seams)=match edited.entry((dst,tile)) {
            std::collections::hash_map::Entry::Occupied(v)=>v.into_mut(),
            std::collections::hash_map::Entry::Vacant(v)=>{
                let px=image_user_pixels(run,dst,None,tile)?;
                let state=SeamBleed::new(px.rgba.len()/4);
                v.insert((px,false,state))
            }
        };
        let scale=Vec2::new(px.width as f32,px.height as f32);
        let margin=Vec2::splat(bleed)/scale;
        let base=coords[0].floor();
        let uv=coords.map(|p|p-base);
        let min=(uv[0].min(uv[1]).min(uv[2])-margin).floor();
        let max=(uv[0].max(uv[1]).max(uv[2])+margin).floor();
        let coverage=(max-min+Vec2::ONE).element_product();
        if !coverage.is_finite() || coverage>1_048_576. {
            return Err(ShimError::range("Projected UV triangle spans too many repeated image tiles"));
        }
        let shade=|b:[f32;3]| {
                let pos=tri.corners[0].clip*b[0]+tri.corners[1].clip*b[1]+tri.corners[2].clip*b[2];
                if pos.w<=0. {return None;}
                let p=ndc(pos);
                if p.abs().max_element()>1. {return None;}
                let sc = screen(p,size);
                if !depth.is_empty() {
                    let j = (sc.y as usize).min(size[1] as usize-1)*size[0] as usize + (sc.x as usize).min(size[0] as usize-1);
                    if depth[j].1!=tri.face && p.z>depth[j].0+1e-4 {return None;}
                }
                let mut fg=projection_sample(source,sc);
                if cavity_enabled {
                    let value=tri.corners[0].cavity*b[0]+tri.corners[1].cavity*b[1]+tri.corners[2].cavity*b[2];
                    fg[3]*=cavity_curve.as_ref().map_or(value,|curve|curve(value)).clamp(0.,1.);
                }
                if let Some(stencil)=stencil.as_deref() {
                    let p=tri.corners[0].stencil*b[0]+tri.corners[1].stencil*b[1]+tri.corners[2].stencil*b[2];
                    let [r,g,b,a]=sample(stencil,p-p.floor());
                    let mask=(r+g+b)*a/3.;
                    fg[3]*=if flags & (1<<9)==0 {1.-mask} else {mask};
                }
                if flags & (1<<6)==0 && outer>inner {
                    let n=(tri.corners[0].normal*b[0]+tri.corners[1].normal*b[1]+tri.corners[2].normal*b[2]).normalize_or_zero();
                    let eye=if camera.ortho { Vec3::Z } else {
                        -(tri.corners[0].camera_pos*b[0]+tri.corners[1].camera_pos*b[1]+tri.corners[2].camera_pos*b[2]).normalize_or_zero()
                    };
                    let mut cos=n.dot(eye);
                    if flags & (1<<5)!=0 {cos=cos.abs();}
                    if cos<=outer.cos() {return None;}
                    if cos<inner.cos() {fg[3]*=(outer-cos.acos())/(outer-inner);}
                }
                (fg[3]>0.).then_some(fg)
            };
        for y in min.y as i64..=max.y as i64 {
            for x in min.x as i64..=max.x as i64 {
                let points=uv.map(|p|(p-Vec2::new(x as f32,y as f32))*scale);
                raster(points,[px.width,px.height],|i,b|{
                    let state=seams.state(i);
                    if state&PAINTED==0 && let Some(fg)=shade(b) {
                        seams.mark(i,INTERIOR|PAINTED);
                        *dirty|=blend_pixel(px,i,fg);
                    } else if bleed>0. && state&INTERIOR==0 {
                        seams.mark(i,INTERIOR);
                    }
                });
                if bleed>0. {
                    raster_bleed(points,tri.seams,[px.width,px.height],bleed,|i,d,b|{
                        if seams.state(i)&INTERIOR==0 && seams.candidates.get(&i).is_none_or(|s|d<s.0)
                            && let Some(fg)=shade(b)
                        {seams.candidates.insert(i,(d,fg));}
                    });
                }
            }
        }
    }
    for ((id,tile),(mut px,mut dirty,mut seams)) in edited {
        for (i,(_,fg)) in std::mem::take(&mut seams.candidates) {
            if seams.state(i)&INTERIOR==0 {dirty|=blend_pixel(&mut px,i,fg);}
        }
        if !dirty {continue;}
        let bytes = super::image::encoded(&px,if px.depth>32 {"OPEN_EXR"} else {"PNG"},8)?;
        run.engine.image_editor_store_pixels(id,tile,&bytes)?;
        run.engine.apidata_remember_pixels(id,tile.unwrap_or(0),None,Arc::unwrap_or_clone(px));
    }
    Ok("FINISHED")
}

fn render_cache_path(run:&Run<'_>,scene:&str) -> Rna<Option<PathBuf>> {
    let blend=run.engine.file_path();
    let project=Path::new(&blend);
    let stem=project.file_stem().and_then(|s|s.to_str()).unwrap_or("UNSAVED");
    let digest=if blend.is_empty() { md5::Digest([0;16]) } else { md5::compute(blend.as_bytes()) };
    let filename=format!("cached_RR_{stem}_{scene}_{digest:x}.exr");
    let configured=std::env::var("BA_RENDER_CACHE_DIR").ok()
        .filter(|s|!s.is_empty())
        .map(|s|crate::expand_path(&s,&blend).map(PathBuf::from).map_err(|e|ShimError::value(e.message)))
        .transpose()?;
    let root=run.policy.root.clone();
    let session=run.commands.private_tempdir().map(Path::to_path_buf);
    let system=Some(std::env::temp_dir()).filter(|_|root.is_none());
    for dir in configured.into_iter().chain(root).chain(session).chain(system) {
        let path=dir.join(&filename);
        let text=path.to_string_lossy();
        let path=if run.policy.root.is_some() {
            let Ok(path)=run.jail.resolve("image.read_viewlayers",&text,false) else { continue; };
            path
        } else { path };
        if path.is_file() { return resolve_caller_media_path(run,&path.to_string_lossy(),"cached render result").map(Some); }
    }
    Ok(None)
}

fn render_passes(path:&Path) -> Rna<Vec<EditorRenderPass>> {
    file_exr::passes(file_exr::read(&apidata::read_bounded(path)?)?)
}

pub(super) fn read_viewlayers(run:&mut Run<'_>,_:&Kw,t:&Targets,_:&mut Vec<String>) -> Rna<&'static str> {
    if run.policy.confined() { return Err(ShimError::unsupported("cached renders require caller file access")); }
    let scene=t.scene(run.engine)?;
    let cache=render_cache_path(run,run.engine.value(scene)?.id_name())?.map(|p|render_passes(&p)).transpose()?;
    let image=if let Some(image)=run.engine.items(Kind::Image).into_iter()
        .find(|&h|run.engine.value(h).is_ok_and(|v|v.int("type")==4 && v.int("source")==5)) { image }
    else { run.engine.image_editor_new_render_result()? };
    if space(run.engine,t).is_some_and(|s|run.engine.ptr(s,"image").ok().flatten().is_none()) {
        run.engine.image_editor_set_user(space(run.engine,t).unwrap(),image,scene,1,0,1)?;
    }
    if let Some(layers)=cache {
        run.engine.image_editor_cache_render(image,layers)?;
    } else {
        run.engine.image_editor_attach_live_render(image,scene)?;
    }
    Ok("FINISHED")
}
