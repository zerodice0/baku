use super::{Edit, Handle, Key, Kind, NativeEngine, Result, ShimError, Value, edit::write_uint};
use ba_blend::Endian;

const TABLE: &str = "attribute_storage.dna_attributes";
const COUNT: &str = "attribute_storage.dna_attributes_num";
const SELECT: &str = ".selection";

#[derive(Clone, Copy)]
struct Column<'a> {
    name: &'a str,
    ty: i64,
    name_old: u64,
    storage: u64,
    data: u64,
    bytes: &'a [u8],
    stride: usize,
    single: bool,
}

fn point_count(v: Value<'_>) -> Result<usize> {
    usize::try_from(v.int("totpoint")).map_err(|_| ShimError::invalid("negative point count"))
}

fn columns(v: Value<'_>) -> Result<Vec<Column<'_>>> {
    v.array(TABLE).take(v.int(COUNT).max(0) as usize).map(|row| {
        let ty = row.int("data_type");
        let stride = match ty {
            0 | 1 => 1,
            2 | 3 | 5 | 9 => 4,
            4 | 6 => 8,
            7 => 12,
            8 => 64,
            10 | 11 | 13 => 16,
            12 => {
                let dna = v.file().dna();
                dna.find("MStringProperty").and_then(|sdna| dna.structure(sdna))
                    .ok_or_else(|| ShimError::missing("MStringProperty"))?.size
            }
            _ => return Err(ShimError::invalid("unknown point attribute type")),
        };
        let storage = row.follow("data").ok_or_else(|| ShimError::missing("point attribute storage"))?;
        Ok(Column {
            name: row.string("name"), ty, name_old: row.ptr("name"), storage: storage.old(),
            data: storage.ptr("data"), bytes: storage.data("data").unwrap_or_default(), stride,
            single: row.int("storage_type") == 1 || storage.int("is_single") != 0,
        })
    }).collect()
}

fn f32_at(data: &[u8], endian: Endian) -> f32 {
    let bytes = [data[0], data[1], data[2], data[3]];
    match endian { Endian::Little => f32::from_le_bytes(bytes), Endian::Big => f32::from_be_bytes(bytes) }
}

impl<'a> Column<'a> {
    fn row(self, index: usize) -> Result<&'a [u8]> {
        let start = if self.single { 0 } else { index * self.stride };
        self.bytes.get(start..start + self.stride).ok_or_else(|| ShimError::invalid("truncated point attribute"))
    }
}

