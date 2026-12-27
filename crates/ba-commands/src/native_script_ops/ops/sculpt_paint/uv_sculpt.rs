use super::*;
use ba_blend::hair::curve;
use ba_blend::mesh::Mesh;
use ba_core::bmesh::uv::Topology;
use ba_sculpt::{UvSculpt, UvSculptTool};
use glam::{DVec2, Vec2, Vec3};
use std::collections::BTreeMap;

pub(super) fn poll(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    super::super::uv::edit_uv(e, t, mode)
        && super::super::uv_image::space(e, t).and_then(|h| e.value(h).ok())
            .is_some_and(|v| v.int("mode") == 3 && !v.follow("image").is_some_and(|i| matches!(i.int("type"), 4|5)))
}

pub(super) fn view_coordinates(e: &NativeEngine, t: &Targets) -> Rna<(Vec2, Vec2, Vec2)> {
    let r = e.value(t.region.ok_or_else(|| ShimError::missing("no image editor region"))?)?;
    let view = Vec2::new(r.float("v2d.cur.xmin"), r.float("v2d.cur.ymin"));
    let pixels = Vec2::new(r.int("v2d.mask.xmin") as f32, r.int("v2d.mask.ymin") as f32);
    let span = Vec2::new(r.float("v2d.cur.xmax"), r.float("v2d.cur.ymax")) - view;
    let extent = Vec2::new(r.int("v2d.mask.xmax") as f32, r.int("v2d.mask.ymax") as f32) - pixels;
    if span.min_element() <= 0. || extent.min_element() <= 0. {
        return Err(ShimError::missing("image editor view has no drawable size"));
    }
    Ok((view, pixels, span / extent))
}

fn tile(image: Option<ba_blend::Value<'_>>, at: Vec2) -> Vec2 {
    image.filter(|v| v.int("source") == 6).and_then(|v| {
        v.list("tiles").map(|tile| {
            let i = (tile.int("tile_number") - 1001).max(0);
            let origin = Vec2::new((i % 10) as f32, (i / 10) as f32);
            let distance = at.distance_squared(at.clamp(origin, origin + Vec2::ONE));
            (origin, distance, at.distance_squared(origin + Vec2::splat(0.5)))
        }).min_by(|a,b| a.1.total_cmp(&b.1).then(a.2.total_cmp(&b.2))).map(|(p,_,_)| p)
    }).unwrap_or(Vec2::ZERO)
}

const NONE:usize=usize::MAX;

