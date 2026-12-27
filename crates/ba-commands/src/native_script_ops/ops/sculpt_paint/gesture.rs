use super::*;
use glam::{Mat4, Vec2, Vec3, Vec4};
use super::super::viewport::Viewport;

fn normalized_direction(v: Vec3) -> Vec3 {
    let squared = v.length_squared();
    if squared > 1e-35 {
        let length = squared.sqrt();
        Vec3::new(v.x / length, v.y / length, v.z / length)
    } else {
        Vec3::ZERO
    }
}

pub(super) struct View {
    pub size: Vec2,
    pub world: Mat4,
    pub world_to_local: Mat4,
    pub inverse_view: Mat4,
    pub perspective: bool,
    viewport: Viewport,
}

impl View {
    pub fn from_context(e: &NativeEngine, t: &Targets, object: Handle) -> Rna<Self> {
        let viewport = Viewport::from_context(e, t)?;
        let world = super::super::mesh_edit::object_world_dmat4(e,object)?.as_mat4();
        let world_to_local = world.inverse();
        if !world_to_local.is_finite() { return Err(ShimError::value("singular object transform")); }
        Ok(Self { size: viewport.size, world, world_to_local, inverse_view: viewport.inverse_view,
            perspective: viewport.is_perspective, viewport })
    }
    pub fn view_dir(&self) -> Vec3 { self.inverse_view.z_axis.truncate() }
    pub fn eye(&self)->Option<Vec3> {
        self.perspective.then(||self.world_to_local.transform_point3(self.inverse_view.w_axis.truncate()))
    }
    pub fn radius(&self, location: Vec3, pixels: f32) -> f32 {
        let z = self.screen(location).w.abs();
        let z = if z < 1e-6 { 1. } else { z };
        let scale = self.world.transform_vector3(Vec3::splat(0.5773502692)).length();
        (self.viewport.inverse_perspective.x_axis.truncate() * (2.*pixels*z/self.size.x)).length() / scale
    }
    pub fn ray(&self, p: Vec2) -> Option<(Vec3,Vec3)> {
        let (a, b) = self.viewport.ray(p)?;
        Some((self.world_to_local.transform_point3(a), self.world_to_local.transform_point3(b)))
    }
    pub fn screen(&self, local: Vec3) -> Vec4 { self.viewport.clip(self.world.transform_point3(local)) }
    pub fn brush_projection(&self,pixels:f32)->ba_sculpt::TextureProjection {
        ba_sculpt::TextureProjection{clip:self.viewport.perspective*self.world,viewport:self.size,pixels}
    }
    pub fn pixel(&self, clip: Vec4) -> Vec2 {
        if clip.w > f32::EPSILON { self.size * 0.5 * (Vec2::ONE + clip.truncate().truncate() / clip.w) }
        else { Vec2::ZERO }
    }
    pub fn win_to_world(&self, pixel: Vec2, depth: Vec3) -> Vec3 {
        let normal=self.view_dir();
        if self.perspective {
            let origin=self.inverse_view.w_axis.truncate();
            let ray=self.viewport.perspective_view_vector(pixel);
            origin+ray*((depth-origin).dot(normal)/ray.dot(normal)).abs()
        }else{
            let mut ndc = (2. * pixel / self.size) - Vec2::ONE;
            if self.viewport.camera.is_some() { ndc -= self.viewport.window.w_axis.truncate().truncate(); }
            let inv = self.viewport.inverse_perspective;
            let origin = inv.x_axis.truncate() * ndc.x + inv.y_axis.truncate() * ndc.y + self.inverse_view.w_axis.truncate();
            origin+normal*((depth-origin).dot(normal)/normal.length_squared())
        }
    }
    pub fn clips(&self, p: Vec3) -> bool {
        self.viewport.clipped(self.world.transform_point3(p))
    }
}


#[derive(Clone, Copy)]
struct Plane { direction: Vec3, offset: f32 }

impl Plane {
    fn from_world(view: &View, [p,q,r]: [Vec3;3], flip: bool) -> Self {
        // `normal_tri_v3`'s operand order, which fixes the rounding of thin triangles.
        let normal = (p-q).cross(q-r).normalize_or_zero();
        let local_normal = normalized_direction(view.world_to_local.transform_vector3(normal));
        let direction = if flip { -local_normal } else { local_normal };
        Self { direction, offset: -direction.dot(view.world_to_local.transform_point3(p)) }
    }
    fn distance(self, p: Vec3) -> f32 { self.direction.dot(p) + self.offset }
}

enum Shape {
    Box(Vec2, Vec2),
    Lasso { edges: Vec<[[i32;2];2]>, min_y: i32, max_y: i32 },
    Line { plane: Plane, sides: Option<[Plane; 2]> },
}

