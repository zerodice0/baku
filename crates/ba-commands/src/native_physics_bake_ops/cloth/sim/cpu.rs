use super::*;
use ba_core::dom::deformable::{self, CollisionMesh, Deformable, EffectorAnimation, Effectors};
use std::path::Path;

struct Solver {
    object: Handle,
    modifier: Handle,
    state: Deformable,
}

struct Body {
    name: String,
    object: Handle,
    data: CollisionMesh,
}

/// The mesh the viewport evaluates and its world matrix: a point cache is baked from the
/// viewport's modifier levels, not the render's.
fn input(engine: &NativeEngine, object: Handle, name: &str) -> Result<(ba_blend::mesh::Mesh, Mat4)> {
    let mesh = engine.object_polygon_mesh(object,true,&mut Vec::new())
        .map_err(|e| scene::shim("reading a physics mesh",e))?
        .ok_or_else(|| failed(format!("{name}: missing evaluated mesh")))?;
    let world = Mat4::from_cols_array(&engine.object_world_matrix(object)
        .map_err(|e| scene::shim("reading a physics transform",e))?);
    if !world.inverse().is_finite() { return Err(failed(format!("{name}: singular transform"))); }
    Ok((mesh,world))
}

pub(crate) fn bake_cpu(ctx: &mut NativeContext<'_>, family: Family, request: &PhysicsRequest) -> Result<Value> {
    let mut swaps = Vec::new();
    let result = bake_staged(ctx, family, request, &mut swaps).and_then(|result| {
        if ctx.host.cancelled() {
            Err(CommandError::new(ErrorCode::JobCancelled, "The bake was cancelled"))
        } else { Ok(result) }
    });
    for swap in swaps.into_iter().rev() { swap.settle(ctx.host, result.is_ok()); }
    result
}

pub(crate) fn bake_staged(ctx: &mut NativeContext<'_>, family: Family, request: &PhysicsRequest,
                         swaps: &mut Vec<point_cache::Swap>) -> Result<Value> {
    let (start, end) = (request.frame_start, request.frame_end);
    if !(-1048574..=1048574).contains(&start) || !(-1048574..=1048574).contains(&end) || end < start {
        return Err(invalid(format!("Invalid {} frame range", family.noun), "Use a valid Blender point cache range."));
    }
    let max_step = if family.kind == "CLOTH" { 1 } else { 20 };
    if !(1..=max_step).contains(&request.frame_step) {
        return Err(failed(format!("{} point cache frame_step must be at most {max_step}", family.label)));
    }
    let frames = point_cache::Frames { start: start as i32, end: end as i32, step: request.frame_step as i32 };
    bake(ctx, family, request, swaps, "BLENDER",
         |ctx, selection| solve(ctx, family, selection, frames),
         |layer| Value::Object(layer.metrics()))
}

