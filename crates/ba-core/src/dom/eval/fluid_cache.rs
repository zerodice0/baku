use super::{Handle, Key, NativeEngine, Result, ShimError};
use crate::dom::nested::particles::fluid_channels;
use crate::blend_bridge::{DeformableFields,PhysicsHistory,PhysicsParticles,particles::Alive,
    external_path, implicit_external_reads_allowed};
use ba_blend::hair::particle_birth::{Rng, psys_frand};
use glam::{Mat4, Vec3};
use serde_json::{Value, json};
use std::collections::HashMap;
use ba_manta::cache::{self, Configuration, frame_path};
use std::io;
use std::path::{Path, PathBuf};

pub const PAUSE_FIELDS: [&str; 5] = [
    "cache_frame_pause_data", "cache_frame_pause_noise", "cache_frame_pause_mesh",
    "cache_frame_pause_particles", "cache_frame_pause_guiding",
];
const CACHE_TYPES: &[(i64, &str)] = &[(0, "REPLAY"), (1, "MODULAR"), (2, "ALL")];
const VOLUME_FORMATS: &[(i64, &str)] = &[(1, "UNI"), (2, "OPENVDB"), (4, "RAW")];
const MESH_FORMATS: &[(i64, &str)] = &[(16, "BOBJECT"), (8, "OBJECT")];
const DISPLAY_COMBINED:&[(i64,&str)]=&[
    (0,"OFF"),(1,"SPRAY_FOAM"),(2,"SPRAY_BUBBLES"),(3,"FOAM_BUBBLES"),(4,"SPRAY_FOAM_BUBBLES"),
];

fn display_type(path:&str)->Option<i64> {
    Some(match path {
        "use_flip_particles"=>4,"use_spray_particles"=>5,"use_bubble_particles"=>6,
        "use_foam_particles"=>7,"use_tracer_particles"=>8,
        _=>return None,
    })
}

fn cache_enum(path: &str) -> Option<&'static [(i64, &'static str)]> {
    Some(match path {
        "cache_type" => CACHE_TYPES,
        "sndparticle_combined_export"=>DISPLAY_COMBINED,
        "cache_mesh_format" => MESH_FORMATS,
        "cache_data_format" | "cache_particle_format" | "cache_noise_format" => VOLUME_FORMATS,
        _ => return None,
    })
}

fn cache_mask(path: &str) -> Option<i64> {
    if path == "is_cache_baking_any" { return Some(0x155); }
    if path == "has_cache_baked_any" { return Some(0x2aa); }
    let (suffix, baked) = if let Some(suffix) = path.strip_prefix("is_cache_baking_") {
        (suffix, 0)
    } else {
        (path.strip_prefix("has_cache_baked_")?, 1)
    };
    let i = ["data", "noise", "mesh", "particles", "guide"].iter().position(|&s| s == suffix)?;
    Some(1 << (2 * i + baked))
}

pub(in crate::dom) fn get_setting(d: ba_blend::Value<'_>, path: &str) -> Option<Value> {
    if let Some(values) = cache_enum(path) {
        let raw = d.int(path);
        return values.iter().find(|&&(value, _)| value == raw).map(|&(_, name)| json!(name));
    }
    if let Some(mask) = cache_mask(path) { return Some(json!(d.int("cache_flag") & mask != 0)); }
    if let Some(kind)=display_type(path) {return Some(json!(d.int("particle_type")&(1<<(kind-4))!=0));}
    match path {
        "cache_frame_start" | "cache_frame_end" => Some(json!(d.int(path))),
        _ => None,
    }
}

