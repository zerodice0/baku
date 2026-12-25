use super::transfer::subset;
use super::*;
use glam::Vec3;
use std::{collections::BTreeMap, ops::Range};

#[derive(Clone)]
struct Segment {
    drawing: Handle,
    curve: usize,
    range: Range<usize>,
    reversed: bool,
}
#[derive(Clone)]
struct Curve {
    source: Handle,
    index: usize,
    segments: Vec<Segment>,
    cyclic: bool,
    select: bool,
}

fn point_selected(v: Value<'_>, curve: usize, point: usize) -> bool {
    gp_point_selection(gp::attr(v, gp::GEOMETRY, ".selection"), curve, point)
}
fn position(e: &NativeEngine, part: &Segment, first: bool) -> Result<Vec3> {
    let value = e.value(part.drawing)?;
    let i = if first != part.reversed {
        part.range.start
    } else {
        part.range.end - 1
    };
    gp::attr(value, gp::GEOMETRY, "position")
        .and_then(|a| a.float(i))
        .map(Vec3::from_array)
        .ok_or_else(|| ShimError::range("join selection position"))
}
fn reverse_name(name: &str) -> &str {
    match name {
        "handle_left" => "handle_right",
        "handle_right" => "handle_left",
        "handle_type_left" => "handle_type_right",
        "handle_type_right" => "handle_type_left",
        _ => name,
    }
}
fn leftovers(range: Range<usize>, removed: Option<&HashSet<usize>>) -> Vec<Range<usize>> {
    let Some(removed) = removed else {
        return vec![range];
    };
    let mut pieces = Vec::new();
    let mut start = None;
    for i in range.clone() {
        if !removed.contains(&i) {
            start.get_or_insert(i);
        } else if let Some(a) = start.take() {
            pieces.push(a..i);
        }
    }
    if let Some(a) = start {
        pieces.push(a..range.end);
    }
    pieces
}

