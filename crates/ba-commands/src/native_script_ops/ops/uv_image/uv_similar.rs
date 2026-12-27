use super::*;
use super::uv_selection::{Domain, Settings, Uv, load};
use glam::{Mat4, Vec3};
use std::collections::HashMap;

fn uv_area(m: &Uv, f: usize) -> f32 {
    m.loops(f).map(|i| m.uv[i].perp_dot(m.uv[m.topology.next[i]])).sum::<f32>() * 0.5
}
fn world_area(m: &Uv, f: usize, matrix: Mat4) -> f32 {
    let p = |i: usize| Vec3::from_array(m.mesh.positions[m.mesh.corner_verts[i] as usize]);
    let base = p(m.loops(f).start);
    let mut normal = Vec3::ZERO;
    for i in m.loops(f) {
        normal += matrix.transform_vector3(p(i) - base).cross(matrix.transform_vector3(p(m.topology.next[i]) - base));
    }
    0.5 * normal.length()
}

struct Needle { index: usize, value: f32, selected: bool }

pub(super) fn select(e: &mut NativeEngine, k: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let s = Settings::read(e,t)?;
    let choices: &[&str] = if s.island { &["AREA", "AREA_3D", "FACE"] } else { match s.domain {
        Domain::Vertex => &["PIN"],
        Domain::Edge => &["LENGTH", "LENGTH_3D", "PIN"],
        Domain::Face => &["AREA", "AREA_3D", "MATERIAL", "OBJECT", "SIDES", "WINDING"],
    }};
    let kind = choice(k, "type", choices[0], choices)?;
    let cmp = choice(k,"compare","EQUAL", &["EQUAL","GREATER","LESS"])?;
    let old = e.value(s.handle)?.float("select_thresh");
    let threshold = number(k, "threshold", old)?.clamp(0.,1.);
    if k.contains_key("threshold") && threshold != old { e.image_editor_uv_select_threshold(s.handle, threshold)?; }
    let work = load(e,t,s)?;
    let mut remap = HashMap::new();
    let mut reference = Vec::new();
    let mut rows = Vec::with_capacity(work.len());
    for (obj,m) in work.iter().enumerate() {
        let mut row = Vec::new();
        let pin = if kind == "PIN" { super::super::uv::flags(e,m.handle,&format!(".pn.{}",m.layer),m.uv.len())? } else { Vec::new() };
        let matrix = if kind == "AREA_3D" { Mat4::from_cols_array(&e.object_world_matrix(m.object)?) } else { Mat4::IDENTITY };
        let materials = if kind == "MATERIAL" {
            let mut materials = e.material_slots(m.object)?;
            if materials.is_empty() { materials.push(None); }
            materials.into_iter().map(|h| { let next = remap.len() as f32; *remap.entry(h).or_insert(next) }).collect::<Vec<_>>()
        } else { Vec::new() };
        let face_val = |f: usize| match kind {
            "AREA" => uv_area(m,f).abs(), "AREA_3D" => world_area(m,f,matrix),
            "MATERIAL" => materials.get(m.mesh.material_indices[f] as usize).unwrap_or(&materials[0]).to_owned(),
            "OBJECT" => obj as f32, "SIDES" => m.loops(f).len() as f32,
            "WINDING" => { let a = uv_area(m,f); (i32::from(a > 0.) - i32::from(a < 0.)) as f32 },
            _ => 1.,
        };
        if s.island {
            let mut ids = vec![usize::MAX; m.face.len()];
            for f in m.faces() {
                let key = m.topology.island[f];
                let i = &mut ids[key];
                if *i == usize::MAX { *i = row.len(); row.push(Needle { index: f, value: 0., selected: m.face[f] }); }
                row[*i].value += face_val(f);
            }
        } else if s.domain == Domain::Face {
            row.extend(m.faces().map(|f| Needle { index: f, value: face_val(f), selected: m.face[f] }));
        } else {
            for f in m.faces() {
                for i in m.loops(f) {
                    let j = m.topology.next[i];
                    let value = match kind {
                        "PIN" => (u8::from(pin[i]) + u8::from(s.domain == Domain::Edge && pin[j])) as f32,
                        "LENGTH" => m.uv[i].distance(m.uv[j]),
                        _ => {
                            let [a,b] = m.mesh.edges[m.mesh.corner_edges[i] as usize].map(|i| Vec3::from_array(m.mesh.positions[i as usize]));
                            a.distance(b)
                        }
                    };
                    row.push(Needle { index: i, value, selected: m.selected(s.domain,i) });
                }
            }
        }
        reference.extend(row.iter().filter(|r| r.selected).map(|r| r.value));
        rows.push(row);
    }
    if reference.is_empty() { return Ok("FINISHED"); }
    reference.sort_unstable_by(f32::total_cmp);
    let biggest = reference[reference.len() - 1];
    // Blender queries a float KD-tree at FLT_MAX. If all squared distances
    // overflow, it finds no neighbor rather than using the maximum reference.
    let far = f32::MAX - biggest;
    let matches = |v: f32| match cmp {
        "GREATER" => v - reference[0] + threshold >= 0.,
        "LESS" => far * far < f32::MAX && v - biggest - threshold <= 0.,
        _ => {
            let i = reference.partition_point(|&r| r < v);
            reference.get(i).is_some_and(|r| (v - r).abs() <= threshold)
                || i > 0 && (v - reference[i-1]).abs() <= threshold
        }
    };
    for (mut m,row) in work.into_iter().zip(rows) {
        let ids: Vec<_> = row.into_iter().filter(|r| !r.selected && matches(r.value)).map(|r| r.index).collect();
        if !ids.is_empty() {
            m.apply(if s.island { Domain::Face } else { s.domain }, &ids, true, if s.island { s } else { s.without_sticky() });
            m.store(e,s)?;
        }
    }
    Ok("FINISHED")
}
