use super::*;
use super::super::{data_blocks::{operator_bool, operator_int}, viewport::Viewport};
use ba_core::bmesh::EditSelection;
use glam::{Mat4, Vec3, Vec4};
use rayon::prelude::*;

pub(super) struct Pick {
    pub object: Handle,
    pub position: [f32; 3],
    pub normal: [f32; 3],
    pub polygon: i32,
}

pub(super) fn layer(e: &NativeEngine, t: &Targets) -> Rna<Handle> {
    if let Some(layer) = t.member("view_layer") { return Ok(layer); }
    let scene = t.scene(e)?;
    let l = e.view_layer()?;
    if l.owner() == scene.old() { return Ok(l); }
    e.collection_items(scene, "view_layers")?.into_iter().next().ok_or_else(|| ShimError::missing("view layer"))
}

pub(super) fn ray(e: &NativeEngine, t: &Targets, view: &Viewport, px: Vec2) -> Rna<Option<Pick>> {
    let Some((a,b)) = view.clipped_ray(px) else { return Ok(None); };
    let d = b - a;
    let hit = e.scene_ray_cast_layer_view(layer(e, t)?, view.view_visibility(), a.to_array(), d.to_array(), d.length())?;
    Ok(hit.map(|hit| Pick {
        object: hit.object, position: hit.position, normal: hit.normal, polygon: hit.polygon,
    }))
}

fn segment_clip(a:Vec3,b:Vec3,planes:impl Iterator<Item=Vec4>)->Option<(f32,f32)> {
    let (a,b)=(a.extend(1.),b.extend(1.));
    let (mut lo,mut hi)=(0_f32,1_f32);
    for p in planes {
        let (x,y)=(p.dot(a),p.dot(b));
        if x<0. && y<0. {return None;}
        if x<0. {lo=lo.max(x/(x-y));}
        else if y<0. {hi=hi.min(x/(x-y));}
        if lo>hi {return None;}
    }
    Some((lo,hi))
}

fn project_segment(view:&Viewport,a:Vec3,b:Vec3)->Option<[(Vec3,Vec3);2]> {
    let m=view.perspective.transpose();
    let clip=[m.w_axis+m.z_axis,m.w_axis-m.z_axis];
    let section=view.clip_planes.as_ref().into_iter().flat_map(|planes|planes.chunks_exact(4)).map(Vec4::from_slice);
    let (lo,hi)=segment_clip(a,b,clip.into_iter().chain(section))?;
    let (a,b)=(a.lerp(b,lo),a.lerp(b,hi));
    Some([(a,view.project_depth(a)?),(b,view.project_depth(b)?)])
}

fn segment_world(view:&Viewport,a:Vec3,b:Vec3,t:f32)->Vec3 {
    let u=view.clip(a).w;
    let v=view.clip(b).w;
    a.lerp(b,t*u/(v*(1.-t)+t*u))
}

pub(super) fn poll(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    if !super::navigation::view_poll(e, t, mode) { return false; }
    // `view3d_selectable_data`: paint modes select only with a selection mask.
    t.active(e).and_then(|h| e.value(h).ok()).is_none_or(|v| {
        let m = v.int("mode");
        if m & 1 != 0 { return v.int("type") != 4; }
        if m & (4 | 8 | 16 | 512) == 0 { return true; }
        let masked = match v.int("type") {
            1 => v.follow("data").is_some_and(|mesh| {
                let flag = mesh.int("editflag");
                m & (4 | 8 | 16) != 0 && flag & (1 << 3) != 0 || m & (4 | 8) != 0 && flag & (1 << 5) != 0
            }),
            30 => m & 512 != 0,
            _ => false,
        };
        masked || m & 8 != 0 && v.list("modifiers").any(|md| {
            md.int("type") == 8 && md.follow("object").is_some_and(|arm| arm.int("mode") & 64 != 0)
        })
    })
}

pub(super) fn objects(e: &NativeEngine, t: &Targets, view: Option<&Viewport>, selectable: bool) -> Rna<Vec<Handle>> {
    let l = e.value(layer(e, t)?)?;
    let ([local_view,local_collections],exclude)=view.and_then(Viewport::view_visibility).unwrap_or_default();
    let mut objects = Vec::new();
    for base in l.list("object_bases") {
        let flags = base.int("flag");
        if flags&2==0 || selectable && flags&(1<<2)==0 {continue;}
        if local_view!=0 && base.int("local_view_bits") as u16&local_view==0 {continue;}
        if local_collections!=0 {
            if base.int("local_collections_bits") as u16&local_collections==0 {continue;}
        }else if flags&(1<<4)==0 {continue;}
        let Some(ob)=base.follow("object") else {continue;};
        let kind=1u32.checked_shl(ob.int("type") as u32).unwrap_or(0);
        if exclude&kind!=0 {continue;}
        objects.push(e.find(Kind::Object,ob.id_name())?);
    }
    Ok(objects)
}

fn empty_depth_pick(v: &Viewport, shape: &Shape, action: Action) -> bool {
    matches!(action,Action::Intersect) && !v.xray && matches!(shape,Shape::Box(lo,hi) if lo==hi)
}

fn editing(e: &NativeEngine, t: &Targets) -> Option<Handle> {
    t.active(e).filter(|&o| e.value(o).is_ok_and(|v| v.int("type") == 1 && v.int("mode") & 1 != 0))
}

#[derive(Clone, Copy)]
enum Action { Set, Add, Subtract, Toggle, Intersect }
impl Action {
    fn get(self, selected: bool, inside: bool) -> bool {
        match self {
            Self::Set => inside, Self::Add => selected || inside, Self::Subtract => selected && !inside,
            Self::Toggle => selected != inside, Self::Intersect => selected && inside,
        }
    }
}

