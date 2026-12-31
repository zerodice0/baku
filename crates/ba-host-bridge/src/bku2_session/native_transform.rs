use ba_commands::native_script_ops::{InteractiveStroke,InteractiveTransform,StrokeBegin,StrokeContext,StrokePreview,
    StrokeSample,StrokeViewport,TransformContext,TransformInput,TransformPreview,TransformRay};
use ba_core::dom::{Handle,Kind,NativeEngine};
use ba_ui_rpc::bku2::transform::{Context,Kind as Mode,Ray,Request,Result as Response,StrokeDelta,StrokePoint};
use serde_json::{Map,Value,json};

pub(crate) struct Gesture {base_rev:u64,edit:Edit}

enum Edit {
    Transform(Mode,InteractiveTransform),
    Stroke(InteractiveStroke),
}

impl Edit {
    fn cancel(self,engine:&mut NativeEngine) {
        match self {
            Self::Transform(_,transform)=>{transform.cancel();}
            Self::Stroke(stroke)=>stroke.cancel(engine),
        }
    }
}

fn ray(value:Ray)->TransformRay {TransformRay{origin:value.origin,direction:value.direction}}
pub(super) fn modal_clock()->Option<std::time::Instant> {
    static ENABLED:std::sync::LazyLock<bool>=std::sync::LazyLock::new(||std::env::var_os("BAKU_TRACE_MODAL").is_some());
    (*ENABLED).then(std::time::Instant::now)
}
pub(super) fn record_time(phase:&str,start:Option<std::time::Instant>) {
    if let Some(start)=start { eprintln!("BAKU_MODAL {phase} {}",start.elapsed().as_micros()); }
}
fn timed<T>(phase:&str,run:impl FnOnce()->T)->T {
    let start=modal_clock();
    let result=run();
    record_time(phase,start);
    result
}
fn preview(value:&TransformPreview)->Result<Vec<u8>,String> {
    timed("encode",||Response::encode_preview(value.matrix,&value.header,&value.mesh_positions))
        .map_err(|error|error.to_string())
}

fn update(transform:&mut InteractiveTransform,input:TransformInput)->Result<Vec<u8>,String> {
    let start=modal_clock();
    let value=transform.update(input);
    record_time("update",start);
    preview(value.map_err(|error|error.to_string())?)
}

fn stroke_point(point:StrokePoint,is_start:bool)->StrokeSample {
    StrokeSample {center:[0.;3],mouse:point.mouse,mouse_event:point.mouse,pressure:point.pressure,size:0.,
        time:point.time,pen_flip:false,is_start,tilt:point.tilt}
}

fn stroke_preview(view:StrokePreview<'_>)->Response {
    Response::Stroke(StrokeDelta {object:view.object.old(),
        positions:view.vertices.iter().copied().zip(view.positions.iter().copied()).collect(),
        colors:view.colors.to_vec(),masks:view.masks.iter().map(|&(v,mask)|(v,[mask])).collect()})
}

fn members(engine:&NativeEngine,context:Context,initial_ray:Option<Ray>,needs_object:bool)->Result<TransformContext,String> {
    let lookup=|owner:Handle,field:&str,uid:u64|engine.collection_items(owner,field).ok()?
        .into_iter().find(|h|h.token()==uid);
    let window=if let Some(id)=context.window {
        engine.items(Kind::WindowManager).into_iter().find_map(|manager|lookup(manager,"windows",id))
    } else {engine.screen_window()}.ok_or("The transform window no longer exists")?;
    let screen=engine.screen_active(Some(window)).ok_or("The transform window has no screen")?;
    let area=lookup(screen,"areas",context.area).ok_or("The transform area no longer exists")?;
    let region=lookup(area,"regions",context.region).ok_or("The transform region no longer exists")?;
    let window_record=engine.value(window).map_err(|e|e.to_string())?;
    let scene=engine.ptr(window,"scene").map_err(|e|e.to_string())?.ok_or("The transform window has no scene")?;
    let view_layer_name=window_record.string("view_layer_name");
    let layer=engine.collection_items(scene,"view_layers").map_err(|e|e.to_string())?.into_iter()
        .find(|layer|engine.value(*layer).is_ok_and(|record|record.string("name")==view_layer_name))
        .ok_or("The transform window has no view layer")?;
    let active_object=engine.view_layer_active_object(layer).map_err(|e|e.to_string())?;
    if needs_object && active_object.is_none()
        && engine.value(area).is_ok_and(|area| area.int("spacetype")==1)
    {return Err("There is no active object to transform".into());}
    let selected_objects=Some(engine.apidata_context_objects(layer,"selected_editable_objects").map_err(|e|e.to_string())?);
    Ok(TransformContext{area:Some(area),region:Some(region),scene:Some(scene),active_object,selected_objects,initial_ray:initial_ray.map(ray)})
}

