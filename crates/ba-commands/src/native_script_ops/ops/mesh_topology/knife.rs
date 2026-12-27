use super::{view::{self, Projection}, *};
use ba_core::{
    bmesh::{EditSelection,KnifeGesture,Mesh},
    dom::geom::bvh::{RayHit,TriBvh},
};
use glam::{Mat4,Vec2};

#[derive(Clone,Copy)]
struct Input { xy: Vec2, midpoint: bool, bypass: bool }

struct Cage {
    object: Handle,
    mesh: Mesh,
    state: EditSelection,
    coordinates: Option<Vec<[f32;3]>>,
    world: Mat4,
    surface: TriBvh,
    faces: Vec<usize>,
}

impl Cage {
    fn read(e: &NativeEngine, t: &Targets) -> Rna<Vec<Self>> {
        edit_objects(e,t)?.into_iter().map(|object| {
            let columns=e.mesh_read_columns(object)?;
            let coordinates=e.object_edit_cage_positions(object,&columns)?;
            let mesh=e.bmesh_read(object)?;
            let state=e.mesh_edit_selection(object)?;
            let world=object_world_dmat4(e,object)?.as_mat4();
            let (surface,faces)=mesh.knife_surface(&state,coordinates.as_deref(),world)
                .map_err(|err| ShimError::invalid(err.to_string()))?;
            Ok(Self {object,mesh,state,coordinates,world,surface,faces})
        }).collect()
    }
    fn position(&self, v: usize) -> Vec3 {
        self.world.transform_point3(self.coordinates.as_ref().map_or(self.mesh.positions[v],|c| Vec3::from_array(c[v])))
    }
}

fn point64(p:Vec3)->[f64;3] { p.to_array().map(f64::from) }
fn point32(p:[f64;3])->Vec3 { Vec3::from_array(p.map(|v| v as f32)) }

fn clipped(view:&Projection,p:Vec3)->bool {
    let q=view.matrix*p.extend(1.0);
    !q.is_finite() || q.w<=0.0 || q.z < -q.w || q.z > q.w
}

fn front<'a>(cages:&'a [Cage], view:&Projection, clip:&view::ViewClip, xy:Vec2) -> Option<(&'a Cage,RayHit)> {
    let (o,d,end)=clip.ray_segment(view,xy)?;
    let (o,d)=(point64(o),point64(d));
    let mut closest=None;
    let mut limit=f64::from(end);
    for cage in cages {
        if let Some(hit)=cage.surface.raycast(o,d,limit) && !clipped(view,point32(hit.point)) {
            limit=hit.t;
            closest=Some((cage,hit));
        }
    }
    closest
}

fn snap(cages:&[Cage], view:&Projection, clip:&view::ViewClip, input:Input, axis:Option<[Vec2;2]>, only:bool) -> Vec2 {
    if input.bypass { return input.xy; }
    let Some((cage,hit))=front(cages,view,clip,input.xy) else { return input.xy; };
    let f=cage.faces[hit.triangle as usize];
    if only && cage.state.flags[2][f]==0 { return input.xy; }
    let face=&cage.mesh.faces[f];
    let mut edge=None;
    let mut best=100.0f32;
    for (a,b) in face.corners.iter().zip(face.corners.iter().cycle().skip(1)) {
        let positions=[a.vertex,b.vertex].map(|v| cage.position(v));
        let [a,b]=positions.map(|p| view.screen(p));
        let segment=b-a;
        if segment==Vec2::ZERO { continue; }
        let t=if let Some([o,v])=axis {
            let denom=v.perp_dot(segment);
            if denom.abs()<=f32::EPSILON { continue; }
            (a-o).perp_dot(v)/denom
        } else { ((input.xy-a).dot(segment)/segment.length_squared()).clamp(0.0,1.0) };
        if !(0.0..=1.0).contains(&t) { continue; }
        let p=a+t*segment;
        let distance=input.xy.distance_squared(p);
        if distance<best {
            best=distance;
            edge=Some(([a,b],positions,p));
        }
    }
    let Some((screen,world,nearest))=edge else { return input.xy; };
    let p=if input.midpoint { view.screen(world[0].lerp(world[1],0.5)) } else { nearest };
    screen.into_iter().zip(world).filter(|&(s,w)| s.distance_squared(p)<81.0 && !clipped(view,w) && clip.contains(w)
        && axis.is_none_or(|[o,v]| (s-o).perp_dot(v).abs()<=0.5))
        .min_by(|(a,_),(b,_)| a.distance_squared(p).total_cmp(&b.distance_squared(p)))
        .map_or(p,|(s,_)| s)
}

