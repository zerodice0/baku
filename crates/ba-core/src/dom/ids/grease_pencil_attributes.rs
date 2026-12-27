use super::super::super::{
    Edit, Key, Result, ShimError, authoring::write_array_elem_uint as field,
};
use ba_blend::{
    Value,
    codec::BlockPayload,
    grease_pencil::{self as gp, AttrType, Attribute},
};
use serde_json::{Value as Json, json};

pub(super) fn get(attr: Attribute<'_>, index: usize) -> Result<Json> {
    let bytes = attr
        .element(index)
        .ok_or_else(|| ShimError::missing("Grease Pencil attribute value"))?;
    let scalars: Vec<Json> = match attr.kind.0 {
        0 => return Ok(json!(bytes[0] != 0)),
        1 => return Ok(json!(bytes[0] as i8)),
        2 => bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&b| json!(i16::from_le_bytes(b)))
            .collect(),
        3 | 4 => bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&b| json!(i32::from_le_bytes(b)))
            .collect(),
        9 => bytes.iter().map(|&x| json!(f32::from(x) / 255.0)).collect(),
        12 => return Ok(json!(String::from_utf8_lossy(&bytes[..usize::from(bytes[255])]))),
        _ if attr.kind.floats() => bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&b| json!(f32::from_le_bytes(b)))
            .collect(),
        _ => {
            return Err(ShimError::unsupported(format!(
                "Grease Pencil {} attribute",
                attr.kind.name()
            )));
        }
    };
    Ok(if scalars.len() == 1 {
        scalars.into_iter().next().unwrap()
    } else {
        json!(scalars)
    })
}

pub(super) fn encode(kind: AttrType, value: &Json) -> Result<Vec<u8>> {
    let bad = || ShimError::value(format!("expected {} attribute value", kind.name()));
    if kind.0==12 {
        let text=value.as_str().ok_or_else(bad)?;
        let mut n=text.len().min(255);
        while !text.is_char_boundary(n) {n-=1;}
        let mut bytes=vec![0;256];
        bytes[..n].copy_from_slice(&text.as_bytes()[..n]);
        bytes[255]=n as u8;
        return Ok(bytes);
    }
    let n = kind.components();
    let scalars = if n == 1 {
        std::slice::from_ref(value)
    } else {
        value.as_array().filter(|a| a.len() == n).ok_or_else(bad)?
    };
    let mut out = Vec::with_capacity(kind.size().ok_or_else(bad)?);
    for v in scalars {
        let int = || v.as_i64().ok_or_else(bad);
        let float = || {
            v.as_f64()
                .map(|x| x as f32)
                .filter(|x| x.is_finite())
                .ok_or_else(bad)
        };
        match kind.0 {
            0 => out.push(u8::from(v.as_bool().ok_or_else(bad)?)),
            1 => out.push(i8::try_from(int()?).map_err(|_| bad())? as u8),
            2 => out.extend(i16::try_from(int()?).map_err(|_| bad())?.to_le_bytes()),
            3 | 4 => out.extend(i32::try_from(int()?).map_err(|_| bad())?.to_le_bytes()),
            9 => out.push((float()?.clamp(0., 1.) * 255.).round() as u8),
            _ if kind.floats() => out.extend(float()?.to_le_bytes()),
            _ => return Err(bad()),
        }
    }
    Ok(out)
}

