use super::*;
use surface_draw::{Bounds, Edges, Shade, Triangle};
use super::surfaces::{TriangleSource, tighten};
use glam::Vec4;
use rayon::prelude::*;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Copy, Default)]
struct Vertex {
    p: Vec3,
    normal: Vec3,
    varying: Vec4,
    source: Vec3,
    // True only for incoming edges of the authored polygon. Don't draw
    // tessellation diagonals, frustum edges or triangle-fan spokes.
    wire: bool,
}
struct ClipVolume {
    near: f32,
    far: f32,
    extent: glam::Vec2,
    perspective: bool,
}

impl ClipVolume {
    fn outside(&self, p: Vec3) -> u8 {
        let limit = self.extent * if self.perspective { p.z } else { 1. };
        [p.z - self.near, self.far - p.z, limit.x + p.x, limit.x - p.x,
            limit.y + p.y, limit.y - p.y]
            .into_iter().enumerate().fold(0, |mask, (plane, distance)| {
                if distance >= 0. { mask } else { mask | (1 << plane) }
            })
    }
}

#[derive(Clone, Copy)]
struct ProjectedVertex {
    p: Vec3,
    xy: Vec2,
    outside: u8,
}

#[derive(Clone, Copy)]
pub(super) struct SampleWindow<'a> {
    offsets: &'a [Vec2],
    size: [usize;2],
    bounds: Bounds,
}

impl<'a> SampleWindow<'a> {
    pub(super) fn new(offsets: &'a [Vec2], size: [usize;2]) -> Self {
        Self { offsets,size,bounds:(size,[0;2]) }
    }

    pub(super) fn bounds(&self) -> Bounds {
        if self.bounds.1 == [0;2] { ([0;2],[0;2]) } else { self.bounds }
    }

    fn tighten(&mut self, edges: &mut Edges, projected: Option<&[Vec2;3]>) -> Option<(u8,u8)> {
        let (lo,hi) = edges.bounds;
        for axis in 0..2 {
            self.bounds.0[axis] = self.bounds.0[axis].min(lo[axis]);
            self.bounds.1[axis] = self.bounds.1[axis].max(hi[axis].min(self.size[axis]));
        }
        tighten(edges,projected,self.offsets,self.size)
    }
}

// Earlier clips can change the later plane distances by rounding. Only
// reject at a plane reached without modifying any of the three vertices.
fn outside_first(planes: [u8; 3]) -> bool {
    let any = planes[0] | planes[1] | planes[2];
    any != 0 && (planes[0] & planes[1] & planes[2] & (1 << any.trailing_zeros())) != 0
}

fn clip(poly: &mut Vec<Vertex>, scratch: &mut Vec<Vertex>, distance: impl Fn(Vec3) -> f32) {
    let Some(mut a) = poly.last().copied() else {
        return;
    };

    let mut da = distance(a.p);
    scratch.clear();
    for &b in poly.iter() {
        let db = distance(b.p);
        if (da >= 0.) != (db >= 0.) {
            let t = da / (da - db);
            scratch.push(Vertex {
                p: a.p.lerp(b.p, t),
                normal: a.normal.lerp(b.normal, t),
                varying: a.varying.lerp(b.varying,t),
                source: a.source.lerp(b.source,t),
                wire: da >= 0. && b.wire,
            });
        }
        if db >= 0. {
            scratch.push(b);
        }
        a = b;
        da = db;
    }
    std::mem::swap(poly, scratch);
}

#[test]
fn frustum_fast_paths_match_full_plane_clipping() -> Result<()> {
    let mesh = Mesh {
        positions: vec![
            Vec3::new(-1., -0.8, 0.), Vec3::new(0.8, -0.8, 0.), Vec3::new(0., 0.9, 0.),
            Vec3::new(30., -0.8, 0.), Vec3::new(31., -0.8, 0.), Vec3::new(30., 0.9, 0.),
            Vec3::new(-0.7, -0.4, 5.2), Vec3::new(0.9, 0.2, 0.), Vec3::new(0., 0.6, 0.),
        ],
        faces: [0, 3, 6].map(|i| crate::bmesh::Face::new([i, i+1, i+2])).into(),
        ..Default::default()
    };
    let settings = Settings { width: 41, height: 23, preset: Preset::Wireframe, ..Default::default() };
    let (n, width, height) = pixels(settings.width, settings.height, settings.ssaa)?;
    let render = |planes: &[Vec4]| {
        let view = View::new(Camera::default(), width, height)?;
        super::render_prepared(&mesh, view, settings, n, planes)
    };
    // Compare the two clipping paths in the same surface rasterizer. The generic
    // preview entry point uses a separate tile rasterizer for an empty plane list.
    let fast = render(&[])?;
    let full = render(&[Vec4::W])?;
    assert!(full.depth.iter().any(|z| z.is_finite()));
    assert_eq!(fast, full);
    Ok(())
}

