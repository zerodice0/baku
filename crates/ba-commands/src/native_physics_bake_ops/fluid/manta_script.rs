use super::{Mode,Plan};
use ba_blend::Value;
use std::{fs::File, io::{self,BufWriter,Write}, path::Path};

#[path="manta_script_fragments.rs"]
mod fragments;

pub(super) fn write(path:&Path, root:&Path, d:Value<'_>, plan:&Plan, frames:[i32;2], guide_dims:[usize;3])->io::Result<()> {
    let s=&plan.settings;
    let c=&plan.config;
    let flag=|bit:u32|plan.flags&(1_i64<<bit)!=0_i64;
    let active=|bit:u32|c.active_fields&(1_i32<<bit)!=0_i32;
    let gas=s.mode==Mode::Gas;
    let conditions=|part:&str|match part {
        ""=>true,"noise"=>flag(1),"heat"=>active(0),"fire"=>active(1),"colors"=>active(2),
        "obstacle"=>active(4),"guiding"=>flag(10),"invel"=>active(6),"outflow"=>active(7),
        "mesh"=>flag(9),"fractions"=>flag(13),"viscosity"=>flag(17),
        "drops || bubble || floater || tracer"=>plan.parts!=0,
        _=>unreachable!("unknown Mantaflow template condition"),
    };
    let open=s.closed.iter().zip(['x','X','y','Y','z','Z']).filter_map(|(&closed,side)|(!closed).then_some(side)).collect::<String>();
    let res=c.base_dims.into_iter().max().unwrap_or(1);
    let dim=d.int("solver_res");
    let resolution=|dims:[usize;3],axis:usize| if dim==2 {match axis {0=>dims[0],1=>dims[2],_=>1}} else {dims[axis]};
    let python_bool=|v|if v {"True"}else{"False"};
    let axis=|k:&str|match k.as_bytes().last() {Some(b'X')=>0,Some(b'Y')=>1,_=>2};
    let fmt=|x:f32|format!("{x:.6}");
    let resolution_key=|key:&str,dims,prefix:&str|key.strip_prefix(prefix).filter(|k|matches!(*k,"X"|"Y"|"Z")).map(|_|resolution(dims,axis(key)).to_string());
    let template_value=|key:&str|->io::Result<String> {
        if let Some(name)=fragments::stock_name(key) {return Ok(name.to_owned());}
        let dims=if s.adaptive.is_some() {[1;3]}else{c.dims};
        if let Some(n)=resolution_key(key,dims,"RES").or_else(||resolution_key(key,guide_dims,"GUIDING_RES")) {return Ok(n);}
        if let Some(a)=key.strip_prefix("BASE_RES").filter(|a|matches!(*a,"X"|"Y"|"Z")) {
            return Ok(c.base_dims[axis(a)].to_string());
        }
        if let Some(a)=key.strip_prefix("MIN_RES").filter(|a|matches!(*a,"X"|"Y"|"Z")) {
            return Ok(c.min[axis(a)].to_string());
        }
        let boolean=match key {
            "CACHE_RESUMABLE"=>Some(flag(16)),"DOMAIN_CLOSED"=>Some(open.is_empty()),
            "DELETE_IN_OBSTACLE"=>Some(s.delete_in_obstacle),"USING_ADAPTIVETIME"=>Some(flag(8)),
            "USING_APIC"=>Some(s.mode==Mode::Apic),"USING_COLORS"=>Some(active(2)),
            "USING_DIFFUSION"=>Some(flag(15)),"USING_DISSOLVE"=>Some(flag(2)),"USING_FIRE"=>Some(active(1)),
            "USING_FRACTIONS"=>Some(flag(13)),"USING_GUIDING"=>Some(flag(10)),"USING_HEAT"=>Some(active(0)),
            "USING_IMPROVED_MESH"=>Some(plan.mesh.improved.is_some()),"USING_INVEL"=>Some(active(6)),
            "USING_LIQUID"=>Some(!gas),"USING_LOG_DISSOLVE"=>Some(flag(3)),"USING_MESH"=>Some(flag(9)),
            "USING_NOISE"=>Some(flag(1)),"USING_OBSTACLE"=>Some(active(4)),"USING_OUTFLOW"=>Some(active(7)),
            "USING_SMOKE"=>Some(gas),"USING_SNDPARTS"=>Some(plan.parts!=0),"USING_SPEEDVECTORS"=>Some(flag(11)),
            "USING_VISCOSITY"=>Some(flag(17)),"SNDPARTICLE_BOUNDARY_PUSHOUT"=>Some(plan.secondary.push_out),_=>None,
        };
        if let Some(b)=boolean {return Ok(python_bool(b).to_owned());}
        let text=match key {
            "ID"=>"1".to_owned(),"TIME_PER_FRAME"=>"0.000000".to_owned(),"TIME_TOTAL"=>"0.000000".to_owned(),
            "CURRENT_FRAME"|"START_FRAME"=>frames[0].to_string(),"END_FRAME"=>frames[1].to_string(),
            "CACHE_DATA_FORMAT"=>format!(".{}",if plan.vdb {"vdb"}else{plan.layer_ext}),
            "CACHE_MESH_FORMAT"=>if plan.obj {".obj"}else{".bobj.gz"}.to_owned(),
            "CACHE_DIR"=>escape_path(root),"BOUND_CONDITIONS"=>open.clone(),
            "SOLVER_DIM"=>dim.to_string(),"RES"=>res.to_string(),
            "COMPRESSION_OPENVDB"=>match plan.vdb_options.compression {
                ba_fluid_gpu::vdb_writer::VdbCompression::Zip=>"Compression_Zip",
                ba_fluid_gpu::vdb_writer::VdbCompression::None=>"Compression_None",
                ba_fluid_gpu::vdb_writer::VdbCompression::Blosc=>"Compression_Blosc",
            }.to_owned(),
            "PRECISION_OPENVDB"=>match plan.point_precision {
                ba_manta::cache::vdb::PointPrecision::Full=>"Precision_Full",
                ba_manta::cache::vdb::PointPrecision::Half=>"Precision_Half",
                ba_manta::cache::vdb::PointPrecision::Mini=>"Precision_Mini",
            }.to_owned(),
            "DT"|"FRAME_LENGTH"=>fmt(s.frame_dt),"FLUID_DOMAIN_SIZE"=>fmt(plan.world_size),
            "GRAVITY_X"|"GRAVITY_Y"|"GRAVITY_Z"=>fmt(s.gravity[axis(key)]*(6.25*plan.world_size/res as f32)),
            "FLAME_SMOKE_COLOR_X"|"FLAME_SMOKE_COLOR_Y"|"FLAME_SMOKE_COLOR_Z"=>fmt(s.flame_color[axis(key)]),
            "FLUID_VISCOSITY"=>fmt(d.float("viscosity_base")*10f32.powf(-(d.int("viscosity_exponent") as f32))),
            "GUIDING_ALPHA"=>fmt(s.guide_strength),"GUIDING_BETA"=>s.guide_blur.to_string(),"GUIDING_FACTOR"=>fmt(s.guide_factor),
            _=>{
                let (field,integer)=match key {
                    "BOUNDARY_WIDTH"=>("boundary_width",true),"BUOYANCY_ALPHA"=>("alpha",false),
                    "BUOYANCY_BETA"=>("beta",false),"BURNING_RATE"=>("burning_rate",false),
                    "CFL"=>("cfl_condition",false),"CLIP_OPENVDB"=>("clipping",false),"DISSOLVE_SPEED"=>("diss_speed",true),
                    "FLAME_SMOKE"=>("flame_smoke",false),"FLAME_VORTICITY"=>("flame_vorticity",false),"FLIP_RATIO"=>("flip_ratio",false),
                    "FRACTIONS_DISTANCE"=>("fractions_distance",false),"FRACTIONS_THRESHOLD"=>("fractions_threshold",false),
                    "IGNITION_TEMP"=>("flame_ignition",false),"LIQUID_SURFACE_TENSION"=>("surface_tension",false),"MAX_TEMP"=>("flame_max_temp",false),
                    "MESH_CONCAVE_LOWER"=>("mesh_concave_lower",false),"MESH_CONCAVE_UPPER"=>("mesh_concave_upper",false),
                    "MESH_PARTICLE_RADIUS"=>("mesh_particle_radius",false),"MESH_SCALE"=>("mesh_scale",true),
                    "MESH_SMOOTHEN_NEG"=>("mesh_smoothen_neg",true),"MESH_SMOOTHEN_POS"=>("mesh_smoothen_pos",true),
                    "NOISE_POSSCALE"=>("noise_pos_scale",false),"NOISE_SCALE"=>("noise_scale",true),"NOISE_TIMEANIM"=>("noise_time_anim",false),
                    "PARTICLE_BAND_WIDTH"=>("particle_band_width",false),"PARTICLE_MAXIMUM"=>("particle_maximum",true),
                    "PARTICLE_MINIMUM"=>("particle_minimum",true),"PARTICLE_NUMBER"=>("particle_number",true),
                    "PARTICLE_RADIUS"=>("particle_radius",false),"PARTICLE_RANDOMNESS"=>("particle_randomness",false),
                    "PARTICLE_SCALE"=>("particle_scale",true),"PP_PARTICLE_MAXIMUM"=>("sys_particle_maximum",true),
                    "SNDPARTICLE_K_B"=>("sndparticle_k_b",false),"SNDPARTICLE_K_D"=>("sndparticle_k_d",false),
                    "SNDPARTICLE_K_TA"=>("sndparticle_k_ta",true),"SNDPARTICLE_K_WC"=>("sndparticle_k_wc",true),
                    "SNDPARTICLE_L_MAX"=>("sndparticle_l_max",false),"SNDPARTICLE_L_MIN"=>("sndparticle_l_min",false),
                    "SNDPARTICLE_POTENTIAL_RADIUS"=>("sndparticle_potential_radius",true),"SNDPARTICLE_UPDATE_RADIUS"=>("sndparticle_update_radius",true),
                    "SNDPARTICLE_TAU_MAX_K"=>("sndparticle_tau_max_k",false),"SNDPARTICLE_TAU_MAX_TA"=>("sndparticle_tau_max_ta",false),
                    "SNDPARTICLE_TAU_MAX_WC"=>("sndparticle_tau_max_wc",false),"SNDPARTICLE_TAU_MIN_K"=>("sndparticle_tau_min_k",false),
                    "SNDPARTICLE_TAU_MIN_TA"=>("sndparticle_tau_min_ta",false),"SNDPARTICLE_TAU_MIN_WC"=>("sndparticle_tau_min_wc",false),
                    "TIMESTEPS_MAX"=>("timesteps_maximum",true),"TIMESTEPS_MIN"=>("timesteps_minimum",true),"TIME_SCALE"=>("time_scale",false),
                    "VISCOSITY_VALUE"=>("viscosity_value",false),"VORTICITY"=>("vorticity",false),"WLT_STR"=>("noise_strength",false),
                    _=>return Err(io::Error::new(io::ErrorKind::InvalidData,format!("Unknown Mantaflow template parameter {key}"))),
                };
                if integer {d.int(field).to_string()} else {fmt(d.float(field))}
            }
        };
        Ok(text)
    };
    let mut output=BufWriter::new(File::create(path)?);
    let mut values=std::collections::HashMap::<&str,String>::new();
    for (index,&(condition,segments)) in (if gas {fragments::SMOKE}else{fragments::LIQUID}).iter().enumerate() {
        if !condition.split(" & ").all(conditions) {continue;}
        for segment in segments {
            for (i,part) in segment.split('$').enumerate() {
                if i%2==0 {output.write_all(part.as_bytes())?;}
                else if let Some(value)=values.get(part) {output.write_all(value.as_bytes())?;}
                else {
                    let value=template_value(part)?;
                    output.write_all(value.as_bytes())?;
                    values.insert(part,value);
                }
            }
        }
        if index==0 {
            // The standalone executable evaluates defines.py; importing its module does not.
             output.write_all(b"
GUI = globals().get('GUI', False)
Vec3Grid = VecGrid
FlagFluid, FlagObstacle, FlagInflow, FlagOutflow = 1, 2, 8, 16
IntRK4 = 2
PcMGDynamic, PcMGStatic = 2, 3
Compression_None, Compression_Zip, Compression_Blosc = 0, 1, 2
Precision_Full, Precision_Half, Precision_Mini = 0, 1, 2
")?;
        }
    }
    output.flush()
}

fn escape_path(path:&Path)->String {
    let text=path.to_string_lossy();
    let mut result=String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\\'=>result.push_str("\\\\"),'\''=>result.push_str("\\'"),'\n'=>result.push_str("\\n"),
            '\r'=>result.push_str("\\r"),'\0'=>result.push_str("\\x00"),_=>result.push(c),
        }
    }
    result
}
