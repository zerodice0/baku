use super::{Op, Rna, Targets, choice, object_author::{require_active, text}};
use ba_core::dom::{Handle, NativeEngine, ShimError, MeshAttributeDomain as Domain, MeshAttributeInfo, MeshAttributeType as Type, MeshAttributeValues as Values};
use serde_json::{Map, Value};

const COLOR_TYPES: &[&str] = &["FLOAT_COLOR", "BYTE_COLOR"];
const COLOR_DOMAINS: &[&str] = &["POINT", "CORNER"];
const KNOWN_TYPES: &[&str] = &["FLOAT", "INT", "BOOLEAN", "FLOAT_VECTOR", "FLOAT_COLOR", "QUATERNION", "FLOAT4X4", "STRING", "INT8", "INT16_2D", "INT32_2D", "FLOAT2", "FLOAT4", "BYTE_COLOR"];

pub(super) const OPS: &[Op] = &[
    Op { id: "geometry.attribute_add", keys: &["name", "domain", "data_type"], poll: mesh, run: |e, a, t, _| add(e, a, t, false) },
    Op { id: "geometry.attribute_convert", keys: &["mode", "domain", "data_type"], poll: convertible, run: |e, a, t, _| convert_attribute(e, a, t) },
    Op { id: "geometry.attribute_remove", keys: &[], poll: has_attribute, run: |e, _, t, _| {
        let mesh = data(e, t)?;
        let Some(attr) = active_attribute(e, mesh)? else { return Ok("CANCELLED"); };
        e.remove_active_mesh_attribute(mesh, &attr.name)?;
        Ok("FINISHED")
    } },
    Op { id: "geometry.color_attribute_render_set", keys: &["name"], poll: mesh, run: |e, a, t, _| {
        let mesh = data(e, t)?;
        let name = text(a, "name", "")?;
        if !e.mesh_attributes(mesh)?.iter().any(|attr| attr.name == name && COLOR_TYPES.contains(&attr.data_type) && COLOR_DOMAINS.contains(&attr.domain)) {
            return Ok("CANCELLED");
        }
        e.set_str(mesh, "default_color_attribute", name)?;
        Ok("FINISHED")
    } },
    Op { id: "geometry.color_attribute_add", keys: &["name", "domain", "data_type", "color"], poll: mesh, run: |e, a, t, _| add(e, a, t, true) },
    Op { id: "geometry.color_attribute_convert", keys: &["domain", "data_type"], poll: has_color, run: |e, a, t, _| convert(e, a, t) },
    Op { id: "geometry.color_attribute_duplicate", keys: &[], poll: has_color, run: |e, _, t, _| duplicate(e, t) },
    Op { id: "geometry.color_attribute_remove", keys: &[], poll: has_color, run: |e, _, t, _| {
        let mesh = data(e, t)?;
        let Some(attr) = active_color(e, mesh)? else { return Ok("CANCELLED"); };
        e.mesh_attribute_remove(mesh, &attr.name)?;
        Ok("FINISHED")
    } },
];

fn mesh(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.active(e).is_some_and(|ob| e.value(ob).is_ok_and(|v| {
        v.int("type") == 1 && v.ptr("id.lib") == 0 && v.follow("data").is_some_and(|d| d.ptr("id.lib") == 0)
    }))
}

fn data(e: &NativeEngine, t: &Targets) -> Rna<Handle> {
    e.ptr(require_active(e, t)?, "data")?.ok_or_else(|| ShimError::missing("mesh data"))
}

fn active_attribute(e: &NativeEngine, mesh: Handle) -> Rna<Option<MeshAttributeInfo>> {
    let index = e.value(mesh)?.int("attributes_active_index");
    if index < 0 { return Ok(None); }
    Ok(e.mesh_attributes(mesh)?.into_iter().nth(index as usize))
}

fn has_attribute(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    mode == "OBJECT" && mesh(e, t, mode)
        && data(e, t).and_then(|h| active_attribute(e, h)).is_ok_and(|attr| attr.is_some())
}

/// `geometry_attribute_convert_poll`: an active attribute on a mesh outside edit mode.
fn convertible(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    mode != "EDIT" && mesh(e, t, mode)
        && data(e, t).and_then(|h| active_attribute(e, h)).is_ok_and(|attr| attr.is_some())
}

fn has_color(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    mesh(e, t, mode) && data(e, t).and_then(|h| active_color(e, h)).is_ok_and(|v| v.is_some())
}

