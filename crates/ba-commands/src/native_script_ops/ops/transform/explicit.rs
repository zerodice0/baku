use super::*;
use crate::native_script_ops::ops::blender_random::{BlenderRandom, seed};
use glam::Vec3;

fn basis_shape_key(e: &NativeEngine, m: &EditWork) -> Rna<()> {
    if let Some(key) = e.ptr(m.handle, "key")?
        && (e.value(m.object)?.int("shapenr") > 1 || e.value(key)?.int("type") != 1)
    {
        return Err(ShimError::unsupported("non-basis or absolute mesh shape key"));
    }
    Ok(())
}

pub(super) fn random(e: &mut NativeEngine, k: &Kw, t: &Targets) -> Rna<&'static str> {
    let amount = scalar(k, "offset", 0.)? as f32;
    let uniform = scalar(k, "uniform", 0.)?.clamp(0.,1.) as f32;
    let normal = scalar(k, "normal", 0.)?.clamp(0.,1.) as f32;
    let seed = seed(k)?.min(10000);
    let work = prepare_edit(e,t)?;
    if work.is_empty() { return CANCELLED; }
    if amount == 0. { return FINISHED; }
    if work.len() > 1 { return Err(ShimError::unsupported(format!("'seed={seed}' across multiple edit meshes"))); }
    for mesh in work {
        basis_shape_key(e,&mesh)?;
        let inv = inverse(mesh.world)?;
        let mut rng = BlenderRandom::new(seed);
        let normals = if normal != 0. {
            ba_core::dom::api_mesh_normals(&e.mesh_read(mesh.handle)?, "POINT")?
        } else { Vec::new() };
        apply_vertices(e, mesh, |i, world, selected| {
            if !selected { return Ok(None); }
            let magnitude = uniform + (1.-uniform)*rng.probability();
            let z = 2. * rng.probability() - 1.;
            let r2 = 1. - z*z;
            let mut dir = if r2 > 0. {
                let (s,c) = (std::f32::consts::TAU * rng.probability()).sin_cos();
                let r = r2.sqrt();
                Vec3::new(r*c, r*s, z)
            } else { Vec3::Z };
            if normal != 0. {
                let n = Vec3::from_array(normals[i]).normalize_or_zero();
                if n != Vec3::ZERO {
                    let dot=dir.dot(n);
                    let n=if dot<0. {-n}else{n};
                    let angle=dot.abs().min(1.).acos();
                    if angle>1e-6 {
                        dir=(dir*((1.-normal)*angle).sin()+n*(normal*angle).sin())/angle.sin();
                    }
                }
            }
            Ok(Some((inv.transform_point3(world).as_vec3() + dir * (amount * magnitude)).as_dvec3()))
        })?;
    }
    FINISHED
}

pub(super) fn shear(e: &mut NativeEngine, k: &Kw, t: &Targets) -> Rna<&'static str> {
    let angle = scalar(k,"angle",0.)?;
    let axis = |name,default| -> Rna<usize> {
        Ok(match choice(k,name,default,&["X","Y","Z"])? {"X"=>0,"Y"=>1,_=>2})
    };
    let n = axis("orient_axis","Z")?;
    let to = axis("orient_axis_ortho","X")?;
    let work=prepare_edit(e,t)?;
    if work.is_empty() { return CANCELLED; }
    if angle == 0. { return FINISHED; }
    if n==to {
        return Err(ShimError::unsupported(format!("'orient_axis={}' and 'orient_axis_ortho={}' must be different", ["X","Y","Z"][n], ["X","Y","Z"][to])));
    }
    let options=Options::parse(Kind::Translate,k)?;
    unsupported(k,"use_proportional_edit",json!(false))?;
    let from=3-n-to;
    let sign=if (n+1)%3==to {-1.}else{1.};
    let factor=sign*angle.tan();
    let mut sum=DVec3::ZERO;
    let mut count=0;
    for m in &work {
        for (i,p) in m.coords.chunks_exact(3).enumerate() {
            if m.selected[i]!=0 && m.hidden[i]==0 {
                sum+=m.world.transform_point3(coords(p));
                count+=1;
            }
        }
    }
    if count==0 { return CANCELLED; }
    let center=sum/count as f64;
    for m in work {
        basis_shape_key(e,&m)?;
        let frame=orientation(e,t,m.object,&options,true)?;
        let local=inverse(m.world)?;
        let src=frame.inverse().row(from);
        let delta=frame.col(to)*factor;
        apply_vertices(e,m,|_,world,sel| Ok(sel.then(||local.transform_point3(world+delta*(world-center).dot(src)))))?;
    }
    FINISHED
}

pub(super) fn vert_slide(e: &mut NativeEngine, k: &Kw, t: &Targets) -> Rna<&'static str> {
    let value=scalar(k,"value",0.)?;
    let clamp = k.get("use_clamp").and_then(Value::as_bool).unwrap_or(true);
    let corrected = k.get("correct_uv").and_then(Value::as_bool).unwrap_or(true);
    let even=flag(k,"use_even")?;
    let flipped=flag(k,"flipped")?;
    let dir=DVec3::from_array(array(k,"direction",[0.;3])?);
    let value=if clamp {value.clamp(-1.,1.)}else{value};
    let work=prepare_edit(e,t)?;
    let mut changed=false;
    for m in work {
        let edges=e.foreach_get_ints(m.handle,"edges","vertices",2)?;
        let mut rails=vec![None;m.selected.len()];
        let mut ties=vec![false;m.selected.len()];
        for edge in edges.chunks_exact(2) {
            let [a,b]=[edge[0] as usize,edge[1] as usize];
            for (a,b) in [(a,b),(b,a)] {
                if m.selected[a]==0 || m.hidden[a]!=0 || m.hidden[b]!=0 { continue; }
                let d=coords(&m.coords[b*3..])-coords(&m.coords[a*3..]);
                let dot=m.world.transform_vector3(d).normalize_or_zero().dot(dir);
                if let Some((_,score))=rails[a] {
                    if dot < score {continue;}
                    if dot == score {ties[a]=true;continue;}
                }
                rails[a]=Some((d,dot));
                ties[a]=false;
            }
        }
        if !rails.iter().any(Option::is_some) {continue;}
        if value==0. && !even { changed=true; continue; }
        for name in ["mirror","snap"] {unsupported(k,name,json!(false))?;}
        if ties.contains(&true) {
            return Err(ShimError::unsupported(format!("'direction={dir}' does not choose a unique incident edge")));
        }
        if corrected && !e.mesh_read(m.handle)?.uv_maps.is_empty() {
            return Err(ShimError::unsupported("'correct_uv=true' requires UV reprojection for this mesh"));
        }
        basis_shape_key(e,&m)?;
        let inv=inverse(m.world)?;
        let first=rails.iter().flatten().next().unwrap().0.length();
        if even && rails.iter().flatten().any(|(d,_)| (d.length()-first).abs()>1e-6) {
            return Err(ShimError::unsupported("'use_even=true' needs a viewport reference vertex for unequal rails"));
        }
        let fraction=if even && flipped {1.-value}else{value};
        apply_vertices(e,m,|i,p,_|Ok(rails[i].map(|(d,_)|inv.transform_point3(p)+d*fraction)))?;
        changed=true;
    }
    if changed {FINISHED}else{CANCELLED}
}