pub(super) fn prepare(mesh: &Mesh, view: &View, s: &Settings, clipping: &[Vec4]) -> Result<(Vec<Triangle>, Vec<Shade>)> {
    let mut chunks = prepare_with_varying(mesh,view,s,false,&[],&[],clipping,false,false,&[],true,None)?;
    let rows = chunks.pop().expect("shaded preparation has one chunk");
    Ok((rows.triangles, rows.shades))
}

#[derive(Default)]
pub(super) struct Rows {
    pub triangles: Vec<Triangle>,
    pub varyings: Vec<[Vec4;3]>,
    pub projected: Vec<[Vec2;3]>,
    pub sources: Vec<TriangleSource>,
    shades: Vec<Shade>,
    pub bounds: Option<Bounds>,
    pub batches: Vec<Bounds>,
}

pub(super) fn prepare_with_varying(
    mesh: &Mesh, view: &View, s: &Settings, uv: bool, colors: &[[Vec4;3]], corners: &[[Vec3;3]],
    clipping: &[Vec4], fixed: bool, track_sources: bool,
    face_forward: &[bool], shaded: bool, window: Option<SampleWindow<'_>>,
) -> Result<Vec<Rows>> {
    let wireframe = shaded && s.preset == Preset::Wireframe;
    let planes = if clipping.is_empty() { Vec::new() } else {
        let world_from_view_t = view.world_to_view.inverse().transpose();
        let unscale_t = view.scale.inverse().transpose();
        clipping.iter().copied().filter(|&p| p != Vec4::ZERO).map(|p| {
            let plane = world_from_view_t*p;
            let xy = unscale_t*plane.truncate().truncate();
            let shift = xy.dot(view.shift_ndc);
            Vec4::new(xy.x,xy.y,-plane.z+if view.perspective { shift } else { 0. },
                plane.w+if view.perspective { 0. } else { shift })
        }).collect()
    };
    let has_varyings = uv || !colors.is_empty();
    let padding = usize::from(!shaded);
    // Realtime jitters the raster after projection; keep its subpixel guard band.
    let extent = if fixed {
        glam::Vec2::ONE + 0.5 / view.half
    } else {
        glam::Vec2::ONE
    };
    let volume = ClipVolume { near: view.near, far: view.far, extent, perspective: view.perspective };
    let overflow = AtomicBool::new(false);
    let project = |&p: &Vec3| {
        let p = view.transform(p);
        if !p.is_finite() { overflow.store(true, Ordering::Relaxed); }
        // User planes run first and may alter vertices before frustum clipping.
        let outside = if planes.is_empty() { volume.outside(p) } else { u8::MAX };
        let xy = if outside == 0 { view.project(p) } else { Vec2::ZERO };
        ProjectedVertex { p,xy,outside }
    };
    let positions: Vec<_> = if !shaded && mesh.positions.len() >= 16_384 {
        mesh.positions.par_iter().map(project).collect()
    } else {
        mesh.positions.iter().map(project).collect()
    };
    ensure!(!overflow.into_inner(), "projection overflow");
    let reserve_faces = window.is_none() && positions.iter().all(|v| v.outside == 0);
    let normals = if s.shading != Shading::Flat && mesh.faces.iter().enumerate().any(|(i,face)| {
        (s.shading == Shading::Smooth || face.smooth) && corners.get(i).is_none_or(|n| n.contains(&Vec3::ZERO))
    })
    {
        mesh.normals()
            .into_iter()
            .map(|n| view.world_to_view.transform_vector3(n))
            .collect::<Vec<_>>()
    } else {
        vec![]
    };
    let prepare_chunk = |first: usize, faces: &[crate::bmesh::Face]| -> Result<Rows> {
        let capacity = if reserve_faces { faces.len() } else { 0 };
        let mut rows = Rows {
            triangles: Vec::with_capacity(capacity),
            varyings: Vec::with_capacity(if has_varyings { capacity } else { 0 }),
            projected: Vec::with_capacity(if fixed { capacity } else { 0 }),
            sources: Vec::with_capacity(if track_sources { capacity } else { 0 }),
            shades: Vec::with_capacity(if shaded { capacity } else { 0 }),
            ..Rows::default()
        };
        let mut window = window;
        let mut indices = vec![];
        let mut poly = Vec::with_capacity(10);
        let mut scratch = Vec::with_capacity(10);
        for (face,f) in (first..).zip(faces) {
            let count = f.corners.len();
            let smooth = s.shading == Shading::Smooth || (s.shading != Shading::Flat && f.smooth);
            let mut flat_normal = None;
            let mut vertex = |j: usize, prev: usize, p: Vec3| {
                let v = f.corners[j].vertex;
                Vertex {
                    p,
                    normal: if smooth {
                        corners.get(face).map(|n| n[j]).filter(|&n| n != Vec3::ZERO)
                            .map_or_else(|| normals[v],|n| view.world_to_view.transform_vector3(n))
                    } else {
                        *flat_normal.get_or_insert_with(|| view.world_to_view.transform_vector3(f.area(&mesh.positions)).normalize_or_zero())
                    },
                    varying: if let Some(color) = colors.get(face) { color[j] }
                        else if uv { f.corners[j].uv.extend(0.).extend(0.) }
                        else { Vec4::ZERO },
                    source: if track_sources && count == 3 { [Vec3::X,Vec3::Y,Vec3::Z][j] } else { Vec3::ZERO },
                    wire: wireframe && ((prev + 1) % count == j || (j + 1) % count == prev),
                }
            };
            let mut setup = |xy: &[Vec2;3]| {
                let area = (xy[1] - xy[0]).perp_dot(xy[2] - xy[0]);
                let mut edges = Edges::new(*xy,area,padding)?;
                let (covered_samples,solid_samples) = if let Some(window) = window.as_mut() {
                    window.tighten(&mut edges,fixed.then_some(xy))?
                } else { (u8::MAX,0) };
                let back = area > 0. && face_forward.get(f.material as usize) == Some(&true);
                Some((edges,covered_samples,solid_samples,back))
            };
            let mut emit = |(edges,covered_samples,solid_samples,back),xy,[a,b,c]: [Vertex;3],ends: [bool;2]| {
                let w = |v: Vertex| view.w(v.p);
                let depth = |v: Vertex| if view.perspective { 1. / v.p.z } else { -v.p.z };
                let normal = |v: Vertex| {
                    let n = v.normal / w(v);
                    if back { -n } else { n }
                };
                let t = Triangle {
                    edges,depth:Vec3::new(depth(a),depth(b),depth(c)),normals:[normal(a),normal(b),normal(c)],
                    smooth,covered_samples,solid_samples,material:f.material,
                };
                if shaded { rows.shades.push(Shade::new(&t,[c.wire,ends[0] && a.wire,ends[1] && b.wire],s)); }
                if has_varyings { rows.varyings.push([a.varying/w(a),b.varying/w(b),c.varying/w(c)]); }
                if fixed { rows.projected.push(xy); }
                if track_sources {
                    rows.sources.push(TriangleSource {
                        face: if count == 3 { face as u32 } else { u32::MAX },
                        weights:[a.source/w(a),b.source/w(b),c.source/w(c)],
                    });
                }
                rows.triangles.push(t);
            };
            let tessellation: &[_] = if count == 3 { &[[0,1,2]] } else {
                crate::triangulate::triangles(
                    count,
                    |i| mesh.positions[f.corners[i].vertex].to_array(),
                    &mut indices,
                )?;
                &indices
            };
            for &[a,b,c] in tessellation {
                let (pa,pb,pc) = (positions[f.corners[a].vertex],positions[f.corners[b].vertex],positions[f.corners[c].vertex]);
                let outside = [pa.outside,pb.outside,pc.outside];
                if outside == [0;3] {
                    let xy = [pa.xy,pb.xy,pc.xy];
                    if let Some(edges) = setup(&xy) {
                        emit(edges,xy,[vertex(a,c,pa.p),vertex(b,a,pb.p),vertex(c,b,pc.p)],[true;2]);
                    }
                    continue;
                }
                if planes.is_empty() && outside_first(outside) { continue; }
                poly.clear();
                poly.extend_from_slice(&[vertex(a,c,pa.p),vertex(b,a,pb.p),vertex(c,b,pc.p)]);
                for &plane in &planes {
                    clip(&mut poly,&mut scratch,|p| plane.dot(p.extend(1.)));
                }
                // A plane with three inside vertices just copies the polygon.
                // Once clipping has altered a vertex, test every later plane.
                let first = (outside[0] | outside[1] | outside[2]).trailing_zeros();
                if first == 0 { clip(&mut poly, &mut scratch, |p| p.z - view.near); }
                if first <= 1 { clip(&mut poly, &mut scratch, |p| view.far - p.z); }
                for axis in 0..2 {
                    let extent = extent[axis];
                    if first <= 2 + 2 * axis as u32 {
                        clip(&mut poly, &mut scratch, |p| extent * view.w(p) + p[axis]);
                    }
                    if first <= 3 + 2 * axis as u32 {
                        clip(&mut poly, &mut scratch, |p| extent * view.w(p) - p[axis]);
                    }
                }
                for j in 2..poly.len() {
                    let (a,b,c) = (poly[0],poly[j-1],poly[j]);
                    let xy = [view.project(a.p),view.project(b.p),view.project(c.p)];
                    if let Some(edges) = setup(&xy) {
                        emit(edges,xy,[a,b,c],[j+1 == poly.len(),j == 2]);
                    }
                }
            }
        }
        rows.bounds = window.map(|window| window.bounds());
        Ok(rows)
    };
    // Collect indexed chunks before inspecting errors, preserving the first
    // tessellation error and the input order used to resolve depth ties.
    const CHUNK: usize = 8192;
    if shaded || mesh.faces.len() <= CHUNK {
        return Ok(vec![prepare_chunk(0, &mesh.faces)?]);
    }
    let chunks: Vec<_> = mesh.faces.par_chunks(CHUNK).enumerate()
        .map(|(i, faces)| prepare_chunk(i * CHUNK, faces)).collect();
    chunks.into_iter().collect()
}
