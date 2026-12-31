//! Sample Blender Ocean's per-frame displacement and byte-color maps.
use anyhow::{Context, Result, ensure};
use ba_blend::{Blend, Value, mesh::{ATTR_BYTE_COLOR, AttributeLayer, ColorAttribute, Float2Attribute, Mesh, MeshDomain}};
use std::{io::Cursor, path::Path};

use super::{cache_geometry::read_external_cache, charge, stack_geometry};

fn map(root: &Path, channel: &str, frame: i32) -> Result<Option<image::Rgba32FImage>> {
    // BLI_path_frame uses a minimum of four digits, excluding the sign.
    let suffix = if frame < 0 { format!("{frame:05}") } else { format!("{frame:04}") };
    let path = root.join(format!("{channel}_{suffix}.exr"));
    let Some(bytes) = read_external_cache(&path) else { return Ok(None); };
    let mut reader = image::ImageReader::with_format(Cursor::new(bytes), image::ImageFormat::OpenExr);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    reader.limits(limits);
    Ok(Some(reader.decode().with_context(|| format!("Ocean map '{}'", path.display()))?.into_rgba32f()))
}

fn sample(map: &image::Rgba32FImage, u: f32, v: f32, resolution: usize) -> [f32; 4] {
    let (w, h) = map.dimensions();
    if w == 0 || h == 0 { return [0.0; 4]; }
    let axis = |p: f32, n: u32| {
        let p = (p.rem_euclid(1.0) * resolution as f32 - 0.5).clamp(0.0, (n - 1) as f32);
        let i = p as u32;
        (i, (i + 1).min(n - 1), p - i as f32)
    };
    let (x0, x1, tx) = axis(u, w);
    let (y0, y1, ty) = axis(v, h);
    let a = map.get_pixel(x0, h - 1 - y0).0;
    let b = map.get_pixel(x1, h - 1 - y0).0;
    let c = map.get_pixel(x0, h - 1 - y1).0;
    let d = map.get_pixel(x1, h - 1 - y1).0;
    std::array::from_fn(|i| (a[i] * (1.0 - tx) + b[i] * tx) * (1.0 - ty)
        + (c[i] * (1.0 - tx) + d[i] * tx) * ty)
}

fn grid(raw: Value<'_>, source: &Mesh, size: f32, n: usize, remaining: &mut usize) -> Result<Mesh> {
    let [rx, ry] = [raw.int("repeat_x"), raw.int("repeat_y")].map(|v| usize::try_from(v).unwrap_or(0));
    let x = n.checked_mul(rx).context("Ocean grid width")?;
    let y = n.checked_mul(ry).context("Ocean grid height")?;
    let corners = x.checked_mul(y).and_then(|n| n.checked_mul(4)).context("Ocean grid size")?;
    let verts = (x + 1).checked_mul(y + 1).context("Ocean grid size")?;
    ensure!(x != 0 && y != 0 && corners < i32::MAX as usize && verts < i32::MAX as usize, "invalid Ocean grid size");
    charge(remaining, corners.max(verts))?;
    let mut positions = Vec::with_capacity(verts);
    let mut offsets = Vec::with_capacity(corners / 4 + 1);
    let mut indices = Vec::with_capacity(corners);
    let mut uv = Vec::with_capacity(corners);
    let step = size / n as f32;
    let uvstep = 1.0 / n as f32;
    for j in 0..=y {
        for i in 0..=x { positions.push([-size * 0.5 + i as f32 * step, -size * 0.5 + j as f32 * step, 0.0]); }
    }
    for j in 0..y {
        for i in 0..x {
            offsets.push(indices.len() as i32);
            let a = (j * (x + 1) + i) as i32;
            let b = a + (x + 1) as i32;
            indices.extend([a, a + 1, b + 1, b]);
            uv.extend([[i, j], [i + 1, j], [i + 1, j + 1], [i, j + 1]].map(|p| p.map(|i| i as f32 * uvstep)));
        }
    }
    offsets.push(corners as i32);
    let uv = Float2Attribute { name: "UVMap".into(), domain: MeshDomain::Corner, values: uv.into() };
    let mut mesh = Mesh {
        old: source.old, name: source.name.clone(), positions: positions.into(), face_offsets: offsets.into(), corner_verts: indices.into(),
        uvs: uv.values.clone(), uv_maps: vec![uv.clone()], float2_attributes: vec![uv],
        ..Mesh::default()
    };
    stack_geometry::calc_edges(&mut mesh)?;
    Ok(mesh)
}

