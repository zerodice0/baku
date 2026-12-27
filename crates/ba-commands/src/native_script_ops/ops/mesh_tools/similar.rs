use super::*;
use ba_core::bmesh::attrs::AttrElem;
use glam::Vec4;
use std::collections::HashSet;

const TYPES:[&[&str];3]=[
    &["VERT_NORMAL","VERT_FACES","VERT_GROUPS","VERT_EDGES","VERT_CREASE"],
    &["EDGE_LENGTH","EDGE_DIR","EDGE_FACES","EDGE_FACE_ANGLE","EDGE_CREASE","EDGE_BEVEL","EDGE_SEAM","EDGE_SHARP","EDGE_FREESTYLE"],
    &["FACE_MATERIAL","FACE_AREA","FACE_SIDES","FACE_PERIMETER","FACE_NORMAL","FACE_COPLANAR","FACE_SMOOTH","FACE_FREESTYLE"],
];

#[derive(Clone,Copy)]
struct Feature(Vec4);

enum Metric {
    Counts(Vec<usize>),
    Scalars(Vec<Option<f32>>),
    Vectors(Vec<Feature>),
    Bits(Vec<bool>),
    Groups(Vec<String>),
    Materials(Vec<Option<Handle>>),
}

fn metric(e:&NativeEngine,o:Handle,m:Mesh,kind:&str)->Rna<(Mesh,Metric)> {
    let uses=||m.edit_edge_uses();
    let world=||object_world_dmat4(e,o).map(|m|m.as_mat4());
    let edge_column=|name| {
        let layer=m.attrs.edge_attrs.iter().find(|a|a.name==name);
        m.edges.iter().map(move |&[a,b]|layer.and_then(|l|l.values.get(&[a.min(b),a.max(b)])))
    };
    let floats=|v:Option<&AttrElem>|match v {Some(AttrElem::Float(f))=>Some(*f),_=>Some(0.)};
    let bit=|v:Option<&AttrElem>|matches!(v,Some(AttrElem::Bool(true)));
    let values=match kind {
        "VERT_FACES"|"VERT_EDGES"=> {
            let mut count=vec![0;m.positions.len()];
            if kind=="VERT_FACES" {
                for face in &m.faces {for c in &face.corners {count[c.vertex]+=1;}}
            }else{for row in &m.edges {for &v in row {count[v]+=1;}}}
            Metric::Counts(count)
        },
        "FACE_SIDES"=>Metric::Counts(m.faces.iter().map(|f|f.corners.len()).collect()),
        "EDGE_FACES"=> {
            let uses=uses();
            Metric::Counts(m.edges.iter().map(|&[a,b]|uses.get(&[a.min(b),a.max(b)]).map_or(0,Vec::len)).collect())
        },
        "VERT_CREASE"=>Metric::Scalars(m.attrs.point_attrs.iter().find(|a|a.name=="crease_vert")
            .map_or_else(||vec![Some(0.);m.positions.len()],|a|a.values.iter().map(|v|floats(Some(v))).collect())),
        "EDGE_CREASE"|"EDGE_BEVEL"=>Metric::Scalars(edge_column(if kind=="EDGE_CREASE" {"crease_edge"}else{"bevel_weight_edge"}).map(floats).collect()),
        "EDGE_SEAM"|"EDGE_SHARP"=> {
            let property=if kind=="EDGE_SEAM" {"use_seam"}else{"use_edge_sharp"};
            Metric::Bits(e.foreach_get_ints(o,"edges",property,1)?.into_iter().map(|v|v!=0).collect())
        },
        "EDGE_FREESTYLE"=>Metric::Bits(edge_column("freestyle_edge").map(bit).collect()),
        "FACE_FREESTYLE"=>Metric::Bits(m.attrs.face_attrs.iter().find(|l|l.name=="freestyle_face")
            .map_or_else(||vec![false;m.faces.len()],|a|a.values.iter().map(|v|bit(Some(v))).collect())),
        "FACE_SMOOTH"=>Metric::Bits(m.faces.iter().map(|f|f.smooth).collect()),
        "FACE_MATERIAL"=> {
            let slots=e.material_slots(o)?;
            Metric::Materials(m.faces.iter().map(|f|slots.get(f.material as usize).copied().flatten()).collect())
        },
        "VERT_GROUPS"=>Metric::Groups(e.mesh_vertex_group_names(o)?),
        "EDGE_LENGTH"|"EDGE_DIR"=> {
            let world=world()?;
            if kind=="EDGE_LENGTH" {
                Metric::Scalars(m.edges.iter().map(|&[a,b]| {
                    Some(world.transform_vector3(m.positions[a]).distance_squared(world.transform_vector3(m.positions[b])))
                }).collect())
            }else{
                Metric::Vectors(m.edges.iter().map(|&[a,b]|Feature((world.transform_point3(m.positions[a])
                    -world.transform_point3(m.positions[b])).normalize_or_zero().extend(0.))).collect())
            }
        },
        "FACE_AREA"|"FACE_PERIMETER"=> {
            let world=world()?;
            let p:Vec<_>=m.positions.iter().map(|&p|world.transform_vector3(p)).collect();
            Metric::Scalars(m.faces.iter().map(|f|Some(if kind=="FACE_AREA" {
                f.pairs().map(|(a,b)|p[a.vertex].cross(p[b.vertex])).sum::<Vec3>().length()*0.5
            }else{f.pairs().map(|(a,b)|p[a.vertex].distance(p[b.vertex])).sum()})).collect())
        },
        _=> {
            let world=world()?;
            let transform=world.inverse().transpose();
            let face=super::mesh_select::normals(&m);
            let normal=|n:Vec3|transform.transform_vector3(n).normalize_or_zero();
            match kind {
                "VERT_NORMAL"=> {
                    let mut sums=vec![Vec3::ZERO;m.positions.len()];
                    for (f,&n) in m.faces.iter().zip(&face) {
                        let n=n.normalize_or_zero();
                        for (i,c) in f.corners.iter().enumerate() {
                            let v=m.positions[c.vertex];
                            let a=m.positions[f.corners[(i+f.corners.len()-1)%f.corners.len()].vertex]-v;
                            let b=m.positions[f.corners[(i+1)%f.corners.len()].vertex]-v;
                            let angle=a.normalize_or_zero().dot(b.normalize_or_zero()).clamp(-1.,1.).acos();
                            sums[c.vertex]+=n*angle;
                        }
                    }
                    Metric::Vectors(sums.into_iter().zip(&m.positions).map(|(n,&p)|Feature(normal(n.try_normalize().unwrap_or(p)).extend(0.))).collect())
                },
                "EDGE_FACE_ANGLE"=> {
                    let uses=uses();
                    let face:Vec<_>=face.into_iter().map(normal).collect();
                    Metric::Scalars(m.edges.iter().map(|&[a,b]|match uses.get(&[a.min(b),a.max(b)]).map(Vec::as_slice) {
                        Some(&[(f,_),(g,_)])=>Some(angle(face[f],face[g])),_=>None,
                    }).collect())
                },
                _=>Metric::Vectors(face.into_iter().zip(&m.faces).map(|(n,f)| {
                    let n=normal(n);
                    let w=if kind=="FACE_COPLANAR" {-n.dot(world.transform_point3(m.positions[f.corners[0].vertex]))}else{0.};
                    Feature(n.extend(w))
                }).collect()),
            }
        },
    };
    Ok((m,values))
}

