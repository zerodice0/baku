//! Validate by role, following only the edges in the v1 schema. In particular
//! two references to a shared array may impose *different* topology bounds.
use crate::{
    wire::{self, Codec, Entry},
    *,
};
use rayon::prelude::*;
use std::{borrow::Cow, collections::{BTreeSet, HashMap, HashSet}, sync::Arc};

type Block<'a> = (Entry, Option<&'a [u8]>, Option<&'a Slab>);
type Blocks<'a> = HashMap<H, Block<'a>>;

#[derive(Clone, Copy)]
enum Source<'a, 'b> {
    Blocks(&'b Blocks<'a>),
    Pending(&'a HashMap<H, crate::slab::SlabRef>),
}

impl<'a> Source<'a, '_> {
    fn get(self, hash: &H) -> Option<Block<'a>> {
        match self {
            Self::Blocks(blocks) => blocks.get(hash).copied(),
            Self::Pending(slabs) => slabs.get(hash).map(|s| (s.entry, None, Some(&**s))),
        }
    }

    fn bounds(self) -> Result<(usize, u64), Error> {
        fn check(len: usize, sizes: impl Iterator<Item = u64>) -> Result<(usize, u64), Error> {
            if len > wire::MAX_ENTRIES { return Err(Error::Size); }
            let total = sizes.into_iter().try_fold(0u64, |total, bytes| {
                total.checked_add(bytes).filter(|&n| n <= wire::MAX_BYTES).ok_or(Error::Size)
            })?;
            Ok((len, total))
        }
        match self {
            Self::Blocks(blocks) => check(blocks.len(), blocks.values().map(|(e, _, _)| e.byte_len)),
            Self::Pending(slabs) => check(slabs.len(), slabs.values().map(|s| s.entry.byte_len)),
        }
    }
}

fn block_bytes(block: Block<'_>) -> &[u8] {
    block.1.unwrap_or_else(|| block.2.expect("in-process slab backing").bytes())
}

fn summary(block: Block<'_>, measure: impl FnOnce(&[u8]) -> u32) -> u32 {
    match block.2 {
        Some(slab) => slab.summary(measure),
        None => measure(block_bytes(block)),
    }
}

/// Borrowed view: no payload allocation and no self-referential pointers.
pub struct Validated<'a> {
    revision: u64,
    root: H,
    blocks: Blocks<'a>,
}
impl<'a> Validated<'a> {
    /// Payloads are in descriptor order. The returned view borrows their
    /// immutable backing; callers cannot replace validated bytes underneath it.
    pub fn new(
        descriptor: &[u8],
        payloads: impl IntoIterator<Item = &'a [u8]>,
    ) -> Result<Self, Error> {
        let (revision, root, entries) = wire::parse(descriptor)?;
        let mut iter = payloads.into_iter();
        let mut blocks = Blocks::new();
        let mut large = Vec::new();
        for e in entries {
            let b = iter.next().ok_or(Error::Reference)?;
            require(e.byte_len == b.len() as u64, "payload length")?;
            if b.len() >= crate::PARALLEL_BYTES {
                large.push((e, b, false));
            } else if wire::slab_hash(e.kind, e.format, e.stride, e.count, b) != e.hash {
                return Err(Error::Digest);
            }
            blocks.insert(e.hash, (e, Some(b), None));
        }
        require(iter.next().is_none(), "extra payload")?;
        let count = large.len();
        crate::parallel(&mut large, count, |(e, b, ok)| {
            *ok = wire::slab_hash(e.kind, e.format, e.stride, e.count, b) == e.hash;
        });
        if large.iter().any(|job| !job.2) {
            return Err(Error::Digest);
        }
        let (live, _) = check(root, Source::Blocks(&blocks), None, None, None, false, false)?;
        require(live.len() == blocks.len(), "orphan slab")?;
        Ok(Self {
            revision,
            root,
            blocks,
        })
    }
    pub fn root(&self) -> H {
        self.root
    }
    pub fn revision(&self) -> u64 {
        self.revision
    }
    pub fn bytes(&self, hash: H) -> Option<&'a [u8]> {
        self.blocks.get(&hash).copied().map(block_bytes)
    }
}

pub(crate) fn reachable<'a>(
    root: H,
    slabs: impl Iterator<Item = &'a Slab>,
) -> Result<(HashSet<H>, Option<EntityEdges>), Error> {
    let blocks = slab_blocks(slabs);
    check(root, Source::Blocks(&blocks), None, None, None, true, false)
}

pub(crate) fn reachable_pending(
    root: H,
    slabs: &HashMap<H, crate::slab::SlabRef>,
) -> Result<(HashSet<H>, Option<EntityEdges>), Error> {
    let source = Source::Pending(slabs);
    check(root, source, None, None, None, true, true)
        // The workers inspect independent rows. Only the serial walk can
        // decide which error takes precedence across dependent graph regions.
        .or_else(|_| check(root, source, None, None, None, true, false))
}