pub(in crate::dom) fn set_setting(e: &mut NativeEngine, h: Handle, path: &str, value: &Value) -> Result<bool> {
    if cache_mask(path).is_some() || is_grid(path) { return Err(ShimError::read_only(path)); }
    if let Some(kind)=display_type(path) {
        if value.as_bool().is_none() {return Err(ShimError::value("Expected a fluid particle display boolean"));}
        e.set_fluid_particle_system(h,kind,false)?;
        return Ok(true);
    }
    let domain = e.value(h)?;
    let raw = if let Some(values) = cache_enum(path) {
        let value = value.as_str().ok_or_else(|| ShimError::value("Expected a fluid cache enum identifier"))?;
        let raw = values.iter().find(|&&(_, name)| name == value).map(|&(raw, _)| raw)
            .ok_or_else(|| ShimError::value(format!("Unknown {path} value '{value}'")))?;
        if (path == "cache_particle_format" && raw != 1)
            || (matches!(path,"cache_data_format"|"cache_noise_format") && raw == 4
                && !["cache_data_format", "cache_noise_format"].iter().any(|p| domain.int(p) == 4))
        {
            return Err(ShimError::value(format!("'{value}' is unavailable for {path}")));
        }
        raw
    } else if matches!(path, "cache_frame_start" | "cache_frame_end") {
        let frame = value.as_i64().ok_or_else(|| ShimError::value("Expected a whole cache frame"))?
            .clamp(-1_048_574, 1_048_574);
        if path == "cache_frame_start" { frame.min(domain.int("cache_frame_end")) }
        else { frame.max(domain.int("cache_frame_start")) }
    } else {
        return Ok(false);
    };
    if path=="sndparticle_combined_export" {
        e.set_fluid_particle_system(h,raw,true)?;
    } else if domain.int(path) != raw {
        e.edit(|edit| {
            edit.int(h.key, path, raw)?;
            if path == "cache_type" { edit.int(h.key, "cache_flag", 0)?; }
            Ok(())
        })?;
    }
    Ok(true)
}

pub(in crate::dom) fn is_grid(path: &str) -> bool {
    matches!(path, "density_grid" | "velocity_grid" | "heat_grid" | "flame_grid" | "temperature_grid" | "color_grid")
}

pub(crate) struct FluidDisplayParticle {
    pub position:[f32;3],
    pub velocity:[f32;3],
    pub size:f32,
}

impl NativeEngine {
    pub(crate) fn fluid_display_particles(&self,system:Handle,frame:i32,scale:[f32;3])->Result<Vec<FluidDisplayParticle>> {
        if !implicit_external_reads_allowed() {return Ok(Vec::new());}
        let ps=self.value(system)?;
        let part=ps.follow("part").ok_or_else(||ShimError::missing("fluid particle settings"))?;
        let Some(channels)=fluid_channels(part.int("type")) else {return Ok(Vec::new());};
        let object=self.handle(Key::id(system.owner()))?;
        let domain=self.value(self.fluid_cache_settings(object)?)?;
        if domain.int("particle_type")&channels!=channels {return Ok(Vec::new());}
        let path=self.file_path();
        let dir=Path::new(&path).parent().unwrap_or_else(||Path::new("."));
        let Some(playback)=Playback::open(dir,domain,frame,self.doc.eval_cache.fluid_replay_frame(domain)).map_err(ShimError::value)? else {return Ok(Vec::new());};
        let parts=match playback.particles(domain,channels==1) {
            Ok(parts) if !parts.is_empty()=>parts,
            Ok(_)=>return Ok(Vec::new()),
            Err(e) if e.kind()==io::ErrorKind::NotFound=>return Ok(Vec::new()),
            Err(e)=>return Err(ShimError::value(e)),
        };
        let c=playback.config;
        let world=Mat4::from_cols_array(&self.object_world_matrix(object)?);
        let scale=Vec3::from_array(scale);
        let p0=Vec3::from_array(c.p0);
        let p1=Vec3::from_array(c.p1);
        let base=Vec3::from_array(c.base_dims.map(|d|d as f32));
        let dims=Vec3::from_array(c.dims.map(|d|d as f32));
        let low=Vec3::from_array(c.min.map(|d|d as f32));
        let high=Vec3::from_array(c.max.map(|d|d as f32));
        let cell=(p1-p0)/base*scale;
        let span=((p0+cell*high)-(p0+cell*low)).max_element();
        let upres=if channels==1 {1.}else{(domain.int("particle_scale") as f32).max(1.)};
        let center=dims*(0.5*upres);
        let stretch=scale.abs().recip()*(span/upres);
        let offset=(p1-0.5*(p1-p0))*scale;
        let channels=channels as i32;
        let matches=|p:&ba_manta::Particle| p.flags&0x1e&!channels==0 && p.flags&(1<<10)==0;
        let total=if channels==1 {parts.len()}else{
            parts.iter().map(|p|(p.flags&channels).count_ones() as usize).sum()
        };
        let percent=part.int("disp").clamp(0,100) as usize;
        let count=total/100*percent+total%100*percent/100;
        let mut points=Vec::with_capacity(count);
        let seed=ps.int("seed");
        let mut rng=Rng::from_random(31_415_926u32.wrapping_add(frame as u32).wrapping_add(seed as u32));
        for (i,p) in parts.iter().enumerate() {
            if points.len()==count {break;}
            if percent<100 && f64::from(rng.get_uint32())/2_147_483_648.>percent as f64/100. {continue;}
            if !matches(p) {continue;}
            let cell_position=(Vec3::from_array(p.position)-center)*c.dx;
            let position=world.transform_point3(cell_position*stretch)+offset;
            let velocity=Vec3::from_array(p.velocity)*c.dx;
            let size=part.float("size")*(1.-part.float("randsize")*psys_frand(seed,i as u32+1));
            points.push(FluidDisplayParticle{position:position.to_array(),velocity:velocity.to_array(),size});
        }
        Ok(points)
    }