enum Shape {
    Box(Vec2, Vec2),
    Circle { centers:Vec<Vec2>, radius:f32, lo:Vec2, hi:Vec2 },
    Lasso { points: Vec<Vec2>, lo: Vec2, hi: Vec2 },
}
fn distance_segment(p: Vec2, a: Vec2, b: Vec2) -> (f32, f32) {
    let d = b - a;
    let s = if d.length_squared() == 0. { 0. } else { ((p-a).dot(d) / d.length_squared()).clamp(0., 1.) };
    (p.distance_squared(a + s*d), s)
}
fn intersection(a: Vec2, b: Vec2, c: Vec2, d: Vec2) -> Option<f32> {
    let x = b-a;
    let y = d-c;
    let den = x.perp_dot(y);
    if den == 0. { return None; }
    let t = (c-a).perp_dot(y) / den;
    let s = (c-a).perp_dot(x) / den;
    ((0. ..=1.).contains(&t) && (0. ..=1.).contains(&s)).then_some(t)
}
impl Shape {
    fn circle(mut centers:Vec<Vec2>,initial:Vec2,radius:f32)->Self {
        centers.dedup();
        if centers.is_empty() {centers.push(initial);}
        let (lo,hi)=centers.iter().skip(1).fold((centers[0],centers[0]),|(lo,hi),&p|(lo.min(p),hi.max(p)));
        Self::Circle {centers,radius,lo:lo-Vec2::splat(radius),hi:hi+Vec2::splat(radius)}
    }
    fn contains(&self, p: Vec2) -> bool {
        match self {
            Self::Box(lo, hi) => p.cmpge(*lo).all() && p.cmple(*hi).all(),
            Self::Circle {centers,radius,lo,hi} => {
                if p.cmplt(*lo).any()||p.cmpgt(*hi).any() {return false;}
                let limit=radius*radius;
                if centers.len()==1 {p.distance_squared(centers[0])<=limit}
                else {centers.windows(2).any(|s|distance_segment(p,s[0],s[1]).0<=limit)}
            }
            Self::Lasso { points, lo, hi } => {
                if p.cmplt(*lo).any() || p.cmpgt(*hi).any() { return false; }
                let mut inside = false;
                for (&a, &b) in points.iter().zip(points.iter().cycle().skip(1)) {
                    if distance_segment(p, a, b).0 == 0. { return true; }
                    if (a.y > p.y) != (b.y > p.y) && p.x < (b.x-a.x)*(p.y-a.y)/(b.y-a.y)+a.x { inside = !inside; }
                }
                inside
            }
        }
    }
    fn edge(&self, a: Vec2, b: Vec2) -> Option<f32> {
        if self.contains(a.lerp(b, 0.5)) { return Some(0.5); }
        if self.contains(a) { return Some(0.); }
        if self.contains(b) { return Some(1.); }
        match self {
            Self::Circle {centers,radius,lo,hi} => {
                if a.max(b).cmplt(*lo).any()||a.min(b).cmpgt(*hi).any() {return None;}
                let limit=radius*radius;
                if centers.len()==1 {
                    let (d,t)=distance_segment(centers[0],a,b);
                    return (d<=limit).then_some(t);
                }
                for s in centers.windows(2) {
                    if let Some(t)=intersection(a,b,s[0],s[1]) {return Some(t);}
                    for &p in s {
                        let (d,t)=distance_segment(p,a,b);
                        if d<=limit {return Some(t);}
                    }
                    if distance_segment(a,s[0],s[1]).0<=limit {return Some(0.);}
                    if distance_segment(b,s[0],s[1]).0<=limit {return Some(1.);}
                }
                None
            }
            Self::Box(lo, hi) => {
                let corners = [*lo, Vec2::new(lo.x, hi.y), *hi, Vec2::new(hi.x, lo.y)];
                corners.iter().zip(corners.iter().cycle().skip(1)).find_map(|(&c, &d)| intersection(a,b,c,d))
            }
            Self::Lasso { points, .. } => points.iter().zip(points.iter().cycle().skip(1)).find_map(|(&c, &d)| intersection(a,b,c,d)),
        }
    }
    fn frustum(&self,view:&Viewport,world:Mat4)->[Vec4;6] {
        let (lo,hi)=match self {
            Self::Box(lo,hi)|Self::Circle {lo,hi,..}|Self::Lasso {lo,hi,..}=>(*lo,*hi),
        };
        let lo=lo/view.size*2.-Vec2::ONE;
        let hi=hi/view.size*2.-Vec2::ONE;
        let transpose=(view.perspective*world).transpose();
        [
            Vec4::new(1.,0.,0.,-lo.x),Vec4::new(-1.,0.,0.,hi.x),
            Vec4::new(0.,1.,0.,-lo.y),Vec4::new(0.,-1.,0.,hi.y),
            Vec4::new(0.,0.,1.,1.),Vec4::new(0.,0.,-1.,1.),
        ].map(|plane|transpose*plane)
    }

    fn center(&self) -> Vec2 {
        match self {
            Self::Circle {centers,..} => centers[centers.len()/2],
            Self::Box(lo, hi) | Self::Lasso {lo, hi, ..} => (*lo+*hi)*0.5,
        }
    }
}

fn project(v: &Viewport, p: Vec3) -> Option<Vec3> {
    if v.clipped(p) { return None; }
    v.project_depth(p).filter(|p| (-1. ..=1.).contains(&p.z))
}

