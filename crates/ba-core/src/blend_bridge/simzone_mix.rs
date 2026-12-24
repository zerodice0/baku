//! Interpolate only matching Blender bake items. The earlier sample owns
//! topology; IDs, when available, match moving points across topology changes.
use super::*;

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a * (1.0 - t) + b * t
}
fn remap(
    a: &[mesh_nodes::Attr],
    b: &[mesh_nodes::Attr],
    n: usize,
    m: usize,
) -> Option<Vec<Option<usize>>> {
    fn get(attrs: &[mesh_nodes::Attr]) -> Option<&mesh_nodes::Attr> {
        attrs
            .iter()
            .find(|a| a.name == "id" && a.domain == Domain::Point)
    }
    if let (
        Some(mesh_nodes::Attr {
            data: Data::Int(a), ..
        }),
        Some(mesh_nodes::Attr {
            data: Data::Int(b), ..
        }),
    ) = (get(a), get(b))
    {
        if a != b {
            let mut by_id = HashMap::new();
            for (i, &id) in b.iter().enumerate() {
                by_id.entry(id).or_insert(i);
            }
            return Some(a.iter().map(|id| by_id.get(id).copied()).collect());
        }
    }
    (n == m).then(|| (0..n).map(Some).collect())
}

fn attributes(a: &mut [mesh_nodes::Attr], b: &[mesh_nodes::Attr], map: &[Option<usize>], t: f32) {
    for a in a.iter_mut().filter(|a| {
        a.domain == Domain::Point
            && !matches!(
                a.name.as_str(),
                "id" | "curve_type"
                    | "nurbs_order"
                    | "knots_mode"
                    | "handle_type_left"
                    | "handle_type_right"
                    | ".reference_index"
            )
    }) {
        let Some(b) = b
            .iter()
            .find(|b| b.name == a.name && b.domain == a.domain && b.data.kind() == a.data.kind())
        else {
            continue;
        };
        match (&mut a.data, &b.data) {
            (Data::Float(a), Data::Float(b)) => {
                for (a, i) in a.iter_mut().zip(map) {
                    if let Some(b) = i.and_then(|i| b.get(i)) {
                        *a = lerp(*a, *b, t);
                    }
                }
            }
            (Data::Int(a), Data::Int(b)) => {
                for (a, i) in a.iter_mut().zip(map) {
                    if let Some(b) = i.and_then(|i| b.get(i)) {
                        *a = lerp(*a as f32, *b as f32, t).round() as i32;
                    }
                }
            }
            (Data::Vector(a), Data::Vector(b)) => {
                for (a, i) in a.iter_mut().zip(map) {
                    if let Some(b) = i.and_then(|i| b.get(i)) {
                        for (a, &b) in a.iter_mut().zip(b) {
                            *a = lerp(*a, b, t);
                        }
                    }
                }
            }
            _ => continue,
        }
        if !a.data.is_uniform() {
            a.storage = Storage::Array;
        }
    }
}

fn transform(a: Mat4, b: Mat4, t: f32) -> Mat4 {
    let (s1, r1, p1) = a.to_scale_rotation_translation();
    let (s2, r2, p2) = b.to_scale_rotation_translation();
    if r1.is_finite() && r2.is_finite() {
        Mat4::from_scale_rotation_translation(s1.lerp(s2, t), r1.slerp(r2, t), p1.lerp(p2, t))
    } else {
        a * (1.0 - t) + b * t
    }
}

