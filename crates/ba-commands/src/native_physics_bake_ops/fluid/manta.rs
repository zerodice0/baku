use super::{Host, NativeContext, PhysicsRequest, scene};
use crate::native_physics_bake_ops::{bake_maps::Staging,xform};
use ba_core::dom::{Handle, NativeEngine, eval::fluid_cache::{FluidPhysicsInputs,PAUSE_FIELDS}};
use ba_fluid_gpu::vdb_writer::{DenseGrid,VdbCompression,VdbOptions,write_dense_vdb};
use ba_manta::{Behavior, MeshBuilder, MeshSettings, Mode, NoiseBuilder, Particle, RasterMesh, SecondaryBuilder, SecondarySettings, Settings, Solver, Source, cache::{self, Configuration, GridData, frame_path, vdb::{Archive, PointCache, append_particles}}};
use ba_protocol::{CommandError, ErrorCode};
use glam::{Mat4, Vec3};
use rayon::prelude::*;
use serde_json::{Value,json};
use std::{borrow::Cow, collections::HashSet, fs, path::{Path,PathBuf}, sync::Mutex};

type Result<T,E=CommandError> = std::result::Result<T,E>;
pub(crate) const DATA:u8=1;
pub(crate) const NOISE:u8=2;
pub(crate) const MESH:u8=4;
pub(crate) const PARTS:u8=8;
pub(crate) const GUIDE:u8=16;
pub(crate) const ALL:u8=31;
const DIRS:[(&str,u8);6]=[("config",DATA),("data",DATA),("noise",NOISE),("mesh",MESH),("particles",PARTS),("guiding",GUIDE)];
const SCRIPT_NAMES:[&str;2]=["smoke_script.py","liquid_script.py"];

#[path="manta_script.rs"]
mod manta_script;

fn state(msg:impl ToString)->CommandError {CommandError::new(ErrorCode::InvalidState,msg.to_string())}
fn io(path:&Path,error:impl std::fmt::Display)->CommandError { state(format!("Fluid cache '{}': {error}",path.display())) }
static CACHE_WRITERS:std::sync::LazyLock<Mutex<HashSet<PathBuf>>>=std::sync::LazyLock::new(||Mutex::new(HashSet::new()));
struct CacheWriter(PathBuf);
impl CacheWriter {
    fn lock(path:&Path)->Result<Self> {
        if !CACHE_WRITERS.lock().unwrap_or_else(|e|e.into_inner()).insert(path.into()) {
            return Err(state("Fluid cache already has a writer"));
        }
        Ok(Self(path.into()))
    }
}
impl Drop for CacheWriter {
    fn drop(&mut self) {CACHE_WRITERS.lock().unwrap_or_else(|e|e.into_inner()).remove(&self.0);}
}

pub(crate) fn directory(engine:&NativeEngine,domain:Handle)->Result<PathBuf> {
    let val=engine.value(domain).map_err(|e|e.command_error())?;
    let raw=val.string("cache_directory");
    if raw.is_empty() {return Ok(PathBuf::from("cache_fluid"));}
    Ok(PathBuf::from(super::expand_path(raw,&engine.file_path())?))
}

struct FrameFiles<'a> {
    host:&'a mut dyn Host,
    staging:Staging,
    destinations:Vec<PathBuf>,
}

impl<'a> FrameFiles<'a> {
    fn new(host:&'a mut dyn Host,root:&Path)->Result<Self> {
        let staging=Staging::new(host,root).map_err(state)?;
        Ok(Self{host,staging,destinations:Vec::new()})
    }

    fn reserve(&mut self,path:&Path,overwrite:bool)->Result<(PathBuf,PathBuf)> {
        let path=self.host.resolve(path,true)?;
        if !overwrite && path.exists() {return Err(state(format!("Fluid cache '{}' already exists",path.display())));}
        if self.destinations.iter().any(|p|p.file_name()==path.file_name()) {
            return Err(state(format!("Conflicting fluid cache destination '{}'",path.display())));
        }
        let staged=self.staging.file(&path);
        self.destinations.push(path.clone());
        Ok((path,staged))
    }

    fn write(&mut self,path:&Path,overwrite:bool,body:impl FnOnce(&Path)->std::io::Result<()>)->Result<()> {
        let (path,staged)=self.reserve(path,overwrite)?;
        body(&staged).map_err(|e|io(&path,e))
    }

    fn columns<'b>(&mut self,root:&Path,layer:&str,frame:i32,dims:[usize;3],ext:&str,
        channels:impl IntoIterator<Item=(&'b str,GridData<'b>)>,overwrite:bool)->Result<()> {
        let jobs=channels.into_iter().map(|(name,data)|{
            let (path,staged)=self.reserve(&frame_path(root,layer,name,frame,ext),overwrite)?;
            Ok((path,staged,data))
        }).collect::<Result<Vec<_>>>()?;
        let write=|(path,staged,data):(PathBuf,PathBuf,GridData<'_>)|data.write(&staged,dims).map_err(|e|io(&path,e));
        // Only staging files are written here; the caller publishes the whole
        // frame after every column and the remaining layers have completed.
        if jobs.len()>1 && dims.into_iter().product::<usize>()>=65_536 {
            jobs.into_par_iter().map(write).find_first(Result::is_err).unwrap_or(Ok(()))
        }else{
            jobs.into_iter().try_for_each(write)
        }
    }

    fn publish(self)->Result<()> {
        let Self{host,staging,mut destinations}=self;
        // The configuration is the playback frame's entry point: publish it last.
        destinations.sort_by_key(|p|p.file_name().is_some_and(|name|name.as_encoded_bytes().starts_with(b"config_")));
        for path in &destinations {
            fs::create_dir_all(path.parent().ok_or_else(||state("Invalid fluid cache destination"))?).map_err(|e|io(path,e))?;
            if host.resolve(path,true)?!=*path {return Err(state(format!("Fluid cache destination '{}' moved",path.display())));}
        }
        for (i,path) in destinations.iter().enumerate() {
            if let Err(error)=host.before_write(path) {
                for staged in &destinations[..i] {host.after_write(staged);}
                return Err(error);
            }
        }
        let result=staging.publish(&destinations).map_err(state);
        for path in &destinations {host.after_write(path);}
        result
    }
}

pub(crate) fn free(engine:&mut NativeEngine,host:&mut dyn Host,domain:Handle,layers:u8)->Result<()> {
    let root=host.resolve(&directory(engine,domain)?,true)?;
    let _writer=CacheWriter::lock(&root)?;
    for (folder,bit) in DIRS {
        if layers&bit==0 {continue;}
        let dir=host.resolve(&root.join(folder),true)?;
        let entries=match fs::read_dir(&dir) {Ok(e)=>e,Err(e) if e.kind()==std::io::ErrorKind::NotFound=>continue,Err(e)=>return Err(io(&dir,e))};
        for entry in entries {
            let entry=entry.map_err(|e|io(&dir,e))?;
            if !entry.file_type().map_err(|e|io(&entry.path(),e))?.is_file() {continue;}
            let name=entry.file_name();
            let Some(name)=name.to_str() else {continue;};
            let Some((stem,extension))=name.split_once('.') else {continue;};
            if !matches!(extension,"uni"|"vdb"|"bobj.gz"|"obj"|"raw") {continue;}
            if !stem.rsplit_once('_').is_some_and(|(_,f)|f.len()>=4 && f.parse::<i32>().is_ok()) {continue;}
            let path=host.resolve(&entry.path(),true)?;
            host.before_write(&path)?;
            let result=fs::remove_file(&path);
            host.after_write(&path);
            result.map_err(|e|io(&path,e))?;
        }
    }
    if layers&DATA!=0 {
        for name in SCRIPT_NAMES {
            let path=host.resolve(&root.join("script").join(name),true)?;
            if !path.is_file() {continue;}
            host.before_write(&path)?;
            let result=fs::remove_file(&path);
            host.after_write(&path);
            result.map_err(|e|io(&path,e))?;
        }
    }
    if layers&DATA!=0 {engine.store_fluid_replay::<ReplayState>(domain,None);}
    engine.fluid_cache_set_state(domain,layers,0,true,None,None).map_err(|e|e.command_error())
}

struct Plan {
    settings:Settings,
    config:Configuration,
    flags:i64,
    world_size:f32,
    reserve:usize,
    noise_scale:usize,
    noise:[f32;3],
    mesh:MeshSettings,
    parts:i32,
    secondary:SecondarySettings,
    vdb:bool,
    vdb_options:VdbOptions,
    point_precision:cache::vdb::PointPrecision,
    layer_ext:&'static str,
    obj:bool,
    guide_parent:Option<Handle>,
    flows:Option<HashSet<Handle>>,
    effectors:Option<HashSet<Handle>>,
}

fn collection(engine:&NativeEngine,domain:Handle,member:&str)->Result<Option<HashSet<Handle>>> {
    engine.ptr(domain,member).and_then(|h|h.map(|h|engine.collection_items(h,"all_objects").map(|a|a.into_iter().collect())).transpose())
      .map_err(|e|e.command_error())
}