fn angle(a:Vec3,b:Vec3)->f32 {
    if a.dot(b)<0. {std::f32::consts::PI-2.*(0.5*(a+b).length()).min(1.).asin()}
    else{2.*(0.5*(a-b).length()).min(1.).asin()}
}

fn balance(points:&mut [Feature],axis:usize,dims:usize) {
    if points.len()<2 {return;}
    let (left,_,right)=points.select_nth_unstable_by(points.len()/2,|a,b|a.0[axis].total_cmp(&b.0[axis]));
    let next=(axis+1)%dims;
    balance(left,next,dims);balance(right,next,dims);
}

fn nearest(points:&[Feature],p:Vec4,axis:usize,dims:usize,best:&mut (f32,Vec4)) {
    if points.is_empty(){return;}
    let (left,row)=points.split_at(points.len()/2);
    let (mid,right)=row.split_first().unwrap();
    let d=mid.0-p;
    let ds=d.length_squared();
    if ds<best.0 {*best=(ds,mid.0);}
    let next=(axis+1)%dims;
    let (near,far)=if d[axis]>0. {(left,right)}else{(right,left)};
    nearest(near,p,next,dims,best);
    if d[axis]*d[axis]<best.0 {nearest(far,p,next,dims,best);}
}

pub(super) fn select(e:&mut NativeEngine,k:&Kw,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    let mode=e.mesh_select_mode()?;
    let allowed=TYPES[mode.trailing_zeros() as usize];
    let kind=if k.contains_key("type") {choice(k,"type",allowed[0],allowed)?}else{"VERT_NORMAL"};
    let d=if kind.starts_with("VERT_"){0}else if kind.starts_with("EDGE_"){1}else{2};
    if t.invoked() {return Ok("INTERFACE");}
    let compare=choice(k,"compare","EQUAL",&["EQUAL","GREATER","LESS"])?;
    let tools=e.ptr(t.scene(e)?,"tool_settings")?.ok_or_else(||ShimError::missing("Scene.tool_settings"))?;
    let settings=e.value(tools)?;
    let stored=settings.field("select_thresh").is_some();
    let threshold=number(k,"threshold",if stored {settings.float("select_thresh") as f64} else {0.01},0.,100000.)?;
    if stored&&k.contains_key("threshold") {e.set_select_threshold(tools,threshold)?;}
    let mut objects=Vec::new();
    let mut count=HashSet::new();
    let mut numbers=Vec::new();
    let mut points=Vec::new();
    let mut bits=0u8;
    let mut names=HashSet::new();
    let mut materials=HashSet::new();
    let mut selected=false;
    for o in edit_objects(e,t)? {
        let s=e.mesh_edit_selection(o)?;
        let (m,metric)=metric(e,o,e.bmesh_read(o)?,kind)?;
        for i in s.domain_ids(d) {
            selected=true;
            match &metric {
                Metric::Counts(values)=>{count.insert(values[i]);},
                Metric::Scalars(values)=>{if let Some(f)=values[i] {numbers.push(f);}},
                Metric::Vectors(values)=>{points.push(values[i]);if kind=="EDGE_DIR" {points.push(Feature(-values[i].0));}},
                Metric::Bits(values)=>bits|=1<<usize::from(values[i]),
                Metric::Groups(groups)=> {
                    if let Some(row)=m.attrs.vertex_weights.get(i) {names.extend(row.iter().filter(|&&(_,w)|w>0.).filter_map(|&(g,_)|groups.get(g as usize)).cloned());}
                },
                Metric::Materials(values)=>{if let Some(h)=values[i] {materials.insert(h);}},
            }
        }
        objects.push((o,m,s,metric));
    }
    if !selected {return CANCEL;}
    numbers.sort_unstable_by(f32::total_cmp);
    numbers.dedup();
    let dims=if kind=="FACE_COPLANAR" {4}else{3};
    balance(&mut points,0,dims);
    let angular=threshold*std::f32::consts::PI;
    let extrema=(count.iter().min().copied(),count.iter().max().copied());
    let scalar=|value:f32|match compare {
        "GREATER" if kind!="EDGE_FACE_ANGLE"=>numbers.first().is_some_and(|&p|value-p+threshold>=0.),
        // Blender looks for the largest value from `FLT_MAX`; every squared distance
        // overflows, the k-d tree finds nothing and no element matches.
        "LESS" if kind!="EDGE_FACE_ANGLE"=>false,
        _=> {
            let i=numbers.partition_point(|&p|p<value);
            numbers.get(i).into_iter().chain(i.checked_sub(1).and_then(|p|numbers.get(p))).any(|&p|(value-p).abs()<=threshold)
        },
    };
    for (o,m,mut s,metric) in objects {
        let mut changed=false;
        for i in 0..s.flags[d].len() {
            if s.flags[d][i]!=0 || s.hidden[d][i]!=0 {continue;}
            let on=match &metric {
                Metric::Counts(values)=>match compare {
                    "GREATER"=>extrema.0.is_some_and(|p|values[i]>p),
                    "LESS"=>extrema.1.is_some_and(|p|values[i]<p),
                    _=>count.contains(&values[i]),
                },
                Metric::Scalars(values)=>values[i].is_some_and(scalar),
                Metric::Vectors(values)=> {
                    let value=values[i].0;
                    let mut best=(f32::INFINITY,Vec4::ZERO);
                    nearest(&points,value,0,dims,&mut best);
                    best.0.is_finite() && (dims==3 || best.0.sqrt()<=threshold)
                        && angle(value.truncate(),best.1.truncate())<=angular
                },
                Metric::Bits(values)=>bits&(1<<usize::from(values[i]))!=0,
                Metric::Groups(groups)=>m.attrs.vertex_weights.get(i).is_some_and(|row|row.iter().any(|&(g,w)| {
                    w>0.&&groups.get(g as usize).is_some_and(|name|names.contains(name))
                })),
                Metric::Materials(values)=>values[i].is_some_and(|h|materials.contains(&h)),
            };
            if on {s.flags[d][i]=1;changed=true;}
        }
        if changed {
            if mode&(1<<d)!=0 {s.reconcile(&m,mode);}
            s.validate_history();
            e.mesh_write_edit_selection(o,&s)?;
        }
    }
    DONE
}