impl NativeEngine {
    pub fn gp_join_selection(&mut self, data: Handle, mode: &str) -> Result<bool> {
        let Some(layer) = self.gp_active_node(data, false)? else {
            return Ok(false);
        };
        if !self.gp_layer_editable(layer)? {
            return Ok(false);
        }
        let frame = self.frame();
        let Some(key) = self.gp_frame_at(layer, frame)? else {
            return Ok(false);
        };
        let Some(dest) = self.gp_frame_drawing(layer, key)? else {
            return Ok(false);
        };
        let mut spans = Vec::new();
        let mut selected = HashMap::<Handle, HashSet<usize>>::new();
        let mut visited = HashSet::new();
        for l in self.gp_nodes(data, None, gp::LAYER)? {
            if !self.gp_layer_editable(l)? {
                continue;
            }
            for (_, _, drawing) in self.gp_editable_layer_frames(l, frame)? {
                if !visited.insert(drawing) {
                    continue;
                }
                let v = self.value(drawing)?;
                let offsets = gp::offsets(v)
                    .ok_or_else(|| ShimError::range("invalid join selection offsets"))?;
                for (curve, p) in offsets.windows(2).enumerate() {
                    let range = p[0]..p[1];
                    if range.is_empty() {
                        continue;
                    }
                    let push =
                        |range: Range<usize>,
                         spans: &mut Vec<Segment>,
                         selected: &mut HashMap<Handle, HashSet<usize>>| {
                            selected.entry(drawing).or_default().extend(range.clone());
                            spans.push(Segment {
                                drawing,
                                curve,
                                range,
                                reversed: false,
                            });
                        };
                    if mode == "JOINSTROKES" {
                        if range.clone().any(|i| point_selected(v, curve, i)) {
                            push(range, &mut spans, &mut selected);
                        }
                    } else {
                        let mut start = None;
                        for i in range.clone() {
                            if point_selected(v, curve, i) {
                                start.get_or_insert(i);
                            } else if let Some(a) = start.take() {
                                push(a..i, &mut spans, &mut selected);
                            }
                        }
                        if let Some(a) = start {
                            push(a..range.end, &mut spans, &mut selected);
                        }
                    }
                }
            }
        }
        if spans.len() <= 1 {
            return Ok(true);
        }
        // Avoid the quadratic nearest-endpoint walk on hostile imported drawings.
        if spans.len() > 4096 {
            return Err(ShimError::range(
                "Grease Pencil join selection range budget",
            ));
        }
        let mut ends = spans
            .iter()
            .map(|s| Ok([position(self, s, true)?, position(self, s, false)?]))
            .collect::<Result<Vec<_>>>()?;
        let mut ordered = std::collections::VecDeque::from([spans[0].clone()]);
        let [mut begin, mut end] = ends[0];
        for i in 1..spans.len() {
            let mut best = (f32::INFINITY, i, false, false);
            for (j, &[l, r]) in ends.iter().enumerate().skip(i) {
                for (left, right, d) in [
                    (false, false, end.distance_squared(l)),
                    (true, false, begin.distance_squared(l)),
                    (false, true, end.distance_squared(r)),
                    (true, true, begin.distance_squared(r)),
                ] {
                    if d < best.0 {
                        best = (d, j, left, right);
                    }
                }
            }
            let (_, j, rev, rev_new) = best;
            spans.swap(i, j);
            ends.swap(i, j);
            if rev {
                ordered.make_contiguous().reverse();
                for s in &mut ordered {
                    s.reversed = !s.reversed;
                }
                begin = end;
            }
            let mut s = spans[i].clone();
            s.reversed = rev_new;
            ordered.push_back(s);
            end = ends[i][usize::from(!rev_new)];
        }
        let curve = spans
            .iter()
            .find(|s| s.drawing == dest)
            .unwrap_or(&spans[0]);
        let joined = Curve {
            source: curve.drawing,
            index: curve.curve,
            segments: ordered.into(),
            cyclic: false,
            select: mode != "JOINSTROKES",
        };
        let keep_original = mode == "SPLITCOPY";
        let d = self.value(dest)?;
        let offsets = gp::offsets(d)
            .ok_or_else(|| ShimError::range("invalid destination drawing offsets"))?;
        let mut out = Vec::new();
        let original = if keep_original {
            None
        } else {
            selected.get(&dest)
        };
        let cyclic = gp::attr(d, gp::GEOMETRY, "cyclic");
        for (index, p) in offsets.windows(2).enumerate() {
            let p = p[0]..p[1];
            let looped = cyclic.and_then(|a| a.int(index)).unwrap_or(0) != 0;
            let pieces = leftovers(p, original);
            if !pieces.is_empty() && !pieces[0].is_empty() {
                out.push(Curve {
                    source: dest,
                    index,
                    segments: pieces
                        .into_iter()
                        .map(|range| Segment {
                            drawing: dest,
                            curve: index,
                            range,
                            reversed: false,
                        })
                        .collect(),
                    cyclic: looped,
                    select: false,
                });
            }
        }
        out.push(joined);
        self.transaction(|e| {
            e.defer_evaluation(|e| {
                e.edit(|edit| write_curves(edit, dest.key, &out, false))?;
                for (drawing, selected) in selected {
                    if drawing == dest {
                        continue;
                    }
                    if !keep_original {
                        e.edit(|edit| {
                            subset(edit, drawing.key, true, false, |p| !selected.contains(&p))
                        })?;
                    }
                    e.edit(|edit| deselect(edit, drawing.key))?;
                }
                Ok(true)
            })
        })
    }