fn active_color(e: &NativeEngine, mesh: Handle) -> Rna<Option<MeshAttributeInfo>> {
    let value = e.value(mesh)?;
    let name = value.string("active_color_attribute");
    Ok(e.mesh_attributes(mesh)?.into_iter().find(|a| {
        (name.is_empty() || a.name == name) && COLOR_TYPES.contains(&a.data_type) && COLOR_DOMAINS.contains(&a.domain)
    }))
}

fn unique(name: &str, attrs: &[MeshAttributeInfo]) -> Rna<String> {
    if name.contains('\0') { return Err(ShimError::value("attribute name contains NUL")); }
    let names: std::collections::HashSet<_> = attrs.iter().map(|a| a.name.as_str()).collect();
    let name = &name[..name.floor_char_boundary(63)];
    if !names.contains(name) { return Ok(name.to_owned()); }
    let (base, min) = name.rsplit_once('.').and_then(|(base, suffix)| suffix.parse::<usize>().ok().map(|n| (base, n + 1))).unwrap_or((name, 1));
    for i in min.. {
        let suffix = format!(".{i:03}");
        let base = &base[..base.floor_char_boundary(63 - suffix.len())];
        let candidate = format!("{base}{suffix}");
        if !names.contains(candidate.as_str()) { return Ok(candidate); }
    }
    unreachable!("finitely many attributes")
}

fn domain_and_type<'a>(a: &'a Map<String, Value>, color: bool) -> Rna<(Domain, &'a str)> {
    let domains = if color { COLOR_DOMAINS } else { &["POINT", "EDGE", "FACE", "CORNER"] };
    let domain = choice(a, "domain", "POINT", domains)?;
    let data_type = choice(a, "data_type", if color { "FLOAT_COLOR" } else { "FLOAT" }, if color { COLOR_TYPES } else { KNOWN_TYPES })?;
    Ok((Domain::from_name(domain).expect("validated mesh domain"), data_type))
}

fn types(a: &Map<String, Value>, color: bool) -> Rna<(Domain, Type)> {
    let (domain, data_type) = domain_and_type(a, color)?;
    Ok((domain, Type::from_name(data_type).expect("validated color type")))
}

fn add(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets, color: bool) -> Rna<&'static str> {
    let mesh = data(e, t)?;
    let (domain, data_type) = domain_and_type(a, color)?;
    let requested = text(a, "name", "Attribute")?;
    let attributes = e.mesh_attributes(mesh)?;
    let name = unique(if requested.is_empty() { "Attribute" } else { requested }, &attributes)?;
    let Some(kind) = Type::from_name(data_type) else {
        e.mesh_attribute_add_raw(mesh, &name, domain, data_type)?;
        e.set_mesh_active_attribute(mesh, &name)?;
        return Ok("FINISHED");
    };
    let count = e.mesh_attribute_domain_count(mesh, domain)?;
    if matches!(kind, Type::Int | Type::Bool | Type::Int8 | Type::Int16_2D | Type::Int32_2D) {
        e.mesh_attribute_set(mesh, &name, domain, kind, Values::Ints(&vec![0; count * kind.width()]))?;
    } else if matches!(kind, Type::FloatColor | Type::ByteColor) {
        let rgba = if color {
            if let Some(value) = a.get("color") {
                let rgba = value.as_array().filter(|v| v.len() == 4).ok_or_else(|| ShimError::value("'color' expects four numbers"))?;
                let mut out = [0.0; 4];
                for (slot, value) in out.iter_mut().zip(rgba) {
                    let value = value.as_f64().filter(|v| v.is_finite()).ok_or_else(|| ShimError::value("'color' expects four finite numbers"))?;
                    *slot = value.clamp(0.0, 3.402823466e38) as f32;
                }
                out
            } else { [0.0, 0.0, 0.0, 1.0] }
        } else { [1.0; 4] };
        e.mesh_attribute_set(mesh, &name, domain, kind, Values::Floats(vec![rgba; count].as_flattened()))?;
    } else if kind == Type::Quaternion {
        e.mesh_attribute_set(mesh, &name, domain, kind, Values::Floats(vec![[1.0, 0.0, 0.0, 0.0]; count].as_flattened()))?;
    } else {
        e.mesh_attribute_set(mesh, &name, domain, kind, Values::Floats(&vec![0.0; count * kind.width()]))?;
    }
    if color { e.set_str(mesh, "active_color_attribute", &name)?; }
    else { e.set_mesh_active_attribute(mesh, &name)?; }
    Ok("FINISHED")
}

