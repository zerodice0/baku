use super::*;
use crate::native_script_ops::ops::mesh_edit::report_error;
use std::collections::{BTreeMap,BTreeSet};

pub(super) fn tris_to_quads(m:&mut Mesh,s:&EditSelection,k:&Kw)->Rna<bool> {
    let mut limits=triangle_limits(k)?;
    if s.domain_ids(2).next().is_none() {return Ok(false);}
    // Joining exactly two faces has no angle limit unless one is asked for.
    if s.domain_ids(2).count()==2 {
        if !k.contains_key("face_threshold") {limits.face_angle=std::f32::consts::PI;}
        if !k.contains_key("shape_threshold") {limits.shape_angle=std::f32::consts::PI;}
    }
    m.join_edit_triangles(s,limits).map_err(invalid)?;
    Ok(true)
}

fn triangle_limits(k:&Kw)->Rna<ba_core::bmesh::JoinTriangleLimits> {
    let angle=|key|number(k,key,std::f64::consts::TAU/9.,0.,f64::from(std::f32::consts::PI));
    Ok(ba_core::bmesh::JoinTriangleLimits {
        face_angle:angle("face_threshold")?,shape_angle:angle("shape_threshold")?,
        uv:flag(k,"uvs",false)?,color:flag(k,"vcols",false)?,seam:flag(k,"seam",false)?,sharp:flag(k,"sharp",false)?,
        material:flag(k,"materials",false)?,deselect:flag(k,"deselect_joined",false)?,
        topology:number(k,"topology_influence",0.,0.,2.)?,
    })
}

pub(super) fn convex_hull(m:&mut Mesh,s:&EditSelection,k:&Kw)->Rna<bool> {
    let delete=flag(k,"delete_unused",true)?;
    let reuse=flag(k,"use_existing_faces",true)?;
    let holes=flag(k,"make_holes",false)?;
    let quads=if flag(k,"join_triangles",true)? {
        let angle=|key|number(k,key,std::f64::consts::TAU/9.,0.,std::f64::consts::PI);
        // The Hull operator forwards only these two properties to Join Triangles.
        Some(ba_core::bmesh::JoinTriangleLimits {face_angle:angle("face_threshold")?,shape_angle:angle("shape_threshold")?,
            uv:false,color:false,seam:false,sharp:false,material:false,deselect:false,topology:0.})
    }else{None};
    m.hull_edit_points(s,delete,reuse,holes,quads).map_err(invalid)?;
    Ok(true)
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
        if m.screw_edit_profile(&s,steps,turns,axis,center,matrix).map_err(|err|ShimError::invalid(err.to_string()))? {
            let next=EditSelection::from_mesh(&m);
            e.mesh_write_edit_geometry(o,m,&next,false)?;
        }
    }
    DONE
}

pub(super) fn wireframe(m:&mut Mesh,s:&EditSelection,k:&Kw)->Rna<bool> {
    m.wire_edit_faces(s,ba_core::bmesh::WireframeOptions{
        thickness:number(k,"thickness",0.01,0.,10000.)?,
        offset:number(k,"offset",0.01,0.,10000.)?,
        boundary:flag(k,"use_boundary",true)?,
        even:flag(k,"use_even_offset",true)?,
        relative:flag(k,"use_relative_offset",false)?,
        replace:flag(k,"use_replace",true)?,
        crease:flag(k,"use_crease",false)?.then_some(number(k,"crease_weight",0.01,0.,1000.)?),
    }).map_err(|err|ShimError::unsupported(err.to_string()))?;
    Ok(true)
}

pub(super) fn fill_holes(m:&mut Mesh,s:&EditSelection,k:&Kw)->Rna<bool> {
    m.fill_edit_holes(s,count(k,"sides",4,0,1000)?).map_err(|err|ShimError::unsupported(err.to_string()))?;
    Ok(true)
}

