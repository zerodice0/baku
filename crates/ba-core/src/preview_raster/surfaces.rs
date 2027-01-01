use super::*;
use rayon::prelude::*;
use glam::Vec4;
use wide::{CmpLe, CmpLt, f32x4};
use super::surface_draw::{Bounds, Edges};

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Surface {
    pub view: [f32; 3],
    pub material: u32,
    pub normal: [f32; 3],
    depth: f32,
}
unsafe impl bytemuck::Zeroable for Surface {}
unsafe impl bytemuck::Pod for Surface {}

impl Surface {
    const EMPTY: Self = Self { view: [0.; 3], material: 0, normal: [0.; 3], depth: f32::NEG_INFINITY };
    pub fn shader_input(position: [f32;3], normal: [f32;3]) -> Self {
        Self { view:position,normal,..Self::EMPTY }
    }

    pub(crate) fn raster_input(position: Vec3, normal: Vec3, material: u32, depth: f32) -> Self {
        Self { view:position.to_array(),normal:normal.to_array(),material,depth }
    }

    pub fn reverse_depth(&self) -> f32 { self.depth }

    pub fn axial_depth(&self) -> f32 {
        if self.normal == [0.; 3] { f32::INFINITY } else { -self.view[2] }
    }
}

struct CoverageEdge {
    dx: i64,
    dy: i64,
    base: i64,
}

fn fixed_edges([a,b,c]: [Vec2; 3], offset: Vec2) -> [CoverageEdge; 3] {
    let snap = |v: Vec2| {
        let p = (v - offset) * 256.;
        glam::I64Vec2::new(p.x.round_ties_even() as i64,p.y.round_ties_even() as i64)
    };
    let (a,b,c) = (snap(a),snap(b),snap(c));
    let cross = |a: glam::I64Vec2, b: glam::I64Vec2| a.x*b.y - a.y*b.x;
    let reversed = cross(b-a,c-a) < 0;
    let edge = |a: glam::I64Vec2,b: glam::I64Vec2| {
        let (a,b) = if reversed { (b,a) } else { (a,b) };
        let d: glam::I64Vec2 = b-a;
        // Top and left edges include pixels on the edge; bottom and right
        // exclude them so draws with a shared edge don't double-cover pixels.
        let bias = i64::from(d.y > 0 || d.y == 0 && d.x <= 0);
        CoverageEdge { dx:-d.y,dy:d.x,base:-cross(d,a)-bias }
    };
    [edge(a,b),edge(b,c),edge(c,a)]
}

fn covered(edges: &[CoverageEdge; 3], x: usize, y: usize) -> bool {
    let (x,y) = (x as i64 * 256 + 128,y as i64 * 256 + 128);
    edges.iter().all(|edge| edge.base + edge.dx*x + edge.dy*y >= 0)
}

struct Coverage<'a> {
    projected: Option<&'a [Vec2;3]>,
    margin: Vec3,
    offset: Vec2,
    snapped: Option<[CoverageEdge;3]>,
}

impl<'a> Coverage<'a> {
    fn new(edges: &Edges, projected: Option<&'a [Vec2;3]>, offset: Vec2) -> Self {
        // Snapping can move a vertex by at most half a subpixel.
        let margin = if projected.is_some() { (edges.dx.abs() + edges.dy.abs()) / 256. } else { Vec3::splat(1e-6) };
        Self { projected,margin,offset,snapped:None }
    }

    #[inline]
    fn accepts(&mut self, w: Vec3, x: usize, y: usize) -> bool {
        !w.cmplt(-self.margin).any() && !(w.cmple(self.margin).any()
            && self.projected.is_some_and(|&p| !covered(self.snapped.get_or_insert_with(|| fixed_edges(p,self.offset)),x,y)))
    }
}