fn update_mesh(e: &mut NativeEngine, object: Handle, mesh: &ba_blend::mesh::Mesh, mut state: EditSelection, mask: u8, removed:&[[usize;2]]) -> Rna<()> {
    let [p, d, f] = &mut state.flags;
    let [hp, hd, hf] = &state.hidden;
    if mask & 1 == 0 { p.fill(0); }
    if mask & 2 == 0 { d.fill(0); }
    if mask & 4 == 0 { f.fill(0); }
    for (i, range) in mesh.face_offsets.windows(2).enumerate() {
        if f[i] == 0 || hf[i] != 0 { continue; }
        for j in range[0] as usize..range[1] as usize {
            let vertex = mesh.corner_verts[j] as usize;
            let edge = mesh.corner_edges[j] as usize;
            if hp[vertex] == 0 { p[vertex] = 1; }
            if hd[edge] == 0 { d[edge] = 1; }
        }
    }
    for (i,&[a,b]) in mesh.edges.iter().enumerate() {
        let (a,b)=(a as usize,b as usize);
        if hd[i]==0&&d[i]!=0&&hp[a]==0&&hp[b]==0 {p[a]=1;p[b]=1;}
    }
    for &[domain,index] in removed {
        match domain {
            0=>p[index]=0,
            1=>{
                d[index]=0;
                if mask&1!=0 {
                    for &v in &mesh.edges[index] {p[v as usize]=0;}
                }
            }
            2=>{
                f[index]=0;
                if mask&3!=0 {
                    let range=mesh.face_offsets[index] as usize..mesh.face_offsets[index+1] as usize;
                    for i in range {d[mesh.corner_edges[i] as usize]=0;if mask&1!=0 {p[mesh.corner_verts[i] as usize]=0;}}
                }
            }
            _=>unreachable!(),
        }
    }
    if mask&1!=0 {
        for (i,&[a,b]) in mesh.edges.iter().enumerate() {
            d[i]=i32::from(hd[i]==0&&p[a as usize]!=0&&p[b as usize]!=0);
        }
    } else if !removed.is_empty() {
        p.fill(0);
        if mask&2==0 {d.fill(0);}
        for (i,face) in mesh.face_offsets.windows(2).enumerate() {
            if mask&2==0&&f[i]!=0&&hf[i]==0 {
                for &edge in &mesh.corner_edges[face[0] as usize..face[1] as usize] {if hd[edge as usize]==0 {d[edge as usize]=1;}}
            }
        }
        for (i,&[a,b]) in mesh.edges.iter().enumerate() {
            if d[i]!=0&&hd[i]==0 {if hp[a as usize]==0 {p[a as usize]=1;}if hp[b as usize]==0 {p[b as usize]=1;}}
        }
    }
    if mask&3!=0 {
        for (i,range) in mesh.face_offsets.windows(2).enumerate() {
            f[i]=i32::from(hf[i]==0&&mesh.corner_edges[range[0] as usize..range[1] as usize]
                .iter().all(|&ix|d[ix as usize]!=0));
        }
    }
    state.validate_history();
    e.mesh_write_edit_selection(object, &state)
}

fn edit_ray(e:&NativeEngine,t:&Targets,v:&Viewport,px:Vec2)->Rna<Option<Pick>> {
    let Some((start,end))=v.clipped_ray(px) else {return Ok(None);};
    let d=end-start;
    Ok(e.scene_ray_cast_edit_view(layer(e,t)?,v.view_visibility(),start.to_array(),d.to_array(),d.length())?
        .map(|hit|Pick {object:hit.object,position:hit.position,normal:hit.normal,polygon:hit.polygon}))
}

fn xray_face_hits(
    e: &NativeEngine, object: Handle, mesh: ba_core::dom::EditFaceGeometry<'_>, candidates: Option<&[usize]>,
    v: &Viewport, world: Mat4, shape: &Shape,
) -> Rna<Vec<usize>> {
    let local_projection = v.perspective * world;
    let half_region = v.size * 0.5;
    let hit = |face| -> Rna<bool> {
        let corners = mesh.face(face).ok_or_else(|| ShimError::invalid("invalid face range"))?;
        if corners.is_empty() { return Ok(false); }
        let size = corners.len() as f32;
        let mut sum = Vec3::ZERO;
        for i in corners {
            let point = mesh.position(mesh.corner_vertex(i)).ok_or_else(|| ShimError::invalid("invalid mesh corner vertex"))?;
            sum += Vec3::from_array(point);
        }
        let center = sum * (1. / size);
        if v.clip_planes.is_some() && v.clipped(world.transform_point3(center)) {
            return Ok(false);
        }
        // Blender's edit face dots use the object projection with the window
        // and near tests, not the far-depth test used by ray picking.
        let clip = local_projection * center.extend(1.);
        let w = clip.w.abs();
        if !clip.is_finite() || clip.z <= -w {
            return Ok(false);
        }
        let inv_w = if w == 0. { 0. } else { w.recip() };
        let p = (clip.truncate().truncate() * inv_w + Vec2::ONE) * half_region;
        Ok(p.cmpgt(Vec2::ZERO).all() && p.cmplt(v.size).all() && shape.contains(p))
    };
    fn scan(faces: impl Iterator<Item = usize>, hit: impl Fn(usize) -> Rna<bool>) -> Rna<Vec<usize>> {
        let mut hits = Vec::new();
        for face in faces {
            if hit(face)? { hits.push(face); }
        }
        Ok(hits)
    }
    const CHUNK: usize = 4096;
    let count = mesh.face_count();
    let mut hits = if let Some(faces) = candidates {
        scan(faces.iter().copied(), &hit)?
    } else if count < 4 * CHUNK {
        scan(0..count, &hit)?
    } else {
        let parts = (0..count.div_ceil(CHUNK)).into_par_iter().map(|part| {
            let start = part * CHUNK;
            scan(start..(start + CHUNK).min(count), &hit)
        }).collect::<Rna<Vec<_>>>()?;
        let mut merged = Vec::with_capacity(parts.iter().map(Vec::len).sum());
        for part in parts { merged.extend(part); }
        merged
    };
    e.mesh_retain_visible_rows(object, "polygons", &mut hits)?;
    Ok(hits)
}