#[derive(Clone, Debug, Default)]
pub(crate) struct EntityEdges {
    pub names: im::HashMap<H, u32>,
    pub fixed_names: im::HashSet<H>,
    pub fixed_entities: im::HashSet<Id>,
    pub geometry_users: im::HashMap<Id, u32>,
    pub has_slot_overrides: bool,
    pub mesh_slabs: MeshCounts,
    pub fixed_streams: im::HashSet<H>,
    pub asset_reads: im::HashSet<H>,
}

const MESH_SHARDS: usize = 64;

#[derive(Clone, Debug)]
pub(crate) enum MeshCounts {
    Small(im::HashMap<H, u32>),
    Sharded(Arc<[im::HashMap<H, u32>]>),
}

impl Default for MeshCounts {
    fn default() -> Self { Self::Small(im::HashMap::new()) }
}

impl MeshCounts {
    fn shard(h: &H) -> usize { usize::from(h[0]) % MESH_SHARDS }

    fn new(counts: HashMap<H, u32>, parallel: bool) -> Self {
        if !parallel || counts.len() < 4096 {
            return Self::Small(counts.into_iter().collect());
        }
        let mut shards: [Vec<(H, u32)>; MESH_SHARDS] = std::array::from_fn(|_| Vec::new());
        for (h, count) in counts { shards[Self::shard(&h)].push((h, count)); }
        let tables: Vec<_> = shards.into_par_iter().map(|shard| shard.into_iter().collect()).collect();
        Self::Sharded(tables.into())
    }

    fn table_mut(&mut self, h: &H) -> &mut im::HashMap<H, u32> {
        match self {
            Self::Small(table) => table,
            Self::Sharded(shards) => &mut Arc::make_mut(shards)[Self::shard(h)],
        }
    }

    pub(crate) fn contains_key(&self, h: &H) -> bool {
        match self {
            Self::Small(table) => table.contains_key(h),
            Self::Sharded(shards) => shards[Self::shard(h)].contains_key(h),
        }
    }

    pub(crate) fn get_mut(&mut self, h: &H) -> Option<&mut u32> { self.table_mut(h).get_mut(h) }
    pub(crate) fn remove(&mut self, h: &H) { self.table_mut(h).remove(h); }
    pub(crate) fn add(&mut self, h: H) { *self.table_mut(&h).entry(h).or_insert(0) += 1; }
}

#[derive(Default)]
struct EdgeBuilder {
    names: HashMap<H, u32>,
    fixed_names: HashSet<H>,
    fixed_entities: HashSet<Id>,
    geometry_users: HashMap<Id, u32>,
    has_slot_overrides: bool,
    mesh_slabs: HashMap<H, u32>,
    fixed_streams: HashSet<H>,
    asset_reads: HashSet<H>,
}

impl EdgeBuilder {
    fn merge(&mut self, other: Self) {
        fn counts<K: Eq + std::hash::Hash>(dst: &mut HashMap<K, u32>, src: HashMap<K, u32>) {
            for (key, count) in src { *dst.entry(key).or_insert(0) += count; }
        }
        counts(&mut self.names, other.names);
        counts(&mut self.geometry_users, other.geometry_users);
        counts(&mut self.mesh_slabs, other.mesh_slabs);
        self.fixed_names.extend(other.fixed_names);
        self.fixed_entities.extend(other.fixed_entities);
        self.fixed_streams.extend(other.fixed_streams);
        self.asset_reads.extend(other.asset_reads);
        self.has_slot_overrides |= other.has_slot_overrides;
    }

    fn finish(self, parallel: bool) -> EntityEdges {
        let parallel = parallel && (self.mesh_slabs.len() >= 512 || self.names.len() >= 512);
        let mesh = || MeshCounts::new(self.mesh_slabs, parallel);
        let entities = || EntityEdges {
            names: self.names.into_iter().collect(),
            fixed_names: self.fixed_names.into_iter().collect(),
            fixed_entities: self.fixed_entities.into_iter().collect(),
            geometry_users: self.geometry_users.into_iter().collect(),
            has_slot_overrides: self.has_slot_overrides,
            fixed_streams: self.fixed_streams.into_iter().collect(),
            asset_reads: self.asset_reads.into_iter().collect(),
            ..EntityEdges::default()
        };
        let (mesh_slabs, mut edges) = if parallel {
            rayon::join(mesh, entities)
        } else {
            (mesh(), entities())
        };
        edges.mesh_slabs = mesh_slabs;
        edges
    }
}

#[derive(Default)]
pub(crate) struct TrustedMeshTopo {
    pub indices_min_verts: HashMap<H, u32>,
    pub materials_min_slots: HashMap<H, usize>,
    pub tri_flags: HashSet<H>,
}

