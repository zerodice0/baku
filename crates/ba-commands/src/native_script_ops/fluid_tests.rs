use super::*;
use std::time::{Duration,Instant};

const FLUID:&str="const ob=D.objects.get('Domain'), d=ob.modifiers.get('Fluid').domain_settings; C.view_layer.objects.active=ob;";
const FIXTURE:&str=r#"
    const domain=D.objects.get('Cube'); domain.name='Domain';
    const mod=domain.modifiers.new('Fluid','FLUID'); mod.fluid_type='DOMAIN';
    const d=mod.domain_settings; d.cache_type='ALL'; d.cache_data_format='UNI';
    d.resolution_max=24; d.cache_frame_end=120;
    bpy.ops.mesh.primitive_cube_add({size:0.7,location:[0,0,-0.3]});
    const source=C.view_layer.objects.active;
    const flow=source.modifiers.new('Flow','FLUID'); flow.fluid_type='FLOW';
    flow.flow_settings.flow_type='SMOKE'; flow.flow_settings.flow_behavior='INFLOW';
    C.scene.frame_set(1);
"#;

#[track_caller]
fn rooted(bench:&mut Bench,code:&str)->Value {
    let root=bench.scratch.path().to_owned();
    bench.request(json!({"code":code,"root":root})).unwrap_or_else(|e|panic!("{}",e.message))["result"].clone()
}

#[test]
fn fluid_modal_bake_pauses_and_resumes() {
    let mut bench=Bench::new();
    rooted(&mut bench,&format!("{FIXTURE} d.resolution_max=16; d.cache_resumable=true; d.cache_directory=fs.stat('.').path+'/modal-fluid';"));
    bench.engine.set_screen_editor_attached(true);
    let start=format!("{FLUID} return [Array.from(bpy.ops.fluid.bake_all('INVOKE_DEFAULT')),d.is_cache_baking_data,d.has_cache_baked_data];");
    let pause=format!("{FLUID} return Array.from(bpy.ops.fluid.pause_bake());");
    let ready=|bench:&mut Bench,frame:u32| {
        let config=bench.scratch.path().join(format!("modal-fluid/config/config_{frame:04}.uni"));
        let deadline=Instant::now()+Duration::from_secs(15);
        loop {
            bench.engine.session_jobs_poll().unwrap();
            if config.is_file() {break;}
            assert!(Instant::now()<deadline && bench.engine.session_job_running("fluid.bake_all"),"no committed cache frame {frame}");
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    let stop=|bench:&mut Bench| {
        assert_eq!(bench.result(&pause),json!(["FINISHED"]));
        let deadline=Instant::now()+Duration::from_secs(15);
        while bench.engine.session_job_running("fluid.bake_all") {
            bench.engine.session_jobs_poll().unwrap();
            assert!(Instant::now()<deadline,"fluid bake did not observe pause");
            std::thread::sleep(Duration::from_millis(10));
        }
        let value=bench.result(&format!("{FLUID} return [d.is_cache_baking_data,d.has_cache_baked_data,d.cache_frame_pause_data];"));
        assert_eq!(value[0],false);
        assert_eq!(value[1],true);
        let frame=value[2].as_u64().unwrap() as u32;
        assert!((1..120).contains(&frame),"pause did not stop before the last frame: {frame}");
        frame
    };
    assert_eq!(rooted(&mut bench,&start),json!([["RUNNING_MODAL"],true,false]));
    ready(&mut bench,1);
    let pause_frame=stop(&mut bench);
    assert_eq!(rooted(&mut bench,&start),json!([["RUNNING_MODAL"],true,false]));
    ready(&mut bench,pause_frame+1);
    assert!(stop(&mut bench)>pause_frame);
}

#[test]
fn fluid_replay_only_writes_sequential_frames_and_preserves_preview_on_gaps() {
    let mut bench=Bench::new();
    rooted(&mut bench,&format!("{FIXTURE} d.cache_frame_end=4; d.cache_resumable=false; d.cache_type='REPLAY';"));
    let read=|bench:&mut Bench,cache:&str,frames:&str|rooted(bench,&format!(r#"
        {FLUID}
        d.cache_directory=fs.stat('.').path+'/{cache}';
        const rows=[];
        for(const frame of [{frames}]) {{
            C.scene.frame_set(frame);
            const density=d.density_grid;
            rows.push([density.reduce((sum,x)=>sum+x,0),d.has_cache_baked_data]);
        }}
        return rows;
    "#));
    let jumped=read(&mut bench,"jumped","1,3,2,3,4,1,4");
    let first=jumped[0][0].as_f64().unwrap();
    assert!(first>0.);
    for row in jumped.as_array().unwrap() {assert_eq!(*row,json!([first,false]));}
    let root=bench.scratch.path();
    assert!(root.join("jumped/config/config_0001.uni").is_file());
    assert!((2..=4).all(|f|!root.join(format!("jumped/config/config_{f:04}.uni")).exists()));
    let sequential=read(&mut bench,"sequential","1,2,3,4,2,3,4");
    assert_eq!(sequential[0][0],first);
    assert!(sequential[3][0].as_f64().unwrap()>first);
    assert_eq!(sequential[1],sequential[4]);
    assert_eq!(sequential[2],sequential[5]);
    assert_eq!(sequential[3],sequential[6]);
    let root=bench.scratch.path();
    assert!((1..=4).all(|f|root.join(format!("sequential/config/config_{f:04}.uni")).is_file()));
    assert!(!root.join("sequential/data/densityIn_0004.uni").exists());
}

#[test]
fn fluid_debug_export_uses_live_domain_settings_and_is_freed_with_data() {
    let mut bench=Bench::new();
    let value=rooted(&mut bench,&format!(r#"
      {FIXTURE}
      d.cache_directory=fs.stat('.').path+"/domain'cache"; d.cache_frame_end=2;
      d.resolution_max=12; d.export_manta_script=true; C.view_layer.objects.active=domain;
      const status=Array.from(bpy.ops.fluid.bake_all());
      const path="domain'cache/script/smoke_script.py";
      const code=fs.read(path);
      const clear=Array.from(bpy.ops.fluid.free_all());
      return [status, code.includes("vec3(12, 12, 12)"),code.includes("def smoke_adaptive_step_"),
              code.includes("domain\\'cache"),code.includes("file_format_data      = '.uni'"),clear,fs.exists(path)];
    "#));
    assert_eq!(value,json!([["FINISHED"],true,true,true,true,["FINISHED"],false]));
}

#[test]
fn fluid_combined_display_accepts_all_secondary_particle_types() {
    let mut bench=Bench::new();
    let value=bench.result(&format!(r#"
        {FIXTURE}
        d.domain_type='LIQUID';
        d.use_spray_particles=true;
        d.use_foam_particles=true;
        d.use_bubble_particles=true;
        d.sndparticle_combined_export='SPRAY_FOAM_BUBBLES';
        return [d.sndparticle_combined_export,Array.from(domain.particle_systems,s=>s.settings.type)];
    "#));
    assert_eq!(value[0],"SPRAY_FOAM_BUBBLES");
    assert_eq!(value[1],json!(["FLIP","SPRAYFOAMBUBBLE"]));
}