fn records(
    e: &mut Edit<'_>,
    target: Key,
    path: &str,
    remove: Option<usize>,
    extra: Option<(&str, AttrType, u8, u64)>,
) -> Result<()> {
    let ptr = format!("{path}.dna_attributes");
    let size = format!("{path}.dna_attributes_num");
    let (old, len, stride) = {
        let dna = e.file.dna();
        let st = dna
            .find("Attribute")
            .and_then(|i| dna.structure(i))
            .ok_or_else(|| ShimError::missing("Attribute SDNA"))?;
        let stride = st.size;
        let len = u32::from_le_bytes(
            e.field(target, &size)?
                .try_into()
                .map_err(|_| ShimError::range("attribute count width"))?,
        ) as usize;
        if len >= gp::MAX_RECORDS {
            return Err(ShimError::range("attribute count"));
        }
        let old = u64::from_le_bytes(
            e.field(target, &ptr)?
                .try_into()
                .map_err(|_| ShimError::range("attribute pointer width"))?,
        );
        (old, len, stride)
    };
    let count = len + usize::from(extra.is_some()) - usize::from(remove.is_some());
    let new = if count == 0 {
        0
    } else {
        let previous = if len == 0 {
            Vec::new()
        } else {
            e.bytes(Key::data(target.owner, old))?
                .get(..len * stride)
                .ok_or_else(|| ShimError::range("truncated attribute table"))?
                .to_vec()
        };
        let table = e.add(target.owner, "Attribute", count)?;
        let buf = e.bytes_mut(table)?;
        if let Some(i) = remove {
            buf[..i * stride].copy_from_slice(&previous[..i * stride]);
            buf[i * stride..].copy_from_slice(&previous[(i + 1) * stride..]);
        } else {
            buf[..previous.len()].copy_from_slice(&previous);
        }
        if let Some((name, kind, domain, addr)) = extra {
            let mut name = name.as_bytes().to_vec();
            name.push(0);
            let name = e.raw(target.owner, &name)?;
            field(e, table, "Attribute", len, "name", name.old)?;
            field(e, table, "Attribute", len, "data_type", u64::from(kind.0))?;
            field(e, table, "Attribute", len, "domain", u64::from(domain))?;
            field(e, table, "Attribute", len, "data", addr)?;
        }
        table.old
    };
    e.ptr(target, &ptr, new)?;
    e.int(target, &size, count as i64)?;
    if old != 0 {
        e.delete(Key::data(target.owner, old))?;
    }
    Ok(())
}

pub(super) fn store(
    e: &mut Edit<'_>,
    target: Key,
    path: &str,
    name: &str,
    kind: AttrType,
    domain: u8,
    count: usize,
    bytes: &[u8],
) -> Result<()> {
    if let Ok(v) = e.value(target)
        && let Some(a) = gp::attr(v, path, name)
    {
        if a.kind != kind || a.domain != domain {
            return Err(ShimError::value(format!(
                "attribute {name} type or domain mismatch"
            )));
        }
        return replace(e, target, path, name, count, bytes, a.record.ptr("data"));
    }
    let array = array(e, target.owner, kind, count, bytes)?;
    records(e, target, path, None, Some((name, kind, domain, array.old)))
}

pub(super) fn store_columns(
    e: &mut Edit<'_>, target: Key, path: &str,
    columns: &[(&str, AttrType, u8, usize, Vec<u8>)],
) -> Result<()> {
    let ptr = format!("{path}.dna_attributes");
    let count = format!("{path}.dna_attributes_num");
    let old = e.value(target)?.ptr(&ptr);
    let table = e.add(target.owner, "Attribute", columns.len())?;
    for (i, (name, kind, domain, n, data)) in columns.iter().enumerate() {
        let mut name = name.as_bytes().to_vec();
        name.push(0);
        let name = e.raw(target.owner, &name)?;
        let value=array(e,target.owner,*kind,*n,data)?;
        field(e, table, "Attribute", i, "name", name.old)?;
        field(e, table, "Attribute", i, "data_type", u64::from(kind.0))?;
        field(e, table, "Attribute", i, "domain", u64::from(*domain))?;
        field(e, table, "Attribute", i, "data", value.old)?;
    }
    e.ptr(target, &ptr, table.old)?;
    e.int(target, &count, columns.len() as i64)?;
    if old != 0 { e.delete(Key::data(target.owner, old))?; }
    Ok(())
}

