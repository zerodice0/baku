use super::*;
use crate::dom::mesh::MeshGeometry;
use crate::dom::render::grease_pencil::evaluated_drawing;
use glam::Vec3;
use std::collections::{BTreeMap, HashMap};

fn mesh_edges(positions: &[[f32; 3]], edges: &[[i32; 2]]) -> Vec<(Vec<usize>, bool)> {
    let mut adjacent = vec![Vec::<(usize, usize)>::new(); positions.len()];
    for (i, &[a, b]) in edges.iter().enumerate() {
        let (a, b) = (a as usize, b as usize);
        adjacent[a].push((b, i));
        adjacent[b].push((a, i));
    }
    let mut visited = vec![false; edges.len()];
    let mut next = |start: usize, edge: (usize, usize)| {
        if visited[edge.1] {
            return None;
        }
        let mut path = vec![start];
        let (mut node, mut ei) = edge;
        loop {
            visited[ei] = true;
            if node == start {
                return Some((path, true));
            }
            path.push(node);
            if adjacent[node].len() != 2 {
                return Some((path, false));
            }
            let Some((n, e)) = adjacent[node].iter().find(|(_, i)| !visited[*i]) else {
                return Some((path, false));
            };
            node = *n;
            ei = *e;
        }
    };
    let mut out = Vec::new();
    for (start, edges) in adjacent
        .iter()
        .enumerate()
        .filter(|(_, edges)| edges.len() != 2)
    {
        for &edge in edges {
            if let Some(path) = next(start, edge) {
                out.push(path);
            }
        }
    }
    for (start, edges) in adjacent.iter().enumerate() {
        for &edge in edges {
            if let Some(path) = next(start, edge) {
                out.push(path);
            }
        }
    }
    out
}