// Use the same comparisons and arithmetic as sample_rect, including its
// float fast path. Snapped coordinates alone do not define CPU coverage.
pub(super) fn tighten(edges: &mut Edges, projected: Option<&[Vec2;3]>, offsets: &[Vec2], size: [usize;2]) -> Option<(u8,u8)> {
    let (min,max) = edges.bounds;
    let max = [max[0].min(size[0]),max[1].min(size[1])];
    if min[0] >= max[0] || min[1] >= max[1] { return None; }
    let width = max[0]-min[0];
    let height = max[1]-min[1];
    // Checking every pixel pays off only for triangles with a tiny footprint.
    if width > 4 || height > 4 { return Some((u8::MAX,0)); }
    let (mut lo,mut hi) = (max,min);
    let mut covered_samples = 0u8;
    let mut hits_per_sample = [0;SurfaceRaster::COVERAGE_SAMPLES];
    let margin = Coverage::new(edges,projected,Vec2::ZERO).margin;
    let column = f32x4::new(std::array::from_fn(|i| (min[0]+i) as f32));
    let lane_mask = (1u32 << width) - 1;
    let (dx,dy,dz) = (column*edges.dx.x,column*edges.dx.y,column*edges.dx.z);
    let (mx,my,mz) = (margin.x,margin.y,margin.z);
    for (i,&offset) in offsets.iter().enumerate() {
        let mut snapped = None;
        let mut hits = 0;
        for y in min[1]..max[1] {
            let row = edges.row(y,offset);
            // Each lane uses the same non-fused arithmetic as sample_rect.
            let (a,b,c) = (dx+row.x,dy+row.y,dz+row.z);
            let outside = a.simd_lt(-mx) | b.simd_lt(-my) | c.simd_lt(-mz);
            let mut mask = !outside.to_bitmask() & lane_mask;
            if mask == 0 { continue; }
            if let Some(&p) = projected {
                let near = a.simd_le(mx) | b.simd_le(my) | c.simd_le(mz);
                let mut border = mask & near.to_bitmask();
                if border != 0 {
                    let fixed = snapped.get_or_insert_with(|| fixed_edges(p,offset));
                    while border != 0 {
                        let bit = border.trailing_zeros();
                        let lane = 1 << bit;
                        border ^= lane;
                        if !covered(fixed,min[0]+bit as usize,y) { mask ^= lane; }
                    }
                }
            }
            if mask != 0 {
                hits += mask.count_ones() as usize;
                lo[0] = lo[0].min(min[0]+mask.trailing_zeros() as usize);
                lo[1] = lo[1].min(y);
                hi[0] = hi[0].max(min[0]+(u32::BITS-mask.leading_zeros()) as usize);
                hi[1] = hi[1].max(y+1);
            }
        }
        if hits != 0 {
            covered_samples |= 1 << i;
            hits_per_sample[i] = hits;
        }
    }
    if covered_samples == 0 { return None; }
    edges.bounds = (lo,hi);
    let area = (hi[0]-lo[0])*(hi[1]-lo[1]);
    let solid_samples = hits_per_sample.into_iter().enumerate().fold(0,|mask,(i,hits)| mask | (u8::from(hits == area) << i));
    Some((covered_samples,solid_samples))
}

#[cfg(test)]
#[test]
fn parity_eevee_subpixel_coverage_and_shared_edge() {
    let p = [Vec2::new(0.,0.5005),Vec2::new(2.,0.5005),Vec2::new(0.,2.)];
    assert!(covered(&fixed_edges(p,Vec2::ZERO),0,0));
    assert!(!covered(&fixed_edges(p,Vec2::new(0.,-0.003)),0,0));
    let a = fixed_edges([Vec2::ZERO,Vec2::X,Vec2::Y],Vec2::ZERO);
    let b = fixed_edges([Vec2::X,Vec2::ONE,Vec2::Y],Vec2::ZERO);
    assert_ne!(covered(&a,0,0),covered(&b,0,0));
}