    /// The current cached frame's RNA grid. File scripts with implicit I/O
    /// disabled see the same empty array as a domain without a cache.
    pub fn fluid_rna_grid(&self, domain: Handle, property: &str) -> Result<Option<Vec<f32>>> {
        let d = self.value(domain)?;
        if d.ty() != "FluidDomainSettings" || !is_grid(property) { return Ok(None); }
        if !implicit_external_reads_allowed() { return Ok(Some(Vec::new())); }
        let frame = self.value(self.active_scene()?)?.int("r.cfra") as i32;
        let path = self.file_path();
        let dir = Path::new(&path).parent().unwrap_or_else(||Path::new("."));
        let values = Playback::open(dir,d,frame,self.doc.eval_cache.fluid_replay_frame(d)).and_then(|p| match p {
            Some(p) => p.rna_grid(d,property),
            None => Ok(Vec::new()),
        }).map_err(ShimError::value)?;
        Ok(Some(values))
    }

    pub fn fluid_input_mesh(&self, object: Handle, modifier: Handle) -> Result<ba_blend::mesh::Mesh> {
        crate::blend_bridge::mesh_before_modifier(self.document(), object.old(), modifier.old())
            .map_err(ShimError::value)
    }

    pub fn fluid_cache_settings(&self, object: Handle) -> Result<Handle> {
        let modifier = self.modifiers(object)?.into_iter().find(|&m| self.modifier_kind(m).ok() == Some("FLUID"))
            .ok_or_else(||ShimError::value("No Fluid modifier found"))?;
        self.ptr(modifier,"domain")?.ok_or_else(||ShimError::value("Invalid domain"))
    }

