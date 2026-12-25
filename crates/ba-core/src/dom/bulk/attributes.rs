//! Listing a mesh's attributes.

use super::{
    DOMAIN_CORNER, DOMAIN_EDGE, DOMAIN_FACE, DOMAIN_POINT, DT_BOOL, DT_BYTE_COLOR, DT_FLOAT, MeshAttributeDomain,
    DT_FLOAT_COLOR, DT_FLOAT2, DT_FLOAT3, DT_INT8, DT_INT16_2D, DT_INT32, DT_INT32_2D,
    DT_QUATERNION, Scalar, attr_layout, collect_attrs, mesh_counts, read_attr_floats, read_attr_ints,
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
