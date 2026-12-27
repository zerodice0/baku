use super::{Op, Rna, Targets, choice, object_author::{require_active, text}};
use ba_core::dom::{Handle, NativeEngine, ShimError, MeshAttributeDomain as Domain, MeshAttributeInfo, MeshAttributeType as Type, MeshAttributeValues as Values};
use serde_json::{Map, Value};

const COLOR_TYPES: &[&str] = &["FLOAT_COLOR", "BYTE_COLOR"];
const COLOR_DOMAINS: &[&str] = &["POINT", "CORNER"];
const KNOWN_TYPES: &[&str] = &["FLOAT", "INT", "BOOLEAN", "FLOAT_VECTOR", "FLOAT_COLOR", "QUATERNION", "FLOAT4X4", "STRING", "INT8", "INT16_2D", "INT32_2D", "FLOAT2", "FLOAT4", "BYTE_COLOR"];

pub(super) const OPS: &[Op] = &[
    Op { id: "geometry.attribute_add", keys: &["name", "domain", "data_type"], poll: mesh, run: |e, a, t, _| add(e, a, t, false) },
    Op { id: "geometry.attribute_convert", keys: &["mode", "domain", "data_type"], poll: convertible, run: |e, a, t, _| convert_attribute(e, a, t) },
    Op { id: "geometry.attribute_remove", keys: &[], poll: has_attribute, run: |e, _, t, _| {
        let mesh = data(e, t)?;
        let Some(attr) = active_attribute(e, mesh)? else { return Ok("CANCELLED"); };
        e.remove_active_mesh_attribute(mesh, &attr.name)?;
        Ok("FINISHED")
    } },
    Op { id: "geometry.color_attribute_render_set", keys: &["name"], poll: mesh, run: |e, a, t, _| {
        let mesh = data(e, t)?;
        let name = text(a, "name", "")?;
        if !e.mesh_attributes(mesh)?.iter().any(|attr| attr.name == name && COLOR_TYPES.contains(&attr.data_type) && COLOR_DOMAINS.contains(&attr.domain)) {
            return Ok("CANCELLED");
        }
        e.set_str(mesh, "default_color_attribute", name)?;
        Ok("FINISHED")
    } },
    Op { id: "geometry.color_attribute_add", keys: &["name", "domain", "data_type", "color"], poll: mesh, run: |e, a, t, _| add(e, a, t, true) },
    Op { id: "geometry.color_attribute_convert", keys: &["domain", "data_type"], poll: has_color, run: |e, a, t, _| convert(e, a, t) },
    Op { id: "geometry.color_attribute_duplicate", keys: &[], poll: has_color, run: |e, _, t, _| duplicate(e, t) },
    Op { id: "geometry.color_attribute_remove", keys: &[], poll: has_color, run: |e, _, t, _| {
        let mesh = data(e, t)?;
        let Some(attr) = active_color(e, mesh)? else { return Ok("CANCELLED"); };
        e.mesh_attribute_remove(mesh, &attr.name)?;
        Ok("FINISHED")
    } },
];

fn mesh(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.active(e).is_some_and(|ob| e.value(ob).is_ok_and(|v| {
        v.int("type") == 1 && v.ptr("id.lib") == 0 && v.follow("data").is_some_and(|d| d.ptr("id.lib") == 0)
    }))
}

fn data(e: &NativeEngine, t: &Targets) -> Rna<Handle> {
    e.ptr(require_active(e, t)?, "data")?.ok_or_else(|| ShimError::missing("mesh data"))
}

fn active_attribute(e: &NativeEngine, mesh: Handle) -> Rna<Option<MeshAttributeInfo>> {
    let index = e.value(mesh)?.int("attributes_active_index");
    if index < 0 { return Ok(None); }
    Ok(e.mesh_attributes(mesh)?.into_iter().nth(index as usize))
}