fn apply_xray_face_gesture(
    e: &mut NativeEngine, object: Handle, mesh: ba_core::dom::EditFaceGeometry<'_>, action: Action,
    selected: &[usize], mut hits: Vec<usize>,
) -> Rna<bool> {
    if hits.is_empty() && !matches!(action, Action::Set | Action::Intersect) { return Ok(false); }
    hits.sort_unstable();
    hits.dedup();
    let next = if matches!(action, Action::Set) || selected.is_empty() && action.get(false, true) {
        hits
    } else {
        let (mut selected, mut hits) = (selected.iter().copied().peekable(), hits.into_iter().peekable());
        let mut next = Vec::new();
        while let Some(index) = match (selected.peek(), hits.peek()) {
            (Some(a), Some(b)) => Some((*a).min(*b)),
            (Some(i), None) | (None, Some(i)) => Some(*i),
            (None, None) => None,
        } {
            let before = selected.next_if_eq(&index).is_some();
            let inside = hits.next_if_eq(&index).is_some();
            if action.get(before, inside) { next.push(index); }
        }
        next
    };
    if selected == next { return Ok(false); }
    e.mesh_edit_face_selection(object, mesh, selected, &next)?;
    Ok(true)
}

fn mesh_gesture(e: &mut NativeEngine, t: &Targets, v: &Viewport, shape: &Shape, action: Action) -> Rna<bool> {
    let mut changed = false;
    let mask = e.mesh_select_mode()?;
    let c = if mask&4!=0&&!v.xray {edit_ray(e,t,v,shape.center())?}else{None};
    let depth_pick = empty_depth_pick(v,shape,action);
    let mut trace = std::env::var_os("BAKU_PROFILE_XRAY").is_some().then(std::time::Instant::now);
    let mut elapsed = |phase: &str| {
        if let Some(start) = &mut trace {
            let end = std::time::Instant::now();
            eprintln!("xray profile: {phase} {:.3} ms", (end - *start).as_secs_f64() * 1000.);
            *start = end;
        }
    };
    for object in objects(e,t,Some(v),false)? {
        if !e.value(object).is_ok_and(|o| o.int("type") == 1 && o.int("mode") & 1 != 0) { continue; }
        let face_xray = mask == 4 && v.xray;
        let mut selected = if face_xray { e.mesh_selected_rows(object, "polygons", true)? } else { Vec::new() };
        selected.sort_unstable();
        let prune = matches!(action, Action::Subtract | Action::Intersect);
        if face_xray && prune && selected.is_empty() { continue; }
        let world = Mat4::from_cols_array(&e.edit_object_world_matrix(object)?);
        elapsed("edit object world matrix");
        if face_xray
            && let Some(columns) = e.authored_edit_face_columns(object)?
            && let Some(mesh) = columns.edit_face_geometry()
        {
            elapsed("borrow authored face columns");
            let hits = xray_face_hits(e, object, mesh, prune.then_some(selected.as_slice()), v, world, shape)?;
            elapsed("project face dots");
            changed |= apply_xray_face_gesture(e, object, mesh, action, &selected, hits)?;
            elapsed("update selected face rows");
            continue;
        }
        let planes = shape.frustum(v, world);
        let cage=e.edit_selection_cage(object)?;
        let mesh=&cage.mesh;
        if mesh.corner_verts.len() != mesh.corner_edges.len() { return Err(ShimError::invalid("edit mesh corner edges missing")); }
        let mut candidates:[Vec<usize>;3]=std::array::from_fn(|_|Vec::new());
        for (domain,rows) in candidates.iter_mut().enumerate() {
            if mask&(1<<domain)!=0 {cage.query(domain,&planes,rows);}
        }
        if !matches!(action,Action::Set|Action::Intersect)&&candidates.iter().all(Vec::is_empty) {continue;}
        let pos = |i: usize| world.transform_point3(Vec3::from_array(mesh.positions[i]));
        if face_xray {
            let mesh = ba_core::dom::EditFaceGeometry::Decoded(mesh);
            let rows = if prune { &selected } else { &candidates[2] };
            let hits = xray_face_hits(e, object, mesh, Some(rows), v, world, shape)?;
            changed |= apply_xray_face_gesture(e, object, mesh, action, &selected, hits)?;
            continue;
        }
        let mut state = e.mesh_edit_selection(object)?;
        let inside_point=|i:usize|project(v,pos(i)).is_some_and(|p|shape.contains(p.truncate()));
        let mut wrote = false;
        let mut removed=Vec::new();
        let hidden = &state.hidden;
        let mut hits:[Vec<usize>;3]=std::array::from_fn(|_|Vec::new());
        if mask & 1 != 0 {
            for &i in &candidates[0] {
                if hidden[0][i]==0&&inside_point(i)&&v.visible_edit(e,pos(i))? {hits[0].push(i);}
            }
        }
        if mask & 2 != 0 {
            let test = |a: i32, b: i32, contained: bool| -> Rna<bool> {
                let (a,b) = (a as usize,b as usize);
                if contained && ![a,b].into_iter().all(inside_point) {return Ok(false);}
                let Some([(a,p),(b,q)])=project_segment(v,pos(a),pos(b)) else {return Ok(false);};
                let Some(f) = shape.edge(p.truncate(),q.truncate()) else { return Ok(false); };
                v.visible_edit(e,segment_world(v,a,b,f))
            };
            let fully = matches!(shape, Shape::Box(..) | Shape::Lasso {..}) && {
                let mut found = false;
                for &i in &candidates[1] {
                    let [a,b]=mesh.edges[i];
                    if hidden[1][i] == 0 && test(a,b,true)? { found = true; break; }
                }
                found
            };
            for &i in &candidates[1] {
                let [a,b]=mesh.edges[i];
                if hidden[1][i]==0&&test(a,b,fully)? {hits[1].push(i);}
            }
        }
        if mask & 4 != 0 {
            for &i in &candidates[2] {
                if hidden[2][i]!=0 {continue;}
                let indices = &mesh.corner_verts[mesh.face_offsets[i] as usize..mesh.face_offsets[i+1] as usize];
                let center = indices.iter().map(|&j| pos(j as usize)).sum::<Vec3>() / indices.len() as f32;
                let visible = project(v,center).is_some_and(|p| shape.contains(p.truncate())) && v.visible_edit(e,center)?;
                let mut hit = visible;
                if !hit && !v.xray {
                    hit = c.as_ref().is_some_and(|h| h.object == object && h.polygon as usize == i && shape.contains(shape.center()));
                    if !hit {
                        for &j in indices {
                            let at = center.lerp(pos(j as usize), 0.99);
                            if project(v,at).is_some_and(|p| shape.contains(p.truncate())) && v.visible_edit(e,at)? {
                                hit = true; break;
                            }
                        }
                    }
                }
                if hit {hits[2].push(i);}
            }
        }
        for (domain,rows) in hits.iter_mut().enumerate() {
            if mask&(1<<domain)==0 || depth_pick && domain!=1 {continue;}
            let flags=&mut state.flags[domain];
            let mut write=|i:usize,inside:bool| {
                let old=flags[i];
                let next=i32::from(action.get(old!=0,inside));
                if next!=old {
                    wrote=true;
                    if next==0 {removed.push([domain,i]);}
                    flags[i]=next;
                }
            };
            if matches!(action,Action::Set|Action::Intersect) {
                rows.sort_unstable();
                let mut inside=rows.iter().copied().peekable();
                for i in 0..hidden[domain].len() {
                    if hidden[domain][i]==0 {write(i,inside.next_if_eq(&i).is_some());}
                }
            }else{
                for &i in &*rows {write(i,true);}
            }
        }
        if wrote { update_mesh(e,object,mesh,state,mask,&removed)?; changed = true; }
    }
    Ok(changed)
}

