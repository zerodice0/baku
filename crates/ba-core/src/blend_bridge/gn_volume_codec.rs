//! Sparse transport for calculated float grids. The Cycles worker materializes these
//! rows as OpenVDB. Bake also retains non-background values of inactive SDF voxels.
use super::{gn_volume::{FloatGrid,VolumeGeo}, *};

const MAGIC: &[u8;8] = b"BAGRD001";
const MIN_HEADER: usize = 4 + 4 + 3*4 + 3*4 + 4 + 16*4 + 2*4;

fn size(dims: [usize;3], origin: [i32;3]) -> Result<usize> {
    let mut size = 1u32;
    for (n,start) in dims.into_iter().zip(origin) {
        let n = i32::try_from(n)?;
        ensure!(i64::from(start)+i64::from(n)-1 <= i64::from(i32::MAX),"invalid grid bounds");
        size = size.checked_mul(n as u32).context("grid dimensions exceed sparse index range")?;
    }
    Ok(size as usize)
}

fn validate_transform(m: Mat4) -> Result<()> {
    ensure!(m.is_finite() && m.w_axis.w == 1.0 && m.x_axis.w == 0.0 && m.y_axis.w == 0.0 && m.z_axis.w == 0.0
        && m.inverse().is_finite(),"invalid affine grid transform");
    Ok(())
}

pub(in crate::blend_bridge) fn encode(volume: &VolumeGeo, inactive: bool, limit: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::from(*MAGIC);
    bytes.extend(u32::try_from(volume.grids.len())?.to_le_bytes());
    let mut names = HashSet::new();
    for (name,g) in &volume.grids {
        ensure!(!name.is_empty() && !name.contains('\0') && names.insert(name),"invalid grid name");
        let len = size(g.dims,g.origin_ijk)?;
        validate_transform(g.transform)?;
        ensure!(g.background.is_finite() && g.values.len()==len && g.active.len()==len,"invalid grid samples");
        let on = g.active.iter().filter(|&&a|a).count();
        let off = if inactive { g.active.iter().zip(&g.values).filter(|&(&a,&v)| !a && v!=g.background).count() } else { 0 };
        let exact = MIN_HEADER.checked_add(name.len()).and_then(|s| (on+off).checked_mul(8).and_then(|n|s.checked_add(n)))
            .context("grid asset length overflow")?;
        ensure!(exact <= limit.saturating_sub(bytes.len()),"grid asset exceeds byte budget");
        bytes.try_reserve(exact)?;
        bytes.extend(u32::try_from(name.len())?.to_le_bytes());
        bytes.extend(name.as_bytes());
        bytes.extend(u32::from(g.is_sdf).to_le_bytes());
        for n in g.origin_ijk { bytes.extend(n.to_le_bytes()); }
        for n in g.dims { bytes.extend((n as u32).to_le_bytes()); }
        bytes.extend(g.background.to_le_bytes());
        for n in g.transform.to_cols_array() { bytes.extend(n.to_le_bytes()); }
        for (count, active) in [(on,true),(off,false)] {
            bytes.extend((count as u32).to_le_bytes());
            if count == 0 { continue; }
            for (i,(&a,&v)) in g.active.iter().zip(&g.values).enumerate() {
                if a != active || !a && v == g.background {continue;}
                ensure!(v.is_finite(),"nonfinite grid sample");
                bytes.extend((i as u32).to_le_bytes());
                bytes.extend(v.to_le_bytes());
            }
        }
    }
    Ok(bytes)
}

pub(super) fn contains_volume(geo: &Geo) -> bool {
    geo.volume.is_some() || geo.components.iter().any(|g|g.volume.is_some()) ||
        geo.instances.as_ref().is_some_and(|instances| {
            instances.references.iter().flatten().any(|g|contains_volume(g))
        })
}

pub(in crate::blend_bridge::eval) fn render_outputs(
    geo: &Geo, budget: &mut usize,
) -> Result<Vec<super::super::super::surface::volume_grid::EvaluatedVolume>> {
    use super::super::super::surface::volume_grid::EvaluatedVolume;
    use gn_volume::VolumeComponent;
    fn visit(
        geo: &Geo, transform: Mat4, depth: usize, budget: &mut usize,
        encoded: &mut HashMap<*const VolumeComponent,std::sync::Arc<[u8]>>,
        output: &mut Vec<EvaluatedVolume>,
        instance: bool,
    ) -> Result<()> {
        ensure!(depth <= 64,"volume instance nesting exceeds 64 levels");
        charge(budget,1)?;
        if instance {
            ensure!(
                (geo.volume.is_some() || !simzone_components::has_component(geo))
                    && geo.components.iter().all(|g| g.volume.is_some()),
                "mixed volume and non-volume instance references require Realize Instances"
            );
        }
        if let Some(volume) = &geo.volume {
            let payload = if let Some(bytes) = encoded.get(&(volume as *const VolumeComponent)) {
                bytes.clone()
            } else {
                let bytes: std::sync::Arc<[u8]> = match volume {
                    VolumeComponent::Archive { bytes,.. } => bytes.clone(),
                    VolumeComponent::Grids(grids) => encode(grids,false,simzone::volume_limit(*budget))?.into(),
                };
                charge(budget,bytes.len().div_ceil(12))?;
                encoded.insert(volume,bytes.clone());
                bytes
            };
            output.push(EvaluatedVolume {
                payload,local_transform:transform,material:geo.materials.first().copied().unwrap_or(0),
            });
        }
        for component in &geo.components {
            visit(component,transform,depth,budget,encoded,output,instance)?;
        }
        if let Some(instances) = &geo.instances {
            for (&handle,&local) in instances.handles.iter().zip(&instances.transforms) {
                if let Some(part) = instances.references.get(handle as usize).and_then(Option::as_ref) {
                    visit(part,transform*local,depth+1,budget,encoded,output,true)?;
                }
            }
        }
        Ok(())
    }
    let mut result = Vec::new();
    if contains_volume(geo) {
        visit(geo,Mat4::IDENTITY,0,budget,&mut HashMap::new(),&mut result,false)?;
    }
    Ok(result)
}

