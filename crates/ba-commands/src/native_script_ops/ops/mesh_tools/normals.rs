use super::*;

use super::super::transform::selected_normal_corner;
use ba_blend::mesh::{Mesh as Source, face_normal};
use ba_core::dom::{MeshAttributeDomain,MeshAttributeType,MeshAttributeValues};

const MIN_NORMAL_LENGTH_SQUARED: f32 = 1e-8;

fn geometric_normals(source: &Source) -> Rna<Vec<Vec3>> {
    (0..source.face_count()).map(|i| {
        face_normal(&source.positions, &source.corner_verts[loops(source,i)])
            .map(Vec3::from_array).map_err(|err|ShimError::value(err.to_string()))
    }).collect()
}

pub(super) fn write_fans(
    e:&mut NativeEngine,o:Handle,source:&Source,
    map:impl FnMut(&[usize],[f32;3])->Option<[f32;3]>,
)->Rna<()> {
    let packed=e.document().encoded_corner_normals(source).map_err(|err|ShimError::value(err.to_string()))?;
    if packed.is_none()&&source.custom_normals.is_some() {
        let mut rows=ba_core::dom::api_mesh_normals(source,"CORNER")?;
        source.edit_corner_normal_vectors(&mut rows,map).map_err(|err|ShimError::value(err.to_string()))?;
        return e.mesh_attribute_set(o,"custom_normal",MeshAttributeDomain::Corner,
            MeshAttributeType::FloatVector,MeshAttributeValues::Floats(rows.as_flattened()));
    }
    let mut slots=packed.unwrap_or_else(||vec![[0;2];source.corner_verts.len()]);
    source.edit_corner_normal_fans(&mut slots,map).map_err(|err|ShimError::value(err.to_string()))?;
    e.mesh_set_packed_corner_normals(o,&slots)
}

