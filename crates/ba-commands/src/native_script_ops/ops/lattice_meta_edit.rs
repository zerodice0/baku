//! Edit lattices and metaballs without requiring a viewport.
use super::{Handle, Map, NativeEngine, Op, Rna, ShimError, Targets, Value, choice, number};
use super::armature_edit::{CANCELLED, FINISHED, boolean, nested, reject_extra, translation};
use super::blender_random::{BlenderRandom, seed};

fn target(e:&NativeEngine,t:&Targets)->Rna<(Handle,Handle)>{
    let ob=t.active(e).ok_or_else(||ShimError::invalid("no active object"))?;
    let data=e.ptr(ob,"data")?.ok_or_else(||ShimError::invalid("object has no data"))?;
    Ok((ob,data))
}
fn editable(e:&NativeEngine,t:&Targets,mode:&str,kind:&str)->bool{
    mode=="EDIT"&&target(e,t).is_ok_and(|(o,h)|e.value(o).is_ok_and(|v|v.ptr("id.lib")==0)
        &&e.value(h).is_ok_and(|v|v.ty()==kind&&v.ptr("id.lib")==0))
}
fn lattice_poll(e:&NativeEngine,t:&Targets,mode:&str)->bool{editable(e,t,mode,"Lattice")}
fn meta_poll(e:&NativeEngine,t:&Targets,mode:&str)->bool{editable(e,t,mode,"MetaBall")}

