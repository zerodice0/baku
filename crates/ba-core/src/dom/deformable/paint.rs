use ba_blend::{Blend, Value, material::{ColorRamp,RampStop}, mesh::{Mesh, MeshDomain}};
use ba_softcpu::contact::{Tree, barycentric};
use glam::{IVec3, Mat4, Vec2, Vec3, Vec4};
use crate::blend_bridge::{DeformableFields, Particle, PhysicsFrame, PhysicsHistory, PhysicsParticles, ramp::Evaluator};
use std::{collections::HashMap, path::Path};

mod effects;
mod uv;

const JITTER: [[f32; 2]; 5] = [[0.,0.],[-0.2,-0.4],[0.2,0.4],[0.4,-0.2],[-0.4,0.3]];
const GAUSS: [f32;5] = [0.996849,0.596145,0.596145,0.596145,0.524141];
const GAUSS_TOTAL: f32 = 3.309425;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind { Paint, Displace, Weight, Wave }

#[derive(Clone, Copy)]
pub struct Options {
    pub kind: Kind,
    pub resolution: Option<u32>,
    pub start: i32,
    pub end: i32,
    pub substeps: u32,
    pub flags: i64,
    pub exr: bool,
    dry: f32,
    dissolve: f32,
    dry_threshold: f32,
    influence: f32,
    radius: f32,
    depth_clamp: f32,
    displacement: f32,
    depth_output: bool,
    wave_speed: f32,
    wave_damping: f32,
    wave_time: f32,
    wave_spring: f32,
    wave_smooth: f32,
    effect: i64,
    spread: f32,
    color_spread: f32,
    shrink: f32,
    drip_vel: f32,
    drip_acc: f32,
}

impl Options {
    pub fn new(s: Value<'_>) -> Self {
        Self {
            kind: match s.int("type") { 1 => Kind::Displace, 2 => Kind::Weight, 3 => Kind::Wave, _ => Kind::Paint },
            resolution: (s.int("format") == 2).then(|| s.int("image_resolution") as u32),
            start: s.int("start_frame") as i32, end: s.int("end_frame") as i32,
            flags: s.int("flags"), substeps: s.int("substeps") as u32, exr: s.int("image_fileformat") == 1,
            dry: s.int("dry_speed") as f32, dissolve: s.int("diss_speed") as f32, dry_threshold: s.float("color_dry_threshold"),
            influence: s.float("influence_scale"), radius: s.float("radius_scale"), depth_clamp: s.float("depth_clamp"),
            displacement: s.float("disp_factor"), depth_output: s.int("disp_type") == 1,
            wave_speed: s.float("wave_speed"), wave_damping: s.float("wave_damping"), wave_time: s.float("wave_timescale"),
            wave_spring: s.float("wave_spring"), wave_smooth: s.float("wave_smoothness"),
            effect: s.int("effect"), spread: s.float("spread_speed"), color_spread: s.float("color_spread_speed"),
            shrink: s.float("shrink_speed"), drip_vel: s.float("drip_vel"), drip_acc: s.float("drip_acc"),
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Pigment { dry: Vec4, wet: Vec4, wetness: f32, state: i16 }
#[derive(Clone, Copy, Default)]
struct Wave { height: f32, velocity: f32, intersection: f32, state: i8 }
#[derive(Clone, Copy)]
struct Sample { vertices: [usize;3], weights: [f32;3] }
impl Sample {
    fn vertex(i: usize) -> Self { Self { vertices: [i;3], weights: [1.,0.,0.] } }
    fn vec3(self, v: &[Vec3]) -> Vec3 {
        let [i,j,k] = self.vertices;
        let [a,b,c] = self.weights;
        v[i]*a + v[j]*b + v[k]*c
    }
}

struct Pixels {
    /// Pixel index -> simulation sample's first row; `usize::MAX` outside the UV mesh.
    indices: Vec<usize>,
    /// Compact sample indices in the image island's one-pixel margin.
    border: Vec<usize>,
    /// Original corner indices are needed for UV seams and initial byte color.
    initial_corners: Vec<[usize; 3]>,
    aa: usize,
}

enum SurfaceData { Paint(Vec<Pigment>), Scalar(Vec<f32>), Wave(Vec<Wave>,Vec<Wave>) }

pub struct Canvas {
    pub options: Options,
    data: SurfaceData,
    samples: Vec<Sample>,
    pixels: Option<Pixels>,
    topology: u64,
    uv_layer: Option<String>,
    wave_distances: Vec<f32>,
    positions: Vec<Vec3>,
    previous: Vec<Vec3>,
    normals: Vec<Vec3>,
    normal_scale: Vec<f32>,
    adjacency: Vec<usize>,
    offsets: Vec<usize>,
    boundary: Vec<bool>,
    world: Vec<Vec3>,
    normals_local: Vec<[f32; 3]>,
    normal_used: Vec<bool>,
    effects: effects::Buffers,
    smudge: Vec<Vec3>,
}

fn loop_triangles(mesh: &Mesh) -> Option<Vec<[usize;3]>> {
    let mut tris = Vec::new();
    let mut local = Vec::new();
    for (f,r) in mesh.face_offsets.windows(2).enumerate() {
        let vertices = mesh.face_verts(f)?;
        local.clear();
        ba_blend::triangulate::triangles(vertices.len(),|i| mesh.positions[vertices[i] as usize],&mut local).ok()?;
        tris.extend(local.iter().map(|t| t.map(|i| i+r[0] as usize)));
    }
    Some(tris)
}

type Links = (Vec<usize>, Vec<usize>, Vec<bool>);

fn uv_values<'a>(mesh: &'a Mesh, name: &str) -> &'a [[f32; 2]] {
    mesh.uv_maps.iter().find(|u| u.name == name).map_or(mesh.uvs.as_ref(), |u| &u.values)
}

fn topology(mesh: &Mesh, uv_layer: Option<&str>) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hash = DefaultHasher::new();
    mesh.positions.len().hash(&mut hash);
    mesh.edges.hash(&mut hash);
    mesh.corner_verts.hash(&mut hash);
    mesh.face_offsets.hash(&mut hash);
    if let Some(name) = uv_layer {
        for uv in uv_values(mesh, name) { uv.map(f32::to_bits).hash(&mut hash); }
    }
    hash.finish()
}