    pub fn fluid_replay_domains(&self)->Result<std::sync::Arc<[(Handle,Handle)]>> {
        let scene=self.active_scene()?;
        let rev=self.authored_rev();
        let mut cached=self.doc.cache.fluid_replay_domains.lock().unwrap_or_else(|e|e.into_inner());
        if let Some((s,r,entries))=&*cached && *s==scene && *r==rev {
            return Ok(entries.clone());
        }
        let mut entries=Vec::new();
        if let Some(collection)=self.ptr(scene,"master_collection")? {
            for object in self.collection_items(collection,"all_objects")? {
                for modifier in self.modifiers(object)? {
                    let value=self.value(modifier)?;
                    if value.ty()!="FluidModifierData" || value.int("modifier.mode")&1==0 {continue;}
                    if let Some(domain)=self.ptr(modifier,"domain")? && self.value(domain)?.int("cache_type")==0 {
                        entries.push((object,domain));
                    }
                }
            }
        }
        let entries:std::sync::Arc<[(Handle,Handle)]>=entries.into();
        self.doc.cache.fluid_replay.lock().unwrap_or_else(|e|e.into_inner())
            .retain(|h,_|entries.iter().any(|&(_,d)|d==*h));
        *cached=Some((scene,rev,entries.clone()));
        Ok(entries)
    }

    pub fn remember_fluid_frame(&self,domain:Handle,frame:i32)->Result<()> {
        self.doc.eval_cache.remember_fluid_frame(self.value(domain)?,frame);
        Ok(())
    }

    /// The evaluator owns playback; the commands layer owns the live solver of each domain.
    pub fn take_fluid_replay<T:Send+'static>(&self,domain:Handle)->Option<T> {
        self.doc.cache.fluid_replay.lock().unwrap_or_else(|e|e.into_inner()).remove(&domain)?
            .downcast().ok().map(|value|*value)
    }

    pub fn store_fluid_replay<T:Send+'static>(&self,domain:Handle,value:Option<T>) {
        let mut replay=self.doc.cache.fluid_replay.lock().unwrap_or_else(|e|e.into_inner());
        if let Some(value)=value {replay.insert(domain,Box::new(value));} else {replay.remove(&domain);}
    }

    pub fn fluid_cache_set_baking(&mut self,domain:Handle,layers:u8,baking:bool)->Result<()> {
        self.writable(domain)?;
        let d=self.value(domain)?;
        if d.ty()!="FluidDomainSettings" {return Err(ShimError::value("Invalid domain"));}
        let current=d.int("cache_flag");
        let mut state=current;
        for i in (0..5).filter(|&i|layers&(1<<i)!=0) {
            if baking {
                state=(state&!((1<<(i*2+1))|(1<<(10+i))))|(1<<(i*2));
            } else {
                state&=!(1<<(i*2));
            }
        }
        if state!=current {self.edit(|e|e.int(domain.key,"cache_flag",state))?;}
        Ok(())
    }

    pub fn fluid_cache_set_state(&mut self, domain: Handle, layers: u8, pause: i32, free: bool, range: Option<(i32,i32)>, config: Option<&Configuration>) -> Result<()> {
        self.writable(domain)?;
        let d = self.value(domain)?;
        if d.ty()!="FluidDomainSettings" {return Err(ShimError::value("Invalid domain"));}
        let endian=d.header().endian;
        let mut cache=d.int("cache_flag");
        for i in 0..5 { if layers&(1<<i)!=0 {
            cache &= !((1<<(2*i)) | (1<<(2*i+1)) | (1<<(10+i)));
            if !free {cache |= 1<<(2*i+1);}
        } }
        self.edit(|e| {
            e.int(domain.key,"cache_flag",cache)?;
            if free {
                for (i,f) in PAUSE_FIELDS.iter().enumerate() {
                    if layers&(1<<i)!=0 {e.int(domain.key,f,0)?;}
                }
            } else {
                e.int(domain.key,PAUSE_FIELDS[layers.trailing_zeros() as usize],i64::from(pause))?;
            }
            if let Some((start,end))=range {
                e.int(domain.key,"cache_frame_start",i64::from(start))?;
                e.int(domain.key,"cache_frame_end",i64::from(end))?;
            }
            if let Some(c)=config {
                e.int(domain.key,"active_fields",i64::from(c.active_fields))?;
                for (name,values) in [("res",c.dims.map(|x|x as i32)),("base_res",c.base_dims.map(|x|x as i32)),("res_min",c.min),("res_max",c.max)] {
                    for (dest,v) in e.field(domain.key,name)?.chunks_exact_mut(4).zip(values) {
                        dest.copy_from_slice(&match endian {ba_blend::Endian::Little=>v.to_le_bytes(),ba_blend::Endian::Big=>v.to_be_bytes()});
                    }
                }
                let sizes:[f32;3]=std::array::from_fn(|a|(c.p1[a]-c.p0[a])/c.base_dims[a] as f32);
                for (name,values) in [("p0",c.p0),("p1",c.p1),("dp0",c.dp0),("cell_size",sizes),("active_color",c.color)] {e.floats(domain.key,name,&values)?;}
                e.floats(domain.key,"obmat",&c.matrix)?;
                e.floats(domain.key,"dx",&[c.dx])?;
            }
            Ok(())
        })
    }
}

