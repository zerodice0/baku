use super::{Mesh, Object, charge, mesh_nodes::Geo, nodes_mesh::gn_volume::{FloatGrid, VolumeComponent, VolumeGeo}, stack_geometry};
use super::{nodes_mesh::simzone::volume_limit, super::surface::volume_grid::{EvaluatedVolume,read_vdb}};
use crate::dom::eval::fluid_cache::Playback;
use anyhow::Result;
use ba_manta::{Surface, cache::{read_raw_scalar,read_scalar_bounded}};
use glam::{Mat4, Vec3};
use std::{fs,rc::Rc};

pub(in crate::blend_bridge) enum Stage {
    Keep,
    Mesh(Mesh),
    Grids(Geo),
    Volume(EvaluatedVolume),
}

pub(in crate::blend_bridge) fn load(file: &ba_blend::Blend<'_>, cache:&Playback, domain:ba_blend::Value<'_>, source:&Mesh, object:&Object, remaining:&mut usize)->Result<Stage> {
    let c=&cache.config;
    let bounds=[Vec3::from_array(c.p0),Vec3::from_array(c.p1)];
    let span=bounds[1]-bounds[0];
    let cell=span/Vec3::from_array(c.base_dims.map(|v|v as f32));
    let matrix=Mat4::from_cols_array(&c.matrix);
    let scale=Vec3::new(matrix.x_axis.truncate().length(),matrix.y_axis.truncate().length(),matrix.z_axis.truncate().length());
    let world_size=(span*scale).max_element();
    if cell.min_element()<=0. || world_size<=0. || scale.min_element()<=0. {return Ok(Stage::Keep);}
    if domain.int("type")!=0 {
        if domain.int("flags")&(1<<9)==0 {return Ok(Stage::Keep);}
        let packed=cache.path("mesh","fluid_mesh","bobj.gz");
        let packed=if packed.is_file(){packed}else{cache.path("mesh","lMesh","bobj.gz")};
        let surface=if packed.is_file() {Surface::read_bobj(&packed)?} else {
            let path=cache.path("mesh","fluid_mesh","obj");
            let path=if path.is_file(){path}else{cache.path("mesh","lMesh","obj")};
            match fs::read_to_string(path) {
                Ok(s)=>Surface::read_obj(&s)?,
                Err(e) if e.kind()==std::io::ErrorKind::NotFound => return Ok(Stage::Keep),
                Err(e)=>return Err(e.into()),
            }
        };
        if surface.triangles.is_empty(){return Ok(Stage::Mesh(Mesh{face_offsets:vec![0].into(),..Default::default()}));}
        let n=surface.triangles.len();
        charge(remaining,n.saturating_mul(3).max(surface.positions.len()))?;
        let factor=(cell*Vec3::from_array(c.dims.map(|n|n as f32))*scale).max_element()/scale;
        let center=(bounds[0]+bounds[1])*0.5;
        let mut mesh=Mesh {
            old: source.old,
            name:source.name.clone(),
            positions:surface.positions.into_iter().map(|p|(center+Vec3::from_array(p)*factor).to_array()).collect(),
            normals:surface.normals.into(),
            face_offsets:(0..=n).map(|i|i32::try_from(i*3)).collect::<std::result::Result<_,_>>()?,
            corner_verts:surface.triangles.into_iter().flatten().map(|i|i32::try_from(i)).collect::<std::result::Result<_,_>>()?,
            material_indices:vec![source.material_indices.first().copied().unwrap_or(0);n].into(),
            sharp_face:vec![source.sharp_face.first().copied().unwrap_or(false);n].into(),
            ..Default::default()
        };
        if domain.int("flags") & (1 << 11) != 0 {
            let ext = if domain.int("cache_data_format") == 4 { "raw" } else { "uni" };
            let path = cache.path("mesh", "lVelMesh", ext);
            match ba_manta::cache::read_mesh_velocity(&path, mesh.positions.len()) {
                Ok(velocities) => {
                    let scale = c.dx * super::cache_geometry::saved_fps(file) as f32 / 2.5;
                    super::set_mesh_velocity(&mut mesh, velocities.into_iter().map(|v| v.map(|x| x * scale)));
                }
                Err(e) if matches!(e.kind(), std::io::ErrorKind::NotFound
                    | std::io::ErrorKind::InvalidData | std::io::ErrorKind::UnexpectedEof) => {}
                Err(e) => return Err(e.into()),
            }
        }
        stack_geometry::edges(&mut mesh)?;
        return Ok(Stage::Mesh(mesh));
    }
    let slot=source.material_indices.first().copied().unwrap_or(0).max(0) as usize;
    let material=object.material_slots.get(slot).map_or(0,|m|m.material);
    let local_origin=bounds[0]+cell*(Vec3::from_array(c.min.map(|x|x as f32))+Vec3::splat(0.5));
    let high=domain.int("flags")&2!=0;
    let format=cache.volume_format(domain,false);
    let noise_format=cache.volume_format(domain,true);
    let extension=|format|match format {2=>"vdb",4=>"raw",_=>"uni"};
    let clipping=domain.float("clipping").max(0.);
    let velocity_scale = domain.float("velocity_scale");
    let noise=cache.path("noise",if noise_format==2 {"fluid_noise"}else{"density_noise"},extension(noise_format));
    let use_noise=high && noise.is_file();
    if format==2 && !use_noise {
        let vdb=cache.path("data","fluid_data","vdb");
        if let Some(bytes)=read_vdb(&vdb,volume_limit(*remaining)) {
            charge(remaining,bytes.len().div_ceil(12))?;
            let local_transform=Mat4::from_translation(local_origin)*Mat4::from_scale(cell/(world_size*c.dx));
            return Ok(Stage::Volume(EvaluatedVolume {
                payload:bytes.into(), local_transform, material, clipping,
                velocity_per_second:Some(velocity_scale),
            }));
        }
    }
    let base=cache.path("data","fluid_data","vdb");
    let archive=(format==2 && base.is_file()).then(||ba_manta::cache::vdb::Archive::open(&base)).transpose()?;
    let high_archive=(noise_format==2 && use_noise).then(||ba_manta::cache::vdb::Archive::open(&noise)).transpose()?;
    let high_scale=domain.int("noise_scale").max(1) as usize;
    let high_dims=c.dims.map(|n|n.saturating_mul(high_scale));
    let channels=[("density","density",Some("density_noise")),("temperature","heat",None),("flame","flame",Some("flame_noise")),
        ("color_r","color_r",Some("color_r_noise")),("color_g","color_g",Some("color_g_noise")),("color_b","color_b",Some("color_b_noise"))];
    let read_column=|layer,channel,dims,budget,format| {
        let path=cache.path(layer,channel,extension(format));
        if format==4 {read_raw_scalar(&path,dims,budget)}else{read_scalar_bounded(&path,budget)}
    };
    let mut volume=VolumeGeo { render_clipping: clipping, ..VolumeGeo::default() };
    for (name,base_name,high_name) in channels {
        let size=|d:[usize;3]|d.into_iter().fold(1usize,usize::saturating_mul);
        let hi=if let Some(channel)=high_name.filter(|_|use_noise) {
            if let Some(vdb)=&high_archive {
                if size(high_dims)>*remaining {charge(remaining,size(high_dims))?;}
                vdb.scalar(channel,high_dims)?.map(|v|(high_dims,v))
            } else {
                match read_column("noise",channel,high_dims,*remaining,noise_format) {
                    Ok(f)=>Some(f),
                    Err(e) if e.kind()==std::io::ErrorKind::NotFound=>None,
                    Err(e)=>return Err(e.into()),
                }
            }
        }else{None};
        let found=if hi.is_some(){hi}else if let Some(vdb)=&archive {
            if size(c.dims)>*remaining {charge(remaining,size(c.dims))?;}
            let values=vdb.scalar(name,c.dims)?;
            let values=if values.is_none() && name!=base_name {vdb.scalar(base_name,c.dims)?}else{values};
            values.map(|v|(c.dims,v))
        } else {
            match read_column("data",base_name,c.dims,*remaining,format) {
                Ok(f)=>Some(f),
                Err(e) if e.kind()==std::io::ErrorKind::NotFound=>None,
                Err(e)=>return Err(e.into()),
            }
        };
        let Some((dims,values))=found else {continue;};
        charge(remaining,values.len())?;
        let factor=Vec3::from_array(c.dims.map(|x|x as f32))/Vec3::from_array(dims.map(|x|x as f32));
        let spacing=cell*factor;
        let transform=Mat4::from_translation(local_origin+0.5*(spacing-cell))*Mat4::from_scale(spacing);
        let active=values.iter().map(|&x|x!=0.).collect();
        volume.grids.push((name.into(),Rc::new(FloatGrid{dims,origin_ijk:[0;3],transform,background:0.,is_sdf:false,values,active,tiles:Vec::new()})));
    }
    if volume.grids.is_empty() { return Ok(Stage::Keep); }
    if velocity_scale != 0. && super::cache_geometry::reads_cache_velocity(file) {
        use ba_manta::cache::{read_raw_vector, read_vector_bounded};
        let dims = c.dims;
        let count = dims.into_iter().fold(1usize, usize::saturating_mul);
        if let Some(v) = archive.as_ref() {
            if count.saturating_mul(3) > *remaining { charge(remaining, count.saturating_mul(3))?; }
            if let Some(vel) = v.vector("velocity", dims)? {
                pack_volume_velocity(&mut volume, dims, cell, local_origin, velocity_scale, &vel, remaining)?;
            }
        } else {
            let path = cache.path("data", "vel", extension(format));
            if path.is_file() {
                if count.saturating_mul(3) > *remaining { charge(remaining, count.saturating_mul(3))?; }
                let (stored, vel) = if format==4 { read_raw_vector(&path, dims)? }
                    else { read_vector_bounded(&path, count)? };
                anyhow::ensure!(stored == dims, "smoke velocity differs from cached domain resolution");
                pack_volume_velocity(&mut volume, dims, cell, local_origin, velocity_scale, &vel, remaining)?;
            }
        }
    }
    Ok(Stage::Grids(Geo { complete: true, materials: vec![material],
        volume: Some(VolumeComponent::Grids(volume)), ..Geo::default() }))
}

fn pack_volume_velocity(volume: &mut VolumeGeo, dims: [usize; 3], cell: Vec3, origin: Vec3,
    scale: f32, velocities: &[[f32; 3]], remaining: &mut usize) -> Result<()> {
    charge(remaining, velocities.len().saturating_mul(3))?;
    let transform = Mat4::from_translation(origin) * Mat4::from_scale(cell);
    for (axis, name) in ["velocity_x", "velocity_y", "velocity_z"].into_iter().enumerate() {
        let mut values = Vec::with_capacity(velocities.len());
        let mut active = Vec::with_capacity(velocities.len());
        for v in velocities {
            // Cycles merges the three scalar channels into the standard vector grid.
            active.push(v.iter().any(|&x| x != 0.));
            values.push(v[axis]);
        }
        volume.grids.push((name.into(), Rc::new(FloatGrid {
            dims, origin_ijk: [0; 3], transform, background: 0., is_sdf: false, values, active, tiles: Vec::new(),
        })));
    }
    volume.render_velocity_scale = Some(scale);
    Ok(())
}
