use super::*;
use std::collections::BTreeMap;

fn mesh(points: &[[f32; 3]], faces: &[&[i32]]) -> Mesh {
    let mut m = Mesh {
        positions: points.to_vec().into(),
        face_offsets: vec![0].into(),
        ..Mesh::default()
    };
    let mut edges = BTreeMap::new();
    for f in faces {
        for i in 0..f.len() {
            let (a, b) = (f[i], f[(i + 1) % f.len()]);
            let e = [a.min(b), a.max(b)];
            let edge_id = *edges.entry(e).or_insert_with(|| {
                let id = m.edges.len() as i32;
                m.edges.push(e);
                id
            });
            m.corner_verts.push(a);
            m.corner_edges.push(edge_id);
        }
        m.face_offsets.push(m.corner_verts.len() as i32);
    }
    m
}

fn close(a: f64, b: f64, tolerance: f64) {
    assert!((a - b).abs() <= tolerance, "{a} vs {b}");
}

fn pack_uvs(t: &Topology<'_>, uv: &mut [DVec2], charts: &[Chart], params: &PackParams) {
    let mut islands: Vec<_> = charts
        .iter()
        .map(|chart| {
            let mut island = PackIsland::new(1., false);
            for &f in chart {
                let face: Vec<_> = t.face(f).map(|l| uv[l].as_vec2()).collect();
                island.add_polygon(&face, params);
            }
            island
        })
        .collect();
    let scale = pack_islands(&mut islands, params);
    for (chart, island) in charts.iter().zip(&islands) {
        let transform = island.transform(scale, params, glam::Vec2::ZERO);
        for l in t.corners(chart) {
            uv[l] = transform.apply(uv[l].as_vec2()).as_dvec2();
        }
    }
}

fn packed(
    t: &Topology<'_>,
    uv: &mut [DVec2],
    charts: &[Chart],
    margin: f64,
    rotation: Rotation,
    scale: bool,
) -> Vec<Box2> {
    let params = PackParams {
        rotation,
        scale_to_fit: scale,
        margin: margin as f32,
        margin_method: Margin::Fraction,
        ..PackParams::default()
    };
    pack_uvs(t, uv, charts, &params);
    charts
        .iter()
        .map(|c| Box2::of(t.corners(c).map(|l| uv[l])).unwrap())
        .collect()
}

fn separated(boxes: &[Box2], margin: f64) {
    for (i, a) in boxes.iter().enumerate() {
        assert!(a.min.min_element() >= margin - 1e-6);
        assert!(a.max.max_element() <= 1. - margin + 1e-6);
        for b in &boxes[..i] {
            let gap = (a.min - b.max).max(b.min - a.max).max_element();
            assert!(gap >= 2. * margin - 1e-6, "gap {gap}, {a:?} {b:?}");
        }
    }
}

#[test]
fn parity_uv_seamed_cube_preserves_connectivity_and_stretch() {
    let m = mesh(
        &[
            [-1., -1., -1.],
            [1., -1., -1.],
            [1., 1., -1.],
            [-1., 1., -1.],
            [-1., -1., 1.],
            [1., -1., 1.],
            [1., 1., 1.],
            [-1., 1., 1.],
        ],
        &[
            &[0, 3, 2, 1],
            &[4, 5, 6, 7],
            &[0, 1, 5, 4],
            &[1, 2, 6, 5],
            &[2, 3, 7, 6],
            &[3, 0, 4, 7],
        ],
    );
    let seams: Vec<_> = m.edges.iter().map(|&edge| edge != [0, 1]).collect();
    let t = Topology::new(&m, &[true; 6], &seams).unwrap();
    for method in [UnwrapMethod::Conformal, UnwrapMethod::AngleBased] {
        let mut uv = vec![DVec2::ZERO; m.corner_verts.len()];
        let (charts, failed, fallback) = unwrap(&t, &mut uv, &[false; 24], method, false);
        assert_eq!((failed, fallback), (0, 0));
        assert_eq!(charts.len(), 5); // Blender 5.3.1: five charts, with faces 0 and 2 sharing one hinge.
        assert_eq!(charts[0], vec![0, 2]);
        let (a, b) = t.pair(3).unwrap()[0];
        close(uv[a].distance(uv[b]), 0., 1e-8);
        let boxes = packed(&t, &mut uv, &charts, 0.03, Rotation::Any, true);
        separated(&boxes, 0.03);
        // Stock distortion is zero up to f32 rounding: each face remains a square
        // with four equal edges and a diagonal/edge ratio of sqrt(2).
        for f in 0..6 {
            let r = t.face(f);
            let edge = uv[r.start].distance(uv[r.start + 1]);
            assert!(edge > 0.2);
            for l in r.clone() {
                close(uv[l].distance(uv[t.next(l)]) / edge, 1., 1e-6);
            }
            close(
                uv[r.start].distance(uv[r.start + 2]) / edge,
                2_f64.sqrt(),
                1e-6,
            );
        }
    }
}