    pub fn gp_move_selected_curves(&mut self, source: &[(Handle,Handle)], target: Handle, frame: i32, join_fill: bool) -> Result<()> {
        let mut receiver = self.gp_frame_at(target,frame)?.map(|key| self.gp_frame_drawing(target,key)).transpose()?.flatten();
        let mut moved = Vec::new();
        let mut keep = HashMap::new();
        let mut chosen = Vec::new();
        for &(layer,drawing) in source {
            if !join_fill && layer==target && receiver!=Some(drawing) { continue; }
            let value=self.value(drawing)?;
            let offsets=self.gp_offsets(drawing)?;
            if layer!=target {
                let a=self.value(layer)?;
                let b=self.value(target)?;
                let af=|v: Value<'_>| (v.floats::<3>("translation"),v.floats::<3>("rotation"),v.floats::<3>("scale"),v.ptr("base.parent"));
                if af(a)!=af(b) {
                    return Err(ShimError::unsupported("moving Grease Pencil strokes across different layer transforms"));
                }
            }
            let mut remainder=Vec::new();
            for (c,w) in offsets.windows(2).enumerate() {
                let range=w[0]..w[1];
                let select=range.clone().any(|i|point_selected(value,c,i));
                let curve=Curve{source:drawing,index:c,segments:vec![Segment{drawing,curve:c,range,reversed:false}],cyclic:gp::attr(value,gp::GEOMETRY,"cyclic").and_then(|a|a.int(c)).unwrap_or(0)!=0,select};
                if select {
                    if receiver==Some(drawing) {
                        chosen.push(c);
                        remainder.push(curve);
                    } else { moved.push(curve); }
                } else { remainder.push(curve); }
            }
            keep.insert(drawing,remainder);
        }
        if moved.is_empty() && (!join_fill || chosen.len()<2) {return Ok(());}
        if receiver.is_none() {
            self.gp_edit_frame(target,"new",frame,0,false)?;
            receiver=self.gp_frame_drawing(target,frame)?;
        }
        let dest=receiver.ok_or_else(||ShimError::missing("destination drawing"))?;
        let mut original=if let Some(existing)=keep.remove(&dest){existing}else{
            let d=self.value(dest)?;
            self.gp_offsets(dest)?.windows(2).enumerate().map(|(c,w)| {
                let range=w[0]..w[1];
                let select=range.clone().any(|i|point_selected(d,c,i));
                Curve{source:dest,index:c,segments:vec![Segment{drawing:dest,curve:c,range,reversed:false}],cyclic:gp::attr(d,gp::GEOMETRY,"cyclic").and_then(|a|a.int(c)).unwrap_or(0)!=0,select}
            }).collect()
        };
        if !join_fill {
            let mut selected=Vec::new();
            original.retain(|c|if c.select{selected.push(c.clone());false}else{true});
            moved.extend(selected);
        }
        chosen.extend(original.len()..original.len()+moved.len());
        let curves=original.into_iter().chain(moved).collect::<Vec<_>>();
        self.edit(|e|{
            write_curves(e,dest.key,&curves,true)?;
            if join_fill {
                let d=e.value(dest.key)?;
                let col=gp::attr(d,gp::GEOMETRY,"fill_id");
                let mut ids=(0..curves.len()).map(|i|col.and_then(|a|a.int(i)).unwrap_or(0) as i32).collect::<Vec<_>>();
                let id=ids.iter().copied().max().unwrap_or(0).saturating_add(1);
                for i in chosen {ids[i]=id;}
                let bytes=ids.iter().flat_map(|x|x.to_le_bytes()).collect::<Vec<_>>();
                attrs::store(e,dest.key,gp::GEOMETRY,"fill_id",AttrType(3),4,ids.len(),&bytes)?;
            }
            for (d,left) in keep {
                if left.is_empty(){subset(e,d.key,false,false,|_|false)?;}
                else{write_curves(e,d.key,&left,true)?;}
            }
            Ok(())
        })
    }
}
use std::collections::HashMap;