fn bake_uv(mesh: &Mesh, surface: Value<'_>, size: u32, aa: usize) -> Option<(Vec<Sample>, Pixels, Links)> {
    let size = size as usize;
    let count = size.checked_mul(size)?;
    if size == 0 { return None; }
    let name = surface.string("uvlayer_name");
    let uv = uv_values(mesh, &name);
    if uv.len() != mesh.corner_verts.len() || uv.is_empty() { return None; }
    let tris = loop_triangles(mesh)?;
    let mut hit = vec![(usize::MAX,usize::MAX);count];
    let offsets = [[0.5,0.5],[0.,0.],[1.,0.],[0.,1.],[1.,1.]];
    for (i,tri) in tris.iter().enumerate() {
        let points = tri.map(|j| Vec2::from_array(uv[j])*size as f32);
        let min = points[0].min(points[1]).min(points[2]).floor().as_ivec2();
        let max = points[0].max(points[1]).max(points[2]).ceil().as_ivec2();
        let plane = points.map(|v| v.extend(0.));
        if (points[1]-points[0]).perp_dot(points[2]-points[0]) == 0. { continue; }
        for y in (min.y-1).max(0)..max.y.min(size as i32) {
            for x in (min.x-1).max(0)..max.x.min(size as i32) {
                let key = &mut hit[x as usize+y as usize*size];
                let p = Vec2::new(x as f32,y as f32);
                for (rank,&offset) in offsets.iter().enumerate().take(key.0.min(5)) {
                    let w = barycentric((p+Vec2::from_array(offset)).extend(0.),plane);
                    if w.into_iter().all(|w| w >= 0.) { *key = (rank,i); break; }
                }
            }
        }
    }
    let mut samples = Vec::new();
    let mut indices = vec![usize::MAX;count];
    let mut initial_corners = Vec::new();
    let init = matches!(surface.int("init_color_type"), 2 | 3);
    let margin: Vec<_> = hit.iter().enumerate().map(|(p, &(_, i))| {
        if i != usize::MAX { return usize::MAX; }
        neighbors(p, size).find(|&q| hit[q].1 != usize::MAX).unwrap_or(usize::MAX)
    }).collect();
    let pixel_tri: Vec<_> = hit.iter().zip(&margin).map(|(&(_,i), &near)| {
        if near == usize::MAX { i } else { hit[near].1 }
    }).collect();
    drop(hit);
    let mut border = Vec::new();
    for (p,(&i, &near)) in pixel_tri.iter().zip(&margin).enumerate() {
        if i == usize::MAX { continue; }
        indices[p] = samples.len()/aa;
        if near != usize::MAX { border.push(indices[p]); }
        let tri = tris[i];
        if init { initial_corners.push(tri); }
        let plane = tri.map(|j| Vec2::from_array(uv[j]).extend(0.));
        let vertices = tri.map(|j| mesh.corner_verts[j] as usize);
        let xy = Vec2::new((p%size) as f32+0.5,(p/size) as f32+0.5);
        for &jitter in &JITTER[..aa] {
            let weights = barycentric(((xy+Vec2::from_array(jitter))/size as f32).extend(0.),plane);
            samples.push(Sample {vertices,weights});
        }
    }
    let adjacency = uv::adjacency(size, &tris, &mesh.corner_verts, uv, &pixel_tri, &margin, &indices, samples.len()/aa);
    Some((samples, Pixels {indices,border,initial_corners,aa}, adjacency))
}

fn neighbors(p: usize, size: usize) -> impl Iterator<Item = usize> {
    let x = (p%size) as isize;
    let y = (p/size) as isize;
    [(1,0),(0,1),(-1,0),(0,-1),(1,1),(-1,1),(-1,-1),(1,-1)].into_iter()
        .filter_map(move |(i,j)| {
            let a = x+i;
            let b = y+j;
            (a>=0 && b>=0 && a<size as isize && b<size as isize).then_some((a as usize).wrapping_add((b as usize).wrapping_mul(size)))
        })
}

fn vertex_links(mesh: &Mesh) -> Links {
    let n = mesh.positions.len();
    let mut offsets = vec![0; n+1];
    for &[i,j] in &mesh.edges {
        offsets[i as usize + 1] += 1;
        offsets[j as usize + 1] += 1;
    }
    for i in 0..n { offsets[i+1] += offsets[i]; }
    let mut adjacent = vec![0; offsets[n]];
    let mut cursor = offsets[..n].to_vec();
    for &[i,j] in &mesh.edges {
        let (i,j) = (i as usize, j as usize);
        adjacent[cursor[i]] = j;
        adjacent[cursor[j]] = i;
        cursor[i] += 1;
        cursor[j] += 1;
    }
    let mut boundary = vec![false; n];
    let mut edge_faces = HashMap::with_capacity(mesh.edges.len());
    for f in mesh.face_offsets.windows(2) {
        let v = &mesh.corner_verts[f[0] as usize..f[1] as usize];
        for (&i,&j) in v.iter().zip(v.iter().cycle().skip(1)) { *edge_faces.entry([i.min(j),i.max(j)]).or_insert(0) += 1; }
    }
    for ([i,j],n) in edge_faces { if n == 1 { boundary[i as usize]=true; boundary[j as usize]=true; } }
    (adjacent, offsets, boundary)
}

fn initial_colors(
    mesh: &Mesh, surface: Value<'_>, dir: &Path, samples: &[Sample], pixels: Option<&Pixels>, out: &mut [Pigment],
) {
    let name = surface.string("init_layername");
    match surface.int("init_color_type") {
        1 => {
            let rgb = Vec4::from_array(surface.floats::<4>("init_color"));
            for p in out { p.dry = rgb; }
        }
        2 => {
            let Some(sample) = surface.follow("init_texture").and_then(|tex| crate::blend_bridge::paint_texture(tex, dir)) else { return; };
            let uvs: &[[f32;2]] = mesh.uv_maps.iter().find(|v| v.name == name).map_or(mesh.uvs.as_ref(), |v| &v.values);
            if uvs.len() != mesh.corner_verts.len() { return; }
            let sample_uv = |uv: Vec2| sample((uv * 2. - Vec2::ONE).extend(0.));
            if let Some(pixels) = pixels {
                for (i, (p, &tri)) in out.iter_mut().zip(&pixels.initial_corners).enumerate() {
                    let [a,b,c] = tri.map(|i| Vec2::from_array(uvs[i]));
                    let [x,y,z] = samples[i * pixels.aa].weights;
                    p.dry = sample_uv(a*x+b*y+c*z);
                }
            } else if let Some(triangles) = loop_triangles(mesh) {
                for tri in triangles {
                    for i in tri.into_iter().rev() {
                        let c = sample_uv(uvs[i].into());
                        let p = &mut out[mesh.corner_verts[i] as usize];
                        if c.w > p.dry.w { p.dry = c; }
                    }
                }
            }
        }
        3 => {
            let Some(color) = mesh.colors.iter().find(|a| a.name == name && a.domain == MeshDomain::Corner) else { return; };
            if color.values.len() != mesh.corner_verts.len() { return; }
            let lookup = |i: usize| {
                let [r,g,b,a] = color.values[i];
                let srgb = |x: f32| if x <= 0.0031308 { 12.92*x } else { 1.055*x.powf(1./2.4)-0.055 };
                Vec4::new(srgb(r), srgb(g), srgb(b), a)
            };
            if let Some(pixels) = pixels {
                for (i, (p, &tri)) in out.iter_mut().zip(&pixels.initial_corners).enumerate() {
                    let [a,b,c] = tri.map(lookup);
                    let [x,y,z] = samples[i * pixels.aa].weights;
                    p.dry = a*x+b*y+c*z;
                }
            } else {
                for (i,&v) in mesh.corner_verts.iter().enumerate() { out[v as usize].dry = lookup(i); }
            }
        }
        _ => {}
    }
}