fn object_gesture(e: &mut NativeEngine, t: &Targets, v: &Viewport, shape: &Shape, action: Action) -> Rna<bool> {
    use std::collections::HashSet;
    let old = e.selected_objects()?;
    let mut result = old.iter().copied().collect::<HashSet<_>>();
    let area_test = !matches!(shape, Shape::Lasso { .. });
    let mut unresolved = HashSet::new();
    for object in objects(e,t,Some(v),true)? {
        let selected = result.contains(&object);
        let outside = action.get(selected,false);
        let inside = action.get(selected,true);
        if outside == inside { continue; }
        let mat = Mat4::from_cols_array(&e.object_world_matrix(object)?);
        let origin = mat.w_axis.truncate();
        let mut hit = project(v,origin).is_some_and(|p| shape.contains(p.truncate()));
        if !hit && area_test {
            let value = e.value(object)?;
            let kind = value.int("type");
            if kind == 1 {
                let contains = |co| project(v,mat.transform_point3(Vec3::from_array(co)))
                    .is_some_and(|p|shape.contains(p.truncate()));
                let data=value.follow("data");
                let positions=data.and_then(|mesh| {
                    let count=usize::try_from(mesh.int(if mesh.field("verts_num").is_some() {"verts_num"} else {"totvert"})).ok()?;
                    let (storage,single)=e.document().mesh_position_storage(mesh.old())?;
                    let rows=storage.as_chunks::<12>().0;
                    if single && rows.len()==1 {Some(&rows[..usize::from(count!=0)])}
                    else if !single && rows.len()==count {Some(rows)}
                    else {None}
                });
                hit = if let Some(rows)=positions {
                    rows.iter().any(|p|contains(p.as_chunks::<4>().0.first_chunk::<3>().unwrap().map(f32::from_le_bytes)))
                }else{
                    e.mesh_read_columns(object)?.positions.iter().copied().any(contains)
                };
            }
            if !hit && matches!(kind, 1..=5) {
                // Only the surface ray can hit an object whose origin and vertices
                // lie outside the gesture. Wait until a hit could change selection.
                unresolved.insert(object);
            }
        }
        if if hit { inside } else { outside } { result.insert(object); } else { result.remove(&object); }
    }
    if !unresolved.is_empty()
        && let Some(hit) = ray(e,t,v,shape.center())?
        && unresolved.contains(&hit.object)
    {
        if action.get(old.contains(&hit.object),true) { result.insert(hit.object); } else { result.remove(&hit.object); }
    }
    let changed = old.len() != result.len() || old.iter().any(|o| !result.contains(o));
    if changed { e.select(&result.into_iter().collect::<Vec<_>>(),e.active_object())?; }
    Ok(changed)
}

