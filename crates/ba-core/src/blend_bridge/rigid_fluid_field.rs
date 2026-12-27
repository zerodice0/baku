//! Mantaflow velocity and scalar grids sampled by fluid-flow effectors.
use ba_blend::Value;
use ba_manta::cache::vdb::Archive;
use flate2::read::GzDecoder;
use glam::{Mat4, Vec3};
use std::{
    fs::File,
    io::Read,
    path::{Component, Path, PathBuf},
};

const GRID_HEADER: usize = 292;
const CONFIG_BYTES: usize = 200;

pub(in crate::blend_bridge) struct Source<'a> {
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
        if !matches!(domain.int("cache_data_format"), 1 | 2 | 4) {
            return Err("unsupported Mantaflow fluid-flow cache format");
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
        crate::blend_bridge::note_external_lookup();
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
        if !crate::blend_bridge::eval::external_reads_allowed() { return None; }
        let start = self.domain.int("cache_frame_start");
        let end = self.domain.int("cache_frame_end").max(start);
        let number = (i64::from(frame) - self.domain.int("cache_frame_offset")).clamp(start, end);
        let number = if number < 0 { format!("{number:05}") } else { format!("{number:04}") };
        let path = |kind: &str, name: &str, ext: &str| {
            self.root.join(kind).join(format!("{name}_{number}.{ext}"))
        };
        let mut config = [0; CONFIG_BYTES];
        let config_path = cache_path(&self.root, &path("config", "config", "uni"))?;
        GzDecoder::new(File::open(config_path).ok()?).read_exact(&mut config).ok()?;
        let n = indices(&config, 4)?;
        let cells = n.into_iter().try_fold(1usize, usize::checked_mul)?;
        if n.contains(&0) {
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
        let (velocity, density, fuel) = match self.domain.int("cache_data_format") {
            2 => {
                let archive = cache_path(&self.root, &path("data", "fluid_data", "vdb"))
                    .and_then(|p| Archive::open(&p).ok());
                let separate = |name: &str| {
                    let p = cache_path(&self.root, &path("data", name, "vdb"))?;
                    Archive::open(&p).ok()
                };
                let vec = |archive: &Archive| archive.vector("velocity", n).ok().flatten();
                let velocity = archive.as_ref().and_then(vec)
                    .or_else(|| vec(&separate("vel")?))?;
                let scalar = |name: &str| {
                    let read = |archive: &Archive| archive.scalar(name, n).ok().flatten();
                    archive.as_ref().and_then(read)
                        .or_else(|| read(&separate(name)?))
                };
                (velocity, use_density.then(|| scalar("density")).flatten(),
                    use_density.then(|| scalar("fuel")).flatten())
            }
            format => {
                let raw = format == 4;
                let ext = if raw { "raw" } else { "uni" };
                let velocity = read_grid::<3>(&self.root, &path("data", "vel", ext), n, cells, raw)?;
                let scalar = |name: &str| read_grid::<1>(&self.root, &path("data", name, ext), n, cells, raw)
                    .map(Vec::into_flattened);
                (velocity, use_density.then(|| scalar("density")).flatten(),
                    use_density.then(|| scalar("fuel")).flatten())
            }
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

fn cache_path(root: &Path, path: &Path) -> Option<PathBuf> {
    super::super::eval::cache_geometry::note_external_cache(path);
    let path = crate::blend_bridge::external_path(path).ok()?.canonicalize().ok()?;
    (path.starts_with(root) && path.is_file()).then_some(path)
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
fn read_grid<const N: usize>(
    root: &Path, path: &Path, dims: [usize; 3], cells: usize, raw: bool,
) -> Option<Vec<[f32; N]>> {
    let mut input = std::io::BufReader::new(GzDecoder::new(File::open(cache_path(root, path)?).ok()?));
    if !raw {
        let mut head = [0; GRID_HEADER];
        input.read_exact(&mut head[..4]).ok()?;
        let size = match &head[..4] {
            b"DDF2" => 36,
            b"MNT1" => 28,
            b"MNT2" | b"MNT3" => GRID_HEADER,
            _ => return None,
        };
        input.read_exact(&mut head[4..size]).ok()?;
        if indices(&head, 4)? != dims { return None; }
        if &head[..4] == b"DDF2" {
            if u32_at(&head, 20)?.checked_mul(u32_at(&head, 28)?)? as usize != N*4 {
                return None;
            }
            let flags = cells as u64;
            if std::io::copy(&mut (&mut input).take(flags), &mut std::io::sink()).ok()? != flags {
                return None;
            }
        } else {
            let grid_type = u32_at(&head, 16)?;
            let compatible = if N == 3 { matches!(grid_type, 4 | 8 | 12) }
                else { matches!(grid_type, 1 | 16 | 17) };
            if !compatible || u32_at(&head, 24)? as usize != N*4 { return None; }
        }
    }
    let mut values = Vec::new();
    for _ in 0..cells {
        let mut row = [0.; N];
        for v in &mut row {
            let mut bytes = [0; 4];
            input.read_exact(&mut bytes).ok()?;
            *v = f32::from_le_bytes(bytes);
        }
        values.push(row);
    }
    Some(values)
}

pub(in crate::blend_bridge) struct Grid {
    n: [usize; 3],
    p0: Vec3,
    cell: Vec3,
    cell_origin: Vec3,
    cell_max: Vec3,
    world: Mat4,
    imat: Mat4,
    unit: f32,
    velocity: Vec<[f32; 3]>,
    density: Option<Vec<f32>>,
    fuel: Option<Vec<f32>>,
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
                    v += Vec3::from_array(self.velocity[at]) * w;
                    if let Some(density) = &self.density { d += density[at] * w; }
                    if let Some(fuel) = &self.fuel { f += fuel[at] * w; }
                }
            }
        }
        let vel = self.world.transform_vector3(v).normalize_or_zero() * (self.unit * v.length());
        let density = if use_density { d.max(f) } else { 1. };
        (vel.is_finite() && density.is_finite()).then_some((vel, density))
    }
}