fn element_groups(
    mesh:&ba_blend::mesh::Mesh,topology:&Topology<'_>,uv:&[[f32;2]],visible:&[bool],seams:&[bool],selected:&[bool],
)->(Vec<usize>,Vec<usize>,Vec<usize>,Vec<usize>){
    let mut next=vec![NONE;uv.len()];
    let mut prev=next.clone();
    let mut radial=next.clone();
    let mut face=next.clone();
    let mut vertex_chain=next.clone();
    let mut first_edge=vec![NONE;seams.len()];
    let mut first_vert=vec![NONE;mesh.positions.len()];
    let vert=|l:usize|mesh.corner_verts[l] as usize;
    let edge=|l:usize|mesh.corner_edges[l] as usize;
    for (f,&active) in visible.iter().enumerate(){
        let r=topology.face(f);
        for l in r.clone(){
            face[l]=f;
            next[l]=if l+1==r.end{r.start}else{l+1};
            prev[l]=if l==r.start{r.end-1}else{l-1};
            radial[l]=std::mem::replace(&mut first_edge[edge(l)],l);
            if active {vertex_chain[l]=std::mem::replace(&mut first_vert[vert(l)],l);}
        }
    }
    let close=|a:usize,b:usize|(Vec2::from(uv[a])-Vec2::from(uv[b])).abs().max_element()<=0.0001;
    let mut rep=vec![NONE;uv.len()];
    let mut groups=Vec::new();
    let mut visited=vec![NONE;seams.len()];
    let mut reachable=vec![NONE;uv.len()];
    let mut pending=Vec::new();
    for head in first_vert {
        let mut seed=head;
        let first_group=groups.len();
        while seed!=NONE {
            if rep[seed]==NONE {
                let mut representative=seed;
                rep[seed]=groups.len();
                if vertex_chain[seed]!=NONE {
                    pending.extend([(seed,next[seed],edge(seed)),(seed,prev[seed],edge(prev[seed]))]);
                    while let Some((_,far,e))=pending.pop(){
                        if seams[e] || visited[e]==seed {continue;}
                        visited[e]=seed;
                        let mut other=first_edge[e];
                        while other!=NONE {
                            let forward=vert(other)==vert(seed);
                            let (a,b)=if forward{(other,next[other])}else{(next[other],other)};
                            if close(seed,a) && close(far,b){
                                reachable[a]=seed;
                                let opposite=if forward{prev[a]}else{next[a]};
                                let other_e=edge(if forward{opposite}else{a});
                                pending.push((a,opposite,other_e));
                            }
                            other=radial[other];
                        }
                    }
                    let mut candidate=vertex_chain[seed];
                    while candidate!=NONE {
                        if rep[candidate]==NONE && reachable[candidate]==seed && selected[candidate]==selected[seed]{
                            rep[candidate]=groups.len();
                            representative=candidate;
                        }
                        candidate=vertex_chain[candidate];
                    }
                }
                groups.push(representative);
            }
            seed=vertex_chain[seed];
        }
        // Blender prepends each completed class to its vertex's list.
        if groups.len()>first_group+1 {
            let last=groups.len()-1;
            groups[first_group..].reverse();
            let mut l=head;
            while l!=NONE{rep[l]=first_group+last-rep[l];l=vertex_chain[l];}
        }
    }
    (rep,groups,face,next)
}

fn root(parent:&mut [usize],mut i:usize)->usize {
    while parent[i]!=i {
        parent[i]=parent[parent[i]];
        i=parent[i];
    }
    i
}

fn live_grab(
    e:&NativeEngine, object:Handle, mesh_id:Handle, ts:ba_blend::Value<'_>, mesh:&Mesh,
    hidden:&[bool], seams:&[bool], pin:&[bool], selected:&[bool], uv:&mut [[f32;2]],
    brush:&UvSculpt<'_>, pos:&[Vec2], index:&[usize], stroke:&[Vec2],
    falloff:&impl Fn(f32)->f32, reports:&mut Vec<String>,
)->Rna<()> {
    let visible = hidden.iter().map(|&h| !h).collect::<Vec<_>>();
    let mut coords = uv.iter().map(|&co| DVec2::from_array(co.map(f64::from))).collect::<Vec<_>>();
    let mut live = super::super::uv::LiveUvEdit::new(
        e, object, mesh_id, ts, mesh, &visible, seams, pin, selected, &coords, reports,
    )?;
    let grab=pos.iter().enumerate().map(|(i,&p)|(!brush.locked[i])
        .then(||brush.grab_weight(p,stroke[0],falloff)).flatten()).collect::<Vec<_>>();
    let affected=index.iter().enumerate().filter_map(|(l,&i)|
        grab.get(i).copied().flatten().map(|weight|(l,pos[i],weight))).collect::<Vec<_>>();
    for &mouse in stroke {
        let delta=mouse-stroke[0];
        for &(l,p,w) in &affected {
            coords[l] = brush.constrain(p+w*delta).as_dvec2();
        }
        live.solve(&mut coords);
    }
    for (dst, co) in uv.iter_mut().zip(coords) { *dst = co.as_vec2().to_array(); }
    Ok(())
}

