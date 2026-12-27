use crate::dom::{Handle, NativeEngine, Result, ShimError, edit::{Key, write_uint}};
use crate::dom::nested::geometry::field_layout;
use std::{collections::HashMap, sync::Arc};

use ba_blend::curve_profile::profile_points;
pub(in crate::dom) use ba_blend::curve_profile::CurveProfileSamples;

fn vec2(value: ba_blend::Value<'_>) -> glam::Vec2 {
    glam::Vec2::new(value.float("x"), value.float("y"))
}

const VECTOR: i64 = 2;
const AUTO: i64 = 1;
const TABLE_LIMIT: usize = 512;
const SELECTION: u64 = 0b11_1111;

fn profile_samples(record: ba_blend::Value<'_>) -> Result<CurveProfileSamples> {
    CurveProfileSamples::from_record(record).ok_or_else(|| {
        if record.ty() != "CurveProfile" {
            ShimError::rna_type("expected a CurveProfile")
        } else {
            ShimError::value("curve profile has fewer than two points")
        }
    })
}

impl NativeEngine {
    fn curve_profile_samples(&self, profile: Handle) -> Result<Arc<CurveProfileSamples>> {
        let value = self.value(profile)?;
        if let Some(samples) = self.doc.curve_profiles.as_ref().and_then(|samples| samples.get(&profile)) {
            return Ok(Arc::clone(samples));
        }
        Ok(Arc::new(profile_samples(value)?))
    }

    pub(super) fn preserve_curve_profile_samples(&mut self, profile: Handle) -> Result<()> {
        if self.doc.curve_profiles.as_ref().is_some_and(|samples| samples.contains_key(&profile)) {
            return Ok(());
        }
        self.refresh_curve_profile_samples(profile)
    }

    fn refresh_curve_profile_samples(&mut self, profile: Handle) -> Result<()> {
        let samples = Arc::new(profile_samples(self.value(profile)?)?);
        Arc::make_mut(self.doc.curve_profiles.get_or_insert_with(|| Arc::new(HashMap::new())))
            .insert(profile, samples);
        Ok(())
    }

