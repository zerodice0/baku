use glam::{Quat,Vec3};
use rayon::prelude::*;
use std::collections::BTreeMap;
use super::stroke_brushes::{Dab,project_plane};

#[path="filter_mesh.rs"]
mod filter_mesh;
#[path="stroke_fair.rs"]
mod stroke_fair;
#[path="brush_texture.rs"]
mod brush_texture;
pub use brush_texture::{BrushTexture,TextureDab,TextureProjection,TextureSampling};
#[path="stroke_boundary.rs"]
pub(super) mod stroke_boundary;
#[path="stroke_grid.rs"]
mod stroke_grid;
pub use stroke_boundary::BoundaryBrush;
#[path="stroke_pose.rs"]
mod stroke_pose;
pub use stroke_pose::PoseBrush;
pub use filter_mesh::*;
#[path="filter_cloth.rs"]
mod filter_cloth;
pub use filter_cloth::*;
#[path="expand.rs"]
mod expand;
pub use expand::*;
#[path="stroke_color.rs"]
mod stroke_color;
pub use stroke_color::{ColorPaint,PaintTint};
use stroke_color::{ColorDab,ColorStroke};
#[path="stroke_automask.rs"]
mod stroke_automask;
pub use stroke_automask::StrokeAutomask;
use stroke_automask::AutoMask;

#[derive(Clone, Copy)]
struct Bounds { min: Vec3, max: Vec3 }
impl Bounds {
    fn empty() -> Self { Self { min:Vec3::splat(f32::INFINITY), max:Vec3::splat(f32::NEG_INFINITY) } }
    fn point(self, p: Vec3) -> Self { Self { min:self.min.min(p), max:self.max.max(p) } }
    fn union(self, r: Self) -> Self { Self { min:self.min.min(r.min), max:self.max.max(r.max) } }
    fn ray_entry(self, origin: Vec3, direction: Vec3, mut far: f32) -> Option<f32> {
        let mut near=0.0_f32;
        for i in 0..3 {
            if direction[i]==0. {
                if origin[i]<self.min[i] || origin[i]>self.max[i] {return None;}
            } else {
                let a=(self.min[i]-origin[i])/direction[i];
                let b=(self.max[i]-origin[i])/direction[i];
                near=near.max(a.min(b));
                far=far.min(a.max(b));
            }
            if near>far {return None;}
        }
        Some(near)
    }
    fn intersects(self, p: Vec3, radius: f32, tube: Option<Vec3>) -> bool {
        if let Some(axis) = tube {
            let center = (self.min + self.max) * 0.5;
            let r = ((self.max - self.min) * 0.5).length();
            let d = center-p;
            (d-axis*d.dot(axis)).length_squared() <= (radius+r)*(radius+r)
        } else {
            p.distance_squared(p.clamp(self.min,self.max)) <= radius*radius
        }
    }
}

#[derive(Clone,Copy)]
struct Node {
    bounds: Bounds,
    parent: usize,
    /// In an inner node `a` and `b` are its children; in a leaf they delimit its vertex range.
    a: usize,
    b: usize,
    leaf: bool,
    dirty: bool,
}

struct Index {
    nodes: Vec<Node>,
    order: Vec<u32>,
    leaves: Vec<u32>,
}

impl Index {
    fn new(positions: &[[f32;3]]) -> Self {
        Self::from_bounds(positions.len(),|i| {
            let point=positions[i].into();
            Bounds{min:point,max:point}
        },|i,axis|positions[i][axis])
    }
    fn from_bounds(len:usize,bounds:impl Fn(usize)->Bounds+Sync,center:impl Fn(usize,usize)->f32+Sync)->Self {
        let presorted = len >= 32_768;
        let order = if presorted { Self::spatial_order(len, &bounds, &center) }
            else { (0..len as u32).collect() };
        let mut tree = Self { nodes:Vec::new(), order, leaves:vec![0;len] };
        if len!=0 {
            let empty=Node{bounds:Bounds::empty(),parent:usize::MAX,a:0,b:0,leaf:true,dirty:false};
            tree.nodes.resize(Self::node_count(len),empty);
            Self::build(&mut tree.nodes,&mut tree.order,&bounds,(!presorted).then_some(&center),0,0,usize::MAX);
            for (id,n) in tree.nodes.iter().enumerate().filter(|(_,node)|node.leaf) {
                for &v in &tree.order[n.a..n.b] {tree.leaves[v as usize]=id as u32;}
            }
        }
        tree
    }

    fn spatial_order(len: usize, bounds: &(impl Fn(usize)->Bounds + Sync),
        center: &(impl Fn(usize, usize)->f32 + Sync)) -> Vec<u32>
    {
        fn morton_axis(mut q: u32) -> u32 {
            q = (q | (q << 16)) & 0x0300_00ff;
            q = (q | (q << 8)) & 0x0300_f00f;
            q = (q | (q << 4)) & 0x030c_30c3;
            (q | (q << 2)) & 0x0924_9249
        }
        let extent = (0..len).into_par_iter().map(bounds).reduce(Bounds::empty, Bounds::union);
        let scale = (extent.max - extent.min).to_array().map(|width| if width > 0. { 1023. / width } else { 0. });
        let mut keys: Vec<_> = (0..len).into_par_iter().map(|i| {
            let q = |a| morton_axis((((center(i,a) - extent.min[a]) * scale[a]) as u32).min(1023));
            let key = q(0) | q(1) << 1 | q(2) << 2;
            (u64::from(key) << 32) | i as u64
        }).collect();
        keys.par_sort_unstable();
        keys.into_iter().map(|key| key as u32).collect()
    }
    fn node_count(len:usize)->usize {
        if len<=32{return 1;}
        // All nodes through this level exist. Its nodes have at most two
        // children and differ in occupancy by at most one position.
        let width=len.div_ceil(32).next_power_of_two()/2;
        let splits=if len/width>32 {width}else{len%width};
        2*(width+splits)-1
    }
    fn bounds(&self, bounds: &impl Fn(usize)->Bounds, a: usize, b: usize) -> Bounds {
        self.order[a..b].iter().fold(Bounds::empty(), |b,&i|b.union(bounds(i as usize)))
    }
    fn build(nodes:&mut [Node],order:&mut [u32],bounds:&(impl Fn(usize)->Bounds+Sync),
        center:Option<&(impl Fn(usize,usize)->f32+Sync)>,a:usize,id:usize,parent:usize) {
        let count=order.len();
        let leaf=count<=32;
        let (root,children)=nodes.split_first_mut().unwrap();
        let extent=if leaf || center.is_some() {
            order.iter().fold(Bounds::empty(),|b,&i|b.union(bounds(i as usize)))
        } else { Bounds::empty() };
        *root=Node {bounds:extent,parent,a,b:a+count,leaf,dirty:false};
        if leaf{return;}
        let mid=count/2;
        if let Some(center) = center {
            let d=extent.max-extent.min;
            let axis=if d.x>=d.y && d.x>=d.z {0}else if d.y>=d.z {1}else{2};
            order.select_nth_unstable_by(mid,|&i,&j|center(i as usize,axis).total_cmp(&center(j as usize,axis)).then_with(||i.cmp(&j)));
        }
        let (left_order,right_order)=order.split_at_mut(mid);
        let (left,right)=children.split_at_mut(Self::node_count(mid));
        root.a=id+1;
        root.b=root.a+left.len();
        let (l,r)=(root.a,root.b);
        let mut build_left=||Self::build(left,left_order,bounds,center,a,l,id);
        let mut build_right=||Self::build(right,right_order,bounds,center,a+mid,r,id);
        if count>=32_768 {rayon::join(build_left,build_right);}
        else{build_left();build_right();}
        if center.is_none() {root.bounds=left[0].bounds.union(right[0].bounds);}
    }
    fn query(&self, node: usize, p: Vec3, radius: f32, tube: Option<Vec3>, out: &mut Vec<usize>) {
        let Some(n) = self.nodes.get(node) else { return; };
        if !n.bounds.intersects(p,radius,tube) { return; }
        if n.leaf { out.extend(self.order[n.a..n.b].iter().map(|&i|i as usize)); }
        else { self.query(n.a,p,radius,tube,out); self.query(n.b,p,radius,tube,out); }
    }
    fn touch(&mut self, element:usize, leaves:&mut Vec<usize>) {
        let leaf=self.leaves[element] as usize;
        if !std::mem::replace(&mut self.nodes[leaf].dirty,true) {leaves.push(leaf);}
    }

    fn refit(&mut self, leaves: &mut Vec<usize>, bounds:impl Fn(usize)->Bounds) {
        if leaves.is_empty() { return; }
        for leaf in leaves.drain(..) {
            let n = &self.nodes[leaf];
            let bounds = self.bounds(&bounds, n.a, n.b);
            let n = &mut self.nodes[leaf];
            n.dirty = false;
            if bounds.min == n.bounds.min && bounds.max == n.bounds.max { continue; }
            n.bounds = bounds;
            let mut parent = n.parent;
            while parent != usize::MAX {
                let n = &mut self.nodes[parent];
                if std::mem::replace(&mut n.dirty, true) { break; }
                parent = n.parent;
            }
        }
        self.refit_ancestors(0);
    }

    fn refit_ancestors(&mut self, id: usize) {
        let n = self.nodes[id];
        if !n.dirty { return; }
        self.refit_ancestors(n.a);
        self.refit_ancestors(n.b);
        self.nodes[id].bounds = self.nodes[n.a].bounds.union(self.nodes[n.b].bounds);
        self.nodes[id].dirty = false;
    }

    fn refit_region(&mut self, p: Vec3, radius: f32, tube: Option<Vec3>, bounds: impl Fn(usize) -> Bounds) {
        if !self.nodes.is_empty() {
            self.refit_region_node(0, p, radius, tube, &bounds);
        }
    }

    fn refit_region_node(&mut self, id: usize, p: Vec3, radius: f32, tube: Option<Vec3>,
        bounds: &impl Fn(usize) -> Bounds)
    {
        let n = self.nodes[id];
        // This node still holds the pre-dab bounds: any modified primitive
        // had a vertex inside the footprint before it moved.
        if !n.bounds.intersects(p, radius, tube) { return; }
        self.nodes[id].bounds = if n.leaf {
            self.bounds(bounds, n.a, n.b)
        } else {
            self.refit_region_node(n.a, p, radius, tube, bounds);
            self.refit_region_node(n.b, p, radius, tube, bounds);
            self.nodes[n.a].bounds.union(self.nodes[n.b].bounds)
        };
    }
}

/// The sculpt leaf hierarchy over an immutable point column.
pub struct PointIndex(Index);

impl PointIndex {
    pub fn new(positions: &[[f32; 3]]) -> Self { Self(Index::new(positions)) }

    pub fn from_bounds(len: usize, bounds: impl Fn(usize) -> (Vec3, Vec3) + Sync) -> Self {
        Self(Index::from_bounds(len, |i| {
            let (min, max) = bounds(i);
            Bounds { min, max }
        }, |i,axis| {
            let (min, max) = bounds(i);
            (min[axis] + max[axis]) * 0.5
        }))
    }

    /// Append intersecting leaf rows. Callers still apply their exact brush test.
    pub fn candidates(&self, center: Vec3, radius: f32, axis: Option<Vec3>, out: &mut Vec<usize>) {
        self.0.query(0, center, radius, axis, out);
    }
}

struct SurfaceRays {
    triangles: Vec<[i32;3]>,
    face_triangles: Vec<usize>,
    index: Index,
    leaves: Vec<usize>,
}

impl SurfaceRays {
    fn new(positions:&[[f32;3]],triangles:Vec<[i32;3]>,face_triangles:Vec<usize>)->Self {
        let index=Index::from_bounds(triangles.len(),|i|triangle_bounds(triangles[i],positions),
            |i,axis|{
                let [a,b,c]=triangles[i];
                (positions[a as usize][axis]+positions[b as usize][axis]+positions[c as usize][axis])*(1./3.)
            });
        Self {triangles,face_triangles,index,leaves:Vec::new()}
    }

    fn raycast(&self,p:&[[f32;3]],origin:Vec3,direction:Vec3,dist:f32,
        original:Option<&BTreeMap<usize,[f32;3]>>,accept:impl Fn(Vec3)->bool)->Option<(Vec3,usize)>
    {
        let mut limit=dist;
        let mut hit=None;
        search_ray(&self.index,0,origin,direction,&mut limit,&mut |i,limit|{
            let [a,b,c]=self.triangles[i].map(|v| {
                let v=v as usize;
                Vec3::from(original.and_then(|m|m.get(&v)).copied().unwrap_or(p[v])).as_dvec3()
            });
            let dir=direction.as_dvec3();
            let ab=b-a;
            let ac=c-a;
            let d=dir.cross(ac);
            let det=ab.dot(d);
            if det==0. {return;}
            let s=origin.as_dvec3()-a;
            let u=s.dot(d)/det;
            let v=dir.dot(s.cross(ab))/det;
            if u<0. || v<0. || u+v>1. {return;}
            let t=ac.dot(s.cross(ab))/det;
            if t>=0. && t as f32<=*limit {
                // Do not round the depth before adding it back to a distant orthographic origin.
                let p=(origin.as_dvec3()+dir*t).as_vec3();
                if accept(p) { *limit=t as f32; hit=Some((p,i)); }
            }
        });
        hit
    }
    fn raycast_segment(&self,p:&[[f32;3]],a:Vec3,b:Vec3,
        original:Option<&BTreeMap<usize,[f32;3]>>,accept:impl Fn(Vec3)->bool)->Option<(Vec3,usize)>
    {
        let d=b-a;
        let len=d.length();
        if len==0. {return None;}
        self.raycast(p,a,d/len,len,original,accept)
    }
    fn nearest_to_ray(&self,p:&[[f32;3]],origin:Vec3,direction:Vec3,
        original:Option<&BTreeMap<usize,[f32;3]>>,accept:impl Fn(Vec3)->bool)->Option<(Vec3,usize,f32)>
    {
        let perpendicular=|q:Vec3|project_plane(q,direction);
        let lower_bound=|bounds:Bounds|{
            let half=(bounds.max-bounds.min)*0.5;
            (perpendicular(bounds.min+half-origin).length()-half.length()).max(0.).powi(2)
        };
        let mut best=f32::MAX;
        let mut result=None;
        nearest_by_bound(&self.index,0,&lower_bound,&mut best,&mut|i,best|{
            let [a,b,c]:[Vec3;3]=self.triangles[i].map(|v|{
                original.and_then(|rows|rows.get(&(v as usize))).copied().unwrap_or(p[v as usize]).into()
            });
            for (a,b) in [(c,a),(a,b),(b,c)] {
                let d:Vec3=b-a;
                let base:Vec3=a-origin;
                let e=perpendicular(d);
                let t=if e.length_squared()>f32::EPSILON{
                    -perpendicular(base).dot(e)/e.length_squared()
                }else{0.};
                let q=base+d*t.clamp(0.,1.);
                let depth=q.dot(direction);
                let distance=(q.length_squared()-depth*depth).max(0.);
                let hit=origin+direction*depth;
                if distance<*best && accept(hit) {*best=distance;result=Some((hit,i,distance));}
            }
        });
        result
    }


    fn touch_face(&mut self,f:usize) {
        for i in self.face_triangles[f]..self.face_triangles[f+1] {self.index.touch(i,&mut self.leaves);}
    }

    fn refit(&mut self,positions:&[[f32;3]],original:Option<&BTreeMap<usize,[f32;3]>>) {
        let triangles=&self.triangles;
        self.index.refit(&mut self.leaves,|i|{
            let tri=triangles[i];
            let mut bounds=triangle_bounds(tri,positions);
            if let Some(map)=original {
                for v in tri {
                    if let Some(&p)=map.get(&(v as usize)) {bounds=bounds.point(p.into());}
                }
            }
            bounds
        });
    }
}

