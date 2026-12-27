//! Dense reconstruction of the scalar and MAC grids used by Mantaflow caches.
use flate2::read::ZlibDecoder;
use std::{borrow::Cow, fs, io::{self, Read}, path::Path};

mod archive_edit;
mod points;
mod texture;
pub use archive_edit::{edit_named_grid, transform_archive};
pub use texture::{ScalarTexture, scalar_texture};
pub use points::{PointCache,PointPrecision,append_particles};

fn invalid(why: &str) -> io::Error { io::Error::new(io::ErrorKind::InvalidData, why) }

#[derive(Clone, Copy)]
struct Bytes<'a>(&'a [u8]);
impl<'a> Bytes<'a> {
    fn take(&mut self, n: usize) -> io::Result<&'a [u8]> {
        let (data, rest) = self.0.split_at_checked(n).ok_or_else(|| invalid("Truncated OpenVDB cache"))?;
        self.0 = rest;
        Ok(data)
    }
    fn u8(&mut self) -> io::Result<u8> { Ok(self.take(1)?[0]) }
    fn u16(&mut self) -> io::Result<u16> { Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap())) }
    fn u32(&mut self) -> io::Result<u32> { Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap())) }
    fn i64(&mut self) -> io::Result<i64> { Ok(i64::from_le_bytes(self.take(8)?.try_into().unwrap())) }
    fn text(&mut self) -> io::Result<&'a str> {
        let size = self.u32()? as usize;
        std::str::from_utf8(self.take(size)?).map_err(|_| invalid("Invalid OpenVDB name"))
    }
    fn metadata(&mut self) -> io::Result<()> {
        self.visit_metadata(|_, _, _| {})
    }
    fn visit_metadata(&mut self, mut visit: impl FnMut(&'a str, &'a str, &'a [u8])) -> io::Result<()> {
        for _ in 0..self.u32()? {
            let name = self.text()?;
            let kind = self.text()?;
            let size = self.u32()? as usize;
            visit(name, kind, self.take(size)?);
        }
        Ok(())
    }
    fn pos(&mut self) -> io::Result<[i32; 3]> { Ok([self.u32()? as i32, self.u32()? as i32, self.u32()? as i32]) }
    fn value<const N: usize>(&mut self, half: bool) -> io::Result<[f32; N]> {
        let mut value = [0.; N];
        for v in &mut value {
            *v = if half {
                half::f16::from_bits(u16::from_le_bytes(self.take(2)?.try_into().unwrap())).to_f32()
            } else { f32::from_bits(self.u32()?) };
        }
        Ok(value)
    }
}

#[derive(Clone, Copy)]
struct Descriptor<'a> {
    kind:&'a str,
    parent:&'a str,
    topology:Bytes<'a>,
    buffers:Bytes<'a>,
}

fn archive_grids(data:&[u8])->io::Result<(u32,Bytes<'_>)> {
    let mut r=Bytes(data);
    if r.i64()?!=0x5644_4220 || !matches!(r.u32()?,222..=225) {
        return Err(invalid("Unsupported OpenVDB cache version"));
    }
    r.take(8)?;
    if r.u8()?!=1 {return Err(invalid("OpenVDB cache has no grid offsets"));}
    r.take(36)?;
    r.metadata()?;
    Ok((r.u32()?,r))
}

pub struct Archive(Vec<u8>);
impl Archive {
    pub fn open(path: &Path) -> io::Result<Self> { Ok(Self(fs::read(path)?)) }

    pub fn scalar(&self, name: &str, dims: [usize; 3]) -> io::Result<Option<Vec<f32>>> {
        self.grid::<[f32; 1]>(name,dims,"Tree_float_5_4_3").map(|data|data.map(Vec::into_flattened))
    }

    pub fn vector(&self, name: &str, dims: [usize; 3]) -> io::Result<Option<Vec<[f32; 3]>>> {
        self.grid::<[f32; 3]>(name,dims,"Tree_vec3s_5_4_3")
    }

    pub fn flags(&self,name:&str,dims:[usize;3])->io::Result<Option<Vec<i32>>> {
        self.grid::<i32>(name,dims,"Tree_int32_5_4_3")
    }

    fn grid<T: TreeValue>(&self,name:&str,dims:[usize;3],expected:&str)->io::Result<Option<Vec<T>>> {
        let Some(d)=self.descriptor(name)?else{return Ok(None);};
        let half=d.kind.ends_with("_HalfFloat") && expected!="Tree_int32_5_4_3";
        let kind=d.kind.strip_suffix("_HalfFloat").unwrap_or(d.kind);
        if !d.parent.is_empty() || kind!=expected {
            return Err(invalid("Unsupported Mantaflow OpenVDB grid type"));
        }
        decode(d.topology,d.buffers,dims,half).map(Some)
    }

    /// The grid names, in file order.
    pub fn grid_names(&self) -> io::Result<Vec<String>> {
        Ok(grid_labels(&self.0)?.into_iter().map(|(label, _)| public_name(label).to_owned()).collect())
    }