impl Canvas {
    pub(crate) fn new(mesh: &Mesh, surface: Value<'_>, world: Mat4, scale: Vec3, dir: &Path) -> Option<Self> {
        let options = Options::new(surface);
        let (samples, pixels, n, (adjacency, offsets, boundary)) = if let Some(size) = options.resolution {
            let aa = if options.flags & 2 != 0 { 5 } else { 1 };
            let (samples,pixels,links) = bake_uv(mesh,surface,size,aa)?;
            let n = samples.len()/aa;
            (samples,Some(pixels),n,links)
        } else {
            let n = mesh.positions.len();
            let linked = options.kind == Kind::Wave || options.kind == Kind::Paint && options.effect != 0 || options.flags & 2 != 0;
            ((0..n).map(Sample::vertex).collect(), None, n, if linked { vertex_links(mesh) } else { Links::default() })
        };
        if n == 0 { return None; }
        let data = match options.kind {
            Kind::Wave => SurfaceData::Wave(vec![Wave::default();n],vec![Wave::default();n]),
            Kind::Paint => {
                let mut values = vec![Pigment::default();n];
                initial_colors(mesh, surface, dir, &samples, pixels.as_ref(), &mut values);
                SurfaceData::Paint(values)
            }
            _ => SurfaceData::Scalar(vec![0.;n]),
        };
        let uv_layer = options.resolution.map(|_| surface.string("uvlayer_name").to_owned());
        let topology = topology(mesh, uv_layer.as_deref());
        let mut canvas = Self {
            options,data,pixels,positions:vec![Vec3::ZERO;samples.len()],samples,previous:vec![Vec3::ZERO;n],normals:vec![Vec3::Z;n],normal_scale:vec![1.;n],
            topology,uv_layer,wave_distances:Vec::new(),
            adjacency,offsets,boundary,world:vec![Vec3::ZERO;mesh.positions.len()],normals_local:vec![[0.; 3];mesh.positions.len()],
            normal_used:vec![false;mesh.positions.len()],
            effects: effects::Buffers::default(), smudge: Vec::new(),
        };
        if !canvas.update_samples(mesh, world, scale) { return None; }
        let aa = canvas.pixels.as_ref().map_or(1,|p|p.aa);
        for (i,p) in canvas.previous.iter_mut().enumerate() { *p = canvas.positions[i*aa]; }
        Some(canvas)
    }

    pub(crate) fn matches_topology(&self, mesh: &Mesh) -> bool {
        topology(mesh, self.uv_layer.as_deref()) == self.topology
    }

    pub fn update(&mut self, mesh: &Mesh, world: Mat4, scale: Vec3) -> bool {
        self.matches_topology(mesh) && self.update_samples(mesh, world, scale)
    }

    fn update_samples(&mut self, mesh: &Mesh, world: Mat4, scale: Vec3) -> bool {
        if ba_blend::mesh::vertex_normals_into(&mesh.positions, &mesh.corner_verts, &mesh.face_offsets,
            None, &mut self.normals_local, &mut self.normal_used).is_err() { return false; }
        for (out, &p) in self.world.iter_mut().zip(&mesh.positions) {
            *out = world.transform_point3(p.into());
        }
        let aa = self.pixels.as_ref().map_or(1, |p| p.aa);
        for (i, &sample) in self.samples.iter().enumerate() {
            self.positions[i] = sample.vec3(&self.world);
            if i % aa == 0 {
                let [a,b,c] = sample.vertices.map(|i| Vec3::from(self.normals_local[i]));
                let [u,v,w] = sample.weights;
                let normal = (a*u + b*v + c*w).normalize_or_zero();
                self.normals[i/aa] = world.transform_vector3(normal).normalize_or_zero();
                self.normal_scale[i/aa] = (normal * scale).length();
            }
        }
        if self.options.flags & (1<<8) != 0 && self.options.kind == Kind::Displace
            && let SurfaceData::Scalar(values) = &self.data {
            for (i,p) in self.positions.iter_mut().enumerate() { *p -= self.normals[i/aa]*(self.normal_scale[i/aa]*values[i/aa]*self.options.displacement); }
        }
        true
    }

    fn step(&mut self, brushes: &[Brush], dt: f32, gravity: Vec3, effect: impl FnMut(usize, Vec3) -> Vec3) {
        let options = self.options;
        let aa = self.pixels.as_ref().map_or(1,|p|p.aa);
        let border = self.pixels.as_ref().map_or(&[][..], |p| p.border.as_slice());
        match &mut self.data {
            SurfaceData::Paint(points) if options.flags & ((1<<9)|4) != 0 => {
                effects::each_pigment(points, |_, p| dry(p,options,dt));
            }
            SurfaceData::Scalar(points) if options.flags & 4 != 0 => {
                for p in points.iter_mut() { *p = dissolve(*p,options.dissolve,dt,options.flags&16!=0); }
            }
            _ => {}
        }
        let mut mix_uv_border = options.effect != 0;
        for brush in brushes {
            let smudge = brush.flags & (1<<8) != 0 && options.kind == Kind::Paint;
            mix_uv_border |= smudge;
            if smudge {
                self.smudge.resize(self.previous.len(), Vec3::ZERO);
                self.smudge.fill(Vec3::ZERO);
            }
            for i in 0..self.previous.len() {
                let center = self.positions[i*aa];
                let velocity = center-self.previous[i];
                if let Some(hit) = brush.particles.hit(center, velocity, brush.color) {
                    if smudge { self.smudge[i] = hit.relative * (hit.influence * options.influence); }
                    apply(&mut self.data, i, Hit { depth: hit.depth/self.normal_scale[i].max(f32::EPSILON), ..hit }, brush, options, dt);
                }
                if brush.source == 3 { continue; }
                let mut sum = Hit::default();
                let mut count = 0;
                let mut accum = |p: Vec3,factor: f32| {
                    if let Some(hit) = brush.hit(p,self.normals[i],options.radius,velocity) {
                        sum.influence += hit.influence*factor;
                        sum.depth += hit.depth*factor;
                        sum.color += hit.color;
                        if count == 0 { sum.relative=hit.relative; }
                        count+=1;
                    }
                };
                let total = if brush.source == 4 {
                    accum(center,1.);
                    1.
                } else if aa==5 {
                    for (p,factor) in self.positions[i*aa..(i+1)*aa].iter().zip(GAUSS) { accum(*p,factor); }
                    GAUSS_TOTAL
                } else if self.pixels.is_none() && options.flags&2 != 0 {
                    accum(center,1.);
                    for &j in &self.adjacency[self.offsets[i]..self.offsets[i+1]] { accum(center.lerp(self.positions[j], 1./3.), 1.); }
                    1.+(self.offsets[i+1]-self.offsets[i]) as f32
                } else {
                    accum(center,1.);
                    1.
                };
                if count == 0 || (sum.influence <= 0. && sum.depth <= 0.) { continue; }
                sum.influence = (sum.influence/total).clamp(0.,1.);
                sum.depth /= total*self.normal_scale[i].max(f32::EPSILON);
                sum.color /= count as f32;
                if smudge { self.smudge[i] = sum.relative * (sum.influence * options.influence); }
                apply(&mut self.data,i,sum,brush,options,dt);
            }
            if smudge && let SurfaceData::Paint(points) = &mut self.data {
                self.effects.smudge(points, &self.smudge, &self.positions, aa, &self.adjacency,
                    &self.offsets, border, brush.smudge_strength, dt);
            }
        }
        match &mut self.data {
            SurfaceData::Wave(waves, previous) => {
                wave_step(waves,previous,&self.positions,aa,&self.adjacency,&self.offsets,&self.boundary,&mut self.wave_distances,options,dt);
            }
            SurfaceData::Paint(points) if options.effect != 0 => {
                self.effects.step(points, options, dt, &self.positions, &self.previous, &self.world,
                    aa, &self.adjacency, &self.offsets, border, gravity, effect);
            }
            _ => {}
        }
        // Blender mixes island margins only when effects or smudge prepare
        // the distance adjacency. Otherwise these are ordinary brush samples.
        if mix_uv_border && let (Some(pixels), SurfaceData::Paint(points)) = (&self.pixels, &mut self.data) {
            for &i in &pixels.border {
                let adjacent = &self.adjacency[self.offsets[i]..self.offsets[i+1]];
                if adjacent.is_empty() { continue; }
                let (mut dry, mut wet, mut wetness) = (Vec4::ZERO, Vec4::ZERO, 0.);
                for &j in adjacent {
                    let p = points[j];
                    dry += (p.dry.truncate()*p.dry.w).extend(p.dry.w);
                    wet += (p.wet.truncate()*p.wet.w).extend(p.wet.w);
                    wetness += p.wetness;
                }
                let n = 1./adjacent.len() as f32;
                let unpack = |p: Vec4| if p.w == 0. { Vec4::ZERO } else { (p.truncate()/p.w).extend(p.w*n) };
                let p = &mut points[i];
                p.dry = unpack(dry);
                p.wet = unpack(wet);
                p.wetness = wetness*n;
            }
        }
        for (i,p) in self.previous.iter_mut().enumerate() { *p = self.positions[i*aa]; }
    }