#[test]
fn cpu_sample_window_preserves_frame_bits() -> Result<()> {
    let (width,height) = (32,24);
    let camera = Camera { projection:Projection::Orthographic { height:24. }, ..Camera::default() };
    let mut mesh = Mesh::default();
    let mut push = |triangle: [[f32;3];3], material, smooth| {
        let first = mesh.positions.len();
        mesh.positions.extend(triangle.into_iter().map(|[x,y,z]| Vec3::new(x-16.,12.-y,z)));
        mesh.faces.push(crate::bmesh::Face {
            material,smooth,..crate::bmesh::Face::new(first..first+3)
        });
    };
    push([[2.1,2.1,0.],[2.15,2.1,0.],[2.1,2.15,0.]],1,true); // No sample.
    push([[8.4,7.4,1.],[8.63,7.4,1.],[8.4,7.63,1.]],1,true); // Center only.
    push([[8.15,7.45,0.],[8.8,7.45,0.],[8.15,7.8,0.]],2,false);
    // Equal depth on opposite sides of a preparation chunk boundary.
    push([[8.15,7.45,0.],[8.8,7.45,0.],[8.15,7.8,0.]],3,false);
    push([[9.45,8.45,4.999],[11.,9.,1.],[10.,11.,1.]],2,true); // Near-plane clip.
    push([[-2.,0.5,-1.],[31.9,2.,-1.],[16.,23.9,-1.]],3,true);

    let dormant = mesh.faces[0].clone();
    drop(mesh.faces.splice(3..3, std::iter::repeat_n(dormant, 8192)));
    let colors = vec![[Vec4::X,Vec4::Y,Vec4::Z];mesh.faces.len()];
    let normals = vec![[Vec3::Z,Vec3::new(0.2,0.,1.),Vec3::Z];mesh.faces.len()];
    let offsets = [Vec2::ZERO,Vec2::new(0.125,-0.25),Vec2::new(-0.25,0.125)];
    for fixed in [false,true] {
        let build = |offsets| SurfaceRaster::prepare(&mesh,camera,width,height,false,&colors,&normals,&[],
            fixed,fixed,&[false,true,true,false],offsets);
        let full = build(&[])?;
        let window = build(&offsets)?;
        assert_eq!(window.bounds(),full.bounds());
        let triangle_count = |raster: &SurfaceRaster| raster.chunks.iter().map(|rows| rows.triangles.len()).sum::<usize>();
        assert!(triangle_count(&window) < triangle_count(&full));
        for (i,&offset) in offsets.iter().enumerate() {
            let render = |raster: &SurfaceRaster, before: &[f32], excluded: &[bool]| {
                let mut surfaces = Vec::new();
                let mut varying = vec![Vec4::ZERO;width*height];
                let mut sources = if fixed { vec![SurfaceSource::default();width*height] } else { Vec::new() };
                raster.sample_filtered(offset,i as u32,&mut surfaces,&mut varying,before,None,excluded,&mut sources);
                (surfaces,varying,sources)
            };
            let (front,_,_) = render(&full,&[],&[]);
            assert_eq!(front[7*width+8].material == 1,i == 0);
            if i == 2 { assert_eq!(front[7*width+8].material,2); }
            let depth: Vec<_> = front.iter().map(Surface::reverse_depth).collect();
            for (before,excluded) in [(&[][..],&[][..]),(&depth[..],&[false,false,true][..])] {
                let (a,va,sa) = render(&full,before,excluded);
                let (b,vb,sb) = render(&window,before,excluded);
                assert_eq!(bytemuck::cast_slice::<_,u8>(&a),bytemuck::cast_slice::<_,u8>(&b));
                let bits = |v: Vec4| v.to_array().map(f32::to_bits);
                assert!(va.into_iter().map(bits).eq(vb.into_iter().map(bits)));
                let source_bits = |s: SurfaceSource| (s.face,s.weights.to_array().map(f32::to_bits));
                assert!(sa.into_iter().map(source_bits).eq(sb.into_iter().map(source_bits)));
            }
        }
    }
    Ok(())
}

#[derive(Clone,Copy)]
pub(crate) struct SurfaceSource {
    pub face: u32,
    pub weights: Vec3,
}
impl Default for SurfaceSource {
    fn default() -> Self { Self { face:u32::MAX,weights:Vec3::ZERO } }
}

pub(super) struct TriangleSource { pub face: u32, pub weights: [Vec3;3] }

#[derive(Clone,Copy,bytemuck::Pod,bytemuck::Zeroable)]
#[repr(C)]
pub(crate) struct DeviceTriangle {
    pub min: [u32;2],
    pub max: [u32;2],
    pub base: [f32;4],
    pub dx: [f32;4],
    pub dy: [f32;4],
    pub depth: [f32;4],
    pub normals: [[f32;4];3],
}

pub(crate) type DeviceEdges = [[i32;4];3];

const BATCH_TRIANGLES: usize = 64;

// Bound consecutive rows as well as single triangles so parallel scan bands
// can ignore unrelated geometry without duplicating it or changing draw order.
fn join_bounds((lo,hi): Bounds, (a,b): Bounds) -> Bounds {
    ([lo[0].min(a[0]),lo[1].min(a[1])],[hi[0].max(b[0]),hi[1].max(b[1])])
}

pub(crate) struct SurfaceRaster {
    chunks: Vec<surface_clip::Rows>,
    original_bounds: Option<Bounds>,
    view: View,
    width: usize,
    height: usize,
}