pub struct FluidPhysicsInputs<'a> {
    file:&'a ba_blend::Blend<'a>,
    dir:&'a Path,
    emitters:HashMap<u64,PhysicsParticles<'a>>,
    effectors:Option<DeformableFields<'a>>,
    history:Option<PhysicsHistory<'a>>,
    prepared:Option<f32>,
}

impl<'a> FluidPhysicsInputs<'a> {
    pub fn new(file:&'a ba_blend::Blend<'a>,dir:&'a Path,object:Handle,domain:Handle,use_fields:bool)->Self {
        let effectors=if use_fields {
            let scene=file.ids("GLOB").next().and_then(|v|v.follow("curscene")).or_else(||file.ids("SC").next());
            let members=scene.and_then(crate::blend_bridge::members);
            let objects=file.objects().filter(|o|!o.hide_viewport && members.as_ref().is_none_or(|set|set.contains(&o.old)));
            let weights=file.get(domain.old()).and_then(|v|v.follow("effector_weights"));
            let fields=DeformableFields::fluid(file,object.old(),weights,objects,dir,&mut Vec::new());
            fields.has_effectors().then_some(fields)
        } else {None};
        Self{file,dir,emitters:HashMap::new(),effectors,history:None,prepared:None}
    }

    pub fn sample_particles(&mut self,system:Handle,frame:f32,accept:impl FnOnce(&mut dyn Iterator<Item=([f32;3],[f32;3])>))->Result<()> {
        use std::collections::hash_map::Entry;
        let sampler=match self.emitters.entry(system.old()) {
            Entry::Occupied(entry)=>entry.into_mut(),
            Entry::Vacant(entry)=>{
                let file=self.file;
                let record=file.get(system.old()).filter(|v|v.ty()=="ParticleSystem").ok_or_else(||ShimError::missing("particle flow system"))?;
                let owner=file.object(system.owner()).ok_or_else(||ShimError::missing("particle emitter"))?;
                entry.insert(PhysicsParticles::new(file,self.dir,owner,record))
            }
        };
        sampler.sample(frame,|rows|{
            let mut alive=rows.iter().filter(|p|p.alive==Alive::Alive).map(|p|(p.position.to_array(),p.velocity.to_array()));
            accept(&mut alive);
        }).map_err(ShimError::value)
    }

    pub fn force_sampler(&mut self,frame:f32)->Result<Option<impl FnMut(usize,Vec3,Vec3)->Vec3 + '_>> {
        let Some(fields)=&mut self.effectors else{return Ok(None);};
        if self.prepared!=Some(frame) {
            let history=self.history.get_or_insert_with(||PhysicsHistory::new(self.file,self.dir));
            let pose=history.sample(frame).map_err(ShimError::value)?;
            fields.prepare_at(self.file,&pose,frame).map_err(ShimError::value)?;
            self.prepared=Some(frame);
        }
        Ok(Some(move |index,position,velocity|fields.sample_fluid(index,position,velocity)))
    }
}