fn duplicate(e: &mut NativeEngine, t: &Targets) -> Rna<&'static str> {
    let mesh = data(e, t)?;
    let Some(attr) = active_color(e, mesh)? else { return Ok("CANCELLED"); };
    let name = unique(&attr.name, &e.mesh_attributes(mesh)?)?;
    let kind = Type::from_name(attr.data_type).unwrap();
    let domain = Domain::from_name(attr.domain).unwrap();
    let floats = e.foreach_get_floats(mesh, "color_attributes", &attr.name, 4)?;
    e.mesh_attribute_set(mesh, &name, domain, kind, Values::Floats(&floats))?;
    e.set_str(mesh, "active_color_attribute", &name)?;
    Ok("FINISHED")
}

fn convert_attribute(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets) -> Rna<&'static str> {
    let mesh = data(e, t)?;
    let Some(attr) = active_attribute(e, mesh)? else { return Ok("CANCELLED"); };
    let mode = choice(a, "mode", "GENERIC", &["GENERIC", "VERTEX_GROUP"])?;
    let (mut domain, requested) = domain_and_type(a,false)?;
    if mode=="VERTEX_GROUP" {domain=Domain::Point;}
    if mode=="GENERIC" && requested=="STRING" {
        return Err(super::mesh_edit::report_error("Cannot convert to the selected type"));
    }
    let kind=if mode=="VERTEX_GROUP" {Type::Float} else {
        Type::from_name(requested).ok_or_else(||ShimError::rna_type(format!("enum \"{requested}\" not found")))?
    };
    let from=Domain::from_name(attr.domain).unwrap();
    let src=Type::from_name(attr.data_type);
    if mode=="GENERIC" && domain==from && src==Some(kind) {return Ok("FINISHED");}
    let count=e.mesh_attribute_domain_count(mesh,domain)?;
    let mut converted=Vec::with_capacity(count*kind.width());
    if let Some(src)=src {
        let width=src.width();
        let mut data: Vec<f64>=if integer_attribute(src) {
            e.foreach_get_ints(mesh,"attributes",&attr.name,width)?.into_iter().map(f64::from).collect()
        } else {
            e.foreach_get_floats(mesh,"attributes",&attr.name,width)?.into_iter().map(f64::from).collect()
        };
        if from!=domain {
            let topo=e.mesh_read(mesh)?;
            data=adapt_attribute(from,domain,src,count,&topo.edges,&topo.face_offsets,
                &topo.corner_verts,&topo.corner_edges,&data);
        }
        for value in data.chunks_exact(width) {convert_value(src,kind,value,&mut converted);}
    } else {
        converted.resize(count*kind.width(),0.);
        if matches!(kind,Type::Quaternion|Type::Float4x4) {
            for value in converted.chunks_exact_mut(kind.width()) {value[0]=1.;if kind==Type::Float4x4 {
                for i in [5,10,15] {value[i]=1.;}
            }}
        }
    }
    if mode=="VERTEX_GROUP" {
        let object=require_active(e,t)?;
        e.remove_active_mesh_attribute(mesh,&attr.name)?;
        e.mesh_vertex_group_from_attribute(object,&attr.name,&converted)?;
    } else {
        let v=e.value(mesh)?;
        let active_color=v.string("active_color_attribute")==attr.name;
        let default_color=v.string("default_color_attribute")==attr.name;
        let active_uv=v.string("active_uv_map_attribute")==attr.name;
        let default_uv=v.string("default_uv_map_attribute")==attr.name;
        e.mesh_attribute_remove(mesh,&attr.name)?;
        if integer_attribute(kind) {
            let values=converted.into_iter().map(|x|x as i32).collect::<Vec<_>>();
            e.mesh_attribute_set(mesh,&attr.name,domain,kind,Values::Ints(&values))?;
        } else {
            let values=converted.into_iter().map(|x|x as f32).collect::<Vec<_>>();
            e.mesh_attribute_set(mesh,&attr.name,domain,kind,Values::Floats(&values))?;
        }
        e.set_mesh_active_attribute(mesh,&attr.name)?;
        if matches!(kind,Type::FloatColor|Type::ByteColor) && matches!(domain,Domain::Point|Domain::Corner) {
            if active_color {e.set_str(mesh,"active_color_attribute",&attr.name)?;}
            if default_color {e.set_str(mesh,"default_color_attribute",&attr.name)?;}
        } else if kind==Type::Float2 && domain==Domain::Corner {
            if active_uv {e.set_str(mesh,"active_uv_map_attribute",&attr.name)?;}
            if default_uv {e.set_str(mesh,"default_uv_map_attribute",&attr.name)?;}
        }
    }
    Ok("FINISHED")
}

