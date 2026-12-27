use crate::{preview_raster::SurfaceSource, scene};
use ba_scene_graph::{Id,Snapshot};
use glam::Vec4;
use rustc_hash::FxHashMap;

#[derive(Clone,Copy)]
pub(crate) struct FaceSource {
    pub group: u32,
    pub triangle: u32,
    pub vertices: [u32;3],
    pub reflected: bool,
}

struct Column<'a> { corners: bool, rows: &'a [[u8;16]] }

pub(super) struct Attributes<'a> {
    faces: &'a [FaceSource],
    groups: Vec<Option<FxHashMap<&'a str,Column<'a>>>>,
    uniforms: Vec<Option<FxHashMap<&'a str,Vec4>>>,
}

pub(crate) fn has_varyings(snapshot: &Snapshot) -> bool {
    scene::ids(snapshot,snapshot.root_record().assets).any(|id| snapshot.asset(id).is_some_and(|bytes| bytes.starts_with(b"BAATTR02")))
}

fn rgba(bytes: &[u8;16]) -> Vec4 {
    Vec4::from_array(std::array::from_fn(|i| f32::from_le_bytes(bytes.as_chunks::<4>().0[i])))
}

impl<'a> Attributes<'a> {
    pub fn new(snapshot: &'a Snapshot, faces: &'a [FaceSource]) -> Self {
        let mut owners: FxHashMap<Id,FxHashMap<&str,Column<'_>>> = FxHashMap::default();
        for bytes in scene::ids(snapshot,snapshot.root_record().assets).filter_map(|id| snapshot.asset(id)) {
            let Some(bytes) = bytes.strip_prefix(b"BAATTR02") else { continue; };
            let Some(owner): Option<Id> = bytes.get(64..80).and_then(|b| b.try_into().ok()) else { continue; };
            let Some(mesh) = snapshot.entity(owner).and_then(|entity| snapshot.mesh(entity.geometry)) else { continue; };
            if bytes[..32] != mesh.positions || bytes[32..64] != mesh.indices { continue; }
            let Some(length) = bytes.get(80..84).map(|b| u32::from_le_bytes(b.try_into().unwrap()) as usize) else { continue; };
            let Some(name) = bytes.get(84..84+length).and_then(|name| std::str::from_utf8(name).ok()) else { continue; };
            let Some((&corners,raw)) = bytes.get(84+length..).and_then(|b| b.split_first()) else { continue; };
            let (rows,remainder) = raw.as_chunks::<16>();
            if !remainder.is_empty() { continue; }
            owners.entry(owner).or_default().insert(name,Column { corners:corners != 0,rows });
        }
        let mut groups = vec![None];
        let mut uniforms = vec![None];
        for entity in scene::entities(snapshot) {
            groups.push(owners.remove(&entity.id));
            let mut values = FxHashMap::default();
            for attr in snapshot.attributes(entity.attrs).filter(|attr| attr.domain == 9) {
                let Some(name) = snapshot.bytes(attr.name).and_then(|b| b.get(8..))
                    .and_then(|b| std::str::from_utf8(b).ok())
                    .filter(|name| name.starts_with(".cycles.obj.") || name.starts_with(".cycles.inst.")) else { continue; };
                if let Some(value) = snapshot.bytes(attr.data).and_then(|value| value.try_into().ok()) {
                    values.insert(name,rgba(value));
                }
            }
            uniforms.push((!values.is_empty()).then_some(values));
        }
        Self { faces,groups,uniforms }
    }

    pub fn varying(&self, name: &str, hit: SurfaceSource) -> Option<Vec4> {
        let face = self.faces.get(hit.face as usize)?;
        let cols = self.groups.get(face.group as usize)?.as_ref()?;
        let column = cols.get(name)?;
        let indices = if column.corners {
            let tri = face.triangle*3;
            if face.reflected { [tri,tri+2,tri+1] } else { [tri,tri+1,tri+2] }
        } else { face.vertices };
        let [a,b,c] = indices.map(|index| column.rows.get(index as usize).map_or(Vec4::ZERO,rgba));
        let w = hit.weights;
        Some(a*w.x+b*w.y+c*w.z)
    }

    pub fn uniform(&self, name: &str, group: u32) -> Option<Vec4> {
        self.uniforms.get(group as usize)?.as_ref()?.get(name).copied()
    }
}
