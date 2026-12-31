//! ID property (IDProperty) SDNA CRUD on top of the staged DOM editor.
//!
//! Blender stores per-ID custom properties as a tree of 144-byte (5.3) or
//! 128-byte (2.9) "IDProperty" DATA blocks rooted at "ID.properties". Values
//! live inline for scalars, in a raw DATA block for strings and arrays, and
//! in a ListBase for groups. This module reads that schema directly and
//! allocates, rewrites and frees the corresponding blocks through Edit.

use super::{Edit, Handle, Key, Kind, NativeEngine, Result, ShimError};
use ba_blend::{Dna, Endian, Value as BlendValue};
use serde_json::{Map, Number, Value as JsonValue};
use std::collections::HashSet;

mod apimesh;
mod registered;
pub use registered::{ListEntryEdit, RegisteredFields, RegisteredProperty};

const IDP_STRING: u8 = 0;
const IDP_INT: u8 = 1;
const IDP_FLOAT: u8 = 2;
const IDP_ARRAY: u8 = 5;
const IDP_GROUP: u8 = 6;
const IDP_ID: u8 = 7;
const IDP_DOUBLE: u8 = 8;
const IDP_IDPARRAY: u8 = 9;
const IDP_BOOLEAN: u8 = 10;

const IDP_STRING_SUB_UTF8: u8 = 0;
const IDP_STRING_SUB_BYTE: u8 = 1;

const MAX_IDPROP_NAME_BYTES: usize = 64;
const MAX_NESTING: usize = 64;

// PropertySubType values are serialized in IDPropertyUIData.rna_subtype.
const UI_SUBTYPES: &[(&str, i64)] = &[
    ("NONE", 0), ("FILE_PATH", 1), ("DIR_PATH", 2), ("FILE_NAME", 3), ("BYTE_STRING", 4),
    ("PASSWORD", 6), ("PIXEL", 12), ("UNSIGNED", 13), ("PERCENTAGE", 14), ("FACTOR", 15),
    ("ANGLE", 16 | (5 << 16)), ("TIME", 17 | (6 << 16)),
    ("TIME_ABSOLUTE", 17 | (7 << 16)), ("DISTANCE", 18 | (1 << 16)),
    ("DISTANCE_CAMERA", 19 | (10 << 16)), ("COLOR", 20), ("TRANSLATION", 21 | (1 << 16)),
    ("DIRECTION", 22), ("VELOCITY", 23 | (8 << 16)), ("ACCELERATION", 24 | (9 << 16)),
    ("MATRIX", 25), ("EULER", 26 | (5 << 16)), ("QUATERNION", 27), ("AXISANGLE", 28),
    ("XYZ", 29), ("XYZ_LENGTH", 29 | (1 << 16)), ("COLOR_GAMMA", 30), ("COORDINATES", 31),
    ("LAYER", 40), ("LAYER_MEMBER", 41), ("POWER", 42 | (11 << 16)),
    ("TEMPERATURE", 43 | (12 << 16)), ("WAVELENGTH", 44 | (13 << 16)),
    ("COLOR_TEMPERATURE", 45 | (14 << 16)), ("FREQUENCY", 46 | (15 << 16)),
    ("PIXEL_DIAMETER", 47), ("DISTANCE_DIAMETER", 48 | (1 << 16)), ("MASS", 49 | (4 << 16)),
];

struct UiEnumItem<'a> {
    identifier: &'a str,
    name: &'a str,
    description: &'a str,
    icon: i32,
    value: i32,
}

fn free_ui_enum_items(e: &mut Edit<'_>, ui: Key) -> Result<()> {
    let value = e.value(ui)?;
    let pointer = value.ptr("enum_items");
    if pointer == 0 { return Ok(()); }
    let strings: Vec<_> = value.array("enum_items").take(value.int("enum_items_num").max(0) as usize)
        .flat_map(|item| ["identifier", "name", "description"].map(|field| item.ptr(field)))
        .filter(|&address| address != 0).collect();
    for address in strings { delete_block_if_present(e, Key::data(ui.owner, address)); }
    delete_block_if_present(e, Key::data(ui.owner, pointer));
    Ok(())
}

fn write_ui_enum_items(e: &mut Edit<'_>, ui: Key, items: &[Option<UiEnumItem<'_>>], fresh: bool) -> Result<()> {
    if !fresh {
        free_ui_enum_items(e, ui)?;
    }
    if items.is_empty() {
        e.ptr(ui, "enum_items", 0)?;
        return e.int(ui, "enum_items_num", 0);
    }
    const TY: &str = "IDPropertyUIDataEnumItem";
    let dna = e.file.dna();
    let width = dna.find(TY).and_then(|i| dna.structure(i)).ok_or_else(|| ShimError::missing(TY))?.size;
    let [id, name, description] = ["identifier", "name", "description"].map(|field| field_span(dna, TY, field));
    let fields = [id?, name?, description?];
    let (icon, _) = field_span(dna, TY, "icon")?;
    let (value, _) = field_span(dna, TY, "value")?;
    let header = e.file.header();
    let records = e.add(ui.owner, TY, items.len())?;
    for (i, item) in items.iter().enumerate() {
        let Some(item) = item else { continue; };
        let strings = [item.identifier, item.name, item.description];
        let mut pointers = [0; 3];
        for (address, text) in pointers.iter_mut().zip(strings) {
            *address = e.c_string(ui.owner, text)?.old;
        }
        let dst = &mut e.bytes_mut(records)?[i * width..][..width];
        for ((offset, size), address) in fields.into_iter().zip(pointers) {
            super::authoring::write_uint_slice(header.endian, &mut dst[offset..offset + size], address)?;
        }
        dst[icon..icon + 4].copy_from_slice(&endian_i32(item.icon, header.endian));
        dst[value..value + 4].copy_from_slice(&endian_i32(item.value, header.endian));
    }
    e.ptr(ui, "enum_items", records.old)?;
    e.int(ui, "enum_items_num", items.len() as i64)
}

fn parse_ui_enum_items(data: &JsonValue) -> Result<Vec<Option<UiEnumItem<'_>>>> {
    let items = data.as_array().ok_or_else(|| ShimError::value("expected a sequence of tuples for the enum items"))?;
    items.iter().enumerate().map(|(i, row)| {
        if row.is_null() { return Ok(None); }
        let invalid = || ShimError::value("expected an enum item containing identifier, name, description, and optional icon and value");
        let values = row.as_array().filter(|v| (3..=5).contains(&v.len())).ok_or_else(invalid)?;
        let text = |index: usize| values[index].as_str().filter(|s| !s.contains('\0')).ok_or_else(invalid);
        let number = |index: usize| values[index].as_i64().and_then(|v| i32::try_from(v).ok()).ok_or_else(invalid);
        Ok(Some(UiEnumItem {
            identifier: text(0)?, name: text(1)?, description: text(2)?,
            icon: if values.len() == 5 { number(3)? } else { 0 },
            value: if values.len() >= 4 { number(values.len() - 1)? } else {
                i32::try_from(i).map_err(|_| ShimError::range("too many enum items"))?
            },
        }))
    }).collect()
}

const UI_ID_TYPES: &[(&str, [u8; 2])] = &[
    ("ACTION", *b"AC"), ("ARMATURE", *b"AR"), ("BRUSH", *b"BR"), ("CACHEFILE", *b"CF"),
    ("CAMERA", *b"CA"), ("COLLECTION", *b"GR"), ("CURVE", *b"CU"), ("CURVES", *b"CV"),
    ("FONT", *b"VF"), ("GREASEPENCIL", *b"GD"), ("GREASEPENCIL_V3", *b"GP"), ("IMAGE", *b"IM"),
    ("KEY", *b"KE"), ("LATTICE", *b"LT"), ("LIBRARY", *b"LI"), ("LIGHT", *b"LA"),
    ("LIGHT_PROBE", *b"LP"), ("LINESTYLE", *b"LS"), ("MASK", *b"MS"), ("MATERIAL", *b"MA"),
    ("MESH", *b"ME"), ("META", *b"MB"), ("MOVIECLIP", *b"MC"), ("NODETREE", *b"NT"),
    ("OBJECT", *b"OB"), ("PAINTCURVE", *b"PC"), ("PALETTE", *b"PL"), ("PARTICLE", *b"PA"),
    ("POINTCLOUD", *b"PT"), ("SCENE", *b"SC"), ("SCREEN", *b"SR"), ("SOUND", *b"SO"),
    ("SPEAKER", *b"SK"), ("TEXT", *b"TX"), ("TEXTURE", *b"TE"), ("VOLUME", *b"VO"),
    ("WINDOWMANAGER", *b"WM"), ("WORKSPACE", *b"WS"), ("WORLD", *b"WO"),
];

fn ui_number(v: BlendValue<'_>, field: &str) -> f64 {
    if let Some(bytes) = v.field(field).and_then(|f| f.bytes().first_chunk::<8>()) {
        f64::from_bits(v.header().endian.u64(*bytes))
    } else {
        f64::from(v.float(field))
    }
}

fn ui_text(v: BlendValue<'_>, field: &str) -> Option<String> {
    let bytes = v.data(field)?;
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    Some(String::from_utf8_lossy(&bytes[..end]).into_owned())
}

#[derive(Clone, Copy)]
struct Layout {
    elem_size: usize,
    type_off: usize,
    subtype_off: usize,
    name_off: usize,
    name_size: usize,
    data_off: usize,
    data_size: usize,
    pointer_off: usize,
    group_first_off: usize,
    val_off: usize,
    next_off: usize,
    len_off: usize,
    ui_off: Option<usize>,
}

#[derive(Clone, Copy)]
struct Meta {
    ty: u8,
    subtype: u8,
    ptr: u64,
    first: u64,
    len: i32,
    next: u64,
}

impl Layout {
    fn load(dna: &Dna) -> Result<Self> {
        let span = |path: &str| field_span(dna, "IDProperty", path);
        let elem_size = dna
            .find("IDProperty")
            .and_then(|sdna| dna.structure(sdna))
            .map(|structure| structure.size)
            .ok_or_else(|| ShimError::unsupported("SDNA has no IDProperty structure"))?;
        let (type_off, _) = span("type")?;
        let (subtype_off, _) = span("subtype")?;
        let (name_off, name_size) = span("name")?;
        let (data_off, data_size) = span("data")?;
        let (pointer_off, _) = span("data.pointer")?;
        let (group_first_off, _) = span("data.group.first")?;
        let (val_off, _) = span("data.val")?;
        let (next_off, _) = span("next")?;
        let (len_off, _) = span("len")?;
        let ui_off = span("ui_data").ok().map(|(off, _)| off);
        Ok(Self {
            elem_size,
            type_off,
            subtype_off,
            name_off,
            name_size,
            data_off,
            data_size,
            pointer_off,
            group_first_off,
            val_off,
            next_off,
            len_off,
            ui_off,
        })
    }
}

fn field_span(dna: &Dna, root_ty: &str, path: &str) -> Result<(usize, usize)> {
    let mut index = dna
        .find(root_ty)
        .ok_or_else(|| ShimError::unsupported(format!("SDNA has no {root_ty} structure")))?;
    let mut offset = 0usize;
    let parts: Vec<&str> = path.split('.').collect();
    for (position, part) in parts.iter().enumerate() {
        let field = dna
            .field(index, part)
            .ok_or_else(|| ShimError::unsupported(format!("SDNA {root_ty} has no field {path}")))?;
        offset = offset
            .checked_add(field.offset)
            .ok_or_else(|| ShimError::invalid("SDNA field offset overflow"))?;
        if position + 1 == parts.len() {
            return Ok((offset, field.size));
        }
        if field.pointer {
            return Err(ShimError::unsupported(format!(
                "SDNA field path {path} crosses a pointer"
            )));
        }
        index = dna
            .find(dna.type_name(field.ty))
            .ok_or_else(|| ShimError::unsupported(format!("SDNA {path} has no inline struct")))?;
    }
    Err(ShimError::unsupported(format!(
        "SDNA field path {path} is empty"
    )))
}

fn id_properties_path(dna: &Dna, ty: &str) -> Option<&'static str> {
    ["id.properties", "id_properties", "properties", "prop", "export_properties", "import_properties"]
        .into_iter()
        .find(|path| field_span(dna, ty, path).is_ok())
}

fn validate_key(key: &str) -> Result<()> {
    if key.is_empty() {
        return Err(ShimError::invalid("ID property name must not be empty"));
    }
    if key.len() >= MAX_IDPROP_NAME_BYTES {
        return Err(ShimError::invalid(format!(
            "ID property names are at most {} bytes: '{key}'",
            MAX_IDPROP_NAME_BYTES - 1
        )));
    }
    if key.contains('\0') {
        return Err(ShimError::invalid("ID property name contains a NUL byte"));
    }
    Ok(())
}

fn data_path(key: &str) -> String {
    let mut path = String::from("[\"");
    for ch in key.chars() {
        if ch == '\\' || ch == '"' {
            path.push('\\');
        }
        path.push(ch);
    }
    path.push_str("\"]");
    path
}

fn depth_error() -> ShimError {
    ShimError::invalid("ID property nesting is too deep")
}

fn read_ptr_at(bytes: &[u8], offset: usize, header: ba_blend::Header) -> Result<u64> {
    let width = header.pointer_size;
    let end = offset
        .checked_add(width)
        .ok_or_else(|| ShimError::invalid("IDProperty pointer offset overflow"))?;
    let chunk = bytes
        .get(offset..end)
        .ok_or_else(|| ShimError::invalid("IDProperty pointer outside block"))?;
    match width {
        4 => {
            let raw: [u8; 4] = chunk
                .try_into()
                .map_err(|_| ShimError::invalid("short 32-bit pointer"))?;
            Ok(header.endian.u32(raw) as u64)
        }
        8 => {
            let raw: [u8; 8] = chunk
                .try_into()
                .map_err(|_| ShimError::invalid("short 64-bit pointer"))?;
            Ok(header.endian.u64(raw))
        }
        _ => Err(ShimError::invalid("invalid pointer width")),
    }
}

fn read_i32_at(bytes: &[u8], offset: usize, endian: Endian) -> Result<i32> {
    let end = offset
        .checked_add(4)
        .ok_or_else(|| ShimError::invalid("IDProperty int offset overflow"))?;
    let chunk = bytes
        .get(offset..end)
        .ok_or_else(|| ShimError::invalid("IDProperty int outside block"))?;
    let raw: [u8; 4] = chunk
        .try_into()
        .map_err(|_| ShimError::invalid("short IDProperty int"))?;
    Ok(endian.u32(raw) as i32)
}

fn endian_i32(value: i32, endian: Endian) -> [u8; 4] {
    match endian {
        Endian::Little => value.to_le_bytes(),
        Endian::Big => value.to_be_bytes(),
    }
}

fn endian_f32(value: f32, endian: Endian) -> [u8; 4] {
    let bits = value.to_bits();
    match endian {
        Endian::Little => bits.to_le_bytes(),
        Endian::Big => bits.to_be_bytes(),
    }
}