pub(super) fn reduce(e:&mut NativeEngine,k:&Kw,t:&Targets,collapse:bool)->Rna<&'static str> {
    let ratio=if collapse{number(k,"ratio",1.,0.,1.)?}else{1.};
    if collapse && ratio==1. {return DONE;}
    let iterations=if collapse {0}else{count(k,"iterations",2,1,1000)?};
    let factor=if collapse {
        for key in ["use_vertex_group","use_symmetry"] {unsupported(k,key,json!(false))?;}
        choice(k,"symmetry_axis","Y",&["X","Y","Z"])?;
        number(k,"vertex_group_factor",1.,0.,1000.)?
    }else{1.};
    let mode=e.mesh_select_mode()?;
    for o in edit_objects(e,t)? {
        if collapse {
            if e.mesh_selected_rows(o, "edges", true)?.is_empty() { continue; }
            if e.mesh_attributes(o)?.iter().any(|a|a.domain=="CORNER"&&a.data_type=="FLOAT2") {
                return Err(ShimError::unsupported(format!("'ratio={ratio}' cannot reproduce UV interpolation for collapse")));
            }
            if let Some(mut patch) = e.mesh_patch(o, [&[], &[], &[]])? {
                if let Some(totals) = patch.decimate_totals() {
                    let (mut mesh, selection) = patch.take_input();
                    let history = selection.capture_history(&mesh, true);
                    selection.attach(&mut mesh);
                    if !mesh.reduce_edit_geometry(&selection, ratio, factor, mode, Some(totals))
                        .map_err(|err| ShimError::unsupported(err.to_string()))? {
                        e.mesh_patch_release(patch);
                        continue;
                    }
                    let mut after = EditSelection::from_mesh(&mesh);
                    after.remap_captured_history(&mesh, history);
                    if e.mesh_patch_apply(patch, mesh, after)? { continue; }
                } else {
                    e.mesh_patch_release(patch);
                }
            }
        }
        let mut mesh=e.bmesh_read(o)?;
        let selection=e.mesh_edit_selection(o)?;
        selection.attach(&mut mesh);
        let mut after=if collapse {
            if !mesh.reduce_edit_geometry(&selection,ratio,factor,mode,None)
                .map_err(|err|ShimError::unsupported(err.to_string()))? {continue;}
            EditSelection::from_mesh(&mesh)
        } else {
            let verts:Vec<_>=selection.domain_ids(0).collect();
            if verts.is_empty() {continue;}
            mesh.unsubdivide_edit(&verts,iterations).map_err(|err|ShimError::invalid(err.to_string()))?;
            // Blender flushes from the surviving verts whatever the select mode.
            let mut after=EditSelection::from_mesh(&mesh);
            after.reconcile_rebuilt_vertices(&mesh);
            after
        };
        if !selection.history.is_empty()||selection.active_face.is_some(){
            after.remap_history(&e.bmesh_read(o)?,&mesh,&selection);
        }
        e.mesh_write_edit_geometry(o,mesh,&after,false)?;
    }
    DONE
}

pub(super) fn edge_ring(e:&mut NativeEngine,k:&Kw,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    let cuts=count(k,"number_cuts",10,0,1000)?;
    let mode=choice(k,"interpolation","PATH",&["LINEAR","PATH","SURFACE"])?;
    let amount=number(k,"profile_shape_factor",0.,-1000.,1000.)?;
    let smooth=number(k,"smoothness",1.,0.,1000.)?;
    let shape=choice(k,"profile_shape","SMOOTH",&["SMOOTH","SPHERE","ROOT","INVERSE_SQUARE","SHARP","LINEAR"])?;
    topology(e,k,t,|m,s,_|m.subdivide_edit_edge_ring(s,cuts,mode,smooth,shape,amount)
        .map_err(|err|ShimError::invalid(err.to_string())))?;
    DONE
}


fn edit_coordinates(e:&mut NativeEngine,t:&Targets,edit:impl Fn(&mut Mesh,&EditSelection)->Rna<bool>)->Rna<&'static str> {
    let objects=edit_objects(e,t)?;
    edit_coordinates_of(e,&objects,edit)
}

