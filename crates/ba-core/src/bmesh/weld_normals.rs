//! `BM_custom_loop_normals_{to,from}_vector_layer`: unpack corner normals before
//! topology changes and encode them into the result's smooth fans.
use super::{Mesh, attrs::{AttrElem, CornerDomainAttr, EdgeDomainAttr}, key};
use anyhow::{Context, Result};
use rustc_hash::FxHashMap;

const PACKED: &str = "custom_normal";
/// Transient float3 layer holding the decoded normals.
const VECTORS: &str = "__weld_normal";

impl Mesh {
    fn corner_polygons(&self) -> Result<ba_blend::mesh::Mesh> {
        let rows: FxHashMap<_, _> = self.edges.iter().enumerate().map(|(i, &[a, b])| (key(a, b), i as i32)).collect();
        let sharp = self.attrs.edge_attrs.iter().find(|a| a.name == "sharp_edge");
        let mut out = ba_blend::mesh::Mesh {
            positions: self.positions.iter().map(|p| p.to_array()).collect(),
            edges: self.edges.iter().map(|edge| edge.map(|v| v as i32)).collect(),
            sharp_edge: self
                .edges
                .iter()
                .map(|&[a, b]| sharp.is_some_and(|s| s.values.get(&key(a, b)) == Some(&AttrElem::Bool(true))))
                .collect(),
            face_offsets: vec![0].into(),
            ..Default::default()
        };
        for face in &self.faces {
            for (p, q) in face.pairs() {
                out.corner_verts.push(p.vertex as i32);
                out.corner_edges.push(*rows.get(&key(p.vertex, q.vertex)).context("face side without an edge")?);
            }
            out.face_offsets.push(out.corner_verts.len() as i32);
            out.sharp_face.push(!face.smooth);
        }
        Ok(out)
    }

    pub fn has_packed_custom_normals(&self) -> bool {
        self.attrs.corner_attrs.iter().any(|a| a.name == PACKED && matches!(a.default, AttrElem::Int16_2(_)))
    }

    /// Returns the packed layer for operations that leave part of the mesh unchanged.
    pub(crate) fn normals_to_vectors(&mut self) -> Result<Option<CornerDomainAttr>> {
        let Some(at) = self.attrs.corner_attrs.iter().position(|a| a.name == PACKED
            && matches!(a.default,AttrElem::Int16_2(_))) else { return Ok(None) };
        let mut slots: Vec<[i16; 2]> = self.attrs.corner_attrs[at]
            .values
            .iter()
            .flatten()
            .map(|value| match value {
                AttrElem::Int16_2(pair) => *pair,
                _ => [0; 2],
            })
            .collect();
        let mut vectors = vec![[0.; 3]; slots.len()];
        self.corner_polygons()?.edit_corner_normal_fans(&mut slots, |fan, decoded| {
            for &c in fan {
                vectors[c] = decoded;
            }
            None
        })?;
        let mut rest = vectors.into_iter();
        let values = self
            .faces
            .iter()
            .map(|face| rest.by_ref().take(face.corners.len()).map(AttrElem::Float3).collect())
            .collect();
        let packed=std::mem::replace(&mut self.attrs.corner_attrs[at], CornerDomainAttr {
            name: VECTORS.into(),
            data_type: 7,
            default: AttrElem::Float3([0.; 3]),
            values,
        });
        Ok(Some(packed))
    }

    pub(crate) fn normals_restore_packed(&mut self, packed: Option<CornerDomainAttr>) {
        if let Some(packed)=packed
            && let Some(at)=self.attrs.corner_attrs.iter().position(|a|a.name==VECTORS)
        {
            self.attrs.corner_attrs[at]=packed;
        }
    }

    pub(crate) fn normals_from_vectors(&mut self, split_fans: bool) -> Result<()> {
        let Some(at) = self.attrs.corner_attrs.iter().position(|a| a.name == VECTORS) else { return Ok(()) };
        let vectors: Vec<[f32; 3]> = self.attrs.corner_attrs[at]
            .values
            .iter()
            .flatten()
            .map(|value| match value {
                AttrElem::Float3(v) => *v,
                _ => [0.; 3],
            })
            .collect();
        let polygons = self.corner_polygons()?;
        let (pairs, sharp) = if split_fans {
            polygons.encode_corner_normals(&vectors, false)?
        } else {
            use glam::Vec3;
            let mut pairs = vec![[0; 2]; vectors.len()];
            polygons.edit_corner_normal_fans(&mut pairs, |fan, normal| {
                let automatic = Vec3::from_array(normal);
                let sum = fan.iter().map(|&i| Vec3::from_array(vectors[i]).try_normalize().unwrap_or(automatic)).sum::<Vec3>();
                Some((sum * (1. / fan.len() as f32)).to_array())
            })?;
            (pairs, Vec::new())
        };
        let mut rest = pairs.into_iter();
        let values = self
            .faces
            .iter()
            .map(|face| rest.by_ref().take(face.corners.len()).map(AttrElem::Int16_2).collect())
            .collect();
        self.attrs.corner_attrs[at] = CornerDomainAttr {
            name: PACKED.into(),
            data_type: 2,
            default: AttrElem::Int16_2([0; 2]),
            values,
        };
        if sharp.contains(&true) {
            let values = self
                .edges
                .iter()
                .zip(&sharp)
                .filter_map(|(&[a, b], &s)| s.then_some((key(a, b), AttrElem::Bool(true))))
                .collect();
            self.attrs.edge_attrs.retain(|a| a.name != "sharp_edge");
            self.attrs.edge_attrs.push(EdgeDomainAttr {
                name: "sharp_edge".into(),
                data_type: 0,
                default: AttrElem::Bool(false),
                values,
            });
        }
        Ok(())
    }
}
