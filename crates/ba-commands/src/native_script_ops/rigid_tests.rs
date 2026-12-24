use super::{Bench, json};

const AUTHOR_HELPERS: &str = r#"
bpy.ops.object.select_all({action:'SELECT'});
bpy.ops.object.delete();
function box(name, loc, dim=[.31,.28,.31], type='ACTIVE', shape='BOX', group=0) {
  const me = D.meshes.new(name);
  const corners = [[-1,-1,-1],[-1,-1,1],[-1,1,-1],[-1,1,1],[1,-1,-1],[1,-1,1],[1,1,-1],[1,1,1]];
  me.from_pydata(corners.map(p=>p.map((x,i)=>x*dim[i]/2)),[],[[0,2,6,4],[0,4,5,1],[0,1,3,2],[4,6,7,5],[2,3,7,6],[1,5,7,3]]);
  const ob=D.objects.new(name,me);
  C.scene.collection.objects.link(ob);
  ob.location=loc;
  C.view_layer.objects.active=ob;
  bpy.ops.rigidbody.object_add({type});
  ob.rigid_body.collision_shape=shape;
  ob.rigid_body.collision_collections=Array.from({length:20},(_,i)=>i===group);
  return ob;
}
function joint(name, loc, type, a, b, rot=[0,0,0], settings={}) {
  const ob=D.objects.new(name,null);
  C.scene.collection.objects.link(ob);
  ob.location=loc;
  ob.rotation_euler=rot;
  C.view_layer.objects.active=ob;
  bpy.ops.rigidbody.constraint_add({type});
  const c=ob.rigid_body_constraint;
  c.object1=a; c.object2=b;
  for (const k of Object.keys(settings)) c[k]=settings[k];
}
const anchor=(name,x,z=4)=>box(name,[x,0,z],undefined,'PASSIVE');
"#;