/// Install a resized attribute column, retaining the source pages for undo and other drawings.
pub(super) fn store_appended(
    e: &mut Edit<'_>, target: Key, path: &str, row: Option<(usize, Attribute<'_>)>,
    name: &str, kind: AttrType, domain: u8, count: usize, payload: BlockPayload,
) -> Result<()> {
    let (sdna, rows) = if kind.0 == 12 {
        (e.file.dna().find("MStringProperty").ok_or_else(|| ShimError::missing("MStringProperty SDNA"))?, count)
    } else {
        (0, 1)
    };
    let data = e.add_shared_data(target.owner, sdna, rows, payload)?;
    if let Some((index, attr)) = row {
        if !attr.single()
            && let Some(array) = attr.data().filter(|a| a.ty() == "AttributeArray" && a.ptr("sharing_info") == 0)
        {
            let key = Key::data(target.owner, array.old());
            e.ptr(key, "data", data.old)?;
            e.int(key, "size", count as i64)?;
            let old = array.ptr("data");
            if old != 0 { e.delete(Key::data(target.owner, old))?; }
            return Ok(());
        }
        let array = e.add(target.owner, "AttributeArray", 1)?;
        e.ptr(array, "data", data.old)?;
        e.int(array, "size", count as i64)?;
        let table = Key::data(target.owner, e.value(target)?.ptr(&format!("{path}.dna_attributes")));
        field(e, table, "Attribute", index, "storage_type", 0)?;
        return field(e, table, "Attribute", index, "data", array.old);
    }
    let array = e.add(target.owner, "AttributeArray", 1)?;
    e.ptr(array, "data", data.old)?;
    e.int(array, "size", count as i64)?;
    records(e, target, path, None, Some((name, kind, domain, array.old)))
}

pub(super) fn store_on_domain(
    e: &mut Edit<'_>,
    target: Key,
    path: &str,
    name: &str,
    kind: AttrType,
    domain: u8,
    bytes: &[u8],
) -> Result<()> {
    let count=bytes.len()/kind.size().ok_or_else(||ShimError::value("invalid attribute type"))?;
    let v=e.value(target)?;
    let Some(index)=gp::attributes(v,path).position(|a|a.name==name) else {
        return store(e,target,path,name,kind,domain,count,bytes);
    };
    let table=Key::data(target.owner,v.ptr(&format!("{path}.dna_attributes")));
    let new=array(e,target.owner,kind,count,bytes)?;
    field(e, table, "Attribute", index, "storage_type", 0)?;
    field(e, table, "Attribute", index, "domain", u64::from(domain))?;
    field(e, table, "Attribute", index, "data_type", u64::from(kind.0))?;
    field(e, table, "Attribute", index, "data", new.old)
}

fn array(e:&mut Edit<'_>,owner:u64,kind:AttrType,count:usize,data:&[u8])->Result<Key> {
    let raw=if data.is_empty() {
        0
    }else if kind.0==12 {
        let key=e.add(owner,"MStringProperty",data.len()/256)?;
        e.bytes_mut(key)?.copy_from_slice(data);
        key.old
    }else{
        e.raw(owner, data)?.old
    };
    let arr = e.add(owner, "AttributeArray", 1)?;
    e.ptr(arr, "data", raw)?;
    e.int(arr, "size", count as i64)?;
    Ok(arr)
}

pub(super) fn append(
    e: &mut Edit<'_>,
    target: Key,
    path: &str,
    name: &str,
    kind: AttrType,
    domain: u8,
    count: usize,
    default: &Json,
) -> Result<()> {
    if name.is_empty() || name.len() > 255 || name.contains('\0') {
        return Err(ShimError::value("invalid Grease Pencil attribute name"));
    }
    append_initialized(e, target, path, name, kind, domain, count, default, None)
}

