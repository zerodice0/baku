//! Pure-Rust OpenVDB (`.vdb`) writer for extracted gas volume frames.
//!
//! The writer emits the exact OpenVDB 224 binary wire format understood by
//! Blender 5.3 (OpenVDB 13) and by every OpenVDB release from 11 onwards:
//!
//! ```text
//! magic (i64 " BDV\0\0\0\0"), file version u32 (224),
//! library major/minor u32, hasGridOffsets u8, 36-byte ASCII UUID,
//! file MetaMap, grid count i32,
//! per grid: GridDescriptor { name, type, instance parent, 3 x i64 offsets },
//! per grid body: compression u32, MetaMap, AffineMap,
//!                tree topology (buffer count, RootNode, InternalNode<5>,
//!                InternalNode<4>, LeafNode<3>), node buffers
//! ```
//!
//! Every extracted [`GasBrickData`] maps 1:1 to one OpenVDB `LeafNode<3>`
//! (8x8x8 voxels). The gas brick stores voxels in `x + 8*y + 64*z` order
//! (`x` fastest) while OpenVDB stores leaf voxels in `x*64 + 8*y + z` order
//! (`z` fastest); the mapping is performed here, so a value written to local
//! gas coordinate `(x, y, z)` is read back from the same local coordinate.
//!
//! Three scalar grids are always written -- `density`, `temperature` and
//! `flame` (`FloatGrid`, grid class `fog volume`) -- plus an optional
//! `velocity` vector grid (`Vec3SGrid`, grid class `unknown`).
//!
//! The velocity grid is **collocated**: the solver stores one velocity vector
//! per cell centre, exactly like density and temperature, so advertising the
//! Mac-X staggered layout (`"staggered"`) made Blender/OpenVDB sample it half a
//! voxel away from every scalar. `"unknown"` is the only grid class OpenVDB
//! defines for a collocated vector grid.
//!
//! Values are written without compression codecs (no Blosc, no zlib) but with
//! OpenVDB's standard *active mask* compression (`COMPRESS_ACTIVE_MASK`):
//! only active voxels are stored, and all inactive voxels are reconstructed
//! from the grid background value of zero. This keeps the writer dependency
//! free while producing files that OpenVDB and Blender read natively.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::config::{BRICK_DIM, BRICK_VOXELS};
use crate::error::{FluidError, FluidResult};
use crate::gas_solver::{GasBrickData, GasVolumeFrame};

/// OpenVDB magic number, written as a little-endian `i64` (bytes `" BDV"`).
const VDB_MAGIC: u64 = 0x0000_0000_5644_4220;
/// OpenVDB file format version emitted by this writer (`OPENVDB_FILE_VERSION_MULTIPASS_IO`).
const VDB_FILE_VERSION: u32 = 224;
/// OpenVDB library major version advertised in the header.
const VDB_LIBRARY_MAJOR_VERSION: u32 = 11;
/// OpenVDB library minor version advertised in the header.
const VDB_LIBRARY_MINOR_VERSION: u32 = 0;
/// `hasGridOffsets`: the file is seekable and every descriptor carries offsets.
const VDB_HAS_GRID_OFFSETS: u8 = 1;
/// `COMPRESS_ACTIVE_MASK`: store only active voxels, reconstruct inactive ones.
const COMPRESS_ACTIVE_MASK: u32 = 0x2;

/// `log2` of the leaf node edge length (8 voxels).
const LEAF_LOG2_DIM: u32 = 3;
/// `log2` of the first internal node edge length (16 entries).
const INTERNAL4_LOG2_DIM: u32 = 4;
/// `log2` of the second internal node edge length (32 entries).
const INTERNAL5_LOG2_DIM: u32 = 5;

/// Leaf node edge length in voxels.
const LEAF_DIM: i32 = 1 << LEAF_LOG2_DIM;
/// Index span covered by an `InternalNode<4>` in voxels (128).
const INTERNAL4_SPAN: i32 = 1 << (LEAF_LOG2_DIM + INTERNAL4_LOG2_DIM);
/// Index span covered by an `InternalNode<5>` in voxels (4096).
const INTERNAL5_SPAN: i32 = 1 << (LEAF_LOG2_DIM + INTERNAL4_LOG2_DIM + INTERNAL5_LOG2_DIM);

/// Voxels per leaf node.
const LEAF_VOXELS: usize = BRICK_VOXELS as usize;
/// 64-bit words in a leaf node value mask (512 bits).
const LEAF_MASK_WORDS: usize = LEAF_VOXELS / 64;
/// 64-bit words in an `InternalNode<4>` mask (16^3 bits).
const INTERNAL4_MASK_WORDS: usize = (1usize << (3 * INTERNAL4_LOG2_DIM)) / 64;
/// 64-bit words in an `InternalNode<5>` mask (32^3 bits).
const INTERNAL5_MASK_WORDS: usize = (1usize << (3 * INTERNAL5_LOG2_DIM)) / 64;

// The 8^3 gas brick must stay identical to the OpenVDB leaf dimensions.
const _: () = assert!(BRICK_DIM == LEAF_DIM as u32);
const _: () = assert!(LEAF_VOXELS == 512);
const _: () = assert!(LEAF_MASK_WORDS == 8);
const _: () = assert!(INTERNAL4_MASK_WORDS == 64);
const _: () = assert!(INTERNAL5_MASK_WORDS == 512);

/// Grid value layout: one `f32` per voxel, or three (`Vec3f`) per voxel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GridKind {
    Float,
    Int,
    Vec3,
    Bool,
}

impl GridKind {
    /// OpenVDB grid type name stored in the grid descriptor.
    fn type_name(self) -> &'static str {
        match self {
            Self::Float=>"Tree_float_5_4_3",
            Self::Int=>"Tree_int32_5_4_3",
            Self::Vec3=>"Tree_vec3s_5_4_3",
            Self::Bool=>"Tree_bool_5_4_3",
        }
    }

    /// Number of `f32` components per voxel.
    fn components(self) -> usize {
        match self {
            Self::Float|Self::Int|Self::Bool=>1,
            Self::Vec3=>3,
        }
    }

    fn writes_half_values(self, options: VdbOptions) -> bool {
        options.half && matches!(self, Self::Float | Self::Vec3)
    }

    fn write_background(self, writer: &mut ByteWriter, background: [f32; 3]) {
        if self == Self::Bool {
            writer.u8(u8::from(background[0] != 0.0));
        } else {
            for &value in &background[..self.components()] {
                writer.f32(value);
            }
        }
    }
}

/// The four scalar/vector channels exported to a `.vdb` file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Field<'a> {
    Density,
    Temperature,
    Flame,
    Velocity,
    Named(&'a str, GridKind, &'static str),
}

impl<'a> Field<'a> {
    /// Grid name used by Blender's volume importer.
    fn name(self) -> &'a str {
        match self {
            Self::Density => "density",
            Self::Temperature => "temperature",
            Self::Flame => "flame",
            Self::Velocity => "velocity",
            Self::Named(name, _, _) => name,
        }
    }

    /// OpenVDB grid class (`fog volume` for the scalars, `unknown` for velocity).
    ///
    /// `unknown` is what OpenVDB defines for a collocated vector grid; the
    /// solver's velocity lives at cell centres, not on a MAC staggered layout.
    fn grid_class(self) -> &'static str {
        match self {
            Self::Velocity => "unknown",
            Self::Named(_, _, class) => class,
            _ => "fog volume",
        }
    }

    /// Value layout of the grid.
    fn kind(self) -> GridKind {
        match self {
            Self::Velocity => GridKind::Vec3,
            Self::Named(_, kind, _) => kind,
            _ => GridKind::Float,
        }
    }

    /// Reads one gas voxel as `[x, y, z]` (scalar fields fill only `x`).
    fn read(self, brick: &GasBrickData, index: usize) -> [f32; 3] {
        match self {
            Self::Density => [sanitize(brick.density[index]), 0.0, 0.0],
            Self::Temperature => [sanitize(brick.temperature[index]), 0.0, 0.0],
            Self::Flame => [sanitize(brick.flame[index]), 0.0, 0.0],
            Self::Velocity => {
                let velocity = brick.velocity[index];
                [
                    sanitize(velocity[0]),
                    sanitize(velocity[1]),
                    sanitize(velocity[2]),
                ]
            }
            Self::Named(..) => unreachable!("named grids supply their own leaf samples"),
        }
    }

    /// A voxel is active when it carries signal above background (and above 305 K ambient for temperature).
    fn is_active(self, value: [f32; 3]) -> bool {
        match self {
            Self::Velocity => value[0] != 0.0 || value[1] != 0.0 || value[2] != 0.0,
            Self::Temperature => value[0] > 305.0 || (value[0] > 0.0 && value[0] < 295.0),
            _ => value[0].abs() > 1e-4,
        }
    }
}

/// Replaces non-finite samples (NaN, +/-Inf) with the grid background of zero.
fn sanitize(value: f32) -> f32 {
    if value.is_finite() { value } else { 0.0 }
}

/// One OpenVDB `LeafNode<3>`: origin in index space, active mask and values.
#[derive(Debug, Clone)]
struct LeafNodeData {
    /// Index-space origin of the leaf (multiple of 8).
    origin: [i32; 3],
    /// 512-bit active value mask (`x*64 + 8*y + z` bit order).
    mask: [u64; LEAF_MASK_WORDS],
    /// Active values in leaf-offset order (`components` floats per active voxel).
    values: Vec<f32>,
}

impl LeafNodeData {
    /// Number of active voxels in this leaf.
    fn active_count(&self) -> u32 {
        self.mask.iter().map(|word| word.count_ones()).sum()
    }

