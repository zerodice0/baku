use super::*;
use ba_blend::grease_pencil::AttrType;
use ba_imaging::grease_svg::{ParsedSvg, SvgContour, parse_svg};
use glam::Vec2;
use std::path::{Path, PathBuf};

macro_rules! file_keys {
    ($($key:literal),*) => { &[
        "filepath", "check_existing", "filter_blender", "filter_backup", "filter_image",
        "filter_movie", "filter_python", "filter_font", "filter_sound", "filter_text",
        "filter_archive", "filter_btx", "filter_collada", "filter_alembic", "filter_usd",
        "filter_obj", "filter_volume", "filter_folder", "filter_blenlib", "filemode",
        "display_type", "sort_method", $($key),*
    ] };
}

pub(super) const IMPORT_KEYS: &[&str] = file_keys!("directory", "files", "relative_path", "resolution", "scale", "use_scene_unit", "recenter_bounds");
pub(super) const PDF_KEYS: &[&str] = file_keys!("use_fill", "selected_object_type", "frame_mode", "stroke_sample", "use_uniform_width");
pub(super) const SVG_KEYS: &[&str] = file_keys!("use_fill", "selected_object_type", "frame_mode", "stroke_sample", "use_uniform_width", "use_clip_camera");

pub(super) fn object_mode(e:&NativeEngine,t:&Targets,mode:&str)->bool {
    mode=="OBJECT" && (t.member("window").is_some() || e.document().ids("WM").any(|w|w.ptr("windows.first")!=0))
}

pub(super) fn biggest_view<'a>(e: &'a NativeEngine,t: &Targets) -> Option<(ba_blend::Value<'a>,ba_blend::Value<'a>)> {
    let file = e.document();
    let explicit = t.member("screen").and_then(|h| e.value(h).ok());
    let screen = explicit.or_else(|| {
        file.ids("SR").find(|s| t.area.is_some_and(|a| s.list("areabase").any(|v| v.old()==a.old())))
    }).or_else(|| file.ids("WM").find_map(|wm| {
        let window = wm.follow("winactive").or_else(|| wm.list("windows").next())?;
        window.follow("workspace_hook")?.follow("act_layout")?.follow("screen")
    })).or_else(|| file.ids("SR").find(|s| s.list("areabase").any(|v| v.int("spacetype")==1)))?;
    let mut area=None;
    let mut max=0;
    for candidate in screen.list("areabase").filter(|a|a.int("spacetype")==1) {
        let size=candidate.int("winx")*candidate.int("winy");
        if size>max {max=size;area=Some(candidate);}
    }
    let area=area?;
    Some((area.follow("spacedata.first")?,area.list("regionbase").find(|r|r.int("regiontype")==0)?))
}

fn import_paths(k: &Kw) -> Rna<Vec<PathBuf>> {
    let filepath = operator_string(k,"filepath","")?;
    let directory = operator_string(k,"directory","")?;
    let mut paths = Vec::new();
    if k.contains_key("directory") && let Some(files) = k.get("files") {
        for f in files.as_array().ok_or_else(|| ShimError::rna_type("files must be a collection"))? {
            let name = f.get("name").and_then(Value::as_str).ok_or_else(|| ShimError::rna_type("file name must be a string"))?;
            if name.as_bytes().contains(&0) { return Err(ShimError::value("file name contains NUL")); }
            let path = Path::new(directory).join(name);
            if !paths.contains(&path) { paths.push(path); }
        }
    }
    let path = PathBuf::from(filepath);
    if !filepath.is_empty() && !paths.contains(&path) { paths.push(path); }
    Ok(paths)
}