fn endian_f64(value: f64, endian: Endian) -> [u8; 8] {
    let bits = value.to_bits();
    match endian {
        Endian::Little => bits.to_le_bytes(),
        Endian::Big => bits.to_be_bytes(),
    }
}

fn write_at(e: &mut Edit<'_>, key: Key, offset: usize, bytes: &[u8]) -> Result<()> {
    let payload = e.bytes_mut(key)?;
    let end = offset
        .checked_add(bytes.len())
        .ok_or_else(|| ShimError::invalid("IDProperty write offset overflow"))?;
    let dst = payload
        .get_mut(offset..end)
        .ok_or_else(|| ShimError::invalid("IDProperty write outside block"))?;
    dst.copy_from_slice(bytes);
    Ok(())
}

fn zero_at(e: &mut Edit<'_>, key: Key, offset: usize, len: usize) -> Result<()> {
    let payload = e.bytes_mut(key)?;
    let end = offset
        .checked_add(len)
        .ok_or_else(|| ShimError::invalid("IDProperty zero offset overflow"))?;
    let dst = payload
        .get_mut(offset..end)
        .ok_or_else(|| ShimError::invalid("IDProperty zero outside block"))?;
    dst.fill(0);
    Ok(())
}

fn read_meta_at(
    bytes: &[u8],
    layout: &Layout,
    header: ba_blend::Header,
    offset: usize,
) -> Result<Meta> {
    let end = offset
        .checked_add(layout.elem_size)
        .ok_or_else(|| ShimError::invalid("IDProperty element offset overflow"))?;
    let slice = bytes
        .get(offset..end)
        .ok_or_else(|| ShimError::invalid("truncated IDProperty"))?;
    let ty = *slice
        .get(layout.type_off)
        .ok_or_else(|| ShimError::invalid("truncated IDProperty"))?;
    let subtype = *slice
        .get(layout.subtype_off)
        .ok_or_else(|| ShimError::invalid("truncated IDProperty"))?;
    let ptr = read_ptr_at(slice, layout.pointer_off, header)?;
    let first = read_ptr_at(slice, layout.group_first_off, header)?;
    let next = read_ptr_at(slice, layout.next_off, header)?;
    let len = read_i32_at(slice, layout.len_off, header.endian)?;
    Ok(Meta {
        ty,
        subtype,
        ptr,
        first,
        len,
        next,
    })
}

fn read_meta(e: &Edit<'_>, layout: &Layout, header: ba_blend::Header, key: Key) -> Result<Meta> {
    let bytes = e.bytes(key)?;
    read_meta_at(bytes, layout, header, 0)
}

fn read_name(e: &Edit<'_>, layout: &Layout, key: Key) -> Result<String> {
    let bytes = e.bytes(key)?;
    let end = layout
        .name_off
        .checked_add(layout.name_size)
        .ok_or_else(|| ShimError::invalid("IDProperty name offset overflow"))?;
    let slice = bytes
        .get(layout.name_off..end)
        .ok_or_else(|| ShimError::invalid("truncated IDProperty name"))?;
    let length = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
    Ok(String::from_utf8_lossy(&slice[..length]).into_owned())
}

fn list_children(
    e: &Edit<'_>,
    layout: &Layout,
    header: ba_blend::Header,
    owner: u64,
    first: u64,
) -> Result<Vec<Key>> {
    let mut children = Vec::new();
    let mut seen = HashSet::new();
    let mut current = first;
    while current != 0 {
        if !seen.insert(current) {
            return Err(ShimError::invalid("cyclic IDProperty group"));
        }
        let key = Key::data(owner, current);
        let meta = read_meta(e, layout, header, key)?;
        children.push(key);
        current = meta.next;
    }
    Ok(children)
}

fn find_child_edit(
    e: &Edit<'_>,
    layout: &Layout,
    header: ba_blend::Header,
    owner: u64,
    group: Key,
    name: &str,
) -> Result<Option<Key>> {
    let meta = read_meta(e, layout, header, group)?;
    if meta.ty != IDP_GROUP {
        return Err(ShimError::invalid("ID properties root is not a group"));
    }
    for child in list_children(e, layout, header, owner, meta.first)? {
        if read_name(e, layout, child)? == name {
            return Ok(Some(child));
        }
    }
    Ok(None)
}

fn delete_block_if_present(e: &mut Edit<'_>, key: Key) {
    if e.bytes(key).is_ok() {
        let _ = e.delete(key);
    }
}

fn read_block_ptr(e: &Edit<'_>, key: Key, ty: &str, path: &str, header: ba_blend::Header) -> u64 {
    let Ok((off, _)) = field_span(e.file.dna(), ty, path) else {
        return 0;
    };
    let Ok(bytes) = e.bytes(key) else {
        return 0;
    };
    read_ptr_at(bytes, off, header).unwrap_or(0)
}

fn free_ui_data(e: &mut Edit<'_>, header: ba_blend::Header, owner: u64, ui_old: u64) -> Result<()> {
    if ui_old == 0 {
        return Ok(());
    }
    let key = Key::data(owner, ui_old);
    let Ok(value) = e.value(key) else {
        return Ok(());
    };
    let ty = value.ty().to_owned();
    let desc_path = if ty == "IDPropertyUIData" {
        "description"
    } else {
        "base.description"
    };
    let desc = read_block_ptr(e, key, &ty, desc_path, header);
    if desc != 0 {
        delete_block_if_present(e, Key::data(owner, desc));
    }
    match ty.as_str() {
        "IDPropertyUIDataFloat" | "IDPropertyUIDataBool" => {
            let ptr = read_block_ptr(e, key, &ty, "default_array", header);
            if ptr != 0 {
                delete_block_if_present(e, Key::data(owner, ptr));
            }
        }
        "IDPropertyUIDataString" => {
            let ptr = read_block_ptr(e, key, &ty, "default_value", header);
            if ptr != 0 {
                delete_block_if_present(e, Key::data(owner, ptr));
            }
        }
        "IDPropertyUIDataInt" => {
            let ptr = read_block_ptr(e, key, &ty, "default_array", header);
            if ptr != 0 {
                delete_block_if_present(e, Key::data(owner, ptr));
            }
            free_ui_enum_items(e, key)?;
        }
        _ => {}
    }
    delete_block_if_present(e, key);
    Ok(())
}

fn adjust_idprop_users(e:&mut Edit<'_>,old:u64,delta:i64)->Result<()> {
    let id=Key::id(old);
    let Ok(value)=e.value(id) else {return Ok(());};
    let min=i64::from(value.int("id.flag")&512!=0);
    let endian=e.file.header().endian;
    let users=super::authoring::read_uint_slice(endian,e.field(id,"id.us")?) as i64;
    e.int(id,"id.us",(users+delta).max(min))
}

#[allow(clippy::too_many_arguments)]
fn free_meta(
    e: &mut Edit<'_>,
    layout: &Layout,
    header: ba_blend::Header,
    owner: u64,
    element: &[u8],
    meta: &Meta,
    free_ui: bool,
    depth: usize,
) -> Result<()> {
    if depth > MAX_NESTING {
        return Err(depth_error());
    }
    match meta.ty {
        IDP_GROUP => {
            let children = list_children(e, layout, header, owner, meta.first)?;
            for child in children {
                delete_property(e, layout, header, owner, child)?;
            }
        }
        IDP_STRING | IDP_ARRAY if meta.ptr != 0 => {
            delete_block_if_present(e, Key::data(owner, meta.ptr));
        }
        IDP_ID if meta.ptr != 0 => adjust_idprop_users(e,meta.ptr,-1)?,
        IDP_IDPARRAY if meta.ptr != 0 => {
            let arr_key = Key::data(owner, meta.ptr);
            let count = if meta.len > 0 { meta.len as usize } else { 0 };
            let data = e.bytes(arr_key)?.to_vec();
            for index in 0..count {
                let off = index
                    .checked_mul(layout.elem_size)
                    .ok_or_else(|| ShimError::invalid("IDProperty array offset overflow"))?;
                let end = off
                    .checked_add(layout.elem_size)
                    .ok_or_else(|| ShimError::invalid("IDProperty array offset overflow"))?;
                let slice = data
                    .get(off..end)
                    .ok_or_else(|| ShimError::invalid("truncated IDProperty array"))?;
                let elem_meta = read_meta_at(&data, layout, header, off)?;
                free_meta(e, layout, header, owner, slice, &elem_meta, true, depth + 1)?;
            }
            delete_block_if_present(e, arr_key);
        }
        _ => {}
    }
    if free_ui
        && let Some(off) = layout.ui_off
        && off + header.pointer_size <= element.len()
    {
        let ui_old = read_ptr_at(element, off, header)?;
        free_ui_data(e, header, owner, ui_old)?;
    }
    Ok(())
}

fn free_property(
    e: &mut Edit<'_>,
    layout: &Layout,
    header: ba_blend::Header,
    owner: u64,
    key: Key,
    free_ui: bool,
) -> Result<()> {
    let bytes = e.bytes(key)?.to_vec();
    let meta = read_meta_at(&bytes, layout, header, 0)?;
    free_meta(e, layout, header, owner, &bytes, &meta, free_ui, 0)
}

fn clear_property(
    e: &mut Edit<'_>,
    layout: &Layout,
    header: ba_blend::Header,
    owner: u64,
    key: Key,
) -> Result<()> {
    free_property(e, layout, header, owner, key, true)?;
    zero_at(e, key, layout.data_off, layout.data_size)?;
    if let Some(off) = layout.ui_off {
        zero_at(e, key, off, header.pointer_size)?;
    }
    e.int(key, "flag", 0)?;
    e.int(key, "subtype", 0)?;
    e.int(key, "type", 0)?;
    e.int(key, "len", 0)?;
    e.int(key, "totallen", 0)?;
    Ok(())
}

fn clear_property_payload(
    e: &mut Edit<'_>,
    layout: &Layout,
    header: ba_blend::Header,
    owner: u64,
    key: Key,
) -> Result<()> {
    free_property(e, layout, header, owner, key, false)?;
    zero_at(e, key, layout.data_off, layout.data_size)?;
    e.int(key, "subtype", 0)?;
    e.int(key, "type", 0)?;
    e.int(key, "len", 0)?;
    e.int(key, "totallen", 0)?;
    Ok(())
}

fn delete_property(
    e: &mut Edit<'_>,
    layout: &Layout,
    header: ba_blend::Header,
    owner: u64,
    key: Key,
) -> Result<()> {
    clear_property(e, layout, header, owner, key)?;
    e.delete(key)
}

/// Copy the SDNA subtree, preserving property types, UI metadata and external ID references.
pub(super) fn copy_property_tree(e: &mut Edit<'_>, source: Key, owner: u64) -> Result<Key> {
    use super::authoring::{read_uint_slice,walk_pointer_offsets};
    let file=e.file;
    let header=file.header();
    let width=header.pointer_size;
    let mut pending=vec![source.old];
    let mut copies=std::collections::HashMap::new();
    let mut refs=Vec::new();
    while let Some(old)=pending.pop() {
        if copies.contains_key(&old){continue;}
        let block=file.local_block_meta(source.owner,old).ok_or_else(||ShimError::missing("owned ID property block"))?;
        let bytes=file.local_payload(source.owner,old).ok_or_else(||ShimError::missing("owned ID property payload"))?;
        let copy=if block.sdna==0 {
            e.raw(owner,bytes)?
        }else {
            let structure=file.dna().structure(block.sdna).ok_or_else(||ShimError::invalid("unknown ID property SDNA"))?;
            let copy=e.add(owner,&structure.name,block.count)?;
            e.bytes_mut(copy)?.copy_from_slice(bytes);
            walk_pointer_offsets(file.dna(),block.sdna,block.count,width,|offset,_|{
                if let Some(value)=bytes.get(offset..offset+width){
                    let target=read_uint_slice(header.endian,value);
                    if target==0{return;}
                    let local=file.local_block_meta(source.owner,target).is_some();
                    if local {pending.push(target);}
                    refs.push((copy,offset,target,local));
                }
            });
            copy
        };
        copies.insert(old,copy);
    }
    for (copy,offset,target,local) in refs {
        let address=if local {copies[&target].old}else if file.id_block_meta(target).is_some(){
            let id=Key::id(target);
            let users=read_uint_slice(header.endian,e.field(id,"id.us")?) as u32 as i32 as i64;
            e.int(id,"id.us",users+1)?;
            target
        }else{0};
        super::edit::write_uint(header.endian,&mut e.bytes_mut(copy)?[offset..offset+width],address)?;
    }
    Ok(copies[&source.old])
}

/// Free an owned IDProperty with everything under it.
pub(super) fn delete_property_tree(e: &mut Edit<'_>, key: Key) -> Result<()> {
    let header = e.file.header();
    let layout = Layout::load(e.file.dna())?;
    delete_property(e, &layout, header, key.owner, key)
}

fn number_to_f64(number: &Number) -> Result<f64> {
    let value = number
        .as_f64()
        .filter(|value| value.is_finite())
        .ok_or_else(|| ShimError::invalid("ID property number is not finite"))?;
    Ok(value)
}

fn number_as_i32(number: &Number) -> Option<i32> {
    if let Some(value) = number.as_i64() {
        return i32::try_from(value).ok();
    }
    if let Some(value) = number.as_u64() {
        return i32::try_from(value).ok();
    }
    if let Some(value) = number.as_f64()
        && value.is_finite()
        && value.fract() == 0.0
        && value >= f64::from(i32::MIN)
        && value <= f64::from(i32::MAX)
    {
        return Some(value as i32);
    }
    None
}

fn json_float(value: f64) -> Result<JsonValue> {
    Number::from_f64(value)
        .map(JsonValue::Number)
        .ok_or_else(|| ShimError::invalid("ID property number is not finite"))
}

fn predicted_array_subtype(values: &[JsonValue], existing_subtype: Option<u8>) -> Result<u8> {
    if values.is_empty() {
        return Ok(existing_subtype
            .filter(|&kind| matches!(kind, IDP_INT | IDP_FLOAT | IDP_DOUBLE | IDP_BOOLEAN))
            .unwrap_or(IDP_DOUBLE));
    }
    let mut all_bool = true;
    let mut all_number = true;
    for value in values {
        match value {
            JsonValue::Bool(_) => all_number = false,
            JsonValue::Number(number) => {
                all_bool = false;
                number_to_f64(number)?;
            }
            _ => {
                return Err(ShimError::invalid(
                    "ID property arrays support only numbers or booleans",
                ));
            }
        }
    }
    if all_bool {
        return Ok(IDP_BOOLEAN);
    }
    if !all_number {
        return Err(ShimError::invalid(
            "ID property array has mixed booleans and numbers",
        ));
    }
    let all_json_integer = values.iter().all(|value| {
        value
            .as_number()
            .is_some_and(|number| number.is_i64() || number.is_u64())
    });
    let all_fit_i32 = values
        .iter()
        .all(|value| value.as_number().and_then(number_as_i32).is_some());
    Ok(match existing_subtype {
        Some(IDP_FLOAT) => IDP_FLOAT,
        Some(IDP_DOUBLE) => IDP_DOUBLE,
        Some(IDP_INT) if all_fit_i32 => IDP_INT,
        _ if all_json_integer && all_fit_i32 => IDP_INT,
        _ => IDP_DOUBLE,
    })
}