    /// Inclusive index-space bounds of the active voxels in this leaf.
    fn active_bounds(&self) -> Option<([i32; 3], [i32; 3])> {
        let mut minimum = [i32::MAX; 3];
        let mut maximum = [i32::MIN; 3];
        let mut any = false;
        for (index, word) in self.mask.iter().enumerate() {
            for bit in 0..64 {
                if word & (1u64 << bit) == 0 {
                    continue;
                }
                let offset = index * 64 + bit;
                let local = [
                    (offset >> 6) as i32,
                    ((offset >> 3) & 7) as i32,
                    (offset & 7) as i32,
                ];
                for axis in 0..3 {
                    minimum[axis] = minimum[axis].min(self.origin[axis] + local[axis]);
                    maximum[axis] = maximum[axis].max(self.origin[axis] + local[axis]);
                }
                any = true;
            }
        }
        any.then_some((minimum, maximum))
    }
}

/// One OpenVDB `InternalNode<4>` (16^3 child slots, each slot an 8^3 leaf).
#[derive(Debug, Clone)]
struct Internal4Node {
    origin: [i32; 3],
    leaves: Vec<LeafNodeData>,
    tiles: Vec<TileSample>,
}

/// One OpenVDB `InternalNode<5>` (32^3 child slots, each slot an `InternalNode<4>`).
#[derive(Debug, Clone)]
struct Internal5Node {
    origin: [i32; 3],
    children: Vec<Internal4Node>,
    tiles: Vec<TileSample>,
}

/// A complete sparse tree for one grid.
#[derive(Debug, Clone)]
struct GridTree {
    roots: Vec<Internal5Node>,
    tiles: Vec<TileSample>,
    active_voxels: u64,
    bbox: Option<([i32; 3], [i32; 3])>,
    background: [f32; 3],
    transform: Option<[f64; 16]>,
}

type TileSample = ([i32; 3], [f32; 3]);

/// Writes `frame` as a complete OpenVDB file into memory.
///
/// The returned bytes are a standalone `.vdb` file: density, temperature and
/// flame are always present, velocity only when `include_velocity` is `true`.
///
/// # Errors
///
/// Returns [`FluidError::InvalidConfig`] when the frame geometry is unusable
/// (zero resolution, non-finite domain, non-positive voxel size, brick outside
/// the resolution, duplicate brick coordinates) and [`FluidError::InvalidState`]
/// when a brick's voxel buffers do not hold exactly [`BRICK_VOXELS`] samples.
pub fn write_vdb_bytes(frame: &GasVolumeFrame, include_velocity: bool) -> FluidResult<Vec<u8>> {
    validate_frame(frame)?;

    let fields: &[Field<'_>] = if include_velocity {
        &[
            Field::Density,
            Field::Temperature,
            Field::Flame,
            Field::Velocity,
        ]
    } else {
        &[Field::Density, Field::Temperature, Field::Flame]
    };

    let mut trees = Vec::with_capacity(fields.len());
    for &field in fields {
        trees.push(build_tree(frame, field)?);
    }

    write_archive(|_|frame,fields,&trees,include_velocity,&uuid_bytes(frame,include_velocity),VdbOptions::default())
}

/// Dense source columns for an OpenVDB cache. Columns are x-fastest.
#[derive(Clone, Copy)]
pub enum DenseGrid<'a> {
    Scalar(&'static str, &'a [f32]),
    Int(&'static str,&'a [i32]),
    Mac(&'static str, &'a [[f32; 3]]),
    Vector(&'static str, &'a [[f32; 3]]),
}

#[derive(Clone,Copy,Default)]
pub enum VdbCompression { #[default] None, Zip, Blosc }

#[derive(Clone,Copy,Default)]
pub struct VdbOptions {
    pub compression:VdbCompression,
    pub half:bool,
}

impl VdbCompression {
    fn bits(self)->u32 {match self{Self::None=>0,Self::Zip=>1,Self::Blosc=>4}}
}

pub fn write_dense_vdb(resolution:[u32;3],voxel_size:f32,grids:&[DenseGrid<'_>],options:VdbOptions)->FluidResult<Vec<u8>> {
    write_dense_grids(grids.iter().copied().map(|grid|(resolution,voxel_size,grid)),options)
}

pub fn write_dense_grids<'a>(grids:impl IntoIterator<Item=([u32;3],f32,DenseGrid<'a>)>,options:VdbOptions)->FluidResult<Vec<u8>> {
    let invalid=||FluidError::InvalidConfig("invalid dense VDB grid dimensions".into());
    let grids=grids.into_iter();
    let (capacity,_)=grids.size_hint();
    let mut layouts=Vec::with_capacity(capacity);
    let mut fields=Vec::with_capacity(capacity);
    let mut trees=Vec::with_capacity(capacity);
    let mut hash=ContentHash::new();
    for (resolution,voxel_size,grid) in grids {
        let dims=resolution.map(|n|n as usize);
        let len=dims[0].checked_mul(dims[1]).and_then(|n|n.checked_mul(dims[2])).ok_or_else(invalid)?;
        if len==0 || resolution.iter().any(|&n|n>i32::MAX as u32-8) || !voxel_size.is_finite() || voxel_size<=0. {
            return Err(invalid());
        }
        for n in resolution {hash.push_u32(n);}
        hash.push_u32(voxel_size.to_bits());
        layouts.push(GasVolumeFrame{
            frame:0,resolution,domain_min:[-0.5*voxel_size;3],voxel_size,
            active_bricks:Vec::new(),total_density:0.,max_temp_k:0.,step_ms:0.,
        });
        let (name, kind, class, samples) = match grid {
            DenseGrid::Scalar(name, values) => (name, GridKind::Float, "fog volume", values.len()),
            DenseGrid::Int(name,values)=>(name,GridKind::Int,"unknown",values.len()),
            DenseGrid::Mac(name, values) => (name, GridKind::Vec3, "staggered", values.len()),
            DenseGrid::Vector(name, values) => (name, GridKind::Vec3, "unknown", values.len()),
        };
        if samples != len { return Err(invalid()); }
        for b in name.bytes() { hash.push_u32(u32::from(b)); }
        fields.push(Field::Named(name, kind, class));
        let leaves = (0..dims[2]).step_by(8).flat_map(|z| (0..dims[1]).step_by(8).flat_map(move |y| {
            (0..dims[0]).step_by(8).map(move |x| [x,y,z])
        })).map(|base| {
            let mut leaf = LeafNodeData { origin: base.map(|v| v as i32), mask: [0; LEAF_MASK_WORDS], values: Vec::new() };
            for x in 0..8.min(dims[0]-base[0]) {
                for y in 0..8.min(dims[1]-base[1]) {
                    for z in 0..8.min(dims[2]-base[2]) {
                        let i = base[0]+x+dims[0]*(base[1]+y+dims[1]*(base[2]+z));
                        let value = match grid {
                            DenseGrid::Scalar(_, values) => [sanitize(values[i]),0.,0.],
                            DenseGrid::Int(_,values)=>[f32::from_bits(values[i] as u32),0.,0.],
                            DenseGrid::Mac(_, values)|DenseGrid::Vector(_,values) => values[i].map(sanitize),
                        };
                        let k = kind.components();
                        if value[..k].iter().all(|&v| if kind == GridKind::Int { v.to_bits() == 0 } else { v == 0. }) {
                            continue;
                        }
                        let slot = x*64+y*8+z;
                        leaf.mask[slot/64] |= 1 << (slot%64);
                        hash.push_u32(i as u32);
                        for v in &value[..k] { hash.push_u32(v.to_bits()); }
                        leaf.values.extend_from_slice(&value[..k]);
                    }
                }
            }
            leaf
        });
        trees.push(collect_tree(leaves));
    }
    let (hi, lo) = hash.finish();
    let uuid = format!("{:08X}-{:04X}-{:04X}-{:04X}-{:012X}", hi>>32, (hi>>16)&0xffff, hi&0xffff, lo>>48, lo&0x0000_ffff_ffff_ffff);
    write_archive(|i|&layouts[i],&fields,&trees,true,&uuid,options)
}