    pub(crate) fn load_disk_points(&mut self, data: &[u8]) -> bool {
        let kind = match self.options.kind { Kind::Paint => 0, Kind::Displace => 1, Kind::Weight => 2, Kind::Wave => 3 };
        let Some(rows) = ba_blend::mesh::cache::parse_bphys_paint(data, kind, self.previous.len()) else {
            return false;
        };
        let read = |p: &[u8], i: usize| f32::from_le_bytes(p[i..i+4].try_into().unwrap());
        let color = |p: &[u8], i: usize| Vec4::from_array(std::array::from_fn(|j| read(p, i + 4*j)));
        match &mut self.data {
            SurfaceData::Paint(points) => for (p, r) in points.iter_mut().zip(rows.chunks_exact(40)) {
                *p = Pigment {
                    wet: color(r, 0), wetness: read(r, 16), dry: color(r, 24),
                    state: i16::from_le_bytes([r[20], r[21]]),
                };
            },
            SurfaceData::Scalar(points) => for (p, r) in points.iter_mut().zip(rows.chunks_exact(4)) {
                *p = read(r, 0);
            },
            SurfaceData::Wave(points, _) => for (p, r) in points.iter_mut().zip(rows.chunks_exact(16)) {
                *p = Wave { height: read(r,0), velocity: read(r,4), intersection: read(r,8), state: r[12] as i8 };
            },
        }
        true
    }

    pub(crate) fn disk_points(&self, out: &mut Vec<u8>) {
        out.clear();
        out.extend_from_slice(b"BPHYSICS");
        for n in [5u32, self.previous.len() as u32, 3] {
            out.extend_from_slice(&n.to_le_bytes());
        }
        out.extend_from_slice(b"1.01");
        let kind = match self.options.kind { Kind::Paint => 0u32, Kind::Displace => 1, Kind::Weight => 2, Kind::Wave => 3 };
        out.extend_from_slice(&kind.to_le_bytes());
        out.push(0);
        match &self.data {
            SurfaceData::Paint(points) => for p in points {
                for f in p.wet.to_array().into_iter().chain([p.wetness]) { out.extend_from_slice(&f.to_le_bytes()); }
                out.extend_from_slice(&p.state.to_le_bytes());
                out.extend_from_slice(&[0, 0]);
                for f in p.dry.to_array() { out.extend_from_slice(&f.to_le_bytes()); }
            },
            SurfaceData::Scalar(points) => for &f in points { out.extend_from_slice(&f.to_le_bytes()); },
            SurfaceData::Wave(points, _) => for p in points {
                for f in [p.height,p.velocity,p.intersection] { out.extend_from_slice(&f.to_le_bytes()); }
                out.extend_from_slice(&[p.state as u8, 0, 0, 0]);
            },
        }
    }

    pub(crate) fn vertex_frame(&self) -> VertexFrame {
        match &self.data {
            SurfaceData::Scalar(values) if self.options.kind == Kind::Weight => VertexFrame::Weight(values.clone()),
            SurfaceData::Scalar(values) => VertexFrame::Offset(self.normals_local.iter().zip(values)
                .map(|(&n, &depth)| Vec3::from(n) * (-depth * self.options.displacement)).collect()),
            SurfaceData::Wave(points, _) => VertexFrame::Offset(self.normals_local.iter().zip(points)
                .map(|(&n, p)| Vec3::from(n) * p.height).collect()),
            SurfaceData::Paint(points) => VertexFrame::Color(points.iter().map(|p| {
                let [r, g, b, a] = blend(p.dry, p.wet).to_array().map(quantize);
                [r, g, b, a, quantize(p.wetness)]
            }).collect()),
        }
    }

