use super::*;
use crate::native_physics_bake_ops::{Host, fluid::manta::{self, ALL, DATA, GUIDE, MESH, NOISE, PARTS}};
use crate::native_script_ops::{CancelCheck, FileTracking, fs::Jail};
use ba_core::dom::session_jobs::{JobControl,JobPoll,SessionJob};
use std::{collections::HashMap, fs, path::{Path,PathBuf}, sync::{Arc,LazyLock,Mutex,mpsc}};

pub(super) const OPS: &[Op] = &[];
pub(super) const RUN_OPS: &[RunOp] = &[
    RunOp::new("fluid.bake_all", &[], editable, bake::<ALL>),
    RunOp::new("fluid.bake_data", &[], editable, bake::<DATA>),
    RunOp::new("fluid.bake_guides", &[], editable, bake::<GUIDE>),
    RunOp::new("fluid.bake_mesh", &[], editable, bake::<MESH>),
    RunOp::new("fluid.bake_noise", &[], editable, bake::<NOISE>),
    RunOp::new("fluid.bake_particles", &[], editable, bake::<PARTS>),
    RunOp::new("fluid.free_all", &[], editable, free::<ALL,true>),
    RunOp::new("fluid.free_data", &[], editable, free::<{DATA|NOISE|MESH|PARTS},false>),
    RunOp::new("fluid.free_guides", &[], editable, free::<ALL,false>),
    RunOp::new("fluid.free_mesh", &[], editable, free::<MESH,false>),
    RunOp::new("fluid.free_noise", &[], editable, free::<NOISE,false>),
    RunOp::new("fluid.free_particles", &[], editable, free::<PARTS,false>),
    RunOp::new("fluid.pause_bake", &[], editable, pause),
    RunOp::new("fluid.preset_add", &["name","remove_name","remove_active"], any_context, preset),
];

fn any_context(_: &NativeEngine,_: &Targets,_: &str)->bool {true}

fn editable(e:&NativeEngine,t:&Targets,_:&str)->bool {
    t.active(e).and_then(|h|e.value(h).ok()).is_some_and(|v|v.ptr("id.lib")==0 && (v.int("visibility_flag")&1==0 || v.int("mode")&1!=0))
}

fn domain(run:&Run<'_>,t:&Targets)->Rna<(Handle,Handle)> {
    let object=t.active(run.engine).ok_or_else(||ShimError::value("No Fluid modifier found"))?;
    Ok((object,run.engine.fluid_cache_settings(object)?))
}

struct ScriptHost<'a> {
    jail:&'a Jail,
    tracker:&'a mut dyn FileTracking,
    keys:HashMap<PathBuf,PathBuf>,
    cancel:Option<&'a CancelCheck>,
}
fn resolve(jail:&Jail,path:&Path,write:bool)->Result<PathBuf,CommandError> {
    let raw=path.to_str().ok_or_else(||CommandError::new(ErrorCode::ValidationError,"Invalid fluid cache path"))?;
    if write {jail.output("fluid cache",raw)}
    else {jail.resolve("read",raw,false).map_err(|e|CommandError::new(ErrorCode::ValidationError,e))}
}
impl Host for ScriptHost<'_> {
    fn resolve(&self,path:&Path,write:bool)->Result<PathBuf,CommandError> {
        resolve(self.jail,path,write)
    }
    fn before_write(&mut self,path:&Path)->Result<(),CommandError> {
        if let Some(key)=self.tracker.before_write(path)? {self.keys.insert(path.into(),key);}
        Ok(())
    }
    fn after_write(&mut self,path:&Path) {
        if let Some(key)=self.keys.remove(path){self.tracker.after_write(&key);}
    }
    fn cancelled(&self)->bool {self.cancel.is_some_and(|c|c())}
}

pub(in crate::native_script_ops) fn replay_at_frame(run:&mut Run<'_>,previous:i32) {
    if run.policy.confined() || run.policy.rollback || run.policy.root.is_none() || current_bake(run.engine).is_some() {return;}
    let mut host=ScriptHost{jail:&run.jail,tracker:run.commands.files(),keys:HashMap::new(),cancel:run.cancel.as_ref()};
    if let Err(error)=manta::replay_timeline(run.engine,&mut host,previous) {
        run.warnings.push(error.message);
    }
}

fn bake_operator(layers:u8)->&'static str {
    match layers {
        ALL=>"fluid.bake_all",DATA=>"fluid.bake_data",GUIDE=>"fluid.bake_guides",
        MESH=>"fluid.bake_mesh",NOISE=>"fluid.bake_noise",PARTS=>"fluid.bake_particles",
        _=>unreachable!("fluid bake operator uses one of the registered stages"),
    }
}