fn selection(columns: &[Column<'_>], count: usize, endian: Endian) -> Result<Option<Vec<f32>>> {
    let Some(s) = columns.iter().find(|c| c.name == SELECT) else { return Ok(None); };
    (0..count).map(|i| s.row(i).map(|b| if s.ty == 5 { f32_at(b, endian) } else if b[0] != 0 { 1. } else { 0. }))
        .collect::<Result<Vec<_>>>().map(Some)
}

fn element_field(e: &mut Edit<'_>, table: Key, i: usize, name: &str, bits: u64) -> Result<()> {
    let dna = e.file.dna();
    let schema = dna.find("Attribute").ok_or_else(|| ShimError::missing("Attribute schema"))?;
    let size = dna.structure(schema).ok_or_else(|| ShimError::missing("Attribute schema"))?.size;
    let field = dna.field(schema, name).ok_or_else(|| ShimError::missing(name))?;
    let offset = i * size + field.offset;
    let width = field.size;
    let endian = e.file.header().endian;
    write_uint(endian, &mut e.bytes_mut(table)?[offset..offset + width], bits)
}

fn attribute_table(e: &mut Edit<'_>, cloud: Key, count: usize) -> Result<Key> {
    let old = e.value(cloud)?.ptr(TABLE);
    let table = e.add(cloud.owner, "Attribute", count)?;
    e.ptr(cloud, TABLE, table.old)?;
    e.int(cloud, COUNT, count as i64)?;
    if old != 0 { e.delete(Key::data(cloud.owner, old))?; }
    Ok(table)
}

fn release(e: &mut Edit<'_>, owner: u64, address: u64) -> Result<()> {
    if address != 0 { e.delete(Key::data(owner, address))?; }
    Ok(())
}

fn array(e: &mut Edit<'_>, owner: u64, count: usize, ty: i64, mut bytes: Vec<u8>, single: bool) -> Result<Key> {
    let data = if bytes.is_empty() { 0 } else if ty == 12 {
        let block = e.add(owner, "MStringProperty", if single { 1 } else { count })?;
        e.bytes_mut(block)?.copy_from_slice(&bytes);
        block.old
    } else {
        e.add_owned_raw_data(owner, std::mem::take(&mut bytes))?.old
    };
    let key = e.add(owner, if single { "AttributeSingle" } else { "AttributeArray" }, 1)?;
    e.ptr(key, "data", data)?;
    if !single { e.int(key, "size", count as i64)?; }
    Ok(key)
}

fn entry(e: &mut Edit<'_>, table: Key, index: usize, name: u64, ty: i64, storage: u64, single: bool) -> Result<()> {
    element_field(e, table, index, "name", name)?;
    element_field(e, table, index, "data_type", ty as u64)?;
    element_field(e, table, index, "storage_type", u64::from(single))?;
    element_field(e, table, index, "data", storage)
}

fn build_rows(e: &mut Edit<'_>, cloud: Key, attrs: &[Column<'_>], rows: &[usize], duplicate: bool) -> Result<()> {
    let table = Key::data(cloud.owner, e.value(cloud)?.ptr(TABLE));
    for (i, col) in attrs.iter().copied().enumerate() {
        if col.single || col.name == SELECT && duplicate { continue; }
        let mut bytes = Vec::with_capacity(rows.len() * col.stride);
        for &source in rows {
            bytes.extend_from_slice(col.row(source)?);
        }
        let block = array(e, cloud.owner, rows.len(), col.ty, bytes, false)?;
        element_field(e, table, i, "storage_type", 0)?;
        element_field(e, table, i, "data", block.old)?;
        release(e, cloud.owner, col.storage)?;
        release(e, cloud.owner, col.data)?;
    }
    e.int(cloud, "totpoint", rows.len() as i64)
}

fn write_selection(e: &mut Edit<'_>, cloud: Key, attrs: &[Column<'_>], values: Option<&[f32]>, force_bool: bool) -> Result<()> {
    let existing = attrs.iter().position(|a| a.name == SELECT);
    if values.is_none() && existing.is_none() { return Ok(()); }
    let (table, index) = match (values, existing) {
        (None, Some(i)) => {
            let new = attribute_table(e, cloud, attrs.len() - 1)?;
            let active = e.value(cloud)?.int("attributes_active_index");
            if active >= i as i64 && active >= 0 {
                e.int(cloud,"attributes_active_index",if active==i as i64 {-1} else {active-1})?;
            }
            for (j, col) in attrs.iter().enumerate().filter(|(j, _)| *j != i) {
                let stored_single = col.single && e.value(Key::data(cloud.owner, col.storage))?.ty() == "AttributeSingle";
                entry(e, new, j - usize::from(j > i), col.name_old, col.ty, col.storage, stored_single)?;
            }
            let col = attrs[i];
            release(e, cloud.owner, col.name_old)?;
            release(e, cloud.owner, col.storage)?;
            release(e, cloud.owner, col.data)?;
            return Ok(());
        }
        (Some(_), Some(i)) => (Key::data(cloud.owner, e.value(cloud)?.ptr(TABLE)), i),
        (Some(_), None) => {
            let new = attribute_table(e, cloud, attrs.len() + 1)?;
            let old = e.value(cloud)?.ptr(TABLE);
            if old != 0 && !attrs.is_empty() {
                let bytes = e.file.local_payload(cloud.owner, old).ok_or_else(|| ShimError::missing("point attributes"))?;
                let source_len = bytes.len();
                e.bytes_mut(new)?[..source_len].copy_from_slice(bytes);
            }
            (new, attrs.len())
        }
        (None, None) => return Ok(()),
    };
    let values = values.unwrap_or_default();
    let floats = !force_bool && existing.is_some_and(|i| attrs[i].ty == 5);
    let bytes = if floats {
        let endian = e.file.header().endian;
        values.iter().flat_map(|&v| match endian { Endian::Little => v.to_le_bytes(), Endian::Big => v.to_be_bytes() }).collect()
    } else {
        values.iter().map(|&v| u8::from(v != 0.)).collect()
    };
    let storage = array(e, cloud.owner, values.len(), if floats { 5 } else { 0 }, bytes, false)?;
    let name = if let Some(i) = existing {
        let col = attrs[i];
        release(e, cloud.owner, col.storage)?;
        release(e, cloud.owner, col.data)?;
        col.name_old
    } else {
        e.c_string(cloud.owner, SELECT)?.old
    };
    entry(e, table, index, name, if floats { 5 } else { 0 }, storage.old, false)
}

