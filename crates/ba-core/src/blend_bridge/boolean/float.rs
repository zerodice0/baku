use super::{Operation, exact::{Output, joined_parts}};
use super::super::mesh_nodes::{Data, Domain, Geo, Storage};
use crate::bmesh::{Face, FloatIntersection, FloatMeshInput, FloatMeshOutput, Mesh, MeshAttrs,
    attrs::{AttrElem, CornerDomainAttr, DomainAttr}};
use anyhow::{Result, ensure};
use glam::{Mat4, Vec3};
use std::borrow::Cow;

pub(super) fn apply(parts: &[(&Geo,Mat4)], op: Operation, eps: f32, modifier: Option<bool>, budget: &mut usize) -> Result<Output> {
    let Some((&(first,transform),others)) = parts.split_first() else {
        return Ok(Output { geo: Geo::default(), intersecting: Vec::new(), face_source: Vec::new() });
    };
    let mut result = Cow::Borrowed(first);
    let mut source: Vec<_> = (0..first.face_count()).collect();
    let mut start = first.face_count();
    let mut previous = transform;
    let action = match op {
        Operation::Intersect => FloatIntersection::Intersect,
        Operation::Union => FloatIntersection::Union,
        Operation::Difference => FloatIntersection::Difference,
    };
    for &(other,transform) in others {
        let end = start + other.face_count();
        if modifier == Some(false) && (result.face_count() == 0 || other.face_count() == 0) {
            match op {
                Operation::Intersect => {
                    result = Cow::Owned(Geo::default());
                    source.clear();
                }
                Operation::Union if result.face_count() == 0 => {
                    result = Cow::Borrowed(other);
                    if transform != Mat4::IDENTITY {
                        for p in &mut result.to_mut().positions { *p = transform.transform_point3(Vec3::from_array(*p)).to_array(); }
                    }
                    source = (start..end).collect();
                }
                _ => (),
            }
        } else {
            let (a,b,side,transforms) = if modifier.is_some() {
                (other,result.as_ref(),0,[(transform,transform.determinant()<0.0),(previous,false)])
            } else {
                let reflected = (previous.determinant()<0.0) != (transform.determinant()<0.0);
                (result.as_ref(),other,1,[(previous,false),(transform,reflected)])
            };
            let joined = joined_parts(&[a,b],budget)?;
            ensure!(joined.face_count() <= u32::MAX as usize,"boolean face index overflow");
            let (mut mesh,selected_points,selected_edges) = to_bmesh(&joined);
            let first_count = a.face_count();
            let mut sides = vec![side;first_count];
            sides.resize(joined.face_count(),1-side);
            let load_corner_layers = |attrs: &mut MeshAttrs, f: usize, span: std::ops::Range<usize>| {
                for (layer,attr) in attrs.corner_attrs.iter_mut().zip(joined.attrs.iter().filter(|attr| attr.domain == Domain::Corner)) {
                    layer.values[f].extend(span.clone().map(|i| elem(&attr.data,i)));
                }
            };
            let columns = mesh.intersect_evaluated_float(
                sides,action,eps,[a.positions.len(),first_count],transforms,modifier.is_some(),
                FloatMeshInput { positions:&joined.positions,offsets:&joined.face_offsets,
                    corner_verts:&joined.corner_verts,corner_edges:&joined.corner_edges,load_corner_layers:&load_corner_layers },
            )?;
            let output_source = mesh.faces.iter().map(|face| {
                let row = face.material as usize;
                if modifier.is_some() {
                    if row < first_count { start+row } else { source[row-first_count] }
                } else if row < first_count { source[row] } else { start+row-first_count }
            }).collect();
            let mut out = from_bmesh(mesh,&joined,columns,&selected_points,&selected_edges)?;
            if modifier.is_some() {
                out.active_uv.clone_from(&first.active_uv);
            }
            result = Cow::Owned(out);
            source = output_source;
        }
        previous = Mat4::IDENTITY;
        start = end;
    }
    let mut geo = result.into_owned();
    if modifier.is_none() {
        // Nodes form their material table once, independently of the pairwise solver.
        let mut slots = Vec::new();
        let mut materials = Vec::new();
        for (index,&(part,_)) in parts.iter().enumerate() {
            let base = index == 0 && matches!(op,Operation::Difference);
            if base && part.materials.is_empty() { slots.push(0); }
            let remap: Vec<_> = part.materials.iter().map(|&m| {
                if !base && m == 0 { return -1; }
                if let Some(i) = slots.iter().position(|&id| id == m) { i as i32 }
                else { slots.push(m); slots.len() as i32 - 1 }
            }).collect();
            let values = part.attr("material_index").and_then(|a| match &a.data {
                Data::Int(v) => Some(v.as_slice()), _ => None,
            }).unwrap_or_default();
            materials.extend((0..part.face_count()).map(|i| {
                let slot = values.get(i).copied().unwrap_or(0);
                if base { slot } else { remap.get(slot as usize).copied().filter(|&i| i >= 0).unwrap_or(slot) }
            }));
        }
        geo.materials = slots;
        if geo.materials.len() > 1 {
            geo.set_attr("material_index",Domain::Face,Data::Int(source.iter().map(|&i| materials[i]).collect()),Storage::Array);
        } else { geo.attrs.retain(|a| a.name != "material_index"); }
    }
    Ok(Output { intersecting: Vec::new(), face_source: source, geo })
}