impl Shape {
    fn parse<const SHAPE: u8>(k: &Keywords, v: &View) -> Rna<Option<Self>> {
        let int = |key|operator_int(k,key,0);
        Ok(Some(match SHAPE {
            0 => {
                operator_bool(k, "wait_for_input", true)?;
                let a = Vec2::new(int("xmin")? as f32, int("ymin")? as f32);
                let b = Vec2::new(int("xmax")? as f32, int("ymax")? as f32);
                Self::Box(a,b)
            }
            2 => {
                let a = Vec2::new(int("xstart")? as f32,int("ystart")? as f32);
                let b = Vec2::new(int("xend")? as f32,int("yend")? as f32);
                let flip = operator_bool(k,"flip",false)? ^ !v.perspective;
                let segment = operator_bool(k,"use_limit_to_segment",false)?;
                let depth = normalized_direction(v.world_to_local.transform_vector3(v.view_dir()));
                let near = v.inverse_view.w_axis.truncate() + depth;
                let far = v.inverse_view.w_axis.truncate() + 10. * depth;
                let [p0,p1,p2,p3] = [v.win_to_world(a,near),v.win_to_world(a,far),v.win_to_world(b,far),v.win_to_world(b,near)];
                let normal = (p0-p1).cross(p1-p2).normalize_or_zero();
                let plane = Plane::from_world(v,[p0,p1,p2],flip);
                let sides = segment.then(|| [Plane::from_world(v,[p1,p0,p0+normal],false),Plane::from_world(v,[p3,p2,p3+normal],false)]);
                Self::Line { plane, sides }
            }
            _ => {
                if SHAPE == 1 {
                    operator_bool(k,"use_smooth_stroke",false)?;
                    number(k,"smooth_stroke_factor",0.75,0.5,0.99)?;
                    count(k,"smooth_stroke_radius",35,10,200)?;
                }
                let Some(path) = k.get("path") else { return Ok(None); };
                let path = path.as_array().ok_or_else(|| ShimError::rna_type("'path' expects a collection of mouse paths"))?;
                let mut points = Vec::with_capacity(path.len());
                for v in path {
                    let p = v.get("loc").and_then(Value::as_array).filter(|v|v.len()==2)
                        .ok_or_else(|| ShimError::value("each path element needs a two-component 'loc'"))?;
                    let co = |i:usize|p[i].as_f64().filter(|x|x.is_finite()).ok_or_else(|| ShimError::value("nonfinite gesture coordinate"));
                    points.push([co(0)? as i32, co(1)? as i32]);
                }
                if points.len() <= 1 { return Ok(None); }
                let min_y = points.iter().map(|p|p[1]).min().unwrap();
                let max_y = points.iter().map(|p|p[1]).max().unwrap();
                let mut edges = Vec::with_capacity(points.len());
                let mut a = *points.last().unwrap();
                for b in points {
                    if a[1] < b[1] { edges.push([a,b]); }
                    else if a[1] > b[1] { edges.push([b,a]); }
                    a = b;
                }
                Self::Lasso { edges, min_y, max_y }
            }
        }))
    }

    fn contains(&self, view: &View, p: Vec3) -> bool {
        match self {
            // Blender's planes of a point-sized box have zero normals and accept every position.
            Self::Box(lo,hi) if lo == hi => true,
            Self::Box(lo,hi) => {
                let clip = view.screen(p);
                let xy = view.pixel(clip);
                clip.w > 0. && xy.cmpge(*lo).all() && xy.cmple(*hi).all()
            }
            Self::Line { plane, sides } => plane.distance(p) > 0. && sides.is_none_or(|s|s.iter().all(|&p0|p0.distance(p)>0.)),
            Self::Lasso { edges, min_y, max_y } => {
                let p = view.pixel(view.screen(p)).as_ivec2();
                if p.y <= *min_y || p.y >= *max_y { return false; }
                let mut parity = false;
                for &[[x0,y0],[x1,y1]] in edges {
                    if y0 < p.y && p.y <= y1 {
                        let x = f64::from(x1) + (f64::from(p.y)-f64::from(y1))/(f64::from(y0)-f64::from(y1))*(f64::from(x0)-f64::from(x1));
                        parity ^= p.x >= x as i32;
                    }
                }
                parity
            }
        }
    }
}

