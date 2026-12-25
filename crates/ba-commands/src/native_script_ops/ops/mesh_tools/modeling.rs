use super::*;
use std::collections::{BTreeMap,BTreeSet};

pub(super) fn tris_to_quads(m:&mut Mesh,s:&EditSelection,k:&Kw)->Rna<bool> {
    let limits=triangle_limits(k)?;
    m.join_edit_triangles(s,limits).map_err(|err|ShimError::unsupported(format!("'uvs={}', 'vcols={}': {err}",limits.uv,limits.color)))?;
    Ok(true)
}

fn triangle_limits(k:&Kw)->Rna<ba_core::bmesh::JoinTriangleLimits> {
    unsupported(k,"topology_influence",json!(0))?;
    let angle=|key|number(k,key,std::f64::consts::TAU/9.,0.,f64::from(std::f32::consts::PI));
    Ok(ba_core::bmesh::JoinTriangleLimits {
        face_angle:angle("face_threshold")?,shape_angle:angle("shape_threshold")?,
        uv:flag(k,"uvs",false)?,color:flag(k,"vcols",false)?,seam:flag(k,"seam",false)?,sharp:flag(k,"sharp",false)?,
        material:flag(k,"materials",false)?,deselect:flag(k,"deselect_joined",false)?,
    })
}

pub(super) fn convex_hull(m:&mut Mesh,s:&EditSelection,k:&Kw)->Rna<bool> {
    let delete=flag(k,"delete_unused",true)?;
    let reuse=flag(k,"use_existing_faces",true)?;
    let quads=flag(k,"join_triangles",true)?;
    unsupported(k,"make_holes",json!(false))?;
    if quads && k.keys().any(|n|!matches!(n.as_str(),"delete_unused"|"use_existing_faces"|"make_holes"|"join_triangles")) {
        let _=triangle_limits(k)?;
        for key in ["uvs","vcols","seam","sharp","materials","deselect_joined"] {unsupported(k,key,json!(false))?;}
        for key in ["face_threshold","shape_threshold"] {unsupported(k,key,json!(0.6981316804885864))?;}
    }
    m.hull_edit_points(s,delete,reuse,quads).map_err(|err|ShimError::unsupported(err.to_string()))
}

pub(super) fn screw(e:&mut NativeEngine,k:&Kw,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    let axis=super::super::mesh_edit::json_vec(k.get("axis"),DVec3::ZERO)?.as_vec3();
    let center=super::super::mesh_edit::json_vec(k.get("center"),DVec3::ZERO)?.as_vec3();
    let steps=count(k,"steps",9,1,100000)?;
    let turns=count(k,"turns",1,1,100000)?;
    for o in edit_objects(e,t)? {
        let mut m=e.bmesh_read(o)?;
        let s=e.mesh_edit_selection(o)?;
        s.attach(&mut m);
        let matrix=object_world_dmat4(e,o)?.as_mat4();
        if m.screw_edit_profile(&s,steps,turns,axis,center,matrix).map_err(|err|ShimError::unsupported(err.to_string()))? {
            let next=EditSelection::from_mesh(&m);
            e.mesh_write_edit_geometry(o,m,&next,false)?;
        }
    }
    DONE
}

pub(super) fn wireframe(m:&mut Mesh,s:&EditSelection,k:&Kw)->Rna<bool> {
    m.wire_edit_faces(s,ba_core::bmesh::WireframeOptions{
        thickness:number(k,"thickness",0.01,-10000.,10000.)?,
        offset:number(k,"offset",0.01,-1.,1.)?,
        boundary:flag(k,"use_boundary",true)?,
        even:flag(k,"use_even_offset",true)?,
        relative:flag(k,"use_relative_offset",false)?,
        replace:flag(k,"use_replace",true)?,
        crease:flag(k,"use_crease",false)?.then_some(number(k,"crease_weight",0.01,0.,1.)?),
    }).map_err(|err|ShimError::unsupported(err.to_string()))?;
    Ok(true)
}

pub(super) fn fill_holes(m:&mut Mesh,s:&EditSelection,k:&Kw)->Rna<bool> {
    m.fill_edit_holes(s,count(k,"sides",4,0,1000)?).map_err(|err|ShimError::unsupported(err.to_string()))?;
    Ok(true)
}

