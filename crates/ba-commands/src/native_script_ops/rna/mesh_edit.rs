//! Mesh RNA collections, editing and evaluation.

use super::*;
use ba_core::dom::{
    MeshAttributeDomain, MeshAttributeType, MeshAttributeValues, mesh::MeshGeometry,
};
use psychoscript::{TypedArray, TypedKind};
use super::super::{bulk::{f32_array, i32_array}, host};

pub(super) const PLAIN: &[(&str, Plain)] = &[
    ("uvnames", uv_names),
    ("mlen", mesh_len),
    ("meshcolint", mesh_column_is_integer),
    ("mget", mesh_elem_get),
    ("mset", mesh_elem_set),
    ("mshade", mesh_shade),
    ("meshactface", mesh_active_face),
    ("meshselhistory", mesh_selection_history),
    ("bmeshSelectHistoryStep", mesh_history_step),
    ("bmesh", bmesh),
    ("uvflag", uv_flag),
    ("attrs", mesh_attributes),
    ("attrnew", mesh_attribute_new),
    ("attrrem", mesh_attribute_remove),
    ("meshnewfromobject", mesh_new_from_object),
    ("objectmeshsnapshot", object_mesh_snapshot),
    ("obray", ob_ray_cast_fn),
    ("obclosest", ob_closest_fn),
    ("sceneray", scene_ray_cast_fn),
    ("vgact", vg_active_index_fn),
    ("vgidx", vg_index_fn),
    ("vgadd", vg_add_fn),
    ("vgrem", vg_remove_fn),
    ("vgw", vg_weight_fn),
];
pub(super) const DIRECT: &[(&str, Direct)] = &[
    ("foreach", mesh_foreach),
    ("pydata", mesh_from_pydata),
    ("obbb", ob_bound_box_fn),
    ("obdim", ob_dimensions_fn),
    ("vco", vertex_co),
    ("meshFloatColumn", mesh_float_column),
    ("meshFloatValue", mesh_float_value),
    ("pyrows", mesh_from_pydata_rows),
];

#[derive(Default)]
pub(in crate::native_script_ops) struct ScriptBMesh {
    mesh: ba_core::bmesh::Mesh,
    columns: Option<ba_core::dom::mesh::ColumnBMesh>,
    last_write: Option<(Handle, u64)>,
    adjacency: Option<rustc_hash::FxHashMap<(usize,usize),usize>>,
}

fn bmesh_indices(indices: impl Iterator<Item = usize>) -> HostValue {
    let bytes = indices.flat_map(|i| (i as i32).to_le_bytes()).collect();
    HostValue::TypedArray(TypedArray::new(TypedKind::I32, bytes).expect("whole elements"))
}

fn bmesh(args: Vec<HostValue>) -> Host {
    step("bmesh", |run| {
        let action = text(&args, 0)?;
        if action == "new" {
            let id = run.bmeshes.len();
            run.bmeshes.push(Some(ScriptBMesh::default()));
            return Ok(HostValue::Number(id as f64));
        }
        let id = number(&args, 1)?;
        if id < 0. || id.fract() != 0. {
            return Err(ShimError::value("invalid BMesh handle"));
        }
        let slot = run.bmeshes.get_mut(id as usize).filter(|slot| slot.is_some())
            .ok_or_else(|| ShimError::value("expected a live BMesh"))?;
        let ScriptBMesh { mesh, columns, last_write, adjacency } = slot.as_mut().unwrap();
        if let Some(cage) = columns.as_ref() {
            match action.as_str() {
                "lengths" => return Ok(HostValue::array(cage.lengths().map(|n| HostValue::Number(n as f64)))),
                "positions" => return Ok(HostValue::Bytes(cage.position_bytes())),
                "free" | "to_mesh" => (),
                _ => *mesh = columns.take().unwrap().into_mesh(),
            }
        }
        if matches!(action.as_str(),"from_mesh"|"vert_new"|"edge_new"|"face_new"|"operate"|"operate_geom"|"bevel") {
            *adjacency=None;
        }
        match action.as_str() {
            "free" => {
                *slot = None;
            }
            "from_mesh" | "to_mesh" => {
                let source = run.refs.record(number(&args, 2)?)?;
                if run.engine.value(source)?.ty() != "Mesh" {
                    return Err(ShimError::value("expected a Mesh data-block"));
                }
                if action == "from_mesh" {
                    let fresh = mesh.positions.is_empty() && mesh.attrs.is_empty();
                    if fresh && let Some(cage) = run.engine.bmesh_read_columns(source)? {
                        *mesh = Default::default();
                        *columns = Some(cage);
                        *last_write = None;
                        return Ok(HostValue::Undefined);
                    }
                    let input = run.engine.bmesh_read_detached(source)?;
                    *last_write = None;
                    if fresh {
                        *mesh = input;
                    } else if !input.positions.is_empty() {
                        let start = mesh.positions.len();
                        let copied_shapes = input.attrs.shape_keys.len();
                        mesh.append_geometry(input).map_err(|error| ShimError::invalid(error.to_string()))?;
                        for layer in mesh.attrs.shape_keys.iter_mut().skip(copied_shapes).filter(|a| !a.is_basis) {
                            for (delta, &point) in layer.deltas[start..].iter_mut().zip(&mesh.positions[start..]) {
                                *delta = -point;
                            }
                        }
                    }
                } else {
                    if *last_write != Some((source, run.engine.doc_generation())) {
                        let shared = if let Some(cage) = columns.as_ref() {
                            run.engine.bmesh_write_columns(source, cage)?
                        } else { false };
                        if !shared {
                            if let Some(cage) = columns.take() { *mesh = cage.into_mesh(); }
                            run.engine.bmesh_write_detached(source, mesh)?;
                        }
                        *last_write = Some((source, run.engine.doc_generation()));
                    }
                    run.touched = true;
                    run.wrote = true;
                }
            }
            "vert_new" | "edge_new" | "face_new" => {
                let value = to_json(args.get(2).ok_or_else(|| ShimError::value("missing BMesh element data"))?)?;
                let result = match action.as_str() {
                    "vert_new" => {
                        let point: [f32; 3] = serde_json::from_value(value).map_err(ShimError::value)?;
                        mesh.append_vert(glam::Vec3::from_array(point))
                    }
                    "edge_new" => {
                        let endpoints: [usize; 2] = serde_json::from_value(value).map_err(ShimError::value)?;
                        mesh.append_edge(endpoints)
                    }
                    _ => {
                        let vertices: Vec<usize> = serde_json::from_value(value).map_err(ShimError::value)?;
                        mesh.append_face(&vertices)
                    }
                };
                let index = result.map_err(ShimError::value)?;
                *last_write = None;
                return Ok(HostValue::Number(index as f64));
            }
            "positions" => return Ok(HostValue::Bytes(mesh.positions.iter().flat_map(|p| p.to_array().into_iter().flat_map(f32::to_le_bytes)).collect())),
            "positions_set" => {
                let Some(HostValue::Bytes(bytes)) = args.get(2) else {
                    return Err(ShimError::value("expected a position buffer"));
                };
                let (rows, trailing) = bytes.as_chunks::<12>();
                if !trailing.is_empty() || rows.len() != mesh.positions.len() {
                    return Err(ShimError::value("BMesh position buffer length mismatch"));
                }
                for (position, row) in mesh.positions.iter_mut().zip(rows) {
                    let [x, y, z]: &[[u8; 4]; 3] = row.as_chunks::<4>().0.try_into().unwrap();
                    *position = glam::Vec3::from_array([x, y, z].map(|b| f32::from_le_bytes(*b)));
                }
                *last_write = None;
            }
            "position_set" => {
                let index = number(&args, 2)? as usize;
                let point = args.get(3).ok_or_else(|| ShimError::value("expected coordinates"))?;
                let values = to_json(point)?;
                let values = values.as_array().filter(|values| values.len() == 3)
                    .ok_or_else(|| ShimError::value("expected three coordinates"))?;
                let mut xyz = [0.; 3];
                for (out, value) in xyz.iter_mut().zip(values) {
                    *out = value.as_f64().filter(|v| (*v as f32).is_finite())
                        .ok_or_else(|| ShimError::value("expected finite coordinates"))? as f32;
                }
                *mesh.positions.get_mut(index).ok_or_else(|| ShimError::range("BMesh vertex index out of range"))? = glam::Vec3::from_array(xyz);
                *last_write = None;
            }
            "lengths" => return Ok(HostValue::array([
                mesh.positions.len(), mesh.edges.len(), mesh.faces.len(),
            ].map(|len| HostValue::Number(len as f64)))),
            "edge_page" => {
                // Pages are only used for sequential iteration. Direct indexing reads one edge.
                let start = number(&args, 2)?;
                if start < 0. || start.fract() != 0. {
                    return Err(ShimError::range("BMesh edge index out of range"));
                }
                let start = start as usize;
                let rows = mesh.edges.get(start..).ok_or_else(|| ShimError::range("BMesh edge index out of range"))?;
                return Ok(bmesh_indices(rows.iter().take(1024).flatten().copied()));
            }
            "face_page" => {
                let start=number(&args,2)?;
                if start<0. || start.fract()!=0. || start as usize>=mesh.faces.len() {
                    return Err(ShimError::range("BMesh face index out of range"));
                }
                let include_edges=matches!(args.get(3),Some(HostValue::Bool(true)));
                let pair=|a:usize,b:usize|(a.min(b),a.max(b));
                let map=include_edges.then(||adjacency.get_or_insert_with(||{
                    let mut map=rustc_hash::FxHashMap::with_capacity_and_hasher(mesh.edges.len(),Default::default());
                    for (i,[a,b]) in mesh.edges.iter().copied().enumerate() {map.entry(pair(a,b)).or_insert(i);}
                    map
                }));
                let mut count=0;
                let mut rows=mesh.faces[start as usize..].iter().take(256);
                let faces=rows.by_ref().take_while(|face|{
                    let include=count==0 || count+face.corners.len()<=16_384;
                    count+=face.corners.len();
                    include
                });
                let mut bytes=Vec::new();
                for face in faces {
                    bytes.extend_from_slice(&(face.corners.len() as u32).to_le_bytes());
                    if let Some(map)=map.as_ref() {
                        for (a,b) in face.pairs() {
                            let edge=map.get(&pair(a.vertex,b.vertex)).copied().unwrap_or(usize::MAX);
                            bytes.extend_from_slice(&(edge as u32).to_le_bytes());
                        }
                    } else {
                        for corner in &face.corners {bytes.extend_from_slice(&(corner.vertex as u32).to_le_bytes());}
                    }
                }
                return Ok(HostValue::Bytes(bytes));
            }
            "co" | "verts" | "edges" => {
                let domain = number(&args, 2)?;
                let index = number(&args, 3)?;
                if index < 0. || index.fract() != 0. {
                    return Err(ShimError::range("BMesh element index out of range"));
                }
                let index = index as usize;
                let missing = || ShimError::range("BMesh element index out of range");
                return match (action.as_str(), domain) {
                    ("co", 0.) => Ok(HostValue::array(
                        mesh.positions.get(index).ok_or_else(missing)?
                            .to_array().map(|v| HostValue::Number(v.into())),
                    )),
                    ("verts", 1.) => Ok(HostValue::array(
                        mesh.edges.get(index).ok_or_else(missing)?
                            .map(|v| HostValue::Number(v as f64)),
                    )),
                    ("verts", 2.) => Ok(HostValue::array(
                        mesh.faces.get(index).ok_or_else(missing)?
                            .corners.iter().map(|c| HostValue::Number(c.vertex as f64)),
                    )),
                    ("edges", 2.) => Ok(HostValue::array(
                        mesh.stock_face_edges(index).ok_or_else(missing)?
                            .into_iter().map(|i| HostValue::Number(i as f64)),
                    )),
                    _ => Err(ShimError::value("invalid BMesh element property")),
                };
            }
            "operate" | "operate_geom" => {
                let name = text(&args, 2)?;
                let settings: Value = match args.get(3) {
                    Some(HostValue::Object(_)) => to_json(&args[3])?,
                    _ => serde_json::from_str(&text(&args, 3)?)
                        .map_err(|error| ShimError::value(error.to_string()))?,
                };
                let indices = |i| match args.get(i) {
                    Some(HostValue::Null) => Ok(None),
                    Some(HostValue::TypedArray(array)) => Ok(Some(array.with_bytes(int_column))),
                    Some(HostValue::Bytes(bytes)) if bytes.len() % 4 == 0 => Ok(Some(int_column(bytes))),
                    _ => Err(ShimError::value("expected a BMesh index buffer")),
                };
                let rows = if action == "operate_geom" {
                    let Some(HostValue::TypedArray(array)) = args.get(4) else {
                        return Err(ShimError::value("expected a tagged BMesh index buffer"));
                    };
                    array.with_bytes(|bytes| {
                        let mut rows = [Vec::new(), Vec::new(), Vec::new()];
                        for word in bytes.as_chunks::<4>().0 {
                            let tag = i32::from_le_bytes(*word);
                            let domain = (tag & 3) as usize;
                            let row = rows.get_mut(domain)
                                .ok_or_else(|| ShimError::value("invalid BMesh element domain"))?;
                            row.push(tag >> 2);
                        }
                        Ok::<_, ShimError>(rows.map(Some))
                    })?
                } else {
                    [indices(4)?, indices(5)?, indices(6)?]
                };
                *last_write = None;
                let outputs = mesh.stock_operator(&name, &settings, rows.each_ref().map(Option::as_deref))
                    .map_err(|error| ShimError::invalid(error.to_string()))?;
                return Ok(HostValue::array(outputs.into_iter().map(|(key, indices)| {
                    let [verts, edges, faces] = indices.map(|ids| bmesh_indices(ids.into_iter()));
                    HostValue::array([HostValue::from(key), verts, edges, faces])
                })));
            }
            "bevel" => {
                let settings: Value = serde_json::from_str(&text(&args, 2)?)
                    .map_err(|error| ShimError::value(error.to_string()))?;
                *last_write = None;
                let output = mesh.bevel_stock(&settings)
                    .map_err(|error| ShimError::invalid(error.to_string()))?;
                return Ok(HostValue::array(output.into_iter().map(|ids| {
                    HostValue::array(ids.into_iter().map(|i| HostValue::Number(i as f64)))
                })));
            }
            _ => return Err(ShimError::value("unknown BMesh operation")),
        }
        Ok(HostValue::Undefined)
    })
}

