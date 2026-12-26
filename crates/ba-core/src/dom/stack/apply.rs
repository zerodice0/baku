use super::author::deform_only;
use super::{Handle, Key, NativeEngine, Result, ShimError};
use crate::bmesh::{Edge, attrs::{AttrElem, ShapeKeyLayer}};
use crate::blend_bridge::modifiers::DirectModifier;
use crate::dom::mesh::{MeshGeometry, ModifierLayer, mesh_shape_layers};
use ba_blend::mesh::{ColorAttribute, CustomNormals, Mesh, MeshDomain};
use glam::{Vec2, Vec3};
use rustc_hash::{FxHashMap, FxHashSet};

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

struct FlatBake {
    geometry: MeshGeometry,
    corner_edges: Vec<i32>,
    layers: Vec<ModifierLayer>,
    // `None` when the stored vertex groups stay as they are.
    weights: Option<Vec<Vec<(u32, f32)>>>,
    has_groups: bool,
    shapes: Vec<ShapeKeyLayer>,
}

fn merge_uvs(
    vertices: &[i32],
    uvs: &mut [[f32; 2]],
    layers: &mut [ModifierLayer],
    points: usize,
) {
    let mut first = vec![None; points];
    let mut seams = FxHashMap::<i32, Vec<Vec2>>::default();
    let merge = |first: &mut [Option<Vec2>], seams: &mut FxHashMap<i32, Vec<Vec2>>, v: i32, uv: &mut [f32; 2]| {
        let value = Vec2::from_array(*uv);
        let base = &mut first[v as usize];
        if let Some(reference) = *base {
            if reference.distance_squared(value) < 1e-10 {
                *uv = reference.to_array();
            } else {
                let row = seams.entry(v).or_default();
                if let Some(&reference) = row.iter().find(|&&p| p.distance_squared(value) < 1e-10) {
                    *uv = reference.to_array();
                } else {
                    row.push(value);
                }
            }
        } else {
            *base = Some(value);
        }
    };
    for (&v, uv) in vertices.iter().zip(uvs) {
        merge(&mut first, &mut seams, v, uv);
    }
    for layer in layers.iter_mut().filter(|l| l.domain == MeshDomain::Corner && l.data_type == 6) {
        first.fill(None);
        seams.clear();
        for (&v, value) in vertices.iter().zip(&mut layer.values) {
            if let AttrElem::Float2(uv) = value {
                merge(&mut first, &mut seams, v, uv);
            }
        }
    }
}

fn validate_polygons(mesh: &Mesh, uvs: &[[f32; 2]], authored: bool) -> Result<()> {
    let n = mesh.positions.len();
    const LIMIT: usize = 8_000_000; // BMesh's apply limit.
    if n > LIMIT || mesh.face_count() > LIMIT || mesh.edges.len() > 3 * LIMIT {
        return Err(ShimError::invalid("mesh budget exceeded"));
    }
    if !mesh.positions.iter().flatten().all(|p| p.is_finite()) {
        return Err(ShimError::invalid("nonfinite position"));
    }
    let mut edges = FxHashSet::with_capacity_and_hasher(
        if authored { mesh.edges.len() } else { 0 },
        Default::default(),
    );
    if mesh.edges.iter().any(|&[a, b]| {
        a < 0 || b < 0 || a as usize >= n || b as usize >= n || a == b
            || (authored && !edges.insert(edge(a as usize, b as usize)))
    }) {
        return Err(ShimError::invalid("invalid or duplicate edge"));
    }
    if mesh.material_indices.iter().take(mesh.face_count()).any(|&i| i < 0) {
        return Err(ShimError::invalid("negative material index"));
    }
    if mesh.corner_verts.is_empty() && mesh.face_offsets.is_empty() {
        return Ok(());
    }
    if mesh.face_offsets.first() != Some(&0)
        || mesh.face_offsets.last().copied().map(|i| i as usize) != Some(mesh.corner_verts.len())
    {
        return Err(ShimError::invalid("invalid face offsets"));
    }
    let mut seen = Vec::new();
    for (face, pair) in mesh.face_offsets.windows(2).enumerate() {
        if pair[1] < pair[0] || pair[1] - pair[0] < 3 {
            return Err(ShimError::invalid("invalid face"));
        }
        let row = &mesh.corner_verts[pair[0] as usize..pair[1] as usize];
        if row.len() <= 4 {
            if row.iter().enumerate().any(|(i, &v)| v as usize >= n || row[..i].contains(&v)) {
                return Err(ShimError::invalid("invalid face"));
            }
        } else {
            if seen.is_empty() {
                seen.resize(n, u32::MAX);
            }
            for &v in row {
                let Some(previous) = seen.get_mut(v as usize) else {
                    return Err(ShimError::invalid("invalid face"));
                };
                if *previous == face as u32 {
                    return Err(ShimError::invalid("invalid face"));
                }
                *previous = face as u32;
            }
        }
    }
    if uvs.len() == mesh.corner_verts.len() && !uvs.iter().flatten().all(|v| v.is_finite()) {
        return Err(ShimError::invalid("invalid face"));
    }
    Ok(())
}