    pub fn image(&self, wet: bool) -> Option<Vec<f32>> {
        let pixels = self.pixels.as_ref()?;
        let mut rgba = vec![0.;pixels.indices.len().checked_mul(4)?];
        for (p,&i) in pixels.indices.iter().enumerate() {
            if i==usize::MAX { continue; }
            let color = match &self.data {
                SurfaceData::Paint(p) if wet => {
                    let v=p[i].wetness.min(1.); Vec4::new(v,v,v,1.)
                }
                SurfaceData::Paint(p) => {
                    let c=blend(p[i].dry,p[i].wet);
                    let premultiply = self.options.flags&8 != 0;
                    if self.options.exr && premultiply { (c.truncate()*c.w).extend(c.w) }
                    else if !self.options.exr && !premultiply && c.w > 0. && c.w < 1. {
                        (c.truncate()/c.w).extend(c.w)
                    } else { c }
                }
                SurfaceData::Scalar(v) => {
                    let d=if self.options.depth_clamp!=0. {v[i]/self.options.depth_clamp} else {v[i]};
                    let d=(if self.options.depth_output {d} else {0.5-d*0.5}).clamp(0.,1.);
                    Vec4::new(d,d,d,1.)
                }
                SurfaceData::Wave(w,_) => {
                    let h=if self.options.depth_clamp!=0. {w[i].height/self.options.depth_clamp} else {w[i].height};
                    let h=(0.5+h*0.5).clamp(0.,1.); Vec4::new(h,h,h,1.)
                }
            };
            let color = if self.options.exr { color } else {
                // Blender writes PNG bytes from the straight-alpha sRGB image buffer.
                let srgb = |x: f32| {
                    if x <= 0.0031308 { x * 12.92 } else { 1.055*x.powf(1./2.4) - 0.055 }
                };
                Vec3::new(srgb(color.x), srgb(color.y), srgb(color.z)).extend(color.w)
            };
            rgba[p*4..p*4+4].copy_from_slice(&color.to_array());
        }
        Some(rgba)
    }
}

/// Brushes are collected in scene order, once for the surface. Only the
/// evaluated mesh and transform change at each sample time.
pub struct Session<'a> {
    file: &'a Blend<'a>,
    dir: &'a Path,
    scene: Value<'a>,
    history: PhysicsHistory<'a>,
    emitters: HashMap<u64, PhysicsParticles<'a>>,
    fields: Option<DeformableFields<'a>>,
    surface: Value<'a>,
    object: u64,
    modifier: u64,
    pub(crate) state: State,
}

pub(crate) struct State {
    sources: Vec<(u64, u64, u64)>,
    brushes: Vec<Brush>,
    canvas: Canvas,
}

pub(crate) enum VertexFrame {
    Weight(Vec<f32>),
    Offset(Vec<Vec3>),
    Color(Vec<[u8; 5]>),
}

fn quantize(v: f32) -> u8 { (v.clamp(0., 1.) * 255. + 0.5) as u8 }

impl State {
    pub(crate) fn matches_topology(&self, mesh: &Mesh) -> bool {
        self.canvas.matches_topology(mesh)
    }
}

impl VertexFrame {
    pub(crate) fn apply(&self, mesh: &mut Mesh, surface: Value<'_>) -> bool {
        let n = mesh.positions.len();
        match self {
            Self::Weight(values) if values.len() == n => {
                if let Some(i) = mesh.vertex_groups.iter().position(|g| g == surface.string("output_name")) {
                    mesh.weights.resize_with(n, Vec::new);
                    for (weights, &value) in mesh.weights.iter_mut().zip(values) {
                        if let Some(weight) = weights.iter_mut().find(|w| w.0 == i as u32) { weight.1 = value; }
                        else if value != 0. { weights.push((i as u32, value)); }
                    }
                }
            }
            Self::Offset(values) if values.len() == n => {
                for (p, &offset) in mesh.positions.iter_mut().zip(values) {
                    *p = (Vec3::from(*p) + offset).to_array();
                }
                mesh.normals.clear();
                mesh.custom_normals = None;
            }
            Self::Color(values) if values.len() == n => {
                let linear = |i: u8| {
                    let v = f32::from(i) / 255.;
                    if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
                };
                for (wet, name) in [(false, surface.string("output_name")), (true, surface.string("output_name2"))] {
                    let Some(layer) = mesh.layers.iter_mut().find(|layer| layer.name == name && layer.domain == MeshDomain::Corner
                        && layer.data_type == ba_blend::mesh::ATTR_BYTE_COLOR) else { continue; };
                    let Some(dest) = mesh.colors.iter_mut().find(|a| a.domain == MeshDomain::Corner && a.name == name) else { continue; };
                    let bytes = std::sync::Arc::make_mut(&mut layer.data);
                    for ((rgba, bytes), &i) in dest.values.iter_mut().zip(bytes.chunks_exact_mut(4)).zip(&mesh.corner_verts) {
                        let [r, g, b, a, w] = values[i as usize];
                        let bytes_out = if wet { [w, w, w, 255] } else { [r, g, b, a] };
                        bytes.copy_from_slice(&bytes_out);
                        *rgba = [linear(bytes_out[0]), linear(bytes_out[1]), linear(bytes_out[2]), f32::from(bytes_out[3]) / 255.];
                    }
                }
            }
            _ => return false,
        }
        true
    }
}

impl<'a> Session<'a> {
    pub fn new(
        file: &'a Blend<'a>, dir: &'a Path, scene: Value<'a>, object: u64,
        modifier: u64, surface: Value<'a>,
    ) -> anyhow::Result<Self> {
        let mut history = PhysicsHistory::new(file, dir);
        let frame = history.sample(surface.int("start_frame") as f32)?;
        let mesh = frame.cage(file, object, modifier)?;
        let mut canvas = Canvas::new(&mesh, surface, frame.world(file, object), frame.scale(object), dir)
            .ok_or_else(|| anyhow::anyhow!("No UV data or no valid pixels in UV map"))?;
        let members = surface.follow("brush_group").or_else(|| scene.follow("master_collection"))
            .map(super::collection_objects);
        let mut sources = Vec::new();
        let mut brushes = Vec::new();
        for ob in file.objects() {
            if ob.old == object || members.as_ref().is_some_and(|set| !set.contains(&ob.old)) {
                continue;
            }
            let Some(m) = ob.modifiers.iter().find(|m| m.kind == "DYNAMIC_PAINT") else { continue; };
            let Some(data) = file.get(m.old).filter(|m| m.int("type") == 2 && m.int("modifier.mode") & 3 != 0) else { continue; };
            let Some(brush) = data.follow("brush") else { continue; };
            let mesh = brush_mesh(file, &frame, ob.old, m.old, brush)?;
            let world = frame.world(file, ob.old);
            if let Some(item) = Brush::new(brush, mesh.as_ref(), world, world.w_axis.truncate()) {
                sources.push((ob.old, m.old, brush.old()));
                brushes.push(item);
            }
        }
        if canvas.offsets.is_empty() && canvas.options.kind == Kind::Paint && brushes.iter().any(|brush| brush.flags & (1<<8) != 0) {
            (canvas.adjacency, canvas.offsets, canvas.boundary) = vertex_links(&mesh);
        }
        Ok(Self { file, dir, scene, history, emitters: HashMap::new(), fields: None, surface, object, modifier, state: State { sources, brushes, canvas } })
    }

    pub(crate) fn resume(
        file: &'a Blend<'a>, dir: &'a Path, scene: Value<'a>, object: u64, modifier: u64, surface: Value<'a>, state: State,
    ) -> Self {
        Self { file, dir, scene, history: PhysicsHistory::new(file, dir), emitters: HashMap::new(), fields: None, surface, object, modifier, state }
    }

    pub fn canvas(&self) -> &Canvas { &self.state.canvas }