fn time_and_gravity(engine: &NativeEngine, domain: ba_blend::Value<'_>, res: f32, world_size: f32)
    -> Result<(f32, f32, [f32; 3])>
{
    let time_scale = domain.float("time_scale");
    let dt = 2.5 / scene::fps(engine) as f32 * time_scale;
    let active_scene = engine.active_scene().and_then(|h| engine.evaluated_value(h)).ok();
    let acceleration = if let Some(scene) = active_scene.filter(|s| s.int("physics_settings.flag") & 1 != 0) {
        scene.floats("physics_settings.gravity")
    } else {
        domain.floats("gravity")
    };
    let weight = domain.follow("effector_weights").map_or(1., |w| w.float("global_gravity"));
    let gravity = (Vec3::from_array(acceleration) * (res / (world_size * 6.25)) * weight).to_array();
    if !dt.is_finite() || dt <= 0. || !gravity.iter().all(|x| x.is_finite()) {
        return Err(state("Invalid fluid time scale or gravity"));
    }
    Ok((dt, time_scale, gravity))
}

fn sample_plan(engine:&NativeEngine,object:Handle,domain:Handle)->Result<Plan> {
    let d=engine.evaluated_value(domain).map_err(|e|e.command_error())?;
    let flags=d.int("flags");
    let modifier=engine.modifiers(object).map_err(|e|e.command_error())?.into_iter().find(|&m|engine.modifier_kind(m).ok()==Some("FLUID")).ok_or_else(||state("No Fluid modifier found"))?;
    let mesh=engine.fluid_input_mesh(object,modifier).map_err(|e|e.command_error())?;
    let matrix=xform::to_glam(scene::world_matrix(engine,object)?).as_mat4();
    let scale=Vec3::new(matrix.x_axis.truncate().length(),matrix.y_axis.truncate().length(),matrix.z_axis.truncate().length());
    let mut p0=Vec3::splat(f32::INFINITY);let mut p1=Vec3::splat(f32::NEG_INFINITY);
    for p in mesh.positions {let p=Vec3::from_array(p);p0=p0.min(p);p1=p1.max(p);}
    let world_span=(p1-p0)*scale;
    let world_size=world_span.max_element();
    if !world_span.is_finite() || world_span.min_element()<=f32::EPSILON {return Err(state("Fluid domain must have a nonzero mesh volume"));}
    let res=d.int("maxres").max(1) as f32;
    let dims=(world_span*(res/world_size)).round().to_array().map(|x|(x as usize).max(4));
    let mode=if d.int("type")==0 {Mode::Gas} else if d.int("simulation_method")==2 {Mode::Apic} else {Mode::Flip};
    let adaptive=(mode==Mode::Gas && flags&(1<<7)!=0).then(||(d.int("adapt_margin").max(0) as usize,d.float("adapt_threshold")));
    let reserve=if adaptive.is_some(){d.int("adapt_res").max(0) as usize}else{0};
    let storage=dims.map(|x|x.saturating_add(reserve.saturating_mul(2)));
    let borders=d.int("border_collisions");
    let (frame_dt, time_scale, gravity) = time_and_gravity(engine, d, res, world_size)?;
    let float=|current,legacy|if d.field(current).is_some(){d.float(current)}else{d.float(legacy)};
    let int=|current,legacy|if d.field(current).is_some(){d.int(current)}else{d.int(legacy)};
    let settings=Settings {
        dims:storage,mode,frame_dt,time_scale,gravity,closed:[4,3,2,1,6,5].map(|b|borders&(1<<b)!=0),
        delete_in_obstacle: flags & (1 << 14) != 0,
        cfl:if flags&(1<<8)!=0 {d.float("cfl_condition")}else{0.},
        substeps:if flags&(1<<8)!=0 {[d.int("timesteps_minimum").max(1) as u32,d.int("timesteps_maximum").max(1) as u32]}else{[1;2]},
        flip_ratio:d.float("flip_ratio"),particle_number:d.int("particle_number").max(1) as usize,particle_minimum:d.int("particle_minimum").max(0) as usize,particle_maximum:d.int("particle_maximum").max(0) as usize,particle_limit:d.int("sys_particle_maximum").max(0) as usize,
        particle_radius:d.float("particle_radius"),particle_randomness:d.float("particle_randomness"),
        particle_band:d.float("particle_band_width"),obstacle_distance:d.float("fractions_distance"),
        fractions:(flags&(1<<13)!=0).then(||d.float("fractions_threshold")),
        adaptive,
        viscosity:if flags&(1<<17)!=0 {d.float("viscosity_value")}else{0.},
        diffusion:if flags&(1<<15)!=0 {d.float("viscosity_base")*10f32.powf(-(d.int("viscosity_exponent") as f32))*res*res/(world_size*world_size)}else{0.},
        surface_tension:if flags&(1<<15)!=0 {d.float("surface_tension")}else{0.},
        buoyancy:[d.float("alpha")/world_size,d.float("beta")/world_size],vorticity:d.float("vorticity"),
        dissolve:(flags&(1<<2)!=0).then(||(d.int("diss_speed") as f32,flags&(1<<3)!=0)),
        combustion:[d.float("burning_rate"),d.float("flame_smoke"),d.float("flame_ignition"),d.float("flame_max_temp")],
        flame_color:d.floats("flame_smoke_color"),flame_vorticity:d.float("flame_vorticity"),
        guide_strength:if flags&(1<<10)!=0 {float("guide_alpha","guiding_alpha")}else{0.},
        guide_blur:int("guide_beta","guiding_beta").max(0) as usize,guide_factor:float("guide_vel_factor","guiding_vel_factor"),seed:9832,
    };
    let config=Configuration {active_fields:0,dims,dx:1./res,dt:0.,p0:p0.to_array(),p1:p1.to_array(),dp0:p0.to_array(),shift:[0;3],object_shift:[0.;3],matrix:matrix.to_cols_array(),base_dims:dims,min:[0;3],max:dims.map(|x|x as i32),color:[0.7;3],time_total:0.};
    let point_precision=match d.int("openvdb_data_depth") {
        1=>cache::vdb::PointPrecision::Full,
        2=>cache::vdb::PointPrecision::Mini,
        _=>cache::vdb::PointPrecision::Half,
    };
    let vdb_options=VdbOptions{half:point_precision!=cache::vdb::PointPrecision::Full,compression:match d.int("openvdb_compression"){
        1=>VdbCompression::Zip,
        2=>VdbCompression::None,
        _=>VdbCompression::Blosc,
    }};
    Ok(Plan {settings,config,flags,world_size,reserve,vdb_options,point_precision,
        noise_scale:d.int("noise_scale").max(1) as usize,noise:[d.float("noise_strength"),d.float("noise_pos_scale"),d.float("noise_time_anim")],
        mesh:MeshSettings{scale:d.int("mesh_scale").max(1) as usize,radius:d.float("mesh_particle_radius"),
            improved:(d.int("mesh_generator")==0).then(||(
                [d.int("mesh_smoothen_pos").max(0) as usize,d.int("mesh_smoothen_neg").max(0) as usize],
                [d.float("mesh_concave_lower"),d.float("mesh_concave_upper")]))},
        parts:(d.int("particle_type")&0b11110) as i32,
        secondary:SecondarySettings{
            scale:d.int("particle_scale").max(1) as usize,radius:d.int("sndparticle_potential_radius").max(1) as usize,
            lifetime:[d.float("sndparticle_l_min"),d.float("sndparticle_l_max")],
            air:[d.float("sndparticle_tau_min_ta"),d.float("sndparticle_tau_max_ta")],
            wave:[d.float("sndparticle_tau_min_wc"),d.float("sndparticle_tau_max_wc")],
            kinetic:[d.float("sndparticle_tau_min_k"),d.float("sndparticle_tau_max_k")],
            rate:[d.int("sndparticle_k_ta") as f32,d.int("sndparticle_k_wc") as f32],
            drag:d.float("sndparticle_k_d"),buoyancy:d.float("sndparticle_k_b"),push_out:d.int("sndparticle_boundary")!=0,world_voxel:world_size/res,
        },
        vdb:d.int("cache_data_format")==2,layer_ext:if d.int("cache_data_format")==4 {"raw"}else{"uni"},obj:d.int("cache_mesh_format")==8,
        guide_parent:if flags&(1<<10)!=0 && int("guide_source","guiding_source")==0 {
            engine.ptr(domain,"guiding_parent").map_err(|e|e.command_error())?
        }else{None},
        flows:collection(engine,domain,"fluid_group")?,effectors:collection(engine,domain,"effector_group")?,
    })
}

struct Input {
    object:Handle,modifier:Handle,data:Handle,flow:bool,source:Source,subframes:Source,old_transform:Option<Mat4>,
    old_shift:[i32;3],vertices:ba_blend::mesh::MeshColumn<[f32;3]>,triangles:Vec<[usize;3]>,corners:Vec<[usize;3]>,
    static_mesh:bool,cage:Option<ba_blend::mesh::Mesh>,
    local:Vec<[f32;3]>,motion:Vec<[f32;3]>,normals:Vec<[f32;3]>,weights:Vec<f32>,was_moving:bool,
    raster_params:Option<(Behavior,bool,bool,[f32;4],i32,Option<usize>,[f32;3])>,
}
fn scene_inputs(engine:&NativeEngine,domain:Handle,plan:&Plan)->Result<Vec<Input>> {
    let mut out=Vec::new();
    for (_,object) in scene::scene_objects(engine)? {
        if object==domain {continue;}
        let mut bare_mesh=engine.value(object).map_err(|e|e.command_error())?.follow("data")
            .is_some_and(|data|data.ty()=="Mesh" && data.ptr("key")==0 && data.ptr("adt")==0);
        for m in scene::modifiers(engine,object)?.into_iter().filter(|m|m.show_viewport) {
            let static_mesh=std::mem::replace(&mut bare_mesh,false);
            if m.kind!="FLUID" {continue;}
            let effector=engine.ptr(m.handle,"effector").map_err(|e|e.command_error())?;
            let flow=engine.ptr(m.handle,"flow").map_err(|e|e.command_error())?;
            let flow_type=flow.and_then(|h|engine.value(h).ok()).map(|v|v.int("type"));
            let candidate=if flow_type.is_some_and(|t|(t==4)==(plan.settings.mode!=Mode::Gas)) && plan.flows.as_ref().is_none_or(|g|g.contains(&object)) {flow.map(|h|(h,true))}
            else if plan.effectors.as_ref().is_none_or(|g|g.contains(&object)) {effector.map(|h|(h,false))}else{None};
            if let Some((data,flow))=candidate {
                out.push(Input{object,modifier:m.handle,data,flow,source:Source::new(Behavior::Geometry),subframes:Source::new(Behavior::Geometry),old_transform:None,
                    old_shift:[0;3],vertices:Default::default(),triangles:Vec::new(),corners:Vec::new(),static_mesh,cage:None,local:Vec::new(),motion:Vec::new(),normals:Vec::new(),
                    weights:Vec::new(),was_moving:false,raster_params:None});
            }
        }
    }
    Ok(out)
}

fn raster_sources(engine:&mut NativeEngine,host:&dyn Host,domain:Mat4,plan:&mut Plan,inputs:&mut[Input],active:&mut Vec<Source>,physics:&mut FluidPhysicsInputs<'_>,first:bool,elapsed:f32,dt:f32)->Result<()> {
    let frame=engine.frame();
    let origin=Vec3::from_array(plan.config.p0);
    let cell=(Vec3::from_array(plan.config.p1)-origin)/Vec3::from_array(plan.config.base_dims.map(|x|x as f32));
    // Each new frame rasterizes its first emission map from the mesh bounds;
    // the fractional origin is installed after the adaptive shift.
    let p0=if elapsed==0. {Vec3::from_array(plan.config.dp0)} else {origin};
    let to_cell=Mat4::from_translation(Vec3::splat(plan.reserve as f32))*Mat4::from_scale(cell.recip())*Mat4::from_translation(-p0)*domain.inverse();
    plan.config.active_fields&=12;
    for (slot,src) in active.drain(..).enumerate() {inputs[slot].source=src;}
    for input in inputs {
        let record=engine.evaluated_value(input.data).map_err(|e|e.command_error())?;
        let count=if first || (input.flow && record.int("behavior")==2) {1}else{record.int("subframes").clamp(0,100) as u32+1};
        let weight=(count as f32).recip();
        let frame_dt=plan.settings.frame_dt;
        let sample_dt=dt*weight;
        if count>1 {input.subframes.clear_samples();}
        for step in 1..=count {
            let partial=!first && (step<count || elapsed+dt+f32::EPSILON<frame_dt);
            let (sample_frame,subframe)=if partial {
                (frame.saturating_sub(1),((elapsed+step as f32*sample_dt)/frame_dt).clamp(0.,1.))
            } else {(frame,0.)};
            if engine.frame()!=sample_frame || engine.subframe()!=subframe {
                engine.frame_set_subframe(sample_frame,subframe).map_err(|e|e.command_error())?;
            }
            if count>1 {input.raster_params=None;}
            raster_input(engine,host,plan,input,physics,first,to_cell,sample_dt)?;
            if count>1 {input.subframes.accumulate_sample(&input.source,weight);}
        }
        if engine.frame()!=frame || engine.subframe()!=0. {
            engine.frame_set(frame).map_err(|e|e.command_error())?;
        }
        if count>1 {input.source.swap_samples(&mut input.subframes);}
        active.push(std::mem::replace(&mut input.source,Source::new(Behavior::Geometry)));
    }
    if plan.config.active_fields&2!=0 {
        plan.config.active_fields|=1;
        activate_color(&mut plan.config,plan.settings.flame_color);
    }
    Ok(())
}

fn raster_input(engine:&NativeEngine,host:&dyn Host,plan:&mut Plan,input:&mut Input,physics:&mut FluidPhysicsInputs<'_>,first:bool,to_cell:Mat4,dt:f32)->Result<()> {
        let s=&mut input.source;
        let d=engine.evaluated_value(input.data).map_err(|e|e.command_error())?;
        let f=d.int("flags");
        let transform=to_cell*xform::to_glam(scene::world_matrix(engine,input.object)?).as_mat4();
        let shell;
        let mut normal_velocity=0.;
        let motion_scale;
        let wants_velocity;
        let mut weight_group=None;
        let mut texture=None;
        let gas=plan.settings.mode==Mode::Gas;
        if input.flow {
            s.behavior=match d.int("behavior") {0=>Behavior::Inflow,1=>Behavior::Outflow,_=>Behavior::Geometry};
            let kind=d.int("type");
            s.density=if kind==2 {0.}else{d.float("density")};s.heat=d.float("temperature");s.fuel=if matches!(kind,2|3){d.float("fuel_amount")}else{0.};
            s.color=d.floats("color");
            s.absolute=f&2!=0;s.volume_density=d.float("volume_density");s.surface_distance=d.float("surface_distance");shell=f&(1<<6)!=0;
            wants_velocity=f&4!=0 && s.behavior!=Behavior::Outflow;
            motion_scale=d.float("vel_multi");
            normal_velocity=d.float("vel_normal");
            weight_group=usize::try_from(d.int("vgroup_density")-1).ok();
            let scale=(*plan.config.base_dims.iter().max().unwrap() as f32)/(2.5*plan.world_size);
            s.velocity=if wants_velocity {(Vec3::from_array(d.floats::<3>("vel_coord"))*scale).to_array()}else{[0.;3]};
            if f&4!=0 {plan.config.active_fields|=1<<6;}
            if s.behavior==Behavior::Outflow {plan.config.active_fields|=1<<7;}
            if gas {
                if s.heat!=0. {plan.config.active_fields|=1;}
                if d.float("fuel_amount")!=0. || matches!(kind,2|3) {plan.config.active_fields|=2;}
                if s.density!=0. && matches!(kind,1|3) {activate_color(&mut plan.config,s.color);}
            }
            if (s.behavior==Behavior::Inflow && f&(1<<5)==0) || (s.behavior==Behavior::Geometry && !first) {s.clear_samples();return Ok(());}
            if d.int("source")==0 {
                s.clear_samples();
                if gas && let Some(system)=engine.ptr(input.data,"psys").map_err(|e|e.command_error())?
                    && let Some(settings)=d.follow("psys").and_then(|system|system.follow("part"))
                    && matches!(settings.int("type"),0|3)
                {
                    let time=engine.frame() as f32+engine.subframe();
                    let cell=(Vec3::from_array(plan.config.p1)-Vec3::from_array(plan.config.p0))
                        /Vec3::from_array(plan.config.base_dims.map(|n|n as f32));
                    let radius=(f&16!=0).then(||d.float("particle_size")*0.5);
                    let velocity=wants_velocity && settings.int("phystype")!=0;
                    s.velocity=[0.;3];
                    let mut valid=false;
                    physics.sample_particles(system,time,|particles|{
                        let particles=particles.map(|(p,v)|(
                            to_cell.transform_point3(Vec3::from_array(p)).to_array(),
                            (to_cell.transform_vector3(Vec3::from_array(v))*cell*motion_scale).to_array(),
                        ));
                        valid=s.rasterize_particles(plan.settings.dims,particles,radius,velocity);
                    }).map_err(|e|e.command_error())?;
                    if !valid {return Err(state("Invalid particle flow grid dimensions"));}
                }
                return Ok(());
            }
            if gas && f&8!=0 && s.behavior!=Behavior::Outflow {
                texture=engine.ptr(input.data,"noise_texture").map_err(|e|e.command_error())?;
            }
        } else {
            s.behavior=if d.int("type")==1{Behavior::Guide}else{Behavior::Obstacle};
            s.surface_distance=d.float("surface_distance");
            motion_scale=if s.behavior==Behavior::Guide{d.float("vel_multi")}else{1.};
            s.velocity=[0.;3];
            wants_velocity=true;
            s.guide_mode=(if d.field("guide_mode").is_some(){d.int("guide_mode")}else{d.int("guiding_mode")}) as i32;
            shell=f&4!=0;
            if f&2==0 {s.clear_samples();return Ok(());}
            plan.config.active_fields|=if s.behavior==Behavior::Guide{1<<5}else{1<<4};
        }
        let evaluated=if input.static_mesh {
            if input.cage.is_none() {
                input.cage=Some(engine.fluid_input_mesh(input.object,input.modifier).map_err(|e|e.command_error())?);
            }
            None
        } else {Some(engine.fluid_input_mesh(input.object,input.modifier).map_err(|e|e.command_error())?)};
        let mesh=input.cage.as_ref().or(evaluated.as_ref()).expect("fluid cage was sampled");
        let moving=input.old_transform!=Some(transform) || (!input.static_mesh && mesh.positions!=input.vertices) || input.old_shift!=plan.config.shift;
        let emission=gas && matches!(s.behavior,Behavior::Geometry|Behavior::Inflow);
        let params=(s.behavior,shell,wants_velocity,[s.surface_distance,s.volume_density,motion_scale,normal_velocity],s.guide_mode,weight_group,s.velocity);
        if moving || input.was_moving || s.distance.is_empty() || input.raster_params!=Some(params) || weight_group.is_some() || texture.is_some() {
            if !input.static_mesh || input.corners.is_empty() {
                input.corners=super::corner_triangles(mesh).map_err(state)?;
                input.triangles.clear();
                input.triangles.extend(input.corners.iter().map(|t|t.map(|i|mesh.corner_verts[i] as usize)));
            }
            let corners=&input.corners;
            input.local.clear();
            input.local.extend(mesh.positions.iter().map(|p|transform.transform_point3(Vec3::from_array(*p)).to_array()));
            input.motion.resize(mesh.positions.len(),[0.;3]);
            input.motion.fill([0.;3]);
            let previous=if input.static_mesh {&mesh.positions}else{&input.vertices};
            if wants_velocity && motion_scale!=0. && moving && mesh.positions.len()==previous.len() {
                if let Some(old)=input.old_transform {
                    let offset=Vec3::from_array(std::array::from_fn(|a|(plan.config.shift[a]-input.old_shift[a]) as f32));
                    let scale=motion_scale/dt;
                    for (i,v) in input.motion.iter_mut().enumerate() {
                        let old=old.transform_point3(Vec3::from_array(previous[i]));
                        *v=((Vec3::from_array(input.local[i])-old+offset)*scale).to_array();
                    }
                }
            }
            input.normals.clear();
            if wants_velocity && normal_velocity!=0. {
                let to_normal=transform.inverse().transpose();
                input.normals.extend(mesh.normals.iter().map(|n|to_normal.transform_vector3(Vec3::from_array(*n)).normalize_or_zero().to_array()));
            }
            input.weights.clear();
            if let Some(group)=weight_group {
                input.weights.extend((0..mesh.positions.len()).map(|i|mesh.weights.get(i).and_then(|w|w.iter().find(|&&(j,_)|j as usize==group)).map_or(0.,|x|x.1)));
            }
            let normals=(input.normals.len()==mesh.positions.len()).then_some(input.normals.as_slice());
            let weights=weight_group.map(|_|input.weights.as_slice());
            let velocity=(wants_velocity && (moving||s.velocity!=[0.;3]||normal_velocity!=0.)).then_some(input.motion.as_slice());
            let image=texture.map(|texture|load_texture_image(engine,host,texture)).transpose()?.flatten();
            let texture_error=std::cell::RefCell::new(None);
            let size=d.float("texture_size").max(f32::EPSILON);
            let offset=d.float("texture_offset");
            let center=transform.w_axis.truncate();
            let res=Vec3::from_array(plan.config.base_dims.map(|n|n as f32));
            let auto=d.int("texture_type")==0;
            let uv=(!auto).then(||mesh.uv_maps.iter().find(|uv|uv.name==d.string("uvlayer_name")).map_or(mesh.uvs.as_ref(),|uv|uv.values.as_ref()));
            let sample=|p:[f32;3],face:usize,w:[f32;3]|{
                if texture_error.borrow().is_some() {return 0.;}
                let co=if auto {
                    (((Vec3::from_array(p)-center-Vec3::splat(0.5))/res-Vec3::Z*offset)/size).to_array()
                }else if let Some(uv)=uv.filter(|uv|uv.len()==mesh.corner_verts.len()) {
                    let vs=corners[face].map(|i|uv[i]);
                    let xy:[f32;2]=std::array::from_fn(|a|2.*(vs[0][a]*w[0]+vs[1][a]*w[1]+vs[2][a]*w[2])-1.);
                    [xy[0],xy[1],offset]
                }else{[0.;3]};
                let seed=p.into_iter().fold(engine.frame() as u32,|s,x|(s.rotate_left(11)^x.to_bits()).wrapping_mul(0x9e37_79b9));
                match engine.apidata_texture_eval(texture.unwrap(),co,image.as_ref(),seed) {
                    Ok(x)=>x[3],
                    Err(e)=>{*texture_error.borrow_mut()=Some(e.command_error());0.}
                }
            };
            let texture=texture.map(|_|&sample as &dyn Fn([f32;3],usize,[f32;3])->f32);
            if !s.rasterize(plan.settings.dims,RasterMesh{vertices:&input.local,triangles:&input.triangles,shell,velocity,normals,weights,texture,normal_velocity,gas_emission:emission}) {
                return Err(state("Could not rasterize fluid input geometry"));
            }
            if let Some(error)=texture_error.into_inner() {return Err(error);}
            if let Some(mesh)=evaluated {input.vertices=mesh.positions;}
            input.old_transform=Some(transform);
            input.old_shift=plan.config.shift;
            input.raster_params=Some(params);
        }
        input.was_moving=moving;
        Ok(())
}

fn load_texture_image(engine:&NativeEngine,host:&dyn Host,texture:Handle)->Result<Option<ba_core::dom::media::ImagePixels>> {
    let value=engine.value(texture).map_err(|e|e.command_error())?;
    if value.int("type")!=8 {return Ok(None);}
    let Some(image)=engine.ptr(texture,"image").map_err(|e|e.command_error())?else{return Ok(None);};
    let document=engine.file_path();
    let root=Path::new(&document).parent().filter(|p|!p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    engine.image_pixels_for_view_with(image,None,|raw|{
        if raw.is_empty(){return Ok(None);}
        let path=raw.strip_prefix("//").map_or_else(||PathBuf::from(raw),|p|root.join(p));
        host.resolve(&path,false).map(Some).map_err(ba_core::dom::ShimError::value)
    }).map(Some).map_err(|e|e.command_error())
}

fn activate_color(config:&mut Configuration,color:[f32;3]) {
    if config.active_fields&8==0 {config.active_fields|=8;}
    else if config.color!=color {config.active_fields|=4;}
    config.color=color;
}

fn write_columns(out:&mut FrameFiles<'_>,root:&Path,layer:&str,frame:i32,dim:[usize;3],ext:&str,channels:&[(&str,GridData<'_>)],overwrite:bool)->Result<()> {
    out.columns(root,layer,frame,dim,ext,channels.iter().copied(),overwrite)
}
fn vdb(out:&mut FrameFiles<'_>,root:&Path,layer:&str,name:&str,frame:i32,dim:[usize;3],voxel:f32,channels:&[DenseGrid<'_>],options:VdbOptions,overwrite:bool)->Result<()> {
    let path=frame_path(root,layer,name,frame,"vdb");
    out.write(&path,overwrite,|p| {
        let bytes=write_dense_vdb(dim.map(|n|n as u32),voxel,channels,options).map_err(std::io::Error::other)?;
        fs::write(p,bytes)
    })
}
fn write_points(out:&mut FrameFiles<'_>,path:&Path,dims:[usize;3],voxel:f32,grids:&[DenseGrid<'_>],kind:PointCache,parts:&[Particle],plan:&Plan,overwrite:bool)->Result<()> {
    out.write(path,overwrite,|p| {
        let mut bytes=write_dense_vdb(dims.map(|n|n as u32),voxel,grids,plan.vdb_options).map_err(std::io::Error::other)?;
        append_particles(&mut bytes,kind,parts,dims,voxel,plan.point_precision)?;
        fs::write(p,bytes)
    })
}
fn read_column(path:&Path,dims:[usize;3])->std::io::Result<([usize;3],Vec<f32>)> {
    if path.extension().and_then(|p|p.to_str())==Some("raw"){cache::read_raw_scalar(path,dims,usize::MAX)}else{cache::read_scalar(path)}
}
fn read_mac(path:&Path,dims:[usize;3])->std::io::Result<([usize;3],Vec<[f32;3]>)> {
    if path.extension().and_then(|p|p.to_str())==Some("raw"){cache::read_raw_vector(path,dims)}else{cache::read_vector(path)}
}
fn read<T>(host:&dyn Host,path:&Path,body:impl FnOnce(&Path)->std::io::Result<T>)->Result<T> {
    let path=host.resolve(path,false)?;
    body(&path).map_err(|e|io(&path,e))
}
struct Window { storage:[usize;3], start:[usize;3], dims:[usize;3] }
impl Window {
    fn new(storage:[usize;3],start:[usize;3],dims:[usize;3])->Option<Self> {
        (0..3).all(|a|start[a].checked_add(dims[a]).is_some_and(|n|n<=storage[a])).then_some(Self{storage,start,dims})
    }
    fn rows(&self)->impl Iterator<Item=usize>+'_ {
        let [sx,sy,_]=self.storage;
        let [x,y,z]=self.start;
        (z..z+self.dims[2]).flat_map(move |z|(y..y+self.dims[1]).map(move |y|x+sx*(y+sy*z)))
    }
    fn pack<'a,T:Copy>(&self,input:&'a[T])->Cow<'a,[T]> {
        if self.storage==self.dims {return Cow::Borrowed(input);}
        let mut out=Vec::with_capacity(self.dims.into_iter().product());
        let width=self.dims[0];
        for start in self.rows(){out.extend_from_slice(&input[start..start+width]);}
        Cow::Owned(out)
    }
    fn unpack<T:Copy+Default>(&self,dims:[usize;3],input:&[T],dest:&mut[T])->Result<()> {
        if dims!=self.dims {return Err(state("Fluid cache resolution differs from its configuration"));}
        if self.storage==dims {dest.copy_from_slice(input);}
        else {
            dest.fill(T::default());
            let w=self.dims[0];
            for (start,row) in self.rows().zip(input.chunks_exact(w)){dest[start..start+w].copy_from_slice(row);}
        }
        Ok(())
    }
}
fn window(solver:&Solver,plan:&Plan)->Window {
    Window {storage:solver.settings.dims,start:solver.window.0,dims:plan.config.dims}
}
fn update_domain_transform(plan:&mut Plan,current:Mat4)->[i32;3] {
    let previous=Mat4::from_cols_array(&plan.config.matrix);
    let mut shift=[0;3];
    if plan.settings.adaptive.is_some() && current.w_axis!=previous.w_axis {
        let dp0=Vec3::from_array(plan.config.dp0);
        let p0=Vec3::from_array(plan.config.p0);
        let size=Vec3::from_array(plan.config.p1)-p0;
        let cell=size/Vec3::from_array(plan.config.base_dims.map(|n|n as f32));
        let world_shift=current.w_axis.truncate()-previous.w_axis.truncate();
        let displacement=current.inverse().transform_vector3(world_shift)/cell;
        let fractional=(dp0-p0)/cell+Vec3::splat(0.5)+displacement;
        let integer=fractional.floor();
        shift=integer.to_array().map(|v|v as i32);
        plan.config.shift=std::array::from_fn(|a|plan.config.shift[a].saturating_add(shift[a]));
        let new_p0=dp0-cell*(fractional-integer-Vec3::splat(0.5));
        plan.config.p0=new_p0.to_array();
        plan.config.p1=(new_p0+size).to_array();
    }
    plan.config.matrix=current.to_cols_array();
    shift
}