fn update_compatible(old_ty: u8, old_subtype: u8, value: &JsonValue) -> Result<bool> {
    let new_ty = match value {
        JsonValue::Null => IDP_ID,
        JsonValue::Bool(_) => IDP_BOOLEAN,
        JsonValue::Number(number) => {
            number_to_f64(number)?;
            match old_ty {
                IDP_FLOAT => IDP_FLOAT,
                IDP_DOUBLE => IDP_DOUBLE,
                IDP_INT if number_as_i32(number).is_some() => IDP_INT,
                _ if (number.is_i64() || number.is_u64()) && number_as_i32(number).is_some() => {
                    IDP_INT
                }
                _ => IDP_DOUBLE,
            }
        }
        JsonValue::String(_) => IDP_STRING,
        JsonValue::Array(values) if !values.is_empty() && values.iter().all(JsonValue::is_string) => IDP_IDPARRAY,
        JsonValue::Array(_) => IDP_ARRAY,
        JsonValue::Object(_) => IDP_GROUP,
    };
    if new_ty != old_ty {
        return Ok(false);
    }
    if old_ty == IDP_ARRAY {
        let JsonValue::Array(values) = value else {
            return Ok(false);
        };
        let subtype = predicted_array_subtype(values, Some(old_subtype))?;
        if subtype != old_subtype {
            return Ok(false);
        }
    }
    Ok(true)
}

fn write_array_property(
    e: &mut Edit<'_>,

    header: ba_blend::Header,
    owner: u64,
    key: Key,
    values: &[JsonValue],
    existing_subtype: Option<u8>,
) -> Result<()> {
    let mut bytes = Vec::new();
    let subtype;
    if values.is_empty() {
        subtype = existing_subtype
            .filter(|&kind| matches!(kind, IDP_INT | IDP_FLOAT | IDP_DOUBLE | IDP_BOOLEAN))
            .unwrap_or(IDP_DOUBLE);
    } else {
        let mut all_bool = true;
        let mut all_number = true;
        for value in values {
            match value {
                JsonValue::Bool(_) => all_number = false,
                JsonValue::Number(number) => {
                    all_bool = false;
                    number_to_f64(number)?;
                }
                _ => {
                    return Err(ShimError::invalid(
                        "ID property arrays support only numbers or booleans",
                    ));
                }
            }
        }
        if all_bool {
            subtype = IDP_BOOLEAN;
            bytes.reserve(values.len());
            for value in values {
                let flag = matches!(value, JsonValue::Bool(true));
                bytes.push(u8::from(flag));
            }
        } else if all_number {
            let all_json_integer = values.iter().all(|value| {
                value
                    .as_number()
                    .is_some_and(|number| number.is_i64() || number.is_u64())
            });
            let all_fit_i32 = values
                .iter()
                .all(|value| value.as_number().and_then(number_as_i32).is_some());
            subtype = match existing_subtype {
                Some(IDP_FLOAT) => IDP_FLOAT,
                Some(IDP_DOUBLE) => IDP_DOUBLE,
                Some(IDP_INT) if all_fit_i32 => IDP_INT,
                _ if all_json_integer && all_fit_i32 => IDP_INT,
                _ => IDP_DOUBLE,
            };
            match subtype {
                IDP_INT => {
                    let size = values
                        .len()
                        .checked_mul(4)
                        .ok_or_else(|| ShimError::invalid("ID property array size overflow"))?;
                    bytes.reserve(size);
                    for value in values {
                        let number = value
                            .as_number()
                            .ok_or_else(|| ShimError::invalid("expected an array number"))?;
                        let item = number_as_i32(number)
                            .ok_or_else(|| ShimError::invalid("array integer out of range"))?;
                        bytes.extend_from_slice(&endian_i32(item, header.endian));
                    }
                }
                IDP_FLOAT => {
                    let size = values
                        .len()
                        .checked_mul(4)
                        .ok_or_else(|| ShimError::invalid("ID property array size overflow"))?;
                    bytes.reserve(size);
                    for value in values {
                        let number = value
                            .as_number()
                            .ok_or_else(|| ShimError::invalid("expected an array number"))?;
                        let item = number_to_f64(number)? as f32;
                        if !item.is_finite() {
                            return Err(ShimError::invalid("array float out of range"));
                        }
                        bytes.extend_from_slice(&endian_f32(item, header.endian));
                    }
                }
                IDP_DOUBLE => {
                    let size = values
                        .len()
                        .checked_mul(8)
                        .ok_or_else(|| ShimError::invalid("ID property array size overflow"))?;
                    bytes.reserve(size);
                    for value in values {
                        let number = value
                            .as_number()
                            .ok_or_else(|| ShimError::invalid("expected an array number"))?;
                        let item = number_to_f64(number)?;
                        bytes.extend_from_slice(&endian_f64(item, header.endian));
                    }
                }
                _ => unreachable!(),
            }
        } else {
            return Err(ShimError::invalid(
                "ID property array has mixed booleans and numbers",
            ));
        }
    }
    if bytes.is_empty() {
        e.ptr(key, "data.pointer", 0)?;
        e.int(key, "len", 0)?;
        e.int(key, "totallen", 0)?;
    } else {
        let raw = e.raw(owner, &bytes)?;
        e.ptr(key, "data.pointer", raw.old)?;
        let len = i32::try_from(values.len())
            .map_err(|_| ShimError::invalid("ID property array length overflow"))?;
        e.int(key, "len", i64::from(len))?;
        e.int(key, "totallen", i64::from(len))?;
    }
    e.int(key, "subtype", i64::from(subtype))?;
    e.int(key, "type", i64::from(IDP_ARRAY))?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn populate_property(
    e: &mut Edit<'_>,
    layout: &Layout,
    header: ba_blend::Header,
    owner: u64,
    key: Key,
    name: &str,
    value: &JsonValue,
    existing: Option<(u8, u8)>,
    depth: usize,
) -> Result<()> {
    populate_property_impl(e, layout, header, owner, key, name, value, existing, depth, false)
}

fn populate_property_impl(
    e: &mut Edit<'_>,
    layout: &Layout,
    header: ba_blend::Header,
    owner: u64,
    key: Key,
    name: &str,
    value: &JsonValue,
    existing: Option<(u8, u8)>,
    depth: usize,
    collections: bool,
) -> Result<()> {
    if !name.is_empty() || !collections { validate_key(name)?; }
    if depth > MAX_NESTING {
        return Err(depth_error());
    }
    e.string(key, "name", name)?;
    e.int(key, "flag", 0)?;
    e.int(key, "totallen", 0)?;
    let existing_ty = existing.map(|(ty, _)| ty);
    match value {
        JsonValue::Null => {
            e.int(key, "type", i64::from(IDP_ID))?;
            e.int(key, "subtype", 0)?;
            e.int(key, "len", 0)?;
            e.ptr(key, "data.pointer", 0)?;
        }
        JsonValue::Bool(flag) => {
            e.int(key, "type", i64::from(IDP_BOOLEAN))?;
            e.int(key, "subtype", 0)?;
            e.int(key, "len", 0)?;
            e.int(key, "data.val", if *flag { 1 } else { 0 })?;
        }
        JsonValue::Number(number) => {
            let float = number_to_f64(number)?;
            let kind = match existing_ty {
                Some(IDP_FLOAT) => IDP_FLOAT,
                Some(IDP_DOUBLE) => IDP_DOUBLE,
                Some(IDP_INT) if number_as_i32(number).is_some() => IDP_INT,
                _ if (number.is_i64() || number.is_u64()) && number_as_i32(number).is_some() => {
                    IDP_INT
                }
                _ => IDP_DOUBLE,
            };
            e.int(key, "type", i64::from(kind))?;
            e.int(key, "subtype", 0)?;
            e.int(key, "len", 0)?;
            match kind {
                IDP_INT => {
                    let item = number_as_i32(number)
                        .ok_or_else(|| ShimError::invalid("ID property int out of range"))?;
                    e.int(key, "data.val", i64::from(item))?;
                }
                IDP_FLOAT => {
                    let item = float as f32;
                    if !item.is_finite() {
                        return Err(ShimError::invalid("ID property float out of range"));
                    }
                    write_at(e, key, layout.val_off, &endian_f32(item, header.endian))?;
                }
                IDP_DOUBLE => {
                    write_at(e, key, layout.val_off, &endian_f64(float, header.endian))?;
                }
                _ => unreachable!(),
            }
        }
        JsonValue::String(text) => {
            if text.as_bytes().contains(&0) {
                return Err(ShimError::invalid("ID property string contains a NUL byte"));
            }
            let len = text
                .len()
                .checked_add(1)
                .and_then(|len| i32::try_from(len).ok())
                .ok_or_else(|| ShimError::invalid("ID property string length overflow"))?;
            let mut bytes = Vec::with_capacity(text.len() + 1);
            bytes.extend_from_slice(text.as_bytes());
            bytes.push(0);
            let raw = e.raw(owner, &bytes)?;
            e.ptr(key, "data.pointer", raw.old)?;
            e.int(key, "len", i64::from(len))?;
            e.int(key, "totallen", i64::from(len))?;
            e.int(key, "subtype", i64::from(IDP_STRING_SUB_UTF8))?;
            e.int(key, "type", i64::from(IDP_STRING))?;
        }
        JsonValue::Array(values) if !values.is_empty() && values.iter().all(JsonValue::is_string) => {
            let count = i32::try_from(values.len()).map_err(|_| ShimError::range("ID property array length overflow"))?;
            let rows = e.add(owner, "IDProperty", values.len())?;
            let (total_off, _) = field_span(e.file.dna(), "IDProperty", "totallen")?;
            for (index, value) in values.iter().enumerate() {
                let bytes = value.as_str().unwrap().as_bytes();
                if bytes.contains(&0) { return Err(ShimError::value("ID property string contains a NUL byte")); }
                let len = i32::try_from(bytes.len().saturating_add(1)).map_err(|_| ShimError::range("ID property string length overflow"))?;
                let mut text = Vec::with_capacity(len as usize);
                text.extend_from_slice(bytes);
                text.push(0);
                let raw = e.raw(owner, &text)?;
                let offset = index * layout.elem_size;
                let data = e.bytes_mut(rows)?;
                let row = &mut data[offset..offset + layout.elem_size];
                row[layout.name_off..layout.name_off + 4].copy_from_slice(b"name");
                row[layout.type_off] = IDP_STRING;
                row[layout.subtype_off] = IDP_STRING_SUB_UTF8;
                for off in [layout.len_off, total_off] {
                    row[off..off + 4].copy_from_slice(&endian_i32(len, header.endian));
                }
                let off = layout.pointer_off;
                match (header.pointer_size, header.endian) {
                    (8, Endian::Little) => row[off..off + 8].copy_from_slice(&raw.old.to_le_bytes()),
                    (8, Endian::Big) => row[off..off + 8].copy_from_slice(&raw.old.to_be_bytes()),
                    (4, Endian::Little) => row[off..off + 4].copy_from_slice(&(raw.old as u32).to_le_bytes()),
                    (4, Endian::Big) => row[off..off + 4].copy_from_slice(&(raw.old as u32).to_be_bytes()),
                    _ => unreachable!(),
                }
            }
            e.ptr(key, "data.pointer", rows.old)?;
            e.int(key, "type", i64::from(IDP_IDPARRAY))?;
            e.int(key, "subtype", 0)?;
            e.int(key, "len", i64::from(count))?;
            e.int(key, "totallen", i64::from(count))?;
        }
        JsonValue::Array(values) if collections && !values.is_empty() && values.iter().all(JsonValue::is_object) => {
            let len = i32::try_from(values.len()).map_err(|_| ShimError::range("ID property collection length overflow"))?;
            let rows = e.add(owner, "IDProperty", values.len())?;
            for (i, value) in values.iter().enumerate() {
                let row = e.add(owner, "IDProperty", 1)?;
                populate_property_impl(e, layout, header, owner, row, "", value, None, depth + 1, true)?;
                let bytes = e.bytes(row)?.to_vec();
                e.bytes_mut(rows)?[i * layout.elem_size..(i + 1) * layout.elem_size].copy_from_slice(&bytes);
                e.delete(row)?;
            }
            e.ptr(key, "data.pointer", rows.old)?;
            e.int(key, "len", i64::from(len))?;
            e.int(key, "totallen", i64::from(len))?;
            e.int(key, "type", i64::from(IDP_IDPARRAY))?;
        }
        JsonValue::Array(values) => {
            let existing_subtype =
                existing.and_then(
                    |(ty, subtype)| {
                        if ty == IDP_ARRAY { Some(subtype) } else { None }
                    },
                );
            write_array_property(e, header, owner, key, values, existing_subtype)?;
        }
        JsonValue::Object(map) if collections && map.len()==1 && map.contains_key("\0id") => {
            let old=map["\0id"].as_str().and_then(|s|s.parse::<u64>().ok())
                .filter(|&old|e.file.id_block_meta(old).is_some())
                .ok_or_else(||ShimError::value("invalid runtime property ID pointer"))?;
            e.int(key,"type",i64::from(IDP_ID))?;
            e.int(key,"subtype",0)?;
            e.int(key,"len",0)?;
            e.ptr(key,"data.pointer",old)?;
            adjust_idprop_users(e,old,1)?;
        }
        JsonValue::Object(map) => {
            e.int(key, "type", i64::from(IDP_GROUP))?;
            e.int(key, "subtype", 0)?;
            e.int(key, "len", 0)?;
            let mut count = 0i64;
            for (child_name, child_value) in map {
                validate_key(child_name)?;
                let child = e.add(owner, "IDProperty", 1)?;
                populate_property_impl(e, layout, header, owner, child, child_name, child_value, None, depth + 1, collections)?;
                e.push(key, "data.group", child)?;
                count += 1;
            }
            e.int(key, "len", count)?;
        }
    }
    Ok(())
}

/// Add an add-on settings group to a freshly generated ID.
pub(super) fn init_system_group(
    e: &mut Edit<'_>,
    owner: u64,
    name: &str,
    settings: &JsonValue,
) -> Result<()> {
    init_record_system_group(e, Key::id(owner), "id.system_properties", name, settings)
}

pub(super) fn init_record_system_group(
    e: &mut Edit<'_>,
    id: Key,
    field: &str,
    name: &str,
    settings: &JsonValue,
) -> Result<()> {
    let owner = id.owner;
    let existing = e.value(id)?.follow(field);
    let (root, len) = if let Some(root) = existing {
        if root.int("type") != i64::from(IDP_GROUP)
            || root.list("data.group").any(|group| group.string("name") == name)
        {
            return Err(ShimError::invalid("expected a new system properties group"));
        }
        (Key::data(owner, root.old()), root.int("len"))
    } else {
        (init_record_system_root(e, id, field)?, 0)
    };
    let layout = Layout::load(e.file.dna())?;
    let header = e.file.header();
    let group = e.add(owner, "IDProperty", 1)?;
    populate_property_impl(e, &layout, header, owner, group, name, settings, None, 0, true)?;
    e.int(group, "flag", 1 << 4)?;
    e.push(root, "data.group", group)?;
    e.int(root, "len", len + 1)
}

pub(super) fn init_record_system_root(e: &mut Edit<'_>, record: Key, field: &str) -> Result<Key> {
    let root = e.add(record.owner, "IDProperty", 1)?;
    e.string(root, "name", "system_properties")?;
    e.int(root, "type", i64::from(IDP_GROUP))?;
    e.int(root, "flag", 1 << 4)?;
    e.ptr(record, field, root.old)?;
    Ok(root)
}

impl NativeEngine {
    /// A member of the add-on settings group `group` in the `prop` ID properties of the
    /// struct at `path` inside the record `h`.
    pub fn embedded_setting(&self, h: Handle, path: &str, group: &str, key: &str) -> Result<Option<JsonValue>> {
        let Some(group) = self.value(h)?.follow(&format!("{path}.prop"))
            .and_then(|root| root.list("data.group").find(|p| p.string("name") == group))
        else { return Ok(None) };
        Ok(prop_to_json(group, 0)?.get(key).cloned())
    }

    pub fn set_embedded_setting(&mut self, h: Handle, path: &str, group: &str, key: &str, value: JsonValue) -> Result<()> {
        self.writable(h)?;
        let field = format!("{path}.prop");
        let record = self.value(h)?;
        let mut settings = Map::new();
        let existing = match record.follow(&field) {
            Some(root) => match root.list("data.group").find(|p| p.string("name") == group) {
                Some(found) => {
                    if let JsonValue::Object(members) = prop_to_json(found, 0)? { settings = members; }
                    Some((Key::data(h.owner(), root.old()), Key::data(h.owner(), found.old()), root.int("len")))
                }
                None => None,
            },
            None => None,
        };
        settings.insert(key.to_owned(), value);
        self.transaction(|engine| engine.edit(|e| {
            if let Some((root, found, len)) = existing {
                e.unlink(root, "data.group", found)?;
                delete_property_tree(e, found)?;
                e.int(root, "len", len - 1)?;
            }
            init_record_system_group(e, h.key, &field, group, &JsonValue::Object(settings))
        }))
    }
}

fn system_property_path(record:BlendValue<'_>)->Option<&'static str> {
    ["id.system_properties","system_properties","system_idproperties"]
        .into_iter().find(|field|record.field(field).is_some())
}

fn system_prop_json(value:BlendValue<'_>,depth:usize)->Result<JsonValue> {
    if depth>MAX_NESTING {return Err(depth_error());}
    match prop_type(value)? {
        IDP_ID=>{
            let old=value.ptr("data.pointer");
            if old==0 {Ok(JsonValue::Null)}
            else {Ok(serde_json::json!({"\0id":old.to_string()}))}
        }
        IDP_GROUP=>{
            let mut children=Map::new();
            for child in value.list("data.group") {
                children.insert(child.string("name").to_owned(),system_prop_json(child,depth+1)?);
            }
            Ok(JsonValue::Object(children))
        }
        IDP_IDPARRAY=>value.array("data.pointer").take(value.int("len").max(0) as usize)
            .map(|child|system_prop_json(child,depth+1)).collect::<Result<Vec<_>>>().map(JsonValue::Array),
        _=>prop_to_json(value,depth),
    }
}

fn read_only_root<'a>(value: BlendValue<'a>) -> Result<Option<BlendValue<'a>>> {
    let Some(path) = id_properties_path(value.file().dna(), value.ty()) else {
        return Ok(None);
    };
    match value.follow(path) {
        Some(root) => {
            if root.ty() != "IDProperty" {
                return Err(ShimError::invalid(
                    "ID properties pointer does not reference an IDProperty",
                ));
            }
            Ok(Some(root))
        }
        None => Ok(None),
    }
}