fn import_mesh_data(
    e: &mut Edit<'_>,
    drawing: Key,
    mesh: &ba_blend::mesh::Mesh,
    source: Value<'_>,
    points: &[usize],
    faces: Option<&[usize]>,
    warnings: &mut Vec<String>,
    object: &str,
) -> Result<()> {
    let groups = mesh
        .vertex_groups
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>();
    if !groups.is_empty() {
        let weights = points
            .iter()
            .map(|&i| {
                mesh.weights
                    .get(i)
                    .into_iter()
                    .flatten()
                    .map(|&(g, w)| (g as usize, w))
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        super::grease_pencil_weights::store(e, drawing, false, &groups, &weights)?;
    }
    // Raw attribute arrays are indexed only if the evaluated topology retains
    // the source element order. Generated geometry cannot be indexed by it.
    let n = |modern, legacy| {
        source
            .int(if source.field(modern).is_some() {
                modern
            } else {
                legacy
            })
            .max(0) as usize
    };
    let same_points = mesh.positions.len() == n("verts_num", "totvert")
        && mesh.edges.len() == n("edges_num", "totedge")
        && mesh.corner_verts.len() == n("corners_num", "totloop");
    for a in gp::attributes(source, "attribute_storage") {
        if a.name.starts_with('.')
            || matches!(
                a.name,
                "position"
                    | "material_index"
                    | "radius"
                    | "curve_type"
                    | "cyclic"
                    | "hide_stroke"
                    | "fill_id"
            )
        {
            continue;
        }
        let (domain, indices) = match (a.domain, faces) {
            (0, _) => (0, points),
            (2, Some(faces)) => (4, faces),
            _ => continue,
        };
        let width = a.kind.size();
        if !same_points || width.is_none() {
            let msg = format!(
                "Object '{object}': Grease Pencil mesh conversion cannot transfer {} attribute '{}' from the source topology",
                a.kind.name(),
                a.name
            );
            if !warnings.contains(&msg) {
                warnings.push(msg);
            }
            continue;
        }
        let mut bytes = Vec::with_capacity(indices.len() * width.unwrap());
        for &i in indices {
            bytes.extend_from_slice(
                a.element(i)
                    .ok_or_else(|| ShimError::range("mesh attribute exceeds its source domain"))?,
            );
        }
        attrs::store(
            e,
            drawing,
            gp::GEOMETRY,
            a.name,
            a.kind,
            domain,
            indices.len(),
            &bytes,
        )?;
    }
    Ok(())
}

impl NativeEngine {
    pub fn gp_convert_from(
        &mut self,
        ob: Handle,
        faces: bool,
        thickness: f32,
        depth_offset: f32,
        warnings: &mut Vec<String>,
    ) -> Result<Handle> {
        let object = expected(self, ob, "Object")?;
        let name = object.id_name().to_owned();
        let source = self
            .ptr(ob, "data")?
            .ok_or_else(|| ShimError::missing("object data"))?;
        match self.value(source)?.ty() {
            "Curves" => {
                let source_id = self.value(source)?.id_name().to_owned();
                let slots = self.material_slots(source)?;
                let gp = self.create(Kind::GreasePencil, &source_id)?;
                let layer = self.gp_add_node(gp, "Converted Layer", false, None, true)?;
                let f = self.frame();
                self.gp_edit_frame(layer, "new", f, 0, false)?;
                let d = self.gp_frame_drawing(layer, f)?.unwrap();
                self.edit(|e| {
                    let src = e.value(source.key)?;
                    let offsets = gp::offsets(src)
                        .ok_or_else(|| ShimError::range("invalid source Curves"))?;
                    write_offsets(e, d.key, &offsets)?;
                    attrs::copy(e, src, d.key, gp::GEOMETRY)?;
                    if let Some(raw) = src.data("geometry.custom_knots").filter(|p| !p.is_empty()) {
                        let knots = e.raw(d.key.owner, raw)?;
                        e.ptr(d.key, "geometry.custom_knots", knots.old)?;
                    }
                    let groups = super::grease_pencil_weights::names(src, false);
                    if !groups.is_empty() {
                        let n = *offsets.last().unwrap();
                        let weights =
                            super::grease_pencil_weights::read(src, false, n, groups.len());
                        super::grease_pencil_weights::store(e, d.key, false, &groups, &weights)?;
                    }
                    Ok(())
                })?;
                if slots.is_empty() {
                    self.gp_conversion_material(
                        gp,
                        "Empty Material",
                        [0., 0., 0., 1.],
                        [0., 0., 0., 1.],
                    )?;
                }
                for m in slots {
                    let (label, rgba) = m.and_then(|handle| self.value(handle).ok()).map_or_else(
                        || ("Empty Material".into(), [0., 0., 0., 1.]),
                        |v| {
                            (
                                v.id_name().to_owned(),
                                [v.float("r"), v.float("g"), v.float("b"), v.float("a")],
                            )
                        },
                    );
                    self.gp_conversion_material(gp, &label, rgba, rgba)?;
                }
                Ok(gp)
            }
            "Mesh" => {
                let name = self.value(source)?.id_name().to_owned();
                let mesh = self
                    .object_polygon_mesh(ob, true, warnings)?
                    .ok_or_else(|| ShimError::missing("evaluated mesh"))?;
                let materials = self.object_conversion_materials(ob)?;
                let id = self.create(Kind::GreasePencil, &name)?;
                self.gp_set(id, "stroke_depth_order", &json!("3D"))?;
                self.gp_conversion_material(id, "Stroke", [0., 0., 0., 1.], [0.; 4])?;
                let mut slots = HashMap::new();
                let f = self.frame();
                if faces && mesh.face_offsets.len() > 1 {
                    let mut positions = Vec::with_capacity(mesh.corner_verts.len());
                    let mut indices = Vec::with_capacity(mesh.face_offsets.len() - 1);
                    for (i, w) in mesh.face_offsets.windows(2).enumerate() {
                        let j = mesh.material_indices.get(i).copied().unwrap_or(0) as usize;
                        let n = if let Some(n) = slots.get(&j) {
                            *n
                        } else {
                            let (label, rgba) = materials
                                .get(j)
                                .and_then(|m| *m)
                                .and_then(|m| self.value(m).ok())
                                .map_or_else(
                                    || ("Fill".into(), [0.8, 0.8, 0.8, 1.]),
                                    |v| {
                                        (
                                            v.id_name().to_owned(),
                                            [
                                                v.float("r"),
                                                v.float("g"),
                                                v.float("b"),
                                                v.float("a"),
                                            ],
                                        )
                                    },
                                );
                            let n = slots.len() + 1;
                            self.gp_conversion_material(id, &label, [0.; 4], rgba)?;
                            slots.insert(j, n);
                            n
                        };
                        indices.push(n);
                        positions.extend(
                            mesh.corner_verts[w[0] as usize..w[1] as usize]
                                .iter()
                                .map(|&p| mesh.positions[p as usize]),
                        );
                    }
                    let l = self.gp_add_node(id, "Fills", false, None, false)?;
                    self.gp_edit_frame(l, "new", f, 0, false)?;
                    let d = self.gp_frame_drawing(l, f)?.unwrap();
                    let n = indices.len();
                    let cols = json!({"position":["FLOAT_VECTOR","POINT",positions],"curve_type":["INT8","CURVE",vec![1;n]],"cyclic":["BOOLEAN","CURVE",vec![true;n]], "material_index":["INT","CURVE",indices],"hide_stroke":["BOOLEAN","CURVE",vec![true;n]],"fill_id":["INT","CURVE",(1..=n).collect::<Vec<_>>() ]});
                    let offsets: Vec<_> = mesh.face_offsets.iter().map(|&i| i as usize).collect();
                    self.gp_define_drawing(d, &offsets, cols.as_object().unwrap(), 1.)?;
                    let points = mesh
                        .corner_verts
                        .iter()
                        .map(|&i| i as usize)
                        .collect::<Vec<_>>();
                    let faces = (0..n).collect::<Vec<_>>();
                    self.edit(|e| {
                        import_mesh_data(
                            e,
                            d.key,
                            &mesh,
                            e.value(source.key)?,
                            &points,
                            Some(&faces),
                            warnings,
                            &name,
                        )
                    })?;
                }
                let lines = mesh_edges(&mesh.positions, &mesh.edges);
                let mut normal = vec![Vec3::ZERO; mesh.positions.len()];
                if depth_offset > 0. {
                    for w in mesh.face_offsets.windows(2) {
                        let corners = &mesh.corner_verts[w[0] as usize..w[1] as usize];
                        if corners.len() < 3 {
                            continue;
                        }
                        let at = |i: usize| {
                            Vec3::from_array(mesh.positions[corners[i % corners.len()] as usize])
                        };
                        let n = (0..corners.len())
                            .fold(Vec3::ZERO, |n, i| n + at(i).cross(at(i + 1)))
                            .normalize_or_zero();
                        for i in 0..corners.len() {
                            let a = (at((i + corners.len() - 1) % corners.len()) - at(i))
                                .normalize_or_zero();
                            let b = (at(i + 1) - at(i)).normalize_or_zero();
                            normal[corners[i] as usize] += n * a.dot(b).clamp(-1., 1.).acos();
                        }
                    }
                }
                let mut offsets = vec![0];
                let mut positions = Vec::new();
                let mut looped = Vec::new();
                let mut points = Vec::new();
                for (indices, cyclic) in lines {
                    points.extend_from_slice(&indices);
                    positions.extend(indices.into_iter().map(|i| {
                        (Vec3::from_array(mesh.positions[i])
                            + normal[i].normalize_or_zero() * depth_offset)
                            .to_array()
                    }));
                    offsets.push(positions.len());
                    looped.push(cyclic);
                }
                let cols = json!({"position":["FLOAT_VECTOR","POINT",positions],"radius":["FLOAT","POINT",vec![thickness/4000.;positions.len()]],"curve_type":["INT8","CURVE",vec![1;looped.len()]],"cyclic":["BOOLEAN","CURVE",looped]});
                let l = self.gp_add_node(id, "Lines", false, None, true)?;
                self.gp_edit_frame(l, "new", f, 0, false)?;
                let d = self.gp_frame_drawing(l, f)?.unwrap();
                self.gp_define_drawing(d, &offsets, cols.as_object().unwrap(), 1.)?;
                self.edit(|e| {
                    import_mesh_data(
                        e,
                        d.key,
                        &mesh,
                        e.value(source.key)?,
                        &points,
                        None,
                        warnings,
                        &name,
                    )
                })?;
                Ok(id)
            }
            other => Err(ShimError::unsupported(format!(
                "{name}: Grease Pencil conversion from {other}"
            ))),
        }
    }
    fn gp_conversion_material(
        &mut self,
        id: Handle,
        label: &str,
        stroke: [f32; 4],
        fill: [f32; 4],
    ) -> Result<()> {
        let m = self.create(Kind::Material, label)?;
        self.gp_material_init(m)?;
        let style = self.gp_ptr_get(m, "grease_pencil")?.unwrap();
        self.gp_set(style, "color", &json!(stroke))?;
        self.gp_set(style, "fill_color", &json!(fill))?;
        self.gp_edit_material(id, "append", Some(m), 0)
    }
    pub fn gp_convert_to(
        &mut self,
        ob: Handle,
        target: &str,
        warnings: &mut Vec<String>,
    ) -> Result<Handle> {
        let obv = expected(self, ob, "Object")?;
        let name = obv.id_name().to_owned();
        let old = obv.old();
        let (snapshot, side) = self.preview_snapshot_and_sidecar();
        let mesh = target == "MESH";
        let drawings = evaluated_drawing(self, &side, &snapshot, old, mesh, warnings)
            .ok_or_else(|| ShimError::range("invalid evaluated Grease Pencil drawing"))?;
        if let Some(object) = side.blend().get(old) {
            crate::dom::render::grease_pencil::warnings_raw(object, self.frame(), warnings);
        }
        let mut declared = BTreeMap::new();
        let mut count = 0;
        let mut npoints = 0;
        let mut groups = Vec::new();
        for d in &drawings {
            if d.curves.is_empty() {
                continue;
            }
            count += d.curves.len();
            npoints += d.curves.iter().map(|s| s.count()).sum::<usize>();
            if npoints > gp::MAX_POINTS || count > gp::MAX_RECORDS {
                return Err(ShimError::range("combined Grease Pencil drawing size"));
            }
            for g in d.groups.iter().map(String::as_str) {
                if !groups.contains(&g) {
                    groups.push(g);
                }
            }
            for a in gp::attributes(d.source, gp::GEOMETRY) {
                if a.kind.size().is_none() {
                    return Err(ShimError::unsupported(format!(
                        "Object '{name}': cannot convert Grease Pencil {} attribute '{}'",
                        a.kind.name(),
                        a.name
                    )));
                }
                if let Some(old) = declared.insert(a.name, (a.kind, a.domain))
                    && old != (a.kind, a.domain)
                {
                    return Err(ShimError::unsupported(format!(
                        "inconsistent Grease Pencil attribute '{}' across layers",
                        a.name
                    )));
                }
            }
        }
        for s in drawings.iter().flat_map(|d| &d.curves) {
            for (name, kind) in s.derived_attributes() {
                declared.entry(name).or_insert(kind);
            }
        }
        declared.insert("position", (gp::AttrType(7), 0));
        if !mesh {
            declared.insert("curve_type", (gp::AttrType(1), 4));
            declared.insert("cyclic", (gp::AttrType(0), 4));
        }
        let mut offsets = Vec::with_capacity(count + 1);
        offsets.push(0);
        let mut geo = MeshGeometry {
            positions: Vec::new(),
            face_offsets: vec![0],
            ..Default::default()
        };
        if mesh {
            geo.positions.reserve_exact(npoints);
        }
        let mut weights = if groups.is_empty() {
            Vec::new()
        } else {
            Vec::with_capacity(npoints)
        };
        for d in &drawings {
            let group_map = d
                .groups
                .iter()
                .map(|g| groups.iter().position(|&x| x == g).unwrap_or(0))
                .collect::<Vec<_>>();
            for s in &d.curves {
                let start = *offsets.last().unwrap();
                let end = start + s.count();
                offsets.push(end);
                if mesh {
                    for j in start + 1..end {
                        geo.edges.push([(j - 1) as i32, j as i32]);
                    }
                    if s.cyclic() && s.count() > 2 {
                        geo.edges.push([(end - 1) as i32, start as i32]);
                    }
                }
                if mesh || !groups.is_empty() {
                    for (p, w) in s.vertices() {
                        if mesh {
                            geo.positions.push(p);
                        }
                        if !groups.is_empty() {
                            weights.push(
                                w.iter()
                                    .filter_map(|&(g, w)| {
                                        group_map.get(g).map(|&i| (i, w.clamp(0., 1.)))
                                    })
                                    .collect::<Vec<_>>(),
                            );
                        }
                    }
                }
            }
        }
        let id = self.create(if mesh { Kind::Mesh } else { Kind::Curves }, &name)?;
        if mesh {
            self.mesh_replace(id, &geo)?;
        }
        let storage = if mesh {
            "attribute_storage"
        } else {
            gp::GEOMETRY
        };
        self.edit(|e| {
            if !mesh {
                write_offsets(e, id.key, &offsets)?;
                let mut knots = Vec::new();
                for d in &drawings {
                    for s in &d.curves {
                        s.write_knots(d.source, &mut knots);
                    }
                }
                if !knots.is_empty() {
                    let raw = e.raw(id.key.owner, &knots)?;
                    e.ptr(id.key, "geometry.custom_knots", raw.old)?;
                }
            }
            for (label, (kind, domain)) in declared {
                if mesh
                    && matches!(
                        label,
                        "position"
                            | "curve_type"
                            | "cyclic"
                            | "nurbs_order"
                            | "knots_mode"
                            | "nurbs_weight"
                            | "resolution"
                            | "handle_left"
                            | "handle_right"
                            | "handle_type_left"
                            | "handle_type_right"
                            | "tilt"
                            | "radius"
                            | "custom_normal"
                            | "material_index"
                            | ".edge_verts"
                            | ".corner_vert"
                            | ".corner_edge"
                    )
                {
                    continue;
                }
                let n = if mesh || domain == 0 { npoints } else { count };
                let width = kind.size().unwrap();
                let capacity = n
                    .checked_mul(width)
                    .filter(|&n| n <= 128 << 20)
                    .ok_or_else(|| {
                        ShimError::range("Grease Pencil conversion attribute exceeds budget")
                    })?;
                let mut bytes = Vec::with_capacity(capacity);
                for d in &drawings {
                    let a = gp::attr(d.source, gp::GEOMETRY, label);
                    for s in &d.curves {
                        if mesh && domain == 4 {
                            let mut value = Vec::with_capacity(width);
                            s.write_attr(a, label, kind, domain, &mut value)
                                .ok_or_else(|| ShimError::range("invalid stroke attribute"))?;
                            for _ in 0..s.count() {
                                bytes.extend_from_slice(&value);
                            }
                        } else {
                            s.write_attr(a, label, kind, domain, &mut bytes)
                                .ok_or_else(|| ShimError::range("invalid stroke attribute"))?;
                        }
                    }
                }
                attrs::store(
                    e,
                    id.key,
                    storage,
                    label,
                    kind,
                    if mesh { 0 } else { domain },
                    n,
                    &bytes,
                )?;
            }
            if !groups.is_empty() {
                super::grease_pencil_weights::store(e, id.key, mesh, &groups, &weights)?;
            }
            Ok(())
        })?;
        Ok(id)
    }
}