pub(super) fn reduce(e:&mut NativeEngine,k:&Kw,t:&Targets,collapse:bool)->Rna<&'static str> {
    let ratio=if collapse{Some(number(k,"ratio",1.,0.,1.)?)}else{None};
    if ratio==Some(1.) {return DONE;}
    let iterations=if collapse {0}else{count(k,"iterations",2,1,1000)?};
    let factor=if collapse {
        for key in ["use_vertex_group","use_symmetry"] {unsupported(k,key,json!(false))?;}
        choice(k,"symmetry_axis","Y",&["X","Y","Z"])?;
        number(k,"vertex_group_factor",1.,0.,1000.)?
    }else{1.};
    let mode=e.mesh_select_mode()?;
    for o in edit_objects(e,t)? {
        let mut mesh=e.bmesh_read(o)?;
        let selection=e.mesh_edit_selection(o)?;
        if let Some(ratio)=ratio && selection.domain_ids(1).next().is_some()
            && e.mesh_attributes(o)?.iter().any(|a|a.domain=="CORNER"&&a.data_type=="FLOAT2") {
            return Err(ShimError::unsupported(format!("'ratio={ratio}' cannot reproduce UV interpolation for collapse")));
        }
        selection.attach(&mut mesh);
        if !mesh.reduce_edit_geometry(&selection,ratio,iterations,factor,mode)
            .map_err(|err|ShimError::unsupported(err.to_string()))? {continue;}
        let mut after=EditSelection::from_mesh(&mesh);
        if !selection.history.is_empty()||selection.active_face.is_some(){
            after.remap_history(&e.bmesh_read(o)?,&mesh,&selection);
        }
        e.mesh_write_edit_geometry(o,mesh,&after,false)?;
    }
    DONE
}

pub(super) fn edge_ring(m:&mut Mesh,s:&EditSelection,k:&Kw)->Rna<bool> {
    let cuts=count(k,"number_cuts",10,0,1000)?;
    let mode=choice(k,"interpolation","PATH",&["LINEAR","PATH","SURFACE"])?;
    unsupported(k,"profile_shape_factor",json!(0))?;
    let smooth=number(k,"smoothness",1.,0.,1000.)?;
    choice(k,"profile_shape","SMOOTH",&["SMOOTH","SPHERE","ROOT","INVERSE_SQUARE","SHARP","LINEAR"])?;
    m.subdivide_edit_edge_ring(s,cuts,mode,smooth).map_err(|err|ShimError::unsupported(err.to_string()))?;
    Ok(true)
}


fn edit_coordinates(e:&mut NativeEngine,t:&Targets,edit:impl Fn(&mut Mesh,&EditSelection)->Rna<bool>)->Rna<&'static str> {
    let mut any=false;
    for o in edit_objects(e,t)? {
        let Some(h)=e.ptr(o,"data")? else {continue;};
        let mut mesh=e.bmesh_read(o)?;
        let s=e.mesh_edit_selection(o)?;
        if s.domain_ids(0).next().is_none() {continue;}
        if let Some(key)=e.ptr(h,"key")? && (e.value(o)?.int("shapenr")>1 || e.value(key)?.int("type")!=1) {
            return Err(ShimError::unsupported("editing a non-basis or absolute shape key"));
        }
        if !edit(&mut mesh,&s)? {continue;}
        if mesh.attrs.shape_keys.is_empty() {
            let coords=mesh.positions.iter().flat_map(|p|p.to_array()).collect::<Vec<_>>();
            e.foreach_set_floats(h,"vertices","co",&coords)?;
        } else {
            e.mesh_write_edit_geometry(o,mesh,&s,false)?;
        }
        any=true;
    }
    if any {DONE}else{CANCEL}
}

pub(super) fn smooth_laplacian(e:&mut NativeEngine,k:&Kw,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    let repeat=count(k,"repeat",1,1,1000)?;
    let lambda=number(k,"lambda_factor",1.,1e-5,1000.)?;
    let border=number(k,"lambda_border",0.00005,1e-5,1000.)?;
    let axes=[flag(k,"use_x",true)?,flag(k,"use_y",true)?,flag(k,"use_z",true)?];
    let preserve=flag(k,"preserve_volume",true)?;
    edit_coordinates(e,t,|m,s|{
        m.smooth_edit_laplacian(s,lambda,border,repeat,axes,preserve).map_err(invalid)?;
        Ok(true)
    })?;
    DONE
}

