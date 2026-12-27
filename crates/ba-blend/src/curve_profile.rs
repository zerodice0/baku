//! Sampling of `CurveProfile` control points into bevel profile segments.

use crate::Value;

const VECTOR: i64 = 2;
const AUTO: i64 = 1;
const TABLE_LIMIT: usize = 512;

fn vec2(value: Value<'_>) -> glam::Vec2 {
    glam::Vec2::new(value.float("x"), value.float("y"))
}

pub struct ProfilePoint {
    pub center: glam::Vec2,
    pub handles: [glam::Vec2; 2],
    pub types: [i64; 2],
}

pub fn profile_points(record: Value<'_>) -> Vec<ProfilePoint> {
    let mut points: Vec<_> = record.array("path").take(record.int("path_len").max(0) as usize)
        .map(|p| ProfilePoint {
            center: vec2(p),
            handles: [glam::Vec2::from_array(p.floats("h1_loc")), glam::Vec2::from_array(p.floats("h2_loc"))],
            types: [p.int("h1"), p.int("h2")],
        }).collect();
    if points.len() < 2 {
        return points;
    }
    for i in 0..points.len() {
        let p = points[i].center;
        let a = if i == 0 { points[1].center - p } else { p - points[i - 1].center };
        let b = if i + 1 == points.len() { a } else { points[i + 1].center - p };
        let la = a.length();
        let lb = b.length();
        let la = if la == 0. { 1. } else { la };
        let lb = if lb == 0. { 1. } else { lb };
        let t = a / la + b / lb;
        let den = t.length() * 2.5614;
        for (j, d, length, sign) in [(0, a, la, -1.), (1, b, lb, 1.)] {
            match points[i].types[j] {
                AUTO if den != 0. => points[i].handles[j] = p + t * (sign * length / den),
                VECTOR => points[i].handles[j] = p + d * (sign / 3.),
                _ => {}
            }
        }
    }
    points
}

fn sample(points: &[ProfilePoint], count: usize, include_straight: bool) -> Vec<(glam::Vec2, [i64; 2])> {
    let edges = points.len() - 1;
    let mut plan: Vec<_> = points.windows(2).enumerate().map(|(i, edge)| {
        let a = edge[0].handles[1] - edge[0].center;
        let b = edge[1].center - edge[1].handles[0];
        let cos = a.normalize_or_zero().dot(b.normalize_or_zero());
        (i, cos, edge[0].types[1] != VECTOR || edge[1].types[0] != VECTOR, 0)
    }).collect();
    if count >= edges {
        let curved = plan.iter().filter(|row| row.2).count();
        let spread_all = include_straight || curved == 0;
        let distributed = if spread_all { edges } else { curved };
        let common = (count - (edges - distributed)) / distributed;
        for row in &mut plan {
            row.3 = if spread_all || row.2 { common } else { 1 };
        }
    }
    let rest = count - plan.iter().map(|row| row.3).sum::<usize>();
    if rest != 0 {
        plan.sort_unstable_by(|a, b| a.1.total_cmp(&b.1).then(a.0.cmp(&b.0)));
        for row in &mut plan[..rest] {
            row.3 += 1;
        }
        plan.sort_unstable_by_key(|row| row.0);
    }
    let mut samples = Vec::with_capacity(count + 1);
    for (i, _, _, take) in plan {
        if take == 0 {
            continue;
        }
        let (a, b) = (&points[i], &points[i + 1]);
        let [mut p, h1, h2, end] = [a.center, a.handles[1], b.handles[0], b.center];
        let f = take as f32;
        let r1 = 3. * (h1 - p) / f;
        let r2 = 3. * (p - 2. * h1 + h2) / (f * f);
        let r3 = (end - p + 3. * (h1 - h2)) / (f * f * f);
        let (mut d1, mut d2, d3) = (r1 + r2 + r3, 2. * r2 + 6. * r3, 6. * r3);
        for j in 0..take {
            samples.push((p, if j == 0 { a.types } else { [AUTO; 2] }));
            p += d1;
            d1 += d2;
            d2 += d3;
        }
    }
    samples
}

fn table(points: &[ProfilePoint]) -> Vec<(glam::Vec2, [i64; 2])> {
    let count = ((points.len() - 1) * 16).min(TABLE_LIMIT - 1);
    let mut table = sample(points, count, false);
    table.push((glam::Vec2::Y, [0; 2]));
    table
}

type Sample = (glam::Vec2, [i64; 2]);
pub type RnaSample = ([f32; 2], [i64; 2]);

/// Evaluation tables of a `CurveProfile`, computed from its control points.
pub struct CurveProfileSamples {
    table: Vec<Sample>,
    lengths: Vec<f32>,
    pub segments: Vec<RnaSample>,
}

impl CurveProfileSamples {
    /// `None` unless `record` is a profile with at least two points.
    pub fn from_record(record: Value<'_>) -> Option<Self> {
        if record.ty() != "CurveProfile" {
            return None;
        }
        let points = profile_points(record);
        if points.len() < 2 {
            return None;
        }
        let table = table(&points);
        let mut lengths = Vec::with_capacity(table.len());
        lengths.push(0.);
        for edge in table.windows(2) {
            lengths.push(lengths.last().copied().unwrap_or_default() + edge[0].0.distance(edge[1].0));
        }
        let count = record.int("segments_len").clamp(0, i16::MAX.into()) as usize;
        let flag = record.int("flag");
        let segments = if count == 0 || flag & 8 != 0 {
            Vec::with_capacity(count)
        } else {
            sample(&points, count, flag & 4 != 0).into_iter()
                .map(|(p, handles)| (p.to_array(), handles)).collect()
        };
        let mut samples = Self { table, lengths, segments };
        if flag & 8 != 0 {
            for i in 0..count {
                let p = samples.evaluate(i as f32 / count as f32);
                samples.segments.push((p, [0; 2]));
            }
        }
        Some(samples)
    }

    pub fn evaluate(&self, portion: f32) -> [f32; 2] {
        let at = portion * self.lengths[self.lengths.len() - 1];
        let i = self.lengths[1..].partition_point(|&v| v < at)
            .min(self.table.len() - 2);
        let span = self.lengths[i + 1] - self.lengths[i];
        let p = self.table[i].0;
        if span == 0. {
            p.to_array()
        } else {
            p.lerp(self.table[i + 1].0, (at - self.lengths[i]) / span).to_array()
        }
    }
}
