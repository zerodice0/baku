use super::*;
use crate::dom::editor_clipboard::IdClipboard;
use ba_blend::{Blend, Endian};

pub(in crate::dom) struct NodeClipboard {
    tree_type: String,
    roots: Vec<CopiedNode>,
    center: [f32;2],
    blocks: Vec<Block>,
    links: Vec<CopiedLink>,
    dependencies: Option<IdClipboard>,
}

struct Block {
    old: u64,
    layout: Option<(String, usize)>,
    bytes: Vec<u8>,
    pointers: Vec<(usize, u64)>,
}

struct CopiedNode {
    old: u64,
    id: i64,
    name: String,
    location: [f32; 2],
    parent: u64,
    flags: i64,
    sockets: Vec<(u64, i64)>,
    paired: Option<(u64, i64)>,
}

struct CopiedLink {
    from: u64,
    output: u64,
    to: u64,
    input: u64,
    order: i64,
}

struct Capture<'a> {
    file: &'a Blend<'a>,
    owner: u64,
    blocks: Vec<Block>,
    seen: HashSet<u64>,
    ids: HashSet<u64>,
}

impl Capture<'_> {
    fn add(&mut self, old: u64, array: bool) -> Result<()> {
        if !self.seen.insert(old) { return Ok(()); }
        let file = self.file;
        let meta = file.local_block_meta(self.owner, old).ok_or_else(|| ShimError::missing("node payload"))?;
        let bytes = file.local_payload(self.owner, old).ok_or_else(|| ShimError::missing("node payload"))?;
        let layout = file.dna().structure(meta.sdna).filter(|_| meta.sdna != 0).map(|s| (s.name.clone(), meta.count));
        let size = file.header().pointer_size;
        let mut refs = Vec::new();
        let mut inspect = |at, array| {
            if let Some(chunk) = bytes.get(at..at+size) {
                let target = read_uint_slice(file.header().endian, chunk);
                if target != 0 { refs.push((at, target, array)); }
            }
        };
        if layout.is_some() { walk_pointer_offsets(file.dna(), meta.sdna, meta.count, size, inspect); }
        else if array { for at in (0..bytes.len()).step_by(size) { inspect(at, false); } }
        for &(_, target, array) in &refs {
            if let Some(meta) = file.local_block_meta(self.owner, target) {
                let ty = file.dna().structure(meta.sdna).map_or("", |s| s.name.as_str());
                if !matches!(ty, "bNode" | "bNodeTree" | "bNodeLink") { self.add(target, array)?; }
            } else if file.id_block_meta(target).is_some() {
                self.ids.insert(target);
            }
        }
        self.blocks.push(Block { old, layout, bytes: bytes.to_vec(), pointers: refs.into_iter().map(|(a,b,_)| (a,b)).collect() });
        Ok(())
    }
}

impl NativeEngine {
    pub fn editor_copy_nodes(&mut self, tree: Handle) -> Result<bool> {
        let selected = self.node_editor_selected(tree, true)?;
        if selected.is_empty() { return Ok(false); }
        let record = self.value(tree)?;
        let picked: HashSet<_> = selected.iter().map(|h| h.old()).collect();
        let mut capture = Capture { file: self.document(), owner: tree.owner(), blocks: Vec::new(), seen: HashSet::new(), ids: HashSet::new() };
        let mut roots = Vec::with_capacity(selected.len());
        let mut min = [f32::INFINITY;2];
        let mut max = [f32::NEG_INFINITY;2];
        for node in selected {
            capture.add(node.old(), false)?;
            let raw = self.value(node)?;
            // Stored locations are canvas coordinates, also inside frames.
            let location = raw.floats::<2>("location");
            let parent = Some(raw.ptr("parent")).filter(|p| picked.contains(p)).unwrap_or(0);
            min = [min[0].min(location[0]),min[1].min(location[1])];
            max = [max[0].max(location[0]+raw.float("width")),max[1].max(location[1]-raw.float("height")*0.5)];
            let paired = raw.follow("storage").filter(|s| s.field("output_node_id").is_some())
                .map(|v| (v.old(), v.int("output_node_id")));
            let sockets = ["inputs", "outputs"].into_iter().flat_map(|field| raw.list(field))
                .map(|s| (s.old(), s.int("flag"))).collect();
            roots.push(CopiedNode {
                old: node.old(), id: raw.int("identifier"), name: raw.string("name").into(),
                location, parent, flags: raw.int("flag"), sockets, paired,
            });
        }
        let links = record.list("links").filter_map(|v| {
            let (from,to) = (v.ptr("fromnode"),v.ptr("tonode"));
            (picked.contains(&from) && picked.contains(&to)).then(|| CopiedLink {
                from, to, output: v.ptr("fromsock"), input: v.ptr("tosock"), order: v.int("multi_input_sort_id"),
            })
        }).collect();
        let mut ids = capture.ids.iter().copied().collect::<Vec<_>>();
        ids.sort_unstable();
        let ids = ids.into_iter().map(|old| self.handle(Key::id(old))).collect::<Result<Vec<_>>>()?;
        let dependencies = (!ids.is_empty()).then(|| IdClipboard::copy(self, &ids)).transpose()?;
        self.editor_clipboard.nodes = Some(std::sync::Arc::new(NodeClipboard {
            tree_type: record.string("idname").into(), roots,
            center: [(min[0]+max[0])*0.5,(min[1]+max[1])*0.5], blocks: capture.blocks, links, dependencies,
        }));
        Ok(true)
    }

