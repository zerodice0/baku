use super::*;
use rayon::prelude::*;
use glam::Vec4;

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

fn fixed_edges(vertices: [Vec2; 3], offset: Vec2) -> [CoverageEdge; 3] {
    let p = vertices.map(|v| {
        let p = (v - offset) * 256.;
        glam::I64Vec2::new(p.x.round_ties_even() as i64,p.y.round_ties_even() as i64)
    });
    let cross = |a: glam::I64Vec2, b: glam::I64Vec2| a.x*b.y - a.y*b.x;
    let reversed = cross(p[1]-p[0],p[2]-p[0]) < 0;
    std::array::from_fn(|i| {
        let (mut a, mut b) = (p[i],p[(i+1)%3]);
        if reversed { std::mem::swap(&mut a,&mut b); }
        let d = b-a;
        // Top and left edges include pixels on the edge; bottom and right
        // exclude them so draws with a shared edge don't double-cover pixels.
        let bias = i64::from(d.y > 0 || d.y == 0 && d.x <= 0);
        CoverageEdge { dx:-d.y,dy:d.x,base:-cross(d,a)-bias }
    })
}

fn covered(edges: &[CoverageEdge; 3], x: usize, y: usize) -> bool {
    let (x,y) = (x as i64 * 256 + 128,y as i64 * 256 + 128);
    edges.iter().all(|edge| edge.base + edge.dx*x + edge.dy*y >= 0)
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

pub(crate) struct SurfaceRaster {
    triangles: Vec<surface_draw::Triangle>,
    varyings: Vec<[Vec4;3]>,
    projected: Vec<[Vec2;3]>,
    sources: Vec<TriangleSource>,
    view: View,
    width: usize,
    height: usize,
}

impl SurfaceRaster {
    pub fn new(mesh: &Mesh, camera: Camera, width: usize, height: usize,
        uv: bool, colors: &[[Vec4;3]], normals: &[[Vec3;3]], clipping: &[Vec4], fixed_coverage: bool, track_sources: bool,
    ) -> Result<Self> {
        Self::prepare(mesh,camera,width,height,uv,colors,normals,clipping,fixed_coverage,track_sources,None)
    }

    pub fn for_workbench(mesh: &Mesh, camera: Camera, width: usize, height: usize,
        uv: bool, colors: &[[Vec4;3]], normals: &[[Vec3;3]], clipping: &[Vec4], face_forward: Option<&dyn Fn(u32) -> bool>,
    ) -> Result<Self> {
        Self::prepare(mesh,camera,width,height,uv,colors,normals,clipping,false,false,face_forward)
    }

    fn prepare(mesh: &Mesh, camera: Camera, width: usize, height: usize,
        uv: bool, colors: &[[Vec4;3]], normals: &[[Vec3;3]], clipping: &[Vec4], fixed_coverage: bool, track_sources: bool,
        face_forward: Option<&dyn Fn(u32) -> bool>,
    ) -> Result<Self> {
        pixels(width, height, false)?;
        mesh.validate()?;
        let view = View::new(camera, width, height)?;
        let options = Settings { width, height, ..Default::default() };
        let mut varyings = Vec::new();
        let mut projected = Vec::new();
        let mut sources = Vec::new();
        let triangles = surface_clip::prepare_with_varying(mesh,&view,&options,uv,colors,normals,clipping,&mut varyings,
            fixed_coverage.then_some(&mut projected),track_sources.then_some(&mut sources),face_forward,None)?;
        Ok(Self { triangles,varyings,projected,sources,view,width,height })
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
        let size = [self.width,self.height];
        if self.triangles.is_empty() { return ([0;2],[0;2]); }
        let (mut min,mut max) = (size,[0;2]);
        for t in &self.triangles {
            let (lo, hi) = t.bounds();
            for axis in 0..2 {
                min[axis] = min[axis].min(lo[axis].saturating_sub(1));
                max[axis] = max[axis].max(hi[axis].saturating_add(1).min(size[axis]));
            }
        }
        (min,max)
    }

    pub fn sample_filtered(&self, offset: Vec2, out: &mut Vec<Surface>, varying: &mut [Vec4], before: &[f32],
        map_varying: Option<&(dyn Fn(u32,Vec4) -> Option<Vec4> + Sync)>, excluded_materials: &[bool],
        sources: &mut [SurfaceSource],
    ) {
        self.sample_rect(offset,[0;2],[self.width,self.height],out,varying,before,map_varying,excluded_materials,sources);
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
        self.triangles.iter().enumerate().filter_map(move |(index,t)| {
            let (lo, hi) = t.bounds();
            let lo = [0,1].map(|a| lo[a].saturating_sub(1).max(min[a]));
            let hi = [0,1].map(|a| hi[a].saturating_add(1).min(max[a]));
            (lo[0]<hi[0] && lo[1]<hi[1]).then(|| (t,self.projected.get(index).copied(),lo,hi))
        })
    }

    pub(crate) fn device_bounds(&self, min: [usize;2], max: [usize;2])
        -> impl Iterator<Item = ([usize;2], [usize;2])> + '_
    {
        self.device_rows(min,max).map(|(_,_,lo,hi)| (lo,hi))
    }

    pub(crate) fn device_triangles(&self, min: [usize;2], max: [usize;2]) -> impl Iterator<Item = DeviceTriangle> + '_ {
        self.device_rows(min,max).map(|(t,projected,lo,hi)| DeviceTriangle {
            min:lo.map(|n| n as u32),max:hi.map(|n| n as u32),
            base:t.base.extend(f32::from_bits(t.material)).to_array(),
            dx:t.dx.extend(if projected.is_some() { 1. } else { 0. }).to_array(),
            dy:t.dy.extend(0.).to_array(),depth:t.depth.extend(f32::from_bits(u32::from(t.smooth))).to_array(),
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

    pub fn sample_region(&self,offset: Vec2,min: [usize;2],max: [usize;2],out: &mut Vec<Surface>) {
        self.sample_rect(offset,min,max,out,&mut [],&[],None,&[],&mut []);
    }

    fn sample_rect(&self, offset: Vec2, [left,top]: [usize;2], [right,bottom]: [usize;2],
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
        let paint = |begin: usize, pixels: &mut [Surface], mut varies: Option<&mut [Vec4]>, sources: &mut [SurfaceSource]| {
            pixels.fill(Surface::EMPTY);
            sources.fill(SurfaceSource::default());
            if let Some(values) = varies.as_deref_mut() { values.fill(Vec4::ZERO); }
            let begin = top+begin;
            let end = begin + pixels.len()/width;
            for (tri, t) in self.triangles.iter().enumerate() {
                if excluded_materials.get(t.material as usize) == Some(&true) { continue; }
                let projected = self.projected.get(tri);
                // The vertices can move by at most half a subpixel. Keep the
                // float coverage fast path except inside this edge margin.
                let margin = if projected.is_some() { (t.dx.abs() + t.dy.abs()) / 256. } else { Vec3::splat(1e-6) };
                let mut snapped = None;
                let (lo, hi) = t.bounds();
                let start_y = lo[1].saturating_sub(1).max(begin);
                let end_y = hi[1].saturating_add(1).min(end);
                for y in start_y..end_y {
                    let row = (y - begin)*width;
                    let bary = t.base + t.dy * (y as f32 + offset.y) + t.dx * offset.x;
                    for x in lo[0].saturating_sub(1).max(left)..hi[0].saturating_add(1).min(right) {
                        let w = bary + t.dx * x as f32;
                        if w.cmplt(-margin).any() { continue; }
                        if let Some(&p) = projected && w.cmple(margin).any()
                            && !covered(snapped.get_or_insert_with(|| fixed_edges(p,offset)),x,y)
                        { continue; }
                        let depth = w.dot(t.depth);
                        let i = row+x-left;
                        let dst = &mut pixels[i];
                        if depth <= dst.depth || before.get((y-top)*width+x-left).is_some_and(|&limit| depth >= limit) { continue; }
                        let (d, inv_w) = if perspective { (1. / depth,1. / depth) } else { (-depth,1.) };
                        if let Some(values) = varies.as_deref_mut() {
                            let [a,b,c] = self.varyings[tri];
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
                            let source = &self.sources[tri];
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