/// The names of a mesh's UV maps, in order.
fn uv_names(args: Vec<HostValue>) -> Host {
    step("Mesh", |run| {
        let handle = run.refs.record(number(&args, 0)?)?;
        Ok(HostValue::array(run.engine.mesh_uv_names(handle)?.into_iter().map(HostValue::from)))
    })
}

fn mesh_len(args: Vec<HostValue>) -> Host {
    step("Mesh", |run| {
        let handle = run.refs.record(number(&args, 0)?)?;
        Ok(HostValue::Number(
            run.engine.mesh_collection_len(handle, &text(&args, 1)?)? as f64,
        ))
    })
}

fn mesh_column_is_integer(args: Vec<HostValue>) -> Host {
    step("Mesh", |run| {
        let handle = run.refs.record(number(&args, 0)?)?;
        let collection = text(&args, 1)?;
        let attribute = text(&args, 2)?;
        let write = matches!(args.get(3), Some(HostValue::Bool(true)));
        Ok(HostValue::Bool(run.engine.mesh_column_is_integer(
            handle,
            &collection,
            &attribute,
            write,
        )?))
    })
}

fn vertex_co<'a>(cx: &mut HostCtx<'a>, args: Args<'a>) -> Result<Val<'a>, Val<'a>> {
    step_vm(cx, |cx, run| {
        let key = FloatColumnKey::Positions(vm_number(&args, 0)?.to_bits());
        let index = vm_number(&args, 1)? as usize;
        let component = args.get(2).as_f64().map(|n| n as usize).filter(|&n| n < 3);
        let input = (args.len() > 3).then(|| float_input(&args, 3)).transpose()?;
        run.bind_mesh_float_column(key)?;
        if let Some(column) = run.mesh_column.as_mut().and_then(BoundMeshColumn::float_mut) {
            match (component, input) {
                (Some(component), Some(value)) if run.background => {
                    column.write(run.engine, ("vertices", "co"), index, component, value)?;
                    return Ok(Val::undefined());
                }
                (Some(component), None) => return Ok(vm_float(column.read(index, component)?)),
                (None, None) => return Ok(cx.array(&column.read_vector(index)?.map(vm_float))),
                _ => (),
            }
        }
        let (mesh, _, _, _) = key.target(&run.refs)?;
        let mut row = [0.; 3];
        run.engine.mesh_float_row(mesh, "vertices", "co", index, &mut row)?;
        if let Some(value) = input {
            run.mesh_column = None;
            let component = component.ok_or_else(|| ShimError::range("coordinate component out of range"))?;
            row[component] = value;
            run.engine.mesh_set_float_row(mesh, "vertices", "co", index, &row)?;
            run.touched = true;
            return Ok(Val::undefined());
        }
        Ok(match component {
            Some(component) => vm_float(row[component]),
            None => cx.array(&row.map(vm_float)),
        })
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FloatColumnKey {
    Attribute(usize),
    Positions(u64),
}

impl FloatColumnKey {
    fn target(self, refs: &Refs) -> Rna<(Handle, &str, &'static str, usize)> {
        Ok(match self {
            Self::Positions(id) => (refs.record(f64::from_bits(id))?, "vertices", "co", 3),
            Self::Attribute(slot) => {
                let (mesh, path) = refs.mesh_float_columns.get(slot)
                    .ok_or_else(|| ShimError::removed("unknown attribute column"))?;
                (*mesh, path, "value", 1)
            }
        })
    }
}

pub(in crate::native_script_ops) struct BoundMeshColumn {
    document: usize,
    revision: u64,
    kind: BoundMeshColumnKind,
}

enum BoundMeshColumnKind {
    Float(FloatColumnKey, Option<ba_core::dom::MeshFloatColumn>),
    Faces(Handle, ba_core::dom::MeshFaceVertices),
}

impl BoundMeshColumn {
    fn float_mut(&mut self) -> Option<&mut ba_core::dom::MeshFloatColumn> {
        match &mut self.kind {
            BoundMeshColumnKind::Float(_, column) => column.as_mut(),
            BoundMeshColumnKind::Faces(..) => None,
        }
    }
}

impl Run<'_> {
    fn bind_mesh_float_column(&mut self, key: FloatColumnKey) -> Rna<()> {
        let document = |run: &Run<'_>| std::ptr::from_ref(run.engine.document()) as usize;
        if self.mesh_column.as_ref().is_some_and(|cached| {
            matches!(&cached.kind, BoundMeshColumnKind::Float(bound, _) if *bound == key)
                && cached.revision == self.engine.doc_generation() && cached.document == document(self)
        }) {
            return Ok(());
        }
        self.flush_rna_scalars()?;
        self.flush_keyframes()?;
        let (mesh, path, field, width) = key.target(&self.refs)?;
        self.mesh_column = Some(BoundMeshColumn {
            document: document(self),
            revision: self.engine.doc_generation(),
            kind: BoundMeshColumnKind::Float(key, self.engine.resolve_mesh_float_column(mesh, path, field, width)?),
        });
        Ok(())
    }

    pub(in crate::native_script_ops) fn flush_mesh_float_column(&mut self) -> Rna<()> {
        // A host call may replace the payload without replacing the document.
        if let Some(cached) = self.mesh_column.take_if(|cached| matches!(&cached.kind, BoundMeshColumnKind::Float(..)))
            && let BoundMeshColumnKind::Float(_, Some(column)) = cached.kind
            && column.changed()
        {
            column.publish(self.engine)?;
            self.touched = true;
        }
        Ok(())
    }

    fn mesh_face_vertices(&mut self, mesh: Handle, face: usize) -> Rna<Vec<i32>> {
        let document = std::ptr::from_ref(self.engine.document()) as usize;
        let revision = self.engine.doc_generation();
        if let Some(cached) = &self.mesh_column
            && let BoundMeshColumnKind::Faces(bound, column) = &cached.kind
            && *bound == mesh && cached.revision == revision && cached.document == document
        {
            return self.engine.mesh_face_vertices(mesh, face, column);
        }
        let column = self.engine.resolve_mesh_face_vertices(mesh)?;
        let vertices = self.engine.mesh_face_vertices(mesh, face, &column)?;
        // Reading topology must not publish or discard staged float edits.
        if !self.mesh_column.as_ref().is_some_and(|cached| matches!(&cached.kind,
            BoundMeshColumnKind::Float(_, Some(column)) if column.changed()))
        {
            self.mesh_column = Some(BoundMeshColumn { document, revision, kind: BoundMeshColumnKind::Faces(mesh, column) });
        }
        Ok(vertices)
    }
}

fn mesh_float_column<'a>(cx: &mut HostCtx<'a>, args: Args<'a>) -> Result<Val<'a>, Val<'a>> {
    step_vm(cx, |cx, run| {
        let handle = run.refs.record(vm_number(&args, 0)?)?;
        let collection = cx.text(args.get(1))
            .ok_or_else(|| ShimError::value("expected an attribute collection"))?;
        let slot = run.refs.mesh_float_columns.len();
        run.refs.mesh_float_columns.push((handle, collection.into_owned()));
        Ok(Val::num(slot as f64))
    })
}

fn float_input(args: &Args<'_>, at: usize) -> Rna<f32> {
    let value = vm_number(args, at)?;
    if !value.is_finite() {
        return Err(ShimError::value("expected a finite number"));
    }
    Ok(value as f32)
}

fn mesh_float_value<'a>(cx: &mut HostCtx<'a>, args: Args<'a>) -> Result<Val<'a>, Val<'a>> {
    step_vm(cx, |_, run| {
        let slot = vm_number(&args, 0)? as usize;
        let row = vm_number(&args, 1)? as usize;
        let input = (args.len() > 2).then(|| float_input(&args, 2)).transpose()?;
        run.bind_mesh_float_column(FloatColumnKey::Attribute(slot))?;
        if let Some(column) = run.mesh_column.as_mut().and_then(BoundMeshColumn::float_mut) {
            if let Some(value) = input {
                if run.background {
                    column.write(run.engine, (&run.refs.mesh_float_columns[slot].1, "value"), row, 0, value)?;
                    return Ok(Val::undefined());
                }
            } else {
                return Ok(vm_float(column.read(row, 0)?));
            }
        }
        let (mesh, path) = &run.refs.mesh_float_columns[slot];
        if let Some(value) = input {
            run.mesh_column = None;
            run.engine.mesh_set_float_row(*mesh, path, "value", row, &[value])?;
            run.touched = true;
            return Ok(Val::undefined());
        }
        let mut value = [0.0];
        run.engine.mesh_float_row(*mesh, path, "value", row, &mut value)?;
        Ok(vm_float(value[0]))
    })
}

fn mesh_elem_get(args: Vec<HostValue>) -> Host {
    step("Mesh", |run| {
        let handle = run.refs.record(number(&args, 0)?)?;
        let collection = text_ref(&args, 1)?;
        let attr = text_ref(&args, 2)?;
        let index = row_index(&args)?;
        let floats = |field: &str, width: usize| -> Rna<HostValue> {
            let mut row = [0.; 16];
            run.engine.mesh_float_row(handle, &collection, field, index, &mut row[..width])?;
            Ok(if width == 1 { HostValue::Number(f64::from(row[0])) }
                else { HostValue::array(row[..width].iter().copied().map(float_value)) })
        };
        let ints = |width: usize, boolean: bool| -> Rna<HostValue> {
            let mut row = [0; 2];
            run.engine.mesh_int_row(handle, &collection, &attr, index, &mut row[..width])?;
            Ok(if boolean { HostValue::Bool(row[0] != 0) }
                else if width == 1 { HostValue::Number(f64::from(row[0])) }
                else { HostValue::from_json(&json!(&row[..width])) })
        };
        if collection.starts_with("uv_layers.") {
            return floats("uv", 2);
        }
        if let Some(name) = collection.strip_prefix("attributes.") {
            let info = mesh_element_attribute(run, handle, name, index)?;
            return match info.data_type {
                "FLOAT_COLOR" | "BYTE_COLOR" => floats(color_field(&attr), 4),
                "FLOAT_VECTOR" => floats("vector", 3),
                "FLOAT2" => floats("vector", 2),
                "QUATERNION" => floats("value", 4),
                "FLOAT4" => floats("vector", 4),
                "FLOAT4X4" => floats("value", 16),
                "FLOAT" => floats("value", 1),
                "INT" | "INT8" => ints(1, false),
                "INT16_2D" | "INT32_2D" => ints(2, false),
                "BOOLEAN" => ints(1, true),
                other => Err(ShimError::unsupported(format!("attribute type '{other}'"))),
            };
        }
        match (collection.as_ref(), attr.as_ref()) {
            ("vertices", "co" | "normal") | ("polygons", "normal" | "center") => floats(&attr, 3),
            ("polygons", "area") | ("edges", "crease" | "bevel_weight") => floats(&attr, 1),
            ("polygons", "loop_start" | "loop_total" | "material_index")
            | ("loops", "vertex_index" | "edge_index") => ints(1, false),
            ("vertices" | "edges" | "polygons", "select" | "hide")
            | ("polygons", "use_smooth")
            | ("edges", "use_seam" | "use_edge_sharp")
            | ("edges" | "polygons", "use_freestyle_mark") => ints(1, true),
            ("edges", "vertices") => ints(2, false),
            ("polygons", "vertices") => Ok(HostValue::array(run.mesh_face_vertices(handle, index)?
                .into_iter().map(|vertex| HostValue::Number(f64::from(vertex))))),
            _ => Err(ShimError::unsupported(format!(
                "unsupported mesh element property '{collection}.{attr}'"
            ))),
        }
    })
}