    pub fn editor_paste_nodes(&mut self, tree: Handle, snap: bool, at: Option<[f32;2]>) -> Result<()> {
        let clipboard = self.editor_clipboard.nodes.clone().ok_or_else(|| ShimError::value("No data to paste"))?;
        let kind = self.value(tree)?.string("idname");
        if kind != clipboard.tree_type {
            return Err(ShimError::unsupported(format!("pasting {} nodes in {kind}", clipboard.tree_type)));
        }
        self.writable(tree)?;
        let offset = at.map_or([0.;2],|at| [at[0]-clipboard.center[0],at[1]-clipboard.center[1]]);
        let external = if let Some(ids) = &clipboard.dependencies { ids.paste(self, true)? } else { HashMap::new() };
        let active = self.nodes(tree)?.into_iter().find(|&h| self.value(h).is_ok_and(|v| v.int("flag") & ACTIVE != 0));
        let map = self.edit(|edit| {
            let tree_value = edit.value(tree.key)?;
            let mut names = Vec::new();
            let mut latest = 0;
            for node in tree_value.list("nodes") {
                names.push(node.string("name").to_owned());
                latest = latest.max(node.int("identifier"));
                if node.int("flag") & SELECTED != 0 {
                    edit.int(Key::data(tree.owner(), node.old()), "flag", node.int("flag") & !SELECTED)?;
                }
                for sock in node.list("inputs").chain(node.list("outputs")) {
                    if sock.int("flag") & SELECTED != 0 { edit.int(Key::data(tree.owner(),sock.old()), "flag", sock.int("flag") & !SELECTED)?; }
                }
            }
            let mut map = HashMap::with_capacity(clipboard.blocks.len());
            for block in &clipboard.blocks {
                let key = if let Some((kind,count)) = &block.layout { edit.add(tree.owner(), kind, *count)? }
                    else { edit.raw(tree.owner(), &block.bytes)? };
                if edit.bytes_mut(key)?.len() != block.bytes.len() { return Err(ShimError::invalid("clipboard node layout changed")); }
                map.insert(block.old, key);
            }
            let width = edit.file.header().pointer_size;
            let endian = edit.file.header().endian;
            for block in &clipboard.blocks {
                let dst = edit.bytes_mut(map[&block.old])?;
                dst.copy_from_slice(&block.bytes);
                for &(at, old) in &block.pointers {
                    let new = map.get(&old).map(|k| k.old).or_else(|| external.get(&old).map(|h| h.old())).unwrap_or(0);
                    match endian {
                        Endian::Little => dst[at..at+width].copy_from_slice(&new.to_le_bytes()[..width]),
                        Endian::Big => dst[at..at+width].copy_from_slice(&new.to_be_bytes()[8-width..]),
                    }
                }
            }
            let mut ids = HashMap::with_capacity(clipboard.roots.len());
            for n in &clipboard.roots {
                latest += 1;
                ids.insert(n.id,latest);
            }
            for n in &clipboard.roots {
                let key = map[&n.old];
                let name = unique_child_name(&n.name, 63, &names);
                edit.string(key, "name", &name)?;
                names.push(name);
                edit.int(key, "identifier", ids[&n.id])?;
                let flags = (n.flags | SELECTED) & !(if active.is_some() { ACTIVE | ACTIVE_TEXTURE } else { 0 });
                edit.int(key, "flag", flags)?;
                let location = [n.location[0]+offset[0], n.location[1]+offset[1]];
                let location = if snap { location.map(|x| (x/20.).round()*20.) } else { location };
                edit.floats(key, "location", &location)?;
                edit.ptr(key, "parent", map.get(&n.parent).map_or(0, |k| k.old))?;
                edit.ptr(key, "next", 0)?;
                edit.ptr(key, "prev", 0)?;
                if let Some((storage,pair)) = n.paired {
                    edit.int(map[&storage], "output_node_id", ids.get(&pair).copied().unwrap_or(0))?;
                }
                for &(socket,flags) in &n.sockets {
                    edit.int(map[&socket], "flag", flags & !(SOCKET_LINKED | SELECTED))?;
                    edit.ptr(map[&socket], "link", 0)?;
                }
                edit.push(tree.key, "nodes", key)?;
            }
            if tree_value.field("next_node_identifier_seed").is_some() { edit.int(tree.key, "next_node_identifier_seed", latest+1)?; }
            Ok(map)
        })?;
        for link in &clipboard.links {
            let (from,out,to,input) = (self.handle(map[&link.from])?, self.handle(map[&link.output])?, self.handle(map[&link.to])?, self.handle(map[&link.input])?);
            let new = self.create_link(tree, from, out, to, input)?;
            if link.order != 0 { self.edit(|e| e.int(new.key, "multi_input_sort_id", link.order))?; }
        }
        Ok(())
    }
}