fn geometry(a: &mut Rc<Geo>, b: &Geo, t: f32, budget: &mut usize) -> Result<()> {
    if Rc::strong_count(a) > 1 {
        charge(budget, a.size())?;
    }
    let a = Rc::make_mut(a);
    let bk = simzone_components::kind(b);
    let ak = simzone_components::kind(a);
    let other = if ak == bk && simzone_components::has_component(b) {
        Some(b)
    } else {
        b.components
            .iter()
            .find(|b| simzone_components::kind(b) == ak)
            .map(Rc::as_ref)
    };
    if let Some(b) = other {
        charge(budget, a.positions.len())?;
        if let Some(map) = remap(&a.attrs, &b.attrs, a.positions.len(), b.positions.len()) {
            for (a, i) in a.positions.iter_mut().zip(&map) {
                if let Some(b) = i.and_then(|i| b.positions.get(i)) {
                    for (a, &b) in a.iter_mut().zip(b) {
                        *a = lerp(*a, b, t);
                    }
                }
            }
            attributes(&mut a.attrs, &b.attrs, &map, t);
        }
    }
    for ac in &mut a.components {
        let bc = if simzone_components::kind(ac) == bk && simzone_components::has_component(b) {
            Some(b)
        } else {
            b.components
                .iter()
                .find(|bc| simzone_components::kind(bc) == simzone_components::kind(ac))
                .map(Rc::as_ref)
        };
        if let Some(bc) = bc {
            geometry(ac, bc, t, budget)?;
        }
    }
    if let (Some(a), Some(b)) = (&mut a.instances, &b.instances) {
        charge(budget, a.transforms.len())?;
        if let Some(map) = remap(&a.attrs, &b.attrs, a.transforms.len(), b.transforms.len()) {
            for (a, i) in a.transforms.iter_mut().zip(&map) {
                if let Some(b) = i.and_then(|i| b.transforms.get(i)) {
                    *a = transform(*a, *b, t);
                }
            }
            attributes(&mut a.attrs, &b.attrs, &map, t);
        }
    }
    Ok(())
}

pub(super) fn values(
    mut before: Rc<simzone::Values>,
    after: &simzone::Values,
    t: f32,
    budget: &mut usize,
) -> Result<Rc<simzone::Values>> {
    for (id, a) in Rc::make_mut(&mut before) {
        if let Some(b) = after.get(id) {
            value(a, b, t, budget, 0)?;
        }
    }
    Ok(before)
}

fn value(a: &mut Value, b: &Value, t: f32, budget: &mut usize, depth: usize) -> Result<()> {
    ensure!(depth < 64, "baked bundle interpolation nesting limit");
    match (a, b) {
        (Value::Geo(Some(a)), Value::Geo(Some(b))) => geometry(a, b, t, budget)?,
        (Value::Rotation(a), Value::Rotation(b)) => *a = a.slerp(*b, t),
        (Value::Color(a), Value::Color(b)) => {
            for (a, &b) in a.iter_mut().zip(b) {
                *a = lerp(*a, b, t);
            }
        }
        (Value::Matrix(a), Value::Matrix(b)) => *a = transform(*a, *b, t),
        (Value::Bundle(a), Value::Bundle(b)) => {
            charge(budget, a.len())?;
            for (name, ty, a) in Rc::make_mut(a) {
                if let Some((_, _, b)) = b.iter().find(|(key, kind, _)| key == name && kind == ty) {
                    value(a, b, t, budget, depth + 1)?;
                }
            }
        }
        (Value::Field(a), Value::Field(b)) => {
            let v = match (&**a, &**b) {
                (Field::Const(Scalar::Float(a)), Field::Const(Scalar::Float(b))) => {
                    Scalar::Float(lerp(*a, *b, t))
                }
                (Field::Const(Scalar::Int(a)), Field::Const(Scalar::Int(b))) => {
                    Scalar::Int(lerp(*a as f32, *b as f32, t).round() as i32)
                }
                (Field::Const(Scalar::Vector(a)), Field::Const(Scalar::Vector(b))) => {
                    Scalar::Vector(std::array::from_fn(|i| lerp(a[i], b[i], t)))
                }
                (Field::Const(Scalar::Bool(a)), Field::Const(Scalar::Bool(b))) => {
                    Scalar::Bool((t <= 0.5 && *a) || (t >= 0.5 && *b))
                }
                _ => return Ok(()),
            };
            *a = Rc::new(Field::Const(v));
        }
        _ => {}
    }
    Ok(())
}
