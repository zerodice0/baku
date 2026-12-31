use super::*;
use surface_draw::{Shade, Triangle};
use super::surfaces::TriangleSource;
use glam::Vec4;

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
    outside: u8,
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
    let mut shades = Vec::new();
    let triangles = prepare_with_varying(mesh,view,s,false,&[],&[],clipping,&mut Vec::new(),None,None,None,Some(&mut shades))?;
    Ok((triangles, shades))
}

pub(super) fn prepare_with_varying(
    mesh: &Mesh, view: &View, s: &Settings, uv: bool, colors: &[[Vec4;3]], corners: &[[Vec3;3]],
    clipping: &[Vec4], varyings: &mut Vec<[Vec4;3]>, mut projected: Option<&mut Vec<[Vec2;3]>>,
    mut sources: Option<&mut Vec<TriangleSource>>,
    face_forward: Option<&dyn Fn(u32) -> bool>, mut shades: Option<&mut Vec<Shade>>,
) -> Result<Vec<Triangle>> {
    let wireframe = shades.is_some() && s.preset == Preset::Wireframe;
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
    // Realtime jitters the raster after projection; keep its subpixel guard band.
    let extent = if projected.is_some() {
        glam::Vec2::ONE + 0.5 / view.half
    } else {
        glam::Vec2::ONE
    };
    let volume = ClipVolume { near: view.near, far: view.far, extent, perspective: view.perspective };
    let mut positions = Vec::with_capacity(mesh.positions.len());
    for &p in &mesh.positions {
        let p = view.transform(p);
        ensure!(p.is_finite(), "projection overflow");
        // User planes run first and may alter vertices before frustum clipping.
        let outside = if planes.is_empty() { volume.outside(p) } else { u8::MAX };
        positions.push(ProjectedVertex { p, outside });
    }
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
    let mut triangles = vec![];
    let mut indices = vec![];
    let mut poly = Vec::with_capacity(10);
    let mut scratch = Vec::with_capacity(10);
    for (face,f) in mesh.faces.iter().enumerate() {
        let count = f.corners.len();
        let triangle_outside = (count == 3).then(|| [0,1,2].map(|i| positions[f.corners[i].vertex].outside));
        if planes.is_empty() && triangle_outside.is_some_and(outside_first) { continue; }
        let face_forward = face_forward.is_some_and(|orient| orient(f.material));
        let smooth = s.shading == Shading::Smooth || (s.shading != Shading::Flat && f.smooth);
        let normal = if smooth { Vec3::ZERO } else {
            view.world_to_view.transform_vector3(f.area(&mesh.positions)).normalize_or_zero()
        };
        let tessellation: &[_] = if count == 3 { &[[0,1,2]] } else {
            crate::triangulate::triangles(
                count,
                |i| mesh.positions[f.corners[i].vertex].to_array(),
                &mut indices,
            )?;
            &indices
        };
        for &tri in tessellation {
            let outside = triangle_outside.unwrap_or_else(|| tri.map(|j| positions[f.corners[j].vertex].outside));
            if planes.is_empty() && count != 3 && outside_first(outside) { continue; }
            poly.clear();
            for (i, &j) in tri.iter().enumerate() {
                let v = f.corners[j].vertex;
                let wire = if wireframe {
                    let prev = tri[(i + 2) % 3];
                    (prev + 1) % count == j || (j + 1) % count == prev
                } else { false };
                poly.push(Vertex {
                    p: positions[v].p,
                    normal: if smooth {
                        corners.get(face).map(|n| n[j]).filter(|&n| n != Vec3::ZERO)
                            .map_or_else(|| normals[v],|n| view.world_to_view.transform_vector3(n))
                    } else { normal },
                    varying: if let Some(color) = colors.get(face) { color[j] }
                        else if uv { f.corners[j].uv.extend(0.).extend(0.) }
                        else { Vec4::ZERO },
                    source: if sources.is_some() && count == 3 { [Vec3::X,Vec3::Y,Vec3::Z][j] } else { Vec3::ZERO },
                    wire,
                });
            }
            if outside != [0; 3] {
                for &plane in &planes {
                    clip(&mut poly,&mut scratch,|p| plane.dot(p.extend(1.)));
                }
                clip(&mut poly, &mut scratch, |p| p.z - view.near);
                clip(&mut poly, &mut scratch, |p| view.far - p.z);
                for axis in 0..2 {
                    let extent = extent[axis];
                    clip(&mut poly, &mut scratch, |p| extent * view.w(p) + p[axis]);
                    clip(&mut poly, &mut scratch, |p| extent * view.w(p) - p[axis]);
                }
            }
            for j in 2..poly.len() {
                let corners = [poly[0], poly[j - 1], poly[j]];
                let xy = corners.map(|v| view.project(v.p));
                let z = corners.map(|v| if view.perspective { 1. / v.p.z } else { -v.p.z });
                let back = face_forward && (xy[1] - xy[0]).perp_dot(xy[2] - xy[0]) > 0.;
                let n = corners.map(|v| {
                    let n = v.normal / view.w(v.p);
                    if back { -n } else { n }
                });
                if let Some(t) = Triangle::new(xy, z, n, smooth, f.material) {
                    if let Some(shades) = shades.as_deref_mut() {
                        let wire = [corners[2].wire, j + 1 == poly.len() && corners[0].wire, j == 2 && corners[1].wire];
                        shades.push(Shade::new(&t, wire, s));
                    }
                    if has_varyings { varyings.push(corners.map(|v| v.varying / view.w(v.p))); }
                    if let Some(projected) = projected.as_deref_mut() { projected.push(xy); }
                    if let Some(sources) = sources.as_deref_mut() {
                        sources.push(TriangleSource {
                            face: if count == 3 { face as u32 } else { u32::MAX },
                            weights:corners.map(|v| v.source/view.w(v.p)),
                        });
                    }
                    triangles.push(t);
                }
            }
        }
    }
    Ok(triangles)
}