#[test]
fn parity_uv_pinned_plane_writes_only_selected_faces() {
    let m = mesh(
        &[
            [0., 0., 0.],
            [2., 0., 0.],
            [2., 1., 0.],
            [0., 1., 0.],
            [4., 0., 0.],
            [4., 1., 0.],
        ],
        &[&[0, 1, 2, 3], &[1, 4, 5, 2]],
    );
    let seams = vec![false; m.edges.len()];
    let t = Topology::new(&m, &[true, false], &seams).unwrap();
    for method in [UnwrapMethod::Conformal, UnwrapMethod::AngleBased] {
        let p = [DVec2::new(0.2, 0.3), DVec2::new(0.8, 0.3)];
        let mut uv = vec![DVec2::splat(-2.); 8];
        uv[..2].copy_from_slice(&p);
        let (pack, failed, fallback) = unwrap(
            &t,
            &mut uv,
            &[true, true, false, false, false, false, false, false],
            method,
            false,
        );
        assert_eq!((failed, fallback), (0, 0));
        assert!(pack.is_empty());
        assert_eq!(&uv[..2], &p);
        close(uv[2].distance(DVec2::new(0.8, 0.6)), 0., 2e-7);
        close(uv[3].distance(DVec2::new(0.2, 0.6)), 0., 2e-7);
        assert_eq!(&uv[4..], &[DVec2::splat(-2.); 4]);
    }
}

#[test]
fn live_unwrap_moves_uvs_between_two_pins_across_adjacent_faces() {
    let positions = [
        [0., 0., 0.], [1., 0., 0.], [1., 1., 0.], [0., 1., 0.], [2., 0., 0.], [2., 1., 0.],
    ];
    let m = mesh(&positions, &[&[0, 1, 2, 3], &[1, 4, 5, 2]]);
    let t = Topology::new(&m, &[true; 2], &[false; 7]).unwrap();
    let original: Vec<_> = m.corner_verts.iter().map(|&v| {
        let [x, y, _] = positions[v as usize];
        DVec2::new(x.into(), y.into())
    }).collect();
    let mut uv = original.clone();
    let mut pin = [false; 8];
    pin[0] = true;
    pin[5] = true;
    let selected = [false, false, false, false, false, true, false, false];
    let mut live = LiveUnwrap::new(&t, &uv, &pin, UnwrapMethod::Conformal, UnwrapOptions {
        fill_holes: false, original_bounds: false, preserve_pins: false, selected: &selected,
        iterations: 10, no_flip: false, weights: &[], weight_factor: 0.,
    });
    for factor in [1., 2.] {
        uv[5] = DVec2::new(0., 2. * factor);
        live.solve(&mut uv);
        for (actual, old) in uv.iter().zip(&original) {
            close(actual.distance(old.perp() * factor), 0., 2e-7);
        }
    }
}

#[test]
fn parity_uv_conformal_on_nonplanar_quads_with_two_pins() {
    let m = mesh(
        &[[0., 0., 0.], [1., 0., 0.], [2., 0.2, 0.], [-0.2, 1., 0.],
          [1.05, 1.7, 0.4], [2.5, 1., 0.]],
        &[&[0, 1, 4, 3], &[1, 2, 5, 4]],
    );
    let t = Topology::new(&m, &[true; 2], &[false; 7]).unwrap();
    let mut uv = vec![DVec2::ZERO; 8];
    uv[0] = DVec2::new(0.1, 0.1);
    uv[6] = DVec2::new(0.725, 0.35);
    let mut pins = [false; 8];
    pins[0] = true;
    pins[6] = true;
    let (pack, failed, fallback) = unwrap(&t, &mut uv, &pins, UnwrapMethod::Conformal, false);
    assert!(pack.is_empty());
    assert_eq!((failed, fallback), (0, 0));
    let expected = [
        [0.1, 0.1], [0.347976983, 0.105840042], [0.359474093, 0.539058268],
        [0.044564594, 0.346808970], [0.347976983, 0.105840042], [0.596182883, 0.154641643],
        [0.725, 0.35], [0.359474093, 0.539058268],
    ];
    for (actual, expected) in uv.into_iter().zip(expected) {
        close(actual.distance(DVec2::from_array(expected)), 0., 2e-7);
    }
}

