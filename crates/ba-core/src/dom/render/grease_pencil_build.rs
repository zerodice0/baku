use super::*;

fn timing(strokes: &[&Stroke], elapsed: f32, duration: f32, speed: f32, gap: f32) -> f32 {
    if elapsed <= 0. {
        return 0.;
    }
    if duration <= 0. {
        return 1.;
    }
    let mut schedule = Vec::with_capacity(strokes.len());
    let mut end = 0.;
    let mut shift = strokes.first().map_or(0., |s| s.init_time);
    for (i, s) in strokes.iter().enumerate() {
        let desired = if s.init_time == 0. {
            end
        } else {
            s.init_time - shift
        };
        let start = if i == 0 {
            0.
        } else {
            end + (desired - end).abs().min(gap)
        };
        shift += (desired - start).max(0.);
        let d = s.points.last().map_or(0., |p| p.time);
        let estimate = d == 0. && s.points.len() > 1;
        end = start + if estimate { 1. } else { d };
        schedule.push((start, estimate));
    }
    let limit = elapsed * (end / duration).max(speed);
    let total = strokes.iter().map(|s| s.points.len()).sum::<usize>();
    let mut k = 0;
    for (s, (start, estimate)) in strokes.iter().zip(schedule) {
        for (j, p) in s.points.iter().enumerate() {
            let t = if estimate {
                j as f32 / (s.points.len() - 1) as f32
            } else {
                p.time
            };
            if start + t >= limit {
                return k as f32 / total.max(1) as f32;
            }
            k += 1;
        }
    }
    1.
}
fn length(s: &Stroke) -> f32 {
    let mut previous = None;
    let mut first = Vec3::ZERO;
    let mut total = 0.;
    let mut add = |p: Vec3| {
        if let Some(prev) = previous {
            total += p.distance(prev);
        } else {
            first = p;
        }
        previous = Some(p);
    };
    if !s
        .spline
        .sample(s.points.len(), s.cyclic, |i| s.points[i].xyz, |p, _| add(p))
    {
        for p in &s.points {
            add(p.xyz);
        }
    }
    if s.cyclic
        && let Some(p) = previous
    {
        total += p.distance(first);
    }
    total
}

