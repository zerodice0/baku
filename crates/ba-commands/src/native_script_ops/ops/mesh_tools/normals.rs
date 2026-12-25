use super::*;

use super::super::transform::selected_normal_corner;

pub(super) fn normal_from_faces(e:&mut NativeEngine,k:&Kw,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    let keep=flag(k,"keep_sharp",false)?;
    for o in edit_objects(e,t)? {
        let Some(h)=e.ptr(o,"data")?else{continue};
        let source=e.mesh_read(h)?;
        let state=e.mesh_edit_selection(o)?;
        if keep && source.sharp_edge.iter().any(|&v|v) {
            return Err(ShimError::unsupported("'keep_sharp=true' on explicitly sharp edges"));
        }
        let mut sums=vec![Vec3::ZERO;source.positions.len()];
        let normal=ba_core::dom::api_mesh_normals(&source,"FACE")?;
        for f in state.domain_ids(2) {
            let r=loops(&source,f);
            for l in r.clone() {
                let i=source.corner_verts[l] as usize;
                sums[i]+=Vec3::from_array(normal[f])*angle(&source,&r,l);
            }
        }
        let mut out=ba_core::dom::api_mesh_normals(&source,"CORNER")?;
        for (v,&i) in out.iter_mut().zip(&source.corner_verts) {
            if let Some(n)=sums[i as usize].try_normalize(){*v=n.to_array();}
        }
        write_normals(e,o,&source,&out)?;
    }
    DONE
}

fn loops(m:&ba_blend::mesh::Mesh,f:usize)->std::ops::Range<usize>{m.face_offsets[f] as usize..m.face_offsets[f+1] as usize}
fn angle(m:&ba_blend::mesh::Mesh,r:&std::ops::Range<usize>,l:usize)->f32{
    let p=|j:usize|Vec3::from_array(m.positions[m.corner_verts[j] as usize]);
    let prev=if l==r.start{r.end-1}else{l-1};
    let next=if l+1==r.end{r.start}else{l+1};
    (p(prev)-p(l)).normalize_or_zero().dot((p(next)-p(l)).normalize_or_zero()).clamp(-1.,1.).acos()
}

pub(super) fn split_merge(e:&mut NativeEngine,t:&Targets,split:bool)->Rna<&'static str>{
    for o in edit_objects(e,t)?{
        let Some(h)=e.ptr(o,"data")?else{continue};
        let state=e.mesh_edit_selection(o)?;
        let mut source=e.mesh_read(h)?;
        let normal=ba_core::dom::api_mesh_normals(&source,"CORNER")?;
        let mut sharp=e.foreach_get_ints(h,"edges","use_edge_sharp",1)?;
        let mut changed=false;
        for i in state.domain_ids(1){let v=i32::from(split);changed|=sharp[i]!=v;sharp[i]=v;}
        if changed{e.foreach_set_ints(h,"edges","use_edge_sharp",&sharp)?;}
        if !split{
            let mut smooth=e.foreach_get_ints(h,"polygons","use_smooth",1)?;
            let mut changed=false;
            for f in state.domain_ids(2){changed|=smooth[f]==0;smooth[f]=1;}
            if changed{e.foreach_set_ints(h,"polygons","use_smooth",&smooth)?;}
        }
        source=e.mesh_read(h)?;
        let mut output=if source.custom_normals.is_some(){normal.clone()}else{vec![[0.;3];source.corner_verts.len()]};
        if !split {
            let mut sums=vec![(Vec3::ZERO,0);source.positions.len()];
            for f in state.domain_ids(2) {
                for l in loops(&source,f) {
                    let (direction,n)=&mut sums[source.corner_verts[l] as usize];
                    *direction+=Vec3::from_array(normal[l]);
                    *n+=1;
                }
            }
            for (l,&v) in source.corner_verts.iter().enumerate() {
                let (direction,n)=sums[v as usize];
                if n>1 {output[l]=direction.normalize_or_zero().to_array();}
            }
        }
        write_normals(e,o,&source,&output)?;
    }
    DONE
}

pub(super) fn average(e:&mut NativeEngine,k:&Kw,t:&Targets,smooth:bool)->Rna<&'static str>{
    let mode=e.mesh_select_mode()?;
    let kind=choice(k,"average_type","CUSTOM_NORMAL",&["CUSTOM_NORMAL","FACE_AREA","CORNER_ANGLE"])?;
    let factor=if smooth{number(k,"factor",0.5,0.,1.)?}else{1.};
    if !smooth {
        unsupported(k,"weight",json!(50))?;
        unsupported(k,"threshold",json!(0.01))?;
        if kind!="CUSTOM_NORMAL" {
            return Err(ShimError::unsupported(format!("'average_type={kind}' requires Blender's normal-fan weighting")));
        }
    }
    for o in edit_objects(e,t)?{
        let Some(h)=e.ptr(o,"data")?else{continue};
        let source=e.mesh_read(h)?;
        let state=e.mesh_edit_selection(o)?;
        let mut out=ba_core::dom::api_mesh_normals(&source,"CORNER")?;
        let mut sums=vec![Vec3::ZERO;source.positions.len()];
        for (l,&i) in source.corner_verts.iter().enumerate(){
            if state.flags[0][i as usize]!=0{sums[i as usize]+=Vec3::from_array(out[l]);}
        }
        for f in 0..source.face_count(){
            for l in loops(&source,f){
                let i=source.corner_verts[l] as usize;
                if state.flags[0][i]!=0 && (!smooth || selected_normal_corner(&source,&state,mode,f,l)) {
                    if let Some(mean)=sums[i].try_normalize(){
                        out[l]=Vec3::from_array(out[l]).lerp(mean,factor).normalize_or_zero().to_array();
                    }
                }
            }
        }
        write_normals(e,o,&source,&out)?;
    }
    DONE
}

pub(super) fn tools(e:&mut NativeEngine,k:&Kw,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let action=choice(k,"mode","COPY",&["COPY","PASTE","ADD","MULTIPLY","RESET"])?;
    if action!="RESET"{return Err(ShimError::unsupported(format!("'mode={action}' requires Blender's normal clipboard")));}
    let mode=e.mesh_select_mode()?;
    for o in edit_objects(e,t)?{
        let Some(h)=e.ptr(o,"data")?else{continue};
        let source=e.mesh_read(h)?;
        let state=e.mesh_edit_selection(o)?;
        let mut out=ba_core::dom::api_mesh_normals(&source,"CORNER")?;
        for f in 0..source.face_count(){
            for l in loops(&source,f){if selected_normal_corner(&source,&state,mode,f,l){out[l]=[0.;3];}}
        }
        write_normals(e,o,&source,&out)?;
    }
    DONE
}