fn encode(response:Response)->Result<Vec<u8>,String> {response.encode().map_err(|error|error.to_string())}
pub(super) fn execute(current:&mut Option<Gesture>,request:Request,engine:&mut NativeEngine,revision:u64)->Result<Vec<u8>,String> {
    if let Request::Cancel=request {
        if let Some(gesture)=current.take(){gesture.edit.cancel(engine);}
        return encode(Response::Cancelled);
    }
    if let Request::StrokeBegin{context,operator,view,invert,point}=request {
        if let Some(gesture)=current.take(){gesture.edit.cancel(engine);}
        if operator!="sculpt.brush_stroke" {return encode(Response::StrokeUnavailable {topology:false});}
        let TransformContext{area,region,scene,active_object,selected_objects,..}=members(engine,context,None,true)?;
        let object=engine.value(active_object.ok_or("No active sculpt object")?).map_err(|e|e.to_string())?;
        // The replacement table addresses the visible slab's rows. The sculpt cage retains
        // authored indices; evaluated modifiers may insert, remove or reorder those indices.
        if object.ptr("modifiers.first")!=0 || object.follow("data").is_some_and(|data|data.ptr("key")!=0) {
            return encode(Response::StrokeUnavailable {topology:true});
        }
        let viewport=Some(StrokeViewport {view:view.view,window:view.projection,size:view.size});
        let mut kwargs=Map::new();
        kwargs.insert("mode".into(),json!(if invert {"INVERT"} else {"NORMAL"}));
        let context=StrokeContext {area,region,scene,active_object,selected_objects,viewport,kwargs};
        return match InteractiveStroke::begin(engine,context,&operator,stroke_point(point,true)).map_err(|e|e.to_string())? {
            StrokeBegin::Preview(mut stroke)=>{
                let preview=match stroke.update(engine,&[]).map(stroke_preview) {
                    Ok(preview)=>preview,
                    Err(error)=>{stroke.cancel(engine);return Err(error.to_string());}
                };
                *current=Some(Gesture {base_rev:revision,edit:Edit::Stroke(stroke)});
                encode(preview)
            }
            StrokeBegin::TopologyPatch=>encode(Response::StrokeUnavailable {topology:true}),
            StrokeBegin::Unavailable=>encode(Response::StrokeUnavailable {topology:false}),
        };
    }
    if current.as_ref().is_some_and(|gesture|gesture.base_rev!=revision){
        current.take().unwrap().edit.cancel(engine);
        return Err("The scene changed during the gesture".into());
    }
    if let Request::Begin{context,kind,ray:initial_ray,constraint,orientation,correct_uv}=request {
        if let Some(gesture)=current.take(){gesture.edit.cancel(engine);}
        // Time editors move keys and strips whether or not an object is active.
        let context=timed("context",||members(engine,context,Some(initial_ray),kind.time_mode().is_none()))?;
        let mut kwargs=Map::new();
        if let Some(mode)=kind.time_mode() {
            kwargs.insert("mode".to_owned(),json!(mode));
        } else if matches!(kind,Mode::EdgeSlide|Mode::VertexSlide) {
            kwargs.insert("correct_uv".to_owned(),json!(correct_uv));
        } else {
            if constraint.contains(&true){kwargs.insert("constraint_axis".to_owned(),json!(constraint));}
            if let Some(orientation)=orientation {kwargs.insert("orient_type".to_owned(),Value::String(orientation));}
        }
        let transform=timed("begin",||InteractiveTransform::begin(engine,kind.operator(),context,kwargs))
            .map_err(|e|e.to_string())?;
        return match transform {
            Some(transform)=>{
                let result=preview(transform.state())?;
                *current=Some(Gesture{base_rev:revision,edit:Edit::Transform(kind,transform)});
                Ok(result)
            }
            None=>encode(Response::Cancelled),
        };
    }
    if let Request::Commit=request {
        let gesture=current.take().ok_or("No active gesture")?;
        let status=match gesture.edit {
            Edit::Transform(_,transform)=>timed("confirm",||transform.commit(engine)),
            Edit::Stroke(stroke)=>stroke.commit(engine),
        }.map_err(|e|e.to_string())?;
        return encode(if status=="FINISHED"{Response::Finished}else{Response::Cancelled});
    }
    let gesture=current.as_mut().ok_or("No active gesture")?;
    match (&mut gesture.edit,request) {
        (Edit::Stroke(stroke),Request::StrokeSamples(points))=>{
            let samples=points.into_iter().map(|point|stroke_point(point,false)).collect::<Vec<_>>();
            let result=stroke.update(engine,&samples).map(stroke_preview);
            if result.is_err() {current.take().unwrap().edit.cancel(engine);}
            result.map_err(|error|error.to_string()).and_then(encode)
        }
        (Edit::Transform(_,transform),Request::Ray(input,precision))=>{
            transform.set_precision(precision);
            update(transform,TransformInput::CursorRay(ray(input)))
        }
        (Edit::Transform(kind,transform),Request::Values(values))=>{
            let value=match kind {
                Mode::Rotate|Mode::EdgeSlide|Mode::VertexSlide|Mode::TimeTranslate|Mode::TimeScale|Mode::TimeExtend|Mode::TimeSlide=>json!(values[0]),
                Mode::Trackball=>json!(values[..2]),_=>json!(values),
            };
            update(transform,TransformInput::Values(value))
        }
        _=>Err("The update does not match the active gesture".into()),
    }
}