pub(super) fn append_initialized(
    e: &mut Edit<'_>,
    target: Key,
    path: &str,
    name: &str,
    kind: AttrType,
    domain: u8,
    count: usize,
    default: &Json,
    element: Option<(usize, &Json)>,
) -> Result<()> {
    let zero = encode(kind, default)?;
    let width = zero.len();
    count
        .checked_mul(width)
        .filter(|n| *n <= 128 * 1024 * 1024)
        .ok_or_else(|| ShimError::range("attribute is too large"))?;
    let mut bytes = zero.repeat(count);
    if let Some((i, v)) = element {
        if i >= count {
            return Err(ShimError::range("attribute element index"));
        }
        bytes[i * width..(i + 1) * width].copy_from_slice(&encode(kind, v)?);
    }
    let addr=array(e,target.owner,kind,count,&bytes)?.old;
    records(e, target, path, None, Some((name, kind, domain, addr)))
}

pub(super) fn remove(e: &mut Edit<'_>, target: Key, path: &str, name: &str) -> Result<()> {
    let i = gp::attributes(e.value(target)?, path)
        .position(|a| a.name == name)
        .ok_or_else(|| ShimError::missing(name))?;
    records(e, target, path, Some(i), None)
}

pub(super) fn remove_matching(
    e: &mut Edit<'_>,
    target: Key,
    path: &str,
    predicate: impl Fn(&str) -> bool,
) -> Result<()> {
    let indices = gp::attributes(e.value(target)?, path)
        .enumerate()
        .filter_map(|(i, a)| predicate(a.name).then_some(i))
        .collect::<Vec<_>>();
    for i in indices.into_iter().rev() {
        records(e, target, path, Some(i), None)?;
    }
    Ok(())
}

pub(super) fn set(
    e: &mut Edit<'_>,
    target: Key,
    path: &str,
    name: &str,
    index: usize,
    count: usize,
    value: &Json,
) -> Result<()> {
    if index >= count {
        return Err(ShimError::range("Grease Pencil attribute index"));
    }
    let v = e.value(target)?;
    let (row, a) = gp::attributes(v, path).enumerate().find(|(_, a)| a.name == name)
        .ok_or_else(|| ShimError::missing(name))?;
    let data = a.data().ok_or_else(|| ShimError::missing("attribute array"))?;
    let bytes = encode(a.kind, value)?;
    let width = bytes.len();
    let address = data.ptr("data");
    if !a.single() {
        let key = Key::data(target.owner, address);
        if data.ptr("sharing_info") == 0 {
            return e.patch_data(key, index * width, &bytes);
        }
        let mut payload = e.file.shared_local_payload(target.owner, address)
            .ok_or_else(|| ShimError::missing("attribute data"))?;
        let mut old = [0; 256];
        let old = &mut old[..width];
        payload.read_at(index * width, old)
            .ok_or_else(|| ShimError::range("truncated Grease Pencil attribute"))?;
        if *old == bytes[..] { return Ok(()); }
        payload.write_at(index * width, &bytes)
            .ok_or_else(|| ShimError::range("truncated Grease Pencil attribute"))?;
        return store_appended(e, target, path, Some((row, a)), name, a.kind, a.domain, count, payload);
    }
    let old = a.element(0).ok_or_else(|| ShimError::range("truncated Grease Pencil attribute"))?;
    if old == bytes.as_slice() { return Ok(()); }
    let mut all = old.repeat(count);
    all[index * width..(index + 1) * width].copy_from_slice(&bytes);
    replace(e, target, path, name, count, &all, data.old())
}

fn replace(
    e: &mut Edit<'_>,
    target: Key,
    path: &str,
    name: &str,
    count: usize,
    bytes: &[u8],
    _old_data_record: u64,
) -> Result<()> {
    let (i,kind)=gp::attributes(e.value(target)?,path).enumerate()
        .find_map(|(i,a)|(a.name==name).then_some((i,a.kind)))
        .ok_or_else(||ShimError::missing(name))?;
    let table_ptr = format!("{path}.dna_attributes");
    let old = u64::from_le_bytes(
        e.field(target, &table_ptr)?
            .try_into()
            .map_err(|_| ShimError::range("attribute pointer width"))?,
    );
    let new=array(e,target.owner,kind,count,bytes)?;
    let table = Key::data(target.owner, old);
    field(e, table, "Attribute", i, "storage_type", 0)?;
    field(e, table, "Attribute", i, "data", new.old)
}