const AUTHOR: &str = r#"
const root=anchor('ChainAnchor',0), a=box('ChainA',[.6,0,3.65]), b=box('ChainB',[1.2,0,3.3]);
joint('PointA',[.3,0,3.825],'POINT',root,a);
joint('PointB',[.9,0,3.475],'POINT',a,b);
joint('Hinge',[4,0,4],'HINGE',anchor('DoorAnchor',4),box('Door',[4.6,0,4],[.9,.2,.5]),[Math.PI/2,0,0],{use_limit_ang_z:true, limit_ang_z_lower:-.4, limit_ang_z_upper:.4});
joint('Slider',[8.2,0,3.8],'SLIDER',anchor('DrawerAnchor',8),box('Drawer',[8.4,0,3.6],[.6,.4,.2]),[0,Math.PI/4,0],{use_limit_lin_x:true,limit_lin_x_lower:0,limit_lin_x_upper:.5});
const base=anchor('WheelAnchor',12), wheel=box('Wheel',[12.4,0,4],[.2,.5,.5],'ACTIVE','CYLINDER');
joint('Axle',[12.4,0,4],'HINGE',base,wheel,[0,Math.PI/2,0]);
joint('Motor',[12.4,0,4],'MOTOR',base,wheel,undefined,{use_motor_ang:true,motor_ang_target_velocity:2,motor_ang_max_impulse:1});
for (const [k,x] of [['SPRING1',16],['SPRING2',20]]) {
  joint(k+'Joint',[x,0,4],'GENERIC_SPRING',anchor(k+'Anchor',x,5),box(k,[x,0,4]),undefined,{spring_type:k,use_spring_z:true,spring_stiffness_z:25,spring_damping_z:.5,use_limit_lin_x:true,limit_lin_x_lower:0,limit_lin_x_upper:0,use_limit_lin_y:true,limit_lin_y_lower:0,limit_lin_y_upper:0});
}
joint('Fixed',[24,0,3.7],'FIXED',anchor('BreakAnchor',24),box('Break',[24,0,3.4]),undefined,{use_breaking:true,breaking_threshold:.02});
box('GroupFloor',[28,0,3],[2,2,.2],'PASSIVE','BOX',1);
box('GroupDrop',[28,0,4],undefined,'ACTIVE','BOX',2);
box('ContactFloor',[60,0,0],[3,3,.2],'PASSIVE');
box('ContactDrop',[60,0,1]);
const thrown=box('Throw',[32,0,4]);
for (const [frame,x] of [[1,32],[14,34]]) {
  thrown.rigid_body.kinematic=true;
  thrown.keyframe_insert('rigid_body.kinematic', -1, frame);
  thrown.location.x=x;
  thrown.keyframe_insert('location', -1, frame);
}
thrown.rigid_body.kinematic=false;
thrown.keyframe_insert('rigid_body.kinematic', -1, 15);
for (const curve of thrown.animation_data.action.fcurves) if(curve.data_path==='location') {
  for (const p of curve.keyframe_points) p.interpolation='LINEAR';
}
"#;
// Location samples measured with Blender 5.3.1 (6dba84d904e6), 24 FPS,
// 10 substeps and 10 solver iterations. The scene was stepped from frame 1.
const BLENDER: &[(&str, [[f64; 3]; 3])] = &[
    (
        "ChainA",
        [
            [0.409593463, 0.000000000, 3.495341301],
            [0.133738950, 0.000000000, 3.520004034],
            [0.308359385, 0.000000000, 3.477767467],
        ],
    ),
    (
        "ChainB",
        [
            [0.721828997, 0.000000000, 2.882930994],
            [-0.379849702, 0.000000000, 3.213608980],
            [0.405266404, 0.000000000, 2.792970419],
        ],
    ),
    (
        "Door",
        [
            [4.552459717, 0.000000000, 3.765929461],
            [4.552552700, 0.000000000, 3.766150236],
            [4.552562237, 0.000000000, 3.766173601],
        ],
    ),
    (
        "Drawer",
        [
            [8.746961594, 0.000000000, 3.253037930],
            [8.753553391, 0.000000000, 3.246446609],
            [8.753553391, 0.000000000, 3.246446609],
        ],
    ),
    (
        "Wheel",
        [
            [12.399999619, 0.000000000, 4.000000000],
            [12.399999619, 0.000000000, 4.000000000],
            [12.399999619, 0.000000000, 4.000000000],
        ],
    ),
    (
        "Break",
        [
            [24.000000000, 0.000000000, 2.713519573],
            [24.000000000, 0.000000000, -3.646440744],
            [24.000000000, 0.000000000, -25.279148102],
        ],
    ),
    (
        "Throw",
        [
            [33.384616852, 0.000000000, 4.000000000],
            [36.428146362, 0.000000000, 1.826016068],
            [40.806594849, 0.000000000, -13.597339630],
        ],
    ),
    (
        "SPRING1",
        [
            [16.000000000, 0.000000000, 3.488569021],
            [16.000000000, 0.000000000, 3.979937077],
            [16.000000000, 0.000000000, 3.967508554],
        ],
    ),
    (
        "SPRING2",
        [
            [20.000000000, 0.000000000, 3.516773462],
            [20.000000000, 0.000000000, 3.878934145],
            [20.000000000, 0.000000000, 3.798665047],
        ],
    ),
    (
        "GroupDrop",
        [
            [28.000000000, 0.000000000, 3.306076050],
            [28.000000000, 0.000000000, -3.070023060],
            [28.000000000, 0.000000000, -24.725931168],
        ],
    ),
    (
        "ContactDrop",
        [
            [60.000000000, 0.000000000, 0.306076050],
            [60.000286102, 0.000726350, 0.254999995],
            [60.000286102, 0.000728562, 0.254999995],
        ],
    ),
];

