use super::*;
use ba_blend::mesh::Mesh;
use glam::{Vec2,Vec3};

fn row(offsets:&[i32], i:usize) -> std::ops::Range<usize> {
    offsets[i] as usize..offsets[i+1] as usize
}

fn edge_map(mesh:&Mesh) -> Vec<Vec<usize>> {
    let mut adjacency=vec![Vec::new();mesh.edges.len()];
    for face in 0..mesh.face_offsets.len().saturating_sub(1) {
        for &e in &mesh.corner_edges[row(&mesh.face_offsets,face)] {adjacency[e as usize].push(face);}
    }
    adjacency
}

fn vertex_map(mesh:&Mesh) -> Vec<Vec<usize>> {
    let mut adjacency=vec![Vec::new();mesh.positions.len()];
    for (i,&[a,b]) in mesh.edges.iter().enumerate() { adjacency[a as usize].push(i); adjacency[b as usize].push(i); }
    adjacency
}

fn connected_faces(mesh:&Mesh,edge_faces:&[Vec<usize>],hidden:&[i32],seams:&[i32],seed:usize,
                   select:bool,flags:&mut [i32]) {
    flags[seed]=1;
    let mut visited=vec![false;mesh.edges.len()];
    let mut todo=Vec::new();
    let push=|face:usize,visited:&mut [bool],todo:&mut Vec<usize>| {
        for &e in &mesh.corner_edges[row(&mesh.face_offsets,face)] {
            let e=e as usize;
            if !visited[e] && seams.get(e).copied().unwrap_or(0)==0 {visited[e]=true;todo.push(e);}
        }
    };
    push(seed,&mut visited,&mut todo);
    while let Some(edge)=todo.pop() {
        for &face in &edge_faces[edge] {
            flags[face]=i32::from(select);
            if hidden[face]==0 {push(face,&mut visited,&mut todo);}
        }
    }
}

fn connected_verts(edges:&[[i32;2]],vertex_edges:&[Vec<usize>],seed:usize,select:bool,flags:&mut [i32]) {
    let mut visited=vec![false;vertex_edges.len()];
    let mut todo=vec![seed];
    visited[seed]=true;
    while let Some(v)=todo.pop() {
        flags[v]=i32::from(select);
        for &e in &vertex_edges[v] {
            let [a,b]=edges[e].map(|v|v as usize);
            let other=if a==v{b}else{a};
            if !visited[other] { visited[other]=true;todo.push(other); }
        }
    }
}

fn face_loop(mesh:&Mesh,edge_faces:&[Vec<usize>],edge:usize,hidden:&[i32],select:bool,flags:&mut [i32]) {
    let faces=&edge_faces[edge];
    if faces.is_empty(){return;}
    let select=select && !faces.iter().any(|&f|flags[f]!=0);
    let mut visited=vec![false;flags.len()];
    let mut trace=|mut f:usize,mut e:usize| {
        while e>0 {
            let Some(other)=edge_faces[e].iter().copied().find(|&x|x!=f) else{return false;};
            let corners=row(&mesh.face_offsets,other);
            if corners.len()!=4{return false;}
            if visited[other]{return true;}
            if hidden[other]!=0{return false;}
            let neighbors=&mesh.corner_edges[corners];
            let Some(i)=neighbors.iter().position(|&x|x as usize==e) else{return false;};
            visited[other]=true;
            flags[other]=i32::from(select);
            f=other;e=neighbors[(i+2)%4] as usize;
        }
        false
    };
    if !trace(faces[0],edge) && faces.len()>1 {trace(faces[1],edge);}
}

fn vert_loop(mesh:&Mesh,edge_faces:&[Vec<usize>],edge:usize,hidden:&[i32],select:bool,flags:&mut [i32]) {
    let edges=&mesh.edges;
    let vertex_edges=vertex_map(mesh);
    let mut visited=vec![false;edges.len()];
    let mut vertices=vec![false;vertex_edges.len()];
    let [a,b]=edges[edge].map(|v|v as usize);
    visited[edge]=true;vertices[a]=true;vertices[b]=true;
    let mut trace=|mut e:usize,mut v:usize| {
        while hidden[v]==0 && vertex_edges[v].len()==4 {
            let Some(other)=vertex_edges[v].iter().copied().find(|&other|other!=e
                && edge_faces[other].iter().all(|f|!edge_faces[e].contains(f)))else{return false;};
            if visited[other]{return true;}
            visited[other]=true;
            let [a,b]=edges[other].map(|v|v as usize);
            vertices[a]=true;vertices[b]=true;
            v=if a==v{b}else{a};e=other;
        }
        false
    };
    if !trace(edge,a){trace(edge,b);}
    let select=select && !vertices.iter().zip(flags.iter()).any(|(&v,&f)|v&&f!=0);
    for (flag,selected) in flags.iter_mut().zip(vertices){if selected{*flag=i32::from(select);}}
}