fn row_index(args: &[HostValue]) -> Rna<usize> {
    let index = number(args, 3)?;
    if !index.is_finite() || index.fract() != 0. || index < 0. {
        return Err(ShimError::range("mesh element index out of range"));
    }
    Ok(index as usize)
}

fn color_field(attr: &str) -> &str {
    if attr == "color_srgb" { "color_srgb" } else { "color" }
}

fn mesh_element_attribute(
    run: &Run<'_>, handle: Handle, name: &str, index: usize,
) -> Rna<ba_core::dom::MeshAttributeInfo> {
    let info = run.engine.mesh_attributes(handle)?
        .into_iter().find(|a| a.name == name)
        .ok_or_else(|| ShimError::missing(format!("attribute '{name}'")))?;
    if index >= info.len {
        return Err(ShimError::range("attribute element index out of range"));
    }
    Ok(info)
}

fn mesh_elem_set(args: Vec<HostValue>) -> Host {
    step("Mesh", |run| {
        let handle = run.refs.record(number(&args, 0)?)?;
        let collection = text_ref(&args, 1)?;
        let attr = text_ref(&args, 2)?;
        let index = row_index(&args)?;
        let input = args.get(4).ok_or_else(|| ShimError::value("missing value"))?;
        if let Some(name) = collection.strip_prefix("attributes.")
            && attr == "value"
            && let HostValue::Number(value) = input
            && run.engine.rna_geometry_attribute(handle, name)
                .is_ok_and(|(attr, _)| attr.int("data_type") == i64::from(ba_blend::mesh::ATTR_FLOAT))
        {
            if !value.is_finite() {
                return Err(ShimError::value("expected a finite number"));
            }
            run.engine.mesh_set_float_row(handle, &collection, &attr, index, &[*value as f32])?;
            run.touched = true;
            return Ok(HostValue::Undefined);
        }
        let val = to_json(input)?;
        let float = |v: &Value| v.as_f64().filter(|n| n.is_finite()).map(|n| n as f32)
            .ok_or_else(|| ShimError::value("non-finite number"));
        let int = |v: &Value| v.as_i64().and_then(|n| i32::try_from(n).ok())
            .ok_or_else(|| ShimError::value("expected an integer"));
        let flag = || val.as_bool().map(i32::from).or_else(|| val.as_i64().map(|n| i32::from(n != 0)))
            .ok_or_else(|| ShimError::value("expected a boolean"));
        let floats = |run: &mut Run<'_>, field: &str, width: usize| -> Rna<()> {
            let mut row = [0.; 16];
            if width == 1 {
                row[0] = float(&val).map_err(|_| ShimError::value("expected a finite number"))?;
            } else {
                let values = val.as_array().filter(|values| values.len() == width)
                    .ok_or_else(|| ShimError::value(format!("expected {width} numbers")))?;
                for (slot, value) in row.iter_mut().zip(values) {
                    *slot = float(value)?;
                }
            }
            run.engine.mesh_set_float_row(handle, &collection, field, index, &row[..width])
        };
        run.touched = true;
        if collection.starts_with("uv_layers.") {
            floats(run, "uv", 2)?;
            return Ok(HostValue::Undefined);
        }
        if let Some(name) = collection.strip_prefix("attributes.") {
            let info = mesh_element_attribute(run, handle, name, index)?;
            match info.data_type {
                "FLOAT_COLOR" | "BYTE_COLOR" => floats(run, color_field(&attr), 4)?,
                "FLOAT_VECTOR" => floats(run, "vector", 3)?,
                "FLOAT2" => floats(run, "vector", 2)?,
                "QUATERNION" => floats(run, "value", 4)?,
                "FLOAT4" => floats(run, "vector", 4)?,
                "FLOAT4X4" => floats(run, "value", 16)?,
                "FLOAT" => floats(run, "value", 1)?,
                "INT" | "INT8" => {
                    let mut value = int(&val)?;
                    if info.data_type == "INT8" {
                        value = value.clamp(i32::from(i8::MIN), i32::from(i8::MAX));
                    }
                    run.engine.mesh_set_int_row(handle, &collection, "value", index, &[value])?;
                }
                "INT16_2D" | "INT32_2D" => {
                    let values = val.as_array().filter(|values| values.len() == 2)
                        .ok_or_else(|| ShimError::value("expected two integers"))?;
                    let mut pair = [int(&values[0])?, int(&values[1])?];
                    if info.data_type == "INT16_2D" {
                        pair = pair.map(|v| v.clamp(i32::from(i16::MIN), i32::from(i16::MAX)));
                    }
                    run.engine.mesh_set_int_row(handle, &collection, "value", index, &pair)?;
                }
                "BOOLEAN" => run.engine.mesh_set_int_row(handle, &collection, "value", index, &[flag()?])?,
                other => return Err(ShimError::unsupported(format!("attribute type '{other}'"))),
            }
            return Ok(HostValue::Undefined);
        }
        match (collection.as_ref(), attr.as_ref()) {
            ("vertices", "co" | "normal") => floats(run, &attr, 3)?,
            ("edges", "crease" | "bevel_weight") => floats(run, &attr, 1)?,
            ("polygons", "material_index") => {
                run.engine.mesh_set_int_row(handle, &collection, &attr, index, &[int(&val)?])?;
            }
            ("vertices" | "edges" | "polygons", "select")
                if run.engine.active_object().is_some_and(|o| {
                    run.object_mode(o) == "EDIT"
                        && run.engine.ptr(o, "data").ok().flatten() == Some(handle)
                }) =>
            {
                let selected = val.as_bool().ok_or_else(|| ShimError::value("expected a boolean"))?;
                let mesh = run.engine.bmesh_read(handle)?;
                let mut state = run.engine.mesh_edit_selection(handle)?;
                let domain = match collection.as_ref() {
                    "vertices" => 0,
                    "edges" => 1,
                    _ => 2,
                };
                state.select_element(&mesh, domain, index, selected)
                    .map_err(|e| ShimError::value(e.to_string()))?;
                if domain == 0 && selected {
                    state.reconcile(&mesh, 1);
                }
                run.engine.mesh_write_edit_selection(handle, &state)?;
            }
            ("vertices" | "edges" | "polygons", "select" | "hide")
            | ("polygons", "use_smooth")
            | ("edges", "use_seam" | "use_edge_sharp")
            | ("edges" | "polygons", "use_freestyle_mark") => {
                run.engine.mesh_set_int_row(handle, &collection, &attr, index, &[flag()?])?;
            }
            _ => return Err(ShimError::read_only(format!("{collection}.{attr}"))),
        }
        Ok(HostValue::Undefined)
    })
}

fn mesh_shade(args: Vec<HostValue>) -> Host {
    step("Mesh", |run| {
        let mesh = run.refs.record(number(&args, 0)?)?;
        let smooth = matches!(args.get(1), Some(HostValue::Bool(true)));
        run.engine.mesh_set_smooth_by_handle(mesh, smooth)?;
        run.touched = true;
        Ok(HostValue::Undefined)
    })
}

fn mesh_active_face(args: Vec<HostValue>) -> Host {
    step("Mesh.polygons.active", |run| {
        let h = run.refs.record(number(&args, 0)?)?;
        if args.len() > 1 && !matches!(args.get(1), Some(HostValue::Undefined)) {
            let n = number(&args, 1)?;
            let mut state = run.engine.mesh_edit_selection(h)?;
            state.active_face = if n == -1. {
                None
            } else if n.fract() == 0. && n >= 0. && (n as usize) < state.flags[2].len() {
                Some(n as usize)
            } else {
                return Err(ShimError::range("active polygon index out of range"));
            };
            run.engine.mesh_write_edit_selection(h, &state)?;
            run.touched = true;
        }
        Ok(HostValue::Number(
            run.engine.mesh_active_face(h)?.map_or(-1., |i| i as f64),
        ))
    })
}

fn mesh_selection_history(args: Vec<HostValue>) -> Host {
    step("Mesh.selection_history", |run| {
        let h = run.refs.record(number(&args, 0)?)?;
        let state = run.engine.mesh_edit_selection(h)?;
        Ok(HostValue::from_json(&json!(state.history)))
    })
}

fn mesh_history_step(args: Vec<HostValue>) -> Host {
    step("mesh.select_next_item", |run| {
        let h = run.engine.find(Kind::Object, &text(&args, 0)?)?;
        if run.object_mode(h) != "EDIT" {
            return Ok(HostValue::Bool(false));
        }
        let mesh = run.engine.bmesh_read(h)?;
        let mut state = run.engine.mesh_edit_selection(h)?;
        let changed = state.step_history(
            &mesh,
            matches!(args.get(1), Some(HostValue::Bool(true))),
            run.engine.mesh_select_mode()?,
        );
        if changed {
            run.engine.mesh_write_edit_selection(h, &state)?;
            run.touched = true;
        }
        Ok(HostValue::Bool(changed))
    })
}

fn uv_flag(args: Vec<HostValue>) -> Host {
    step("MeshUVLoop", |run| {
        let mesh = run.refs.record(number(&args, 0)?)?;
        let name = text(&args, 1)?;
        if !name.starts_with(".pn.")
            && !matches!(name.as_str(), ".uv_select_vert" | ".uv_select_edge" | ".uv_select_face")
        {
            return Err(ShimError::value("invalid UV loop flag"));
        }
        let faces = name == ".uv_select_face";
        let whole = args.get(2).is_none();
        let index = if whole { 0. } else { number(&args, 2)? };
        let count = run.engine.mesh_collection_len(mesh, if faces { "polygons" } else { "loops" })?;
        if !whole && (index < 0. || index.fract() != 0. || index >= count as f64) {
            return Err(ShimError::range("UV loop index out of range"));
        }
        let col = format!("attributes.{name}");
        let mut values = match run.engine.foreach_get_ints(mesh, &col, "value", 1) {
            Ok(values) => values,
            Err(e) => {
                if run
                    .engine
                    .mesh_attributes(mesh)?
                    .iter()
                    .all(|a| a.name != name)
                {
                    vec![0; count]
                } else {
                    return Err(e);
                }
            }
        };
        if whole {
            return Ok(HostValue::array(values.into_iter().map(|on| HostValue::Number(f64::from(on)))));
        }
        let i = index as usize;
        if let Some(HostValue::Bool(on)) = args.get(3) {
            values[i] = i32::from(*on);
            run.engine.mesh_attribute_set(
                mesh,
                &name,
                if faces { MeshAttributeDomain::Face } else { MeshAttributeDomain::Corner },
                MeshAttributeType::Bool,
                MeshAttributeValues::Ints(&values),
            )?;
            run.touched = true;
        }
        Ok(HostValue::Bool(values[i] != 0))
    })
}

/// A mesh's attributes as `[name, domain, type, elements]`, in RNA order.
fn mesh_attributes(args: Vec<HostValue>) -> Host {
    step("Mesh", |run| {
        let handle = run.refs.record(number(&args, 0)?)?;
        let edit = run.engine.items(Kind::Object).into_iter().any(|object| {
            run.engine.value(object).is_ok_and(|ob| ob.ptr("data") == handle.old() && ob.int("mode") & 1 != 0)
        });
        let mut attrs=run.engine.mesh_attributes(handle)?;
        if edit {
            // BMesh stores these values directly in element records, not in CustomData.
            attrs.retain(|attr| !matches!(attr.name.as_str(),
                "position" | "uv_seam" | "material_index" | "sharp_face" | "sharp_edge" |
                ".edge_verts" | ".corner_vert" | ".corner_edge" |
                ".hide_vert" | ".hide_edge" | ".hide_poly" |
                ".select_vert" | ".select_edge" | ".select_poly" |
                ".uv_select_vert" | ".uv_select_edge" | ".uv_select_face"));
            attrs.sort_by_key(|attr| match attr.domain { "POINT"=>0, "EDGE"=>1, "FACE"=>2, _=>3 });
        }
        Ok(HostValue::array(
            attrs.into_iter()
                .map(|attribute| {
                    HostValue::array([
                        HostValue::from(attribute.name),
                        HostValue::from(attribute.domain),
                        HostValue::from(attribute.data_type),
                        HostValue::Number(attribute.len as f64),
                    ])
                }),
        ))
    })
}