fn edit_coordinates_of(e:&mut NativeEngine,objects:&[Handle],edit:impl Fn(&mut Mesh,&EditSelection)->Rna<bool>)->Rna<&'static str> {
    let mut any=false;
    for &o in objects {
        let Some(h)=e.ptr(o,"data")? else {continue;};
        let mut mesh=e.bmesh_read(o)?;
        let s=e.mesh_edit_selection(o)?;
        if s.domain_ids(0).next().is_none() {continue;}
        if mesh.attrs.shape_keys.is_empty() {
            if !edit(&mut mesh,&s)? {continue;}
            let coords=mesh.positions.iter().flat_map(|p|p.to_array()).collect::<Vec<_>>();
            e.foreach_set_floats(h,"vertices","co",&coords)?;
        } else {
            let (active, parents, relative) = edit_key_references(e,o,h)?;
            let basis=key_edit_begin(&mut mesh,active);
            if !edit(&mut mesh,&s)? {continue;}
            key_edit_end(&mut mesh,basis,active,&parents,relative);
            e.mesh_write_edit_geometry(o,mesh,&s,false)?;
        }
        any=true;
    }
    if any {DONE}else{CANCEL}
}

fn edit_key_references(e:&NativeEngine,o:Handle,h:Handle)->Rna<(usize,Vec<usize>,bool)> {
    let key=e.ptr(h,"key")?.ok_or_else(||ShimError::missing("Mesh.key"))?;
    let blocks=e.collection_items(key,"key_blocks")?;
    let active=((e.value(o)?.int("shapenr")-1).max(0) as usize).min(blocks.len().saturating_sub(1));
    let parents=blocks.iter().map(|&b|e.value(b).map(|v|v.int("relative").max(0) as usize))
        .collect::<Rna<_>>()?;
    Ok((active,parents,e.value(key)?.int("type")==1))
}

fn key_edit_begin(mesh:&mut Mesh,active:usize)->Vec<Vec3> {
    let basis=mesh.positions.clone();
    if active!=0 {
        for (point,delta) in mesh.positions.iter_mut().zip(&mesh.attrs.shape_keys[active].deltas) {
            *point+=*delta;
        }
    }
    basis
}

fn key_edit_end(mesh:&mut Mesh,basis:Vec<Vec3>,active:usize,parents:&[usize],relative:bool) {
    let depends_on_active=|mut layer:usize| {
        for _ in 0..parents.len() {
            let Some(&parent)=parents.get(layer) else {break;};
            if parent==layer {break;}
            if parent==active {return true;}
            layer=parent;
        }
        false
    };
    let old_active=mesh.attrs.shape_keys[active].deltas.clone();
    for (i,layer) in mesh.attrs.shape_keys.iter_mut().enumerate() {
        if layer.is_basis {continue;}
        if i==active {
            for (j,delta) in layer.deltas.iter_mut().enumerate() {
                *delta=mesh.positions[j]-basis[j];
            }
        } else {
            let follows=relative && depends_on_active(i);
            if follows == (active==0) {continue;}
            for (j,delta) in layer.deltas.iter_mut().enumerate() {
                let shift=mesh.positions[j]-basis[j]-old_active[j];
                if follows {*delta+=shift;} else {*delta-=shift;}
            }
        }
    }
    if active!=0 {mesh.positions=basis;}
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
    let mut lock=[false;3];
    if let Some(value)=k.get("lock") {
        let err=||ShimError::value(format!("'lock={value}' expects three booleans"));
        let row=value.as_array().filter(|a|a.len()==3).ok_or_else(err)?;
        for (v,dst) in row.iter().zip(&mut lock) {*dst=v.as_bool().ok_or_else(err)?;}
    }
    if method!="VIEW" {
        let by_normal=method=="NORMAL";
        return edit_coordinates(e,t,|m,s|flatten_mesh(m,s,by_normal,None,factor,lock));
    }
    // Perpendicular to the view of the context region, world Z without one.
    let view_z=super::super::mesh_topology::view::region_data(e,t).map(|r| {
        let m=r.floats::<16>("viewinv");
        Vec3::new(m[8],m[9],m[10])
    });
    let mut result="CANCELLED";
    for o in edit_objects(e,t)? {
        let normal=match view_z {
            Some(z)=>object_world_dmat4(e,o)?.inverse().transform_vector3(z.as_dvec3()).as_vec3().normalize_or_zero(),
            None=>Vec3::Z,
        };
        if edit_coordinates_of(e,&[o],|m,s|flatten_mesh(m,s,false,Some(normal),factor,lock))?=="FINISHED" {result="FINISHED";}
    }
    Ok(result)
}

