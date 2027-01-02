//! Rigid-body operators using the scene and its selected editable objects.
use super::{Map, NativeEngine, Op, Rna, ShimError, Targets, Value, choice, count, number};
use serde_json::json;

const SHAPES: &[&str] = &[
    "BOX",
    "SPHERE",
    "CAPSULE",
    "CYLINDER",
    "CONE",
    "CONVEX_HULL",
    "MESH",
    "COMPOUND",
];
const JOINTS: &[&str] = &[
    "POINT",
    "HINGE",
    "SLIDER",
    "GENERIC",
    "GENERIC_SPRING",
    "FIXED",
    "PISTON",
    "MOTOR",
];
const JOINT_DNA: &[i64] = &[0, 1, 3, 5, 6, 8, 9, 11];
const FINISHED: &str = "FINISHED";
const CANCELLED: &str = "CANCELLED";

fn object_mode(_: &NativeEngine, _: &Targets, mode: &str) -> bool {
    mode == "OBJECT"
}
fn in_world(e: &NativeEngine) -> bool {
    e.active_scene()
        .ok()
        .and_then(|s| e.ptr(s, "rigidbody_world").ok().flatten())
        .is_some()
}
fn can_add_world(e: &NativeEngine, _: &Targets, _: &str) -> bool {
    !in_world(e)
}
fn has_world(e: &NativeEngine, _: &Targets, _: &str) -> bool {
    in_world(e)
}
fn editable(e: &NativeEngine, obj: ba_core::dom::Handle) -> bool {
    e.value(obj).is_ok_and(|v| v.ptr("id.lib") == 0)
}
fn mesh(e: &NativeEngine, obj: ba_core::dom::Handle) -> bool {
    e.value(obj)
        .is_ok_and(|v| v.int("type") == 1 && v.ptr("id.lib") == 0)
}
fn active_mesh(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    mode == "OBJECT" && t.active(e).is_some_and(|o| mesh(e, o))
}
fn active_object(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    mode == "OBJECT" && t.active(e).is_some_and(|o| editable(e, o))
}
fn active_body(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    active_mesh(e, t, mode)
        && t.active(e)
            .is_some_and(|o| e.ptr(o, "rigid_body").ok().flatten().is_some())
}
/// `operator_rigidbody_add_poll`: an editable active mesh, in any mode.
fn addable_body(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.active(e).is_some_and(|o| mesh(e, o))
}
/// `operator_rigidbody_active_poll`: the editable active object is a rigid body, in any mode.
fn existing_body(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.active(e).is_some_and(|o| editable(e, o) && e.ptr(o, "rigid_body").ok().flatten().is_some())
}
fn active_joint(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    active_object(e, t, mode)
        && t.active(e)
            .is_some_and(|o| e.ptr(o, "rigid_body_constraint").ok().flatten().is_some())
}

const DENSITIES: &[(&str, f32)] = &[
    ("Air", 1.),
    ("Acrylic", 1400.),
    ("Asphalt (Crushed)", 721.),
    ("Bark", 240.),
    ("Beans (Cocoa)", 593.),
    ("Beans (Soy)", 721.),
    ("Brick (Pressed)", 2400.),
    ("Brick (Common)", 2000.),
    ("Brick (Soft)", 1600.),
    ("Brass", 8216.),
    ("Bronze", 8860.),
    ("Carbon (Solid)", 2146.),
    ("Cardboard", 689.),
    ("Cast Iron", 7150.),
    ("Chalk (Solid)", 2499.),
    ("Concrete", 2320.),
    ("Charcoal", 208.),
    ("Cork", 240.),
    ("Copper", 8933.),
    ("Garbage", 481.),
    ("Glass (Broken)", 1940.),
    ("Glass (Solid)", 2190.),
    ("Gold", 19282.),
    ("Granite (Broken)", 1650.),
    ("Granite (Solid)", 2691.),
    ("Gravel", 2780.),
    ("Ice (Crushed)", 593.),
    ("Ice (Solid)", 919.),
    ("Iron", 7874.),
    ("Lead", 11342.),
    ("Limestone (Broken)", 1554.),
    ("Limestone (Solid)", 2611.),
    ("Marble (Broken)", 1570.),
    ("Marble (Solid)", 2563.),
    ("Paper", 1201.),
    ("Peanuts (Shelled)", 641.),
    ("Peanuts (Not Shelled)", 272.),
    ("Plaster", 849.),
    ("Plastic", 1200.),
    ("Polystyrene", 1050.),
    ("Rubber", 1522.),
    ("Silver", 10501.),
    ("Steel", 7860.),
    ("Stone", 2515.),
    ("Stone (Crushed)", 1602.),
    ("Timber", 610.),
];