pub(crate) struct Playback {
    pub config: Configuration,
    pub root: PathBuf,
    pub frame: i32,
    legacy_format: bool,
}

impl Playback {
    pub(crate) fn volume_format(&self,domain:ba_blend::Value<'_>,noise:bool)->i64 {
        domain.int(if self.legacy_format && noise {"cache_noise_format"}else{"cache_data_format"})
    }
    pub fn path(&self, layer: &str, name: &str, format: &str) -> PathBuf {
        frame_path(&self.root,layer,name,self.frame,format)
    }
    pub fn open(base:&Path, domain:ba_blend::Value<'_>, frame:i32, fallback:Option<i32>) -> std::io::Result<Option<Self>> {
        let replay=domain.int("cache_type")==0;
        let frame=i64::from(frame)-if replay {0}else{domain.int("cache_frame_offset")};
        let raw=domain.string("cache_directory");
        let frames=domain.int("cache_frame_start")..=domain.int("cache_frame_end");
        if !frames.contains(&frame) {return Ok(None);}
        let root=if raw.is_empty(){base.join("cache_fluid")}else{base.join(raw.strip_prefix("//").unwrap_or(raw))};
        let fallback=fallback.filter(|&f|replay && i64::from(f)!=frame && frames.contains(&i64::from(f)));
        for frame in std::iter::once(frame as i32).chain(fallback) {
            let path=frame_path(&root,"config","config",frame,"uni");
            match external_path(&path).and_then(|p|Configuration::read_with_legacy_format(p.as_ref())) {
                Ok((config,legacy_format))=>return Ok(Some(Self{config,root,frame,legacy_format})),
                Err(e) if e.kind()==io::ErrorKind::NotFound=>(),
                Err(e)=>return Err(e),
            }
        }
        Ok(None)
    }

    fn particles(&self,domain:ba_blend::Value<'_>,primary:bool)->io::Result<Vec<ba_manta::Particle>> {
        use cache::vdb::{Archive,PointCache};
        let format=domain.int(if self.legacy_format && !primary {"cache_particle_format"}else{"cache_data_format"});
        let (layer,archive,positions,velocity,kind)=if primary {
            ("data","fluid_data","pp","pVel",PointCache::Primary{apic:domain.int("simulation_method")==2})
        }else{("particles","fluid_particles","ppSnd","pVelSnd",PointCache::Secondary)};
        if format==2 {
            let path=self.path(layer,archive,"vdb");
            let archive=Archive::open(&external_path(&path)?)?;
            return Ok(archive.particles(kind)?.unwrap_or_default());
        }
        let ext=if format==4 {"raw"}else{"uni"};
        let positions=self.path(layer,positions,ext);
        let vel=self.path(layer,velocity,ext);
        cache::read_particles(&external_path(&positions)?,Some(&external_path(&vel)?),None)
    }

