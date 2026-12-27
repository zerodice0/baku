use ba_blend::Value as Record;
use ba_scene_graph::{Entity,Id, Snapshot};
use rayon::prelude::*;
use rustc_hash::FxHashMap;

use super::taa::Sample;
use crate::{blend_bridge::BlendSidecar, dom::{cryptomatte_code, render::RealtimePassSpec}, preview_raster::Surface};

/// Native instances carry the source object's name even when their evaluated
/// entity ID is derived from the instancing path.
pub(crate) struct ObjectNames<'a> {
    by_id: FxHashMap<Id,Record<'a>>,
    by_name: FxHashMap<&'a str,Record<'a>>,
}

impl<'a> ObjectNames<'a> {
    pub(crate) fn new(sidecar: &'a BlendSidecar) -> Self {
        let mut out = Self { by_id:Default::default(),by_name:Default::default() };
        for object in sidecar.blend().ids("OB") {
            out.by_id.insert(sidecar.object_key(object.old()),object);
            out.by_name.insert(object.id_name(),object);
        }
        out
    }

    pub(crate) fn resolve<'s>(&self, snapshot: &'s Snapshot, entity: &Entity, asset: bool) -> Option<&'s str> where 'a: 's {
        let name = snapshot.bytes(entity.name).and_then(|bytes| bytes.get(8..))
            .and_then(|bytes| std::str::from_utf8(bytes).ok()).filter(|name| !name.is_empty());
        let object = self.by_id.get(&entity.id).copied().or_else(|| name.and_then(|name| self.by_name.get(name).copied()));
        if let Some(mut owner) = object {
            while asset && let Some(parent) = owner.follow("parent") { owner = parent; }
            Some(owner.id_name())
        } else { name }
    }
}

struct Layer {
    /// Encoded ID per raster material slot.
    hashes: Vec<f32>,
    pairs: usize,
    /// `pairs` entries of (ID, sample count) per pixel.
    slots: Vec<[f32; 2]>,
    /// (requested pass index, rank)
    outputs: Vec<(usize, usize)>,
}

pub(super) struct Cryptomatte {
    layers: Vec<Layer>,
    /// Total filter weight of the samples accumulated so far.
    weight: f32,
}

impl Cryptomatte {
    pub fn new(passes: &[RealtimePassSpec<'_>], count: usize, material_ids: &[Id], groups: &[u32],
        snapshot: &Snapshot, sidecar: &BlendSidecar,
    ) -> Option<Self> {
        let mut layers = Vec::new();
        let mut objects = None;
        for kind in ["crypto_object", "crypto_material", "crypto_asset"] {
            let outputs: Vec<_> = passes.iter().enumerate().filter(|(_, pass)| pass.0 == kind)
                .filter_map(|(index, pass)| pass.1.get(pass.1.len().saturating_sub(2)..)?.parse::<usize>().ok().map(|rank| (index, rank)))
                .collect();
            let Some(ranks) = outputs.iter().map(|&(_, rank)| rank + 1).max() else { continue; };
            let hashes = if kind == "crypto_material" {
                let names: FxHashMap<_, _> = sidecar.material_ids().into_iter().map(|(name, id)| (id, name)).collect();
                material_ids.iter().map(|id| cryptomatte_code(names.get(id).map_or("Default Surface", String::as_str))).collect()
            } else {
                let asset = kind == "crypto_asset";
                let names = objects.get_or_insert_with(|| ObjectNames::new(sidecar));
                let by_group: Vec<_> = std::iter::once(0.).chain(crate::scene::entities(snapshot)
                    .map(|entity| names.resolve(snapshot,&entity,asset).map_or(0.,cryptomatte_code))).collect();
                groups.iter().map(|&group| by_group.get(group as usize).copied().unwrap_or(0.)).collect()
            };
            let pairs = ranks * 2;
            layers.push(Layer { hashes, pairs, slots: vec![[0.; 2]; count * pairs], outputs });
        }
        (!layers.is_empty()).then_some(Self { layers, weight: 0. })
    }

    /// Accumulate one render sample through the film filter, like the colors.
    pub fn add(&mut self, surfaces: &[Surface], filter: &Sample, width: usize) {
        let height = surfaces.len() / width;
        let previous = self.weight;
        let total = previous + filter.weight;
        let inverse_weight = total.recip();
        for layer in &mut self.layers {
            let hashes = &layer.hashes;
            let pixel = |(at, slots): (usize, &mut [[f32; 2]])| {
                // The film keeps the four heaviest IDs of one sample's taps.
                let mut taps = [[0_f32; 2]; 4];
                for (source, weight) in filter.neighbors(at % width, at / width, width, height) {
                    let surface = &surfaces[source];
                    let id = if surface.reverse_depth().is_finite() { hashes[surface.material as usize] } else { 0. };
                    let found = taps.iter().position(|tap| tap[0].to_bits() == id.to_bits())
                        .or_else(|| taps.iter().position(|tap| tap[1] < weight));
                    if let Some(tap) = found.map(|i| &mut taps[i]) {
                        if tap[0].to_bits() == id.to_bits() { tap[1] += weight; }
                        else { *tap = [id, weight]; }
                    }
                }
                // Like EEVEE's film, only the IDs present in this sample are
                // renormalized; absent ones keep their coverage.
                for [id, weight] in taps.into_iter().filter(|tap| tap[1] > 0.) {
                    if let Some(slot) = slots.iter_mut().find(|slot| slot[1] == 0. || slot[0].to_bits() == id.to_bits()) {
                        let coverage = (slot[1] * previous + weight) * inverse_weight;
                        *slot = [id, if coverage > 0.9999 { 1. } else { coverage }];
                    }
                }
            };
            if surfaces.len() >= 16 * 1024 {
                layer.slots.par_chunks_exact_mut(layer.pairs).enumerate().for_each(pixel);
            } else {
                layer.slots.chunks_exact_mut(layer.pairs).enumerate().for_each(pixel);
            }
        }
        self.weight = total;
    }

    pub fn finish(mut self, out: &mut crate::dom::render::RealtimePasses) {
        for layer in &mut self.layers {
            for slots in layer.slots.chunks_exact_mut(layer.pairs) {
                // The film sorts the populated prefix by strict coverage
                // comparison, swapping pairs in place when a heavier ID wins.
                for i in 0..slots.len()-1 {
                    if slots[i][1] == 0. { break; }
                    let mut heaviest = i;
                    for j in i+1..slots.len() {
                        if slots[j][1] == 0. { break; }
                        if slots[j][1] > slots[heaviest][1] { heaviest = j; }
                    }
                    slots.swap(i,heaviest);
                }
            }
            for &(index, rank) in &layer.outputs {
                let plane = layer.slots.chunks_exact(layer.pairs)
                    .map(|slots| { let [a, b] = [slots[2 * rank], slots[2 * rank + 1]]; [a[0], a[1], b[0], b[1]] })
                    .collect();
                out.push((index, plane));
            }
        }
    }
}
