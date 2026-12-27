use super::*;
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
    fn load(source:&DenseColumns<'_>,a:&OldAttr)->Option<Self> {
        let width = attr_elem_size(a.data_type)?;
        let rows = source.counts[a.domain as usize];
        if !a.is_single && a.array_size != rows as i64 { return None; }
        let payload = source.payload(a.values_ptr, width * if a.is_single { 1 } else { rows })?;
        if a.data_type==DT_BOOL&&payload.chunks().flatten().any(|&flag|flag>1) {return None;}
        Some(Self { name: a.name.clone(), kind: a.data_type, domain: a.domain, width, rows, single: a.is_single, payload })
    }

    fn raw(&self, i: usize, bytes: &mut [u8]) -> Option<()> {
        self.payload.read_at(if self.single { 0 } else { i * self.width }, &mut bytes[..self.width])
    }

    fn uv(&self, i: usize) -> Option<[f32; 2]> {
        let mut bytes = [0; 8];
        self.raw(i, &mut bytes)?;
        Some(bytemuck::cast(bytes))
    }

    fn attr(&self, count: usize, bytes: ColumnBytes) -> OutAttr {
        attribute(&self.name, self.kind, self.domain, count, bytes)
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
    pub(super) fn load(source:&DenseColumns<'_>)->Option<Self> {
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
        let primary = match primary { Some(a) => Some(Layer::load(source,a)?), None => None };
        let mut extras = Vec::new();
        for a in attrs {
            if a.is_core() || is_transient_selection(a) || face_builtin(a)
                || (a.domain == DOMAIN_CORNER && a.data_type == DT_FLOAT2 && a.name == primary_name)
            { continue; }
            extras.push(Layer::load(source,a)?);
        }
        extras.sort_by_key(|a| a.domain);
        Some(Self { primary, extras })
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
