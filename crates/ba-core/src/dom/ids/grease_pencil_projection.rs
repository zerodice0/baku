use super::*;
use crate::dom::{
    geom::bvh::TriBvh,
    render::grease_pencil::{entity_matrix, record_transform},
};
use glam::{Mat3, Mat4, Quat, Vec2, Vec3};
use std::{
    collections::{BTreeMap, HashMap},
    f32::consts::{PI, TAU},
};

struct Geometry {
    curves: Vec<usize>,
    points: Vec<usize>,
    offsets: Vec<usize>,
    positions: Vec<Vec3>,
}
impl Geometry {
    fn new() -> Self {
        Self {
            curves: Vec::new(),
            points: Vec::new(),
            offsets: vec![0],
            positions: Vec::new(),
        }
    }
    fn curve(
        &mut self,
        source: usize,
        points: impl IntoIterator<Item = (usize, Vec3)>,
    ) -> Result<()> {
        for (i, p) in points {
            if self.points.len() >= gp::MAX_POINTS {
                return Err(ShimError::range("Grease Pencil output point budget"));
            }
            self.points.push(i);
            self.positions.push(p);
        }
        if self.points.len() == *self.offsets.last().unwrap() {
            return Ok(());
        }
        if self.curves.len() >= gp::MAX_RECORDS {
            return Err(ShimError::range("Grease Pencil output curve budget"));
        }
        self.curves.push(source);
        self.offsets.push(self.points.len());
        Ok(())
    }
    fn write(
        &self,
        e: &mut Edit<'_>,
        id: Key,
        source: Value<'_>,
        special: impl Fn(&str) -> bool,
    ) -> Result<()> {
        for a in gp::attributes(source, gp::GEOMETRY)
            .filter(|a| a.name != "position" && !special(a.name))
        {
            let map = if a.domain == 0 {
                &self.points
            } else if a.domain == 4 {
                &self.curves
            } else {
                continue;
            };
            let size = a.kind.size().filter(|&n| n > 0).ok_or_else(|| {
                ShimError::unsupported(format!("unsupported Grease Pencil attribute '{}'", a.name))
            })?;
            let mut bytes = Vec::with_capacity(map.len() * size);
            for &i in map {
                bytes.extend_from_slice(
                    a.element(i)
                        .ok_or_else(|| ShimError::range("truncated Grease Pencil attribute"))?,
                );
            }
            attrs::store(
                e,
                id,
                gp::GEOMETRY,
                a.name,
                a.kind,
                a.domain,
                map.len(),
                &bytes,
            )?;
        }
        let source_count = gp::counts(source)
            .ok_or_else(|| ShimError::range("Grease Pencil drawing size"))?
            .0;
        let groups = grease_pencil_weights::names(source, false);
        if !groups.is_empty() {
            let weights = grease_pencil_weights::read(source, false, source_count, groups.len());
            let new = self
                .points
                .iter()
                .map(|&p| weights[p].clone())
                .collect::<Vec<_>>();
            grease_pencil_weights::store(e, id, false, &groups, &new)?;
        }
        write_offsets(e, id, &self.offsets)?;
        attrs::store(
            e,
            id,
            gp::GEOMETRY,
            "position",
            AttrType(7),
            0,
            self.points.len(),
            &bytes_vec3(&self.positions),
        )
    }
}
fn bytes_vec3(values: &[Vec3]) -> Vec<u8> {
    values
        .iter()
        .flat_map(|p| p.to_array().into_iter().flat_map(f32::to_le_bytes))
        .collect()
}
fn pos(d: Value<'_>, p: usize) -> Vec3 {
    gp::attr(d, gp::GEOMETRY, "position")
        .and_then(|a| a.float::<3>(p))
        .map_or(Vec3::ZERO, Vec3::from_array)
}
fn selected(d: Value<'_>, c: usize, p: usize) -> bool {
    gp_point_selection(gp::attr(d, gp::GEOMETRY, ".selection"), c, p)
}
fn ci(d: Value<'_>, name: &str, c: usize) -> i32 {
    gp::attr(d, gp::GEOMETRY, name)
        .and_then(|a| a.int(c))
        .unwrap_or(0)
}
fn pf(d: Value<'_>, name: &str, p: usize, fallback: f32) -> f32 {
    gp::attr(d, gp::GEOMETRY, name)
        .and_then(|a| a.float::<1>(p))
        .map_or(fallback, |x| x[0])
}

