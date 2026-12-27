use super::{Handle, Kind, Mat4, NativeEngine, Rna, Vec2, Vec3, Viewport};
use ba_blend::{Value, grease_pencil as geometry};
use std::{f32::consts::TAU, cmp::Ordering};

#[derive(Clone, Copy)]
struct Pick { position: Vec3, depth: f32, bone: bool, in_front: bool }

const APERTURES: [f32; 3] = [5.0, 9.0, 14.0];

struct Shape<'a> {
    view: &'a Viewport,
    mouse: Vec2,
    best: [[Option<Pick>; 3]; 2],
    bone: bool,
    in_front: bool,
}

fn depth(a: Pick, b: Pick) -> Ordering {
    b.in_front.cmp(&a.in_front).then(a.depth.total_cmp(&b.depth))
}

impl Shape<'_> {
    fn project(&self, p: Vec3) -> Option<Vec3> {
        if self.view.clipped(p) { return None; }
        self.view.project_depth(p).filter(|q| (-1.0..=1.0).contains(&q.z))
    }

    fn segment(&mut self, a: Vec3, b: Vec3) {
        let (Some(u), Some(v)) = (self.project(a), self.project(b)) else { return; };
        let start = u.truncate() - self.mouse;
        let delta = v.truncate() - u.truncate();
        for (i, radius) in APERTURES.into_iter().enumerate() {
            let mut lo = 0.0f32;
            let mut hi = 1.0f32;
            for axis in 0..2 {
                if delta[axis] == 0.0 {
                    if start[axis].abs() > radius { lo = 2.0; break; }
                } else {
                    let a = (-radius - start[axis]) / delta[axis];
                    let b = ( radius - start[axis]) / delta[axis];
                    lo = lo.max(a.min(b));
                    hi = hi.min(a.max(b));
                }
            }
            if lo > hi { continue; }
            let p = u.lerp(v, if u.z <= v.z { lo } else { hi });
            let best = &mut self.best[usize::from(self.bone)][i];
            if best.is_none_or(|best| p.z < best.depth) {
                *best = Some(Pick { position: self.view.unproject(p.truncate(), p.z), depth: p.z,
                    bone: self.bone, in_front: self.in_front });
            }
        }
    }

    fn point(&mut self, p: Vec3) { self.segment(p, p); }

    fn local(&mut self, world: Mat4, a: Vec3, b: Vec3) {
        self.segment(world.transform_point3(a), world.transform_point3(b));
    }

    fn circle(&mut self, world: Mat4, center: Vec3, x: Vec3, y: Vec3) {
        let mut a = center + x;
        for i in 1..=32 {
            let (sin, cos) = (i as f32 * TAU / 32.0).sin_cos();
            let b = center + x * cos + y * sin;
            self.local(world, a, b);
            a = b;
        }
    }

    fn box_lines(&mut self, world: Mat4, extent: Vec3) {
        for i in 0..8 {
            let p = Vec3::new(if i & 1 == 0 { -1.0 } else { 1.0 },
                if i & 2 == 0 { -1.0 } else { 1.0 }, if i & 4 == 0 { -1.0 } else { 1.0 }) * extent;
            for axis in 0..3 {
                if i & (1 << axis) != 0 { continue; }
                let mut q = p;
                q[axis] = -q[axis];
                self.local(world, p, q);
            }
        }
    }
}

fn bone_tree(shape: &mut Shape<'_>, world: Mat4, bone: Value<'_>) {
    if bone.int("flag") & (1 << 6) == 0 {
        shape.local(world, bone.floats("arm_head").into(), bone.floats("arm_tail").into());
    }
    for child in bone.list("childbase") { bone_tree(shape, world, child); }
}

