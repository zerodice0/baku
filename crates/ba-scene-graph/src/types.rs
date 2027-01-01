use crate::{Error, H, Id, MaterialGraph, NULL, wire::Codec};
use std::{
    collections::BTreeMap,
    ops::{Deref, DerefMut},
    sync::Arc,
};

pub type Affine = [f32; 12];
pub const IDENTITY: Affine = [1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0.];
pub type Directory = BTreeMap<Id, H>;
pub type PageDirectory = [H; 256];

// The schema and the codec are derived from the same ordered field list.
// stringify! is applied per token so formatting isn't part of the fingerprint.
macro_rules! records {
    ($($name:ident { $($field:ident:$ty:ty),* $(,)? })*)=>{
        pub(crate) const LAYOUT:&str=concat!($(stringify!($name),"{",$(stringify!($field),":",stringify!($ty),",",)*"}",)*);
        $(
        #[derive(Clone,Debug,PartialEq)]
        pub struct $name { $(pub $field:$ty,)* }
        impl Codec for $name {
            fn put(&self,b:&mut Vec<u8>){$(self.$field.put(b);)*}
            fn read(c:&mut &[u8])->Result<Self,Error>{Ok(Self{$($field:Codec::read(c)?,)*})}
        }
        )*
    }
}
records! {
    Root {document_id:Id,scene_id:Id,frame:i32,subframe:f32,fps_num:u32,fps_den:u32,required:u64,
        pages:H,geometry:H,materials:H,cameras:H,lights:H,world:H,render:H,color:H,assets:H,provenance:H}
    MeshRecord {subtype:u32,flags:u32,vertices:u32,triangles:u32,
        positions:H,indices:H,normals:H,uv:H,tri_material:H,tri_flags:H,attrs:H,slots:H,author_topology:H,deform:H}
    Attribute {name:H,domain:u16,format:u16,semantic:u16,flags:u16,count:u64,data:H}
    Entity {id:Id,parent:Id,geometry:Id,override_slots:H,visibility:u32,flags:u32,transform:Affine,motion:H,attrs:H,name:H}
    Motion {n:u32,mode:u32,open:f32,close:f32,times:H,values:H}
    Camera {entity:Id,projection:u32,fit:u32,lens_mm:f32,sensor_x_mm:f32,sensor_y_mm:f32,
        shift_x:f32,shift_y:f32,ortho_scale:f32,near:f32,far:f32,focus_m:f32,fstop:f32,
        aperture_ratio:f32,blade_rotation:f32,blades:u32,options:H}
    Light {entity:Id,kind:u32,flags:u32,rgb:[f32;3],energy:f32,size_x:f32,size_y:f32,radius:f32,
        spot_angle:f32,blend:f32,sun_angle:f32,shader:H,options:H}
    World {shader:H,environment:H,rotation:Affine,strength:f32,visibility:u32,options:H}
    RenderSettings {width:u32,height:u32,aspect:[f32;2],border:[f32;4],shutter:[f32;2],
        samples:u32,seed:u32,camera:Id,options:H}
    ColorConfig {ocio_digest:H,linear_space:H,display:H,view:H,look:H,exposure:f32,gamma:f32}
}

/// Optional Cycles dicing settings in RenderSettings::options. The mesh
/// record's author_topology may reference a separately versioned cage.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DicingSettings {
    pub camera: Id,
    pub render_rate: f32,
    pub viewport_rate: f32,
    pub offscreen_scale: f32,
    pub max_level: u32,
    pub viewport: bool,
}

impl DicingSettings {
    pub fn stage(self, resources: &mut crate::Resources) -> Result<H, Error> {
        let mut bytes = Vec::with_capacity(41);
        bytes.extend_from_slice(b"BADIC001");
        self.camera.put(&mut bytes);
        self.render_rate.put(&mut bytes);
        self.viewport_rate.put(&mut bytes);
        self.offscreen_scale.put(&mut bytes);
        self.max_level.put(&mut bytes);
        u8::from(self.viewport).put(&mut bytes);
        resources.raw(1, bytes)
    }

    pub(crate) fn read(bytes: &[u8]) -> Result<Self, Error> {
        let mut bytes = bytes.strip_prefix(b"BADIC001").ok_or(Error::Invalid("dicing version"))?;
        let camera = Id::read(&mut bytes)?;
        let render_rate = f32::read(&mut bytes)?;
        let viewport_rate = f32::read(&mut bytes)?;
        let offscreen_scale = f32::read(&mut bytes)?;
        let max_level = u32::read(&mut bytes)?;
        let viewport = u8::decode(bytes)?;
        crate::require(
            (0.1..=1000.).contains(&render_rate) && (0.1..=1000.).contains(&viewport_rate)
                && offscreen_scale >= 1. && max_level <= 16 && viewport <= 1,
            "dicing settings",
        )?;
        Ok(Self { camera, render_rate, viewport_rate, offscreen_scale, max_level, viewport: viewport != 0 })
    }
}