fn arc(center: Vec3, from: Vec2, to: Vec2, res: u32) -> impl Iterator<Item = Vec3> {
    let angle = (-from.perp_dot(to)).atan2(-from.dot(to)) + PI;
    let n = if from == Vec2::ZERO || to == Vec2::ZERO {
        1
    } else {
        (((1 << (res + 1)) + 1) as f32 * angle.abs() / PI) as u32
    }
    .max(1);
    let delta = angle / (n - 1).max(1) as f32;
    (0..n).map(move |i| center + (glam::Mat2::from_angle(i as f32 * delta) * from).extend(0.))
}
struct Perimeter<'a> {
    d: Value<'a>,
    coords: Vec<Vec3>,
    scale: f32,
    offset: f32,
    subdiv: u32,
}
impl Perimeter<'_> {
    fn radius(&self, i: usize) -> f32 {
        (pf(self.d, "radius", i, 0.01) * self.scale + self.offset).max(0.)
    }
    fn normal(dir: Vec2) -> Vec2 {
        Vec2::new(dir.y, -dir.x)
    }
    fn append(
        dest: &mut Vec<(usize, Vec3)>,
        i: usize,
        pts: impl Iterator<Item = Vec3>,
    ) -> Result<()> {
        for p in pts {
            if dest.len() == gp::MAX_POINTS {
                return Err(ShimError::range(
                    "Grease Pencil outline exceeds point budget",
                ));
            }
            dest.push((i, p));
        }
        Ok(())
    }
    fn cap(&self, out: &mut Vec<(usize, Vec3)>, i: usize, j: usize, flat: bool) -> Result<()> {
        let n = Self::normal(
            (self.coords[j] - self.coords[i])
                .truncate()
                .normalize_or_zero(),
        ) * self.radius(i);
        let c = self.coords[i];
        if flat {
            Self::append(out, i, [c - n.extend(0.), c + n.extend(0.)].into_iter())
        } else {
            Self::append(out, i, arc(c, -n, n, self.subdiv))
        }
    }
    fn corner(&self, out: &mut Vec<(usize, Vec3)>, a: usize, b: usize, c: usize) -> Result<()> {
        let point = self.coords[b];
        let d = self.coords[c] - point;
        let p = point - self.coords[a];
        let (dd, dp) = (
            d.truncate().normalize_or_zero(),
            p.truncate().normalize_or_zero(),
        );
        let (n, m) = (Self::normal(dd), Self::normal(dp));
        let outer = dp.perp_dot(dd) >= 0.;
        let limit = pf(self.d, "miter_angle", b, 0.);
        let r = self.radius(b);
        if outer && limit <= 0. {
            return Self::append(out, b, arc(point, m * r, n * r, self.subdiv));
        }
        let bis = Self::normal((dd + dp).normalize_or_zero());
        let inv = n.dot(bis);
        if outer && (-dd.dot(dp) > limit.cos() || inv.abs() < 1e-6) {
            return Self::append(
                out,
                b,
                [point + (m * r).extend(0.), point + (n * r).extend(0.)].into_iter(),
            );
        }
        let r = if inv.abs() > 1e-6 && (outer || r < d.length() * inv && r < p.length() * inv) {
            r / inv
        } else {
            r
        };
        Self::append(out, b, std::iter::once(point + (bis * r).extend(0.)))
    }
}