fn current_bake(engine:&NativeEngine)->Option<u64> {
    engine.session_jobs().find(|job|job.operator.starts_with("fluid.bake_")).map(|job|job.id)
}

struct WorkerHost { jail:Arc<Jail>, control:Arc<JobControl> }
impl Host for WorkerHost {
    fn resolve(&self,path:&Path,write:bool)->Result<PathBuf,CommandError> {
        resolve(&self.jail,path,write)
    }
    fn cancelled(&self)->bool {self.control.cancelled()}
}

struct FluidBakeJob {
    domain:Handle,
    layers:u8,
    directory:PathBuf,
    frames:[i64;2],
    result:mpsc::Receiver<Rna<manta::BakeOutcome>>,
}
impl SessionJob for FluidBakeJob {
    fn poll(&mut self,engine:&mut NativeEngine)->Rna<JobPoll> {
        match self.result.try_recv() {
            Ok(result)=>{
                let Ok(domain)=engine.value(self.domain) else{return Ok(JobPoll::Finished);};
                let current=manta::directory(engine,self.domain).map_err(ShimError::value)?;
                let frames=[domain.int("cache_frame_start"),domain.int("cache_frame_end")];
                if current!=self.directory || self.frames!=frames {
                    engine.fluid_cache_set_baking(self.domain,self.layers,false)?;
                    return Err(ShimError::value("Fluid bake finished, but the domain cache destination or frame range changed"));
                }
                match result {
                    Ok(result)=>result.apply(engine,self.domain,self.layers,None).map_err(ShimError::value)?,
                    Err(e)=>{
                        engine.fluid_cache_set_baking(self.domain,self.layers,false)?;
                        return Err(e);
                    }
                }
                Ok(JobPoll::Finished)
            }
            Err(mpsc::TryRecvError::Empty)=>Ok(JobPoll::Running),
            Err(mpsc::TryRecvError::Disconnected)=>{
                if engine.value(self.domain).is_ok() {engine.fluid_cache_set_baking(self.domain,self.layers,false)?;}
                Err(ShimError::value("Fluid bake worker stopped without a result"))
            }
        }
    }
}

fn bake<const L:u8>(run:&mut Run<'_>,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    let (object,domain)=domain(run,t)?;
    if current_bake(run.engine).is_some() {return Err(ShimError::value("Pending bake jobs found"));}
    if t.invoked() && run.engine.screen_editor_attached() {
        let path=PathBuf::from(run.engine.file_path());
        let directory=manta::directory(run.engine,domain).map_err(ShimError::value)?;
        resolve(&run.jail,&directory,true).map_err(ShimError::value)?;
        let d=run.engine.value(domain)?;
        let frames=[d.int("cache_frame_start"),d.int("cache_frame_end")];
        let name=run.engine.value(object)?.id_name().to_owned();
        let bytes=run.engine.file_save_exact_bytes(&path)?;
        run.engine.fluid_cache_set_baking(domain,L,true)?;
        let control=Arc::new(JobControl::default());
        let mut host=WorkerHost{jail:run.jail.clone(),control:Arc::clone(&control)};
        let worker_control=Arc::clone(&control);
        let (tx,result)=mpsc::sync_channel(1);
        std::thread::Builder::new().name("fluid-bake".into()).spawn(move|| {
            let result=(|| {
                let mut engine=NativeEngine::from_bytes_at(&bytes,path,false)?;
                drop(bytes);
                let object=engine.find(Kind::Object,&name)?;
                let domain=engine.fluid_cache_settings(object)?;
                manta::bake_progress(&mut engine,&mut host,object,domain,L,None,true,|p|worker_control.set_progress(p))
                    .map_err(ShimError::value)
            })();
            let _=tx.send(result);
        }).map_err(ShimError::value)?;
        run.engine.session_job_start(bake_operator(L),control,Box::new(FluidBakeJob{domain,layers:L,directory,frames,result}));
        return Ok("RUNNING_MODAL");
    }
    let mut host=ScriptHost{jail:&run.jail,tracker:run.commands.files(),keys:HashMap::new(),cancel:run.cancel.as_ref()};
    manta::bake_domain(run.engine,&mut host,object,domain,L,None,true).map_err(ShimError::value)?;
    Ok("FINISHED")
}