pub(super) fn remap(
    e: &mut Edit<'_>,
    target: Key,
    path: &str,
    maps: &[(u8, &[Option<usize>])],
) -> Result<()> {
    let changes = {
        let v = e.value(target)?;
        let mut out = Vec::new();
        for a in gp::attributes(v, path) {
            let Some((_, map)) = maps.iter().find(|(domain, _)| *domain == a.domain) else {
                continue;
            };
            let width = a.kind.size().ok_or_else(|| {
                ShimError::unsupported(format!(
                    "cannot remap {} attribute {}",
                    a.kind.name(),
                    a.name
                ))
            })?;
            let max = map
                .len()
                .checked_mul(width)
                .filter(|&n| n <= 128 * 1024 * 1024)
                .ok_or_else(|| ShimError::range("attribute is too large"))?;
            let mut bytes = Vec::with_capacity(max);
            // Blender fills newly allocated attribute elements with the attribute type's
            // default. Curve type is the exception for newly added Grease Pencil strokes.
            let default = if a.name == "curve_type" && a.kind.0 == 1 {
                vec![1]
            } else {
                vec![0; width]
            };
            for i in *map {
                let raw = i
                    .map(|i| {
                        a.element(i)
                            .ok_or_else(|| ShimError::range("truncated attribute while remapping"))
                    })
                    .transpose()?
                    .unwrap_or(&default);
                bytes.extend_from_slice(raw);
            }
            out.push((a.name.to_owned(), map.len(), bytes, a.record.ptr("data")));
        }
        out
    };
    for (name, len, bytes, old) in changes {
        replace(e, target, path, &name, len, &bytes, old)?;
    }
    Ok(())
}

pub(super) fn copy(e: &mut Edit<'_>, source: Value<'_>, target: Key, path: &str) -> Result<()> {
    copy_map(e, source, target, path, |_| Ok(None))
}

pub(super) fn copy_map(
    e: &mut Edit<'_>,
    source: Value<'_>,
    target: Key,
    path: &str,
    mut map: impl FnMut(gp::Attribute<'_>) -> Result<Option<(usize, Vec<u8>)>>,
) -> Result<()> {
    // Read the immutable source before the edit; each destination attribute owns
    // its buffer, so subsequent point edits cannot affect an independent copy.
    for attr in gp::attributes(source, path) {
        if let Some((count, bytes)) = map(attr)? {
            store(
                e,
                target,
                path,
                attr.name,
                attr.kind,
                attr.domain,
                count,
                &bytes,
            )?;
            continue;
        }
        let data = attr
            .data()
            .ok_or_else(|| ShimError::missing("Grease Pencil attribute data"))?;
        let size = attr.kind.size().ok_or_else(|| {
            ShimError::unsupported(format!("cannot copy {} attribute", attr.kind.name()))
        })?;
        let count = usize::try_from(data.int("size"))
            .ok()
            .filter(|&n| n <= gp::MAX_POINTS)
            .unwrap_or(0);
        let n = if attr.single() { 1 } else { count };
        let bytes = if n == 0 {
            &[]
        } else {
            attr.bytes()
                .and_then(|b| b.get(..size * n))
                .ok_or_else(|| ShimError::range("truncated Grease Pencil attribute"))?
        };
        let arr=array(e,target.owner,attr.kind,count,bytes)?;
        if attr.single() {
            e.int(arr, "is_single", 1)?;
        }
        records(
            e,
            target,
            path,
            None,
            Some((attr.name, attr.kind, attr.domain, arr.old)),
        )?;
    }
    Ok(())
}

pub(super) fn zero(kind: AttrType) -> Json {
    match kind.0 {
        0 => json!(false),
        11 => json!([1, 0, 0, 0]),
        12 => json!(""),
        8 => json!([1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1]),
        _ if kind.components() > 1 => json!(vec![0; kind.components()]),
        _ => json!(0),
    }
}
