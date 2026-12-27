use super::{Rna, Value, Vec2, Vec3, path_point, snap_delta};

#[derive(Clone, Copy)]
enum Mode {
    Idle,
    Extruding(Vec2),
    Point { index: usize, origin: Option<Vec2> },
    All { action: Transform, origin: Vec2, center: Vec2 },
    Radius { reference: f32, before: i32 },
    Opacity { reference: f32, before: f32 },
}
#[derive(Clone, Copy)]
enum Transform { Move, Rotate, Scale }

pub(super) struct Replay {
    pub controls: Vec<Vec2>,
    pub subdivision: usize,
    pub diameter: i32,
    pub strength: f32,
}

pub(super) fn replay(
    kind: &str, parts: usize, start: Vec2, end: Option<Vec2>, path: &[Value],
    modifiers: [bool; 2], mut subdivision: usize, mut diameter: i32, mut strength: f32,
    ui_scale: f32, place: impl Fn(Vec2) -> Rna<Vec3>, screen: impl Fn(Vec3) -> Rna<Vec2>,
) -> Rna<Option<Replay>> {
    let closed = matches!(kind, "BOX" | "CIRCLE");
    let polyline = kind == "POLYLINE";
    let mut saved = vec![place(start)?];
    let mut controls = vec![saved[0]; parts + 1];
    let mut mode = Mode::Extruding(start);
    let mut mouse = start;
    let mut confirmed = false;
    let span = 200. * ui_scale;
    for event in path {
        let action = event.get("action").and_then(Value::as_str);
        if action == Some("CONFIRM") { confirmed = true; break; }
        if action == Some("CANCEL") { return Ok(None); }
        if event.get("x").is_some() || event.get("y").is_some() { mouse = path_point(event)?; }
        let modifiers = ["shift", "alt"].map(|key|event.get(key).and_then(Value::as_bool).unwrap_or(false));
        match action {
            Some("RIGHT_PRESS") => {
                if matches!(mode, Mode::Idle) { return Ok(None); }
                match mode {
                    Mode::Radius { before, .. } => diameter = before,
                    Mode::Opacity { before, .. } => strength = before,
                    _ => {}
                }
                mode = Mode::Idle;
                controls.clone_from(&saved);
            }
            Some("RELEASE") => mode = Mode::Idle,
            Some("MOVE_CONTROL") => {
                if let Some(i) = event.get("index").and_then(Value::as_u64).map(|i|i as usize).filter(|&i|i<controls.len()) {
                    saved.clone_from(&controls);
                    point(closed, i, mouse, None, &saved, &mut controls, &place, &screen)?;
                    mode = Mode::Idle;
                }
            }
            Some("GRAB" | "ROTATE" | "SCALE") if matches!(mode, Mode::Idle) => {
                saved.clone_from(&controls);
                let action = match action { Some("ROTATE") => Transform::Rotate, Some("SCALE") => Transform::Scale, _ => Transform::Move };
                mode = Mode::All { action, origin: mouse, center: center(&saved, closed, &screen)? };
            }
            Some("CHANGE_RADIUS") if matches!(mode, Mode::Idle) => {
                saved.clone_from(&controls);
                mode = Mode::Radius { reference: mouse.x - diameter as f32, before: diameter };
            }
            Some("CHANGE_OPACITY") if matches!(mode, Mode::Idle) => {
                saved.clone_from(&controls);
                mode = Mode::Opacity { reference: mouse.x - strength * span, before: strength };
            }
            Some("INCREASE_SUBDIVISION") => subdivision += 1,
            Some("DECREASE_SUBDIVISION") => subdivision = subdivision.saturating_sub(1),
            Some("EXTRUDE" | "PRESS") if matches!(mode, Mode::Idle) || polyline && action==Some("EXTRUDE") => {
                let hit = if action==Some("PRESS") { hover(&controls,mouse,parts,closed,&screen)? } else { None };
                saved.clone_from(&controls);
                if let Some(index)=hit {
                    let origin = if closed&&index==1 || !closed&&index%parts!=0 { Some(mouse) } else { None };
                    mode = Mode::Point {index,origin};
                } else if !closed && (action==Some("EXTRUDE") || polyline) {
                    let origin=screen(*controls.last().unwrap())?;
                    let value=place(if polyline {mouse}else{origin})?;
                    if polyline && controls.len()==2 && controls[0]==controls[1] {controls[1]=value;}
                    else {controls.resize(controls.len()+parts,value);}
                    mode=Mode::Extruding(origin);
                } else if action==Some("PRESS") {
                    mode=Mode::All{action:Transform::Move,origin:mouse,center:Vec2::ZERO};
                }
            }
            None if polyline && matches!(mode, Mode::Idle) => {
                let from=screen(*controls.last().unwrap())?;
                saved.clone_from(&controls);
                controls.push(place(mouse)?);
                mode=Mode::Extruding(from);
            }
            _ => {}
        }
        match &mut mode {
            Mode::Idle => {},
            Mode::Extruding(origin) => {
                extrusion(kind,parts,*origin,mouse,modifiers,&mut controls,&place)?;
                if action.is_none() && polyline {mode=Mode::Idle;}
            }
            Mode::Point{index,origin} => point(closed,*index,mouse,*origin,&saved,&mut controls,&place,&screen)?,
            Mode::All{action,origin,center} => {
                let (a,b)=(*origin-*center,mouse-*center);
                let angle=a.x.atan2(a.y)-b.x.atan2(b.y);
                let (sin,cos)=angle.sin_cos();
                let scale=if a.length_squared()==0. {1.}else{b.length()/a.length()};
                for (p,&old) in controls.iter_mut().zip(&saved) {
                    let old=screen(old)?;
                    let d=old-*center;
                    *p=place(match action {
                        Transform::Move=>old+mouse-*origin,
                        Transform::Rotate=>*center+Vec2::new(cos*d.x-sin*d.y,sin*d.x+cos*d.y),
                        Transform::Scale=>*center+d*scale,
                    })?;
                }
            }
            Mode::Radius{reference,..}=>{*reference=reference.min(mouse.x);diameter=((mouse.x-*reference) as i32).clamp(1,10000);}
            Mode::Opacity{reference,..}=>{*reference=reference.clamp(mouse.x-span,mouse.x);strength=(mouse.x-*reference)/span;}
        }
    }
    if let Mode::Extruding(origin)=mode && !confirmed && let Some(end)=end {
        extrusion(kind,parts,origin,end,modifiers,&mut controls,&place)?;
    }
    Ok(Some(Replay{controls:controls.into_iter().map(screen).collect::<Rna<_>>()?,subdivision,diameter,strength}))
}

