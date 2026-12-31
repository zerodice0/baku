//! EEVEE's view-facing, smooth-shaded point primitive. The position/radius
//! and attribute columns are borrowed from the snapshot; all points use the
//! same four faces of a unit octahedron, without expanding a mesh on the host.
use super::{Camera, Surface, SurfaceRaster, SurfaceSource, scene};
use crate::blend_bridge::{BlendSidecar, pointcloud_instances::{
    BAPCLD02_FLAG_SPLAT, BAPCLD02_FLAG_WORLD_SPACE, DecodedPointCloud, decode_bapcld02,
}};
use crate::dom::geom::bvh::BoxBvh;
use ba_scene_graph::{Id, Snapshot};
use glam::{Mat3, Mat4, Vec2, Vec3, Vec4};

const CAMERA: u32 = 1;
const SHADOW: u32 = 1 << 5;
const HIDE_CUBEMAP: i64 = 1 << 12;
const HIDE_PLANAR: i64 = 1 << 13;
const BLOCK: usize = 64;

#[derive(Clone, Copy)]
pub(super) enum RayPass { Shadow, Cubemap, Planar }

pub(super) fn random(index: usize) -> f32 {
    let n = index as u32;
    let n = ((n ^ 61) ^ (n >> 16)).wrapping_mul(9);
    let n = (n ^ (n >> 4)).wrapping_mul(0x27d4_eb2d);
    (n ^ (n >> 15)) as f32 / u32::MAX as f32
}

fn words<const N: usize>(bytes: &[u8], index: usize) -> [f32; N] {
    row(&bytes[index * N * 4..][..N * 4])
}

fn row<const N: usize>(bytes: &[u8]) -> [f32; N] {
    let (values, _) = bytes.as_chunks::<4>();
    std::array::from_fn(|i| f32::from_le_bytes(values[i]))
}

fn ordinary(data: &[u8]) -> Option<DecodedPointCloud<'_>> {
    if !data.starts_with(b"BAPCLD02") || data.get(40..44).is_none_or(|flags|
        u32::from_le_bytes(flags.try_into().unwrap()) & BAPCLD02_FLAG_SPLAT != 0)
    { return None; }
    decode_bapcld02(data)
}

fn transform(points: &DecodedPointCloud<'_>, t: [f32; 12]) -> Mat4 {
    if points.flags & BAPCLD02_FLAG_WORLD_SPACE != 0 { return Mat4::IDENTITY; }
    Mat4::from_cols(Vec4::new(t[0],t[4],t[8],0.), Vec4::new(t[1],t[5],t[9],0.),
        Vec4::new(t[2],t[6],t[10],0.), Vec4::new(t[3],t[7],t[11],1.))
}

#[derive(Clone, Copy)]
struct Bounds { min: Vec3, max: Vec3 }

impl Bounds {
    const EMPTY: Self = Self { min:Vec3::INFINITY,max:Vec3::NEG_INFINITY };

    fn add(&mut self, center: Vec3, radius: f32) {
        self.min = self.min.min(center-radius);
        self.max = self.max.max(center+radius);
    }

    fn finite(self) -> bool { self.min.is_finite() && self.max.is_finite() }
}

struct Shape { center: Vec3, basis: Mat3, radius: f32 }

impl Shape {
    fn new(center: Vec3, facing: Vec3, up: Vec3, radius: f32, reflected: bool) -> Self {
        let mut y = up.cross(facing).normalize_or_zero();
        if y == Vec3::ZERO { y = Vec3::X.cross(facing).normalize_or_zero(); }
        if y == Vec3::ZERO { y = Vec3::Y; }
        let sign = if reflected { -1. } else { 1. };
        let basis = Mat3::from_cols(y.cross(facing)*sign,y*sign,facing*sign);
        Self { center,basis,radius }
    }

    fn vertices(&self) -> [Vec3; 5] {
        let [x,y,z] = [self.basis.x_axis,self.basis.y_axis,self.basis.z_axis];
        [x,y,-x,-y,z].map(|n| self.center+n*self.radius)
    }

    fn hit(&self, origin: Vec3, ray: Vec3, near: f32, far: f32) -> Option<(f32, Vec3)> {
        let inverse = self.basis.transpose();
        let o = inverse*(origin-self.center);
        let d = inverse*ray;
        let mut best = far;
        let mut nearest = None;
        // Each facet obeys ±x ±y + z = radius in point space. Its
        // interpolated smooth normal is the direction from the point center.
        for x in [-1.,1.] {
            for y in [-1.,1.] {
                let n = Vec3::new(x,y,1.);
                let slope = d.dot(n);
                if slope == 0. { continue; }
                let t = (self.radius-o.dot(n))/slope;
                if t < near || t > best { continue; }
                let p = o+d*t;
                let tolerance = self.radius*4.*f32::EPSILON;
                if p.x*x >= -tolerance && p.y*y >= -tolerance && p.z >= -tolerance {
                    best = t;
                    nearest = Some(p);
                }
            }
        }
        nearest.map(|p| (best,(self.basis*p).normalize_or_zero()))
    }
}