fn draw_positions(shape: &mut Shape<'_>, data: Value<'_>, world: Mat4, polylines: bool) {
    let path = if polylines { geometry::GEOMETRY } else { "attribute_storage" };
    let Some(positions) = geometry::attr(data, path, "position").and_then(|attr| attr.bytes()) else { return; };
    let endian = data.header().endian;
    let point = |row: &[u8; 12]| Vec3::from_array(std::array::from_fn(|axis| {
        endian.f32(row[axis * 4..][..4].try_into().unwrap())
    }));
    let rows = positions.as_chunks::<12>().0;
    if !polylines {
        for row in rows { shape.point(world.transform_point3(point(row))); }
    } else if let Some(offsets) = data.data("geometry.curve_offsets") {
        for pair in offsets.as_chunks::<4>().0.windows(2) {
            let Some(stroke) = rows.get(endian.u32(pair[0]) as usize..endian.u32(pair[1]) as usize) else { continue; };
            if let [single] = stroke { shape.point(world.transform_point3(point(single))); }
            for pair in stroke.windows(2) { shape.local(world, point(&pair[0]), point(&pair[1])); }
        }
    }
}

fn draw_grease_pencil(e: &NativeEngine, shape: &mut Shape<'_>, object: Handle, data: Handle) -> Rna<()> {
    let frame = e.frame();
    for layer in e.gp_nodes(data, None, geometry::LAYER)? {
        let mut node = Some(e.value(layer)?);
        let mut hidden = false;
        for _ in 0..4096 {
            let Some(value) = node else { break; };
            if value.int("base.flag") & 1 != 0 { hidden = true; break; }
            node = value.follow("base.parent");
        }
        if hidden { continue; }
        if let Some(frame) = e.gp_frame_at(layer, frame)? && let Some(drawing) = e.gp_frame_drawing(layer, frame)? {
            draw_positions(shape, e.evaluated_value(drawing)?, e.gp_layer_world(object, layer)?, true);
        }
    }
    Ok(())
}