pub(super) fn planar(e:&mut NativeEngine,k:&Kw,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    let factor=number(k,"factor",1.,-10.,10.)?;
    let repeats=count(k,"repeat",1,1,10000)?;
    edit_coordinates(e,t,|m,s| {
        if s.domain_ids(2).next().is_none() { return Ok(false); }
        let normals=mesh_select::normals(m);
        let planes=s.domain_ids(2).filter(|&i|m.faces[i].corners.len()>3).map(|i| {
            let face=&m.faces[i];
            let (point,weight)=face.pairs().fold((Vec3::ZERO,0.),|(sum,weight),(a,b)| {
                let [x,y]=[m.positions[a.vertex],m.positions[b.vertex]];
                let d=x.distance(y);
                (sum+(x+y)*d, weight+2.*d)
            });
            let n=normals[i].normalize_or_zero();
            (i,n,if weight!=0. {(point/weight).dot(n)}else{0.})
        }).collect::<Vec<_>>();
        if planes.is_empty() {return Ok(true);}
        let mut accum=vec![(Vec3::ZERO,0usize);m.positions.len()];
        for _ in 0..repeats {
            for &(i,n,plane) in &planes {
                for c in &m.faces[i].corners {
                    let p=m.positions[c.vertex];
                    let (mean,count)=&mut accum[c.vertex];
                    *count+=1;
                    *mean=mean.lerp(p+n*(plane-p.dot(n)), 1. / *count as f32);
                }
            }
            let mut moved=false;
            for (p,(mean,count)) in m.positions.iter_mut().zip(&mut accum) {
                if *count>0 && p.distance_squared(*mean)>1e-10 { *p=p.lerp(*mean,factor);moved=true; }
                *count=0;*mean=Vec3::ZERO;
            }
            if !moved {break;}
        }
        Ok(true)
    })
}

fn cloud_normal(m:&Mesh,ids:&[usize],center:Vec3)->Vec3 {
    let d=|i|m.positions[i]-center;
    let a=ids.iter().copied().max_by(|&a,&b|d(a).length_squared().total_cmp(&d(b).length_squared()).then_with(||b.cmp(&a))).unwrap();
    let da=d(a).normalize_or_zero();
    let perp=|i|d(i)-da*d(i).dot(da);
    let Some(b)=ids.iter().copied().filter(|&i|i!=a).max_by(|&a,&b|perp(a).length_squared().total_cmp(&perp(b).length_squared())) else {return Vec3::ZERO;};
    let db=perp(b).normalize_or_zero();
    if ids.len()<=3 {return da.cross(db).normalize_or_zero();}
    let opposite=|axis:Vec3,except| ids.iter().copied().filter(|&i|i!=except).min_by(|&a,&b|axis.dot(d(a)).total_cmp(&axis.dot(d(b)))).unwrap();
    let c=opposite(da,a);
    let w=opposite(db,b);
    let n=(d(c)-d(a)).cross(d(w)-d(b)).normalize_or_zero();
    if n==Vec3::ZERO {return n;}
    let mut order=ids.iter().map(|&i|{let v=d(i);(v.dot(n.cross(da)).atan2(v.dot(da)),i)}).collect::<Vec<_>>();
    order.sort_by(|a,b|a.0.total_cmp(&b.0));
    let refined=order.iter().zip(order.iter().cycle().skip(1)).map(|(a,b)|d(a.1).cross(d(b.1))).sum::<Vec3>();
    refined.try_normalize().unwrap_or(n)
}

pub(super) fn flatten(e:&mut NativeEngine,k:&Kw,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    let factor=number(k,"factor",1.,0.,1.)?;
    let method=choice(k,"method","BEST_FIT",&["BEST_FIT","NORMAL","VIEW"])?;
    if method=="VIEW" {return Err(ShimError::unsupported("'method=VIEW' requires an editor view normal"));}
    let mut lock=[false;3];
    if let Some(value)=k.get("lock") {
        let err=||ShimError::value(format!("'lock={value}' expects three booleans"));
        let row=value.as_array().filter(|a|a.len()==3).ok_or_else(err)?;
        for (v,dst) in row.iter().zip(&mut lock) {*dst=v.as_bool().ok_or_else(err)?;}
    }
    edit_coordinates(e,t,|m,s| {
        let usage=m.edit_edge_uses();
        let mut selected=vec![false;m.faces.len()];
        for f in s.domain_ids(2) {selected[f]=true;}
        let mut used=BTreeSet::new();
        for i in 0..selected.len() {
            if !selected[i] {continue;}
            let mut stack=vec![i];selected[i]=false;
            let mut verts=BTreeSet::new();
            let mut normal=Vec3::ZERO;
            while let Some(i)=stack.pop() {
                let f=&m.faces[i];
                let origin=m.positions[f.corners[0].vertex];
                for (a,b) in f.pairs() {
                    normal+=(m.positions[a.vertex]-origin).cross(m.positions[b.vertex]-origin);
                    verts.insert(a.vertex);
                    let e=edge(a.vertex,b.vertex);
                    used.insert(e);
                    for &(j,_) in &usage[&e] {if selected[j] {selected[j]=false;stack.push(j);}}
                }
            }
            project(m,&verts.into_iter().collect::<Vec<_>>(),(method=="NORMAL").then_some(normal),factor,lock);
        }
        let mut wires=BTreeMap::<usize,Vec<usize>>::new();
        for i in s.domain_ids(1) {
            let [a,b]=m.edges[i];
            if used.contains(&edge(a,b)) {continue;}
            wires.entry(a).or_default().push(b);wires.entry(b).or_default().push(a);
        }
        while let Some((seed,neighbors))=wires.pop_first() {
            let mut stack=neighbors;
            let mut verts=vec![seed];
            while let Some(i)=stack.pop() {if let Some(links)=wires.remove(&i) {stack.extend(links);verts.push(i);}}
            project(m,&verts,None,factor,lock);
        }
        Ok(true)
    })
}