#[test]
fn parity_uv_aabb_fractional_margin_and_scale_match_blender() {
    let m = mesh(
        &[
            [0., 0., 0.],
            [2., 0., 0.],
            [2., 1., 0.],
            [0., 1., 0.],
            [5., 0., 0.],
            [6., 0., 0.],
            [6., 1., 0.],
            [5., 1., 0.],
        ],
        &[&[0, 1, 2, 3], &[4, 5, 6, 7]],
    );
    let t = Topology::new(&m, &[true; 2], &[false; 8]).unwrap();
    for (scale, expected, ratio) in [
        (true, [0.3528, 0.1764], 1.999999902432876),
        (false, [0.02, 0.01], 2.000000149011621),
    ] {
        let mut uv: Vec<_> = m
            .positions
            .iter()
            .map(|p| DVec2::new(f64::from(p[0]) * 0.1 - 0.4, f64::from(p[1]) * 0.1 - 0.1))
            .collect();
        let charts = t.charts(&uv);
        let boxes = packed(&t, &mut uv, &charts, 0.04, Rotation::None, scale);
        separated(&boxes, 0.04);
        let (a, b) = (t.areas(&charts[0], &uv).1, t.areas(&charts[1], &uv).1);
        close(a / b, ratio, 1e-8);
        close(a, expected[0], 1e-7);
        close(b, expected[1], 1e-7);
    }
}

#[test]
fn parity_uv_concave_pack_uses_the_empty_corner() {
    let m = mesh(
        &[
            [0., 0., 0.],
            [1., 0., 0.],
            [1., 0.4, 0.],
            [0.4, 0.4, 0.],
            [0.4, 1., 0.],
            [0., 1., 0.],
            [2., 0., 0.],
            [2.53, 0., 0.],
            [2.53, 0.53, 0.],
            [2., 0.53, 0.],
        ],
        &[&[0, 1, 2, 3, 4, 5], &[6, 7, 8, 9]],
    );
    let t = Topology::new(&m, &[true; 2], &[false; 10]).unwrap();
    let mut uv: Vec<_> = m
        .positions
        .iter()
        .map(|p| DVec2::new(p[0].into(), p[1].into()))
        .collect();
    let params = PackParams {
        margin: 0.02,
        margin_method: Margin::Fraction,
        shape: Shape::Concave,
        ..PackParams::default()
    };
    pack_uvs(&t, &mut uv, &[vec![0], vec![1]], &params);
    // Blender 5.3.1 `uv.pack_islands(shape_method='CONCAVE',
    // margin_method='FRACTION', margin=0.02, rotate=False)`.
    let (lo, hi, inner) = (0.0200005155, 0.9794826508, 0.4037933648);
    let (near, far) = (0.4445641041, 0.9530895948);
    let blender = [
        [lo, lo], [hi, lo], [hi, inner], [inner, inner], [inner, hi], [lo, hi],
        [near, near], [far, near], [far, far], [near, far],
    ];
    for (p, [x, y]) in uv.iter().zip(blender) {
        close(p.x, x, 2e-6);
        close(p.y, y, 2e-6);
    }
}

#[test]
fn parity_uv_project_cube_and_radial_headless_reference() {
    let m = mesh(
        &[
            [0., 0., 0.],
            [2., 0., 0.],
            [2., 1., 0.],
            [0., 1., 0.],
            [5., 0., 0.],
            [6., 0., 0.],
            [6., 1., 0.],
            [5., 1., 0.],
        ],
        &[&[0, 1, 2, 3], &[4, 5, 6, 7]],
    );
    let t = Topology::new(&m, &[true; 2], &[false; 8]).unwrap();
    let mut uv = [DVec2::ZERO; 8];
    let pin = [false; 8];
    project(&t, &mut uv, &pin, Projection::Cube { size: None });
    close(uv[0].distance(DVec2::new(0., 0.41666667)), 0., 2e-7);
    close(uv[6].distance(DVec2::new(1., 0.58333333)), 0., 2e-7);
    let matrix = glam::DMat3::from_cols(-DVec3::X, DVec3::Z, DVec3::Y);
    project(
        &t,
        &mut uv,
        &pin,
        Projection::Radial {
            sphere: false,
            matrix,
            origin: None,
            fan: false,
            seams: false,
        },
    );
    close(uv[0].distance(DVec2::new(0.25, 0.25)), 0., 2e-7);
    close(uv[2].distance(DVec2::new(0.25, 0.75)), 0., 2e-7);
    close(uv[6].distance(DVec2::new(0.75, 0.75)), 0., 2e-7);
}

