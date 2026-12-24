use super::author::deform_only;
use super::{Handle, Key, NativeEngine, Result, ShimError};
use crate::bmesh::{
    Edge, Mesh as Cage,
    attrs::{AttrElem, CornerDomainAttr, EdgeDomainAttr},
};
use crate::dom::mesh::blend_mesh_to_bmesh;
use ba_blend::mesh::{ColorAttribute, CustomNormals, Mesh, MeshDomain};
use glam::Vec2;
use std::collections::{BTreeMap, HashMap};

const NOT_FIRST: &str = "Applied modifier was not first, result may not be as expected";
const CARRIER: &str = ".baku_apply_attr.";

fn non_geometrical(kind: &str) -> bool {
    matches!(
        kind,
        "DATA_TRANSFER"
            | "UV_PROJECT"
            | "UV_WARP"
            | "VERTEX_WEIGHT_EDIT"
            | "VERTEX_WEIGHT_MIX"
            | "VERTEX_WEIGHT_PROXIMITY"
    )
}

fn slot_kind(domain: MeshDomain) -> Result<&'static str> {
    match domain {
        MeshDomain::Point => Ok("POINT"),
        MeshDomain::Corner => Ok("CORNER"),
        MeshDomain::Face => Ok("FACE"),
        MeshDomain::Edge => Ok("EDGE"),
        _ => Err(ShimError::unsupported("unsupported mesh attribute domain")),
    }
}

struct Carry {
    names: Vec<String>,
    domain: MeshDomain,
    shape: AttrElem,
    values: Vec<Vec<[f32; 4]>>,
}

fn int_channels(value: i32) -> [f32; 2] {
    [(value >> 16) as f32, (value as u16) as f32]
}

fn int_value(v: [f32; 2]) -> i32 {
    (f64::from(v[0]) * 65536.0 + f64::from(v[1])).round() as i32
}

fn pack(value: AttrElem, part: usize) -> [f32; 4] {
    match value {
        AttrElem::Bool(b) => [u8::from(b).into(), 0., 0., 0.],
        AttrElem::Int8(i) => [i.into(), 0., 0., 0.],
        AttrElem::Int16_2([i, j]) => [i.into(), j.into(), 0., 0.],
        AttrElem::Float4x4(m) => m[part * 4..part * 4 + 4].try_into().expect("matrix column"),
        AttrElem::Int(i) => {
            let [a, b] = int_channels(i);
            [a, b, 0., 0.]
        }
        AttrElem::Int2([i, j]) => {
            let [a, b] = int_channels(i);
            let [c, d] = int_channels(j);
            [a, b, c, d]
        }
        AttrElem::Float(x) => [x, 0., 0., 0.],
        AttrElem::Float2([x, y]) => [x, y, 0., 0.],
        AttrElem::Float3([x, y, z]) => [x, y, z, 0.],
        AttrElem::ColorFloat(c) => c,
        AttrElem::ColorByte(c) => c.map(f32::from),
    }
}

fn unpack(shape: AttrElem, [a, b, c, d]: [f32; 4]) -> AttrElem {
    match shape {
        AttrElem::Bool(_) => AttrElem::Bool(a >= 0.5),
        AttrElem::Int8(_) => AttrElem::Int8(a.round() as i8),
        AttrElem::Int16_2(_) => AttrElem::Int16_2([a.round() as i16, b.round() as i16]),
        AttrElem::Float4x4(_) => unreachable!("matrices use four carriers"),
        AttrElem::Int(_) => AttrElem::Int(int_value([a, b])),
        AttrElem::Int2(_) => AttrElem::Int2([int_value([a, b]), int_value([c, d])]),
        AttrElem::Float(_) => AttrElem::Float(a),
        AttrElem::Float2(_) => AttrElem::Float2([a, b]),
        AttrElem::Float3(_) => AttrElem::Float3([a, b, c]),
        AttrElem::ColorFloat(_) => AttrElem::ColorFloat([a, b, c, d]),
        AttrElem::ColorByte(_) => AttrElem::ColorByte([a, b, c, d].map(|v| v.round() as u8)),
    }
}