fn flatten_mesh(m:&mut Mesh,s:&EditSelection,by_normal:bool,view:Option<Vec3>,factor:f32,lock:[bool;3])->Rna<bool> {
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
        project(m,&verts.into_iter().collect::<Vec<_>>(),view.or(by_normal.then_some(normal)),factor,lock);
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
        project(m,&verts,view,factor,lock);
    }
    Ok(true)
}

fn project(m:&mut Mesh,ids:&[usize],normal:Option<Vec3>,factor:f32,lock:[bool;3]) {
    if ids.len()<3 && normal.is_none() || ids.is_empty() {return;}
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
    let reference=if propagate {String::new()} else {
        let object=super::super::object_author::require_active(e,t)?;
        let mesh=e.bmesh_read(object)?;
        if mesh.attrs.shape_keys.is_empty() {return Err(report_error("Active mesh does not have shape keys"));}
        if name.is_empty() {mesh.attrs.shape_keys[0].name.clone()} else {
            if !mesh.attrs.shape_keys.iter().any(|layer|layer.name==name) {
                return Err(ShimError::rna_type(format!("enum \"{name}\" not found")));
            }
            name.to_owned()
        }
    };
    let mut selected=false;
    let mut wrote=false;
    for o in edit_objects(e,t)? {
        let s=e.mesh_edit_selection(o)?;
        if s.domain_ids(0).next().is_none() {continue;}
        selected=true;
        let Some(h)=e.ptr(o,"data")? else {continue;};
        let Some(key)=e.ptr(h,"key")? else {continue;};
        let mut m=e.bmesh_read(o)?;
        if m.attrs.shape_keys.is_empty() {continue;}
        let (active,parents,relative)=edit_key_references(e,o,h)?;
        let blocks=e.collection_items(key,"key_blocks")?;
        let locked=|i:usize| e.value(blocks[i]).is_ok_and(|key|key.int("flag") & (1<<3)!=0);
        if locked(active) || (propagate && (0..blocks.len()).any(locked)) {continue;}
        if propagate {
            for v in s.domain_ids(0) {
                let delta=m.attrs.shape_keys[active].deltas[v];
                m.positions[v]+=delta;
                for layer in &mut m.attrs.shape_keys {layer.deltas[v]=Vec3::ZERO;}
            }
        } else if let Some(src)=m.attrs.shape_keys.iter().position(|layer|layer.name==reference) {
            let parent=parents.get(src).copied().filter(|&i|i<m.attrs.shape_keys.len()).unwrap_or(0);
            let basis=key_edit_begin(&mut m,active);
            for v in s.domain_ids(0) {
                let source=m.attrs.shape_keys[src].deltas[v];
                if add {
                    m.positions[v]+=(source-m.attrs.shape_keys[parent].deltas[v])*factor;
                } else {
                    m.positions[v]=m.positions[v].lerp(basis[v]+source,factor);
                }
            }
            key_edit_end(&mut m,basis,active,&parents,relative);
        } else {continue;}
        e.mesh_write_edit_geometry(o,m,&s,false)?;
        wrote=true;
    }
    if !selected {return Err(report_error("No selected vertex"));}
    if propagate && !wrote {return Err(report_error("Mesh(es) do not have shape keys"));}
    DONE
}

