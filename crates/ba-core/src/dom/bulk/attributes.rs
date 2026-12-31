//! Listing a mesh's attributes.

use super::{
    DOMAIN_CORNER, DOMAIN_EDGE, DOMAIN_FACE, DOMAIN_POINT, DT_BOOL, DT_BYTE_COLOR, DT_FLOAT, MeshAttributeDomain,
    DT_FLOAT_COLOR, DT_FLOAT2, DT_FLOAT3, DT_INT8, DT_INT16_2D, DT_INT32, DT_INT32_2D,
    DT_QUATERNION, Scalar, attr_layout, collect_attrs, local_payload, mesh_counts, read_attr_floats,
    read_attr_ints,
};
use crate::dom::{Handle, NativeEngine, Result, ShimError};

/// One attribute of a mesh, with Blender's names for its domain and its type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MeshAttributeInfo {
    pub name: String,
    /// `POINT`, `EDGE`, `FACE` or `CORNER`.
    pub domain: &'static str,
    /// `FLOAT`, `INT`, `FLOAT_VECTOR`, `FLOAT_COLOR`, `BYTE_COLOR`, ...
    pub data_type: &'static str,
    /// The elements of its domain the mesh has.
    pub len: usize,
}

/// Typed, flat values read from one stored mesh attribute without an engine edit.
pub enum MeshAttributeColumn {
    Floats(Vec<f32>),
    Ints(Vec<i32>),
}

impl NativeEngine {
    pub fn point_geometry_attribute_new(
        &mut self, h: Handle, name: &str, domain: u64, data_type: i16,
    ) -> Result<()> {
        use ba_blend::mesh::{ATTR_BYTE_COLOR, ATTR_FLOAT_COLOR, ATTR_QUATERNION, attribute_stride};
        let value = self.value(h)?;
        let count = match (value.ty(), domain) {
            ("Curves", 4) => self.curves_curve_count(h)?,
            ("Curves", 0) => self.curves_point_count(h)?,
            ("PointCloud", 0) => usize::try_from(value.int("totpoint"))
                .map_err(|_| ShimError::invalid("negative point count"))?,
            ("GreasePencil", 6) => self.gp_nodes(h, None, ba_blend::grease_pencil::LAYER)?.len(),
            _ => return Err(ShimError::rna_type("invalid attribute domain")),
        };
        let width = attribute_stride(data_type).ok_or_else(|| ShimError::value("invalid attribute type"))?;
        let mut bytes = vec![0; count.checked_mul(width).ok_or_else(|| ShimError::range("attribute too large"))?];
        let endian = self.document().header().endian;
        match data_type {
            ATTR_BYTE_COLOR => bytes.fill(255),
            ATTR_FLOAT_COLOR => bytes.chunks_exact_mut(4).for_each(|f| super::put_f32(endian, f, 1.0)),
            ATTR_QUATERNION => bytes.chunks_exact_mut(width).for_each(|q| super::put_f32(endian, q, 1.0)),
            _ => {}
        }
        self.point_geometry_attribute_write(h, name, data_type as u64, domain, count, bytes)
    }

    pub fn rna_geometry_attribute(
        &self, h: Handle, name: &str,
    ) -> Result<(ba_blend::Value<'_>, usize)> {
        let value = self.value(h)?;
        let geometry = if value.ty() == "Curves" {
            value.field("geometry").ok_or_else(|| ShimError::invalid("missing Curves geometry"))?
        } else {
            value
        };
        let attr = geometry.array("attribute_storage.dna_attributes")
            .take(geometry.int("attribute_storage.dna_attributes_num").max(0) as usize)
            .find(|a| a.string("name") == name)
            .ok_or_else(|| ShimError::missing(format!("attribute '{name}'")))?;
        let count = match (value.ty(), attr.int("domain")) {
            ("Mesh", domain) => match domain {
                DOMAIN_POINT => mesh_counts(value)?.verts,
                DOMAIN_EDGE => mesh_counts(value)?.edges,
                DOMAIN_FACE => mesh_counts(value)?.faces,
                DOMAIN_CORNER => mesh_counts(value)?.corners,
                _ => return Err(ShimError::value("unknown mesh attribute domain")),
            },
            ("Curves", 4) => self.curves_curve_count(h)?,
            ("Curves", 0) => self.curves_point_count(h)?,
            ("PointCloud", 0) => value.int("totpoint").max(0) as usize,
            ("GreasePencil", 6) => self.gp_nodes(h, None, ba_blend::grease_pencil::LAYER)?.len(),
            _ => return Err(ShimError::value("unknown geometry attribute domain")),
        };
        Ok((attr, count))
    }