fn adapt_domain(solver:&mut Solver,noise:&mut NoiseBuilder,plan:&mut Plan,src:&[Source],dst:&mut Vec<Source>,shift:[i32;3],dt:f32)->Result<()> {
    let high=(plan.flags&2!=0).then_some((&*noise,plan.noise_scale));
    let old_min=plan.config.min;
    let old_dims=solver.settings.dims;
    let (min,dims)=solver.adaptive_region(plan.settings.dims,plan.reserve,old_min,shift,src,high,dt)
        .ok_or_else(||state("Invalid adaptive fluid domain dimensions"))?;
    let offset=std::array::from_fn(|a|i64::from(min[a])-i64::from(old_min[a])+i64::from(shift[a]));
    solver.resize_gas(dims,offset).ok_or_else(||state("Invalid adaptive fluid grid dimensions"))?;
    if plan.flags&2!=0 {
        noise.regrid(old_dims,dims,min,offset,plan.noise_scale).ok_or_else(||state("Invalid adaptive noise grid dimensions"))?;
    }
    plan.config.min=min;
    plan.config.max=std::array::from_fn(|a|min[a]+dims[a] as i32);
    plan.config.dims=dims;
    let offset=min.map(|n|(i64::from(n)+plan.reserve as i64) as usize);
    dst.resize_with(src.len(),||Source::new(Behavior::Geometry));
    for (in_src,out_src) in src.iter().zip(dst) {
        out_src.copy_region(in_src,plan.settings.dims,offset,dims).ok_or_else(||state("Invalid adaptive source grid dimensions"))?;
    }
    Ok(())
}