    pub fn curve_profile_add_point(&mut self, profile: Handle, x: f32, y: f32) -> Result<Option<Handle>> {
        self.writable(profile)?;
        let record = self.value(profile)?;
        if record.ty() != "CurveProfile" {
            return Err(ShimError::rna_type("expected a CurveProfile"));
        }
        let len = record.int("path_len").max(0) as usize;
        if len == TABLE_LIMIT - 1 {
            return Ok(None);
        }
        let mut points = record.array("path").take(len);
        let mut previous = points.next().ok_or_else(|| ShimError::missing("curve profile path"))?;
        let mut distance = f32::MAX;
        let mut insert = 0;
        let mut handle = AUTO;
        for (i, next) in points.enumerate() {
            let (ax, ay) = (previous.float("x"), previous.float("y"));
            let (dx, dy) = (next.float("x") - ax, next.float("y") - ay);
            let denom = dx * dx + dy * dy;
            let t = if denom == 0. { 0. } else { ((dx * (x - ax) + dy * (y - ay)) / denom).clamp(0., 1.) };
            let (ex, ey) = (x - (ax + t * dx), y - (ay + t * dy));
            let candidate = ex * ex + ey * ey;
            if candidate < distance {
                distance = candidate;
                insert = i + 1;
                handle = if previous.int("h2") == VECTOR && next.int("h1") == VECTOR { VECTOR } else { AUTO };
            }
            previous = next;
        }
        if insert == 0 {
            return Err(ShimError::value("curve profile needs at least two finite points"));
        }
        self.preserve_curve_profile_samples(profile)?;
        let key = self.edit(|e| {
            let profile_value = e.value(profile.key)?;
            let path = profile_value.data("path").ok_or_else(|| ShimError::missing("curve profile path"))?;
            let (x_at, _, stride) = field_layout(e, "CurveProfilePoint", "x")?;
            let (y_at, _, _) = field_layout(e, "CurveProfilePoint", "y")?;
            let (flag, flag_size, _) = field_layout(e, "CurveProfilePoint", "flag")?;
            let (h1, _, _) = field_layout(e, "CurveProfilePoint", "h1")?;
            let (h2, _, _) = field_layout(e, "CurveProfilePoint", "h2")?;
            let (backref, ptr_size, _) = field_layout(e, "CurveProfilePoint", "profile")?;
            let key = e.add(profile.owner(), "CurveProfilePoint", len + 1)?;
            let endian = e.file.header().endian;
            let bytes = e.bytes_mut(key)?;
            let prefix = insert * stride;
            let end = len * stride;
            let path = path.get(..end).ok_or_else(|| ShimError::range("truncated curve profile path"))?;
            bytes[..prefix].copy_from_slice(&path[..prefix]);
            bytes[prefix + stride..].copy_from_slice(&path[prefix..]);
            for (i, row) in bytes.chunks_exact_mut(stride).enumerate() {
                let flags = if i == insert {
                    1
                } else {
                    let before = profile_value.owned_at(profile_value.ptr("path"), if i < insert { i } else { i - 1 })
                        .ok_or_else(|| ShimError::missing("curve profile point"))?;
                    before.int("flag") as u64 & !SELECTION & u64::from(u16::MAX)
                };
                if i == insert {
                    write_uint(endian, &mut row[x_at..x_at + 4], x.to_bits().into())?;
                    write_uint(endian, &mut row[y_at..y_at + 4], y.to_bits().into())?;
                    row[h1] = handle as u8;
                    row[h2] = handle as u8;
                }
                write_uint(endian, &mut row[flag..flag + flag_size], flags)?;
                write_uint(endian, &mut row[backref..backref + ptr_size], profile.old())?;
            }
            e.ptr(profile.key, "path", key.old())?;
            e.int(profile.key, "path_len", len as i64 + 1)?;
            e.delete(Key::data(profile.owner(), profile_value.ptr("path")))?;
            Ok(key)
        })?;
        Ok(Some(Handle { row: Some(insert), ..self.handle(key)? }))
    }

    pub fn curve_profile_remove_point(&mut self, profile: Handle, point: Handle) -> Result<()> {
        self.writable(profile)?;
        let value = self.value(profile)?;
        let item = self.value(point)?;
        if value.ty() != "CurveProfile" || item.ty() != "CurveProfilePoint" {
            return Err(ShimError::rna_type("expected a CurveProfile and a CurveProfilePoint"));
        }
        let size = value.int("path_len").max(0) as usize;
        let row = point.row.filter(|&i| i > 0 && i < size);
        let Some(row) = row.filter(|_| size > 2 && value.ptr("path") == point.old() && profile.owner() == point.owner()) else {
            return Err(ShimError::value("Unable to remove path point"));
        };
        let stride = item.bytes().len();
        self.preserve_curve_profile_samples(profile)?;
        self.edit(|e| {
            let source = e.value(profile.key)?.data("path").filter(|b| b.len() >= size * stride)
                .ok_or_else(|| ShimError::missing("curve profile path"))?;
            let new = e.add(profile.owner(), "CurveProfilePoint", size - 1)?;
            let dst = e.bytes_mut(new)?;
            let split = row * stride;
            dst[..split].copy_from_slice(&source[..split]);
            dst[split..].copy_from_slice(&source[split + stride..size * stride]);
            e.ptr(profile.key, "path", new.old())?;
            e.int(profile.key, "path_len", size as i64 - 1)?;
            e.delete(point.key)
        })
    }

    pub(super) fn curve_profile_of_point(&self, point: Handle) -> Result<Option<Handle>> {
        let value = self.value(point)?;
        let address = value.ptr("profile");
        if address == 0 {
            return Ok(None);
        }
        self.handle(Key::data(point.owner(), address)).map(Some)
    }