pub(super) struct Cloud<'a> {
    points: DecodedPointCloud<'a>,
    world: Mat4,
    scale: f32,
    reflected: bool,
    group: u32,
    visibility: u32,
    object_flags: i64,
    local_bounds: Bounds,
    blocks: BoxBvh,
    block_indices: Vec<usize>,
}

impl Cloud<'_> {
    fn local_row(&self, index: usize) -> [f32; 4] { words(self.points.points_le,index) }

    pub(super) fn point(&self, index: usize) -> (Vec3, f32) {
        let [x,y,z,radius] = self.local_row(index);
        (self.world.transform_point3(Vec3::new(x,y,z)),radius*self.scale)
    }

    pub(super) fn local_center(&self, index: usize) -> Vec3 { Vec3::from_slice(&self.local_row(index)) }

    pub(super) fn attribute(&self, name: &str, index: usize) -> Option<Vec4> {
        let value = match name {
            "position" => self.local_center(index).extend(1.),
            "radius" => Vec3::splat(self.local_row(index)[3]).extend(1.),
            "random" if self.points.random_le.is_some() => Vec3::splat(words::<1>(self.points.random_le?,index)[0]).extend(1.),
            "velocity" if self.points.velocities_le.is_some() => Vec3::from_array(words(self.points.velocities_le?,index)).extend(1.),
            _ => {
                let a = self.points.attrs.iter().find(|a| a.name==name)?;
                let n = a.components as usize;
                let data = &a.values_le[index*n*4..][..n*4];
                match n {
                    1 => Vec3::splat(row::<1>(data)[0]).extend(1.),
                    2 => Vec2::from_array(row(data)).extend(0.).extend(1.),
                    3 => Vec3::from_array(row(data)).extend(1.),
                    4 => Vec4::from_array(row(data)),
                    _ => return None,
                }
            }
        };
        Some(value)
    }

    pub(super) fn bounds(&self) -> (Vec3, Vec3) {
        let Bounds { min,max } = self.local_bounds;
        ((min+max)*0.5,(max-min)*0.5)
    }
}

pub(super) struct Clouds<'a> { first_slot: usize, clouds: Vec<Cloud<'a>> }

pub(super) struct Hit { pub slot: usize, pub point: usize, pub t: f32, pub normal: Vec3 }

pub(super) type ShadowCoverage<'a> = dyn Fn(Vec3,Vec3,usize,usize) -> bool + Sync + 'a;

pub(super) fn shadow_coverage(alpha: f32, position: Vec3, index: usize) -> bool {
    alpha >= 1. || (alpha > 0. && alpha >= crate::blend_bridge::eval::node_noise::uint_to_float_01(
        crate::blend_bridge::eval::node_noise::hash4(position.x.to_bits(),position.y.to_bits(),position.z.to_bits(),index as u32)))
}

thread_local! {
    pub(super) static SHADOW_SCRATCH: std::cell::RefCell<super::program::Scratch> = Default::default();
}