fn triangle_bounds([a,b,c]:[i32;3],positions:&[[f32;3]])->Bounds {
    let [a,b,c]=[a,b,c].map(|i|Vec3::from(positions[i as usize]));
    Bounds{min:a.min(b).min(c),max:a.max(b).max(c)}
}

fn search_ray(
    index:&Index,node:usize,origin:Vec3,direction:Vec3,limit:&mut f32,test:&mut impl FnMut(usize,&mut f32),
) {
    let Some(n)=index.nodes.get(node) else {return;};
    if n.bounds.ray_entry(origin,direction,*limit).is_none(){return;}
    if n.leaf {
        for &i in &index.order[n.a..n.b] {test(i as usize,limit);}
    } else {
        let a=index.nodes[n.a].bounds.ray_entry(origin,direction,*limit);
        let b=index.nodes[n.b].bounds.ray_entry(origin,direction,*limit);
        if a.unwrap_or(f32::INFINITY)<=b.unwrap_or(f32::INFINITY) {
            if a.is_some(){search_ray(index,n.a,origin,direction,limit,test);}
            if b.is_some(){search_ray(index,n.b,origin,direction,limit,test);}
        } else {
            if b.is_some(){search_ray(index,n.b,origin,direction,limit,test);}
            if a.is_some(){search_ray(index,n.a,origin,direction,limit,test);}
        }
    }
}

pub struct SculptSurface {
    positions: Vec<[f32;3]>,
    offsets: Vec<i32>,
    corners: Vec<i32>,
    vertex_offsets: Vec<u32>,
    vertex_faces: Vec<u32>,
    edges: Vec<[i32;2]>,
    smooth_neighbors: Option<super::mesh::Groups>,
    smooth_loose: Option<Vec<bool>>,
    active_element:Option<(usize,usize)>,
    grid_layout:Option<stroke_grid::GridLayout>,
    bmesh_boundary: Option<stroke_boundary::BMeshBoundaryLinks>,
    pub(crate) hidden: Vec<i32>,
    mask: Vec<f32>,
    index: Index,
    rays: SurfaceRays,
    candidates: Vec<usize>,
    area_normals: Vec<(Vec3, f32)>,
    pending: Vec<(usize,[f32;3])>,
    pub(crate) original: BTreeMap<usize,[f32;3]>,
    preview_original:Option<BTreeMap<usize,[f32;3]>>,
    leaves: Vec<usize>,
    topology_dirty:Option<Vec<usize>>,
    dyntopo_original:Option<BTreeMap<usize,[f32;3]>>,
    face_sources:Vec<usize>,
    face_materials:Vec<i32>,
}

#[derive(Clone,Copy)]
pub struct StrokeSample {
    pub center: [f32;3],
    pub mouse: [f32;2],
    pub mouse_event:[f32;2],
    pub pressure: f32,
    pub size: f32,
    pub time: f32,
    pub pen_flip: bool,
    pub is_start: bool,
    pub tilt: [f32;2],
}

#[derive(Clone, Copy)]
pub enum BrushKind { Draw, DrawSharp, Inflate, Clay, ClayStrips{width:f32,roundness:f32,trim:f32}, ClayThumb, Pinch, Crease, Blob, Grab, Nudge, Thumb, Rotate, Smooth, SurfaceSmooth{alpha:f32,beta:f32,steps:usize}, Mask, MaskSmooth, Plane, FaceSet(i32), Elastic{mode:i64,volume:f32}, SnakeHook{elastic:bool}, Layer(f32), Slide{direction:i64,relax:bool}, Scrape{angle:f32,adaptive:bool,trim:f32}, Pose(PoseBrush), Boundary(BoundaryBrush), Cloth(ClothBrush), Paint(ColorPaint), Smear(i64), Blur, Simplify, EraseDisplacement, SmearDisplacement(i64), SceneProject{brush_normal:bool,bidirectional:bool,offset:f32} }

#[derive(Default)]
pub struct StrokeRows {
    pub vertices:Vec<u32>,
    pub positions:Vec<[f32;3]>,
    pub normals:Vec<[f32;3]>,
    pub masks:Vec<(u32,f32)>,
    pub colors:Vec<(u32,[f32;4])>,
}

type SymmetryTile=(usize,[u32;3]);

#[derive(Default)]
pub struct SculptStrokeState {
    original_normal:Option<Vec3>,
    automasking:Option<AutoMask>,
    colors:stroke_color::ColorState,
    original_mask:BTreeMap<usize,f32>,
    layer_disp:BTreeMap<usize,f32>,
    laplacian:BTreeMap<usize,Vec3>,
    detail_vectors:Option<Vec<Vec3>>,
    painted_faces:std::collections::BTreeSet<usize>,
    dial:RotationDial,
    rake_follow:Vec3,
    snake_position:Vec3,
    start:Option<(Vec3,Vec3,Vec3,f32)>,
    anchored_mouse:glam::Vec2,
    prev_cursor:Vec3,
    prev_drag:Vec3,
    initial_flip:bool,
    clay_angle:f32,
    clay_pressure:[f32;10],
    clay_index:usize,
    original_plane_center:Option<Vec3>,
    last_center:Vec3,
    previous_mouse:Option<glam::Vec2>,
    stroke_distance:f32,
    scrape_angle:f32,
    visible_links:Option<super::mesh::Groups>,
    texture_mouse:Option<glam::Vec2>,
    dash_step:usize,
    boundaries:BTreeMap<SymmetryTile,Option<stroke_boundary::BoundaryStroke>>,
    poses:BTreeMap<SymmetryTile,Option<stroke_pose::PoseStroke>>,
    pose_neighbors:Option<(super::mesh::Groups,Option<super::mesh::Groups>)>,
    cloth:Option<filter_cloth::ClothSimulation>,
    dabs:usize,
    stopped:bool,
    previous_active:Option<(usize,usize)>,
}

#[derive(Clone,Copy,Debug,PartialEq)]
pub struct SculptPositionChange {
    pub vertex:usize,
    pub before:[f32;3],
    pub after:[f32;3],
}

#[derive(Default)]
pub struct SculptStrokeAttributes {
    pub masks:Vec<(usize,f32)>,
    pub face_sets:Vec<(usize,i32)>,
    pub layer:Vec<(usize,f32)>,
    pub colors:Vec<(usize,[f32;4])>,
    pub ensure_color:bool,
    pub dynamic_topology:Option<(crate::DynamicTopology,crate::DyntopoDetail)>,
    pub dynamic_failed:bool,
}

pub struct BrushSettings {
    pub kind: BrushKind,
    pub strength: f32,
    pub radius: Option<f32>,
    pub hardness: f32,
    pub normal_radius: f32,
    pub sculpt_plane: i64,
    pub scale: [f32;3],
    pub view: [f32;3],
    pub front_only: bool,
    pub tube: bool,
    pub invert_direction: bool,
    pub invert_stroke: bool,
    pub symmetry: usize,
    pub locked: usize,
    pub original_normal: bool,
    pub original_plane:bool,
    pub accumulate: bool,
    pub live_normals: bool,
    pub feather: bool,
    pub radial: [u8;3],
    pub tile_offset:[f32;3],
    pub auto_smooth:f32,
    pub gravity:[f32;3],
    pub discontinuous: bool,
    pub anchored: bool,
    pub edge_to_edge: bool,
    pub dynamic_pressure: bool,
    pub ignore_background:bool,
    pub normal_weight: f32,
    pub grab_silhouette: bool,
    pub grab_active: bool,
    pub rake:f32,
    pub crease_pinch: f32,
    pub plane_offset: f32,
    pub offset_pressure: bool,
    pub plane:Option<PlaneSettings>,
    pub layer_base:Option<LayerBase>,
    pub limit_positions:Vec<[f32;3]>,
    pub paint_tint:Option<PaintTint>,
    pub texture:Option<BrushTexture>,
    pub color_texture:Option<BrushTexture>,
    pub texture_projection:Option<TextureProjection>,
    pub screen_x:[f32;3],
    pub pointer_driven:bool,
    pub dash:Option<(usize,f32)>,
    pub colors:Vec<[f32;4]>,
    pub project_targets:Vec<TriangleSurface>,
    pub cloth_collisions:Option<ClothCollisions>,
    pub cloth_target:bool,
    pub automask:StrokeAutomask,
}

pub struct LayerBase {
    pub positions:Vec<f32>,
    pub normals:Vec<f32>,
    pub displacement:Vec<f32>,
}
pub struct PlaneSettings {
    pub height:f32,
    pub depth:f32,
    pub swap_on_flip:bool,
    pub area_radius:f32,
    pub area_pressure:bool,
}

fn angle(x: f32) -> f32 {
    let m=1.-(1.-x.abs().min(1.));
    let a=(1.-m).sqrt()*(1.5707963267 + m*(-0.213300989 + m*(0.077980478-m*0.02164095)));
    if x<0. { std::f32::consts::PI-a } else { a }
}

#[derive(Clone, Copy)]
struct FaceWeights {
    face: usize,
    corners: [Vec3; 4],
}

impl FaceWeights {
    const EMPTY: Self = Self { face: usize::MAX, corners: [Vec3::ZERO; 4] };
}

type NormalCache = [FaceWeights; 128];

/// Reuse the unit edges and face normal when several vertices in the same
/// brush batch share this triangle or quad.
fn weighted_corners<const N: usize>(points: [Vec3; N], normal: Vec3) -> [Vec3; N] {
    let unit: [Vec3; N] = std::array::from_fn(|i| (points[(i + 1) % N] - points[i]).normalize_or_zero());
    let n = normal.try_normalize().unwrap_or(Vec3::Z);
    std::array::from_fn(|i| n * angle((-unit[(i + N - 1) % N]).dot(unit[i])))
}

fn vertex_faces<'a>(offsets:&[u32],faces:&'a[u32],v:usize)->&'a[u32] {
    &faces[offsets[v] as usize..offsets[v+1] as usize]
}

fn build_incident_faces(count: usize, offsets: &[i32], corners: &[i32]) -> (Vec<u32>, Vec<u32>) {
        let mut vertex_offsets = vec![0;count+1];
        for &v in corners { vertex_offsets[v as usize+1]+=1; }
        for v in 0..count { vertex_offsets[v+1]+=vertex_offsets[v]; }
        let mut vertex_faces=vec![0;corners.len()];
        // Fill each vertex's range backwards using its end as the cursor.
        // After filling, those ends are the original starts.
        for (f,w) in offsets.windows(2).enumerate().rev() {
            for &v in &corners[w[0] as usize..w[1] as usize] {
                let cursor=&mut vertex_offsets[v as usize+1];
                *cursor-=1;
                vertex_faces[*cursor as usize]=f as u32;
            }
        }
        vertex_offsets.copy_within(1..,0);
        vertex_offsets[count]=corners.len() as u32;
        (vertex_offsets, vertex_faces)
}

impl SculptSurface {
    pub fn new(positions: Vec<[f32;3]>, offsets: Vec<i32>, corners: Vec<i32>, hidden: Vec<i32>, mask: Vec<f32>,
               triangles:Vec<[i32;3]>, face_triangles:Vec<usize>, edges:Vec<[i32;2]>) -> Self {
        let incident = || {
            let _phase = crate::trace_sculpt("surface incidence");
            build_incident_faces(positions.len(), &offsets, &corners)
        };
        let point_index = || {
            let _phase = crate::trace_sculpt("surface point index");
            Index::new(&positions)
        };
        let rays = || {
            let _phase = crate::trace_sculpt("surface ray index");
            SurfaceRays::new(&positions, triangles, face_triangles)
        };
        let ((vertex_offsets, vertex_faces), (index, rays)) = if positions.len() >= 16_384 {
            rayon::join(incident, || rayon::join(point_index, rays))
        } else {
            (incident(), (point_index(), rays()))
        };
        Self { positions,offsets,corners,vertex_offsets,vertex_faces,edges,smooth_neighbors:None,active_element:None,grid_layout:None,
            hidden,mask,index,rays,candidates:Vec::new(),area_normals:Vec::new(),pending:Vec::new(),original:BTreeMap::new(),preview_original:None,leaves:Vec::new(),
            topology_dirty:None,dyntopo_original:None,face_sources:Vec::new(),face_materials:Vec::new(),bmesh_boundary:None,smooth_loose:None }
    }

    pub fn from_dynamic_topology(topology: &crate::DynamicTopology) -> Self {
        let (mut surface, sources) = topology.as_surface();
        surface.face_sources = sources;
        surface
    }

    pub fn set_smooth_corner_edges(&mut self, corner_edges: &[i32]) {
        if corner_edges.len() != self.corners.len() { return; }
        let mut used = vec![false; self.edges.len()];
        for &id in corner_edges {
            let Some(used) = used.get_mut(id as usize) else { return; };
            *used = true;
        }
        let mut loose = Vec::new();
        for (&[a, b], _) in self.edges.iter().zip(used).filter(|(_, used)| !*used) {
            if loose.is_empty() { loose.resize(self.positions.len(), false); }
            loose[a as usize] = true;
            loose[b as usize] = true;
        }
        self.smooth_loose = Some(loose);
    }

    pub fn set_grid_layout(&mut self,side:usize,vertices:std::sync::Arc<Vec<usize>>,faces:Vec<i32>,corners:Vec<i32>) {
        self.grid_layout=Some(stroke_grid::GridLayout{side,vertices,faces,corners});
    }

    pub fn filter_mask(&mut self, hidden_face: &[i32], kind: &str, steps: usize) -> &[f32] {
        if self.mask.is_empty() { self.mask.resize(self.positions.len(), 0.); }
        super::mesh::filter_mask_impl(
            super::mesh::Faces { offsets: &self.offsets, verts: &self.corners },
            hidden_face, &self.hidden, &mut self.mask, kind, steps, Some((&self.vertex_offsets, &self.vertex_faces)),
        );
        &self.mask
    }

    pub fn edit_face_sets(&self, sets: &[i32], hidden: &[i32], active: i32, grow: bool, all: bool) -> Vec<i32> {
        super::mesh::edit_face_sets_impl(
            super::mesh::Faces { offsets: &self.offsets, verts: &self.corners },
            self.positions.len(), sets, hidden, active, grow, all, Some((&self.vertex_offsets, &self.vertex_faces)),
        )
    }