pub(super) fn run<const ACTION: u8, const SHAPE: u8>(e: &mut NativeEngine, k: &Keywords, t: &Targets, _: &mut Vec<String>) -> Status {
    let h = object(e,t)?;
    let view = View::from_context(e,t,h)?;
    let Some(shape) = Shape::parse::<SHAPE>(k,&view)? else { return Ok("CANCELLED"); };
    let front = operator_bool(k,"use_front_faces_only",false)?;
    let data = e.value(h)?.follow("data").ok_or_else(||ShimError::missing("mesh data"))?;
    let symmetry = data.int("symmetry") as usize & 7;
    let world_normal = normalized_direction(view.world_to_local.transform_vector3(view.view_dir()));
    let mut g = e.mesh_geometry(h)?;
    let keyed = match e.sculpt_key_positions(h)? {
        Some(points) if points.len() == g.positions.len() => { g.positions = points; true }
        _ => false,
    };
    let passes = (0..=symmetry).filter(|i|i & !symmetry == 0).map(|i|Vec3::new(
        if i&1==0{1.}else{-1.},if i&2==0{1.}else{-1.},if i&4==0{1.}else{-1.}));
    let outside = ACTION == 1 && SHAPE != 2 && choice(k,"area","Inside", &["Inside","OUTSIDE"])? == "OUTSIDE";
    if ACTION == 1 && SHAPE == 2 { choice(k,"area","Inside", &["Inside","OUTSIDE"])?; }
    let affected = |p: Vec3,n: Vec3,s: Vec3| {
        !view.clips(p) && (!front || (n*s).dot(world_normal)>=0.) && (shape.contains(&view,p*s) != outside)
    };
    if ACTION == 2 {
        let mut sets = mesh::face_sets(e,h)?.unwrap_or_else(||vec![1;g.face_offsets.len().saturating_sub(1)]);
        let id = mesh::next_set(&sets)?;
        let mask = mesh::mask_data(e,h)?;
        let hidden = e.foreach_get_ints(h,"polygons","hide",1)?;
        for (f, offsets) in g.face_offsets.windows(2).enumerate() {
            if hidden[f] != 0 { continue; }
            let vs = &g.corner_verts[offsets[0] as usize..offsets[1] as usize];
            if vs.is_empty() || mask.as_ref().is_some_and(|m|1.-vs.iter().map(|&v|m[v as usize]).sum::<f32>()/(vs.len() as f32)<0.05) { continue; }
            let p = vs.iter().map(|&v|Vec3::from(g.positions[v as usize])).sum::<Vec3>() / vs.len() as f32;
            let n = if front { mesh::face_normal(&g.positions,vs) } else { Vec3::ZERO };
            if passes.clone().any(|s|affected(p,n,s)) { sets[f] = id; }
        }
        mesh::write_sets(e,h,&sets)?;
        return Ok("FINISHED");
    }
    let normals = if front { ba_sculpt::vertex_normals(&g.positions, &g.face_offsets, &g.corner_verts) } else { Vec::new() };
    let normal = |i| Vec3::from(normals.get(i).copied().unwrap_or([0.;3]));
    match ACTION {
        0 => {
            let (mode, value) = mesh::mask_value(k,1.)?;
            let mut values = mesh::mask_data(e,h)?.unwrap_or_else(||vec![0.;g.positions.len()]);
            let hidden = e.foreach_get_ints(h,"vertices","hide",1)?;
            for s in passes {
                for (i, (&p, val)) in g.positions.iter().zip(&mut values).enumerate() {
                    if hidden[i] == 0 && affected(Vec3::from(p), normal(i), s) {
                        *val = if mode == "INVERT" { 1. - *val } else { value };
                    }
                }
            }
            mesh::write_mask(e,h,&values)?;
        }
        1 => {
            let hide = choice(k,"action","HIDE", &["HIDE","SHOW"])? == "HIDE";
            let mut hidden = mesh::visibility_columns(e,h)?;
            for (i, &p) in g.positions.iter().enumerate() {
                if passes.clone().any(|s|affected(Vec3::from(p),normal(i),s)) { hidden[0][i] = i32::from(hide); }
            }
            mesh::write_visibility(e,h,&g,&[],hidden,false)?;
        }
        _ => {
            let Shape::Line { plane, .. } = shape else { unreachable!(); };
            let mask = mesh::mask_data(e,h)?;
            let hidden = e.foreach_get_ints(h,"vertices","hide",1)?;
            let toolsettings = e.value(t.scene(e)?)?.follow("toolsettings");
            let locked = toolsettings.and_then(|t|t.follow("sculpt")).map_or(0, |s|s.int("flags"));
            let free = Vec3::new(if locked&8==0{1.}else{0.},if locked&16==0{1.}else{0.},if locked&32==0{1.}else{0.});
            let mut rows = Vec::new();
            for (i,&p) in g.positions.iter().enumerate() {
                if hidden[i] != 0 { continue; }
                let mut p = Vec3::from(p);
                let f = 1. - mask.as_ref().map_or(0., |m|m[i]);
                for s in passes.clone() {
                    if affected(p,normal(i),s) {
                        let local = p * s;
                        let closest = local - plane.direction * plane.distance(local);
                        p += (closest - local) * (free * s) * f;
                    }
                }
                if p.to_array() != g.positions[i] {
                    let row = if keyed { p - Vec3::from(g.positions[i]) } else { p };
                    rows.push((i,row.to_array()));
                }
            }
            if keyed { e.sculpt_translate_keys(h,&rows)?; } else { e.mesh_patch_positions(h,&rows)?; }
        }
    }
    Ok("FINISHED")
}