fn integer_attribute(kind:Type)->bool {
    matches!(kind,Type::Int|Type::Bool|Type::Int8|Type::Int16_2D|Type::Int32_2D)
}

#[allow(clippy::too_many_arguments)]
fn adapt_attribute(from:Domain,to:Domain,kind:Type,count:usize,edges:&[[i32;2]],offsets:&[i32],
                   verts:&[i32],corner_edges:&[i32],input:&[f64])->Vec<f64> {
    let width=kind.width();
    let mut sums=vec![0.;count*width];
    let mut hits=vec![0usize;count];
    let bool_and=kind==Type::Bool && !matches!((from,to),
        (Domain::Face,Domain::Point|Domain::Edge)|(Domain::Edge,Domain::Point));
    let mut add=|dst:usize,src:usize| {
        let a=&mut sums[dst*width..(dst+1)*width];
        let b=&input[src*width..(src+1)*width];
        if kind==Type::Bool {
            a[0]=if hits[dst]==0 {b[0]} else if bool_and {a[0].min(b[0])} else {a[0].max(b[0])};
        } else {
            let sign=if kind==Type::Quaternion && a.iter().zip(b).map(|(x,y)|x*y).sum::<f64>()<0. {-1.} else {1.};
            for (x,y) in a.iter_mut().zip(b) {*x+=y*sign;}
        }
        hits[dst]+=1;
    };
    match (from,to) {
        (Domain::Point,Domain::Edge)|(Domain::Edge,Domain::Point)=>{
            for (edge,ends) in edges.iter().enumerate() {
                for &v in ends {
                    if from==Domain::Point {add(edge,v as usize);} else {add(v as usize,edge);}
                }
            }
        }
        _=>{
            for (face,span) in offsets.windows(2).enumerate() {
                let [start,end]=[span[0] as usize,span[1] as usize];
                for corner in start..end {
                    let next=if corner+1==end {start}else{corner+1};
                    let prev=if corner==start {end-1}else{corner-1};
                    let v=verts[corner] as usize;
                    let edge=corner_edges[corner] as usize;
                    match (from,to) {
                        (Domain::Point,Domain::Corner)=>add(corner,v),
                        (Domain::Corner,Domain::Point)=>add(v,corner),
                        (Domain::Face,Domain::Point)=>add(v,face),
                        (Domain::Point,Domain::Face)=>add(face,v),
                        (Domain::Face,Domain::Corner)=>add(corner,face),
                        (Domain::Corner,Domain::Face)=>add(face,corner),
                        (Domain::Face,Domain::Edge)=>add(edge,face),
                        (Domain::Edge,Domain::Face)=>add(face,edge),
                        (Domain::Edge,Domain::Corner)=>{
                            add(corner,edge);
                            add(corner,corner_edges[prev] as usize);
                        }
                        (Domain::Corner,Domain::Edge)=>{
                            add(edge,corner);
                            add(edge,next);
                        }
                        _=>unreachable!("same-domain attributes are not adapted"),
                    }
                }
            }
        }
    }
    if kind!=Type::Bool {
        for (row,n) in sums.chunks_exact_mut(width).zip(hits) {
            if kind==Type::Quaternion {
                let length=row.iter().map(|x|x*x).sum::<f64>().sqrt();
                if length>0. {for x in row {*x/=length;}} else {row[0]=1.;}
            } else if n!=0 {
                for x in row {
                    *x/=n as f64;
                    if integer_attribute(kind) {*x=x.round();}
                }
            } else if kind==Type::Float4x4 {
                for i in [0,5,10,15] {row[i]=1.;}
            }
        }
    }
    sums
}