fn action<'a>(k:&'a Map<String,Value>,random:bool)->Rna<&'a str>{
    if random{choice(k,"action","SELECT",&["SELECT","DESELECT"])}
    else{choice(k,"action","TOGGLE",&["SELECT","DESELECT","TOGGLE","INVERT"])}
}
fn picked(action:&str,selected:bool,toggle:bool)->bool{
    match action{"SELECT"=>true,"DESELECT"=>false,"INVERT"=>!selected,_=>toggle}
}
fn axis(k:&Map<String,Value>)->Rna<usize>{
    Ok(match choice(k,"axis","U",&["U","V","W"])?{"U"=>0,"V"=>1,_=>2})
}
fn lattice(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,op:&str)->Rna<&'static str>{
    let (_,h)=target(e,t)?;
    if op=="make_regular"{e.lattice_make_regular(h)?;return Ok(FINISHED)}
    let dims=e.apidata_lattice_dims(h)?;
    let [u,v,_]=dims;
    let count=dims.into_iter().product::<usize>();
    let index=|p:[usize;3]|p[0]+u*(p[1]+v*p[2]);
    let coord=|i:usize|[i%u,i/u%v,i/(u*v)];
    let value=e.value(h)?;
    let points:Vec<_>=value.array("def").take(count).map(|p|(p.floats::<3>("vec"),p.int("f1")&1!=0,p.int("hide")!=0)).collect();
    if points.len()!=count{return Err(ShimError::invalid("truncated lattice points"));}
    let mut output:Vec<_>=points.iter().map(|&(_,select,_)|(None,select)).collect();
    match op{
        "flip"=>{
            if value.ptr("key")!=0 {return Err(ShimError::unsupported("flipping lattice points with shape keys is not supported"));}
            let a=axis(k)?;
            for (i,(dst,_)) in output.iter_mut().enumerate(){
                let mut p=coord(i);p[a]=dims[a]-1-p[a];
                let mut source=points[index(p)].0;source[a]=-source[a];*dst=Some(source);
            }
        }
        "select_all"=>{
            let a=action(k,false)?;
            let toggle=!points.iter().any(|&(_,s,h)|s&&!h);
            for ((_,out),(_,selected,hidden)) in output.iter_mut().zip(&points){if !hidden{*out=picked(a,*selected,toggle);}}
        }
        "select_random"=>{
            let ratio=number(k,"ratio",0.5,0.,1.)?;
            let on=action(k,true)?=="SELECT";
            let mut visible:Vec<_>=points.iter().enumerate().filter_map(|(i,&(_,_,hidden))|(!hidden).then_some(i)).collect();
            let count=(visible.len() as f32*ratio) as usize;
            BlenderRandom::new(seed(k)?).shuffle(&mut visible);
            for &i in &visible[..count]{output[i].1=on;}
        }
        "select_more"|"select_less"=>{
            let more=op=="select_more";
            for (i,(_,dst)) in output.iter_mut().enumerate(){
                if points[i].2{continue}
                let xyz=coord(i);
                let neighbors=(0..3).flat_map(|d|[-1,1].into_iter().filter_map(move |delta|{
                    let mut p=xyz;
                    p[d]=p[d].checked_add_signed(delta)?;
                    (p[d]<dims[d]).then(||index(p))
                }));
                *dst=if more{points[i].1||neighbors.filter(|&n|!points[n].2).any(|n|points[n].1)}
                    else{points[i].1&&neighbors.filter(|&n|!points[n].2).all(|n|points[n].1)};
            }
        }
        "select_mirror"=>{
            let a=match k.get("axis"){
                None=>[true,false,false],
                Some(Value::Array(names))=>{
                    let mut a=[false;3];
                    for name in names{let j=match name.as_str(){Some("X")=>0,Some("Y")=>1,Some("Z")=>2,_=>return Err(ShimError::value(format!("invalid 'axis' = {name}")))};a[j]=true;}
                    a
                }
                Some(v)=>return Err(ShimError::value(format!("'axis' expects a set of lattice axes, got {v}"))),
            };
            let extend=boolean(k,"extend",false)?;
            if !extend {for (_,s) in &mut output{*s=false;}}
            for (i,&(_,chosen,hidden)) in points.iter().enumerate(){
                if !chosen||hidden{continue}
                for d in 0..3{if a[d]{let mut xyz=coord(i);xyz[d]=dims[d]-1-xyz[d];let j=index(xyz);if !points[j].2{output[j].1=true;}}}
            }
        }
        "select_ungrouped"=>{
            if value.ptr("dvert")==0{return Err(ShimError::value("No weights/vertex groups on object(s)"));}
            let extend=boolean(k,"extend",false)?;
            for (i,row) in value.array("dvert").take(count).enumerate(){if !points[i].2{output[i].1=row.int("totweight")==0||(extend&&points[i].1);}}
        }
        _=>unreachable!(),
    }
    e.lattice_write_edit_points(h,&output)?;
    Ok(FINISHED)
}
fn meta(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,op:&str)->Rna<&'static str>{
    let (ob,h)=target(e,t)?;
    let elems=e.collection_items(h,"elements")?;
    let state=elems.iter().map(|&el|e.value(el).map(|v|(el,v.int("flag")))).collect::<Rna<Vec<_>>>()?;
    let mut writes=Vec::new();let mut duplicates=Vec::new();let mut removes=Vec::new();
    let is_selected=|flag:i64|flag&9==1;
    let toggle=!state.iter().any(|&(_,flag)|is_selected(flag));
    let translation=if op=="duplicate_move"{
        reject_extra(&nested(k,"MBALL_OT_duplicate_metaelems")?,&[])?;
        let world=super::mesh_edit::object_world_dmat4(e,ob)?;
        if world.determinant()==0.{return Err(ShimError::value("metaball transform is singular"));}
        world.inverse().transform_vector3(translation(k)?.as_dvec3()).as_vec3().to_array()
    }else{[0.;3]};
    let select=boolean(k,"select",true)?;
    let unselected=boolean(k,"unselected",false)?;
    let _confirm=boolean(k,"confirm",true)?;
    let action=if op.starts_with("select_")&&op!="select_similar"{action(k,op=="select_random_metaelems")?}else{""};
    let mut rng=BlenderRandom::hashed(seed(k)?);
    let ratio=number(k,"ratio",0.5,0.,1.)?;
    let kind=choice(k,"type","TYPE",&["TYPE","RADIUS","STIFFNESS","ROTATION"])?;
    let threshold=number(k,"threshold",0.1,0.,1.)?;
    for &(el,flag) in &state{
        let selected=is_selected(flag);
        let hidden=flag&8!=0;
        let mut next=flag;
        match op{
            "delete_metaelems" if selected=>removes.push(el),
            "duplicate_metaelems"|"duplicate_move" if selected=>{duplicates.push((el,translation));next&=!1;}
            "hide_metaelems" if !hidden&&selected!=unselected=>next|=8,
            "reveal_metaelems" if hidden=>next=(next&!9)|i64::from(select),
            "select_all" if !hidden=>next=(next&!1)|i64::from(picked(action,selected,toggle)),
            // Blender skips a fully selected ball, and draws for hidden elements too.
            "select_random_metaelems" if state.iter().any(|&(_,f)|f&1==0)=>{if rng.probability()<ratio{next=(next&!1)|i64::from(action=="SELECT");}}
            "select_similar" if !hidden&&!selected=>{
                let a=e.value(el)?;
                for &(other,f) in &state {
                    if !is_selected(f){continue}
                    let b=e.value(other)?;
                    let matches=match kind {
                        "TYPE"=>a.int("type")==b.int("type"),
                        "RADIUS"=>(a.float("rad")-b.float("rad")).abs()<=threshold,
                        "STIFFNESS"=>(a.float("s")-b.float("s")).abs()<=threshold,
                        _=>{
                            let q=a.floats::<4>("quat");let r=b.floats::<4>("quat");
                            let dot=q.into_iter().zip(r).map(|(q,r)|q*r).sum::<f32>().abs().min(1.);
                            2.*dot.acos()<=threshold*std::f32::consts::PI
                        }
                    };
                    if matches{next|=1;break}
                }
            }
            _=>()
        }
        if next!=flag{writes.push((el,next));}
    }
    if writes.is_empty()&&duplicates.is_empty()&&removes.is_empty()&&op=="delete_metaelems"{return Ok(CANCELLED)}
    duplicates.reverse();
    e.mball_edit_elements(h,&writes,&removes,&duplicates)?;
    Ok(FINISHED)
}
macro_rules! ops{
    ($($ns:literal $id:literal => [$($key:literal),*] $poll:ident $f:ident;)*)=>{
        pub(super) const OPS:&[Op]=&[$(Op{id:concat!($ns,".",$id),keys:&[$($key),*],poll:$poll,run:|e,k,t,_|$f(e,k,t,$id)}),*];
    };
}
ops!{
    "lattice" "flip"=>["axis"] lattice_poll lattice;
    "lattice" "make_regular"=>[] lattice_poll lattice;
    "lattice" "select_all"=>["action"] lattice_poll lattice;
    "lattice" "select_random"=>["ratio","seed","action"] lattice_poll lattice;
    "lattice" "select_less"=>[] lattice_poll lattice;
    "lattice" "select_more"=>[] lattice_poll lattice;
    "lattice" "select_mirror"=>["axis","extend"] lattice_poll lattice;
    "lattice" "select_ungrouped"=>["extend"] lattice_poll lattice;
    "mball" "delete_metaelems"=>["confirm"] meta_poll meta;
    "mball" "duplicate_metaelems"=>[] meta_poll meta;
    "mball" "duplicate_move"=>["MBALL_OT_duplicate_metaelems","TRANSFORM_OT_translate"] meta_poll meta;
    "mball" "hide_metaelems"=>["unselected"] meta_poll meta;
    "mball" "reveal_metaelems"=>["select"] meta_poll meta;
    "mball" "select_all"=>["action"] meta_poll meta;
    "mball" "select_random_metaelems"=>["ratio","seed","action"] meta_poll meta;
    "mball" "select_similar"=>["type","threshold"] meta_poll meta;
}