#[test]
fn parity_uv_minimize_stretch_unskews_center_with_boundary_fixed() {
    let pts: Vec<_> = (0..9)
        .map(|i| [(i % 3) as f32, (i / 3) as f32, 0.])
        .collect();
    let m = mesh(
        &pts,
        &[&[0, 1, 4, 3], &[1, 2, 5, 4], &[3, 4, 7, 6], &[4, 5, 8, 7]],
    );
    let t = Topology::new(&m, &[true; 4], &[false; 12]).unwrap();
    let mut uv: Vec<_> = m
        .corner_verts
        .iter()
        .map(|&i| {
            if i == 4 {
                DVec2::new(0.75, 0.27)
            } else {
                DVec2::new(
                    pts[i as usize][0] as f64 * 0.5,
                    pts[i as usize][1] as f64 * 0.5,
                )
            }
        })
        .collect();
    let original = uv.clone();
    assert_eq!(minimize_stretch(&t, &mut uv, &[false; 16], &[], 64, 0., true), 0);
    // Blender 5.3.1: (0.4999851, 0.5001171) after 64 iterations.
    for (l, &v) in m.corner_verts.iter().enumerate() {
        if v == 4 {
            close(uv[l].distance(DVec2::splat(0.5)), 0., 0.002);
        } else {
            assert_eq!(uv[l], original[l]);
        }
    }
}

#[test]
fn parity_uv_hole_fill_preserves_planar_n_gon_chart_area() {
    let m = mesh(
        &[
            [0., 0., 0.],
            [3., 0., 0.],
            [3., 3., 0.],
            [0., 3., 0.],
            [1., 1., 0.],
            [2., 1., 0.],
            [2., 2., 0.],
            [1., 2., 0.],
            [1.5, 0., 0.],
        ],
        &[
            &[0, 8, 1, 5, 4],
            &[1, 2, 6, 5],
            &[2, 3, 7, 6],
            &[3, 0, 4, 7],
        ],
    );
    let seams = vec![false; m.edges.len()];
    let t = Topology::new(&m, &[true; 4], &seams).unwrap();
    let mut uv = vec![DVec2::ZERO; m.corner_verts.len()];
    let pinned = vec![false; uv.len()];
    let (charts, failed, fallback) = unwrap(&t, &mut uv, &pinned, UnwrapMethod::AngleBased, true);
    assert_eq!((failed, fallback), (0, 0));
    assert_eq!(charts.len(), 1);
    assert_eq!(t.charts(&uv).len(), 1);
    let (geo, tex) = t.areas(&charts[0], &uv);
    close(geo, 8., 1e-6);
    close(tex, 8., 1e-6);
    let refs = [4, 5, 6, 7].map(|v| m.corner_verts.iter().position(|&i| i == v).unwrap());
    for i in 0..4 {
        close(uv[refs[i]].distance(uv[refs[(i + 1) % 4]]), 1., 1e-6);
    }
}

#[test]
fn parity_uv_closed_and_nonmanifold_edges_do_not_collapse_charts() {
    let pts = [
        [0., 0., 0.],
        [1., 0., 0.],
        [0., 1., 0.],
        [0., 0., 1.],
        [0., -1., 0.],
    ];
    let closed = mesh(&pts, &[&[0, 2, 1], &[0, 1, 3], &[1, 2, 3], &[2, 0, 3]]);
    let t = Topology::new(&closed, &[true; 4], &[false; 6]).unwrap();
    let original = vec![DVec2::new(3., 4.); 12];
    let mut uv = original.clone();
    assert_eq!(
        unwrap(&t, &mut uv, &[false; 12], UnwrapMethod::Conformal, false).1,
        1
    );
    assert_eq!(uv, original);
    let junction = mesh(&pts, &[&[0, 1, 2], &[1, 0, 3], &[0, 1, 4]]);
    let t = Topology::new(&junction, &[true; 3], &[false; 7]).unwrap();
    let mut uv = vec![DVec2::ZERO; 9];
    let (charts, failed, _) = unwrap(&t, &mut uv, &[false; 9], UnwrapMethod::Conformal, false);
    assert_eq!(failed, 0);
    assert_eq!(charts, vec![vec![0], vec![1], vec![2]]);
    for (f, chart) in charts.iter().enumerate() {
        // Congruent charts share the solved area equally; packing sets the final scale.
        close(t.areas(chart, &uv).1, t.areas(&charts[0], &uv).1, 1e-6);
        assert!(t.areas(chart, &uv).1 > 0.1);
        assert_eq!(chart[0], f);
    }
}