    pub(super) fn curve_profile_selected_handle_set(&mut self, point: Handle, ty: i64) -> Result<()> {
        let Some(profile) = self.curve_profile_of_point(point)? else {
            return Ok(());
        };
        self.writable(profile)?;
        self.edit(|e| {
            let record = e.value(profile.key)?;
            let points = profile_points(record);
            let count = record.int("path_len").max(0) as usize;
            let (h1, _, stride) = field_layout(e, "CurveProfilePoint", "h1")?;
            let (h2, _, _) = field_layout(e, "CurveProfilePoint", "h2")?;
            let (h1_loc, _, _) = field_layout(e, "CurveProfilePoint", "h1_loc")?;
            let (h2_loc, _, _) = field_layout(e, "CurveProfilePoint", "h2_loc")?;
            let (flag, flag_size, _) = field_layout(e, "CurveProfilePoint", "flag")?;
            let endian = e.file.header().endian;
            for (i, p) in record.array("path").take(count).enumerate() {
                let mut flags = p.int("flag");
                if flags & 7 == 0 {
                    continue;
                }
                let dst = e.bytes_mut(point.key)?;
                let row = &mut dst[i * stride..(i + 1) * stride];
                row[h1] = ty as u8;
                row[h2] = ty as u8;
                if matches!(ty, AUTO | VECTOR) {
                    let active = if flags & 0b11_0000 != 0 { 8 } else { 0 };
                    flags = (flags & !0b11_0110) | 1 | active;
                    write_uint(endian, &mut row[flag..flag + flag_size], flags as u64 & u64::from(u16::MAX))?;
                } else {
                    // Preserve computed AUTO/VECTOR locations when making a
                    // handle editable; ALIGN mirrors the second one.
                    let [a, b] = points[i].handles;
                    let second = if ty == 3 { 2. * points[i].center - a } else { b };
                    for (offset, v) in [(h1_loc, a), (h2_loc, second)] {
                        for (j, n) in v.to_array().into_iter().enumerate() {
                            let at = offset + j * 4;
                            write_uint(endian, &mut row[at..at + 4], n.to_bits().into())?;
                        }
                    }
                }
            }
            Ok(())
        })?;
        self.curve_profile_update(profile, None, None, false, false)
    }