pub(crate) fn camera_fields(c: &Camera) -> Result<(), Error> {
    require(
        (1..=2).contains(&c.projection)
            && c.fit <= 2
            && c.lens_mm > 0.
            && c.sensor_x_mm > 0.
            && c.sensor_y_mm > 0.
            && c.ortho_scale > 0.
            && c.near > 0.
            && c.far > c.near
            && c.focus_m >= 0.
            && c.fstop >= 0.
            && c.aperture_ratio > 0.
            && c.blades <= i32::MAX as u32
            && c.options == NULL,
        "camera",
    )
}

pub(crate) fn light_fields(l: &Light) -> Result<(), Error> {
    require(
        (1..=4).contains(&l.kind)
            // Disk/ellipse for area, soft falloff for point/spot.
            && (l.flags == 0 || (l.flags == 1 && l.kind != 2))
            && l.energy >= 0.
            && l.size_x >= 0.
            && l.size_y >= 0.
            && l.radius >= 0.
            && (0.0..=std::f32::consts::PI).contains(&l.spot_angle)
            && (0.0..=1.).contains(&l.blend)
            && (0.0..=std::f32::consts::PI).contains(&l.sun_angle)
            && l.options == NULL,
        "light",
    )
}

pub(crate) fn reachable_incremental<'a>(
    root: H,
    slabs: impl Iterator<Item = &'a Slab>,
    trusted_slabs: &crate::slab::index::Slabs,
    trusted_meshes: &HashSet<H>,
    trusted_topo: &TrustedMeshTopo,
) -> Result<(HashSet<H>, Option<EntityEdges>), Error> {
    // Both sides iterate in hash order, so one merge pass finds the new slabs.
    let mut old = trusted_slabs.keys().peekable();
    let mut fresh = HashSet::new();
    let blocks = slab_blocks(slabs.inspect(|slab| {
        let hash = &slab.entry.hash;
        while old.next_if(|old| *old < hash).is_some() {}
        if old.peek() != Some(&hash) {
            fresh.insert(*hash);
        }
    }));
    check(
        root,
        Source::Blocks(&blocks),
        Some(&fresh),
        Some(trusted_meshes),
        Some(trusted_topo),
        true,
        false,
    )
}

fn slab_blocks<'a>(slabs: impl Iterator<Item = &'a Slab>) -> Blocks<'a> {
    slabs
        .map(|s| (s.entry.hash, (s.entry, None, Some(s))))
        .collect()
}

// Called only on validated u32 and u32x3 streams. Empty streams are
// permitted even for an empty vertex or material table.
fn max_word(bytes: &[u8]) -> u32 {
    bytes.as_chunks::<4>().0.iter().copied().map(u32::from_le_bytes).fold(0, u32::max)
}

struct Walk<'b, 'a> {
    blocks: Source<'a, 'b>,
    /// Slabs absent from the validated base. `None` checks every slab.
    fresh: Option<&'b HashSet<H>>,
    trusted_meshes: Option<&'b HashSet<H>>,
    trusted_topo: Option<&'b TrustedMeshTopo>,
    live: HashSet<H>,
    // Bound work amplification when tiny records alias a large table.
    budget: u64,
    materials: Cow<'b, Directory>,
    assets: HashSet<H>,
    meshes: Cow<'b, HashMap<Id, usize>>,
    entity_edges: Option<EdgeBuilder>,
    in_mesh: bool,
}

