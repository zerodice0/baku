use super::*;
use crate::dom::{
    geom::bvh::TriBvh,
    render::grease_pencil::entity_matrix,
};
use glam::{Mat4, Quat, Vec2, Vec3};
use std::{
    collections::{BTreeMap, HashMap},
    f32::consts::TAU,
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

/// Counter-clockwise arc from `center + from` to `center + to`, sampled like Blender: the
/// angle and point count are rounded in double precision, the points rotate incrementally,
/// and a zero direction leaves only the center.
fn arc(center: Vec3, from: Vec2, to: Vec2, res: u32) -> impl Iterator<Item = Vec3> {
    use std::f64::consts::PI;
    let xy = center.truncate();
    let (from, to) = ((xy + from) - xy, (xy + to) - xy);
    let (from, angle) = if from == Vec2::ZERO || to == Vec2::ZERO {
        (Vec2::ZERO, 0.)
    } else {
        (from, (f64::from((-from.perp_dot(to)).atan2(-from.dot(to))) + PI) as f32)
    };
    let full = ((1u32 << (res + 1)) + 1) as f32;
    let n = ((f64::from(full * angle.abs()) / PI) as u32).max(1);
    let (sin, cos) = (angle / (n - 1).max(1) as f32).sin_cos();
    std::iter::successors(Some(from), move |v| Some(Vec2::new(cos * v.x - sin * v.y, sin * v.x + cos * v.y)))
        .take(n as usize)
        .map(move |v| center + v.extend(0.))
}
struct Perimeter<'a, F> {
    coords: &'a [Vec3],
    attributes: F,
    scale: f32,
    offset: f32,
    subdiv: u32,
}
impl<F:Fn(usize,bool)->f32> Perimeter<'_, F> {
    fn radius(&self, i: usize) -> f32 {
        ((self.attributes)(i,false) * self.scale + self.offset).max(0.)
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
        let limit = (self.attributes)(b,true);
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

pub(in crate::dom) fn outline_perimeter(
    coords: &[Vec3],
    attributes: impl Fn(usize, bool) -> f32,
    cyclic: bool,
    caps: [bool; 2],
    scale: f32,
    offset: f32,
    subdiv: u32,
    mut emit: impl FnMut(Vec<(usize, Vec3)>) -> Result<()>,
) -> Result<()> {
    let perimeter = Perimeter { coords, attributes, scale, offset, subdiv };
    let n = perimeter.coords.len();
    let mut points = Vec::new();
    if n == 1 {
        let count = 1 << (subdiv + 2);
        let (sin, cos) = (TAU / count as f32).sin_cos();
        let center = perimeter.coords[0];
        let radius = perimeter.radius(0);
        Perimeter::<fn(usize, bool) -> f32>::append(
            &mut points, 0,
            std::iter::successors(Some(Vec2::new(radius, 0.)), |v|
                Some(Vec2::new(cos * v.x - sin * v.y, sin * v.x + cos * v.y)))
                .take(count).map(|v| center + v.extend(0.)),
        )?;
        emit(points)?;
    } else if cyclic && n > 1 {
        for reverse in [false, true] {
            let index = |j| if reverse { n - 1 - j } else { j };
            for j in 0..n {
                perimeter.corner(&mut points, index((j + n - 1) % n), index(j), index((j + 1) % n))?;
            }
            emit(std::mem::take(&mut points))?;
        }
    } else if n > 1 {
        perimeter.cap(&mut points, 0, 1, caps[0])?;
        for j in 1..n - 1 { perimeter.corner(&mut points, j - 1, j, j + 1)?; }
        perimeter.cap(&mut points, n - 1, n - 2, caps[1])?;
        for j in (1..n - 1).rev() { perimeter.corner(&mut points, j + 1, j, j - 1)?; }
        emit(points)?;
    }
    Ok(())
}

pub(super) fn vector_outline(coords:Vec<Vec3>,attributes:impl Fn(usize,bool)->f32,
                             cyclic:bool,flat:[bool;2],layer_to_view:Mat4) -> Result<Vec<Vec<Vec3>>> {
    let scale = (layer_to_view.x_axis.truncate().length() +
                 layer_to_view.y_axis.truncate().length() +
                 layer_to_view.z_axis.truncate().length()) / 3.;
    let perimeter = Perimeter {coords:&coords,attributes,scale,offset:0.,subdiv:3};
    let mut result = Vec::with_capacity(2);
    let mut add = |points: Vec<(usize,Vec3)>| { result.push(points.into_iter().map(|(_,p)|p).collect()); };
    let n = perimeter.coords.len();
    if n == 1 {
        let r = perimeter.radius(0);
        let p = perimeter.coords[0];
        add((0..32).map(|j| (0,p + (Vec2::from_angle(TAU*j as f32/32.)*r).extend(0.))).collect());
    } else if cyclic {
        for reverse in [false,true] {
            let index = |j| if reverse { n-1-j } else { j };
            let mut points = Vec::new();
            for j in 0..n {
                perimeter.corner(&mut points,index((j+n-1)%n),index(j),index((j+1)%n))?;
            }
            add(points);
        }
    } else if n > 1 {
        let mut points = Vec::new();
        perimeter.cap(&mut points,0,1,flat[0])?;
        for j in 1..n-1 { perimeter.corner(&mut points,j-1,j,j+1)?; }
        perimeter.cap(&mut points,n-1,n-2,flat[1])?;
        for j in (1..n-1).rev() { perimeter.corner(&mut points,j+1,j,j-1)?; }
        add(points);
    }
    Ok(result)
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
/// The 3D view a reprojection is seen from.
pub struct GpView<'a> {
    /// World to view.
    pub view: Mat4,
    pub perspective: bool,
    /// The clipped world ray under the region pixel a world point projects to.
    pub ray: &'a dyn Fn(Vec3) -> Option<(Vec3, Vec3)>,
}

impl NativeEngine {
    /// GREASE_PENCIL_OT_reproject: move editable selected points and Bézier handles onto the
    /// drawing plane, or onto the surface under them, along the rays of `view`.
    pub fn gp_reproject(
        &mut self,
        object: Handle,
        data: Handle,
        k: &serde_json::Map<String, Json>,
        view: &GpView<'_>,
    ) -> Result<()> {
        let mode = k.get("type").and_then(Json::as_str).unwrap_or("VIEW");
        if !matches!(mode, "FRONT" | "SIDE" | "TOP" | "VIEW" | "SURFACE" | "CURSOR") {
            return Err(ShimError::value("invalid Grease Pencil reprojection mode"));
        }
        let keep = k.get("keep_original").and_then(Json::as_bool).unwrap_or(false);
        let surface = mode == "SURFACE";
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
                if keep {
                    for &(_, drawing) in &layers {
                        e.gp_selection_edit(data, drawing, GpSelectionEdit::Duplicate)?;
                    }
                }
                let bvh = if surface {
                    e.frame_set_subframe(number, subframe)?;
                    Some(e.gp_surface_bvh()?)
                } else {
                    None
                };
                e.defer_evaluation(|e| {
                    for (layer, drawing) in layers {
                        e.gp_reproject_drawing(object, data, layer, drawing, k, view, bvh.as_ref())?;
                    }
                    Ok(())
                })?;
            }
            if surface {
                e.frame_set_subframe(frame, subframe)?;
            }
            Ok(())
        })
    }

    fn gp_surface_bvh(&self) -> Result<TriBvh> {
        let snap = self.preview_snapshot_and_sidecar().0;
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
            let model = Mat4::from_cols_array(&[a, e, i, 0., b, f, j, 0., c, g, k, 0., d, h, l, 1.]);
            let base = vertices.len() as u32;
            vertices.extend(mesh.positions.iter().map(|p| {
                let xyz = p.as_chunks::<4>().0.first_chunk::<3>().unwrap().map(f32::from_le_bytes);
                model.transform_point3(Vec3::from_array(xyz)).to_array().map(f64::from)
            }));
            triangles.extend(mesh.indices.iter().map(|t| {
                t.as_chunks::<4>().0.first_chunk::<3>().unwrap().map(|i| u32::from_le_bytes(i) + base)
            }));
        }
        Ok(TriBvh::build(&vertices, &triangles))
    }

    #[allow(clippy::too_many_arguments)]
    fn gp_reproject_drawing(
        &mut self,
        object: Handle,
        data: Handle,
        layer: Handle,
        drawing: Handle,
        k: &serde_json::Map<String, Json>,
        view: &GpView<'_>,
        surface: Option<&TriBvh>,
    ) -> Result<()> {
        let world = self.gp_layer_world(object, layer)?;
        let inverse = world.inverse();
        if !inverse.is_finite() {
            return Err(ShimError::invalid("singular Grease Pencil layer transform"));
        }
        let mode = k.get("type").and_then(Json::as_str).unwrap_or("VIEW");
        let offset = k.get("offset").and_then(Json::as_f64).unwrap_or(0.).clamp(0., 10.) as f32;
        let locked = self
            .gp_materials(data)?
            .into_iter()
            .map(|m| {
                m.is_some_and(|m| {
                    self.value(m).is_ok_and(|v| v.follow("gp_style").is_some_and(|s| s.int("flag") & 6 != 0))
                })
            })
            .collect::<Vec<_>>();
        let inverse_view = view.view.inverse();
        let eye = inverse_view.w_axis.truncate();
        let view_z = inverse_view.z_axis.truncate();
        let scene = self.value(self.active_scene()?)?;
        let axis = |v: Vec3| inverse.transpose().transform_vector3(v);
        let normal = match mode {
            "FRONT" => axis(Vec3::Y),
            "SIDE" => axis(Vec3::X),
            "TOP" => axis(Vec3::Z),
            "CURSOR" => cursor(scene) * Vec3::Z,
            _ => view_z,
        };
        let origin = if mode == "CURSOR" {
            Vec3::from_array(scene.floats("cursor.location"))
        } else {
            world.w_axis.truncate()
        };
        let project = |local: Vec3| {
            let p = world.transform_point3(local);
            if let Some(bvh) = surface {
                let Some((near, far)) = (view.ray)(p) else {
                    return local;
                };
                let length = (far - near).length();
                if length <= 0. {
                    return local;
                }
                let direction = (far - near) / length;
                return bvh
                    .raycast(
                        near.to_array().map(f64::from),
                        direction.to_array().map(f64::from),
                        f64::from(length),
                    )
                    .map_or(local, |hit| {
                        let hit = Vec3::from_array(hit.point.map(|x| x as f32));
                        inverse.transform_point3(hit + (near - hit).normalize_or_zero() * offset)
                    });
            }
            let ray = if view.perspective { (p - eye).normalize_or_zero() } else { -view_z };
            let det = ray.dot(normal);
            if det == 0. {
                return local;
            }
            inverse.transform_point3(p + ray * ((origin - p).dot(normal) / det))
        };
        let d = self.value(drawing)?;
        let offsets = gp::offsets(d).ok_or_else(|| ShimError::range("Grease Pencil drawing offsets"))?;
        let attr = |name: &str| gp::attr(d, gp::GEOMETRY, name);
        let (materials, types) = (attr("material_index"), attr("curve_type"));
        let editable = |c: usize| {
            !locked
                .get(materials.and_then(|a| a.int(c)).unwrap_or(0).max(0) as usize)
                .is_some_and(|&l| l)
        };
        let mut positions = Vec::new();
        let mut radii = Vec::new();
        for (c, r) in offsets.windows(2).enumerate().filter(|(c, _)| editable(*c)) {
            for p in (r[0]..r[1]).filter(|&p| selected(d, c, p)) {
                let old = pos(d, p);
                let new = project(old);
                positions.push((p, new.to_array()));
                // Blender measures both against the world space eye, whatever the layer transform.
                if view.perspective {
                    radii.push((p, [pf(d, "radius", p, 0.01) * (new - eye).length() / (old - eye).length()]));
                }
            }
        }
        if positions.is_empty() {
            return Ok(());
        }
        let handles = [("handle_left", ".selection_handle_left"), ("handle_right", ".selection_handle_right")]
            .map(|(name, selection)| {
                let (values, selection) = (attr(name), attr(selection));
                let mut out = Vec::new();
                if values.is_some() {
                    for (c, r) in offsets.windows(2).enumerate() {
                        if !editable(c) || types.and_then(|a| a.int(c)) != Some(2) {
                            continue;
                        }
                        for p in (r[0]..r[1]).filter(|&p| gp_point_selection(selection, c, p)) {
                            let old = Vec3::from_array(values.and_then(|a| a.float(p)).unwrap_or_default());
                            out.push((p, project(old).to_array()));
                        }
                    }
                }
                (name, out)
            });
        self.gp_patch_samples::<3, 12>(drawing, "position", AttrType(7), false, [0.; 3], &positions)?;
        self.gp_patch_samples::<1, 4>(drawing, "radius", AttrType(5), false, [0.01], &radii)?;
        for (name, values) in handles {
            self.gp_patch_samples::<3, 12>(drawing, name, AttrType(7), false, [0.; 3], &values)?;
        }
        Ok(())
    }

    /// GREASE_PENCIL_OT_outline on one drawing; `view` is the region view matrix.
    pub fn gp_outline_edit(
        &mut self,
        object: Handle,
        layer: Handle,
        drawing: Handle,
        k: &serde_json::Map<String, Json>,
        view: Mat4,
    ) -> Result<()> {
        self.writable(drawing)?;
        let world = self.gp_layer_world(object, layer)?;
        let scene = self.value(self.active_scene()?)?;
        let view = match k.get("type").and_then(Json::as_str).unwrap_or("VIEW") {
            "VIEW" => view,
            "FRONT" => Mat4::from_cols(Vec3::X.extend(0.), Vec3::Z.extend(0.), Vec3::Y.extend(0.), Vec3::ZERO.extend(1.)),
            "SIDE" => Mat4::from_cols(Vec3::Z.extend(0.), Vec3::Y.extend(0.), Vec3::X.extend(0.), Vec3::ZERO.extend(1.)),
            "TOP" => Mat4::IDENTITY,
            "CURSOR" => Mat4::from_rotation_translation(cursor(scene), Vec3::from_array(scene.floats("cursor.location"))),
            "CAMERA" => {
                let (snap, side) = self.preview_snapshot_and_sidecar();
                scene
                    .follow("camera")
                    .and_then(|o| entity_matrix(&side, &snap, o.old()))
                    .ok_or_else(|| ShimError::missing("Grease Pencil outline camera"))?
                    .inverse()
            }
            _ => return Err(ShimError::value("invalid Grease Pencil outline mode")),
        };
        self.gp_outline_geometry(drawing,view*world,k,None,None,|p|p)
    }

    pub fn gp_outline_geometry(&mut self,drawing:Handle,matrix:Mat4,k:&serde_json::Map<String,Json>,
                               active:Option<usize>,material:Option<i32>,reproject:impl Fn(Vec3)->Vec3)->Result<()> {
        self.writable(drawing)?;
        let d=self.value(drawing)?;
        let source_offsets=gp::offsets(d).ok_or_else(||ShimError::range("Grease Pencil drawing offsets"))?;
        let mut geometry=Geometry::new();
        let selected=|d,c,p|active.map_or_else(||selected(d,c,p),|i|c==i);
        let inv = matrix.inverse();
        if !inv.is_finite(){return Err(ShimError::invalid("singular Grease Pencil outline transform"));}
        let radius = k
            .get("radius")
            .and_then(Json::as_f64)
            .unwrap_or(0.01)
            .clamp(0., 10.) as f32;
        let projected: Vec<_> = (0..*source_offsets.last().unwrap())
            .map(|p| matrix.transform_point3(pos(d, p))).collect();
        let scale = (matrix.x_axis.truncate().length()
            + matrix.y_axis.truncate().length() + matrix.z_axis.truncate().length()) / 3.;
        let offset = radius * k.get("offset_factor").and_then(Json::as_f64).unwrap_or(-1.)
            .clamp(-1., 1.) as f32;
        let subdiv = k.get("corner_subdivisions").and_then(Json::as_u64).unwrap_or(2).min(10) as u32;
        let mut fill = Vec::<i32>::new();
        let mut cyclic = Vec::new();
        let mut output_radii = Vec::new();
        let mut materials=Vec::new();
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
        let outline_first=active==Some(0);
        let rows=source_offsets.windows(2).enumerate();
        let mut rows=rows.clone().filter(|(c,r)|(r[0]..r[1]).any(|p|selected(d,*c,p)))
            .chain(rows.filter(|(c,r)|!(r[0]..r[1]).any(|p|selected(d,*c,p)))).collect::<Vec<_>>();
        if !outline_first{rows.sort_by_key(|(c,r)|(r[0]..r[1]).any(|p|selected(d,*c,p)));}
        for (c,r) in rows {
            if !(r[0]..r[1]).any(|p|selected(d,c,p)){
                geometry.curve(c,(r[0]..r[1]).map(|p|(p,pos(d,p))))?;
                fill.push(ci(d,"fill_id",c));
                cyclic.push(u8::from(ci(d,"cyclic",c)!=0));
                output_radii.extend((r[0]..r[1]).map(|p|pf(d,"radius",p,0.01)));
                if material.is_some(){materials.push(ci(d,"material_index",c));}
                continue;
            }
            let a = r[0];
            let closed = ci(d, "cyclic", c) != 0;
            let old = ci(d, "fill_id", c);
            let commit = |points: Vec<(usize, Vec3)>| -> Result<()> {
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
                        .map(|(p, co)| (a + p, reproject(inv.transform_point3(co)))),
                )?;
                fill.push(id);
                cyclic.push(1);
                if let Some(material)=material{materials.push(material);}
                output_radii.extend(std::iter::repeat_n(radius, count));
                Ok(())
            };
            outline_perimeter(
                &projected[a..r[1]],
                |i, miter| if miter { pf(d, "miter_angle", a+i, 0.) } else { pf(d, "radius", a+i, 0.01) },
                closed, [ci(d, "start_cap", c) != 0, ci(d, "end_cap", c) != 0],
                scale, offset, subdiv, commit,
            )?;
        }
        self.edit(|e| {
            let id = drawing.key;
            geometry.write(e, id, e.value(id)?, |n| {
                matches!(n, "radius" | "fill_id" | "cyclic") || material.is_some() && n=="material_index"
            })?;
            if material.is_some() {
                attrs::store(e,id,gp::GEOMETRY,"material_index",AttrType(3),4,materials.len(),
                    &materials.into_iter().flat_map(i32::to_le_bytes).collect::<Vec<_>>())?;
            }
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