    fn incident_faces(&self,v:usize)->impl Iterator<Item=usize> + Clone + '_ {
        vertex_faces(&self.vertex_offsets,&self.vertex_faces,v).iter().map(|&f|f as usize)
    }

    pub fn vertex_under_ray(&self, start:Vec3,end:Vec3,accept:impl Fn(Vec3)->bool) -> Option<usize> {
        let dir=end-start;
        let len=dir.length();
        if len==0. { return None; }
        let (p,tri)=self.rays.raycast(&self.positions,start,dir/len,len,None,accept)?;
        self.closest_triangle_vertex(p,tri)
    }

    pub fn has_bmesh_boundary(&self) -> bool { self.bmesh_boundary.is_some() }

    pub fn set_bmesh_boundary(&mut self, topology: &super::DynamicTopology) {
        self.bmesh_boundary = Some(topology.boundary_links());
    }

    fn closest_triangle_vertex(&self,p:Vec3,tri:usize)->Option<usize> {
        let candidates = if self.grid_layout.is_some() {
            let face = self.rays.face_triangles.partition_point(|&offset| offset <= tri) - 1;
            &self.corners[self.offsets[face] as usize..self.offsets[face + 1] as usize]
        } else {
            &self.rays.triangles[tri][..]
        };
        candidates.iter().map(|&v|v as usize).min_by(|&i,&j|{
            p.distance_squared(self.position(i,false)).total_cmp(&p.distance_squared(self.position(j,false)))
        })
    }

    pub fn last_active_element(&self)->Option<(usize,usize)>{self.active_element}
    pub fn set_active_element(&mut self,hit:(usize,usize)){self.active_element=Some(hit);}

    pub fn elements_under_ray(&self,start:Vec3,end:Vec3,accept:impl Fn(Vec3)->bool)->Option<(usize,usize)> {
        let ray=end-start;
        let len=ray.length();
        if len==0. {return None;}
        let (p,i)=self.rays.raycast(&self.positions,start,ray/len,len,None,accept)?;
        Some((self.closest_triangle_vertex(p,i)?,self.rays.face_triangles.partition_point(|&offset|offset<=i)-1))
    }

    pub fn ray_geometry(&self,start:Vec3,end:Vec3,accept:impl Fn(Vec3)->bool)->Option<(Vec3,Vec3)> {
        let d=end-start;
        let (point,i)=self.rays.raycast(&self.positions,start,d.try_normalize()?,d.length(),None,accept)?;
        let [a,b,c]=self.rays.triangles[i].map(|v|Vec3::from(self.positions[v as usize]));
        Some((point,(b-a).cross(c-a).normalize_or_zero()))
    }

    pub fn point_position(&self,vertex:usize)->Option<[f32;3]> {
        self.positions.get(vertex).copied()
    }

    pub fn sample_edge(&self,start:Vec3,end:Vec3,longest:bool,accept:impl Fn(Vec3)->bool)->Option<f32> {
        let ray=end-start;
        let (hit,tri)=self.rays.raycast(&self.positions,start,ray.try_normalize()?,ray.length(),None,accept)?;
        if longest {
            let [a,b,c]=self.rays.triangles[tri].map(|v|self.position(v as usize,false));
            return Some(a.distance_squared(b).max(b.distance_squared(c)).max(c.distance_squared(a)).sqrt());
        }
        let vertex=self.closest_triangle_vertex(hit,tri)?;
        let point=self.position(vertex,false);
        let mut adjacent=std::collections::BTreeSet::new();
        for &face in vertex_faces(&self.vertex_offsets,&self.vertex_faces,vertex) {
            let face=face as usize;
            if self.rays.face_triangles[face]==self.rays.face_triangles[face+1]{continue;}
            let ring=&self.corners[self.offsets[face] as usize..self.offsets[face+1] as usize];
            if let Some(i)=ring.iter().position(|&v|v as usize==vertex){
                adjacent.insert(ring[(i+1)%ring.len()]);
                adjacent.insert(ring[(i+ring.len()-1)%ring.len()]);
            }
        }
        if adjacent.is_empty(){return None;}
        let count=adjacent.len();
        Some(adjacent.into_iter().map(|v|point.distance(self.position(v as usize,false))).sum::<f32>()/count as f32)
    }

    pub fn topology_hit(&self,a:Vec3,b:Vec3,accept:impl Fn(Vec3)->bool,
        nearest:impl Fn(Vec3)->Option<f32>)->Option<Vec3> {
        self.surface_under_ray(a,b,&accept).or_else(||{
            let direction=(b-a).try_normalize()?;
            let (point,_,distance)=self.rays.nearest_to_ray(&self.positions,a,direction,None,accept)?;
            let radius=nearest(point)?;
            (distance<radius*radius).then_some(point)
        })
    }

    pub fn surface_under_ray(&self,start:Vec3,end:Vec3,accept:impl Fn(Vec3)->bool)->Option<Vec3> {
        let ray=end-start;
        let len=ray.length();
        if len==0. {return None;}
        self.rays.raycast(&self.positions,start,ray/len,len,None,accept).map(|(p,_)|p)
    }

    pub fn average_pivot(&self, pivot:[f32;3], mirror:usize, border:bool)->[f32;3] {
        let mut total=0.;
        let mut sum=glam::DVec3::ZERO;
        for (v,&p) in self.positions.iter().enumerate() {
            if self.hidden[v]!=0 || (0..3).any(|i|mirror&(1<<i)!=0 &&
                ((pivot[i]==0. && p[i]>0.) || pivot[i]*p[i]<0.)) {continue;}
            let mask=self.mask.get(v).copied().unwrap_or(0.);
            let weight=if border {if (mask-0.5).abs()<=0.2 {1.}else{0.}} else {1.-mask};
            sum+=(Vec3::from(p)*weight).as_dvec3();
            total+=f64::from(weight);
        }
        if total==0. {[0.;3]} else {(sum/total).as_vec3().to_array()}
    }

    pub fn points(&self)->&[[f32;3]] {&self.positions}

    pub fn masks(&self)->&[f32] {&self.mask}

    pub fn cavity_mask_rows(&mut self,blur:usize,contrast:f32,invert:bool,remap:impl Fn(f32)->f32,
        mode:&str,strength:f32)->Vec<(usize,f32)> {
        let faces=super::mesh::Faces{offsets:&self.offsets,verts:&self.corners};
        let hidden=self.rays.face_triangles.windows(2).map(|w|i32::from(w[0]==w[1])).collect::<Vec<_>>();
        let normals=(0..self.positions.len()).map(|v|self.normal(v,false).to_array()).collect::<Vec<_>>();
        let generated=super::mesh::cavity_mask(faces,&self.positions,&normals,&hidden,&self.hidden,blur,contrast,invert,remap);
        self.mix_generated_mask(generated,mode,strength)
    }

    /// Grid seams share a vertex in the sculpt surface. The grid writer
    /// copies the mixed mask to every chart that owns that vertex.
    pub fn topology_boundary_mask_rows(&mut self,edges:bool,sets:Option<&[i32]>,steps:usize,
        bmesh:bool,mode:&str,strength:f32)->Vec<(usize,f32)> {
        let faces=super::mesh::Faces{offsets:&self.offsets,verts:&self.corners};
        let corner_edges=if edges {
            let index=self.edges.iter().enumerate().map(|(id,&[a,b])|((a.min(b),a.max(b)),id as i32))
                .collect::<std::collections::HashMap<_,_>>();
            let mut corners=Vec::with_capacity(self.corners.len());
            for face in 0..faces.len() {
                let vertices=faces.vertices(face);
                corners.extend(vertices.iter().zip(vertices.iter().cycle().skip(1))
                    .map(|(&a,&b)|index[&(a.min(b),a.max(b))]));
            }
            corners
        }else{Vec::new()};
        let mut generated=vec![0.;self.positions.len()];
        // Unlike a mesh PBVH, neither CCG nor BMesh treats hidden faces as
        // topological boundaries, or excludes them from propagation.
        super::mesh::boundary_mask_for_topology(faces,&self.edges,&corner_edges,&[],sets,edges,steps,bmesh,&mut generated);
        self.mix_generated_mask(generated,mode,strength)
    }

    fn mix_generated_mask(&mut self,generated:Vec<f32>,mode:&str,strength:f32)->Vec<(usize,f32)> {
        if self.mask.is_empty(){self.mask.resize(self.positions.len(),0.);}
        self.mask.iter_mut().zip(generated).enumerate().filter_map(|(v,(before,generated))|{
            if self.hidden[v]!=0 {return None;}
            let after=super::mesh::mix_mask_value(*before,generated,mode,strength);
            if *before==after{return None;}
            *before=after;
            Some((v,after))
        }).collect()
    }

    pub fn replace_mask(&mut self,values:&[f32])->Vec<(usize,f32)> {
        assert_eq!(values.len(),self.positions.len());
        if self.mask.is_empty(){self.mask.resize(values.len(),0.);}
        self.mask.iter_mut().zip(values).enumerate().filter_map(|(v,(old,&new))|{
            if *old==new{return None;}
            *old=new;
            Some((v,new))
        }).collect()
    }

    pub fn position_at(&self,vertex:usize)->[f32;3] {
        self.positions[vertex]
    }

    fn ray_original(&self,sample_original:bool)->Option<&BTreeMap<usize,[f32;3]>> {
        sample_original.then(||self.dyntopo_original.as_ref().unwrap_or(&self.original))
    }

    fn dyntopo_original_samples(&self, center:Vec3, radius:f32, tube:Option<Vec3>,
        candidates:&mut Vec<usize>, mut visit:impl FnMut(Vec3,Vec3,f32)) {
        let Some(original)=&self.dyntopo_original else{return;};
        candidates.clear();
        self.rays.index.query(0,center,radius,tube,candidates);
        for &tri in candidates.iter() {
            let [a,b,c]=self.rays.triangles[tri].map(|v| {
                let v=v as usize;
                Vec3::from(original.get(&v).copied().unwrap_or(self.positions[v]))
            });
            let p=closest_on_triangle(center,a,b,c);
            let d=distance(p-center,tube);
            if d<=radius {
                visit(p,(b-a).cross(c-a).normalize_or_zero(),d);
            }
        }
    }

    fn position(&self,v:usize, original:bool) -> Vec3 {
        if original && let Some(&p)=self.original.get(&v) { return p.into(); }
        self.positions[v].into()
    }

    fn normal(&self,v:usize, original:bool) -> Vec3 {
        self.brush_normal(v,original,None)
    }

    fn brush_normal(&self, v:usize, original:bool, cache:Option<&mut NormalCache>) -> Vec3 {
        let original = original && !self.original.is_empty();
        self.normal_at(v,|v|self.position(v,original),cache)
    }

    fn normal_at(&self,v:usize,position:impl Fn(usize)->Vec3,mut cache:Option<&mut NormalCache>) -> Vec3 {
        let faces=vertex_faces(&self.vertex_offsets,&self.vertex_faces,v);
        let p=position(v);
        if faces.is_empty() { return p.normalize_or_zero(); }
        let mut result=Vec3::ZERO;
        for &f in faces {
            let f=f as usize;
            let corners=&self.corners[self.offsets[f] as usize..self.offsets[f+1] as usize];
            let point=|i:i32| if i as usize == v { p } else { position(i as usize) };
            if let Some(cache) = cache.as_deref_mut() && matches!(corners.len(),3|4) {
                let entry = &mut cache[f % 128];
                if entry.face != f {
                    match *corners {
                        [a,b,c] => {
                            let (pa,pb,pc) = (point(a),point(b),point(c));
                            entry.corners[..3].copy_from_slice(&weighted_corners([pa,pb,pc],(pb-pa).cross(pc-pa)));
                        }
                        [a,b,c,d] => {
                            let (pa,pb,pc,pd) = (point(a),point(b),point(c),point(d));
                            entry.corners = weighted_corners([pa,pb,pc,pd],(pc-pa).cross(pd-pb));
                        }
                        _ => unreachable!(),
                    }
                    entry.face = f;
                }
                let i = corners.iter().position(|&c| c as usize == v).unwrap();
                result += entry.corners[i];
                continue;
            }
            let (n, prev, next) = match *corners {
                [a,b,c] => {
                    let (pa,pb,pc) = (point(a),point(b),point(c));
                    let (prev,next) = if a as usize == v { (pc,pb) }
                        else if b as usize == v { (pa,pc) } else { (pb,pa) };
                    ((pb-pa).cross(pc-pa), prev, next)
                }
                [a,b,c,d] => {
                    let (pa,pb,pc,pd) = (point(a),point(b),point(c),point(d));
                    let (prev,next) = if a as usize == v { (pd,pb) }
                        else if b as usize == v { (pa,pc) }
                        else if c as usize == v { (pb,pd) } else { (pc,pa) };
                    ((pc-pa).cross(pd-pb), prev, next)
                }
                _ => {
                    let mut prev=point(corners[corners.len()-1]);
                    let n=corners.iter().fold(Vec3::ZERO,|n,&c|{
                        let p=point(c);
                        let acc=n+prev.cross(p);
                        prev=p;
                        acc
                    });
                    let i=corners.iter().position(|&c|c as usize==v).unwrap();
                    (n, point(corners[(i+corners.len()-1)%corners.len()]), point(corners[(i+1)%corners.len()]))
                }
            };
            let prev=(prev-p).normalize_or_zero();
            let next=(next-p).normalize_or_zero();
            result+=n.try_normalize().unwrap_or(Vec3::Z)*angle(prev.dot(next));
        }
        result.normalize_or_zero()
    }

    pub fn run(&mut self, settings: &BrushSettings, samples: &[StrokeSample],
               radius_curve: impl Fn(f32)->f32, pressure_curve: impl Fn(f32)->f32,
               hardness_curve: impl Fn(f32)->f32, falloff: impl Fn(f32)->f32 + Sync,
               smooth_curve:impl Fn(f32)->f32,
               tilt_normal: impl Fn(Vec3,[f32;2])->Vec3,
               clipped: impl Fn([f32;3])->bool + Sync,
               mouse_ray:impl Fn([f32;2])->Option<(Vec3,Vec3)>,
               viewport_radius:impl Fn(Vec3,f32)->f32,
               cursor_at_depth:impl Fn([f32;2],Vec3)->Vec3,
               first_radius:&mut Option<f32>,
               override_location:bool,
               attributes:&mut SculptStrokeAttributes) -> Vec<SculptPositionChange> {
        self.run_chunk(settings,samples,radius_curve,pressure_curve,hardness_curve,falloff,smooth_curve,
            tilt_normal,clipped,mouse_ray,viewport_radius,cursor_at_depth,first_radius,override_location,attributes,None)
    }

    pub fn run_chunk(&mut self, settings: &BrushSettings, samples: &[StrokeSample],
               radius_curve: impl Fn(f32)->f32, pressure_curve: impl Fn(f32)->f32,
               hardness_curve: impl Fn(f32)->f32, falloff: impl Fn(f32)->f32 + Sync,
               smooth_curve:impl Fn(f32)->f32,
               tilt_normal: impl Fn(Vec3,[f32;2])->Vec3,
               clipped: impl Fn([f32;3])->bool + Sync,
               mouse_ray:impl Fn([f32;2])->Option<(Vec3,Vec3)>,
               viewport_radius:impl Fn(Vec3,f32)->f32,
               cursor_at_depth:impl Fn([f32;2],Vec3)->Vec3,
               first_radius:&mut Option<f32>,override_location:bool,
               attributes:&mut SculptStrokeAttributes,
               mut preview:Option<(&mut SculptStrokeState,&mut StrokeRows)>) -> Vec<SculptPositionChange> {
        let interactive=preview.is_some();
        let _phase = crate::trace_sculpt("stroke kernel");
        let state=preview.as_mut().map(|(state,_)|std::mem::take(*state)).unwrap_or_default();
        let SculptStrokeState {
            mut original_normal,mut automasking,colors,mut original_mask,mut layer_disp,mut laplacian,
            mut detail_vectors,mut painted_faces,mut dial,mut rake_follow,mut snake_position,mut start,mut anchored_mouse,
            mut prev_cursor,mut prev_drag,mut initial_flip,mut clay_angle,mut clay_pressure,mut clay_index,
            mut original_plane_center,mut last_center,mut previous_mouse,mut stroke_distance,mut scrape_angle,
            mut visible_links,mut texture_mouse,mut dash_step,mut boundaries,mut poses,mut pose_neighbors,
            mut cloth,mut dabs,mut stopped,previous_active,
        }=state;
        let previous_active=if dabs==0 {self.active_element}else{previous_active};
        if interactive {self.preview_original=Some(BTreeMap::new());}
        let mut mask_delta=interactive.then(BTreeMap::new);
        let view=Vec3::from(settings.view);
        let original_sample=settings.kind.samples_original(settings.accumulate,settings.anchored);
        let use_original=original_sample || settings.kind.needs_original_bounds();
        // A non-interactive mesh stroke does not redraw the PBVH, so evaluated
        // normals stay valid for the pre-stroke mesh until the stroke is flushed.
        let cached_normals=!interactive && !settings.live_normals && attributes.dynamic_topology.is_none();
        let restore=settings.discontinuous || !settings.cloth_target && settings.kind.restores_positions();
        let unlocked=Vec3::new(if settings.locked&1==0{1.}else{0.},if settings.locked&2==0{1.}else{0.},if settings.locked&4==0{1.}else{0.});
        let mut colors=matches!(settings.kind,BrushKind::Paint(_)|BrushKind::Smear(_)|BrushKind::Blur)
            .then(||ColorStroke::new(&settings.colors,colors,interactive));
        let mask_brush=matches!(settings.kind,BrushKind::Mask|BrushKind::MaskSmooth);
        let mut final_rows = Vec::new();
        let mut final_region = None;
        let mut mask_pending=Vec::new();
        let mut layer_pending=Vec::new();
        let mut smooth_pending=Vec::new();
        let mut smooth_factors=Vec::new();
        let drag_brush=matches!(settings.kind,BrushKind::Grab|BrushKind::Thumb|BrushKind::Nudge|BrushKind::Pinch|BrushKind::Plane|BrushKind::Elastic{..}|BrushKind::SnakeHook{..}|BrushKind::ClayStrips{..}|BrushKind::ClayThumb|BrushKind::Scrape{..}|BrushKind::Pose(_)|BrushKind::Boundary(_)|BrushKind::Cloth(_)) ||
            (settings.anchored && matches!(settings.kind,BrushKind::Smear(_)));
        let global=matches!(settings.kind,BrushKind::Elastic{..}|BrushKind::SnakeHook{elastic:true});
        let rake_enabled=settings.rake!=0. && matches!(settings.kind,BrushKind::SnakeHook{..});
        let passes=symmetry_passes(settings.symmetry,settings.radial).collect::<Vec<_>>();
        let mut initial_radius=(*first_radius).or(settings.radius);
        let smooth=matches!(settings.kind,BrushKind::Smooth|BrushKind::Slide{relax:true,..});
        let use_smooth_links=smooth || settings.auto_smooth>0.;
        let relax=matches!(settings.kind,BrushKind::Slide{relax:true,..});
        let mut smooth_neighbors=(use_smooth_links && (relax || self.smooth_loose.is_none()))
            .then(||self.smooth_neighbors.take().unwrap_or_else(||self.make_smooth_neighbors()));
        let needs_visible=matches!(settings.kind,BrushKind::MaskSmooth|BrushKind::SurfaceSmooth{..}|BrushKind::Slide{..}|BrushKind::Smear(_)|BrushKind::Blur|BrushKind::SmearDisplacement(_));
        if needs_visible && visible_links.is_none(){visible_links=Some(self.make_visible_neighbors());}
        self.topology_dirty=attributes.dynamic_topology.is_some().then(Vec::new);
        if original_sample && self.topology_dirty.is_some(){
            self.dyntopo_original.get_or_insert_with(BTreeMap::new);
        }
        let mut topology_changed=false;
        let mut topology_work=usize::MAX;
        let tile_steps=Vec3::from(settings.tile_offset);
        let gravity=Vec3::from(settings.gravity);
        for (sample_index,sample) in samples.iter().enumerate() {
            if stopped {break;}
            let dab_index=dabs;
            dabs+=1;
            let first=start.is_none();
            if settings.pointer_driven {
                let mouse:glam::Vec2=sample.mouse_event.into();
                if let Some(previous)=previous_mouse {stroke_distance+=mouse.distance(previous);}
                previous_mouse=Some(mouse);
            }
            let event_mouse=glam::Vec2::from(sample.mouse);
            if first {anchored_mouse=event_mouse;}
            let anchor_distance=event_mouse.distance(anchored_mouse);
            let anchored_pixel=if settings.anchored && settings.edge_to_edge {
                let halfway=(anchored_mouse+event_mouse)*0.5;
                mouse_ray(halfway.to_array()).and_then(|(a,b)|self.rays.raycast_segment(
                    &self.positions,a,b,self.ray_original(original_sample),|p|!clipped(p.to_array())))
                    .map(|hit|(halfway,hit.0))
            }else{None};
            let brush_mouse=if settings.anchored {anchored_pixel.map_or(anchored_mouse,|p|p.0)}else{event_mouse};
            let center=if first || override_location {
                let _phase = crate::trace_sculpt("surface ray");
                let ray_mouse=if first {sample.mouse_event}else{brush_mouse.to_array()};
                let Some((a,b))=mouse_ray(ray_mouse) else{
                    if first && settings.ignore_background{stopped=true;break;}
                    continue;
                };
                let d=b-a;
                let len=d.length();
                if len==0. {
                    if first && settings.ignore_background{stopped=true;break;}
                    continue;
                }
                let orig=self.ray_original(original_sample);
                let accept=|x:Vec3|!clipped(x.to_array());
                let hit=self.rays.raycast(&self.positions,a,d/len,len,orig,accept).or_else(||{
                    if !settings.tube{return None;}
                    let (point,triangle,distance)=self.rays.nearest_to_ray(&self.positions,a,d/len,orig,accept)?;
                    let radius=initial_radius.unwrap_or_else(||viewport_radius(point,0.));
                    (distance<radius*radius).then_some((point,triangle))
                });
                let Some((hit,tri))=hit else{
                    if first && settings.ignore_background{stopped=true;break;}
                    continue;
                };
                let hit=if first && override_location && brush_mouse.to_array()!=sample.mouse_event {
                    let Some((from,to))=mouse_ray(brush_mouse.to_array())else{continue;};
                    let Some((jittered,_))=self.rays.raycast_segment(&self.positions,from,to,orig,accept)else{continue;};
                    jittered
                }else{hit};
                if let Some(v)=self.closest_triangle_vertex(hit,tri){
                    let face=self.rays.face_triangles.partition_point(|&i|i<=tri)-1;
                    self.active_element=Some((v,face));
                }
                let center=if override_location {hit}else{sample.center.into()};
                if first {
                    let grab=if settings.grab_active && matches!(settings.kind,BrushKind::Grab) {
                        self.closest_triangle_vertex(hit,tri).map_or(center,|v|self.position(v,false))
                    }else{center};
                    let cursor=if drag_brush {cursor_at_depth(sample.mouse_event,grab)}else{Vec3::ZERO};
                    start=Some((center,grab,cursor,sample.pressure));
                    dial.center=sample.mouse.into();
                    if settings.automask.flags!=0 && let Some(v)=self.closest_triangle_vertex(hit,tri) {
                        let face=self.rays.face_triangles.partition_point(|&i|i<=tri)-1;
                        let r=initial_radius.unwrap_or_else(||viewport_radius(center,0.))*radius_curve(sample.pressure);
                        automasking=Some(AutoMask::new(self,&settings.automask,v,face,settings.symmetry,settings.tube,settings.kind,r));
                    }
                }
                center
            } else {sample.center.into()};
            let (start_pos,depth,_,start_pressure)=start.unwrap();
            let pressure=if settings.dynamic_pressure {sample.pressure}else{start_pressure};
            let mouse=brush_mouse;
            let motion=texture_mouse.replace(mouse).map_or(glam::Vec2::ZERO,|prev|mouse-prev);
            let cursor=if drag_brush {cursor_at_depth(sample.mouse_event,depth)}else{Vec3::ZERO};
            let drag=if first {Vec3::ZERO} else if settings.kind.uses_stroke_start() ||
                (settings.anchored && matches!(settings.kind,BrushKind::Smear(_))) {
                prev_drag+(cursor-prev_cursor)
            } else {cursor-prev_cursor};
            prev_cursor=cursor;
            let drag=if settings.tube {project_plane(drag,view)}else{drag};
            let center=if matches!(settings.kind,BrushKind::SnakeHook{..}|BrushKind::Cloth(ClothBrush{mode:7,..})) {
                if first{snake_position=center;}else{snake_position+=prev_drag;}
                snake_position
            }else if settings.kind.uses_stroke_start() {depth}
                else if settings.anchored && !settings.edge_to_edge {start_pos}else{center};
            prev_drag=drag;
            let slide_delta=center-last_center;
            last_center=center;
            let initial=*initial_radius.get_or_insert_with(||viewport_radius(center,0.));
            if first { *first_radius=Some(initial); }
            let radius=if settings.anchored {
                if anchor_distance==0. {0.}
                else {viewport_radius(center,anchor_distance*if anchored_pixel.is_some(){0.5}else{1.})}
            }else{initial*radius_curve(pressure)};
            if !radius.is_finite() || radius <= 0. { continue; }
            if let Some((period,ratio))=settings.dash {
                let position=dash_step%period;
                dash_step+=1;
                if position as f32/period as f32>ratio{continue;}
            }
            let hardness=(settings.hardness*hardness_curve(pressure)).clamp(0.,1.);
            let direction=if settings.invert_direction ^ (settings.invert_stroke || sample.pen_flip) { -1. } else { 1. };
            if first {initial_flip=direction<0.;}
            let mut strength=settings.kind.strength(settings.strength,pressure_curve(pressure),direction);
            if matches!(settings.kind,BrushKind::ClayThumb) && !first {
                clay_pressure[clay_index]=pressure;
                clay_index=(clay_index+1)%clay_pressure.len();
                strength*=clay_pressure.iter().sum::<f32>()/clay_pressure.len() as f32;
                clay_angle=(clay_angle+0.8).min(60.);
            }
            if let Some(plane)=&settings.plane {
                if drag==Vec3::ZERO {continue;}
                if initial_flip && !plane.swap_on_flip {strength*=-0.5;}
            }
            if restore && !first {
                if let Some(colors)=&mut colors {colors.restore();}
                if settings.discontinuous {layer_disp.clear();}
                for (&v,&m) in &original_mask {
                    if let Some(delta)=&mut mask_delta {delta.entry(v).or_insert(self.mask[v]);}
                    self.mask[v]=m;
                    if let Some(dirty)=&mut self.topology_dirty{dirty.push(v);}
                }
                for (&v,&p) in &self.original {
                    if self.positions[v]==p {continue;}
                    if let Some(delta)=&mut self.preview_original {delta.entry(v).or_insert(self.positions[v]);}
                    self.positions[v]=p;
                    if let Some(dirty)=&mut self.topology_dirty{dirty.push(v);}
                    self.index.touch(v,&mut self.leaves);
                    if override_location {
                        for &f in vertex_faces(&self.vertex_offsets,&self.vertex_faces,v) {self.rays.touch_face(f as usize);}
                    }
                }
                self.refit(false);
            }
            if let Some((dynamic,detail))=&mut attributes.dynamic_topology {
                dynamic.update_samples(self.topology_dirty.as_mut().unwrap(),&self.positions,&self.mask);
                dynamic.changed=false;
                let max_edge=detail.max_edge(radius,radius_curve(pressure));
                let bounds=self.index.nodes.first().map_or(Bounds{min:center,max:center},|node|node.bounds);
                for &(mirror,q) in &passes {
                    let center=q*(center*mirror);
                    let direction=q*(view*mirror);
                    for tile in tile_translations(center,radius,bounds,tile_steps){
                        if !dynamic.dab_with_original(crate::DyntopoDab{
                            center:(center+tile).to_array(),view:direction.to_array(),radius,max_edge,
                            projected:settings.tube,front_only:settings.front_only,subdivide:detail.flags&(1<<12)!=0,
                            collapse:detail.flags&(1<<11)!=0 || matches!(settings.kind,BrushKind::Simplify),
                        },&mut topology_work,self.dyntopo_original.as_mut()){
                            attributes.dynamic_failed=true;
                            return Vec::new();
                        }
                    }
                }
                if dynamic.changed {
                    topology_changed=true;
                    let (mut next,sources)=dynamic.as_surface();
                    next.face_sources=sources;
                    next.original=std::mem::take(&mut self.original);
                    next.topology_dirty=self.topology_dirty.take();
                    next.dyntopo_original=self.dyntopo_original.take();
                    if let Some(original)=&mut next.dyntopo_original {
                        dynamic.refresh_original(original);
                    }
                    if use_original {
                        for &v in next.original.keys(){next.index.touch(v,&mut next.leaves);}
                        for &v in next.dyntopo_original.as_ref().unwrap_or(&next.original).keys(){
                            for &f in vertex_faces(&next.vertex_offsets,&next.vertex_faces,v){next.rays.touch_face(f as usize);}
                        }
                        next.refit(true);
                    }
                    next.active_element=self.active_element.and_then(|(v,_)|{
                        let face=vertex_faces(&next.vertex_offsets,&next.vertex_faces,v).first()?;
                        Some((v,*face as usize))
                    }).or_else(||mouse_ray(sample.mouse).and_then(|(a,b)|next.elements_under_ray(a,b,|p|!clipped(p.to_array()))));
                    *self=next;
                    if let Some((v,f))=self.active_element.filter(|_|settings.automask.flags!=0){
                        automasking=Some(AutoMask::new(self,&settings.automask,v,f,settings.symmetry,settings.tube,settings.kind,radius));
                    }else{automasking=None;}
                    smooth_neighbors=(use_smooth_links && (relax || self.smooth_loose.is_none())).then(||self.make_smooth_neighbors());
                    visible_links=needs_visible.then(||self.make_visible_neighbors());
                    detail_vectors=None;
                }
            }
            if matches!(settings.kind,BrushKind::Simplify){continue;}
            let neighbors=smooth.then_some(smooth_neighbors.as_ref());
            if settings.feather && passes.len()>1 && !matches!(settings.kind,BrushKind::Rotate|BrushKind::Smooth|BrushKind::SurfaceSmooth{..}|BrushKind::MaskSmooth|BrushKind::Elastic{..}|BrushKind::SnakeHook{..}) {
                let overlap=passes.iter().map(|&(mirror,rotation)| {
                    ((2.*radius-center.distance(rotation*(center*mirror)))/(2.*radius)).max(0.)
                }).sum::<f32>();
                let overlap=overlap.recip();
                strength*=if matches!(settings.kind,BrushKind::Mask|BrushKind::Clay|BrushKind::Plane|BrushKind::Scrape{..}){(1.+overlap)*0.5}else{overlap};
            }
            let enhance=matches!(settings.kind,BrushKind::Smooth) && strength<0.;
            if enhance && detail_vectors.is_none() {
                let links=visible_links.get_or_insert_with(||{
                    let faces=super::mesh::Faces{offsets:&self.offsets,verts:&self.corners};
                    let hidden:Vec<_>=self.rays.face_triangles.windows(2).map(|w|i32::from(w[0]==w[1])).collect();
                    super::mesh::visible_neighbors(&faces,self.positions.len(),&hidden)
                });
                detail_vectors=Some((0..self.positions.len()).map(|v|{
                    let ns=links.get(v);
                    if ns.is_empty(){return Vec3::ZERO;}
                    ns.iter().map(|&v|self.position(v,false)).sum::<Vec3>()/(ns.len() as f32)-self.position(v,false)
                }).collect::<Vec<_>>());
            }
            let rotation_angle=if matches!(settings.kind,BrushKind::Rotate) {-strength*dial.angle(sample.mouse.into())}else{0.};
            let elastic_direction=if sample.mouse[0]>dial.center.x{1.}else{-1.};
            let rake=if rake_enabled {
                if first {rake_follow=cursor;}
                let direction=rake_follow-cursor;
                let follow=radius*0.25;
                let a=direction.normalize_or_zero();
                let b=(direction-drag).normalize_or_zero();
                let angle=if direction.length_squared()>1e-10 && (direction-drag).length_squared()>1e-10
                    && a.distance_squared(b)>1e-5{
                    a.dot(b).clamp(-1.,1.).acos()*settings.rake*(direction.length()/follow).min(1.)
                }else{0.};
                if direction.length_squared()>follow*follow {rake_follow=cursor+a*follow;}
                (a.cross(b).normalize_or_zero(),angle)
            }else{(Vec3::ZERO,0.)};
            let color_tip=match settings.kind{BrushKind::Paint(paint) if paint.cube_tip()=>Some(paint.tip),_=>None};
            let tint=if let (BrushKind::Paint(p),Some(tint))=(settings.kind,&settings.paint_tint) {
                let base=if settings.invert_stroke || sample.pen_flip{p.secondary}else{p.primary};
                Some(glam::Vec4::from(tint(base,pressure,stroke_distance)))
            }else{None};
            let mut n=Vec3::ZERO;
            if settings.kind.needs_area_normal() || color_tip.is_some() {
                let _phase = crate::trace_sculpt("brush area normal");
                n=if let Some(n)=original_normal { n }
                else { match settings.sculpt_plane {
                    1=>view, 2=>Vec3::X, 3=>Vec3::Y, 4=>Vec3::Z,
                    _=> {
                        let normal_radius=radius*settings.normal_radius;
                        let tube=settings.tube.then_some(view);
                        let mut sums=[Vec3::ZERO;2];
                        if normal_radius>0. {
                            let inv=normal_radius.recip();
                            let mut add=|n:Vec3,d| {
                                let p=1.-d*inv;
                                sums[usize::from(view.dot(n)<=0.)]+=n*f32::clamp(3.*p*p-2.*p*p*p,0.,1.);
                            };
                            if self.dyntopo_original.is_some(){
                                let mut candidates=std::mem::take(&mut self.candidates);
                                self.dyntopo_original_samples(center,normal_radius,tube,&mut candidates,|_,n,d|add(n,d));
                                self.candidates=candidates;
                            }else{
                                self.candidates.clear();
                                self.index.query(0,center,normal_radius,tube,&mut self.candidates);
                                let mut normals=std::mem::take(&mut self.area_normals);
                                let sample=|&v:&usize, cache:Option<&mut NormalCache>| {
                                    if self.hidden[v]!=0 { return None; }
                                    let d=distance(self.position(v,original_sample)-center,tube);
                                    (d<=normal_radius).then(||(self.brush_normal(v,original_sample || cached_normals,cache),d))
                                };
                                if self.candidates.len()>=2048 {
                                    normals.clear();
                                    normals.par_extend(self.candidates.par_iter().with_min_len(256)
                                        .map_init(|| [FaceWeights::EMPTY; 128], |cache,v| sample(v,Some(cache))).filter_map(|n|n));
                                    for &(n,d) in &normals { add(n,d); }
                                    self.area_normals=normals;
                                } else {
                                    self.candidates.iter().filter_map(|v|sample(v,None)).for_each(|(n,d)|add(n,d));
                                    self.area_normals=normals;
                                }
                            }
                        }
                        let n=sums[0].try_normalize().or_else(||sums[1].try_normalize()).unwrap_or(Vec3::ZERO);
                        if settings.tube { (n-view*n.dot(view)).normalize_or_zero() } else { n }
                    }
                }};
                if settings.original_normal || settings.kind.uses_stroke_start() { original_normal=Some(n); }
            }
            let strips=matches!(settings.kind,BrushKind::ClayStrips{..});
            let scrape=matches!(settings.kind,BrushKind::Scrape{..});
            let cloth_plane=matches!(settings.kind,BrushKind::Cloth(ClothBrush{planar:true,..}));
            let plane_center=(settings.plane.is_some() || strips || scrape || cloth_plane).then(||{
                if settings.sculpt_plane==0 && settings.tube {n=project_plane(n,view).normalize_or_zero();}
                if (strips||scrape) && let Some(center)=original_plane_center {return center;}
                let area=settings.plane.as_ref().filter(|plane|plane.area_radius>0.).map_or(settings.normal_radius,|plane|
                    plane.area_radius*if plane.area_pressure {pressure}else{1.});
                let limit=radius*area;
                if limit<=0. {return Vec3::ZERO;}
                let tube=settings.tube.then_some(view);
                let mut sums=[Vec3::ZERO;2];
                let mut counts=[0;2];
                let mut add=|p:Vec3,n:Vec3,d:f32|{
                    let f=1.-d/limit;
                    let weight=(3.*f*f-2.*f*f*f).clamp(0.,1.);
                    let category=usize::from(view.dot(n)<=0.);
                    sums[category]+=center+(p-center)*(1.-weight);
                    counts[category]+=1;
                };
                if self.dyntopo_original.is_some(){
                    let mut candidates=std::mem::take(&mut self.candidates);
                    self.dyntopo_original_samples(center,limit,tube,&mut candidates,add);
                    self.candidates=candidates;
                }else{
                    self.candidates.clear();
                    self.index.query(0,center,limit,tube,&mut self.candidates);
                    for &v in &self.candidates{
                        if self.hidden[v]!=0 {continue;}
                        let p=self.position(v,original_sample);
                        let d=distance(p-center,tube);
                        if d<=limit{add(p,self.normal(v,original_sample || cached_normals),d);}
                    }
                }
                let result=if counts[0]!=0 {sums[0]/counts[0] as f32}else if counts[1]!=0 {sums[1]/counts[1] as f32}else{Vec3::ZERO};
                if (strips||scrape) && settings.original_plane {original_plane_center=Some(result);}
                result
            });
            if (strips || scrape || matches!(settings.kind,BrushKind::ClayThumb)) && drag==Vec3::ZERO{continue;}
            if first && matches!(settings.kind,BrushKind::Slide{..}){continue;}
            let bounds=self.index.nodes.first().map_or(Bounds{min:center,max:center},|node|node.bounds);
            for (pass,&(mirror,rotation),tile) in passes.iter().enumerate().flat_map(|(i,pass)|{
                let center=pass.1*(center*pass.0);
                tile_translations(center,radius,bounds,tile_steps).map(move |tile|(i,pass,tile))
            }) {
                let c=rotation*(center*mirror)+tile;
                let local_view=rotation*(view*mirror);
                let local_normal=rotation*(n*mirror);
                let local_normal=if matches!(settings.kind,BrushKind::Draw|BrushKind::DrawSharp|BrushKind::Plane|BrushKind::ClayStrips{..}) {
                    tilt_normal(local_normal,sample.tilt)
                }else{local_normal};
                let tube=settings.tube.then_some(local_view);
                let plane=plane_center.zip(settings.plane.as_ref()).map(|(center,plane)|{
                    let offset=settings.plane_offset*if settings.offset_pressure {pressure}else{1.};
                    let offset=if initial_flip {-offset}else{offset};
                    let point=rotation*(center*mirror)+tile+local_normal*Vec3::from(settings.scale)*(radius*offset);
                    let (height,depth)=if initial_flip && plane.swap_on_flip {(plane.depth,plane.height)}else{(plane.height,plane.depth)};
                    (point,height,depth)
                });
                let local_drag=rotation*(drag*mirror);
                let strip_shape=if let BrushKind::ClayStrips{width,roundness,trim}=settings.kind {
                    let offset=settings.plane_offset*if settings.offset_pressure {pressure}else{1.};
                    let flip=if strength<0.{-1.}else{1.};
                    let origin=rotation*(plane_center.unwrap()*mirror)+tile+local_normal*Vec3::from(settings.scale)*(radius*offset*flip);
                    let axis=tube.unwrap_or(local_normal);
                    let x=axis.cross(local_drag).normalize_or_zero();
                    let y=axis.cross(x);
                    if x==Vec3::ZERO || width<=0. {continue;}
                    Some((width,roundness,trim,origin,x,y,axis*(-flip)))
                }else{None};
                let scrape_shape=if let BrushKind::Scrape{angle,adaptive,trim}=settings.kind {
                    let x=local_normal.cross(local_drag).normalize_or_zero();
                    if x==Vec3::ZERO{continue;}
                    let y=local_normal.cross(x);
                    let mut position=c;
                    let flip=strength<0.;
                    let angle=if adaptive {
                        let range=radius*settings.normal_radius;
                        if range<=0.{continue;}
                        self.candidates.clear();
                        self.index.query(0,c,range,tube,&mut self.candidates);
                        let mut sums=[(Vec3::ZERO,Vec3::ZERO,0);2];
                        for &v in &self.candidates {
                            if self.hidden[v]!=0 || clipped(self.positions[v]){continue;}
                            let p=self.position(v,false);
                            let d=distance(p-c,tube);
                            if d>=range{continue;}
                            let local=d/range;
                            let d=if hardness==1. || local<hardness{0.}else{(local-hardness)/(1.-hardness)};
                            let normal=self.normal(v,false);
                            let f=(1.-self.mask.get(v).copied().unwrap_or(0.))*falloff(d)
                                *if settings.front_only{local_view.dot(normal).max(0.)}else{1.};
                            if f<=0.{continue;}
                            let s=&mut sums[usize::from((p-c).dot(x)<=0.)];
                            s.0+=normal*f;s.1+=p;s.2+=1;
                        }
                        if sums.iter().any(|s|s.2==0){continue;}
                        let [a,b]=sums;
                        let middle=(a.1/a.2 as f32+b.1/b.2 as f32)*0.5;
                        let mut sampled=a.0.normalize_or_zero().dot(b.0.normalize_or_zero()).clamp(-1.,1.).acos().to_degrees()+angle*pressure;
                        if local_normal.dot(c-middle)<0. {sampled=-sampled;}
                        if flip {
                            sampled=0.;
                            let offset=settings.plane_offset*if settings.offset_pressure{pressure}else{1.};
                            position=rotation*(plane_center.unwrap()*mirror)+tile+local_normal*Vec3::from(settings.scale)*(radius*offset);
                        }
                        scrape_angle=sampled*0.8+scrape_angle*0.2;
                        scrape_angle
                    }else{if flip{-angle}else{angle}};
                    let half=0.5*angle.to_radians();
                    let n0=Quat::from_axis_angle(y,half)*local_normal;
                    let n1=Quat::from_axis_angle(y,-half)*local_normal;
                    Some((position,x,y,n0,n1,angle,trim))
                }else{None};
                let thumb_plane=if matches!(settings.kind,BrushKind::ClayThumb) {
                    let across=local_normal.cross(local_drag).normalize_or_zero();
                    if across==Vec3::ZERO {continue;}
                    Some(Quat::from_axis_angle(across,-clay_angle.to_radians())*local_normal)
                }else{None};
                if let BrushKind::Cloth(brush)=settings.kind {
                    use filter_cloth::{ClothArea,ClothSimulation};
                    let area=ClothArea::Brush(brush);
                    let simulation=cloth.get_or_insert_with(||ClothSimulation::new(self,area,settings.cloth_collisions.is_some()));
                    let location=if brush.area==0 {
                        if settings.pointer_driven {rotation*(start_pos*mirror)+tile}else{tile}
                    }else{c};
                    let extent=if brush.area==0{initial}else{radius};
                    let limit=extent+extent*brush.limit;
                    let query=(brush.area!=1).then_some((location,limit,None));
                    if !first || brush.area==0 {
                        simulation.select(self,area,location,c,radius,initial,query,!first,&falloff);
                    }
                    if first{continue;}
                    if let Some(auto)=&mut automasking {
                        auto.prepare_leaves(self,&settings.automask,query,cached_normals);
                        auto.prepare(self,&settings.automask,view,simulation.vertices().iter().copied(),cached_normals);
                    }
                    let tex=settings.texture.as_ref().map(|tex|tex.dab(settings.texture_projection,mirror,rotation,tile,center,
                        if settings.tube{view}else{n},Vec3::from(settings.screen_x),mouse,motion,dab_index,radius,radius/initial));
                    let x=local_normal.cross(local_drag).normalize_or_zero();
                    let falloff_direction=local_drag.normalize_or_zero();
                    let plane_center=plane_center.map_or(c,|p|rotation*(p*mirror)+tile);
                    let gravity=rotation*(gravity*mirror);
                    let drag_direction=(rotation*(slide_delta*mirror)).normalize_or_zero();
                    let mut pending=std::mem::take(&mut self.pending);
                    let mask=|v:usize|if self.hidden[v]!=0{0.}else{1.-self.mask.get(v).copied().unwrap_or(0.)};
                    let auto=|v:usize|automasking.as_ref().map_or(1.,|a|a.factor(self,&settings.automask,v,settings.kind,mirror,rotation,local_view));
                    let sim_factor=|p|brush.simulation_factor(radius,location,p);
                    if local_drag!=Vec3::ZERO {
                        simulation.influence.fill(0.);
                        for i in 0..simulation.vertices().len(){
                            let v=simulation.vertices()[i];
                            let p=self.position(v,false);
                            let point=if brush.mode==2{simulation.init[v]}else{p};
                            let normal=self.normal(v,cached_normals);
                            let base=if clipped(point.to_array()){0.}else{mask(v)*sim_factor(p)};
                            let d=if brush.planar{(point-plane_center).dot(falloff_direction).abs()}else{distance(point-c,tube)};
                            let fade=if d>radius{0.}else{
                                let unit=d/radius;
                                let d=if unit<hardness || hardness==1.{0.}else{(unit-hardness)/(1.-hardness)};
                                falloff(d)
                            };
                            let front=if settings.front_only{local_view.dot(normal).max(0.)}else{1.};
                            let alpha=base*fade*front*auto(v)*strength*tex.as_ref().map_or(1.,|t|t.rgba(point).w);
                            let mut force=gravity*base;
                            force+=match brush.mode{
                                0=>drag_direction*alpha,
                                1=>-(local_normal*radius*Vec3::from(settings.scale)*2.)*alpha,
                                2|7=>{
                                    simulation.target[v]=point+local_drag*alpha;
                                    simulation.influence[v]=if brush.mode==7{alpha}else if brush.planar{alpha.clamp(0.,1.)}else{1.};
                                    Vec3::ZERO
                                }
                                3=>if brush.planar{
                                    (-falloff_direction*(p-plane_center).dot(falloff_direction)).normalize_or_zero()*alpha
                                }else{(c-p).normalize_or_zero()*alpha},
                                4=>{let toward=(c-p).normalize_or_zero();(x*toward.dot(x)+local_normal*toward.dot(local_normal))*alpha}
                                5=>normal*alpha,
                                6=>{simulation.length[v]+=alpha*0.01;Vec3::ZERO}
                                _=>Vec3::ZERO,
                            };
                            simulation.force[v]=force;
                        }
                    }
                    simulation.step(self,(brush.mass,brush.damping,brush.softbody),unlocked,settings.cloth_collisions.as_ref(),
                        |v,p|{let sim=sim_factor(p);let m=mask(v)*auto(v);(m*sim,m,sim)},&mut pending);
                    self.apply_dab(&pending,override_location);
                    self.pending=pending;
                    self.refit(use_original);
                    continue;
                }

                let mut target=if settings.cloth_target {
                    let area=filter_cloth::ClothArea::Target;
                    let mut sim=cloth.take().unwrap_or_else(||filter_cloth::ClothSimulation::new(self,area,false));
                    sim.select(self,area,c,c,radius,initial,(!global).then_some((c,radius,tube)),pass==0 && tile==Vec3::ZERO,&falloff);
                    Some(sim)
                }else{None};
                for _ in 0..1 {
                let secondary=SecondaryDab{center:c,view:local_view,tube,radius,hardness,
                    front_only:settings.front_only,unlocked,original:use_original,update_rays:override_location,
                    smooth:settings.auto_smooth*smooth_curve(pressure),
                    gravity:(rotation*(gravity*mirror))*Vec3::from(settings.scale)*(radius*radius)};
                let mask_texture=settings.texture.as_ref().map(|tex|tex.dab(settings.texture_projection,mirror,rotation,tile,center,
                    if settings.tube{view}else{n},Vec3::from(settings.screen_x),mouse,motion,dab_index,radius,radius/initial));
                self.candidates.clear();
                if matches!(settings.kind,BrushKind::FaceSet(_)) {
                    self.rays.index.query(0,c,radius,tube,&mut self.candidates);
                    if let Some(auto)=&mut automasking {
                        auto.prepare_leaves(self,&settings.automask,Some((c,radius,tube)),cached_normals);
                        auto.prepare(self,&settings.automask,view,self.candidates.iter().flat_map(|&tri|self.rays.triangles[tri].map(|v|v as usize)),cached_normals);
                    }
                    let auto_factor=|surface:&Self,v|{
                        let factor=automasking.as_ref().map_or(1.,|a|a.factor(surface,&settings.automask,v,settings.kind,mirror,rotation,local_view));
                        if factor==0.{return 0.;}
                        factor*mask_texture.as_ref().map_or(1.,|sample|sample.rgba(surface.position(v,false)).w)
                    };
                    for &tri in &self.candidates {
                        let f=self.rays.face_triangles.partition_point(|&i|i<=tri)-1;
                        if painted_faces.contains(&f){continue;}
                        let vertices=&self.corners[self.offsets[f] as usize..self.offsets[f+1] as usize];
                        let point=vertices.iter().map(|&v|self.position(v as usize,false)).sum::<Vec3>()/(vertices.len() as f32);
                        let d=distance(point-c,tube);
                        if d>=radius || clipped(point.to_array()){continue;}
                        let mut factor=if self.mask.is_empty(){1.}else{
                            1.-vertices.iter().map(|&v|self.mask[v as usize]).sum::<f32>()/(vertices.len() as f32)
                        };
                        if settings.front_only {
                            let mut normal=Vec3::ZERO;
                            let mut a=self.position(vertices[vertices.len()-1] as usize,false);
                            for &v in vertices {
                                let b=self.position(v as usize,false);
                                normal+=a.cross(b);
                                a=b;
                            }
                            factor*=local_view.dot(normal.normalize_or_zero()).max(0.);
                        }
                        let unit=d/radius;
                        let d=if hardness==1. || unit<hardness{0.}else{(unit-hardness)/(1.-hardness)};
                        if automasking.is_some() {
                            factor*=vertices.iter().map(|&v|auto_factor(self,v as usize)).sum::<f32>()/(vertices.len() as f32);
                        }
                        if factor*falloff(d)*strength>0.05 {painted_faces.insert(f);}
                    }
                    if secondary.smooth>0. {
                        self.candidates.clear();
                        self.index.query(0,c,radius,tube,&mut self.candidates);
                        self.apply_secondary(smooth_neighbors.as_ref(),&secondary,&falloff,&clipped,&auto_factor);
                    }
                    continue;
                }
                if global {self.candidates.extend(0..self.positions.len());}
                else {
                    let _phase = crate::trace_sculpt("brush node query");
                    let (query,r)=if let Some((width,_,_,origin,..))=strip_shape {
                        (origin,radius*(2.+width*width).sqrt()+(origin-c).length())
                    }else if let Some([_,scale])=color_tip{(c,radius*(2.+scale*scale).sqrt())}
                    else{(plane.map_or(c,|(p,_,_)|p),radius)};
                    self.index.query(0,query,r,if plane.is_some(){None}else{tube},&mut self.candidates);
                }
                if let Some(auto)=&mut automasking {
                    let radius_scale=if matches!(settings.kind,BrushKind::Draw) && settings.original_normal{2.}else{1.};
                    let all=global || matches!(settings.kind,BrushKind::Pose(_)|BrushKind::Boundary(_));
                    auto.prepare_leaves(self,&settings.automask,(!all).then_some((c,radius*radius_scale,tube)),cached_normals);
                    auto.prepare(self,&settings.automask,view,self.candidates.iter().copied(),cached_normals);
                }
                let auto_factor=|surface:&Self,v|{
                    let factor=automasking.as_ref().map_or(1.,|a|a.factor(surface,&settings.automask,v,settings.kind,mirror,rotation,local_view));
                    if factor==0.{return 0.;}
                    factor*mask_texture.as_ref().map_or(1.,|sample|sample.rgba(surface.position(v,matches!(settings.kind,BrushKind::DrawSharp))).w)
                };
                if matches!(settings.kind,BrushKind::Pose(_)|BrushKind::Boundary(_)) {
                    let key=(pass,tile.to_array().map(f32::to_bits));
                    let mut pending=std::mem::take(&mut self.pending);
                    pending.clear();
                    let invert=settings.invert_stroke || sample.pen_flip;
                    match settings.kind {
                        BrushKind::Boundary(brush)=>{
                            let boundary=boundaries.entry(key).or_insert_with(||{
                                let hit=if pass==0 && tile==Vec3::ZERO {self.active_element}
                                else{stroke_boundary::nearest(self,c,initial).map(|v|(v,usize::MAX))};
                                let (active,face)=hit?;
                                if let Some(grid)=&self.grid_layout {
                                    stroke_boundary::BoundaryStroke::new_grid(self,grid,brush,active,face,initial,&falloff)
                                }else{
                                    stroke_boundary::BoundaryStroke::new(self,brush,active,initial,&falloff)
                                }
                            });
                            if let Some(boundary)=boundary {
                                boundary.deform(self,brush,tile,local_drag,strength,radius,invert,unlocked,&clipped,&auto_factor,&mut pending);
                            }
                        }
                        BrushKind::Pose(brush)=>{
                            let pose=poses.entry(key).or_insert_with(||{
                                let (v,f)=if pass==0 && tile==Vec3::ZERO {self.active_element?}else{
                                    let v=stroke_boundary::nearest(self,c,initial)?;
                                    let f=*vertex_faces(&self.vertex_offsets,&self.vertex_faces,v).first()? as usize;
                                    (v,f)
                                };
                                let neighbors=pose_neighbors.get_or_insert_with(||stroke_pose::topology(self,brush.disconnected_distance));
                                stroke_pose::PoseStroke::new(self,brush,(v,f),c,initial,&settings.automask.sets,neighbors)
                            });
                            let area=|s:&Self,v|{
                                let p=rotation.conjugate()*(s.position(v,true)-tile);
                                let seed=Vec3::from(start_pos)*mirror;
                                if (0..3).any(|i|settings.symmetry&(1<<i)!=0 && ((seed[i]<0. && p[i]>=0.)||(seed[i]>=0. && p[i]<0.))) {0.}
                                else{auto_factor(s,v)}
                            };
                            if let Some(pose)=pose{
                                pose.deform(self,brush,local_drag,dial.center.x-mouse.x,strength,invert,unlocked,&falloff,&clipped,&area,&mut pending);
                            }
                        }
                        _=>unreachable!(),
                    }
                    self.apply_brush_rows(&pending,override_location,&mut target);
                    self.pending=pending;
                    self.refit(use_original);
                    continue;
                }
                if let Some(colors)=&mut colors {
                    let drag=if settings.anchored{local_drag}else{rotation*(slide_delta*mirror)};
                    let tip_frame=color_tip.map(|_|{
                        let z=tube.unwrap_or(local_normal).try_normalize().unwrap_or(local_view);
                        let motion=rotation*(Vec3::from(settings.screen_x)*mirror);
                        let y=z.cross(motion).try_normalize().unwrap_or_else(||z.any_orthonormal_vector());
                        (y.cross(z),y,z)
                    });
                    let color_texture=settings.color_texture.as_ref().map(|tex|tex.dab(settings.texture_projection,mirror,rotation,tile,center,
                        if settings.tube{view}else{n},Vec3::from(settings.screen_x),mouse,motion,dab_index,radius,radius/initial));
                    colors.apply(self,visible_links.as_ref(),&ColorDab{kind:settings.kind,center:c,
                        view:local_view,tube,radius,strength,hardness,front_only:settings.front_only,
                        invert:settings.invert_stroke || sample.pen_flip,pressure,alpha:settings.strength,drag,tip_frame,tint,
                        color_texture:color_texture.as_ref()},
                        &falloff,&clipped,&auto_factor);
                    self.apply_secondary(smooth_neighbors.as_ref(),&secondary,&falloff,&clipped,&auto_factor);
                    continue;
                }
                let dab=Dab{settings,radius,initial_radius:initial,strength,pressure,center:c,
                    view:local_view,normal:local_normal,drag:local_drag,
                    rotation_angle:rotation_angle*(mirror.x*mirror.y*mirror.z),
                    elastic_direction:elastic_direction*if matches!(settings.kind,BrushKind::Elastic{mode:4,..}) {mirror.x*mirror.y*mirror.z}else{1.},
                    rake_axis:rotation*(rake.0*mirror)*(mirror.x*mirror.y*mirror.z),rake_angle:rake.1};
                if mask_brush {
                    if self.candidates.is_empty(){continue;}
                    self.mask.resize(self.positions.len(),0.);
                    let stages=if matches!(settings.kind,BrushKind::MaskSmooth){strength.clamp(0.,1.)*4.}else{1.};
                    for step in 0..stages.ceil() as usize {
                        let amount=(stages-step as f32).min(1.);
                        mask_pending.clear();
                        for &v in &self.candidates {
                            if self.hidden[v]!=0 || clipped(self.positions[v]){continue;}
                            let dist=distance(self.position(v,false)-c,tube);
                            if dist>=radius{continue;}
                            let unit=dist/radius;
                            let dist=if hardness==1. || unit<hardness{0.}else{(unit-hardness)/(1.-hardness)};
                            let mut factor=falloff(dist)*auto_factor(self,v);
                            if settings.front_only {factor*=local_view.dot(self.normal(v,false)).max(0.);}
                            let old=self.mask[v];
                            let next=if let Some(links)=&visible_links {
                                let ns=links.get(v);
                                if ns.is_empty(){continue;}
                                let avg=ns.iter().map(|&w|self.mask[w]).sum::<f32>()/ns.len() as f32;
                                old+(avg-old)*(factor*amount)
                            }else{old+strength*factor*if strength>0.{1.-old}else{old}};
                            let next=next.clamp(0.,1.);
                            if next!=old {mask_pending.push((v,next));}
                        }
                        for &(v,next) in &mask_pending {
                            original_mask.entry(v).or_insert(self.mask[v]);
                            if let Some(delta)=&mut mask_delta {delta.entry(v).or_insert(self.mask[v]);}
                            self.mask[v]=next;
                            if let Some(dirty)=&mut self.topology_dirty{dirty.push(v);}
                        }
                    }
                    continue;
                }
                if let BrushKind::Layer(height)=settings.kind {
                    let base=&settings.layer_base;
                    let channel=|v|base.as_ref().and_then(|b|b.displacement.get(v)).copied().unwrap_or(0.);
                    layer_pending.clear();
                    for &v in &self.candidates {
                        let limit=1.-self.mask.get(v).copied().unwrap_or(0.);
                        let p=self.position(v,false);
                        if self.hidden[v]!=0 || limit<=0. || clipped(p.to_array()){continue;}
                        let orig=self.position(v,true);
                        let d=distance(orig-c,tube);
                        if d>=radius{continue;}
                        let dist=falloff_distance(d,radius,hardness);
                        let mut factor=limit;
                        if settings.front_only{factor*=local_view.dot(self.normal(v,cached_normals)).max(0.);}
                        factor*=falloff(dist);
                        factor*=auto_factor(self,v);
                        let prev=layer_disp.get(&v).copied().unwrap_or_else(||channel(v));
                        let step=if base.is_some() && settings.invert_stroke {
                            let amount=(factor*strength*prev).abs();
                            if prev>0.{-amount}else{amount}
                        }else{factor*strength*(1.05-prev.abs())};
                        let next=(prev+step).clamp(-limit,limit);
                        let (original,normal)=if let Some(base)=base {
                            let row=v*3;
                            (Vec3::from_slice(&base.positions[row..row+3]),Vec3::from_slice(&base.normals[row..row+3]))
                        }else{(orig,self.normal(v,true))};
                        let offset=normal*height*next;
                        let out=(p+(original+offset-p)*factor*unlocked).to_array();
                        if next!=prev || out!=self.positions[v] {layer_pending.push((v,next,out));}
                    }
                    for &(v,f,p) in &layer_pending {
                        layer_disp.insert(v,f);
                        if self.positions[v]==p {continue;}
                        if let Some(sim)=&mut target{sim.target[v]=p.into();}
                        else{self.apply_dab(&[(v,p)],override_location);}
                    }
                    self.refit(true);
                    self.apply_secondary(smooth_neighbors.as_ref(),&secondary,&falloff,&clipped,&auto_factor);
                    continue;
                }
                if let BrushKind::SurfaceSmooth{alpha,beta,steps}=settings.kind {
                    let links=visible_links.as_ref().unwrap();
                    smooth_factors.clear();
                    for &v in &self.candidates {
                        let p=self.position(v,false);
                        let distance=distance(p-c,tube);
                        let mut f=0.;
                        if self.hidden[v]==0 && distance<radius && !clipped(p.to_array()) {
                            let unit=distance/radius;
                            let unit=if hardness==1. || unit<hardness{0.}else{(unit-hardness)/(1.-hardness)};
                            f=(1.-self.mask.get(v).copied().unwrap_or(0.))*falloff(unit)*strength*auto_factor(self,v);
                            if settings.front_only {f*=local_view.dot(self.normal(v,false)).max(0.);}
                        }
                        smooth_factors.push(f.clamp(0.,1.));
                    }
                    for _ in 0..steps {
                        smooth_pending.clear();
                        for (&v,&f) in self.candidates.iter().zip(&smooth_factors) {
                            let p=self.position(v,false);
                            let q=self.position(v,true);
                            let ns=links.get(v);
                            let avg=if ns.is_empty(){Vec3::ZERO}else{ns.iter().map(|&w|self.position(w,false)).sum::<Vec3>()/(ns.len() as f32)};
                            laplacian.insert(v,avg-(q*alpha+p*(1.-alpha)));
                            let result=(p+(avg-p)*f*unlocked).to_array();
                            if result!=self.positions[v] {smooth_pending.push((v,result));}
                        }
                        self.apply_brush_rows(&smooth_pending,override_location,&mut target);
                        smooth_pending.clear();
                        for (&v,&f) in self.candidates.iter().zip(&smooth_factors) {
                            if f==0.{continue;}
                            let ns=links.get(v);
                            let avg=if ns.is_empty(){Vec3::ZERO}else{ns.iter().map(|w|laplacian.get(w).copied().unwrap_or_default()).sum::<Vec3>()/(ns.len() as f32)};
                            let delta=-(avg*(1.-beta)+laplacian[&v]*beta);
                            let result=(self.position(v,false)+delta*f*unlocked).to_array();
                            if result!=self.positions[v] {smooth_pending.push((v,result));}
                        }
                        self.apply_brush_rows(&smooth_pending,override_location,&mut target);
                    }
                    self.refit(true);
                    continue;
                }
                let smooth_steps=if matches!(settings.kind,BrushKind::Slide{relax:true,..}) {4.}
                    else if neighbors.is_some() && !enhance{strength.clamp(0.,1.)*4.}else{1.};
                let steps=smooth_steps.ceil() as usize;
                let use_vertex_normal = matches!(settings.kind,BrushKind::Inflate) || settings.front_only
                    || (matches!(settings.kind,BrushKind::Grab) && settings.grab_silhouette);
                let normal_push = if !enhance && neighbors.is_none() && strip_shape.is_none()
                    && scrape_shape.is_none() && plane.is_none() && thumb_plane.is_none() {
                    dab.normal_push()
                } else { None };
                // The final flush can refit directly to the final positions
                // when no later pass, dab or secondary effect reads the bounds.
                let final_pass=!interactive && sample_index+1==samples.len() &&
                    passes.len()==1 && tile_steps==Vec3::ZERO && target.is_none() &&
                    secondary.smooth<=0. && secondary.gravity==Vec3::ZERO;
                for step in 0..steps {
                    let last=final_pass && step+1==steps;
                    let defer=last && use_original;
                    let multiplier=(smooth_steps-step as f32).min(1.);
                    let mut pending=std::mem::take(&mut self.pending);
                    pending.clear();
                    let deform=|&v:&usize, cache:Option<&mut NormalCache>| {
                        if self.hidden[v]!=0 || self.mask.get(v).is_some_and(|&m|m>=1.) { return None; }
                        let p=Vec3::from(self.positions[v]);
                        let orig=matches!(settings.kind,BrushKind::Grab|BrushKind::Thumb|BrushKind::DrawSharp|BrushKind::Rotate|BrushKind::Elastic{..}|BrushKind::Slide{..});
                        if global {
                            let q=self.position(v,orig);
                            if !matches!(settings.kind,BrushKind::SnakeHook{elastic:true}) && clipped(q.to_array()){return None;}
                            let factor=(1.-self.mask.get(v).copied().unwrap_or(0.))*auto_factor(self,v);
                            let out=(p+dab.translation(q,Vec3::ZERO,factor)*unlocked).to_array();
                            return (out!=self.positions[v]).then_some((v,out));
                        }
                        let (d,special_delta)=if let Some((width,roundness,trim,point,x,y,z))=strip_shape{
                            let q=if let Some(view)=tube {c+project_plane(p-c,view)-point}else{p-point};
                            let x=q.dot(x).abs()/radius;
                            let y=q.dot(y).abs()/(radius*width);
                            let depth=if tube.is_some(){settings.plane_offset}else{q.dot(z)/radius};
                            if x>1. || y>1. || depth<=0. || depth>=1. || depth>trim{return None;}
                            let edge=1.-roundness;
                            let excess=glam::Vec2::new((x-edge).max(0.),(y-edge).max(0.));
                            let d=if roundness>0. {(excess.length()/roundness).min(1.)*radius}else{0.};
                            (d,Some(local_normal*(strength*radius*depth*(1.-depth))))
                        }else if let Some((origin,x,y,n0,n1,angle,trim))=scrape_shape {
                            let q=p-c;
                            if distance(q,tube)>=radius{return None;}
                            let axis=if q.dot(x)>0.{n0}else{n1};
                            let depth=(p-origin).dot(axis);
                            if (angle>=0. && depth<=0.) || depth.abs()>radius*trim {return None;}
                            ((q+y*q.dot(y)).length(),Some(-axis*(depth*strength.abs())))
                        }else if let Some((point,height,depth))=plane {
                            let q=p-point;
                            let z=q.dot(local_normal);
                            let width=if z<0. {depth}else{height};
                            if width==0. || local_normal==Vec3::ZERO {return None;}
                            let lateral=project_plane(q,local_normal);
                            ((lateral.length_squared()+(z/width).powi(2)).sqrt(),Some(-local_normal*(z*width*strength)))
                        }else {
                            let d=distance(self.position(v,orig)-c,tube);
                            (d,thumb_plane.map(|n|n*((c-p).dot(n)*strength)))
                        };
                        if d>=radius || clipped(self.positions[v]) { return None; }
                        let mut f=1.-self.mask.get(v).copied().unwrap_or(0.);
                        let dist=falloff_distance(d,radius,hardness);
                        let normal=if use_vertex_normal {
                            self.brush_normal(v,orig || cached_normals,cache)
                        } else { Vec3::ZERO };
                        if settings.front_only { f*=local_view.dot(normal).max(0.); }
                        f*=falloff(dist);
                        f*=auto_factor(self,v);
                        let delta=if let Some(push) = normal_push {
                            push.offset(normal)*f
                        }else if enhance {
                            detail_vectors.as_ref().unwrap()[v]*(strength.clamp(-1.,1.)*f)
                        }else if let BrushKind::Slide{direction,relax}=settings.kind {
                            let ns=visible_links.as_ref().unwrap().get(v);
                            if relax {
                                if ns.len()<=2{return None;}
                                let edges=smooth_neighbors.as_ref().unwrap().get(v);
                                if edges.is_empty(){return None;}
                                let mut sum=Vec3::ZERO;
                                let mut edge_normal=Vec3::ZERO;
                                for &w in edges {
                                    let q=self.position(w,false)-p;
                                    sum+=q;
                                    edge_normal+=q.normalize_or_zero();
                                }
                                let normal=if edges.len()==2 && edges.len()!=ns.len(){edge_normal.normalize_or_zero()}else{self.normal(v,false)};
                                project_plane(sum/(edges.len() as f32),normal)*(strength*f).clamp(0.,1.)
                            }else{
                                let toward=match direction {
                                    1=>(c-p).normalize_or_zero(),2=>(p-c).normalize_or_zero(),
                                    _=>(rotation*(slide_delta*mirror)).normalize_or_zero(),
                                };
                                ns.iter().map(|&w|{
                                    let delta=self.position(w,false)-p;
                                    delta.normalize_or_zero()*toward.dot(delta).max(0.)
                                }).sum::<Vec3>()*(strength*f)
                            }
                        }else if matches!(settings.kind,BrushKind::EraseDisplacement) {
                            (Vec3::from(settings.limit_positions[v])-p)*(strength*f)
                        }else if let BrushKind::SmearDisplacement(mode)=settings.kind {
                            let forward=match mode {
                                1=>c-p,2=>p-c,_=>rotation*(slide_delta*mirror),
                            }.normalize_or_zero();
                            let limit=Vec3::from(settings.limit_positions[v]);
                            let mut disp=p-limit;
                            let mut total=1.;
                            for &w in visible_links.as_ref().unwrap().get(v) {
                                let other=Vec3::from(settings.limit_positions[w]);
                                let weight=(-forward.dot((other-limit).normalize_or_zero())).clamp(0.,1.);
                                disp+=(self.position(w,false)-other)*weight;
                                total+=weight;
                            }
                            (limit+disp/total-p)*(strength.clamp(0.,1.)*f)
                        }else if let BrushKind::SceneProject{brush_normal,bidirectional,offset}=settings.kind {
                            let direction=if brush_normal{-local_normal}else{-local_view};
                            let mut hit=f32::MAX;
                            for target in &settings.project_targets {
                                if let Some(d)=target.ray_distance(p,direction,hit.abs()){hit=d;}
                                if bidirectional && let Some(d)=target.ray_distance(p,-direction,hit.abs()){hit=-d;}
                            }
                            if hit==f32::MAX{return None;}
                            direction*((hit-offset)*strength*f)
                        }else if let Some(neighbors)=neighbors {
                            (self.smooth_average(v, neighbors)?-p)*(multiplier*f)
                        }else if let Some(delta)=special_delta{delta*f}else{dab.translation(self.position(v,orig),normal,f)};
                        let out=(p+delta*unlocked).to_array();
                        (out!=self.positions[v]).then_some((v,out))
                    };
                    {
                        let _phase = crate::trace_sculpt("falloff and displacement");
                        if self.candidates.len()>=2048 {
                            let vertices = self.candidates.par_iter().with_min_len(256);
                            if use_vertex_normal {
                                pending.par_extend(vertices.map_init(|| [FaceWeights::EMPTY; 128],
                                    |cache,v| deform(v,Some(cache))).filter_map(|row|row));
                            } else {
                                pending.par_extend(vertices.filter_map(|v|deform(v,None)));
                            }
                        } else {
                            pending.extend(self.candidates.iter().filter_map(|v|deform(v,None)));
                        }
                    }
                    if last && self.original.is_empty() && self.topology_dirty.is_none() {
                        if !global && plane.is_none() && matches!(settings.kind, BrushKind::Draw | BrushKind::Inflate) {
                            final_region = Some((c, radius, tube));
                        }
                        {
                            let _phase = crate::trace_sculpt("order final coordinate rows");
                            if pending.len() >= 16_384 {
                                pending.par_sort_unstable_by_key(|&(vertex, _)| vertex);
                            } else {
                                pending.sort_unstable_by_key(|&(vertex, _)| vertex);
                            }
                        }
                        let _phase = crate::trace_sculpt("write final coordinate rows");
                        self.write_final_dab(&pending, &mut final_rows, final_region.is_none());
                    } else {
                        self.apply_brush_rows(&pending,override_location&&!defer,&mut target);
                        if !defer {self.refit(use_original);}
                    }
                    self.pending=pending;
                }
                self.apply_secondary(smooth_neighbors.as_ref(),&secondary,&falloff,&clipped,&auto_factor);
                }
                if let Some(mut target)=target {
                    if pass==0 && tile==Vec3::ZERO{
                        let mut pending=std::mem::take(&mut self.pending);
                        target.step(self,(1.,0.,0.),unlocked,None,|v,_|{
                            let m=if self.hidden[v]!=0{0.}else{1.-self.mask.get(v).copied().unwrap_or(0.)};
                            (m*automasking.as_ref().map_or(1.,|a|a.factor(self,&settings.automask,v,settings.kind,mirror,rotation,local_view)),m,1.)
                        },&mut pending);
                        self.apply_dab(&pending,override_location);
                        self.pending=pending;
                        self.refit(use_original);
                    }
                    cloth=Some(target);
                }
            }
        }
        if let Some((dynamic,_))=&mut attributes.dynamic_topology{
            dynamic.update_samples(self.topology_dirty.as_mut().unwrap(),&self.positions,&self.mask);
            dynamic.changed=topology_changed;
        }
        self.topology_dirty=None;
        if smooth_neighbors.is_some() {self.smooth_neighbors=smooth_neighbors;}
        if let Some((state,rows))=preview {
            self.preview_position_rows(rows);
            rows.masks.extend(mask_delta.unwrap().into_iter().filter_map(|(v,before)|{
                let after=self.mask[v];
                (before!=after).then_some((v as u32,after))
            }));
            let colors=colors.map(|colors|colors.preview(&mut rows.colors)).unwrap_or_default();
            *state=SculptStrokeState {
                original_normal,automasking,colors,original_mask,layer_disp,laplacian,detail_vectors,painted_faces,
                dial,rake_follow,snake_position,start,anchored_mouse,prev_cursor,prev_drag,initial_flip,clay_angle,clay_pressure,
                clay_index,original_plane_center,last_center,previous_mouse,stroke_distance,scrape_angle,visible_links,
                texture_mouse,dash_step,boundaries,poses,pose_neighbors,cloth,dabs,stopped,previous_active,
            };
            return Vec::new();
        }
        if let Some(colors)=colors {
            attributes.ensure_color=first_radius.is_some();
            colors.rows(&mut attributes.colors);
        }
        if let Some(base)=&settings.layer_base {
            attributes.layer.extend(layer_disp.into_iter().filter(|&(v,value)|
                value!=base.displacement.get(v).copied().unwrap_or(0.)));
        }
        if let BrushKind::FaceSet(id)=settings.kind {
            attributes.face_sets.extend(painted_faces.into_iter().map(|f|(f,id)));
        }
        attributes.masks.extend(original_mask.into_iter().filter_map(|(v,before)|{
            let after=self.mask[v];
            (before!=after).then_some((v,after))
        }));
        if final_rows.is_empty() {
            self.finish_position_rows(use_original || !override_location,false)
        } else {
            if let Some((center, radius, tube)) = final_region {
                let _phase = crate::trace_sculpt("refit dab footprint");
                let positions = &self.positions;
                let triangles = &self.rays.triangles;
                self.index.refit_region(center, radius, tube, |v| Bounds::empty().point(positions[v].into()));
                self.rays.index.refit_region(center, radius, tube, |i| triangle_bounds(triangles[i], positions));
            } else {
                self.refit(false);
            }
            final_rows
        }
    }

    pub fn finish_interactive(&mut self,state:SculptStrokeState,settings:&BrushSettings,
        started:bool,attributes:&mut SculptStrokeAttributes)->Vec<SculptPositionChange> {
        let SculptStrokeState{colors,original_mask,layer_disp,painted_faces,..}=state;
        if matches!(settings.kind,BrushKind::Paint(_)|BrushKind::Smear(_)|BrushKind::Blur) {
            attributes.ensure_color=started;
            ColorStroke::new(&settings.colors,colors,false).rows(&mut attributes.colors);
        }
        if let Some(base)=&settings.layer_base {
            attributes.layer.extend(layer_disp.into_iter().filter(|&(v,value)|
                value!=base.displacement.get(v).copied().unwrap_or(0.)));
        }
        if let BrushKind::FaceSet(id)=settings.kind {
            attributes.face_sets.extend(painted_faces.into_iter().map(|f|(f,id)));
        }
        attributes.masks.extend(original_mask.into_iter().filter_map(|(v,before)|{
            let after=self.mask[v];
            (before!=after).then_some((v,after))
        }));
        self.finish_position_rows(true,false)
    }

    pub fn cancel_interactive(&mut self,state:SculptStrokeState) {
        if state.dabs!=0 {self.active_element=state.previous_active;}
        for (v,before) in state.original_mask {self.mask[v]=before;}
        self.finish_position_rows(true,true);
    }

    fn preview_position_rows(&mut self,rows:&mut StrokeRows) {
        let mut before=self.preview_original.take().unwrap();
        before.retain(|&v,p|*p!=self.positions[v]);
        let mut affected=std::collections::BTreeSet::new();
        for &v in before.keys() {
            affected.insert(v);
            for &f in vertex_faces(&self.vertex_offsets,&self.vertex_faces,v) {
                let f=f as usize;
                affected.extend(self.corners[self.offsets[f] as usize..self.offsets[f+1] as usize].iter().map(|&v|v as usize));
            }
        }
        for v in affected {
            let normal=self.normal(v,false);
            if before.contains_key(&v) || normal!=self.normal_at(v,|v|before.get(&v).copied().unwrap_or(self.positions[v]).into(),None) {
                rows.vertices.push(v as u32);
                rows.positions.push(self.positions[v]);
                rows.normals.push(normal.to_array());
            }
        }
    }

    fn finish_position_rows(&mut self,refit:bool,cancel:bool)->Vec<SculptPositionChange> {
        let _phase = crate::trace_sculpt("stroke final rows");
        self.dyntopo_original=None;
        let original=std::mem::take(&mut self.original);
        if refit {
            for &v in original.keys() {
                self.index.touch(v,&mut self.leaves);
                for &f in vertex_faces(&self.vertex_offsets,&self.vertex_faces,v) {self.rays.touch_face(f as usize);}
            }
            if cancel {
                for (&v,&p) in &original {self.positions[v]=p;}
            }
            self.refit(false);
        }
        if cancel {return Vec::new();}
        original.into_iter().filter_map(|(i,before)|{
            let after=self.positions[i];
            (before!=after).then_some(SculptPositionChange{vertex:i,before,after})
        }).collect()
    }

    fn apply_brush_rows(&mut self,rows:&[(usize,[f32;3])],update_rays:bool,target:&mut Option<filter_cloth::ClothSimulation>) {
        if let Some(sim)=target{sim.apply_targets(rows);}
        else{self.apply_dab(rows,update_rays);}
    }

    /// No remaining dab can read an original sample. Emit the undo rows
    /// directly rather than building and then walking a per-vertex map.
    fn write_final_dab(&mut self, pending: &[(usize, [f32;3])], rows: &mut Vec<SculptPositionChange>, mark_dirty: bool) {
        rows.reserve(pending.len());
        for &(vertex, after) in pending {
            let before = std::mem::replace(&mut self.positions[vertex], after);
            rows.push(SculptPositionChange { vertex, before, after });
        }
        if mark_dirty {
            for &(vertex, _) in pending {
                self.index.touch(vertex, &mut self.leaves);
                for &f in vertex_faces(&self.vertex_offsets, &self.vertex_faces, vertex) {
                    self.rays.touch_face(f as usize);
                }
            }
        }
    }

    pub(crate) fn apply_dab(&mut self,rows:&[(usize,[f32;3])],update_rays:bool) {
        let _phase = crate::trace_sculpt("capture original and update touched rows");
        for &(v,p) in rows {
            if let Some(original)=&mut self.dyntopo_original {
                original.entry(v).or_insert(self.positions[v]);
            }
            self.original.entry(v).or_insert(self.positions[v]);
            if let Some(delta)=&mut self.preview_original {delta.entry(v).or_insert(self.positions[v]);}
            self.positions[v]=p;
            if let Some(dirty)=&mut self.topology_dirty{dirty.push(v);}
            self.index.touch(v,&mut self.leaves);
            if update_rays {
                for &f in vertex_faces(&self.vertex_offsets,&self.vertex_faces,v) {self.rays.touch_face(f as usize);}
            }
        }
    }

    fn apply_secondary(&mut self,neighbors:Option<&super::mesh::Groups>,d:&SecondaryDab,falloff:&impl Fn(f32)->f32,clipped:&impl Fn([f32;3])->bool,automask:&impl Fn(&Self,usize)->f32) {
        if d.smooth<=0. && d.gravity==Vec3::ZERO{return;}
        let mut pending=std::mem::take(&mut self.pending);
        let stages=d.smooth.clamp(0.,1.)*4.;
        let steps=stages.ceil() as usize;
        for step in 0..steps+usize::from(d.gravity!=Vec3::ZERO) {
            pending.clear();
            let gravity=step==steps;
            let step=(stages-step as f32).min(1.);
            for &v in &self.candidates {
                let p=self.position(v,false);
                if self.hidden[v]!=0 || clipped(p.to_array()){continue;}
                let mut factor=1.-self.mask.get(v).copied().unwrap_or(0.);
                if factor==0.{continue;}
                let dist=distance(p-d.center,d.tube);
                if dist>=d.radius{continue;}
                let x=dist/d.radius;
                let x=if d.hardness==1. || x<d.hardness{0.}else{(x-d.hardness)/(1.-d.hardness)};
                factor*=falloff(x)*automask(self,v);
                if d.front_only {factor*=d.view.dot(self.normal(v,false)).max(0.);}
                let delta=if gravity{d.gravity}else{
                    let Some(average) = self.smooth_average(v, neighbors) else { continue; };
                    (average-p)*step
                };
                let out=(p+delta*factor*d.unlocked).to_array();
                if out!=self.positions[v]{pending.push((v,out));}
            }
            self.apply_dab(&pending,d.update_rays);
        }
        self.refit(d.original);
        self.pending=pending;
    }

    fn make_visible_neighbors(&self)->super::mesh::Groups {
        let faces=super::mesh::Faces{offsets:&self.offsets,verts:&self.corners};
        let hidden=self.rays.face_triangles.windows(2).map(|w|i32::from(w[0]==w[1])).collect::<Vec<_>>();
        super::mesh::visible_neighbors(&faces,self.positions.len(),&hidden)
    }

    fn smooth_average(&self, v: usize, dense: Option<&super::mesh::Groups>) -> Option<Vec3> {
        if let Some(dense) = dense {
            let ns = dense.get(v);
            return (!ns.is_empty()).then(|| ns.iter().map(|&w| self.position(w, false)).sum::<Vec3>() / ns.len() as f32);
        }
        let faces = vertex_faces(&self.vertex_offsets, &self.vertex_faces, v);
        let cap = 2 * faces.len();
        let (mut edges, mut visible) = ([(0, 0u8); 16], [0; 16]);
        let mut heap;
        let (edges, visible) = if cap <= 16 { (&mut edges[..], &mut visible[..]) } else {
            heap = (vec![(0, 0u8); cap], vec![0; cap]);
            (&mut heap.0[..], &mut heap.1[..])
        };
        let (mut n, mut shown) = (0, 0);
        for &f in faces {
            let f = f as usize;
            let face = &self.corners[self.offsets[f] as usize..self.offsets[f + 1] as usize];
            let i = face.iter().position(|&w| w as usize == v).unwrap();
            let hide = self.rays.face_triangles[f] == self.rays.face_triangles[f + 1];
            for w in [face[if i == 0 { face.len() - 1 } else { i - 1 }], face[if i + 1 == face.len() { 0 } else { i + 1 }]] {
                let j = edges[..n].iter().position(|&(id, _)| id == w).unwrap_or(n);
                if j == n { edges[n] = (w, 0); n += 1; }
                edges[j].1 = (edges[j].1 + 1).min(2);
                if !hide && !visible[..shown].contains(&j) {
                    visible[shown] = j;
                    shown += 1;
                }
            }
        }
        let boundary = edges[..n].iter().any(|&(_, count)| count == 1)
            || self.smooth_loose.as_ref().is_some_and(|loose| loose.get(v) == Some(&true));
        if boundary && shown == 2 { return None; }
        let mut sum = Vec3::ZERO;
        let mut count = 0;
        for &i in &visible[..shown] {
            let (w, face_count) = edges[i];
            if !boundary || face_count == 1 {
                sum += self.position(w as usize, false);
                count += 1;
            }
        }
        (count != 0).then(|| sum / count as f32)
    }

    fn make_smooth_neighbors(&self) -> super::mesh::Groups {
        super::mesh::smooth_neighbors(
            super::mesh::Faces { offsets:&self.offsets, verts:&self.corners },
            self.positions.len(), &self.edges, &self.rays.face_triangles,
        )
    }

    pub(crate) fn refit(&mut self,preserve_original:bool) {
        let _phase = crate::trace_sculpt("refit touched bounds");
        let original=preserve_original.then_some(&self.original);
        let positions=&self.positions;
        self.index.refit(&mut self.leaves,|v|{
            let b=Bounds::empty().point(positions[v].into());
            original.and_then(|orig|orig.get(&v)).map_or(b,|&p|b.point(p.into()))
        });
        let ray_original=preserve_original.then(||self.dyntopo_original.as_ref().unwrap_or(&self.original));
        self.rays.refit(positions,ray_original);
    }
}