fn cursor(scene: Value<'_>) -> Quat {
    match scene.int("cursor.rotation_mode") {
        0 => {
            let [w, x, y, z] = scene.floats("cursor.rotation_quaternion");
            Quat::from_xyzw(x, y, z, w).normalize()
        }
        -1 => Quat::from_axis_angle(
            Vec3::from_array(scene.floats("cursor.rotation_axis")).normalize_or_zero(),
            scene.float("cursor.rotation_angle"),
        ),
        _ => {
            let [x, y, z] = scene.floats("cursor.rotation_euler");
            Quat::from_euler(glam::EulerRot::XYZ, x, y, z)
        }
    }
}
impl NativeEngine {
    pub fn gp_reproject_surface(
        &mut self,
        object: Handle,
        data: Handle,
        k: &serde_json::Map<String, Json>,
    ) -> Result<()> {
        let frame = self.frame();
        let subframe = self.subframe();
        let mut drawings = BTreeMap::<i32, Vec<_>>::new();
        for layer in self.gp_nodes(data, None, gp::LAYER)? {
            if !self.gp_layer_editable(layer)? {
                continue;
            }
            for (_, number, drawing) in self.gp_editable_layer_frames(layer, frame)? {
                drawings.entry(number).or_default().push((layer, drawing));
            }
        }
        self.transaction(|e| {
            for (number, layers) in drawings {
                e.frame_set_subframe(number, subframe)?;
                let snap = e.preview_snapshot_and_sidecar().0;
                let mut vertices = Vec::new();
                let mut triangles = Vec::new();
                for entity in crate::scene::entities(&snap).filter(|m| m.visibility & 1 != 0) {
                    let Some(mesh) = snap.mesh_view(entity.geometry) else {
                        continue;
                    };
                    if vertices.len() + mesh.positions.len() > gp::MAX_POINTS
                        || triangles.len() + mesh.indices.len() > 2 * gp::MAX_POINTS
                    {
                        return Err(ShimError::range("Grease Pencil projection mesh budget"));
                    }
                    let [a, b, c, d, e, f, g, h, i, j, k, l] = entity.transform;
                    let model = Mat4::from_cols_array(&[
                        a, e, i, 0., b, f, j, 0., c, g, k, 0., d, h, l, 1.,
                    ]);
                    let base = vertices.len() as u32;
                    vertices.extend(mesh.positions.iter().map(|p| {
                        let xyz = p
                            .as_chunks::<4>()
                            .0
                            .first_chunk::<3>()
                            .unwrap()
                            .map(f32::from_le_bytes);
                        model
                            .transform_point3(Vec3::from_array(xyz))
                            .to_array()
                            .map(f64::from)
                    }));
                    triangles.extend(mesh.indices.iter().map(|t| {
                        t.as_chunks::<4>()
                            .0
                            .first_chunk::<3>()
                            .unwrap()
                            .map(|i| u32::from_le_bytes(i) + base)
                    }));
                }
                let surface = TriBvh::build(&vertices, &triangles);
                e.defer_evaluation(|e| {
                    for (layer, drawing) in layers {
                        e.project_grease_pencil(object, layer, drawing, false, k, Some(&surface))?;
                    }
                    Ok(())
                })?;
            }
            e.frame_set_subframe(frame, subframe)
        })
    }