impl NativeEngine {
    pub fn pointcloud_any_selected(&self, cloud: Handle) -> Result<bool> {
        let v = self.value(cloud)?;
        let count = point_count(v)?;
        Ok(selection(&columns(v)?, count, v.header().endian)?.map_or(count > 0, |s| s.iter().any(|&v| v != 0.)))
    }

    pub fn pointcloud_select_edit(&mut self, cloud: Handle, action: &str, random: Option<&[bool]>) -> Result<()> {
        self.writable(cloud)?;
        self.edit(|e| {
            let v = e.value(cloud.key)?;
            let n = point_count(v)?;
            let cols = columns(v)?;
            if action == "SELECT" && random.is_none() { return write_selection(e, cloud.key, &cols, None, false); }
            let mut selected = selection(&cols, n, v.header().endian)?.unwrap_or_else(|| vec![1.; n]);
            if let Some(random) = random {
                let reset = !selected.iter().any(|&v| v != 0.);
                for (weight, &keep) in selected.iter_mut().zip(random) {
                    if !keep { *weight = 0.; } else if reset { *weight = 1.; }
                }
            } else if action == "DESELECT" {
                selected.fill(0.);
            } else if action == "INVERT" {
                for value in &mut selected { *value = 1. - *value; }
            }
            write_selection(e, cloud.key, &cols, Some(&selected), false)
        })
    }

    pub fn pointcloud_topology_edit(&mut self, cloud: Handle, duplicate: bool) -> Result<bool> {
        self.writable(cloud)?;
        self.edit(|e| {
            let v = e.value(cloud.key)?;
            let n = point_count(v)?;
            let cols = columns(v)?;
            let weights = selection(&cols, n, v.header().endian)?;
            let chosen = |i: usize| weights.as_ref().is_none_or(|s| s[i] != 0.);
            if !(0..n).any(chosen) {return Ok(false);}
            let rows: Vec<_> = if duplicate {
                (0..n).chain((0..n).filter(|&i| chosen(i))).collect()
            } else {
                (0..n).filter(|&i| !chosen(i)).collect()
            };
            if rows.len() > i32::MAX as usize { return Err(ShimError::range("point count overflow")); }
            build_rows(e, cloud.key, &cols, &rows, duplicate)?;
            if duplicate {
                let mut result = vec![1.; rows.len()];
                result[..n].fill(0.);
                if cols.iter().all(|c| c.name != SELECT) {
                    // Preserve the new payload pointers when extending the table.
                    let old = Key::data(cloud.owner(), v.ptr(TABLE));
                    let updated = if cols.is_empty() { Vec::new() } else { e.bytes(old)?.to_vec() };
                    let new = attribute_table(e, cloud.key, cols.len() + 1)?;
                    e.bytes_mut(new)?[..updated.len()].copy_from_slice(&updated);
                    let key = e.c_string(cloud.owner(), SELECT)?;
                    let data = array(e, cloud.owner(), rows.len(), 0, result.into_iter().map(|v| u8::from(v != 0.)).collect(), false)?;
                    entry(e, new, cols.len(), key.old, 0, data.old, false)?;
                } else {
                    write_selection(e, cloud.key, &cols, Some(&result), true)?;
                }
            }
            Ok(true)
        })
    }

