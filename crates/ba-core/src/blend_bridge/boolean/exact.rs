use super::Operation;
use super::super::{charge, mesh_nodes::{Data, Domain, Geo, Storage, mix_matrices}};
use crate::blend_bridge::{exact_geometry::interpolation_axes, interp_weights_poly};
use crate::bmesh::{ExactBoolean, ExactOverlapCache, FloatIntersection};
use anyhow::{Result, ensure};
use glam::{Mat4, Vec3};
use rustc_hash::FxHashMap;
use std::borrow::Cow;

#[derive(Clone, Copy, Default)]
pub(in crate::blend_bridge) struct Options {
    pub use_self: bool,
    pub hole_tolerant: bool,
}

fn encoded_normals(geo: &Geo) -> bool {
    geo.attr("custom_normal").is_some_and(|a| matches!(a.data,Data::Int(_)))
}

fn decode_normals(geo: &mut Geo) -> Result<()> {
    use ba_blend::mesh::{CustomNormals,MeshDomain};
    if encoded_normals(geo) {
        let mut mesh = geo.to_mesh(&geo.materials,&geo.materials)?;
        mesh.decode_corner_normals()?;
        if let Some(CustomNormals::Float(MeshDomain::Corner,values)) = mesh.custom_normals {
            geo.set_attr("custom_normal",Domain::Corner,Data::Vector(values),Storage::Array);
        }
    }
    Ok(())
}

pub(in crate::blend_bridge) fn clean_transform(matrix: Mat4) -> Mat4 {
    let clean = |x: f32| {
        if x.abs() <= 1e-6 { 0.0 }
        else if (x-1.0).abs() <= 1e-6 { 1.0 }
        else if (x+1.0).abs() <= 1e-6 { -1.0 }
        else { x }
    };
    Mat4::from_cols_array(&matrix.to_cols_array().map(clean))
}

pub(in crate::blend_bridge) fn transformed(geo: &mut Geo, matrix: Mat4, reflected: bool) -> Result<()> {
    if matrix == Mat4::IDENTITY && !reflected { return Ok(()); }
    decode_normals(geo)?;
    if matrix != Mat4::IDENTITY {
        for p in &mut geo.positions {
            *p = matrix.transform_point3(Vec3::from_array(clean_position(*p))).to_array();
        }
    }
    let reverse = |row: &mut [_], offsets: &[i32]| {
        for pair in offsets.windows(2) { row[pair[0] as usize..pair[1] as usize].reverse(); }
    };
    if reflected {
        reverse(&mut geo.corner_verts, &geo.face_offsets);
        reverse(&mut geo.corner_edges, &geo.face_offsets);
        for pair in geo.face_offsets.windows(2) {
            geo.corner_edges[pair[0] as usize..pair[1] as usize].rotate_left(1);
        }
    }
    let normal_matrix = (matrix != Mat4::IDENTITY && geo.attr("custom_normal").is_some())
        .then(|| matrix.inverse().transpose());
    for attr in &mut geo.attrs {
        if let Some(normal_matrix) = normal_matrix
            && attr.name == "custom_normal" && let Data::Vector(values) = &mut attr.data
        {
            for v in values {
                *v = normal_matrix.transform_vector3(Vec3::from_array(*v)).normalize_or_zero().to_array();
            }
        }
        if reflected && attr.domain == Domain::Corner {
            for pair in geo.face_offsets.windows(2) {
                let range = pair[0] as usize..pair[1] as usize;
                match &mut attr.data {
                    Data::Bool(v) => v[range].reverse(),
                    Data::Int(v) => v[range].reverse(),
                    Data::Float(v) => v[range].reverse(),
                    Data::Vector(v) => v[range].reverse(),
                    Data::Matrix(v) => v[range].reverse(),
                }
            }
        }
    }
    Ok(())
}

fn clean_position(p: [f32;3]) -> [f32;3] {
    p.map(|x| if x.is_finite() {x} else {0.0})
}

pub(in crate::blend_bridge) struct Output {
    pub geo: Geo,
    pub intersecting: Vec<bool>,
    pub face_source: Vec<usize>,
}

struct CornerSamples {
    weights: Vec<f32>,
    samples: Vec<Sample>,
}

struct Sample {
    source: usize,
    start: usize,
    end: usize,
    flipped: bool,
}