#[test]
fn parity_rigid_playback_against_blender() {
    let mut bench = Bench::new();
    bench.run(&[AUTHOR_HELPERS, AUTHOR].concat()).unwrap();
    let mut warnings = Vec::new();
    let replay = bench.engine.rigid_frames(&[10, 30, 60], &mut warnings);
    assert!(warnings.is_empty(), "{warnings:?}");
    let mut failures = Vec::new();
    let mut maximum = Vec::new();
    for (name, expected) in BLENDER {
        let mut max = 0.0_f64;
        let samples = &replay[*name];
        assert_eq!(samples.len(), 3, "{name}");
        for (i, matrix) in samples.iter().enumerate() {
            let xyz = [matrix[0][3], matrix[1][3], matrix[2][3]];
            let error = xyz
                .iter()
                .zip(expected[i])
                .map(|(a, b)| (a - b).powi(2))
                .sum::<f64>()
                .sqrt();
            let limit = if matches!(*name, "GroupDrop" | "Throw") {
                0.001
            } else {
                0.02
            };
            max = max.max(error);
            if error >= limit {
                failures.push(format!(
                    "{name} frame {}: {xyz:?} vs {:?}, {error}m",
                    [10, 30, 60][i],
                    expected[i]
                ));
            }
        }
        maximum.push((*name, max));
    }
    println!("Blender 5.3.1 max position errors (m): {maximum:?}");
    let mut max_wheel = 0.0_f64;
    for (i, m) in replay["Wheel"].iter().enumerate() {
        let expected = [-0.681020387, -2.347687004, 1.435498208][i];
        let error = (m[2][1].atan2(m[1][1]) - expected).abs();
        max_wheel = max_wheel.max(error);
        if error >= 0.02 {
            failures.push(format!("Wheel frame {}: {error}rad", [10, 30, 60][i]));
        }
    }
    println!("Blender 5.3.1 max wheel rotation error (rad): {max_wheel}");
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    let actual = bench.result("C.scene.frame_set(30); return D.objects.get('Drawer').matrix_world.to_translation().toArray();");
    let expected = replay["Drawer"][1];
    assert!((actual[0].as_f64().unwrap() - expected[0][3]).abs() < 1e-5);
}