fn prop_type(prop: BlendValue<'_>) -> Result<u8> {
    if prop.ty() != "IDProperty" {
        return Err(ShimError::invalid("expected an IDProperty block"));
    }
    let raw = prop.int("type");
    u8::try_from(raw).map_err(|_| ShimError::invalid("invalid IDProperty type tag"))
}

fn read_prop_double(prop: BlendValue<'_>) -> Result<f64> {
    let data = prop
        .field("data")
        .ok_or_else(|| ShimError::invalid("IDProperty has no data field"))?;
    let val = data
        .field("val")
        .ok_or_else(|| ShimError::invalid("IDPropertyData has no val field"))?;
    let offset = val
        .offset()
        .checked_sub(data.offset())
        .ok_or_else(|| ShimError::invalid("invalid IDPropertyData val offset"))?;
    let bytes = data
        .bytes()
        .get(offset..offset + 8)
        .ok_or_else(|| ShimError::invalid("truncated IDProperty double"))?;
    let mut raw = [0u8; 8];
    raw.copy_from_slice(bytes);
    Ok(f64::from_bits(prop.header().endian.u64(raw)))
}

fn read_prop_string(prop: BlendValue<'_>) -> Result<String> {
    let raw_len = prop.int("len");
    if raw_len <= 0 {
        return Ok(String::new());
    }
    let len = usize::try_from(raw_len)
        .map_err(|_| ShimError::invalid("negative IDProperty string length"))?;
    let Some(bytes) = prop.data("data.pointer") else {
        return Err(ShimError::invalid("IDProperty string has no data block"));
    };
    let take = bytes.len().min(len);
    let slice = &bytes[..take];
    let end = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
    Ok(String::from_utf8_lossy(&slice[..end]).into_owned())
}

fn prop_array_to_json(prop: BlendValue<'_>, subtype: u8) -> Result<JsonValue> {
    let raw_len = prop.int("len");
    let len = usize::try_from(raw_len)
        .map_err(|_| ShimError::invalid("negative IDProperty array length"))?;
    let element_size = match subtype {
        IDP_INT | IDP_FLOAT => 4usize,
        IDP_DOUBLE => 8usize,
        IDP_BOOLEAN => 1usize,
        _ => {
            return Err(ShimError::unsupported(format!(
                "ID property array subtype {subtype} is not supported"
            )));
        }
    };
    if len == 0 {
        return Ok(JsonValue::Array(Vec::new()));
    }
    let needed = len
        .checked_mul(element_size)
        .ok_or_else(|| ShimError::invalid("IDProperty array size overflow"))?;
    let bytes = prop
        .data("data.pointer")
        .ok_or_else(|| ShimError::invalid("IDProperty array has no data block"))?;
    let slice = bytes
        .get(..needed)
        .ok_or_else(|| ShimError::invalid("truncated IDProperty array"))?;
    let endian = prop.header().endian;
    let mut out = Vec::with_capacity(len);
    match subtype {
        IDP_INT => {
            for &raw in slice.as_chunks::<4>().0.iter() {
                let item = endian.u32(raw) as i32;
                out.push(JsonValue::Number(Number::from(i64::from(item))));
            }
        }
        IDP_FLOAT => {
            for &raw in slice.as_chunks::<4>().0.iter() {
                out.push(json_float(f64::from(endian.f32(raw)))?);
            }
        }
        IDP_DOUBLE => {
            for &raw in slice.as_chunks::<8>().0.iter() {
                out.push(json_float(f64::from_bits(endian.u64(raw)))?);
            }
        }
        IDP_BOOLEAN => {
            for &byte in slice {
                out.push(JsonValue::Bool(byte != 0));
            }
        }
        _ => unreachable!(),
    }
    Ok(JsonValue::Array(out))
}

pub(super) fn prop_to_json(prop: BlendValue<'_>, depth: usize) -> Result<JsonValue> {
    if depth > MAX_NESTING {
        return Err(depth_error());
    }
    let kind = prop_type(prop)?;
    let subtype = i32::try_from(prop.int("subtype"))
        .ok()
        .and_then(|value| u8::try_from(value).ok())
        .unwrap_or(255);
    match kind {
        IDP_INT => {
            let value = prop.int("data.val") as i32;
            Ok(JsonValue::Number(Number::from(i64::from(value))))
        }
        IDP_FLOAT => json_float(f64::from(prop.float("data.val"))),
        IDP_DOUBLE => json_float(read_prop_double(prop)?),
        IDP_BOOLEAN => Ok(JsonValue::Bool(prop.int("data.val") != 0)),
        IDP_STRING => Ok(JsonValue::String(read_prop_string(prop)?)),
        IDP_ARRAY => prop_array_to_json(prop, subtype),
        IDP_GROUP => {
            let mut map = Map::new();
            for child in prop.list("data.group") {
                if child.ty() != "IDProperty" {
                    return Err(ShimError::invalid(
                        "ID property group member is not an IDProperty",
                    ));
                }
                let name = child.string("name").to_owned();
                let value = prop_to_json(child, depth + 1)?;
                map.insert(name, value);
            }
            Ok(JsonValue::Object(map))
        }
        IDP_ID => {
            let old = prop.ptr("data.pointer");
            if old == 0 {
                Ok(JsonValue::Null)
            } else if let Some(target) = prop.file().get(old) {
                Ok(JsonValue::String(target.id_name().to_owned()))
            } else {
                Ok(JsonValue::Null)
            }
        }
        IDP_IDPARRAY => {
            let raw_len = prop.int("len");
            let len = usize::try_from(raw_len)
                .map_err(|_| ShimError::invalid("negative IDProperty array length"))?;
            let mut out = Vec::with_capacity(len);
            for element in prop.array("data.pointer").take(len) {
                if element.ty() != "IDProperty" {
                    return Err(ShimError::invalid(
                        "ID property array element is not an IDProperty",
                    ));
                }
                out.push(prop_to_json(element, depth + 1)?);
            }
            Ok(JsonValue::Array(out))
        }
        _ => Err(ShimError::unsupported(format!(
            "ID property type {kind} is not supported"
        ))),
    }
}

fn read_only_find_child<'a>(root: BlendValue<'a>, key: &str) -> Result<Option<BlendValue<'a>>> {
    if root.int("type") != i64::from(IDP_GROUP) {
        return Err(ShimError::invalid("ID properties root is not a group"));
    }
    for child in root.list("data.group") {
        if child.ty() == "IDProperty" && child.string("name") == key {
            return Ok(Some(child));
        }
    }
    Ok(None)
}

fn adapter_entry(prop: BlendValue<'_>) -> Result<Option<JsonValue>> {
    let kind = prop_type(prop)?;
    let subtype = i32::try_from(prop.int("subtype"))
        .ok()
        .and_then(|value| u8::try_from(value).ok())
        .unwrap_or(255);
    let (type_name, value) = match kind {
        IDP_INT => ("INT", prop_to_json(prop, 0)?),
        IDP_FLOAT | IDP_DOUBLE => ("FLOAT", prop_to_json(prop, 0)?),
        IDP_BOOLEAN => ("BOOL", prop_to_json(prop, 0)?),
        IDP_STRING => ("STRING", prop_to_json(prop, 0)?),
        IDP_ID => ("ID", prop_to_json(prop, 0)?),
        IDP_ARRAY => match subtype {
            IDP_INT => ("INT_ARRAY", prop_to_json(prop, 0)?),
            IDP_FLOAT | IDP_DOUBLE => ("FLOAT_ARRAY", prop_to_json(prop, 0)?),
            IDP_BOOLEAN => ("BOOL_ARRAY", prop_to_json(prop, 0)?),
            _ => return Ok(None),
        },
        _ => return Ok(None),
    };
    let mut entry = Map::new();
    entry.insert("value".to_owned(), value);
    entry.insert("type".to_owned(), JsonValue::String(type_name.to_owned()));
    Ok(Some(JsonValue::Object(entry)))
}

