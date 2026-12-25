use super::{Placement, Rna, Targets, add_object, number};
use ba_core::dom::{LegacyBezierPoint, LegacySplineGeometry, NativeEngine, ShimError};
use glam::{DMat4, DQuat, DVec3, EulerRot};
use serde_json::{Map, Value, json};

pub(super) const OPS: &[(&str, &[&str])] = &[
    ("curve.primitive_bezier_curve_add", &["radius"]),
    ("curve.primitive_bezier_circle_add", &["radius"]),
    ("curve.primitive_nurbs_curve_add", &["radius"]),
    ("curve.primitive_nurbs_circle_add", &["radius"]),
    ("curve.primitive_nurbs_path_add", &["radius"]),
    ("surface.primitive_nurbs_surface_curve_add", &["radius"]),
    ("surface.primitive_nurbs_surface_circle_add", &["radius"]),
    ("surface.primitive_nurbs_surface_surface_add", &["radius"]),
    ("surface.primitive_nurbs_surface_cylinder_add", &["radius"]),
    ("surface.primitive_nurbs_surface_sphere_add", &["radius"]),
    ("surface.primitive_nurbs_surface_torus_add", &["radius"]),
];

const CYCLIC: u8 = 1;
const ENDPOINT: u8 = 2;
const BEZIER: u8 = 4;
const CIRCLE: u8 = CYCLIC | ENDPOINT | BEZIER;
const DIAGONAL: f32 = std::f32::consts::FRAC_1_SQRT_2;
const RING: [[f32; 2]; 8] = [
    [0., -1.], [-1., -1.], [-1., 0.], [-1., 1.],
    [0., 1.], [1., 1.], [1., 0.], [1., -1.],
];

fn ring_weight(i: usize) -> f32 {
    if i % 2 == 0 { 1. } else { DIAGONAL }
}

struct Nurbs {
    points: Vec<[f32; 4]>,
    dimensions: [u16; 2],
    orders: [u16; 2],
    flags: [u8; 2],
    radius_and_softbody_weight: f32,
}

impl Nurbs {
    fn new(name: &str) -> Self {
        let (points, dimensions, orders, flags, radius_and_softbody_weight) = match name {
            "NurbsCurve" | "SurfCurve" => (
                vec![[-1.5, 0., 0., 1.], [-1., 1., 0., 1.], [1., 1., 0., 1.], [1.5, 0., 0., 1.]],
                [4, 1], [4, 0], [0, 0], 1.,
            ),
            "NurbsPath" => (
                (-2..=2).map(|x| [x as f32, 0., 0., 1.]).collect(),
                [5, 1], [5, 0], [ENDPOINT, 0], 1.,
            ),
            "NurbsCircle" | "SurfCircle" | "SurfCylinder" => {
                let cylinder = name == "SurfCylinder";
                let z = if cylinder { &[-1., 1.][..] } else { &[0.][..] };
                let points = z.iter().flat_map(|&z| {
                    RING.into_iter().enumerate().map(move |(i, [x, y])| [x, y, z, ring_weight(i)])
                }).collect();
                (points, [8, z.len() as u16], [3, if cylinder { 2 } else { 0 }], [CIRCLE, 0], 1.)
            }
            "SurfPatch" => (
                (0..4).flat_map(|x| (0..4).map(move |y| {
                    [x as f32 - 1.5, y as f32 - 1.5,
                        f32::from((1..=2).contains(&x) && (1..=2).contains(&y)), 1.]
                })).collect(),
                [4, 4], [4, 4], [0, 0], 0.,
            ),
            "SurfSphere" | "SurfTorus" => {
                let torus = name == "SurfTorus";
                let n = if torus { 8 } else { 5 };
                let points = RING.into_iter().enumerate().flat_map(|(j, [x, y])| {
                    (0..n).map(move |i| {
                        let [r, z] = RING[i];
                        let (r, z) = if torus { (0.75 - r * 0.25, z * 0.25) } else { (-r, z) };
                        [r * y, r * x, z, ring_weight(i) * ring_weight(j)]
                    })
                }).collect();
                (points, [n as u16, 8], [3, 3], [if torus { CIRCLE } else { ENDPOINT | BEZIER }, CIRCLE], f32::from(torus))
            }
            _ => unreachable!("operator without a primitive recipe"),
        };
        Self { points, dimensions, orders, flags, radius_and_softbody_weight }
    }
}