fn has_attribute(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    mode == "OBJECT" && mesh(e, t, mode)
        && data(e, t).and_then(|h| active_attribute(e, h)).is_ok_and(|attr| attr.is_some())
}

/// `geometry_attribute_convert_poll`: an active attribute on a mesh outside edit mode.
fn convertible(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    mode != "EDIT" && mesh(e, t, mode)
        && data(e, t).and_then(|h| active_attribute(e, h)).is_ok_and(|attr| attr.is_some())
}

fn has_color(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    mesh(e, t, mode) && data(e, t).and_then(|h| active_color(e, h)).is_ok_and(|v| v.is_some())
}

fn active_color(e: &NativeEngine, mesh: Handle) -> Rna<Option<MeshAttributeInfo>> {
    let value = e.value(mesh)?;
    let name = value.string("active_color_attribute");
    Ok(e.mesh_attributes(mesh)?.into_iter().find(|a| {
        (name.is_empty() || a.name == name) && COLOR_TYPES.contains(&a.data_type) && COLOR_DOMAINS.contains(&a.domain)
    }))
}

fn unique(name: &str, attrs: &[MeshAttributeInfo]) -> Rna<String> {
    if name.contains('\0') { return Err(ShimError::value("attribute name contains NUL")); }
    let names: std::collections::HashSet<_> = attrs.iter().map(|a| a.name.as_str()).collect();
    let name = &name[..name.floor_char_boundary(63)];
    if !names.contains(name) { return Ok(name.to_owned()); }
    let (base, min) = name.rsplit_once('.').and_then(|(base, suffix)| suffix.parse::<usize>().ok().map(|n| (base, n + 1))).unwrap_or((name, 1));
    for i in min.. {
        let suffix = format!(".{i:03}");
        let base = &base[..base.floor_char_boundary(63 - suffix.len())];
        let candidate = format!("{base}{suffix}");
        if !names.contains(candidate.as_str()) { return Ok(candidate); }
    }
    unreachable!("finitely many attributes")
}

fn domain_and_type<'a>(a: &'a Map<String, Value>, color: bool) -> Rna<(Domain, &'a str)> {
    let domains = if color { COLOR_DOMAINS } else { &["POINT", "EDGE", "FACE", "CORNER", "CURVE", "INSTANCE", "LAYER"] };
    let domain = choice(a, "domain", "POINT", domains)?;
    let data_type = choice(a, "data_type", if color { "FLOAT_COLOR" } else { "FLOAT" }, if color { COLOR_TYPES } else { KNOWN_TYPES })?;
    Ok((Domain::from_name(domain).ok_or_else(|| ShimError::unsupported(format!("domain={domain}: unavailable on a mesh")))?, data_type))
}

fn types(a: &Map<String, Value>, color: bool) -> Rna<(Domain, Type)> {
    let (domain, data_type) = domain_and_type(a, color)?;
    Ok((domain, Type::from_name(data_type).ok_or_else(|| ShimError::unsupported(format!("data_type={data_type}: unavailable on a mesh")))?))
}