impl CornerSamples {
    fn new(joined: &Geo, result: &Geo, owners: &[(usize,bool)], vertex_sources: &[Option<usize>], manifold: bool) -> Self {
        let mut this = Self { weights: Vec::new(), samples: Vec::with_capacity(result.corner_verts.len()) };
        let mut poly = Vec::new();
        let normals = joined.face_normals();
        for (f,&(owner,flipped)) in owners.iter().enumerate() {
            let orig = joined.face(owner);
            let span = result.face(f);
            let verts = &joined.corner_verts[orig.clone()];
            let out = &result.corner_verts[span];
            let first = vertex_sources[out[0] as usize];
            let align = (verts.len() == out.len()).then(|| verts.iter().position(|&v| Some(v as usize) == first)).flatten();
            let axes = interpolation_axes(Vec3::from_array(normals[owner]));
            let project = |p| axes.map(|axis| axis.dot(Vec3::from_array(p)));
            poly.clear();
            for (i,&v) in out.iter().enumerate() {
                let start = this.weights.len();
                let direct = if manifold {
                    vertex_sources[v as usize].and_then(|source| verts.iter()
                        .position(|&v| v as usize == source)).map(|c| orig.start+c)
                } else {
                    align.and_then(|start| {
                        let c = (i+start)%out.len();
                        let next = (i+1)%out.len();
                        (vertex_sources[v as usize] == Some(verts[c] as usize)
                            && vertex_sources[out[next] as usize] == Some(verts[(c+1)%out.len()] as usize)).then_some(orig.start+c)
                    })
                };
                let sample = if let Some(source) = direct {
                    Sample {source,start,end:start,flipped:false}
                } else {
                    if poly.is_empty() { poly.extend(verts.iter().map(|&v| project(joined.positions[v as usize]))); }
                    this.weights.extend(interp_weights_poly(&poly,project(result.positions[v as usize])));
                    Sample {source:orig.start,start,end:this.weights.len(),flipped}
                };
                this.samples.push(sample);
            }
        }
        this
    }

    fn interpolate(&self, data: &Data, normal: bool) -> Data {
        fn mix<T: Copy>(samples: &CornerSamples, src: &[T], blend: impl Fn(&[T], &[f32], bool) -> T) -> Vec<T> {
            samples.samples.iter().map(|s| {
                if s.start == s.end { return src[s.source]; }
                let w = &samples.weights[s.start..s.end];
                blend(&src[s.source..s.source+w.len()], w, s.flipped)
            }).collect()
        }
        match data {
            Data::Bool(v) => Data::Bool(mix(self,v,|values,w,_| {
                values.iter().zip(w).filter_map(|(&v,&w)| v.then_some(w)).sum::<f32>() >= 0.5
            })),
            // INT16_2D corner fan normals are two signed components, not
            // one signed integer. Blender interpolates them before decoding
            // the fan on the result mesh.
            Data::Int(v) if normal => Data::Int(mix(self,v,|values,w,_| {
                let (mut a,mut b,mut total) = (0.0f32,0.0f32,0.0f32);
                for (&v,&w) in values.iter().zip(w) {
                    a += f32::from(v as i16)*w;
                    b += f32::from((v>>16) as i16)*w;
                    total += w;
                }
                let inv = if total==0.0 {0.0} else {total.recip()};
                i32::from((a*inv).round() as i16 as u16) |
                    (i32::from((b*inv).round() as i16 as u16)<<16)
            })),
            Data::Int(v) => Data::Int(mix(self,v,|values,w,_| {
                values.iter().zip(w).map(|(&v,&w)| f64::from(v)*f64::from(w)).sum::<f64>().round() as i32
            })),
            Data::Float(v) => Data::Float(mix(self,v,|values,w,_| {
                values.iter().zip(w).map(|(&v,&w)| v*w).sum()
            })),
            Data::Vector(v) => Data::Vector(mix(self,v,|values,w,flipped| {
                let v: Vec3 = values.iter().zip(w).map(|(&v,&w)| Vec3::from_array(v)*w).sum();
                (if normal && flipped {-v} else {v}).to_array()
            })),
            Data::Matrix(v) => Data::Matrix(mix(self,v,|values,w,_| mix_matrices(values.iter().copied().zip(w.iter().copied())))),
        }
    }
}

pub(super) fn joined_parts<'a>(parts: &[&'a Geo], budget: &mut usize) -> Result<Cow<'a,Geo>> {
    join_parts(parts,budget,true)
}