pub(super) fn gesture<const SHAPE: u8>(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let coord = |p| operator_int(k,p,0).map(|n| n as f32);
    let shape = match SHAPE {
        0 => {
            let a = Vec2::new(coord("xmin")?,coord("ymin")?);
            let b = Vec2::new(coord("xmax")?,coord("ymax")?);
            Shape::Box(a.min(b),a.max(b))
        }
        1 => {
            let centers=t.member_value("event").and_then(|event|event.get("path")).and_then(Value::as_array)
                .map(|path|path.iter().map(|p|{
                    let x=p.get("x").and_then(Value::as_f64).filter(|v|v.is_finite());
                    let y=p.get("y").and_then(Value::as_f64).filter(|v|v.is_finite());
                    match (x,y) {
                        (Some(x),Some(y))=>Ok(Vec2::new(x as f32,y as f32)),
                        _=>Err(ShimError::value("circle path needs region x and y coordinates")),
                    }
                }).collect::<Rna<Vec<_>>>()).transpose()?.unwrap_or_default();
            Shape::circle(centers,Vec2::new(coord("x")?,coord("y")?),operator_int(k,"radius",25)?.max(1) as f32)
        }
        _ => {
            let Some(path) = k.get("path").or_else(|| t.member_value("event").and_then(|v| v.get("path"))).and_then(Value::as_array) else { return Ok("PASS_THROUGH"); };
            let points = path.iter().map(|p| -> Rna<Vec2> {
                let pair = p.get("loc").or_else(|| p.get("mouse"));
                let x = pair.and_then(|p| p.get(0)).or_else(|| p.get("x"));
                let y = pair.and_then(|p| p.get(1)).or_else(|| p.get("y"));
                match (x.and_then(Value::as_f64),y.and_then(Value::as_f64)) {
                    (Some(x),Some(y)) => Ok(Vec2::new(x as f32,y as f32)),
                    _ => Err(ShimError::value("lasso path needs screen coordinates")),
                }
            }).collect::<Rna<Vec<_>>>()?;
            if points.is_empty() { return Ok("PASS_THROUGH"); }
            let lo = points.iter().copied().fold(Vec2::splat(f32::INFINITY),Vec2::min);
            let hi = points.iter().copied().fold(Vec2::splat(f32::NEG_INFINITY),Vec2::max);
            Shape::Lasso { points,lo,hi }
        }
    };
    let modes: &[&str] = if SHAPE == 1 { &["SET","ADD","SUB"] } else { &["SET","ADD","SUB","XOR","AND"] };
    let action = match choice(k,"mode","SET",modes)? {
        "ADD" => Action::Add, "SUB" => Action::Subtract, "XOR" => Action::Toggle, "AND" => Action::Intersect, _ => Action::Set,
    };
    let v = Viewport::from_context(e,t)?;
    // Blender's depth-buffer pick of an empty box leaves vertices, faces and objects alone
    // when intersecting; edges are tested on screen and do get deselected.
    if empty_depth_pick(&v,&shape,action) && !(editing(e,t).is_some() && e.mesh_select_mode()?&2!=0) {
        return Ok(CANCELLED);
    }
    let changed = if editing(e,t).is_some() { mesh_gesture(e,t,&v,&shape,action)? } else { object_gesture(e,t,&v,&shape,action)? };
    Ok(if changed || SHAPE == 1 { FINISHED } else { CANCELLED })
}

fn object_menu_hits(e:&NativeEngine,view:&Viewport,px:Vec2,candidates:&[Handle],centers:bool)->Rna<Vec<Handle>> {
    let mut hits=Vec::new();
    if !centers {
        let p=px*2./view.size-Vec2::ONE;
        let d=Vec2::splat(20.)/view.size;
        let bounds=[p.x-d.x,p.x+d.x,p.y-d.y,p.y+d.y];
        let projection=view.perspective.to_cols_array();
        for h in candidates {
            if let Some(depth)=e.viewport_nearest_depth(std::slice::from_ref(h),projection,bounds,view.clip_planes)? {
                hits.push((*h,depth));
            }
        }
    }
    if hits.is_empty() {
        for &h in candidates {
            let world=Mat4::from_cols_array(&e.object_world_matrix(h)?);
            if let Some(p)=project(view,world.w_axis.truncate()) {
                let distance=p.truncate().distance_squared(px);
                if distance<15.*15. {hits.push((h,distance));}
            }
        }
    }
    hits.sort_by(|a,b|a.1.total_cmp(&b.1));
    hits.truncate(22);
    Ok(hits.into_iter().map(|(h,_)|h).collect())
}

fn object_menu_open(e:&mut NativeEngine,t:&Targets,hits:&[Handle],action:Action,reports:&mut Vec<String>)->Rna<&'static str> {
    use ba_core::dom::screen_session::{ScreenEditorOptions,ScreenEditorRequestKind};
    if hits.is_empty() {return Ok(CANCELLED);}
    let entries=hits.iter().map(|&h|{
        let name=e.value(h)?.id_name().to_owned();
        let args=json!({"name":name,"extend":matches!(action,Action::Add),"deselect":matches!(action,Action::Subtract),"toggle":matches!(action,Action::Toggle)});
        Ok((name,args))
    }).collect::<Rna<Vec<_>>>()?;
    Ok(super::ui::request_options(e,t,ScreenEditorRequestKind::Menu,"view3d.select_menu",
        ScreenEditorOptions::OperatorMenu {entries,region:t.region},reports))
}

fn pick_action(k:&Map<String,Value>)->Rna<Action> {
    Ok(if operator_bool(k,"extend",false)? {Action::Add} else if operator_bool(k,"deselect",false)? {Action::Subtract}
        else if operator_bool(k,"toggle",false)? {Action::Toggle} else {Action::Set})
}

