use super::*;
use glam::Vec2;

type Endpoint = (Vec2, (usize,usize));

fn balance(points:&mut[Endpoint],axis:usize) {
    if points.len()<2 {return;}
    let m=super::merge_distance::select_median(points,|n|n.0[axis]);
    let (left,right)=points.split_at_mut(m);
    balance(left,1-axis);
    balance(&mut right[1..],1-axis);
}

fn closest(points:&[Endpoint],axis:usize,query:Vec2,skip:(usize,usize),best:&mut(Option<(usize,usize)>,f32)) {
    if points.is_empty() {return;}
    let m=points.len()/2;
    let (point,index)=points[m];
    let delta=point[axis]-query[axis];
    let side=delta*delta;
    let other=side<best.1 || best.0.is_none()&&side==best.1;
    if other && index!=skip {
        let d=query.distance_squared(point);
        if d<best.1 || d==best.1 && best.0.is_none() {*best=(Some(index),d);}
    }
    let (left,right)=(&points[..m],&points[m+1..]);
    let (near,far)=if delta<0. {(right,left)}else{(left,right)};
    closest(near,1-axis,query,skip,best);
    if other {closest(far,1-axis,query,skip,best);}
}

impl NativeEngine {
    pub fn gp_merge_primitive_endpoints(&mut self, drawing: Handle, back: bool,
                                        project: impl Fn(Vec3) -> Option<Vec2>) -> Result<()> {
        let d = self.value(drawing)?;
        let offsets = gp::offsets(d).ok_or_else(|| ShimError::value("invalid stroke offsets"))?;
        let n = offsets.len() - 1;
        if n == 0 { return Ok(()); }
        let active = if back { 0 } else { n - 1 };
        let cyclic = attribute(d, "cyclic");
        let position = attribute(d, "position");
        let screen = |i| project(Vec3::from_array(float(position, i, [0.; 3])));
        let endpoints = |i: usize| [screen(offsets[i]), screen(offsets[i + 1] - 1)];
        if offsets[active] == offsets[active + 1] { return Ok(()); }
        let query = endpoints(active);
        let mut nearest = [None; 2];
        let mut distance = [900.; 2];
        let mut ties = [false; 2];
        for i in 0..n {
            if int(cyclic, i, 0) != 0 || offsets[i] == offsets[i + 1] { continue; }
            for (j, p) in endpoints(i).into_iter().enumerate() {
                let Some(p) = p else { continue; };
                for side in 0..2 {
                    if i == active && side == j { continue; }
                    let Some(q) = query[side] else { continue; };
                    let d2 = p.distance_squared(q);
                    if d2 < distance[side] || d2 == distance[side] && nearest[side].is_none() {
                        nearest[side] = Some((i, j));
                        distance[side] = d2;
                        ties[side] = false;
                    } else if d2==distance[side] {
                        ties[side] = true;
                    }
                }
            }
        }
        if ties.into_iter().any(|tie|tie) {
            let mut points=Vec::with_capacity(n*2);
            for i in 0..n {
                if int(cyclic,i,0)!=0 || offsets[i]==offsets[i+1] {continue;}
                for (j,p) in endpoints(i).into_iter().enumerate() {
                    if let Some(p)=p {points.push((p,(i,j)));}
                }
            }
            balance(&mut points,0);
            for side in 0..2 {
                if ties[side] && let Some(q)=query[side] {
                    let mut best=(None,distance[side]);
                    closest(&points,0,q,(active,side),&mut best);
                    nearest[side]=best.0;
                }
            }
        }
        let mut next = vec![None; n];
        let mut reverse = vec![false; n];
        if let Some((i, side)) = nearest[0] {
            next[i] = Some(active);
            reverse[i] = side == 0;
        }
        if let Some((i, side)) = nearest[1] && next[active].is_none() {
            next[active] = Some(i);
            reverse[i] = side == 1;
        }
        if nearest == [None; 2] && d.ptr("geometry.point_data.layers") == 0
            && d.ptr("geometry.custom_knots") == 0
            && !gp::attributes(d, gp::GEOMETRY).any(|a| a.kind.0 == 12) {
            return Ok(());
        }
        let mut starts = vec![true; n];
        for i in next.iter().flatten() { starts[*i] = false; }
        let mut reachable = vec![false; n];
        for (i, &start) in starts.iter().enumerate() {
            if !start { continue; }
            let mut at = Some(i);
            while let Some(j) = at.filter(|&j| !reachable[j]) {
                reachable[j] = true;
                at = next[j];
            }
        }
        let mut order = Vec::with_capacity(n);
        let mut seen = vec![false; n];
        for i in 0..n {
            if !starts[i] && reachable[i] { continue; }
            let mut at = Some(i);
            while let Some(j) = at.filter(|&j| !seen[j]) {
                order.push(j);
                seen[j] = true;
                at = next[j];
            }
        }
        let mut point_order = Vec::with_capacity(*offsets.last().unwrap());
        let mut curve_order = Vec::new();
        let mut closed = Vec::new();
        let mut merged_offsets = vec![0];
        let mut first = 0;
        for (i, &curve) in order.iter().enumerate() {
            let range = offsets[curve]..offsets[curve + 1];
            if reverse[curve] { point_order.extend(range.rev().map(Some)); }
            else { point_order.extend(range.map(Some)); }
            if next[curve].is_none() || next[curve] != order.get(i + 1).copied() {
                let begin = order[first];
                curve_order.push(Some(begin));
                closed.push(u8::from(if i == first && next[curve].is_none() {
                    int(cyclic, curve, 0) != 0
                } else { next[curve] == Some(begin) }));
                merged_offsets.push(point_order.len());
                first = i + 1;
            }
        }
        self.writable(drawing)?;
        self.edit(|e| {
            let d = e.value(drawing.key)?;
            attrs::remove_matching(e, drawing.key, gp::GEOMETRY,
                |name| attribute(d, name).is_some_and(|a| a.kind.0 == 12))?;
            attrs::remap(e, drawing.key, gp::GEOMETRY,
                &[(POINT, &point_order), (CURVE, &curve_order), (1, &curve_order)])?;
            attrs::store(e, drawing.key, gp::GEOMETRY, "cyclic", BOOLEAN, CURVE, closed.len(), &closed)?;
            discard_custom_knots(e, drawing.key, closed.len())?;
            discard_deform(e, drawing.key)?;
            write_offsets(e, drawing.key, &merged_offsets)
        })
    }
}
