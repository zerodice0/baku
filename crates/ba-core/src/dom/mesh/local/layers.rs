use super::*;
use crate::bmesh::attrs::{AttrElem, CornerDomainAttr, DomainAttr, EdgeDomainAttr};
use std::ops::Range;

pub(super) fn face_builtin(attr: &OldAttr) -> bool {
    matches!((attr.name.as_str(), attr.domain, attr.data_type),
        ("material_index", DOMAIN_FACE, DT_INT32) | ("sharp_face", DOMAIN_FACE, DT_BOOL))
}

pub(super) struct Layer {
    name: String,
    kind: i16,
    domain: i8,
    width: usize,
    rows: usize,
    single: bool,
    payload: BlockPayload,
}

impl Layer {
    fn load(source: &DenseColumns<'_>, a: &OldAttr) -> Option<Self> {
        let width = attr_elem_size(a.data_type)?;
        let rows = source.counts[a.domain as usize];
        if !a.is_single && a.array_size != rows as i64 { return None; }
        let payload = source.payload(a.values_ptr, width * if a.is_single { 1 } else { rows })?;
        if a.data_type == DT_BOOL && payload.chunks().flatten().any(|&flag| flag > 1) { return None; }
        Some(Self { name: a.name.clone(), kind: a.data_type, domain: a.domain, width, rows, single: a.is_single, payload })
    }

    fn raw(&self, i: usize, bytes: &mut [u8]) -> Option<()> {
        self.payload.read_at(if self.single { 0 } else { i * self.width }, &mut bytes[..self.width])
    }

    fn element(&self, i: usize) -> Option<AttrElem> {
        let mut bytes = [0; 64];
        self.raw(i, &mut bytes)?;
        decode_attr_elems(self.kind, &bytes, 1, false, Endian::Little)?.pop()
    }

    fn uv(&self, i: usize) -> Option<[f32; 2]> {
        let mut bytes = [0; 8];
        self.raw(i, &mut bytes)?;
        Some(bytemuck::cast(bytes))
    }

    fn attr(&self, count: usize, bytes: ColumnBytes) -> OutAttr {
        attribute(&self.name, self.kind, self.domain, count, bytes)
    }

    fn rewrite(self, count: usize, replace: Option<(usize, &[u8])>, tail: &[u8]) -> OutAttr {
        let replace = replace.map(|(at, bytes)| (at * self.width, bytes));
        let bytes = if self.single {
            let mut value = [0; 64];
            self.raw(0, &mut value).unwrap();
            let mut out = Vec::with_capacity((count * self.width).next_multiple_of(4));
            for _ in 0..self.rows { out.extend_from_slice(&value[..self.width]); }
            if let Some((start, bytes)) = replace { out[start..start + bytes.len()].copy_from_slice(bytes); }
            out.extend_from_slice(tail);
            out.into()
        } else {
            payload_copy(self.payload.clone(), replace, tail)
        };
        self.attr(count, bytes)
    }

    fn select(&self, ids: impl ExactSizeIterator<Item = usize>) -> Option<OutAttr> {
        let count = ids.len();
        let mut out = vec![0; count * self.width];
        for (row, i) in out.chunks_exact_mut(self.width).zip(ids) { self.raw(i, row)?; }
        Some(self.attr(count, out.into()))
    }

    fn retain(&self, drops: &[i32], span: Range<usize>) -> OutAttr {
        let retained = self.rows - drops.len() - span.len();
        let bytes = if self.single {
            let mut value = [0; 64];
            self.raw(0, &mut value).unwrap();
            value[..self.width].repeat(retained).into()
        } else if span.is_empty() {
            super::separate::remove_rows(self.payload.clone(), self.width, drops)
        } else {
            super::separate::remove_span(self.payload.clone(), self.width, span)
        };
        self.attr(retained, bytes)
    }
}

pub(super) struct Layers {
    pub(super) primary: Option<Layer>,
    extras: Vec<Layer>,
}

impl Layers {
    pub(super) fn load(source: &DenseColumns<'_>) -> Option<Self> {
        let attrs = &source.inspect.attrs;
        let uv = &source.inspect.uv;
        let find_uv = |name: &str| attrs.iter().find(|a| a.domain == DOMAIN_CORNER && a.data_type == DT_FLOAT2 && a.name == name);
        let primary = find_uv(&uv.active_name).or_else(|| find_uv(&uv.default_name))
            .or_else(|| find_uv("UVMap"))
            .or_else(|| attrs.iter().find(|a| a.domain == DOMAIN_CORNER && a.data_type == DT_FLOAT2));
        let primary_name = if uv.active_name.is_empty() { "UVMap" } else { &uv.active_name };
        // Legacy files without an explicit primary layer can add a separately
        // named UVMap on write. Keep that conversion on the ordinary path.
        if primary.is_some_and(|a| a.name != primary_name) { return None; }
        let primary = match primary { Some(a) => Some(Layer::load(source, a)?), None => None };
        let mut extras = Vec::new();
        for a in attrs {
            if a.is_core() || is_transient_selection(a) || face_builtin(a)
                || (a.domain == DOMAIN_CORNER && a.data_type == DT_FLOAT2 && a.name == primary_name)
            { continue; }
            extras.push(Layer::load(source, a)?);
        }
        extras.sort_by_key(|a| a.domain);
        Some(Self { primary, extras })
    }