    pub fn gp_projection_edit(
        &mut self,
        object: Handle,
        layer: Handle,
        drawing: Handle,
        outline: bool,
        k: &serde_json::Map<String, Json>,
    ) -> Result<()> {
        self.project_grease_pencil(object, layer, drawing, outline, k, None)
    }
    fn project_grease_pencil(
        &mut self,
        object: Handle,
        layer: Handle,
        drawing: Handle,
        outline: bool,
        k: &serde_json::Map<String, Json>,
        surface: Option<&TriBvh>,
    ) -> Result<()> {
        self.writable(drawing)?;
        let scene = self.value(self.active_scene()?)?;
        let (snap, side) = self.preview_snapshot_and_sidecar();
        let lw = self.value(layer)?;
        let obj = entity_matrix(&side, &snap, object.old())
            .ok_or_else(|| ShimError::missing("Grease Pencil object transform"))?;
        let loc = record_transform(lw, "translation", "rotation", "scale");
        let parent = entity_matrix(&side, &snap, lw.ptr("parent"));
        let world =
            parent.map_or(obj, |m| m * Mat4::from_cols_array(&lw.floats("parentinv"))) * loc;
        let inverse = world.inverse();
        if !inverse.is_finite() {
            return Err(ShimError::invalid("singular Grease Pencil layer transform"));
        }
        let mode = k.get("type").and_then(Json::as_str).unwrap_or("VIEW");
        let (camera, perspective) = if let Some(o) = scene.follow("camera") {
            (
                entity_matrix(&side, &snap, o.old()),
                o.follow("data").is_some_and(|d| d.int("type") == 0),
            )
        } else {
            (None, false)
        };
        let view = match mode {
            "FRONT" => Mat4::from_cols(
                Vec3::X.extend(0.),
                Vec3::Z.extend(0.),
                Vec3::Y.extend(0.),
                Vec3::ZERO.extend(1.),
            ),
            "SIDE" => Mat4::from_cols(
                Vec3::Z.extend(0.),
                Vec3::Y.extend(0.),
                Vec3::X.extend(0.),
                Vec3::ZERO.extend(1.),
            ),
            "TOP" => Mat4::IDENTITY,
            "CURSOR" => Mat4::from_quat(cursor(scene)),
            "VIEW" | "CAMERA" | "SURFACE" => camera.map_or(Mat4::IDENTITY, |m| m.inverse()),
            _ => return Err(ShimError::value("invalid Grease Pencil projection mode")),
        };
        let d = self.value(drawing)?;
        let source_offsets =
            gp::offsets(d).ok_or_else(|| ShimError::range("Grease Pencil drawing offsets"))?;
        let mut geometry = Geometry::new();
        if !outline {
            if surface.is_some() && camera.is_none() {
                return Err(ShimError::missing(
                    "Grease Pencil surface reprojection requires a scene camera in headless mode",
                ));
            }
            let camera_data = scene.follow("camera").and_then(|c| c.follow("data"));
            let clip = |names: [&str; 2], fallback: f32| {
                camera_data
                    .and_then(|v| {
                        names
                            .into_iter()
                            .find(|name| v.field(name).is_some())
                            .map(|name| v.float(name))
                    })
                    .unwrap_or(fallback)
            };
            let start = clip(["clip_start", "clipsta"], 0.1).max(0.);
            let end = clip(["clip_end", "clipend"], 1000.).max(start);
            let surface_offset = k
                .get("offset")
                .and_then(Json::as_f64)
                .unwrap_or(0.)
                .clamp(0., 10.) as f32;
            let cursor = Vec3::from_array(scene.floats("cursor.location"));
            let normal = Mat3::from_mat4(view).transpose().z_axis.normalize_or_zero();
            let keep = k
                .get("keep_original")
                .and_then(Json::as_bool)
                .unwrap_or(false);
            let project = |local: Vec3| {
                let p = world.transform_point3(local);
                if let Some(bvh) = &surface {
                    let cam = camera.unwrap();
                    let eye = cam.w_axis.truncate();
                    let forward = -cam.z_axis.truncate().normalize_or_zero();
                    let depth = (p - eye).dot(forward);
                    if perspective && depth <= 0. {
                        return local;
                    }
                    let direction = if perspective {
                        (p - eye).normalize_or_zero()
                    } else {
                        forward
                    };
                    let cosine = direction.dot(forward);
                    if cosine <= 1e-8 {
                        return local;
                    }
                    let origin = if perspective {
                        eye + direction * (start / cosine)
                    } else {
                        p + forward * (start - depth)
                    };
                    let hit = bvh.raycast(
                        origin.to_array().map(f64::from),
                        direction.to_array().map(f64::from),
                        f64::from((end - start) / cosine),
                    );
                    return hit.map_or(local, |hit| {
                        inverse.transform_point3(
                            Vec3::from_array(hit.point.map(|x| x as f32))
                                - direction * surface_offset,
                        )
                    });
                }
                let dir = if let Some(cam) = camera.filter(|_| perspective) {
                    p - cam.w_axis.truncate()
                } else {
                    camera.map_or(normal, |cam| cam.z_axis.truncate())
                };
                let div = normal.dot(dir);
                if div.abs() <= 1e-8 {
                    return inverse.transform_point3(p);
                }
                inverse.transform_point3(p - dir * (normal.dot(p - cursor) / div))
            };
            for (c, r) in source_offsets.windows(2).enumerate() {
                geometry.curve(
                    c,
                    (r[0]..r[1]).map(|p| {
                        (
                            p,
                            if !keep && selected(d, c, p) {
                                project(pos(d, p))
                            } else {
                                pos(d, p)
                            },
                        )
                    }),
                )?;
            }
            if keep {
                for (c, r) in source_offsets
                    .windows(2)
                    .enumerate()
                    .filter(|(c, r)| (r[0]..r[1]).any(|p| selected(d, *c, p)))
                {
                    geometry.curve(
                        c,
                        (r[0]..r[1]).map(|p| {
                            (
                                p,
                                if selected(d, c, p) {
                                    project(pos(d, p))
                                } else {
                                    pos(d, p)
                                },
                            )
                        }),
                    )?;
                }
            }
            if surface.is_none() {
                return self
                    .edit(|e| geometry.write(e, drawing.key, e.value(drawing.key)?, |_| false));
            }
            let before = source_offsets.len() - 1;
            let matrix = view * world;
            let radius = geometry
                .points
                .iter()
                .enumerate()
                .flat_map(|(i, &p)| {
                    let old = matrix.transform_point3(pos(d, p));
                    let new = matrix.transform_point3(geometry.positions[i]);
                    let ratio = if perspective && old.z.abs() > 1e-8 {
                        (new.z / old.z).abs()
                    } else {
                        1.
                    };
                    (pf(d, "radius", p, 0.01) * ratio).to_le_bytes()
                })
                .collect::<Vec<_>>();
            let vectors = ["handle_left", "handle_right"].map(|name| {
                let a = gp::attr(d, gp::GEOMETRY, name)?;
                let selection_name = if name == "handle_left" {
                    ".selection_handle_left"
                } else {
                    ".selection_handle_right"
                };
                let sel = gp::attr(d, gp::GEOMETRY, selection_name);
                let mut out = Vec::new();
                for (j, &c) in geometry.curves.iter().enumerate() {
                    for &p in &geometry.points[geometry.offsets[j]..geometry.offsets[j + 1]] {
                        let xyz = Vec3::from_array(a.float(p).unwrap_or_default());
                        out.push(
                            if (!keep || j >= before)
                                && sel
                                    .and_then(|s| s.int(if s.domain == 4 { c } else { p }))
                                    .map_or_else(|| selected(d, c, p), |n| n != 0)
                            {
                                project(xyz)
                            } else {
                                xyz
                            },
                        );
                    }
                }
                Some((name, out))
            });
            return self.edit(|e| {
                geometry.write(e, drawing.key, e.value(drawing.key)?, |name| {
                    matches!(name, "radius" | "handle_left" | "handle_right")
                })?;
                attrs::store(
                    e,
                    drawing.key,
                    gp::GEOMETRY,
                    "radius",
                    AttrType(5),
                    0,
                    geometry.points.len(),
                    &radius,
                )?;
                for (name, values) in vectors.into_iter().flatten() {
                    attrs::store(
                        e,
                        drawing.key,
                        gp::GEOMETRY,
                        name,
                        AttrType(7),
                        0,
                        values.len(),
                        &bytes_vec3(&values),
                    )?;
                }
                Ok(())
            });
        }
        if mode == "CAMERA" && camera.is_none() {
            return Err(ShimError::missing("Grease Pencil outline camera"));
        }
        let matrix = view * world;
        let inv = matrix.inverse();
        let radius = k
            .get("radius")
            .and_then(Json::as_f64)
            .unwrap_or(0.01)
            .clamp(0., 10.) as f32;
        let perimeter = Perimeter {
            d,
            coords: (0..*source_offsets.last().unwrap())
                .map(|p| matrix.transform_point3(pos(d, p)))
                .collect(),
            scale: (matrix.x_axis.truncate().length()
                + matrix.y_axis.truncate().length()
                + matrix.z_axis.truncate().length())
                / 3.,
            offset: radius
                * k.get("offset_factor")
                    .and_then(Json::as_f64)
                    .unwrap_or(-1.)
                    .clamp(-1., 1.) as f32,
            subdiv: k
                .get("corner_subdivisions")
                .and_then(Json::as_u64)
                .unwrap_or(2)
                .min(10) as u32,
        };
        let mut fill = Vec::<i32>::new();
        let mut cyclic = Vec::new();
        let mut output_radii = Vec::new();
        let mut groups = HashMap::new();
        let mut next_fill = source_offsets
            .windows(2)
            .enumerate()
            .map(|(c, _)| ci(d, "fill_id", c))
            .max()
            .unwrap_or(0)
            .max(0)
            .checked_add(1)
            .ok_or_else(|| ShimError::range("outline fill ID"))?;
        for (c, r) in source_offsets
            .windows(2)
            .enumerate()
            .filter(|(c, r)| !(r[0]..r[1]).any(|p| selected(d, *c, p)))
        {
            geometry.curve(c, (r[0]..r[1]).map(|p| (p, pos(d, p))))?;
            fill.push(ci(d, "fill_id", c));
            cyclic.push((ci(d, "cyclic", c) != 0) as u8);
            output_radii.extend((r[0]..r[1]).map(|p| pf(d, "radius", p, 0.01)));
        }
        for (c, r) in source_offsets
            .windows(2)
            .enumerate()
            .filter(|(c, r)| (r[0]..r[1]).any(|p| selected(d, *c, p)))
        {
            let a = r[0];
            let n = r[1] - a;
            let closed = ci(d, "cyclic", c) != 0;
            let old = ci(d, "fill_id", c);
            let mut commit = |points: Vec<(usize, Vec3)>| -> Result<()> {
                let id = if let Some(&id) = groups.get(&old) {
                    id
                } else {
                    let id = next_fill;
                    next_fill = next_fill
                        .checked_add(1)
                        .ok_or_else(|| ShimError::range("outline fill ID"))?;
                    if old != 0 {
                        groups.insert(old, id);
                    }
                    id
                };
                let count = points.len();
                geometry.curve(
                    c,
                    points
                        .into_iter()
                        .map(|(p, co)| (p, inv.transform_point3(co))),
                )?;
                fill.push(id);
                cyclic.push(1);
                output_radii.extend(std::iter::repeat_n(radius, count));
                Ok(())
            };
            let mut points = Vec::new();
            if n == 1 {
                let num = 1 << (perimeter.subdiv + 2);
                let r = perimeter.radius(a);
                Perimeter::append(
                    &mut points,
                    a,
                    (0..num).map(|j| {
                        perimeter.coords[a]
                            + (Vec2::from_angle(TAU * j as f32 / num as f32) * r).extend(0.)
                    }),
                )?;
                commit(points)?;
            } else if closed {
                for rev in [false, true] {
                    let index = |i| a + if rev { n - 1 - i } else { i };
                    let mut points = Vec::new();
                    for j in 0..n {
                        perimeter.corner(
                            &mut points,
                            index((j + n - 1) % n),
                            index(j),
                            index((j + 1) % n),
                        )?;
                    }
                    commit(points)?;
                }
            } else {
                perimeter.cap(&mut points, a, a + 1, ci(d, "start_cap", c) != 0)?;
                for j in 1..n - 1 {
                    perimeter.corner(&mut points, a + j - 1, a + j, a + j + 1)?;
                }
                perimeter.cap(&mut points, a + n - 1, a + n - 2, ci(d, "end_cap", c) != 0)?;
                for j in (1..n - 1).rev() {
                    perimeter.corner(&mut points, a + j + 1, a + j, a + j - 1)?;
                }
                commit(points)?;
            }
        }
        self.edit(|e| {
            let id = drawing.key;
            geometry.write(e, id, e.value(id)?, |n| {
                matches!(n, "radius" | "fill_id" | "cyclic")
            })?;
            let n = output_radii.len();
            attrs::store(
                e,
                id,
                gp::GEOMETRY,
                "radius",
                AttrType(5),
                0,
                n,
                &output_radii
                    .into_iter()
                    .flat_map(f32::to_le_bytes)
                    .collect::<Vec<_>>(),
            )?;
            attrs::store(
                e,
                id,
                gp::GEOMETRY,
                "fill_id",
                AttrType(3),
                4,
                fill.len(),
                &fill
                    .into_iter()
                    .flat_map(i32::to_le_bytes)
                    .collect::<Vec<_>>(),
            )?;
            attrs::store(
                e,
                id,
                gp::GEOMETRY,
                "cyclic",
                AttrType(0),
                4,
                cyclic.len(),
                &cyclic,
            )
        })
    }
}