fn project(m:&mut Mesh,ids:&[usize],normal:Option<Vec3>,factor:f32,lock:[bool;3]) {
    if ids.len()<3 {return;}
    let center=ids.iter().map(|&i|m.positions[i]).sum::<Vec3>()/(ids.len() as f32);
    let n=normal.map(|n|n.try_normalize().unwrap_or(Vec3::Z)).unwrap_or_else(||cloud_normal(m,ids,center));
    for &i in ids {
        let p=m.positions[i];
        let delta=n*(n.dot(p-center)*factor);
        for a in 0..3 {if !lock[a] {m.positions[i][a]-=delta[a];}}
    }
}

pub(super) fn shape(e:&mut NativeEngine,k:&Kw,t:&Targets,propagate:bool)->Rna<&'static str> {
    let name=k.get("shape").map_or(Ok(""),|v|v.as_str().ok_or_else(||ShimError::value(format!("'shape={v}' expects a key name"))))?;
    let factor=number(k,"blend",1.,-10.,10.)?;
    let add=flag(k,"add",true)?;
    edit_coordinates(e,t,|m,s| {
        if m.attrs.shape_keys.is_empty() {return Ok(false);}
        if propagate {
            for shape in &mut m.attrs.shape_keys {
                if !shape.is_basis {for i in s.domain_ids(0) {shape.deltas[i]=Vec3::ZERO;}}
            }
        } else if !name.is_empty() {
            let shape=m.attrs.shape_keys.iter().find(|key|key.name==name).ok_or_else(||ShimError::value(format!("unknown 'shape={name}'")))?;
            if add {return Err(ShimError::unsupported(format!("'add=true' for 'shape={name}' needs its relative-key reference")));}
            for i in s.domain_ids(0) {m.positions[i]+=shape.deltas[i]*factor;}
        }
        Ok(true)
    })
}

pub(super) fn symmetry(e:&mut NativeEngine,k:&Kw,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    let direction=choice(k,"direction","NEGATIVE_X",&["NEGATIVE_X","POSITIVE_X","NEGATIVE_Y","POSITIVE_Y","NEGATIVE_Z","POSITIVE_Z"])?;
    let positive=direction.starts_with("POSITIVE");
    let axis=match direction.as_bytes()[9] {b'X'=>0,b'Y'=>1,_=>2};
    let threshold=number(k,"threshold",0.05,0.,100.)?;
    let factor=number(k,"factor",0.5,0.,1.)?;
    let center=flag(k,"use_center",true)?;
    unsupported(k,"use_topology",json!(false))?;
    edit_coordinates(e,t,|m,s| {
        let mut seen=vec![false;m.positions.len()];
        let mirror=|mut p:Vec3|{p[axis]=-p[axis];p};
        for i in s.domain_ids(0) {
            if seen[i] {continue;}
            let q=mirror(m.positions[i]);
            let mut best=None;
            let mut dist=threshold*threshold;
            for (j,&p) in m.positions.iter().enumerate() {
                if s.hidden[0][j]!=0 {continue;}
                let d=q.distance_squared(p);
                if d<dist || (d==dist && best.is_none()) {dist=d;best=Some(j);}
            }
            let Some(j)=best else {continue;};
            if i==j {if center {m.positions[i][axis]=0.;}seen[i]=true;continue;}
            if seen[j] {continue;}
            let (a,b)=if (m.positions[i][axis]>m.positions[j][axis])==positive {(j,i)}else{(i,j)};
            let p=m.positions[a].lerp(mirror(m.positions[b]),factor);
            m.positions[a]=p;
            m.positions[b]=mirror(p);
            seen[i]=true;seen[j]=true;
        }
        Ok(true)
    })
}