pub(super) fn add(
    op: &str,
    engine: &mut NativeEngine,
    kwargs: &Map<String, Value>,
    targets: &Targets,
) -> Rna<&'static str> {
    // Blender does not consume the generic scale argument for legacy curves.
    let mut placement = Placement::of(kwargs)?;
    placement.scale = None;
    if placement.location.is_none() {
        placement.location = Some(json!(engine.value(engine.active_scene()?)?.floats::<3>("cursor.location")));
    }
    let radius = f64::from(number(kwargs, "radius", 1., 0., f64::from(f32::MAX))?);
    let curve_type = if op.starts_with("surface.") { 3 } else { 2 };
    let name = match op {
        "curve.primitive_bezier_curve_add" => "BézierCurve",
        "curve.primitive_bezier_circle_add" => "BézierCircle",
        "curve.primitive_nurbs_curve_add" => "NurbsCurve",
        "curve.primitive_nurbs_circle_add" => "NurbsCircle",
        "curve.primitive_nurbs_path_add" => "NurbsPath",
        "surface.primitive_nurbs_surface_curve_add" => "SurfCurve",
        "surface.primitive_nurbs_surface_circle_add" => "SurfCircle",
        "surface.primitive_nurbs_surface_surface_add" => "SurfPatch",
        "surface.primitive_nurbs_surface_cylinder_add" => "SurfCylinder",
        "surface.primitive_nurbs_surface_sphere_add" => "SurfSphere",
        "surface.primitive_nurbs_surface_torus_add" => "SurfTorus",
        _ => unreachable!("unknown curve primitive operator"),
    };
    let editing = targets.active(engine).filter(|&object| {
        engine.value(object).is_ok_and(|v| v.int("type") == curve_type && v.int("mode") == 1)
    });
    let (curve, transform) = if let Some(object) = editing {
        let vec = |v: &Option<Value>, default: DVec3| {
            v.as_ref().map_or(default, |v| DVec3::from_array(std::array::from_fn(|i| v[i].as_f64().unwrap())))
        };
        let angles = vec(&placement.rotation, DVec3::ZERO);
        let matrix = DMat4::from_scale_rotation_translation(
            DVec3::splat(radius),
            DQuat::from_euler(EulerRot::XYZEx, angles.x, angles.y, angles.z),
            vec(&placement.location, DVec3::ZERO),
        );
        let world = super::mesh_edit::object_world_dmat4(engine, object)?;
        let transform = world.inverse() * matrix;
        if !transform.is_finite() {
            return Err(ShimError::value("cannot place a spline in a singular object transform"));
        }
        let curve = engine.ptr(object, "data")?.ok_or_else(|| ShimError::missing("curve data"))?;
        (curve, transform)
    } else {
        let curve = engine.legacy_curve_new(name, if curve_type == 3 { "SURFACE" } else { "CURVE" })?;
        engine.set_json(curve, "dimensions", json!("3D"))?;
        if curve_type == 3 {
            engine.set_json(curve, "resolution_u", json!(4))?;
            engine.set_json(curve, "resolution_v", json!(4))?;
        }
        if name == "NurbsPath" {
            engine.set_json(curve, "use_path", json!(true))?;
        }
        (curve, DMat4::from_scale(DVec3::splat(radius)))
    };
    let transform_point = |p: [f32; 3]| -> [f32; 3] {
        transform.transform_point3(DVec3::from_array(p.map(f64::from))).to_array().map(|v| v as f32)
    };
    if name.starts_with("Bézier") {
        let circle = name == "BézierCircle";
        let authored: Vec<_> = if circle {
            [[-1., 0., 0.], [0., 1., 0.], [1., 0., 0.], [0., -1., 0.]]
                .map(|p| ([p; 3], [1; 2], 1.)).into()
        } else {
            vec![
                ([[-1.5, -0.5, 0.], [-1., 0., 0.], [-0.5, 0.5, 0.]], [3; 2], 0.),
                ([[0., 0., 0.], [1., 0., 0.], [2., 0., 0.]], [3; 2], 1.),
            ]
        };
        let points: Vec<_> = authored.into_iter().map(|(co, types, weight)| LegacyBezierPoint {
            coordinates: co.map(transform_point), handle_types: types, softbody_weight: weight,
        }).collect();
        engine.legacy_spline_append(curve, LegacySplineGeometry::Bezier { points: &points, cyclic: circle }, true)?;
    } else {
        let Nurbs { mut points, dimensions, orders, flags, radius_and_softbody_weight } = Nurbs::new(name);
        for point in &mut points {
            let [x, y, z, weight] = *point;
            let [x, y, z] = transform_point([x, y, z]);
            *point = [x, y, z, weight];
        }
        engine.legacy_spline_append(curve, LegacySplineGeometry::Nurbs {
            points: &points, dimensions, orders, flags, radius_and_softbody_weight,
        }, true)?;
    }
    if editing.is_none() {
        let object = add_object(engine, name, Some(curve), &placement)?;
        if placement.enter_editmode {
            engine.set_i32(object, "mode", 1)?;
        }
    }
    Ok("FINISHED")
}