/// `Mesh.attributes.new(name, type, domain)`, and the UV map and colour attribute forms of it:
/// a new attribute under a name no other has, holding Blender's default for its type (a
/// colour white, a rotation none, anything else zero) or, for a UV map made with `do_init`,
/// the active UV map's coordinates. Returns the name it got.
fn mesh_attribute_new(args: Vec<HostValue>) -> Host {
    use ba_core::dom::{MeshAttributeDomain, MeshAttributeType, MeshAttributeValues};
    step("Mesh", |run| {
        let handle = run.refs.record(number(&args, 0)?)?;
        let name = text(&args, 1)?;
        let type_name = text(&args, 2)?;
        let domain_name = text(&args, 3)?;
        let copy_active_uv = matches!(args.get(4), Some(HostValue::Bool(true)));
        if name.is_empty() {
            return Err(ShimError::value("an attribute needs a name"));
        }
        let domain = MeshAttributeDomain::from_name(&domain_name).ok_or_else(|| {
            ShimError::value(format!(
                "attribute domain '{domain_name}' is not POINT, EDGE, FACE or CORNER"
            ))
        })?;
        let existing = run.engine.mesh_attributes(handle)?;
        let uv_layers = if type_name == "FLOAT2" && domain == MeshAttributeDomain::Corner {
            existing.iter().filter(|a| a.data_type == "FLOAT2" && a.domain == "CORNER").count()
        } else {
            0
        };
        if uv_layers >= 8 {
            return Err(ShimError::value("a mesh holds at most 8 UV maps"));
        }
        let taken: Vec<String> = existing.into_iter().map(|a| a.name).collect();
        let name = unique_attribute_name(&taken, &name);
        run.touched = true;
        if matches!(type_name.as_str(), "FLOAT4" | "STRING") {
            run.engine.mesh_attribute_add_raw(handle, &name, domain, &type_name)?;
            return Ok(HostValue::from(name));
        }
        let ty = MeshAttributeType::from_name(&type_name)
            .ok_or_else(|| ShimError::value(format!("unknown attribute type '{type_name}'")))?;
        let collection = match domain {
            MeshAttributeDomain::Point => "vertices",
            MeshAttributeDomain::Edge => "edges",
            MeshAttributeDomain::Face => "polygons",
            MeshAttributeDomain::Corner => "loops",
        };
        let elements = run.engine.mesh_collection_len(handle, collection)?;
        let count = elements
            .checked_mul(ty.width())
            .ok_or_else(|| ShimError::range("attribute too large"))?;
        match ty {
            MeshAttributeType::Bool | MeshAttributeType::Int | MeshAttributeType::Int8
            | MeshAttributeType::Int16_2D | MeshAttributeType::Int32_2D => run.engine.mesh_attribute_set(
                handle,
                &name,
                domain,
                ty,
                MeshAttributeValues::Ints(&vec![0; count]),
            )?,
            MeshAttributeType::ByteColor => run.engine.mesh_attribute_set(
                handle,
                &name,
                domain,
                ty,
                MeshAttributeValues::Bytes(&vec![255; count]),
            )?,
            _ => {
                let values: Vec<f32> = match ty {
                    MeshAttributeType::FloatColor => vec![1.; count],
                    MeshAttributeType::Quaternion => [1., 0., 0., 0.]
                        .iter()
                        .copied()
                        .cycle()
                        .take(count)
                        .collect(),
                    MeshAttributeType::Float2 if copy_active_uv && uv_layers == 0 => {
                        run.engine.mesh_initial_uvs(handle)?
                    }
                    MeshAttributeType::Float2 if copy_active_uv => {
                        run.engine.foreach_get_floats(handle, "uv_layers", "uv", 2)?
                    }
                    _ => vec![0.; count],
                };
                run.engine.mesh_attribute_set(
                    handle,
                    &name,
                    domain,
                    ty,
                    MeshAttributeValues::Floats(&values),
                )?
            }
        }
        Ok(HostValue::from(name))
    })
}

/// `Mesh.attributes.remove(attribute)` (and `color_attributes` / `vertex_colors` / `uv_layers`):
/// removes a custom attribute from the mesh by name.
fn mesh_attribute_remove(args: Vec<HostValue>) -> Host {
    step("Mesh", |run| {
        let handle = run.refs.record(number(&args, 0)?)?;
        let name = text(&args, 1)?;
        run.touched = true;
        run.engine.mesh_attribute_remove(handle, &name)?;
        Ok(HostValue::Undefined)
    })
}

fn pydata_error<'a>(cx: &mut HostCtx<'a>, error: ShimError, type_error: bool) -> Val<'a> {
    let thrown = if type_error { cx.type_error(&error.message) } else { cx.error(&error.message) };
    let code = cx.string(error.kind);
    let _ = cx.set(thrown, "code", code);
    thrown
}

fn pydata_i32(value: f64) -> i32 {
    if value >= i32::MIN as f64 && value <= i32::MAX as f64 {
        value as i32
    } else if value.is_finite() {
        (value.trunc() % 4_294_967_296.) as i64 as i32
    } else {
        0
    }
}

fn pydata_write(run: &mut super::super::scope::Run<'_>, id: f64, geometry: MeshGeometry) -> Rna<()> {
    if run.cancelled() {
        return Err(ShimError::invalid("script.run cancelled"));
    }
    let handle = run.refs.record(id)?;
    if geometry.positions.iter().flatten().any(|v| !v.is_finite()) {
        return Err(ShimError::value("from_pydata(): non-finite vertex position"));
    }
    let vertices = geometry.positions.len();
    let inside = |index: &i32| *index >= 0 && (*index as usize) < vertices;
    if !geometry.corner_verts.iter().all(inside) || !geometry.edges.iter().flatten().all(inside) {
        return Err(ShimError::value("from_pydata(): a face or edge names a vertex outside vertices"));
    }
    run.engine.mesh_replace_from_pydata(handle, &geometry)?;
    run.touched = true;
    Ok(())
}

pub(super) fn python_pydata(args: Vec<HostValue>) -> Host {
    step("Mesh.from_pydata", |run| {
        let bytes = |index, width| match args.get(index) {
            Some(HostValue::Bytes(b)) if b.len() % width == 0 => Ok(b.as_slice()),
            _ => Err(ShimError::value("invalid mesh column buffer")),
        };
        let positions = bytes(1, 12)?.as_chunks::<12>().0.iter().map(|row| {
            let [x, y, z]: &[[u8; 4]; 3] = row.as_chunks::<4>().0.try_into().unwrap();
            [x, y, z].map(|b| f32::from_le_bytes(*b))
        }).collect();
        let corner_verts = int_column(bytes(2, 4)?);
        let sizes = int_column(bytes(3, 4)?);
        let edges = bytes(4, 8)?.as_chunks::<8>().0.iter().map(|row| {
            let [a, b]: &[[u8; 4]; 2] = row.as_chunks::<4>().0.try_into().unwrap();
            [i32::from_le_bytes(*a), i32::from_le_bytes(*b)]
        }).collect();
        let mut face_offsets = Vec::with_capacity(sizes.len() + usize::from(!sizes.is_empty()));
        let mut offset = 0i32;
        if !sizes.is_empty() { face_offsets.push(0); }
        for size in &sizes {
            offset = offset.checked_add(*size).filter(|_| *size >= 3)
                .ok_or_else(|| ShimError::value("invalid face sizes"))?;
            face_offsets.push(offset);
        }
        if offset as usize != corner_verts.len() {
            return Err(ShimError::value("the faces do not account for their corners"));
        }
        let sharp_face = if matches!(args.get(5), Some(HostValue::Bool(false))) { Vec::new() } else { vec![true; sizes.len()] };
        pydata_write(run, number(&args, 0)?, MeshGeometry {
            positions, edges, face_offsets, corner_verts, sharp_face, ..MeshGeometry::default()
        })?;
        Ok(HostValue::Undefined)
    })
}

pub(super) fn python_column(mut args: Vec<HostValue>) -> Host {
    step("Mesh.foreach", |run| {
        let handle = run.refs.record(number(&args, 0)?)?;
        let name = text(&args, 1)?;
        let attr = text(&args, 2)?;
        let layout = match text_ref(&args, 3)?.as_ref() {
            "f" => Column::Float, "i" => Column::Int, "b" => Column::Byte,
            _ => return Err(ShimError::value("invalid mesh column layout")),
        };
        let width = if layout == Column::Byte { 1 } else { 4 };
        let input = args.pop().ok_or_else(|| ShimError::value("missing mesh column buffer"))?;
        let (write, mut buf) = match input {
            HostValue::Bytes(bytes) if bytes.len() % width == 0 => (true, bytes),
            HostValue::Number(n) if n >= 0. && n.fract() == 0. => {
                let size = (n as usize).checked_mul(width).ok_or_else(|| ShimError::range("mesh column overflow"))?;
                let mut bytes = Vec::new();
                bytes.try_reserve_exact(size).map_err(|_| ShimError::range("cannot allocate mesh column"))?;
                bytes.resize(size, 0);
                (false, bytes)
            }
            _ => return Err(ShimError::value("invalid mesh column buffer")),
        };
        column(run, handle, &name, &attr, layout, write, &mut buf)?;
        Ok(if write { HostValue::Undefined } else { HostValue::Bytes(buf) })
    })
}

/// Read ordinary JS row collections directly into the native mesh columns.
fn mesh_from_pydata_rows<'a>(cx: &mut HostCtx<'a>, args: Args<'a>) -> Result<Val<'a>, Val<'a>> {
    let [vertices, edges, faces] = [args.get(1), args.get(2), args.get(3)];
    let [Some(nv), Some(ne), Some(nf)] = [vertices, edges, faces].map(|rows| cx.array_len(rows))
    else { return Ok(Val::bool(false)); }; // The JS wrapper handles exotic outer collections.
    let Some(id) = args.get(0).as_f64() else { return Err(cx.error("expected a mesh handle")); };
    let unwrap = args.get(5);
    let to_number = args.get(6);
    let len = |cx: &mut HostCtx<'a>, row: Val<'a>| -> Result<Option<usize>, Val<'a>> {
        if let Some(n) = cx.array_len(row) { return Ok(Some(n)); }
        if row.is_undefined() || row.is_null() { return Ok(None); }
        let result = cx.get(row, "length")?.as_f64().filter(|&n| {
            n >= 0. && n <= i32::MAX as f64 && n.fract() == 0.
        });
        Ok(result.map(|n| n as usize))
    };
    let number_at = |cx: &mut HostCtx<'a>, row: Val<'a>, at: u32| -> Result<f64, Val<'a>> {
        let value = cx.get_index(row, at)?;
        if let Some(n) = value.as_f64() { return Ok(n); }
        Ok(cx.call(to_number, Val::undefined(), &[value, row])?.as_f64().unwrap_or(f64::NAN))
    };
    let bad_row = |cx: &mut HostCtx<'a>, column, i, detail| {
        pydata_error(cx, ShimError::value(format!("from_pydata(): {column}[{i}] {detail}")), true)
    };
    let mut positions = Vec::with_capacity(nv);
    for i in 0..nv {
        let row = cx.get_index(vertices, i as u32)?;
        let row = cx.call(unwrap, Val::undefined(), &[row])?;
        if len(cx, row)? != Some(3) {
            return Err(bad_row(cx, "vertices", i, "must be [x, y, z]"));
        }
        positions.push([
            number_at(cx, row, 0)? as f32, number_at(cx, row, 1)? as f32, number_at(cx, row, 2)? as f32,
        ]);
    }
    let mut pairs = Vec::with_capacity(ne);
    for i in 0..ne {
        let row = cx.get_index(edges, i as u32)?;
        if len(cx, row)? != Some(2) {
            return Err(bad_row(cx, "edges", i, "must be [v0, v1]"));
        }
        pairs.push([pydata_i32(number_at(cx, row, 0)?), pydata_i32(number_at(cx, row, 1)?)]);
    }
    let mut face_offsets = Vec::with_capacity(nf + usize::from(nf != 0));
    let mut count = 0i32;
    if nf != 0 { face_offsets.push(0); }
    for i in 0..nf {
        let row = cx.get_index(faces, i as u32)?;
        let Some(n) = len(cx, row)?.filter(|&n| n >= 3) else {
            return Err(bad_row(cx, "faces", i, "needs at least three vertices"));
        };
        count = count.checked_add(n as i32).ok_or_else(|| {
            pydata_error(cx, ShimError::value("from_pydata(): invalid face sizes"), false)
        })?;
        face_offsets.push(count);
    }
    let mut corners = Vec::with_capacity(count as usize);
    for (i, span) in face_offsets.windows(2).enumerate() {
        let row = cx.get_index(faces, i as u32)?;
        for j in 0..(span[1] - span[0]) as u32 {
            corners.push(pydata_i32(number_at(cx, row, j)?));
        }
    }
    let geometry = MeshGeometry {
        positions,
        edges: pairs,
        face_offsets,
        corner_verts: corners,
        sharp_face: if args.get(4).as_bool() == Some(false) { Vec::new() } else { vec![true; nf] },
        ..MeshGeometry::default()
    };
    match with_run(|run| pydata_write(run, id, geometry)) {
        Some(Ok(())) => Ok(Val::bool(true)),
        Some(Err(e)) => Err(pydata_error(cx, e, false)),
        None => Err(cx.error("from_pydata is only available during script.run")),
    }
}