pub(super) fn closest_on_triangle(p:Vec3,a:Vec3,b:Vec3,c:Vec3)->Vec3 {
    let (ab,ac,ap)=(b-a,c-a,p-a);
    let (d1,d2)=(ab.dot(ap),ac.dot(ap));
    if d1<=0. && d2<=0. {return a;}
    let bp=p-b;
    let (d3,d4)=(ab.dot(bp),ac.dot(bp));
    if d3>=0. && d4<=d3 {return b;}
    let vc=d1*d4-d3*d2;
    if vc<=0. && d1>=0. && d3<=0. {
        let length = d1 - d3;
        return if length == 0. { a } else { a + ab * (d1 / length) };
    }
    let cp=p-c;
    let (d5,d6)=(ab.dot(cp),ac.dot(cp));
    if d6>=0. && d5<=d6 {return c;}
    let vb=d5*d2-d1*d6;
    if vb<=0. && d2>=0. && d6<=0. {
        let length = d2 - d6;
        return if length == 0. { a } else { a + ac * (d2 / length) };
    }
    let va=d3*d6-d5*d4;
    let (t, u) = (d4-d3, d5-d6);
    if va<=0. && t>=0. && u>=0. {
        let length = t + u;
        return if length == 0. { b } else { b + (c-b) * (t / length) };
    }
    let inv=(va+vb+vc).recip();
    a+ab*(vb*inv)+ac*(vc*inv)
}