fn update_configuration(solver:&Solver,plan:&mut Plan) {
    plan.config.dt=solver.dt;
    plan.config.time_total=solver.time;
}
fn smoke_shadow(dims:[usize;3],density:&[f32],voxel:f32)->Vec<f32> {
    let plane=dims[0]*dims[1];
    let mut shadow=vec![0.;density.len()];
    let mut column=vec![0.;plane];
    for z in (0..dims[2]).rev() {
        let from=z*plane;
        for (i,v) in shadow[from..from+plane].iter_mut().enumerate() {
            column[i]+=voxel*density[from+i];
            *v=(-column[i]).exp();
        }
    }
    shadow
}

const RGB:[&str;3]=["color_r","color_g","color_b"];
const RGB_IN:[&str;3]=["color_r_in","color_g_in","color_b_in"];
const RGB_IN_VDB:[&str;3]=["color_r_inflow","color_g_inflow","color_b_inflow"];
const RGB_NOISE:[&str;3]=["color_r_noise","color_g_noise","color_b_noise"];

fn save_data(out:&mut FrameFiles<'_>,root:&Path,frame:i32,solver:&Solver,plan:&Plan,overwrite:bool)->Result<()> {
    use GridData::{Int,LevelSet,Mac,Scalar};
    let d=plan.config.dims;
    let window=window(solver,plan);
    let voxel=plan.world_size*plan.config.dx;
    let resume=plan.flags&(1<<16)!=0;
    let gas=solver.settings.mode==Mode::Gas;
    let has_heat=gas && plan.config.active_fields&1!=0;
    let has_fire=gas && plan.config.active_fields&2!=0;
    let vel=window.pack(&solver.velocity);
    let mut columns=vec![("vel","velocity",Mac(&vel))];
    let flags;
    let (previous,obstacle,inflow,outflow);
    if resume {
        flags=window.rows().flat_map(|start|(start..start+d[0]).map(|i|solver.cell_flag(i))).collect::<Vec<_>>();
        previous=window.pack(&solver.previous_velocity);
        obstacle=window.pack(&solver.obstacle);
        inflow=window.pack(&solver.inflow);
        outflow=window.pack(&solver.outflow);
        columns.extend([("velTmp","velocity_previous",Mac(&previous)),("flags","flags",Int(&flags)),
            ("phiObs","phi_obstacle",LevelSet(&obstacle)),("phiIn","phi_inflow",LevelSet(&inflow)),("phiOut","phi_out",LevelSet(&outflow))]);
    }
    let (density,shadow,heat,flame,emission,density_in,heat_in,fuel,react,fuel_in,react_in,color,color_in);
    if gas {
        density=window.pack(&solver.density);
        shadow=smoke_shadow(d,&density,voxel);
        columns.extend([("density","density",Scalar(&density)),("shadow","shadow",Scalar(&shadow))]);
        if has_heat {
            heat=window.pack(&solver.heat);
            columns.push(("heat","temperature",Scalar(&heat)));
            if resume {
                heat_in=window.pack(&solver.heat_inflow);
                columns.push(("heatIn","temperature_inflow",Scalar(&heat_in)));
            }
        }
        if has_fire {
            flame=window.pack(&solver.flame);
            columns.push(("flame","flame",Scalar(&flame)));
        }
        if plan.config.active_fields&4!=0 {
            color=solver.color.each_ref().map(|f|window.pack(f));
            for a in 0..3 {columns.push((RGB[a],RGB[a],Scalar(&color[a])));}
            if resume {
                color_in=solver.color_inflow.each_ref().map(|f|window.pack(f));
                for a in 0..3 {columns.push((RGB_IN[a],RGB_IN_VDB[a],Scalar(&color_in[a])));}
            }
        }
        if resume {
            emission=window.pack(&solver.emission);
            density_in=window.pack(&solver.density_inflow);
            columns.extend([("emission","emission",Scalar(&emission)),("densityIn","density_inflow",Scalar(&density_in))]);
            if has_fire {
                fuel=window.pack(&solver.fuel);
                react=window.pack(&solver.react);
                fuel_in=window.pack(&solver.fuel_inflow);
                react_in=window.pack(&solver.react_inflow);
                columns.extend([("fuel","fuel",Scalar(&fuel)),("react","react",Scalar(&react)),
                    ("fuelIn","fuel_inflow",Scalar(&fuel_in)),("reactIn","react_inflow",Scalar(&react_in))]);
            }
        }
    }else if resume {
        columns.extend([("phi","phi",LevelSet(&solver.levelset)),("phiParts","phi_particles",LevelSet(&solver.particle_levelset)),
            ("phiTmp","phi_previous",LevelSet(&solver.previous_levelset))]);
    }
    if plan.vdb {
        let fields:Vec<_>=columns.into_iter().map(|(_,name,data)|match data{
            Int(v)=>DenseGrid::Int(name,v),Scalar(v)|LevelSet(v)=>DenseGrid::Scalar(name,v),
            Mac(v)=>DenseGrid::Mac(name,v),GridData::Vector(v)=>DenseGrid::Vector(name,v),
        }).collect();
        if gas {vdb(out,root,"data","fluid_data",frame,d,voxel,&fields,plan.vdb_options,overwrite)?;}
        else {
            write_points(out,&frame_path(root,"data","fluid_data",frame,"vdb"),d,voxel,&fields,
                PointCache::Primary{apic:solver.settings.mode==Mode::Apic},&solver.particles,plan,overwrite)?;
        }
    }else{
        out.columns(root,"data",frame,d,plan.layer_ext,columns.into_iter().map(|(name,_,data)|(name,data)),overwrite)?;
        if !gas {
            out.write(&frame_path(root,"data","pp",frame,plan.layer_ext),overwrite,|p|cache::write_particles(p,d,&solver.particles))?;
            out.write(&frame_path(root,"data","pVel",frame,plan.layer_ext),overwrite,|p|cache::write_particle_velocity(p,d,&solver.particles))?;
            if resume && solver.settings.mode==Mode::Apic {
                out.write(&frame_path(root,"data","baku_apic",frame,plan.layer_ext),overwrite,|p|cache::write_particle_affine(p,d,&solver.particles))?;
            }
        }
    }
    out.write(&frame_path(root,"config","config",frame,"uni"),overwrite,|p|plan.config.write(p))
}
fn load_data(host:&dyn Host,root:&Path,frame:i32,solver:&mut Solver,plan:&mut Plan)->Result<()> {
    let config=read(host,&frame_path(root,"config","config",frame,"uni"),Configuration::read)?;
    if config.base_dims!=plan.config.base_dims {return Err(state("Fluid cache resolution differs from current domain"));}
    if plan.settings.adaptive.is_some() {
        solver.resize_gas(config.dims,[0;3]).ok_or_else(||state("Invalid cached fluid grid dimensions"))?;
    }
    plan.config=config;
    let window=Window::new(solver.settings.dims,[0;3],plan.config.dims).ok_or_else(||state("Cached fluid domain bounds differ from the simulation domain"))?;
    let path=|n|frame_path(root,"data",n,frame,plan.layer_ext);
    let vdb_path=host.resolve(&frame_path(root,"data","fluid_data",frame,"vdb"),false)?;
    if plan.vdb && vdb_path.is_file() {
        let archive=Archive::open(&vdb_path).map_err(|e|io(&vdb_path,e))?;
        let dims=plan.config.dims;
        let missing=|name:&str|state(format!("Fluid cache '{}' has no '{name}' grid",vdb_path.display()));
        let velocity=archive.vector("velocity",dims).map_err(|e|io(&vdb_path,e))?.ok_or_else(||missing("velocity"))?;
        window.unpack(dims,&velocity,&mut solver.velocity)?;
        if let Some(values)=archive.vector("velocity_previous",dims).map_err(|e|io(&vdb_path,e))? {
            window.unpack(dims,&values,&mut solver.previous_velocity)?;
        }else{solver.previous_velocity.copy_from_slice(&solver.velocity);}
        for (name,field) in [("phi_obstacle",&mut solver.obstacle),("phi_inflow",&mut solver.inflow),("phi_out",&mut solver.outflow)] {
            field.fill(6.);
            if let Some(values)=archive.scalar(name,dims).map_err(|e|io(&vdb_path,e))? {window.unpack(dims,&values,field)?;}
        }
        if plan.config.active_fields&4!=0 {solver.enable_colors(plan.config.color);}
        let load=|name:&str,field:&mut[f32],required:bool|->Result<()> {
            if let Some(values)=archive.scalar(name,dims).map_err(|e|io(&vdb_path,e))? {window.unpack(dims,&values,field)?;}
            else if required {return Err(missing(name));}
            else {field.fill(0.);}
            Ok(())
        };
        if solver.settings.mode==Mode::Gas {
            for (name,field,required) in [("density",&mut solver.density,true),("temperature",&mut solver.heat,false),("fuel",&mut solver.fuel,false),("react",&mut solver.react,false),("flame",&mut solver.flame,false),("emission",&mut solver.emission,false),
                ("density_inflow",&mut solver.density_inflow,false),("temperature_inflow",&mut solver.heat_inflow,false),("fuel_inflow",&mut solver.fuel_inflow,false),("react_inflow",&mut solver.react_inflow,false)] {
                load(name,field,required)?;
            }
            if plan.config.active_fields&4!=0 {
                for (name,field) in RGB.into_iter().zip(&mut solver.color).chain(RGB_IN_VDB.into_iter().zip(&mut solver.color_inflow)) {
                    load(name,field,false)?;
                }
            }
        }else{
            solver.particles=archive.particles(PointCache::Primary{apic:solver.settings.mode==Mode::Apic})
                .map_err(|e|io(&vdb_path,e))?.ok_or_else(||missing("particles"))?;
            for (name,field,required) in [("phi",&mut solver.levelset,false),("phi_particles",&mut solver.particle_levelset,false),("phi_previous",&mut solver.previous_levelset,false)] {
                load(name,field,required)?;
            }
        }
        solver.use_cached_material_mask();
        if let Some(flags)=archive.flags("flags",dims).map_err(|e|io(&vdb_path,e))? {
            for (start,row) in window.rows().zip(flags.chunks_exact(dims[0])) {solver.apply_cached_flags(start,row);}
        }
        return Ok(());
    }
    let (dims,v)=read(host,&path("vel"),|p|read_mac(p,window.dims))?;
    window.unpack(dims,&v,&mut solver.velocity)?;
    let previous=host.resolve(&path("velTmp"),false)?;
    if previous.is_file() {
        let (dims,values)=read_mac(&previous,window.dims).map_err(|e|io(&previous,e))?;
        window.unpack(dims,&values,&mut solver.previous_velocity)?;
    }else{solver.previous_velocity.copy_from_slice(&solver.velocity);}
    for (name,field) in [("phiObs",&mut solver.obstacle),("phiIn",&mut solver.inflow),("phiOut",&mut solver.outflow)] {
        let p=host.resolve(&path(name),false)?;
        field.fill(6.);
        if p.is_file() {
            let (dims,values)=read_column(&p,window.dims).map_err(|e|io(&p,e))?;
            window.unpack(dims,&values,field)?;
        }
    }
    if solver.settings.mode==Mode::Gas {
        if plan.config.active_fields&4!=0 {solver.enable_colors(plan.config.color);}
        for (name,field,required) in [("density",&mut solver.density,true),("heat",&mut solver.heat,false),("fuel",&mut solver.fuel,false),("react",&mut solver.react,false),("flame",&mut solver.flame,false),("emission",&mut solver.emission,false),
            ("densityIn",&mut solver.density_inflow,false),("heatIn",&mut solver.heat_inflow,false),("fuelIn",&mut solver.fuel_inflow,false),("reactIn",&mut solver.react_inflow,false)] {
            let p=host.resolve(&path(name),false)?;
            if !required && !p.exists(){field.fill(0.);continue;}
            let (dims,v)=read_column(&p,window.dims).map_err(|e|io(&p,e))?;
            window.unpack(dims,&v,field)?;
        }
        if plan.config.active_fields&4!=0 {
            for (name,field) in RGB.into_iter().zip(&mut solver.color).chain(RGB_IN.into_iter().zip(&mut solver.color_inflow)) {
                let p=host.resolve(&path(name),false)?;
                if p.is_file() {
                    let (dims,v)=read_column(&p,window.dims).map_err(|e|io(&p,e))?;
                    window.unpack(dims,&v,field)?;
                }else{field.fill(0.);}
            }
        }
    } else {
        for (name,dest) in [("phi",&mut solver.levelset),("phiParts",&mut solver.particle_levelset),("phiTmp",&mut solver.previous_levelset)] {
            let p=host.resolve(&path(name),false)?;
            if !p.is_file(){continue;}
            let (dims,values)=read_column(&p,window.dims).map_err(|e|io(&p,e))?;
            window.unpack(dims,&values,dest)?;
        }
        let velocity=host.resolve(&path("pVel"),false)?;
        solver.particles=read(host,&path("pp"),|p|cache::read_particles(p,Some(&velocity),None))?;
        let affine=host.resolve(&path("baku_apic"),false)?;
        if solver.settings.mode==Mode::Apic && affine.is_file() {
            cache::read_particle_affine(&affine,&mut solver.particles).map_err(|e|io(&affine,e))?;
        }
    }
    solver.use_cached_material_mask();
    let flags=host.resolve(&path("flags"),false)?;
    if flags.is_file() {
        let (dims,flags)=cache::read_flags(&flags,window.dims).map_err(|e|io(&flags,e))?;
        if dims!=window.dims {return Err(state("Flags cache dimensions differ from the configuration"));}
        for (start,row) in window.rows().zip(flags.chunks_exact(dims[0])) {solver.apply_cached_flags(start,row);}
    }
    Ok(())
}