    fn descriptor(&self,name:&str)->io::Result<Option<Descriptor<'_>>> {
        descriptor(&self.0, name)
    }
}

fn public_name(label: &str) -> &str {
    label.split('\u{1e}').next().unwrap_or_default()
}

fn read_descriptor<'a>(data: &'a [u8], r: &mut Bytes<'a>) -> io::Result<(&'a str, Descriptor<'a>)> {
    let label = r.text()?;
    let kind = r.text()?;
    let parent = r.text()?;
    let begin = usize::try_from(r.i64()?).map_err(|_| invalid("Invalid VDB grid offset"))?;
    let blocks = usize::try_from(r.i64()?).map_err(|_| invalid("Invalid VDB block offset"))?;
    let end = usize::try_from(r.i64()?).map_err(|_| invalid("Invalid VDB end offset"))?;
    // An instanced descriptor has local metadata and a transform but no
    // buffer offset. The entire body up to the next grid is its header.
    let blocks = if !parent.is_empty() && blocks == 0 { end } else { blocks };
    if begin < data.len() - r.0.len() || begin > blocks || blocks > end || end > data.len() {
        return Err(invalid("Invalid OpenVDB grid offsets"));
    }
    *r = Bytes(&data[end..]);
    Ok((label, Descriptor { kind, parent, topology: Bytes(&data[begin..blocks]), buffers: Bytes(&data[blocks..end]) }))
}

fn grid_labels(data: &[u8]) -> io::Result<Vec<(&str, &str)>> {
    let (count, mut r) = archive_grids(data)?;
    (0..count).map(|_| read_descriptor(data, &mut r).map(|(label, d)| (label, d.kind))).collect()
}

pub fn grid_names(data: &[u8]) -> io::Result<Vec<&str>> {
    Ok(grid_labels(data)?.into_iter().map(|(label, _)| public_name(label)).collect())
}