pub(super) fn run<const TOOL: u8>(e: &mut NativeEngine, k: &Keywords, t: &Targets, reports: &mut Vec<String>) -> Status {
    if !t.invoked() { return Ok("PASS_THROUGH"); }
    let tool = match TOOL {
        0 => UvSculptTool::Grab,
        1 => UvSculptTool::Pinch,
        _ => match choice(k,"relax_method","LAPLACIAN", &["LAPLACIAN","HC","COTAN"])? {
            "HC" => UvSculptTool::Hc,
            "COTAN" => UvSculptTool::Cotan,
            _ => UvSculptTool::Laplacian,
        },
    };
    let invert = operator_bool(k,"use_invert",false)?;
    let Some((start,end)) = paint_curve::event_drag(t) else { return Ok("CANCELLED"); };
    let mut points = filters::event_points(t)?;
    if points.is_empty() {
        points.push(start);
        if start != end { points.push(end); }
    } else if points[0] != start { points.insert(0,start); }
    let (view, pixels, step) = view_coordinates(e,t)?;
    for p in &mut points { *p = view + (*p - pixels) * step; }
    let image_editor = super::super::uv_image::space(e,t).ok_or_else(|| ShimError::missing("no image editor"))?;
    let space = e.value(image_editor)?;
    let aspect = super::super::uv_image::image_size(e,t);
    let toolsettings = e.value(t.scene(e)?)?.follow("toolsettings").ok_or_else(|| ShimError::missing("no tool settings"))?;
    let synced = toolsettings.int("uv_flag") & 1 != 0;
    let flags = toolsettings.int("uv_sculpt_settings");
    let size = toolsettings.int("uvsculpt.size").max(1) as f32;
    let strength = toolsettings.float("uvsculpt.strength");
    let mut preset = toolsettings.int("uvsculpt.curve_distance_falloff_preset");
    let custom = if preset == 0 { toolsettings.follow("uvsculpt.curve_distance_falloff").and_then(curve::read) } else { None };
    if preset == 0 && custom.is_none() { preset = 1; }
    let bounds = (space.int("flag") & 4 != 0).then(|| tile(space.follow("image"),points[0]));
    let Some(object) = t.active(e) else { return Ok("CANCELLED"); };
    let Some(mesh_id) = e.ptr(object,"data")? else { return Ok("CANCELLED"); };
    let mesh = e.mesh_read_columns(mesh_id)?;
    let record = e.value(mesh_id)?;
    let Some(layer) = mesh.uv_map(record.string("active_uv_map_attribute"))
        .or_else(|| mesh.uv_map(record.string("default_uv_map_attribute"))).or_else(|| mesh.uv_maps.first())
    else { return Ok("CANCELLED"); };
    use super::super::uv::flags as attribute;
    let live=tool==UvSculptTool::Grab && space.int("flag")&(1<<11)!=0;
    let selected = attribute(e,mesh_id,".select_poly",mesh.face_count())?;
    let hidden = attribute(e,mesh_id,".hide_poly",mesh.face_count())?;
    let visible: Vec<_> = selected.iter().zip(&hidden).map(|(&s,&h)| (synced || s) && !h).collect();
    let seams = if e.mesh_attributes(mesh_id)?.iter().any(|a| a.name == "uv_seam") {
        attribute(e,mesh_id,"uv_seam",mesh.edges.len())?
    } else { attribute(e,mesh_id,".uv_seam",mesh.edges.len())? };
    let pin = attribute(e,mesh_id,&format!(".pn.{}",layer.name),layer.values.len())?;
    let sel = super::super::uv_image::UvSettings::read(e, t)?.unwrap_corners(e, mesh_id, &mesh, &layer.name)?;
    let topology = Topology::new(&mesh,&visible,&seams).map_err(ShimError::invalid)?;
    let uv=layer.values.as_ref();
    let (index,representatives,face,next)=element_groups(&mesh,&topology,uv,&visible,&seams,&sel);
    if representatives.is_empty(){return Ok("CANCELLED");}
    let active_island=if flags&2==0 {
        let nearest=index.iter().enumerate().filter(|&(_,i)|*i!=NONE).min_by(|&(a,_),&(b,_)|{
            let d=|i|((Vec2::from(uv[i])-points[0])/step).length_squared();
            d(a).total_cmp(&d(b))
        }).map(|(i,_)|face[i]).unwrap();
        let mut parent=(0..visible.len()).collect::<Vec<_>>();
        for (l,&i) in index.iter().enumerate().filter(|&(_,i)|*i!=NONE) {
            let a=root(&mut parent,face[l]);
            let b=root(&mut parent,face[representatives[i]]);
            parent[a.max(b)]=a.min(b);
        }
        let hit=root(&mut parent,nearest);
        Some((0..visible.len()).map(|f|root(&mut parent,f)==hit).collect::<Vec<_>>())
    }else{None};
    let mut values = layer.values.to_vec();
    let mut changed = false;
    {
        let mut pos=representatives.iter().map(|&l|Vec2::from(uv[l])).collect::<Vec<_>>();
        let mut locked=representatives.iter().map(|&l|{
            (tool!=UvSculptTool::Grab && pin[l]) || active_island.as_ref().is_some_and(|island|!island[face[l]])
        }).collect::<Vec<_>>();
        let mut boundary = vec![false;pos.len()];
        let mut edge_use = BTreeMap::<(usize,usize),usize>::new();
        let mut cotan = Vec::new();
        for (f,&active) in visible.iter().enumerate() {
            if !active || active_island.as_ref().is_some_and(|island|!island[f]){continue;}
            let r = topology.face(f);
            for l in r.clone() {
                let next=next[l];
                let (i,j) = (index[l],index[next]);
                *edge_use.entry((i.min(j),i.max(j))).or_default() += 1;
                if tool != UvSculptTool::Cotan { continue; }
                let prev = if l == r.start { r.end - 1 } else { l - 1 };
                let xyz = |x:usize| Vec3::from(mesh.positions[mesh.corner_verts[x] as usize]);
                for (center,a,b) in [(l,prev,next),(prev,l,next),(next,l,prev)] {
                    let (u,v) = (xyz(a)-xyz(center),xyz(b)-xyz(center));
                    let cross = u.cross(v).length();
                    if cross > f32::EPSILON { cotan.push((index[a],index[b],u.dot(v)/cross)); }
                }
            }
        }
        for (&(i,j),&count) in &edge_use {
            if count == 1 { boundary[i] = true; boundary[j] = true; }
        }
        if flags & 1 != 0 {
            for (lock, &border) in locked.iter_mut().zip(&boundary) { *lock |= border; }
        }
        let edges = if tool == UvSculptTool::Cotan { cotan } else {
            edge_use.into_keys().map(|(a,b)|(a,b,1.)).collect()
        };
        let brush = UvSculpt { locked:&locked, boundary:&boundary, edges:&edges, bounds,
            radius: size * 0.5 * step.x, aspect: aspect.x / aspect.y, strength, invert };
        let falloff=|d|custom.as_ref().map_or_else(||ba_sculpt::preset_falloff(preset,d),|c|c.eval(d));
        if live && pin.iter().zip(&sel).any(|(&p,&s)|p&&s) {
            live_grab(e,object,mesh_id,toolsettings,&mesh,&hidden,&seams,&pin,&sel,&mut values,
                &brush,&pos,&index,&points,&falloff,reports)?;
            changed=values.as_slice()!=uv;
        }else{
            brush.apply(tool,&mut pos,&points,falloff);
            for (l,&i) in index.iter().enumerate() {
                if i==NONE || active_island.as_ref().is_some_and(|island|!island[face[l]]){continue;}
                if pos[i]==Vec2::from(uv[representatives[i]]){continue;}
                let p=pos[i].to_array();
                changed|=p!=values[l];
                values[l]=p;
            }
        }
    }
    if changed { e.foreach_set_floats(mesh_id,"uv_layers",&format!("{}.uv",layer.name),values.as_flattened())?; }
    Ok("FINISHED")
}