    /// Patch dense data in place. Only a constant attribute needs expansion for an element write.
    pub fn rna_geometry_attribute_write(
        &mut self, h: Handle, name: &str, index: Option<usize>, mut bytes: Vec<u8>,
    ) -> Result<()> {
        use crate::dom::edit::Key;
        use ba_blend::mesh::attribute_stride;
        self.writable(h)?;
        let (attr, count) = self.rna_geometry_attribute(h, name)?;
        let ty = attr.int("data_type");
        let domain = attr.int("domain");
        let stride = attribute_stride(ty as i16).ok_or_else(|| ShimError::value("unknown attribute type"))?;
        let expected = if let Some(i) = index {
            if i >= count { return Err(ShimError::range("geometry attribute index")); }
            stride
        } else {
            count.checked_mul(stride).ok_or_else(|| ShimError::range("attribute too large"))?
        };
        if bytes.len() != expected { return Err(ShimError::value("wrong attribute buffer length")); }
        if bytes.is_empty() { return Ok(()); }
        let storage = attr.follow("data").ok_or_else(|| ShimError::invalid("missing attribute storage"))?;
        let data = storage.ptr("data");
        let single = attr.int("storage_type") == 1 || storage.int("is_single") != 0;
        if single && count > 1 {
            if let Some(index) = index {
                let previous = storage.data("data").and_then(|b| b.get(..stride))
                    .ok_or_else(|| ShimError::invalid("truncated attribute data"))?;
                if previous == bytes { return Ok(()); }
                let mut dense = previous.repeat(count);
                dense[index * stride..(index + 1) * stride].copy_from_slice(&bytes);
                bytes = dense;
            }
            if self.value(h)?.ty() == "Mesh" {
                let domain = match domain {
                    DOMAIN_POINT => MeshAttributeDomain::Point,
                    DOMAIN_EDGE => MeshAttributeDomain::Edge,
                    DOMAIN_FACE => MeshAttributeDomain::Face,
                    DOMAIN_CORNER => MeshAttributeDomain::Corner,
                    _ => return Err(ShimError::value("unknown mesh attribute domain")),
                };
                return self.mesh_attribute_set_encoded(h, name, domain, ty, false, |_, _| Ok(bytes.into()));
            }
            return self.point_geometry_attribute_write(h, name, ty as u64, domain as u64, count, bytes);
        }
        let offset = index.unwrap_or(0) * stride;
        self.edit(|e| {
            let data_key = Key::data(h.owner(), data);
            let block = e.file.local_block_meta(h.owner(), data)
                .ok_or_else(|| ShimError::invalid("missing attribute data"))?;
            if block.sdna == 0 {
                e.patch_data(data_key, offset, &bytes)
            } else {
                e.bytes_mut(data_key)?.get_mut(offset..offset + bytes.len())
                    .ok_or_else(|| ShimError::invalid("truncated attribute data"))?.copy_from_slice(&bytes);
                Ok(())
            }
        })
    }

    /// Vertex paint needs a color attribute: use the active one, or add a white byte color on
    /// corners, as `ED_mesh_color_ensure` does.
    pub fn mesh_color_ensure(&mut self, h: Handle) -> Result<()> {
        let attributes = self.mesh_attributes(h)?;
        let mesh = self.mesh_and_object(h)?.0;
        let active = mesh.string("active_color_attribute");
        if attributes.iter().any(|a| {
            a.name == active
                && matches!(a.data_type, "FLOAT_COLOR" | "BYTE_COLOR")
                && matches!(a.domain, "POINT" | "CORNER")
        }) {
            return Ok(());
        }
        let mesh_handle = self.handle(crate::dom::edit::Key::id(mesh.old()))?;
        let mut name = String::from("Attribute");
        let mut suffix = 0;
        while attributes.iter().any(|a| a.name == name) {
            suffix += 1;
            name = format!("Attribute.{suffix:03}");
        }
        let count = self.mesh_attribute_domain_count(mesh_handle, MeshAttributeDomain::Corner)?;
        self.mesh_attribute_set(
            mesh_handle,
            &name,
            MeshAttributeDomain::Corner,
            super::MeshAttributeType::ByteColor,
            super::MeshAttributeValues::Bytes(&vec![255; 4 * count]),
        )?;
        self.set_str(mesh_handle, "active_color_attribute", &name)?;
        self.set_str(mesh_handle, "default_color_attribute", &name)
    }

    pub fn mesh_attribute_domain_count(&self, h: Handle, domain: MeshAttributeDomain) -> Result<usize> {
        let (mesh, _) = self.mesh_and_object(h)?;
        Ok(domain.count(&mesh_counts(mesh)?))
    }

    pub fn set_mesh_active_attribute(&mut self, mesh: Handle, name: &str) -> Result<()> {
        self.writable(mesh)?;
        let index = self.mesh_attributes(mesh)?.iter().position(|a| a.name == name)
            .ok_or_else(|| ShimError::missing(format!("attribute {name:?}")))?;
        self.edit(|e| e.int(mesh.key, "attributes_active_index", index as i64))
    }