fn draw_shape(shape: &mut Shape<'_>, row: Value<'_>, world: Mat4) {
    let center = world.w_axis.truncate();
    let data = row.follow("data");
    let size = row.float("empty_drawsize").max(0.001);
    let ty = row.int("type");
    match ty {
        0 => match row.int("empty_drawtype") {
            3 => shape.circle(world, Vec3::ZERO, Vec3::X * size, Vec3::Y * size),
            4 => shape.local(world, Vec3::ZERO, Vec3::Z * size),
            5 => shape.box_lines(world, Vec3::splat(size)),
            6 => for (x, y) in [(Vec3::X, Vec3::Y), (Vec3::Y, Vec3::Z), (Vec3::Z, Vec3::X)] {
                shape.circle(world, Vec3::ZERO, x * size, y * size);
            },
            7 => {
                shape.circle(world, Vec3::ZERO, Vec3::X * size, Vec3::Y * size);
                for p in [Vec3::X, Vec3::Y, Vec3::NEG_X, Vec3::NEG_Y] {
                    shape.local(world, p * size, Vec3::Z * (2.0 * size));
                }
            }
            8 => shape.box_lines(world, Vec3::new(size * 0.5, size * 0.5, 0.0)),
            1 => for dir in [Vec3::X, Vec3::Y, Vec3::Z] { shape.local(world, Vec3::ZERO, dir * size); },
            _ => for dir in [Vec3::X, Vec3::Y, Vec3::Z] { shape.local(world, -dir * size, dir * size); },
        },
        10 => {
            let size = shape.view.pixel(center) * 12.0;
            let mut frame = shape.view.inverse_view;
            frame.w_axis = center.extend(1.0);
            shape.circle(frame, Vec3::ZERO, Vec3::X * size, Vec3::Y * size);
            if data.is_some_and(|d| matches!(d.int("type"), 1 | 2 | 4)) {
                shape.local(world, Vec3::ZERO, Vec3::NEG_Z * 0.6);
            }
        }
        11 => if let Some(camera) = data {
            let size = camera.float("drawsize");
            let aspect = 0.65;
            let z = -size;
            let half = if camera.int("type") == 1 { size } else { size * camera.float("sensor_x") / (2.0 * camera.float("lens").max(0.01)) };
            let corners = [Vec3::new(-half, -half * aspect, z), Vec3::new(half, -half * aspect, z),
                Vec3::new(half, half * aspect, z), Vec3::new(-half, half * aspect, z)];
            for i in 0..4 {
                shape.local(world, corners[i], corners[(i + 1) % 4]);
                if camera.int("type") != 1 { shape.local(world, Vec3::ZERO, corners[i]); }
            }
        },
        13 => if let Some(probe) = data {
            match probe.int("type") {
                0 => for (x, y) in [(Vec3::X, Vec3::Y), (Vec3::Y, Vec3::Z), (Vec3::Z, Vec3::X)] {
                    shape.circle(world, Vec3::ZERO, x, y);
                },
                1 => shape.box_lines(world, Vec3::new(1.0, 1.0, 0.0)),
                _ => shape.box_lines(world, Vec3::ONE),
            }
        },
        22 => if let Some(lattice) = data {
            let axis = |n: &str, f: &str, d: &str| (lattice.float(f), lattice.float(f) + (lattice.int(n) - 1) as f32 * lattice.float(d));
            let (u, v, w) = (axis("pntsu", "fu", "du"), axis("pntsv", "fv", "dv"), axis("pntsw", "fw", "dw"));
            let mid = Vec3::new(u.0 + u.1, v.0 + v.1, w.0 + w.1) * 0.5;
            let extent = Vec3::new(u.1 - u.0, v.1 - v.0, w.1 - w.0) * 0.5;
            shape.box_lines(world * Mat4::from_translation(mid), extent);
        },
        25 => {
            shape.bone = true;
            let mut displayed_pose = false;
            if let Some(pose) = row.follow("pose") {
                for channel in pose.list("chanbase") {
                    if channel.follow("bone").is_none_or(|bone| bone.int("flag") & (1 << 6) != 0) { continue; }
                    let head = Vec3::from_array(channel.floats("pose_head"));
                    let tail = Vec3::from_array(channel.floats("pose_tail"));
                    if head != tail { shape.local(world, head, tail); displayed_pose = true; }
                }
            }
            if !displayed_pose && let Some(armature) = data {
                for bone in armature.list("bonebase") { bone_tree(shape, world, bone); }
            }
            shape.bone = false;
        }
        27 | 28 => if let Some(data) = data { draw_positions(shape, data, world, ty == 27); },
        _ => {}
    }
    // Object center is a separate selectable overlay, not a bone hit.
    if shape.mouse.distance_squared(shape.view.project(center).unwrap_or(Vec2::splat(f32::MAX))) <= 49.0 {
        shape.point(center);
    }
}