pub(super) fn object_menu(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,reports:&mut Vec<String>)->Rna<&'static str> {
    if !super::navigation::space_poll(e,t,"") {return Ok(CANCELLED);}
    let view=Viewport::from_context(e,t)?;
    let candidates=objects(e,t,Some(&view),true)?;
    let action=pick_action(k)?;
    if t.invoked() {
        let Some(px)=event_point(t,false) else {return Ok(CANCELLED);};
        let hits=object_menu_hits(e,&view,px,&candidates,false)?;
        return object_menu_open(e,t,&hits,action,reports);
    }
    let Some(name)=k.get("name").and_then(Value::as_str) else {return Ok(CANCELLED);};
    let Some(h)=candidates.into_iter().find(|&h|e.value(h).is_ok_and(|v|v.id_name()==name)) else {return Ok(CANCELLED);};
    let mut selected=e.selected_objects()?;
    let on=selected.contains(&h);
    let old_active=e.active_object();
    match action {
        Action::Set=>{selected.clear();selected.push(h);}
        Action::Add=>{if !on {selected.push(h);}}
        Action::Subtract=>selected.retain(|&x|x!=h),
        Action::Toggle if !on=>selected.push(h),
        Action::Toggle if old_active==Some(h)=>selected.retain(|&x|x!=h),
        Action::Toggle=>{e.select(&selected,Some(h))?;return Ok(CANCELLED);}
        Action::Intersect=>unreachable!(),
    }
    e.select(&selected,Some(h))?;
    Ok(FINISHED)
}

fn bone_menu_open(e:&mut NativeEngine,t:&Targets,hits:&[Handle],action:Action,reports:&mut Vec<String>)->Rna<&'static str> {
    use ba_core::dom::screen_session::{ScreenEditorOptions,ScreenEditorRequestKind};
    let Some(region)=t.region else {return Ok(CANCELLED);};
    if hits.is_empty() {return Ok(CANCELLED);}
    let mut candidates=Vec::with_capacity(hits.len().min(22));
    let mut entries=Vec::with_capacity(candidates.capacity());
    let (extend,deselect,toggle)=(matches!(action,Action::Add),matches!(action,Action::Subtract),matches!(action,Action::Toggle));
    for &h in hits.iter().take(22) {
        let name=e.value(h)?.string("name").to_owned();
        let key=if candidates.iter().any(|(n,_)|n==&name) {format!("{}:{}",name,h.token())}else{name.clone()};
        let args=json!({"name":key,"extend":extend,"deselect":deselect,"toggle":toggle});
        candidates.push((key,h));
        entries.push((name,args));
    }
    let status=super::ui::request_options(e,t,ScreenEditorRequestKind::Menu,"view3d.bone_select_menu",
        ScreenEditorOptions::OperatorMenu {entries,region:Some(region)},reports);
    if status==INTERFACE {e.screen_set_bone_menu(region,candidates);}
    Ok(status)
}

pub(super) fn bone_menu(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,reports:&mut Vec<String>)->Rna<&'static str> {
    use super::super::rig_library::{bone_menu_hits,select_bone_menu};
    if t.invoked() {
        let pose=t.active(e).and_then(|h|e.value(h).ok()).is_some_and(|v|v.int("mode")&1==0);
        let hits=bone_menu_hits(e,t,pose)?;
        return bone_menu_open(e,t,&hits,pick_action(k)?,reports);
    }
    let (Some(region),Some(key))=(t.region,k.get("name").and_then(Value::as_str)) else {return Ok(CANCELLED);};
    let Some(h)=e.screen_take_bone_menu(region,key).filter(|&h|e.value(h).is_ok()) else {return Ok(CANCELLED);};
    select_bone_menu(e,t,h,operator_bool(k,"extend",false)?,operator_bool(k,"deselect",false)?,operator_bool(k,"toggle",false)?)
}