    pub fn remove_active_mesh_attribute(&mut self, mesh: Handle, name: &str) -> Result<()> {
        let mut index = self.value(mesh)?.int("attributes_active_index");
        if index > 0 { index -= 1; }
        self.mesh_attribute_remove(mesh, name)?;
        let attrs = self.mesh_attributes(mesh)?;
        let selectable = |attr: &MeshAttributeInfo| {
            attr.name != ".reference_index" && ![".corner", ".edge", ".select", ".sculpt", ".hide", ".uv", ".pn."]
                .iter().any(|prefix| attr.name.starts_with(prefix))
        };
        let index = if index < 0 { -1 } else {
            let pivot = (index as usize + 1).min(attrs.len());
            attrs[..pivot].iter().rposition(selectable).or_else(|| {
                attrs[pivot..].iter().position(selectable).map(|position| position + pivot)
            }).map_or(-1, |i| i as i64)
        };
        self.edit(|e| e.int(mesh.key, "attributes_active_index", index))
    }

    /// The attributes a mesh (a Mesh, or an Object using one) stores, in stored order. An
    /// attribute on a domain or of a type Blender has no name for is left out.
    pub fn mesh_attributes(&self, h: Handle) -> Result<Vec<MeshAttributeInfo>> {
        let (mesh, _) = self.mesh_and_object(h)?;
        Self::mesh_attributes_from_data(mesh)
    }

    pub fn mesh_attributes_from_data(mesh: ba_blend::Value<'_>) -> Result<Vec<MeshAttributeInfo>> {
        let counts = mesh_counts(mesh)?;
        Ok(collect_attrs(mesh, &counts)?
            .into_iter()
            .filter_map(|attr| {
                let (domain, len) = match attr.domain {
                    DOMAIN_POINT => ("POINT", counts.verts),
                    DOMAIN_EDGE => ("EDGE", counts.edges),
                    DOMAIN_FACE => ("FACE", counts.faces),
                    DOMAIN_CORNER => ("CORNER", counts.corners),
                    _ => return None,
                };
                let data_type = match attr.data_type {
                    DT_BOOL => "BOOLEAN",
                    DT_INT8 => "INT8",
                    DT_INT16_2D => "INT16_2D",
                    DT_INT32 => "INT",
                    DT_INT32_2D => "INT32_2D",
                    DT_FLOAT => "FLOAT",
                    DT_FLOAT2 => "FLOAT2",
                    DT_FLOAT3 => "FLOAT_VECTOR",
                    8 => "FLOAT4X4",
                    DT_BYTE_COLOR => "BYTE_COLOR",
                    DT_FLOAT_COLOR => "FLOAT_COLOR",
                    DT_QUATERNION => "QUATERNION",
                    12 => "STRING",
                    13 => "FLOAT4",
                    _ => return None,
                };
                Some(MeshAttributeInfo {
                    name: attr.name,
                    domain,
                    data_type,
                    len,
                })
            })
            .collect())
    }

    /// The values of a string attribute (`MStringProperty`: 255 bytes and a length).
    pub fn mesh_string_column(mesh: ba_blend::Value<'_>, name: &str) -> Result<Option<Vec<String>>> {
        let counts = mesh_counts(mesh)?;
        let attrs = collect_attrs(mesh, &counts)?;
        let Some(attr) = attrs.iter().find(|attr| attr.name == name && attr.data_type == 12) else {
            return Ok(None);
        };
        if attr.size == 0 {
            return Ok(Some(Vec::new()));
        }
        let bytes = local_payload(mesh, attr.values_old)?;
        let items = if attr.single { 1 } else { attr.size };
        if items.checked_mul(256).is_none_or(|need| bytes.len() < need) {
            return Err(ShimError::value(format!("truncated attribute '{name}'")));
        }
        Ok(Some((0..attr.size).map(|i| {
            let element = &bytes[if attr.single { 0 } else { i * 256 }..][..256];
            String::from_utf8_lossy(&element[..usize::from(element[255])]).into_owned()
        }).collect()))
    }

    pub fn mesh_attribute_column(mesh: ba_blend::Value<'_>, name: &str) -> Result<Option<MeshAttributeColumn>> {
        let counts = mesh_counts(mesh)?;
        let attrs = collect_attrs(mesh, &counts)?;
        let Some(attr) = attrs.iter().find(|attr| attr.name == name) else { return Ok(None) };
        let Some(layout) = attr_layout(attr.data_type) else { return Ok(None) };
        match layout.scalar {
            Scalar::Float => read_attr_floats(mesh, attr, None, layout.width).map(MeshAttributeColumn::Floats),
            Scalar::Int => read_attr_ints(mesh, attr, None, layout.width).map(MeshAttributeColumn::Ints),
        }.map(Some)
    }
}