fn extrusion(kind:&str,parts:usize,start:Vec2,end:Vec2,[shift,alt]:[bool;2],controls:&mut [Vec3],
             place:&impl Fn(Vec2)->Rna<Vec3>)->Rna<()> {
    let delta=snap_delta(kind,end-start,shift);
    let first=controls.len()-parts-1;
    let a=place(if alt&&first==0 {start-delta}else{start})?;
    let b=place(start+delta)?;
    for (i,p) in controls[first..].iter_mut().enumerate() {*p=a.lerp(b,i as f32/parts as f32);}
    Ok(())
}

fn hover(controls:&[Vec3],mouse:Vec2,parts:usize,closed:bool,screen:&impl Fn(Vec3)->Rna<Vec2>)->Rna<Option<usize>> {
    let mut best=None;
    let mut distance=600f32.powi(2);
    for (i,&p) in controls.iter().enumerate().rev() {
        let d=screen(p)?.distance_squared(mouse);
        if d<=400. {return Ok(Some(i));}
        if !closed && i%parts!=0 && d<distance {distance=d;best=Some(i);}
    }
    Ok(best)
}
fn center(saved:&[Vec3],closed:bool,screen:&impl Fn(Vec3)->Rna<Vec2>)->Rna<Vec2> {
    if closed && let Some(&p)=saved.get(1) {return screen(p);}
    Ok(saved.iter().try_fold(Vec2::ZERO,|sum,&p|->Rna<_>{Ok(sum+screen(p)?)})?/saved.len() as f32)
}
fn point(closed:bool,i:usize,mouse:Vec2,origin:Option<Vec2>,saved:&[Vec3],controls:&mut[Vec3],
         place:&impl Fn(Vec2)->Rna<Vec3>,screen:&impl Fn(Vec3)->Rna<Vec2>)->Rna<()> {
    let mouse=if let Some(origin)=origin {screen(saved[i])?+mouse-origin}else{mouse};
    controls[i]=place(mouse)?;
    if closed && controls.len()==3 {
        if i==1 {
            let delta=mouse-screen(saved[1])?;
            for (p,&old) in controls.iter_mut().zip(saved) {*p=place(screen(old)?+delta)?;}
        }else{
            let other=screen(saved[2-i])?;
            controls[1]=place((mouse+other)*0.5)?;
        }
    }
    Ok(())
}