pub(super) fn evaluate(
    m: Value<'_>,
    data: Value<'_>,
    frame: i32,
    time: time::FrameContext,
    origin: Option<Vec3>,
    groups: &[&str],
    strokes: &mut Vec<Stroke>,
    filter: impl Fn(&Stroke) -> bool,
) {
    if strokes.is_empty()
        || m.int("flag") & 1 != 0
            && ((frame as f32) < m.float("start_frame") || (frame as f32) > m.float("end_frame"))
    {
        return;
    }
    let length = m.float("length").max(1.);
    let key = time.key.map_or(frame, |k| k.number);
    let duration = time.next.map_or(length, |k| k.saturating_sub(key) as f32);
    let mode = m.int("mode");
    let prior = if mode == 2 {
        time.previous
            .and_then(|f| gp::drawing_at(data, f.index))
            .and_then(gp::counts)
            .map_or(0, |(_, c)| c)
    } else {
        0
    };
    let prior = if prior < strokes.len() { prior } else { 0 };
    let mut picked = strokes
        .drain(..)
        .enumerate()
        .map(|(i, s)| (i >= prior && filter(&s), s))
        .collect::<Vec<_>>();
    if let Some(at) = origin {
        let distance = |s: &Stroke| {
            s.points[0]
                .xyz
                .distance_squared(at)
                .max(s.points[s.points.len() - 1].xyz.distance_squared(at))
        };
        picked.sort_by(|(_, a), (_, b)| distance(a).total_cmp(&distance(b)));
    }
    let passed = frame.saturating_sub(key) as f32;
    let fraction = match m.int("time_mode") {
        1 => m.float("percentage_fac"),
        2 => {
            let scene = data.file().ids("SC").next();
            let fps = scene.map_or(24., |s| {
                s.int("r.frs_sec") as f32 / s.float("r.frs_sec_base").max(f32::EPSILON)
            });
            let ordered = picked.iter().map(|(_, s)| s).collect::<Vec<_>>();
            timing(
                &ordered,
                passed / fps,
                duration / fps,
                m.float("speed_fac"),
                m.float("speed_maxgap"),
            )
        }
        _ => (((passed / duration.min(length) * length).round() - m.float("start_delay").trunc())
            / length)
            .clamp(0., 1.),
    };
    let fade = if m.int("flag") & 16384 != 0 {
        m.float("fade_fac")
    } else {
        0.
    };
    let transition = m.int("transition");
    let reverse = transition == 2;
    let full = fraction * (1. + fade);
    let (factor, start) = if transition == 0 {
        (full, full - fade)
    } else {
        (1. - (full - fade), 1. - full)
    };
    let group = groups.iter().position(|&g| g == m.string("target_vgname"));
    let opacity = m.float("fade_opacity_strength");
    let radius = m.float("fade_thickness_strength");
    let weaken = |p: &mut Point, w: f32| {
        p.opacity *= 1. - w * opacity;
        p.radius *= 1. - w * radius;
        if let Some(i) = group {
            match p.weights.binary_search_by_key(&i, |p| p.0) {
                Ok(j) => p.weights[j].1 = w,
                Err(j) => p.weights.insert(j, (i, w)),
            }
        }
    };
    if mode == 1 {
        let lengths = picked
            .iter()
            .map(|(_, s)| self::length(s))
            .collect::<Vec<_>>();
        let max = lengths.iter().copied().fold(0., f32::max);
        let end_aligned = (m.int("time_alignment") == 1) ^ (transition != 0);
        for ((show, mut s), len) in picked.into_iter().zip(lengths) {
            if !show {
                strokes.push(s);
                continue;
            }
            let n = s.points.len();
            let curve_factor = |v: f32| {
                if len == 0. {
                    if v > 0.5 { 1. } else { 0. }
                } else {
                    v * (max / len) - if end_aligned { max / len - 1. } else { 0. }
                }
            };
            let count = (n as f32 * curve_factor(factor.clamp(0., 1.)).clamp(0., 1.)) as usize;
            if count == 0 {
                continue;
            }
            let a = (n as f32 * curve_factor(start)).trunc();
            let b = (n as f32 * curve_factor(factor)).trunc();
            let from = if reverse { n - count } else { 0 };
            if fade > 0. && a != b {
                for k in from..from + count {
                    let v = if reverse {
                        1. - ((k as f32 - n as f32 + b) / (b - a).abs()).clamp(0., 1.)
                    } else {
                        ((k as f32 - a) / (b - a).abs()).clamp(0., 1.)
                    };
                    weaken(&mut s.points[k], v);
                }
            }
            s.points.truncate(from + count);
            s.points.drain(..from);
            s.cyclic &= count == n;
            strokes.push(s);
        }
        return;
    }
    let selected = picked
        .iter()
        .filter(|(show, _)| *show)
        .map(|(_, s)| s.points.len())
        .sum::<usize>();
    let mut keep = (selected as f32 * factor.clamp(0., 1.)) as usize;
    let a = (selected as f32 * start).trunc();
    let b = (selected as f32 * factor).trunc();
    let mut progress = 0;
    let (mut unaffected, mut affected): (Vec<_>, Vec<_>) =
        picked.into_iter().partition(|(s, _)| !*s);
    strokes.extend(unaffected.drain(..).map(|(_, s)| s));
    if reverse {
        affected.reverse();
    }
    let base = strokes.len();
    for (_, mut s) in affected {
        let n = s.points.len();
        let count = n.min(keep);
        if count == 0 {
            break;
        }
        let from = if reverse { n - count } else { 0 };
        if fade > 0. && a != b {
            for k in 0..count {
                let i = if reverse { n - 1 - k } else { k };
                weaken(
                    &mut s.points[i],
                    ((progress as f32 + k as f32 - a) / (b - a).abs()).clamp(0., 1.),
                );
            }
        }
        s.points.truncate(from + count);
        s.points.drain(..from);
        s.cyclic &= count == n;
        strokes.push(s);
        keep -= count;
        progress += count;
    }
    if reverse {
        strokes[base..].reverse();
    }
}
