//! Mantaflow configuration and UNI scalar/vector grids used by Blender's fluid effector.
use ba_blend::Value;
use flate2::read::GzDecoder;
use glam::{Mat4, Vec3};
use std::{
    fs::File,
    io::Read,
    path::{Component, Path, PathBuf},
};

const MAX_CELLS: usize = 2_097_152;
const GRID_HEADER: usize = 292;
const CONFIG_BYTES: usize = 204;

pub(super) struct Source<'a> {
    pub object: Value<'a>,
    domain: Value<'a>,
    root: PathBuf,
}

impl<'a> Source<'a> {
    pub fn new(pd: Value<'a>, dir: &Path) -> Result<Option<Self>, &'static str> {
        let Some(object) = pd.follow("f_source") else {
            return Ok(None);
        };
        let Some(domain) = object.list("modifiers").find_map(|m| {
            if m.ty() != "FluidModifierData" || m.int("type") & 1 == 0 {
                return None;
            }
            m.follow("domain")
        }) else {
            return Ok(None);
        };
        if domain.int("cache_data_format") != 1 {
            return Err("fluid-flow field requires a Mantaflow UNI velocity cache");
        }
        let raw = domain.string("cache_directory");
        let relative = Path::new(raw.strip_prefix("//").unwrap_or(raw));
        if relative.as_os_str().is_empty()
            || relative
                .components()
                .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
        {
            return Err("fluid-flow cache path must be document-relative");
        }
        let root = dir
            .canonicalize()
            .map_err(|_| "fluid-flow document directory is missing")?;
        let cache = root
            .join(relative)
            .canonicalize()
            .map_err(|_| "fluid-flow cache directory is missing")?;
        if !cache.starts_with(root) {
            return Err("fluid-flow cache escapes the document directory");
        }
        Ok(Some(Self {
            object,
            domain,
            root: cache,
        }))
    }

    pub fn frame(&self, frame: i32, world: Mat4, use_density: bool) -> Option<Grid> {
        let start = self.domain.int("cache_frame_start");
        let end = self.domain.int("cache_frame_end").max(start);
        let number = (i64::from(frame) - self.domain.int("cache_frame_offset")).clamp(start, end);
        let suffix = if number < 0 {
            format!("{number:05}.uni")
        } else {
            format!("{number:04}.uni")
        };
        let dir = |kind: &str, name: &str| self.root.join(kind).join(format!("{name}_{suffix}"));
        let mut config = [0; CONFIG_BYTES];
        open(&self.root, &dir("config", "config"), 4096)?
            .read_exact(&mut config)
            .ok()?;
        let n = indices(&config, 4)?;
        let cells = n.into_iter().try_fold(1usize, usize::checked_mul)?;
        if n.contains(&0) || cells > MAX_CELLS {
            return None;
        }
        let base = indices(&config, 148)?;
        if base.contains(&0) {
            return None;
        }
        let p0 = vector(&config, 24)?;
        let size = vector(&config, 36)? - p0;
        let cell = size / Vec3::from_array(base.map(|n| n as f32));
        let cell_origin = int_vector(&config, 160)?;
        let cell_max = int_vector(&config, 172)?;
        let cell_size = size * world.to_scale_rotation_translation().0.abs();
        let unit = 2.5 * cell_size.max_element() / base.into_iter().max()? as f32;
        let imat = world.inverse();
        if cell.min_element() <= 0. || !imat.is_finite() || !unit.is_finite() {
            return None;
        }
        let velocity = read_grid(&self.root, &dir("data", "vel"), n, cells, 3)?;
        let density = if use_density {
            read_grid(&self.root, &dir("data", "density"), n, cells, 1)
        } else {
            None
        };
        let fuel = if use_density {
            read_grid(&self.root, &dir("data", "fuel"), n, cells, 1)
        } else {
            None
        };
        Some(Grid {
            n,
            p0,
            cell,
            cell_origin,
            cell_max,
            world,
            imat,
            unit,
            velocity,
            density,
            fuel,
        })
    }
}

fn open(root: &Path, path: &Path, limit: usize) -> Option<GzDecoder<File>> {
    let path = path.canonicalize().ok()?;
    if !path.starts_with(root) {
        return None;
    }
    let metadata = path.metadata().ok()?;
    if !metadata.is_file() || metadata.len() > limit as u64 {
        return None;
    }
    Some(GzDecoder::new(File::open(path).ok()?))
}

fn u32_at(bytes: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        bytes.get(offset..offset + 4)?.try_into().ok()?,
    ))
}
fn indices(bytes: &[u8], offset: usize) -> Option<[usize; 3]> {
    Some([
        u32_at(bytes, offset)? as usize,
        u32_at(bytes, offset + 4)? as usize,
        u32_at(bytes, offset + 8)? as usize,
    ])
}
fn vector(bytes: &[u8], offset: usize) -> Option<Vec3> {
    let p = Vec3::new(
        f32::from_bits(u32_at(bytes, offset)?),
        f32::from_bits(u32_at(bytes, offset + 4)?),
        f32::from_bits(u32_at(bytes, offset + 8)?),
    );
    p.is_finite().then_some(p)
}
fn int_vector(bytes: &[u8], offset: usize) -> Option<Vec3> {
    Some(Vec3::new(
        u32_at(bytes, offset)? as i32 as f32,
        u32_at(bytes, offset + 4)? as i32 as f32,
        u32_at(bytes, offset + 8)? as i32 as f32,
    ))
}
fn read_grid(
    root: &Path,
    path: &Path,
    n: [usize; 3],
    cells: usize,
    lanes: usize,
) -> Option<Vec<u8>> {
    let bytes = cells * lanes * 4;
    let mut input = open(root, path, bytes + 4096)?;
    let mut head = [0; GRID_HEADER];
    input.read_exact(&mut head).ok()?;
    if head.get(..4)? != b"MNT3"
        || indices(&head, 4)? != n
        || u32_at(&head, 20)? != if lanes == 3 { 2 } else { 1 }
        || u32_at(&head, 24)? as usize != lanes * 4
    {
        return None;
    }
    let mut data = vec![0; bytes];
    input.read_exact(&mut data).ok()?;
    (input.read(&mut [0]).ok()? == 0).then_some(data)
}