    pub fn step(&mut self, number: i32) -> anyhow::Result<()> {
        let frame = self.history.sample(number as f32)?;
        let mesh = frame.cage(self.file, self.object, self.modifier)?;
        anyhow::ensure!(
            self.state.canvas.update(&mesh, frame.world(self.file, self.object), frame.scale(self.object)),
            "Dynamic Paint canvas topology changed during the bake"
        );
        let options = self.state.canvas.options;
        let substeps = if number == options.start { 0 } else { options.substeps };
        let dt = 1. / (substeps + 1) as f32;
        for sub in 1..=substeps {
            let time = number as f32 - 1. + sub as f32 * dt;
            let brush_frame = self.history.sample(time)?;
            self.paint(&brush_frame, time, dt)?;
        }
        self.paint(&frame, number as f32, dt)
    }

    fn paint(&mut self, frame: &PhysicsFrame, time: f32, dt: f32) -> anyhow::Result<()> {
        let radius = self.state.canvas.options.radius;
        for (&(object, modifier, settings), brush) in self.state.sources.iter().zip(&mut self.state.brushes) {
            let settings = self.file.get(settings).ok_or_else(|| anyhow::anyhow!("Missing Dynamic Paint brush"))?;
            let mesh = brush_mesh(self.file, frame, object, modifier, settings)?;
            let world = frame.world(self.file, object);
            let center = world.w_axis.truncate();
            if !brush.update(mesh.as_ref(), world, center) {
                *brush = Brush::new(settings, mesh.as_ref(), world, center)
                    .ok_or_else(|| anyhow::anyhow!("Invalid Dynamic Paint brush topology"))?;
            }
            if let Some(system) = settings.follow("psys")
                && let Some(part) = system.follow("part").filter(|p| p.int("type") != 2)
            {
                let emitter = match self.emitters.entry(system.old()) {
                    std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                    std::collections::hash_map::Entry::Vacant(entry) => {
                        let owner = self.file.object(object).ok_or_else(|| anyhow::anyhow!("Missing Dynamic Paint particle emitter"))?;
                        entry.insert(PhysicsParticles::new(self.file, self.dir, owner, system))
                    }
                };
                emitter.sample(time, |points| brush.particles.rebuild(points, settings, part, radius))?;
            }
        }
        let canvas = &mut self.state.canvas;
        let brushes = &self.state.brushes;
        if canvas.options.effect & 2 != 0 && canvas.options.kind == Kind::Paint {
            let weights = self.surface.follow("effector_weights");
            let gravity = super::gravity(self.scene, weights) * weights.map_or(1., |s| s.floats::<1>("weight")[0]) * 0.1;
            let fields = self.fields.get_or_insert_with(|| {
                let members = crate::blend_bridge::members(self.scene);
                let sources = frame.objects().filter(|o| members.as_ref().is_none_or(|members| members.contains(&o.old)));
                DeformableFields::new(self.file, self.object, weights, sources, self.dir, &mut Vec::new())
            });
            fields.prepare_at(self.file, frame, time)?;
            canvas.step(brushes, dt, gravity, |i, p| fields.sample(i, p, Vec3::ZERO, true).0);
        } else {
            canvas.step(brushes, dt, Vec3::ZERO, |_, _| Vec3::ZERO);
        }
        Ok(())
    }

}

fn brush_mesh(
    file: &Blend<'_>, frame: &PhysicsFrame, object: u64, modifier: u64, settings: Value<'_>,
) -> anyhow::Result<Option<Mesh>> {
    if matches!(settings.int("collision"), 3 | 4) {
        return Ok(None);
    }
    frame.cage(file, object, modifier).map(Some)
}

fn blend(dst: Vec4,src: Vec4) -> Vec4 {
    let a = dst.w*(1.-src.w)+src.w;
    if a!=0. { ((dst.truncate()*(dst.w*(1.-src.w))+src.truncate()*src.w)/a).extend(a) } else { Vec4::ZERO }
}

fn dissolve(v: f32,time: f32,dt: f32,log: bool) -> f32 {
    if log { v*0.001_f32.powf(1./(1.2*time/dt)) } else { (v-dt/time).max(0.) }
}

fn dry(p: &mut Pigment,s: Options,dt: f32) {
    if s.flags&(1<<9)!=0 && p.wetness>=0.001 {
        let old=p.wetness;
        p.wetness=dissolve(old,s.dry,dt,s.flags&32!=0);
        if p.wetness<s.dry_threshold {
            p.dry.w = p.dry.w.clamp(0., 1.);
            p.wet.w = p.wet.w.clamp(0., 1.);
            let c=blend(p.dry,p.wet);
            p.wet.w *= p.wetness/old;
            let a=(c.w-p.wet.w)/(1.-p.wet.w);
            p.dry = if a>0. { ((c.truncate()*c.w-p.wet.truncate()*p.wet.w)/(a*(1.-p.wet.w))).extend(a) } else { p.dry.truncate().extend(a) };
        }
        p.state = 1;
    } else if s.flags&(1<<9)!=0 && p.state>0 {
        p.dry=blend(p.dry,p.wet);
        p.wet.w=0.;
        p.wetness=0.;
        p.state=0;
    }
    if s.flags&4!=0 {
        p.dry.w=dissolve(p.dry.w,s.dissolve,dt,s.flags&16!=0);
        p.wet.w=dissolve(p.wet.w,s.dissolve,dt,s.flags&16!=0);
    }
}

fn apply(data: &mut SurfaceData,i: usize,hit: Hit,b: &Brush,s: Options,dt: f32) {
    let mut strength = (hit.influence*s.influence*b.alpha).clamp(0.,1.);
    let mut depth = hit.depth*s.influence;
    let mut rgb=hit.color;
    if b.flags&(7<<9)!=0 && let Some(ramp)=&b.vel_ramp {
        let c=Vec4::from_array(ramp.sample((hit.relative.length()/b.max_velocity).clamp(0.,1.)));
        if b.flags&(1<<9)!=0 { strength*=c.w; }
        if b.flags&(1<<10)!=0 { rgb=c.truncate(); }
        if b.flags&(1<<11)!=0 { depth*=c.w; }
    }
    let absolute=b.flags&4!=0;
    let erase=b.flags&8!=0;
    match data {
        SurfaceData::Paint(p) => {
            let p=&mut p[i];
            let wet=b.wetness*strength;
            if !erase {
                let mix=blend(p.wet,rgb.extend(strength*if absolute {1.} else {dt}));
                p.wet=if absolute { mix.truncate().extend(p.wet.w.max(strength)) } else {mix};
                p.wetness=(if absolute { p.wetness.max(wet) } else { let w=wet.clamp(0.,1.); p.wetness*(1.-w)+w }).max(0.001);
                p.state = 2;
            } else {
                if absolute {
                    let a=p.dry.w.max(p.wet.w);
                    if a>1.-strength { let f=(1.-strength)/a; p.dry.w*=f; p.wet.w*=f; }
                } else { p.dry.w=(p.dry.w-strength*dt).max(0.); p.wet.w=(p.wet.w-strength*dt).max(0.); }
                p.wetness=p.wetness.min((1.-wet)*p.wet.w);
            }
        }
        SurfaceData::Scalar(v) => {
            let old=v[i];
            if s.kind==Kind::Displace && s.flags&(1<<8)!=0 { depth+=old; }
            if s.depth_clamp!=0. { depth=depth.clamp(-s.depth_clamp,s.depth_clamp); }
            v[i]=if erase { (old*(1.-strength)).max(0.) } else { old.max(if s.kind==Kind::Weight {strength} else {depth}) };
        }
        SurfaceData::Wave(w,_) => {
            let p=&mut w[i];
            if b.wave_clamp!=0. { depth=depth.clamp(-b.wave_clamp,b.wave_clamp); }
            let change=-depth-p.intersection;
            p.intersection=-depth;
            p.state=-1;
            let h=-depth*b.wave_factor;
            if (b.wave_factor>0.&&p.height>h)||(b.wave_factor<0.&&p.height<h) {
                match b.wave_type { 0=>{p.height=h;p.state=1;p.velocity=0.;},1=>p.velocity=h,2=>p.state=2,_=>{if change<0. {p.height+=change*b.wave_factor;}} }
            }
        }
    }
}

