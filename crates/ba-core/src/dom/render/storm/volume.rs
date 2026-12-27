use super::{NativeEngine, Result, ShimError, settings::Options};
use crate::{blend_bridge::{BlendSidecar, storm_volume_bytes}, dom::Kind, scene};
use ba_manta::cache::vdb::{ScalarTexture, scalar_texture};
use ba_scene_graph::{Id, Snapshot};
use glam::{Mat4, Vec4};
use std::path::Path;

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Zeroable, bytemuck::Pod)]
pub(super) struct Field {
    to_index: [[f32; 4]; 4],
    index_min: [f32; 4],
    index_max: [f32; 4],
    grid: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Zeroable, bytemuck::Pod)]
pub(super) struct Volume {
    density: Field,
    emission: Field,
    steps: [f32; 4],
}

#[derive(Default)]
pub(super) struct Fields {
    pub volumes: Vec<Volume>,
    pub voxels: Vec<f32>,
}

impl Fields {
    fn field(&mut self, grid: Option<ScalarTexture>, to_world: Mat4, spacing: &mut f32) -> Result<Field> {
        let Some(mut grid) = grid else { return Ok(bytemuck::Zeroable::zeroed()); };
        let index_to_object = Mat4::from_cols_array_2d(&grid.index_to_local);
        let to_index = (to_world * index_to_object).inverse();
        if !to_index.is_finite() { return Ok(bytemuck::Zeroable::zeroed()); }
        let voxel = [index_to_object.x_axis, index_to_object.y_axis, index_to_object.z_axis]
            .iter().map(|p| p.truncate().length()).fold(f32::INFINITY, f32::min);
        *spacing = spacing.min(voxel * grid.stride as f32);
        // The proxy uses the active center-to-center bounds, not half-voxel padding.
        let origin = grid.origin.map(|v| v as f32);
        let maximum = grid.maximum.map(|v| v as f32);
        let [w,h,d] = grid.dimensions;
        let offset = u32::try_from(self.voxels.len()).map_err(|_| ShimError::range("Storm volume field offset"))?;
        self.voxels.append(&mut grid.data);
        Ok(Field { to_index: to_index.to_cols_array_2d(), index_min: [origin[0],origin[1],origin[2],0.],
            index_max: [maximum[0],maximum[1],maximum[2],0.], grid: [w as u32,h as u32,d as u32,offset] })
    }

    fn read(&mut self, bytes: &[u8], transform: Mat4, options: &Options) -> Result<()> {
        let inverse = transform.inverse();
        let scale = [inverse.x_axis, inverse.y_axis, inverse.z_axis].iter().map(|p| p.truncate().length()).fold(0., f32::max);
        if !scale.is_finite() || scale <= 0. { return Ok(()); }
        let mut spacing = f32::INFINITY;
        let density = self.field(scalar_texture(bytes,"density",options.field_bytes)?,transform,&mut spacing)?;
        let emission = self.field(scalar_texture(bytes,"emission",options.field_bytes)?,transform,&mut spacing)?;
        let half = 0.5 * spacing / scale;
        let step = options.step * half;
        if half.is_finite() && step.is_finite() && step > 0. {
            self.volumes.push(Volume { density, emission, steps: [step,options.light_step * half,0.,0.] });
        }
        Ok(())
    }
}

fn pose(t: [f32; 12]) -> Mat4 {
    Mat4::from_cols(Vec4::new(t[0],t[4],t[8],0.), Vec4::new(t[1],t[5],t[9],0.),
        Vec4::new(t[2],t[6],t[10],0.), Vec4::new(t[3],t[7],t[11],1.))
}
fn payload(data: &[u8]) -> Option<(&str, u32, Mat4, &[u8])> {
    if !data.starts_with(b"BAVDB002") { return None; }
    let split = |offset: usize| data.get(offset..offset+4).map(|v| u32::from_le_bytes(v.try_into().unwrap()));
    let visible = split(64)?;
    let raw = data.get(68..116)?;
    let t = pose(std::array::from_fn(|i| f32::from_le_bytes(raw[i*4..][..4].try_into().unwrap())));
    let name_len = split(116)? as usize;
    let name = std::str::from_utf8(data.get(120..120+name_len)?).ok()?;
    let skip_velocity = 120+name_len+4+split(120+name_len)? as usize;
    let size = split(skip_velocity)? as usize;
    Some((name, visible, t, data.get(skip_velocity+4..skip_velocity+4+size)?))
}

pub(super) fn collect(engine: &NativeEngine, snapshot: &Snapshot, sidecar: &BlendSidecar, options: &Options,
    viewport: bool, cancelled: &mut impl FnMut() -> bool,
) -> Result<Fields> {
    let mut fields = Fields::default();
    if options.field_bytes == 0 || options.step <= 0. {
        return Ok(fields);
    }
    let mut staged = rustc_hash::FxHashSet::default();
    for id in scene::ids(snapshot,snapshot.root_record().assets) {
        if let Some((name, visibility, transform, vdb)) = snapshot.asset(id).and_then(payload) && visibility & 1 != 0 {
            if cancelled() { return Err(ShimError::value("render cancelled")); }
            staged.insert(name);
            fields.read(vdb, transform, options)?;
        }
    }
    if sidecar.blend().ids("VO").next().is_none() { return Ok(fields); }
    let file = engine.file_path();
    let base = Path::new(&file).parent().unwrap_or(Path::new("."));
    let layer = engine.value(engine.view_layer()?)?;
    let visible = if viewport { 1 << 6 } else { 1 << 7 };
    for item in layer.list("object_bases").filter(|item| item.int("flag")&visible!=0) {
        let Some(object) = item.follow("object") else { continue; };
        let Some(data) = object.follow("data").filter(|v| v.ty() == "Volume") else { continue; };
        if staged.contains(object.id_name()) { continue; }
        let id: Id = sidecar.object_key(object.old());
        let transform = match snapshot.entity(id) {
            Some(entity) if entity.visibility&1==0 => continue,
            Some(entity) => pose(entity.transform),
            None => {
                let handle = engine.find(Kind::Object,object.id_name())?;
                Mat4::from_cols_array(&engine.object_world_matrix(handle)?)
            }
        };
        if cancelled() { return Err(ShimError::value("render cancelled")); }
        if let Some(bytes) = storm_volume_bytes(base, data, snapshot.root_record().frame, usize::MAX) {
            fields.read(&bytes,transform,options)?;
        }
    }
    Ok(fields)
}