struct Reader<'a>(&'a [u8]);
impl<'a> Reader<'a> {
    fn take(&mut self,n:usize) -> Result<&'a [u8]> {
        let (value,tail) = self.0.split_at_checked(n).context("truncated grid asset")?;
        self.0=tail;
        Ok(value)
    }
    fn u32(&mut self) -> Result<u32> { Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap())) }
    fn f32(&mut self) -> Result<f32> {
        let v = f32::from_bits(self.u32()?);
        ensure!(v.is_finite(),"nonfinite grid asset scalar");
        Ok(v)
    }
    fn rows(&mut self,len:usize) -> Result<&'a [u8]> {
        let count=self.u32()? as usize;
        ensure!(count<=len && count<=self.0.len()/8,"invalid generated grid voxel count");
        self.take(count*8)
    }
}

pub(super) fn decode(bytes: &[u8], budget: &mut usize) -> Result<VolumeGeo> {
    let mut r=Reader(bytes);
    ensure!(r.take(MAGIC.len())? == MAGIC,"invalid generated grid magic");
    let count=r.u32()? as usize;
    ensure!(count<=r.0.len()/MIN_HEADER,"invalid generated grid count");
    let mut names = HashSet::new();
    let mut out=VolumeGeo::default();
    for _ in 0..count {
        let n=r.u32()? as usize;
        let name=std::str::from_utf8(r.take(n)?)?;
        ensure!(!name.is_empty() && !name.contains('\0') && names.insert(name),"invalid grid name");
        let flags=r.u32()?;
        ensure!(flags<=1,"unsupported generated grid flags");
        let origin_ijk=[r.u32()? as i32,r.u32()? as i32,r.u32()? as i32];
        let dims=[r.u32()? as usize,r.u32()? as usize,r.u32()? as usize];
        let len=size(dims,origin_ijk)?;
        let background=r.f32()?;
        let mut matrix=[0.0;16];
        for v in &mut matrix { *v=r.f32()?; }
        let transform=Mat4::from_cols_array(&matrix);
        validate_transform(transform)?;
        let (on,off)=(r.rows(len)?,r.rows(len)?);
        charge(budget,len.max(1))?;
        let mut values=vec![background;len];
        let mut active=vec![false;len];
        for (rows,is_active) in [(on,true),(off,false)] {
            let mut prev=None;
            for row in rows.chunks_exact(8) {
                let mut row=Reader(row);
                let i=row.u32()? as usize;
                ensure!(i<len && prev.is_none_or(|p|i>p) && !active[i],"invalid generated grid voxel index");
                let v=row.f32()?;
                values[i]=v;
                active[i]=is_active;
                prev=Some(i);
            }
        }
        out.grids.push((name.to_owned(),Rc::new(FloatGrid { dims,origin_ijk,transform,background,is_sdf:flags==1,values,active })));
    }
    ensure!(r.0.is_empty(),"unexpected trailing generated grid data");
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sparse_grid_round_trip_keeps_inactive_sdf_and_checks_bounds() {
        let g=FloatGrid {
            dims:[3,1,1],origin_ijk:[-1,4,0],transform:Mat4::from_translation(Vec3::Y),
            background:3.0,is_sdf:true,values:vec![-3.0,0.0,3.0],active:vec![false,true,false],
        };
        let volume=VolumeGeo::single("surface",g);
        let bake=encode(&volume,true,1000).unwrap();
        assert_eq!(decode(&bake,&mut 3).unwrap(),volume);
        let render=encode(&volume,false,1000).unwrap();
        let grid=decode(&render,&mut 3).unwrap().get("surface").unwrap();
        assert_eq!(grid.values,[3.0,0.0,3.0]);
        assert!(decode(&bake[..bake.len()-1],&mut 3).is_err());
        assert!(decode(&bake,&mut 2).is_err());
        let mut nonfinite=bake;
        let component=12+4+"surface".len()+4+3*4+3*4+4;
        nonfinite[component..component+4].copy_from_slice(&f32::NAN.to_le_bytes());
        assert!(decode(&nonfinite,&mut 3).is_err());
    }
}