fn wave_step(w: &mut [Wave],previous: &mut [Wave],positions: &[Vec3],aa: usize,adj: &[usize],off: &[usize],boundary: &[bool],distances: &mut Vec<f32>,s: Options,dt: f32) {
    if adj.is_empty() { return; }
    let mut min=Vec3::splat(f32::INFINITY);
    let mut max=Vec3::splat(f32::NEG_INFINITY);
    for &p in positions { min=min.min(p); max=max.max(p); }
    let dimension=(max-min).max_element();
    if dimension<=0. { return; }
    let scale=5./dimension;
    let mut avg=0_f64;
    distances.clear();
    for i in 0..w.len() {
        for &j in &adj[off[i]..off[i+1]] {
            let distance = positions[i*aa].distance(positions[j*aa]);
            distances.push(distance * scale);
            avg += f64::from(distance);
        }
    }
    avg *= scale as f64 / adj.len() as f64;
    let steps=((dt*s.wave_time/24.) as f64/(avg/s.wave_speed as f64/3.)).ceil().clamp(1.,20.) as u32;
    let time=dt*s.wave_time/steps as f32;
    let h=time/24.;
    let min_dist=s.wave_speed*h*1.5;
    let damping=(1.-s.wave_damping).powf(time);
    let slope=if s.wave_smooth>=0.01 {0.5/s.wave_smooth} else {0.};
    for step in 0..steps {
        previous.copy_from_slice(w);
        for i in 0..w.len() {
            let p=&mut w[i];
            if p.state>0 { continue; }
            {
                let mut distance=0.;
                let mut height=0.;
                let mut count=0;
                let mut inner_height=0.;
                let mut inner_count=0;
                let mut force=0.;
                for (&j,&d) in adj[off[i]..off[i+1]].iter().zip(&distances[off[i]..off[i+1]]) {
                    if d==0.||previous[j].state>0 {continue;}
                    let d=d.max(min_dist);
                    distance+=d; height+=previous[j].height; count+=1;
                    if !boundary[j] {inner_height+=previous[j].height;inner_count+=1;}
                    force+=(previous[j].height-p.height)/(d*d);
                }
                let d=if count>0 {distance/count as f32} else {0.};
                if s.flags&(1<<7)!=0&&boundary[i] {
                    let mean=if inner_count>0 {inner_height/inner_count as f32} else {0.};
                    if d+h*s.wave_speed>0. {p.height=(h*s.wave_speed*mean+p.height*d)/(d+h*s.wave_speed);}
                } else {
                    if d>0. {force-=p.height*s.wave_spring/(d*d)/2.;}
                    p.velocity=(p.velocity+force*h*s.wave_speed*s.wave_speed)*damping;
                    p.height+=p.velocity*h;
                    if d>0.&&slope>0. {let mean=height/count as f32; p.height=p.height.clamp(mean-slope*d,mean+slope*d);}
                }
            }
            if step+1==steps {if p.state==0 {p.intersection=0.;} p.state=0;}
        }
    }
}

#[derive(Default)]
struct Hit { influence:f32, depth:f32, color:Vec3, relative:Vec3 }

#[derive(Default)]
struct ParticleGrid {
    heads: HashMap<IVec3, usize>,
    rows: Vec<ParticleSample>,
    range: f32,
    smooth: f32,
    varied: bool,
}

struct ParticleSample {
    position: Vec3,
    displacement: Vec3,
    radius: f32,
    next: Option<usize>,
}

impl ParticleGrid {
    fn rebuild(&mut self, particles: &[Particle], brush: Value<'_>, part: Value<'_>, scale: f32) {
        self.heads.clear();
        self.rows.clear();
        let individual = brush.int("flags") & 1 != 0;
        let solid = scale * if individual { part.float("size") } else { brush.float("particle_radius") };
        self.smooth = scale * brush.float("particle_smooth");
        self.range = solid + self.smooth;
        self.varied = individual && part.float("randsize") > 0.;
        if self.range <= 0. { return; }
        let step = 0.04 * part.float("timetweak");
        let flags = part.int("flag");
        for p in particles {
            if !p.alive.visible(flags) || !p.position.is_finite() { continue; }
            let cell = (p.position / self.range).floor().as_ivec3();
            let next = self.heads.insert(cell, self.rows.len());
            self.rows.push(ParticleSample {
                position: p.position, displacement: p.velocity * step,
                radius: if individual { p.size } else { solid }, next,
            });
        }
    }

    fn hit(&self, point: Vec3, velocity: Vec3, color: Vec3) -> Option<Hit> {
        if self.rows.is_empty() { return None; }
        let origin = (point / self.range).floor().as_ivec3();
        let mut best = None;
        let mut best_rank = self.range;
        for z in -1..=1 {
            for y in -1..=1 {
                for x in -1..=1 {
                    let mut next = self.heads.get(&(origin + IVec3::new(x,y,z))).copied();
                    while let Some(i) = next {
                        let particle = &self.rows[i];
                        let distance = particle.position.distance(point);
                        let radius = particle.radius + self.smooth;
                        let rank = if self.varied { distance - particle.radius } else { distance };
                        if distance <= self.range && distance < radius && rank < best_rank {
                            best_rank = rank;
                            best = Some((particle, distance, radius));
                        }
                        next = particle.next;
                    }
                }
            }
        }
        let (p, distance, radius) = best?;
        let excess = (distance - p.radius).max(0.);
        let influence = if self.smooth > 0. {1. - excess/self.smooth} else {1.};
        (influence > 0.001).then(|| Hit {
            influence, color, depth: ((radius-distance)/radius).sqrt()*radius,
            relative: p.displacement-velocity,
        })
    }
}