    fn rna_grid(&self, domain: ba_blend::Value<'_>, property: &str) -> io::Result<Vec<f32>> {
        let velocity = property=="velocity_grid";
        if domain.int("type")!=0 && !velocity { return Ok(Vec::new()); }
        let heat = property=="heat_grid";
        let high = !velocity && !heat && domain.int("flags")&2!=0;
        let (layer,archive) = if high {("noise","fluid_noise")} else {("data","fluid_data")};
        let scale = if high {usize::try_from(domain.int("noise_scale")).unwrap_or(1).max(1)} else {1};
        let dims = self.config.dims.map(|d|d.saturating_mul(scale));
        let count = dims.into_iter().try_fold(1usize,usize::checked_mul)
            .ok_or_else(||io::Error::new(io::ErrorKind::InvalidData,"fluid cache grid size overflow"))?;
        let format=self.volume_format(domain,high);
        let read_file = |name: &str, ext: &str| {
            let path = self.path(layer,name,ext);
            external_path(&path).map(|path|path.into_owned())
        };
        let missing = |e:&io::Error| e.kind()==io::ErrorKind::NotFound;
        let vdb = if format==2 {
            match read_file(archive,"vdb").and_then(|path|cache::vdb::Archive::open(&path)) {
                Ok(vdb)=>Some(vdb),
                Err(e) if missing(&e)=>return Ok(Vec::new()),
                Err(e)=>return Err(e),
            }
        } else {None};
        let scalar = |name:&str,vdb_name:&str| -> io::Result<Option<Vec<f32>>> {
            if let Some(vdb)=&vdb {
                let grid=vdb.scalar(vdb_name,dims)?;
                return if grid.is_none() && name!=vdb_name {vdb.scalar(name,dims)} else {Ok(grid)};
            }
            let result=if format==4 {
                read_file(name,"raw").and_then(|path|cache::read_raw_scalar(&path,dims,count))
            } else {read_file(name,"uni").and_then(|path|cache::read_scalar_bounded(&path,count))};
            match result {
                Ok((shape,grid)) if shape==dims => Ok(Some(grid)),
                Ok(_) => Err(io::Error::new(io::ErrorKind::InvalidData,"fluid cache grid resolution mismatch")),
                Err(e) if missing(&e)=>Ok(None),
                Err(e)=>Err(e),
            }
        };
        if velocity {
            if let Some(vdb)=&vdb {
                return Ok(vdb.vector("velocity",dims)?.unwrap_or_default().into_flattened());
            }
            let grid=if format==4 {
                read_file("vel","raw").and_then(|path|cache::read_raw_vector(&path,dims))
            } else {read_file("vel","uni").and_then(|path|cache::read_vector_bounded(&path,count))};
            return match grid {
                Ok((shape,values)) if shape==dims => Ok(values.into_flattened()),
                Ok(_) => Err(io::Error::new(io::ErrorKind::InvalidData,"fluid cache velocity resolution mismatch")),
                Err(e) if missing(&e)=>Ok(Vec::new()),
                Err(e)=>Err(e),
            };
        }
        if heat {
            let mut grid=scalar("heat","temperature")?.unwrap_or_default();
            grid.iter_mut().for_each(|v|*v*=0.5);
            return Ok(grid);
        }
        let density_name=if high {"density_noise"} else {"density"};
        let flame_name=if high {"flame_noise"} else {"flame"};
        if property=="density_grid" {
            return Ok(scalar(density_name,density_name)?.unwrap_or_default());
        }
        if property=="flame_grid" || property=="temperature_grid" {
            let Some(mut grid)=scalar(flame_name,flame_name)? else {
                return Ok(scalar(density_name,density_name)?.map(|mut d| {d.fill(0.);d}).unwrap_or_default());
            };
            if property=="temperature_grid" {
                let ignition=domain.float("flame_ignition");
                let delta=domain.float("flame_max_temp")-ignition;
                grid.iter_mut().for_each(|x| *x=if *x>0.01 {ignition+*x*delta} else {0.});
            }
            return Ok(grid);
        }
        let Some(density)=scalar(density_name,density_name)? else {return Ok(Vec::new());};
        let names=if high {["color_r_noise","color_g_noise","color_b_noise"]} else {["color_r","color_g","color_b"]};
        let fixed=self.config.color;
        let Some(red)=scalar(names[0],names[0])? else {
            return Ok(vec![[fixed[0],fixed[1],fixed[2],1.];density.len()].into_flattened());
        };
        let green=scalar(names[1],names[1])?
            .ok_or_else(||io::Error::new(io::ErrorKind::InvalidData,"missing fluid cache green channel"))?;
        let blue=scalar(names[2],names[2])?
            .ok_or_else(||io::Error::new(io::ErrorKind::InvalidData,"missing fluid cache blue channel"))?;
        let rgba:Vec<_>=density.into_iter().zip(red).zip(green).zip(blue)
            .map(|(((a,r),g),b)|[a*r,a*g,a*b,a]).collect();
        Ok(rgba.into_flattened())
    }
}