fn solve(ctx: &mut NativeContext<'_>, family: Family, selection: &Selection, frames: point_cache::Frames) -> Result<Outcome<Solver>> {
    let point_cache::Frames { start, end, .. } = frames;
    expose_inputs(ctx.engine,family,&selection.subjects)?;
    seek(ctx.engine,start)?;
    let scene_handle = ctx.engine.active_scene().map_err(|e| scene::shim("reading the physics scene",e))?;
    let members = scene::scene_objects(ctx.engine)?.into_iter().map(|(_,h)| h.old()).collect::<Vec<_>>();
    let mut bodies = Vec::with_capacity(selection.colliders.len());
    let mut receipt = Vec::with_capacity(selection.colliders.len());
    for name in &selection.colliders {
        if !super::super::colliders::active(ctx.engine,name)? { continue; }
        let object = scene::object(ctx.engine,name)?;
        let Some(poly) = ctx.engine.object_polygon_mesh(object,true,&mut Vec::new()).map_err(|e| scene::shim("reading a collider mesh",e))? else { continue; };
        let matrix = Mat4::from_cols_array(&ctx.engine.object_world_matrix(object).map_err(|e| scene::shim("reading a collider transform",e))?);
        let data = CollisionMesh::new(&poly,matrix).ok_or_else(|| failed(format!("{name}: invalid collider mesh")))?;
        receipt.push(json!({"object":name,"sampling":"EVALUATED","vertices":data.current.len()}));
        bodies.push(Body {name:name.clone(),object,data});
    }
    let path = ctx.engine.file_path();
    let dir = Path::new(&path).parent().unwrap_or(Path::new("."));
    let authored = ctx.engine.document_arc();
    let file = authored.clone_shared().with_evaluation(ba_blend::scene::InstanceMode::Viewport);
    let mut warnings = Vec::new();
    let mut motion = None;
    let mut layers = Vec::with_capacity(selection.subjects.len());
    for subject in &selection.subjects {
        let object = scene::object(ctx.engine,&subject.name)?;
        let modifier = modifier(ctx.engine,&subject.name,subject.modifier())?;
        let (source,world) = input(ctx.engine,object,&subject.name)?;
        let mesh = Mesh {
            name: subject.name.clone(),
            n: source.positions.len(),
            triangles: source.face_offsets.array_windows().flat_map(|&[a,b]| {
                let corner = |i: i32| source.corner_verts[i as usize] as u32;
                (a+1..b-1).map(move |i| [corner(a),corner(i),corner(i+1)])
            }).collect(),
            sides: source.edges.iter().map(|e| e.map(|v| v as u32)).collect(),
        };
        let targets: Vec<_> = source.positions.iter().map(|&p| world.transform_point3(p.into()).to_array()).collect();
        let obj = value(ctx.engine,object,"reading deformable settings")?;
        let md = value(ctx.engine,modifier,"reading the deformable modifier")?;
        let scene = value(ctx.engine,scene_handle,"reading the physics scene")?;
        let rest = if EffectorAnimation::needs_cloth_rest(md) {
            motion.get_or_insert_with(|| EffectorAnimation::new(&file, dir))
                .cloth_rest(object.old(), md, start as f32)
                .map_err(|e| failed(format!("{}: reading cloth rest shape: {e:#}", subject.name)))?
        } else { None };
        let state = Deformable::new(scene,obj,md,&source,&targets,rest,world).ok_or_else(|| failed(format!("{}: invalid deformable input",subject.name)))?;
        let pins = deformable::pins(&source,obj,md);
        let solver = Solver {object,modifier,state};
        let mut layer = Layer::new(family,subject,mesh,solver,!bodies.is_empty(),targets,pins);
        layer.velocities.push(vec![[0.; 3]; layer.mesh.n]);
        layers.push(layer);
    }
    let mut effects = Vec::with_capacity(layers.len());
    for layer in &layers {
        let object = file.get(layer.solver.object.old()).ok_or_else(|| failed("Missing deformable object"))?;
        let id = layer.solver.modifier.old();
        let modifier = file.get(id).or_else(|| object.list("modifiers").find(|m| m.old() == id))
            .ok_or_else(|| failed("Missing deformable modifier"))?;
        let fields = members.iter().filter_map(|&old| file.object(old));
        effects.push(Effectors::new(&file, object, modifier, fields, dir, &mut warnings));
    }
    if effects.iter().any(|f| f.animated(&file)) {
        motion.get_or_insert_with(|| EffectorAnimation::new(&file, dir));
    } else {
        motion = None;
    }
    let mut timings = Timings::default();
    for frame in start.saturating_add(1)..=end {
        if ctx.host.cancelled() { return Err(CommandError::new(ErrorCode::JobCancelled,format!("{} bake cancelled",family.label))); }
        let before = Instant::now();
        seek(ctx.engine,frame)?;
        timings.evaluate_ms += ms(before);
        let before = Instant::now();
        let scene = ctx.engine.evaluated_value(scene_handle).map_err(|e| scene::shim("reading the evaluated physics scene",e))?;
        let file = scene.file();
        for body in &mut bodies {
            let (source,world) = input(ctx.engine,body.object,&body.name)?;
            if !body.data.update(&source.positions,world) { return Err(failed("Collider topology changed")); }
        }
        if let Some(motion) = &mut motion {
            motion.prepare(effects.iter_mut(), frame as f32)
        } else {
            effects.iter_mut().try_for_each(|f| f.prepare(frame as f32))
        }.map_err(|e| failed(format!("Sampling deformable fields: {e:#}")))?;
        timings.inputs_ms += ms(before);
        for (layer, effectors) in layers.iter_mut().zip(&mut effects) {
            let before = Instant::now();
            let (source,world) = input(ctx.engine,layer.solver.object,&layer.mesh.name)?;
            if source.positions.len() != layer.mesh.n { return Err(failed("Changing topology")); }
            let targets: Vec<_> = source.positions.iter().map(|&p| world.transform_point3(p.into()).to_array()).collect();
            let Some(object) = file.get(layer.solver.object.old()) else { return Err(failed("Missing evaluated deformable object")); };
            let Some(modifier) = file.get(layer.solver.modifier.old()).or_else(|| object.list("modifiers").find(|m| m.old() == layer.solver.modifier.old())) else { return Err(failed("Missing evaluated deformable modifier")); };
            let scope = deformable::collision_group(object,modifier).map(deformable::collection_objects);
            let colliders: Vec<_> = bodies.iter().filter(|b| scope.as_ref().is_none_or(|s| s.contains(&b.object.old())))
                .filter_map(|b| file.get(b.object.old())?.follow("pd").filter(|pd| pd.int("deflect") != 0).map(|pd| b.data.collider(pd)))
                .collect();
            timings.inputs_ms += ms(before);
            let before = Instant::now();
            layer.solver.state.step(&targets,effectors,&colliders);
            if frames.keeps(frame) {
                let positions = layer.solver.state.positions().iter().map(|p| p.to_array()).collect();
                layer.store(positions,targets);
                layer.velocities.push(layer.solver.state.velocities().iter().map(|p| p.to_array()).collect());
            }
            layer.ms += ms(before);
        }
    }
    let mut stats = Colliders::default();
    stats.receipt = receipt;
    Ok(Outcome { layers, bodies: stats, timings, bytes: 0, adapter: "CPU".into() })
}