impl Root {
    pub(crate) fn pages_from_bytes(bytes: &[u8]) -> Option<H> {
        const OFFSET: usize = 2 * size_of::<Id>() + 4 * size_of::<u32>() + size_of::<u64>();
        bytes.get(OFFSET..OFFSET + size_of::<H>())?.try_into().ok()
    }
}

impl Entity {
    pub(crate) fn transform_from_bytes(bytes: &[u8]) -> Option<Affine> {
        const OFFSET: usize = 3 * size_of::<Id>() + size_of::<H>() + 2 * size_of::<u32>();
        Affine::decode(bytes.get(OFFSET..OFFSET + size_of::<Affine>())?).ok()
    }

    /// A real object with all render rays disabled still participates in a
    /// Blender full-scene export. Synthetic invisible emitters/proxies do not.
    pub const AUTHORED_HIDDEN: u32 = 1;

    pub fn new(id: Id) -> Self {
        Self {
            id,
            parent: [0; 16],
            geometry: [0; 16],
            override_slots: NULL,
            visibility: 63,
            flags: 0,
            transform: IDENTITY,
            motion: NULL,
            attrs: NULL,
            name: NULL,
        }
    }
}

/// Numeric mesh data is immutable while a scene or snapshot shares it.
/// Mutating one stream must not duplicate any of the other streams.
#[derive(Clone, Debug)]
pub struct MeshArray<T>(Option<Arc<Vec<T>>>);

impl<T> Default for MeshArray<T> {
    fn default() -> Self {
        Self(None)
    }
}

impl<T> From<Vec<T>> for MeshArray<T> {
    fn from(data: Vec<T>) -> Self {
        Self((data.capacity() != 0).then(|| Arc::new(data)))
    }
}

impl<T> From<Arc<Vec<T>>> for MeshArray<T> {
    fn from(data: Arc<Vec<T>>) -> Self {
        Self(Some(data))
    }
}

impl<T> FromIterator<T> for MeshArray<T> {
    fn from_iter<I: IntoIterator<Item = T>>(items: I) -> Self {
        items.into_iter().collect::<Vec<_>>().into()
    }
}

impl<T> Deref for MeshArray<T> {
    type Target = [T];

    fn deref(&self) -> &[T] {
        self.0.as_deref().map_or(&[], Vec::as_slice)
    }
}

impl<T: Clone> DerefMut for MeshArray<T> {
    fn deref_mut(&mut self) -> &mut [T] {
        match &mut self.0 {
            Some(data) => Arc::make_mut(data).as_mut_slice(),
            None => &mut [],
        }
    }
}

impl<T> AsRef<[T]> for MeshArray<T> {
    fn as_ref(&self) -> &[T] { self.as_slice() }
}

impl<T> MeshArray<T> {
    pub(crate) fn unique_mut(&mut self) -> Option<&mut [T]> {
        self.0.as_mut().and_then(Arc::get_mut).map(Vec::as_mut_slice)
    }

    pub fn as_slice(&self) -> &[T] {
        self
    }

    pub fn clear(&mut self) {
        self.0 = None;
    }

    pub fn capacity(&self) -> usize {
        self.0.as_deref().map_or(0, Vec::capacity)
    }

    /// Hand the existing allocation to another immutable stream owner.
    pub fn into_shared_vec(self) -> Option<Arc<Vec<T>>> {
        self.0
    }

    pub fn is_shared_with(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        }
    }
}

impl<T: Clone> MeshArray<T> {
    pub(crate) fn make_mut(&mut self) -> &mut Vec<T> {
        Arc::make_mut(self.0.get_or_insert_with(|| Arc::new(Vec::new())))
    }

    pub fn push(&mut self, value: T) {
        self.make_mut().push(value);
    }

    pub fn resize(&mut self, len: usize, value: T) {
        if len != self.len() {
            self.make_mut().resize(len, value);
        }
    }

    pub fn extend_from_slice(&mut self, items: &[T]) {
        if !items.is_empty() {
            self.make_mut().extend_from_slice(items);
        }
    }

    pub fn into_vec(self) -> Vec<T> {
        self.0.map_or_else(Vec::new, Arc::unwrap_or_clone)
    }
}

impl<T: Clone> Extend<T> for MeshArray<T> {
    fn extend<I: IntoIterator<Item = T>>(&mut self, items: I) {
        self.make_mut().extend(items);
    }
}