impl<'a> Walk<'_, 'a> {
    fn checked(&mut self, h: H, kind: u16) -> Result<Block<'a>, Error> {
        let block = self.blocks.get(&h).ok_or(Error::Reference)?;
        let e = block.0;
        if e.kind != kind {
            return Err(Error::Reference);
        }
        if let Some(edges) = &mut self.entity_edges {
            if self.in_mesh {
                *edges.mesh_slabs.entry(h).or_insert(0) += 1;
            } else if kind == 13 {
                edges.fixed_streams.insert(h);
            }
        }
        if self.live.insert(h) {
            // Charge each distinct slab once; shared references must not
            // exhaust a work budget on a valid scene.
            self.budget = self.budget.checked_sub(e.byte_len).ok_or(Error::Size)?;
            let already_trusted = self.fresh.is_some_and(|fresh| !fresh.contains(&h));
            if !already_trusted {
                match kind {
                    13 if matches!(e.format, 5..=8 | 10) => {
                        // Entry::check guarantees a multiple of four bytes.
                        // A reduction (rather than a branch per word) vectorizes.
                        let invalid = summary(block, |b| {
                            u32::from(b.as_chunks::<4>().0.iter().fold(false, |bad, &word| {
                                let bits = u32::from_le_bytes(word);
                                bad | !f32::from_bits(bits).is_finite() | (bits == 0x8000_0000)
                            }))
                        });
                        require(invalid == 0, "noncanonical float")?;
                    }
                    14 => shader::validate_strings(block_bytes(block))?,
                    _ => {}
                }
            }
        }
        Ok(block)
    }
    fn block(&mut self, h: H, kind: u16) -> Result<&'a [u8], Error> {
        self.checked(h, kind).map(block_bytes)
    }
    fn raw_meta(&mut self, h: H, format: u16, count: Option<u64>) -> Result<Block<'a>, Error> {
        let block = self.checked(h, 13)?;
        let e = block.0;
        require(
            e.format == format && count.is_none_or(|n| n == e.count),
            "stream format/count",
        )?;
        Ok(block)
    }
    fn raw(&mut self, h: H, format: u16, count: Option<u64>) -> Result<&'a [u8], Error> {
        self.raw_meta(h, format, count).map(block_bytes)
    }
    fn directory(&mut self, h: H) -> Result<Directory, Error> {
        let b = self.block(h, 2)?;
        directory(b)
    }
    fn name(&mut self, h: H) -> Result<(), Error> {
        if let Some(edges) = &mut self.entity_edges {
            edges.fixed_names.insert(h);
        }
        self.single_string(h)
    }

    fn single_string(&mut self, h: H) -> Result<(), Error> {
        let mut b = self.block(h, 14)?;
        require(u32::read(&mut b)? == 1, "single string")
    }
    fn graph(&mut self, h: H) -> Result<(), Error> {
        let b = self.block(h, 6)?;
        let mut c = b;
        H::read(&mut c)?;
        let table = H::read(&mut c)?;
        if let Some(edges) = &mut self.entity_edges {
            edges.fixed_names.insert(table);
        }
        let strings = self.block(table, 14)?;
        for resource in shader::validate(b, strings)? {
            match resource {
                shader::Resource::Image(h) => {
                    require(self.assets.contains(&h), "unindexed shader asset")?;
                    if let Some(edges) = &mut self.entity_edges {
                        edges.asset_reads.insert(h);
                    }
                }
                shader::Resource::Ramp(h) => {
                    self.raw(h, 8, Some(257))?;
                }
            }
        }
        Ok(())
    }
    fn slots(&mut self, h: H) -> Result<usize, Error> {
        let mut c = self.raw(h, 1, None)?;
        let count = c.len() / 16;
        while !c.is_empty() {
            require(
                self.materials.contains_key(&Id::read(&mut c)?),
                "material slot",
            )?;
        }
        Ok(count)
    }
    fn attrs(&mut self, h: H, mesh: Option<(u64, u64)>) -> Result<(), Error> {
        if h == NULL {
            return Ok(());
        }
        let mut c = self.block(h, 5)?;
        let mut prev = NULL;
        while !c.is_empty() {
            let a = Attribute::read(&mut c)?;
            require(
                a.name > prev && a.flags == 0 && a.semantic <= 10,
                "attribute order/flags/semantic",
            )?;
            self.name(a.name)?;
            prev = a.name;
            let n = match (a.domain, mesh) {
                (1, Some((v, _))) => v,
                (4, Some((_, t))) => 3 * t,
                (5, Some((_, t))) => t,
                (9, None) => 1,
                _ => return Err(Error::Invalid("attribute domain")),
            };
            require(a.count == n, "attribute count")?;
            self.raw(a.data, a.format, Some(n))?;
        }
        Ok(())
    }
    fn motion(&mut self, h: H, vertices: Option<u64>) -> Result<(), Error> {
        if h == NULL {
            return Ok(());
        }
        let m = Motion::decode(self.block(h, 12)?)?;
        let n = u64::from(m.n);
        require(n > 0 && m.open <= 0. && m.close >= 0., "motion interval")?;
        let mut times = self.raw(m.times, 5, Some(n))?;
        let mut prev = None;
        let mut center = false;
        while !times.is_empty() {
            let t = f32::read(&mut times)?;
            require(
                t >= m.open && t <= m.close && prev.is_none_or(|p| p < t),
                "motion sample order",
            )?;
            center |= t == 0.;
            prev = Some(t);
        }
        require(center, "motion center")?;
        match (m.mode, vertices) {
            (1, None) => {
                let mut values = self.raw(m.values, 10, Some(n))?;
                let mut previous = None;
                while !values.is_empty() {
                    let next = Affine::read(&mut values)?;
                    affine(&next)?;
                    if let Some(start) = previous {
                        interpolation(&start, &next)?;
                    }
                    previous = Some(next);
                }
            }
            (2, Some(v)) => {
                let mut values = self.raw(m.values, 1, Some(n * 32))?;
                while !values.is_empty() {
                    self.raw(H::read(&mut values)?, 7, Some(v))?;
                }
            }
            _ => return Err(Error::Invalid("motion mode")),
        }
        Ok(())
    }
    fn mesh(&mut self, h: H) -> Result<usize, Error> {
        let m = MeshRecord::decode(self.block(h, 4)?)?;
        self.mesh_fields(h, &m)
    }

    fn mesh_fields(&mut self, h: H, m: &MeshRecord) -> Result<usize, Error> {
        let trusted = self
            .trusted_meshes
            .is_some_and(|trusted| trusted.contains(&h));
        require(
            m.subtype == 1 && m.flags <= 1,
            "mesh subtype/features",
        )?;
        if m.author_topology != NULL {
            let data = self.raw(m.author_topology, 1, None)?;
            let mut cage = data.strip_prefix(b"BASUB001").ok_or(Error::Invalid("subdivision version"))?;
            let [scheme, uv, boundary, space] = <[u8; 4]>::read(&mut cage)?;
            let size = f32::read(&mut cage)?;
            let [points, faces, corners, edge_creases, vertex_creases, attrs] =
                <[u32; 6]>::read(&mut cage)?.map(u64::from);
            let min_bytes = 24 * points + 9 * faces + 4 * corners + 12 * edge_creases
                + 8 * vertex_creases + 5 * attrs;
            require(
                matches!(scheme, 1 | 2) && uv <= 5 && boundary <= 1 && space <= 1 && size >= 0.
                    && points > 0 && faces > 0 && faces <= corners / 3
                    && points <= i32::MAX as u64 && corners <= i32::MAX as u64
                    && vertex_creases <= points && cage.len() as u64 >= min_bytes,
                "subdivision cage",
            )?;
        }
        let (v, t) = (u64::from(m.vertices), u64::from(m.triangles));
        if 3 * t > i32::MAX as u64 || v > i32::MAX as u64 {
            return Err(Error::Size);
        }
        self.raw_meta(m.positions, 7, Some(v))?;
        let indices = self.raw_meta(m.indices, 9, Some(t))?;
        let indices_trusted = trusted
            || self.trusted_topo.is_some_and(|tt| {
                tt.indices_min_verts
                    .get(&m.indices)
                    .is_some_and(|&min_v| min_v <= m.vertices)
            });
        if !indices_trusted {
            require(
                indices.0.count == 0 || summary(indices, max_word) < m.vertices,
                "vertex index",
            )?;
        }
        if m.normals != NULL {
            self.raw_meta(m.normals, 7, Some(if m.flags == 1 { 3 * t } else { v }))?;
        } else {
            require(m.flags == 0, "missing corner normals")?;
        }
        if m.uv != NULL {
            self.raw(m.uv, 6, Some(t * 3))?;
        }
        let slots = self.slots(m.slots)?;
        let materials = self.raw_meta(m.tri_material, 3, Some(t))?;
        let flags = self.raw_meta(m.tri_flags, 1, Some(t))?;
        let mats_trusted = trusted
            || self.trusted_topo.is_some_and(|tt| {
                tt.materials_min_slots
                    .get(&m.tri_material)
                    .is_some_and(|&min_s| min_s <= slots)
            });
        if !mats_trusted {
            require(
                materials.0.count == 0 || (summary(materials, max_word) as usize) < slots,
                "material index",
            )?;
        }
        let flags_trusted = trusted
            || self
                .trusted_topo
                .is_some_and(|tt| tt.tri_flags.contains(&m.tri_flags));
        if !flags_trusted {
            require(
                summary(flags, |b| u32::from(b.iter().copied().max().unwrap_or(0))) < 16,
                "triangle flags",
            )?;
        }
        self.attrs(m.attrs, Some((v, t)))?;
        self.motion(m.deform, Some(v))?;
        Ok(slots)
    }
    fn entity_parent(&mut self, key: usize, id: Id, hash: H) -> Result<Id, Error> {
        let e = Entity::decode(self.block(hash, 3)?)?;
        require(id == e.id && usize::from(id[0]) == key, "entity key")?;
        if self.fresh.is_none_or(|fresh| fresh.contains(&hash)) {
            entity_fields(&e)?;
        }
        if e.geometry != [0; 16] {
            let slots = *self.meshes.get(&e.geometry).ok_or(Error::Reference)?;
            if let Some(edges) = &mut self.entity_edges {
                *edges.geometry_users.entry(e.geometry).or_insert(0) += 1;
                edges.has_slot_overrides |= e.override_slots != NULL;
            }
            if e.override_slots != NULL {
                require(self.slots(e.override_slots)? == slots, "override count")?;
            }
        } else {
            require(e.override_slots == NULL, "override without geometry")?;
        }
        if e.name != NULL {
            self.single_string(e.name)?;
            if let Some(edges) = &mut self.entity_edges {
                *edges.names.entry(e.name).or_insert(0) += 1;
            }
        }
        if e.parent != [0; 16] && let Some(edges) = &mut self.entity_edges {
            edges.fixed_entities.insert(e.parent);
        }
        self.motion(e.motion, None)?;
        self.attrs(e.attrs, None)?;
        Ok(e.parent)
    }

    fn fork(&self) -> Walk<'_, 'a> {
        Walk {
            blocks: self.blocks, fresh: self.fresh, trusted_meshes: self.trusted_meshes,
            trusted_topo: self.trusted_topo, materials: Cow::Borrowed(&self.materials),
            meshes: Cow::Borrowed(&self.meshes), assets: HashSet::new(),
            live: HashSet::new(), budget: self.budget,
            entity_edges: self.entity_edges.as_ref().map(|_| EdgeBuilder::default()),
            in_mesh: self.in_mesh,
        }
    }

    fn merge(&mut self, live: HashSet<H>, edges: Option<EdgeBuilder>) {
        self.live.extend(live);
        if let (Some(ours), Some(theirs)) = (&mut self.entity_edges, edges) {
            ours.merge(theirs);
        }
    }

    fn geometry(&mut self, hash: H, parallel: bool) -> Result<(), Error> {
        let rows = directory_rows(self.block(hash, 2)?)?;
        self.in_mesh = true;
        if parallel && rows.len() >= ROWS_PER_CHUNK {
            let batches = rows.par_chunks(ROWS_PER_CHUNK).map(|rows| {
                let mut worker = self.fork();
                let mut slots = Vec::with_capacity(rows.len());
                for row in rows { slots.push(worker.mesh(row_hash(row))?); }
                Ok::<_, Error>((slots, worker.live, worker.entity_edges))
            }).collect::<Vec<_>>();
            self.meshes.to_mut().reserve(rows.len());
            for (rows, batch) in rows.chunks(ROWS_PER_CHUNK).zip(batches) {
                let (slots, live, edges) = batch?;
                self.meshes.to_mut().extend(rows.iter().map(row_id).zip(slots));
                self.merge(live, edges);
            }
        } else {
            for row in rows {
                let slots = self.mesh(row_hash(row))?;
                self.meshes.to_mut().insert(row_id(row), slots);
            }
        }
        self.in_mesh = false;
        Ok(())
    }

    fn entities(&mut self, h: H, parallel: bool) -> Result<Vec<(Id, Id)>, Error> {
        let pages = PageDirectory::decode(self.block(h, 17)?)?;
        let mut parents = Vec::new();
        let mut batches = Vec::new();
        for (key, h) in pages.into_iter().enumerate() {
            if h == NULL { continue; }
            let rows = directory_rows(self.block(h, 2)?)?;
            require(!rows.is_empty(), "empty page")?;
            if parallel {
                batches.extend(rows.chunks(ROWS_PER_CHUNK).map(|chunk| (key, chunk)));
            } else {
                for row in rows {
                    let id = row_id(row);
                    parents.push((id, self.entity_parent(key, id, row_hash(row))?));
                }
            }
        }
        let count: usize = batches.iter().map(|(_, rows)| rows.len()).sum();
        parents.reserve(count);
        if count >= ROWS_PER_CHUNK && batches.len() > 1 {
            let checked = batches.par_iter().map(|&(key, rows)| {
                let mut worker = self.fork();
                let mut parents = Vec::with_capacity(rows.len());
                for row in rows {
                    let id = row_id(row);
                    parents.push((id, worker.entity_parent(key, id, row_hash(row))?));
                }
                Ok::<_, Error>((parents, worker.live, worker.entity_edges))
            }).collect::<Vec<_>>();
            for batch in checked {
                let (rows, live, edges) = batch?;
                parents.extend(rows);
                self.merge(live, edges);
            }
        } else {
            for (key, rows) in batches {
                for row in rows {
                    let id = row_id(row);
                    parents.push((id, self.entity_parent(key, id, row_hash(row))?));
                }
            }
        }
        // Rows already have a stable rank. Allocate one byte per entity only
        // if there is a parent edge, and follow ranks without hashing IDs.
        if parents.iter().any(|&(_, parent)| parent != [0; 16]) {
            let mut colors = vec![0u8; parents.len()];
            let mut chain = Vec::new();
            for (start, &(_, parent)) in parents.iter().enumerate() {
                if parent == [0; 16] || colors[start] == 2 { continue; }
                let mut current = start;
                loop {
                    match colors[current] {
                        2 => break,
                        1 => return Err(Error::Depth),
                        _ => {}
                    }
                    colors[current] = 1;
                    chain.push(current);
                    let parent = parents[current].1;
                    if parent == [0; 16] { break; }
                    current = parent_index(&parents, &parent).ok_or(Error::Reference)?;
                }
                for node in chain.drain(..) { colors[node] = 2; }
            }
        }
        Ok(parents)
    }

    fn settings(&mut self, root: &Root, parents: &[(Id, Id)]) -> Result<(), Error> {
        let cameras = self.directory(root.cameras)?;
        for &h in cameras.values() {
            let c = Camera::decode(self.block(h, 7)?)?;
            if let Some(edges) = &mut self.entity_edges {
                edges.fixed_entities.insert(c.entity);
            }
            require(parent_index(parents, &c.entity).is_some(), "camera")?;
            camera_fields(&c)?;
        }
        for &h in self.directory(root.lights)?.values() {
            let l = Light::decode(self.block(h, 8)?)?;
            if let Some(edges) = &mut self.entity_edges {
                edges.fixed_entities.insert(l.entity);
            }
            require(parent_index(parents, &l.entity).is_some(), "light")?;
            light_fields(&l)?;
            if l.shader != NULL {
                self.graph(l.shader)?;
            }
        }
        let w = World::decode(self.block(root.world, 9)?)?;
        affine(&w.rotation)?;
        require(
            w.strength >= 0. && w.visibility < 64 && w.options == NULL,
            "world",
        )?;
        if w.shader != NULL {
            self.graph(w.shader)?;
        }
        if w.environment != NULL {
            require(self.assets.contains(&w.environment), "environment")?;
            if let Some(edges) = &mut self.entity_edges {
                edges.asset_reads.insert(w.environment);
            }
        }
        let s = RenderSettings::decode(self.block(root.render, 10)?)?;
        if s.camera != [0; 16] && let Some(edges) = &mut self.entity_edges {
            edges.fixed_entities.insert(s.camera);
        }
        let [x, y, right, top] = s.border;
        require(
            s.width
                .checked_mul(s.height)
                .is_some_and(|n| n > 0 && n <= i32::MAX as u32)
                && s.aspect.iter().all(|&x| x > 0.)
                && x >= 0.
                && y >= 0.
                && right <= 1.
                && top <= 1.
                && x < right
                && y < top
                && s.shutter[0] <= s.shutter[1]
                && s.samples > 0
                && s.samples <= i32::MAX as u32
                && (s.camera == [0; 16] || cameras.contains_key(&s.camera)),
            "render",
        )?;
        if s.options != NULL {
            let dicing = crate::DicingSettings::read(self.raw(s.options, 1, Some(41))?)?;
            require(dicing.camera == [0; 16] || cameras.contains_key(&dicing.camera), "dicing camera")?;
            if dicing.camera != [0; 16] && let Some(edges) = &mut self.entity_edges {
                edges.fixed_entities.insert(dicing.camera);
            }
        }
        let c = ColorConfig::decode(self.block(root.color, 16)?)?;
        for h in [c.linear_space, c.display, c.view] {
            self.name(h)?;
        }
        if c.look != NULL {
            self.name(c.look)?;
        }
        require(c.gamma > 0., "gamma")?;
        let mut p = self.block(root.provenance, 15)?;
        require(
            u32::read(&mut p)? as usize == p.len() && std::str::from_utf8(p).is_ok(),
            "provenance",
        )
    }
}