pub(super) fn normal_from_faces(e:&mut NativeEngine,k:&Kw,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    let keep=flag(k,"keep_sharp",false)?;
    for o in edit_objects(e,t)? {
        let Some(h)=e.ptr(o,"data")?else{continue};
        let source=e.mesh_read(h)?;
        let state=e.mesh_edit_selection(o)?;
        if state.domain_ids(2).next().is_none() {continue;}
        let mut sums=vec![Vec3::ZERO;source.positions.len()];
        let normal=geometric_normals(&source)?;
        for f in state.domain_ids(2) {
            let r=loops(&source,f);
            for l in r.clone() {
                let i=source.corner_verts[l] as usize;
                sums[i]+=normal[f]*angle(&source,&r,l);
            }
        }
        let mut eligible=vec![!keep;source.corner_verts.len()];
        if keep {
            for f in 0..source.face_count() {
                let r=loops(&source,f);
                for l in r.clone() {
                    let p=if l==r.start {r.end-1}else{l-1};
                    eligible[l]=[l,p].into_iter().any(|c| {
                        let edge=source.corner_edges[c] as usize;
                        state.flags[1][edge]!=0&&!source.sharp_edge.get(edge).copied().unwrap_or(false)
                    });
                }
            }
        }
        write_fans(e,o,&source,|fan,_| {
            if !fan.iter().any(|&c|eligible[c]) {return None;}
            sums[source.corner_verts[fan[0]] as usize].try_normalize().map(|n|n.to_array())
        })?;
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

/// Flip Normals with `only_clnors`: negate the custom normals of the selection.
pub(super) fn flip_custom(e:&mut NativeEngine,t:&Targets)->Rna<&'static str>{
    let mode=e.mesh_select_mode()?;
    for o in edit_objects(e,t)?{
        let Some(h)=e.ptr(o,"data")?else{continue};
        let state=e.mesh_edit_selection(o)?;
        if state.flags.iter().flatten().all(|&v|v==0) {continue;}
        let source=e.mesh_read(h)?;
        if source.custom_normals.is_none() {continue;}
        let mut selected=vec![false;source.corner_verts.len()];
        for f in 0..source.face_count() {
            for l in loops(&source,f) {selected[l]=selected_normal_corner(&source,&state,mode,f,l);}
        }
        write_fans(e,o,&source,|fan,n|fan.iter().any(|&c|selected[c]).then(||n.map(|v|-v)))?;
    }
    DONE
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

fn smooth_selection(m:&Source,s:&EditSelection,mode:u8)->Vec<bool> {
    let mut seed=vec![false;m.corner_verts.len()];
    if mode&4!=0&&mode&3!=0&&!s.history.is_empty() {
        let mut seen=vec![false;m.positions.len()];
        for &[domain,i] in &s.history {
            match domain {
                0=>seen[i]=true,
                1=>for v in m.edges[i] {seen[v as usize]=true;},
                _=>for c in loops(m,i) {seed[c]=seen[m.corner_verts[c] as usize];},
            }
        }
    }
    if !seed.contains(&true) {
        for i in 0..m.face_count() {
            for c in loops(m,i) {seed[c]=selected_normal_corner(m,s,mode,i,c);}
        }
    }
    seed
}

pub(super) fn average(e:&mut NativeEngine,k:&Kw,t:&Targets,smooth:bool)->Rna<&'static str>{
    let mode=e.mesh_select_mode()?;
    let kind=choice(k,"average_type","CUSTOM_NORMAL",&["CUSTOM_NORMAL","FACE_AREA","CORNER_ANGLE"])?;
    let factor=if smooth{number(k,"factor",0.5,0.,1.)?}else{1.};
    let weight=if smooth {50}else{count(k,"weight",50,1,100)?};
    let weight=match weight {1=>1./32767.,100=>32767.,w=> {
        let w=w as f32/50.;
        if (w-1.)*25.>1. {(w-1.)*25.}else{w}
    }};
    let threshold=if smooth{0.}else{number(k,"threshold",0.01,0.,10.)?};
    for o in edit_objects(e,t)?{
        let Some(h)=e.ptr(o,"data")?else{continue};
        let source=e.mesh_read(h)?;
        let state=e.mesh_edit_selection(o)?;
        let corners=if smooth||kind=="CUSTOM_NORMAL" {ba_core::dom::api_mesh_normals(&source,"CORNER")?}else{Vec::new()};
        if smooth {
            let seed=smooth_selection(&source,&state,mode);
            let mut sums=vec![Vec3::ZERO;source.positions.len()];
            for f in 0..source.face_count() {
                let r=loops(&source,f);
                let sum=corners[r.clone()].iter().copied().map(Vec3::from_array).sum::<Vec3>();
                for &v in &source.corner_verts[r] {sums[v as usize]+=sum;}
            }
            write_fans(e,o,&source,|fan,_| {
                if !fan.iter().any(|&c|seed[c]) {return None;}
                let c=fan[0];
                let sum=sums[source.corner_verts[c] as usize];
                if sum.length_squared()<MIN_NORMAL_LENGTH_SQUARED {return None;}
                let n=Vec3::from_array(corners[c]).lerp(sum.normalize_or_zero(),factor);
                (n.length_squared()>=MIN_NORMAL_LENGTH_SQUARED).then(||n.normalize_or_zero().to_array())
            })?;
            continue;
        }
        let normal=geometric_normals(&source)?;
        let mut faces=vec![0;source.corner_verts.len()];
        let mut measures=vec![1.;source.corner_verts.len()];
        for f in 0..source.face_count() {
            let r=loops(&source,f);
            faces[r.clone()].fill(f);
            if kind=="FACE_AREA" {
                let verts=&source.corner_verts[r.clone()];
                let mut area=Vec3::ZERO;
                for (&a,&b) in verts.iter().zip(verts.iter().cycle().skip(1)) {
                    area+=Vec3::from_array(source.positions[a as usize]).cross(Vec3::from_array(source.positions[b as usize]));
                }
                measures[r].fill(2./area.length());
            }else if kind=="CORNER_ANGLE" {
                for c in r.clone() {measures[c]=1./angle(&source,&r,c);}
            }
        }
        let mut order=Vec::new();
        write_fans(e,o,&source,|fan,_| {
            let c=fan[0];
            if state.flags[0][source.corner_verts[c] as usize]==0 {return None;}
            if fan.len()==1 {return Some(normal[faces[c]].to_array());}
            order.clear();
            order.extend_from_slice(fan);
            order.sort_unstable_by(|&a,&b|measures[a].total_cmp(&measures[b]));
            let mut previous=measures[order[0]];
            let mut rank=0;
            let mut sum=Vec3::ZERO;
            for &c in &order {
                let value=measures[c];
                if (value-previous).abs()>threshold {rank+=1;previous=value;}
                let n=if kind=="CUSTOM_NORMAL" {Vec3::from_array(corners[c])}else{normal[faces[c]]};
                sum+=n*(value.recip()/weight.powi(rank));
            }
            Some(if sum.length_squared()>=MIN_NORMAL_LENGTH_SQUARED {sum.normalize_or_zero().to_array()}else{[0.;3]})
        })?;
    }
    DONE
}

pub(super) fn tools(e:&mut NativeEngine,k:&Kw,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    const CLNORS_VALID_VEC_LEN: f32 = 1e-6;
    let action=choice(k,"mode","COPY",&["COPY","PASTE","ADD","MULTIPLY","RESET"])?;
    let absolute=flag(k,"absolute",false)?;
    let mode=e.mesh_select_mode()?;
    let tools=e.ptr(t.scene(e)?,"tool_settings")?.ok_or_else(||ShimError::missing("Scene.tool_settings"))?;
    let mut copied=false;
    for o in edit_objects(e,t)?{
        let Some(h)=e.ptr(o,"data")?else{continue};
        let source=e.mesh_read(h)?;
        if source.corner_verts.is_empty() {continue;}
        let state=e.mesh_edit_selection(o)?;
        let mut out=ba_core::dom::api_mesh_normals(&source,"CORNER")?;
        let selected:Vec<_>=(0..source.face_count())
            .flat_map(|f|loops(&source,f).map(move|l|(f,l)))
            .filter(|&(f,l)|selected_normal_corner(&source,&state,mode,f,l))
            .map(|(_,l)|l).collect();
        let mut clipboard=Vec3::from_array(e.value(tools)?.floats::<3>("normal_vector"));
        let stored=clipboard;
        match action {
            "COPY"=>{
                let faces=state.domain_ids(2).count();
                let verts=state.domain_ids(0).count();
                if faces==0 && verts==0 {continue;}
                if copied || (faces!=1 && selected.len()!=1 && verts!=1) {
                    use ba_core::dom::{BA_ERR_BLENDER,RNA_ERROR};
                    return Err(ShimError::new(BA_ERR_BLENDER,RNA_ERROR,
                        "Error: Can only copy one custom normal, vertex normal or face normal".into()));
                }
                let normal=|l:usize|Vec3::from_array(out[l]);
                if selected.len()==1 {
                    clipboard=normal(selected[0]);
                } else if faces==1 {
                    let f=state.domain_ids(2).next().unwrap();
                    clipboard=geometric_normals(&source)?[f];
                } else if let Some(&first)=selected.first()
                    && selected.iter().all(|&l|normal(l).abs_diff_eq(normal(first),1e-4)) {
                    clipboard=normal(first);
                } else {
                    continue;
                }
                copied=true;
            }
            "PASTE"=>{
                let mut paste=true;
                if !absolute {
                    let length=clipboard.length();
                    clipboard=clipboard.normalize_or_zero();
                    paste=length>=CLNORS_VALID_VEC_LEN;
                }
                if paste {
                    for &l in &selected {
                        out[l]=if absolute {
                            let v=clipboard-Vec3::from_array(source.positions[source.corner_verts[l] as usize]);
                            if v.length()<CLNORS_VALID_VEC_LEN {out[l]} else {v.normalize().to_array()}
                        } else {clipboard.to_array()};
                    }
                }
            }
            "RESET"=>{
                clipboard=Vec3::ZERO;
                for &l in &selected {out[l]=[0.;3];}
            }
            _=>{
                for &l in &selected {
                    let current=Vec3::from_array(out[l]);
                    let v=if action=="ADD" {current+clipboard} else {current*clipboard};
                    if v.length()>=CLNORS_VALID_VEC_LEN {out[l]=v.normalize().to_array();}
                }
            }
        }
        if clipboard!=stored {
            e.set_json(tools,"normal_vector",json!(clipboard.to_array()))?;
        }
        write_normals(e,o,&source,&out)?;
    }
    DONE
}
