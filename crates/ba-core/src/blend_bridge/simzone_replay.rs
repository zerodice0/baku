//! Sample the modifier's upstream mesh and external dependencies at replay
//! time, not at the final requested frame. Static graphs never need a frame copy.
use super::*;
use crate::blend_bridge::{animation, matrix, rigs, shapes, world_transform};

pub(super) struct Plan {
    pub root: bool,
    pub dependencies: bool,
}

pub(super) fn plan(file: &Blend<'_>, group: u64, object: u64, modifier: u64) -> Result<Plan> {
    let Some(owner) = file.get(object).filter(|v| v.ty() == "Object") else {
        return Ok(Plan {
            root: false,
            dependencies: false,
        });
    };
    let root = owner.follow("data").is_some_and(|v| v.ptr("key") != 0)
        || owner
            .list("modifiers")
            .take_while(|m| m.old() != modifier)
            .any(|m| {
                (m.int("mode") | m.int("modifier.mode")) & 3 != 0
                    && !matches!(
                        m.ty(),
                        "CollisionModifierData" | "ParticleSystemModifierData"
                    )
            });
    // Object and collection sockets can pull geometry (including other node
    // stacks), transforms, or shape keys that are evaluated by the scene.
    let mut stack = vec![group];
    let mut seen = HashSet::new();
    let mut dependencies = false;
    while let Some(group) = stack.pop() {
        if !seen.insert(group) {
            continue;
        }
        ensure!(seen.len() <= 100_000, "simulation dependency graph limit");
        if let Some(tree) = file.get(group) {
            for node in tree.list("nodes") {
                match node.string("idname") {
                    "GeometryNodeObjectInfo" | "GeometryNodeCollectionInfo" => {
                        dependencies = true;
                        break;
                    }
                    "GeometryNodeGroup" => stack.push(node.ptr("id")),
                    _ => {}
                }
            }
        }
        if dependencies {
            break;
        }
    }
    Ok(Plan { root, dependencies })
}

fn frame_copy(file: &Blend<'_>, time: f32) -> Result<Blend<'static>> {
    let scene = scene_record(file)?;
    let old = file.as_bytes();
    let mut bytes = old.to_vec();
    let frame = time.floor() as i32;
    let subframe = time - frame as f32;
    for (path, new) in [
        ("r.cfra", frame.to_le_bytes()),
        ("r.subframe", subframe.to_le_bytes()),
    ] {
        let field = scene
            .field(path)
            .with_context(|| format!("missing replay frame field {path}"))?;
        let start = field.bytes().as_ptr() as usize - old.as_ptr() as usize;
        bytes
            .get_mut(start..start + 4)
            .context("invalid replay frame offset")?
            .copy_from_slice(&new);
    }
    Ok(file.with_in_place_bytes(bytes)?)
}

pub(super) fn evaluate(
    plan: &Plan,
    file: &Blend<'_>,
    group: u64,
    object: u64,
    modifier: u64,
    input: &Rc<Geo>,
    original: &NodesContext<'_>,
    remaining: &mut usize,
    step: super::Step,
    allow_disk: bool,
) -> Result<(Option<Rc<Geo>>, Option<super::Step>)> {
    let frame = step.frame;
    let file = frame_copy(file, frame)?;
    let mut objects: Vec<_> = file.objects().collect();
    let mut warnings = Vec::new();
    animation::sample_with_warnings(&file, &mut objects, frame, &mut warnings);
    let mut skins = HashMap::new();
    let mut poses = HashMap::new();
    if (!original.skins.is_empty() || !original.poses.is_empty())
        && let Some(dir) = original.simzone_dir
    {
        ensure!(
            allow_disk,
            "animated simulation rigs require an external scene evaluation context"
        );
        let sample = rigs::evaluate(&file, dir, &objects, frame);
        skins = sample.skins;
        poses = sample.poses;
        warnings.extend(sample.cache_warnings);
    }
    ensure!(
        warnings.is_empty(),
        "sampling simulation dependencies at frame {frame}: {}",
        warnings.join("; ")
    );
    let worlds = objects
        .iter()
        .map(|o| (o.old, matrix(world_transform(o))))
        .collect();
    let mut ctx = NodesContext::new(&objects, &skins, &worlds, &poses);
    if let Some(dir) = original.simzone_dir {
        ctx = ctx.with_simzone_dir(dir);
    }
    ctx.active.replace(original.active.borrow().clone());
    if !ctx.active.borrow().contains(&object) {
        ctx.active.borrow_mut().push(object);
    }
    let input = if plan.root {
        let owner = objects
            .iter()
            .find(|o| o.old == object)
            .context("missing simulation source object")?;
        let mut source = file.mesh(owner.data)?;
        if !skins.contains_key(&object) && file.get(source.old).is_some_and(|v| v.ptr("key") != 0) {
            source.positions = shapes::positions(&file, &source, frame)?;
            source.normals.clear();
            source.custom_normals = None;
        }
        let prefix = owner
            .modifiers
            .iter()
            .take_while(|m| m.old != modifier)
            .any(|m| m.show_render);
        let mut mesh = if prefix {
            super::super::super::hair_emitter_pair(
                &file, &source, owner, modifier, true, remaining, &ctx,
            )?
            .0
        } else {
            source
        };
        super::super::super::stack_geometry::edges(&mut mesh)?;
        let materials = mesh_materials(&file, mesh.old)?;
        let mut geo = Geo::from_mesh(&file, &mesh, &materials, !prefix)?;
        geo.source = true;
        Rc::new(geo)
    } else {
        input.clone()
    };
    let overrides = file.get(modifier).and_then(ModifierInputs::read);
    evaluate_group_step(
        &file,
        None,
        group,
        input,
        remaining,
        Some(&ctx),
        object,
        overrides,
        Some(step),
    )
}