fn join_parts<'a>(parts: &[&'a Geo], budget: &mut usize, free_normals: bool) -> Result<Cow<'a,Geo>> {
    if let [part] = parts {
        if !free_normals || !encoded_normals(part) { return Ok(Cow::Borrowed(*part)); }
        let mut geo = (*part).clone();
        decode_normals(&mut geo)?;
        return Ok(Cow::Owned(geo));
    }
    let priority = |domain| match domain {
        Domain::Face=>0, Domain::Edge=>1, Domain::Point=>2, Domain::Corner=>3,
    };
    let mut domains = FxHashMap::default();
    for attr in parts.iter().flat_map(|g| &g.attrs) {
        domains.entry(attr.name.as_str()).and_modify(|domain| {
            if priority(attr.domain)>priority(*domain) {*domain=attr.domain;}
        }).or_insert(attr.domain);
    }
    let mut prepared = Vec::with_capacity(parts.len());
    for &part in parts {
        if !(free_normals && encoded_normals(part)) && part.attrs.iter().all(|a| a.domain==domains[a.name.as_str()]) {
            prepared.push(Cow::Borrowed(part));
            continue;
        }
        let mut geo = part.clone();
        if free_normals { decode_normals(&mut geo)?; }
        for attr in &mut geo.attrs {
            let domain = domains[attr.name.as_str()];
            if attr.domain!=domain {
                attr.data = part.adapt(&attr.data,attr.domain,domain)?;
                attr.domain = domain;
            }
        }
        prepared.push(Cow::Owned(geo));
    }
    let refs: Vec<_> = prepared.iter().map(|p| p.as_ref()).collect();
    let mut joined = Geo::join(&refs,budget)?;
    for attr in &mut joined.attrs {
        if attr.name != "material_index" && refs.iter().filter(|p| !p.positions.is_empty()).all(|p| {
            p.attr(&attr.name).is_none_or(|src| src.storage == Storage::Single && src.data.kind() == attr.data.kind())
        }) && attr.data.is_uniform() {
            attr.storage = Storage::Single;
        }
    }
    Ok(Cow::Owned(joined))
}

pub(in crate::blend_bridge) fn apply(
    parts: &[&Geo],
    op: Operation,
    options: Options,
    budget: &mut usize,
    cache: Option<&ExactOverlapCache>,
) -> Result<Output> {
    if parts.is_empty() {
        return Ok(Output { geo: Geo::default(), intersecting: Vec::new(), face_source: Vec::new() });
    }
    let mut perf = crate::blend_bridge::exact_geometry::BooleanTrace::start();
    let free_normals = parts.iter().any(|p| {
        p.attr("custom_normal").is_some_and(|a| matches!(a.data,Data::Vector(_)))
    });
    let joined = join_parts(parts,budget,free_normals)?;
    joined.check()?;
    charge(budget,joined.positions.len().saturating_add(joined.corner_verts.len()))?;
    let mut vertex_starts = Vec::with_capacity(parts.len()+1);
    vertex_starts.push(0);
    let mut shapes = Vec::with_capacity(joined.face_count());
    for (i, part) in parts.iter().enumerate() {
        vertex_starts.push(vertex_starts.last().copied().unwrap()+part.positions.len());
        shapes.extend(std::iter::repeat_n(i,part.face_count()));
    }
    let action = match op {
        Operation::Intersect => FloatIntersection::Intersect,
        Operation::Union => FloatIntersection::Union,
        Operation::Difference => FloatIntersection::Difference,
    };
    perf.phase("exact join");
    let solved = ExactBoolean::solve_faces(
        joined.positions.iter().copied().map(clean_position).map(Vec3::from_array),
        shapes,&vertex_starts,action,options.use_self,options.hole_tolerant,cache,
        |f,corners,sides| {
            let range = joined.face(f);
            corners.extend(joined.corner_verts[range.clone()].iter().map(|&v| v as usize));
            sides.extend(joined.corner_edges[range].iter().map(|&e| e as usize));
        })?;
    perf.phase("exact kernel");
    let ExactBoolean { positions, face_offsets, corner_verts, face_sources, vertex_sources, corner_sources, cut_corners } = solved;
    let mut geo = Geo {
        positions,
        ..Geo::default()
    };
    let corners = corner_verts.len();
    charge(budget,geo.positions.len().saturating_add(corners))?;
    ensure!(geo.positions.len()<=i32::MAX as usize && corners<=i32::MAX as usize,"boolean result index overflow");
    if !face_sources.is_empty() { geo.face_offsets.push(0); }
    geo.corner_verts = Vec::with_capacity(corners).into();
    geo.corner_edges.resize(corners,0);
    // The first edge inserted for a face is the last-to-first one. Large
    // meshes use the same endpoint partition as the mesh edge calculator.
    let nmap = if face_sources.len()<1000 {1} else {8};
    let mut edges = super::OutputEdges::<(Option<usize>,bool)>::new(geo.positions.len(),nmap);
    for span in face_offsets.windows(2) {
        let (start,end) = (span[0],span[1]);
        let mut prev = end-1;
        for i in start..end {
            let [a,b] = [corner_verts[prev],corner_verts[i]];
            let (edge,(owner,tag)) = edges.edge(a as i32,b as i32);
            let source = corner_sources[prev];
            if source < joined.edges.len() { *owner = Some(source); }
            *tag |= cut_corners[prev];
            geo.corner_edges[prev] = edge;
            geo.corner_verts.push(b as i32);
            prev = i;
        }
        geo.face_offsets.push(end as i32);
    }
    drop(corner_sources);
    drop(cut_corners);
    let edge_count = edges.groups.iter().map(Vec::len).sum();
    let mut intersecting = Vec::with_capacity(edge_count);
    let edge_attrs = joined.attrs.iter().any(|a| a.domain==Domain::Edge && needs_gather(a));
    let mut edge_sources = Vec::with_capacity(if edge_attrs {edge_count} else {0});
    let mut output_edges = Vec::new();
    let group_starts = edges.finish(&mut output_edges, |(owner,tag)| {
        intersecting.push(tag);
        if edge_attrs { edge_sources.push(owner); }
    });
    geo.edges = output_edges.into();
    if nmap!=1 {
        for w in face_offsets.windows(2) {
            let mut prev = w[1]-1;
            for i in w[0]..w[1] {
                let group = corner_verts[prev].min(corner_verts[i])&(nmap-1);
                geo.corner_edges[prev] += group_starts[group];
                prev = i;
            }
        }
    }
    // Blender's arena stores a mesh-local original vertex index, while the
    // point gather reads the joined stream. Generated vertices have no row.
    let vertex_attributes = if !joined.weights.is_empty() || joined.attrs.iter().any(|a| {
        matches!(a.domain,Domain::Point|Domain::Corner) && needs_gather(a)
    }) {
        vertex_sources.into_iter().map(|v| v.map(|i| {
            let operand = vertex_starts.partition_point(|&start| start<=i)-1;
            i-vertex_starts[operand]
        })).collect::<Vec<_>>()
    } else { Vec::new() };
    perf.phase("exact mesh edges");
    transfer_attributes(&joined, &mut geo, &face_sources, &vertex_attributes, &edge_sources, false)?;
    perf.phase("exact attributes");
    Ok(Output {geo,intersecting,face_source: face_sources.into_iter().map(|(f,_)| f).collect()})
}