pub(super) fn tool(e: &mut NativeEngine, k: &Kw, t: &Targets) -> Rna<&'static str> {
    let Some(event) = t.member_value("event") else { return Ok("PASS_THROUGH"); };
    let input=|value:&Value,xy| {
        let pressed=|key| value.get(key).or_else(|| event.get(key)).and_then(Value::as_bool).unwrap_or(false);
        Input {xy,midpoint:pressed("shift"),bypass:pressed("ctrl")}
    };
    let read=|v:&Value| {
        let c=|key| v.get(key).and_then(Value::as_f64).map(|x|x as f32).filter(|x| x.is_finite());
        let xy=c("x").zip(c("y")).map(|(x,y)| Vec2::new(x,y))
            .ok_or_else(|| ShimError::value("Knife event points require finite x and y"))?;
        Ok::<_,ShimError>(input(v,xy))
    };
    let mut paths=vec![Vec::new()];
    if let Some(points)=event.get("path") {
        let points=points.as_array().ok_or_else(|| ShimError::value("Knife event path expects points"))?;
        for p in points {
            if p.get("start").and_then(Value::as_bool)==Some(true) && !paths.last().unwrap().is_empty() {
                paths.push(Vec::new());
            }
            paths.last_mut().unwrap().push(read(p)?);
        }
    } else if let Some((a,b))=view::mouse(t,false).zip(view::mouse(t,true)) {
        paths[0].extend([input(event,a),input(event,b)]);
    }
    paths.retain(|path| path.len()>=2);
    if paths.is_empty() { return Ok("PASS_THROUGH"); }
    let angles = choice(k,"angle_snapping","NONE",&["NONE","SCREEN","RELATIVE"])?;
    choice(k,"visible_measurements","NONE",&["NONE","BOTH","DISTANCE","ANGLE"])?;
    let degrees = f64::to_radians;
    let step = number(k,"angle_snapping_increment",degrees(30.0),degrees(0.0),degrees(180.0))?;
    let projection=Projection::read(e,t)?;
    let clip=view::ViewClip::read(e,t)?;
    let cages=Cage::read(e,t)?;
    let only=flag(k,"only_selected",false)?;
    let mut snapped=Vec::with_capacity(paths.len());
    let mut midpoints=Vec::with_capacity(paths.len());
    for path in paths {
        midpoints.push(path.iter().map(|p|p.midpoint).collect());
        let mut output=Vec::<Vec2>::with_capacity(path.len());
        for mut point in path {
            let mut axis=None;
            if angles!="NONE" && step!=0.0 && let Some(&start)=output.last() {
                let delta:Vec2=point.xy-start;
                if delta!=Vec2::ZERO {
                    let angle=delta.y.atan2(delta.x);
                    let base=if angles=="SCREEN" { Some(0.) }
                        else if output.len()>1 { let d=start-output[output.len()-2]; Some(d.y.atan2(d.x)) }
                        else { None };
                    if let Some(base)=base {
                        let v=Vec2::from_angle(base+((angle-base)/step).round()*step);
                        point.xy=start+v*delta.length();
                        axis=Some([start,v]);
                    }
                }
            }
            output.push(snap(&cages,&projection,&clip,point,axis,only));
        }
        snapped.push(output);
    }
    apply(e,cages,&projection,&clip,&snapped,Some(&midpoints),!flag(k,"use_occlude_geometry",true)?,only,false)
}

fn outline_paths(mesh:&ba_blend::mesh::Mesh,mut xy:impl FnMut(i32)->Rna<Vec2>,paths:&mut Vec<Vec<Vec2>>) -> Rna<()> {
    let mut face_count = vec![0;mesh.edges.len()];
    for &edge in &mesh.corner_edges { face_count[edge as usize] += 1; }
    for kind in [0,1] {
        let mut edges = vec![Vec::new();mesh.positions.len()];
        for (i, &[a,b]) in mesh.edges.iter().enumerate() {
            if face_count[i] == kind { edges[a as usize].push(i); edges[b as usize].push(i); }
        }
        let mut used = vec![false;mesh.edges.len()];
        for (i, &[a,b]) in mesh.edges.iter().enumerate() {
            if face_count[i] != kind || std::mem::replace(&mut used[i],true) { continue; }
            let mut path = vec![xy(a)?,xy(b)?];
            for mut at in [b,a] {
                while let Some(i) = edges[at as usize].iter().copied().find(|&i| !used[i]) {
                    used[i] = true;
                    let pair = mesh.edges[i];
                    at = pair[usize::from(pair[0] == at)];
                    path.push(xy(at)?);
                }
                path.reverse();
            }
            if path.iter().all(|p| p.is_finite()) { paths.push(path); }
        }
    }
    Ok(())
}

