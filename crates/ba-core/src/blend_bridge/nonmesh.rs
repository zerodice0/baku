//! Project renderable data into the existing per-frame mesh bindings. Work
//! on the sampled object list only: the file still contains the original
//! data pointers and editable polygon cages.
#[path = "collection_geometry.rs"]
pub(in crate::blend_bridge) mod collection_geometry;
#[allow(unused_imports)]
pub(in crate::blend_bridge) use collection_geometry::{
    instances, render_instances, render_instances_ordered,
};
#[path = "polygon_caps.rs"]
pub(in crate::blend_bridge) mod polygon_caps;

use ba_blend::{
    Blend,
    mesh::Mesh,
    scene::{Object, ObjectType},
};
use std::collections::{BTreeMap, HashMap};

pub(crate) fn conversion_mesh(file:&Blend<'_>,data:u64,object_type:i64,dir:Option<&std::path::Path>)->Option<Mesh> {
    match object_type {
        2 => ba_blend::curves::tessellate(file,data),
        3 => ba_blend::curves::tessellate_surface(file.get(data)?,file.evaluation() == ba_blend::scene::InstanceMode::Render,None),
        4 => ba_blend::font::tessellate(file,data,dir,None),
        5 => ba_blend::metaballs::tessellate(file,data),
        _ => None,
    }
}

pub(crate) fn evaluated_surface(file:&Blend<'_>, object:&Object) -> Option<Mesh> {
    let raw = file.get(object.old)?;
    let curve = raw.follow("data")?;
    let render = file.evaluation() == ba_blend::scene::InstanceMode::Render;
    let edit = !render && raw.int("mode") & 1 != 0;
    let active = |modifier: &&ba_blend::scene::ModifierSummary| {
        super::modifier_visible(file,modifier) && (!edit || modifier.show_in_editmode)
    };
    let modifiers = object.modifiers.iter().filter(active).filter(|m|!super::skip_in_stack(&m.kind)).collect::<Vec<_>>();
    let split=modifiers.iter().take_while(|m|super::surface_spline_eligible(&m.kind))
        .enumerate().filter_map(|(i,m)|(m.mode&(1<<6)!=0 || matches!(m.kind.as_str(),"HOOK"|"SOFT_BODY"|"MESH_DEFORM"))
            .then_some(i+1)).last().unwrap_or(0);
    let controls=if split==0 {None}else{
        let cage=Mesh{positions:ba_blend::curves::surface_control_points(curve).into(),..Mesh::default()};
        let count=cage.positions.len();
        let cage=super::surface_modifier_stack(file,object,cage,&modifiers[..split]).ok()?;
        if cage.positions.len()!=count{return None;}
        Some(cage.positions)
    };
    let mesh=ba_blend::curves::tessellate_surface(curve,render,controls.as_deref())?;
    super::surface_modifier_stack(file,object,mesh,&modifiers[split..]).ok()
}