    pub(super) fn populate_region(&self, region: &mut Region, face: usize) -> Option<()> {
        let mesh = &mut region.local;
        if let Some(uv) = &self.primary {
            for (i, corner) in mesh.faces[0].corners.iter_mut().enumerate() {
                corner.uv = uv.uv(region.loop_start + i)?.into();
                if !corner.uv.is_finite() { return None; }
            }
        }
        for layer in &self.extras {
            let name = layer.name.clone();
            let data_type = layer.kind;
            match layer.domain {
                DOMAIN_POINT => {
                    let values = region.global_vertices.iter().map(|&v| layer.element(v as usize)).collect::<Option<_>>()?;
                    mesh.attrs.point_attrs.push(DomainAttr { name, data_type, values });
                }
                DOMAIN_EDGE => {
                    let to_local = |v| region.global_vertices.binary_search(&v).unwrap();
                    let values = region.original_edges.iter().map(|(&[a, b], &i)| {
                        Some(([to_local(a), to_local(b)], layer.element(i as usize)?))
                    }).collect::<Option<_>>()?;
                    mesh.attrs.edge_attrs.push(EdgeDomainAttr { name, data_type, default: layer.element(0)?.zero_like(), values });
                }
                DOMAIN_FACE => mesh.attrs.face_attrs.push(DomainAttr { name, data_type, values: vec![layer.element(face)?] }),
                DOMAIN_CORNER => {
                    let values = (region.loop_start..region.loop_start + mesh.faces[0].corners.len())
                        .map(|i| layer.element(i)).collect::<Option<Vec<_>>>()?;
                    mesh.attrs.corner_attrs.push(CornerDomainAttr { name, data_type, default: values[0].zero_like(), values: vec![values] });
                }
                _ => unreachable!("validated mesh domain"),
            }
        }
        Some(())
    }

    pub(super) fn region_columns(self, region: &Region, new_edges: &[[i32; 2]], counts: [usize; 4]) -> (Option<OutAttr>, Vec<OutAttr>) {
        let mesh = &region.local;
        let local_verts = region.global_vertices.len();
        let main = self.primary.map(|uv| {
            let data: Vec<_> = mesh.faces.iter().flat_map(|f| f.corners.iter().map(|c| c.uv.to_array())).collect();
            uv.rewrite(counts[3], Some((region.loop_start, bytemuck::cast_slice(&data[..local_verts]))), bytemuck::cast_slice(&data[local_verts..]))
        });
        let first_new = (counts[0] - mesh.positions.len() + local_verts) as i32;
        let local = |v| if v >= first_new { local_verts + (v - first_new) as usize }
            else { region.global_vertices.binary_search(&v).unwrap() };
        let mut indices = [0; 4];
        let columns = self.extras.into_iter().map(|layer| {
            let domain = layer.domain as usize;
            let index = indices[domain];
            indices[domain] += 1;
            let count = counts[domain];
            let encode = |values: &[AttrElem]| encode_attr_elems(layer.kind, values, Endian::Little);
            match layer.domain {
                DOMAIN_POINT => {
                    let bytes = encode(&mesh.attrs.point_attrs[index].values[local_verts..]);
                    layer.rewrite(count, None, &bytes)
                }
                DOMAIN_EDGE => {
                    let attr = &mesh.attrs.edge_attrs[index];
                    let values: Vec<_> = new_edges.iter().map(|&[a,b]| attr.values.get(&pair(local(a),local(b))).copied().unwrap_or(attr.default)).collect();
                    let bytes = encode(&values);
                    layer.rewrite(count, None, &bytes)
                }
                DOMAIN_FACE => {
                    let bytes = encode(&mesh.attrs.face_attrs[index].values[1..]);
                    layer.rewrite(count, None, &bytes)
                }
                DOMAIN_CORNER => {
                    let values = &mesh.attrs.corner_attrs[index].values;
                    let head = encode(&values[0]);
                    let tail: Vec<_> = values[1..].iter().flatten().copied().collect();
                    let tail = encode(&tail);
                    layer.rewrite(count, Some((region.loop_start, &head)), &tail)
                }
                _ => unreachable!("validated mesh domain"),
            }
        }).collect();
        (main, columns)
    }

    pub(super) fn selected(&self, verts: &[i32], edges: &[i32], face: usize, loops: Range<usize>) -> Option<(Vec<[f32; 2]>, Vec<OutAttr>)> {
        let uv = if let Some(layer) = &self.primary {
            loops.clone().map(|i| layer.uv(i)).collect::<Option<_>>()?
        } else { Vec::new() };
        let extras = self.extras.iter().map(|layer| match layer.domain {
            DOMAIN_POINT => layer.select(verts.iter().map(|&i| i as usize)),
            DOMAIN_EDGE => layer.select(edges.iter().map(|&i| i as usize)),
            DOMAIN_FACE => layer.select(std::iter::once(face)),
            DOMAIN_CORNER => layer.select(loops.clone()),
            _ => unreachable!("validated mesh domain"),
        }).collect::<Option<_>>()?;
        Some((uv, extras))
    }

    pub(super) fn retained(&self, verts: &[i32], edges: &[i32], face: i32, loops: Range<usize>) -> (Option<OutAttr>, Vec<OutAttr>) {
        let uv = self.primary.as_ref().filter(|a| a.rows != loops.len()).map(|a| a.retain(&[], loops.clone()));
        let extras = self.extras.iter().map(|layer| match layer.domain {
            DOMAIN_POINT => layer.retain(verts, 0..0),
            DOMAIN_EDGE => layer.retain(edges, 0..0),
            DOMAIN_FACE => layer.retain(&[face], 0..0),
            DOMAIN_CORNER => layer.retain(&[], loops.clone()),
            _ => unreachable!("validated mesh domain"),
        }).collect();
        (uv, extras)
    }
}