fn bake_flat(
    engine: &NativeEngine,
    object: Handle,
    modifier: Handle,
    kind: &str,
    merge_customdata: bool,
) -> Result<FlatBake> {
    let authored = engine.value(object)?.follow("data")
        .ok_or_else(|| ShimError::invalid("missing mesh data"))?;
    let active_uv = authored.string("active_uv_map_attribute");
    let mut source = engine.mesh_read(object)?;
    let active_layer = source.uv_map(active_uv);
    validate_polygons(&source, active_layer.map_or(&source.uvs, |layer| &layer.values), true)?;
    if !active_uv.is_empty() && let Some(layer) = active_layer {
        source.uvs = layer.values.clone();
    }
    let mut layers = engine.modifier_layers(authored, &source)?;
    let shapes = mesh_shape_layers(engine.document(), authored, source.positions.len(), |i| Vec3::from(source.positions[i]));
    let mut carriers = Vec::new();
    let mut provenance = None;
    let remaps = !deform_only(kind) && !non_geometrical(kind);
    let mut channels = vec![None; layers.len()];
    if remaps {
        for domain in [MeshDomain::Point, MeshDomain::Face, MeshDomain::Corner] {
            for (i, layer) in layers.iter().enumerate().filter(|(_, l)| l.domain == domain) {
                channels[i] = Some(carriers.len());
                carry(&mut carriers, domain, layer.values.iter().copied());
            }
        }
        if matches!(kind, "ARRAY" | "MIRROR" | "BUILD") && layers.iter().any(|l| l.domain == MeshDomain::Edge) {
            provenance = Some(carriers.len());
            carry(&mut carriers, MeshDomain::Point, (0..source.positions.len()).map(|i| AttrElem::Int(i as i32)));
        }
    }
    for packed in &mut carriers {
        for (name, values) in packed.names.iter_mut().zip(&mut packed.values) {
            while source.colors.iter().any(|c| c.name == *name) {
                name.push('_');
            }
            source.colors.push(ColorAttribute {
                name: name.clone(),
                domain: packed.domain,
                values: std::mem::take(values),
            });
        }
    }
    let mut evaluated = crate::blend_bridge::apply_modifier_cage(
        engine.document(), object.old(), modifier.old(), &source,
    ).map_err(ShimError::from)?;
    validate_polygons(&evaluated, &evaluated.uvs, false)?;
    let points = evaluated.positions.len();
    let corners = evaluated.corner_verts.len();
    let faces = evaluated.face_count();
    let edges = evaluated.edges.len();
    let same_faces = source.positions.len() == points
        && source.corner_verts == evaluated.corner_verts
        && (corners == 0 || source.face_offsets == evaluated.face_offsets);
    let identical = same_faces && source.edges == evaluated.edges;
    // A deformation may only renumber edges; its other elements stay put.
    let kept = !remaps && same_faces;
    if corners > 0 && evaluated.uvs.len() != corners
        && engine.mesh_attributes(object)?.iter().any(|a| a.domain == "CORNER" && a.data_type == "FLOAT2")
    {
        return Err(missing("active UV map", MeshDomain::Corner));
    }
    if source.weights.iter().any(|w| !w.is_empty()) && evaluated.weights.len() != points {
        return Err(ShimError::unsupported("Modifier evaluation did not preserve vertex group weights"));
    }
    if !evaluated.vertex_groups.is_empty() && evaluated.vertex_groups != source.vertex_groups {
        return Err(ShimError::unsupported("Modifier evaluation changed the mesh vertex group list"));
    }
    let provenance = provenance.and_then(|i| find_carry(&evaluated, &carriers[i].names[0], points));
    let mut edge_ids = None;
    for (layer, channel) in layers.iter_mut().zip(channels) {
        let count = match layer.domain {
            MeshDomain::Point => points,
            MeshDomain::Face => faces,
            MeshDomain::Corner => corners,
            MeshDomain::Edge => {
                if identical {
                    continue;
                }
                if edges == 0 || (layer.name == "sharp_edge" && evaluated.sharp_edge.len() == edges) {
                    layer.values.clear();
                    continue;
                }
                let origins = match provenance {
                    Some(origins) => Some(origins),
                    None if kept && edges == source.edges.len() => None,
                    None => return Err(missing(&layer.name, layer.domain)),
                };
                let ids = edge_ids.get_or_insert_with(|| {
                    source.edges.iter().enumerate().map(|(i, &[a, b])| {
                        (edge(a as usize, b as usize), i)
                    }).collect::<rustc_hash::FxHashMap<_, _>>()
                });
                let previous = &layer.values;
                layer.values = evaluated.edges.iter().map(|&[a, b]| {
                    let [ai, bi] = [a, b].map(|i| match origins {
                        Some(origins) => {
                            let v = origins[i as usize];
                            int_value([v[0], v[1]]) as usize
                        }
                        None => i as usize,
                    });
                    ids.get(&edge(ai, bi)).and_then(|&i| previous.get(i)).copied()
                        .ok_or_else(|| missing(&layer.name, layer.domain))
                }).collect::<Result<_>>()?;
                continue;
            }
            MeshDomain::Other => unreachable!("modifier storage layer has a mesh domain"),
        };
        if layer.domain == MeshDomain::Corner && layer.data_type == 6
            && let Some(uv) = evaluated.uv_map(&layer.name).filter(|u| u.values.len() == corners)
        {
            layer.values = uv.values.iter().copied().map(AttrElem::Float2).collect();
        } else if let Some(values) = channel.and_then(|i| unpack_carry(&evaluated, &carriers[i], count)) {
            layer.values = values;
        } else if count == 0 {
            layer.values.clear();
        } else if !identical && !kept {
            return Err(missing(&layer.name, layer.domain));
        }
    }
    if !evaluated.sharp_edge.is_empty() {
        layers.retain(|layer| layer.domain != MeshDomain::Edge || layer.name != "sharp_edge");
        let mut values: Vec<_> = evaluated.sharp_edge.iter().take(edges).copied().map(AttrElem::Bool).collect();
        values.resize(edges, AttrElem::Bool(false));
        layers.push(ModifierLayer { name: "sharp_edge".into(), data_type: 0, domain: MeshDomain::Edge, values });
    }
    if let Some(CustomNormals::Float(domain, normals)) = evaluated.custom_normals.take() {
        let expected = match domain {
            MeshDomain::Point => points,
            MeshDomain::Face => faces,
            MeshDomain::Corner => corners,
            _ => return Err(missing("custom_normal", domain)),
        };
        if normals.len() != expected {
            return Err(missing("custom_normal", domain));
        }
        let values = match domain {
            MeshDomain::Point => evaluated.corner_verts.iter().map(|&v| AttrElem::Float3(normals[v as usize])).collect(),
            MeshDomain::Face => evaluated.face_offsets.windows(2).enumerate().flat_map(|(f, w)| {
                std::iter::repeat_n(AttrElem::Float3(normals[f]), (w[1] - w[0]) as usize)
            }).collect(),
            MeshDomain::Corner => normals.into_iter().map(AttrElem::Float3).collect(),
            _ => unreachable!(),
        };
        layers.retain(|l| l.domain != MeshDomain::Corner || l.name != "custom_normal");
        layers.push(ModifierLayer { name: "custom_normal".into(), data_type: 7, domain: MeshDomain::Corner, values });
    }
    let mut uvs = if evaluated.uvs.len() == corners {
        evaluated.uvs.to_vec()
    } else {
        vec![[0.; 2]; corners]
    };
    if merge_customdata && remaps && !evaluated.uvs.is_empty() {
        merge_uvs(&evaluated.corner_verts, &mut uvs, &mut layers, points);
    }
    evaluated.material_indices.resize(faces, 0);
    evaluated.sharp_face.resize(faces, false);
    // Unchanged weights keep their stored blocks.
    let weights = (points != source.positions.len() || evaluated.weights != source.weights)
        .then_some(evaluated.weights);
    Ok(FlatBake {
        geometry: MeshGeometry {
            positions: evaluated.positions,
            edges: evaluated.edges,
            face_offsets: evaluated.face_offsets,
            corner_verts: evaluated.corner_verts,
            uvs,
            material_indices: evaluated.material_indices,
            sharp_face: evaluated.sharp_face,
            sharp_edge: Vec::new(),
        },
        corner_edges: evaluated.corner_edges,
        layers,
        weights,
        has_groups: !source.vertex_groups.is_empty(),
        shapes,
    })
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

    /// Skinned positions from the stored points and weights alone. `None`
    /// leaves the armature to the general path, which also reports its errors.
    fn direct_armature(&self, object: Handle, modifier: Handle, mesh: Handle) -> Option<DirectModifier> {
        let positions = self.stored_positions(mesh)?;
        let (vertex_groups, weights) = ba_blend::mesh::vertex_weights(
            self.document(), self.value(mesh).ok()?, positions.len(),
        ).ok()?;
        let source = Mesh { positions, vertex_groups, weights, ..Default::default() };
        crate::blend_bridge::apply_armature_positions(self.document(), object.old(), modifier.old(), &source)
            .ok().map(DirectModifier::Positions)
    }

    fn try_apply_prepared_cage(
        &mut self, object: Handle, modifier: Handle, mesh: Handle, kind: &str, merge_customdata: bool,
    ) -> Result<bool> {
        let Some(cage) = self.doc.eval_cache.prepared_apply_cage(
            self.document(), self.doc.file.namespace(), object.old(), modifier.old(),
        ) else { return Ok(false) };
        if validate_polygons(&cage, &cage.uvs, false).is_err() {
            return Ok(false);
        }
        let merged;
        let uvs = if merge_customdata && !deform_only(kind) && !non_geometrical(kind)
            && cage.uvs.len() == cage.corner_verts.len() && !cage.uvs.is_empty()
        {
            let mut copy = cage.uvs.to_vec();
            merge_uvs(&cage.corner_verts, &mut copy, &mut [], cage.positions.len());
            merged = copy;
            &merged
        } else {
            &cage.uvs[..]
        };
        self.try_write_prepared_modifier(mesh, &cage, uvs)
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
        let base = (users <= 1).then(|| self.modifier_apply_base(object)).flatten();
        if users <= 1 && key == 0 {
            let direct = if kind == "ARMATURE" {
                self.direct_armature(object, modifier, mesh)
            } else {
                crate::blend_bridge::modifiers::direct_modifier(self.value(modifier)?)
            };
            if self.transaction(|engine| {
                let topology_basis = engine.topology_rewrite_basis();
                let written = if let Some(direct) = &direct {
                    engine.try_write_direct_modifier(mesh, direct)?
                } else {
                    false
                };
                if !written && !engine.try_apply_prepared_cage(object, modifier, mesh, kind, merge_customdata)? {
                    return Ok(false);
                }
                let proof = engine.topology_proof(mesh);
                engine.remove_object_modifier(object, modifier)?;
                engine.note_modifier_apply(base, object);
                engine.finish_topology_rewrite(topology_basis, mesh, proof);
                Ok(true)
            })? {
                return Ok(warning);
            }
        }

        let baked = bake_flat(self, object, modifier, kind, merge_customdata)?;
        self.transaction(|engine| {
            // Rewritten vertex groups are not covered by the column proof.
            let topology_basis = (users <= 1 && key == 0 && (!baked.has_groups || baked.weights.is_none()))
                .then(|| engine.topology_rewrite_basis()).flatten();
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
            if baked.has_groups {
                let existing = engine.value(target)?;
                let verts = existing.int("totvert").max(existing.int("verts_num")).max(0) as usize;
                if verts != baked.geometry.positions.len() {
                    engine.replace_mesh_weights(target, &[])?;
                }
            }
            engine.write_modifier_geometry(
                target, baked.geometry, &baked.corner_edges, baked.layers, baked.weights, baked.has_groups, &baked.shapes,
            )?;
            let proof = engine.topology_proof(target);
            engine.remove_object_modifier(object, modifier)?;
            engine.note_modifier_apply(base, object);
            engine.finish_topology_rewrite(topology_basis, target, proof);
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
        let mut source = self.mesh_read(mesh)?;
        if has_keys {
            let frame = self.frame() as f32 + self.subframe();
            source.positions = crate::blend_bridge::shapes::positions_for_object(
                self.document(), object.old(), &source, frame,
            )?;
            source.normals.clear();
        }
        let result = crate::blend_bridge::apply_modifier_cage(
            self.document(), object.old(), modifier.old(), &source,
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
    use crate::dom::{Kind, MeshAttributeDomain, MeshAttributeType, MeshAttributeValues, ResetSpec};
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
    fn polygon_columns_match_bmesh_bake_bytes() -> Result<()> {
        let reset = ResetSpec { factory: true, ..Default::default() }.encode()?;
        for kind in ["DISPLACE", "ARRAY", "MIRROR", "SOLIDIFY", "SUBSURF", "DECIMATE", "WELD"] {
            let mut new = NativeEngine::from_bytes(&reset)?;
            let object = new.find(Kind::Object, "Cube")?;
            let modifier = new.add_object_modifier(object, kind, Some("Bake"))?;
            if kind == "DISPLACE" {
                new.set_json(modifier, "direction", json!("Z"))?;
            }
            let scene = new.exact_save();
            let mut old = NativeEngine::from_bytes(scene)?;
            let mut new = NativeEngine::from_bytes(scene)?;
            let object = old.find(Kind::Object, "Cube")?;
            let modifier = old.modifiers(object)?[0];
            let previous = bake_flat(&old, object, modifier, kind, true)?;
            let geometry = previous.geometry;
            let mut cage = crate::dom::mesh::blend_mesh_to_bmesh(&Mesh {
                positions: geometry.positions, edges: geometry.edges, face_offsets: geometry.face_offsets,
                corner_verts: geometry.corner_verts, uvs: geometry.uvs.into(),
                material_indices: geometry.material_indices, sharp_face: geometry.sharp_face,
                ..Mesh::default()
            })?;
            for l in previous.layers {
                use crate::bmesh::attrs::{CornerDomainAttr, DomainAttr, EdgeDomainAttr};
                let default = l.values.first().copied().map(AttrElem::zero_like).unwrap_or(AttrElem::Float(0.));
                match l.domain {
                    MeshDomain::Point | MeshDomain::Face => {
                        let rows = if l.domain == MeshDomain::Point { &mut cage.attrs.point_attrs } else { &mut cage.attrs.face_attrs };
                        rows.push(DomainAttr { name: l.name, data_type: l.data_type, values: l.values });
                    }
                    MeshDomain::Corner => {
                        let mut values = l.values.into_iter();
                        cage.attrs.corner_attrs.push(CornerDomainAttr {
                            name: l.name, data_type: l.data_type, default,
                            values: cage.faces.iter().map(|f| values.by_ref().take(f.corners.len()).collect()).collect(),
                        });
                    }
                    MeshDomain::Edge => cage.attrs.edge_attrs.push(EdgeDomainAttr {
                        name: l.name, data_type: l.data_type, default,
                        values: cage.edges.iter().zip(l.values).map(|(&[a, b], v)| (edge(a, b), v)).collect(),
                    }),
                    MeshDomain::Other => unreachable!(),
                }
            }
            old.transaction(|engine| {
                engine.bmesh_write(object, &cage)?;
                engine.remove_object_modifier(object, modifier)
            })?;
            let object = new.find(Kind::Object, "Cube")?;
            let modifier = new.modifiers(object)?[0];
            new.apply_modifier(object, modifier, false, true)?;
            let expected = old.exact_save();
            let actual = new.exact_save();
            let diff = actual.iter().zip(expected).position(|(a, b)| a != b);
            assert!(actual == expected, "{kind}: flat bake changed the saved file ({} vs {} bytes; first difference {diff:?})", actual.len(), expected.len());
        }
        Ok(())
    }

    #[test]
    fn direct_modifier_columns_match_general_apply() -> Result<()> {
        let reset = ResetSpec { factory: true, ..Default::default() }.encode()?;
        for kind in ["DISPLACE", "ARRAY", "MIRROR"] {
            let mut authored = NativeEngine::from_bytes(&reset)?;
            let object = authored.find(Kind::Object, "Cube")?;
            let mesh = authored.handle(Key::id(authored.value(object)?.ptr("data")))?;
            // A quad, a triangle, a fan around one crowded vertex and a pentagon.
            let mut positions = vec![[0.5, -0., 0.], [1., 0., 0.], [1., 1., 0.5], [0.5, 1., 0.], [0., 1., 0.]];
            let mut face_offsets = vec![0, 4, 7];
            let mut corner_verts = vec![0, 1, 2, 3, 0, 3, 4];
            positions.extend((0..13).map(|i| [2. + i as f32, (i % 2) as f32, 0.]));
            for i in 0..11 {
                corner_verts.extend([5, 6 + i, 7 + i]);
                face_offsets.push(corner_verts.len() as i32);
            }
            positions.extend([[0., 2., 0.], [1., 2., 0.], [1., 3., 0.], [0.5, 3.5, 0.], [0., 3., 0.]]);
            corner_verts.extend(18..23);
            face_offsets.push(corner_verts.len() as i32);
            let sharp_face = (0..face_offsets.len() - 1).map(|face| face == 0).collect();
            authored.mesh_replace_from_pydata(mesh, &MeshGeometry {
                positions, face_offsets, corner_verts, sharp_face, ..Default::default()
            })?;
            let modifier = authored.add_object_modifier(object, kind, Some("Direct"))?;
            match kind {
                "DISPLACE" => authored.set_json(modifier, "direction", json!("Z"))?,
                "ARRAY" => authored.set_json(modifier, "count", json!(3))?,
                "MIRROR" => authored.set_json(modifier, "use_mirror_merge", json!(false))?,
                _ => unreachable!(),
            };
            let input = authored.exact_save();
            let mut expected = NativeEngine::from_bytes(input)?;
            let mut actual = NativeEngine::from_bytes(input)?;
            let object = expected.find(Kind::Object, "Cube")?;
            let modifier = expected.modifiers(object)?[0];
            let mesh = expected.handle(Key::id(expected.value(object)?.ptr("data")))?;
            let baked = bake_flat(&expected, object, modifier, kind, true)?;
            expected.write_modifier_geometry(
                mesh, baked.geometry, &baked.corner_edges, baked.layers, baked.weights, baked.has_groups, &baked.shapes,
            )?;
            expected.remove_object_modifier(object, modifier)?;

            let object = actual.find(Kind::Object, "Cube")?;
            let modifier = actual.modifiers(object)?[0];
            let mesh = actual.handle(Key::id(actual.value(object)?.ptr("data")))?;
            let plan = crate::blend_bridge::modifiers::direct_modifier(actual.value(modifier)?).unwrap();
            assert!(actual.try_write_direct_modifier(mesh, &plan)?, "{kind} did not accept from_pydata");
            actual.remove_object_modifier(object, modifier)?;
            assert!(actual.exact_save() == expected.exact_save(), "{kind} changed the saved columns");
        }
        Ok(())
    }

    #[test]
    fn deform_apply_keeps_weights_and_layers() -> Result<()> {
        use MeshAttributeDomain::{Corner, Edge, Face, Point};
        use MeshAttributeType as Type;
        use MeshAttributeValues::{Floats, Ints};
        let reset = ResetSpec { factory: true, ..Default::default() }.encode()?;
        for kind in ["DISPLACE", "ARMATURE"] {
            let mut authored = NativeEngine::from_bytes(&reset)?;
            let object = authored.find(Kind::Object, "Cube")?;
            let mesh = authored.handle(Key::id(authored.value(object)?.ptr("data")))?;
            for name in ["Paint A", "Paint B"] {
                let material = authored.create(Kind::Material, name)?;
                authored.append_material(mesh, material)?;
            }
            authored.mesh_replace_from_pydata(mesh, &MeshGeometry {
                positions: vec![[0., 0., 0.], [1., 0., 0.], [2., 0., 0.], [0., 1., 0.], [1., 1., 0.], [2., 1., 0.]],
                face_offsets: vec![0, 4, 8],
                corner_verts: vec![0, 1, 4, 3, 1, 2, 5, 4],
                uvs: vec![[0., 0.], [1., 0.], [1., 1.], [0., 1.], [1., 0.], [2., 0.], [2., 1.], [1., 1.]],
                material_indices: vec![0, 1],
                sharp_face: vec![true, false],
                ..Default::default()
            })?;
            let ramp: Vec<f32> = (0..24).map(|i| i as f32 / 37.).collect();
            authored.mesh_attribute_set(mesh, "Second", Corner, Type::Float2, Floats(&ramp[..16]))?;
            authored.mesh_attribute_set(mesh, "Col", Point, Type::FloatColor, Floats(&ramp))?;
            authored.mesh_attribute_set(mesh, "crease_edge", Edge, Type::Float, Floats(&ramp[..7]))?;
            authored.mesh_attribute_set(mesh, "sharp_edge", Edge, Type::Bool, Ints(&[1, 0, 0, 1, 0, 1, 0]))?;
            authored.mesh_attribute_set(mesh, "tag", Face, Type::Int, Ints(&[7, 9]))?;
            authored.mesh_attribute_set(mesh, "heat", Point, Type::Float, Floats(&ramp[..6]))?;
            for (name, weights) in [("All", [0.5; 6]), ("Mask", [1., 0.75, 0.5, 0.25, 0., 1.])] {
                authored.vertex_group_new(object, name)?;
                authored.vertex_group_assign(object, name, &[0, 1, 2, 3, 4, 5], &weights, 0)?;
            }
            let modifier = if kind == "ARMATURE" {
                let armature = authored.create(Kind::Armature, "Rig")?;
                let rig = authored.create_object("Rig", Some(armature))?;
                authored.create_bone_with_roll(armature, "All", [0.; 3], [0., 0., 1.], None, 0.)?;
                authored.ensure_object_pose(rig)?;
                let bone = authored.pose_bones(rig)?[0];
                authored.set_vec(bone, "location", &[0.25, 0.5, 0.75])?;
                let modifier = authored.add_object_modifier(object, kind, Some("Bake"))?;
                authored.set_ptr(modifier, "object", Some(rig))?;
                authored.set_bool(modifier, "use_vertex_groups", true)?;
                authored.set_json(modifier, "vertex_group", json!("Mask"))?;
                modifier
            } else {
                let modifier = authored.add_object_modifier(object, kind, Some("Bake"))?;
                authored.set_json(modifier, "direction", json!("Z"))?;
                modifier
            };
            assert_eq!(authored.modifiers(object)?, [modifier]);
            let input = authored.exact_save();
            let original = authored.mesh_read(mesh)?;

            let mut expected = NativeEngine::from_bytes(input)?;
            let mut actual = NativeEngine::from_bytes(input)?;
            let object = expected.find(Kind::Object, "Cube")?;
            let modifier = expected.modifiers(object)?[0];
            let mesh = expected.handle(Key::id(expected.value(object)?.ptr("data")))?;
            let baked = bake_flat(&expected, object, modifier, kind, true)?;
            assert!(baked.weights.is_none(), "{kind}: unchanged vertex groups would be rewritten");
            expected.write_modifier_geometry(
                mesh, baked.geometry, &baked.corner_edges, baked.layers, baked.weights, baked.has_groups, &baked.shapes,
            )?;
            expected.remove_object_modifier(object, modifier)?;
            let applied = expected.mesh_read(mesh)?;
            assert_ne!(applied.positions, original.positions, "{kind} did not move the points");
            assert_eq!(applied.weights, original.weights, "{kind}");
            assert_eq!(applied.colors.len(), original.colors.len(), "{kind}");
            assert_eq!(applied.colors[0].values, original.colors[0].values, "{kind}");

            let object = actual.find(Kind::Object, "Cube")?;
            let modifier = actual.modifiers(object)?[0];
            let mesh = actual.handle(Key::id(actual.value(object)?.ptr("data")))?;
            let plan = if kind == "ARMATURE" {
                actual.direct_armature(object, modifier, mesh)
            } else {
                crate::blend_bridge::modifiers::direct_modifier(actual.value(modifier)?)
            };
            let plan = plan.unwrap_or_else(|| panic!("{kind} has no direct plan"));
            assert!(actual.try_write_direct_modifier(mesh, &plan)?, "{kind} rejected a layered mesh");
            actual.remove_object_modifier(object, modifier)?;
            assert!(actual.exact_save() == expected.exact_save(), "{kind} changed the saved columns");
        }
        Ok(())
    }

    #[test]
    fn prepared_cage_columns_match_general_apply_with_uv_and_slots() -> Result<()> {
        let reset = ResetSpec { factory: true, ..Default::default() }.encode()?;
        for (kind, weld_pair) in [
            ("ARRAY", false), ("MIRROR", false), ("SOLIDIFY", false), ("SUBSURF", false),
            ("WELD", false), ("WELD", true),
        ] {
            let mut authored = NativeEngine::from_bytes(&reset)?;
            let object = authored.find(Kind::Object, "Cube")?;
            let mesh = authored.handle(Key::id(authored.value(object)?.ptr("data")))?;
            for name in ["Paint A", "Paint B"] {
                let material = authored.create(Kind::Material, name)?;
                authored.append_material(mesh, material)?;
            }
            authored.mesh_replace_from_pydata(mesh, &MeshGeometry {
                positions: vec![[0., 0., 0.], [if weld_pair { 0. } else { 1. }, 0., 0.], [2., 0., 0.],
                    [0., 1., 0.], [1., 1., 0.], [2., 1., 0.]],
                face_offsets: vec![0, 4, 8],
                corner_verts: vec![0, 1, 4, 3, 1, 2, 5, 4],
                uvs: vec![[0., 0.], [1., 0.], [1., 1.], [0., 1.],
                    [1.000001, 0.], [2., 0.], [2., 1.], [1., 1.]],
                material_indices: vec![0, 1],
                sharp_face: vec![true, false],
                ..Default::default()
            })?;
            for (name, domain, rows) in [
                ("Corner tint", MeshAttributeDomain::Corner, 8),
                ("Point tint", MeshAttributeDomain::Point, 6),
            ] {
                let colors: Vec<f32> = (0..rows * 4).map(|i| i as f32 / 37.).collect();
                authored.mesh_attribute_set(
                    mesh, name, domain, MeshAttributeType::FloatColor, MeshAttributeValues::Floats(&colors),
                )?;
            }
            let modifier = authored.add_object_modifier(object, kind, Some("Bake"))?;
            if kind == "MIRROR" {
                authored.set_json(modifier, "use_mirror_merge", json!(false))?;
            }
            let input = authored.exact_save();
            let mut expected = NativeEngine::from_bytes(input)?;
            let mut actual = NativeEngine::from_bytes(input)?;
            let object = expected.find(Kind::Object, "Cube")?;
            let modifier = expected.modifiers(object)?[0];
            let mesh = expected.handle(Key::id(expected.value(object)?.ptr("data")))?;
            let baked = bake_flat(&expected, object, modifier, kind, true)?;
            expected.write_modifier_geometry(
                mesh, baked.geometry, &baked.corner_edges, baked.layers, baked.weights, baked.has_groups, &baked.shapes,
            )?;
            expected.remove_object_modifier(object, modifier)?;

            let object = actual.find(Kind::Object, "Cube")?;
            let modifier = actual.modifiers(object)?[0];
            let mesh = actual.handle(Key::id(actual.value(object)?.ptr("data")))?;
            let mut warnings = Vec::new();
            assert!(actual.object_polygon_columns(object, true, &mut warnings, None)?.is_some());
            assert!(warnings.is_empty(), "{kind}: {warnings:?}");
            let cage = actual.doc.eval_cache.prepared_apply_cage(
                actual.document(), actual.doc.file.namespace(), object.old(), modifier.old(),
            ).unwrap_or_else(|| panic!("{kind} did not cache its polygon cage"));
            assert!(actual.try_apply_prepared_cage(object, modifier, mesh, kind, true)?,
                "{kind}: rejected cage: edges={}, links={}, loops={}, UVs={}, sharp_edges={}, custom_normals={}",
                cage.edges.len(), cage.corner_edges.len(), cage.corner_verts.len(), cage.uvs.len(),
                cage.sharp_edge.len(), cage.custom_normals.is_some());
            actual.remove_object_modifier(object, modifier)?;
            assert!(actual.exact_save() == expected.exact_save(), "{kind} weld_pair={weld_pair} changed the saved columns");
        }
        Ok(())
    }

    #[test]
    fn isolated_apply_in_mixed_scene_matches_full_evaluation() -> Result<()> {
        let reset = ResetSpec { factory: true, ..Default::default() }.encode()?;
        let mut engine = NativeEngine::from_bytes(&reset)?;
        let cube = engine.find(Kind::Object, "Cube")?;
        let mesh = engine.handle(Key::id(engine.value(cube)?.ptr("data")))?;
        let other_mesh = engine.copy_id(mesh)?;
        for i in 0..5 {
            let material = engine.create(Kind::Material, &format!("Apply paint {i}"))?;
            engine.append_material(mesh, material)?;
        }
        for i in 0..50 {
            let other = engine.create_object(&format!("Apply neighbor {i}"), Some(other_mesh))?;
            engine.set_vec(other, "location", &[i as f32 + 4.0, 0.0, 0.0])?;
            engine.add_object_modifier(other, "ARRAY", Some("Neighbor copies"))?;
        }
        let modifier = engine.add_object_modifier(cube, "DISPLACE", Some("Isolated shift"))?;
        engine.set_json(modifier, "direction", json!("Z"))?;
        engine.depsgraph_update()?;
        let baseline = engine.checkpoint();
        let (hits, misses) = engine.eval_cache_stats();

        engine.apply_modifier(cube, modifier, false, true)?;
        engine.validate_command_edits(&baseline)?;
        assert!(engine.has_deferred_eval());
        assert_eq!(engine.eval_cache_stats(), (hits, misses));
        engine.flush_deferred_eval()?;
        assert_eq!(engine.eval_cache_stats(), (hits + 1, misses));
        let (_, full) = crate::dom::eval::lower_blend_rev(
            engine.document().clone_shared(),
            &engine.doc.path,
            Some(engine.doc.file.namespace()),
            Some(engine.doc.file.document_id()),
            None,
            None,
        )?;
        assert_eq!(engine.snapshot().root(), full.root());
        Ok(())
    }

    #[test]
    fn modifier_apply_refreshes_scene_with_a_dependent_object() -> Result<()> {
        let reset = ResetSpec { factory: true, ..Default::default() }.encode()?;
        let mut engine = NativeEngine::from_bytes(&reset)?;
        let cube = engine.find(Kind::Object, "Cube")?;
        let child = engine.create_object("Vertex child", None)?;
        engine.set_ptr(child, "parent", Some(cube))?;
        engine.set_json(child, "parent_type", json!("VERTEX"))?;
        let modifier = engine.add_object_modifier(cube, "DISPLACE", Some("Parent shift"))?;
        engine.set_json(modifier, "direction", json!("Z"))?;
        engine.depsgraph_update()?;
        let baseline = engine.checkpoint();
        let (hits, misses) = engine.eval_cache_stats();

        engine.apply_modifier(cube, modifier, false, true)?;
        engine.validate_command_edits(&baseline)?;
        assert!(engine.has_deferred_eval());
        assert_eq!(engine.eval_cache_stats(), (hits, misses));
        engine.flush_deferred_eval()?;
        assert_eq!(engine.eval_cache_stats(), (hits, misses + 1));
        let (_, full) = crate::dom::eval::lower_blend_rev(
            engine.document().clone_shared(),
            &engine.doc.path,
            Some(engine.doc.file.namespace()),
            Some(engine.doc.file.document_id()),
            None,
            None,
        )?;
        assert_eq!(engine.snapshot().root(), full.root());
        Ok(())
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