/// Fallback for array-like outer collections, flattened by the JS wrapper.
fn mesh_from_pydata<'a>(cx: &mut HostCtx<'a>, args: Args<'a>) -> Result<Val<'a>, Val<'a>> {
    let Some(id) = args.get(0).as_f64() else { return Err(cx.error("expected a mesh handle")); };
    let Some(positions) = cx.bytes_mut(args.get(1)) else { return Err(cx.error("expected position buffer")); };
    let positions = positions.as_chunks::<12>().0.iter().map(|row| {
        let [x, y, z]: &[[u8; 4]; 3] = row.as_chunks::<4>().0.try_into().unwrap();
        [x, y, z].map(|bytes| f32::from_le_bytes(*bytes))
    }).collect::<Vec<_>>();
    let Some(corners) = cx.bytes_mut(args.get(2)) else { return Err(cx.error("expected corner buffer")); };
    let corners = int_column(corners);
    let Some(sizes) = cx.bytes_mut(args.get(3)) else { return Err(cx.error("expected face-size buffer")); };
    let sizes = int_column(sizes);
    let Some(edges) = cx.bytes_mut(args.get(4)) else { return Err(cx.error("expected edge buffer")); };
    let edges: Vec<_> = edges.as_chunks::<8>().0.iter().map(|row| {
        let [a, b]: &[[u8; 4]; 2] = row.as_chunks::<4>().0.try_into().unwrap();
        [i32::from_le_bytes(*a), i32::from_le_bytes(*b)]
    }).collect();
    let outcome = with_run(|run| {
        let mut face_offsets = Vec::with_capacity(sizes.len() + 1);
        if !sizes.is_empty() {
            let mut offset = 0i32;
            face_offsets.push(offset);
            for size in &sizes {
                offset = offset
                    .checked_add(*size)
                    .filter(|_| *size >= 3)
                    .ok_or_else(|| ShimError::value("from_pydata(): invalid face sizes"))?;
                face_offsets.push(offset);
            }
            if offset as usize != corners.len() {
                return Err(ShimError::value(
                    "from_pydata(): the faces do not account for their corners",
                ));
            }
        }
        let geometry = MeshGeometry {
            positions,
            edges,
            face_offsets,
            corner_verts: corners,
            sharp_face: if args.get(5).as_bool() == Some(false) {
                Vec::new()
            } else {
                vec![true; sizes.len()]
            },
            ..MeshGeometry::default()
        };
        pydata_write(run, id, geometry)
    });
    match outcome {
        Some(Ok(())) => Ok(Val::undefined()),
        Some(Err(e)) => Err(pydata_error(cx, e, false)),
        None => Err(cx.error("from_pydata is only available during script.run")),
    }
}

/// `D.meshes.new_from_object(object, preserve_all_data_layers=False, depsgraph=None)`.
fn mesh_new_from_object(args: Vec<HostValue>) -> Host {
    step("Mesh", |run| {
        let object = run.refs.record(number(&args, 0)?)?;
        let evaluated = matches!(args.get(1), Some(HostValue::Bool(true)));
        let mut warnings = Vec::new();
        let mut materials = Vec::new();
        let mesh = run.engine
            .object_polygon_mesh_in(object, evaluated, &mut warnings, Some(&mut materials))?
            .ok_or_else(|| ShimError::value("Object has no mesh geometry"))?;
        let object_name = run.engine.value(object)?.id_name().to_owned();
        let name = if mesh.name().is_empty() { &object_name } else { mesh.name() };
        let new_mesh = run
            .engine
            .mesh_from_polygon_result(name, &mesh.mesh, mesh.source_old, &materials)?;
        run.touched = true;
        mesh_warnings(run, warnings);
        Ok(wrap_record(run, new_mesh))
    })
}

pub(super) fn mesh_warnings(run: &mut Run<'_>, warnings: Vec<String>) {
    append_mesh_warnings(&mut run.warnings, warnings);
}

fn append_mesh_warnings(target: &mut Vec<String>, warnings: Vec<String>) {
    for warning in warnings {
        if target.len() < 20 && !target.contains(&warning) {
            target.push(warning);
        }
    }
}

fn snapshot_flags(values: &[bool]) -> HostValue {
    HostValue::Bytes(values.iter().map(|&v| u8::from(v)).collect())
}

const SNAPSHOT_BUILTINS: [(&str, &str, &str, &str); 7] = [
    ("position", "FLOAT_VECTOR", "POINT", "positions"),
    (".edge_verts", "INT32_2D", "EDGE", "edges"),
    (".corner_vert", "INT", "CORNER", "corners"),
    (".corner_edge", "INT", "CORNER", "cornerEdges"),
    ("material_index", "INT", "FACE", "materialIndices"),
    ("sharp_face", "BOOLEAN", "FACE", "sharpFaces"),
    ("sharp_edge", "BOOLEAN", "EDGE", "sharpEdges"),
];

const SNAPSHOT_NODE_TYPES: [(&str, &str); 4] = [
    (".ba_pf.", "FLOAT"), (".ba_pi.", "INT"), (".ba_pb.", "BOOLEAN"), (".ba_pv.", "FLOAT_VECTOR"),
];

fn snapshot_attribute_layout(
    mesh: &ba_blend::mesh::Mesh,
    source: Option<ba_blend::Value<'_>>,
    object: Option<ba_blend::Value<'_>>,
    same_topology: bool,
    rest_position: bool,
    (edge_count, corner_edges): (usize, usize),
) -> Rna<HostValue> {
    use ba_core::dom::NativeEngine;
    let source_attrs = source.map(NativeEngine::mesh_attributes_from_data).transpose()?.unwrap_or_default();
    let mut layers: Vec<(&str, &str, &str, &str)> = Vec::new();
    let geometry = SNAPSHOT_BUILTINS.iter().copied();
    let active = source.map_or(-1, |m| m.int("attributes_active_index"));
    let builtin = |name: &str| geometry.clone().find(|b| b.0 == name);
    // A mesh that never had a vertex has no position column; one emptied by an edit keeps it.
    let has_positions = !mesh.positions.is_empty()
        || source.is_none_or(|m| m.int("totvert") != 0)
        || source_attrs.iter().any(|a| a.name == "position");
    let required = [
        has_positions, edge_count != 0,
        !mesh.corner_verts.is_empty(), corner_edges != 0,
    ].into_iter().zip(geometry.clone()).filter_map(|(present, row)| present.then_some(row));
    if !same_topology {
        layers.extend(required.clone());
    }
    for a in &source_attrs {
        let name = a.name.as_str();
        if let Some(row) = builtin(name) {
            // Changed topology owns its named shading columns. An authored
            // sharp_face or material_index cannot synthesize a column that a
            // generated mesh (Ocean, Remesh, Skin) never produced.
            if !same_topology { continue; }
            let has_elements = match row.2 {
                "POINT" => name == "position" || !mesh.positions.is_empty(),
                "EDGE" => edge_count != 0,
                "FACE" => mesh.face_count() != 0,
                _ => !mesh.corner_verts.is_empty(),
            };
            if has_elements {
                layers.push((name, row.1, row.2, row.3));
            }
        } else if let Some(layer) = mesh.layer(name) {
            layers.push((name, layer.type_name(), layer.domain.as_str(), ""));
        } else if mesh.uv_map(name).is_some()
            || mesh.float2_attributes.iter().any(|layer| layer.name == name)
            // An evaluated mesh with generic layers lists what survived.
            || (same_topology && (mesh.layers.is_empty() || name == "custom_normal"))
            || (mesh.layers.is_empty() && mesh.colors.iter().any(|layer| layer.name == name))
        {
            layers.push((name, a.data_type, a.domain, ""));
        }
    }
    let mut names: std::collections::HashSet<_> = layers.iter().map(|row| row.0).collect();
    let optional = [
        (mesh.material_indices.iter().any(|&i| i != 0) || mesh.layer("material_index").is_some(), SNAPSHOT_BUILTINS[4]),
        (mesh.sharp_face.contains(&true), SNAPSHOT_BUILTINS[5]),
        (mesh.sharp_edge.contains(&true), SNAPSHOT_BUILTINS[6]),
    ];
    for row in required
        .chain(optional.into_iter().filter_map(|(present, row)| present.then_some(row)))
        .chain(mesh.uv_maps.iter().chain(&mesh.float2_attributes)
            .map(|a| (a.name.as_str(), "FLOAT2", a.domain.as_str(), "")))
        .chain(mesh.layers.iter()
            .map(|a| (a.name.as_str(), a.type_name(), a.domain.as_str(), "")))
    {
        if names.insert(row.0) { layers.push(row); }
    }
    for a in &mesh.colors {
        if let Some((name, ty)) = SNAPSHOT_NODE_TYPES.iter().find_map(|&(prefix, ty)| {
            a.name.strip_prefix(prefix).map(|name| (name, ty))
        }) {
            // A node may replace an authored attribute with another type/domain.
            if names.contains(name) {
                if let Some(row) = layers.iter_mut().find(|row| row.0 == name) {
                    *row = (name, ty, a.domain.as_str(), "");
                }
            } else {
                names.insert(name);
                layers.push((name, ty, a.domain.as_str(), ""));
            }
        } else if !a.name.starts_with(".ba_") && mesh.layer(&a.name).is_none() && names.insert(&a.name) {
            layers.push((&a.name, "FLOAT_COLOR", a.domain.as_str(), ""));
        }
    }
    if rest_position && names.insert("rest_position") {
        layers.push(("rest_position", "FLOAT_VECTOR", "POINT", "restPosition"));
    }
    if !same_topology
        && let Some(modifier) = object.and_then(|ob| ob.list("modifiers")
            .filter(|m| m.int("modifier.mode") & 1 != 0).last())
    {
        let is_topology = |name| SNAPSHOT_BUILTINS[..4].iter().any(|row| row.0 == name);
        match modifier.ty() {
            // BMesh transfers UVs and shading layers before writing topology.
            "BevelModifierData" => layers.sort_by_key(|&(name, ty, domain, _)| {
                match (name, ty, domain) {
                    (_, "FLOAT2", "CORNER") => 0,
                    ("sharp_edge", _, _) => 1,
                    ("sharp_face", _, _) => 2,
                    _ if is_topology(name) => 4,
                    _ => 3,
                }
            }),
            // Subdivision writes its topology first, then interpolates each domain.
            "SubsurfModifierData" => layers.sort_by_key(|&(name, ty, domain, _)| {
                match (ty, domain) {
                    _ if is_topology(name) => 0,
                    (_, "POINT") => 1,
                    (_, "EDGE") => 2,
                    (_, "FACE") => 3,
                    ("FLOAT2", "CORNER") => 5,
                    _ => 4,
                }
            }),
            _ => {}
        }
    }
    let active = if layers.is_empty() { -1 } else { active };
    let rows = HostValue::array(layers.into_iter().map(|(name, ty, domain, key)| {
        HostValue::array([name.into(), ty.into(), domain.into(), key.into()])
    }));
    Ok(HostValue::array([HostValue::Number(active as f64), rows]))
}