    /// Point RNA uses the radius attribute for either PointCloud representation.
    pub fn pointcloud_radius(&mut self, cloud: Handle, index: usize, set: Option<f32>) -> Result<f32> {
        use ba_blend::mesh::ATTR_FLOAT;
        const DEFAULT_RADIUS: f32 = 0.01;
        let record = self.value(cloud)?;
        if record.ty() != "PointCloud" {
            return Err(ShimError::rna_type("expected a PointCloud"));
        }
        let count = record.int("totpoint").max(0) as usize;
        if index >= count {
            return Err(ShimError::range("PointCloud point index"));
        }
        let endian = record.header().endian;
        let radius = self.rna_geometry_attribute(cloud, "radius").ok()
            .map(|(attr, _)| attr)
            .filter(|attr| attr.int("data_type") == i64::from(ATTR_FLOAT) && attr.int("domain") == 0);
        if let Some(set) = set {
            let encode = |n: f32| match endian {
                Endian::Little => n.to_le_bytes(),
                Endian::Big => n.to_be_bytes(),
            };
            if radius.is_some() {
                self.rna_geometry_attribute_write(cloud, "radius", Some(index), encode(set).to_vec())?;
            } else {
                let mut dense = encode(DEFAULT_RADIUS).repeat(count);
                dense[index * 4..index * 4 + 4].copy_from_slice(&encode(set));
                self.point_geometry_attribute_write(cloud, "radius", ATTR_FLOAT as u64, 0, count, dense)?;
            }
            return Ok(set);
        }
        let Some(radius) = radius else { return Ok(DEFAULT_RADIUS); };
        let storage = radius.follow("data").ok_or_else(|| ShimError::invalid("missing point radius storage"))?;
        let single = radius.int("storage_type") == 1 || storage.int("is_single") != 0;
        let offset = if single { 0 } else { index * 4 };
        let bytes = storage.data("data").and_then(|bytes| bytes.get(offset..offset + 4))
            .and_then(|bytes| bytes.try_into().ok()).ok_or_else(|| ShimError::invalid("truncated point radius"))?;
        Ok(match endian {
            Endian::Little => f32::from_le_bytes(bytes),
            Endian::Big => f32::from_be_bytes(bytes),
        })
    }

    /// `PointCloud.resize`: keep the first points and zero the new ones.
    pub fn pointcloud_resize(&mut self, cloud: Handle, size: usize) -> Result<()> {
        self.writable(cloud)?;
        if size > i32::MAX as usize {
            return Err(ShimError::range("point count overflow"));
        }
        self.edit(|e| {
            let v = e.value(cloud.key)?;
            let old = point_count(v)?;
            if old == size {
                return Ok(());
            }
            let cols = columns(v)?;
            let table = Key::data(cloud.owner(), v.ptr(TABLE));
            for (i, col) in cols.iter().copied().enumerate() {
                if col.single {
                    continue;
                }
                let mut bytes = Vec::with_capacity(size * col.stride);
                for source in 0..old.min(size) {
                    bytes.extend_from_slice(col.row(source)?);
                }
                bytes.resize(size * col.stride, 0);
                let block = array(e, cloud.owner(), size, col.ty, bytes, false)?;
                element_field(e, table, i, "storage_type", 0)?;
                element_field(e, table, i, "data", block.old)?;
                release(e, cloud.owner(), col.storage)?;
                release(e, cloud.owner(), col.data)?;
            }
            if old == 0 && size > 0 && cols.iter().all(|col| col.name != "position") {
                let previous = if cols.is_empty() { Vec::new() } else { e.bytes(table)?.to_vec() };
                let table = attribute_table(e, cloud.key, cols.len() + 1)?;
                e.bytes_mut(table)?[..previous.len()].copy_from_slice(&previous);
                let name = e.c_string(cloud.owner(), "position")?;
                let ty = i64::from(ba_blend::mesh::ATTR_FLOAT3);
                let storage = array(e, cloud.owner(), size, ty, vec![0; size * 12], false)?;
                entry(e, table, cols.len(), name.old, ty, storage.old, false)?;
            }
            e.int(cloud.key, "totpoint", size as i64)
        })
    }