fn carry(carries: &mut Vec<Carry>, domain: MeshDomain, values: impl IntoIterator<Item = AttrElem>) {
    let mut values = values.into_iter();
    let first = values.next();
    let shape = first.unwrap_or(AttrElem::Float(0.));
    let width = if matches!(shape, AttrElem::Float4x4(_)) { 4 } else { 1 };
    let mut packed: Vec<Vec<[f32; 4]>> = (0..width).map(|_| Vec::new()).collect();
    for value in first.into_iter().chain(values) {
        for (part, column) in packed.iter_mut().enumerate() {
            column.push(pack(value, part));
        }
    }
    carries.push(Carry {
        names: (0..width).map(|part| format!("{CARRIER}{}.{}", carries.len(), part)).collect(),
        domain,
        shape,
        values: packed,
    });
}

fn unpack_carry(cage: &Mesh, channel: &Carry, count: usize) -> Option<Vec<AttrElem>> {
    if matches!(channel.shape, AttrElem::Float4x4(_)) {
        let [a, b, c, d] = channel.names.as_slice() else { unreachable!("matrix carrier layout") };
        let (a, b, c, d) = (find_carry(cage, a, count)?, find_carry(cage, b, count)?, find_carry(cage, c, count)?, find_carry(cage, d, count)?);
        Some((0..count).map(|i| {
            let mut matrix = [0.; 16];
            for (part, values) in [a, b, c, d].into_iter().enumerate() {
                matrix[part * 4..part * 4 + 4].copy_from_slice(&values[i]);
            }
            AttrElem::Float4x4(matrix)
        }).collect())
    } else {
        Some(find_carry(cage, &channel.names[0], count)?.iter().map(|&v| unpack(channel.shape, v)).collect())
    }
}

fn edge(a: usize, b: usize) -> Edge {
    [a.min(b), a.max(b)]
}

fn find_carry<'a>(cage: &'a Mesh, carrier: &str, len: usize) -> Option<&'a [[f32; 4]]> {
    cage.colors
        .iter()
        .find(|c| c.name == carrier && c.values.len() == len)
        .map(|c| c.values.as_slice())
}

fn missing(name: &str, domain: MeshDomain) -> ShimError {
    let domain = slot_kind(domain).unwrap_or("unknown");
    ShimError::unsupported(format!(
        "Modifier evaluation did not preserve {domain} attribute '{name}'"
    ))
}

fn same_topology(a: &Cage, b: &Cage) -> bool {
    a.positions.len() == b.positions.len()
        && a.edges == b.edges
        && a.faces.len() == b.faces.len()
        && a.faces.iter().zip(&b.faces).all(|(a, b)| {
            a.corners
                .iter()
                .map(|c| c.vertex)
                .eq(b.corners.iter().map(|c| c.vertex))
        })
}

fn merge_uvs(cage: &mut Cage) {
    let mut pinned: HashMap<usize, Vec<Vec2>> = HashMap::new();
    let merge = |pinned: &mut HashMap<usize, Vec<Vec2>>, vertex, value: Vec2| {
        let row = pinned.entry(vertex).or_default();
        if let Some(&reference) = row.iter().find(|&&uv| uv.distance_squared(value) < 1.0e-10) {
            reference
        } else {
            row.push(value);
            value
        }
    };
    for corner in cage.faces.iter_mut().flat_map(|face| &mut face.corners) {
        corner.uv = merge(&mut pinned, corner.vertex, corner.uv);
    }
    for attr in cage
        .attrs
        .corner_attrs
        .iter_mut()
        .filter(|attr| attr.data_type == 6)
    {
        pinned.clear();
        for (corner, value) in cage
            .faces
            .iter()
            .flat_map(|face| &face.corners)
            .zip(attr.values.iter_mut().flatten())
        {
            if let AttrElem::Float2(uv) = value {
                *uv = merge(&mut pinned, corner.vertex, Vec2::from_array(*uv)).to_array();
            }
        }
    }
}

