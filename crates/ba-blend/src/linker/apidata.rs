use super::{Plan, id_value, local_id_references, pointers, read_ptr};
use crate::{Blend, Error, Result};

/// Direct ID references per owner, including repeated uses by distinct fields.
pub fn apidata_references(file: &Blend<'_>) -> Result<Vec<(u64, u64)>> {
    let mut plan = Plan::new(file);
    let mut owners: Vec<_> = plan.ids.values().copied().collect();
    owners.sort_unstable();
    let mut edges = Vec::new();
    for index in owners {
        let block = &file.blocks()[index];
        if id_value(file, block).is_none() {
            continue;
        }
        local_id_references(&mut plan, index, |_, _, target| {
            let to = &file.blocks()[target];
            if target != index && id_value(file, to).is_some() {
                edges.push((block.old, to.old));
            }
            Ok(())
        })?;
    }
    Ok(edges)
}

/// The private DATA subtree rooted at a record such as an ID's AnimData.
pub fn apidata_owned_subtree(file: &Blend<'_>, owner: u64, root: u64) -> Result<Vec<u64>> {
    let plan = Plan::new(file);
    let owner = plan.id(owner)?;
    let header = file.header();
    let mut seen = std::collections::HashSet::new();
    let mut layouts = std::collections::HashMap::new();
    let mut out = Vec::new();
    let mut todo = vec![root];
    while let Some(old) = todo.pop() {
        let Some(&index) = plan.data.get(&(owner, old)) else {
            continue;
        };
        if !seen.insert(index) {
            continue;
        }
        out.push(old);
        let b = &file.blocks()[index];
        if b.sdna == 0 || b.count == 0 {
            continue;
        }
        if let std::collections::hash_map::Entry::Vacant(entry) = layouts.entry(b.sdna) {
            let mut layout = Vec::new();
            pointers(file.dna(), b.sdna, 0, &mut layout)?;
            entry.insert(layout);
        }
        for row in file.payload(b).chunks_exact((b.len / b.count).max(1)) {
            for p in &layouts[&b.sdna] {
                if p.global || p.clear {
                    continue;
                }
                let bytes = row
                    .get(p.offset..p.offset + header.pointer_size)
                    .ok_or(Error::Invalid("pointer outside DATA block"))?;
                todo.push(read_ptr(bytes, header.pointer_size, header.endian));
            }
        }
    }
    Ok(out)
}