/// Arbitrary named grid samples in x-major index order.
#[derive(Clone, Copy)]
pub enum IndexedValues<'a> {
    Float { background: f32, samples: &'a [f32], level_set: bool },
    Int { background: i32, samples: &'a [i32] },
    Vector { background: [f32; 3], samples: &'a [[f32; 3]] },
    Bool { background: bool, samples: &'a [bool] },
}

pub struct IndexedGrid<'a> {
    pub name: &'a str,
    pub dims: [usize; 3],
    pub origin: [i32; 3],
    pub transform: [f64; 16],
    pub active: &'a [bool],
    pub tiles: &'a [([i32; 3], i32)],
    pub values: IndexedValues<'a>,
}

/// Write evaluated grids with arbitrary transforms, backgrounds and active masks.
pub fn write_indexed_grids<'a>(grids: impl IntoIterator<Item = IndexedGrid<'a>>) -> FluidResult<Vec<u8>> {
    let invalid = || FluidError::InvalidConfig("invalid indexed OpenVDB grid".into());
    let mut layouts = Vec::new();
    let mut fields = Vec::new();
    let mut trees = Vec::new();
    let mut hash = ContentHash::new();

    for IndexedGrid { name, dims, origin, transform, active, tiles, values } in grids {
        let count = dims.into_iter().try_fold(1usize, usize::checked_mul).ok_or_else(invalid)?;
        let resolution = dims.map(|n| u32::try_from(n).unwrap_or(u32::MAX));
        let upper = std::array::from_fn::<_, 3, _>(|axis| i64::from(origin[axis]) + i64::from(resolution[axis]) - 1);
        if name.contains(['\0', '\u{1e}']) || active.len() != count
            || !transform.iter().all(|x| x.is_finite()) || transform[15] != 1.0
            || [3, 7, 11].into_iter().any(|i| transform[i] != 0.0)
            || upper.iter().any(|&n| n > i64::from(i32::MAX))
            || resolution.iter().any(|&n| n >= i32::MAX as u32)
        {
            return Err(invalid());
        }
        let int = |v: i32| [f32::from_bits(v as u32), 0., 0.];
        let float = |v: f32| [v, 0., 0.];
        let bools = |v: bool| float(f32::from(u8::from(v)));
        let (kind, class, background, len) = match values {
            IndexedValues::Float { background, samples, level_set } => {
                let class = if level_set { "level set" } else { "fog volume" };
                (GridKind::Float, class, float(background), samples.len())
            }
            IndexedValues::Int { background, samples } => (GridKind::Int, "unknown", int(background), samples.len()),
            IndexedValues::Vector { background, samples } => (GridKind::Vec3, "unknown", background, samples.len()),
            IndexedValues::Bool { background, samples } => (GridKind::Bool, "unknown", bools(background), samples.len()),
        };
        if len != count || kind != GridKind::Int && !background.iter().all(|v| v.is_finite()) {
            return Err(invalid());
        }

        for byte in name.bytes().chain(kind.type_name().bytes()) { hash.push_u32(u32::from(byte)); }
        for value in transform {
            let bits = value.to_bits();
            hash.push_u32(bits as u32);
            hash.push_u32((bits >> 32) as u32);
        }
        for value in background { hash.push_u32(value.to_bits()); }
        let block = |axis: usize| {
            (align_down(origin[axis], LEAF_DIM)..=upper[axis] as i32).step_by(LEAF_DIM as usize)
        };
        let components = kind.components();
        let sample = |i: usize| match values {
            IndexedValues::Float { samples, .. } => float(samples[i]),
            IndexedValues::Int { samples, .. } => int(samples[i]),
            IndexedValues::Vector { samples, .. } => samples[i],
            IndexedValues::Bool { samples, .. } => bools(samples[i]),
        };
        let mut tile_rows = BTreeMap::new();
        for &(pos, span) in tiles {
            if !matches!(span, LEAF_DIM | INTERNAL4_SPAN | INTERNAL5_SPAN)
                || pos.into_iter().enumerate().any(|(a, x)| x.rem_euclid(span) != 0
                    || x < origin[a] || i64::from(x) + i64::from(span) - 1 > upper[a])
            {
                return Err(invalid());
            }
            let local = std::array::from_fn::<_, 3, _>(|a| (i64::from(pos[a]) - i64::from(origin[a])) as usize);
            let index = local[0] + dims[0] * (local[1] + dims[1] * local[2]);
            tile_rows.insert((span, pos), sample(index));
        }
        let mut leaves = Vec::new();
        if count != 0 {
            for x in block(0) {
                for y in block(1) {
                    for z in block(2) {
                        let base = [x, y, z];
                        if !tile_rows.is_empty() && [INTERNAL5_SPAN, INTERNAL4_SPAN, LEAF_DIM].into_iter()
                            .any(|span| tile_rows.contains_key(&(span, base.map(|i| align_down(i, span)))))
                        {
                            continue;
                        }
                        let mut mask = [0; LEAF_MASK_WORDS];
                        let mut dense = false;
                        let mut samples = [[0.0; 3]; LEAF_VOXELS];
                        for (slot, value) in samples.iter_mut().enumerate() {
                            let point = [x + (slot >> 6) as i32, y + ((slot >> 3) & 7) as i32, z + (slot & 7) as i32];
                            let local = std::array::from_fn::<_, 3, _>(|axis| (i64::from(point[axis]) - i64::from(origin[axis])) as usize);
                            *value = background;
                            if local.iter().zip(dims).any(|(&v, n)| v >= n) { continue; }
                            let i = local[0] + dims[0] * (local[1] + dims[1] * local[2]);
                            *value = sample(i);
                            if kind != GridKind::Int && !value.iter().all(|v| v.is_finite()) {
                                return Err(invalid());
                            }
                            if active[i] {
                                mask[slot / 64] |= 1u64 << (slot % 64);
                            } else if value.map(f32::to_bits) != background.map(f32::to_bits) {
                                dense = true;
                            }
                        }
                        if !dense && mask.iter().all(|&word| word == 0) { continue; }
                        let values: Vec<f32> = samples.iter().enumerate()
                            .filter(|(slot, _)| dense || kind == GridKind::Bool || mask[slot / 64] & (1 << (slot % 64)) != 0)
                            .flat_map(|(_, value)| value[..components].iter().copied()).collect();
                        for n in base { hash.push_u32(n as u32); }
                        for word in mask {
                            hash.push_u32(word as u32);
                            hash.push_u32((word >> 32) as u32);
                        }
                        for value in &values { hash.push_u32(value.to_bits()); }
                        leaves.push(LeafNodeData { origin: base, mask, values });
                    }
                }
            }
        }
        let mut tree = collect_tree(leaves);
        for ((span, pos), value) in tile_rows {
            hash.push_u32(span as u32);
            for axis in pos { hash.push_u32(axis as u32); }
            for v in value { hash.push_u32(v.to_bits()); }
            tree.add_tile(pos, span, value);
        }
        tree.background = background;
        tree.transform = Some(transform);
        trees.push(tree);
        fields.push(Field::Named(name, kind, class));
        layouts.push(GasVolumeFrame {
            frame: 0, resolution, domain_min: [0.0; 3], voxel_size: 1.0,
            active_bricks: Vec::new(), total_density: 0.0, max_temp_k: 0.0, step_ms: 0.0,
        });
    }
    let (hi, lo) = hash.finish();
    let uuid = format!("{:08X}-{:04X}-{:04X}-{:04X}-{:012X}", hi >> 32, (hi >> 16) & 0xffff, hi & 0xffff, lo >> 48, lo & 0x0000_ffff_ffff_ffff);
    write_archive(|i| &layouts[i], &fields, &trees, true, &uuid, VdbOptions::default())
}

fn write_archive<'a>(layout:impl Fn(usize)->&'a GasVolumeFrame,fields:&[Field<'_>],trees:&[GridTree],include_velocity:bool,uuid:&str,options:VdbOptions)->FluidResult<Vec<u8>> {
    let mut writer=ByteWriter::with_capacity(estimate_size(include_velocity,trees));
    let mut encoder=ValueEncoder::default();

    // --- File header -----------------------------------------------------
    writer.u64(VDB_MAGIC);
    writer.u32(VDB_FILE_VERSION);
    writer.u32(VDB_LIBRARY_MAJOR_VERSION);
    writer.u32(VDB_LIBRARY_MINOR_VERSION);
    writer.u8(VDB_HAS_GRID_OFFSETS);
    writer.raw(uuid.as_bytes());

    // File-level MetaMap (empty) and the number of non-null grids.
    writer.u32(0);
    writer.i32(i32::try_from(fields.len()).unwrap_or(i32::MAX));

    // --- Grids: descriptor immediately followed by its grid body ----------
    // OpenVDB's seekable layout intersperses descriptors with grid bodies and
    // uses each descriptor's end offset to find the next descriptor.
    for (i,(&field,tree)) in fields.iter().zip(trees).enumerate() {
        let frame=layout(i);
        writer.name(field.name());
        let kind=field.kind();
        let name=kind.type_name();
        if options.half {writer.name(&format!("{name}_HalfFloat"));}else{writer.name(name);}
        writer.name("");
        let offset_position = writer.len();
        writer.i64(0);
        writer.i64(0);
        writer.i64(0);

        let grid_position = writer.len();
        writer.u32(COMPRESS_ACTIVE_MASK|options.compression.bits());
        write_grid_metadata(&mut writer,frame,field,tree,options);
        if let Some(transform) = tree.transform {
            writer.name("AffineMap");
            for value in transform { writer.f64(value); }
        } else {
            write_transform(&mut writer,frame);
        }
        write_tree_topology(&mut writer,kind,tree,options)?;
        let block_position=writer.len();
        write_tree_buffers(&mut writer,kind,tree,options,&mut encoder);
        let end_position = writer.len();

        writer.patch_i64(offset_position, position_i64(grid_position));
        writer.patch_i64(offset_position + 8, position_i64(block_position));
        writer.patch_i64(offset_position + 16, position_i64(end_position));
    }

    Ok(writer.into_bytes())
}

/// Writes `frame` to `path` as an OpenVDB file and returns the number of bytes.
///
/// # Errors
///
/// Propagates every error from [`write_vdb_bytes`] and wraps filesystem
/// failures in [`FluidError::Io`].
pub fn write_vdb_file(
    path: &Path,
    frame: &GasVolumeFrame,
    include_velocity: bool,
) -> FluidResult<usize> {
    let bytes = write_vdb_bytes(frame, include_velocity)?;
    std::fs::write(path, &bytes)?;
    Ok(bytes.len())
}

/// Validates every invariant the writer relies on before touching the header.
fn validate_frame(frame: &GasVolumeFrame) -> FluidResult<()> {
    for (axis, &resolution) in frame.resolution.iter().enumerate() {
        if resolution == 0 || resolution > crate::config::MAX_GRID_RES {
            return Err(FluidError::InvalidConfig(format!(
                "vdb export resolution[{axis}]={resolution} must be in 1..={}",
                crate::config::MAX_GRID_RES
            )));
        }
    }
    if !frame.voxel_size.is_finite() || frame.voxel_size <= 0.0 {
        return Err(FluidError::InvalidConfig(format!(
            "vdb export voxel_size={} must be finite and > 0",
            frame.voxel_size
        )));
    }
    for (axis, &minimum) in frame.domain_min.iter().enumerate() {
        if !minimum.is_finite() {
            return Err(FluidError::InvalidConfig(format!(
                "vdb export domain_min[{axis}]={minimum} must be finite"
            )));
        }
    }

    let brick_dims = [
        frame.resolution[0].div_ceil(BRICK_DIM),
        frame.resolution[1].div_ceil(BRICK_DIM),
        frame.resolution[2].div_ceil(BRICK_DIM),
    ];
    let mut seen = BTreeSet::new();
    for brick in &frame.active_bricks {
        for (coord, limit) in brick.brick_coord.iter().zip(brick_dims.iter()) {
            if coord >= limit {
                return Err(FluidError::InvalidConfig(format!(
                    "vdb export brick {:?} lies outside resolution {:?}",
                    brick.brick_coord, frame.resolution
                )));
            }
        }
        if !seen.insert(brick.brick_coord) {
            return Err(FluidError::InvalidConfig(format!(
                "vdb export contains duplicate brick {:?}",
                brick.brick_coord
            )));
        }
        let expected = LEAF_VOXELS;
        if brick.density.len() != expected
            || brick.temperature.len() != expected
            || brick.flame.len() != expected
            || brick.velocity.len() != expected
        {
            return Err(FluidError::InvalidState(format!(
                "vdb export brick {:?} payloads must each hold {expected} voxels \
                 (density={}, temperature={}, flame={}, velocity={})",
                brick.brick_coord,
                brick.density.len(),
                brick.temperature.len(),
                brick.flame.len(),
                brick.velocity.len()
            )));
        }
    }

    if i32::try_from(frame.active_bricks.len()).is_err() {
        return Err(FluidError::InvalidConfig(
            "vdb export brick count exceeds i32::MAX".to_string(),
        ));
    }
    Ok(())
}

/// Builds the sparse OpenVDB tree for one channel.
fn build_tree(frame: &GasVolumeFrame, field: Field<'_>) -> FluidResult<GridTree> {
    let leaves = frame.active_bricks.iter().map(|brick| {
        let mut origin = [0i32; 3];
        for (&coord, slot) in brick.brick_coord.iter().zip(origin.iter_mut()) {
            let cell = coord.checked_mul(BRICK_DIM).ok_or_else(|| {
                FluidError::InvalidConfig(format!(
                    "vdb export brick {:?} origin overflows u32",
                    brick.brick_coord
                ))
            })?;
            *slot = i32::try_from(cell).map_err(|_| {
                FluidError::InvalidConfig(format!(
                    "vdb export brick {:?} origin overflows i32",
                    brick.brick_coord
                ))
            })?;
        }

        build_leaf(field, brick, origin, frame.resolution)
    }).collect::<FluidResult<Vec<_>>>()?;
    Ok(collect_tree(leaves))
}

fn collect_tree(leaves: impl IntoIterator<Item = LeafNodeData>) -> GridTree {
    let mut roots: BTreeMap<[i32; 3], BTreeMap<[i32; 3], Vec<LeafNodeData>>> = BTreeMap::new();
    let mut active_voxels = 0u64;
    let mut bbox_min = [i32::MAX; 3];
    let mut bbox_max = [i32::MIN; 3];
    for leaf in leaves {
        let origin = leaf.origin;
        let leaf_active = leaf.active_count();
        if leaf_active == 0 && leaf.values.is_empty() {
            continue;
        }
        active_voxels += u64::from(leaf_active);

        if let Some((leaf_min, leaf_max)) = leaf.active_bounds() {
            for axis in 0..3 {
                bbox_min[axis] = bbox_min[axis].min(leaf_min[axis]);
                bbox_max[axis] = bbox_max[axis].max(leaf_max[axis]);
            }
        }

        let internal4_origin = [
            align_down(origin[0], INTERNAL4_SPAN),
            align_down(origin[1], INTERNAL4_SPAN),
            align_down(origin[2], INTERNAL4_SPAN),
        ];
        let internal5_origin = [
            align_down(origin[0], INTERNAL5_SPAN),
            align_down(origin[1], INTERNAL5_SPAN),
            align_down(origin[2], INTERNAL5_SPAN),
        ];
        roots
            .entry(internal5_origin)
            .or_default()
            .entry(internal4_origin)
            .or_default()
            .push(leaf);
    }

    let bbox = if active_voxels == 0 {
        None
    } else {
        Some((bbox_min, bbox_max))
    };

    let mut root_nodes = Vec::with_capacity(roots.len());
    for (origin, children) in roots {
        let mut child_nodes = Vec::with_capacity(children.len());
        for (child_origin, mut leaves) in children {
            leaves.sort_by_key(|leaf| leaf.origin);
            child_nodes.push(Internal4Node {
                origin: child_origin, leaves, tiles: Vec::new(),
            });
        }
        child_nodes.sort_by_key(|node| node.origin);
        root_nodes.push(Internal5Node {
            origin, children: child_nodes, tiles: Vec::new(),
        });
    }
    root_nodes.sort_by_key(|node| node.origin);

    GridTree {
        roots: root_nodes,
        tiles: Vec::new(),
        active_voxels,
        bbox,
        background: [0.0; 3],
        transform: None,
    }
}

impl GridTree {
    fn add_tile(&mut self, pos: [i32; 3], span: i32, value: [f32; 3]) {
        self.active_voxels += (span as u64).pow(3);
        let (lo, hi) = self.bbox.get_or_insert((pos, pos));
        for a in 0..3 {
            lo[a] = lo[a].min(pos[a]);
            hi[a] = hi[a].max(pos[a] + (span - 1));
        }
        if span == INTERNAL5_SPAN {
            self.tiles.push((pos, value));
            return;
        }
        let root = pos.map(|i| align_down(i, INTERNAL5_SPAN));
        let index = self.roots.binary_search_by_key(&root, |node| node.origin).unwrap_or_else(|i| {
            self.roots.insert(i, Internal5Node { origin: root, children: Vec::new(), tiles: Vec::new() });
            i
        });
        let node = &mut self.roots[index];
        if span == INTERNAL4_SPAN {
            node.tiles.push((pos, value));
            return;
        }
        let child = pos.map(|i| align_down(i, INTERNAL4_SPAN));
        let index = node.children.binary_search_by_key(&child, |node| node.origin).unwrap_or_else(|i| {
            node.children.insert(i, Internal4Node { origin: child, leaves: Vec::new(), tiles: Vec::new() });
            i
        });
        node.children[index].tiles.push((pos, value));
    }
}

/// Builds one leaf, transposing gas-brick order (`x + 8*y + 64*z`) into
/// OpenVDB leaf order (`x*64 + 8*y + z`).
///
/// `resolution` clips the leaf: a brick is a full 8^3 block, but the grid only
/// owns `resolution` voxels per axis. Without the clip, every non-multiple-of-8
/// resolution (e.g. 100^3) exported its last brick row one voxel past the
/// domain, so density and velocity were written into cells that do not exist in
/// the simulation (and Blender re-sampled a slightly larger domain).
fn build_leaf(
    field: Field<'_>,
    brick: &GasBrickData,
    origin: [i32; 3],
    resolution: [u32; 3],
) -> FluidResult<LeafNodeData> {
    let mut mask = [0u64; LEAF_MASK_WORDS];
    let mut values = Vec::new();

    for offset in 0..LEAF_VOXELS {
        let x = offset >> 6;
        let y = (offset >> 3) & 0x7;
        let z = offset & 0x7;
        let cell = [
            origin[0] + i32::try_from(x).unwrap_or(0),
            origin[1] + i32::try_from(y).unwrap_or(0),
            origin[2] + i32::try_from(z).unwrap_or(0),
        ];
        if cell[0] >= resolution_i32(resolution[0])
            || cell[1] >= resolution_i32(resolution[1])
            || cell[2] >= resolution_i32(resolution[2])
        {
            continue;
        }
        let gas_index = x + (y << 3) + (z << 6);
        let value = field.read(brick, gas_index);
        if !field.is_active(value) {
            continue;
        }
        mask[offset >> 6] |= 1u64 << (offset & 63);
        values.push(value[0]);
        if field.kind() == GridKind::Vec3 {
            values.push(value[1]);
            values.push(value[2]);
        }
    }

    Ok(LeafNodeData {
        origin,
        mask,
        values,
    })
}

/// Rounds an index coordinate down to a multiple of `span` (non-negative input).
fn align_down(value: i32, span: i32) -> i32 {
    value - value.rem_euclid(span)
}

/// Writes the per-grid MetaMap (alphabetically ordered, as OpenVDB does).
fn write_grid_metadata(
    writer: &mut ByteWriter,
    frame: &GasVolumeFrame,
    field: Field<'_>,
    tree:&GridTree,
    options:VdbOptions,
) {
    let mut entries:Vec<(&str,MetaValue<'_>)>=Vec::with_capacity(9);
    entries.push(("class", MetaValue::Str(field.grid_class())));
    entries.push((
        "file_base_resolution",
        MetaValue::Vec3i([
            resolution_i32(frame.resolution[0]),
            resolution_i32(frame.resolution[1]),
            resolution_i32(frame.resolution[2]),
        ]),
    ));
    if let Some((minimum, maximum)) = tree.bbox {
        entries.push(("file_bbox_max", MetaValue::Vec3i(maximum)));
        entries.push(("file_bbox_min", MetaValue::Vec3i(minimum)));
    }
    entries.push(("file_compression",MetaValue::Str(match options.compression{
        VdbCompression::None=>"active values",VdbCompression::Zip=>"zip + active values",VdbCompression::Blosc=>"blosc + active values",
    })));
    entries.push((
        "file_voxel_count",
        MetaValue::I64(i64::try_from(tree.active_voxels).unwrap_or(i64::MAX)),
    ));
    entries.push(("file_voxel_size", MetaValue::F32(frame.voxel_size)));
    entries.push(("is_saved_as_half_float",MetaValue::Bool(options.half)));
    entries.push(("name", MetaValue::Str(field.name())));

    write_meta_map(writer, &entries);
}

/// A metadata value in the wire format of `openvdb::Metadata`.
#[derive(Debug, Clone, Copy)]
enum MetaValue<'a> {
    Str(&'a str),
    Bool(bool),
    I64(i64),
    F32(f32),
    Vec3i([i32; 3]),
}

/// Writes a MetaMap: `u32` count, then `name`, `type`, `u32` byte size, value.
fn write_meta_map(writer: &mut ByteWriter, entries: &[(&str, MetaValue<'_>)]) {
    writer.u32(u32::try_from(entries.len()).unwrap_or(u32::MAX));
    for &(name, value) in entries {
        writer.name(name);
        match value {
            MetaValue::Str(text) => {
                writer.name("string");
                writer.u32(u32::try_from(text.len()).unwrap_or(u32::MAX));
                writer.raw(text.as_bytes());
            }
            MetaValue::Bool(flag) => {
                writer.name("bool");
                writer.u32(1);
                writer.u8(u8::from(flag));
            }
            MetaValue::I64(number) => {
                writer.name("int64");
                writer.u32(8);
                writer.i64(number);
            }
            MetaValue::F32(number) => {
                writer.name("float");
                writer.u32(4);
                writer.f32(number);
            }
            MetaValue::Vec3i(vector) => {
                writer.name("vec3i");
                writer.u32(12);
                writer.i32(vector[0]);
                writer.i32(vector[1]);
                writer.i32(vector[2]);
            }
        }
    }
}

/// Writes an OpenVDB `UniformScaleTranslateMap` (index -> world).
///
/// [`GasVolumeFrame::voxel_center`] places voxel `i` at
/// `domain_min + (i + 0.5) * voxel_size`, so the map translation is
/// `domain_min + 0.5 * voxel_size` and its scale is the voxel size.
fn write_transform(writer: &mut ByteWriter, frame: &GasVolumeFrame) {
    writer.name("UniformScaleTranslateMap");

    let scale = f64::from(frame.voxel_size);
    let inverse = 1.0 / scale;
    let inverse_squared = inverse * inverse;
    let inverse_twice = inverse / 2.0;
    let translation = [
        f64::from(frame.domain_min[0]) + 0.5 * scale,
        f64::from(frame.domain_min[1]) + 0.5 * scale,
        f64::from(frame.domain_min[2]) + 0.5 * scale,
    ];

    // ScaleTranslateMap::write order: translation, scale, voxel size,
    // inverse scale, inverse scale squared, inverse twice scale.
    let vectors = [
        (translation[0], translation[1], translation[2]),
        (scale, scale, scale),
        (scale.abs(), scale.abs(), scale.abs()),
        (inverse, inverse, inverse),
        (inverse_squared, inverse_squared, inverse_squared),
        (inverse_twice, inverse_twice, inverse_twice),
    ];
    for (x, y, z) in vectors {
        writer.f64(x);
        writer.f64(y);
        writer.f64(z);
    }
}

/// Writes the tree topology (`Tree::writeTopology` + `RootNode::writeTopology`).
fn write_tree_topology(writer:&mut ByteWriter,kind:GridKind,tree:&GridTree,options:VdbOptions)->FluidResult<()> {
    // OpenVDB emits a zero-length compression header for empty full-width
    // buffers, including integer grids even when the descriptor says HalfFloat.
    let zero_chunk=options.compression.bits()!=0 && !kind.writes_half_values(options);
    writer.i32(1); // TreeBase: number of buffers (always 1)
    kind.write_background(writer, tree.background);
    writer.u32(u32::try_from(tree.tiles.len()).unwrap_or(u32::MAX));
    writer.u32(u32::try_from(tree.roots.len()).unwrap_or(u32::MAX));
    for &(pos, value) in &tree.tiles {
        write_coord(writer, pos);
        kind.write_background(writer, value);
        writer.u8(1);
    }
    for root in &tree.roots {
        write_coord(writer, root.origin);
        write_internal5_topology(writer,root,kind,zero_chunk)?;
    }
    Ok(())
}

/// Writes one `InternalNode<5>` topology followed by its `InternalNode<4>` children.
fn write_internal5_topology(writer:&mut ByteWriter,node:&Internal5Node,kind:GridKind,zero_chunk:bool)->FluidResult<()> {
    let mut child_mask = vec![0u64; INTERNAL5_MASK_WORDS];
    for child in &node.children {
        let local = local_slot(
            node.origin,
            child.origin,
            INTERNAL4_SPAN,
            1 << INTERNAL5_LOG2_DIM,
        )?;
        let offset =
            usize::try_from((local[0] << 10) | (local[1] << 5) | local[2]).unwrap_or(usize::MAX);
        child_mask[offset >> 6] |= 1u64 << (offset & 63);
    }

    write_mask(writer, &child_mask);
    write_tile_mask(writer, &node.tiles, node.origin, INTERNAL4_SPAN, INTERNAL5_LOG2_DIM, kind, zero_chunk)?;
    for child in &node.children {
        write_internal4_topology(writer,child,kind,zero_chunk)?;
    }
    Ok(())
}

/// Writes one `InternalNode<4>` topology followed by its leaf children.
fn write_internal4_topology(writer:&mut ByteWriter,node:&Internal4Node,kind:GridKind,zero_chunk:bool)->FluidResult<()> {
    let mut child_mask = vec![0u64; INTERNAL4_MASK_WORDS];
    for leaf in &node.leaves {
        let local = local_slot(node.origin, leaf.origin, LEAF_DIM, 1 << INTERNAL4_LOG2_DIM)?;
        let offset =
            usize::try_from((local[0] << 8) | (local[1] << 4) | local[2]).unwrap_or(usize::MAX);
        child_mask[offset >> 6] |= 1u64 << (offset & 63);
    }

    write_mask(writer, &child_mask);
    write_tile_mask(writer, &node.tiles, node.origin, LEAF_DIM, INTERNAL4_LOG2_DIM, kind, zero_chunk)?;
    for leaf in &node.leaves {
        write_mask(writer, &leaf.mask);
    }
    Ok(())
}

fn write_tile_mask(
    writer: &mut ByteWriter, tiles: &[TileSample], origin: [i32; 3], span: i32, bits: u32, kind: GridKind, zero_chunk: bool,
) -> FluidResult<()> {
    let words = (1usize << (3 * bits)) / 64;
    if tiles.is_empty() {
        writer.zero(words * 8);
    } else {
        let mut mask = vec![0u64; words];
        for &(pos, _) in tiles {
            let [x, y, z] = local_slot(origin, pos, span, 1 << bits)?;
            let index = ((x << (2 * bits)) | (y << bits) | z) as usize;
            mask[index / 64] |= 1u64 << (index % 64);
        }
        write_mask(writer, &mask);
    }
    writer.u8(0); // All inactive tiles have the background value.
    if zero_chunk && tiles.is_empty() { writer.i64(0); }
    // Indexed grids use uncompressed topology; fluid topology has no tiles.
    for &(_, value) in tiles { kind.write_background(writer, value); }
    Ok(())
}

/// Writes all node buffers: `RootNode::writeBuffers` -> leaves -> node buffers.
fn write_tree_buffers(writer:&mut ByteWriter,kind:GridKind,tree:&GridTree,options:VdbOptions,encoder:&mut ValueEncoder) {
    for root in &tree.roots {
        for internal in &root.children {
            for leaf in &internal.leaves {
                write_mask(writer, &leaf.mask);
                if kind == GridKind::Bool {
                    // Bool uses two bit masks with the leaf origin between them.
                    write_coord(writer, leaf.origin);
                    for row in leaf.values.chunks_exact(64) {
                        let bits = row.iter().enumerate().fold(0u64, |bits, (i, &value)| {
                            bits | (u64::from(value != 0.0) << i)
                        });
                        writer.u64(bits);
                    }
                } else {
                    // Dense leaf buffers preserve non-background inactive values.
                    let dense = leaf.values.len() != leaf.active_count() as usize * kind.components();
                    writer.u8(if dense { 6 } else { 0 });
                    encoder.write(writer,&leaf.values,kind,options);
                }
            }
        }
    }
}

#[derive(Default)]
struct ValueEncoder {raw:Vec<u8>,packed:Vec<u8>}
impl ValueEncoder {
    fn write(&mut self,w:&mut ByteWriter,values:&[f32],kind:GridKind,options:VdbOptions) {
        let half=kind.writes_half_values(options);
        if values.is_empty(){
            if options.compression.bits()!=0 && !half {w.i64(0);}
            return;
        }
        if matches!(options.compression,VdbCompression::None) {
            if half {
                for &x in values {w.raw(&half::f16::from_f32(x).to_bits().to_le_bytes());}
            }else{
                for &x in values {w.f32(x);}
            }
            return;
        }
        let raw=&mut self.raw;
        raw.clear();
        if half {
            for &x in values {raw.extend_from_slice(&half::f16::from_f32(x).to_bits().to_le_bytes());}
        }else{
            for &x in values {raw.extend_from_slice(&x.to_bits().to_le_bytes());}
        }
        let packed=&mut self.packed;
        let size=match options.compression {
            VdbCompression::None=>unreachable!(),
            VdbCompression::Zip=>{
                packed.resize(zlib_rs::compress_bound(raw.len()),0);
                let cfg=zlib_rs::DeflateConfig{level:3,..Default::default()};
                let (out,result)=zlib_rs::compress_slice(packed,raw,cfg);
                (result==zlib_rs::ReturnCode::Ok).then_some(out.len())
            }
            VdbCompression::Blosc=>{
                if raw.len()<32 {None}else{
                    packed.resize(24+lz4_flex::block::get_maximum_output_size(raw.len()),0);
                    lz4_flex::block::compress_into(raw,&mut packed[24..]).ok().map(|n|{
                        // Blosc 1: one LZ4 block without shuffling or stream splits.
                        packed[..4].copy_from_slice(&[2,1,0x30,1]);
                        for (i,x) in [raw.len(),raw.len(),24+n,20,n].into_iter().enumerate() {
                            packed[4+i*4..8+i*4].copy_from_slice(&(x as u32).to_le_bytes());
                        }
                        24+n
                    })
                }
            }
        };
        if let Some(n)=size.filter(|&n|n<raw.len()) {
            w.i64(n as i64);
            w.raw(&packed[..n]);
        }else{
            w.i64(-(raw.len() as i64));
            w.raw(raw);
        }
    }
}

/// Computes and validates the child slot of `child` inside `parent`.
fn local_slot(
    parent: [i32; 3],
    child: [i32; 3],
    child_span: i32,
    limit: i32,
) -> FluidResult<[i32; 3]> {
    let mut slot = [0i32; 3];
    for axis in 0..3 {
        let delta = child[axis] - parent[axis];
        if delta < 0 || delta % child_span != 0 {
            return Err(FluidError::InvalidState(format!(
                "vdb export child origin {child:?} is not aligned inside parent {parent:?}"
            )));
        }
        let index = delta / child_span;
        if index >= limit {
            return Err(FluidError::InvalidState(format!(
                "vdb export child origin {child:?} exceeds parent {parent:?}"
            )));
        }
        slot[axis] = index;
    }
    Ok(slot)
}

/// Writes 64-bit mask words in little-endian order.
fn write_mask(writer: &mut ByteWriter, mask: &[u64]) {
    for &word in mask {
        writer.u64(word);
    }
}

/// Writes a signed index coordinate (`openvdb::Coord`, three `i32`).
fn write_coord(writer: &mut ByteWriter, coord: [i32; 3]) {
    writer.i32(coord[0]);
    writer.i32(coord[1]);
    writer.i32(coord[2]);
}

/// Converts a validated grid resolution to `i32`.
fn resolution_i32(value: u32) -> i32 {
    i32::try_from(value).unwrap_or(i32::MAX)
}

/// Converts a byte position to the `i64` stored in grid descriptors.
fn position_i64(position: usize) -> i64 {
    i64::try_from(position).unwrap_or(i64::MAX)
}

/// Conservative output size estimate, used only to avoid reallocations.
fn estimate_size(include_velocity: bool, trees: &[GridTree]) -> usize {
    let grids = trees.len();
    let leaves: usize = trees
        .iter()
        .map(|tree| {
            tree.roots
                .iter()
                .map(|root| {
                    root.children
                        .iter()
                        .map(|node| node.leaves.len())
                        .sum::<usize>()
                })
                .sum::<usize>()
        })
        .sum();
    let components: usize = if include_velocity { 4 } else { 3 };
    1024 + grids * 512 + leaves * (128 + LEAF_VOXELS * 4 * components)
}

/// Builds the 36-character ASCII UUID stored in the file header.
///
/// OpenVDB uses a random UUID; a content-derived hash keeps exports
/// reproducible while still giving every distinct frame its own identifier.
///
/// `include_velocity` is part of the hash: a 3-grid file and a 4-grid file with
/// otherwise identical voxels are different files, and sharing one UUID made
/// downstream caches (and VDB re-imports keyed by header id) treat them as the
/// same asset.
fn uuid_bytes(frame: &GasVolumeFrame, include_velocity: bool) -> String {
    let mut hash = ContentHash::new();
    hash.push_u32(frame.frame);
    hash.push_u32(u32::from(include_velocity));
    for &value in &frame.resolution {
        hash.push_u32(value);
    }
    for &value in &frame.domain_min {
        hash.push_u32(value.to_bits());
    }
    hash.push_u32(frame.voxel_size.to_bits());
    hash.push_u32(u32::try_from(frame.active_bricks.len()).unwrap_or(u32::MAX));
    for brick in &frame.active_bricks {
        for &value in &brick.brick_coord {
            hash.push_u32(value);
        }
        for &value in &brick.density {
            hash.push_u32(value.to_bits());
        }
        for &value in &brick.temperature {
            hash.push_u32(value.to_bits());
        }
        for &value in &brick.flame {
            hash.push_u32(value.to_bits());
        }
        for velocity in &brick.velocity {
            for &value in velocity {
                hash.push_u32(value.to_bits());
            }
        }
    }

    let (high, low) = hash.finish();
    format!(
        "{:08X}-{:04X}-{:04X}-{:04X}-{:012X}",
        high >> 32,
        (high >> 16) & 0xFFFF,
        high & 0xFFFF,
        low >> 48,
        low & 0x0000_FFFF_FFFF_FFFF
    )
}

/// Small deterministic 128-bit content hash (two independent FNV-1a lanes).
struct ContentHash {
    first: u64,
    second: u64,
}

impl ContentHash {
    /// FNV-1a offset basis for both lanes.
    fn new() -> Self {
        Self {
            first: 0xcbf2_9ce4_8422_2325,
            second: 0x8422_2325_cbf2_9ce4,
        }
    }

    /// Mixes four little-endian bytes into both lanes.
    fn push_u32(&mut self, value: u32) {
        for byte in value.to_le_bytes() {
            self.first = (self.first ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
            self.second = (self.second ^ u64::from(byte)).wrapping_mul(0x9e37_79b1_85eb_ca87);
        }
    }

    /// Returns the two hash lanes.
    fn finish(self) -> (u64, u64) {
        (self.first, self.second)
    }
}

/// Little-endian byte sink for the OpenVDB wire format.
struct ByteWriter {
    bytes: Vec<u8>,
}

impl ByteWriter {
    /// Creates an empty writer with the given capacity hint.
    fn with_capacity(capacity: usize) -> Self {
        Self {
            bytes: Vec::with_capacity(capacity),
        }
    }

    /// Current length in bytes (also the file position).
    fn len(&self) -> usize {
        self.bytes.len()
    }

    /// Appends one byte.
    fn u8(&mut self, value: u8) {
        self.bytes.push(value);
    }

    /// Appends a little-endian `u32`.
    fn u32(&mut self, value: u32) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    /// Appends a little-endian `i32`.
    fn i32(&mut self, value: i32) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    /// Appends a little-endian `u64`.
    fn u64(&mut self, value: u64) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    /// Appends a little-endian `i64`.
    fn i64(&mut self, value: i64) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    /// Appends a little-endian `f32`.
    fn f32(&mut self, value: f32) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    /// Appends a little-endian `f64`.
    fn f64(&mut self, value: f64) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    /// Appends raw bytes.
    fn raw(&mut self, data: &[u8]) {
        self.bytes.extend_from_slice(data);
    }

    /// Appends `count` zero bytes.
    fn zero(&mut self, count: usize) {
        self.bytes.resize(self.bytes.len() + count, 0);
    }

    /// Appends an OpenVDB string (`u32` length followed by raw bytes).
    fn name(&mut self, text: &str) {
        self.u32(u32::try_from(text.len()).unwrap_or(u32::MAX));
        self.raw(text.as_bytes());
    }

    /// Overwrites a previously written little-endian `i64` at `position`.
    fn patch_i64(&mut self, position: usize, value: i64) {
        let encoded = value.to_le_bytes();
        if let Some(target) = self.bytes.get_mut(position..position + encoded.len()) {
            target.copy_from_slice(&encoded);
        }
    }

    /// Consumes the writer and returns the bytes.
    fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::collections::BTreeMap;
    use std::path::PathBuf;

    /// Creates a brick with zero density/flame/velocity and the given temperature.
    fn brick(coord: [u32; 3], temperature: f32) -> GasBrickData {
        GasBrickData {
            brick_coord: coord,
            density: vec![0.0; LEAF_VOXELS],
            temperature: vec![temperature; LEAF_VOXELS],
            flame: vec![0.0; LEAF_VOXELS],
            velocity: vec![[0.0; 3]; LEAF_VOXELS],
        }
    }

    /// Builds a frame from bricks.
    fn frame(resolution: [u32; 3], bricks: Vec<GasBrickData>) -> GasVolumeFrame {
        GasVolumeFrame {
            frame: 12,
            resolution,
            domain_min: [-1.0, -1.0, 0.0],
            voxel_size: 0.25,
            active_bricks: bricks,
            total_density: 0.0,
            max_temp_k: 0.0,
            step_ms: 0.0,
        }
    }

    /// Byte-level reader for the subset of the format this writer emits.
    struct Reader<'a> {
        data: &'a [u8],
        position: usize,
    }

    impl<'a> Reader<'a> {
        fn new(data: &'a [u8]) -> Self {
            Self { data, position: 0 }
        }

        fn take(&mut self, count: usize) -> &'a [u8] {
            let end = self.position.checked_add(count).expect("offset overflow");
            assert!(end <= self.data.len(), "unexpected end of VDB stream");
            let slice = &self.data[self.position..end];
            self.position = end;
            slice
        }

        fn u8(&mut self) -> u8 {
            self.take(1)[0]
        }

        fn u32(&mut self) -> u32 {
            let mut bytes = [0u8; 4];
            bytes.copy_from_slice(self.take(4));
            u32::from_le_bytes(bytes)
        }

        fn i32(&mut self) -> i32 {
            let mut bytes = [0u8; 4];
            bytes.copy_from_slice(self.take(4));
            i32::from_le_bytes(bytes)
        }

        fn u64(&mut self) -> u64 {
            let mut word = [0u8; 8];
            word.copy_from_slice(self.take(8));
            u64::from_le_bytes(word)
        }

        fn i64(&mut self) -> i64 {
            let mut bytes = [0u8; 8];
            bytes.copy_from_slice(self.take(8));
            i64::from_le_bytes(bytes)
        }

        fn f32(&mut self) -> f32 {
            let mut bytes = [0u8; 4];
            bytes.copy_from_slice(self.take(4));
            f32::from_le_bytes(bytes)
        }

        fn f64(&mut self) -> f64 {
            let mut bytes = [0u8; 8];
            bytes.copy_from_slice(self.take(8));
            f64::from_le_bytes(bytes)
        }

        fn name(&mut self) -> String {
            let length = self.u32() as usize;
            let bytes = self.take(length);
            String::from_utf8(bytes.to_vec()).expect("names are UTF-8")
        }

        fn coord(&mut self) -> [i32; 3] {
            [self.i32(), self.i32(), self.i32()]
        }

        fn mask(&mut self, words: usize) -> Vec<u64> {
            (0..words).map(|_| self.u64()).collect()
        }
    }

    /// Parsed grid used by the tests.
    #[derive(Debug, Default)]
    struct ParsedGrid {
        name: String,
        type_name: String,
        class: String,
        compression: u32,
        metadata: BTreeMap<String, String>,
        translation: [f64; 3],
        scale: [f64; 3],
        voxels: BTreeMap<[i32; 3], [f32; 3]>,
        leaf_count: usize,
    }

    /// Fully parses a writer-produced VDB file.
    fn parse_file(bytes: &[u8]) -> Vec<ParsedGrid> {
        let mut reader = Reader::new(bytes);
        let mut magic = [0u8; 8];
        magic.copy_from_slice(reader.take(8));
        assert_eq!(u64::from_le_bytes(magic), VDB_MAGIC);
        assert_eq!(reader.u32(), VDB_FILE_VERSION);
        assert_eq!(reader.u32(), VDB_LIBRARY_MAJOR_VERSION);
        assert_eq!(reader.u32(), VDB_LIBRARY_MINOR_VERSION);
        assert_eq!(reader.u8(), VDB_HAS_GRID_OFFSETS);

        let uuid = reader.take(36);
        assert_eq!(uuid.len(), 36);
        assert!(uuid.iter().all(|byte| byte.is_ascii_graphic()));
        assert_eq!(uuid[8], b'-');
        assert_eq!(uuid[13], b'-');
        assert_eq!(uuid[18], b'-');
        assert_eq!(uuid[23], b'-');

        let file_meta_count = reader.u32();
        for _ in 0..file_meta_count {
            let _ = reader.name();
            let _ = reader.name();
            let size = reader.u32() as usize;
            let _ = reader.take(size);
        }

        let grid_count = reader.i32();
        assert!(grid_count > 0);
        let mut descriptors = Vec::with_capacity(grid_count as usize);
        for _ in 0..grid_count {
            let name = reader.name();
            let type_name = reader.name();
            let _instance = reader.name();
            let grid_position = reader.i64();
            let block_position = reader.i64();
            let end_position = reader.i64();
            descriptors.push((name, type_name, grid_position, block_position, end_position));
            // The next descriptor starts after this grid's body.
            reader.position = end_position as usize;
        }

        let mut grids = Vec::with_capacity(descriptors.len());
        for (name, type_name, grid_position, block_position, end_position) in descriptors {
            let mut body = Reader::new(bytes);
            body.position = grid_position as usize;
            let compression = body.u32();

            let mut metadata = BTreeMap::new();
            let count = body.u32();
            for _ in 0..count {
                let key = body.name();
                let type_tag = body.name();
                let size = body.u32() as usize;
                let raw = body.take(size);
                let value = match type_tag.as_str() {
                    "string" => String::from_utf8(raw.to_vec()).expect("UTF-8 metadata"),
                    "vec3i" => {
                        let mut values = [0i32; 3];
                        for (index, slot) in values.iter_mut().enumerate() {
                            let mut component = [0u8; 4];
                            component.copy_from_slice(&raw[index * 4..index * 4 + 4]);
                            *slot = i32::from_le_bytes(component);
                        }
                        format!("{},{},{}", values[0], values[1], values[2])
                    }
                    "float" => {
                        let mut component = [0u8; 4];
                        component.copy_from_slice(raw);
                        f32::from_le_bytes(component).to_string()
                    }
                    "int64" => {
                        let mut component = [0u8; 8];
                        component.copy_from_slice(raw);
                        i64::from_le_bytes(component).to_string()
                    }
                    "bool" => (raw[0] != 0).to_string(),
                    other => format!("<{other}>"),
                };
                metadata.insert(key, value);
            }

            let map_name = body.name();
            assert_eq!(map_name, "UniformScaleTranslateMap");
            let mut vectors = [[0f64; 3]; 6];
            for vector in &mut vectors {
                for component in vector {
                    *component = body.f64();
                }
            }
            let stride = if type_name.contains("vec3") { 3 } else { 1 };

            let mut topology = Reader::new(bytes);
            topology.position = body.position;
            assert_eq!(topology.i32(), 1); // buffer count
            for _ in 0..stride {
                assert_eq!(topology.f32(), 0.0); // background
            }
            assert_eq!(topology.u32(), 0); // root tiles
            let root_children = topology.u32() as usize;

            let mut leaves: Vec<([i32; 3], Vec<u64>)> = Vec::new();
            for _ in 0..root_children {
                let origin = topology.coord();
                assert_eq!(origin[0] % INTERNAL5_SPAN, 0);
                let child_mask = topology.mask(INTERNAL5_MASK_WORDS);
                let value_mask = topology.mask(INTERNAL5_MASK_WORDS);
                assert!(value_mask.iter().all(|&word| word == 0));
                assert_eq!(topology.u8(), 0); // mask metadata
                for (index, word) in child_mask.iter().enumerate() {
                    for bit in 0..64 {
                        if word & (1u64 << bit) == 0 {
                            continue;
                        }
                        let offset = index * 64 + bit;
                        let local = [
                            (offset >> 10) as i32,
                            ((offset >> 5) & 31) as i32,
                            (offset & 31) as i32,
                        ];
                        let internal4_origin = [
                            origin[0] + local[0] * INTERNAL4_SPAN,
                            origin[1] + local[1] * INTERNAL4_SPAN,
                            origin[2] + local[2] * INTERNAL4_SPAN,
                        ];
                        let child_mask = topology.mask(INTERNAL4_MASK_WORDS);
                        let value_mask = topology.mask(INTERNAL4_MASK_WORDS);
                        assert!(value_mask.iter().all(|&word| word == 0));
                        assert_eq!(topology.u8(), 0);
                        for (index, word) in child_mask.iter().enumerate() {
                            for bit in 0..64 {
                                if word & (1u64 << bit) == 0 {
                                    continue;
                                }
                                let offset = index * 64 + bit;
                                let local = [
                                    (offset >> 8) as i32,
                                    ((offset >> 4) & 15) as i32,
                                    (offset & 15) as i32,
                                ];
                                let leaf_origin = [
                                    internal4_origin[0] + local[0] * LEAF_DIM,
                                    internal4_origin[1] + local[1] * LEAF_DIM,
                                    internal4_origin[2] + local[2] * LEAF_DIM,
                                ];
                                let mask = topology.mask(LEAF_MASK_WORDS);
                                leaves.push((leaf_origin, mask));
                            }
                        }
                    }
                }
            }
            assert_eq!(topology.position, block_position as usize);

            let mut buffers = Reader::new(bytes);
            buffers.position = block_position as usize;
            let mut voxels = BTreeMap::new();
            for (origin, topology_mask) in &leaves {
                let buffer_mask = buffers.mask(LEAF_MASK_WORDS);
                assert_eq!(&buffer_mask, topology_mask);
                assert_eq!(buffers.u8(), 0);
                for (index, word) in buffer_mask.iter().enumerate() {
                    for bit in 0..64 {
                        if word & (1u64 << bit) == 0 {
                            continue;
                        }
                        let offset = index * 64 + bit;
                        let x = (offset >> 6) as i32;
                        let y = ((offset >> 3) & 7) as i32;
                        let z = (offset & 7) as i32;
                        let mut value = [0f32; 3];
                        for component in value.iter_mut().take(stride) {
                            *component = buffers.f32();
                        }
                        voxels.insert([origin[0] + x, origin[1] + y, origin[2] + z], value);
                    }
                }
            }
            assert_eq!(buffers.position, end_position as usize);

            grids.push(ParsedGrid {
                name,
                type_name,
                class: metadata.get("class").cloned().unwrap_or_default(),
                compression,
                metadata,
                translation: vectors[0],
                scale: vectors[1],
                voxels,
                leaf_count: leaves.len(),
            });
        }
        grids
    }

    #[test]
    fn header_matches_openvdb_224() {
        let bytes = write_vdb_bytes(&frame([16, 16, 16], vec![brick([0, 0, 0], 0.0)]), false)
            .expect("write");
        assert_eq!(&bytes[0..8], b" BDV\0\0\0\0");
        assert_eq!(u32::from_le_bytes(bytes[8..12].try_into().unwrap()), 224);
        assert_eq!(u32::from_le_bytes(bytes[12..16].try_into().unwrap()), 11);
        assert_eq!(u32::from_le_bytes(bytes[16..20].try_into().unwrap()), 0);
        assert_eq!(bytes[20], 1);
        let uuid = &bytes[21..57];
        assert_eq!(uuid.len(), 36);
        assert!(uuid.iter().all(u8::is_ascii));
        assert_eq!(uuid[8], b'-');
        assert_eq!(uuid[13], b'-');
        assert_eq!(uuid[18], b'-');
        assert_eq!(uuid[23], b'-');
        assert_eq!(u32::from_le_bytes(bytes[57..61].try_into().unwrap()), 0);
        assert_eq!(i32::from_le_bytes(bytes[61..65].try_into().unwrap()), 3);
    }

    #[test]
    fn writes_expected_grid_set() {
        let bytes = write_vdb_bytes(&frame([16, 16, 16], vec![brick([0, 0, 0], 0.0)]), false)
            .expect("write");
        let grids = parse_file(&bytes);
        let names: Vec<&str> = grids.iter().map(|grid| grid.name.as_str()).collect();
        assert_eq!(names, ["density", "temperature", "flame"]);
        for grid in &grids {
            assert_eq!(grid.type_name, "Tree_float_5_4_3");
            assert_eq!(grid.class, "fog volume");
            assert_eq!(grid.compression, COMPRESS_ACTIVE_MASK);
            assert_eq!(
                grid.metadata.get("name").map(String::as_str),
                Some(grid.name.as_str())
            );
            assert_eq!(
                grid.metadata.get("file_compression").map(String::as_str),
                Some("active values")
            );
            assert_eq!(
                grid.metadata
                    .get("is_saved_as_half_float")
                    .map(String::as_str),
                Some("false")
            );
        }

        let velocity = write_vdb_bytes(&frame([16, 16, 16], vec![brick([0, 0, 0], 0.0)]), true)
            .expect("write");
        let grids = parse_file(&velocity);
        assert_eq!(grids.len(), 4);
        assert_eq!(grids[3].name, "velocity");
        assert_eq!(grids[3].type_name, "Tree_vec3s_5_4_3");
        assert_eq!(grids[3].class, "unknown");
    }

    #[test]
    fn leaf_transposes_x_fastest_into_z_fastest() {
        let mut data = brick([0, 0, 0], 0.0);
        let gas_index = GasBrickData::voxel_index(1, 2, 3);
        data.density[gas_index] = 7.5;
        data.flame[gas_index] = 2.25;
        data.temperature[gas_index] = 1200.0;

        let bytes = write_vdb_bytes(&frame([8, 8, 8], vec![data]), true).expect("write");
        let grids = parse_file(&bytes);
        let density = &grids[0];
        assert_eq!(density.voxels.len(), 1);
        assert_eq!(density.voxels.get(&[1, 2, 3]).map(|v| v[0]), Some(7.5));
        assert_eq!(density.voxels.get(&[3, 2, 1]), None);
        assert_eq!(grids[1].voxels.get(&[1, 2, 3]).map(|v| v[0]), Some(1200.0));
        assert_eq!(grids[2].voxels.get(&[1, 2, 3]).map(|v| v[0]), Some(2.25));
    }

    #[test]
    fn bricks_map_to_global_coordinates() {
        let mut first = brick([0, 0, 0], 0.0);
        first.density[GasBrickData::voxel_index(7, 6, 5)] = 1.0;

        let mut second = brick([2, 1, 0], 0.0);
        second.density[GasBrickData::voxel_index(0, 1, 2)] = 2.0;

        let bytes =
            write_vdb_bytes(&frame([24, 16, 8], vec![first, second]), false).expect("write");
        let grids = parse_file(&bytes);
        let density = &grids[0];
        assert_eq!(
            density.voxels.get(&[7, 6, 5]).map(|value| value[0]),
            Some(1.0)
        );
        assert_eq!(
            density.voxels.get(&[16, 9, 2]).map(|value| value[0]),
            Some(2.0)
        );
        assert_eq!(density.leaf_count, 2);
        assert_eq!(
            density.metadata.get("file_voxel_count").map(String::as_str),
            Some("2")
        );
        assert_eq!(
            density.metadata.get("file_bbox_min").map(String::as_str),
            Some("7,6,2")
        );
        assert_eq!(
            density.metadata.get("file_bbox_max").map(String::as_str),
            Some("16,9,5")
        );
    }

    #[test]
    fn multiple_internal4_nodes_are_grouped_and_written() {
        let mut first = brick([0, 0, 0], 0.0);
        first.density[GasBrickData::voxel_index(0, 0, 0)] = 1.0;

        let mut second = brick([20, 10, 5], 0.0);
        second.density[GasBrickData::voxel_index(7, 7, 7)] = 2.0;

        // Brick 0 stays in InternalNode<4> at (0,0,0); brick 20 starts at
        // index 160 and therefore lands in a second InternalNode<4> at x=128.
        let bytes =
            write_vdb_bytes(&frame([200, 100, 60], vec![first, second]), false).expect("write");
        let grids = parse_file(&bytes);
        let density = &grids[0];
        assert_eq!(density.leaf_count, 2);
        assert_eq!(
            density.voxels.get(&[0, 0, 0]).map(|value| value[0]),
            Some(1.0)
        );
        assert_eq!(
            density.voxels.get(&[167, 87, 47]).map(|value| value[0]),
            Some(2.0)
        );
        assert_eq!(
            density.metadata.get("file_bbox_max").map(String::as_str),
            Some("167,87,47")
        );
    }

    #[test]
    fn velocity_round_trips_all_components() {
        let mut data = brick([1, 0, 0], 0.0);
        let index = GasBrickData::voxel_index(4, 5, 6);
        data.velocity[index] = [-1.5, 0.25, 12.0];
        data.density[index] = 0.5;

        let bytes = write_vdb_bytes(&frame([16, 8, 8], vec![data]), true).expect("write");
        let grids = parse_file(&bytes);
        let velocity = &grids[3];
        assert_eq!(velocity.voxels.len(), 1);
        let value = velocity.voxels.get(&[12, 5, 6]).expect("velocity voxel");
        assert_eq!(value, &[-1.5, 0.25, 12.0]);
    }

    #[test]
    fn empty_frame_writes_valid_empty_grids() {
        let bytes = write_vdb_bytes(&frame([64, 64, 64], Vec::new()), true).expect("write");
        let grids = parse_file(&bytes);
        assert_eq!(grids.len(), 4);
        for grid in &grids {
            assert!(grid.voxels.is_empty());
            assert_eq!(grid.leaf_count, 0);
            assert!(!grid.metadata.contains_key("file_bbox_min"));
            assert_eq!(
                grid.metadata.get("file_voxel_count").map(String::as_str),
                Some("0")
            );
        }
    }

    #[test]
    fn transform_targets_voxel_centers() {
        let bytes = write_vdb_bytes(&frame([8, 8, 8], Vec::new()), false).expect("write");
        let grids = parse_file(&bytes);
        let grid = &grids[0];
        assert_eq!(grid.scale, [0.25, 0.25, 0.25]);
        assert_eq!(grid.translation, [-0.875, -0.875, 0.125]);
    }

    #[test]
    fn output_is_deterministic() {
        let mut data = brick([0, 0, 0], 300.0);
        data.density[0] = 1.0;
        let first = write_vdb_bytes(&frame([8, 8, 8], vec![data.clone()]), true).expect("write");
        let second = write_vdb_bytes(&frame([8, 8, 8], vec![data]), true).expect("write");
        assert_eq!(first, second);
    }

    #[test]
    fn non_finite_samples_become_background() {
        let mut data = brick([0, 0, 0], 0.0);
        data.density[0] = f32::NAN;
        data.density[1] = f32::INFINITY;
        data.density[2] = -3.0;
        let bytes = write_vdb_bytes(&frame([8, 8, 8], vec![data]), false).expect("write");
        let grids = parse_file(&bytes);
        assert_eq!(grids[0].voxels.get(&[0, 0, 0]).map(|value| value[0]), None);
        assert_eq!(grids[0].voxels.get(&[1, 0, 0]).map(|value| value[0]), None);
        assert_eq!(
            grids[0].voxels.get(&[2, 0, 0]).map(|value| value[0]),
            Some(-3.0)
        );
    }

    #[test]
    fn rejects_invalid_frames() {
        let mut zero_voxel = frame([8, 8, 8], Vec::new());
        zero_voxel.voxel_size = 0.0;
        assert!(matches!(
            write_vdb_bytes(&zero_voxel, false),
            Err(FluidError::InvalidConfig(_))
        ));

        let mut nan_voxel = frame([8, 8, 8], Vec::new());
        nan_voxel.voxel_size = f32::NAN;
        assert!(matches!(
            write_vdb_bytes(&nan_voxel, false),
            Err(FluidError::InvalidConfig(_))
        ));

        let mut zero_resolution = frame([8, 8, 8], Vec::new());
        zero_resolution.resolution[1] = 0;
        assert!(matches!(
            write_vdb_bytes(&zero_resolution, false),
            Err(FluidError::InvalidConfig(_))
        ));

        let mut bad_brick = brick([0, 0, 0], 0.0);
        bad_brick.density.pop();
        assert!(matches!(
            write_vdb_bytes(&frame([8, 8, 8], vec![bad_brick]), false),
            Err(FluidError::InvalidState(_))
        ));

        assert!(matches!(
            write_vdb_bytes(
                &frame(
                    [8, 8, 8],
                    vec![brick([0, 0, 0], 0.0), brick([0, 0, 0], 0.0)]
                ),
                false
            ),
            Err(FluidError::InvalidConfig(_))
        ));

        assert!(matches!(
            write_vdb_bytes(&frame([8, 8, 8], vec![brick([1, 0, 0], 0.0)]), false),
            Err(FluidError::InvalidConfig(_))
        ));
    }

    #[test]
    fn writes_to_disk_and_reports_size() {
        let directory = tempfile::tempdir().expect("tempdir");
        let path: PathBuf = directory.path().join("frame.vdb");
        let frame = frame([16, 16, 16], vec![brick([1, 1, 1], 0.0)]);
        let length = write_vdb_file(&path, &frame, true).expect("write file");
        let bytes = std::fs::read(&path).expect("read file");
        assert_eq!(length, bytes.len());
        assert_eq!(bytes, write_vdb_bytes(&frame, true).expect("write bytes"));
    }

    #[test]
    fn leaf_clips_voxels_past_the_resolution() {
        // 10 voxels along X is not a multiple of the 8-voxel brick: the last
        // brick owns global x = 8..15, but the grid ends at x = 9.
        let data = brick([1, 0, 0], 400.0);
        let bytes = write_vdb_bytes(&frame([10, 8, 8], vec![data]), true).expect("write");
        let grids = parse_file(&bytes);
        // Temperature is the active channel of this brick (400 K > 305 K).
        let temperature = &grids[1];
        assert!(
            temperature.voxels.keys().all(|cell| cell[0] < 10),
            "exported voxels past the domain resolution"
        );
        assert_eq!(temperature.voxels.len(), 2 * 8 * 8);
        assert!(temperature.voxels.contains_key(&[9, 7, 7]));
        assert!(!temperature.voxels.contains_key(&[10, 0, 0]));
    }

    #[test]
    fn uuid_separates_three_and_four_grid_files() {
        let frame = frame([16, 16, 16], vec![brick([0, 0, 0], 400.0)]);
        assert_ne!(uuid_bytes(&frame, false), uuid_bytes(&frame, true));
        assert_eq!(uuid_bytes(&frame, true), uuid_bytes(&frame, true));

        // The same voxels uploaded as a 3-grid and a 4-grid file must also get
        // distinct header ids, not just distinct payloads.
        let three = write_vdb_bytes(&frame, false).expect("write");
        let four = write_vdb_bytes(&frame, true).expect("write");
        assert_ne!(&three[21..57], &four[21..57]);
    }

    #[test]
    fn uuid_is_36_ascii_characters() {
        let frame = frame([8, 8, 8], vec![brick([0, 0, 0], 0.0)]);
        let uuid = uuid_bytes(&frame, true);
        assert_eq!(uuid.len(), 36);
        assert!(uuid.is_ascii());
        let groups: Vec<&str> = uuid.split('-').collect();
        assert_eq!(groups.len(), 5);
        assert_eq!(groups[0].len(), 8);
        assert_eq!(groups[1].len(), 4);
        assert_eq!(groups[2].len(), 4);
        assert_eq!(groups[3].len(), 4);
        assert_eq!(groups[4].len(), 12);
        assert!(
            uuid.chars()
                .all(|character| character.is_ascii_hexdigit() || character == '-')
        );
    }
}