pub(super) fn symmetry(e:&mut NativeEngine,k:&Kw,t:&Targets,warnings:&mut Vec<String>)->Rna<&'static str> {
    let direction=choice(k,"direction","NEGATIVE_X",&["NEGATIVE_X","POSITIVE_X","NEGATIVE_Y","POSITIVE_Y","NEGATIVE_Z","POSITIVE_Z"])?;
    let positive=direction.starts_with("POSITIVE");
    let axis=match direction.as_bytes()[9] {b'X'=>0,b'Y'=>1,_=>2};
    let threshold=number(k,"threshold",0.05,0.,10.)?;
    let factor=number(k,"factor",0.5,0.,1.)?;
    let center=flag(k,"use_center",true)?;
    let topology=flag(k,"use_topology",false)?;
    let mut done=false;
    for o in edit_objects(e,t)? {
        let s=e.mesh_edit_selection(o)?;
        if s.domain_ids(0).next().is_none() {continue;}
        let Some(h)=e.ptr(o,"data")? else{continue;};
        let key=e.ptr(h,"shape_keys")?;
        let blocks=key.map(|key|e.collection_items(key,"key_blocks")).transpose()?.unwrap_or_default();
        let active=usize::try_from(e.value(o)?.int("shapenr")-1).ok().filter(|&i|i<blocks.len());
        let block=active.map(|i|blocks[i]);
        if let Some(block)=block && e.value(block)?.int("flag")&(1<<3)!=0 {
            warnings.push(format!("The active shape key of {} is locked",e.value(o)?.id_name()));
            continue;
        }
        let positions=if let Some(block)=block {
            e.key_block_points(block)?.into_iter().map(Vec3::from_array).collect::<Vec<_>>()
        }else {
            e.foreach_get_floats(o,"vertices","co",3)?.as_chunks::<3>().0.iter().copied().map(Vec3::from_array).collect()
        };
        let edges=if topology {
            e.foreach_get_ints(o,"edges","vertices",2)?.as_chunks::<2>().0.iter().map(|v|v.map(|i|i as usize)).collect()
        }else{Vec::new()};
        let m=Mesh {positions,edges,..Default::default()};
        let pairs=m.edit_mirror_map(&s,axis,topology,threshold,vec![-1;m.positions.len()]);
        let mut seen=BTreeSet::new();
        let mut updates=BTreeMap::new();
        let mirror=|mut p:Vec3|{p[axis]=-p[axis];p};
        for i in s.domain_ids(0) {
            if !seen.insert(i) {continue;}
            let Ok(j)=usize::try_from(pairs[i]) else {continue;};
            if i==j {
                let mut p=m.positions[i];
                if center&&p[axis]!=0. {p[axis]=0.;updates.insert(i,p);}
                continue;
            }
            seen.insert(j);
            let (a,b)=if (m.positions[i][axis]>m.positions[j][axis])==positive {(j,i)}else{(i,j)};
            let p=m.positions[a].lerp(mirror(m.positions[b]),factor);
            if p!=m.positions[a] {updates.insert(a,p);}
            if mirror(p)!=m.positions[b] {updates.insert(b,mirror(p));}
        }
        done=true;
        if updates.is_empty() {continue;}
        e.transaction(|e| {
            if let (Some(key),Some(active))=(key,active) {
                let raw=e.value(key)?;
                let relative=raw.int("type")==1;
                let base=raw.ptr("refkey")==blocks[active].old();
                let mut dependent=vec![false;blocks.len()];
                dependent[active]=true;
                if relative {
                    let reference=blocks.iter().map(|&b|Ok(usize::try_from(e.value(b)?.int("relative")).ok()))
                        .collect::<Rna<Vec<_>>>()?;
                    let mut changed=true;
                    while changed {
                        changed=false;
                        for (i,parent) in reference.iter().enumerate() {
                            if !dependent[i]&&parent.and_then(|j|dependent.get(j)).copied().unwrap_or(false) {
                                dependent[i]=true;
                                changed=true;
                            }
                        }
                    }
                }
                for (i,&b) in blocks.iter().enumerate().filter(|(i,_)|dependent[*i]) {
                    let mut coords=e.key_block_points(b)?;
                    for (&v,&p) in &updates {
                        coords[v]=if i==active {p.to_array()}
                            else{(Vec3::from_array(coords[v])+p-m.positions[v]).to_array()};
                    }
                    e.key_block_set_points_flat(b,coords.as_flattened())?;
                }
                if !base {return Ok(());}
            }
            if updates.len().saturating_mul(64)<=m.positions.len() {
                for (&v,p) in &updates {
                    e.mesh_set_float_row(o,"vertices","co",v,&p.to_array())?;
                }
                Ok(())
            }else{
                let coords=m.positions.iter().enumerate().flat_map(|(i,p)|updates.get(&i).unwrap_or(p).to_array()).collect::<Vec<_>>();
                e.foreach_set_floats(o,"vertices","co",&coords)
            }
        })?;
    }
    if done {DONE}else{CANCEL}
}
