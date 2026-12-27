use super::*;

pub(super) fn circularize(e:&mut NativeEngine,k:&Kw,t:&Targets,_:&mut Vec<String>) -> Rna<&'static str> {
    let contract=choice(k,"fit_method","LEAST_SQUARE",&["LEAST_SQUARE","CONTRACT"])?=="CONTRACT";
    let factor=number(k,"factor",1.,0.,1.)?;
    let angle=number(k,"angle",0.,-std::f64::consts::TAU,std::f64::consts::TAU)?;
    let flatten=number(k,"flatten",1.,0.,1.)?;
    let radius=if flag(k,"use_custom_radius",false)? {number(k,"custom_radius",1.,0.,f32::MAX.into())?}else{0.};
    let regular=flag(k,"regular",true)?;
    let lock=k.get("lock").map_or(Ok([false;3]), |raw| -> Rna<[bool;3]> {
        let invalid=||ShimError::value(format!("'lock={raw}' expects three booleans"));
        let a=raw.as_array().filter(|a|a.len()==3).ok_or_else(invalid)?;
        Ok([a[0].as_bool().ok_or_else(invalid)?,a[1].as_bool().ok_or_else(invalid)?,a[2].as_bool().ok_or_else(invalid)?])
    })?;
    let objects=edit_objects(e,t)?;
    e.transaction(|e| {
        let mut applied=false;
        for object in objects {
            let state=e.mesh_edit_selection(object)?;
            if state.domain_ids(0).take(3).count()<3 {continue;}
            let axes=e.value(object)?.list("modifiers").filter(|m|m.ty()=="MirrorModifierData"
                && m.int("modifier.mode")&1!=0 && m.ptr("mirror_ob")==0 && m.int("flag")&(1<<7)==0)
                .fold(0,|axes,m|axes|m.int("flag"));
            let mirror=[3,4,5].map(|i|axes&(1<<i)!=0);
            let opts=ba_core::bmesh::CircularizeOptions {contract,factor,angle,flatten,radius,regular,lock,mirror};
            let mut mesh=e.bmesh_read(object)?;
            if !mesh.circularize_edit(&state,&opts).map_err(|err|ShimError::invalid(err.to_string()))? {continue;}
            e.mesh_write_edit_geometry(object,mesh,&state,false)?;
            applied=true;
        }
        if applied {DONE}else{CANCEL}
    })
}

pub(super) fn smooth(m:&mut Mesh,s:&EditSelection,k:&Kw)->Rna<bool>{
    let factor=number(k,"factor",0.,-10.,10.)?;
    let repeat=count(k,"repeat",1,1,1000)?;
    let enabled=[flag(k,"xaxis",true)?,flag(k,"yaxis",true)?,flag(k,"zaxis",true)?];
    let mut neighbors=vec![Vec::new();m.positions.len()];
    for &[a,b] in &m.edges{neighbors[a].push(b);neighbors[b].push(a);}
    let selected:Vec<_>=s.domain_ids(0).filter(|&i|!neighbors[i].is_empty()).collect();
    let mut out=Vec::with_capacity(selected.len());
    for _ in 0..repeat{
        out.clear();
        for &i in &selected{
            let mut p=neighbors[i].iter().map(|&n|m.positions[n]).sum::<Vec3>()/neighbors[i].len() as f32;
            let original=m.positions[i];
            p=original.lerp(p,factor);
            for axis in 0..3 {if !enabled[axis]{p[axis]=original[axis];}}
            out.push(p);
        }
        for (&i,&p) in selected.iter().zip(&out){m.positions[i]=p;}
    }
    Ok(true)
}