    pub fn curve_profile_update(
        &mut self,
        profile: Handle,
        init_segments: Option<i64>,
        flags: Option<i64>,
        clamp_points: bool,
        dedup: bool,
    ) -> Result<()> {
        self.writable(profile)?;
        let value = self.value(profile)?;
        if value.ty() != "CurveProfile" {
            return Err(ShimError::rna_type("expected a CurveProfile"));
        }
        let flag = flags.unwrap_or(value.int("flag"));
        let segments = init_segments.map(|n| n.clamp(1, 1000)).unwrap_or(value.int("segments_len"));
        self.edit(|e| {
            let record = e.value(profile.key)?;
            let clip = record.field("clip_rect").ok_or_else(|| ShimError::missing("clip_rect"))?;
            let view = record.field("view_rect").ok_or_else(|| ShimError::missing("view_rect"))?;
            let flags = flag | if segments != record.int("segments_len") { 1 << 4 } else { 0 };
            e.int(profile.key, "flag", flags)?;
            e.int(profile.key, "segments_len", segments)?;
            e.int(profile.key, "changed_timestamp", i64::from((record.int("changed_timestamp") as i32).wrapping_add(1)))?;
            if flags & 1 == 0 && !dedup {
                return Ok(());
            }
            let [xmin, xmax, ymin, ymax] = ["xmin", "xmax", "ymin", "ymax"].map(|key| clip.float(key));
            if flag & 1 != 0 {
                for (lo, hi, axis) in [(xmin, xmax, "x"), (ymin, ymax, "y")] {
                    if view.float(&format!("{axis}max")) - view.float(&format!("{axis}min")) > hi - lo {
                        e.floats(profile.key, &format!("view_rect.{axis}min"), &[lo])?;
                        e.floats(profile.key, &format!("view_rect.{axis}max"), &[hi])?;
                    }
                }
            }
            let clamp = flag & 1 != 0 && clamp_points;
            let len = record.int("path_len").max(0) as usize;
            if !clamp && (!dedup || len <= 2) {
                return Ok(());
            }
            let old = Key::data(profile.owner(), record.ptr("path"));
            let (x, _, stride) = field_layout(e, "CurveProfilePoint", "x")?;
            let (y, _, _) = field_layout(e, "CurveProfilePoint", "y")?;
            let (selected, selected_size, _) = field_layout(e, "CurveProfilePoint", "flag")?;
            let endian = e.file.header().endian;
            let clip_point = |p: glam::Vec2| {
                if clamp {
                    glam::Vec2::new(p.x.clamp(xmin, xmax), p.y.clamp(ymin, ymax))
                } else {
                    p
                }
            };
            let mut remove = None;
            let mut merge_selection = None;
            let mut path = old;
            if dedup && len > 2 {
                let threshold = (0.01 * (xmax - xmin)).powi(2);
                let mut previous = None;
                for (i, p) in record.array("path").take(len).enumerate() {
                    let pos = clip_point(vec2(p));
                    let flags = p.int("flag");
                    if let Some((prior, prior_flags)) = previous && pos.distance_squared(prior) < threshold {
                        let (keep, deleted, flag) = if i == 1 { (0, 1, prior_flags | (flags & 9)) }
                            else { (i, i - 1, flags | (prior_flags & 9)) };
                        remove = Some(deleted);
                        merge_selection = Some((keep, flag as u64 & u64::from(u16::MAX)));
                        let src = record.data("path").filter(|b| b.len() >= len * stride)
                            .ok_or_else(|| ShimError::missing("curve profile path"))?;
                        path = e.add(profile.owner(), "CurveProfilePoint", len - 1)?;
                        let split = deleted * stride;
                        let dst = e.bytes_mut(path)?;
                        dst[..split].copy_from_slice(&src[..split]);
                        dst[split..].copy_from_slice(&src[split + stride..len * stride]);
                        e.ptr(profile.key, "path", path.old())?;
                        e.int(profile.key, "path_len", len as i64 - 1)?;
                        e.delete(old)?;
                        break;
                    }
                    previous = Some((pos, flags));
                }
            }
            for (i, p) in record.array("path").take(len).enumerate() {
                if Some(i) == remove {
                    continue;
                }
                let row = i - usize::from(remove.is_some_and(|deleted| deleted < i));
                let pos = vec2(p);
                let clamped = clip_point(pos);
                if clamped != pos {
                    let dst = e.bytes_mut(path)?;
                    for (offset, v) in [(x, clamped.x), (y, clamped.y)] {
                        let at = row * stride + offset;
                        write_uint(endian, &mut dst[at..at + 4], v.to_bits().into())?;
                    }
                }
                if let Some((keep, flag)) = merge_selection && keep == i {
                    let at = row * stride + selected;
                    write_uint(endian, &mut e.bytes_mut(path)?[at..at + selected_size], flag)?;
                }
            }
            Ok(())
        })?;
        self.refresh_curve_profile_samples(profile)
    }

    pub fn curve_profile_evaluate(&self, profile: Handle, portion: f32) -> Result<[f32; 2]> {
        Ok(self.curve_profile_samples(profile)?.evaluate(portion.clamp(0., 1.)))
    }

    pub fn curve_profile_segments(&self, profile: Handle) -> Result<serde_json::Value> {
        Ok(serde_json::json!(&self.curve_profile_samples(profile)?.segments))
    }

    pub fn curve_profile_reset_view(&mut self, profile: Handle) -> Result<()> {
        self.writable(profile)?;
        self.edit(|e| {
            let record = e.value(profile.key)?;
            if record.ty() != "CurveProfile" {
                return Err(ShimError::rna_type("expected a CurveProfile"));
            }
            let clip = record.field("clip_rect").ok_or_else(|| ShimError::missing("clip_rect"))?;
            e.field(profile.key, "view_rect")?.copy_from_slice(clip.bytes());
            Ok(())
        })
    }
}