pub struct Brush {
    particles: ParticleGrid,
    center: Vec3,
    old_center: Vec3,
    vertices: Vec<Vec3>,
    previous: Vec<Vec3>,
    faces: Vec<[u32;3]>,
    tree: Tree,
    average_normal: Vec3,
    flags: i64,
    source: i64,
    direction: i64,
    falloff: i64,
    radius: f32,
    color: Vec3,
    alpha: f32,
    wetness: f32,
    wave_type: i64,
    wave_factor: f32,
    wave_clamp: f32,
    max_velocity: f32,
    smudge_strength: f32,
    ramp: Option<Evaluator>,
    vel_ramp: Option<Evaluator>,
}

fn ramp(r: Value<'_>) -> Option<Evaluator> {
    let data=r.field("data")?;
    let stops=(0..r.int("tot") as usize).filter_map(|i| {
        let s=data.at(i)?;
        let pos=s.float("pos");
        Some(RampStop{pos,position:pos,color:[s.float("r"),s.float("g"),s.float("b"),s.float("a")]})
    }).collect();
    Evaluator::new(&ColorRamp {old:0,name:String::new(),storage_old:r.old(),interpolation:r.int("ipotype") as u8,hue_interpolation:r.int("ipotype_hue") as u8,color_mode:r.int("color_mode") as u8,active:0,stops}).ok()
}

impl Brush {
    pub fn new(settings:Value<'_>,mesh: Option<&Mesh>,world:Mat4,center:Vec3) -> Option<Self> {
        let (vertices,faces) = if let Some(mesh)=mesh {
            (mesh.positions.iter().map(|&p|world.transform_point3(p.into())).collect::<Vec<_>>(),super::triangles(mesh)?)
        } else { (Vec::new(),Vec::new()) };
        let tree=Tree::new(&vertices,&faces);
        let average_normal=faces.iter().map(|f| {
            let [a,b,c]=f.map(|i|vertices[i as usize]);
            (b-a).cross(c-a).normalize_or_zero()
        }).sum::<Vec3>().normalize_or_zero();
        Some(Self {particles: ParticleGrid::default(),center,old_center:center,previous:vertices.clone(),vertices,faces,tree,average_normal,
            flags:settings.int("flags"),source:settings.int("collision"),direction:settings.int("ray_dir"),falloff:settings.int("proximity_falloff"),
            radius:settings.float("paint_distance"),color:Vec3::new(settings.float("r"),settings.float("g"),settings.float("b")),alpha:settings.float("alpha"),wetness:settings.float("wetness"),
            wave_type:settings.int("wave_type"),wave_factor:settings.float("wave_factor"),wave_clamp:settings.float("wave_clamp"),max_velocity:settings.float("max_velocity"),
            smudge_strength:settings.float("smudge_strength"),
            ramp:settings.follow("paint_ramp").and_then(ramp),vel_ramp:settings.follow("vel_ramp").and_then(ramp),
        })
    }

    pub fn update(&mut self,mesh: Option<&Mesh>,world:Mat4,center:Vec3) -> bool {
        self.old_center=self.center; self.center=center;
        if let Some(mesh)=mesh {
            if self.vertices.len()!=mesh.positions.len() {return false;}
            std::mem::swap(&mut self.vertices,&mut self.previous);
            for (x,&p) in self.vertices.iter_mut().zip(&mesh.positions) {*x=world.transform_point3(p.into());}
            self.tree.refit(&self.vertices,&self.vertices,&self.faces);
            if self.flags & 32 != 0 && self.direction == 1 {
                self.average_normal = self.faces.iter().map(|f| {
                    let [a,b,c] = f.map(|i| self.vertices[i as usize]);
                    (b-a).cross(c-a).normalize_or_zero()
                }).sum::<Vec3>().normalize_or_zero();
            }
        }
        true
    }

    fn hit(&self,p:Vec3,n:Vec3,radius:f32,canvas_vel:Vec3) -> Option<Hit> {
        let radius=radius*self.radius;
        if self.source==4 {
            if radius<=0. {return None;}
            let d=p.distance(self.center);
            if d>radius {return None;}
            let strength=if self.falloff==0 {1.} else {(1.-d/radius).clamp(0.,1.)};
            if strength<0.001 {return None;}
            let (influence,color)=self.falloff(strength,false);
            return Some(Hit {influence,color,depth:((radius-d)/radius).sqrt()*radius,relative:self.center-self.old_center-canvas_vel});
        }
        let p=p+Vec3::splat(0.001);
        let mut volume=None;
        if self.source==0||self.source==2 {
            let dir=-n;
            if let Some((face,d))=self.tree.ray(&self.vertices,&self.faces,p,dir,f32::INFINITY) {
                let [a,b,c]=self.faces[face].map(|i|self.vertices[i as usize]);
                if dir.dot((b-a).cross(c-a))>=0. && let Some((_,other))=self.tree.ray(&self.vertices,&self.faces,p,-dir,f32::INFINITY) {
                    volume=Some((face,p-dir*other,d));
                }
            }
        }
        let inner=self.flags&64!=0&&self.source==2;
        let negate=self.flags&128!=0&&self.source==2;
        let mut result=None;
        if (self.source==1||self.source==2)&&(volume.is_none()||inner)&&radius>0. {
            if inner&&volume.is_none() {return None;}
            let hit=if self.flags&32==0 {
                self.tree.nearest(&self.vertices,&self.faces,p,radius)
            } else {
                let ray=match self.direction {0=>n,1=>self.average_normal,_=>Vec3::Z};
                self.tree.ray(&self.vertices,&self.faces,p,ray,radius).map(|(i,d)|(i,p+ray*d,d))
            };
            if let Some((face,point,dist))=hit {
                let ratio=(dist/radius).clamp(0.,1.);
                let strength=if inner&&!negate {ratio} else {1.-ratio};
                let (influence,color)=self.falloff(strength,inner&&!negate);
                let (face,point,depth)=volume.unwrap_or((face,point,0.));
                result=Some((face,point,influence,color,depth));
            }
        }
        let (face,point,influence,color,depth)=result.or_else(|| volume.map(|(f,p,d)|(f,p,if negate {0.} else {1.},self.color,d)))?;
        let ids=self.faces[face].map(|i|i as usize);
        let w=barycentric(point,ids.map(|i|self.vertices[i]));
        let velocity=ids.into_iter().zip(w).map(|(i,w)|(self.vertices[i]-self.previous[i])*w).sum::<Vec3>();
        Some(Hit {influence,color,depth,relative:velocity-canvas_vel})
    }

    fn falloff(&self,strength:f32,inverse:bool)->(f32,Vec3) {
        match self.falloff {
            0 => (if inverse {0.} else {1.},self.color),
            2 => self.ramp.as_ref().map_or((strength,self.color),|r| {
                let c=Vec4::from_array(r.sample(1.-strength));
                (c.w,if self.flags&16!=0 {self.color} else {c.truncate()})
            }),
            _ => (strength,self.color),
        }
    }
}