pub(super) fn click(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, reports: &mut Vec<String>) -> Rna<&'static str> {
    let px = Vec2::from_array(int_vector(k,"location",event_point(t,false).unwrap_or_default().to_array().map(|x| x as i32))?.map(|n| n as f32));
    let v = Viewport::from_context(e,t)?;
    let action = pick_action(k)?;
    let empty = operator_bool(k,"deselect_all",false)?;
    let passthrough = operator_bool(k,"select_passthrough",false)?;
    let mut changed = false;
    let object_only=operator_bool(k,"object",false)?;
    if !object_only && operator_bool(k,"enumerate",false)?
        && let Some(mode)=t.active(e).and_then(|h|e.value(h).ok()).filter(|v|v.int("type")==25).map(|v|v.int("mode"))
        && mode & 65 != 0
    {
        let hits=super::super::rig_library::bone_menu_hits(e,t,mode&64!=0)?;
        if hits.len()>1 {return bone_menu_open(e,t,&hits,action,reports);}
        if let Some(&bone)=hits.first() {
            let result=super::super::rig_library::select_bone_menu(e,t,bone,
                matches!(action,Action::Add),matches!(action,Action::Subtract),matches!(action,Action::Toggle))?;
            return Ok(result);
        }
    }
    if editing(e,t).is_some() && !object_only {
        let mask = e.mesh_select_mode()?;
        let pick = if mask==4&&!v.xray {edit_ray(e,t,&v,px)?}else{None};
        let mut best = None::<(Handle,usize,usize,f32)>;
        let candidates = objects(e,t,Some(&v),false)?;
        for &object in &candidates {
            if !e.value(object).is_ok_and(|o| o.int("type") == 1 && o.int("mode") & 1 != 0) { continue; }
            let state = e.mesh_edit_selection(object)?;
            if mask == 4 && !v.xray {
                if let Some(h) = pick.as_ref().filter(|h| h.object == object && h.polygon >= 0 && state.hidden[2].get(h.polygon as usize) == Some(&0)) {
                    best = Some((object,2,h.polygon as usize,0.));
                }
                continue;
            }
            let cage=e.edit_selection_cage(object)?;
            let mesh=&cage.mesh;
            let world = Mat4::from_cols_array(&e.object_world_matrix(object)?);
            let point = |i: usize| world.transform_point3(Vec3::from_array(mesh.positions[i]));
            let mut test = |domain: usize, i: usize, at: Vec3, distance: f32| -> Rna<()> {
                if state.hidden[domain][i] == 0 && distance < best.map_or(75. * 75., |x| x.3) && v.visible_edit(e,at)? {
                    best = Some((object,domain,i,distance));
                }
                Ok(())
            };
            if mask & 1 != 0 {
                for i in 0..mesh.positions.len() {
                    let at = point(i);
                    if let Some(p) = project(&v,at) { test(0,i,at,p.truncate().distance_squared(px))?; }
                }
            }
            if mask & 2 != 0 {
                for (i,&[a,b]) in mesh.edges.iter().enumerate() {
                    let (a,b) = (point(a as usize),point(b as usize));
                    if let Some([(a,p),(b,q)]) = project_segment(&v,a,b) {
                        let (d,t) = distance_segment(px,p.truncate(),q.truncate()); test(1,i,segment_world(&v,a,b,t),d + if mask & 1 != 0 { 16. } else { 0. })?;
                    }
                }
            }
            if mask & 4 != 0 {
                for (i,r) in mesh.face_offsets.windows(2).enumerate() {
                    let ids = &mesh.corner_verts[r[0] as usize..r[1] as usize];
                    let at = ids.iter().map(|&i| point(i as usize)).sum::<Vec3>() / ids.len() as f32;
                    if let Some(p) = project(&v,at) { test(2,i,at,p.truncate().distance_squared(px))?; }
                }
            }
        }
        if let Some((object,domain,index,_)) = best && passthrough && e.mesh_edit_selection(object)?.flags[domain][index] != 0 {
            return Ok("CANCELLED|PASS_THROUGH");
        }
        for object in candidates {
            if !e.value(object).is_ok_and(|o| o.int("type") == 1 && o.int("mode") & 1 != 0) { continue; }
            let target = best.filter(|h| h.0 == object);
            let clear = matches!(action,Action::Set) && (best.is_some() || empty);
            if target.is_none() && !clear { continue; }
            let mut state = e.mesh_edit_selection(object)?;
            if clear {
                for flags in &mut state.flags { changed |= flags.iter().any(|&f| f != 0); flags.fill(0); }
                state.history.clear();
            }
            let mut removed=None;
            if let Some((_,d,i,_)) = target {
                let on = action.get(state.flags[d][i] != 0,true);
                if !on&&state.flags[d][i]!=0 {removed=Some([d,i]);}
                state.flags[d][i] = i32::from(on);
                state.history.retain(|&x| x != [d,i]);
                if on { state.history.push([d,i]); if d == 2 { state.active_face = Some(i); } }
                changed = true;
            }
            let mesh = e.mesh_read_columns(object)?;
            if mesh.corner_verts.len() != mesh.corner_edges.len() { return Err(ShimError::invalid("edit mesh corner edges missing")); }
            update_mesh(e,object,&mesh,state,mask,removed.as_slice())?;
        }
    } else {
        let candidates = objects(e,t,Some(&v),true)?;
        let centers = operator_bool(k,"center",false)?;
        let host_resolved=t.member_value("viewport_pick_resolved").and_then(Value::as_bool)==Some(true);
        let mut picked = if host_resolved {
            t.member("viewport_pick").filter(|h|candidates.contains(h))
        }else if centers {None}else{
            ray(e,t,&v,px)?.filter(|hit|candidates.contains(&hit.object)).map(|hit|hit.object)
        };
        // The ID pass resolves visible geometry; origins are not rasterized into it.
        if picked.is_none() {
            let mut closest = 14.0_f32.powi(2);
            for &o in &candidates {
                let mat = Mat4::from_cols_array(&e.object_world_matrix(o)?);
                if let Some(p) = project(&v,mat.w_axis.truncate()) {
                    let d = p.truncate().distance_squared(px);
                    if d < closest { closest = d; picked = Some(o); }
                }
            }
        }
        if operator_bool(k,"enumerate",false)? {
            let hits=object_menu_hits(e,&v,px,&candidates,centers)?;
            if hits.len()>1 {return object_menu_open(e,t,&hits,action,reports);}
            if let Some(&h)=hits.first() {picked=Some(h);}
        }
        let mut picked_now = e.selected_objects()?;
        let mut active = e.active_object();
        if let Some(o) = picked {
            let old = picked_now.contains(&o);
            if old && passthrough { return Ok("CANCELLED|PASS_THROUGH"); }
            let on = action.get(old,true);
            if matches!(action,Action::Set) { picked_now.retain(|h| !candidates.contains(h)); }
            if on {
                if !picked_now.contains(&o) { picked_now.push(o); }
                active = Some(o);
            } else { picked_now.retain(|&h| h != o); }
            changed = true;
        } else if empty && matches!(action,Action::Set) {
            let old = picked_now.len();
            picked_now.retain(|h| !candidates.contains(h));
            changed = picked_now.len() != old;
        }
        if changed { e.select(&picked_now,active)?; }
    }
    Ok(if changed { "FINISHED|PASS_THROUGH" } else { "CANCELLED|PASS_THROUGH" })
}