impl<'a> Clouds<'a> {
    pub(super) fn new(snapshot: &Snapshot, sidecar: &BlendSidecar, first_slot: usize, points: Vec<DecodedPointCloud<'a>>) -> Self {
        if points.is_empty() { return Self { first_slot,clouds:Vec::new() }; }
        let owners: rustc_hash::FxHashSet<_> = points.iter().map(|points| points.entity).collect();
        let groups: rustc_hash::FxHashMap<_,_> = scene::entities(snapshot).enumerate()
            .filter(|(_,e)| owners.contains(&e.id)).map(|(i,e)| (e.id,(i as u32+1,e))).collect();
        let flags: rustc_hash::FxHashMap<_,_> = sidecar.blend().ids("OB").filter_map(|ob| {
            let id = sidecar.object_key(ob.old());
            owners.contains(&id).then(|| (id,ob.field("visibility_flag").or_else(|| ob.field("restrictflag"))
                .map_or(0,|flags| flags.int(""))))
        }).collect();
        let clouds = points.into_iter().filter_map(|points| {
            let (group,entity) = groups.get(&points.entity)?;
            let object_flags = flags.get(&points.entity).copied().unwrap_or_default();
            if entity.visibility == 0 || (entity.visibility & (CAMERA|SHADOW) == 0 && object_flags & (HIDE_CUBEMAP|HIDE_PLANAR) == (HIDE_CUBEMAP|HIDE_PLANAR))
                || crate::dom::render::is_volume_only_material(snapshot,points.material) { return None; }
            let world = transform(&points,entity.transform);
            let scale = ((world.x_axis.length_squared()+world.y_axis.length_squared()+world.z_axis.length_squared())/3.).sqrt();
            if !scale.is_finite() || scale == 0. { return None; }
            let mut local_bounds = Bounds::EMPTY;
            let mut block_indices = Vec::with_capacity(points.count.div_ceil(BLOCK));
            let blocks = BoxBvh::build(points.points_le.chunks(BLOCK*16).enumerate().filter_map(|(i,chunk)| {
                let mut block = Bounds::EMPTY;
                for point in chunk.chunks_exact(16) {
                    let [x,y,z,radius] = row(point);
                    let center = Vec3::new(x,y,z);
                    local_bounds.add(center,0.);
                    if radius > 0. {
                        let center = world.transform_point3(center);
                        // Allow the shadow view to move the cap away from the light by one radius.
                        let extent = radius*scale*2.;
                        if center.is_finite() && extent.is_finite() { block.add(center,extent); }
                    }
                }
                if !block.finite() { return None; }
                block_indices.push(i);
                Some((block.min.as_dvec3().to_array(),block.max.as_dvec3().to_array()))
            }));
            Some(Cloud { points,world,scale,reflected:world.determinant()<0.,group:*group,
                visibility:entity.visibility,object_flags,local_bounds,blocks,block_indices })
        }).collect();
        Self { first_slot,clouds }
    }

    pub(super) fn is_empty(&self) -> bool { self.clouds.is_empty() }