fn load_noise(host:&dyn Host,root:&Path,frame:i32,noise:&mut NoiseBuilder,plan:&Plan)->Result<()> {
    let config=read(host,&frame_path(root,"config","config",frame,"uni"),Configuration::read)?;
    noise.regrid([1;3],config.dims,config.min,[0;3],plan.noise_scale).ok_or_else(||state("Invalid noise grid dimensions"))?;
    let fire=config.active_fields&2!=0;
    let dims=noise.prepare(config.dims,plan.noise_scale,fire).ok_or_else(||state("Invalid noise grid dimensions"))?;
    let coarse=Window::new(config.dims,[0;3],config.dims).ok_or_else(||state("Invalid coarse noise cache window"))?;
    let full=Window::new(dims,[0;3],dims).ok_or_else(||state("Invalid noise cache window"))?;
    let colored=config.active_fields&4!=0;
    if colored {noise.enable_colors(config.color);}
    let [u,v]=&mut noise.uv;
    let fields=[("density_noise",&mut noise.density),("flame_noise",&mut noise.flame),("fuel_noise",&mut noise.fuel),("react_noise",&mut noise.react)]
        .into_iter().filter(|(name,_)|fire || *name=="density_noise")
        .chain(RGB_NOISE.into_iter().zip(&mut noise.color).filter(|_|colored));
    if plan.vdb {
        let path=host.resolve(&frame_path(root,"noise","fluid_noise",frame,"vdb"),false)?;
        let archive=Archive::open(&path).map_err(|e|io(&path,e))?;
        for (name,field) in fields {
            if let Some(values)=archive.scalar(name,full.dims).map_err(|e|io(&path,e))? {full.unpack(full.dims,&values,field)?;}
            else if name=="density_noise" {return Err(state("Noise cache has no density_noise grid"));}
        }
        for (name,field) in [("uv_grid_0",u),("uv_grid_1",v)] {
            if let Some(values)=archive.vector(name,coarse.dims).map_err(|e|io(&path,e))? {coarse.unpack(coarse.dims,&values,field)?;}
        }
    }else{
        for (name,field) in fields {
            let path=host.resolve(&frame_path(root,"noise",name,frame,plan.layer_ext),false)?;
            if name!="density_noise" && !path.is_file(){continue;}
            let (dims,values)=read_column(&path,full.dims).map_err(|e|io(&path,e))?;
            full.unpack(dims,&values,field)?;
        }
        for (name,field) in [("uv0_noise",u),("uv1_noise",v)] {
            let path=host.resolve(&frame_path(root,"noise",name,frame,plan.layer_ext),false)?;
            if path.is_file() {
                let (dims,values)=read_mac(&path,coarse.dims).map_err(|e|io(&path,e))?;
                coarse.unpack(dims,&values,field)?;
            }
        }
    }
    Ok(())
}