struct SecondaryDab {
    center:Vec3,view:Vec3,tube:Option<Vec3>,radius:f32,hardness:f32,
    front_only:bool,unlocked:Vec3,original:bool,update_rays:bool,smooth:f32,gravity:Vec3,
}

pub fn symmetry_passes(symmetry:usize,radial:[u8;3])->impl Iterator<Item=(Vec3,Quat)> {
    (0..=symmetry).filter(move|pass|pass&!symmetry==0).flat_map(move|pass|{
        let mirror=mirror_axes(pass);
        std::iter::once((mirror,Quat::IDENTITY)).chain(
            [Vec3::X,Vec3::Y,Vec3::Z].into_iter().zip(radial).flat_map(move|(axis,n)|{
                (1..n).map(move|i|(mirror,Quat::from_axis_angle(axis,(std::f64::consts::TAU*f64::from(i)/f64::from(n)) as f32)))
            })
        )
    })
}

fn mirror_axes(pass:usize)->Vec3 {
    Vec3::new(if pass&1==0{1.}else{-1.},if pass&2==0{1.}else{-1.},if pass&4==0{1.}else{-1.})
}

fn tile_translations(center:Vec3,radius:f32,bounds:Bounds,step:Vec3)->impl Iterator<Item=Vec3> {
    let [x,y,z]=std::array::from_fn(|i|{
        let s=step[i];
        if s>0. {((bounds.min[i]-center[i]-radius)/s) as i32..=((bounds.max[i]-center[i]+radius)/s) as i32}
        else {0..=0}
    });
    std::iter::once(Vec3::ZERO).chain(x.flat_map(move |i|{
        let z=z.clone();
        y.clone().flat_map(move |j|z.clone().map(move |k|[i,j,k]))
    }).filter(|tile|*tile!=[0;3]).map(move |[x,y,z]|step*Vec3::new(x as f32,y as f32,z as f32)))
}