impl NativeEngine {
    fn id_value_with_props(&self, h: Handle) -> Result<BlendValue<'_>> {
        let value = self.value(h)?;
        let dna = value.file().dna();
        if id_properties_path(dna, value.ty()).is_none() {
            return Err(ShimError::invalid(format!(
                "{} does not support ID properties",
                value.ty()
            )));
        }
        Ok(value)
    }

    fn read_prop_root(&self, h: Handle) -> Result<Option<BlendValue<'_>>> {
        let value = self.id_value_with_props(h)?;
        read_only_root(value)
    }

    /// Repair malformed UTF-8 in local text buffers and custom property strings.
    pub fn repair_utf8(&mut self) -> Result<JsonValue> {
        #[derive(Default)]
        struct Repairs {
            checked: usize,
            edits: Vec<(Key, String, Vec<u8>)>,
        }

        impl Repairs {
            fn check(&mut self, key: Key, text: &[u8], label: impl FnOnce() -> String) {
                self.checked += 1;
                if std::str::from_utf8(text).is_ok() {
                    return;
                }
                // Preserve data block sizes and inline IDP_IDPARRAY elements.
                let mut fixed = Vec::with_capacity(text.len());
                for chunk in text.utf8_chunks() {
                    fixed.extend_from_slice(chunk.valid().as_bytes());
                    fixed.resize(fixed.len() + chunk.invalid().len(), b'?');
                }
                self.edits.push((key, label(), fixed));
            }
        }

        fn collect(
            prop: BlendValue<'_>, owner: u64, path: &mut String, depth: usize,
            repairs: &mut Repairs,
        ) -> Result<()> {
            if depth > MAX_NESTING {
                return Err(depth_error());
            }
            match prop_type(prop)? {
                IDP_GROUP => {
                    for child in prop.list("data.group") {
                        let end = path.len();
                        path.push_str(&format!("[{:?}]", child.string("name")));
                        collect(child, owner, path, depth + 1, repairs)?;
                        path.truncate(end);
                    }
                }
                IDP_IDPARRAY => {
                    let count = usize::try_from(prop.int("len"))
                        .map_err(|_| ShimError::invalid("negative IDProperty array length"))?;
                    for (i, child) in prop.array("data.pointer").take(count).enumerate() {
                        let end = path.len();
                        path.push_str(&format!("[{i}]"));
                        collect(child, owner, path, depth + 1, repairs)?;
                        path.truncate(end);
                    }
                }
                IDP_STRING if prop.int("subtype") == i64::from(IDP_STRING_SUB_UTF8) => {
                    let len = prop.int("len").max(0) as usize;
                    let Some(bytes) = prop.data("data.pointer") else { return Ok(()) };
                    let bytes = &bytes[..bytes.len().min(len)];
                    let text = bytes.split(|b| *b == 0).next().unwrap_or_default();
                    repairs.check(Key::data(owner, prop.ptr("data.pointer")), text, || path.clone());
                }
                _ => {}
            }
            Ok(())
        }

        let mut repairs = Repairs::default();
        let file = self.document();
        for block in file.blocks().iter().filter(|b| b.old != 0 && b.code[2] == 0) {
            let Some(id) = file.get(block.old) else { continue };
            if id.ptr("id.lib") != 0 {
                continue;
            }
            if id.ty() == "Text" {
                for (i, line) in id.list("lines").enumerate() {
                    if let Ok(len) = usize::try_from(line.int("len"))
                        && let Some(bytes) = line.data("line").and_then(|buf| buf.get(..len))
                    {
                        repairs.check(Key::data(block.old, line.ptr("line")), bytes,
                            || format!("texts[{:?}].lines[{i}]", id.id_name()));
                    }
                }
            }
            let Some(root) = ["id.properties", "properties"].into_iter().find_map(|field| {
                id.follow(field).filter(|value| value.ty() == "IDProperty")
            }) else { continue };
            let mut path = format!("{} {:?}", id.ty(), id.id_name());
            collect(root, block.old, &mut path, 0, &mut repairs)?;
        }
        if !repairs.edits.is_empty() {
            self.edit(|edit| {
                for (key, _, bytes) in &repairs.edits {
                    let destination = edit.bytes_mut(*key)?.get_mut(..bytes.len())
                        .ok_or_else(|| ShimError::invalid("string data was truncated"))?;
                    destination.copy_from_slice(bytes);
                }
                Ok(())
            })?;
        }
        let paths: Vec<_> = repairs.edits.into_iter().map(|(_, path, _)| path).collect();
        Ok(serde_json::json!({
            "changed": paths.len(),
            "checked": repairs.checked,
            "repaired": paths,
            "fixed": paths,
        }))
    }

    /// Resolve the ID holding an AnimData, including embedded node trees.
    pub fn animation_data_owner(&self, h: Handle) -> Result<Handle> {
        self.value(h)?;
        let key = Key::id(h.owner());
        let id = key.value(self.document())?;
        if id.ptr("adt") == h.old() {
            return self.handle(key);
        }
        if let Some(tree) = id.follow("nodetree")
            && tree.ptr("adt") == h.old()
        {
            return self.handle(Key::data(h.owner(), tree.old()));
        }
        Err(ShimError::invalid("AnimData has no owning ID"))
    }

    /// A pointer property, distinguishing null from a property of another type.
    pub fn idprop_pointer(&self, h: Handle, key: &str) -> Result<Option<Option<Handle>>> {
        let Some(root) = self.read_prop_root(h)? else {
            return Ok(None);
        };
        let Some(child) = read_only_find_child(root, key)? else {
            return Ok(None);
        };
        if child.int("type") != i64::from(IDP_ID) {
            return Ok(None);
        }
        Ok(Some(self.handle(Key::id(child.ptr("data.pointer"))).ok()))
    }

    pub fn idprop_stored_int(&self, h: Handle, key: &str) -> Result<Option<i32>> {
        let Some(root) = self.read_prop_root(h)? else { return Ok(None) };
        Ok(read_only_find_child(root, key)?
            .filter(|prop| prop.int("type") == i64::from(IDP_INT))
            .map(|prop| prop.int("data.val") as i32))
    }

    pub fn validate_idprop_int_write(&self, h: Handle, key: &str) -> Result<()> {
        self.writable(h)?;
        validate_key(key)?;
        self.check_driven(h, &data_path(key))
    }

    /// Read one ID property as JSON. Groups become nested objects; integer,
    /// float, double, boolean and string scalars and their flat arrays map to
    /// the corresponding JSON values. A missing key is an error.
    pub fn idprop_get(&self, h: Handle, key: &str) -> Result<JsonValue> {
        let Some(root) = self.read_prop_root(h)? else {
            return Err(ShimError::missing(format!("ID property '{key}' not found")));
        };
        let child = read_only_find_child(root, key)?
            .ok_or_else(|| ShimError::missing(format!("ID property '{key}' not found")))?;
        prop_to_json(child, 0)
    }

    /// Read or change the library-override flag of a pure ID property.
    pub fn property_overridable_library(
        &mut self,
        h: Handle,
        path: &str,
        set: Option<bool>,
    ) -> Result<bool> {
        use super::library::{IDP_FLAG_OVERRIDABLE_LIBRARY, supports_override_value};
        use super::paths::{Step, parse_path};

        if !path.starts_with('[') {
            self.get_json(h, path)?;
            return Ok(set.is_none() && supports_override_value(self.value(h)?.ty(), path));
        }
        let steps = parse_path(&format!("id{path}"))?;
        let [Step::Field(_), Step::Key(name)] = steps.as_slice() else {
            return Err(ShimError::value("expected a custom property path"));
        };
        let prop = self.idprop_ui_child(h, name)?;
        let old = prop.int("flag");
        if let Some(enabled) = set {
            self.writable(h)?;
            let mask = IDP_FLAG_OVERRIDABLE_LIBRARY | (1 << 4);
            let new = if enabled { old | mask } else { old & !mask };
            if old != new {
                let key = Key::data(h.owner(), prop.old());
                self.edit(|e| e.int(key, "flag", new))?;
            }
            return Ok(true);
        }
        Ok(old & IDP_FLAG_OVERRIDABLE_LIBRARY != 0)
    }

    /// The names of an ID's custom properties in group order.
    pub fn idprop_keys(&self, h: Handle) -> Result<Vec<String>> {
        let Some(root) = self.read_prop_root(h)? else {
            return Ok(Vec::new());
        };
        if root.int("type") != i64::from(IDP_GROUP) {
            return Err(ShimError::invalid("ID properties root is not a group"));
        }
        let mut keys = Vec::new();
        for child in root.list("data.group") {
            if child.ty() != "IDProperty" {
                return Err(ShimError::invalid(
                    "ID property group member is not an IDProperty",
                ));
            }
            keys.push(child.string("name").to_owned());
        }
        Ok(keys)
    }

    /// Set an ID property from JSON, reusing the existing property block (and
    /// its position in the group) when the key already exists. Nested JSON
    /// objects become recursive IDProperty groups; scalar arrays become typed
    /// IDProperty arrays; null stores an empty ID data-block pointer.
    pub fn idprop_set(&mut self, h: Handle, key: &str, value: JsonValue) -> Result<()> {
        self.idprop_store(h, key, value, None)
    }

    pub fn script_id_from_address(&self,old:u64)->Option<Handle> {
        let h=self.handle(Key::id(old)).ok()?;
        self.value(h).is_ok_and(|id|id.field("id.us").is_some()).then_some(h)
    }

    pub fn script_system_property(&self,h:Handle,name:&str)->Result<Option<JsonValue>> {
        let record=self.value(h)?;
        let Some(path)=system_property_path(record) else {return Ok(None);};
        let Some(root)=record.follow(path) else {return Ok(None);};
        read_only_find_child(root,name)?.map(|child|system_prop_json(child,0)).transpose()
    }

    pub fn script_set_system_property(&mut self,h:Handle,name:&str,value:Option<JsonValue>)->Result<()> {
        self.writable(h)?;
        validate_key(name)?;
        let record=self.value(h)?;
        let field=system_property_path(record).ok_or_else(||ShimError::invalid("RNA record has no system properties field"))?;
        let existing=if let Some(root)=record.follow(field) {
            read_only_find_child(root,name)?.map(|current|(root.old(),root.int("len"),current.old()))
        } else {None};
        if let Some((root,len,child))=existing {
            self.edit(|e|{
                let layout=Layout::load(e.file.dna())?;
                let header=e.file.header();
                let child=Key::data(h.owner(),child);
                let key=Key::data(h.owner(),root);
                if let Some(value)=value.as_ref() {
                    clear_property(e,&layout,header,h.owner(),child)?;
                    populate_property_impl(e,&layout,header,h.owner(),child,name,value,None,0,true)?;
                    return e.int(child,"flag",1<<4);
                }
                e.unlink(key,"data.group",child)?;
                e.int(key,"len",len.saturating_sub(1))?;
                delete_property(e,&layout,header,h.owner(),child)
            })
        } else if let Some(value)=value {
            self.edit(|e|init_record_system_group(e,h.key,field,name,&value))
        } else {Ok(())}
    }

    /// Store an ID pointer with the same link and lifetime rules as other ID references.
    pub fn idprop_set_pointer(&mut self, h: Handle, key: &str, target: Handle) -> Result<()> {
        let id = self.value(target)?;
        if target.old() != target.owner() || id.field("id.us").is_none() {
            return Err(ShimError::new(super::BA_ERR_INVALID_ARG, super::RNA_TYPE,
                "ID property requires a persistent data-block".into()));
        }
        self.idprop_store(h, key, JsonValue::Null, Some(target.key))
    }

    fn idprop_store(&mut self, h: Handle, key: &str, value: JsonValue, pointer: Option<Key>) -> Result<()> {
        self.writable(h)?;
        validate_key(key)?;
        let (props_path, root_old, object_pose) = {
            let info = self.id_value_with_props(h)?;
            let ty = info.ty().to_owned();
            let path = id_properties_path(info.file().dna(), &ty)
                .ok_or_else(|| ShimError::invalid("ID type has no properties field"))?;
            let pose = ty == "Object" && self.ptr(h, "pose").is_ok_and(|pose| pose.is_some());
            (path, info.ptr(path), pose)
        };
        let owner_old = h.owner();
        let target_key = h.key;
        let path = data_path(key);
        self.check_driven(h, &path)?;
        let metadata_only = target_key == Key::id(owner_old)
            && pointer.is_none() && (value.is_number() || value.is_boolean())
            && (!self.has_deferred_eval() || self.can_defer_graph_render())
            && (if self.doc.plain_mesh_validated
                || (self.doc.mesh_topology.as_ref().is_some_and(|edits| edits.new_objects.contains(&owner_old))
                    && self.objects_only_listed_in_scene(std::slice::from_ref(&h)))
            {
                self.value(h).is_ok_and(|object| object.ty() == "Object" && object.ptr("id.lib") == 0)
                    && !["MA", "WO", "LA", "SC", "NT"].into_iter().any(|code| self.document().ids(code).any(|id| {
                        id.ptr("adt") != 0 || (code == "NT").then_some(id).or_else(|| id.follow("nodetree"))
                            .is_some_and(|tree| tree.ptr("adt") != 0 || tree.list("nodes")
                                .any(|node| node.string("idname") == "ShaderNodeAttribute"))
                    }))
            } else {
                self.doc.eval_cache.object_property_is_metadata(
                    &self.doc.file, &self.doc.path,
                    self.doc.mesh_rows.as_ref().map_or(self.doc.plan_rev, |edits| edits.base_plan_rev()),
                    owner_old, key,
                )
            })
            && self.read_prop_root(h).and_then(|root| root.map_or(Ok(None), |root| read_only_find_child(root, key)))
                .is_ok_and(|old| old.is_none_or(|prop| {
                    matches!(prop.int("type"), 1 | 2 | 8 | 10)
                }));
        let pose_driver_only = object_pose && !metadata_only && pointer.is_none();
        let key_owned = key.to_owned();
        self.edit(move |e| {
            let layout = Layout::load(e.file.dna())?;
            let header = e.file.header();
            let root_key = if root_old == 0 {
                let root = e.add(owner_old, "IDProperty", 1)?;
                e.string(root, "name", "__root__")?;
                e.int(root, "type", i64::from(IDP_GROUP))?;
                e.int(root, "subtype", 0)?;
                e.int(root, "len", 0)?;
                e.int(root, "totallen", 0)?;
                e.ptr(target_key, props_path, root.old)?;
                root
            } else {
                Key::data(owner_old, root_old)
            };
            let root_meta = read_meta(e, &layout, header, root_key)?;
            if root_meta.ty != IDP_GROUP {
                return Err(ShimError::invalid("ID properties root is not a group"));
            }
            let child = if let Some(child) =
                find_child_edit(e, &layout, header, owner_old, root_key, &key_owned)?
            {
                let old_meta = read_meta(e, &layout, header, child)?;
                let old_flag = e.value(child)?.int("flag");
                let compatible = update_compatible(old_meta.ty, old_meta.subtype, &value)?;
                if compatible {
                    clear_property_payload(e, &layout, header, owner_old, child)?;
                } else {
                    clear_property(e, &layout, header, owner_old, child)?;
                }
                populate_property(
                    e,
                    &layout,
                    header,
                    owner_old,
                    child,
                    &key_owned,
                    &value,
                    Some((old_meta.ty, old_meta.subtype)),
                    0,
                )?;
                if compatible {
                    e.int(child, "flag", old_flag)?;
                }
                child
            } else {
                let child = e.add(owner_old, "IDProperty", 1)?;
                populate_property(
                    e, &layout, header, owner_old, child, &key_owned, &value, None, 0,
                )?;
                e.push(root_key, "data.group", child)?;
                let len = root_meta.len.saturating_add(1);
                e.int(root_key, "len", i64::from(len))?;
                child
            };
            if let Some(target) = pointer {
                let users = e.value(target)?.int("id.us");
                e.ptr(child, "data.pointer", target.old)?;
                e.int(target, "id.us", users + 1)?;
            }
            if metadata_only {
                e.note_metadata_only();
            }
            if pose_driver_only {
                e.note_pose_driver();
            }
            Ok(())
        })?;
        self.note_animated_write(h, &path, -1);
        Ok(())
    }

    /// Read a raw binary byte-string ID property (`IDP_STRING` with `IDP_STRING_SUB_BYTE`).
    /// Survives stock Blender 5.3 `.blend` save/load losslessly with zero JSON or base64 overhead.
    pub fn idprop_get_bytes(&self, h: Handle, key: &str) -> Result<Vec<u8>> {
        let Some(root) = self.read_prop_root(h)? else {
            return Err(ShimError::missing(format!("ID property '{key}' not found")));
        };
        let child = read_only_find_child(root, key)?
            .ok_or_else(|| ShimError::missing(format!("ID property '{key}' not found")))?;
        let ty = child.int("type");
        let subtype = child.int("subtype");
        if ty != i64::from(IDP_STRING) || subtype != i64::from(IDP_STRING_SUB_BYTE) {
            return Err(ShimError::invalid(format!(
                "ID property '{key}' is not a binary byte string (type={ty}, subtype={subtype})"
            )));
        }
        let len = child.int("len").max(0) as usize;
        if len == 0 {
            return Ok(Vec::new());
        }
        let data = child
            .data("data.pointer")
            .ok_or_else(|| ShimError::invalid(format!("ID property '{key}' missing data block")))?;
        if data.len() < len {
            return Err(ShimError::invalid(format!(
                "ID property '{key}' truncated: expected {len} bytes, got {}",
                data.len()
            )));
        }
        Ok(data[..len].to_vec())
    }

    /// Write a raw binary byte-string ID property (`IDP_STRING` with `IDP_STRING_SUB_BYTE`).
    /// Survives stock Blender 5.3 `.blend` save/load losslessly with zero JSON or base64 overhead.
    pub fn idprop_set_bytes(&mut self, h: Handle, key: &str, data: &[u8]) -> Result<()> {
        self.writable(h)?;
        validate_key(key)?;
        let byte_len = i32::try_from(data.len())
            .map_err(|_| ShimError::invalid("binary ID property length overflow"))?;
        let (props_path, root_old) = {
            let info = self.id_value_with_props(h)?;
            let ty = info.ty().to_owned();
            let path = id_properties_path(info.file().dna(), &ty)
                .ok_or_else(|| ShimError::invalid("ID type has no properties field"))?;
            (path, info.ptr(path))
        };
        let owner_old = h.owner();
        let target_key = h.key;
        self.check_driven(h, &data_path(key))?;
        let key_owned = key.to_owned();
        let bytes_owned = data.to_vec();
        self.edit(move |e| {
            let layout = Layout::load(e.file.dna())?;
            let header = e.file.header();
            let root_key = if root_old == 0 {
                let root = e.add(owner_old, "IDProperty", 1)?;
                e.string(root, "name", "__root__")?;
                e.int(root, "type", i64::from(IDP_GROUP))?;
                e.int(root, "subtype", 0)?;
                e.int(root, "len", 0)?;
                e.int(root, "totallen", 0)?;
                e.ptr(target_key, props_path, root.old)?;
                root
            } else {
                Key::data(owner_old, root_old)
            };
            let root_meta = read_meta(e, &layout, header, root_key)?;
            if root_meta.ty != IDP_GROUP {
                return Err(ShimError::invalid("ID properties root is not a group"));
            }
            let child = if let Some(existing) =
                find_child_edit(e, &layout, header, owner_old, root_key, &key_owned)?
            {
                // Same-length bytes keep every block, so the edit stays a patch.
                let current = e.value(existing)?;
                let pointer = current.ptr("data.pointer");
                if !bytes_owned.is_empty()
                    && pointer != 0
                    && current.int("type") == i64::from(IDP_STRING)
                    && current.int("subtype") == i64::from(IDP_STRING_SUB_BYTE)
                    && current.int("len") == i64::from(byte_len)
                    && let Ok(stored) = e.bytes_mut(Key::data(owner_old, pointer))
                    && stored.len() == bytes_owned.len()
                {
                    stored.copy_from_slice(&bytes_owned);
                    return Ok(());
                }
                clear_property(e, &layout, header, owner_old, existing)?;
                existing
            } else {
                let fresh = e.add(owner_old, "IDProperty", 1)?;
                e.push(root_key, "data.group", fresh)?;
                let len = root_meta.len.saturating_add(1);
                e.int(root_key, "len", i64::from(len))?;
                fresh
            };
            e.string(child, "name", &key_owned)?;
            e.int(child, "type", i64::from(IDP_STRING))?;
            e.int(child, "subtype", i64::from(IDP_STRING_SUB_BYTE))?;
            e.int(child, "len", i64::from(byte_len))?;
            e.int(child, "totallen", i64::from(byte_len))?;
            if bytes_owned.is_empty() {
                e.ptr(child, "data.pointer", 0)?;
            } else {
                let raw = e.raw(owner_old, &bytes_owned)?;
                e.ptr(child, "data.pointer", raw.old)?;
            }
            Ok(())
        })?;
        Ok(())
    }

    /// Remove one ID property and all of its owned data/group blocks.
    pub fn idprop_remove(&mut self, h: Handle, key: &str) -> Result<()> {
        self.writable(h)?;
        let root_old = {
            let info = self.id_value_with_props(h)?;
            let ty = info.ty().to_owned();
            let path = id_properties_path(info.file().dna(), &ty)
                .ok_or_else(|| ShimError::invalid("ID type has no properties field"))?;
            info.ptr(path)
        };
        let owner_old = h.owner();
        let root = self
            .read_prop_root(h)?
            .ok_or_else(|| ShimError::missing(format!("ID property '{key}' not found")))?;
        read_only_find_child(root, key)?
            .ok_or_else(|| ShimError::missing(format!("ID property '{key}' not found")))?;
        self.check_driven(h, &data_path(key))?;
        let key_owned = key.to_owned();
        self.edit(move |e| {
            let layout = Layout::load(e.file.dna())?;
            let header = e.file.header();
            if root_old == 0 {
                return Err(ShimError::missing(format!(
                    "ID property '{key_owned}' not found"
                )));
            }
            let root_key = Key::data(owner_old, root_old);
            let root_meta = read_meta(e, &layout, header, root_key)?;
            let child = find_child_edit(e, &layout, header, owner_old, root_key, &key_owned)?
                .ok_or_else(|| {
                    ShimError::missing(format!("ID property '{key_owned}' not found"))
                })?;
            e.unlink(root_key, "data.group", child)?;
            let len = root_meta.len.saturating_sub(1).max(0);
            e.int(root_key, "len", i64::from(len))?;
            delete_property(e, &layout, header, owner_old, child)?;
            Ok(())
        })?;
        Ok(())
    }

    /// Synchronize the glTF export add-on's stored collection with the document's Actions.
    pub fn refresh_gltf_action_filter(&mut self) -> Result<()> {
        const NAME: &str = "gltf_action_filter";
        let scene = self.items(Kind::Scene).into_iter().next()
            .ok_or_else(|| ShimError::missing("scene"))?;
        self.writable(scene)?;
        let actions = self.items(Kind::Action);
        let mut remaining: std::collections::HashSet<_> = actions.iter().map(|h| h.old()).collect();
        let mut rows = Vec::with_capacity(actions.len());
        let mut stale = false;
        if let Some(root) = self.read_prop_root(scene)?
            && let Some(filter) = read_only_find_child(root, NAME)?
        {
            for row in filter.array("data.pointer").take(filter.int("len").max(0) as usize) {
                let action = read_only_find_child(row, "action")?
                    .filter(|v| v.int("type") == i64::from(IDP_ID))
                    .map_or(0, |v| v.ptr("data.pointer"));
                if remaining.remove(&action) {
                    let keep = read_only_find_child(row, "keep")?.is_some_and(|v| v.int("data.val") != 0);
                    rows.push((action, keep));
                } else {
                    stale = true;
                }
            }
        }
        if remaining.is_empty() && !stale { return Ok(()); }
        rows.extend(actions.iter().filter(|h| remaining.contains(&h.old())).map(|h| (h.old(), true)));
        self.transaction(|engine| {
            engine.idprop_set(scene, NAME, JsonValue::Null)?;
            let owner = scene.old();
            let root_old = engine.value(scene)?.ptr("id.properties");
            engine.edit(|e| {
                let header = e.file.header();
                let layout = Layout::load(e.file.dna())?;
                let last_off = field_span(e.file.dna(), "IDProperty", "data.group.last")?.0;
                let total_off = field_span(e.file.dna(), "IDProperty", "totallen")?.0;
                let prop = find_child_edit(e, &layout, header, owner, Key::data(owner, root_old), NAME)?
                    .ok_or_else(|| ShimError::missing(NAME))?;
                let elements = if rows.is_empty() { None } else { Some(e.add(owner, "IDProperty", rows.len())?) };
                if let Some(elements) = elements {
                    for (i, &(action, keep)) in rows.iter().enumerate() {
                        let id = Key::id(action);
                        let uses = e.value(id)?.int("id.us");
                        let pointer = e.add(owner, "IDProperty", 1)?;
                        let flag = e.add(owner, "IDProperty", 1)?;
                        e.string(pointer, "name", "action")?;
                        e.int(pointer, "type", i64::from(IDP_ID))?;
                        e.ptr(pointer, "data.pointer", action)?;
                        e.ptr(pointer, "next", flag.old())?;
                        e.string(flag, "name", "keep")?;
                        e.int(flag, "type", i64::from(IDP_BOOLEAN))?;
                        e.int(flag, "data.val", i64::from(keep))?;
                        e.ptr(flag, "prev", pointer.old())?;
                        e.int(id, "id.us", uses + 1)?;
                        let start = i * layout.elem_size;
                        let row = &mut e.bytes_mut(elements)?[start..start + layout.elem_size];
                        row[layout.type_off..layout.type_off + 4].copy_from_slice(&endian_i32(i32::from(IDP_GROUP), header.endian));
                        row[layout.len_off..layout.len_off + 4].copy_from_slice(&endian_i32(2, header.endian));
                        row[total_off..total_off + 4].copy_from_slice(&endian_i32(2, header.endian));
                        for (offset, ptr) in [(layout.group_first_off, pointer.old()), (last_off, flag.old())] {
                            let bytes = match header.endian { Endian::Little => ptr.to_le_bytes(), Endian::Big => ptr.to_be_bytes() };
                            let bytes = if header.endian == Endian::Little { &bytes[..header.pointer_size] } else { &bytes[8-header.pointer_size..] };
                            row[offset..offset + header.pointer_size].copy_from_slice(bytes);
                        }
                    }
                }
                e.int(prop, "type", i64::from(IDP_IDPARRAY))?;
                e.ptr(prop, "data.pointer", elements.map_or(0, Key::old))?;
                e.int(prop, "len", rows.len() as i64)?;
                e.int(prop, "totallen", rows.len() as i64)
            })
        })
    }

    /// Adapter for the legacy custom-properties op-string protocol:
    /// "inspect" returns {key: {value, type}}, "apply" applies a JSON object
    /// (null deletes) and returns {created, updated, deleted} key lists.
    pub fn custom_props_op_json(&mut self, op: &str, obj: &str, payload: &str) -> Result<String> {
        let h = self.find(Kind::Object, obj)?;
        match op {
            "inspect" => {
                let mut out = Map::new();
                if let Some(root) = self.read_prop_root(h)? {
                    if root.int("type") != i64::from(IDP_GROUP) {
                        return Err(ShimError::invalid("ID properties root is not a group"));
                    }
                    for child in root.list("data.group") {
                        if child.ty() != "IDProperty" {
                            return Err(ShimError::invalid(
                                "ID property group member is not an IDProperty",
                            ));
                        }
                        let name = child.string("name").to_owned();
                        if name == "_RNA_UI" {
                            continue;
                        }
                        if let Some(entry) = adapter_entry(child)? {
                            out.insert(name, entry);
                        }
                    }
                }
                Ok(serde_json::to_string(&JsonValue::Object(out))?)
            }
            "apply" => {
                let parsed: JsonValue = serde_json::from_str(payload)?;
                let object = parsed
                    .as_object()
                    .ok_or_else(|| ShimError::invalid("payload_json must be a JSON object"))?;
                let mut present: HashSet<String> = self.idprop_keys(h)?.into_iter().collect();
                let mut created = Vec::new();
                let mut updated = Vec::new();
                let mut deleted = Vec::new();
                for (key, spec) in object {
                    let value = if let Some(meta) = spec.as_object() {
                        if let Some(default) = meta.get("default") {
                            default
                        } else if let Some(value) = meta.get("value") {
                            value
                        } else {
                            spec
                        }
                    } else {
                        spec
                    };
                    if value.is_null() {
                        if present.remove(key) {
                            self.idprop_remove(h, key)?;
                            deleted.push(JsonValue::String(key.clone()));
                        }
                        continue;
                    }
                    self.idprop_set(h, key, value.clone())?;
                    if present.insert(key.clone()) {
                        created.push(JsonValue::String(key.clone()));
                    } else {
                        updated.push(JsonValue::String(key.clone()));
                    }
                }
                let mut out = Map::new();
                out.insert("created".to_owned(), JsonValue::Array(created));
                out.insert("updated".to_owned(), JsonValue::Array(updated));
                out.insert("deleted".to_owned(), JsonValue::Array(deleted));
                Ok(serde_json::to_string(&JsonValue::Object(out))?)
            }
            other => Err(ShimError::unsupported(format!(
                "Unknown custom_props op: {other}"
            ))),
        }
    }

    fn idprop_ui_child(&self, h: Handle, key: &str) -> Result<BlendValue<'_>> {
        let root = self.read_prop_root(h)?
            .ok_or_else(|| ShimError::missing(format!("ID property '{key}' not found")))?;
        read_only_find_child(root, key)?
            .ok_or_else(|| ShimError::missing(format!("ID property '{key}' not found")))
    }

    pub fn idprop_ui_dict(&self, h: Handle, key: &str) -> Result<JsonValue> {
        use serde_json::json;
        let child = self.idprop_ui_child(h, key)?;
        let ty = prop_type(child)?;
        let scalar = if ty == IDP_ARRAY { child.int("subtype") as u8 } else { ty };
        let ui = child.follow("ui_data");
        let mut out = Map::new();
        let subtype = ui.map_or(0, |ui| ui.int("base.rna_subtype"));
        out.insert("subtype".into(), json!(UI_SUBTYPES.iter().find(|&&(_, n)| n == subtype)
            .map_or("NONE", |&(name, _)| name)));
        if let Some(description) = ui.and_then(|ui| ui_text(ui, "base.description")) {
            out.insert("description".into(), json!(description));
        }
        if ty == IDP_ID {
            let code = match ui.map_or(0, |ui| ui.int("id_type")) {
                0 => child.file().get(child.ptr("data.pointer"))
                    .and_then(|target| target.string("id.name").as_bytes().first_chunk::<2>().copied())
                    .unwrap_or(*b"OB"),
                raw => (raw as u16).to_le_bytes(),
            };
            let identifier = UI_ID_TYPES.iter().find(|(_, id)| *id == code)
                .map_or("OBJECT", |(name, _)| *name);
            out.insert("id_type".into(), json!(identifier));
            return Ok(JsonValue::Object(out));
        }
        let default = match scalar {
            IDP_FLOAT | IDP_DOUBLE => {
                let max = f32::MAX as f64;
                for (name, default) in [("min", -max), ("max", max), ("soft_min", -max), ("soft_max", max), ("step", 1.)] {
                    out.insert(name.into(), json!(ui.map_or(default, |ui| ui_number(ui, name))));
                }
                out.insert("precision".into(), json!(ui.map_or(3, |ui| ui.int("precision"))));
                json!(ui.map_or(0., |ui| ui_number(ui, "default_value")))
            }
            IDP_INT => {
                for (name, default) in [("min", i32::MIN), ("max", i32::MAX), ("soft_min", i32::MIN), ("soft_max", i32::MAX), ("step", 1)] {
                    out.insert(name.into(), json!(ui.map_or(i64::from(default), |ui| ui.int(name))));
                }
                if let Some(ui) = ui.filter(|ui| ui.int("enum_items_num") > 0) {
                    let items: Vec<_> = ui.array("enum_items").take(ui.int("enum_items_num") as usize)
                        .map(|item| if item.ptr("identifier") == 0 { JsonValue::Null } else {
                            json!([ui_text(item, "identifier").unwrap_or_default(), ui_text(item, "name").unwrap_or_default(),
                                ui_text(item, "description").unwrap_or_default(), item.int("icon"), item.int("value")])
                        }).collect();
                    out.insert("items".into(), json!(items));
                }
                json!(ui.map_or(0, |ui| ui.int("default_value")))
            }
            IDP_BOOLEAN => json!(ui.is_some_and(|ui| ui.int("default_value") != 0)),
            IDP_STRING => json!(ui.and_then(|ui| ui_text(ui, "default_value")).unwrap_or_default()),
            _ => return Err(ShimError::unsupported(format!("ID property '{key}' does not support UI data"))),
        };
        let default = if let Some(ui) = ui.filter(|_| ty == IDP_ARRAY)
            && let Some(bytes) = ui.data("default_array")
        {
            let n = ui.int("default_array_len").max(0) as usize;
            let endian = ui.header().endian;
            JsonValue::Array(match scalar {
                IDP_FLOAT | IDP_DOUBLE => bytes.as_chunks::<8>().0.iter().take(n)
                    .map(|b| json!(f64::from_bits(endian.u64(*b)))).collect(),
                IDP_INT => bytes.as_chunks::<4>().0.iter().take(n)
                    .map(|b| json!(endian.u32(*b) as i32)).collect(),
                IDP_BOOLEAN => bytes.iter().take(n).map(|b| json!(*b != 0)).collect(),
                _ => unreachable!("non-numeric UI array"),
            })
        } else { default };
        out.insert("default".into(), default);
        Ok(JsonValue::Object(out))
    }

    pub fn idprop_ui_clear(&mut self, h: Handle, key: &str) -> Result<()> {
        self.writable(h)?;
        let child = self.idprop_ui_child(h, key)?;
        let ui = child.ptr("ui_data");
        if ui == 0 { return Ok(()); }
        let owner = h.owner();
        let child = Key::data(owner, child.old());
        self.edit(|e| {
            e.ptr(child, "ui_data", 0)?;
            free_ui_data(e, e.file.header(), owner, ui)
        })
    }

    /// Update UI metadata (`IDPropertyUIData*`) on an existing custom property `key` of `h`
    /// (`ob.id_properties_ui(key).update({...})`).
    pub fn idprop_ui_update(
        &mut self,
        h: Handle,
        key: &str,
        updates: &Map<String, JsonValue>,
    ) -> Result<()> {
        let root = self.read_prop_root(h)?.ok_or_else(|| ShimError::missing("no ID properties"))?;
        self.idprop_ui_update_root(h, root.old(), key, updates)
    }

    pub(super) fn idprop_group_ui_update(
        &mut self, h: Handle, group: &str, key: &str, updates: &Map<String, JsonValue>,
    ) -> Result<()> {
        let root = self.read_prop_root(h)?.ok_or_else(|| ShimError::missing("no ID properties"))?;
        let group = read_only_find_child(root, group)?.ok_or_else(|| ShimError::missing("no ID property group"))?;
        if prop_type(group)? != IDP_GROUP { return Err(ShimError::value("expected an ID property group")); }
        self.idprop_ui_update_root(h, group.old(), key, updates)
    }

    pub(super) fn idprop_group_ui_enum(
        &mut self, h: Handle, group: &str, key: &str, items: &[(String, String)],
    ) -> Result<()> {
        if items.is_empty() { return Ok(()); }
        let root = self.read_prop_root(h)?.ok_or_else(|| ShimError::missing("no ID properties"))?;
        let group = read_only_find_child(root, group)?.ok_or_else(|| ShimError::missing("no ID property group"))?;
        let child = read_only_find_child(group, key)?.ok_or_else(|| ShimError::missing("no ID property"))?;
        let ui = child.follow("ui_data").filter(|ui| ui.ty() == "IDPropertyUIDataInt")
            .ok_or_else(|| ShimError::invalid("enum items require integer ID property UI data"))?;
        let ui = Key::data(h.owner(), ui.old());
        let values = items.iter().enumerate().map(|(index, (identifier, name))| {
            Some(UiEnumItem { identifier, name, description: "", icon: 0, value: index as i32 })
        }).collect::<Vec<_>>();
        self.edit(|e| write_ui_enum_items(e, ui, &values, false))
    }

    fn idprop_ui_update_root(
        &mut self, h: Handle, root_old: u64, key: &str, updates: &Map<String, JsonValue>,
    ) -> Result<()> {
        self.writable(h)?;
        validate_key(key)?;
        let root = self.value(self.handle(Key::data(h.owner(), root_old))?)?;
        let child_val = read_only_find_child(root, key)?
            .ok_or_else(|| ShimError::missing(format!("ID property '{key}' not found")))?;
        let ty = prop_type(child_val)?;
        let is_id = ty == IDP_ID;
        let subtype = child_val.int("subtype") as u8;
        let is_int = ty == IDP_INT || (ty == IDP_ARRAY && subtype == IDP_INT);
        for k in updates.keys() {
            let allowed = if is_id {
                matches!(k.as_str(), "id_type" | "description" | "subtype")
            } else {
                matches!(
                k.as_str(),
                "min"
                    | "max"
                    | "soft_min"
                    | "soft_max"
                    | "step"
                    | "precision"
                    | "default"
                    | "description"
                    | "subtype"
                ) || (is_int && k == "items")
            };
            if !allowed {
                return Err(ShimError::invalid(format!(
                    "id_properties_ui.update: unknown keyword '{k}'"
                )));
            }
        }
        let id_type = updates.get("id_type").filter(|v| !v.is_null()).map(|v| {
            UI_ID_TYPES.iter().find(|(name, _)| v.as_str() == Some(*name))
                .map(|(_, code)| i64::from(u16::from_le_bytes(*code)))
                .ok_or_else(|| ShimError::value("unknown ID property UI datablock type"))
        }).transpose()?;
        let rna_subtype = updates.get("subtype").filter(|v| !v.is_null()).map(|v| {
            UI_SUBTYPES.iter().find(|&&(name, _)| v.as_str() == Some(name)).map(|&(_, code)| code)
                .ok_or_else(|| ShimError::value("unknown ID property UI subtype"))
        }).transpose()?;
        let is_float =
            ty == IDP_FLOAT || ty == IDP_DOUBLE || (ty == IDP_ARRAY && matches!(subtype, IDP_FLOAT | IDP_DOUBLE));
        let enum_items = updates.get("items").filter(|value| !value.is_null()).map(parse_ui_enum_items).transpose()?;
        let is_bool = ty == IDP_BOOLEAN || (ty == IDP_ARRAY && subtype == IDP_BOOLEAN);
        let is_str = ty == IDP_STRING;
        let ui_struct = if is_float {
            "IDPropertyUIDataFloat"
        } else if is_int {
            "IDPropertyUIDataInt"
        } else if is_bool {
            "IDPropertyUIDataBool"
        } else if is_str {
            "IDPropertyUIDataString"
        } else if is_id {
            "IDPropertyUIDataID"
        } else {
            return Err(ShimError::unsupported(format!(
                "ID property '{key}' does not support UI data"
            )));
        };
        let as_f64 = |name: &str| -> Result<Option<f64>> {
            let Some(v) = updates.get(name) else {
                return Ok(None);
            };
            v.as_f64()
                .filter(|n| n.is_finite())
                .map(Some)
                .ok_or_else(|| ShimError::value(format!("'{name}' expects a finite number")))
        };
        let as_i32 = |name: &str| -> Result<Option<i32>> {
            let Some(v) = updates.get(name) else {
                return Ok(None);
            };
            v.as_i64()
                .and_then(|n| i32::try_from(n).ok())
                .map(Some)
                .ok_or_else(|| ShimError::value(format!("'{name}' expects an integer")))
        };
        let description = match updates.get("description").filter(|value| !value.is_null()) {
            None => None,
            Some(JsonValue::String(s)) if !s.contains('\0') => Some(s.clone()),
            Some(_) => return Err(ShimError::value("'description' expects a string")),
        };
        let f_min = if is_float { as_f64("min")? } else { None };
        let f_max = if is_float { as_f64("max")? } else { None };
        let f_smin = if is_float { as_f64("soft_min")? } else { None };
        let f_smax = if is_float { as_f64("soft_max")? } else { None };
        let f_step = if is_float { as_f64("step")? } else { None };
        let f_prec = if is_float { as_i32("precision")? } else { None };
        let defaults = updates.get("default");
        let array = defaults.and_then(JsonValue::as_array);
        if array.is_some() && ty != IDP_ARRAY {
            return Err(ShimError::value("'default' expects a scalar"));
        }
        let f_def = if is_float && array.is_none() { as_f64("default")? } else { None };
        let i_min = if is_int { as_i32("min")? } else { None };
        let i_max = if is_int { as_i32("max")? } else { None };
        let i_smin = if is_int { as_i32("soft_min")? } else { None };
        let i_smax = if is_int { as_i32("soft_max")? } else { None };
        let i_step = if is_int { as_i32("step")? } else { None };
        let i_def = if is_int && array.is_none() { as_i32("default")? } else { None };
        let b_def = if is_bool && array.is_none() {
            defaults.map(|v| v.as_bool().ok_or_else(|| ShimError::value("'default' expects a boolean"))).transpose()?
        } else { None };
        let s_def = if is_str {
            defaults.map(|v| v.as_str().filter(|s| !s.contains('\0'))
                .ok_or_else(|| ShimError::new(super::BA_ERR_INVALID_ARG, super::RNA_TYPE, "'default' expects a string".into()))).transpose()?
        } else { None };

        let owner_old = h.owner();
        let key_owned = key.to_owned();
        self.edit(move |e| {
            let layout = Layout::load(e.file.dna())?;
            let header = e.file.header();
            let root_key = Key::data(owner_old, root_old);
            let child = find_child_edit(e, &layout, header, owner_old, root_key, &key_owned)?
                .ok_or_else(|| ShimError::missing(format!("ID property '{key_owned}' not found")))?;
            let existing_ui_old = e.value(child)?.ptr("ui_data");
            let (ui_key, fresh) = if existing_ui_old != 0
                && e.value(Key::data(owner_old, existing_ui_old))
                    .is_ok_and(|u| u.ty() == ui_struct)
            {
                (Key::data(owner_old, existing_ui_old), false)
            } else {
                if existing_ui_old != 0 {
                    free_ui_data(e, header, owner_old, existing_ui_old)?;
                }
                let ui = e.add(owner_old, ui_struct, 1)?;
                e.ptr(child, "ui_data", ui.old)?;
                (ui, true)
            };
            let write_f64_field = |e: &mut Edit<'_>, field: &str, val: f64| -> Result<()> {
                let (off, size) = field_span(e.file.dna(), ui_struct, field)?;
                match size {
                    8 => write_at(e, ui_key, off, &endian_f64(val, header.endian)),
                    4 => write_at(e, ui_key, off, &endian_f32(val as f32, header.endian)),
                    _ => Err(ShimError::unsupported("unexpected UI float width")),
                }
            };
            let bounds = |default_min: f64, default_max: f64, min: Option<f64>, max: Option<f64>,
                          soft_min: Option<f64>, soft_max: Option<f64>| -> Result<[f64; 4]> {
                let mut values = [default_min, default_max, default_min, default_max];
                if !fresh {
                    let ui = e.value(ui_key)?;
                    for (i, field) in ["min", "max", "soft_min", "soft_max"].into_iter().enumerate() {
                        values[i] = if is_float { ui_number(ui, field) } else { ui.int(field) as f64 };
                    }
                }
                let [mut lo, mut hi, mut soft_lo, mut soft_hi] = values;
                if let Some(v) = min { lo = v; soft_lo = soft_lo.max(lo); hi = hi.max(lo); }
                if let Some(v) = max { hi = v; soft_hi = soft_hi.min(hi); lo = lo.min(hi); }
                if let Some(v) = soft_min { soft_lo = v.max(lo); soft_hi = soft_hi.max(soft_lo); }
                if let Some(v) = soft_max { soft_hi = v.min(hi); soft_lo = soft_lo.min(soft_hi); }
                Ok([lo, hi, soft_lo, soft_hi])
            };
            let limits = if is_float && (fresh || [f_min, f_max, f_smin, f_smax].iter().any(Option::is_some)) {
                Some(bounds(-(f32::MAX as f64), f32::MAX as f64, f_min, f_max, f_smin, f_smax)?)
            } else if is_int && (fresh || [i_min, i_max, i_smin, i_smax].iter().any(Option::is_some)) {
                Some(bounds(i32::MIN as f64, i32::MAX as f64, i_min.map(f64::from),
                    i_max.map(f64::from), i_smin.map(f64::from), i_smax.map(f64::from))?)
            } else { None };
            if let Some(limits) = limits {
                for (field, value) in ["min", "max", "soft_min", "soft_max"].into_iter().zip(limits) {
                    if is_float { write_f64_field(e, field, value)?; } else { e.int(ui_key, field, value as i64)?; }
                }
            }
            if let Some(subtype) = rna_subtype { e.int(ui_key, "base.rna_subtype", subtype)?; }
            if let Some(id_type) = id_type { e.int(ui_key, "id_type", id_type)?; }
            if ty == IDP_ARRAY && defaults.is_some() {
                let old_array = if fresh { 0 } else { e.value(ui_key)?.ptr("default_array") };
                let mut bytes = Vec::new();
                if let Some(array) = array {
                    for v in array {
                        if is_float {
                            let n = v.as_f64().filter(|n| n.is_finite())
                                .ok_or_else(|| ShimError::value("'default' expects finite numbers"))?;
                            bytes.extend_from_slice(&endian_f64(n, header.endian));
                        } else if is_int {
                            let n = v.as_i64().and_then(|n| i32::try_from(n).ok())
                                .ok_or_else(|| ShimError::value("'default' expects integers"))?;
                            bytes.extend_from_slice(&endian_i32(n, header.endian));
                        } else if is_bool {
                            let n = v.as_bool().ok_or_else(|| ShimError::value("'default' expects booleans"))?;
                            bytes.push(u8::from(n));
                        }
                    }
                }
                let address = if bytes.is_empty() { 0 } else { e.raw(owner_old, &bytes)?.old };
                e.ptr(ui_key, "default_array", address)?;
                e.int(ui_key, "default_array_len", array.map_or(0, |a| a.len() as i64))?;
                if old_array != 0 { e.delete(Key::data(owner_old, old_array))?; }
            }
            if let Some(desc) = &description {
                let old_desc = if fresh {
                    0
                } else {
                    e.value(ui_key)?.ptr("base.description")
                };
                let new_desc = if desc.is_empty() {
                    0
                } else {
                    let mut bytes = Vec::with_capacity(desc.len() + 1);
                    bytes.extend_from_slice(desc.as_bytes());
                    bytes.push(0);
                    e.raw(owner_old, &bytes)?.old
                };
                e.ptr(ui_key, "base.description", new_desc)?;
                if old_desc != 0 {
                    delete_block_if_present(e, Key::data(owner_old, old_desc));
                }
            }
            if is_float {
                if let Some(v) = f_step.or(fresh.then_some(1.)) { e.floats(ui_key, "step", &[v as f32])?; }
                if let Some(v) = f_prec.or(fresh.then_some(3)) { e.int(ui_key, "precision", i64::from(v))?; }
                if let Some(v) = f_def { write_f64_field(e, "default_value", v)?; }
            } else if is_int {
                if let Some(v) = i_step.or(fresh.then_some(1)) { e.int(ui_key, "step", i64::from(v))?; }
                if let Some(v) = i_def { e.int(ui_key, "default_value", i64::from(v))?; }
                if let Some(items) = &enum_items { write_ui_enum_items(e, ui_key, items, fresh)?; }
            } else if let Some(v) = b_def {
                e.int(ui_key, "default_value", i64::from(v))?;
            } else if let Some(v) = s_def {
                let previous = if fresh { 0 } else { e.value(ui_key)?.ptr("default_value") };
                let mut bytes = v.as_bytes().to_vec();
                bytes.push(0);
                let value = e.raw(owner_old, &bytes)?;
                e.ptr(ui_key, "default_value", value.old)?;
                if previous != 0 { e.delete(Key::data(owner_old, previous))?; }
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn scalars_crud_and_key_order() {
        let mut engine = NativeEngine::new().unwrap();
        let h = engine.create(Kind::Object, "Cube").unwrap();
        assert!(engine.idprop_keys(h).unwrap().is_empty());
        assert!(engine.idprop_get(h, "missing").is_err());

        engine.idprop_set(h, "count", json!(42)).unwrap();
        engine.idprop_set(h, "ratio", json!(0.25)).unwrap();
        engine.idprop_set(h, "enabled", json!(true)).unwrap();
        engine.idprop_set(h, "label", json!("hello")).unwrap();

        assert_eq!(engine.idprop_get(h, "count").unwrap(), json!(42));
        assert_eq!(engine.idprop_get(h, "ratio").unwrap(), json!(0.25));
        assert_eq!(engine.idprop_get(h, "enabled").unwrap(), json!(true));
        assert_eq!(engine.idprop_get(h, "label").unwrap(), json!("hello"));
        assert_eq!(
            engine.idprop_keys(h).unwrap(),
            vec!["count", "ratio", "enabled", "label"]
        );

        // Updating keeps the property slot and order.
        engine.idprop_set(h, "count", json!(-7)).unwrap();
        engine.idprop_set(h, "label", json!("world")).unwrap();
        assert_eq!(engine.idprop_get(h, "count").unwrap(), json!(-7));
        assert_eq!(engine.idprop_get(h, "label").unwrap(), json!("world"));
        assert_eq!(
            engine.idprop_keys(h).unwrap(),
            vec!["count", "ratio", "enabled", "label"]
        );

        engine.idprop_remove(h, "enabled").unwrap();
        assert!(engine.idprop_get(h, "enabled").is_err());
        assert!(engine.idprop_remove(h, "enabled").is_err());
        assert_eq!(
            engine.idprop_keys(h).unwrap(),
            vec!["count", "ratio", "label"]
        );
        assert!(
            engine
                .idprop_set(h, &"x".repeat(MAX_IDPROP_NAME_BYTES), json!(1))
                .is_err()
        );
    }

    #[test]
    fn arrays_roundtrip_and_replace() {
        let mut engine = NativeEngine::new().unwrap();
        let h = engine.create(Kind::Object, "Cube").unwrap();

        engine.idprop_set(h, "ints", json!([1, -2, 3])).unwrap();
        engine.idprop_set(h, "floats", json!([0.5, 1.25])).unwrap();
        engine
            .idprop_set(h, "bools", json!([true, false, true]))
            .unwrap();
        engine.idprop_set(h, "empty", json!([])).unwrap();
        engine.idprop_set(h, "weights", json!([1, 2, 3])).unwrap();

        assert_eq!(engine.idprop_get(h, "ints").unwrap(), json!([1, -2, 3]));
        assert_eq!(engine.idprop_get(h, "floats").unwrap(), json!([0.5, 1.25]));
        assert_eq!(
            engine.idprop_get(h, "bools").unwrap(),
            json!([true, false, true])
        );
        assert_eq!(engine.idprop_get(h, "empty").unwrap(), json!([]));

        engine.idprop_set(h, "ints", json!([9, 8])).unwrap();
        assert_eq!(engine.idprop_get(h, "ints").unwrap(), json!([9, 8]));
        engine
            .idprop_set(h, "weights", json!([0.5, 1.5, 2.5]))
            .unwrap();
        assert_eq!(
            engine.idprop_get(h, "weights").unwrap(),
            json!([0.5, 1.5, 2.5])
        );

        engine.idprop_set(h, "ints", json!(["a"])).unwrap();
        assert_eq!(engine.idprop_get(h, "ints").unwrap(), json!(["a"]));
        assert!(engine.idprop_set(h, "ints", json!([1, "a"])).is_err());
        assert_eq!(engine.idprop_get(h, "ints").unwrap(), json!(["a"]));
    }

    #[test]
    fn nested_groups_create_replace_and_remove() {
        let mut engine = NativeEngine::new().unwrap();
        let h = engine.create(Kind::Object, "Cube").unwrap();

        engine
            .idprop_set(
                h,
                "rig",
                json!({
                    "speed": 2,
                    "color": [0.1, 0.2, 0.3],
                    "inner": {"ok": true, "name": "ctrl"}
                }),
            )
            .unwrap();
        assert_eq!(
            engine.idprop_get(h, "rig").unwrap(),
            json!({
                "speed": 2,
                "color": [0.1, 0.2, 0.3],
                "inner": {"ok": true, "name": "ctrl"}
            })
        );
        assert_eq!(engine.idprop_keys(h).unwrap(), vec!["rig"]);

        // Replace the group in place with a scalar and back again.
        engine.idprop_set(h, "rig", json!(3)).unwrap();
        assert_eq!(engine.idprop_get(h, "rig").unwrap(), json!(3));
        engine
            .idprop_set(h, "rig", json!({"only": "kept"}))
            .unwrap();
        assert_eq!(
            engine.idprop_get(h, "rig").unwrap(),
            json!({"only": "kept"})
        );

        engine.idprop_set(h, "other", json!(1)).unwrap();
        engine.idprop_remove(h, "rig").unwrap();
        assert!(engine.idprop_get(h, "rig").is_err());
        assert_eq!(engine.idprop_get(h, "other").unwrap(), json!(1));
        assert_eq!(engine.idprop_keys(h).unwrap(), vec!["other"]);
    }

    #[test]
    fn custom_props_adapter_inspect_and_apply() {
        let mut engine = NativeEngine::new().unwrap();
        let h = engine.create(Kind::Object, "Cube").unwrap();
        engine.idprop_set(h, "existing", json!(1)).unwrap();

        let applied = engine
            .custom_props_op_json(
                "apply",
                "Cube",
                &json!({
                    "existing": 2.5,
                    "fresh": "text",
                    "gone": null
                })
                .to_string(),
            )
            .unwrap();
        let applied: JsonValue = serde_json::from_str(&applied).unwrap();
        assert_eq!(applied["created"], json!(["fresh"]));
        assert_eq!(applied["updated"], json!(["existing"]));
        assert_eq!(applied["deleted"], json!([]));

        let inspected = engine
            .custom_props_op_json("inspect", "Cube", "{}")
            .unwrap();
        let inspected: JsonValue = serde_json::from_str(&inspected).unwrap();
        assert_eq!(inspected["existing"]["value"], json!(2.5));
        assert_eq!(inspected["existing"]["type"], json!("FLOAT"));
        assert_eq!(inspected["fresh"]["value"], json!("text"));
        assert_eq!(inspected["fresh"]["type"], json!("STRING"));

        let deleted = engine
            .custom_props_op_json("apply", "Cube", &json!({"fresh": null}).to_string())
            .unwrap();
        let deleted: JsonValue = serde_json::from_str(&deleted).unwrap();
        assert_eq!(deleted["deleted"], json!(["fresh"]));
        assert!(engine.idprop_get(h, "fresh").is_err());
    }

    #[test]
    fn embedded_ids_and_prop_roots_roundtrip() {
        let mut engine = NativeEngine::new().unwrap();
        let scene = engine.active_scene().unwrap();
        let master = engine.ptr(scene, "master_collection").unwrap().unwrap();
        engine.idprop_set(master, "tag", json!(1)).unwrap();
        assert_eq!(engine.idprop_get(master, "tag").unwrap(), json!(1));
        engine.idprop_set(master, "tag", json!(2)).unwrap();
        assert_eq!(engine.idprop_get(master, "tag").unwrap(), json!(2));

        let arm = engine.create(Kind::Armature, "Arm").unwrap();
        let bone = engine
            .create_bone(arm, "B", [0., 0., 0.], [0., 0., 1.], None)
            .unwrap();
        engine.idprop_set(bone, "ctrl", json!(1.5)).unwrap();
        assert_eq!(engine.idprop_get(bone, "ctrl").unwrap(), json!(1.5));
        engine.idprop_remove(bone, "ctrl").unwrap();
        assert!(engine.idprop_get(bone, "ctrl").is_err());

        let layer = engine.view_layer().unwrap();
        engine.idprop_set(layer, "tag", json!(true)).unwrap();
        assert_eq!(engine.idprop_get(layer, "tag").unwrap(), json!(true));
    }

    #[test]
    fn string_and_array_totallen_match_length() {
        let mut engine = NativeEngine::new().unwrap();
        let h = engine.create(Kind::Object, "Cube").unwrap();
        engine.idprop_set(h, "label", json!("hello")).unwrap();
        engine.idprop_set(h, "ints", json!([1, 2, 3])).unwrap();
        let value = engine.value(h).unwrap();
        let root = value.follow("id.properties").unwrap();
        let child = |name: &str| {
            root.list("data.group")
                .find(|child| child.string("name") == name)
                .unwrap()
        };
        let label = child("label");
        assert_eq!(label.int("len"), 6);
        assert_eq!(label.int("totallen"), 6);
        let ints = child("ints");
        assert_eq!(ints.int("len"), 3);
        assert_eq!(ints.int("totallen"), 3);
    }

    fn find_child_key(e: &Edit<'_>, owner: u64, root_old: u64, name: &str) -> (Key, Meta) {
        let layout = Layout::load(e.file.dna()).unwrap();
        let header = e.file.header();
        let root = Key::data(owner, root_old);
        let child = find_child_edit(e, &layout, header, owner, root, name)
            .unwrap()
            .unwrap();
        let meta = read_meta(e, &layout, header, child).unwrap();
        (child, meta)
    }

    #[test]
    fn compatible_update_preserves_ui_data_and_flag() {
        let mut engine = NativeEngine::new().unwrap();
        let h = engine.create(Kind::Object, "Cube").unwrap();
        let owner = h.owner();
        engine.idprop_set(h, "jaw", json!(0.1)).unwrap();
        let root_old = engine.value(h).unwrap().ptr("id.properties");
        let (ui_old, desc_old, arr_old) = engine
            .edit(|e| {
                let (child, _) = find_child_key(e, owner, root_old, "jaw");
                let ui = e.add(owner, "IDPropertyUIDataFloat", 1)?;
                let desc = e.raw(owner, b"Jaw\0")?;
                let default_array = e.raw(owner, &[0u8; 16])?;
                e.ptr(ui, "base.description", desc.old)?;
                e.ptr(ui, "default_array", default_array.old)?;
                e.int(ui, "default_array_len", 2)?;
                e.ptr(child, "ui_data", ui.old)?;
                e.int(child, "flag", 4096)?;
                Ok((ui.old, desc.old, default_array.old))
            })
            .unwrap();
        let blocks = engine.document().blocks().len();
        engine.idprop_set(h, "jaw", json!(0.5)).unwrap();
        assert_eq!(engine.idprop_get(h, "jaw").unwrap(), json!(0.5));
        assert_eq!(engine.document().blocks().len(), blocks);
        {
            let value = engine.value(h).unwrap();
            let root = value.follow("id.properties").unwrap();
            let jaw = root
                .list("data.group")
                .find(|child| child.string("name") == "jaw")
                .unwrap();
            assert_eq!(jaw.int("flag"), 4096);
            assert_eq!(jaw.ptr("ui_data"), ui_old);
            let ui = value.get(ui_old).unwrap();
            assert_eq!(ui.ptr("base.description"), desc_old);
            assert_eq!(ui.ptr("default_array"), arr_old);
        }
        // An incompatible update frees the old UI metadata tree.
        engine.idprop_set(h, "jaw", json!("text")).unwrap();
        let file = engine.document();
        assert!(file.block(ui_old).is_none());
        assert!(file.block(desc_old).is_none());
        assert!(file.block(arr_old).is_none());
    }

    #[test]
    fn idparray_reads_and_frees_element_children() {
        let mut engine = NativeEngine::new().unwrap();
        let h = engine.create(Kind::Object, "Cube").unwrap();
        let owner = h.owner();
        engine.idprop_set(h, "items", json!([1, 2])).unwrap();
        let root_old = engine.value(h).unwrap().ptr("id.properties");
        let (arr_old, child_old) = engine
            .edit(|e| {
                let (items, _) = find_child_key(e, owner, root_old, "items");
                let header = e.file.header();
                let layout = Layout::load(e.file.dna()).unwrap();
                let sdna = e.file.dna().find("IDProperty").unwrap();
                let elem = e.file.dna().structure(sdna).unwrap().size;
                let arr = e.add(owner, "IDProperty", 2)?;
                let inner = e.add(owner, "IDProperty", 1)?;
                e.string(inner, "name", "inner")?;
                e.int(inner, "type", i64::from(IDP_INT))?;
                e.int(inner, "data.val", 42)?;
                let payload = e.bytes_mut(arr)?;
                let write_i32 = |dst: &mut [u8], off: usize, value: i32| {
                    dst[off..off + 4].copy_from_slice(&endian_i32(value, header.endian));
                };
                let write_ptr = |dst: &mut [u8], off: usize, value: u64| match header.pointer_size {
                    8 => dst[off..off + 8].copy_from_slice(&match header.endian {
                        Endian::Little => value.to_le_bytes(),
                        Endian::Big => value.to_be_bytes(),
                    }),
                    4 => dst[off..off + 4].copy_from_slice(&match header.endian {
                        Endian::Little => (value as u32).to_le_bytes(),
                        Endian::Big => (value as u32).to_be_bytes(),
                    }),
                    _ => unreachable!(),
                };
                write_i32(payload, layout.type_off, i64::from(IDP_GROUP) as i32);
                write_i32(payload, layout.len_off, 1);
                payload[layout.name_off] = b'g';
                write_ptr(payload, layout.group_first_off, inner.old);
                let second = elem;
                write_i32(payload, second + layout.type_off, i64::from(IDP_INT) as i32);
                payload[second + layout.name_off] = b'i';
                write_i32(payload, second + layout.val_off, 7);
                e.ptr(items, "data.pointer", arr.old)?;
                e.int(items, "type", i64::from(IDP_IDPARRAY))?;
                e.int(items, "len", 2)?;
                e.int(items, "totallen", 2)?;
                Ok((arr.old, inner.old))
            })
            .unwrap();
        assert_eq!(
            engine.idprop_get(h, "items").unwrap(),
            json!([{"inner": 42}, 7])
        );
        engine.idprop_remove(h, "items").unwrap();
        let file = engine.document();
        assert!(file.block(arr_old).is_none());
        assert!(file.block(child_old).is_none());
    }
}