impl<T: PartialEq> PartialEq for MeshArray<T> {
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl<T: PartialEq> PartialEq<Vec<T>> for MeshArray<T> {
    fn eq(&self, other: &Vec<T>) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl<T: PartialEq> PartialEq<MeshArray<T>> for Vec<T> {
    fn eq(&self, other: &MeshArray<T>) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl<'a, T> IntoIterator for &'a MeshArray<T> {
    type Item = &'a T;
    type IntoIter = std::slice::Iter<'a, T>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<'a, T: Clone> IntoIterator for &'a mut MeshArray<T> {
    type Item = &'a mut T;
    type IntoIter = std::slice::IterMut<'a, T>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter_mut()
    }
}

impl<T: Clone> IntoIterator for MeshArray<T> {
    type Item = T;
    type IntoIter = std::vec::IntoIter<T>;
    fn into_iter(self) -> Self::IntoIter {
        self.into_vec().into_iter()
    }
}

#[derive(Default, Clone, Debug)]
pub struct Mesh {
    pub positions: MeshArray<[f32; 3]>,
    pub indices: MeshArray<[u32; 3]>,
    pub normals: MeshArray<[f32; 3]>,
    pub corner_normals: bool,
    pub uv: MeshArray<[f32; 2]>,
    pub tri_material: MeshArray<u32>,
    pub tri_flags: MeshArray<u8>,
    pub attrs: Vec<Attribute>,
    pub slots: Vec<Id>,
    pub author_topology: H,
    pub deform: H,
}

#[derive(Default, Clone, Debug)]
pub struct AssetIndex(pub BTreeMap<Id, MeshArray<u8>>);

impl AssetIndex {
    /// Hash the encoded container before joining borrowed tiles. The asset ID
    /// is a truncated digest; never silently alias another value at that ID.
    pub fn intern_encoded(
        &mut self,
        mut parts: Vec<std::borrow::Cow<'_, [u8]>>,
    ) -> Result<H, Error> {
        let len = parts
            .iter()
            .try_fold(0usize, |n, p| n.checked_add(p.len()))
            .ok_or(Error::Size)?;
        let count = i32::try_from(len).map_err(|_| Error::Size)? as u64;
        let mut hasher = crate::wire::slab_hasher(13, 1, 1, count, count);
        for part in &parts {
            crate::wire::update_bytes(&mut hasher, part);
        }
        let hash: H = hasher.finalize().into();
        let id = hash[..16].try_into().unwrap();
        match self.0.entry(id) {
            std::collections::btree_map::Entry::Occupied(entry) => {
                let mut remaining = entry.get().as_slice();
                for part in parts {
                    remaining = remaining.strip_prefix(part.as_ref()).ok_or(Error::Digest)?;
                }
                if !remaining.is_empty() {
                    return Err(Error::Digest);
                }
            }
            std::collections::btree_map::Entry::Vacant(entry) => {
                if parts.len() == 1 {
                    entry.insert(parts.pop().unwrap().into_owned().into());
                } else {
                    let mut bytes = Vec::with_capacity(len);
                    for part in parts {
                        bytes.extend_from_slice(&part);
                    }
                    entry.insert(bytes.into());
                }
            }
        }
        Ok(hash)
    }
}

/// Builder inputs. BTreeMap order is the raw ID byte order, independent of
/// insertion sequence. Extra streams can be interned in `resources` by hash.
#[derive(Clone)]
pub struct Scene {
    pub document_id: Id,
    pub scene_id: Id,
    pub frame: i32,
    pub subframe: f32,
    pub fps: [u32; 2],
    pub entities: BTreeMap<Id, Entity>,
    pub meshes: BTreeMap<Id, Mesh>,
    pub materials: BTreeMap<Id, MaterialGraph>,
    pub cameras: BTreeMap<Id, Camera>,
    pub lights: BTreeMap<Id, Light>,
    pub world: World,
    pub render: RenderSettings,
    pub color: ColorConfig,
    pub assets: AssetIndex,
    pub provenance: String,
    pub resources: crate::Resources,
}
impl Default for Scene {
    fn default() -> Self {
        let mut resources = crate::Resources::default();
        let linear_space = resources.string("scene_linear").unwrap();
        let display = resources.string("sRGB").unwrap();
        let view = resources.string("Standard").unwrap();
        Self {
            document_id: [1; 16],
            scene_id: [2; 16],
            frame: 1,
            subframe: 0.,
            fps: [24, 1],
            entities: BTreeMap::new(),
            meshes: BTreeMap::new(),
            materials: BTreeMap::new(),
            cameras: BTreeMap::new(),
            lights: BTreeMap::new(),
            assets: AssetIndex::default(),
            world: World {
                shader: NULL,
                environment: NULL,
                rotation: IDENTITY,
                strength: 1.,
                visibility: 63,
                options: NULL,
            },
            render: RenderSettings {
                width: 1920,
                height: 1080,
                aspect: [1., 1.],
                border: [0., 0., 1., 1.],
                shutter: [0., 0.],
                samples: 1,
                seed: 0,
                camera: [0; 16],
                options: NULL,
            },
            color: ColorConfig {
                ocio_digest: NULL,
                linear_space,
                display,
                view,
                look: NULL,
                exposure: 0.,
                gamma: 1.,
            },
            provenance: "native".into(),
            resources,
        }
    }
}