pub(super) fn project(e: &mut NativeEngine, k: &Kw, t: &Targets, warnings: &mut Vec<String>) -> Rna<&'static str> {
    let cut_through = flag(k,"cut_through",false)?;
    let err = || ShimError::invalid("No other selected objects have wire or boundary edges to use for projection");
    let mut projection = None;
    let mut paths = Vec::new();
    for object in t.selected(e)? {
        if e.value(object)?.int("mode") & 1 != 0 { continue; }
        let Some(mesh) = e.object_polygon_mesh_in(object,true,warnings,None)? else { continue; };
        let mut world=None;
        let mesh=&mesh.mesh;
        outline_paths(mesh,|v| {
            if world.is_none() {world=Some(object_world_dmat4(e,object)?.as_mat4());}
            if projection.is_none() {projection=Some(Projection::read(e,t)?);}
            Ok(projection.as_ref().unwrap().screen(world.unwrap().transform_point3(Vec3::from_array(mesh.positions[v as usize]))))
        },&mut paths)?;
    }
    if paths.is_empty() { return Err(err()); }
    let projection=projection.ok_or_else(err)?;
    let clip=view::ViewClip::read(e,t)?;
    if let [object] = edit_objects(e,t)?.as_slice()
        && e.value(*object)?.list("modifiers").next().is_none()
    {
        let world=object_world_dmat4(e,*object)?.as_mat4();
        let bounds=paths.iter().flatten().copied().fold(
            [Vec2::splat(f32::INFINITY), Vec2::splat(f32::NEG_INFINITY)],
            |[lo,hi],p| [lo.min(p),hi.max(p)],
        );
        if let Some(mut patch) = e.mesh_project_patch(*object, bounds, |p| projection.screen(world.transform_point3(p)))? {
            let (mesh,mut state) = patch.take_input();
            // The patch's bookkeeping triangle is neither a target nor an occluder.
            let marker = mesh.faces.len() - 1;
            state.hidden[2][marker] = 1;
            let (surface,faces) = if cut_through { (TriBvh::build(&[],&[]),Vec::new()) }
                else { mesh.knife_surface(&state,None,world).map_err(|err| ShimError::invalid(err.to_string()))? };
            let mut cages=[Cage {object:*object,mesh,state,coordinates:None,world,surface,faces}];
            cut_cages(&mut cages,&projection,&clip,&paths,None,cut_through,false,true,e.mesh_select_mode()?)?;
            let [mut cage] = cages;
            cage.state.hidden[2][marker] = 0;
            cage.state.attach(&mut cage.mesh);
            if e.transaction(|e| {
                if !e.mesh_patch_apply(patch,cage.mesh,cage.state)? { return Ok(false); }
                e.mesh_set_select_mode(4)?;
                Ok(true)
            })? {
                return Ok("FINISHED");
            }
        }
    }
    let cages=Cage::read(e,t)?;
    apply(e,cages,&projection,&clip,&paths,None,cut_through,false,true)
}

fn cut_cages(cages:&mut [Cage],projection:&Projection,clip:&view::ViewClip,paths:&[Vec<Vec2>],midpoint_flags:Option<&[Vec<bool>]>,through:bool,only:bool,tag:bool,select_mode:u8) -> Rna<Vec<bool>> {
    let mut changed=Vec::with_capacity(cages.len());
    let (surfaces,targets): (Vec<_>,Vec<_>)=cages.iter_mut().map(|c| {
        ((&c.surface,c.faces.as_slice()),(c.world,c.coordinates.as_deref(),&mut c.mesh,&mut c.state))
    }).unzip();
    for (cage,(world,coordinates,mesh,state)) in targets.into_iter().enumerate() {
        let inverse=world.inverse();
        if !inverse.is_finite() { return Err(ShimError::value("singular edit object transform")); }
        let visible=|p:Vec3,xy,skip:&dyn Fn(usize)->bool| {
            let p=world.transform_point3(p);
            if clipped(projection,p) || !clip.contains(p) { return false; }
            if through { return true; }
            let Some((origin,dir,_))=clip.ray_segment(projection,xy) else { return false; };
            let reach=(p-origin).dot(dir);
            let margin=32.0*f32::EPSILON*reach.abs().max(1.0);
            reach>margin && !surfaces.iter().enumerate().any(|(i,(surface,faces))| {
                surface.raycast_where(point64(origin),point64(dir),f64::from(reach-margin),
                    |triangle|i!=cage||!skip(faces[triangle as usize]))
                    .is_some_and(|hit|!clipped(projection,point32(hit.point)))
            })
        };
        changed.push(mesh.knife_cut(state,KnifeGesture {
            paths,midpoint_flags,coordinates,only_selected:only,tag_inside:tag,select_mode,
            project:|p| projection.screen(world.transform_point3(p)),
            ray:|xy| { let (o,d)=projection.ray(xy); (inverse.transform_point3(o),inverse.transform_vector3(d)) },
            visible,
        }).map_err(|err| ShimError::invalid(err.to_string()))?);
    }
    Ok(changed)
}

fn apply(e:&mut NativeEngine,mut cages:Vec<Cage>,projection:&Projection,clip:&view::ViewClip,paths:&[Vec<Vec2>],midpoint_flags:Option<&[Vec<bool>]>,through:bool,only:bool,tag:bool) -> Rna<&'static str> {
    let changed = cut_cages(&mut cages,projection,clip,paths,midpoint_flags,through,only,tag,e.mesh_select_mode()?)?;
    e.transaction(|e| {
        if tag { e.mesh_set_select_mode(4)?; }
        for (cage,changed) in cages.into_iter().zip(changed) {
            if changed { e.mesh_write_edit_geometry(cage.object,cage.mesh,&cage.state,false)?; }
            else if tag { e.mesh_write_edit_selection(cage.object,&cage.state)?; }
        }
        Ok("FINISHED")
    })
}