const ROWS_PER_CHUNK: usize = 512;

fn row_id(row: &[u8; 48]) -> Id { row[..16].try_into().unwrap() }
fn row_hash(row: &[u8; 48]) -> H { row[16..].try_into().unwrap() }
fn parent_index(parents: &[(Id, Id)], id: &Id) -> Option<usize> {
    parents.binary_search_by(|(key, _)| key.cmp(id)).ok()
}

fn directory_rows(bytes: &[u8]) -> Result<&[[u8; 48]], Error> {
    if bytes.len() / 48 > wire::MAX_ENTRIES { return Err(Error::Size); }
    let (rows, tail) = bytes.as_chunks::<48>();
    let mut prev = [0; 16];
    for row in rows {
        let id = row_id(row);
        require(id > prev, "directory order/null ID")?;
        prev = id;
    }
    if !tail.is_empty() {
        let mut tail = tail;
        let id = Id::read(&mut tail)?;
        require(id > prev, "directory order/null ID")?;
        H::read(&mut tail)?;
    }
    Ok(rows)
}

fn directory(bytes: &[u8]) -> Result<Directory, Error> {
    Ok(directory_rows(bytes)?.iter().map(|row| (row_id(row), row_hash(row))).collect())
}

fn determinant(rows: [&Affine; 3]) -> f64 {
    let [a, b, c, ..] = rows[0].map(f64::from);
    let [_, _, _, _, d, e, f, ..] = rows[1].map(f64::from);
    let [.., g, h, i, _] = rows[2].map(f64::from);
    a * (e * i - f * h) - b * (d * i - f * g) + c * (d * h - e * g)
}