fn add(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets, color: bool) -> Rna<&'static str> {
    let mesh = data(e, t)?;
    let (domain, data_type) = domain_and_type(a, color)?;
    let requested = text(a, "name", "Attribute")?;
    let attributes = e.mesh_attributes(mesh)?;
    let name = unique(if requested.is_empty() { "Attribute" } else { requested }, &attributes)?;
    let Some(kind) = Type::from_name(data_type) else {
        e.mesh_attribute_add_raw(mesh, &name, domain, data_type)?;
        e.set_mesh_active_attribute(mesh, &name)?;
        return Ok("FINISHED");
    };
    let count = e.mesh_attribute_domain_count(mesh, domain)?;
    if matches!(kind, Type::Int | Type::Bool | Type::Int8 | Type::Int16_2D | Type::Int32_2D) {
        e.mesh_attribute_set(mesh, &name, domain, kind, Values::Ints(&vec![0; count * kind.width()]))?;
    } else if matches!(kind, Type::FloatColor | Type::ByteColor) {
        let rgba = if color {
            if let Some(value) = a.get("color") {
                let rgba = value.as_array().filter(|v| v.len() == 4).ok_or_else(|| ShimError::value("'color' expects four numbers"))?;
                let mut out = [0.0; 4];
                for (slot, value) in out.iter_mut().zip(rgba) {
                    let value = value.as_f64().filter(|v| v.is_finite()).ok_or_else(|| ShimError::value("'color' expects four finite numbers"))?;
                    *slot = value.clamp(0.0, 3.402823466e38) as f32;
                }
                out
            } else { [0.0, 0.0, 0.0, 1.0] }
        } else { [1.0; 4] };
        e.mesh_attribute_set(mesh, &name, domain, kind, Values::Floats(vec![rgba; count].as_flattened()))?;
    } else if kind == Type::Quaternion {
        e.mesh_attribute_set(mesh, &name, domain, kind, Values::Floats(vec![[1.0, 0.0, 0.0, 0.0]; count].as_flattened()))?;
    } else {
        e.mesh_attribute_set(mesh, &name, domain, kind, Values::Floats(&vec![0.0; count * kind.width()]))?;
    }
    if color { e.set_str(mesh, "active_color_attribute", &name)?; }
    else { e.set_mesh_active_attribute(mesh, &name)?; }
    Ok("FINISHED")
}

fn duplicate(e: &mut NativeEngine, t: &Targets) -> Rna<&'static str> {
    let mesh = data(e, t)?;
    let Some(attr) = active_color(e, mesh)? else { return Ok("CANCELLED"); };
    let name = unique(&attr.name, &e.mesh_attributes(mesh)?)?;
    let kind = Type::from_name(attr.data_type).unwrap();
    let domain = Domain::from_name(attr.domain).unwrap();
    let floats = e.foreach_get_floats(mesh, "color_attributes", &attr.name, 4)?;
    e.mesh_attribute_set(mesh, &name, domain, kind, Values::Floats(&floats))?;
    e.set_str(mesh, "active_color_attribute", &name)?;
    Ok("FINISHED")
}

