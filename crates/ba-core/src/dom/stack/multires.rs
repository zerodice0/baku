use crate::dom::{Edit, Handle, Key, NativeEngine, Result, ShimError, authoring::write_uint_slice};
use ba_blend::{Endian, Value, multires::DisplacementGrids};
use std::collections::HashSet;

const MDISPS: i64 = 19;
const PAINT_MASK: i64 = 35;
const EXTERNAL: i64 = 1 << 3;
const IN_MEMORY: i64 = 1 << 4;

fn remap_rows<T: Copy>(values: &[T], map: &[usize], width: usize) -> Result<Vec<T>> {
    let mut out = Vec::with_capacity(map.len() * width);
    for &i in map {
        out.extend_from_slice(values.get(i * width..(i + 1) * width)
            .ok_or_else(|| ShimError::invalid("truncated Multires base mesh attribute"))?);
    }
    Ok(out)
}

fn corner_data(mesh: Value<'_>) -> &'static str {
    if mesh.field("corner_data").is_some() { "corner_data" } else { "ldata" }
}

fn multires_external_field(record: Value<'_>) -> &'static str {
    if record.field("filepath").is_some() { "filepath" } else { "filename" }
}

fn resized_grid(edit: &mut Edit<'_>, owner: Key, input: Option<&[u8]>, width: usize, old: usize, new: usize) -> Result<u64> {
    let data = edit.raw_zeroed(owner.old,new*new*width)?;
    if let Some(input) = input {
        if input.len() < old*old*width { return Err(ShimError::invalid("truncated Multires grid")); }
        let step = (old - 1) / (new - 1);
        let out = edit.bytes_mut(data)?;
        for (i, chunk) in out.chunks_exact_mut(width).enumerate() {
            let offset = ((i / new) * step * old + (i % new) * step) * width;
            chunk.copy_from_slice(&input[offset..offset+width]);
        }
    }
    Ok(data.old)
}

fn resized_hidden(edit: &mut Edit<'_>, owner: Key, bytes: &[u8], old: usize, new: usize) -> Result<u64> {
    if bytes.len() < (old*old).div_ceil(32)*4 { return Err(ShimError::invalid("truncated Multires hidden bitmap")); }
    let key = edit.raw_zeroed(owner.old,(new*new).div_ceil(32)*4)?;
    let endian = edit.file.header().endian;
    let out = edit.bytes_mut(key)?;
    let step = (old - 1) / (new - 1);
    for (i, word) in out.chunks_exact_mut(4).enumerate() {
        let mut value = 0u32;
        for j in 0..32.min(new*new-i*32) {
            let index = i*32+j;
            let from = ((index/new)*old + index%new)*step;
            let at = (from/32)*4;
            let bit = (endian.u32(bytes[at..at+4].try_into().unwrap())>>(from%32)) & 1;
            value |= bit << j;
        }
        write_uint_slice(endian,word,u64::from(value))?;
    }
    Ok(key.old)
}

fn resized_layers(edit: &mut Edit<'_>, mesh: Value<'_>, key: Key, old: usize, new: Option<usize>, level: i64) -> Result<()> {
    let domain = corner_data(mesh);
    let layers = format!("{domain}.layers");
    let table_old = mesh.ptr(&layers);
    let Some(block) = mesh.local_block_meta(table_old) else { return Ok(()); };
    let table_key = Key::data(key.old,table_old);
    let mut removed = Vec::new();
    let mut dead = HashSet::new();
    let mut retained = 0;
    let endian = edit.file.header().endian;
    let corners = mesh.int("corners_num").max(mesh.int("totloop")).max(0) as usize;
    let layer_sdna = edit.file.dna().find("CustomDataLayer").ok_or_else(|| ShimError::missing("CustomDataLayer"))?;
    let layer_size = edit.file.dna().structure(layer_sdna).unwrap().size;
    for (i,layer) in mesh.array(&layers).enumerate() {
        let kind = layer.int("type");
        if !matches!(kind,MDISPS|PAINT_MASK) { retained += 1; continue; }
        let payload = layer.ptr("data");
        if kind == MDISPS && layer.int("flag") & EXTERNAL != 0 {
            return Err(ShimError::unsupported("pack external Multires displacements before deleting levels"));
        }
        let Some(new) = new else {
            removed.push(i);
            dead.insert(payload);
            for row in layer.array("data").take(corners) {
                if kind == MDISPS { dead.extend([row.ptr("disps"),row.ptr("hidden")]); }
                else { dead.insert(row.ptr("data")); }
            }
            continue;
        };
        retained += 1;
        let ty = if kind == MDISPS { "MDisps" } else { "GridPaintMask" };
        let dna = edit.file.dna();
        let sdna = dna.find(ty).ok_or_else(|| ShimError::missing(ty))?;
        let stride = dna.structure(sdna).unwrap().size;
        let field = |name| dna.field(sdna,name).map(|f| f.offset).ok_or_else(|| ShimError::missing(name));
        let (count, ptr, hidden) = if kind == MDISPS { (field("totdisp")?,field("disps")?,Some(field("hidden")?)) }
            else { (field("level")?,field("data")?,None) };
        let key_data = Key::data(key.old,payload);
        for (i,row) in layer.array("data").take(corners).enumerate() {
            let (old_side, width, name, next_count) = if kind == MDISPS { (old,12,"disps",new*new) } else {
                let previous = row.int("level");
                if previous <= level { continue; }
                let old_side = DisplacementGrids::side_for_level(previous as u32).ok_or_else(|| ShimError::invalid("invalid Multires paint mask level"))?;
                (old_side,4,"data",level as usize)
            };
            let addr = resized_grid(edit,key,row.data(name),width,old_side,new)?;
            let hidden_addr = if let Some(bytes) = row.data("hidden") { resized_hidden(edit,key,bytes,old,new)? } else { 0 };
            let body = edit.bytes_mut(key_data)?.get_mut(i*stride..(i+1)*stride).ok_or_else(|| ShimError::invalid("truncated Multires grid table"))?;
            let p = mesh.header().pointer_size;
            write_uint_slice(endian,&mut body[ptr..ptr+p],addr)?;
            write_uint_slice(endian,&mut body[count..count+4],next_count as u64)?;
            if let Some(off) = hidden { write_uint_slice(endian,&mut body[off..off+p],hidden_addr)?; }
            dead.extend([row.ptr(name),row.ptr("hidden")]);
        }
    }
    if !removed.is_empty() {
        let old_bytes = mesh.data(&layers).ok_or_else(|| ShimError::missing("Multires CustomData layers"))?;
        let table = if retained == 0 { 0 } else {
            let table = edit.add(key.old,"CustomDataLayer",retained)?;
            for (dst,src) in edit.bytes_mut(table)?.chunks_exact_mut(layer_size).zip(
                old_bytes.chunks_exact(layer_size).take(block.count).enumerate().filter(|(i,_)| !removed.contains(i)).map(|(_,row)| row)
            ) { dst.copy_from_slice(src); }
            table.old
        };
        edit.ptr(key,&layers,table)?;
        for field in ["totlayer","maxlayer"] { edit.int(key,&format!("{domain}.{field}"),retained as i64)?; }
        // Layer removal changes the type-to-index lookup maintained by CustomData.
        let old = mesh.array(&layers).enumerate().filter(|(i,_)| !removed.contains(i));
        let buffer = edit.field(key,&format!("{domain}.typemap"))?;
        buffer.fill(255);
        for (index,(_,layer)) in old.enumerate() {
            let ty = layer.int("type");
            if ty >= 0 && let Some(entry) = buffer.get_mut(ty as usize*4..ty as usize*4+4)
                && entry == [255;4] {
                write_uint_slice(endian,entry,index as u64)?;
            }
        }
        edit.delete(table_key)?;
    }
    for old in dead.into_iter().filter(|&old| old != 0) { edit.delete(Key::data(key.old,old))?; }
    Ok(())
}

fn set_layer_flag(edit: &mut Edit<'_>, mesh: u64, layers: u64, index: usize, flags: i64) -> Result<()> {
    let dna = edit.file.dna();
    let sdna = dna.find("CustomDataLayer").ok_or_else(|| ShimError::missing("CustomDataLayer SDNA"))?;
    let stride = dna.structure(sdna).unwrap().size;
    let field = dna.field(sdna,"flag").ok_or_else(|| ShimError::missing("CustomDataLayer.flag"))?;
    let range = index * stride + field.offset..index * stride + field.offset + field.size;
    let endian = edit.file.header().endian;
    let buffer = edit.bytes_mut(Key::data(mesh,layers))?;
    write_uint_slice(endian,buffer.get_mut(range).ok_or_else(|| ShimError::invalid("truncated CustomData layers"))?,flags as u64)
}

fn displacements(mesh: Value<'_>) -> Option<(Value<'_>, usize)> {
    mesh.array(&format!("{}.layers",corner_data(mesh))).enumerate()
        .find_map(|(i, layer)| (layer.int("type") == MDISPS).then_some((layer,i)))
}

fn disps_bytes(grid: Value<'_>) -> Result<usize> {
    usize::try_from(grid.int("totdisp")).ok().and_then(|n| n.checked_mul(12))
        .ok_or_else(|| ShimError::range("invalid Multires displacement size"))
}

fn cdf_payload(bytes: &[u8]) -> Result<(&[u8], Endian)> {
    let endian = match bytes.get(..8) {
        Some([b'B',b'C',b'D',b'F',0,0,_,_]) => Endian::Little,
        Some([b'B',b'C',b'D',b'F',1,0,_,_]) => Endian::Big,
        _ => return Err(ShimError::invalid("not a Blender BCDF Multires file")),
    };
    let word = |at: usize| bytes.get(at..at+4).map(|v| endian.u32(v.try_into().unwrap()) as usize)
        .ok_or_else(|| ShimError::invalid("truncated BCDF header"));
    if word(12)? != 1 { return Err(ShimError::invalid("BCDF file is not for a mesh")); }
    let count = word(16)?;
    let mesh_at = word(8)?;
    let mut at = mesh_at.checked_add(word(mesh_at)?).ok_or_else(|| ShimError::range("BCDF header size"))?;
    let mut offset: usize = 0;
    let mut layer = None;
    for _ in 0..count {
        let width = word(at)?;
        if width < 84 || bytes.get(at..at+width).is_none() { return Err(ShimError::invalid("truncated BCDF layer")); }
        let length = usize::try_from(endian.u64(bytes[at+8..at+16].try_into().unwrap())).map_err(|_| ShimError::range("BCDF layer size"))?;
        if word(at+16)? == MDISPS as usize && word(at+4)? == 0 { layer = Some((offset,length)); }
        offset = offset.checked_add(length).ok_or_else(|| ShimError::range("BCDF data size"))?;
        at += width;
    }
    let (offset, len) = layer.ok_or_else(|| ShimError::missing("BCDF Multires displacement layer"))?;
    let data = bytes.get(at..).and_then(|data| data.get(offset..offset.saturating_add(len)))
        .ok_or_else(|| ShimError::invalid("truncated BCDF displacement data"))?;
    Ok((data,endian))
}

fn write_grid_words(endian: Endian, data: &[u8], target: &mut [u8]) {
    if endian == Endian::Little { target.copy_from_slice(data); }
    else {
        for (from,to) in data.as_chunks::<4>().0.iter().zip(target.as_chunks_mut::<4>().0) {
            *to = u32::from_be_bytes(*from).to_le_bytes();
        }
    }
}

fn insert_corner_layer(edit: &mut Edit<'_>, key: Key, kind: i64, data: Key) -> Result<()> {
    use crate::dom::bulk::{put_i32, put_ptr};
    let mesh = edit.value(key)?;
    let domain = corner_data(mesh);
    let path = format!("{domain}.layers");
    let old = mesh.ptr(&path);
    let count = mesh.int(&format!("{domain}.totlayer")).max(0) as usize;
    let header = edit.file.header();
    let dna = edit.file.dna();
    let sdna = dna.find("CustomDataLayer").ok_or_else(|| ShimError::missing("CustomDataLayer"))?;
    let width = dna.structure(sdna).ok_or_else(|| ShimError::missing("CustomDataLayer"))?.size;
    let offset = |name| dna.field(sdna, name).map(|field| field.offset).ok_or_else(|| ShimError::missing(name));
    let (type_at, data_at) = (offset("type")?, offset("data")?);
    let at = mesh.array(&path).take(count).position(|layer| layer.int("type") > kind).unwrap_or(count);
    let layers = edit.add(key.old, "CustomDataLayer", count + 1)?;
    let output = edit.bytes_mut(layers)?;
    let split = at * width;
    if count != 0 {
        let input = mesh.data(&path).and_then(|bytes| bytes.get(..count * width))
            .ok_or_else(|| ShimError::invalid("truncated CustomData layers"))?;
        output[..split].copy_from_slice(&input[..split]);
        output[split + width..].copy_from_slice(&input[split..]);
    }
    put_i32(header.endian, &mut output[split + type_at..], kind as i32);
    put_ptr(header.endian, header.pointer_size, &mut output[split + data_at..], data.old())?;
    edit.ptr(key, &path, layers.old())?;
    for field in ["totlayer", "maxlayer"] {
        edit.int(key, &format!("{domain}.{field}"), (count + 1) as i64)?;
    }
    let typemap = edit.field(key, &format!("{domain}.typemap"))?;
    for bytes in typemap.chunks_exact_mut(4) {
        let previous = header.endian.u32((&*bytes).try_into().unwrap()) as i32;
        if previous >= at as i32 { put_i32(header.endian, bytes, previous + 1); }
    }
    put_i32(header.endian, &mut typemap[kind as usize * 4..], at as i32);
    if old != 0 { edit.delete(Key::data(key.old, old))?; }
    Ok(())
}

fn rebuild_paint_masks(mesh: Value<'_>, map: &[usize]) -> Result<Option<Vec<(i64, Vec<u8>)>>> {
    let Some(layer) = mesh.array(&format!("{}.layers", corner_data(mesh))).find(|layer| layer.int("type") == PAINT_MASK)
        else { return Ok(None); };
    let rows: Vec<_> = layer.array("data").collect();
    let mapped = map.iter().map(|&i| {
        let row = rows.get(i).ok_or_else(|| ShimError::invalid("truncated Multires paint mask table"))?;
        let level = row.int("level");
        if let Some(bytes) = row.data("data") {
            let side = DisplacementGrids::side_for_level(level as u32)
                .ok_or_else(|| ShimError::invalid("invalid Multires paint mask level"))?;
            let bytes = bytes.get(..side * side * 4).ok_or_else(|| ShimError::invalid("truncated Multires paint grid"))?;
            Ok((level, bytes.to_vec()))
        } else { Ok((level, Vec::new())) }
    }).collect::<Result<Vec<_>>>()?;
    Ok(Some(mapped))
}

fn write_paint_masks(edit: &mut Edit<'_>, key: Key, grids: &[(i64, Vec<u8>)]) -> Result<()> {
    let header = edit.file.header();
    let dna = edit.file.dna();
    let sdna = dna.find("GridPaintMask").ok_or_else(|| ShimError::missing("GridPaintMask"))?;
    let width = dna.structure(sdna).ok_or_else(|| ShimError::missing("GridPaintMask"))?.size;
    let offset = |name| dna.field(sdna, name).map(|field| field.offset).ok_or_else(|| ShimError::missing(name));
    let (data, level) = (offset("data")?, offset("level")?);
    let table = edit.add(key.old, "GridPaintMask", grids.len())?;
    for (i, (lvl, bytes)) in grids.iter().enumerate() {
        let addr = if bytes.is_empty() { 0 } else { edit.raw(key.old, bytes)?.old() };
        let row = &mut edit.bytes_mut(table)?[i * width..][..width];
        crate::dom::bulk::put_ptr(header.endian, header.pointer_size, &mut row[data..], addr)?;
        crate::dom::bulk::put_i32(header.endian, &mut row[level..], *lvl as i32);
    }
    insert_corner_layer(edit, key, PAINT_MASK, table)
}

fn write_displacement_grids(edit: &mut Edit<'_>, key: Key, grids: &DisplacementGrids, level: u32) -> Result<()> {
    use crate::dom::bulk::{put_i32, put_ptr};
    let mesh = edit.value(key)?;
    let domain = corner_data(mesh);
    let path = format!("{domain}.layers");
    let old = mesh.ptr(&path);
    let existing = displacements(mesh);
    let dna = edit.file.dna();
    let grid_sdna = dna.find("MDisps").ok_or_else(|| ShimError::missing("MDisps"))?;
    let layer_sdna = dna.find("CustomDataLayer").ok_or_else(|| ShimError::missing("CustomDataLayer"))?;
    let grid_width = dna.structure(grid_sdna).unwrap().size;
    let layer_width = dna.structure(layer_sdna).unwrap().size;
    let offset = |sdna, name| dna.field(sdna, name).map(|f| f.offset).ok_or_else(|| ShimError::missing(name));
    let disps_offset = offset(grid_sdna, "disps")?;
    let hidden_offset = offset(grid_sdna, "hidden")?;
    let total_offset = offset(grid_sdna, "totdisp")?;
    let level_offset = dna.field(grid_sdna, "level").map(|f| f.offset);
    let type_offset = offset(layer_sdna, "type")?;
    let data_offset = offset(layer_sdna, "data")?;
    let header = edit.file.header();
    let record_count = grids.grids.len();
    let samples = grids.grid_size * grids.grid_size;
    let previous = existing.map(|(layer, _)| layer.array("data").take(record_count).collect::<Vec<_>>()).unwrap_or_default();
    let table = edit.add(key.old, "MDisps", record_count)?;
    let mut dead = HashSet::new();
    for (i, grid) in grids.grids.iter().enumerate() {
        let old_grid = previous.get(i);
        let addr = if let Some(grid) = grid {
            if grid.len() != samples { return Err(ShimError::invalid("Multires grid sample count mismatch")); }
            let addr = edit.raw_zeroed(key.old, samples * 12)?;
            for (dst, xyz) in edit.bytes_mut(addr)?.chunks_exact_mut(12).zip(grid) {
                for (chunk, sample) in dst.chunks_exact_mut(4).zip(xyz) {
                    put_i32(header.endian, chunk, sample.to_bits() as i32);
                }
            }
            addr.old
        } else { 0 };
        let row = &mut edit.bytes_mut(table)?[i * grid_width..][..grid_width];
        put_ptr(header.endian, header.pointer_size, &mut row[disps_offset..], addr)?;
        put_i32(header.endian, &mut row[total_offset..], if addr == 0 { 0 } else { samples as i32 });
        if let Some(at) = level_offset { put_i32(header.endian, &mut row[at..], level as i32); }
        if let Some(old_grid) = old_grid {
            let hidden = old_grid.ptr("hidden");
            if old_grid.int("totdisp") as usize == samples {
                put_ptr(header.endian, header.pointer_size, &mut row[hidden_offset..], hidden)?;
            } else if hidden != 0 { dead.insert(hidden); }
            let addr = old_grid.ptr("disps");
            if addr != 0 && old_grid.data("disps").is_some() { dead.insert(addr); }
        }
    }
    if let Some((layer, index)) = existing {
        if layer.ptr("data") != 0 { dead.insert(layer.ptr("data")); }
        let layers = Key::data(key.old, old);
        let data = &mut edit.bytes_mut(layers)?[index * layer_width..][..layer_width];
        put_i32(header.endian, &mut data[type_offset..], MDISPS as i32);
        put_ptr(header.endian, header.pointer_size, &mut data[data_offset..], table.old)?;
    } else {
        insert_corner_layer(edit, key, MDISPS, table)?;
    }
    for old in dead { edit.delete(Key::data(key.old, old))?; }
    Ok(())
}

impl NativeEngine {
    pub(in crate::dom) fn object_multires_patch_sculpt_rows(
        &mut self, mesh: Handle, modifier: Handle, side: usize, vertices: &[usize],
        frame: &crate::blend_bridge::multires_geometry::SculptDisplacementFrame,
        rows: &[ba_sculpt::SculptPositionChange],
    ) -> Result<bool> {
        self.writable(modifier)?;
        self.writable(mesh)?;
        let value = self.value(mesh)?;
        let Some((layer, _)) = displacements(value).filter(|(layer, _)| layer.int("flag") & EXTERNAL == 0) else {
            return Ok(false);
        };
        let area = side * side;
        let corners = vertices.len() / area;
        let Some(payloads) = layer.array("data").take(corners + 1).map(|row| {
            let key = Key::data(mesh.old(), row.ptr("disps"));
            let block = self.document().local_block_meta(key.owner, key.old)?;
            (row.int("totdisp") == area as i64 && block.len >= 12 * area).then_some(key)
        }).collect::<Option<Vec<_>>>().filter(|keys| keys.len() == corners) else { return Ok(false); };
        let endian = value.header().endian;

        self.edit(|edit| {
            let mut bytes = Vec::new();
            for (key, chart) in payloads.into_iter().zip(vertices.chunks_exact(area)) {
                let mut start = 0;
                for (i, &v) in chart.iter().enumerate() {
                    let Ok(row) = rows.binary_search_by_key(&v, |row| row.vertex) else { continue; };
                    if !bytes.is_empty() && i != start + bytes.len() / 12 {
                        edit.patch_data(key, 12 * start, &bytes)?;
                        bytes.clear();
                    }
                    if bytes.is_empty() { start = i; }
                    for sample in frame.sample(chart, side, i, rows[row].after) {
                        if !sample.is_finite() {
                            return Err(ShimError::invalid("non-finite Multires displacement"));
                        }
                        bytes.extend(match endian { Endian::Little => sample.to_le_bytes(), Endian::Big => sample.to_be_bytes() });
                    }
                }
                if !bytes.is_empty() {
                    edit.patch_data(key, 12 * start, &bytes)?;
                    bytes.clear();
                }
            }
            Ok(true)
        })
    }

    pub fn object_multires_reshape(&mut self, object: Handle, modifier: Handle, positions: &[[f32; 3]]) -> Result<bool> {
        let level = self.value(modifier)?.int("lvl").max(0) as u32;
        self.object_multires_reshape_at_level(object, modifier, level, positions)
    }

    pub fn object_multires_reshape_at_level(&mut self, object: Handle, modifier: Handle, level: u32, positions: &[[f32; 3]]) -> Result<bool> {
        self.object_multires_reshape_from_cage(object,modifier,level,positions,None)
    }

    pub(in crate::dom) fn object_multires_reshape_from_cage(&mut self,object:Handle,modifier:Handle,level:u32,
        positions:&[[f32;3]],cage:Option<&ba_blend::mesh::Mesh>)->Result<bool> {
        use ba_blend::multires::MultiresSettings;
        use crate::blend_bridge::multires_geometry::reshape_grids;
        self.writable(modifier)?;
        let mesh = self.ptr(object, "data")?.ok_or_else(|| ShimError::missing("Multires mesh"))?;
        self.writable(mesh)?;
        if self.multires_external_path(mesh)?.is_some_and(|(_, resident)| !resident) {
            return Err(ShimError::unsupported("external Multires displacement grid must be loaded for reshape"));
        }
        let source = self.mesh_read_columns(mesh)?;
        let settings = MultiresSettings::read(self.value(modifier)?).ok_or_else(|| ShimError::invalid("expected Multires modifier"))?;
        let level = level.min(settings.total_level);
        if level == 0 || source.corner_verts.is_empty() { return Ok(false); }
        let grids = self.document().multires_displacements(&source)?;
        let Some(next) = reshape_grids(cage.unwrap_or(&source), settings, grids, level, positions).map_err(|e| ShimError::invalid(e.to_string()))? else { return Ok(false); };
        self.edit(|edit| write_displacement_grids(edit, mesh.key, &next, settings.total_level))?;
        Ok(true)
    }

    pub fn object_multires_rebuild(&mut self, object: Handle, modifier: Handle, once: bool) -> Result<usize> {
        use ba_blend::multires::MultiresSettings;
        use crate::blend_bridge::multires_geometry::rebuild_grids;
        self.writable(modifier)?;
        let mesh = self.ptr(object, "data")?.ok_or_else(|| ShimError::missing("Multires mesh"))?;
        self.writable(mesh)?;
        if self.multires_external_path(mesh)?.is_some() {
            return Err(ShimError::unsupported("pack external Multires displacement grids before rebuilding"));
        }
        let source = self.mesh_read_columns(mesh)?;
        let settings = MultiresSettings::read(self.value(modifier)?).ok_or_else(|| ShimError::invalid("expected Multires modifier"))?;
        let existing = self.document().multires_displacements(&source)?;
        let Some((source, grids, added, maps)) = rebuild_grids(source, settings, existing, once).map_err(|err| ShimError::invalid(err.to_string()))? else { return Ok(0); };
        let total = settings.total_level + added;
        let row = self.value(mesh)?;
        let paint_masks = rebuild_paint_masks(row, &maps[3])?;
        let mut key_positions = Vec::new();
        if let Some(key) = row.follow("key") {
            self.writable(self.handle(Key::id(key.old()))?)?;
            for block in key.list("block") {
                let bytes = block.data("data").ok_or_else(|| ShimError::missing("shape key positions"))?;
                let points = remap_rows(bytes, &maps[0], 12)?;
                key_positions.push((Key::data(key.old(), block.old()), block.ptr("data"), points));
            }
        }
        use crate::dom::{MeshAttributeColumn as Column, MeshAttributeDomain as Domain, MeshAttributeType as Ty, MeshAttributeValues as Values};
        let mut attributes = Vec::new();
        for attribute in Self::mesh_attributes_from_data(row)? {
            let name = attribute.name;
            if matches!(name.as_str(), "position" | ".edge_verts" | ".corner_vert" | ".corner_edge") || name.starts_with(".select_") {
                continue;
            }
            let Some(domain) = Domain::from_name(attribute.domain) else { continue; };
            let Some(ty) = Ty::from_name(attribute.data_type) else { continue; };
            let width = ty.width();
            let map = &maps[match domain { Domain::Point => 0, Domain::Edge => 1, Domain::Face => 2, Domain::Corner => 3 }];
            let values = match Self::mesh_attribute_column(row, &name)? {
                Some(Column::Floats(values)) => Column::Floats(remap_rows(&values, map, width)?),
                Some(Column::Ints(values)) => Column::Ints(remap_rows(&values, map, width)?),
                None => continue,
            };
            attributes.push((name, domain, ty, values));
        }
        let metadata = ["active_uv_map_attribute", "default_uv_map_attribute", "active_color_attribute", "default_color_attribute"]
            .map(|field| (field, row.string(field).to_owned()));
        self.transaction(|engine| {
            if settings.total_level != 0 || paint_masks.is_some() {
                engine.edit(|edit| resized_layers(edit, edit.value(mesh.key)?, mesh.key, 0, None, 0))?;
            }
            engine.mesh_replace_multires_base(mesh, &source)?;
            if !source.weights.is_empty() { engine.replace_object_weights(object, &source.weights.to_rows())?; }
            for (name, domain, ty, values) in &attributes {
                let values = match values {
                    Column::Floats(values) => Values::Floats(values),
                    Column::Ints(values) => Values::Ints(values),
                };
                engine.mesh_attribute_set(mesh, name, *domain, *ty, values)?;
            }
            engine.edit(|edit| {
                for (field, name) in &metadata {
                    let row = edit.value(mesh.key)?;
                    if row.field(field).is_some() && row.string(field) != name {
                        let next = if name.is_empty() { 0 } else { edit.c_string(mesh.old(), name)?.old() };
                        edit.ptr(mesh.key, field, next)?;
                    }
                }
                Ok(())
            })?;
            engine.edit(|edit| {
                let mut old_blocks = HashSet::new();
                for (block, previous, points) in &key_positions {
                    let data = if points.is_empty() { 0 } else { edit.raw(block.owner, points)?.old() };
                    edit.ptr(*block, "data", data)?;
                    edit.int(*block, "totelem", source.positions.len() as i64)?;
                    if *previous != 0 && old_blocks.insert(*previous) { edit.delete(Key::data(block.owner, *previous))?; }
                }
                write_displacement_grids(edit, mesh.key, &grids, total)?;
                edit.int(modifier.key, "totlvl", i64::from(total))?;
                edit.int(modifier.key, "lvl", if once { 0 } else { i64::from(settings.level + added) })?;
                edit.int(modifier.key, "sculptlvl", if once { 0 } else { i64::from(settings.sculpt_level + added) })?;
                edit.int(modifier.key, "renderlvl", i64::from(settings.render_level + added))
            })?;
            if let Some(masks) = &paint_masks { engine.edit(|edit| write_paint_masks(edit, mesh.key, masks))?; }
            Ok(())
        })?;
        Ok(added as usize)
    }

    pub fn multires_external_bytes(&self, mesh: Handle) -> Result<Option<Vec<u8>>> {
        let mesh = self.value(mesh)?;
        let Some((layer,_)) = displacements(mesh) else { return Ok(None); };
        if layer.int("flag") & EXTERNAL != 0 { return Ok(None); }
        let corners = mesh.int("corners_num").max(mesh.int("totloop")).max(0) as usize;
        let mut total: usize = 0;
        for grid in layer.array("data").take(corners) {
            total = total.checked_add(disps_bytes(grid)?).ok_or_else(|| ShimError::range("BCDF payload size"))?;
        }
        let mut bytes = vec![0;112usize.checked_add(total).ok_or_else(|| ShimError::range("BCDF file size"))?];
        bytes[..4].copy_from_slice(b"BCDF");
        for (at,value) in [(8,20u32),(12,1),(16,1),(20,4),(24,88),(40,MDISPS as u32)] {
            bytes[at..at+4].copy_from_slice(&value.to_le_bytes());
        }
        bytes[32..40].copy_from_slice(&(total as u64).to_le_bytes());
        let name = layer.string("name").as_bytes();
        bytes[44..44+name.len().min(63)].copy_from_slice(&name[..name.len().min(63)]);
        let mut at = 112;
        for grid in layer.array("data").take(corners) {
            let len = disps_bytes(grid)?;
            if len > 0 {
                let data = grid.data("disps").and_then(|data| data.get(..len))
                    .ok_or_else(|| ShimError::invalid("truncated Multires displacement data"))?;
                write_grid_words(mesh.header().endian,data,&mut bytes[at..at+len]);
                at += len;
            }
        }
        Ok(Some(bytes))
    }

    pub fn multires_mark_external(&mut self, mesh: Handle, absolute: &str, relative: bool) -> Result<()> {
        self.writable(mesh)?;
        let value = self.value(mesh)?;
        let (layer,index) = displacements(value).ok_or_else(|| ShimError::missing("Multires displacement layer"))?;
        let domain = corner_data(value);
        let external = value.ptr(&format!("{domain}.external"));
        let address = value.ptr(&format!("{domain}.layers"));
        let flags = layer.int("flag");
        let path = crate::dom::library::storage_path(&self.file_path(),absolute,relative);
        self.edit(|e| {
            let key = if external == 0 { e.add(mesh.old(),"CustomDataExternal",1)? } else { Key::data(mesh.old(),external) };
            let field = multires_external_field(e.value(key)?);
            e.string(key,field,&path)?;
            e.ptr(mesh.key,&format!("{domain}.external"),key.old)?;
            set_layer_flag(e,mesh.old(),address,index,flags | EXTERNAL | IN_MEMORY)
        })
    }

    pub fn multires_external_path(&self, mesh: Handle) -> Result<Option<(String,bool)>> {
        let mesh = self.value(mesh)?;
        let Some((layer,_)) = displacements(mesh).filter(|(layer,_)| layer.int("flag") & EXTERNAL != 0) else { return Ok(None); };
        let path = mesh.follow(&format!("{}.external",corner_data(mesh))).filter(|v| v.ty() == "CustomDataExternal")
            .ok_or_else(|| ShimError::missing("Multires external path"))?;
        let resident = layer.int("flag") & IN_MEMORY != 0 && layer.array("data")
            .all(|grid| grid.int("totdisp") == 0 || grid.ptr("disps") != 0 && grid.data("disps").is_some());
        Ok(Some((path.string(multires_external_field(path)).into(),resident)))
    }

    fn multires_modifier_mesh(&self, modifier: Handle) -> Result<Handle> {
        if self.value(modifier)?.ty() != "MultiresModifierData" {
            return Err(ShimError::rna_type("expected a MultiresModifier"));
        }
        let object = self.handle(Key::id(modifier.owner()))?;
        self.ptr(object, "data")?.ok_or_else(|| ShimError::missing("Multires mesh"))
    }

    pub fn multires_modifier_is_external(&self, modifier: Handle) -> Result<bool> {
        let mesh = self.value(self.multires_modifier_mesh(modifier)?)?;
        Ok(displacements(mesh).is_some_and(|(layer, _)| layer.int("flag") & EXTERNAL != 0))
    }

    pub fn multires_modifier_filepath(&self, modifier: Handle) -> Result<&str> {
        let mesh = self.value(self.multires_modifier_mesh(modifier)?)?;
        Ok(mesh.follow(&format!("{}.external", corner_data(mesh)))
            .map_or("", |external| external.string(multires_external_field(external))))
    }

    pub fn set_multires_modifier_filepath(&mut self, modifier: Handle, path: &str) -> Result<()> {
        self.writable(modifier)?;
        let mesh = self.multires_modifier_mesh(modifier)?;
        self.writable(mesh)?;
        let value = self.value(mesh)?;
        let domain = corner_data(value);
        let Some(external) = value.follow(&format!("{domain}.external")) else { return Ok(()); };
        let field = multires_external_field(external);
        if external.string(field) == path { return Ok(()); }
        let key = Key::data(mesh.old(), external.old());
        let layers = value.ptr(&format!("{domain}.layers"));
        let external_displacements = displacements(value).map(|(layer, index)| (index, layer.int("flag")));
        self.edit(|e| {
            e.string(key, field, path)?;
            if let Some((index, flags)) = external_displacements.filter(|&(_, flags)| flags & EXTERNAL != 0) {
                set_layer_flag(e, mesh.old(), layers, index, flags & !IN_MEMORY)?;
            }
            Ok(())
        })
    }

    pub fn multires_pack_external(&mut self, mesh: Handle, bytes: Option<&[u8]>) -> Result<()> {
        self.writable(mesh)?;
        let value = self.value(mesh)?;
        let (layer,index) = displacements(value).ok_or_else(|| ShimError::missing("Multires displacement layer"))?;
        let flags = layer.int("flag");
        let domain = corner_data(value);
        let layer_array = value.ptr(&format!("{domain}.layers"));
        let records = layer.ptr("data");
        let corners = value.int("corners_num").max(value.int("totloop")).max(0) as usize;
        let next = bytes.map(cdf_payload).transpose()?;
        self.edit(|e| {
            if let Some((data,endian)) = next {
                let key = Key::data(mesh.old(),records);
                let sdna = e.file.dna().find("MDisps").ok_or_else(|| ShimError::missing("MDisps SDNA"))?;
                let stride = e.file.dna().structure(sdna).unwrap().size;
                let pointer = e.file.dna().field(sdna,"disps").ok_or_else(|| ShimError::missing("MDisps.disps"))?.offset;
                let header = e.file.header();
                let mut at = 0;
                let mut dead = HashSet::new();
                for (index,grid) in e.file.array(records).take(corners).enumerate() {
                    let len = disps_bytes(grid)?;
                    if len == 0 { continue; }
                    let bytes = data.get(at..at+len).ok_or_else(|| ShimError::invalid("BCDF does not fit the Multires grid"))?;
                    let new = e.raw_zeroed(mesh.old(),len)?;
                    let out = e.bytes_mut(new)?;
                    if endian != header.endian {
                        for (from,to) in bytes.as_chunks::<4>().0.iter().zip(out.as_chunks_mut::<4>().0) {
                            *to = [from[3],from[2],from[1],from[0]];
                        }
                    } else { out.copy_from_slice(bytes); }
                    let off = index*stride+pointer;
                    write_uint_slice(header.endian,&mut e.bytes_mut(key)?[off..off+header.pointer_size],new.old)?;
                    if grid.data("disps").is_some() { dead.insert(grid.ptr("disps")); }
                    at+=len;
                }
                if at != data.len() { return Err(ShimError::invalid("BCDF layer size does not match the Multires grid")); }
                for old in dead { e.delete(Key::data(mesh.old(),old))?; }
            }
            set_layer_flag(e,mesh.old(),layer_array,index,(flags & !EXTERNAL) | IN_MEMORY)
        })
    }

    pub fn multires_delete_higher_levels(&mut self, object: Handle, modifier: Handle) -> Result<()> {
        self.writable(modifier)?;
        let mesh = self.ptr(object,"data")?.ok_or_else(|| ShimError::missing("Multires needs mesh data"))?;
        self.writable(mesh)?;
        let sculpt = self.value(object)?.int("mode") == 2;
        let md = self.value(modifier)?;
        let total = md.int("totlvl");
        let level = md.int(if sculpt { "sculptlvl" } else { "lvl" });
        if level >= total { return Ok(()); }
        let grid = DisplacementGrids::side_for_level(total as u32).ok_or_else(|| ShimError::invalid("invalid Multires total level"))?;
        let new = DisplacementGrids::side_for_level(level as u32);
        self.edit(|e| {
            let file = e.file;
            resized_layers(e,e.value(mesh.key)?,mesh.key,grid,new,level)?;
            e.int(modifier.key,"totlvl",level)?;
            for field in ["lvl","sculptlvl","renderlvl"] {
                if field != "lvl" || !sculpt { e.int(modifier.key,field,level)?; }
            }
            for ob in file.ids("OB").filter(|ob| ob.old() != object.old() && ob.ptr("data") == mesh.old() && ob.ptr("id.lib") == 0) {
                for md in ob.list("modifiers").filter(|md| md.ty() == "MultiresModifierData") {
                    let key = Key::data(ob.old(),md.old());
                    e.int(key,"totlvl",level)?;
                    for field in ["lvl","sculptlvl","renderlvl"] { e.int(key,field,md.int(field).min(level))?; }
                }
            }
            Ok(())
        })
    }
}