pub fn grid_info(data: &[u8]) -> io::Result<Vec<[&str; 2]>> {
    Ok(grid_labels(data)?.into_iter().map(|(label, tree)| {
        let kind = match tree.strip_suffix("_HalfFloat").unwrap_or(tree) {
            "Tree_bool_5_4_3" => "BOOLEAN",
            "Tree_float_5_4_3" => "FLOAT",
            "Tree_double_5_4_3" => "DOUBLE",
            "Tree_int32_5_4_3" => "INT",
            "Tree_int64_5_4_3" => "INT64",
            "Tree_mask_5_4_3" => "MASK",
            "Tree_vec3s_5_4_3" => "VECTOR_FLOAT",
            "Tree_vec3d_5_4_3" => "VECTOR_DOUBLE",
            "Tree_vec3i_5_4_3" => "VECTOR_INT",
            _ => "UNKNOWN",
        };
        [public_name(label), kind]
    }).collect())
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum GridKind { Float, Vector, Int, Bool, Mask }

impl GridKind {
    fn from_tree(tree: &str) -> Option<Self> {
        match tree.strip_suffix("_HalfFloat").unwrap_or(tree) {
            "Tree_float_5_4_3" => Some(Self::Float),
            "Tree_vec3s_5_4_3" => Some(Self::Vector),
            "Tree_int32_5_4_3" => Some(Self::Int),
            "Tree_bool_5_4_3" => Some(Self::Bool),
            "Tree_mask_5_4_3" => Some(Self::Mask),
            _ => None,
        }
    }
}

#[derive(Clone, Copy)]
enum LeafEncoding { Numeric { half: bool }, Bool, Mask }

/// Socket-compatible named grids; mask and specialized OpenVDB types are not grid sockets.
pub fn named_grid_has_socket(data: &[u8], name: &str) -> io::Result<bool> {
    Ok(grid_labels(data)?.into_iter().find(|&(label, _)| public_name(label) == name)
        .is_some_and(|(_, tree)| matches!(GridKind::from_tree(tree),
            Some(GridKind::Float | GridKind::Vector | GridKind::Int | GridKind::Bool))))
}

pub fn float_grid_names(data: &[u8]) -> io::Result<Vec<&str>> {
    Ok(grid_labels(data)?.into_iter().filter(|&(_, kind)| GridKind::from_tree(kind) == Some(GridKind::Float))
        .map(|(label, _)| public_name(label)).collect())
}

/// Dense values and active mask of the active bounding box, in x-major rows.
pub struct DenseGrid<T> {
    pub dims: [usize; 3],
    pub origin: [i32; 3],
    pub transform: [f64; 16],
    pub background: T,
    pub level_set: bool,
    pub values: Vec<T>,
    pub active: Vec<bool>,
    /// Active internal or root tiles in index coordinates.
    pub active_tiles: Vec<([i32; 3], i32)>,
}

pub type FloatGrid = DenseGrid<f32>;

pub enum DecodedGrid {
    Float(FloatGrid),
    Vector(DenseGrid<[f32; 3]>),
    Int(DenseGrid<i32>),
    Bool(DenseGrid<bool>),
    Mask(DenseGrid<bool>),
}

impl DenseGrid<[f32; 1]> {
    fn into_scalar(self) -> FloatGrid {
        let Self { dims, origin, transform, background: [background], level_set, values, active, active_tiles } = self;
        FloatGrid { dims, origin, transform, background, level_set, values: values.into_flattened(), active, active_tiles }
    }
}

pub fn named_grid(data: &[u8], name: &str, limit: usize) -> io::Result<Option<DecodedGrid>> {
    let labels = grid_labels(data)?;
    let Some((label, tree)) = labels.into_iter().find(|(label, _)| public_name(label) == name) else {
        return Ok(None);
    };
    read_typed_grid(data, label, tree, limit)
}

pub fn scalar_grid_labels(data: &[u8], imported: bool) -> io::Result<Vec<(&str, &str)>> {
    let mut grids = grid_labels(data)?;
    grids.retain(|&(_, tree)| matches!(GridKind::from_tree(tree),
        Some(GridKind::Float | GridKind::Int | GridKind::Bool | GridKind::Mask)));
    // Imported Volume grids follow OpenVDB's file name iterator. Edited
    // lists retain that ordering and append each new or replaced grid.
    if imported { grids.sort_by_key(|&(label, _)| public_name(label)); }
    Ok(grids)
}

pub fn read_typed_grid(data: &[u8], label: &str, tree: &str, limit: usize) -> io::Result<Option<DecodedGrid>> {
    let Some(kind) = GridKind::from_tree(tree) else { return Ok(None); };
    Ok(Some(match kind {
        GridKind::Float => DecodedGrid::Float(read_grid::<[f32; 1]>(data, label, limit, kind)?.into_scalar()),
        GridKind::Vector => DecodedGrid::Vector(read_grid(data, label, limit, kind)?),
        GridKind::Int => DecodedGrid::Int(read_grid(data, label, limit, kind)?),
        GridKind::Bool => DecodedGrid::Bool(read_grid(data, label, limit, kind)?),
        GridKind::Mask => DecodedGrid::Mask(read_grid(data, label, limit, kind)?),
    }))
}

/// Read scalar grids up to the caller's total voxel work budget. A named read
/// does not load the other grids' topology or values.
pub fn float_grids<'a>(
    data: &'a [u8], name: Option<&str>, mut limit: usize,
) -> io::Result<Vec<(&'a str, FloatGrid)>> {
    let mut grids = Vec::new();
    for (label, kind) in grid_labels(data)? {
        let public = public_name(label);
        if GridKind::from_tree(kind) != Some(GridKind::Float) || name.is_some_and(|name| name != public) { continue; }
        let grid = read_grid::<[f32; 1]>(data, label, limit, GridKind::Float)?.into_scalar();
        limit -= grid.values.len();
        grids.push((public, grid));
        if name.is_some() {
            break;
        }
    }
    Ok(grids)
}

enum Sampling {
    Exact(usize),
    Budget(usize),
}

fn read_grid<T: TreeValue>(data: &[u8], label: &str, limit: usize, kind: GridKind) -> io::Result<DenseGrid<T>> {
    read_sampled_grid(data, label, Sampling::Exact(limit), kind).map(|(grid, _, _)| grid)
}

fn read_sampled_grid<T: TreeValue>(
    data: &[u8], label: &str, sampling: Sampling, kind: GridKind,
) -> io::Result<(DenseGrid<T>, [i32; 3], usize)> {
    let mut d = descriptor(data, label)?.ok_or_else(|| invalid("Missing OpenVDB grid descriptor"))?;
    let mut level_set = false;
    let visit = |name, kind, value: &[u8]| {
        if name == "class" && kind == "string" {
            level_set = value == b"level set";
        }
    };
    let (compression, map) = grid_header(&mut d.topology, visit)?;
    let transform = affine(map)?;
    // Instanced grids can have their own transform but share the source tree.
    if !d.parent.is_empty() {
        let mut parent = descriptor(data, d.parent)?.ok_or_else(|| invalid("Missing OpenVDB instance source"))?;
        if !parent.parent.is_empty() || parent.kind != d.kind {
            return Err(invalid("Invalid OpenVDB instance source"));
        }
        let (compression, _) = grid_head(&mut parent.topology)?;
        return read_grid_tree(parent, compression, transform, level_set, sampling, kind);
    }
    check_grid_buffer_count(&mut d.topology)?;
    read_grid_tree(d, compression, transform, level_set, sampling, kind)
}