fn snapshot_attribute_column<'a>(
    mesh: &ba_blend::mesh::Mesh,
    source: impl FnOnce() -> Option<ba_blend::Value<'a>>,
    name: &str, range: Option<(usize, usize)>,
) -> Rna<HostValue> {
    use ba_core::dom::{MeshAttributeColumn, NativeEngine};
    for (prefix, ty) in SNAPSHOT_NODE_TYPES {
        if let Some(attr) = mesh.colors.iter().find(|attr| attr.name.strip_prefix(prefix) == Some(name)) {
            let width = if ty == "FLOAT_VECTOR" { 3 } else { 1 };
            let rows = snapshot_slice(&attr.values, range.map(|(at, len)| (at / width, len / width)));
            return Ok(match ty {
                "INT" => i32_array(&rows.iter().map(|v| v[0].to_bits() as i32).collect::<Vec<_>>()),
                "BOOLEAN" => HostValue::Bytes(rows.iter().map(|v| u8::from(v[0] != 0.0)).collect()),
                "FLOAT_VECTOR" => f32_array(&rows.iter().flat_map(|v| [v[0], v[1], v[2]]).collect::<Vec<_>>()),
                _ => f32_array(&rows.iter().map(|v| v[0]).collect::<Vec<_>>()),
            });
        }
    }
    if let Some(a) = mesh.uv_map(name).or_else(|| mesh.float2_attributes.iter().find(|a| a.name == name)) {
        return Ok(f32_array(snapshot_slice(a.values.as_flattened(), range)));
    }
    if let Some(layer) = mesh.layer(name) {
        if layer.data_type == ba_blend::mesh::ATTR_BOOL {
            return Ok(HostValue::Bytes(snapshot_slice(&layer.data, range).to_vec()));
        }
        if let Some(values) = layer.int_components() {
            return Ok(i32_array(snapshot_slice(&values, range)));
        }
        if let Some(values) = layer.float_components() {
            return Ok(f32_array(snapshot_slice(&values, range)));
        }
        let values = layer.strings().unwrap_or_default();
        return Ok(HostValue::array(snapshot_slice(&values, range).iter().map(|v| HostValue::from(v.as_str()))));
    }
    if let Some(a) = mesh.colors.iter().find(|a| a.name == name) {
        return Ok(f32_array(snapshot_slice(a.values.as_flattened(), range)));
    }
    let Some(source) = source() else { return Ok(HostValue::Null) };
    if let Some(values) = NativeEngine::mesh_string_column(source, name)? {
        return Ok(HostValue::array(snapshot_slice(&values, range).iter().map(|v| HostValue::from(v.as_str()))));
    }
    Ok(match NativeEngine::mesh_attribute_column(source, name)? {
        Some(MeshAttributeColumn::Floats(values)) => f32_array(snapshot_slice(&values, range)),
        Some(MeshAttributeColumn::Ints(values)) => i32_array(snapshot_slice(&values, range)),
        None => HostValue::Null,
    })
}

fn snapshot_slice<T>(values: &[T], range: Option<(usize, usize)>) -> &[T] {
    if let Some((start, len)) = range {
        let end = start.saturating_add(len).min(values.len());
        &values[start.min(end)..end]
    } else {
        values
    }
}

type SkinSnapshot = (std::sync::Arc<ba_scene_graph::Snapshot>, ba_scene_graph::Id);

enum MeshSnapshotBacking {
    Authored(ba_core::dom::AuthoredMeshColumns, std::sync::OnceLock<Rna<ba_blend::mesh::Mesh>>, Option<SkinSnapshot>),
    Cage(std::sync::Arc<ba_blend::mesh::Mesh>, GeneratedEdges),
}

type GeneratedEdges = std::sync::OnceLock<std::sync::Arc<ba_core::blend_bridge::CageEdgeColumns>>;

fn edges_are_lazy(mesh: &ba_blend::mesh::Mesh) -> bool {
    mesh.corner_edges.is_empty() && !mesh.corner_verts.is_empty()
}

fn edge_columns<'a>(
    mesh: &'a ba_blend::mesh::Mesh, generated: &'a GeneratedEdges,
) -> (&'a [[i32; 2]], &'a [i32]) {
    if !edges_are_lazy(mesh) {
        return (&mesh.edges, &mesh.corner_edges);
    }
    let columns = generated.get_or_init(|| ba_core::blend_bridge::cage_edge_columns(mesh));
    (&columns.edges, &columns.corners)
}

impl MeshSnapshotBacking {
    fn copy_words(&self, key: &str, out: &TypedArray) -> bool {
        let integers = matches!(key, "edges" | "offsets" | "corners" | "cornerEdges");
        if !match out.kind() {
            TypedKind::I32 | TypedKind::U32 => integers,
            TypedKind::F32 => !integers,
            _ => false,
        } {
            return false;
        }
        out.with_bytes_mut(|out| match self {
            Self::Authored(_, _, Some((snapshot, id))) if key == "positions" => {
                let view = snapshot.mesh_view(*id).expect("captured skin stream");
                let bytes = view.positions.as_flattened();
                if bytes.len() != out.len() { return false; }
                out.copy_from_slice(bytes);
                true
            }
            Self::Authored(columns, _, _) => columns.copy_words(key, out),
            Self::Cage(mesh, edges) if cfg!(target_endian = "little") => {
                let source = match key {
                    "positions" => bytemuck::cast_slice(&mesh.positions),
                    "edges" => bytemuck::cast_slice(edge_columns(mesh, edges).0),
                    "offsets" => bytemuck::cast_slice(&mesh.face_offsets),
                    "corners" => bytemuck::cast_slice(&mesh.corner_verts),
                    "cornerEdges" => bytemuck::cast_slice(edge_columns(mesh, edges).1),
                    _ => return false,
                };
                if source.len() != out.len() {
                    return false;
                }
                out.copy_from_slice(source);
                true
            }
            Self::Cage(..) => false,
        })
    }
}


pub(super) fn object_mesh_counts<'a>(cx: &mut HostCtx<'a>, args: Args<'a>) -> Result<Val<'a>, Val<'a>> {
    super::step_vm_publish(cx, Some(host::Boundary::Document), |cx, run| {
        let object = run.refs.record(vm_number(&args, 0)?)?;
        let layer = args.get(1).as_f64().map(|id| run.refs.record(id)).transpose()?;
        let mut mesh = false;
        let bulk = run.refs.scanned_objects(run.engine);
        let counted = run.apidata_graphs.polygon_count_read(run.engine, layer, object, bulk, |engine| {
            if layer.is_some() {
                // Defer non-mesh data and invalid handles to the ordinary
                // RNA getter, including its property-specific error context.
                mesh = engine.value(object).is_ok_and(|v| {
                    matches!(super::object_rna_type(&mut run.refs, v), ba_blend::scene::ObjectType::Mesh)
                });
                if !mesh {
                    return Ok(None);
                }
            }
            Ok(engine.object_polygon_count_columns(object)?
                .or_else(|| engine.object_authored_cage_count_columns(object)))
        })?;
        let Some((counts, reader)) = counted else {
            return Ok(if mesh { Val::bool(false) } else { Val::undefined() });
        };
        let [vertices, edges, offsets, corners] = counts.columns;
        Ok(cx.array(&[Val::num(vertices as f64), Val::num(edges as f64), Val::num(offsets as f64),
            Val::num(corners as f64), Val::num(reader as f64),
            counts.triangles.map_or(Val::undefined(), |n| Val::num(n as f64))]))
    })
}