fn elem(data: &Data, i: usize) -> AttrElem {
    match data {
        Data::Bool(v) => AttrElem::Bool(v[i]),
        Data::Int(v) => AttrElem::Int(v[i]),
        Data::Float(v) => AttrElem::Float(v[i]),
        Data::Vector(v) => AttrElem::Float3(v[i]),
        Data::Matrix(v) => AttrElem::Float4x4(v[i].to_cols_array()),
    }
}

fn to_bmesh(input: &Geo) -> (Mesh, Vec<bool>, Vec<bool>) {
    let mut mesh = Mesh {
        positions: input.positions.iter().copied().map(Vec3::from_array).collect(),
        edges: input.edges.iter().map(|e| e.map(|v| v as usize)).collect(),
        // Untouched polygons remain in the source columns; cut faces load their
        // loops and attributes on demand.
        faces: (0..input.face_count()).map(|f| Face { corners:Vec::new(),material:f as u32,smooth:false }).collect(),
        ..Mesh::default()
    };
    mesh.attrs.vertex_group_names.clone_from(&input.groups);
    mesh.attrs.vertex_weights.clone_from(&input.weights);
    let flags = |name| input.attr(name).and_then(|a| match &a.data {
        Data::Bool(values) => Some(values.as_slice()),
        _ => None,
    }).unwrap_or_default();
    let flag = |flags: &[bool],i| flags.get(i).copied().unwrap_or(false);
    let mut selected_points = flags(".select_vert").to_vec();
    let mut selected_edges = flags(".select_edge").to_vec();
    let selected_faces = flags(".select_poly");
    let hidden_points = flags(".hide_vert");
    let hidden_edges = flags(".hide_edge");
    let hidden_faces = flags(".hide_poly");
    if selected_edges.contains(&true) || selected_faces.contains(&true) {
        selected_points.resize(input.positions.len(),false);
    }
    if selected_faces.contains(&true) {
        selected_edges.resize(input.edges.len(),false);
        for (f,&on) in selected_faces.iter().enumerate() {
            if on && !flag(hidden_faces,f) {
                for i in input.face(f) {
                    selected_points[input.corner_verts[i] as usize] = true;
                    selected_edges[input.corner_edges[i] as usize] = true;
                }
            }
        }
    }
    for (i,on) in selected_edges.iter_mut().enumerate() {
        *on &= !flag(hidden_edges,i);
        if *on {
            for v in input.edges[i] { selected_points[v as usize] = true; }
        }
    }
    for (i,on) in selected_points.iter_mut().enumerate() { *on &= !flag(hidden_points,i); }
    for attr in &input.attrs {
        if matches!(attr.name.as_str(),".select_vert"|".select_edge"|".hide_vert") { continue; }
        match attr.domain {
            Domain::Point => mesh.attrs.point_attrs.push(DomainAttr { name: attr.name.clone(), data_type: 0,
                values: (0..attr.data.len()).map(|i| elem(&attr.data,i)).collect() }),
            Domain::Face | Domain::Edge => (),
            Domain::Corner => mesh.attrs.corner_attrs.push(CornerDomainAttr {
                name: attr.name.clone(), data_type: 0, default: elem(&Data::zeros(attr.data.kind(),1),0),
                values: vec![Vec::new();input.face_count()],
            }),
        }
    }
    (mesh,selected_points,selected_edges)
}

fn gather_edges(values: &Data, sources: &[u32]) -> Data {
    macro_rules! gather {
        ($kind:ident,$column:expr,$zero:expr) => {
            Data::$kind(sources.iter().map(|&s| $column.get(s as usize).copied().unwrap_or($zero)).collect())
        };
    }
    match values {
        Data::Bool(v) => gather!(Bool,v,false),
        Data::Int(v) => gather!(Int,v,0),
        Data::Float(v) => gather!(Float,v,0.0),
        Data::Vector(v) => gather!(Vector,v,[0.0;3]),
        Data::Matrix(v) => gather!(Matrix,v,Mat4::ZERO),
    }
}

fn source_corners(joined: &Geo, face: usize, reversed: bool) -> impl Iterator<Item=usize> {
    let span = joined.face(face);
    let (start,end) = (span.start,span.end);
    span.map(move |i| if reversed && i != start { end-(i-start) } else { i })
}

