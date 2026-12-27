use super::{NativeEngine, media::ImagePixels};
use std::{collections::HashMap, path::{Path, PathBuf}, sync::Arc};

pub enum TrackingFrame {
    Movie(image::RgbImage),
    Image(Arc<ImagePixels>),
}

impl TrackingFrame {
    pub fn bytes(&self)->u64 {
        match self{
            Self::Movie(p)=>p.as_raw().len() as u64,
            Self::Image(p)=>p.rgba.len() as u64*4,
        }
    }
}

#[derive(Default)]
pub(super) struct TrackingCache {
    frames: HashMap<PathBuf, HashMap<i32, Arc<TrackingFrame>>>,
    bytes: u64,
}

impl NativeEngine {
    pub fn tracking_cached_frame(&self, source: &Path, index: i32) -> Option<Arc<TrackingFrame>> {
        self.tracking_cache.lock().unwrap().frames.get(source)?.get(&index).cloned()
    }

    pub fn tracking_cache_snapshot(&self, source: &Path) -> HashMap<i32, Arc<TrackingFrame>> {
        self.tracking_cache.lock().unwrap().frames.get(source).cloned().unwrap_or_default()
    }

    pub fn tracking_cache_bytes(&self) -> u64 { self.tracking_cache.lock().unwrap().bytes }

    pub fn tracking_cache_insert(&mut self, source: PathBuf, frames: HashMap<i32, Arc<TrackingFrame>>, limit: u64) {
        let mut state = self.tracking_cache.lock().unwrap();
        let TrackingCache { frames: cache, bytes } = &mut *state;
        let dest = cache.entry(source).or_default();
        for (i, frame) in frames {
            let size = frame.bytes();
            if *bytes + size <= limit && let std::collections::hash_map::Entry::Vacant(e) = dest.entry(i) {
                e.insert(frame);
                *bytes += size;
            }
        }
    }

    pub fn tracking_cache_clear(&mut self) { *self.tracking_cache.lock().unwrap() = TrackingCache::default(); }
}