#[derive(Default)]
struct RotationDial {
    center:glam::Vec2,
    first:Option<glam::Vec2>,
    last:f32,
    turns:i32,
}
impl RotationDial {
    fn angle(&mut self,mouse:glam::Vec2)->f32 {
        let d=mouse-self.center;
        if d.length_squared()<=25. {return self.last;}
        let d=d.normalize();
        let start=*self.first.get_or_insert(d);
        let angle=d.perp_dot(start).atan2(d.dot(start));
        if angle*self.last<0. && self.last.abs()>std::f32::consts::FRAC_PI_2 {
            self.turns+=if self.last<0.{-1}else{1};
        }
        self.last=angle;
        angle+std::f32::consts::TAU*self.turns as f32
    }
}

fn nearest_point(index:&Index,node:usize,p:Vec3,best:&mut f32,visit:&mut impl FnMut(usize,&mut f32)) {
    nearest_by_bound(index,node,&|b|p.distance_squared(p.clamp(b.min,b.max)),best,visit);
}

fn nearest_by_bound(index:&Index,node:usize,bound:&impl Fn(Bounds)->f32,best:&mut f32,visit:&mut impl FnMut(usize,&mut f32)) {
    let Some(n)=index.nodes.get(node)else{return;};
    if bound(n.bounds)>*best{return;}
    if n.leaf {
        for &v in &index.order[n.a..n.b]{visit(v as usize,best);}
    }else{
        let a=bound(index.nodes[n.a].bounds);
        let b=bound(index.nodes[n.b].bounds);
        let [first,last]=if a<b{[n.a,n.b]}else{[n.b,n.a]};
        nearest_by_bound(index,first,bound,best,visit);
        nearest_by_bound(index,last,bound,best,visit);
    }
}