pub(super) struct Grid {
    n: [usize; 3],
    p0: Vec3,
    cell: Vec3,
    cell_origin: Vec3,
    cell_max: Vec3,
    world: Mat4,
    imat: Mat4,
    unit: f32,
    velocity: Vec<u8>,
    density: Option<Vec<u8>>,
    fuel: Option<Vec<u8>>,
}
impl Grid {
    pub fn sample(&self, point: Vec3, use_density: bool) -> Option<(Vec3, f32)> {
        let cell = (self.imat.transform_point3(point) - self.p0) / self.cell;
        if cell.cmplt(self.cell_origin).any() || cell.cmpgt(self.cell_max).any() {
            return None;
        }
        let pos = cell - self.cell_origin - Vec3::splat(0.5);
        let floor = pos.floor();
        let frac = pos - floor;
        let i = floor.as_ivec3().to_array();
        let mut v = Vec3::ZERO;
        let mut d = 0.;
        let mut f = 0.;
        for z in 0..2 {
            for y in 0..2 {
                for x in 0..2 {
                    let offset = [x, y, z];
                    let [x, y, z] = std::array::from_fn(|axis| {
                        (i[axis] + offset[axis]).clamp(0, self.n[axis] as i32 - 1) as usize
                    });
                    let w = (if offset[0] == 0 { 1. - frac.x } else { frac.x })
                        * (if offset[1] == 0 { 1. - frac.y } else { frac.y })
                        * (if offset[2] == 0 { 1. - frac.z } else { frac.z });
                    let at = x + self.n[0] * (y + self.n[1] * z);
                    v += vector(&self.velocity, at * 12)? * w;
                    if let Some(density) = &self.density {
                        d += f32::from_bits(u32_at(density, at * 4)?) * w;
                    }
                    if let Some(fuel) = &self.fuel {
                        f += f32::from_bits(u32_at(fuel, at * 4)?) * w;
                    }
                }
            }
        }
        let vel = self.world.transform_vector3(v).normalize_or_zero() * (self.unit * v.length());
        let density = if use_density { d.max(f) } else { 1. };
        (vel.is_finite() && density.is_finite()).then_some((vel, density))
    }
}
