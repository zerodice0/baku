use super::{Frame, Interp, SplatAttrs, Value, charge, gn_import_obj};
use super::mesh_nodes::{Data, Domain, Geo, Storage, hidden_name};
use crate::ply::{self, PlyData, Splat};
use anyhow::{Result, ensure};
use ba_blend::mesh::{ATTR_FLOAT4, ATTR_QUATERNION, AttributeLayer, MeshDomain};
use ba_blend::strands::{PointAttrValues, PointCloudData};
use std::{io::Read, rc::Rc};

fn cloud(positions: Vec<[f32; 3]>) -> Geo {
    Geo { positions, cloud: true, gaussian: true, complete: true, ..Geo::default() }
}

fn set_four(geo: &mut Geo, name: &str, dtype: i16, col: &[[f32; 4]]) {
    for i in 0..4 {
        geo.set_attr(&hidden_name(name, dtype, i), Domain::Point,
            Data::Float(col.iter().map(|value| value[i]).collect()), Storage::Array);
    }
}

fn from_splat(splat: Splat) -> Geo {
    let mut geo = cloud(splat.positions);
    geo.set_attr("scale", Domain::Point, Data::Vector(splat.scales), Storage::Array);
    set_four(&mut geo, "radiance:base", ATTR_FLOAT4, &splat.base);
    set_four(&mut geo, "rotation", ATTR_QUATERNION, &splat.rotations);
    for (i, col) in splat.harmonics.into_iter().enumerate() {
        geo.set_attr(&format!("radiance:sh_{i}"), Domain::Point, Data::Vector(col), Storage::Array);
    }
    for (name, col) in splat.custom {
        geo.set_attr(&name, Domain::Point, Data::Float(col), Storage::Array);
    }
    geo
}

pub(super) fn from_cloud(data: PointCloudData) -> Geo {
    let mut geo = cloud(data.positions);
    for (name, column) in data.attrs {
        let value = match column {
            PointAttrValues::Float(values) => Data::Float(values),
            PointAttrValues::Float3(values) => Data::Vector(values),
            PointAttrValues::Int(values) => Data::Int(values),
            PointAttrValues::Float4(values) => {
                let dtype = if name == "rotation" { ATTR_QUATERNION } else { ATTR_FLOAT4 };
                set_four(&mut geo, &name, dtype, &values);
                continue;
            }
        };
        geo.set_attr(&name, Domain::Point, value, Storage::Array);
    }
    geo
}

pub(super) fn splat_attributes(geo: &Geo) -> SplatAttrs {
    let mut out = Vec::new();
    for (name, dtype) in [("radiance:base", ATTR_FLOAT4), ("rotation", ATTR_QUATERNION)] {
        if let Some(col) = geo.four_float_attribute(name, dtype) {
            out.push((name.into(), PointAttrValues::Float4(col)));
        }
    }
    for attr in &geo.attrs {
        if attr.domain != Domain::Point || attr.name.starts_with('.') || attr.name == "position" {
            continue;
        }
        let column = match &attr.data {
            Data::Float(values) => PointAttrValues::Float(values.clone()),
            Data::Vector(values) => PointAttrValues::Float3(values.clone()),
            _ => continue,
        };
        out.push((attr.name.clone(), column));
    }
    out
}

fn mesh(data: PlyData) -> Result<Geo> {
    let mut geo = Geo {
        positions: data.positions,
        corner_verts: data.corners.into_iter().map(|i| i as i32).collect(),
        face_offsets: data.face_offsets.into_iter().map(|i| i as i32).collect(),
        complete: true,
        ..Geo::default()
    };
    gn_import_obj::edges(&mut geo, data.edges.into_iter().map(|[a, b]| [a as i32, b as i32]));
    if !data.uvs.is_empty() && !geo.corner_verts.is_empty() {
        let uv = geo.corner_verts.iter().map(|&i| {
            let [u, v] = data.uvs[i as usize];
            [u, v, 0.]
        }).collect();
        geo.active_uv = Some("UVMap".into());
        geo.set_attr(".ba_uv.UVMap", Domain::Corner, Data::Vector(uv), Storage::Array);
    }
    if !data.normals.is_empty() {
        if geo.corner_verts.is_empty() {
            geo.set_attr("normal", Domain::Point, Data::Vector(data.normals), Storage::Array);
        } else {
            let normals = geo.corner_verts.iter().map(|&i| data.normals[i as usize]).collect();
            geo.custom_normals = true;
            geo.set_attr("custom_normal", Domain::Corner, Data::Vector(normals), Storage::Array);
        }
    }
    if !data.colors.is_empty() {
        geo.set_attr(".ba_col_rgb.Col", Domain::Point,
            Data::Vector(data.colors.iter().map(|&[r, g, b, _]| [r, g, b]).collect()), Storage::Array);
        geo.set_attr(".ba_col_a.Col", Domain::Point,
            Data::Float(data.colors.into_iter().map(|v| v[3]).collect()), Storage::Array);
    }
    for (name, values) in data.custom {
        geo.set_attr(&name, Domain::Point, Data::Float(values), Storage::Array);
    }
    geo.check()?;
    Ok(geo)
}

impl Interp<'_, '_> {
    pub(super) fn import_points(&mut self, frame: &Rc<Frame>, index: usize, spz: bool) -> Result<Value> {
        let input = self.text(frame, index, "Path")?;
        if input.is_empty() { return Ok(Value::Geo(None)); }
        let path = self.geometry_path(&input)?;
        let key = (path, spz);
        if let Some(geo) = self.point_imports.get(&key) {
            return Ok(Value::Geo(Some(geo.clone())));
        }
        let file = self.open_geometry(&key.0)?;
        let limit = self.remaining.saturating_mul(48);
        let geo = if spz {
            let data = crate::spz::read_geometry(file, limit as u64)?;
            let layers: Vec<_> = data.custom.into_iter().map(|(name, dtype, bytes)| {
                AttributeLayer { name, domain: MeshDomain::Point, data_type: dtype as i16,
                    single: false, data: bytes.into() }
            }).collect();
            let mut geo = from_splat(Splat { positions: data.positions, base: data.base,
                scales: data.scales, rotations: data.rotations, harmonics: data.harmonics, custom: Vec::new() });
            geo.encode_layers(&layers);
            geo
        } else {
            let mut bytes = Vec::new();
            file.take((limit as u64).saturating_add(1)).read_to_end(&mut bytes)?;
            ensure!(bytes.len() <= limit, "PLY exceeds the evaluation work limit");
            charge(self.remaining, bytes.len().div_ceil(48))?;
            let data = ply::read(&bytes, ply::ColorMode::Srgb).map_err(anyhow::Error::msg)?;
            match data.into_splat() {
                Ok(splat) => from_splat(splat),
                Err(data) => mesh(data)?,
            }
        };
        charge(self.remaining, geo.size())?;
        let geo = Rc::new(geo);
        self.point_imports.insert(key, geo.clone());
        Ok(Value::Geo(Some(geo)))
    }
}