fn read_grid_tree<T: TreeValue>(
    mut d: Descriptor<'_>, compression: u32, transform: [f64; 16], level_set: bool, sampling: Sampling, kind: GridKind,
) -> io::Result<(DenseGrid<T>, [i32; 3], usize)> {
    let background = T::read(&mut d.topology, false)?;
    let half = matches!(kind, GridKind::Float | GridKind::Vector) && d.kind.ends_with("_HalfFloat");
    let encoding = match kind {
        GridKind::Bool => LeafEncoding::Bool,
        GridKind::Mask => LeafEncoding::Mask,
        _ => LeafEncoding::Numeric { half },
    };
    let mut lo = [i32::MAX; 3];
    let mut hi = [i32::MIN; 3];
    let mut include = |p: [i32; 3], span: i32| {
        for a in 0..3 {
            lo[a] = lo[a].min(p[a]);
            hi[a] = hi[a].max(p[a].saturating_add(span - 1));
        }
    };
    let mut tiles = Vec::new();
    let leaves = walk_topology(&mut d.topology, background, half, compression, |pos, span, value, active| {
        if active { include(pos, span); }
        if active || value != background { tiles.push((pos, span, value, active)); }
    })?;
    for &(origin, mask) in &leaves {
        for slot in set_bits(mask) {
            include(at(origin, slot, 3, 1)?, 1);
        }
    }
    let full = std::array::from_fn::<_, 3, _>(|a| (i64::from(hi[a]) - i64::from(lo[a]) + 1).max(0) as usize);
    let (limit, keep_active) = match sampling {
        Sampling::Exact(n) => (n, true),
        Sampling::Budget(n) => (n, false),
    };
    let mut stride = 1;
    let (dims, size) = loop {
        let dims = full.map(|n| n.div_ceil(stride));
        if let Some(size) = dims.into_iter().try_fold(1usize, usize::checked_mul).filter(|&n| n <= limit) {
            break (dims, size);
        }
        if keep_active || limit == 0 { return Err(invalid("OpenVDB grid exceeds the voxel work budget")); }
        stride = stride.checked_mul(2).ok_or_else(|| invalid("OpenVDB sample stride overflow"))?;
    };
    let mut grid = Grid {
        dims, origin: if size == 0 { [0; 3] } else { lo }, stride: stride as i64, background,
        out: Vec::new(), active: Vec::new(),
    };
    grid.out.try_reserve_exact(size).map_err(io::Error::other)?;
    grid.out.resize(size, background);
    if keep_active {
        grid.active.try_reserve_exact(size).map_err(io::Error::other)?;
        grid.active.resize(size, false);
    }
    let mut active_tiles = Vec::new();
    for (pos, span, value, active) in tiles {
        grid.tile(pos, span, value, active);
        if keep_active && active { active_tiles.push((pos, span)); }
    }
    if size != 0 {
        read_leaves(&mut grid, &mut d.buffers, leaves, encoding, compression)?;
    }
    Ok((DenseGrid { dims, origin: grid.origin, transform, background, level_set,
        values: grid.out, active: grid.active, active_tiles }, hi, stride))
}

fn affine((map, data): (&str, &[u8])) -> io::Result<[f64; 16]> {
    let value = |i: usize| f64::from_le_bytes(data[i * 8..(i + 1) * 8].try_into().unwrap());
    let mut result = [0.; 16];
    for i in [0, 5, 10, 15] { result[i] = 1.; }
    match map {
        "AffineMap" => result = std::array::from_fn(value),
        "UniformScaleMap" | "ScaleMap" => {
            for a in 0..3 { result[5 * a] = value(a); }
        }
        "UniformScaleTranslateMap" | "ScaleTranslateMap" => {
            for a in 0..3 {
                result[12 + a] = value(a);
                result[5 * a] = value(a + 3);
            }
        }
        "TranslationMap" => {
            for a in 0..3 { result[12 + a] = value(a); }
        }
        _ => return Err(invalid("Unsupported OpenVDB transform")),
    }
    if result.iter().any(|v| !v.is_finite()) {
        return Err(invalid("Invalid OpenVDB transform"));
    }
    Ok(result)
}

fn descriptor<'a>(data: &'a [u8], name: &str) -> io::Result<Option<Descriptor<'a>>> {
    let (count, mut r) = archive_grids(data)?;
    for _ in 0..count {
        let (label, desc) = read_descriptor(data, &mut r)?;
        if label == name { return Ok(Some(desc)); }
    }
    Ok(None)
}

fn decode<T: TreeValue>(mut topology: Bytes<'_>, mut buffers: Bytes<'_>, dims: [usize; 3], half: bool) -> io::Result<Vec<T>> {
    let count = dims.into_iter().try_fold(1usize, usize::checked_mul).filter(|&n| n != 0)
        .ok_or_else(|| invalid("Invalid Mantaflow OpenVDB dimensions"))?;
    let (compression,_)=grid_head(&mut topology)?;
    let background = T::read(&mut topology, false)?;
    let mut out = Vec::new();
    out.try_reserve_exact(count).map_err(|_| invalid("Cannot allocate dense Mantaflow cache grid"))?;
    out.resize(count, background);
    let mut grid = Grid { dims, origin: [0; 3], stride: 1, background, out, active: Vec::new() };
    let leaves = walk_topology(&mut topology, background, half, compression, |p, span, v, on| {
        grid.tile(p, span, v, on);
    })?;
    read_leaves(&mut grid, &mut buffers, leaves, LeafEncoding::Numeric { half }, compression)?;
    Ok(grid.out)
}

