use super::{Attribute, DomResult, Handle, NativeEngine, Scope, Values, widths};

pub(super) fn capture(engine: &NativeEngine, data: Handle) -> Option<ba_alembic::Curves> {
    let src = ba_blend::strands::alembic::authored(engine.document(), data.old())?;
    let kind = *src.kinds.first()?;
    let cyclic = *src.cyclic.first()?;
    if src.kinds.iter().any(|&k| k != kind) || src.cyclic.iter().any(|&c| c != cyclic) {
        return None;
    }
    let (ty, basis) = match kind {
        0 => (1, 3),
        1 => (1, 0),
        2 => (0, 1),
        3 => (2, 2),
        _ => return None,
    };
    let knots = if kind == 3 {
        ba_blend::strands::alembic::export_knots(&src)?
    } else {
        Vec::new()
    };
    let mut counts = src.counts;
    let mut positions = src.positions;
    let radii = src.radii;
    if kind == 2 {
        let mut bezier = Vec::new();
        let mut start = 0;
        for n in &mut counts {
            let end = start + *n as usize;
            for i in start..end {
                bezier.push(positions[i]);
                if i + 1 < end || cyclic {
                    let next = if i + 1 == end { start } else { i + 1 };
                    bezier.extend([src.right[i], src.left[next]]);
                }
            }
            *n = n.checked_mul(3)?.checked_sub(if cyclic { 0 } else { 2 })?;
            start = end;
        }
        // Alembic's Blender exporter writes widths only on geometric controls.
        positions = bezier;
    }
    // Blender writes one velocity per stored point, handles not included.
    let attributes = velocity(engine, data)
        .map(super::export::velocity_attribute)
        .into_iter()
        .collect();
    Some(ba_alembic::Curves {
        attributes,
        positions,
        counts,
        basis: [ty, u8::from(cyclic), basis, basis],
        widths: Some(Attribute {
            name: "width".into(),
            interpretation: String::new(),
            extent: 1,
            scope: Scope::Vertex,
            values: Values::Floats(radii.into_iter().map(|r| r * 2.).collect()),
        }),
        weights: src.weights,
        knots,
        orders: if kind == 3 {
            src.orders.into_iter().map(|n| n as u8).collect()
        } else {
            Vec::new()
        },
    })
}

/// The point-domain float3 `velocity` attribute of a Curves ID.
fn velocity(engine: &NativeEngine, data: Handle) -> Option<Vec<f32>> {
    let attribute = ba_blend::strands::stored_attributes(engine.document(), data.old())?
        .into_iter()
        .find(|a| a.name == "velocity" && a.domain == 0 && a.data_type == 7 && !a.single)?;
    Some(attribute.bytes.as_chunks::<4>().0.iter().map(|&b| f32::from_le_bytes(b)).collect())
}