    pub fn pointcloud_separate_cloud(&mut self, cloud: Handle) -> Result<Option<Handle>> {
        self.writable(cloud)?;
        if !self.pointcloud_any_selected(cloud)? { return Ok(None); }
        self.transaction(|engine| {
            let copy = engine.copy_id(cloud)?;
            engine.edit(|e| {
                let v = e.value(copy.key)?;
                let n = point_count(v)?;
                let attrs = columns(v)?;
                let weights = selection(&attrs, n, v.header().endian)?;
                if let Some(weights) = weights {
                    let rows = (0..n).filter(|&i| weights[i] != 0.).collect::<Vec<_>>();
                    build_rows(e, copy.key, &attrs, &rows, false)?;
                }
                Ok(())
            })?;
            engine.pointcloud_topology_edit(cloud, false)?;
            Ok(Some(copy))
        })
    }

    pub fn pointcloud_separate_object(&mut self, object: Handle, data: Handle) -> Result<Handle> {
        let copy = self.copy_id(object)?;
        self.set_ptr(copy, "data", Some(data))?;
        self.edit(|e| e.int(copy.key, "mode", 0))?;
        let master = self.ptr(self.active_scene()?, "collection")?;
        for collection in master.into_iter().chain(self.items(Kind::Collection)) {
            if self.value(collection)?.ptr("id.lib") == 0 && self.collection_contains_object(collection, object)? {
                self.link_object(collection, copy)?;
            }
        }
        // Blender's duplicate keeps the source base selected.
        if self.object_selected(object)? {
            self.set_object_selected(copy, true)?;
        }
        Ok(copy)
    }

    pub fn pointcloud_active_attribute(&self, cloud: Handle) -> Result<Option<(String, i64)>> {
        let v = self.value(cloud)?;
        let i = v.int("attributes_active_index");
        Ok(usize::try_from(i).ok().and_then(|i| v.array(TABLE).nth(i))
            .map(|row| (row.string("name").to_owned(), row.int("data_type")))
            .filter(|(name, ty)| !name.is_empty() && !matches!(ty, 8 | 11 | 12)))
    }

    pub fn pointcloud_set_attribute(&mut self, cloud: Handle, name: &str, source_type: i64, value: [f64; 4]) -> Result<()> {
        self.writable(cloud)?;
        self.edit(|e| {
            let v = e.value(cloud.key)?;
            let n = point_count(v)?;
            let cols = columns(v)?;
            let Some(i) = cols.iter().position(|c| c.name == name) else { return Ok(()); };
            let col = cols[i];
            let endian = v.header().endian;
            let Some(bytes) = attribute_value(source_type, col.ty, value, endian) else { return Ok(()); };
            let mask = selection(&cols, n, endian)?;
            let selected = |i: usize| mask.as_ref().is_none_or(|s| s[i] != 0.);
            if !(0..n).any(selected) { return Ok(()); }
            let all = (0..n).all(selected);
            if all || col.single {
                let payload = if all { bytes } else {
                    let mut payload = Vec::with_capacity(n * col.stride);
                    for i in 0..n { payload.extend_from_slice(if selected(i) { &bytes } else { col.row(i)? }); }
                    payload
                };
                let block = array(e, cloud.owner(), n, col.ty, payload, all)?;
                let table = Key::data(cloud.owner(), v.ptr(TABLE));
                element_field(e, table, i, "storage_type", u64::from(all))?;
                element_field(e, table, i, "data", block.old)?;
                release(e, cloud.owner(), col.data)?;
                release(e, cloud.owner(), col.storage)?;
            } else {
                let out = e.bytes_mut(Key::data(cloud.owner(), col.data))?;
                for i in (0..n).filter(|&i| selected(i)) {
                    out[i * col.stride..(i + 1) * col.stride].copy_from_slice(&bytes);
                }
            }
            Ok(())
        })
    }
}

