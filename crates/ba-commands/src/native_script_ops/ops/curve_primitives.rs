use super::{Placement,Rna,Targets,choice,number,vector3};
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
                // Spin the placed meridian in world space, not the unplaced profile.
                let points = (0..n).map(|i| {
                    let [r, z] = RING[i];
                    let (x, z) = if torus { (-0.75 + r * 0.25, z * 0.25) } else { (r, z) };
                    [x, 0., z, ring_weight(i)]
                }).collect();
                (points, [n as u16, 8], [3, 3], [if torus { CIRCLE } else { ENDPOINT | BEZIER }, CIRCLE], f32::from(torus))
            }
            _ => unreachable!("operator without a primitive recipe"),
        };
        Self { points, dimensions, orders, flags, radius_and_softbody_weight }
    }
}

pub(super) fn placement(engine:&NativeEngine,kwargs:&Map<String,Value>,targets:&Targets)->Rna<Placement>{
    let scene=targets.scene(engine)?;
    let cursor=engine.value(scene)?;
    let align=choice(kwargs,"align","WORLD",&["WORLD","VIEW","CURSOR"])?;
    let mut rotation=vector3(kwargs,"rotation")?;
    if rotation.is_none() {
        let orientation=match align {
            "VIEW"=>super::viewport::region_data(engine,targets).and_then(|rv|{
                let [w,x,y,z]=rv.floats::<4>("viewquat").map(f64::from);
                let q=DQuat::from_xyzw(x,y,z,-w);
                (q.is_finite() && q.length_squared()>0.).then(||q.normalize())
            }),
            "CURSOR"=>{
                let matrix: [f64;16]=serde_json::from_value(engine.get_json(scene,"cursor.matrix")?)
                    .map_err(|e|ShimError::invalid(e.to_string()))?;
                Some(DMat4::from_cols_array(&matrix).to_scale_rotation_translation().1)
            }
            _=>None,
        };
        if let Some(q)=orientation {
            let (x,y,z)=q.to_euler(EulerRot::XYZEx);
            rotation=Some(json!([x,y,z]));
        }
    }
    Ok(Placement {
        location:vector3(kwargs,"location")?.or_else(||Some(json!(cursor.floats::<3>("cursor.location")))),
        rotation,
        scale:vector3(kwargs,"scale")?,
        matrix:None,
        enter_editmode:super::armature_edit::boolean(kwargs,"enter_editmode",false)?,
    })
}

pub(super) fn add(
    op: &str,
    engine: &mut NativeEngine,
    kwargs: &Map<String, Value>,
    targets: &Targets,
) -> Rna<&'static str> {
    // Blender does not consume the generic scale argument for legacy curves.
    let mut placement = placement(engine,kwargs,targets)?;
    placement.scale = None;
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
    let vec = |v: &Option<Value>| {
        v.as_ref().map_or(DVec3::ZERO, |v| DVec3::from_array(std::array::from_fn(|i| v[i].as_f64().unwrap())))
    };
    let angles = vec(&placement.rotation);
    let rotation = DQuat::from_euler(EulerRot::XYZEx, angles.x, angles.y, angles.z);
    let (curve, transform, world, index) = if let Some(object) = editing {
        let matrix = DMat4::from_scale_rotation_translation(DVec3::splat(radius), rotation, vec(&placement.location));
        let world = super::mesh_edit::object_world_dmat4(engine, object)?;
        let transform = world.inverse() * matrix;
        if !transform.is_finite() {
            return Err(ShimError::value("cannot place a spline in a singular object transform"));
        }
        let curve = engine.ptr(object, "data")?.ok_or_else(|| ShimError::missing("curve data"))?;
        let existing=engine.collection_items(curve,"splines")?;
        let index=existing.len();
        for spline in existing {
            let mut s=engine.legacy_edit_spline(spline)?;
            if s.points.iter().any(|p|p.selection.into_iter().any(|v|v)) {
                for p in &mut s.points {p.select(false);}
                engine.legacy_write_edit_spline(curve,Some(spline),&s,false)?;
            }
        }
        (curve, transform, world, index)
    } else {
        for object in targets.active(engine).into_iter().chain(targets.selected(engine)?) {
            if engine.value(object)?.int("mode")!=0 {engine.set_i32(object,"mode",0)?;}
        }
        let curve = engine.legacy_curve_new(name, if curve_type == 3 { "SURFACE" } else { "CURVE" })?;
        engine.set_json(curve, "dimensions", json!("3D"))?;
        if curve_type == 3 {
            engine.set_json(curve, "resolution_u", json!(4))?;
            engine.set_json(curve, "resolution_v", json!(4))?;
        }
        if name == "NurbsPath" {
            engine.set_json(curve, "use_path", json!(true))?;
        }
        (curve, DMat4::from_scale(DVec3::splat(radius)), DMat4::from_quat(rotation), 0)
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
        if matches!(name, "SurfSphere" | "SurfTorus") {
            let inverse = world.inverse();
            let center = transform.w_axis.truncate();
            let mut spun = Vec::with_capacity(points.len() * RING.len());
            for j in 0..RING.len() {
                let rotation = DQuat::from_rotation_z(j as f64 * std::f64::consts::FRAC_PI_4);
                let w = ring_weight(j);
                for &[x, y, z, weight] in &points {
                    let p = rotation * world.transform_vector3(DVec3::new(x as f64, y as f64, z as f64) - center);
                    let p = DVec3::new(p.x / f64::from(w), p.y / f64::from(w), p.z);
                    let [x, y, z] = (center + inverse.transform_vector3(p)).as_vec3().to_array();
                    spun.push([x, y, z, weight * w]);
                }
            }
            points = spun;
        }
        engine.legacy_spline_append(curve, LegacySplineGeometry::Nurbs {
            points: &points, dimensions, orders, flags, radius_and_softbody_weight,
        }, true)?;
    }
    engine.legacy_curve_set_active_point(curve,index as i64,-1)?;
    if editing.is_none() {
        let view_layer=targets.member("view_layer").map_or_else(||engine.view_layer(),Ok)?;
        let active=engine.ptr(view_layer,"active_layer_collection")?
            .map(|h|engine.ptr(h,"collection")).transpose()?.flatten();
        let scene=targets.scene(engine)?;
        let collection=active.or(engine.ptr(scene,"master_collection")?)
            .ok_or_else(||ShimError::missing("active scene collection"))?;
        let object=engine.create_unlinked_object(name,Some(curve))?;
        engine.link_object(collection,object)?;
        if let Some(value)=placement.location {engine.set_json(object,"location",value)?;}
        if let Some(value)=placement.rotation {engine.set_json(object,"rotation_euler",value)?;}
        engine.select(&[object],Some(object))?;
        if placement.enter_editmode {engine.set_i32(object,"mode",1)?;}
    }
    Ok("FINISHED")
}