/// Reserve one evaluated data key per shared cage. Object and mesh ID
/// blocks have distinct global addresses. Use the first user's OB address
/// so the ME entry is still available to users with modifiers.
pub(in crate::blend_bridge) fn prepare(file: &Blend<'_>, objects: &mut [Object]) {
    let render = file.evaluation() == ba_blend::scene::InstanceMode::Render;
    super::boolean::bind_materials(file, objects);
    if render {
        collection_geometry::bind(file, objects);
        super::particle_geometry::bind(file, objects);
    }
    super::nodes_geometry::bind(file, objects);
    let mut bindings = HashMap::new();
    // Shared data with a stack may fall back to the original ME binding.
    // Keep that same cage for every unmodified user in this case.
    let stacked: std::collections::HashSet<_> = objects
        .iter()
        .filter(|o| o.modifiers.iter().any(|m| m.show_render))
        .map(|o| o.data)
        .collect();
    let mut nodes_budget = usize::MAX;
    for o in objects {
        if !render && !matches!(o.ty,ObjectType::Mesh|ObjectType::Surface) {
            continue;
        }
        // Resolve material bindings only for a supported complete generator.
        let mut active = o.modifiers.iter().filter(|m| m.show_render);
        if let Some(m) = active.next()
            && m.kind == "NODES"
            && active.next().is_none()
            && let Some((_, old)) = super::node_curve::evaluate(file, m.old, &mut nodes_budget)
            && !o.material_slots.iter().any(|slot| slot.material == old)
        {
            o.material_slots.push(ba_blend::scene::MaterialSlot {
                index: o.material_slots.len(),
                material: old,
                name: String::new(),
                linked_to_object: true,
            });
        }
        match o.ty {
            ObjectType::Mesh if !stacked.contains(&o.data) => {
                let key = bindings.entry(o.data).or_insert_with(|| {
                    let data = file.get(o.data)?;
                    let corners =
                        usize::try_from(data.int("corners_num").max(data.int("totloop"))).ok()?;
                    let verts =
                        usize::try_from(data.int("verts_num").max(data.int("totvert"))).ok()?;
                    if corners == 0 || verts == 0 || !polygon_caps::has_ngons(data) {
                        return None;
                    }
                    Some(o.old)
                });
                if let Some(address) = key {
                    o.data = *address;
                }
            }
            ObjectType::Surface => {
                o.ty = ObjectType::Mesh;
                if o.modifiers.iter().any(|m|super::modifier_visible(file,m)) {
                    o.data = o.old;
                }
            }
            ObjectType::Font if file.get(o.data).is_some_and(|c|c.ptr("textoncurve")!=0) => {
                o.ty=ObjectType::Mesh;
                o.data=o.old;
            }
            ObjectType::Font
            | ObjectType::Curve
            | ObjectType::Curves
            | ObjectType::Metaball => o.ty = ObjectType::Mesh,
            _ => {}
        }
    }
}

pub(in crate::blend_bridge) fn collect(
    file: &Blend<'_>,
    objects: &[Object],
    out: &mut BTreeMap<u64, Mesh>,
    dir:Option<&std::path::Path>,
) {
    if file.evaluation() == ba_blend::scene::InstanceMode::Render {
        collection_geometry::collect(file, objects, out);
    }
    let mut visited = std::collections::HashSet::new();
    let mut split = Vec::new();
    for o in objects {
        if o.ty != ObjectType::Mesh || !visited.insert(o.data) {
            continue;
        }
        let Some(data) = file.get(o.data) else {
            continue;
        };
        let mesh = match data.ty() {
            "Object" if data.int("type") == 3 => evaluated_surface(file,o)
                .or_else(|| conversion_mesh(file,data.ptr("data"),3,dir)),
            "Object" if data.int("type")==4 => {
                let path=data.follow("data").map_or(0,|cu|cu.ptr("textoncurve"));
                let scale=objects.iter().find(|target|target.old==path).and_then(|target|
                    ba_blend::font::text_path_scale(Some(&o.matrix_world),&target.matrix_world));
                ba_blend::font::tessellate(file,o.old,dir,scale)
            }
            "Object" if data.int("type") == 1 => {
                split.push((o.data, data.ptr("data")));
                continue;
            }
            "Curve" | "MetaBall" => conversion_mesh(file,o.data,i64::from(o.object_type),dir),
            "Curves" => ba_blend::strands::render_proxy(file, o.data),
            _ => continue,
        };
        let Some(mut mesh) = mesh else { continue };
        if mesh.corner_verts.is_empty() {
            continue;
        }
        mesh.old = o.data;
        mesh.name = data.follow("data").unwrap_or(data).id_name().to_owned();
        out.insert(o.data, mesh);
    }
    let split_caps = |(id, old)| {
        let mut mesh = file.mesh(old).ok()?;
        polygon_caps::split(&mut mesh);
        mesh.old = id;
        Some((id, mesh))
    };
    if split.len() > 1 {
        use rayon::prelude::*;
        let split: Vec<_> = split.into_par_iter().filter_map(split_caps).collect();
        out.extend(split);
    } else {
        out.extend(split.into_iter().filter_map(split_caps));
    }
}