fn object_mesh_snapshot(args: Vec<HostValue>) -> Host {
    step("Object.to_mesh", |run| {
        let object = run.refs.record(number(&args, 0)?)?;
        let evaluated = matches!(args.get(1), Some(HostValue::Bool(true)));
        let frozen = match args.get(2) { Some(HostValue::Number(n)) => Some(*n as usize), _ => None };
        let (reader, batch) = run.apidata_graphs.polygon_reader(frozen);
        let engine = match (frozen, reader) {
            (_, Some(reader)) => reader,
            (None, None) => run.engine,
            (Some(_), None) => return Err(ShimError::removed("the evaluated mesh has no live dependency graph")),
        };
        let value = engine.value(object)?;
        let rest = evaluated && value.int("modifier_flag") & 1 != 0 && value.int("type") == 1;
        let skin = evaluated.then(|| engine.object_skin_snapshot(object)).transpose()?.flatten();
        let (backing, source_old, authored, original_rest, rest_position, name, lengths, slots) =
            if let Some((mesh, columns)) = engine.object_authored_mesh_columns(object, evaluated && skin.is_none())? {
                let name = if mesh.id_name().is_empty() { value.id_name() } else { mesh.id_name() };
                let lengths = columns.lengths();
                (MeshSnapshotBacking::Authored(columns, Default::default(), skin),
                    mesh.old(), true, None, rest, HostValue::from(name), lengths,
                    engine.object_conversion_materials(object)?)
            } else {
                let mut warnings = Vec::new();
                let mut slots = Vec::new();
                let read = if let Some((layer, batch)) = batch.filter(|_| evaluated) {
                    engine.object_polygon_columns_batched(object, &mut warnings, &mut slots, layer, batch)?
                } else {
                    engine.object_polygon_columns(object, evaluated, &mut warnings, Some(&mut slots))?
                };
                let Some(read) = read else {
                    append_mesh_warnings(&mut run.warnings, warnings);
                    return Ok(HostValue::Null);
                };
                let mesh = &*read.mesh;
                let original_rest = (rest && !read.authored).then(|| engine.mesh_read(object)).transpose()?;
                let rest_position = rest && (read.authored || original_rest.as_ref().is_some_and(|original| {
                    original.corner_verts == mesh.corner_verts
                        && original.face_offsets == mesh.face_offsets
                        && original.positions.len() == mesh.positions.len()
                }));
                if rest && !rest_position {
                    warnings.push(format!(
                        "Object '{}': evaluation cannot yet propagate rest_position through topology-changing modifiers",
                        value.id_name()
                    ));
                }
                let name = if read.name().is_empty() { value.id_name() } else { read.name() };
                let name = HostValue::from(name);
                let lengths = [mesh.positions.len(), mesh.edges.len(), mesh.face_offsets.len(), mesh.corner_verts.len()];
                append_mesh_warnings(&mut run.warnings, warnings);
                (MeshSnapshotBacking::Cage(read.mesh, Default::default()), read.source_old, read.authored,
                    original_rest, rest_position, name, lengths, slots)
            };
        let materials = HostValue::array(slots.into_iter().map(|slot| {
            slot.map_or(HostValue::Null, |mat| HostValue::Number(run.refs.intern(RnaRef::Record(mat))))
        }));
        let lazy_edges = matches!(&backing, MeshSnapshotBacking::Cage(mesh, _) if edges_are_lazy(mesh));
        let lengths = HostValue::array(lengths.into_iter().enumerate().map(|(i, n)| {
            if i == 1 && lazy_edges { HostValue::Null } else { HostValue::Number(n as f64) }
        }));
        // Capture the authored stream as well as the evaluated cage, so a
        // later column read never uses bytes from a subsequent document edit.
        let document = engine.document_arc();
        let object_old = object.old();
        let captured = std::sync::Mutex::new(Some((backing, document, original_rest)));
        let matches_authored = std::sync::OnceLock::new();
        let column = host::sync(move |args, _| -> Host {
            let mut captured = captured.lock().unwrap();
            // Explicit invalidation frees the backing even when script code
            // still holds the expired mesh wrapper.
            if args.is_empty() {
                drop(captured.take());
                return Ok(HostValue::Undefined);
            }
            let (Some(HostValue::String(key)), Some((backing, document, original_rest))) =
                (args.first(), captured.as_ref())
            else {
                return Ok(HostValue::Undefined);
            };
            let range = match (args.get(1), args.get(2)) {
                (Some(HostValue::Number(start)), Some(HostValue::Number(len))) => Some((*start as usize, *len as usize)),
                _ => None,
            };
            let key = key.to_string_lossy();
            let key = key.as_ref();
            if let Some(HostValue::TypedArray(out)) = args.get(1) {
                return Ok(HostValue::Bool(backing.copy_words(key, out)));
            }
            let mesh = match backing {
                MeshSnapshotBacking::Cage(mesh, _) => mesh.as_ref(),
                MeshSnapshotBacking::Authored(columns, mesh, skin) => {
                    if key == "positions" && let Some((snapshot, id)) = skin {
                        let view = snapshot.mesh_view(*id).expect("captured skin stream");
                        let rows = view.positions.as_flattened().as_chunks::<4>().0;
                        let bytes = snapshot_slice(rows, range).as_flattened().to_vec();
                        return Ok(HostValue::TypedArray(TypedArray::new(TypedKind::F32, bytes).expect("whole words")));
                    }
                    match key {
                        "uvNames" => return Ok(HostValue::array(columns.uv_names().map(HostValue::from))),
                        "activeUV" => return Ok(document.get(source_old).map(|m| m.string("active_uv_map_attribute"))
                            .filter(|name| !name.is_empty()).map_or(HostValue::Null, HostValue::from)),
                        "restPosition" if !rest_position => return Ok(HostValue::Null),
                        _ => {}
                    }
                    if (skin.is_none() || key != "normals") && let Some(bytes) = columns.read_words(key, range) {
                        let kind = match key {
                            "edges" | "offsets" | "corners" | "cornerEdges" => TypedKind::I32,
                            _ => TypedKind::F32,
                        };
                        return Ok(HostValue::TypedArray(TypedArray::new(kind, bytes).expect("whole words")));
                    }
                    mesh.get_or_init(|| {
                        let mut mesh = document.mesh(source_old)?;
                        if let Some((snapshot, id)) = skin {
                            let view = snapshot.mesh_view(*id).expect("captured skin stream");
                            mesh.positions = view.positions.iter().map(|row|
                                row.as_chunks::<4>().0.first_chunk::<3>().unwrap().map(f32::from_le_bytes)).collect();
                            mesh.normals.clear();
                            document.refresh_deformed_custom_normals(&mut mesh)?;
                        }
                        Ok(mesh)
                    })
                        .as_ref().map_err(|error| thrown(error))?
                }
            };
            let edges = || match backing {
                MeshSnapshotBacking::Cage(_, generated) => edge_columns(mesh, generated),
                MeshSnapshotBacking::Authored(..) => (mesh.edges.as_slice(), mesh.corner_edges.as_slice()),
            };
            let f32_column = |values: &[f32]| f32_array(snapshot_slice(values, range));
            let i32_column = |values: &[i32]| i32_array(snapshot_slice(values, range));
            let flags = |values: &[bool]| snapshot_flags(snapshot_slice(values, range));
            let same_topology = || authored || *matches_authored.get_or_init(|| {
                let matches = |source: &ba_blend::mesh::Mesh| {
                    source.positions.len() == mesh.positions.len()
                        && source.corner_verts == mesh.corner_verts
                        && source.face_offsets == mesh.face_offsets
                        && source.edges == edges().0
                };
                if let Some(source) = original_rest.as_ref().filter(|m| m.old == source_old) {
                    return matches(source);
                }
                document.get(source_old).is_some_and(|raw| {
                    raw.field("verts_num").or_else(|| raw.field("totvert"))
                        .is_none_or(|count| usize::try_from(count.int("")).ok() == Some(mesh.positions.len()))
                }) && document.mesh(source_old).is_ok_and(|source| matches(&source))
            });
            Ok(match key {
                "positions" => f32_column(mesh.positions.as_flattened()),
                "edgeCount" => HostValue::Number(edges().0.len() as f64),
                "edges" => i32_column(edges().0.as_flattened()),
                "offsets" => i32_column(&mesh.face_offsets),
                "corners" => i32_column(&mesh.corner_verts),
                "cornerEdges" => i32_column(edges().1),
                "normals" => f32_column(mesh.normals.as_flattened()),
                "materialIndices" => {
                    // The authored index can exceed the number of bound slots.
                    let stored = if authored {
                        document.get(source_old).map(|source| {
                            ba_core::dom::NativeEngine::mesh_attribute_column(source, "material_index")
                        }).transpose().map_err(|e| thrown(&e))?.flatten()
                    } else {
                        None
                    };
                    match stored {
                        Some(ba_core::dom::MeshAttributeColumn::Ints(values)) => i32_column(&values),
                        _ => i32_column(&mesh.material_indices),
                    }
                }
                "sharpFaces" => flags(&mesh.sharp_face),
                "sharpEdges" => flags(&mesh.sharp_edge),
                "uvNames" => HostValue::array(mesh.uv_maps.iter().map(|a| HostValue::from(a.name.as_str()))),
                "customNormals" if mesh.custom_normals.is_some() => {
                    let normals = ba_core::dom::api_mesh_normals(mesh, "CORNER").map_err(|e| thrown(&e))?;
                    f32_array(normals.as_flattened())
                }
                "customNormals" => HostValue::Null,
                "restPosition" if rest_position => {
                    f32_column(original_rest.as_ref().unwrap_or(mesh).positions.as_flattened())
                }
                "restPosition" => HostValue::Null,
                "attributeLayout" => snapshot_attribute_layout(
                    mesh, document.get(source_old).filter(|m| m.ty() == "Mesh"),
                    document.get(object_old), same_topology(), rest_position, {
                        let (edges, corner_edges) = edges();
                        (edges.len(), corner_edges.len())
                    },
                ).map_err(|e| thrown(&e))?,
                "activeUV" => same_topology().then(|| document.get(source_old)).flatten()
                    .map(|m| m.string("active_uv_map_attribute"))
                    .filter(|name| !name.is_empty())
                    .map_or(HostValue::Null, HostValue::from),
                "weights" => HostValue::from_json(&json!(mesh.weights)),
                key if key.starts_with("attribute:") => snapshot_attribute_column(
                    mesh, || same_topology().then(|| document.get(source_old)).flatten(),
                    &key["attribute:".len()..], range,
                ).map_err(|e| thrown(&e))?,
                _ => HostValue::Undefined,
            })
        });
        Ok(HostValue::object([
            ("name", name),
            ("materials", materials),
            ("lengths", lengths),
            ("column", HostValue::Function(column.collect_when_unreachable())),
        ]))
    })
}

fn ob_bound_box_fn<'a>(cx: &mut HostCtx<'a>, args: Args<'a>) -> Result<Val<'a>, Val<'a>> {
    step_vm(cx, |cx, run| {
        let ob = run.refs.record(vm_number(&args, 0)?)?;
        let evaluated = args.get(1).as_bool() == Some(true);
        // A lattice has no display-list geometry to sync back to the authored
        // object. The evaluated copy still reads the lattice control points.
        let bounds = if run.apidata_graphs.lattice_bounds_synced(run.engine, ob)? {
            [[0.0; 3]; 8]
        } else {
            run.engine.object_bound_box(ob, evaluated)?
        };
        let rows = bounds.map(|row| cx.array(&row.map(vm_float)));
        Ok(cx.array(&rows))
    })
}

fn ob_dimensions_fn<'a>(cx: &mut HostCtx<'a>, args: Args<'a>) -> Result<Val<'a>, Val<'a>> {
    step_vm(cx, |cx, run| {
        let ob = run.refs.record(vm_number(&args, 0)?)?;
        let eval = args.get(1).as_bool() == Some(true);
        let dim = if run.apidata_graphs.lattice_bounds_synced(run.engine, ob)? {
            [0.0; 3]
        } else {
            run.engine.object_dimensions(ob, eval)?
        };
        Ok(if let Some(axis) = args.get(2).as_f64() {
            dim.get(axis as usize).copied().map_or(Val::undefined(), vm_float)
        } else {
            cx.array(&dim.map(vm_float))
        })
    })
}

fn ray_vector(v: Option<&HostValue>) -> Rna<[f32; 3]> {
    let data = to_json(v.ok_or_else(|| ShimError::value("expected [x, y, z]"))?)?;
    let values = data
        .as_array()
        .filter(|a| a.len() == 3)
        .ok_or_else(|| ShimError::value("expected [x, y, z]"))?;
    let mut result = [0.0; 3];
    for (dst, v) in result.iter_mut().zip(values) {
        *dst = v
            .as_f64()
            .map(|v| v as f32)
            .filter(|v| v.is_finite())
            .ok_or_else(|| ShimError::value("expected finite vector components"))?;
    }
    Ok(result)
}

fn ray_distance(v: Option<&HostValue>) -> Rna<f32> {
    match v {
        None | Some(HostValue::Undefined) => Ok(f32::MAX / 2.0),
        Some(HostValue::Number(d)) if d.is_finite() && *d >= 0.0 => {
            Ok(d.min(f32::MAX as f64) as f32)
        }
        _ => Err(ShimError::value("distance expects a non-negative number")),
    }
}

fn ob_ray_cast_fn(args: Vec<HostValue>) -> Host {
    step("Object.ray_cast", |run| {
        let ob = run.refs.record(number(&args, 0)?)?;
        let origin = ray_vector(args.get(1))?;
        let direction = ray_vector(args.get(2))?;
        let distance = ray_distance(args.get(3))?;
        let result = run
            .engine
            .object_ray_cast(ob, origin, direction, distance)?;
        Ok(HostValue::from_json(&json!(result)))
    })
}

fn ob_closest_fn(args: Vec<HostValue>) -> Host {
    step("Object.closest_point_on_mesh", |run| {
        let ob = run.refs.record(number(&args, 0)?)?;
        let origin = ray_vector(args.get(1))?;
        let distance = ray_distance(args.get(2))?;
        let result = run.engine.object_closest_point(ob, origin, distance)?;
        Ok(HostValue::from_json(&json!(result)))
    })
}

fn scene_ray_cast_fn(args: Vec<HostValue>) -> Host {
    step("Scene.ray_cast", |run| {
        let scene = run.refs.record(number(&args, 0)?)?;
        if run.engine.kind(scene)? != Kind::Scene {
            return Err(ShimError::value("expected a Scene"));
        }
        let origin = ray_vector(args.get(1))?;
        let direction = ray_vector(args.get(2))?;
        let distance = ray_distance(args.get(3))?;
        let layer = match reference_of(run, args.get(4))? {
            Some(RnaRef::Record(layer)) => layer,
            _ => run.engine.view_layer()?,
        };
        if run.engine.apidata_owner_handle(layer)? != scene {
            return Err(ShimError::value("depsgraph does not belong to this scene"));
        }
        if let Some(hit) = run
            .engine
            .scene_ray_cast_layer(layer, origin, direction, distance)?
        {
            Ok(HostValue::array([
                HostValue::Bool(true),
                HostValue::from_json(&json!(hit.position)),
                HostValue::from_json(&json!(hit.normal)),
                HostValue::Number(f64::from(hit.polygon)),
                wrap_record(run, hit.object),
                HostValue::from_json(&json!(hit.matrix)),
            ]))
        } else {
            Ok(HostValue::from_json(&json!([
                false,
                [0, 0, 0],
                [0, 0, 0],
                0,
                null,
                [1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1]
            ])))
        }
    })
}

fn vg_active_index_fn(args: Vec<HostValue>) -> Host {
    step("VertexGroups", |run| {
        let reference = run.refs.get(number(&args, 0)?)?;
        let object = match reference {
            RnaRef::Children(owner, _) => owner,
            RnaRef::Record(h) => h,
            _ => return Err(ShimError::invalid("expected vertex_groups")),
        };
        if args.len() <= 1 || matches!(args.get(1), Some(HostValue::Undefined)) {
            return Ok(HostValue::Number(f64::from(
                run.engine.vertex_group_active_index(object)?,
            )));
        }
        let idx = number(&args, 1)?;
        if !idx.is_finite() || idx.fract() != 0.0 {
            return Err(ShimError::value("active_index expects an integer"));
        }
        run.touched = true;
        run.engine
            .set_vertex_group_active_index(object, idx as i32)?;
        Ok(HostValue::Undefined)
    })
}

fn vg_index_fn(args: Vec<HostValue>) -> Host {
    step("VertexGroup", |run| {
        let vg = run.refs.record(number(&args, 0)?)?;
        let (_, _, idx) = vg_owner_object(run, vg)?;
        Ok(HostValue::Number(idx as f64))
    })
}

fn vg_add_fn(args: Vec<HostValue>) -> Host {
    step("VertexGroup", |run| {
        let vg = run.refs.record(number(&args, 0)?)?;
        let (obj, gname, _) = vg_owner_object(run, vg)?;
        let indices = vg_indices(&args, "add")?;
        let weight = number(&args, 2)? as f32;
        if !weight.is_finite() {
            return Err(ShimError::value("weight must be finite"));
        }
        let mode_str = text(&args, 3)?;
        let mode = match mode_str.as_str() {
            "REPLACE" => 0,
            "ADD" => 1,
            "SUBTRACT" => 2,
            _ => {
                return Err(ShimError::value(format!(
                    "invalid assign type '{mode_str}'"
                )));
            }
        };
        if indices.is_empty() {
            return Ok(HostValue::Undefined);
        }
        run.touched = true;
        run.engine.vertex_group_assign(obj, &gname, &indices, &[weight.clamp(0.0, 1.0)], mode)?;
        Ok(HostValue::Undefined)
    })
}