pub(super) fn import(run: &mut Run<'_>,k: &Kw,t: &Targets,reports: &mut Reports) -> Rna<&'static str> {
    if t.invoked() {
        return Ok(if k.contains_key("filepath")||k.contains_key("directory") {"INTERFACE"}else{"RUNNING_MODAL"});
    }
    if !k.contains_key("filepath") {
        return Err(ShimError::value("No filepath given"));
    }
    if biggest_view(run.engine,t).is_none() {
        reports.push("Unable to find valid 3D View area".into());return Ok(CANCELLED);
    }
    let paths=import_paths(k)?;
    let scene = run.engine.value(t.scene(run.engine)?)?;
    let cursor = scene.floats::<3>("cursor.location");
    let frame = scene.int("r.cfra") as i32;
    let unit = if operator_bool(k,"use_scene_unit",false)? && scene.int("unit.system") != 0 {
        scene.float("unit.scale_length") as f32
    } else { 1. };
    let scale = match k.get("scale") {
        None => 10.,
        Some(n) => n.as_f64().filter(|x| x.is_finite()).ok_or_else(|| ShimError::rna_type("scale must be a finite number"))?.clamp(0.000001,1000000.) as f32,
    } * 0.001 / unit;
    let recenter = operator_bool(k,"recenter_bounds",true)?;
    for path in paths {
        let text = path.to_str().ok_or_else(|| ShimError::value("invalid SVG path"))?;
        let text=crate::expand_path(text,&run.engine.file_path()).map_err(|err|ShimError::value(err.message))?;
        let bytes=match run.jail.read_bytes("grease_pencil_import_svg",&text,0,None,run.max_array_length,run.max_heap_bytes) {
            Ok(data)=>data,
            Err(err) if err.code==ba_protocol::ErrorCode::NotFound=>{
                reports.push(format!("Unable to import '{}'",path.display()));
                continue;
            }
            Err(err)=>return Err(ShimError::value(err.message)),
        };
        let svg=match parse_svg(bytes) {
            Ok(svg)=>svg,
            Err(_)=>{
                reports.push(format!("Unable to import '{}'",path.display()));
                continue;
            }
        };
        if svg.has_fill_gradient { reports.push("SVG has gradients, Grease Pencil color will be approximated".into()); }
        let name = path.file_name().and_then(|s| s.to_str()).ok_or_else(|| ShimError::value("missing SVG file name"))?;
        import_one(run.engine,svg,name,cursor,frame,scale,recenter)?;
    }
    Ok(FINISHED)
}

fn extend_bounds(c: &SvgContour, min: &mut Vec2, max: &mut Vec2) {
    let mut include = |p: Vec2| { *min = min.min(p); *max = max.max(p); };
    let n = c.points.len();
    for (i,&[center,_,right]) in c.points.iter().enumerate() {
        let a = Vec2::from_array(center);
        include(a);
        if i+1==n && !c.closed { break; }
        let [end,left,_] = c.points[(i+1)%n];
        let [b,c,d] = [right,left,end].map(Vec2::from_array);
        for k in 1..12 {
            let t = k as f32 / 12.;
            include(a.lerp(b,t).lerp(b.lerp(c,t),t).lerp(b.lerp(c,t).lerp(c.lerp(d,t),t),t));
        }
    }
}

fn import_one(e: &mut NativeEngine,svg: ParsedSvg,name: &str,cursor: [f32;3],frame: i32,scale: f32,recenter: bool) -> Rna<()> {
    let mut center = Vec2::ZERO;
    if recenter {
        let (mut min,mut max) = (Vec2::splat(f32::INFINITY),Vec2::splat(f32::NEG_INFINITY));
        for c in svg.shapes.iter().flat_map(|s| &s.contours) { extend_bounds(c,&mut min,&mut max); }
        if min.is_finite() { center = (min+max)*0.5; }
    }
    let data = e.create(Kind::GreasePencil,name)?;
    let collection = super::super::object_author::current_collection(e)?;
    let object = e.create_unlinked_object(name,Some(data))?;
    e.link_object(collection,object)?;
    e.set_json(object,"location",json!(cursor))?;
    e.select(&[object],Some(object))?;

    let mut prefix = 0;
    let mut last = String::from("*");
    let mut layers: Vec<Layer> = Vec::new();
    let mut layer_indices = std::collections::HashMap::new();
    let mut materials = [None;3];
    let mut num_materials = 0;
    let mut shape_idx = 0;
    for shape in svg.shapes {
        let anonymous = shape.group.is_empty();
        let mut name = if anonymous { format!("Layer_{prefix:03}") } else { shape.group };
        if last != name {
            prefix += 1;
            if anonymous {
                name = format!("Layer_{prefix:03}");
            }
            last.clone_from(&name);
        }
        let index = *layer_indices.entry(name.clone()).or_insert_with(|| {
            let n = layers.len();
            layers.push(Layer::new(name));
            n
        });
        let fill = shape.fill.is_some();
        let stroke = shape.stroke.is_some();
        let mat = match (stroke,fill) { (true,true)=>2, (false,true)=>1, _=>0 };
        let slot = match materials[mat] {
            Some(i) => i,
            None => {
                // As `BKE_gpencil_material_add`: a Grease Pencil material without a node tree.
                let m = e.create_gp_material(["Stroke","Fill","Both"][mat])?;
                let style = e.gp_ptr_get(m,"grease_pencil")?.ok_or_else(|| ShimError::missing("Grease Pencil material style"))?;
                e.gp_set(style,"color",&json!([0.,0.,0.,1.]))?;
                e.gp_set(style,"fill_color",&json!([0.5,0.5,0.5,1.]))?;
                e.gp_append_object_materials(object,data,&[m],true)?;
                materials[mat] = Some(num_materials);
                num_materials += 1;
                num_materials-1
            }
        };
        if shape.contours.is_empty() { continue; }
        shape_idx += 1;
        let layer = &mut layers[index];
        for c in shape.contours {
            let [x,y] = center.to_array();
            for triplet in &c.points {
                for (column,&[px,py]) in layer.positions.iter_mut().zip(triplet) {
                    append(column,[(px-x)*scale,0.,-(py-y)*scale]);
                }
                let color = shape.stroke.unwrap_or([0.,0.,0.,1.]);
                append(&mut layer.vertex_color,color);
                append(&mut layer.opacity,[color[3]]);
                append(&mut layer.radius,[shape.stroke_width*0.5*scale.abs()]);
            }
            layer.offsets.push(layer.offsets.last().copied().unwrap()+c.points.len());
            let color = shape.fill.unwrap_or([0.,0.,0.,1.]);
            append(&mut layer.fill_color,color);
            append(&mut layer.fill_opacity,[color[3]]);
            layer.cyclic.push(u8::from(c.closed));
            layer.material.extend_from_slice(&(slot as i32).to_le_bytes());
            layer.hide_stroke.push(u8::from(!stroke));
            layer.fill_id.extend_from_slice(&(if fill { shape_idx } else { 0i32 }).to_le_bytes());
        }
    }
    for layer in layers { layer.write(e,data,frame)?; }
    Ok(())
}

fn append<const N: usize>(dest: &mut Vec<u8>, values: [f32;N]) {
    for x in values { dest.extend_from_slice(&x.to_le_bytes()); }
}
struct Layer {
    name: String, offsets: Vec<usize>, positions: [Vec<u8>;3], vertex_color: Vec<u8>,
    opacity: Vec<u8>, radius: Vec<u8>, fill_color: Vec<u8>, fill_opacity: Vec<u8>,
    cyclic: Vec<u8>, material: Vec<u8>, hide_stroke: Vec<u8>, fill_id: Vec<u8>,
}
impl Layer {
    fn new(name: String) -> Self {
        Self { name,offsets:vec![0],positions:Default::default(),vertex_color:Vec::new(),
            opacity:Vec::new(),radius:Vec::new(),fill_color:Vec::new(),fill_opacity:Vec::new(),
            cyclic:Vec::new(),material:Vec::new(),hide_stroke:Vec::new(),fill_id:Vec::new() }
    }
    fn write(self,e: &mut NativeEngine,id: Handle,frame: i32) -> Rna<()> {
        let layer = e.gp_add_node(id,&self.name,false,None,false)?;
        e.gp_edit_frame(layer,"new",frame,0,false)?;
        let d = e.gp_frame_drawing(layer,frame)?.ok_or_else(|| ShimError::missing("new Grease Pencil drawing"))?;
        if self.cyclic.is_empty() { return Ok(()); }
        let curves = self.cyclic.len();
        let points = *self.offsets.last().unwrap();
        let [pos,l,r] = self.positions;
        let p = |n,t,data| (n,AttrType(t),0,points,data);
        let c = |n,t,data| (n,AttrType(t),4,curves,data);
        let mut columns = vec![p("position",7,pos),p("handle_left",7,l),p("handle_right",7,r),
            p("handle_type_left",1,vec![0;points]),p("handle_type_right",1,vec![0;points]),
            p("vertex_color",10,self.vertex_color),p("opacity",5,self.opacity),p("radius",5,self.radius),
            c("curve_type",1,vec![2;curves]),c("cyclic",0,self.cyclic),c("material_index",3,self.material),
            c("fill_color",10,self.fill_color),c("fill_opacity",5,self.fill_opacity)];
        if self.hide_stroke.contains(&1) { columns.push(c("hide_stroke",0,self.hide_stroke)); }
        if self.fill_id.iter().any(|&n| n != 0) { columns.push(c("fill_id",3,self.fill_id)); }
        e.gp_init_drawing_columns(d,&self.offsets,&columns)
    }
}