fn deselect(e: &mut Edit<'_>, drawing: Key) -> Result<()> {
    let v = e.value(drawing)?;
    let (points, curves) =
        gp::counts(v).ok_or_else(|| ShimError::range("Grease Pencil selection count"))?;
    for name in [
        ".selection",
        ".selection_handle_left",
        ".selection_handle_right",
    ] {
        let a = gp::attr(v, gp::GEOMETRY, name);
        if a.is_none() && name != ".selection" {
            continue;
        }
        let domain = a.map_or(0, |a| a.domain);
        let n = if domain == 4 { curves } else { points };
        attrs::store(
            e,
            drawing,
            gp::GEOMETRY,
            name,
            a.map_or(AttrType(0), |a| a.kind),
            domain,
            n,
            &vec![0; n * a.and_then(|a| a.kind.size()).unwrap_or(1)],
        )?;
    }
    Ok(())
}
fn write_curves(e: &mut Edit<'_>, d: Key, curves: &[Curve], preserve_selection: bool) -> Result<()> {
    let mut offsets = vec![0];
    let mut columns = BTreeMap::new();
    let mut sources = HashMap::new();
    for c in curves {
        let count = c.segments.iter().map(|p| p.range.len()).sum::<usize>();
        let next = offsets.last().unwrap() + count;
        if next > gp::MAX_POINTS || offsets.len() > gp::MAX_RECORDS {
            return Err(ShimError::range("Grease Pencil joined stroke budget"));
        }
        offsets.push(next);
        for h in std::iter::once(c.source).chain(c.segments.iter().map(|s| s.drawing)) {
            if let std::collections::hash_map::Entry::Vacant(entry) = sources.entry(h) {
                let value = e.value(h.key)?;
                entry.insert(value);
                for a in gp::attributes(value, gp::GEOMETRY).filter(|a| {
                    matches!(a.domain, 0 | 4) && !matches!(a.name, "cyclic" | ".selection")
                }) {
                    if let Some(p) = columns.insert(a.name, (a.kind, a.domain))
                        && p != (a.kind, a.domain)
                    {
                        return Err(ShimError::value(format!(
                            "conflicting join attribute {}",
                            a.name
                        )));
                    }
                }
            }
        }
    }
    for (name, (kind, domain)) in columns {
        let n = if domain == 0 {
            *offsets.last().unwrap()
        } else {
            curves.len()
        };
        let width = kind
            .size()
            .filter(|&n| n > 0)
            .ok_or_else(|| ShimError::unsupported(format!("join attribute {name}")))?;
        let default = attrs::encode(
            kind,
            &match name {
                "radius" => json!(0.01),
                "opacity" => json!(1.),
                _ => attrs::zero(kind),
            },
        )?;
        let mut out = Vec::with_capacity(n * width);
        let mut append = |v: Value<'_>, name: &str, idx: usize| -> Result<()> {
            if name.starts_with(".selection") {
                out.extend_from_slice(&default);
            } else if let Some(a) = gp::attr(v, gp::GEOMETRY, name) {
                out.extend_from_slice(
                    a.element(idx)
                        .ok_or_else(|| ShimError::range("join attribute element"))?,
                );
            } else {
                out.extend_from_slice(&default);
            }
            Ok(())
        };
        for c in curves {
            if domain == 4 {
                append(sources[&c.source], name, c.index)?;
            } else {
                for s in &c.segments {
                    if s.reversed {
                        for i in s.range.clone().rev() {
                            append(sources[&s.drawing], reverse_name(name), i)?;
                        }
                    } else {
                        for i in s.range.clone() {
                            append(sources[&s.drawing], name, i)?;
                        }
                    }
                }
            }
        }
        attrs::store(e, d, gp::GEOMETRY, name, kind, domain, n, &out)?;
    }
    let v = e.value(d)?;
    let old_selection = gp::attr(v, gp::GEOMETRY, ".selection");
    let domain = old_selection.map_or(0, |a| a.domain);
    let kind = old_selection.map_or(AttrType(0), |a| a.kind);
    let mut selection = Vec::new();
    for (i, c) in curves.iter().enumerate() {
        if preserve_selection && domain==0 {
            for s in &c.segments {
                selection.extend(s.range.clone().map(|p|u8::from(point_selected(sources[&s.drawing],s.curve,p))));
            }
            continue;
        }
        selection.resize(
            selection.len()
                + if domain == 4 {
                    1
                } else {
                    offsets[i + 1] - offsets[i]
                },
            u8::from(c.select),
        );
    }
    attrs::store(
        e,
        d,
        gp::GEOMETRY,
        ".selection",
        kind,
        domain,
        selection.len(),
        &if kind == AttrType(5) {
            selection
                .into_iter()
                .flat_map(|v| f32::from(v).to_le_bytes())
                .collect()
        } else {
            selection
        },
    )?;
    let cyclic = curves
        .iter()
        .map(|c| u8::from(c.cyclic))
        .collect::<Vec<_>>();
    attrs::store(
        e,
        d,
        gp::GEOMETRY,
        "cyclic",
        AttrType(0),
        4,
        cyclic.len(),
        &cyclic,
    )?;
    let mut groups = Vec::new();
    let mut maps = HashMap::new();
    for (&h, &v) in &sources {
        let names = grease_pencil_weights::names(v, false);
        let map = names
            .iter()
            .map(|g| {
                groups.iter().position(|s| s == g).unwrap_or_else(|| {
                    groups.push(*g);
                    groups.len() - 1
                })
            })
            .collect::<Vec<_>>();
        let n = gp::counts(v).map_or(0, |(p, _)| p);
        maps.insert(
            h,
            (map, grease_pencil_weights::read(v, false, n, names.len())),
        );
    }
    if !groups.is_empty() {
        let mut rows = Vec::new();
        for c in curves {
            for s in &c.segments {
                let (map, w) = &maps[&s.drawing];
                for i in 0..s.range.len() {
                    let idx = if s.reversed {
                        s.range.end - 1 - i
                    } else {
                        s.range.start + i
                    };
                    rows.push(w[idx].iter().map(|&(n, f)| (map[n], f)).collect::<Vec<_>>());
                }
            }
        }
        grease_pencil_weights::store(e, d, false, &groups, &rows)?;
    }
    write_offsets(e, d, &offsets)
}