pub(super) fn data(
    engine: &mut NativeEngine,
    name: &str,
    c: ba_alembic::Curves,
    warnings: &mut Vec<String>,
) -> DomResult<(Handle, bool)> {
    let [curve_type, wrap, basis, _] = c.basis;
    let mut needs_archive = basis > 3;
    let mut cyclic = wrap == 1;
    let mut kind = match basis {
        0 => 1,
        1 => 2,
        2 => 3,
        3 => 0,
        _ => {
            warnings.push(format!("Object '{name}': unsupported Alembic curve basis {basis}; using its control polygon"));
            1
        }
    };
    if curve_type == 2 && c.orders.len() != c.counts.len() {
        warnings.push(format!("Object '{name}': variable-order Alembic curve has no valid orders; using its control polygon"));
        kind = 1;
        cyclic = false;
    }
    if kind == 2 && c.counts.iter().any(|&n| n % 3 != u32::from(!cyclic)) {
        warnings.push(format!(
            "Object '{name}': malformed Alembic Bézier handles; using its control polygon"
        ));
        kind = 1;
    }
    let data = engine.create(ba_core::dom::Kind::Curves, name)?;
    if c.counts.is_empty() {
        engine.curves_attribute_set_floats(data, "position", "POINT", 3, &[])?;
        return Ok((data, needs_archive));
    }
    let orders = if curve_type == 2 {
        c.orders
    } else {
        vec![if curve_type == 0 { 4 } else { 2 }; c.counts.len()]
    };
    let ba_blend::strands::alembic::ArchiveControls {
        indices,
        counts,
        orders,
        left,
        right,
    } = ba_blend::strands::alembic::archive_controls(
        &c.positions,
        &c.counts,
        kind,
        &orders,
        cyclic,
    )
    .ok_or_else(|| {
        ba_core::dom::ShimError::invalid(format!(
            "Object '{name}': malformed Alembic curve controls"
        ))
    })?;
    let knots = if kind == 3 {
        ba_blend::strands::alembic::import_knots(&c.knots, &c.counts, &counts, &orders)
    } else {
        c.knots.is_empty().then(Vec::new)
    };
    needs_archive |= knots.is_none();
    let counts: Vec<_> = counts.into_iter().map(|n| n as i32).collect();
    engine.curves_add(data, &counts)?;
    engine.curves_set_kind(data, kind as u8, cyclic)?;
    let positions: Vec<_> = indices.iter().map(|&i| c.positions[i]).collect();
    engine.curves_attribute_set_floats(data, "position", "POINT", 3, positions.as_flattened())?;
    let radii = widths(c.widths.as_ref(), c.positions.len(), &c.counts);
    if !radii.is_empty() {
        let selected: Vec<_> = indices.iter().map(|&i| radii[i]).collect();
        engine.curves_attribute_set_floats(data, "radius", "POINT", 1, &selected)?;
    } else if let Some(Attribute {
        scope: Scope::Vertex | Scope::Varying,
        values: Values::Floats(values),
        ..
    }) = &c.widths
        && values.len() == indices.len()
    {
        let values: Vec<_> = values.iter().map(|&x| x * 0.5).collect();
        engine.curves_attribute_set_floats(data, "radius", "POINT", 1, &values)?;
    }
    match kind {
        2 => {
            engine.curves_attribute_set_floats(
                data,
                "handle_left",
                "POINT",
                3,
                left.as_flattened(),
            )?;
            engine.curves_attribute_set_floats(
                data,
                "handle_right",
                "POINT",
                3,
                right.as_flattened(),
            )?;
            engine.curves_attribute_set_i8(
                data,
                "handle_type_left",
                false,
                vec![3; indices.len()],
            )?;
            engine.curves_attribute_set_i8(
                data,
                "handle_type_right",
                false,
                vec![3; indices.len()],
            )?;
        }
        3 => {
            engine.curves_attribute_set_i8(
                data,
                "nurbs_order",
                true,
                orders.into_iter().map(|n| n as u8).collect(),
            )?;
            engine.curves_attribute_set_i8(
                data,
                "knots_mode",
                true,
                vec![
                    if knots.as_ref().is_some_and(|v| !v.is_empty()) {
                        4
                    } else {
                        u8::from(curve_type == 0)
                    };
                    counts.len()
                ],
            )?;
            if c.weights.len() == c.positions.len() {
                let values: Vec<_> = indices.iter().map(|&i| c.weights[i]).collect();
                engine.curves_attribute_set_floats(data, "nurbs_weight", "POINT", 1, &values)?;
            }
            if let Some(values) = knots.as_ref().filter(|v| !v.is_empty()) {
                engine.curves_set_custom_knots(data, values)?;
            }
        }
        _ => {}
    }
    for a in c.attributes {
        let domain = match a.scope {
            Scope::Uniform => "CURVE",
            Scope::Constant | Scope::Vertex | Scope::Varying => "POINT",
            _ => "",
        };
        let n = if domain == "CURVE" {
            counts.len()
        } else {
            c.positions.len()
        };
        let extent = a.extent as usize;
        if let Values::Floats(v) = a.values
            && !domain.is_empty()
            && (1..=4).contains(&extent)
            // Velocities are stored per control point, without Bézier handles.
            && (v.len() == n * extent
                || v.len() == indices.len() * extent && a.name == "velocity"
                || (a.scope == Scope::Constant && v.len() == extent))
            && !matches!(
                a.name.as_str(),
                "position"
                    | "radius"
                    | "curve_type"
                    | "handle_left"
                    | "handle_right"
                    | "nurbs_weight"
                    | "nurbs_order"
                    | "cyclic"
                    | "knots_mode"
            )
        {
            if domain == "CURVE"
                || (v.len() == indices.len() * extent && a.scope != Scope::Constant)
            {
                engine.curves_attribute_set_floats(data, &a.name, domain, extent, &v)?;
            } else {
                let vals: Vec<_> = indices
                    .iter()
                    .flat_map(|&i| {
                        let j = if a.scope == Scope::Constant {
                            0
                        } else {
                            i * extent
                        };
                        v[j..j + extent].iter().copied()
                    })
                    .collect();
                engine.curves_attribute_set_floats(data, &a.name, domain, extent, &vals)?;
            }
        } else {
            warnings.push(format!(
                "Object '{name}': unsupported Alembic curve parameter '{}'",
                a.name
            ));
        }
    }
    if knots.is_none() {
        warnings.push(format!("Object '{name}': invalid Alembic custom knot layout retained in the archive; evaluating the implicit knots"));
    }
    Ok((data, needs_archive))
}