fn grid_head<'a>(r:&mut Bytes<'a>)->io::Result<(u32,(&'a str,&'a[u8]))> {
    let header = grid_header(r, |_, _, _| {})?;
    check_grid_buffer_count(r)?;
    Ok(header)
}

fn check_grid_buffer_count(r: &mut Bytes<'_>) -> io::Result<()> {
    if r.u32()? != 1 { return Err(invalid("Unsupported OpenVDB tree buffer count")); }
    Ok(())
}

fn grid_header<'a>(
    r: &mut Bytes<'a>, visit: impl FnMut(&'a str, &'a str, &'a [u8]),
) -> io::Result<(u32, (&'a str, &'a [u8]))> {
    let compression = r.u32()?;
    r.visit_metadata(visit)?;
    let map=r.text()?;
    let size=match map {
        "UniformScaleMap"|"ScaleMap"=>120,
        "UniformScaleTranslateMap"|"ScaleTranslateMap"=>144,
        "AffineMap"=>128,
        "TranslationMap"=>24,
        _=>return Err(invalid("Unsupported Mantaflow OpenVDB transform")),
    };
    let data=r.take(size)?;
    Ok((compression,(map,data)))
}

type Leaf<'a> = ([i32; 3], &'a [u8]);

trait TreeValue: Copy + PartialEq {
    fn read(r: &mut Bytes<'_>, half: bool) -> io::Result<Self>;
    fn size(half: bool) -> usize;
    fn negative(self) -> Self;
}

impl<const N: usize> TreeValue for [f32; N] {
    fn read(r: &mut Bytes<'_>, half: bool) -> io::Result<Self> { r.value(half) }
    fn size(half: bool) -> usize { N * if half { 2 } else { 4 } }
    fn negative(self) -> Self { self.map(|v| -v) }
}

impl TreeValue for i32 {
    fn read(r: &mut Bytes<'_>, _: bool) -> io::Result<Self> { Ok(r.u32()? as i32) }
    fn size(_: bool) -> usize { 4 }
    fn negative(self) -> Self { self.wrapping_neg() }
}

impl TreeValue for bool {
    fn read(r: &mut Bytes<'_>, _: bool) -> io::Result<Self> { Ok(r.u8()? != 0) }
    fn size(_: bool) -> usize { 1 }
    fn negative(self) -> Self { !self }
}

fn walk_topology<'a, T: TreeValue>(
    topology: &mut Bytes<'a>, background: T, half: bool, compression: u32,
    mut tile: impl FnMut([i32; 3], i32, T, bool),
) -> io::Result<Vec<Leaf<'a>>> {
    fn internal<'a, T: TreeValue>(
        r: &mut Bytes<'a>, origin: [i32; 3], bits: usize, span: i32,
        background: T, half: bool, compression: u32,
        tile: &mut impl FnMut([i32; 3], i32, T, bool), leaves: &mut Vec<Leaf<'a>>,
    ) -> io::Result<()> {
        let count = 1 << (3 * bits);
        let child = r.take(count / 8)?;
        let mask = r.take(count / 8)?;
        let mut values = Values::read(r, mask, background, half, compression)?;
        for slot in 0..count {
            let value = values.next(slot)?;
            let active = is_on(mask, slot);
            if !is_on(child, slot) && (active || value != background) {
                tile(at(origin, slot, bits, span)?, span, value, active);
            }
        }
        for slot in set_bits(child) {
            let origin = at(origin, slot, bits, span)?;
            if bits == 5 {
                internal(r, origin, 4, 8, background, half, compression, tile, leaves)?;
            } else {
                leaves.push((origin, r.take(64)?));
            }
        }
        Ok(())
    }