impl SurfaceRaster {
    pub(crate) const COVERAGE_SAMPLES: usize = u8::BITS as usize;

    pub fn new(mesh: &Mesh, camera: Camera, width: usize, height: usize,
        uv: bool, colors: &[[Vec4;3]], normals: &[[Vec3;3]], clipping: &[Vec4], fixed_coverage: bool, track_sources: bool,
    ) -> Result<Self> {
        Self::prepare(mesh,camera,width,height,uv,colors,normals,clipping,fixed_coverage,track_sources,&[],&[])
    }

    // With sample offsets, only CPU samples at those indices/offsets may
    // consume this raster. An empty slice keeps the general CPU/GPU geometry.
    pub(crate) fn prepare(mesh: &Mesh, camera: Camera, width: usize, height: usize,
        uv: bool, colors: &[[Vec4;3]], normals: &[[Vec3;3]], clipping: &[Vec4], fixed_coverage: bool, track_sources: bool,
        face_forward: &[bool], sample_offsets: &[Vec2],
    ) -> Result<Self> {
        pixels(width, height, false)?;
        mesh.validate()?;
        let view = View::new(camera, width, height)?;
        let options = Settings { width, height, ..Default::default() };
        let window = (!sample_offsets.is_empty()).then(|| surface_clip::SampleWindow::new(sample_offsets,[width,height]));
        let mut chunks = surface_clip::prepare_with_varying(mesh,&view,&options,uv,colors,normals,clipping,
            fixed_coverage,track_sources,face_forward,false,window)?;
        let original_bounds = window.map(|_| {
            chunks.iter().filter_map(|chunk| chunk.bounds).filter(|bounds| bounds.1 != [0;2])
                .reduce(join_bounds).unwrap_or(([0;2],[0;2]))
        });
        if width*height >= 128*1024 {
            for rows in &mut chunks {
                rows.batches = rows.triangles.chunks(BATCH_TRIANGLES).map(|batch| {
                    batch.iter().fold(batch[0].edges.bounds,|bounds,t| join_bounds(bounds,t.edges.bounds))
                }).collect();
            }
        }
        Ok(Self { chunks,original_bounds,view,width,height })
    }

    pub fn world_to_view(&self) -> Mat4 { self.view.world_to_view }

    pub(crate) fn project_view_point(&self, view_point: Vec3) -> Vec3 {
        let z = -view_point.z;
        let w = if self.view.perspective { z } else { 1. };
        let p = (self.view.scale*view_point.truncate()-self.view.shift_ndc*w).extend(z);
        self.view.project(p).extend(z)
    }

    pub fn pixel_scale(&self) -> Vec2 { self.view.half * Vec2::new(self.view.scale.row(0).length(), self.view.scale.row(1).length()) }

    pub fn view_ray(&self, x: usize, y: usize, offset: Vec2) -> (Vec3, Vec3) {
        let uv = (Vec2::new(x as f32, y as f32) + Vec2::splat(0.5) + offset) / self.view.half - Vec2::ONE;
        let xy = self.view.scale.inverse() * (Vec2::new(uv.x, -uv.y) + self.view.shift_ndc);
        if self.view.perspective { (Vec3::ZERO, xy.extend(-1.)) } else { (xy.extend(0.), -Vec3::Z) }
    }

    pub fn bounds(&self) -> ([usize;2],[usize;2]) {
        if let Some(bounds) = self.original_bounds { return bounds; }
        let size = [self.width,self.height];
        let bounds = self.chunks.iter().filter_map(|rows| {
            if rows.batches.is_empty() {
                rows.triangles.iter().map(|t| t.edges.bounds).reduce(join_bounds)
            } else { rows.batches.iter().copied().reduce(join_bounds) }
        }).reduce(join_bounds);
        bounds.map_or(([0;2],[0;2]),|(lo,hi)| ([lo[0].min(size[0]),lo[1].min(size[1])],[hi[0].min(size[0]),hi[1].min(size[1])]))
    }

    pub fn sample_filtered(&self, offset: Vec2, index: u32, out: &mut Vec<Surface>, varying: &mut [Vec4], before: &[f32],
        map_varying: Option<&(dyn Fn(u32,Vec4) -> Option<Vec4> + Sync)>, excluded_materials: &[bool],
        sources: &mut [SurfaceSource],
    ) {
        self.sample_rect(offset,index,[0;2],[self.width,self.height],out,varying,before,map_varying,excluded_materials,sources);
    }