    pub(super) fn slots(&self) -> impl Iterator<Item = (Id,u32)> + '_ {
        self.clouds.iter().map(|cloud| (cloud.points.material,cloud.group))
    }

    pub(super) fn bounds(&self) -> impl Iterator<Item = (u32,(Vec3,Vec3))> + '_ {
        self.clouds.iter().map(|cloud| (cloud.group,cloud.bounds()))
    }

    pub(super) fn get(&self, slot: usize) -> Option<&Cloud<'a>> {
        self.clouds.get(slot.checked_sub(self.first_slot)?)
    }

    pub(super) fn source(&self, slot: usize, hit: SurfaceSource) -> Option<(&Cloud<'a>,usize)> {
        let cloud = self.get(slot)?;
        let point = hit.face as usize;
        (point < cloud.points.count).then_some((cloud,point))
    }

    pub(super) fn paint(&self, raster: &SurfaceRaster, camera: Camera, [width,height]: [usize; 2], offset: Vec2,
        clipping: &[Vec4], output: &mut [Surface], varying: &mut [Vec4], before: &[f32], excluded: &[bool],
        sources: &mut [SurfaceSource],
    ) {
        let perspective = matches!(camera.projection,super::Projection::Perspective { .. });
        let view = raster.world_to_view();
        let inverse = (!clipping.is_empty()).then(|| view.inverse());
        let (origin, direction) = raster.view_ray(0,0,offset);
        let (origin_x, direction_x) = raster.view_ray(1,0,offset);
        let (origin_y, direction_y) = raster.view_ray(0,1,offset);
        let (ray_x,ray_y) = (direction_x-direction,direction_y-direction);
        let (org_x,org_y) = (origin_x-origin,origin_y-origin);
        let extent = Vec2::new(width as f32,height as f32);
        let clip = |depth: f32| if perspective { 1. / depth } else { -depth };
        for (i, cloud) in self.clouds.iter().enumerate() {
            let slot = self.first_slot+i;
            if cloud.visibility & CAMERA == 0 || excluded.get(slot) == Some(&true) { continue; }
            for index in 0..cloud.points.count {
                let (center,radius) = cloud.point(index);
                let center = view.transform_point3(center);
                if radius <= 0. || !radius.is_finite() || !center.is_finite()
                    || -center.z+radius < camera.near || -center.z-radius > camera.far { continue; }
                let facing = if perspective { (-center).try_normalize().unwrap_or(Vec3::Z) } else { Vec3::Z };
                let shape = Shape::new(center,facing,Vec3::Y,radius,cloud.reflected);
                let vertices = shape.vertices();
                let (mut min,mut max) = (Vec2::INFINITY,Vec2::NEG_INFINITY);
                let mut include = |p| {
                    let p = raster.project_view_point(p).truncate()-offset;
                    min = min.min(p);
                    max = max.max(p);
                };
                for p in vertices { if !perspective || p.z <= -camera.near { include(p); } }
                if perspective && vertices.iter().any(|v| v.z > -camera.near) {
                    for i in 0..4 {
                        let p = vertices[i];
                        for q in [vertices[(i+1)%4],vertices[4]] {
                            if (p.z <= -camera.near) != (q.z <= -camera.near) {
                                include(p.lerp(q,(-camera.near-p.z)/(q.z-p.z)));
                            }
                        }
                    }
                }
                let (lo,hi) = (min.floor().clamp(Vec2::ZERO,extent),max.ceil().clamp(Vec2::ZERO,extent));
                for y in lo.y as usize..hi.y as usize {
                    let origin = origin+org_y*y as f32;
                    let ray = direction+ray_y*y as f32;
                    for x in lo.x as usize..hi.x as usize {
                        let j = y*width+x;
                        let o = origin+org_x*x as f32;
                        let d = ray+ray_x*x as f32;
                        let Some((t,n)) = shape.hit(o,d,camera.near,camera.far) else { continue; };
                        let depth = clip(t);
                        if depth <= output[j].reverse_depth() || before.get(j).is_some_and(|&b| depth >= b) { continue; }
                        let p = o+d*t;
                        if inverse.is_some_and(|inv| {
                            let w = inv.transform_point3(p).extend(1.);
                            clipping.iter().any(|plane| plane.dot(w) < 0.)
                        }) { continue; }
                        output[j] = Surface::raster_input(p,n,slot as u32,depth);
                        if let Some(v) = varying.get_mut(j) { *v = Vec4::ZERO; }
                        if let Some(source) = sources.get_mut(j) { *source = SurfaceSource { face:index as u32,weights:Vec3::ZERO }; }
                    }
                }
            }
        }
    }

    pub(super) fn ray(&self, origin: Vec3, d: Vec3, near: f32, far: f32, facing_origin: Option<Vec3>,
        up: Vec3, pass: RayPass, mut visible: impl FnMut(usize,u32) -> bool,
        mut accept: impl FnMut(Vec3,Vec3,usize,usize) -> bool,
    ) -> Option<Hit> {
        let ray_origin = origin.as_dvec3().to_array();
        let ray_direction = d.as_dvec3().to_array();
        let mut best = far;
        let mut hit = None;
        let shadow = matches!(pass,RayPass::Shadow);
        for (i, cloud) in self.clouds.iter().enumerate() {
            let slot = self.first_slot+i;
            let enabled = match pass {
                RayPass::Shadow => cloud.visibility & SHADOW != 0,
                RayPass::Cubemap => cloud.object_flags & HIDE_CUBEMAP == 0,
                RayPass::Planar => cloud.object_flags & HIDE_PLANAR == 0,
            };
            if !enabled || !visible(slot,cloud.group) { continue; }
            let blocked = cloud.blocks.ray_any(ray_origin,ray_direction,f64::from(best),|leaf| {
                let block = cloud.block_indices[leaf];
                for point in block*BLOCK..((block+1)*BLOCK).min(cloud.points.count) {
                    let (center,radius) = cloud.point(point);
                    if radius <= 0. || !radius.is_finite() || !center.is_finite() { continue; }
                    let facing = facing_origin.and_then(|p| (p-center).try_normalize()).unwrap_or(if shadow { d } else { -d });
                    let center = if shadow { center-facing*radius } else { center };
                    let shape = Shape::new(center,facing,up,radius,cloud.reflected);
                    let Some((t,normal)) = shape.hit(origin,d,near,best) else { continue; };
                    if !accept(origin+d*t,normal,slot,point) { continue; }
                    best = t;
                    hit = Some(Hit { slot,point,t,normal });
                    if shadow { return true; }
                }
                false
            });
            if blocked { break; }
        }
        hit
    }
}

struct Neighbor<'a> { points: Option<DecodedPointCloud<'a>>, world: Mat4 }

pub(super) struct Motion<'a> { neighbors: [rustc_hash::FxHashMap<Id,Neighbor<'a>>; 2] }