fn add(
    e: &mut NativeEngine,
    kw: &Map<String, Value>,
    t: &Targets,
    multiple: bool,
) -> Rna<&'static str> {
    let kind = i64::from(choice(kw, "type", "ACTIVE", &["ACTIVE", "PASSIVE"])? == "PASSIVE");
    let targets = if multiple {
        t.selected(e)?
    } else {
        t.active(e).into_iter().collect()
    };
    let mut status = CANCELLED;
    for object in targets {
        if mesh(e, object) {
            e.rigid_member_add(object, false, kind)?;
            status = FINISHED;
        }
    }
    Ok(status)
}
fn remove(e: &mut NativeEngine, t: &Targets, multiple: bool) -> Rna<&'static str> {
    let targets = if multiple {
        t.selected(e)?
    } else {
        t.active(e).into_iter().collect()
    };
    let mut status = CANCELLED;
    for object in targets {
        if editable(e, object) && e.ptr(object, "rigid_body")?.is_some() {
            e.rigid_member_remove(object, false)?;
            status = FINISHED;
        }
    }
    Ok(status)
}
fn shape(
    e: &mut NativeEngine,
    kw: &Map<String, Value>,
    t: &Targets,
    _: &mut Vec<String>,
) -> Rna<&'static str> {
    let shape = choice(kw, "type", "MESH", SHAPES)?;
    let mut status = CANCELLED;
    for object in t.selected(e)? {
        if editable(e, object)
            && let Some(body) = e.ptr(object, "rigid_body")?
        {
            e.set_json(body, "collision_shape", json!(shape))?;
            status = FINISHED;
        }
    }
    Ok(status)
}
fn mass(
    e: &mut NativeEngine,
    kw: &Map<String, Value>,
    t: &Targets,
    warnings: &mut Vec<String>,
) -> Rna<&'static str> {
    let material = kw.get("material").map_or(Ok("Air"), |v| {
        v.as_str()
            .ok_or_else(|| ShimError::value("material expects a preset name"))
    })?;
    let density = if material == "Custom" {
        number(
            kw,
            "density",
            1.,
            f64::from(f32::MIN_POSITIVE),
            f64::from(f32::MAX),
        )?
    } else {
        DENSITIES
            .iter()
            .find(|&&(name, _)| name == material)
            .ok_or_else(|| ShimError::value(format!("unknown rigid body material '{material}'")))?
            .1
    };
    let mut status = CANCELLED;
    for object in t.selected(e)? {
        if editable(e, object)
            && let Some(body) = e.ptr(object, "rigid_body")?
        {
            let volume = e.rigid_volume(object, warnings)?;
            e.set_f64(
                body,
                "mass",
                f64::from((density * volume).clamp(0.001, f32::MAX)),
            )?;
            status = FINISHED;
        }
    }
    Ok(status)
}

fn keyframes(
    e: &mut NativeEngine,
    kw: &Map<String, Value>,
    t: &Targets,
    _: &mut Vec<String>,
) -> Rna<&'static str> {
    let start = count(kw, "frame_start", 1, 0, 300000)?;
    let end = count(kw, "frame_end", 250, 1, 300000)?;
    let step = count(kw, "step", 1, 1, 120)?;
    if start > end {
        return Err(ShimError::range(
            "rigid-body bake end frame is before start frame",
        ));
    }
    if (end - start) / step >= 16384 {
        return Err(ShimError::range(
            "rigid-body bake exceeds the 16384-frame limit",
        ));
    }
    let mut selected = Vec::new();
    let mut names = Vec::new();
    for object in t.selected(e)? {
        let value = e.value(object)?;
        if value
            .follow("rigidbody_object")
            .is_some_and(|r| r.int("type") == 0)
        {
            selected.push(object);
            names.push(value.id_name().to_owned());
        }
    }
    let active = t.active(e);
    let checkpoint = e.checkpoint();
    let bake = (|| {
        e.select(&selected, active)?;
        if !names.is_empty() {
            let frames = (start..=end)
                .step_by(step)
                .map(|frame| frame as i64)
                .collect::<Vec<_>>();
            crate::native_physics_bake_ops::rigid::bake_keyframes(e, &frames, &names)
                .map_err(|error| ShimError::invalid(error.message))?;
        }
        Ok(FINISHED)
    })();
    if bake.is_err() {
        e.restore(&checkpoint)?;
    }
    bake
}

