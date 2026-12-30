//! Decode authored meshes on the worker pool, ahead of the serial loop that
//! commits them in file order. A mesh that fails here is left out: the loop
//! decodes it again and reports the error where it always did.

use super::{AuthoredStreams, EvalCache, eval, geometry};
use ba_blend::{Blend, mesh::Mesh};
use ba_scene_graph::{self as graph, H, Id};
use rayon::prelude::*;
use std::collections::HashMap;
use std::sync::Arc;

/// Decoded columns that may wait for the serial loop at once.
const WINDOW_BYTES: usize = 256 << 20;
/// Less work than this does not pay for waking the pool.
const MIN_BYTES: usize = 512 << 10;
/// A window over this returns its freed pages to the system once the loop is done.
const TRIM_BYTES: usize = 64 << 20;

pub(super) enum Need {
    /// No user: the loop only checks that the mesh is readable.
    Check,
    /// The shared cage of a mesh with shape keys.
    Cage,
    /// One plain binding with these slots.
    Render(Vec<Id>),
    /// Plain bindings with several slot tables.
    Bindings,
    /// Input of a modifier stack.
    Full,
}

pub(super) struct Ready {
    pub mesh: Arc<Mesh>,
    /// Content key and result of lowering the mesh for its only binding.
    pub lowered: Option<(H, graph::Mesh)>,
}

/// Approximate size of the decoded columns.
fn decoded_bytes(blend: &Blend<'_>, old: u64) -> usize {
    let Some(mesh) = blend.get(old) else { return 0 };
    let count = |new, legacy| usize::try_from(mesh.int(new).max(mesh.int(legacy))).unwrap_or(0);
    count("verts_num", "totvert").saturating_mul(48)
        .saturating_add(count("corners_num", "totloop").saturating_mul(24))
        .saturating_add(count("edges_num", "totedge").saturating_mul(13))
        .saturating_add(count("faces_num", "totpoly").saturating_mul(10))
}

/// Decode the meshes several passes of one evaluation read.
pub(super) fn shared(blend: &Blend<'_>, olds: impl Iterator<Item = u64>) -> HashMap<u64, Arc<Mesh>> {
    let mut left = WINDOW_BYTES;
    let olds: Vec<_> = olds.take_while(|&old| {
        let bytes = decoded_bytes(blend, old);
        // One mesh over the window is still cheaper to hold than to decode again.
        let fits = bytes <= left || left == WINDOW_BYTES;
        left = left.saturating_sub(bytes);
        fits
    }).collect();
    let decode = |old| Some((old, blend.mesh_shared(old).ok()?));
    if WINDOW_BYTES - left < MIN_BYTES {
        olds.into_iter().filter_map(decode).collect()
    } else {
        olds.into_par_iter().filter_map(decode).collect()
    }
}

pub(super) struct DecodeAhead<'a, 'b> {
    blend: &'a Blend<'b>,
    cache: Option<&'a EvalCache>,
    jobs: std::iter::Peekable<std::vec::IntoIter<(u64, Need, usize)>>,
    shared: HashMap<u64, Arc<Mesh>>,
    ready: HashMap<u64, Ready>,
    trim: bool,
}

impl Drop for DecodeAhead<'_, '_> {
    fn drop(&mut self) {
        if self.trim {
            self.shared.clear();
            self.ready.clear();
            // Each worker decoded in its own arena, which glibc otherwise keeps at its peak.
            #[cfg(all(target_os = "linux", target_env = "gnu"))]
            // SAFETY: releases only free pages.
            unsafe { libc::malloc_trim(0) };
        }
    }
}

impl<'a, 'b> DecodeAhead<'a, 'b> {
    /// `jobs` follow the order of the loop.
    pub(super) fn new(
        blend: &'a Blend<'b>, cache: Option<&'a EvalCache>, shared: HashMap<u64, Arc<Mesh>>,
        jobs: impl Iterator<Item = (u64, Need)>,
    ) -> Self {
        let mut total = 0usize;
        let mut jobs: Vec<_> = jobs.map(|(old, need)| {
            let bytes = decoded_bytes(blend, old);
            total = total.saturating_add(bytes);
            (old, need, bytes)
        }).collect();
        if total < MIN_BYTES || jobs.len() < 2 {
            jobs.retain(|(old, ..)| shared.contains_key(old));
        }
        Self { blend, cache, jobs: jobs.into_iter().peekable(), shared, ready: HashMap::new(), trim: false }
    }

    pub(super) fn take(&mut self, old: u64) -> Option<Ready> {
        if let Some(ready) = self.ready.remove(&old) {
            return Some(ready);
        }
        if self.jobs.peek().is_none_or(|(next, ..)| *next != old) {
            // Shape-key cages go through their own cache.
            self.blend.get(old).filter(|raw| raw.ptr("key") == 0)?;
            return self.shared.remove(&old).map(|mesh| Ready { mesh, lowered: None });
        }
        let mut bytes = 0usize;
        let mut window = Vec::new();
        while let Some((old, need, size)) = self.jobs.next_if(|(.., size)| {
            bytes == 0 || bytes.saturating_add(*size) <= WINDOW_BYTES
        }) {
            bytes = bytes.saturating_add(size);
            let shared = self.shared.remove(&old);
            window.push((old, need, shared));
        }
        self.trim |= bytes >= TRIM_BYTES;
        let (blend, cache) = (self.blend, self.cache);
        let decode = |(old, need, shared): (u64, Need, Option<Arc<Mesh>>)| {
            let mesh = match (shared, &need, cache) {
                (shared, Need::Cage, Some(cache)) => cache.2.get(blend, old, shared).ok()?,
                (Some(mesh), ..) => mesh,
                (None, Need::Render(_) | Need::Bindings, _) => blend.mesh_render_read(old).ok()?,
                (None, ..) => blend.mesh_read(old).ok()?,
            };
            let lowered = match need {
                Need::Render(slots) if mesh.colors.is_empty() && AuthoredStreams::can_cache(&mesh) => {
                    let key = eval::evaluated_geometry_cache::authored_key(&mesh, slots.len());
                    geometry::lower(&mesh, slots).ok().map(|output| (key, output))
                }
                _ => None,
            };
            Some((old, Ready { mesh, lowered }))
        };
        self.ready = if window.len() == 1 || bytes < MIN_BYTES {
            window.into_iter().filter_map(decode).collect()
        } else {
            window.into_par_iter().filter_map(decode).collect()
        };
        self.ready.remove(&old)
    }
}