struct Simulation {
    plan:Plan,
    inputs:Vec<Input>,
    active:Vec<Source>,
    remapped:Vec<Source>,
    previous_domain:Mat4,
    solver:Solver,
    guide_solver:Option<Solver>,
    mesh_builder:MeshBuilder,
    noise_builder:NoiseBuilder,
    secondary:SecondaryBuilder,
}

struct ReplayFrame {
    frame:i32,
    simulation:Option<Simulation>,
}

struct ReplayState {
    directory:PathBuf,
    frame:i32,
    revision:u64,
    simulation:Simulation,
}

pub(crate) fn replay_timeline(engine:&mut NativeEngine,host:&mut dyn Host,previous:i32)->Result<()> {
    let frame=engine.frame();
    let revision=engine.authored_rev();
    let mut changed=false;
    for &(object,domain) in engine.fluid_replay_domains().map_err(|e|e.command_error())?.iter() {
        let d=engine.value(domain).map_err(|e|e.command_error())?;
        if d.int("cache_flag")&0x155!=0 {continue;}
        let start=d.int("cache_frame_start") as i32;
        let end=d.int("cache_frame_end") as i32;
        if frame<start || frame>end {continue;}
        let root=host.resolve(&directory(engine,domain)?,false)?;
        let exists=|layer,name,extension,f|->Result<bool> {
            Ok(host.resolve(&frame_path(&root,layer,name,f,extension),false)?.is_file())
        };
        let format=d.int("cache_data_format");
        let ext=if format==4 {"raw"}else{"uni"};
        let vdb=format==2;
        let data_exists=|f|->Result<bool> {
            Ok(exists("config","config","uni",f)? && if vdb {exists("data","fluid_data","vdb",f)?}else{exists("data","vel",ext,f)?})
        };
        let committed=data_exists(frame)?;
        if committed {engine.remember_fluid_frame(domain,frame).map_err(|e|e.command_error())?;}
        if frame!=start && frame!=previous.saturating_add(1) {continue;}
        let can_write=|layer,name,extension|->Result<bool>{
            Ok(!exists(layer,name,extension,frame)? && (frame==start || exists(layer,name,extension,frame-1)?))
        };
        let flags=d.int("flags");
        let gas=d.int("type")==0;
        let mut layers=0;
        if !committed && (frame==start || data_exists(frame-1)?) {layers|=DATA;}
        if gas && flags&2!=0 && (if vdb {can_write("noise","fluid_noise","vdb")?} else {can_write("noise","density_noise",ext)?}) {
            layers|=NOISE;
        }
        if !gas && flags&(1<<9)!=0 && can_write("mesh","fluid_mesh",if d.int("cache_mesh_format")==8 {"obj"}else{"bobj.gz"})? {layers|=MESH;}
        if !gas && d.int("particle_type")&0x1e!=0
            && (if vdb {can_write("particles","fluid_particles","vdb")?}else{can_write("particles","ppSnd",ext)?}) {layers|=PARTS;}
        if layers==0 || layers&DATA==0 && !committed {continue;}
        let guide_source=if d.field("guide_source").is_some() {d.int("guide_source")}else{d.int("guiding_source")};
        if flags&(1<<10)!=0 && guide_source!=0
            && (if vdb {can_write("guiding","fluid_guiding","vdb")?}else{can_write("guiding","guidevel",ext)?}) {layers|=GUIDE;}
        let simulation=engine.take_fluid_replay::<ReplayState>(domain)
            .filter(|s|frame>start && s.frame==frame-1 && s.revision==revision && s.directory==root)
            .map(|s|s.simulation);
        let mut step=ReplayFrame{frame,simulation};
        let outcome=bake_frames(engine,host,object,domain,layers,None,true,|_|{},Some(&mut step))?;
        if let Some(simulation)=step.simulation {
            engine.store_fluid_replay(domain,Some(ReplayState{directory:root,frame,revision,simulation}));
        }
        if outcome.written!=0 {
            engine.remember_fluid_frame(domain,frame).map_err(|e|e.command_error())?;
            changed=true;
        }
    }
    if changed {engine.depsgraph_update().map_err(|e|e.command_error())?;}
    Ok(())
}

pub(crate) struct BakeOutcome {
    root:PathBuf,
    written:u64,
    start:i32,
    end:i32,
    last:Option<i32>,
    paused:bool,
    config:Option<Configuration>,
    next:i32,
    shown:i32,
}

impl BakeOutcome {
    pub(crate) fn apply(&self,engine:&mut NativeEngine,domain:Handle,layers:u8,range:Option<(i32,i32)>)->Result<()> {
        if self.written!=0 || self.paused {
            engine.fluid_cache_set_state(domain,layers,if self.paused {self.next}else{self.end},false,range,self.config.as_ref())
                .map_err(|e|e.command_error())?;
        }
        if self.paused && engine.frame()!=self.shown {
            engine.frame_set(self.shown).map_err(|e|e.command_error())?;
        }
        Ok(())
    }
}

pub(crate) fn bake_domain(engine:&mut NativeEngine,host:&mut dyn Host,object:Handle,domain:Handle,layers:u8,range:Option<(i32,i32)>,overwrite:bool)->Result<Value> {
    let result=bake_progress(engine,host,object,domain,layers,range,overwrite,|_|{})?;
    result.apply(engine,domain,layers,range)?;
    Ok(json!({"cache_directory":result.root,"frame_count":result.written,"frame_start":result.start,"frame_end":result.last,"paused":result.paused}))
}

pub(crate) fn bake_progress(
    engine:&mut NativeEngine,host:&mut dyn Host,object:Handle,domain:Handle,layers:u8,
    range:Option<(i32,i32)>,overwrite:bool,progress:impl Fn(f32),
)->Result<BakeOutcome> {
    bake_frames(engine,host,object,domain,layers,range,overwrite,progress,None)
}