fn falloff_distance(distance:f32,radius:f32,hardness:f32)->f32 {
    let inv=radius.recip();
    if hardness==0. {distance*inv}
    else if distance<hardness*radius {0.}
    else if hardness==1. {1.}
    else {((distance*inv-hardness)*(1.-hardness).recip()*radius)*inv}
}

fn distance(d:Vec3,tube:Option<Vec3>)->f32 {
    tube.map_or(d,|n|d-n*d.dot(n)).length()
}

pub fn grow_point_selection(positions: &[[f32;3]], selected: &[bool], distance: f32) -> Vec<bool> {
    let grow = distance > 0.;
    let seeds: Vec<_> = positions.iter().zip(selected).filter_map(|(&p,&s)|(s==grow).then_some(p)).collect();
    let mut changed = selected.to_vec();
    if seeds.is_empty() || seeds.len()==selected.len() { return changed; }
    let tree = Index::new(&seeds);
    let distance=distance.abs();
    let mut candidates=Vec::new();
    for ((out,&s),&p) in changed.iter_mut().zip(selected).zip(positions) {
        if s==grow { continue; }
        let p=Vec3::from(p);
        candidates.clear();
        tree.query(0,p,distance,None,&mut candidates);
        if candidates.iter().any(|&i|p.distance(Vec3::from(seeds[i]))<=distance) {
            *out=grow;
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_smoothing_preserves_vertices_attached_to_loose_edges() {
        let mut surface = SculptSurface::new(
            vec![[0., 0., 0.], [1., 0., 0.], [0., 1., 0.], [-1., 0., 0.], [0., -1., 1.], [0., 0., 3.]],
            vec![0, 3, 6, 9, 12], vec![0, 1, 2, 0, 2, 3, 0, 3, 4, 0, 4, 1], vec![0; 6],
            Vec::new(), vec![[0, 1, 2], [0, 2, 3], [0, 3, 4]], vec![0, 1, 2, 3, 3],
            vec![[0, 1], [0, 2], [0, 3], [0, 4], [1, 2], [2, 3], [3, 4], [4, 1]],
        );
        let corners = [0, 4, 1, 1, 5, 2, 2, 6, 3, 3, 7, 0];
        surface.set_smooth_corner_edges(&corners);
        // A hidden face doesn't turn its interior edges into mesh boundaries.
        assert_eq!(surface.smooth_average(0, None), Some(Vec3::new(0., 0., 0.25)));
        assert_eq!(surface.smooth_average(1, None), None);

        surface.edges.push([0, 5]);
        surface.set_smooth_corner_edges(&corners);
        assert_eq!(surface.smooth_average(0, None), None);
    }

    #[test]
    fn large_sculpt_index_tracks_moved_leaf_across_old_bounds() {
        let mut positions: Vec<_> = (0..32_768).map(|i| [i as f32, 0., 0.]).collect();
        let mut index = Index::new(&positions);
        let mut candidates = Vec::new();
        let point = Vec3::new(-2., 0., 0.);
        index.query(0, point, 0.5, None, &mut candidates);
        assert!(candidates.is_empty());
        let v = positions.len() - 1;
        positions[v] = point.to_array();
        let mut touched = Vec::new();
        index.touch(v, &mut touched);
        index.refit(&mut touched, |i| Bounds::empty().point(positions[i].into()));
        index.query(0, point, 0.5, None, &mut candidates);
        assert!(candidates.contains(&v));
    }

    #[test]
    fn sparse_draw_refreshes_the_ray_surface_across_strokes() {
        let mut surface=SculptSurface::new(vec![[0.,0.,0.],[1.,0.,0.],[0.,1.,0.]],vec![0,3],
            vec![0,1,2],vec![0;3],Vec::new(),vec![[0,1,2]],vec![0,1],vec![[0,1],[1,2],[2,0]]);
        let settings=BrushSettings {
            kind:BrushKind::Draw,strength:1.,radius:Some(0.75),hardness:0.,normal_radius:1.,
            sculpt_plane:4,scale:[1.;3],view:[0.,0.,1.],front_only:false,tube:false,
            invert_direction:false,invert_stroke:false,symmetry:0,locked:0,original_normal:false,original_plane:false,
            accumulate:true,live_normals:false,feather:false,radial:[1;3],tile_offset:[0.;3],auto_smooth:0.,gravity:[0.;3],
            discontinuous:false,anchored:false,edge_to_edge:false,dynamic_pressure:true,ignore_background:false,
            normal_weight:0.,grab_silhouette:false,grab_active:false,rake:0.,crease_pinch:0.,
            plane_offset:0.,offset_pressure:false,plane:None,layer_base:None,limit_positions:Vec::new(),
            paint_tint:None,texture:None,color_texture:None,texture_projection:None,screen_x:[1.,0.,0.],pointer_driven:false,dash:None,
            colors:Vec::new(),project_targets:Vec::new(),cloth_collisions:None,cloth_target:false,automask:StrokeAutomask::default(),
        };
        let sample=StrokeSample {center:[0.;3],mouse:[0.;2],mouse_event:[0.;2],pressure:1.,size:1.,time:0.,
            pen_flip:false,is_start:true,tilt:[0.;2]};
        let mut run=|z|surface.run(&settings,std::slice::from_ref(&sample), |_|1., |_|1., |_|1.,
            |d|preset_falloff(5,d), |_|1., |n,_|n, |_|false,
            |_|Some((Vec3::new(0.,0.,z),Vec3::new(0.,0.,-1.))), |_,_|unreachable!(),
            |_,depth|depth,&mut None,false,&mut SculptStrokeAttributes::default());
        assert_eq!(run(1.).into_iter().map(|r|(r.vertex,r.after)).collect::<Vec<_>>(),vec![(0,[0.,0.,0.75])]);
        // The updated surface is above the next ray's near plane.
        assert_eq!(run(0.5),vec![]);
        // A segment that never enters the old z=0 bounds still sees the
        // displaced corner.
        assert_eq!(surface.elements_under_ray(
            Vec3::new(0.,0.,1.), Vec3::new(0.,0.,0.5), |_| true), Some((0,0)));
    }
}

pub fn preset_falloff(preset:i64, distance:f32)->f32 {
    if distance>=1. { return 0.; }
    let p=1.-distance;
    match preset {
        1=>3.*p*p-2.*p*p*p,
        2=>(2.*p-p*p).sqrt(),
        3=>p.sqrt(),
        4=>p*p,
        5=>p,
        6=>p*p*p*p,
        7=>p*(2.-p),
        8=>1.,
        9=>p*p*p*(p*(p*6.-15.)+10.),
        _=>0.,
    }
}