fn convert_value(from:Type,to:Type,value:&[f64],out:&mut Vec<f64>) {
    use glam::{EulerRot,Mat4,Quat,Vec3};
    if from==to {out.extend_from_slice(value);return;}
    if from==Type::Float4x4 || from==Type::Quaternion || to==Type::Float4x4 || to==Type::Quaternion {
        if to==Type::Quaternion {
            let q=match from {
                Type::Float|Type::Float2|Type::FloatVector=>{
                    let x=value[0] as f32;
                    let y=value.get(1).copied().unwrap_or(value[0]) as f32;
                    let z=value.get(2).copied().unwrap_or(if value.len()==1 {value[0]}else{0.}) as f32;
                    Quat::from_euler(EulerRot::ZYX,z,y,x)
                }
                Type::Float4x4=>{
                    let m=Mat4::from_cols_array(&std::array::from_fn(|i|value[i] as f32));
                    let axes=[m.x_axis.truncate(),m.y_axis.truncate(),m.z_axis.truncate()];
                    if axes.iter().all(|v|v.length_squared()>0.) {
                        Quat::from_mat3(&glam::Mat3::from_cols(axes[0].normalize(),axes[1].normalize(),axes[2].normalize())).normalize()
                    } else {Quat::IDENTITY}
                }
                _=>Quat::IDENTITY,
            };
            out.extend([q.w,q.x,q.y,q.z].map(f64::from));
        } else if from==Type::Quaternion && matches!(to,Type::Float2|Type::FloatVector|Type::Float4x4) {
            let q=Quat::from_xyzw(value[1] as f32,value[2] as f32,value[3] as f32,value[0] as f32);
            let q=if q.length_squared()>0. {q.normalize()}else{Quat::IDENTITY};
            if to==Type::Float4x4 {out.extend(Mat4::from_quat(q).to_cols_array().map(f64::from));}
            else {
                let (z,y,x)=q.to_euler(EulerRot::ZYX);
                out.extend([x,y,z][..to.width()].iter().map(|&v|f64::from(v)));
            }
        } else {
            out.extend((0..to.width()).map(|i|if to==Type::Float4x4 && i%5==0 {1.}else{0.}));
        }
        return;
    }
    let color=matches!(from,Type::FloatColor|Type::ByteColor);
    let scalar=if color {value[0]*0.2126+value[1]*0.7152+value[2]*0.0722}
        else {value.iter().sum::<f64>()/value.len() as f64};
    let component=|i:usize|if value.len()==1 {value[0]}else{value.get(i).copied().unwrap_or(0.)};
    match to {
        Type::Bool=>out.push(f64::from(if color||value.len()==1 {scalar>0.}
            else {value.iter().any(|&v|v!=0.)})),
        Type::Int8=>out.push(scalar.clamp(-128.,127.).trunc()),
        Type::Int=>out.push(scalar.trunc()),
        Type::Float=>out.push(scalar),
        Type::Int16_2D|Type::Int32_2D=>{
            let component=|i| {
                let x=component(i);
                if from==Type::ByteColor {
                    ((if x<=0.003_130_8 {12.92*x}else{1.055*x.powf(1./2.4)-0.055})*255.).round()
                } else {x.trunc()}
            };
            out.extend([component(0),component(1)]);
        }
        Type::FloatColor|Type::ByteColor=>out.extend([component(0),component(1),component(2),
            if color {value[3]}else{1.}]),
        Type::Float2|Type::FloatVector=>out.extend((0..to.width()).map(component)),
        _=>unreachable!("matrix and quaternion conversions are handled separately"),
    }
}

fn convert(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets) -> Rna<&'static str> {
    let mesh = data(e, t)?;
    let Some(attr) = active_color(e, mesh)? else { return Ok("CANCELLED"); };
    let (dst_domain, dst_kind) = types(a, true)?;
    convert_color(e, mesh, attr, dst_domain, dst_kind)
}

fn convert_color(e: &mut NativeEngine, mesh: Handle, attr: MeshAttributeInfo, dst_domain: Domain, dst_kind: Type) -> Rna<&'static str> {
    let src_domain = Domain::from_name(attr.domain).unwrap();
    let src_kind = Type::from_name(attr.data_type).unwrap();
    if src_domain == dst_domain && src_kind == dst_kind { return Ok("FINISHED"); }
    let mut floats = e.foreach_get_floats(mesh, "color_attributes", &attr.name, 4)?;
    if src_domain != dst_domain {
        let corners = e.foreach_get_ints(mesh, "loops", "vertex_index", 1)?;
        let values = floats.as_chunks::<4>().0;
        floats = if dst_domain == Domain::Corner {
            corners.iter().flat_map(|&i| values[i as usize]).collect()
        } else {
            let count = e.mesh_attribute_domain_count(mesh, Domain::Point)?;
            let mut points = vec![[0.0f32; 4]; count];
            let mut hits = vec![0usize; count];
            for (&i, rgba) in corners.iter().zip(values) {
                let i = i as usize;
                for (acc, value) in points[i].iter_mut().zip(rgba) { *acc += value; }
                hits[i] += 1;
            }
            for (value, count) in points.iter_mut().zip(hits) {
                if count != 0 { for channel in value { *channel /= count as f32; } }
            }
            points.into_iter().flatten().collect()
        };
    }
    e.mesh_attribute_set(mesh, &attr.name, dst_domain, dst_kind, Values::Floats(&floats))?;
    Ok("FINISHED")
}