fn free<const L:u8,const INVOKE:bool>(run:&mut Run<'_>,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    let (_,domain)=domain(run,t)?;
    if current_bake(run.engine).is_some() {return Err(ShimError::value("Pending bake jobs found"));}
    let mut host=ScriptHost{jail:&run.jail,tracker:run.commands.files(),keys:HashMap::new(),cancel:None};
    manta::free(run.engine,&mut host,domain,L).map_err(ShimError::value)?;
    Ok(if INVOKE && t.invoked() {"RUNNING_MODAL"}else{"FINISHED"})
}

fn pause(run:&mut Run<'_>,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    domain(run,t).map_err(|e|ShimError::value(format!("Bake free failed: {}",e.message.to_lowercase())))?;
    if let Some(id)=current_bake(run.engine) {run.engine.session_job_cancel(id);}
    Ok("FINISHED")
}

static PRESET_ACTIVE: LazyLock<Mutex<HashMap<PathBuf,String>>> = LazyLock::new(||Mutex::new(HashMap::new()));

fn preset(run:&mut Run<'_>,kw:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    use super::data_blocks::{operator_bool,operator_string};
    let name=operator_string(kw,"name","")?;
    let remove_name=operator_bool(kw,"remove_name",false)?;
    let remove_active=operator_bool(kw,"remove_active",false)?;
    let remove=remove_name||remove_active;
    if t.invoked() && !remove {
        use ba_core::dom::screen_session::{ScreenEditorOptions,ScreenEditorRequest,ScreenEditorRequestKind};
        let (object,_)=domain(run,t)?;
        if !run.engine.request_screen_editor(ScreenEditorRequest {
            kind:ScreenEditorRequestKind::FluidPreset,
            name:"fluid.preset_add".into(),position:None,area:t.area,
            options:ScreenEditorOptions::FluidPreset{object,name:name.to_owned()},
        }) {
            return Err(ShimError::unsupported("A fluid preset dialog requires Studio; call fluid.preset_add with a name to save directly"));
        }
        return Ok("RUNNING_MODAL");
    }
    if name.trim().is_empty() && !remove {return Ok("FINISHED");}
    if remove_name && name.trim().is_empty() && !remove_active {return Ok("CANCELLED");}
    let root=match run.jail.output("fluid preset","presets/fluid") {
        Ok(root)=>root,
        Err(_) if remove=>return Ok("CANCELLED"),
        Err(e)=>return Err(ShimError::value(e)),
    };
    let normalized=if remove_active {
        let Some(name)=PRESET_ACTIVE.lock().unwrap_or_else(|e|e.into_inner()).get(&root).cloned() else{return Ok("CANCELLED");};
        name
    }else{
        let mut filename = String::with_capacity(name.len());
        for c in name.trim().chars() {
            match c {
                ':' => filename.push_str("_colon_"),
                '+' => filename.push_str("_plus_"),
                '/' => filename.push_str("_slash_"),
                ' ' | '!' | '@' | '#' | '$' | '%' | '^' | '&' | '*' | '(' | ')' | '{' | '}'
                | '"' | ';' | '\'' | '[' | ']' | '<' | '>' | ',' | '.' | '\\' | '?' => filename.push('_'),
                _ => filename.push(c),
            }
        }
        filename.trim_matches('_').to_owned()
    };
    if normalized.is_empty(){return Ok("CANCELLED");}
    let path=run.jail.destination("fluid preset",&root.join(format!("{normalized}.py")).to_string_lossy()).map_err(ShimError::value)?;
    let contents=if remove {
        if !path.is_file() {return Ok("CANCELLED");}
        None
    } else {
        if path.exists(){return Ok("CANCELLED");}
        let (_,domain)=domain(run,t)?;
        let d=run.engine.value(domain)?;
        Some(format!("import bpy\nfluid = bpy.context.fluid\n\nfluid.domain_settings.viscosity_base = {:?}\nfluid.domain_settings.viscosity_exponent = {}\n",d.float("viscosity_base"),d.int("viscosity_exponent")))
    };
    let tracker=run.commands.files();
    let key=tracker.before_write(&path).map_err(ShimError::value)?;
    let result=if let Some(contents)=contents {
        fs::create_dir_all(&root).and_then(|()|fs::write(&path,contents))
    } else {fs::remove_file(&path)};
    if let Some(key)=key {tracker.after_write(&key);}
    result.map_err(ShimError::value)?;
    let mut active=PRESET_ACTIVE.lock().unwrap_or_else(|e|e.into_inner());
    if remove {active.remove(&root);} else {active.insert(root,normalized);}
    Ok("FINISHED")
}