fn add_color(mesh: &mut Mesh, base: &str, read: impl Fn([f32; 3]) -> [u8; 3]) {
    let base = if base.is_empty() { "Attribute" } else { base };
    let mut name = base.to_owned();
    let mut suffix = 1;
    while mesh.colors.iter().any(|a| a.name == name) || mesh.float2_attributes.iter().any(|a| a.name == name)
        || mesh.layer(&name).is_some()
    {
        name = format!("{base}.{suffix:03}");
        suffix += 1;
    }
    let linear = |p: u8| {
        let p = f32::from(p) / 255.0;
        if p <= 0.04045 { p / 12.92 } else { ((p + 0.055) / 1.055).powf(2.4) }
    };
    let mut bytes = Vec::with_capacity(mesh.corner_verts.len() * 4);
    let values = mesh.corner_verts.iter().map(|&i| {
        let rgb = read(mesh.positions[i as usize]);
        bytes.extend([rgb[0], rgb[1], rgb[2], 255]);
        let [r, g, b] = rgb.map(linear);
        [r, g, b, 1.0]
    }).collect();
    mesh.layers.push(AttributeLayer {
        name: name.clone(), domain: MeshDomain::Corner, data_type: ATTR_BYTE_COLOR,
        single: false, data: bytes.into(),
    });
    mesh.colors.push(ColorAttribute { name, domain: MeshDomain::Corner, values });
}

pub(super) fn apply(file: &Blend<'_>, raw: Value<'_>, mut mesh: Mesh, frame: i32, dir: &Path, remaining: &mut usize) -> Result<Mesh> {
    let size = raw.float("size") * raw.int("spatial_size") as f32;
    let inv = size.recip();
    if !inv.is_finite() { return Ok(mesh); }
    let render = file.evaluation() == ba_blend::scene::InstanceMode::Render;
    let res = raw.int(if render { "resolution" } else { "viewport_resolution" });
    ensure!((1..=1024).contains(&res), "invalid Ocean resolution");
    let res = (res * res) as usize;
    let cached = raw.int("cached") != 0;
    let flags = raw.int("flag");
    let foam_enabled = flags & 1 != 0;
    let spray_enabled = flags & 5 == 5;
    match raw.int("geometry_mode") {
        0 => mesh = grid(raw, &mesh, size, res, remaining)?,
        1 => charge(remaining, mesh.positions.len().max(mesh.corner_verts.len()))?,
        _ => anyhow::bail!("unsupported Ocean geometry mode"),
    }
    let uv = |[x, y, _]: [f32; 3]| (x * inv + 0.5, y * inv + 0.5);
    let foam_name = raw.string("foamlayername");
    let spray_name = raw.string("spraylayername");
    let invert = flags & 8 != 0;
    let chop = raw.float("chop_amount") > 0.0;
    let sample_spray = |[r, _, b]: [f32; 3]| [(r * 255.0) as i32 as u8, 0, (b * 255.0) as i32 as u8];
    let deform = |p: &mut [f32; 3], [x, z, y]: [f32; 3]| {
        p[2] += z;
        if chop { p[0] += x; p[1] += y; }
    };
    if cached {
        let first = raw.int("bakestart") as i32;
        let last = raw.int("bakeend") as i32;
        ensure!(last >= first, "invalid Ocean cache frame range");
        let frame = frame.clamp(first, last);
        let path = raw.string("cachepath");
        let root = dir.join(path.strip_prefix("//").unwrap_or(path));
        let disp = map(&root, "disp", frame)?.context("missing Ocean displacement map")?;
        let read = |map: &image::Rgba32FImage, pos| {
            let (u, v) = uv(pos);
            let [r, g, b, _] = sample(map, u, v, res);
            [r, g, b]
        };
        if foam_enabled && let Some(foam) = map(&root, "foam", frame)? {
            add_color(&mut mesh, foam_name, |p| [(read(&foam, p)[0].clamp(0.0, 1.0) * 255.0) as u8; 3]);
        }
        if spray_enabled && let Some(spray) = map(&root, if invert { "spray_inverse" } else { "spray" }, frame)? {
            add_color(&mut mesh, spray_name, |p| sample_spray(read(&spray, p)));
        }
        for p in &mut mesh.positions { deform(p, read(&disp, *p)); }
    } else {
        use crate::blend_bridge::ocean_simulation::{Ocean, eigen, sample_wave};
        ensure!(raw.int("spatial_size") > 0, "invalid Ocean spatial size");
        let texels = res.checked_mul(res).context("Ocean FFT dimensions")?;
        charge(remaining, texels.saturating_mul(if foam_enabled { 3 } else { 2 }))?;
        let mut plane = vec![[0.0; 3]; texels];
        let mut ocean = Ocean::from_modifier(raw, res);
        ocean.time(raw.float("time"));
        let read = |plane: &[[f32; 3]], pos| {
            let (u, v) = uv(pos);
            sample_wave(res, plane, u, v)
        };
        if foam_enabled {
            ocean.jacobian(&mut plane);
            let coverage = raw.float("foam_coverage");
            add_color(&mut mesh, foam_name, |p| {
                let (j, ..) = eigen(read(&plane, p));
                [((j * -0.005 + coverage).clamp(0.0, 1.0) * 255.0) as u8; 3]
            });
            if spray_enabled {
                add_color(&mut mesh, spray_name, |p| {
                    let (_, plus, minus) = eigen(read(&plane, p));
                    sample_spray(if invert { minus } else { plus })
                });
            }
        }
        ocean.displacement(&mut plane);
        for p in &mut mesh.positions { deform(p, read(&plane, *p)); }
    }
    mesh.normals.clear();
    Ok(mesh)
}
