use super::{Descriptor, affine, archive_grids, grid_header, invalid, public_name, read_descriptor};
use std::io;

/// Replace a named grid with the matching grid from a single-grid archive, or
/// remove it when `replacement` is absent. Other grids keep their data and
/// metadata bytes. If they instance the edited grid, detach the original tree.
pub fn edit_named_grid(
    archive: &[u8], name: &str, replacement: Option<&[u8]>, limit: usize, imported: bool,
) -> io::Result<Option<Vec<u8>>> {
    let (count, mut reader) = archive_grids(archive)?;
    let header = archive.len() - reader.0.len() - 4;
    let mut grids = Vec::new();
    for _ in 0..count {
        grids.push(read_descriptor(archive, &mut reader)?);
    }
    if imported { grids.sort_by_key(|&(label, _)| public_name(label)); }
    let target = grids.iter().position(|&(label, _)| public_name(label) == name);
    let replacement = if let Some(bytes) = replacement {
        let (count, mut reader) = archive_grids(bytes)?;
        let (label, desc) = read_descriptor(bytes, &mut reader)?;
        if count != 1 || public_name(label) != name || !desc.parent.is_empty() {
            return Err(invalid("Invalid replacement OpenVDB grid"));
        }
        Some((label, desc))
    } else {
        if target.is_none() { return Ok(None); }
        None
    };
    let count = grids.len() - usize::from(target.is_some()) + usize::from(replacement.is_some());
    if header + 4 > limit { return Err(invalid("Edited OpenVDB archive exceeds the byte budget")); }
    let mut result = archive[..header].to_vec();
    result.extend(u32::try_from(count).map_err(io::Error::other)?.to_le_bytes());
    let removed = target.map(|i| grids[i]);
    for (i, &(label, desc)) in grids.iter().enumerate() {
        if target != Some(i) {
            let detach = removed.filter(|(parent, _)| *parent == desc.parent).map(|(_, d)| d);
            append(&mut result, label, desc, detach, limit)?;
        }
    }
    if let Some((label, desc)) = replacement {
        append(&mut result, removed.map_or(label, |(label, _)| label), desc, None, limit)?;
    }
    Ok(Some(result))
}

/// Compose a geometry transform with each grid's index transform without
/// reconstructing its tree or discarding non-scalar grids.
pub fn transform_archive(
    archive: &[u8], limit: usize, imported: bool, transform: impl Fn([f64; 16]) -> [f64; 16],
) -> io::Result<Vec<u8>> {
    let (count, mut reader) = archive_grids(archive)?;
    let head = archive.len() - reader.0.len();
    if head > limit { return Err(invalid("Edited OpenVDB archive exceeds the byte budget")); }
    let mut result = archive[..head].to_vec();
    let mut grids = (0..count).map(|_| read_descriptor(archive, &mut reader))
        .collect::<io::Result<Vec<_>>>()?;
    if imported { grids.sort_by_key(|&(label, _)| public_name(label)); }
    for (label, desc) in grids {
        let mut tree = desc.topology;
        let (_, map) = grid_header(&mut tree, |_, _, _| {})?;
        let prefix = desc.topology.0.len() - tree.0.len() - 4 - map.0.len() - map.1.len();
        let value = transform(affine(map)?);
        if !value.iter().all(|v| v.is_finite()) || [3, 7, 11].into_iter().any(|i| value[i] != 0.0)
            || value[15] != 1.0
        {
            return Err(invalid("Invalid OpenVDB affine transform"));
        }
        let mut map_out = [0u8; 4 + 9 + 128];
        map_out[..4].copy_from_slice(&9u32.to_le_bytes());
        map_out[4..13].copy_from_slice(b"AffineMap");
        for (part, value) in map_out[13..].chunks_exact_mut(8).zip(value) {
            part.copy_from_slice(&value.to_le_bytes());
        }
        append_grid(&mut result, label, desc.kind, desc.parent,
            &[&desc.topology.0[..prefix], &map_out, tree.0], desc.buffers.0, limit)?;
    }
    Ok(result)
}

fn append(
    out: &mut Vec<u8>, label: &str, desc: Descriptor<'_>, detach: Option<Descriptor<'_>>, limit: usize,
) -> io::Result<()> {
    if let Some(parent) = detach {
        if !parent.parent.is_empty() || parent.kind != desc.kind {
            return Err(invalid("Invalid OpenVDB instance source"));
        }
        let mut tree = parent.topology;
        let (compression, _) = grid_header(&mut tree, |_, _, _| {})?;
        let header = desc.topology.0.get(4..).ok_or_else(|| invalid("Missing OpenVDB instance metadata"))?;
        append_grid(out, label, desc.kind, "", &[&compression.to_le_bytes(), header, tree.0], parent.buffers.0, limit)
    } else {
        append_grid(out, label, desc.kind, desc.parent, &[desc.topology.0], desc.buffers.0, limit)
    }
}

fn append_grid(
    out: &mut Vec<u8>, label: &str, kind: &str, parent: &str, topology: &[&[u8]], buffers: &[u8], limit: usize,
) -> io::Result<()> {
    let mut end = out.len();
    for bytes in [label.len(), kind.len(), parent.len(), 36, buffers.len()].into_iter()
        .chain(topology.iter().map(|bytes| bytes.len()))
    {
        end = end.checked_add(bytes).filter(|&n| n <= limit)
            .ok_or_else(|| invalid("Edited OpenVDB archive exceeds the byte budget"))?;
    }
    out.try_reserve(end - out.len()).map_err(io::Error::other)?;
    for text in [label, kind, parent] {
        out.extend(u32::try_from(text.len()).map_err(io::Error::other)?.to_le_bytes());
        out.extend(text.as_bytes());
    }
    let start = out.len() + 24;
    let blocks = if parent.is_empty() { end - buffers.len() } else { 0 };
    for offset in [start, blocks, end] {
        out.extend(i64::try_from(offset).map_err(io::Error::other)?.to_le_bytes());
    }
    for part in topology { out.extend_from_slice(part); }
    out.extend_from_slice(buffers);
    Ok(())
}
