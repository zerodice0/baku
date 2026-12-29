use super::*;
use surface_draw::Triangle;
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

pub(super) fn prepare(mesh: &Mesh, view: &View, s: &Settings, clipping: &[Vec4]) -> Result<Vec<Triangle>> {
    prepare_with_varying(mesh,view,s,false,&[],&[],clipping,&mut Vec::new(),None,None,None)
}

pub(super) fn prepare_with_varying(
    mesh: &Mesh, view: &View, s: &Settings, uv: bool, colors: &[[Vec4;3]], corners: &[[Vec3;3]],
    clipping: &[Vec4], varyings: &mut Vec<[Vec4;3]>, mut projected: Option<&mut Vec<[Vec2;3]>>,
    mut sources: Option<&mut Vec<TriangleSource>>,
    face_forward: Option<&dyn Fn(u32) -> bool>,
) -> Result<Vec<Triangle>> {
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
    let positions: Vec<_> = mesh.positions.iter().map(|&p| view.transform(p)).collect();
    ensure!(
        positions.iter().all(|p| p.is_finite()),
        "projection overflow"
    );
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
        let face_forward = face_forward.is_some_and(|orient| orient(f.material));
        let normal = view
            .world_to_view
            .transform_vector3(f.area(&mesh.positions))
            .normalize_or_zero();
        let smooth = s.shading == Shading::Smooth || (s.shading != Shading::Flat && f.smooth);
        crate::triangulate::triangles(
            count,
            |i| mesh.positions[f.corners[i].vertex].to_array(),
            &mut indices,
        )?;
        for &tri in &indices {
            poly.clear();
            for (i, &j) in tri.iter().enumerate() {
                let v = f.corners[j].vertex;
                let prev = tri[(i + 2) % 3];
                let wire = (prev + 1) % count == j || (j + 1) % count == prev;
                poly.push(Vertex {
                    p: positions[v],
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
            for &plane in &planes {
                clip(&mut poly,&mut scratch,|p| plane.dot(p.extend(1.)));
            }
            clip(&mut poly, &mut scratch, |p| p.z - view.near);
            clip(&mut poly, &mut scratch, |p| view.far - p.z);
            for axis in 0..2 {
                // The realtime raster jitters the camera after this shared
                // projection. Keep its subpixel guard band until coverage.
                let extent = if projected.is_some() { 1. + 0.5 / view.half[axis] } else { 1. };
                clip(&mut poly, &mut scratch, |p| extent * view.w(p) + p[axis]);
                clip(&mut poly, &mut scratch, |p| extent * view.w(p) - p[axis]);
            }
            for j in 2..poly.len() {
                let corners = [poly[0], poly[j - 1], poly[j]];
                let xy = corners.map(|v| view.project(v.p));
                let z = corners.map(|v| if view.perspective { 1. / v.p.z } else { -v.p.z });
                let wire = [
                    corners[2].wire,
                    j + 1 == poly.len() && corners[0].wire,
                    j == 2 && corners[1].wire,
                ];
                let back = face_forward && (xy[1] - xy[0]).perp_dot(xy[2] - xy[0]) > 0.;
                let n = corners.map(|v| {
                    let n = v.normal / view.w(v.p);
                    if back { -n } else { n }
                });
                if let Some(t) = Triangle::new(xy, z, n, wire, smooth, s, f.material) {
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