fn convert_attribute(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets) -> Rna<&'static str> {
    let mesh = data(e, t)?;
    let Some(attr) = active_attribute(e, mesh)? else { return Ok("CANCELLED"); };
    let mode = choice(a, "mode", "GENERIC", &["GENERIC", "VERTEX_GROUP"])?;
    let (domain, kind) = types(a, false)?;
    let from = Domain::from_name(attr.domain).unwrap();
    let src_kind = Type::from_name(attr.data_type).unwrap();
    if mode == "GENERIC" && domain == from && kind == src_kind { return Ok("FINISHED"); }
    if COLOR_DOMAINS.contains(&attr.domain) && COLOR_TYPES.contains(&attr.data_type)
        && matches!(kind, Type::FloatColor | Type::ByteColor) && matches!(domain, Domain::Point | Domain::Corner) && mode == "GENERIC"
    {
        return convert_color(e, mesh, attr, domain, kind);
    }
    if mode != "GENERIC" || !matches!(kind, Type::Float | Type::Int | Type::Bool)
        || !matches!(src_kind, Type::Float | Type::Int | Type::Bool)
    {
        let requested_domain = text(a, "domain", "POINT")?;
        let requested_type = text(a, "data_type", "FLOAT")?;
        return Err(ShimError::unsupported(format!("mode={mode}, domain={requested_domain}, data_type={requested_type}: cannot convert from {} on {}", attr.data_type, attr.domain)));
    }
    if kind != Type::Float && src_kind != Type::Float && domain == from {
        let mut values = e.foreach_get_ints(mesh, "attributes", &attr.name, 1)?;
        if kind == Type::Bool { for v in &mut values { *v = i32::from(*v != 0); } }
        e.mesh_attribute_set(mesh, &attr.name, domain, kind, Values::Ints(&values))?;
    } else {
        let input: Vec<f32> = if src_kind == Type::Float {
            e.foreach_get_floats(mesh, "attributes", &attr.name, 1)?
        } else {
            e.foreach_get_ints(mesh, "attributes", &attr.name, 1)?.into_iter().map(|x| x as f32).collect()
        };
        let values = if from == domain { input } else {
            let topo = e.mesh_read(mesh)?;
            let avg = |iter: &[i32]| {
                if iter.is_empty() { 0.0 } else { iter.iter().map(|&i| input[i as usize]).sum::<f32>() / iter.len() as f32 }
            };
            match (from, domain) {
                (Domain::Point, Domain::Edge) => topo.edges.iter().map(|edge| avg(edge)).collect(),
                (Domain::Point, Domain::Face) => (0..topo.face_count()).map(|i| avg(topo.face_verts(i).unwrap_or_default())).collect(),
                (Domain::Point, Domain::Corner) => topo.corner_verts.iter().map(|&i| input[i as usize]).collect(),
                (Domain::Edge, Domain::Corner) => topo.corner_edges.iter().map(|&i| input[i as usize]).collect(),
                (Domain::Face, Domain::Corner) => topo.face_offsets.windows(2).enumerate()
                    .flat_map(|(i, f)| std::iter::repeat_n(input[i], (f[1] - f[0]) as usize)).collect(),
                _ => return Err(ShimError::unsupported(format!("domain={}: conversion from {} is not supported", text(a, "domain", "POINT")?, attr.domain))),
            }
        };
        if kind == Type::Float {
            e.mesh_attribute_set(mesh, &attr.name, domain, kind, Values::Floats(&values))?;
        } else {
            let ints: Vec<i32> = values.into_iter().map(|x| if kind == Type::Bool { i32::from(x != 0.0) } else { x as i32 }).collect();
            e.mesh_attribute_set(mesh, &attr.name, domain, kind, Values::Ints(&ints))?;
        }
    }
    e.set_mesh_active_attribute(mesh, &attr.name)?;
    Ok("FINISHED")
}

fn convert(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets) -> Rna<&'static str> {
    let mesh = data(e, t)?;
    let Some(attr) = active_color(e, mesh)? else { return Ok("CANCELLED"); };
    let (dst_domain, dst_kind) = types(a, true)?;
    convert_color(e, mesh, attr, dst_domain, dst_kind)
}

fn convert_color(e: &mut NativeEngine, mesh: Handle, attr: MeshAttributeInfo, dst_domain: Domain, dst_kind: Type) -> Rna<&'static str> {
    let src_domain = Domain::from_name(attr.domain).unwrap();
    let src_kind = Type::from_name(attr.data_type).unwrap();
    if src_domain == dst_domain && src_kind == dst_kind { return Ok("FINISHED"); }
    let mut floats = e.foreach_get_floats(mesh, "color_attributes", &attr.name, 4)?;
    if src_domain != dst_domain {
        let corners = e.foreach_get_ints(mesh, "loops", "vertex_index", 1)?;
        let values = floats.as_chunks::<4>().0;
        floats = if dst_domain == Domain::Corner {
            corners.iter().flat_map(|&i| values[i as usize]).collect()
        } else {
            let count = e.mesh_attribute_domain_count(mesh, Domain::Point)?;
            let mut points = vec![[0.0f32; 4]; count];
            let mut hits = vec![0usize; count];
            for (&i, rgba) in corners.iter().zip(values) {
                let i = i as usize;
                for (acc, value) in points[i].iter_mut().zip(rgba) { *acc += value; }
                hits[i] += 1;
            }
            for (value, count) in points.iter_mut().zip(hits) {
                if count != 0 { for channel in value { *channel /= count as f32; } }
            }
            points.into_iter().flatten().collect()
        };
    }
    e.mesh_attribute_set(mesh, &attr.name, dst_domain, dst_kind, Values::Floats(&floats))?;
    Ok("FINISHED")
}