#[test]
fn parity_rigid_operators_and_keyframes() {
    let mut bench = Bench::new();
    let out = bench.result(r#"
      bpy.ops.rigidbody.world_add();
      const first = C.scene.rigidbody_world;
      const defaults = [first.enabled,first.substeps_per_frame,first.solver_iterations,first.collection,first.point_cache.frame_end];
      bpy.ops.rigidbody.world_remove();
      const absent = C.scene.rigidbody_world;
      const cube = D.objects.get('Cube');
      C.view_layer.objects.active = cube;
      cube.select_set(true);
      bpy.ops.rigidbody.object_add();
      bpy.ops.rigidbody.shape_change({type:'BOX'});
      bpy.ops.rigidbody.mass_calculate({material:'Custom',density:2});
      const authored = [cube.rigid_body.collision_shape,cube.rigid_body.mass];
      bpy.ops.rigidbody.bake_to_keyframes({frame_start:1,frame_end:10,step:9});
      C.scene.frame_set(10);
      return [defaults, absent, authored, cube.rigid_body, cube.matrix_world.to_translation().z];
    "#);
    assert_eq!(out[0], json!([true, 10, 10, null, 250]));
    assert!(out[1].is_null());
    assert_eq!(out[2], json!(["BOX", 16]));
    assert!(out[3].is_null());
    assert!((out[4].as_f64().unwrap() + 0.693924).abs() < 1e-3);
}

#[test]
fn parity_rigid_compound_generic_and_piston_against_blender() {
    let mut bench = Bench::new();
    bench.run(&[AUTHOR_HELPERS,r#"
        const root = box('Compound',[0,0,2],[.5,.5,.5],'ACTIVE','COMPOUND');
        for (const [name,x] of [['L',-.4],['R',.4]]) {
            const child = box(name,[x,0,0],[.5,.5,.5]);
            child.parent = root;
            child.location = [x,0,0];
            child.scale = [2,2,2];
        }
        box('Floor',[0,0,0],[4,4,.2],'PASSIVE');
        const p=box('Piston',[10,0,3.8],[.5,.5,.5]);
        joint('PistonJoint',[10,0,3.9],'PISTON',box('PistonAnchor',[10,0,4],[.5,.5,.5],'PASSIVE'),p,
            [0,Math.PI/2,0],{use_limit_lin_x:true,limit_lin_x_lower:0,limit_lin_x_upper:.5});
        const g=box('Generic',[20,0,3.8],[.5,.5,.5]);
        joint('GenericJoint',[20,0,3.9],'GENERIC',box('GenericAnchor',[20,0,4],[.5,.5,.5],'PASSIVE'),g,
            [0,0,0],{use_limit_lin_x:true,limit_lin_x_lower:0,limit_lin_x_upper:0,
            use_limit_lin_y:true,limit_lin_y_lower:0,limit_lin_y_upper:0,
            use_limit_lin_z:true,limit_lin_z_lower:-.5,limit_lin_z_upper:0});
    "#].concat()).unwrap();
    let mut warnings = Vec::new();
    let solved = bench.engine.rigid_frames(&[10, 30, 60], &mut warnings);
    assert!(warnings.is_empty(), "{warnings:?}");
    assert!((solved["L"][0][2][3] - solved["Compound"][0][2][3]).abs() < 1e-6);
    for (object, expected) in [
        ("Compound", [1.306076050, 0.349999994, 0.349999994]),
        ("Piston", [3.301502228, 3.299999952, 3.299999952]),
        ("Generic", [3.301502228, 3.299999952, 3.299999952]),
    ] {
        let samples = &solved[object];
        assert_eq!(samples.len(), 3);
        for (sample, expected) in samples.iter().zip(expected) {
            assert!(
                (sample[2][3] - expected).abs() < 0.02,
                "{object}: {} vs {expected}",
                sample[2][3]
            );
        }
    }
}

#[test]
fn parity_rigid_wind_against_blender() {
    let mut bench = Bench::new();
    bench
        .run(
            r#"
        const cube = D.objects.get('Cube');
        C.view_layer.objects.active = cube;
        cube.location = [0, 0, 2];
        bpy.ops.rigidbody.object_add();
        cube.rigid_body.collision_shape = 'BOX';
        C.scene.use_gravity = false;
        bpy.ops.object.effector_add({type: 'WIND', location: [0, 0, 0]});
        C.object.field.strength = 24;
        C.object.field.flow = 0;
    "#,
        )
        .unwrap();
    let mut warnings = Vec::new();
    let solved = bench.engine.rigid_frames(&[10, 30, 60], &mut warnings);
    assert!(warnings.is_empty(), "{warnings:?}");
    let z = &solved["Cube"];
    assert_eq!(z.len(), 3);
    for (actual, expected) in z.iter().zip([2.070736408, 2.720695496, 4.928229332]) {
        assert!(
            (actual[2][3] - expected).abs() < 1e-3,
            "{actual:?} vs {expected}"
        );
    }
}

#[test]
fn parity_rigid_cylinder_cap_stack_against_blender() {
    let mut bench = Bench::new();
    bench.run(&format!("{AUTHOR_HELPERS}{}", r#"
        const floor=box('Base',[0,0,-.15],[3,3,.30],'PASSIVE');
        const bodies=[floor];
        for(let i=0;i<5;i++) bodies.push(box('Cylinder'+i,[0,0,.25+.42*i],[.4,.4,.4],'ACTIVE','CYLINDER'));
        for(const body of bodies) {
          body.rigid_body.use_margin=true;
          body.rigid_body.collision_margin=.007;
          body.rigid_body.friction=.55;
          body.rigid_body.restitution=.12;
          body.rigid_body.angular_damping=.34;
          body.rigid_body.linear_damping=.07;
        }
        const world=C.scene.rigidbody_world;
        world.substeps_per_frame=10;
        world.solver_iterations=30;
        world.use_split_impulse=true;
    "#)).unwrap();
    let mut warnings = Vec::new();
    let state = bench.engine.rigid_frames(&[10, 30, 60], &mut warnings);
    assert!(warnings.is_empty(), "{warnings:?}");
    // Blender 5.3.1 stock, five CYLINDERs at 10/30/60.
    let expected = [
        [0.199989, 0.599987, 0.999972, 1.399971, 1.799965],
        [0.199999, 0.599993, 0.999987, 1.399987, 1.799985],
        [0.199999, 0.599994, 0.999990, 1.399986, 1.799974],
    ];
    for i in 0..5 {
        for (f, xyz) in state[&format!("Cylinder{i}")].iter().enumerate() {
            let error =
                (xyz[0][3].powi(2) + xyz[1][3].powi(2) + (xyz[2][3] - expected[f][i]).powi(2))
                    .sqrt();
            assert!(error < 0.02, "Cylinder {i}, sample {f}: {error}m");
        }
    }
}

#[test]
fn parity_rigid_cone_drop_against_blender() {
    let mut bench = Bench::new();
    bench
        .run(&format!(
            "{AUTHOR_HELPERS}{}",
            r#"
        for (const [j, shape] of ['BOX', 'MESH'].entries()) {
          for (let i=0; i<2; i++) {
            const name=shape+'Cone'+i;
            function body(name, size, xyz, kind, collision) {
              bpy.ops.mesh.primitive_cube_add({size:2, location:xyz});
              const object=C.object;
              object.name=name;
              for (const vertex of object.data.vertices) vertex.co=vertex.co.map((v,d)=>v*size[d]);
              bpy.ops.rigidbody.object_add({type:kind});
              const rb=object.rigid_body;
              rb.collision_shape=collision;
              rb.use_margin=true;
              rb.collision_margin=.007;
              rb.friction=.55;
              rb.restitution=.12;
              rb.angular_damping=.34;
              rb.linear_damping=.07;
              rb.use_deactivation=false;
              return object;
            }
            body(name+'Floor',[1.5,1.5,.15],[4*i,4*j,-.15],'PASSIVE',shape);
            body(name,[.2,.2,.2],[4*i,4*j,.25],'ACTIVE','CONE').rotation_euler.y=i*.06;
          }
        }
        const world=C.scene.rigidbody_world;
        world.substeps_per_frame=10;
        world.solver_iterations=30;
        world.use_split_impulse=true;
    "#
        ))
        .unwrap();
    let frames = [3, 4, 14];
    let mut warnings = Vec::new();
    let state = bench.engine.rigid_frames(&frames, &mut warnings);
    assert!(warnings.is_empty(), "{warnings:?}");
    // Blender 5.3.1; sample both upright and tilted cones across first impact.
    for (name, expected) in [
        (
            "BOXCone0",
            [
                [0., 0., 0.214303],
                [0.000131, 0.000192, 0.207001],
                [0.000129, 0.000186, 0.207000],
            ],
        ),
        (
            "BOXCone1",
            [
                [3.999585, 0., 0.216582],
                [3.997347, -0.000015, 0.206411],
                [3.998133, -0.000098, 0.206985],
            ],
        ),
        (
            "MESHCone0",
            [
                [0., 4., 0.214303],
                [0.001004, 3.998509, 0.214008],
                [0.001132, 3.998561, 0.214000],
            ],
        ),
        (
            "MESHCone1",
            [
                [3.999224, 4., 0.220003],
                [3.998856, 4.000552, 0.213685],
                [3.999595, 4.000370, 0.214000],
            ],
        ),
    ] {
        for (i, matrix) in state[name].iter().enumerate() {
            let error = (0..3)
                .map(|k| (matrix[k][3] - expected[i][k]).powi(2))
                .sum::<f64>()
                .sqrt();
            assert!(error < 0.005, "{name}, frame {}: {error}m", frames[i]);
        }
    }
}

#[test]
fn parity_rigid_disk_cache_uses_blender_channels() {
    let mut bench = Bench::new();
    bench
        .run(
            r#"
        C.view_layer.objects.active = D.objects.get('Cube');
        C.object.location.z = 5;
        bpy.ops.rigidbody.object_add();
        C.object.rigid_body.collision_shape = 'BOX';
        const cache = C.scene.rigidbody_world.point_cache;
        cache.use_disk_cache = true;
        cache.use_external = true;
        cache.filepath = '//rigid-cache';
        cache.name = 'Rigid';
        cache.index = 0;
    "#,
        )
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let blend = dir.path().join("take.blend");
    bench.engine.save(&blend).unwrap();
    let mut session =
        crate::native_physics_bake_ops::testing::Session::rooted(bench.engine, dir.path());
    let params = json!({"kind": "RIGIDBODY", "frame_start": 1, "frame_end": 12});
    let result = session.run("bake.physics", params.clone()).unwrap();
    crate::native_physics_bake_ops::testing::assert_contract("bake.physics", &params, &result);
    session.engine.save(&blend).unwrap();

    // Blender 5.3.1 frame 10, filtered Zstd position and quaternion blocks.
    const STOCK: &[u8] = b"BPHYSICS\x06\0\x01\0\x01\0\0\0\x0a\0\0\0\x03\x15\0\0\0\x28\xb5\x2f\xfd\x20\x0c\x61\0\0\0\0\0\0\0\0\0\0\x8f\xe1\x89\x40\x03\x14\0\0\0\x28\xb5\x2f\xfd\x20\x10\x5d\0\0\x28\0\0\x80\x3f\0\x01\0\x06\xd0\x02";
    let cache = dir.path().join("rigid-cache");
    let baked_frame = cache.join("Rigid_000010_00.bphys");
    let original = std::fs::read(&baked_frame).unwrap();
    assert_ne!(original.as_slice(), STOCK);
    std::fs::write(&baked_frame, STOCK).unwrap();
    let reopened = ba_core::dom::NativeEngine::open(&blend).unwrap();
    let mut warnings = Vec::new();
    let actual = reopened.rigid_frames(&[12, 10, 4], &mut warnings);
    assert!(warnings.is_empty(), "{warnings:?}");
    let z = actual["Cube"].iter().map(|m| m[2][3]).collect::<Vec<_>>();
    assert!((z[1] - 4.308784).abs() < 1e-6, "{z:?}");
    assert!(z[0] < z[1] && z[1] < z[2], "{z:?}");
}

#[test]
fn parity_rigid_embedded_cache_roundtrip() {
    let mut bench = Bench::new();
    bench
        .run("C.view_layer.objects.active = D.objects.get('Cube'); bpy.ops.rigidbody.object_add(); C.object.rigid_body.collision_shape='BOX';")
        .unwrap();
    let frames = [10, 20, 30];
    let mut warnings = Vec::new();
    let solved = bench.engine.rigid_frames(&frames, &mut warnings);
    assert!(warnings.is_empty(), "{warnings:?}");
    let mut session = crate::native_physics_bake_ops::testing::Session::new(bench.engine);
    let params = json!({"kind": "RIGIDBODY", "frame_start": 10, "frame_end": 30, "frame_step": 3});
    let result = session.run("bake.physics", params.clone()).unwrap();
    crate::native_physics_bake_ops::testing::assert_contract("bake.physics", &params, &result);
    assert_eq!(result["solver"], "CPU");
    let reopened = ba_core::dom::NativeEngine::from_bytes(session.engine.exact_save()).unwrap();
    let actual = reopened.rigid_frames(&frames, &mut warnings);
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(actual["Cube"].len(), frames.len());
    for (cached, replay) in actual["Cube"].iter().zip(&solved["Cube"]) {
        assert!((cached[2][3] - replay[2][3]).abs() < 1e-6);
    }
}