pub(super) fn pick(e: &NativeEngine, view: &Viewport, mouse: Vec2) -> Rna<Option<(Handle, Vec3)>> {
    let Some(layer) = view.view_layer() else { return Ok(None); };
    let Some(([local_view, local_collections], excluded)) = view.view_visibility() else { return Ok(None); };
    let layer_row = e.value(layer)?;
    let active = layer_row.follow("basact").filter(|base| base.int("flag") & 1 != 0)
        .map(|base| base.ptr("object"));
    let mut hits: [rustc_hash::FxHashMap<(Handle, bool), Pick>; 3] = Default::default();
    let mut selectable_meshes = rustc_hash::FxHashSet::default();
    for base in layer_row.list("object_bases") {
        let flags = base.int("flag");
        let Some(object) = base.follow("object") else { continue; };
        let ty = object.int("type");
        if flags & 2 == 0 || ba_blend::scene::object_restrict_bits(object) & 1 != 0
            || excluded & 1u32.checked_shl(ty as u32).unwrap_or(0) != 0
            || local_view != 0 && base.int("local_view_bits") as u16 & local_view == 0
            || if local_collections == 0 { flags & (1 << 4) == 0 }
                else { base.int("local_collections_bits") as u16 & local_collections == 0 }
        { continue; }
        let selectable = flags & 4 != 0 && ba_blend::scene::object_restrict_bits(object) & 2 == 0;
        if !selectable && ty != 25 { continue; }
        if matches!(ty, 1..=5) { selectable_meshes.insert(object.old()); continue; }
        let handle = e.find(Kind::Object, object.id_name())?;
        let transform = Mat4::from_cols_array(&e.object_world_matrix(handle)?);
        let object = e.evaluated_value(handle)?;
        let mut shape = Shape { view, mouse, best: [[None; 3]; 2], bone: false, in_front: object.int("dtx") & (1 << 6) != 0 };
        draw_shape(&mut shape, object, transform);
        if ty == 30 && let Some(data) = e.ptr(handle, "data")? {
            draw_grease_pencil(e, &mut shape, handle, data)?;
        }
        for (i, table) in hits.iter_mut().enumerate() {
            for bone in [false, true] {
                if (bone || selectable) && let Some(hit) = shape.best[usize::from(bone)][i] {
                    table.insert((handle, bone), hit);
                }
            }
        }
    }
    if !selectable_meshes.is_empty() {
        let offsets = [Vec2::ZERO, Vec2::X, -Vec2::X, Vec2::Y, -Vec2::Y,
            Vec2::ONE, -Vec2::ONE, Vec2::new(1.0, -1.0), Vec2::new(-1.0, 1.0)];
        for (band, radius) in APERTURES.into_iter().enumerate() {
            for &offset in &offsets[usize::from(band != 0)..] {
                let Some((start, end)) = view.clipped_ray(mouse + offset * radius) else { continue; };
                let ray = end - start;
                let cast = |except| e.scene_ray_pick_layer_view(layer, view.view_visibility(), start.to_array(),
                    ray.to_array(), ray.length(), |object| selectable_meshes.contains(&object.old())
                        && Some(object.old()) != except);
                let Some(hit) = cast(None)? else { continue; };
                let behind = if view.xray && Some(hit.object.old()) == active { cast(active)? } else { None };
                for hit in std::iter::once(hit).chain(behind) {
                    let (object, position) = (hit.object, Vec3::from_array(hit.position));
                    let Some(projected) = view.project_depth(position) else { continue; };
                    let pick = Pick { position, depth: projected.z, bone: false,
                        in_front: e.value(object)?.int("dtx") & (1 << 6) != 0 };
                    for table in &mut hits[band..] {
                        let entry = table.entry((object, false)).or_insert(pick);
                        if depth(pick, *entry) == Ordering::Less { *entry = pick; }
                    }
                }
            }
        }
    }

    let has_bones = |i: usize| hits[i].values().any(|p| p.bone);
    let band = if hits[2].is_empty() { return Ok(None); }
        else if hits[2].len() == 1 { 2 }
        else if hits[1].len() == 1 { 1 }
        else if !hits[1].is_empty() && hits[0].len() == 1 { 0 }
        else { (0..3).find(|&i| has_bones(i)).or_else(|| (0..3).find(|&i| !hits[i].is_empty())).unwrap_or(2) };
    let bones = has_bones(band);
    let winners = hits[band].iter().filter(|(_, pick)| !bones || pick.bone);
    let cmp = |a: &(&(Handle, bool), &Pick), b: &(&(Handle, bool), &Pick)|
        depth(*a.1, *b.1).then_with(|| (a.0).0.old().cmp(&(b.0).0.old()));
    let best = if view.xray && let Some(active) = active
        && let Some(current) = winners.clone().filter(|((o, _), _)| o.old() == active).min_by(cmp)
    {
        winners.clone().filter(|item| (item.0).0.old() != active && cmp(item, &current) == Ordering::Greater).min_by(cmp)
            .or_else(|| winners.clone().filter(|((o, _), _)| o.old() != active).min_by(cmp))
            .or(Some(current))
    } else { winners.min_by(cmp) };
    Ok(best.map(|(&(object, _), pick)| (object, pick.position)))
}