fn bake(
    engine: &NativeEngine,
    object: Handle,
    modifier: Handle,
    kind: &str,
    merge_customdata: bool,
) -> Result<Cage> {
    let authored = engine
        .value(object)?
        .follow("data")
        .ok_or_else(|| ShimError::invalid("missing mesh data"))?;
    let active_uv = authored.string("active_uv_map_attribute");
    let mut source = engine.bmesh_read(object)?;
    let mut carriers = Vec::new();
    let mut edges = None;
    let remaps = !deform_only(kind) && !non_geometrical(kind);
    if remaps {
        for attr in &source.attrs.point_attrs {
            carry(
                &mut carriers,
                MeshDomain::Point,
                attr.values.iter().copied(),
            );
        }
        for attr in &source.attrs.face_attrs {
            carry(&mut carriers, MeshDomain::Face, attr.values.iter().copied());
        }
        for attr in &source.attrs.corner_attrs {
            carry(
                &mut carriers,
                MeshDomain::Corner,
                attr.values.iter().flatten().copied(),
            );
        }
        if matches!(kind, "ARRAY" | "MIRROR" | "BUILD") && !source.attrs.edge_attrs.is_empty() {
            edges = Some(carriers.len());
            carry(
                &mut carriers,
                MeshDomain::Point,
                (0..source.positions.len()).map(|i| AttrElem::Int(i as i32)),
            );
        }
    }
    let evaluated = crate::blend_bridge::apply_modifier_cage(
        engine.document(),
        object.old(),
        modifier.old(),
        |mesh| {
            if !active_uv.is_empty()
                && let Some(uv) = mesh.uv_map(active_uv)
            {
                mesh.uvs = uv.values.clone();
            }
            for packed in &mut carriers {
                for (name, values) in packed.names.iter_mut().zip(&mut packed.values) {
                    while mesh.colors.iter().any(|c| c.name == *name) {
                        name.push('_');
                    }
                    mesh.colors.push(ColorAttribute {
                        name: name.clone(),
                        domain: packed.domain,
                        values: std::mem::take(values),
                    });
                }
            }
        },
    )
    .map_err(ShimError::from)?;
    let mut output = blend_mesh_to_bmesh(&evaluated)?;
    let identical = same_topology(&source, &output);
    let corners: usize = output.faces.iter().map(|face| face.corners.len()).sum();
    if corners > 0
        && evaluated.uvs.len() != corners
        && engine
            .mesh_attributes(object)?
            .iter()
            .any(|attr| attr.domain == "CORNER" && attr.data_type == "FLOAT2")
    {
        return Err(missing("active UV map", MeshDomain::Corner));
    }
    if !source.attrs.vertex_weights.iter().all(Vec::is_empty)
        && evaluated.weights.len() != output.positions.len()
    {
        return Err(ShimError::unsupported(
            "Modifier evaluation did not preserve vertex group weights",
        ));
    }
    if !evaluated.vertex_groups.is_empty()
        && evaluated.vertex_groups != source.attrs.vertex_group_names
    {
        return Err(ShimError::unsupported(
            "Modifier evaluation changed the mesh vertex group list",
        ));
    }
    let mut channels = carriers.iter();
    if !identical || remaps {
        for (domain, count, attrs) in [
            (
                MeshDomain::Point,
                output.positions.len(),
                &mut source.attrs.point_attrs,
            ),
            (
                MeshDomain::Face,
                output.faces.len(),
                &mut source.attrs.face_attrs,
            ),
        ] {
            for attr in attrs {
                let channel = channels.next();
                if let Some(channel) = channel
                    && let Some(values) = unpack_carry(&evaluated, channel, count)
                {
                    attr.values = values;
                } else if count == 0 {
                    attr.values.clear();
                } else if !identical {
                    return Err(missing(&attr.name, domain));
                }
            }
        }
    }
    for attr in &mut source.attrs.corner_attrs {
        let channel = channels.next();
        let exact_uv = evaluated
            .uv_map(&attr.name)
            .filter(|layer| layer.values.len() == corners);
        if attr.data_type == 6
            && let Some(uv) = exact_uv
        {
            let mut values = uv.values.iter();
            attr.values = output
                .faces
                .iter()
                .map(|f| {
                    values
                        .by_ref()
                        .take(f.corners.len())
                        .copied()
                        .map(AttrElem::Float2)
                        .collect()
                })
                .collect();
        } else if let Some(channel) = channel
            && let Some(values) = unpack_carry(&evaluated, channel, corners)
        {
            let mut values = values.into_iter();
            attr.values = output
                .faces
                .iter()
                .map(|f| {
                    values
                        .by_ref()
                        .take(f.corners.len())
                        .collect()
                })
                .collect();
        } else if corners == 0 {
            attr.values.clear();
        } else if !identical {
            return Err(missing(&attr.name, MeshDomain::Corner));
        }
    }
    if !identical {
        let provenance = edges
            .and_then(|i| find_carry(&evaluated, &carriers[i].names[0], output.positions.len()));
        for attr in &mut source.attrs.edge_attrs {
            if (attr.name == "sharp_edge" && evaluated.sharp_edge.len() == output.edges.len())
                || output.edges.is_empty()
            {
                attr.values.clear();
                continue;
            }
            let values = provenance.ok_or_else(|| missing(&attr.name, MeshDomain::Edge))?;
            let src = std::mem::take(&mut attr.values);
            for &[a, b] in &output.edges {
                let [ai, bi] =
                    [a, b].map(|index| int_value([values[index][0], values[index][1]]) as usize);
                let &v = src
                    .get(&edge(ai, bi))
                    .ok_or_else(|| missing(&attr.name, MeshDomain::Edge))?;
                attr.values.insert(edge(a, b), v);
            }
        }
    }
    if !evaluated.sharp_edge.is_empty() {
        let values: BTreeMap<_, _> = output
            .edges
            .iter()
            .zip(&evaluated.sharp_edge)
            .map(|(&[a, b], &v)| (edge(a, b), AttrElem::Bool(v)))
            .collect();
        source.attrs.edge_attrs.retain(|a| a.name != "sharp_edge");
        source.attrs.edge_attrs.push(EdgeDomainAttr {
            name: "sharp_edge".into(),
            data_type: 0,
            default: AttrElem::Bool(false),
            values,
        });
    }
    if let Some(CustomNormals::Float(domain, normals)) = evaluated.custom_normals {
        let len = match domain {
            MeshDomain::Point => output.positions.len(),
            MeshDomain::Face => output.faces.len(),
            MeshDomain::Corner => corners,
            _ => return Err(missing("custom_normal", domain)),
        };
        if len != normals.len() {
            return Err(missing("custom_normal", domain));
        }
        let mut loop_index = 0;
        let values = output
            .faces
            .iter()
            .enumerate()
            .map(|(face, f)| {
                f.corners
                    .iter()
                    .map(|corner| {
                        let index = match domain {
                            MeshDomain::Point => corner.vertex,
                            MeshDomain::Face => face,
                            _ => loop_index,
                        };
                        loop_index += 1;
                        AttrElem::Float3(normals[index])
                    })
                    .collect()
            })
            .collect();
        source
            .attrs
            .corner_attrs
            .retain(|attr| attr.name != "custom_normal");
        source.attrs.corner_attrs.push(CornerDomainAttr {
            name: "custom_normal".into(),
            data_type: 7,
            default: AttrElem::Float3([0.; 3]),
            values,
        });
    }
    source.attrs.vertex_weights = evaluated.weights;
    output.attrs = source.attrs;
    if merge_customdata && remaps && !evaluated.uvs.is_empty() {
        merge_uvs(&mut output);
    }
    Ok(output)
}