    pub(crate) fn device_projection(&self) -> [[f32;4];3] {
        let inverse = self.view.scale.inverse();
        [
            self.view.half.extend(0.).extend(0.).to_array(),
            self.view.shift_ndc.extend(0.).extend(0.).to_array(),
            inverse.to_cols_array(),
        ]
    }

    fn device_rows(&self, min: [usize;2], max: [usize;2])
        -> impl Iterator<Item = (&surface_draw::Triangle, Option<[Vec2;3]>, [usize;2], [usize;2])> + '_
    {
        self.chunks.iter().flat_map(move |rows| rows.triangles.iter().enumerate().filter_map(move |(index,t)| {
            let (lo, hi) = t.edges.bounds;
            let lo = [lo[0].max(min[0]),lo[1].max(min[1])];
            let hi = [hi[0].min(max[0]),hi[1].min(max[1])];
            (lo[0]<hi[0] && lo[1]<hi[1]).then(|| (t,rows.projected.get(index).copied(),lo,hi))
        }))
    }

    pub(crate) fn device_bounds(&self, min: [usize;2], max: [usize;2])
        -> impl Iterator<Item = ([usize;2], [usize;2])> + '_
    {
        self.device_rows(min,max).map(|(_,_,lo,hi)| (lo,hi))
    }