fn affine(m: &Affine) -> Result<(), Error> {
    require(
        m.iter().all(|x| x.is_finite()) && determinant([m; 3]) != 0.,
        "singular/nonfinite transform",
    )
}

/// The determinant along a linearly interpolated affine is a cubic in t.
/// By multilinearity, the two mixed-row sums are its interior Bernstein
/// coefficients (times three). Accept only segments certified nonsingular
/// throughout, not merely at the samples. Subdivide uncertain motion upstream.
fn interpolation(a: &Affine, b: &Affine) -> Result<(), Error> {
    let start = determinant([a; 3]);
    let end = determinant([b; 3]);
    let first = determinant([b, a, a]) + determinant([a, b, a]) + determinant([a, a, b]);
    let second = determinant([a, b, b]) + determinant([b, a, b]) + determinant([b, b, a]);
    let sign = start.signum();
    require(
        end * sign > 0. && first * sign >= 0. && second * sign >= 0.,
        "uncertified motion interpolation",
    )
}

pub(crate) fn entity_fields(e: &Entity) -> Result<(), Error> {
    require(
        e.id != [0; 16] && e.visibility < 64 && e.flags < 4,
        "entity ID/flags",
    )?;
    affine(&e.transform)
}

fn check(
    root: H,
    blocks: Source<'_, '_>,
    fresh: Option<&HashSet<H>>,
    trusted_meshes: Option<&HashSet<H>>,
    trusted_topo: Option<&TrustedMeshTopo>,
    index_entities: bool,
    parallel: bool,
) -> Result<(HashSet<H>, Option<EntityEdges>), Error> {
    let (len, total) = blocks.bounds()?;
    let mut v = Walk {
        blocks,
        fresh,
        trusted_meshes,
        trusted_topo,
        live: HashSet::with_capacity(len),
        budget: total * 64,
        materials: Cow::Owned(Directory::new()),
        assets: HashSet::new(),
        meshes: Cow::Owned(HashMap::new()),
        entity_edges: index_entities.then(EdgeBuilder::default),
        in_mesh: false,
    };
    let root = Root::decode(v.block(root, 1)?)?;
    require(
        root.document_id != [0; 16]
            && root.scene_id != [0; 16]
            && root.fps_num > 0
            && root.fps_den > 0
            && (0.0..1.).contains(&root.subframe)
            && root.required == 0,
        "root",
    )?;
    for h in directory(v.block(root.assets, 11)?)?.into_values() {
        v.raw(h, 1, None)?;
        v.assets.insert(h);
    }
    v.materials = Cow::Owned(v.directory(root.materials)?);
    for h in v.materials.values().copied().collect::<BTreeSet<_>>() {
        v.graph(h)?;
    }
    v.geometry(root.geometry, parallel)?;
    let parents = v.entities(root.pages, parallel)?;
    v.settings(&root, &parents)?;
    Ok((v.live, v.entity_edges.map(|edges| edges.finish(parallel))))
}