fn effector(
    e: &mut NativeEngine,
    kw: &Map<String, Value>,
    targets: &Targets,
    _: &mut Vec<String>,
) -> Rna<&'static str> {
    let items = [
        "FORCE",
        "VORTEX",
        "MAGNET",
        "WIND",
        "GUIDE",
        "TEXTURE",
        "HARMONIC",
        "CHARGE",
        "LENNARDJ",
        "BOID",
        "TURBULENCE",
        "DRAG",
        "FLUID",
        "FLUID_FLOW",
    ];
    let ty = choice(kw, "type", "FORCE", &items)?;
    let native_type = if ty == "FLUID_FLOW" { "FLUID" } else { ty };
    let kind = items.iter().position(|r| *r == native_type).unwrap();
    let names = [
        "Force",
        "Vortex",
        "Magnet",
        "Wind",
        "CurveGuide",
        "TextureField",
        "Harmonic",
        "Charge",
        "Lennard-Jones",
        "Boid",
        "Turbulence",
        "Drag",
        "FluidField",
    ];
    let mut placement = super::object_author::placement(e, kw, targets)?;
    // Object adds take no scale.
    placement.scale = None;
    let size = number(kw, "radius", 1., 0., f64::from(f32::MAX))?;
    let data = if kind == 4 {
        Some(e.rigid_guide_curve(names[kind], size as f32)?)
    } else {
        None
    };
    let object = super::add_object(e, names[kind], data, &placement)?;
    if data.is_some() && placement.enter_editmode {
        e.set_i32(object, "mode", 1)?;
    }
    if data.is_none() {
        e.set_json(object, "empty_display_size", json!(size))?;
    }
    if matches!(kind, 1 | 3) {
        e.set_json(object, "empty_display_type", json!("SINGLE_ARROW"))?;
    }
    e.rigid_field_add(object, (kind + 1) as i64)?;
    Ok(FINISHED)
}

pub(super) const OPS: &[Op] = &[
    Op {
        id: "object.effector_add",
        keys: &["type", "radius", "enter_editmode", "align", "location", "rotation"],
        poll: object_mode,
        run: effector,
    },
    Op {
        id: "rigidbody.bake_to_keyframes",
        keys: &["frame_start", "frame_end", "step"],
        poll: existing_body,
        run: keyframes,
    },
    Op {
        id: "rigidbody.world_add",
        keys: &[],
        poll: can_add_world,
        run: |e, _, _, _| {
            e.rigid_world_add(e.active_scene()?)?;
            Ok(FINISHED)
        },
    },
    Op {
        id: "rigidbody.world_remove",
        keys: &[],
        poll: has_world,
        run: |e, _, _, _| {
            e.rigid_world_remove(e.active_scene()?)?;
            Ok(FINISHED)
        },
    },
    Op {
        id: "rigidbody.object_add",
        keys: &["type"],
        poll: addable_body,
        run: |e, k, t, _| add(e, k, t, false),
    },
    Op {
        id: "rigidbody.objects_add",
        keys: &["type"],
        poll: addable_body,
        run: |e, k, t, _| add(e, k, t, true),
    },
    Op {
        id: "rigidbody.object_remove",
        keys: &[],
        poll: existing_body,
        run: |e, _, t, _| remove(e, t, false),
    },
    Op {
        id: "rigidbody.objects_remove",
        keys: &[],
        poll: existing_body,
        run: |e, _, t, _| remove(e, t, true),
    },
    Op {
        id: "rigidbody.shape_change",
        keys: &["type"],
        poll: active_body,
        run: shape,
    },
    Op {
        id: "rigidbody.mass_calculate",
        keys: &["material", "density"],
        poll: active_body,
        run: mass,
    },
    Op {
        id: "rigidbody.constraint_add",
        keys: &["type"],
        poll: |e, t, _| t.active(e).is_some_and(|o| editable(e, o)
            && e.ptr(o, "rigid_body_constraint").is_ok_and(|c| c.is_none())),
        run: |e, k, t, _| {
            if !in_world(e) {
                return Err(ShimError::value("No Rigid Body World to add Rigid Body Constraint to"));
            }
            let name = choice(k, "type", "FIXED", JOINTS)?;
            let index = JOINTS
                .iter()
                .position(|&candidate| candidate == name)
                .unwrap();
            let object = t.active(e).unwrap();
            if e.ptr(object, "rigid_body_constraint")?.is_some() {
                return Ok(CANCELLED);
            }
            e.rigid_member_add(object, true, JOINT_DNA[index])?;
            Ok(FINISHED)
        },
    },
    Op {
        id: "rigidbody.constraint_remove",
        keys: &[],
        poll: active_joint,
        run: |e, _, t, _| {
            e.rigid_member_remove(t.active(e).unwrap(), true)?;
            Ok(FINISHED)
        },
    },
];