    pub(crate) fn device_triangles(&self, min: [usize;2], max: [usize;2]) -> impl Iterator<Item = DeviceTriangle> + '_ {
        self.device_rows(min,max).map(|(t,projected,lo,hi)| DeviceTriangle {
            min:lo.map(|n| n as u32),max:hi.map(|n| n as u32),
            base:t.edges.base.extend(f32::from_bits(t.material)).to_array(),
            dx:t.edges.dx.extend(if projected.is_some() { 1. } else { 0. }).to_array(),
            dy:t.edges.dy.extend(0.).to_array(),depth:t.depth.extend(f32::from_bits(u32::from(t.smooth))).to_array(),
            normals:t.normals.map(|n| n.extend(0.).to_array()),
        })
    }

    pub(crate) fn device_edges(&self, offset: Vec2, min: [usize;2], max: [usize;2],
        output: &mut Vec<DeviceEdges>,
    ) -> bool {
        output.clear();
        for (_,projected,lo,hi) in self.device_rows(min,max) {
            let mut fixed = [[0;4];3];
            if let Some(projected) = projected {
                for (out,edge) in fixed.iter_mut().zip(fixed_edges(projected,offset)) {
                    let bias = (edge.base+128*(edge.dx+edge.dy)).div_euclid(256);
                    let limit = |x: usize,y: usize| bias+edge.dx*x as i64+edge.dy*y as i64;
                    if [limit(lo[0],lo[1]),limit(lo[0],hi[1]-1),limit(hi[0]-1,lo[1]),limit(hi[0]-1,hi[1]-1)]
                        .into_iter().any(|v| i32::try_from(v).is_err())
                    { return false; }
                    *out = [edge.dx as i32,edge.dy as i32,bias as i32,0];
                }
            }
            output.push(fixed);
        }
        true
    }

    pub fn sample_region(&self,offset: Vec2,index: u32,min: [usize;2],max: [usize;2],out: &mut Vec<Surface>) {
        self.sample_rect(offset,index,min,max,out,&mut [],&[],None,&[],&mut []);
    }

    fn sample_rect(&self, offset: Vec2, index: u32, [left,top]: [usize;2], [right,bottom]: [usize;2],
        out: &mut Vec<Surface>,varying: &mut [Vec4],before: &[f32],
        map_varying: Option<&(dyn Fn(u32,Vec4) -> Option<Vec4> + Sync)>,excluded_materials: &[bool],
        sources: &mut [SurfaceSource],
    ) {
        let (width,height) = (right-left,bottom-top);
        let n = width*height;
        out.resize(n, Surface::EMPTY);
        if n==0 { return; }
        let perspective = self.view.perspective;
        let unscale = self.view.scale.inverse();
        let sample_bit = 1u8 << (index%u8::BITS);
        let paint = |begin: usize, pixels: &mut [Surface], mut varies: Option<&mut [Vec4]>, sources: &mut [SurfaceSource]| {
            pixels.fill(Surface::EMPTY);
            sources.fill(SurfaceSource::default());
            if let Some(values) = varies.as_deref_mut() { values.fill(Vec4::ZERO); }
            let begin = top+begin;
            let end = begin + pixels.len()/width;
            let triangles = self.chunks.iter().flat_map(|rows| {
                rows.triangles.chunks(BATCH_TRIANGLES).enumerate().flat_map(move |(group,batch)| {
                    let same_band = rows.batches.get(group).is_none_or(|&(lo,hi)| {
                        lo[0] < right && hi[0] > left && lo[1] < end && hi[1] > begin
                    });
                    batch[..if same_band { batch.len() } else { 0 }].iter().enumerate()
                        .map(move |(i,t)| (rows,group*BATCH_TRIANGLES+i,t))
                })
            });
            for (rows,tri,t) in triangles {
                if t.covered_samples & sample_bit == 0 { continue; }
                let solid = t.solid_samples & sample_bit != 0;
                let (lo,hi) = t.edges.bounds;
                let (start_y,end_y) = (lo[1].max(begin),hi[1].min(end));
                let (start_x,end_x) = (lo[0].max(left),hi[0].min(right));
                if start_y >= end_y || start_x >= end_x || excluded_materials.get(t.material as usize) == Some(&true) { continue; }
                let mut coverage = Coverage::new(&t.edges,rows.projected.get(tri),offset);
                for y in start_y..end_y {
                    let row = (y - begin)*width;
                    let bary = t.edges.row(y,offset);
                    for x in start_x..end_x {
                        let w = bary + t.edges.dx * x as f32;
                        if !solid && !coverage.accepts(w,x,y) { continue; }
                        let depth = w.dot(t.depth);
                        let i = row+x-left;
                        let dst = &mut pixels[i];
                        if depth <= dst.depth || before.get((y-top)*width+x-left).is_some_and(|&limit| depth >= limit) { continue; }
                        let (d, inv_w) = if perspective { (1. / depth,1. / depth) } else { (-depth,1.) };
                        if let Some(values) = varies.as_deref_mut() {
                            let [a,b,c] = rows.varyings[tri];
                            let value = (a*w.x + b*w.y + c*w.z)*inv_w;
                            let Some(value) = map_varying.map_or(Some(value),|map| map(t.material,value)) else { continue; };
                            values[i] = value;
                        }
                        let [a,b,c] = t.normals;
                        let normal = if t.smooth { a*w.x+b*w.y+c*w.z } else { a }.normalize_or_zero();
                        let uv = (Vec2::new(x as f32, y as f32) + Vec2::splat(0.5) + offset) / self.view.half - Vec2::ONE;
                        let xy = unscale * ((Vec2::new(uv.x, -uv.y) + self.view.shift_ndc) * inv_w);
                        *dst = Surface { view:[xy.x,xy.y,-d],material:t.material,normal:normal.to_array(),depth };
                        if let Some(result) = sources.get_mut(i) {
                            let source = &rows.sources[tri];
                            let [a,b,c] = source.weights;
                            *result = SurfaceSource { face:source.face,weights:(a*w.x+b*w.y+c*w.z)*inv_w };
                        }
                    }
                }
            }
        };
        if n < 128 * 1024 {
            paint(0,out,(!varying.is_empty()).then_some(varying),sources);
        } else {
            let rows = height.div_ceil(rayon::current_num_threads()).max(1);
            let stride = width*rows;
            match (varying.is_empty(),sources.is_empty()) {
                (true,true) => out.par_chunks_mut(stride).enumerate().for_each(|(i,out)| paint(i*rows,out,None,&mut [])),
                (false,true) => out.par_chunks_mut(stride).zip(varying.par_chunks_mut(stride)).enumerate()
                    .for_each(|(i,(out,values))| paint(i*rows,out,Some(values),&mut [])),
                (true,false) => out.par_chunks_mut(stride).zip(sources.par_chunks_mut(stride)).enumerate()
                    .for_each(|(i,(out,sources))| paint(i*rows,out,None,sources)),
                (false,false) => out.par_chunks_mut(stride).zip(varying.par_chunks_mut(stride)).zip(sources.par_chunks_mut(stride)).enumerate()
                    .for_each(|(i,((out,values),sources))| paint(i*rows,out,Some(values),sources)),
            }
        }
    }
}