fn vg_remove_fn(args: Vec<HostValue>) -> Host {
    step("VertexGroup", |run| {
        let vg = run.refs.record(number(&args, 0)?)?;
        let (obj, gname, _) = vg_owner_object(run, vg)?;
        let indices = vg_indices(&args, "remove")?;
        if indices.is_empty() {
            return Ok(HostValue::Undefined);
        }
        run.touched = true;
        run.engine.vertex_group_assign(obj, &gname, &indices, &[0.0], 0)?;
        Ok(HostValue::Undefined)
    })
}

fn vg_indices(args: &[HostValue], operation: &str) -> Rna<Vec<i32>> {
    let value = args.get(1).ok_or_else(|| ShimError::value("expected vertex indices"))?;
    let HostValue::Array(items) = value else {
        let message = format!("VertexGroup.{operation}: index expects an array of integers");
        return Err(if operation == "add" { ShimError::rna_type(message) } else { ShimError::value(message) });
    };
    items.iter().map(|item| {
        let Some(HostValue::Number(n)) = item else {
            return Err(ShimError::value("vertex index expects integer"));
        };
        if *n == f64::from(*n as i32) {
            Ok(*n as i32)
        } else {
            Err(ShimError::value("vertex index expects integer"))
        }
    }).collect()
}

fn vg_weight_fn(args: Vec<HostValue>) -> Host {
    step("VertexGroup", |run| {
        let vg = run.refs.record(number(&args, 0)?)?;
        let (obj, _, group) = vg_owner_object(run, vg)?;
        let v_idx = number(&args, 1)?;
        if !v_idx.is_finite() || v_idx.fract() != 0.0 || v_idx < 0.0 {
            return Err(ShimError::range("vertex index out of range"));
        }
        let w = run.engine.mesh_vertex_group_weight(obj, group, v_idx as usize)?;
        Ok(HostValue::Number(f64::from(w)))
    })
}

/// `mesh.<collection>.foreach_get/foreach_set(attribute, array)`: one typed column, in the
/// program's own array. A direct call: the ordinary argument conversion would copy the array.
fn mesh_foreach<'a>(cx: &mut HostCtx<'a>, args: Args<'a>) -> Result<Val<'a>, Val<'a>> {
    let fail = |cx: &mut HostCtx<'a>, error: &ShimError| {
        let thrown = cx.error(&error.message);
        let code = cx.string(error.kind);
        let _ = cx.set(thrown, "code", code);
        thrown
    };
    let name = |cx: &HostCtx<'a>, index: usize| cx.text(args.get(index)).map(|t| t.into_owned());
    let (Some(id), Some(collection), Some(attribute), Some(kind)) =
        (args.get(0).as_f64(), name(cx, 1), name(cx, 2), name(cx, 5))
    else {
        return Err(cx.error("foreach: expected (mesh, collection, attribute, array, write, kind)"));
    };
    let layout = match kind.as_str() {
        "Float32Array" => Column::Float,
        "Int32Array" | "Uint32Array" => Column::Int,
        "Uint8Array" | "Uint8ClampedArray" => Column::Byte,
        _ => {
            return Err(fail(
                cx,
                &ShimError::value(
                    "foreach: use a Float32Array, Int32Array, Uint32Array or Uint8Array",
                ),
            ));
        }
    };
    let write = args.get(4).as_bool() == Some(true);
    let (typed, plain) = (args.get(3), args.get(6));
    let plain_len = if args.len() > 6 {
        // The JS path retains ordinary property access for sparse arrays and
        // array proxies. Dense buffers can be copied with the VM's index API.
        let Some(len) = cx.array_len(plain) else { return Ok(Val::bool(false)) };
        if write {
            copy_mesh_array_in(cx, plain, typed, layout, args.get(8))?;
        }
        Some(len)
    } else {
        None
    };
    let Some(bytes) = cx.bytes_mut(typed) else {
        return Err(fail(
            cx,
            &ShimError::value("foreach: expected a typed array"),
        ));
    };
    let outcome = with_run(|run| {
        if run.cancelled() {
            return Err(ShimError::invalid("script.run cancelled"));
        }
        let handle = run.refs.record(id)?;
        column(run, handle, &collection, &attribute, layout, write, bytes)
    });
    match outcome {
        Some(Ok(())) => {
            if let Some(len) = plain_len {
                if !write {
                    let boolean = args.get(7).as_bool() == Some(true);
                    for i in 0..len as u32 {
                        let value = cx.get_index(typed, i)?;
                        let value = if boolean {
                            Val::bool(value.as_f64().is_some_and(|v| v != 0.0))
                        } else {
                            value
                        };
                        cx.set_index(plain, i, value)?;
                    }
                }
                return Ok(Val::bool(true));
            }
            Ok(Val::undefined())
        }
        Some(Err(mut error)) => {
            let function = if write { "foreach_set" } else { "foreach_get" };
            error.message = format!("{function}('{attribute}'): {}", error.message);
            Err(fail(cx, &error))
        }
        None => Err(cx.error("foreach: the session is no longer serving this script")),
    }
}

fn copy_mesh_array_in<'a>(
    cx: &mut HostCtx<'a>,
    plain: Val<'a>,
    typed: Val<'a>,
    layout: Column,
    coerce: Val<'a>,
) -> Result<(), Val<'a>> {
    let mut i = 0u32;
    loop {
        let len = match cx.array_len(plain) {
            Some(len) => len,
            None => cx.get(plain, "length")?.as_f64().unwrap_or(0.0) as usize,
        };
        if i as usize >= len {
            return Ok(());
        }
        // Like the JS array path, test the type before fetching the value.
        // An inherited getter on an array hole can see both accesses.
        let boolean = cx.get_index(plain, i)?.as_bool().is_some();
        let value = cx.get_index(plain, i)?;
        let number = if boolean {
            match (value.as_bool(), value.as_f64()) {
                (Some(b), _) => Some(f64::from(u8::from(b))),
                (_, Some(n)) => Some(n),
                _ => cx.call(coerce, Val::undefined(), &[value])?.as_f64(),
            }
        } else {
            value.as_f64()
        };
        let Some(number) = number.filter(|v| v.is_finite()
            && (layout != Column::Int || *v == f64::from(*v as i32))) else {
            let error = cx.type_error("foreach_set expects finite values of the column's type");
            let code = cx.string("RNA_VALUE");
            cx.set(error, "code", code)?;
            return Err(error);
        };
        cx.set_index(typed, i, Val::num(number))?;
        i += 1;
    }
}

/// `name`, or the first `name.NNN` no attribute of the mesh has, as Blender names a new one.
pub(super) fn unique_attribute_name(taken: &[String], name: &str) -> String {
    if !taken.iter().any(|other| other == name) {
        return name.to_string();
    }
    let (base, start) = match name.rsplit_once('.') {
        Some((base, digits))
            if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) =>
        {
            (base, digits.parse::<u64>().unwrap_or(0))
        }
        _ => (name, 0),
    };
    let mut number = start;
    loop {
        number += 1;
        let candidate = format!("{base}.{number:03}");
        if !taken.contains(&candidate) {
            return candidate;
        }
    }
}

fn int_column(bytes: &[u8]) -> Vec<i32> {
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| i32::from_le_bytes(*b))
        .collect()
}

/// One column of a mesh collection, read from or written into `bytes`: the program's own array,
/// borrowed for the call.
/// How a column's elements are laid out in the program's array.
#[derive(Clone, Copy, PartialEq)]
enum Column {
    Float,
    Int,
    Byte,
}

fn column(
    run: &mut Run<'_>,
    handle: Handle,
    collection: &str,
    attribute: &str,
    layout: Column,
    write: bool,
    bytes: &mut [u8],
) -> Rna<()> {
    let items = match layout {
        Column::Byte => bytes.len(),
        _ => bytes.len() / 4,
    };
    if write {
        run.touched = true;
        let selection_domain = match collection {
            "vertices" => Some(0),
            "edges" => Some(1),
            "polygons" => Some(2),
            _ => None,
        };
        if attribute == "select"
            && layout != Column::Float
            && let Some(domain) = selection_domain
            && run.engine.active_object().is_some_and(|o| {
                run.object_mode(o) == "EDIT"
                    && run.engine.ptr(o, "data").ok().flatten() == Some(handle)
            })
        {
            let mesh = run.engine.bmesh_read(handle)?;
            let mut state = run.engine.mesh_edit_selection(handle)?;
            let flags = &mut state.flags[domain];
            if flags.len() != items {
                return Err(ShimError::value(
                    "selection buffer length does not match the mesh",
                ));
            }
            if layout == Column::Byte {
                for (flag, &v) in flags.iter_mut().zip(bytes.iter()) {
                    *flag = i32::from(v != 0);
                }
            } else {
                for (flag, &v) in flags.iter_mut().zip(bytes.as_chunks::<4>().0) {
                    *flag = i32::from(i32::from_le_bytes(v) != 0);
                }
            }
            state.reconcile(&mesh, 1 << domain);
            return run.engine.mesh_write_edit_selection(handle, &state);
        }
        return match layout {
            Column::Float => run.engine.foreach_set_float_bytes(handle, collection, attribute, bytes),
            Column::Int | Column::Byte => run.engine.foreach_set_int_bytes(
                handle, collection, attribute, bytes, layout == Column::Byte,
            ),
        };
    }
    let base = collection.split(['.', '[', ':']).next().unwrap_or("");
    let count = match base {
        "uv_layers" | "uv_layer" => run.engine.mesh_collection_len(handle, "loops")?,
        "vertices" | "edges" | "polygons" | "loops" => run.engine.mesh_collection_len(handle, base)?,
        // An attribute holds one value for each element of its own domain.
        "attributes" | "color_attributes" => {
            let name = collection.split_once('.').map_or("", |(_, name)| name);
            run.engine
                .mesh_attributes(handle)?
                .into_iter()
                .find(|attribute| attribute.name == name)
                .map_or(0, |attribute| attribute.len)
        }
        _ => 0,
    };
    if count == 0 && items == 0 && matches!(base, "vertices" | "edges" | "polygons" | "loops") {
        // Validate the handle; an empty collection has nothing to read.
        return Ok(());
    }
    let width = if count == 0 {
        1
    } else if !items.is_multiple_of(count) {
        return Err(ShimError::value(format!(
            "foreach_get('{attribute}'): the array holds {items} items, not a multiple of the collection's {count}"
        )));
    } else {
        (items / count).max(1)
    };
    if layout != Column::Byte
        && run.engine.mesh_copy_column_to_le_bytes(handle, collection, attribute, layout == Column::Float, bytes)?
    {
        return Ok(());
    }
    let short = |expected: usize| {
        ShimError::value(format!(
            "foreach_get('{attribute}'): expected an array of {expected} items, got {items}"
        ))
    };
    if layout == Column::Float {
        let values = run
            .engine
            .foreach_get_floats(handle, collection, attribute, width)?;
        if values.len() != items {
            return Err(short(values.len()));
        }
        for (slot, value) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(&values) {
            *slot = value.to_le_bytes();
        }
        return Ok(());
    }
    let values = run
        .engine
        .foreach_get_ints(handle, collection, attribute, width)?;
    if values.len() != items {
        return Err(short(values.len()));
    }
    if layout == Column::Byte {
        for (slot, value) in bytes.iter_mut().zip(&values) {
            *slot = *value as u8;
        }
    } else {
        for (slot, value) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(&values) {
            *slot = value.to_le_bytes();
        }
    }
    Ok(())
}

fn vg_owner_object(run: &Run<'_>, vg: Handle) -> Rna<(Handle, String, usize)> {
    let gname = run.engine.value(vg)?.string("name").to_owned();
    let owner_old = vg.owner();
    let obj = run
        .engine
        .items(Kind::Object)
        .into_iter()
        .find(|&ob| {
            ob.old() == owner_old
                || run
                    .engine
                    .value(ob)
                    .ok()
                    .and_then(|v| v.follow("data"))
                    .is_some_and(|d| d.old() == owner_old)
        })
        .ok_or_else(|| ShimError::missing("owning object of vertex group not found"))?;
    let names = run.engine.mesh_vertex_group_names(obj)?;
    let idx = names
        .iter()
        .position(|n| n == &gname)
        .ok_or_else(|| ShimError::removed("vertex group removed"))?;
    Ok((obj, gname, idx))
}
