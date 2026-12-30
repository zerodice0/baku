//! Same read API on persistent CAS, borrowed validation and mapped leases.
//! Numeric streams remain LE even on a big-endian host. Decode a row on
//! demand instead of casting (potentially unaligned) input to native structs.
use crate::{lease::ReadLease, wire::Codec, *};

pub struct MeshView<'a> {
    pub record: MeshRecord,
    pub positions: &'a [[u8; 12]],
    pub indices: &'a [[u8; 12]],
    pub normals: Option<&'a [[u8; 12]]>,
    pub uv: Option<&'a [[u8; 8]]>,
    pub tri_material: &'a [[u8; 4]],
    pub tri_flags: &'a [u8],
    pub slots: &'a [Id],
}
impl MeshView<'_> {
    pub fn position(&self, index: usize) -> Option<[f32; 3]> {
        <[f32; 3]>::decode(self.positions.get(index)?).ok()
    }
    pub fn triangle(&self, index: usize) -> Option<[u32; 3]> {
        <[u32; 3]>::decode(self.indices.get(index)?).ok()
    }
}

// Closed set of validated containers. No public implementation hook that
// could substitute unchecked bytes in a typed accessor.
macro_rules! accessors {
    ($view:ty) => {
        impl $view {
            pub fn root_record(&self) -> Root {
                Root::decode(self.bytes(self.root()).unwrap()).unwrap()
            }
            pub fn entity(&self, id: Id) -> Option<Entity> {
                Entity::decode(self.entity_bytes(id)?).ok()
            }
            pub fn entity_transform(&self, id: Id) -> Option<Affine> {
                Entity::transform_from_bytes(self.entity_bytes(id)?)
            }
            pub fn mesh(&self, id: Id) -> Option<MeshRecord> {
                let hash = slab::lookup(self.bytes(self.root_record().geometry)?, id)?;
                MeshRecord::decode(self.bytes(hash)?).ok()
            }
            pub fn mesh_view(&self, id: Id) -> Option<MeshView<'_>> {
                let m = self.mesh(id)?;
                Some(MeshView {
                    positions: self.bytes(m.positions)?.as_chunks().0,
                    indices: self.bytes(m.indices)?.as_chunks().0,
                    normals: self.bytes(m.normals).map(|b| b.as_chunks().0),
                    uv: self.bytes(m.uv).map(|b| b.as_chunks().0),
                    tri_material: self.bytes(m.tri_material)?.as_chunks().0,
                    tri_flags: self.bytes(m.tri_flags)?,
                    slots: self.bytes(m.slots)?.as_chunks().0,
                    record: m,
                })
            }
            pub fn material_hash(&self, id: Id) -> Option<H> {
                slab::lookup(self.bytes(self.root_record().materials)?,id)
            }
            pub fn material(&self, id: Id) -> Option<MaterialGraph> {
                let hash = self.material_hash(id)?;
                let graph = self.bytes(hash)?;
                let strings = H::decode(graph.get(32..64)?).ok()?;
                MaterialGraph::decode(graph, self.bytes(strings)?).ok()
            }
            pub fn camera(&self, id: Id) -> Option<Camera> {
                let hash = slab::lookup(self.bytes(self.root_record().cameras)?, id)?;
                Camera::decode(self.bytes(hash)?).ok()
            }
            pub fn light(&self, id: Id) -> Option<Light> {
                let hash = slab::lookup(self.bytes(self.root_record().lights)?, id)?;
                Light::decode(self.bytes(hash)?).ok()
            }
            pub fn world(&self) -> World {
                World::decode(self.bytes(self.root_record().world).unwrap()).unwrap()
            }
            pub fn render_settings(&self) -> RenderSettings {
                RenderSettings::decode(self.bytes(self.root_record().render).unwrap()).unwrap()
            }
            pub fn color_config(&self) -> ColorConfig {
                ColorConfig::decode(self.bytes(self.root_record().color).unwrap()).unwrap()
            }
            pub fn asset(&self, id: Id) -> Option<&[u8]> {
                self.bytes(slab::lookup(self.bytes(self.root_record().assets)?, id)?)
            }
        }
    };
}
accessors!(Snapshot);
accessors!(Validated<'_>);
accessors!(ReadLease);

macro_rules! paged_wire {
    ($view:ty) => {
        impl $view {
            fn entity_bytes(&self, id: Id) -> Option<&[u8]> {
                let pages = self.bytes(Root::pages_from_bytes(self.bytes(self.root())?)?)?;
                let i = usize::from(id[0]) * 32;
                let dir = self.bytes(pages.get(i..i + 32)?.try_into().ok()?)?;
                self.bytes(slab::lookup(dir, id)?)
            }
        }
    };
}
paged_wire!(Validated<'_>);
paged_wire!(ReadLease);

impl Snapshot {
    fn entity_bytes(&self, id: Id) -> Option<&[u8]> {
        self.bytes(slab::lookup(self.entity_page(id[0])?, id)?)
    }
    pub fn attributes(&self, hash: H) -> impl Iterator<Item = Attribute> + '_ {
        self.bytes(hash).into_iter().flat_map(|bytes| bytes.chunks_exact(80))
            .filter_map(|row| Attribute::decode(row).ok())
    }

    /// Re-tag the same immutable payload and graph at a new revision in O(1).
    pub fn with_revision(&self, revision: u64) -> Result<Snapshot, Error> {
        let (snapshot, _, _) = self.apply(revision, &[])?;
        Ok(snapshot)
    }
}

#[cfg(test)]
mod tests {
    use crate::{Entity, Scene, Slab, Validated};

    #[test]
    fn projects_transform_from_entity_page() {
        let mut scene = Scene::default();
        let id = [23; 16];
        let mut entity = Entity::new(id);
        entity.transform = [2., 0., 0., 3., 0., 4., 0., 5., 0., 0., 6., 7.];
        scene.entities.insert(id, entity.clone());
        let graph = scene.build().unwrap();
        assert_eq!(graph.entity_transform(id), Some(entity.transform));
        assert_eq!(graph.entity_transform([24; 16]), None);
    }

    #[test]
    fn with_revision_shares_slabs_and_validates() {
        let original = Scene::default().build().expect("empty scene");
        let retagged = original.with_revision(42).expect("retag");
        assert_eq!(retagged.revision(), 42);
        assert_eq!(retagged.root(), original.root());
        assert_eq!(retagged.slabs().len(), original.slabs().len());
        for (a, b) in original.slabs().zip(retagged.slabs()) {
            assert_eq!(a.entry, b.entry);
            assert!(std::ptr::eq(a.bytes().as_ptr(), b.bytes().as_ptr()));
        }
        let descriptor = retagged.descriptor();
        let validated = Validated::new(&descriptor, retagged.slabs().map(Slab::bytes))
            .expect("retagged descriptor validates");
        assert_eq!(validated.revision(), 42);
        assert_ne!(descriptor, original.descriptor());
    }
}
