use super::*;

#[derive(Clone, Copy)]
pub(super) enum ShapeChange { PushPull, Sphere, Shrink }

pub(super) fn reshape(e: &mut NativeEngine, k: &Kw, t: &Targets, kind: ShapeChange) -> Rna<&'static str> {
    for key in ["mirror", "use_proportional_edit", "snap"] {
        unsupported(k,key,json!(false))?;
    }
    let value=scalar(k,"value",0.)?;
    let work=prepare_edit(e,t)?;
    if work.is_empty(){return CANCELLED;}
    if value==0.{return FINISHED;}
    let center=k.get("center_override").map(|v| numbers(v,"center_override").map(DVec3::from_array)).transpose()?;
    if work.len()>1 && matches!(kind,ShapeChange::Sphere) {
        return Err(ShimError::unsupported(format!("'value={value}' for To Sphere across multiple edit meshes")));
    }
    let mut bounds=Bounds::default();
    if center.is_none() && !matches!(kind,ShapeChange::Shrink) {
        for m in &work {
            for (i,p) in m.coords.chunks_exact(3).enumerate() {
                if m.selected[i]!=0 && m.hidden[i]==0 {bounds.add(m.world.transform_point3(coords(p)));}
            }
        }
    }
    let Some(pivot)=center.or_else(||bounds.center()).or_else(||matches!(kind,ShapeChange::Shrink).then_some(DVec3::ZERO)) else {
        return CANCELLED;
    };
    for m in work {
        if let Some(key)=e.ptr(m.handle,"key")? {
            if e.value(m.object)?.int("shapenr")>1 || e.value(key)?.int("type")!=1 {
                return Err(ShimError::unsupported("reshape of a non-basis or absolute shape key"));
            }
        }
        let world=m.world;
        let local=inverse(world)?;
        let pivot=local.transform_point3(pivot);
        let radius=if matches!(kind,ShapeChange::Sphere) {
            let (sum,n)=m.coords.chunks_exact(3).enumerate()
                .filter(|(i,_)|m.selected[*i]!=0 && m.hidden[*i]==0)
                .fold((0.,0),|(radius,n),(_,p)|(radius+pivot.distance(coords(p)),n+1));
            sum/n as f64
        }else{0.};
        let local_normals=if matches!(kind,ShapeChange::Shrink) {
            shrink_normals(e,&m,flag(k,"use_even_offset")?,value)?
        }else{Vec::new()};
        apply_vertices(e,m,|vert,world_pos,selected| {
            if !selected{return Ok(None);}
            let p=local.transform_point3(world_pos);
            let d=p-pivot;
            let point=match kind {
                ShapeChange::Shrink=>p+local_normals[vert]*value,
                ShapeChange::PushPull=>p-d.normalize_or_zero()*value,
                ShapeChange::Sphere=>p.lerp(pivot+d.normalize_or_zero()*radius,value.clamp(0.,1.)),
            };
            Ok(Some(point))
        })?;
    }
    FINISHED
}

fn shrink_normals(e:&NativeEngine,m:&EditWork,even:bool,value:f64)->Rna<Vec<DVec3>>{
    let source=e.mesh_read(m.handle)?;
    let sel=e.mesh_edit_selection(m.object)?;
    let mut out=vec![DVec3::ZERO;source.positions.len()];
    let mut refs=vec![None;source.positions.len()];
    let face_normals=ba_core::dom::api_mesh_normals(&source,"FACE")?;
    for f in sel.domain_ids(2){
        let normal=DVec3::from_array(face_normals[f].map(f64::from));
        let loops=source.face_offsets[f] as usize..source.face_offsets[f+1] as usize;
        for l in loops.clone(){
            let prev=if l==loops.start{loops.end-1}else{l-1};
            let next=if l+1==loops.end{loops.start}else{l+1};
            let at=|l:usize| DVec3::from_array(source.positions[source.corner_verts[l] as usize].map(f64::from));
            let p=at(l);
            let a=(at(prev)-p).normalize_or_zero();
            let b=(at(next)-p).normalize_or_zero();
            let v=source.corner_verts[l] as usize;
            if even && refs[v].is_some_and(|n:DVec3|n.dot(normal)<1.-1e-6){
                return Err(ShimError::unsupported("'use_even_offset=true' at noncoplanar selected faces"));
            }
            refs[v]=Some(normal);
            out[v]+=normal*a.dot(b).clamp(-1.,1.).acos();
        }
    }
    for i in sel.domain_ids(0){
        if refs[i].is_none(){return Err(ShimError::unsupported(format!("'value={value}' needs a selected face at each transformed vertex")));}
        out[i]=out[i].normalize_or_zero();
    }
    Ok(out)
}