pub(super) fn run<const FACE:bool,const LOOP:bool>(e:&mut NativeEngine,k:&Keywords,t:&Targets,warnings:&mut Vec<String>) -> Status {
    if !t.invoked() { return Ok("PASS_THROUGH"); }
    let select=if FACE&&!LOOP{!operator_bool(k,"deselect",false)?}else{operator_bool(k,"select",true)?};
    let extend=if LOOP{operator_bool(k,"extend",false)?}else{true};
    let Some(mouse)=filters::event_points(t)?.last().copied() else{return Ok("PASS_THROUGH");};
    let object=object(e,t)?;
    let view=gesture::View::from_context(e,t,object)?;
    let mesh=e.mesh_read(object)?;
    let mut state=e.mesh_edit_selection(object)?;
    if !FACE{state.flags[0]=e.mesh_stored_point_selection(object)?;}
    let domain=if FACE{2}else{0};
    if !extend{for (flag,&hide) in state.flags[domain].iter_mut().zip(&state.hidden[domain]){if hide==0{*flag=0;}}}
    let evaluated=super::super::paint_edit::paint_cage(e,object,warnings)?;
    let shape=evaluated.as_ref().map_or(&mesh,|v|v.mesh.as_ref());
    let source=evaluated.as_ref().map(|v|v.paint_source(&mesh));
    let source_point=|p|source.as_ref().map_or(Some(p),|s|s.point(p));
    let source_face=|f|source.as_ref().map_or(Some(f),|s|s.face(f));
    let positions=&shape.positions;
    let on_screen=|p:[f32;3]|{
        let p=Vec3::from(p);
        (view.screen(p).w>0. && !view.clips(p)).then(||view.pixel(view.screen(p)))
    };
    let surface=|p:Vec2|->Rna<Option<(Vec3,usize)>>{
        let Some((from,to))=view.ray(p)else{return Ok(None);};
        let d=to-from;
        let (hit,point,_,f)=e.object_ray_cast(object,from.to_array(),d.to_array(),d.length())?;
        let p=Vec3::from(point);
        Ok((hit&&!view.clips(p)).then_some((p,f as usize)))
    };
    let visible=|p:Vec2,v:Vec3|->Rna<bool>{
        Ok(surface(p)?.is_none_or(|(point,_)|view.screen(v).z/view.screen(v).w<=view.screen(point).z/view.screen(point).w+1e-4))
    };
    let mut picked=false;
    if LOOP{
        let projected:Vec<_>=positions.iter().copied().map(on_screen).collect();
        let mut nearest=(25.0_f32.powi(2),None);
        let mut edge_index=std::collections::HashMap::new();
        let edge_key=|a,b|if a<b{(a,b)}else{(b,a)};
        if source.is_some() {
            edge_index.reserve(mesh.edges.len());
            for (i,&[a,b]) in mesh.edges.iter().enumerate(){
                edge_index.insert(edge_key(a as usize,b as usize),i);
            }
        }
        for (edge,&[a,b]) in shape.edges.iter().enumerate(){
            let (a,b)=(a as usize,b as usize);
            let i=if source.is_some(){
                let (Some(p),Some(q))=(source_point(a),source_point(b))else{continue;};
                let Some(&id)=edge_index.get(&edge_key(p,q))else{continue;};
                id
            }else{edge};
            if state.hidden[1][i]!=0{continue;}
            let (Some(p),Some(q))=(projected[a],projected[b])else{continue;};
            let v=q-p;
            let s=if v.length_squared()>0.{((mouse-p).dot(v)/v.length_squared()).clamp(0.,1.)}else{0.};
            let pt=p+s*v;
            let d=mouse.distance_squared(pt);
            if d<nearest.0 && visible(pt,Vec3::from(positions[a]).lerp(positions[b].into(),s))?{nearest=(d,Some(i));}
        }
        if let Some(edge)=nearest.1{
            picked=true;
            let adj=edge_map(&mesh);
            if FACE{face_loop(&mesh,&adj,edge,&state.hidden[2],select,&mut state.flags[2]);}
            else{vert_loop(&mesh,&adj,edge,&state.hidden[0],select,&mut state.flags[0]);}
        }
    }else if FACE{
        if let Some((_,face))=surface(mouse)? && let Some(face)=source_face(face) && state.hidden[2].get(face)==Some(&0){
            picked=true;
            let adj=edge_map(&mesh);
            let seams=e.mesh_paint_int_column(object,"uv_seam",MeshAttributeDomain::Edge,true)?.unwrap_or_default();
            connected_faces(&mesh,&adj,&state.hidden[2],&seams,face,select,&mut state.flags[2]);
        }
    }else{
        let mut nearest=(25.0_f32.powi(2),None);
        for (i,&v) in positions.iter().enumerate(){
            let Some(i)=source_point(i)else{continue;};
            if state.hidden[0][i]!=0{continue;}
            let Some(p)=on_screen(v)else{continue;};
            let d=mouse.distance_squared(p);
            if d<nearest.0 && visible(p,v.into())?{nearest=(d,Some(i));}
        }
        if let Some(v)=nearest.1{
            picked=true;
            connected_verts(&mesh.edges,&vertex_map(&mesh),v,select,&mut state.flags[0]);
        }
    }
    if picked||!extend{
        e.mesh_paint_selection_flush(object,FACE,&mut state,&mesh.face_offsets,&mesh.corner_verts,&mesh.corner_edges,&mesh.edges)?;
    }
    Ok("FINISHED")
}