/// Edges of a mesh without nested attribute or deformation slabs. The same
/// list is used for validating a replacement and releasing its previous rows.
pub(crate) fn flat_mesh_edges(hash: H, record: &MeshRecord) -> impl Iterator<Item = H> {
    [hash, record.positions, record.indices, record.normals, record.uv, record.slots,
        record.tri_material, record.tri_flags, record.author_topology]
        .into_iter().filter(|&hash| hash != NULL)
}

pub(crate) fn check_flat_mesh(
    hash: H, record: &MeshRecord, resources: &Resources, base: &Snapshot, materials: &[u8],
) -> Result<(), Error> {
    let mut blocks = Blocks::new();
    let mut fresh = HashSet::new();
    for edge in flat_mesh_edges(hash, record) {
        let slab = resources.slabs.get(&edge).ok_or(Error::Reference)?;
        blocks.insert(edge, (slab.entry, None, Some(slab)));
        if base.slab(edge).is_none() {
            fresh.insert(edge);
        }
    }
    let mut slots = Directory::new();
    let slot_bytes = resources.slabs.get(&record.slots).ok_or(Error::Reference)?.bytes();
    for row in slot_bytes.as_chunks::<16>().0 {
        let hash = super::slab::lookup(materials, *row).ok_or(Error::Reference)?;
        slots.insert(*row, hash);
    }
    let mut walk = Walk {
        blocks: Source::Blocks(&blocks), fresh: Some(&fresh), trusted_meshes: None, trusted_topo: None,
        live: HashSet::new(), budget: wire::MAX_BYTES * 64, materials: Cow::Owned(slots),
        assets: HashSet::new(), meshes: Cow::Owned(HashMap::new()), entity_edges: None, in_mesh: false,
    };
    walk.checked(hash, 4)?;
    walk.mesh_fields(hash, record)?;
    Ok(())
}