impl<'a> Motion<'a> {
    pub(super) fn new(clouds: &Clouds<'_>, snapshots: &'a [std::sync::Arc<Snapshot>;2]) -> Self {
        let neighbors = snapshots.each_ref().map(|snapshot| {
            let mut points: rustc_hash::FxHashMap<_,_> = scene::ids(snapshot,snapshot.root_record().assets)
                .filter_map(|id| ordinary(snapshot.asset(id)?)).map(|points| (points.entity,points)).collect();
            clouds.clouds.iter().filter_map(|cloud| {
                let id = cloud.points.entity;
                let entity = snapshot.entity(id)?;
                let points = points.remove(&id).filter(|p| p.count==cloud.points.count);
                let world = transform(points.as_ref().unwrap_or(&cloud.points),entity.transform);
                Some((id,Neighbor { points,world }))
            }).collect()
        });
        Self { neighbors }
    }

    pub(super) fn positions(&self, cloud: &Cloud<'_>, index: usize, p: Vec3) -> [Vec3; 2] {
        let local = cloud.local_center(index);
        let center = cloud.world.transform_point3(local);
        self.neighbors.each_ref().map(|neighbors| {
            let Some(other) = neighbors.get(&cloud.points.entity) else { return p; };
            let next = other.points.as_ref().map_or(local,|points| Vec3::from_slice(&words::<4>(points.points_le,index)));
            p+other.world.transform_point3(next)-center
        })
    }
}

#[cfg(test)]
#[test]
fn ordinary_points_match_workbench_coverage_and_supply_lit_surface_passes() -> crate::dom::Result<()> {
    use crate::dom::{Kind, NativeEngine, ResetSpec};
    use crate::preview_raster::Projection;

    let mut engine = NativeEngine::from_bytes(&ResetSpec { factory:false,..Default::default() }.encode()?)?;
    let scene = engine.active_scene()?;
    engine.set_ptr(scene,"world",None)?;
    engine.rna_set_bool("scene.render.film_transparent",true)?;
    engine.rna_set_str("scene.display.render_aa","OFF")?;

    let points = engine.create(Kind::PointCloud,"Two points")?;
    engine.pointcloud_upload(points,&[[-0.75,0.,0.],[0.75,0.,0.]],&[],
        &[("radius",&[0.37,0.62]),("tone",&[0.2,0.8])],None)?;
    engine.create_object("Two points",Some(points))?;

    let material = engine.create(Kind::Material,"Point tone")?;
    let tree = match engine.node_tree(material)? {
        Some(tree) => tree,
        None => engine.create_node_tree(material,"Shader Nodetree")?,
    };
    engine.set_bool(material,"use_nodes",true)?;
    for node in engine.nodes(tree)? { engine.remove_node(tree,node)?; }
    let attribute = engine.create_node(tree,"ShaderNodeAttribute","Tone")?;
    engine.set_str(attribute,"attribute_name","tone")?;
    let value = engine.create_output_socket(attribute,"NodeSocketFloat","Fac","Fac")?;
    let diffuse = engine.create_node(tree,"ShaderNodeBsdfDiffuse","Diffuse")?;
    let color = engine.create_input_socket(diffuse,"NodeSocketColor","Color","Color")?;
    engine.create_link(tree,attribute,value,diffuse,color)?;
    let bsdf = engine.create_output_socket(diffuse,"NodeSocketShader","BSDF","BSDF")?;
    let output = engine.create_node(tree,"ShaderNodeOutputMaterial","Material Output")?;
    let surface = engine.create_input_socket(output,"NodeSocketShader","Surface","Surface")?;
    engine.create_link(tree,diffuse,bsdf,output,surface)?;
    engine.append_material(points,material)?;

    let sun = engine.create(Kind::Light,"Sun")?;
    engine.set_str(sun,"type","SUN")?;
    engine.set_f64(sun,"energy",2.)?;
    engine.create_object("Sun",Some(sun))?;

    let camera = Camera { projection:Projection::Orthographic { height:4. },..Camera::default() };
    let workbench = engine.render_realtime_output(true,[48,48],0,false,Some(camera),None,|| false)?;
    let (render,passes) = engine.render_realtime_with_passes(false,[48,48],1,false,Some(camera),None,
        &[("normal","Normal")],None,None,|| false)?;
    let normal = &passes.iter().find(|(index,_)| *index == 0).expect("normal pass").1;
    assert!(render.depth.iter().zip(&workbench.depth).all(|(a,b)| a.is_finite() == b.is_finite()));
    let (left,right,background) = (24*48+15,24*48+33,24*48+24);
    for pixel in [left,right] {
        assert!((render.depth[pixel]-workbench.depth[pixel]).abs() < 1e-5);
        assert!(normal[pixel][2] > 0.95);
        assert!(render.linear[pixel][0] > 0.01);
    }
    assert!(render.linear[right][0] > 3.*render.linear[left][0]);
    assert!(render.depth[background].is_infinite());
    assert_eq!(normal[background],[0.;4]);
    Ok(())
}