fn from_bmesh(mesh: Mesh, joined: &Geo, columns: FloatMeshOutput, selected_points: &[bool], selected_edges: &[bool]) -> Result<Geo> {
    let FloatMeshOutput { corner_edges,edge_source,vertex_remap,reversed } = columns;
    let mut geo = Geo {
        positions: mesh.positions.into_iter().map(|p| p.to_array()).collect(),
        edges: mesh.edges.into_iter().map(|e| e.map(|v| v as i32)).collect(),
        corner_verts: Vec::with_capacity(corner_edges.len()).into(),
        corner_edges: corner_edges.into(),
        face_offsets: Vec::with_capacity(mesh.faces.len()+1).into(),
        weights: mesh.attrs.vertex_weights,
        groups: mesh.attrs.vertex_group_names,
        complete: joined.complete,
        active_uv: joined.active_uv.clone(),
        materials: joined.materials.clone(),
        custom_normals: joined.custom_normals,
        unmodeled: joined.unmodeled.clone(),
        ..Geo::default()
    };
    if !mesh.faces.is_empty() { geo.face_offsets.push(0); }
    for face in &mesh.faces {
        if face.corners.is_empty() {
            let f = face.material as usize;
            geo.corner_verts.extend(source_corners(joined,f,reversed[f]).map(|c| {
                let v = joined.corner_verts[c];
                vertex_remap.as_ref().map_or(v,|map| map[v as usize] as i32)
            }));
        } else {
            geo.corner_verts.extend(face.corners.iter().map(|c| c.vertex as i32));
        }
        geo.face_offsets.push(geo.corner_verts.len() as i32);
    }
    if !selected_edges.is_empty() || joined.attr(".select_edge").is_some() {
        let flags = edge_source.iter().map(|&s| selected_edges.get(s as usize).copied().unwrap_or(false)).collect();
        geo.set_attr(".select_edge",Domain::Edge,Data::Bool(flags),Storage::Array);
    }
    let hidden = joined.attr(".hide_vert").and_then(|a| match &a.data {
        Data::Bool(v) => Some(v.as_slice()), _ => None,
    });
    for (name,flags) in [(".select_vert", Some(selected_points)),(".hide_vert", hidden)] {
        let Some(flags) = flags else { continue; };
        if flags.is_empty() && joined.attr(name).is_none() { continue; }
        let mut kept = vec![false;geo.positions.len()];
        if let Some(map) = &vertex_remap {
            for (v,&flag) in flags.iter().enumerate() {
                if flag && map[v] != usize::MAX { kept[map[v]] = true; }
            }
        } else {
            kept[..flags.len()].copy_from_slice(flags);
        }
        geo.set_attr(name,Domain::Point,Data::Bool(kept),Storage::Array);
    }
    for attr in &joined.attrs {
        if matches!(attr.name.as_str(),".select_vert"|".select_edge"|".hide_vert") { continue; }
        if attr.domain == Domain::Edge {
            geo.set_attr(&attr.name,Domain::Edge,gather_edges(&attr.data,&edge_source),Storage::Array);
            continue;
        }
        let count = geo.domain_size(attr.domain);
        let mut data = Data::zeros(attr.data.kind(), count);
        let mut copy = |i: usize, elem| match (&mut data, elem) {
            (Data::Bool(out), AttrElem::Bool(v)) => out[i] = v,
            (Data::Int(out), AttrElem::Int(v)) => out[i] = v,
            (Data::Float(out), AttrElem::Float(v)) => out[i] = v,
            (Data::Vector(out), AttrElem::Float3(v)) => out[i] = v,
            (Data::Matrix(out), AttrElem::Float4x4(v)) => out[i] = Mat4::from_cols_array(&v),
            _ => unreachable!("Boolean attribute changed type"),
        };
        match attr.domain {
            Domain::Point => if let Some(a) = mesh.attrs.point_attrs.iter().find(|a| a.name == attr.name) {
                a.values.iter().copied().enumerate().for_each(|(i, v)| copy(i, v));
            },
            Domain::Face => {
                let hidden = joined.attr(".hide_poly").and_then(|a| match &a.data {
                    Data::Bool(v) => Some(v.as_slice()), _ => None,
                }).unwrap_or_default();
                for (i,face) in mesh.faces.iter().enumerate() {
                    let f = face.material as usize;
                    let value = if attr.name == ".select_poly" && hidden.get(f) == Some(&true) { AttrElem::Bool(false) }
                        else { elem(&attr.data,f) };
                    copy(i,value);
                }
            }
            Domain::Edge => unreachable!(),
            Domain::Corner => if let Some(a) = mesh.attrs.corner_attrs.iter().find(|a| a.name == attr.name) {
                let mut write = 0;
                for (i,face) in mesh.faces.iter().enumerate() {
                    if face.corners.is_empty() {
                        let f = face.material as usize;
                        for c in source_corners(joined,f,reversed[f]) {
                            copy(write,elem(&attr.data,c));
                            write += 1;
                        }
                    } else {
                        for &v in &a.values[i] { copy(write,v); write += 1; }
                    }
                }
            },
        }
        geo.set_attr(&attr.name, attr.domain, data, Storage::Array);
    }
    geo.check()?;
    Ok(geo)
}