impl NativeEngine {
    fn modifier_apply_target(
        &self,
        object: Handle,
        modifier: Handle,
    ) -> Result<(Handle, &'static str, Option<&'static str>)> {
        self.writable(object)?;
        let ob = self.value(object)?;
        if ob.ty() != "Object" || ob.int("type") != 1 {
            return Err(ShimError::unsupported(
                "Applying modifiers currently requires a mesh object",
            ));
        }
        if ob.int("mode") & 1 != 0 {
            return Err(ShimError::invalid(
                "Modifiers cannot be applied in edit mode",
            ));
        }
        let mesh = self.handle(Key::id(ob.ptr("data")))?;
        self.writable(mesh)?;
        if ob.ptr("id.override_library") != 0 || self.value(mesh)?.ptr("id.override_library") != 0 {
            return Err(ShimError::linked(
                "Modifiers cannot be applied on override data",
            ));
        }
        let stack = self.modifiers(object)?;
        let index = stack
            .iter()
            .position(|&m| m == modifier)
            .ok_or_else(|| ShimError::missing("modifier is not on this object"))?;
        Ok((
            mesh,
            self.modifier_kind(modifier)?,
            (index > 0).then_some(NOT_FIRST),
        ))
    }

    /// Bake just this modifier into the original mesh; the remaining stack is untouched.
    pub fn apply_modifier(
        &mut self,
        object: Handle,
        modifier: Handle,
        single_user: bool,
        merge_customdata: bool,
    ) -> Result<Option<&'static str>> {
        let (mesh, kind, warning) = self.modifier_apply_target(object, modifier)?;
        if warning.is_some() {
            for previous in self
                .modifiers(object)?
                .into_iter()
                .take_while(|h| *h != modifier)
            {
                if self.modifier_kind(previous)? != "MULTIRES"
                    || self.value(previous)?.int("totlvl") == 0
                {
                    continue;
                }
                if deform_only(kind) || kind == "NODES" {
                    return Err(ShimError::unsupported(
                        "Applying a modifier to Multires grids is unsupported",
                    ));
                }
                if self.value(object)?.int("mode") & 2 != 0 && !non_geometrical(kind) {
                    return Err(ShimError::invalid(
                        "Constructive modifier cannot be applied to multi-res data in sculpt mode",
                    ));
                }
            }
        }
        let value = self.value(mesh)?;
        let users = self.doc.id_users(mesh.old()) - i64::from(value.int("id.flag") & (1 << 9) != 0);
        if users > 1 && !single_user {
            return Err(ShimError::invalid(
                "Modifiers cannot be applied to multi-user data",
            ));
        }
        let key = value.ptr("key");
        if key != 0 && !non_geometrical(kind) {
            return Err(ShimError::invalid(
                "Modifier cannot be applied to a mesh with shape keys",
            ));
        }
        let cage = bake(self, object, modifier, kind, merge_customdata)?;
        self.transaction(|engine| {
            let target = if users > 1 {
                let copy = engine.copy_id(mesh)?;
                // The generic ID copy preserves external ID references, including Key.
                if key != 0 {
                    let original_key = engine.handle(Key::id(key))?;
                    let copied_key = engine.copy_id(original_key)?;
                    engine.edit(|e| {
                        e.ptr(copy.key, "key", copied_key.old())?;
                        e.ptr(copied_key.key, "from", copy.old())
                    })?;
                }
                engine.set_ptr(object, "data", Some(copy))?;
                copy
            } else {
                mesh
            };
            if !cage.attrs.vertex_group_names.is_empty() {
                let existing = engine.value(target)?;
                let verts = existing
                    .int("totvert")
                    .max(existing.int("verts_num"))
                    .max(0) as usize;
                if verts != cage.positions.len() {
                    engine.replace_mesh_weights(target, &[])?;
                }
            }
            engine.bmesh_write(target, &cage)?;
            engine.remove_object_modifier(object, modifier)?;
            Ok(warning)
        })
    }

    /// Capture the result of a deform-only modifier as a relative key block.
    pub fn apply_modifier_as_shapekey(
        &mut self,
        object: Handle,
        modifier: Handle,
        keep_modifier: bool,
    ) -> Result<Option<&'static str>> {
        let (mesh, kind, warning) = self.modifier_apply_target(object, modifier)?;
        if !deform_only(kind) {
            return Err(ShimError::invalid(
                "Only deforming modifiers can be applied to shapes",
            ));
        }
        let name = self.value(modifier)?.string("modifier.name").to_owned();
        let active = self.value(object)?.int("shapenr");
        let value = self.value(mesh)?;
        let has_keys = value.ptr("key") != 0;
        let count = value.int("totvert").max(value.int("verts_num")).max(0) as usize;
        let points = if has_keys {
            let frame = self.frame() as f32 + self.subframe();
            Some(crate::blend_bridge::shapes::positions_for_object(
                self.document(),
                object.old(),
                &self.mesh_read(mesh)?,
                frame,
            )?)
        } else {
            None
        };
        let result = crate::blend_bridge::apply_modifier_cage(
            self.document(),
            object.old(),
            modifier.old(),
            |mesh| {
                if let Some(points) = points {
                    mesh.positions = points;
                    mesh.normals.clear();
                }
            },
        )
        .map_err(ShimError::from)?;
        if result.positions.len() != count {
            return Err(ShimError::invalid(
                "Only deforming modifiers can be applied to shapes",
            ));
        }
        self.transaction(|engine| {
            let basis = if has_keys {
                None
            } else {
                Some(engine.shape_key_add(object, "Basis", false)?)
            };
            let shape = engine.shape_key_add(object, &name, false)?;
            // Applying a modifier creates inactive keys, unlike Object.shape_key_add.
            engine.edit(|e| {
                if let Some(basis) = basis {
                    e.floats(basis.key, "curval", &[0.0])?;
                }
                e.floats(shape.key, "curval", &[0.0])?;
                e.int(object.key, "shapenr", active)
            })?;
            engine.key_block_set_points_flat(shape, result.positions.as_flattened())?;
            if !keep_modifier {
                engine.remove_object_modifier(object, modifier)?;
            }
            Ok(warning)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dom::{Kind, ResetSpec};
    use serde_json::json;

    fn arrange() -> Result<(NativeEngine, Handle, Handle, Handle)> {
        let mut engine = NativeEngine::from_bytes(
            &ResetSpec {
                factory: true,
                ..Default::default()
            }
            .encode()?,
        )?;
        let cube = engine.find(Kind::Object, "Cube")?;
        let data = engine.handle(Key::id(engine.value(cube)?.ptr("data")))?;
        let mut vertices = engine.mesh_geometry(data)?;
        for v in &mut vertices.positions {
            v[0] += 2.;
        }
        engine.mesh_replace(data, &vertices)?;
        let array = engine.add_object_modifier(cube, "ARRAY", Some("Copies"))?;
        let mirror = engine.add_object_modifier(cube, "MIRROR", Some("Reflect"))?;
        Ok((engine, cube, array, mirror))
    }

    fn signature(mesh: &Mesh) -> (usize, usize, f32, f32) {
        let (min, max) = mesh
            .positions
            .iter()
            .fold((f32::INFINITY, f32::NEG_INFINITY), |(min, max), p| {
                (min.min(p[0]), max.max(p[0]))
            });
        (mesh.positions.len(), mesh.face_count(), min, max)
    }

    #[test]
    fn parity_modifiers_stack_order_and_bake() -> Result<()> {
        let (mut engine, cube, copies, reflect) = arrange()?;
        let data = engine.value(cube)?.ptr("data");
        let evaluated = |engine: &NativeEngine| -> Result<_> {
            Ok(signature(
                &engine
                    .evaluated_polygon_mesh(cube, &mut Vec::new())?
                    .unwrap(),
            ))
        };
        assert_eq!(evaluated(&engine)?, (32, 24, -5., 5.));
        engine.move_modifier(cube, 1, 0)?;
        assert_eq!(engine.modifiers(cube)?, [reflect, copies]);
        assert_eq!(evaluated(&engine)?, (32, 24, -3., 9.));
        assert_eq!(
            engine.apply_modifier(cube, copies, false, true)?,
            Some(NOT_FIRST)
        );
        assert_eq!(engine.value(cube)?.ptr("data"), data);
        assert_eq!(signature(&engine.mesh_read(cube)?), (16, 12, 1., 5.));
        assert_eq!(engine.modifiers(cube)?, [reflect]);
        let reopened = NativeEngine::from_bytes(engine.exact_save())?;
        let reopened_cube = reopened.find(Kind::Object, "Cube")?;
        assert_eq!(
            signature(&reopened.mesh_read(reopened_cube)?),
            (16, 12, 1., 5.)
        );
        assert_eq!(
            reopened.modifier_kind(reopened.modifiers(reopened_cube)?[0])?,
            "MIRROR"
        );
        assert_eq!(engine.apply_modifier(cube, reflect, false, true)?, None);
        assert_eq!(signature(&engine.mesh_read(cube)?), (32, 24, -5., 5.));
        assert!(engine.modifiers(cube)?.is_empty());
        Ok(())
    }

    #[test]
    fn parity_modifiers_preserve_pin_partition_and_active() -> Result<()> {
        let (mut engine, cube, copies, reflect) = arrange()?;
        let solid = engine.add_object_modifier(cube, "SOLIDIFY", Some("Solid"))?;
        let bevel = engine.add_object_modifier(cube, "BEVEL", Some("Bevel"))?;
        engine.set_modifier_pin_last(bevel, true)?;
        engine.set_modifier_pin_last(copies, true)?;
        assert_eq!(engine.modifiers(cube)?, [reflect, solid, copies, bevel]);
        engine.move_modifier(cube, 0, 3)?;
        assert_eq!(engine.modifiers(cube)?, [reflect, solid, copies, bevel]);
        engine.move_modifier_partial(cube, 0, 3)?;
        assert_eq!(engine.modifiers(cube)?, [solid, reflect, copies, bevel]);
        engine.set_active_modifier(cube, Some(copies))?;
        engine.remove_object_modifier(cube, copies)?;
        assert_eq!(engine.active_modifier(cube)?, Some(bevel));
        engine.set_modifier_pin_last(bevel, false)?;
        let latest = engine.add_object_modifier(cube, "TRIANGULATE", None)?;
        assert_eq!(engine.modifiers(cube)?, [solid, reflect, bevel, latest]);
        Ok(())
    }

    #[test]
    fn parity_modifiers_multi_user_and_authored_layers() -> Result<()> {
        use crate::dom::{MeshAttributeDomain, MeshAttributeType, MeshAttributeValues};
        let (mut engine, cube, copies, _) = arrange()?;
        let mesh = engine.handle(Key::id(engine.value(cube)?.ptr("data")))?;
        let blue = engine.create(Kind::Material, "Blue")?;
        let amber = engine.create(Kind::Material, "Amber")?;
        engine.append_material(cube, blue)?;
        engine.append_material(cube, amber)?;
        let material_indices = [0, 1, 1, 0, 0, 1];
        engine.foreach_set_ints(mesh, "polygons", "material_index", &material_indices)?;
        let other = engine.create_object("Shared", Some(mesh))?;
        engine.vertex_group_assign(cube, "Weighted", &[0], &[0.8], 0)?;
        let values = [i32::MIN, i32::MAX, 7, 3, 9, 0, 1, 2];
        engine.mesh_attribute_set(
            mesh,
            "section",
            MeshAttributeDomain::Point,
            MeshAttributeType::Int,
            MeshAttributeValues::Ints(&values),
        )?;
        let before = engine.exact_save().to_vec();
        let uv = engine.mesh_read(cube)?.uvs;
        assert!(
            engine
                .apply_modifier(cube, copies, false, true)
                .unwrap_err()
                .message
                .contains("multi-user")
        );
        assert_eq!(engine.exact_save(), before);
        engine.apply_modifier(cube, copies, true, true)?;
        let baked = engine.mesh_read(cube)?;
        assert_ne!(baked.old, mesh.old());
        assert_eq!(engine.value(other)?.ptr("data"), mesh.old());
        assert_eq!(signature(&engine.mesh_read(other)?), (8, 6, 1., 3.));
        assert_eq!(&*baked.uvs, uv.repeat(2).as_slice());
        assert_eq!(baked.material_indices, material_indices.repeat(2));
        assert_eq!(baked.weights[0], baked.weights[8]);
        assert_eq!(baked.weights[8], [(0, 0.8)]);
        assert_eq!(
            engine.foreach_get_ints(cube, "attributes.section", "value", 1)?,
            values.repeat(2)
        );
        Ok(())
    }

    #[test]
    fn parity_modifiers_apply_as_key_and_refuse_topology_bake_with_keys() -> Result<()> {
        let (mut engine, cube, copies, reflect) = arrange()?;
        let displace = engine.add_object_modifier(cube, "DISPLACE", Some("Shift"))?;
        engine.set_json(displace, "direction", json!("Z"))?;
        assert_eq!(
            engine.apply_modifier_as_shapekey(cube, displace, true)?,
            Some(NOT_FIRST)
        );
        assert_eq!(engine.modifiers(cube)?, [copies, reflect, displace]);
        let mesh = engine.value(cube)?.follow("data").unwrap();
        let keys = ba_blend::shape::shape_keys(mesh)?.unwrap();
        assert_eq!(keys.blocks[0].value, 0.0);
        assert_eq!(keys.blocks[1].name, "Shift");
        assert_eq!(keys.blocks[1].value, 0.0);
        assert!(
            keys.blocks[1]
                .positions
                .iter()
                .zip(&keys.blocks[0].positions)
                .all(|(a, b)| (a[2] - b[2] - 0.5).abs() < 1e-6)
        );
        let lift = engine.shape_key_add(cube, "Lift", false)?;
        let mut points = engine.key_block_points(lift)?;
        points[0][2] += 4.;
        engine.key_block_set_points_flat(lift, points.as_flattened())?;
        engine.set_json(lift, "value", json!(0.5))?;
        engine.apply_modifier_as_shapekey(cube, displace, false)?;
        let mesh = engine.value(cube)?.follow("data").unwrap();
        let keys = ba_blend::shape::shape_keys(mesh)?.unwrap();
        assert_eq!(keys.blocks.len(), 4);
        assert_eq!(keys.blocks[3].value, 0.0);
        assert!(
            (keys.blocks[3].positions[0][2] - keys.blocks[0].positions[0][2] - 2.5).abs() < 1e-6,
            "basis {:?}, first baked {:?}, active {:?}, second baked {:?}",
            keys.blocks[0].positions[0], keys.blocks[1].positions[0],
            keys.blocks[2].positions[0], keys.blocks[3].positions[0],
        );
        assert_eq!(engine.modifiers(cube)?, [copies, reflect]);
        let before = engine.exact_save().to_vec();
        assert!(
            engine
                .apply_modifier(cube, copies, false, true)
                .unwrap_err()
                .message
                .contains("shape keys")
        );
        assert_eq!(engine.exact_save(), before);
        Ok(())
    }
}