pub(super) fn needs_gather(attr: &super::super::mesh_nodes::Attr) -> bool {
    attr.storage != Storage::Single || attr.data.len() == 0
}

pub(super) fn transfer_attributes(
    joined: &Geo,
    geo: &mut Geo,
    face_sources: &[(usize, bool)],
    vertex_sources: &[Option<usize>],
    edge_sources: &[Option<usize>],
    manifold: bool,
) -> Result<()> {
    geo.complete = joined.complete;
    geo.active_uv.clone_from(&joined.active_uv);
    geo.groups.clone_from(&joined.groups);
    geo.materials.clone_from(&joined.materials);
    geo.unmodeled.clone_from(&joined.unmodeled);
    geo.custom_normals = joined.custom_normals;
    if !joined.weights.is_empty() {
        geo.weights = vertex_sources.iter().map(|v| v.map_or_else(Vec::new,|v| joined.weights[v].clone())).collect();
    }
    let mut face_source = None;
    let mut samples = None;
    for attr in &joined.attrs {
        if !needs_gather(attr) {
            let n = geo.domain_size(attr.domain);
            let data = match &attr.data {
                Data::Bool(v)=>Data::Bool(vec![v[0];n]),
                Data::Int(v)=>Data::Int(vec![v[0];n]),
                Data::Float(v)=>Data::Float(vec![v[0];n]),
                Data::Vector(v)=>Data::Vector(vec![v[0];n]),
                Data::Matrix(v)=>Data::Matrix(vec![v[0];n]),
            };
            geo.set_attr(&attr.name,attr.domain,data,Storage::Single);
            continue;
        }
        let data = match attr.domain {
            Domain::Point => {
                let mut data = Data::zeros(attr.data.kind(),vertex_sources.len());
                data.fill_from(&attr.data,vertex_sources);
                data
            }
            Domain::Edge => {
                let mut data = Data::zeros(attr.data.kind(),edge_sources.len());
                data.fill_from(&attr.data,edge_sources);
                data
            }
            Domain::Face => attr.data.gather(face_source.get_or_insert_with(|| {
                face_sources.iter().map(|&(f,_)| f).collect::<Vec<_>>()
            })),
            Domain::Corner => samples.get_or_insert_with(|| CornerSamples::new(joined,geo,face_sources,vertex_sources,manifold))
                .interpolate(&attr.data,attr.name=="custom_normal"),
        };
        geo.set_attr(&attr.name,attr.domain,data,Storage::Array);
    }
    geo.check()
}