    let tiles = topology.u32()?;
    let roots = topology.u32()?;
    for _ in 0..tiles {
        let pos = topology.pos()?;
        let value = T::read(topology, false)?;
        let active = topology.u8()? != 0;
        tile(pos, 4096, value, active);
    }
    let mut leaves = Vec::new();
    for _ in 0..roots {
        let pos = topology.pos()?;
        internal(topology, pos, 5, 128, background, half, compression, &mut tile, &mut leaves)?;
    }
    Ok(leaves)
}

fn read_leaves<T: TreeValue>(
    grid: &mut Grid<T>, buffers: &mut Bytes<'_>, leaves: Vec<Leaf<'_>>, encoding: LeafEncoding, compression: u32,
) -> io::Result<()> {
    for (origin, _) in leaves {
        let mask = buffers.take(64)?;
        let (mut values, bits) = match encoding {
            LeafEncoding::Numeric { half } => (Some(Values::read(buffers, mask, grid.background, half, compression)?), &[][..]),
            LeafEncoding::Bool | LeafEncoding::Mask => {
                let stored = buffers.pos()?;
                if stored != origin {
                    return Err(invalid(&format!("OpenVDB bit leaf origin {stored:?} differs from topology {origin:?}")));
                }
                (None, if matches!(encoding, LeafEncoding::Mask) { mask } else { buffers.take(64)? })
            }
        };
        for slot in 0..512 {
            let value = if let Some(values) = &mut values {
                values.next(slot)?
            } else {
                T::read(&mut Bytes(&[u8::from(is_on(bits, slot))]), false)?
            };
            let pos = at(origin, slot, 3, 1)?;
            if let Some(i) = grid.index(pos) {
                grid.out[i] = value;
                if !grid.active.is_empty() {
                    grid.active[i] = is_on(mask, slot);
                }
            }
        }
    }
    Ok(())
}

struct Grid<T> {
    dims: [usize; 3],
    origin: [i32; 3],
    stride: i64,
    background: T,
    out: Vec<T>,
    active: Vec<bool>,
}
impl<T: Copy + PartialEq> Grid<T> {
    fn index(&self, pos: [i32; 3]) -> Option<usize> {
        let delta: [i64; 3] = std::array::from_fn(|a| i64::from(pos[a]) - i64::from(self.origin[a]));
        let [x, y, z] = if self.stride == 1 {
            delta.map(|v| v as usize)
        } else {
            if delta.iter().any(|&v| v < 0 || v % self.stride != 0) { return None; }
            delta.map(|v| (v / self.stride) as usize)
        };
        (x < self.dims[0] && y < self.dims[1] && z < self.dims[2]).then(|| x + self.dims[0]*(y + self.dims[1]*z))
    }
    fn tile(&mut self, pos: [i32; 3], span: i32, value: T, active: bool) {
        if value == self.background && (!active || self.active.is_empty()) { return; }
        let offset: [i64; 3] = std::array::from_fn(|a| i64::from(pos[a]) - i64::from(self.origin[a]));
        let round_up = |p: i64| ((p.max(0) + self.stride - 1) / self.stride) as usize;
        let start = offset.map(round_up);
        let end = std::array::from_fn::<_, 3, _>(|a| round_up(offset[a] + i64::from(span)).min(self.dims[a]));
        if (0..3).any(|a| start[a] >= end[a]) { return; }
        for z in start[2]..end[2] {
            for y in start[1]..end[1] {
                let base = self.dims[0] * (y + self.dims[1]*z);
                self.out[base+start[0]..base+end[0]].fill(value);
                if !self.active.is_empty() {
                    self.active[base+start[0]..base+end[0]].fill(active);
                }
            }
        }
    }
}

fn at(origin: [i32; 3], slot: usize, bits: usize, span: i32) -> io::Result<[i32; 3]> {
    let mask = (1 << bits) - 1;
    let mut out = origin;
    for (a, coord) in out.iter_mut().enumerate() {
        *coord = coord.checked_add(((slot >> ((2-a)*bits)) & mask) as i32 * span)
            .ok_or_else(|| invalid("OpenVDB coordinate overflow"))?;
    }
    Ok(out)
}
fn is_on(mask: &[u8], i: usize) -> bool { mask.get(i/8).is_some_and(|b| b & (1 << (i%8)) != 0) }
fn set_bits(mask: &[u8]) -> impl Iterator<Item=usize> + '_ {
    mask.iter().copied().enumerate().flat_map(|(i, mut word)| std::iter::from_fn(move || {
        if word == 0 { return None; }
        let bit = word.trailing_zeros() as usize;
        word &= word-1;
        Some(i*8 + bit)
    }))
}

struct Values<'a, T> {
    data: Cow<'a, [u8]>, at: usize, half: bool, masked: bool,
    active: &'a [u8], select: &'a [u8], inactive: [T; 2],
}
impl<'a, T: TreeValue> Values<'a, T> {
    fn read(r: &mut Bytes<'a>, active: &'a [u8], background: T, half: bool, compression: u32) -> io::Result<Self> {
        let t = r.u8()?;
        if t > 6 { return Err(invalid("Invalid OpenVDB node mask encoding")); }
        let mut inactive = [if t == 0 { background } else { background.negative() }, background];
        if matches!(t, 2 | 4 | 5) { inactive[0] = T::read(r, false)?; }
        if t == 5 { inactive[1] = T::read(r, false)?; }
        let select = if matches!(t, 3..=5) { r.take(active.len())? } else { &[] };
        let masked = t != 6 && compression & 2 != 0;
        let samples = if masked { active.iter().map(|x| x.count_ones() as usize).sum() } else { active.len()*8 };
        // OpenVDB's HalfWriter omits empty buffers. Full-precision writers
        // still emit the compression header even when no values are active.
        let data = if half && samples == 0 { Cow::Borrowed(&[][..]) }
            else { chunk(r, samples * T::size(half), compression)? };
        Ok(Self { data, at: 0, half, masked, active, select, inactive })
    }
    fn next(&mut self, i: usize) -> io::Result<T> {
        if self.masked && !is_on(self.active, i) { return Ok(self.inactive[usize::from(is_on(self.select, i))]); }
        let value = T::read(&mut Bytes(&self.data[self.at..]), self.half)?;
        self.at += T::size(self.half);
        Ok(value)
    }
}

