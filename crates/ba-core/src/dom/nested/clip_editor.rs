use super::super::{Handle, Key, NativeEngine, Result, ShimError};
use ba_blend::Value;

fn tracking_object(clip: Value<'_>) -> Option<Value<'_>> {
    clip.list("tracking.objects").nth(clip.int("tracking.objectnr").max(0) as usize)
}

fn visible(track: Value<'_>) -> bool {
    track.int("flag") & 32 == 0
}

impl NativeEngine {
    pub fn clip_select_tracks(&mut self, clip: Handle, action: &str) -> Result<()> {
        self.writable(clip)?;
        let record = self.value(clip)?;
        let plane_tracks = tracking_object(record).map_or(record, |object| object);
        let plane_field = if plane_tracks.ty() == "MovieTrackingObject" { "plane_tracks" } else { "tracking.plane_tracks" };
        if plane_tracks.list(plane_field).next().is_some() {
            return Err(ShimError::unsupported(format!("'action'={action:?} cannot select plane tracks")));
        }
        let mut tracks: Vec<_> = if let Some(object) = tracking_object(record) {
            object.list("tracks").collect()
        } else {
            record.list("tracking.tracks").collect()
        };
        tracks.retain(|track| visible(*track));
        let selected = |track: Value<'_>| ["flag", "pat_flag", "search_flag"].into_iter().any(|key| track.int(key) & 1 != 0);
        let action = if action == "TOGGLE" {
            if tracks.iter().copied().any(selected) { "DESELECT" } else { "SELECT" }
        } else { action };
        let edits = tracks.into_iter().map(|track| {
            let on = action == "SELECT" || action == "INVERT" && !selected(track);
            (Key::data(clip.owner(), track.old()), ["flag", "pat_flag", "search_flag"].map(|field| (field, track.int(field) & !1 | i64::from(on))))
        }).collect::<Vec<_>>();
        self.edit(|e| {
            for (track, fields) in edits {
                for (field, bits) in fields { e.int(track, field, bits)?; }
            }
            Ok(())
        })
    }

    pub fn clip_add_marker(&mut self, clip: Handle, scene_frame: i32, location: [f32; 2]) -> Result<()> {
        self.writable(clip)?;
        let record = self.value(clip)?;
        let axis = |i| record.field("lastsize").and_then(|v| v.at(i)).map_or(0, |v| v.int(""));
        let [width, height] = [axis(0), axis(1)];
        if width <= 0 || height <= 0 {
            return Err(ShimError::unsupported(format!("'location'={location:?} requires a clip with stored frame dimensions")));
        }
        let frame = i32::try_from(i64::from(scene_frame) - record.int("start_frame") + 1)
            .map_err(|_| ShimError::range("clip marker frame"))?;
        let settings = record.field("tracking.settings").ok_or_else(|| ShimError::missing("clip tracking settings"))?;
        let [pat, search] = [settings.int("default_pattern_size").max(1), settings.int("default_search_size").max(1)];
        let [px, py] = [pat as f32 / (2. * width as f32), pat as f32 / (2. * height as f32)];
        let [sx, sy] = [search as f32 / (2. * width as f32), search as f32 / (2. * height as f32)];
        let defaults = [
            ("motion_model", settings.int("default_motion_model")),
            ("pattern_match", settings.int("default_pattern_match")),
            ("algorithm_flag", settings.int("default_algorithm_flag")),
            ("frames_limit", settings.int("default_frames_limit")),
            ("margin", settings.int("default_margin")),
        ];
        let weight = settings.float("default_weight");
        let corr = settings.float("default_minimum_correlation");
        let flags = settings.int("default_flag") | 1;
        let owner = tracking_object(record).map(|v| Key::data(clip.owner(), v.old()));
        let count = tracking_object(record).map_or(0, |o| o.list("tracks").count());
        let names = tracking_object(record).into_iter().flat_map(|o| o.list("tracks")).map(|v| v.string("name")).collect::<std::collections::HashSet<_>>();
        let name = if !names.contains("Track") { "Track".into() } else {
            (1..=count).map(|i| format!("Track.{i:03}")).find(|n| !names.contains(n.as_str()))
                .ok_or_else(|| ShimError::range("clip track name"))?
        };
        self.clip_select_tracks(clip, "DESELECT")?;
        self.edit(|e| {
            let owner = if let Some(owner) = owner { owner } else {
                let obj = e.add(clip.owner(), "MovieTrackingObject", 1)?;
                e.string(obj, "name", "Camera")?;
                e.int(obj, "flag", 1)?;
                e.floats(obj, "scale", &[1.])?;
                e.push(clip.key, "tracking.objects", obj)?;
                e.int(clip.key, "tracking.objectnr", 0)?;
                e.int(clip.key, "tracking.tot_object", 1)?;
                obj
            };
            let track = e.add(clip.owner(), "MovieTrackingTrack", 1)?;
            let marker = e.add(clip.owner(), "MovieTrackingMarker", 1)?;
            e.string(track, "name", &name)?;
            e.ptr(track, "markers", marker.old)?;
            e.int(track, "markersnr", 1)?;
            e.int(track, "flag", flags)?;
            e.int(track, "pat_flag", 1)?;
            e.int(track, "search_flag", 1)?;
            for (field, value) in defaults { e.int(track, field, value)?; }
            e.floats(track,"minimum_correlation", &[corr])?;
            e.floats(track,"weight", &[weight])?;
            e.floats(marker,"pos", &location)?;
            e.floats(marker,"pattern_corners", &[-px,-py,px,-py,px,py,-px,py])?;
            e.floats(marker,"search_min", &[-sx,-sy])?;
            e.floats(marker,"search_max", &[sx,sy])?;
            e.int(marker,"framenr", i64::from(frame))?;
            e.push(owner, "tracks", track)?;
            e.ptr(owner, "active_track", track.old)
        })
    }
}