fn attribute_value(from: i64, to: i64, mut v: [f64; 4], endian: Endian) -> Option<Vec<u8>> {
    let width = match from { 0 | 1 | 3 | 5 => 1, 2 | 4 | 6 => 2, 7 => 3, 9 | 10 | 13 => 4, _ => return None };
    if from == 1 { v[0] = f64::from(v[0] as i32 as i8); }
    if from == 2 { for x in &mut v[..2] { *x = f64::from(*x as i32 as i16); } }
    let encode = |x:f64,i| {
        let x=x.clamp(0.,1.);
        let encoded=if i==3{x}else if x<0.0031308{12.92*x}else{1.055*x.powf(1./2.4)-0.055};
        (encoded*255.).round() as u8
    };
    let from_byte = (from==9).then(||std::array::from_fn::<_,4,_>(|i|encode(v[i],i)));
    if let Some(bytes)=from_byte {
        if to==9 {return Some(bytes.to_vec());}
        for (i,&byte) in bytes.iter().enumerate() {
            let x=f64::from(byte)/255.;
            v[i]=if i==3{x}else if x<=0.04045{x/12.92}else{((x+0.055)/1.055).powf(2.4)};
        }
    }
    let color = matches!(from, 9 | 10);
    let avg = if color { 0.2126 * v[0] + 0.7152 * v[1] + 0.0722 * v[2] }
        else if matches!((from,to),(2|4,1|3)) { v[0]+((v[1]-v[0])*0.5).trunc() }
        else { f64::from(v[..width].iter().map(|&x|x as f32).sum::<f32>() / width as f32) };
    let bool_value = if color || width==1 { avg > 0. } else { v[..width].iter().any(|&x| x != 0.) };
    let scalar = width == 1;
    let vector = |w: usize| {
        if scalar { [v[0]; 4] } else {
            let mut out = v;
            if w > width { out[width..].fill(0.); }
            out
        }
    };
    let int = |x: f64| x as i32;
    let mut out = Vec::new();
    let mut put = |bits: u64, width: usize| {
        let start = out.len(); out.resize(start + width, 0);
        write_uint(endian, &mut out[start..], bits).ok()
    };
    match to {
        0 => { put(u64::from(bool_value), 1)?; }
        1 => { put(u64::from(int(avg).clamp(-128, 127) as u8), 1)?; }
        2 | 4 => {
            for x in vector(2).into_iter().take(2) {
                if to == 2 { put(u64::from(int(x) as u16), 2)?; }
                else { put(u64::from(int(x) as u32), 4)?; }
            }
        }
        3 => { put(u64::from(int(avg) as u32), 4)?; }
        5 => { put(u64::from((avg as f32).to_bits()), 4)?; }
        6 | 7 | 13 => {
            let n = match to { 6 => 2, 7 => 3, _ => 4 };
            for x in vector(n).into_iter().take(n) { put(u64::from((x as f32).to_bits()), 4)?; }
        }
        11 if matches!(from,5|6|7|13) => {
            let [x,y,z,w]=vector(if from==13{4}else{3}).map(|x|x as f32);
            let q=if from==13 {glam::Quat::from_xyzw(y,z,w,x)} else {
                glam::Quat::from_euler(glam::EulerRot::XYZEx,x,y,z)
            };
            for x in [q.w,q.x,q.y,q.z] {put(u64::from(x.to_bits()),4)?;}
        }
        9 | 10 => {
            let mut rgba = vector(4);
            if !color && width < 4 { rgba[3] = 1.; }
            for (i, x) in rgba.into_iter().enumerate() {
                if to == 10 { put(u64::from((x as f32).to_bits()), 4)?; } else {
                    put(u64::from(encode(x,i)), 1)?;
                }
            }
        }
        _ => return None,
    }
    Some(out)
}