fn chunk<'a>(r: &mut Bytes<'a>, bytes: usize, compression: u32) -> io::Result<Cow<'a,[u8]>> {
    if compression&5==0 {return Ok(Cow::Borrowed(r.take(bytes)?));}
    let size = r.i64()?;
    if size <= 0 {
        if size.unsigned_abs() != bytes as u64 { return Err(invalid("Invalid raw OpenVDB chunk size")); }
        return Ok(Cow::Borrowed(r.take(bytes)?));
    }
    let compressed = r.take(usize::try_from(size).map_err(|_| invalid("Invalid OpenVDB chunk size"))?)?;
    if compression & 4 != 0 { return blosc(compressed, bytes); }
    let mut out = Vec::with_capacity(bytes);
    ZlibDecoder::new(compressed).take(bytes as u64 + 1).read_to_end(&mut out)?;
    if out.len() != bytes { return Err(invalid("Invalid zlib OpenVDB chunk size")); }
    Ok(Cow::Owned(out))
}

fn blosc(data: &[u8], size: usize) -> io::Result<Cow<'_,[u8]>> {
    let mut r = Bytes(data);
    let version = r.u8()?;
    r.u8()?; // compressor format version
    let flags = r.u8()?;
    let typesize = usize::from(r.u8()?);
    let decoded = r.u32()? as usize;
    let block = r.u32()? as usize;
    let compressed = r.u32()? as usize;
    if decoded != size || compressed != data.len() || typesize == 0 || block == 0 {
        return Err(invalid("Invalid OpenVDB Blosc header"));
    }
    if flags & 2 != 0 {
        let out = r.take(size)?;
        if !r.0.is_empty() { return Err(invalid("Invalid OpenVDB Blosc raw size")); }
        return Ok(Cow::Borrowed(out));
    }
    // OpenVDB writes Blosc v1 LZ4 blocks with byte shuffle, not bit shuffle.
    if version != 2 || flags >> 5 != 1 || flags & 4 != 0 {
        return Err(invalid("Unsupported OpenVDB Blosc codec"));
    }
    let blocks = size.div_ceil(block);
    let mut out = vec![0u8; size];
    let mut scratch = vec![0u8; block.min(size)];
    for i in 0..blocks {
        let offset = r.u32()? as usize;
        if offset < 16 + 4*blocks { return Err(invalid("Invalid OpenVDB Blosc block offset")); }
        let mut src = Bytes(data.get(offset..).ok_or_else(|| invalid("Invalid OpenVDB Blosc block offset"))?);
        let begin = i*block;
        let len = block.min(size-begin);
        let splits = if flags & 16 == 0 && len == block { typesize } else { 1 };
        if len % splits != 0 { return Err(invalid("Invalid OpenVDB Blosc split size")); }
        let dest = &mut out[begin..begin+len];
        let shuffle = flags & 1 != 0 && typesize > 1;
        let target = if shuffle { &mut scratch[..len] } else { &mut *dest };
        for part in target.chunks_exact_mut(len/splits) {
            let bytes = src.u32()? as usize;
            let encoded = src.take(bytes)?;
            if bytes == part.len() { part.copy_from_slice(encoded); }
            else if lz4_flex::block::decompress_into(encoded, part).ok() != Some(part.len()) {
                return Err(invalid("Invalid OpenVDB Blosc LZ4 block"));
            }
        }
        if shuffle {
            let items = len/typesize;
            for b in 0..typesize {
                for j in 0..items { dest[j*typesize+b] = scratch[b*items+j]; }
            }
            dest[items*typesize..].copy_from_slice(&scratch[items*typesize..len]);
        }
    }
    Ok(Cow::Owned(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn storm_texture_lattice_keeps_signed_origin_and_tile_edges() {
        let mut grid = Grid { dims: [3, 2, 2], origin: [-5, -3, -2], stride: 4,
            background: [0.], out: vec![[0.]; 12], active: vec![false; 12] };
        grid.tile([-3, -4, -3], 7, [2.], true);
        assert_eq!(grid.index([-5, -3, -2]), Some(0));
        assert_eq!(grid.index([-4, -3, -2]), None);
        assert_eq!(grid.index([-9, -3, -2]), None);
        assert_eq!(grid.index([3, 1, 2]), Some(11));
        assert_eq!(grid.out, [[0.], [2.], [2.], [0.], [2.], [2.], [0.], [2.], [2.], [0.], [2.], [2.]]);
        assert_eq!(grid.active, [false, true, true, false, true, true, false, true, true, false, true, true]);
    }

    #[test]
    fn storm_sparse_openvdb_consumes_empty_compressed_node() {
        // OpenVDB 13 emits a 16-byte memcpy Blosc block even when a sparse
        // internal node has child pointers but no active values of its own.
        let bytes = [0, 16, 0, 0, 0, 0, 0, 0, 0,
            2, 1, 0x33, 4, 0, 0, 0, 0, 1, 0, 0, 0, 16, 0, 0, 0,
            0, 0xfc, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0, 0, 0x40, 0x40];
        let mut stream = Bytes(&bytes);
        let mut empty = Values::<[f32; 1]>::read(&mut stream, &[0], [0.], false, 6).unwrap();
        assert_eq!(empty.next(0).unwrap(), [0.]);
        let mut leaf = Values::<[f32; 1]>::read(&mut stream, &[1], [0.], false, 6).unwrap();
        assert_eq!(leaf.next(0).unwrap(), [3.]);
    }

    #[test]
    fn reads_openvdb_numeric_and_bit_leaf_buffers() {
        // libopenvdb-generated ZIP fixture with active-mask compression and
        // a translated transform. Bool activity and bool values differ.
        let archive = include_bytes!("vdb/testdata/mixed.vdb");
        let read = |name| named_grid(archive, name, 64).unwrap().unwrap();
        let DecodedGrid::Float(grid) = read("density") else { panic!("expected density"); };
        assert_eq!(grid.dims, [4, 4, 4]);
        assert_eq!(grid.origin, [-8, 8, 0]);
        assert_eq!(&grid.transform[12..16], &[1., -2., 0.5, 1.]);
        assert!(grid.values.iter().all(|&v| v == 0.75));
        assert!(grid.active.iter().all(|&on| on));
        assert!(named_grid(archive, "density", 63).is_err());
        let DecodedGrid::Int(grid) = read("material") else { panic!("expected integer"); };
        assert_eq!(grid.values, [16_777_217, -42, -2_147_483_647]);
        let DecodedGrid::Vector(grid) = read("velocity") else { panic!("expected vector"); };
        assert_eq!(grid.values, [[1., -0.5, 2.], [0.; 3], [0.25, -2., 4.]]);
        let DecodedGrid::Bool(grid) = read("marked") else { panic!("expected boolean"); };
        assert_eq!(grid.values, [false, true, true]);
        assert_eq!(grid.active, [true, false, true]);
        let DecodedGrid::Mask(grid) = read("mask") else { panic!("expected mask"); };
        assert_eq!(grid.values, [true, false, true]);
        assert_eq!(grid.values, grid.active);
    }

    #[test]
    fn removes_openvdb_parent_without_losing_the_instanced_tree() {
        let archive = include_bytes!("vdb/testdata/mixed.vdb");
        let edited = edit_named_grid(archive, "material", None, 100_000, true).unwrap().unwrap();
        assert_eq!(grid_names(&edited).unwrap(), ["density", "marked", "mask", "material_alias", "tiles", "velocity"]);
        assert!(named_grid(&edited, "material", 64).unwrap().is_none());
        let Some(DecodedGrid::Int(instance)) = named_grid(&edited, "material_alias", 64).unwrap() else {
            panic!("expected instanced integer grid");
        };
        assert_eq!(instance.values, [16_777_217, -42, -2_147_483_647]);
        assert_eq!(&instance.transform[12..16], &[1.0, -1.0, 0.5, 1.0]);
        let Some(DecodedGrid::Int(tile)) = named_grid(&edited, "tiles", 512).unwrap() else {
            panic!("expected tiled integer grid");
        };
        assert_eq!(tile.active_tiles, [([-8, 8, 0], 8)]);
        assert!(tile.values.iter().all(|&value| value == i32::MIN));
    }

    #[test]
    fn active_half_samples_and_signed_background_are_distinct() {
        let bytes=[3,0b0000_0001,0x00,0x40];
        let mut values=Values::<[f32; 1]>::read(&mut Bytes(&bytes),&[0b0000_0010],[3.],true,2).unwrap();
        assert_eq!(values.next(0).unwrap(),[3.]);
        assert_eq!(values.next(1).unwrap(),[2.]);
        assert_eq!(values.next(2).unwrap(),[-3.]);
    }

    #[test]
    fn vdb_coordinates_are_z_fastest_but_cache_columns_are_x_fastest() {
        let origin=[8,16,24];
        assert_eq!(at(origin,1,3,1).unwrap(),[8,16,25]);
        assert_eq!(at(origin,8,3,1).unwrap(),[8,17,24]);
        assert_eq!(at(origin,64,3,1).unwrap(),[9,16,24]);
    }
}
