//! Field inputs that read the topology of the geometry being evaluated:
//! the corner, edge and face relations, neighbor counts and nearest points.

use super::*;

pub(super) type QueryOp = Rc<dyn Fn(&mut FieldEval<'_>, &[Rc<Data>]) -> Result<Data>>;

/// A field computed from the geometry and domain it is evaluated on.
fn query(
    kind: Kind,
    args: Vec<Rc<Field>>,
    op: impl Fn(&mut FieldEval<'_>, &[Rc<Data>]) -> Result<Data> + 'static,
) -> Value {
    Value::Field(Rc::new(Field::Query { kind, args, op: Rc::new(op) }))
}

/// Values defined on `native`, adapted to the evaluated domain.
fn from_domain(eval: &mut FieldEval<'_>, data: Data, native: Domain) -> Result<Data> {
    if eval.domain == native {
        return Ok(data);
    }
    for work in eval.geo.adapt_work(native, eval.domain) {
        eval.hold(work)?;
    }
    eval.geo.adapt(&data, native, eval.domain)
}

fn on_domain(eval: &mut FieldEval<'_>, domain: Domain, field: &Rc<Field>) -> Result<Rc<Data>> {
    let mut other = FieldEval::new(eval.geo, domain, eval.budget);
    other.eval(field)
}

fn is_mesh(geo: &Geo) -> bool {
    !geo.cloud && geo.curves.is_none() && !geo.instance_proxy
}

/// Items of each group, in item order.
fn grouped(groups: usize, items: impl Iterator<Item = (usize, usize)> + Clone) -> (Vec<usize>, Vec<usize>) {
    let mut offsets = vec![0usize; groups + 1];
    for (group, _) in items.clone() {
        offsets[group + 1] += 1;
    }
    for i in 0..groups {
        offsets[i + 1] += offsets[i];
    }
    let mut at = offsets.clone();
    let mut members = vec![0usize; offsets[groups]];
    for (group, item) in items {
        members[at[group]] = item;
        at[group] += 1;
    }
    (offsets, members)
}

fn face_of_corners(geo: &Geo) -> Vec<usize> {
    let mut faces = vec![0; geo.corner_verts.len()];
    for face in 0..geo.face_count() {
        faces[geo.face(face)].fill(face);
    }
    faces
}

/// The domain whose elements are grouped, and the domain of the grouped items.
#[derive(Clone, Copy)]
enum Relation {
    CornersOfFace,
    CornersOfVertex,
    CornersOfEdge,
    EdgesOfVertex,
}

fn relation(geo: &Geo, relation: Relation) -> (Vec<usize>, Vec<usize>) {
    let corners = geo.corner_verts.len();
    match relation {
        Relation::CornersOfFace => (
            (0..=geo.face_count()).map(|f| if f < geo.face_count() { geo.face(f).start } else { corners }).collect(),
            (0..corners).collect(),
        ),
        Relation::CornersOfVertex => grouped(geo.positions.len(),
            (0..corners).map(|c| (geo.corner_verts[c] as usize, c))),
        Relation::CornersOfEdge => grouped(geo.edges.len(), (0..corners).map(|c| (geo.corner_edges[c] as usize, c))),
        Relation::EdgesOfVertex => grouped(geo.positions.len(),
            (0..geo.edges.len() * 2).map(|i| (geo.edges[i / 2][i % 2] as usize, i / 2))),
    }
}

fn integers(data: &Data) -> Result<&[i32]> {
    gn_math::ints(data)
}

/// The point nearest to `positions[skip]` among the points of `tree`.
fn nearest_other(nodes: &[PointTreeNode], at: u32, query: [f32; 3], skip: i32, best: &mut (f32, i32)) {
    if at == u32::MAX {
        return;
    }
    let node = &nodes[at as usize];
    let d = mesh_nodes::sub(query, node.point);
    let distance = mesh_nodes::dot(d, d);
    if node.index != skip && (distance < best.0 || distance == best.0 && node.index < best.1) {
        *best = (distance, node.index);
    }
    let diff = query[node.axis as usize] - node.point[node.axis as usize];
    let (first, second) = if diff <= 0.0 { (node.left, node.right) } else { (node.right, node.left) };
    nearest_other(nodes, first, query, skip, best);
    if diff * diff <= best.0 {
        nearest_other(nodes, second, query, skip, best);
    }
}

/// The next vertex and distance along every path towards the selected endpoints.
fn shortest_paths(geo: &Geo, end: &[bool], weights: &[f32], budget: &mut usize) -> Result<(Vec<i32>, Vec<f32>)> {
    use std::{cmp::Reverse, collections::BinaryHeap};
    let n = geo.positions.len();
    let mut next: Vec<_> = (0..n as i32).collect();
    if !end.contains(&true) { return Ok((next, vec![0.0; n])); }
    charge(budget, n.saturating_add(geo.edges.len().saturating_mul(2)))?;
    let (offsets, edges) = relation(geo, Relation::EdgesOfVertex);
    let mut costs = vec![f32::MAX; n];
    let mut queue = BinaryHeap::new();
    for (vertex, &selected) in end.iter().enumerate() {
        if selected { costs[vertex] = 0.0; queue.push(Reverse((0u32, vertex))); }
    }
    // All costs are nonnegative and finite; their bit order is numeric order.
    while let Some(Reverse((bits, vertex))) = queue.pop() {
        let cost = f32::from_bits(bits);
        if costs[vertex] != cost { continue; }
        for &edge in &edges[offsets[vertex]..offsets[vertex + 1]] {
            let [a, b] = geo.edges[edge].map(|v| v as usize);
            let other = if a == vertex { b } else { a };
            let candidate = cost + weights[edge].max(0.0);
            if candidate < costs[other] {
                costs[other] = candidate;
                next[other] = vertex as i32;
                queue.push(Reverse((candidate.to_bits(), other)));
            }
        }
    }
    costs.iter_mut().filter(|value| **value == f32::MAX).for_each(|value| *value = 0.0);
    Ok((next, costs))
}

fn follow(start: usize, next: &[i32], seen: &mut [bool], mut visit: impl FnMut(usize) -> Result<()>) -> Result<()> {
    let mut point = start;
    while point < seen.len() && !seen[point] {
        seen[point] = true;
        visit(point)?;
        point = next[point] as usize;
    }
    Ok(())
}

impl Interp<'_, '_> {
    pub(super) fn camera_info_node(&mut self, frame: &Rc<Frame>, index: usize, out: &Socket) -> Result<Value> {
        use ba_blend::scene::SensorFit;
        use glam::Vec4;
        let socket = find_input(&frame.tree.nodes[index], &["Camera"])?;
        let Value::Object(object) = self.input(frame, index, socket)? else { return default_value(out); };
        let Some(camera) = self.file.get(object).filter(|raw| raw.int("type") == 11)
            .and_then(|raw| self.file.camera(raw.ptr("data"))) else { return default_value(out); };
        let ortho = camera.is_ortho();
        let focal = camera.lens.max(1e-9);
        let scale = camera.ortho_scale.max(1e-9);
        let near = camera.clip_start;
        let far = camera.clip_end.max(near + 1e-3);
        let fit = |width: f32, height: f32| {
            camera.sensor_fit == SensorFit::Horizontal || camera.sensor_fit == SensorFit::Auto && width >= height
        };
        let sensor = if camera.sensor_fit == SensorFit::Vertical { camera.sensor_y } else { camera.sensor_x };
        Ok(match out.identifier.as_str() {
            "Focal Length" => literal(Scalar::Float(focal)),
            "Clip Start" => literal(Scalar::Float(near)),
            "Clip End" => literal(Scalar::Float(far)),
            "Orthographic Scale" => literal(Scalar::Float(scale)),
            "Is Orthographic" => literal(Scalar::Bool(ortho)),
            "Focus Distance" => {
                let distance = if let Some(target) = camera.focus_object {
                    let mut focus = self.world(target)?;
                    if let Some(pose) = self.context.and_then(|ctx| ctx.poses.get(&target))
                        && let Some(&(bone, _)) = pose.bones.get(&camera.focus_subtarget)
                    {
                        focus *= bone;
                    }
                    let cam = self.world(object)?;
                    (focus.w_axis - cam.w_axis).truncate().dot(cam.z_axis.truncate().normalize_or_zero()).abs()
                } else { camera.focus_distance };
                literal(Scalar::Float(distance.max(1e-5)))
            }
            name => {
                let scene = scene_record(self.file)?;
                let width = scene.int("r.xsch");
                let height = scene.int("r.ysch");
                let [aspect_x, aspect_y] = [scene.float("r.xasp"), scene.float("r.yasp")];
                if name == "Projection Matrix" {
                    let horizontal = fit(width as f32 * aspect_x, height as f32 * aspect_y);
                    let aspect = (width as f32 * aspect_x) / (height as f32 * aspect_y);
                    let span = if ortho { scale } else { sensor * near / focal };
                    let (w, h) = if horizontal { (span, span / aspect) } else { (span * aspect, span) };
                    let x = 2.0 * camera.shift_x * span / w;
                    let y = 2.0 * camera.shift_y * span / h;
                    let z = -(far + near) / (far - near);
                    if ortho {
                        Value::Matrix(Mat4::from_cols(Vec4::X * (2.0 / w), Vec4::Y * (2.0 / h),
                            Vec4::Z * (-2.0 / (far - near)), Vec4::new(-x, -y, z, 1.0)))
                    } else {
                        Value::Matrix(Mat4::from_cols(Vec4::X * (2.0 * near / w), Vec4::Y * (2.0 * near / h),
                            Vec4::new(x, y, z, -1.0), Vec4::new(0.0, 0.0, -2.0 * far * near / (far - near), 0.0)))
                    }
                } else {
                    let scale = scene.int("r.size");
                    let width = ((width * scale) / 100) as f32 * aspect_x;
                    let height = ((height * scale) / 100) as f32 * aspect_y;
                    let aspect = width / height;
                    let v = if name == "Sensor" {
                        if fit(width, height) { [sensor, sensor / aspect, 0.0] } else { [sensor * aspect, sensor, 0.0] }
                    } else if fit(width, height) { [camera.shift_x, camera.shift_y * aspect, 0.0] }
                        else { [camera.shift_x / aspect, camera.shift_y, 0.0] };
                    literal(Scalar::Vector(v))
                }
            }
        })
    }

    pub(super) fn bone_info_node(&mut self, frame: &Rc<Frame>, index: usize, out: &Socket) -> Result<Value> {
        let node = &frame.tree.nodes[index];
        let Value::Object(object) = self.input(frame, index, find_input(node, &["Armature"])?)? else { return default_value(out); };
        if !self.file.get(object).is_some_and(|raw| raw.int("type") == 25) {
            return default_value(out);
        }
        let Value::Text(bone) = self.input(frame, index, find_input(node, &["Bone Name"])?)? else { return default_value(out); };
        if bone.is_empty() { return default_value(out); }
        let space = if node.custom1 == 1 {
            self.world(self.self_object)?.inverse() * self.world(object)?
        } else { Mat4::IDENTITY };
        let file = self.file;
        let dir = self.context.and_then(|ctx| ctx.simzone_dir).unwrap_or_else(|| std::path::Path::new("."));
        let pose = self.node_poses.entry(object).or_insert_with(|| {
            let objects: Vec<_> = file.objects().collect();
            let at = saved_frame(file).ok()?;
            crate::blend_bridge::rigs::node_pose(file, dir, &objects, at, object)
        });
        let Some(pose) = pose else { return default_value(out); };
        let Some(&(matrix, length)) = pose.bones.get(&bone) else { return default_value(out); };
        let channel = &pose.node_channels[&bone];
        let rest = pose.rest[&bone];
        Ok(match out.identifier.as_str() {
            "Pose" => Value::Matrix(space * matrix),
            "Rest Pose" => Value::Matrix(space * rest),
            "Local Pose" => {
                let parent = channel.parent.as_ref();
                let parent_rest = parent.map_or(Mat4::IDENTITY, |name| pose.rest[name]);
                let parent_pose = parent.map_or(Mat4::IDENTITY, |name| pose.bones[name].0);
                Value::Matrix((space * rest).inverse() * parent_rest * parent_pose.inverse() * space * matrix)
            }
            "Transform Pose" => {
                let mut transform = channel.transform;
                if channel.connected { transform.location = Vec3::ZERO; }
                Value::Matrix(transform.matrix()?)
            }
            "Rest Length" => literal(Scalar::Float(length)),
            "Envelope Distance" => literal(Scalar::Float(channel.envelope[0])),
            "Radius Head" => literal(Scalar::Float(channel.envelope[1])),
            "Radius Tail" => literal(Scalar::Float(channel.envelope[2])),
            "Exists" => literal(Scalar::Bool(true)),
            _ => return default_value(out),
        })
    }

    pub(super) fn edge_paths_to_curves(&mut self, frame: &Rc<Frame>, index: usize) -> Result<Value> {
        let Some(geo) = self.geo(frame, index, &["Mesh"])? else { return Ok(Value::Geo(None)); };
        let start = self.field(frame, index, &["Start Vertices"])?;
        let next = self.field(frame, index, &["Next Vertex Index"])?;
        let mut cache = HashMap::new();
        self.paths_tree(&geo, &start, &next, &mut cache, 0).map(Value::Geo)
    }

    fn paths_tree(
        &mut self, input: &Rc<Geo>, start: &Rc<Field>, next: &Rc<Field>,
        cache: &mut HashMap<*const Geo, Option<Rc<Geo>>>, depth: usize,
    ) -> Result<Option<Rc<Geo>>> {
        ensure!(depth < 64, "edge path instance nesting limit");
        let key = Rc::as_ptr(input);
        if let Some(result) = cache.get(&key) { return Ok(result.clone()); }
        let mut result = None;
        if is_mesh(input) && !input.positions.is_empty() {
            let mut eval = FieldEval::shared(input, Domain::Point, self.remaining, &mut self.normals);
            let start = eval.bools(start)?;
            let next = eval.eval(next)?;
            drop(eval);
            let next = integers(&next)?;
            let mut seen = vec![false; next.len()];
            let mut vertices = Vec::new();
            let mut curves = mesh_nodes::CurveLayout::default();
            for (first, &selected) in start.iter().enumerate() {
                if !selected || next[first] as usize == first || next[first] as usize >= next.len() { continue; }
                let start = vertices.len();
                follow(first, next, &mut seen, |vertex| {
                    charge(self.remaining, 1)?;
                    vertices.push(vertex);
                    Ok(())
                })?;
                for &vertex in &vertices[start..] { seen[vertex] = false; }
                curves.ends.push(vertices.len());
                curves.cyclic.push(false);
            }
            if !vertices.is_empty() {
                result = Some(gn_curves::curves_from_vertices(input, curves, &vertices)?);
            }
        }
        for part in &input.components {
            if let Some(part) = self.paths_tree(part, start, next, cache, depth + 1)? {
                match &mut result {
                    Some(result) => result.components.push(part),
                    None => result = Some(Rc::unwrap_or_clone(part)),
                }
            }
        }
        if let Some(instances) = &input.instances {
            charge(self.remaining, instances.handles.len())?;
            let mut instances = instances.clone();
            for reference in &mut instances.references {
                if let Some(input) = reference { *reference = self.paths_tree(input, start, next, cache, depth + 1)?; }
            }
            result.get_or_insert_with(Geo::default).instances = Some(instances);
        }
        let result = result.map(Rc::new);
        cache.insert(key, result.clone());
        Ok(result)
    }

    #[inline(never)]
    pub(super) fn query_node(&mut self, frame: &Rc<Frame>, index: usize, out: &Socket) -> Result<Value> {
        let tree = frame.tree.clone();
        let node = &tree.nodes[index];
        let id = out.identifier.as_str();
        match node.idname.as_str() {
            "GeometryNodeOffsetPointInCurve" => {
                let point = self.field_or(frame, index, "Point Index", Field::Index)?;
                let offset = self.field(frame, index, &["Offset"])?;
                let valid = id == "Is Valid Offset";
                let kind = if valid { Kind::Bool } else { Kind::Int };
                Ok(query(kind, vec![point, offset], move |eval, args| {
                    let Some(curves) = &eval.geo.curves else { return Ok(Data::zeros(kind, eval.len())); };
                    let n = eval.geo.positions.len() as i64;
                    if n == 0 { return Ok(Data::zeros(kind, eval.len())); }
                    let (point, offset) = (integers(&args[0])?, integers(&args[1])?);
                    let range = |i: i64| {
                        let curve = curves.ends.partition_point(|&end| end <= i as usize);
                        let start = curve.checked_sub(1).map_or(0, |i| curves.ends[i]) as i64;
                        (start..curves.ends[curve] as i64, curves.cyclic[curve])
                    };
                    Ok(if valid {
                        Data::Bool(point.iter().zip(offset).map(|(&i, &offset)| {
                            let i = i64::from(i);
                            if !(0..n).contains(&i) { return false; }
                            let (range, cyclic) = range(i);
                            cyclic || range.contains(&(i + i64::from(offset)))
                        }).collect())
                    } else {
                        Data::Int(point.iter().zip(offset).map(|(&i, &offset)| {
                            let i = i64::from(i).clamp(0, n - 1);
                            let (range, cyclic) = range(i);
                            let shifted = i + i64::from(offset);
                            if cyclic { (range.start + (shifted - range.start).rem_euclid(range.end - range.start)) as i32 }
                            else { shifted.clamp(0, n - 1) as i32 }
                        }).collect())
                    })
                }))
            }
            "GeometryNodeInputShortestEdgePaths" => {
                let end = self.field(frame, index, &["End Vertex"])?;
                let cost = self.field(frame, index, &["Edge Cost"])?;
                let index = id == "Next Vertex Index";
                let kind = if index { Kind::Int } else { Kind::Float };
                Ok(query(kind, Vec::new(), move |eval, _| {
                    if !is_mesh(eval.geo) { return Ok(Data::zeros(kind, eval.len())); }
                    let Data::Bool(end) = &*on_domain(eval, Domain::Point, &end)? else { bail!("invalid end vertices"); };
                    let cost = on_domain(eval, Domain::Edge, &cost)?;
                    let (next, costs) = shortest_paths(eval.geo, end, floats(&cost)?, eval.budget)?;
                    let values = if index { Data::Int(next) } else { Data::Float(costs) };
                    from_domain(eval, values, Domain::Point)
                }))
            }
            "GeometryNodeEdgePathsToSelection" => {
                let start = self.field(frame, index, &["Start Vertices"])?;
                let next = self.field(frame, index, &["Next Vertex Index"])?;
                Ok(query(Kind::Bool, Vec::new(), move |eval, _| {
                    if !is_mesh(eval.geo) { return Ok(Data::Bool(vec![false; eval.len()])); }
                    let Data::Bool(start) = &*on_domain(eval, Domain::Point, &start)? else { bail!("invalid start vertices"); };
                    let next = on_domain(eval, Domain::Point, &next)?;
                    let next = integers(&next)?;
                    let mut seen = vec![false; next.len()];
                    for (i, &start) in start.iter().enumerate() {
                        if start { follow(i, next, &mut seen, |_| Ok(()))?; }
                    }
                    let selected = eval.geo.edges.iter().map(|&[a, b]| {
                        seen[a as usize] && seen[b as usize] && (next[a as usize] == b || next[b as usize] == a)
                    }).collect();
                    from_domain(eval, Data::Bool(selected), Domain::Edge)
                }))
            }
            "GeometryNodeCornersOfFace" | "GeometryNodeCornersOfVertex" | "GeometryNodeCornersOfEdge"
            | "GeometryNodeEdgesOfVertex" => {
                let (kind, element, item, of) = match node.idname.as_str() {
                    "GeometryNodeCornersOfFace" => (Relation::CornersOfFace, "Face Index", Domain::Corner, Domain::Face),
                    "GeometryNodeCornersOfVertex" => (Relation::CornersOfVertex, "Vertex Index", Domain::Corner, Domain::Point),
                    "GeometryNodeCornersOfEdge" => (Relation::CornersOfEdge, "Edge Index", Domain::Corner, Domain::Edge),
                    _ => (Relation::EdgesOfVertex, "Vertex Index", Domain::Edge, Domain::Point),
                };
                let total = id == "Total";
                // An unlinked element index is the evaluated element itself.
                let element = convert(self.field_or(frame, index, element, Field::Index)?, Kind::Int);
                if total {
                    // The count is defined on the grouped domain.
                    return Ok(query(Kind::Int, vec![element], move |eval, args| {
                        let geo = eval.geo;
                        let count = eval.len();
                        if !is_mesh(geo) {
                            return Ok(Data::Int(vec![0; count]));
                        }
                        let (offsets, _) = relation(geo, kind);
                        Ok(Data::Int(integers(&args[0])?.iter().map(|&i| {
                            usize::try_from(i).ok().filter(|&i| i < geo.domain_size(of))
                                .map_or(0, |i| (offsets[i + 1] - offsets[i]) as i32)
                        }).collect()))
                    }));
                }
                let weights = convert(self.field(frame, index, &["Weights"])?, Kind::Float);
                let sort = convert(self.field(frame, index, &["Sort Index"])?, Kind::Int);
                Ok(query(Kind::Int, vec![element, sort], move |eval, args| {
                    let geo = eval.geo;
                    let count = eval.len();
                    if !is_mesh(geo) || geo.domain_size(item) == 0 {
                        return Ok(Data::Int(vec![0; count]));
                    }
                    let (offsets, mut members) = relation(geo, kind);
                    let weights = on_domain(eval, item, &weights)?;
                    let weights = floats(&weights)?;
                    for group in offsets.windows(2) {
                        members[group[0]..group[1]].sort_by(|&a, &b| {
                            weights[a].partial_cmp(&weights[b]).unwrap_or(std::cmp::Ordering::Equal)
                        });
                    }
                    let (elements, sort) = (integers(&args[0])?, integers(&args[1])?);
                    Ok(Data::Int((0..count).map(|row| {
                        let Some(i) = usize::try_from(elements[row]).ok().filter(|&i| i + 1 < offsets.len()) else { return 0 };
                        let group = &members[offsets[i]..offsets[i + 1]];
                        if group.is_empty() {
                            return 0;
                        }
                        group[i64::from(sort[row]).rem_euclid(group.len() as i64) as usize] as i32
                    }).collect()))
                }))
            }
            "GeometryNodeEdgesOfCorner" | "GeometryNodeFaceOfCorner" | "GeometryNodeVertexOfCorner"
            | "GeometryNodeOffsetCornerInFace" => {
                let corner = convert(self.field_or(frame, index, "Corner Index", Field::Index)?, Kind::Int);
                let offset = if node.idname == "GeometryNodeOffsetCornerInFace" {
                    convert(self.field(frame, index, &["Offset"])?, Kind::Int)
                } else { Rc::new(Field::Const(Scalar::Int(0))) };
                let relation = node.idname.clone();
                let output = id.to_owned();
                Ok(query(Kind::Int, vec![corner, offset], move |eval, args| {
                    let geo = eval.geo;
                    let count = eval.len();
                    if !is_mesh(geo) {
                        return Ok(Data::Int(vec![0; count]));
                    }
                    let faces = face_of_corners(geo);
                    let (corners, offsets) = (integers(&args[0])?, integers(&args[1])?);
                    Ok(Data::Int((0..count).map(|row| {
                        let Some(c) = usize::try_from(corners[row]).ok().filter(|&c| c < geo.corner_verts.len()) else { return 0 };
                        let range = geo.face(faces[c]);
                        let within = |shift: i64| {
                            range.start + (c as i64 - range.start as i64 + shift).rem_euclid(range.len() as i64) as usize
                        };
                        (match (relation.as_str(), output.as_str()) {
                            ("GeometryNodeEdgesOfCorner", "Next Edge Index") => geo.corner_edges[c] as usize,
                            ("GeometryNodeEdgesOfCorner", _) => geo.corner_edges[within(-1)] as usize,
                            ("GeometryNodeFaceOfCorner", "Face Index") => faces[c],
                            ("GeometryNodeFaceOfCorner", _) => c - range.start,
                            ("GeometryNodeVertexOfCorner", _) => geo.corner_verts[c] as usize,
                            _ => within(i64::from(offsets[row])),
                        }) as i32
                    }).collect()))
                }))
            }
            "GeometryNodeInputMeshEdgeVertices" => {
                let second = id.ends_with('2');
                let position = id.starts_with("Position");
                Ok(query(if position { Kind::Vector } else { Kind::Int }, Vec::new(), move |eval, _| {
                    let geo = eval.geo;
                    if !is_mesh(geo) {
                        let count = eval.len();
                        return Ok(Data::zeros(if position { Kind::Vector } else { Kind::Int }, count));
                    }
                    let vertex = |e: &[i32; 2]| e[usize::from(second)];
                    let data = if position {
                        Data::Vector(geo.edges.iter().map(|e| geo.positions[vertex(e) as usize]).collect())
                    } else {
                        Data::Int(geo.edges.iter().map(vertex).collect())
                    };
                    from_domain(eval, data, Domain::Edge)
                }))
            }
            "GeometryNodeInputMeshEdgeNeighbors" => Ok(query(Kind::Int, Vec::new(), |eval, _| {
                let geo = eval.geo;
                if !is_mesh(geo) {
                    return Ok(Data::Int(vec![0; eval.len()]));
                }
                let mut counts = vec![0; geo.edges.len()];
                for &e in &geo.corner_edges {
                    counts[e as usize] += 1;
                }
                from_domain(eval, Data::Int(counts), Domain::Edge)
            })),
            "GeometryNodeInputMeshFaceNeighbors" => {
                let faces = id == "Face Count";
                Ok(query(Kind::Int, Vec::new(), move |eval, _| {
                    let geo = eval.geo;
                    if !is_mesh(geo) {
                        return Ok(Data::Int(vec![0; eval.len()]));
                    }
                    let counts = if faces {
                        let of_corner = face_of_corners(geo);
                        let (offsets, corners) = relation(geo, Relation::CornersOfEdge);
                        let mut seen = vec![usize::MAX; geo.face_count()];
                        (0..geo.face_count()).map(|face| {
                            let mut unique = 0;
                            for c in geo.face(face) {
                                let e = geo.corner_edges[c] as usize;
                                for &other in &corners[offsets[e]..offsets[e + 1]] {
                                    let other = of_corner[other];
                                    if seen[other] != face {
                                        seen[other] = face;
                                        unique += 1;
                                    }
                                }
                            }
                            unique - 1
                        }).collect()
                    } else {
                        (0..geo.face_count()).map(|face| geo.face(face).len() as i32).collect()
                    };
                    from_domain(eval, Data::Int(counts), Domain::Face)
                }))
            }
            "GeometryNodeInputMeshVertexNeighbors" => {
                let faces = id == "Face Count";
                Ok(query(Kind::Int, Vec::new(), move |eval, _| {
                    let geo = eval.geo;
                    let mut counts = vec![0; eval.len()];
                    if is_mesh(geo) && eval.domain == Domain::Point {
                        if faces {
                            for &v in &geo.corner_verts {
                                counts[v as usize] += 1;
                            }
                        } else {
                            for v in geo.edges.iter().flatten() {
                                counts[*v as usize] += 1;
                            }
                        }
                    }
                    Ok(Data::Int(counts))
                }))
            }
            "GeometryNodeInputMeshFaceIsPlanar" => {
                let threshold = convert(self.field(frame, index, &["Threshold"])?, Kind::Float);
                Ok(query(Kind::Bool, Vec::new(), move |eval, _| {
                    let geo = eval.geo;
                    if !is_mesh(geo) {
                        return Ok(Data::Bool(vec![false; eval.len()]));
                    }
                    let thresholds = on_domain(eval, Domain::Face, &threshold)?;
                    let thresholds = floats(&thresholds)?;
                    let normals = on_domain(eval, Domain::Face, &Rc::new(Field::TrueNormal))?;
                    let normals = vectors(&normals)?;
                    let planar = (0..geo.face_count()).map(|face| {
                        let range = geo.face(face);
                        if range.len() <= 3 {
                            return true;
                        }
                        let (low, high) = range.fold((f32::MAX, -f32::MAX), |(low, high), c| {
                            let d = mesh_nodes::dot(normals[face], geo.positions[geo.corner_verts[c] as usize]);
                            (low.min(d), high.max(d))
                        });
                        high - low < thresholds[face] / 2.0
                    }).collect();
                    from_domain(eval, Data::Bool(planar), Domain::Face)
                }))
            }
            "GeometryNodeIndexOfNearest" => {
                let neighbor = id == "Has Neighbor";
                let position = self.field_or(frame, index, "Position", Field::Position)?;
                let group = convert(self.field(frame, index, &["Group ID"])?, Kind::Int);
                Ok(query(if neighbor { Kind::Bool } else { Kind::Int }, vec![position, group], move |_, args| {
                    let positions = vectors(&args[0])?;
                    let groups = integers(&args[1])?;
                    let mut members = HashMap::<i32, Vec<usize>>::new();
                    for (i, &group) in groups.iter().enumerate() {
                        members.entry(group).or_default().push(i);
                    }
                    if neighbor {
                        return Ok(Data::Bool(groups.iter().map(|g| members[g].len() > 1).collect()));
                    }
                    let mut nearest = vec![0i32; positions.len()];
                    for rows in members.values() {
                        let points: Vec<[f32; 3]> = rows.iter().map(|&i| positions[i]).collect();
                        let Some(tree) = PointTree::build(&points) else { continue };
                        for (local, &row) in rows.iter().enumerate() {
                            let mut best = (f32::INFINITY, i32::MAX);
                            nearest_other(&tree.nodes, tree.root, points[local], local as i32, &mut best);
                            nearest[row] = if best.1 == i32::MAX { 0 } else { rows[best.1 as usize] as i32 };
                        }
                    }
                    Ok(Data::Int(nearest))
                }))
            }
            "GeometryNodeMaterialSelection" => {
                let tree = frame.tree.clone();
                let material = match self.input(frame, index, find_input(&tree.nodes[index], &["Material"])?)? {
                    Value::Material(material) => material,
                    _ => bail!("expected a material input"),
                };
                Ok(query(Kind::Bool, Vec::new(), move |eval, _| {
                    let geo = eval.geo;
                    if !is_mesh(geo) {
                        return Ok(Data::Bool(vec![false; eval.len()]));
                    }
                    let indices = geo.attr("material_index");
                    let last = geo.materials.len().saturating_sub(1) as i32;
                    let selected = (0..geo.face_count()).map(|face| {
                        let slot = match indices.map(|a| &a.data) {
                            Some(Data::Int(v)) => v[face].clamp(0, last),
                            _ => 0,
                        };
                        geo.materials.get(slot as usize).copied().unwrap_or(0) == material
                    }).collect();
                    from_domain(eval, Data::Bool(selected), Domain::Face)
                }))
            }
            other => bail!("unsupported topology node {other}"),
        }
    }
}