fn bake_frames(
    engine:&mut NativeEngine,host:&mut dyn Host,object:Handle,domain:Handle,layers:u8,
    range:Option<(i32,i32)>,overwrite:bool,progress:impl Fn(f32),mut replay:Option<&mut ReplayFrame>,
)->Result<BakeOutcome> {
    let val=engine.value(domain).map_err(|e|e.command_error())?;
    if val.int("cache_flag")&0x155!=0 {return Err(state("Pending bake jobs found"));}
    let (start,end)=range.unwrap_or((val.int("cache_frame_start") as i32,val.int("cache_frame_end") as i32));
    if start>end {return Err(state("No frames to bake"));}
    let stage=PAUSE_FIELDS[layers.trailing_zeros() as usize];
    let stored_pause=if range.is_none(){val.int(stage) as i32}else{0};
    let root=host.resolve(&directory(engine,domain)?,true)?;
    let _writer=CacheWriter::lock(&root)?;
    let checkpoint=engine.checkpoint();
    let resume=replay.as_ref().map_or_else(||if stored_pause>start && stored_pause<=end {stored_pause}else{start},|r|r.frame);
    let limit=replay.as_ref().map_or(end,|r|r.frame);
    let mut next=resume;
    let mut shown=resume;
    let mut written=0;
    let mut last=None;
    let mut last_config=None;
    let mut paused=false;
    let result=(|| {
        let continuing=replay.as_mut().and_then(|r|r.simulation.take());
        let restore=continuing.is_none();
        let mut simulation=if let Some(state)=continuing {state} else {
            engine.frame_set(start).map_err(|e|e.command_error())?;
            let mut plan=sample_plan(engine,object,domain)?;
            let adaptive=plan.settings.adaptive.is_some();
            let previous_domain=Mat4::from_cols_array(&plan.config.matrix);
            let mut settings=plan.settings.clone();
            if adaptive {
                settings.dims=[1;3];
                plan.config.dims=[1;3];
                plan.config.max=[1;3];
            }
            let solver=Solver::new(settings).ok_or_else(||state("Invalid fluid solver settings"))?;
            let guide_solver=if adaptive && layers&GUIDE!=0 && plan.flags&(1<<10)!=0 && plan.guide_parent.is_none() {
                Some(Solver::new(plan.settings.clone()).ok_or_else(||state("Invalid fluid guiding grid"))?)
            } else {None};
            Simulation {inputs:scene_inputs(engine,object,&plan)?,plan,active:Vec::new(),remapped:Vec::new(),
                previous_domain,solver,guide_solver,mesh_builder:MeshBuilder::default(),noise_builder:NoiseBuilder::default(),secondary:SecondaryBuilder::default()}
        };
        let Simulation{plan,inputs,active,remapped,previous_domain,solver,guide_solver,mesh_builder,noise_builder,secondary}=&mut simulation;
        let gas=plan.settings.mode==Mode::Gas;
        let adaptive=plan.settings.adaptive.is_some();
        if replay.is_none() && ((layers==NOISE && (!gas || plan.flags&2==0)) ||
            (layers==MESH && (gas || plan.flags&(1<<9)==0)) ||
            (layers==PARTS && (gas || plan.parts==0)) ||
            (layers==GUIDE && (plan.flags&(1<<10)==0 || plan.guide_parent.is_some())))
        {
            return Err(state("This fluid cache stage is not enabled for the domain"));
        }
        if replay.is_none() && layers&(NOISE|MESH|PARTS)!=0 && layers&DATA==0 && plan.flags&(1<<16)==0 {
            return Err(state("Enable resumable fluid cache and bake data before baking this stage"));
        }
        let path=engine.file_path();
        let dir=Path::new(&path).parent().filter(|p|!p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        let mut physics=FluidPhysicsInputs::new(checkpoint.document(),dir,object,domain,layers&DATA!=0);
        if restore && layers&NOISE!=0 && gas && plan.flags&2!=0 && resume>start {
            load_noise(host,&root,resume-1,noise_builder,plan)?;
        }
        if restore && layers&(DATA|NOISE)!=0 && resume>start {
            load_data(host,&root,resume-1,solver,plan)?;
            solver.frames=(i64::from(resume)-i64::from(start)) as u64;
            solver.time=plan.config.time_total;
            solver.dt=plan.config.dt;
        }
        if restore && resume>start && layers&(DATA|GUIDE)!=0 {
            engine.frame_set(resume-1).map_err(|e|e.command_error())?;
            *previous_domain=xform::to_glam(scene::world_matrix(engine,object)?).as_mat4();
            let dt=plan.settings.frame_dt;
            let sources=if adaptive {&mut *active}else{&mut *remapped};
            let source_domain=if layers&DATA!=0 {Mat4::from_cols_array(&plan.config.matrix)} else {*previous_domain};
            raster_sources(engine,host,source_domain,plan,inputs,sources,&mut physics,resume-1==start,0.,dt)?;
        }
        if restore && layers&PARTS!=0 && resume>start && plan.parts!=0 {
            if plan.vdb {
                let path=frame_path(&root,"particles","fluid_particles",resume-1,"vdb");
                secondary.particles=read(host,&path,|p|Archive::open(p)?.particles(PointCache::Secondary)?.ok_or_else(||std::io::Error::other("Missing secondary point grid")))?;
            }else{
                let path=|name|frame_path(&root,"particles",name,resume-1,plan.layer_ext);
                let v=host.resolve(&path("pVelSnd"),false)?;
                let l=host.resolve(&path("pLifeSnd"),false)?;
                secondary.particles=read(host,&path("ppSnd"),|p|cache::read_particles(p,Some(&v),Some(&l)))?;
            }
        }
        let length=(i64::from(end)-i64::from(start)+1) as f32;
        progress((i64::from(resume)-i64::from(start)) as f32/length);
        for frame in next..=limit {
            next=frame;
            if host.cancelled(){paused=true;break;}
            if engine.frame()!=frame {engine.frame_set(frame).map_err(|e|e.command_error())?;}
            shown=frame;
            let d = engine.evaluated_value(domain).map_err(|e|e.command_error())?;
            let res = *plan.config.base_dims.iter().max().unwrap() as f32;
            let (dt, time_scale, gravity) = time_and_gravity(engine, d, res, plan.world_size)?;
            plan.settings.frame_dt = dt;
            plan.settings.time_scale = time_scale;
            plan.settings.gravity = gravity;
            solver.settings.frame_dt = dt;
            solver.settings.time_scale = time_scale;
            solver.settings.gravity = gravity;
            let sample_domain=if layers&(DATA|GUIDE)!=0 {
                let current=xform::to_glam(scene::world_matrix(engine,object)?).as_mat4();
                // Data bakes sample the domain before its new frame transform.
                let prior=std::mem::replace(previous_domain,current);
                let sampled=if layers&DATA!=0 {prior}else{current};
                if !adaptive && layers&DATA!=0 {update_domain_transform(plan,sampled);}
                sampled
            }else{*previous_domain};
            let d=plan.settings.dims;
            let tint=plan.config.color;
            let voxel=plan.world_size*plan.config.dx;
            let mut out=FrameFiles::new(host,&root)?;
            if layers&GUIDE!=0 && plan.flags&(1<<10)!=0 && plan.guide_parent.is_none() {
                let dt=plan.settings.frame_dt;
                let sources=if adaptive {&mut *active}else{&mut *remapped};
                raster_sources(engine,out.host,sample_domain,plan,inputs,sources,&mut physics,frame==start,0.,dt)?;
                let guide=guide_solver.as_mut().unwrap_or(solver);
                guide.build_sources(sources);
                let velocity = guide.guide_velocity();
                if plan.vdb {vdb(&mut out,&root,"guiding","fluid_guiding",frame,d,voxel,&[DenseGrid::Mac("velocity_guide",velocity)],plan.vdb_options,overwrite)?;}
                else {write_columns(&mut out,&root,"guiding",frame,d,plan.layer_ext,&[("guidevel",GridData::Mac(velocity))],overwrite)?;}
            }
            if layers&DATA!=0 {
                let guide_velocity=if let Some(parent)=plan.guide_parent {
                    let guide=engine.fluid_cache_settings(parent).map_err(|e|e.command_error())?;
                    let guide_root=directory(engine,guide)?;
                    let vdb=out.host.resolve(&frame_path(&guide_root,"data","fluid_data",frame,"vdb"),false)?;
                    let (src_dim,vel)=if vdb.is_file() {
                        let config=read(out.host,&frame_path(&guide_root,"config","config",frame,"uni"),Configuration::read)?;
                        let archive=cache::vdb::Archive::open(&vdb).map_err(|e|io(&vdb,e))?;
                        let field=archive.vector("velocity",config.dims).map_err(|e|io(&vdb,e))?.ok_or_else(||state("Guide parent cache has no velocity grid"))?;
                        (config.dims,field)
                    } else {
                        let ext=if engine.value(guide).map_err(|e|e.command_error())?.int("cache_data_format")==4 {"raw"}else{"uni"};
                        let config=read(out.host,&frame_path(&guide_root,"config","config",frame,"uni"),Configuration::read)?;
                        read(out.host,&frame_path(&guide_root,"data","vel",frame,ext),|p|read_mac(p,config.dims))?
                    };
                    Some((src_dim,vel))
                } else if layers&GUIDE==0 && plan.flags&(1<<10)!=0 {
                    let (src_dim,vel)=if plan.vdb {
                        let p=out.host.resolve(&frame_path(&root,"guiding","fluid_guiding",frame,"vdb"),false)?;
                        let archive=cache::vdb::Archive::open(&p).map_err(|e|io(&p,e))?;
                        let vel=archive.vector("velocity_guide",d).map_err(|e|io(&p,e))?.ok_or_else(||state("Guide cache has no velocity_guide grid"))?;
                        (d,vel)
                    }else{
                        read(out.host,&frame_path(&root,"guiding","guidevel",frame,plan.layer_ext),|p|read_mac(p,d))?
                    };
                    Some((src_dim,vel))
                } else {None};
                let integrated=solver.step_resampled(remapped,|solver,remapped,elapsed,dt| {
                    if out.host.cancelled() {return Err(CommandError::new(ErrorCode::JobCancelled,"Fluid bake paused"));}
                    let tint=plan.config.color;
                    if adaptive {
                        raster_sources(engine,out.host,sample_domain,plan,inputs,active,&mut physics,frame==start,elapsed,dt)?;
                        let shift=if elapsed==0. {update_domain_transform(plan,sample_domain)} else {[0;3]};
                        adapt_domain(solver,noise_builder,plan,active,remapped,shift,dt)?;
                    } else {
                        raster_sources(engine,out.host,sample_domain,plan,inputs,remapped,&mut physics,frame==start,elapsed,dt)?;
                    }
                    if gas && plan.config.active_fields&4!=0 {solver.enable_colors(tint);}
                    solver.build_sources(remapped);
                    if let Some(mut effect)=physics.force_sampler(frame as f32).map_err(|e|e.command_error())? {
                        let p0=Vec3::from_array(plan.config.p0);
                        let cell=(Vec3::from_array(plan.config.p1)-p0)/Vec3::from_array(plan.config.base_dims.map(|n|n as f32));
                        let min=Vec3::from_array(plan.config.min.map(|n|n as f32));
                        let matrix=Mat4::from_cols_array(&plan.config.matrix);
                        let inverse=matrix.inverse();
                        solver.sample_force_field(|i,co,v|{
                            let world=matrix.transform_point3(p0+cell*(min+Vec3::from_array(co)));
                            let v=Vec3::from_array(v);
                            let velocity=matrix.transform_vector3(v).normalize_or_zero()*(v.length()*plan.config.dx);
                            let force=effect(i,world,velocity);
                            let local=inverse.transform_vector3(force).normalize_or_zero()*(0.2*force.length());
                            local.clamp(Vec3::splat(-1.),Vec3::ONE).to_array()
                        });
                    }
                    Ok::<_,CommandError>(())
                },guide_velocity.as_ref().map(|(dims,vel)|(*dims,vel.as_slice())));
                if out.host.cancelled() {paused=true;break;}
                integrated?;
                update_configuration(solver,plan);
                save_data(&mut out,&root,frame,solver,plan,overwrite)?;
            } else if layers&(NOISE|MESH|PARTS)!=0 {
                let (old_dims,old_min,old_shift)=(solver.settings.dims,plan.config.min,plan.config.shift);
                load_data(out.host,&root,frame,solver,plan)?;
                if adaptive && layers&NOISE!=0 {
                    let min=plan.config.min;
                    let offset=std::array::from_fn(|a|i64::from(min[a])-i64::from(old_min[a])+i64::from(plan.config.shift[a])-i64::from(old_shift[a]));
                    noise_builder.regrid(old_dims,solver.settings.dims,min,offset,plan.noise_scale).ok_or_else(||state("Invalid adaptive noise grid dimensions"))?;
                }
                solver.frames=(frame-start+1) as u64;
                solver.time=plan.config.time_total;
                solver.dt=plan.config.dt;
            }
            if layers&NOISE!=0 && gas && (layers!=ALL || plan.flags&2!=0) {
                let [strength,spatial,time]=plan.noise;
                let fire=plan.config.active_fields&2!=0;
                let storage=noise_builder.step(&solver,plan.noise_scale,plan.config.base_dims,0,strength,spatial,time,plan.config.active_fields&(1<<4)!=0,fire,tint)
                    .ok_or_else(||state("Invalid noise grid dimensions"))?;
                let first=solver.window.0.map(|n|n*plan.noise_scale);
                let dim=plan.config.dims.map(|n|n*plan.noise_scale);
                let w=Window::new(storage,first,dim).ok_or_else(||state("Invalid noise cache window"))?;
                let density=w.pack(&noise_builder.density);
                let mut fields=vec![("density_noise",density)];
                let resume=plan.flags&(1<<16)!=0;
                if fire {
                    let [flame,fuel,react]=noise_builder.fire_cache();
                    fields.push(("flame_noise",w.pack(flame)));
                    if resume {
                        fields.extend([("fuel_noise",w.pack(fuel)),("react_noise",w.pack(react))]);
                    }
                }
                if plan.config.active_fields&4!=0 {
                    fields.extend(RGB_NOISE.into_iter().zip(noise_builder.color.iter().map(|f|w.pack(f))));
                }
                let coarse=window(&solver,&plan);
                let uv=resume.then(||noise_builder.uv.each_ref().map(|v|coarse.pack(v)));
                if plan.vdb {
                    let voxel_high=voxel/plan.noise_scale as f32;
                    let path=frame_path(&root,"noise","fluid_noise",frame,"vdb");
                    out.write(&path,overwrite,|p|{
                        let grids=fields.iter().map(|(name,f)|(dim.map(|n|n as u32),voxel_high,DenseGrid::Scalar(name,f)));
                        let uv_fields=uv.as_ref().into_iter().flat_map(|[u,v]|[DenseGrid::Vector("uv_grid_0",u),DenseGrid::Vector("uv_grid_1",v)])
                            .map(|f|(coarse.dims.map(|n|n as u32),voxel,f));
                        let bytes=ba_fluid_gpu::vdb_writer::write_dense_grids(grids.chain(uv_fields),plan.vdb_options).map_err(std::io::Error::other)?;
                        fs::write(p,bytes)
                    })?;
                }else{
                    out.columns(&root,"noise",frame,dim,plan.layer_ext,fields.iter().map(|(name,data)|(*name,GridData::Scalar(data))),overwrite)?;
                    if let Some([u,v])=uv {
                        write_columns(&mut out,&root,"noise",frame,coarse.dims,plan.layer_ext,&[("uv0_noise",GridData::Vector(&u)),("uv1_noise",GridData::Vector(&v))],overwrite)?;
                    }
                }
            }
            if layers&MESH!=0 && !gas && (layers!=ALL || plan.flags&(1<<9)!=0) {
                let mesh=mesh_builder.build(&solver,plan.mesh).ok_or_else(||state("Invalid liquid mesh grid"))?;
                if plan.obj {out.write(&frame_path(&root,"mesh","fluid_mesh",frame,"obj"),overwrite,|p|mesh.write_obj(p))?;}
                else {out.write(&frame_path(&root,"mesh","fluid_mesh",frame,"bobj.gz"),overwrite,|p|mesh.write_bobj(p))?;}
                if plan.flags&(1<<11)!=0 {
                    let (dims,velocities)=mesh_builder.velocities(&solver,plan.mesh.scale).ok_or_else(||state("Invalid liquid mesh velocity grid dimensions"))?;
                    out.write(&frame_path(&root,"mesh","lVelMesh",frame,plan.layer_ext),overwrite,|p|cache::write_mesh_velocity(p,dims,velocities))?;
                }
            }
            if layers&PARTS!=0 && !gas && plan.parts!=0 {
                let dims=secondary.step(&solver,plan.secondary).ok_or_else(||state("Invalid secondary particle grid dimensions"))?;
                let particles=&secondary.particles;
                let potentials=(plan.flags&(1<<16)!=0).then(||secondary.potential_columns());
                if plan.vdb {
                    let channels=potentials.as_ref().map(|[air,wave,kinetic]|[
                        DenseGrid::Scalar("trapped_air_secondary",air),DenseGrid::Scalar("wave_crest_secondary",wave),
                        DenseGrid::Scalar("kinetic_energy_secondary",kinetic),
                    ]);
                    write_points(&mut out,&frame_path(&root,"particles","fluid_particles",frame,"vdb"),dims,voxel/plan.secondary.scale as f32,channels.as_ref().map_or(&[],|a|a.as_slice()),PointCache::Secondary,particles,&plan,overwrite)?;
                }else{
                    out.write(&frame_path(&root,"particles","ppSnd",frame,plan.layer_ext),overwrite,|p|cache::write_particles(p,dims,particles))?;
                    out.write(&frame_path(&root,"particles","pVelSnd",frame,plan.layer_ext),overwrite,|p|cache::write_particle_velocity(p,dims,particles))?;
                    out.write(&frame_path(&root,"particles","pLifeSnd",frame,plan.layer_ext),overwrite,|p|cache::write_particle_life(p,dims,particles))?;
                    if let Some([air,wave,kinetic])=&potentials {
                        write_columns(&mut out,&root,"particles",frame,dims,plan.layer_ext,
                            &[("trappedAir",GridData::Scalar(air)),("waveCrest",GridData::Scalar(wave)),("kineticEnergy",GridData::Scalar(kinetic))],overwrite)?;
                    }
                }
            }
            if out.host.cancelled() {paused=true;break;}
            if frame==start && plan.flags&(1<<12)!=0 {
                let settings=engine.evaluated_value(domain).map_err(|e|e.command_error())?;
                let guide_dims=if let Some(parent)=plan.guide_parent {
                    let guide=engine.fluid_cache_settings(parent).map_err(|e|e.command_error())?;
                    let p=frame_path(&directory(engine,guide)?,"config","config",frame,"uni");
                    let p=out.host.resolve(&p,false)?;
                    if p.is_file() {Configuration::read(&p).map_err(|e|io(&p,e))?.dims} else {plan.config.base_dims}
                } else {plan.config.base_dims};
                out.write(&root.join("script").join(SCRIPT_NAMES[usize::from(!gas)]),overwrite,
                    |p|manta_script::write(p,&root,settings,&plan,[start,end],guide_dims))?;
            }
            out.publish()?;
            written+=1;
            last=Some(frame);
            if layers&DATA!=0 {last_config=Some(plan.config.clone());}
            progress((i64::from(frame)-i64::from(start)+1) as f32/length);
        }
        if let Some(replay)=replay && written!=0 {replay.simulation=Some(simulation);}
        Ok::<_,CommandError>(())
    })();
    engine.restore(&checkpoint).map_err(|e|e.command_error())?;
    result?;
    Ok(BakeOutcome{root,written,start,end,last,paused,config:last_config,next,shown})
}

pub(crate) fn bake(ctx:&mut NativeContext<'_>,request:&PhysicsRequest)->Result<Value> {
    if request.frame_step!=1 {return Err(state("Mantaflow requires frame_step: 1"));}
    let frame=|n|i32::try_from(n).map_err(|_|state("Fluid frame outside Blender's frame range"));
    let range=Some((frame(request.frame_start)?,frame(request.frame_end)?));
    let mut out=Vec::new();
    for (name,object) in scene::scene_objects(ctx.engine)? {
        if !request.objects.is_empty() && !request.objects.contains(&name){continue;}
        let Ok(domain)=ctx.engine.fluid_cache_settings(object) else {continue;};
        let mut row=bake_domain(ctx.engine,ctx.host,object,domain,ALL,range,request.overwrite)?;
        row["object"]=json!(name);
        out.push(row);
    }
    if out.is_empty(){return Err(state("No selected fluid domain found"));}
    Ok(json!({"solver":"MANTAFLOW","caches":out}))
}
