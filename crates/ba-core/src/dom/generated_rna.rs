//! Plain, non-custom RNA declarations. Native DOM handlers take precedence.

use super::{Edit, Handle, NativeEngine, Result, ShimError, edit::Key, nested::geometry};
use ba_blend::{Endian, Value as Record};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{borrow::Cow, collections::BTreeMap, ops::Range, sync::OnceLock};

#[derive(Deserialize)]
struct Property {
    f: String,
    k: char,
    #[serde(default)]
    r: u8,
    #[serde(default)]
    n: usize,
    #[serde(default)]
    b: u8,
    #[serde(default)]
    v: u8,
    #[serde(default)]
    a: u8,
    #[serde(default)]
    q: u8,
    #[serde(default)]
    c: u8,
    #[serde(default)]
    x: u8,
    #[serde(default)]
    m: Option<i64>,
    #[serde(default)]
    l: f64,
    #[serde(default)]
    h: f64,
    #[serde(default)]
    e: Vec<(String, i64)>,
    #[serde(default)]
    t: String,
    #[serde(default)]
    u: Option<String>,
    #[serde(default)]
    g: Vec<i64>,
    #[serde(default)]
    silent: bool,
    #[serde(default)]
    owner: String,
    #[serde(default)]
    start: usize,
    #[serde(default)]
    partial: bool,
    #[serde(default)]
    length_field: String,
    #[serde(default)]
    allocated: bool,
    #[serde(default)]
    decode: BTreeMap<String, String>,
    #[serde(default)]
    encode: BTreeMap<String, String>,
    #[serde(default)]
    accepted_strings: Option<Vec<String>>,
    #[serde(default)]
    exclusive: bool,
    #[serde(default)]
    reselect: bool,
    #[serde(default)]
    effects: Vec<Effect>,
    #[serde(default)]
    guard: Option<(String, i64)>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Effect {
    TextSource(String),
    ClearId,
    ClearBits(String, i64),
    FreeString(String),
    ClearString(String),
}

#[derive(Deserialize)]
enum Resource {
    Scene,
    VectorFont,
}

type Properties = BTreeMap<String, Property>;

#[derive(Deserialize)]
struct NodeSchema(
    geometry::Fields,
    Option<geometry::RecordData>,
    BTreeMap<String, Property>,
    [Vec<geometry::SocketDecl>; 2],
    i64,
    Option<Resource>,
);

struct Row<T> {
    name: &'static str,
    span: Range<usize>,
    value: OnceLock<T>,
}

impl<T> Row<T> {
    const fn new(name: &'static str, start: usize, end: usize) -> Self {
        Self { name, span: start..end, value: OnceLock::new() }
    }
}

include!(concat!(env!("OUT_DIR"), "/generated_rna_index.rs"));

fn row<T: Deserialize<'static>>(
    table: &'static [Row<T>],
    source: &'static str,
    name: &str,
) -> Option<&'static T> {
    let row = &table[table.binary_search_by(|row| row.name.cmp(name)).ok()?];
    Some(row.value.get_or_init(|| {
        serde_json::from_str(&source[row.span.clone()]).expect("generated Blender RNA row")
    }))
}

fn properties(ty: &str) -> Option<&'static Properties> {
    row(&TABLE, include_str!("nested/rna53.json"), ty)
}

fn stock_node(tree: &str, idname: &str) -> Option<&'static NodeSchema> {
    let nodes = NODES[NODES.binary_search_by(|(name, _)| name.cmp(&tree)).ok()?].1;
    row(nodes, include_str!("nested/node_rna53.json"), idname)
}

pub(super) fn stock_socket_type(tree: &str, idname: &str) -> bool {
    stock_node(tree, "NodeReroute")
        .and_then(|schema| schema.2.get("socket_idname"))
        .and_then(|property| property.accepted_strings.as_ref())
        .is_some_and(|types| types.iter().any(|ty| ty == idname))
}

pub(super) fn stock_node_sockets(
    tree: &str,
    idname: &str,
) -> Option<&'static [Vec<geometry::SocketDecl>; 2]> {
    let idname = match idname {
        "ShaderNodeBsdfGlossy" => "ShaderNodeBsdfAnisotropic",
        _ => idname,
    };
    Some(&stock_node(tree, idname)?.3)
}

pub(super) fn init_node(
    e: &mut Edit<'_>,
    key: Key,
    tree: &str,
    idname: &str,
    flags: i64,
) -> Result<bool> {
    let Some(schema) = stock_node(tree, idname) else {
        return Ok(false);
    };
    geometry::write_fields(e, key, 0, "bNode", &schema.0)?;
    let flag = if idname == "NodeGroupOutput" {
        (schema.4 & !64) | (flags & 64)
    } else {
        schema.4
    };
    e.int(key, "flag", flag)?;
    if let Some(storage) = &schema.1
        && e.file.dna().find(&storage.0).is_some()
    {
        let st = geometry::write_records(e, key.owner, storage)?;
        if storage.0 == "NodeCryptomatte" {
            e.floats(st, "runtime.add", &[1.; 3])?;
            e.floats(st, "runtime.remove", &[1.; 3])?;
        }
        e.ptr(key, "storage", st.old())?;
    }
    Ok(true)
}

pub(super) fn init_node_resource(
    e: &mut Edit<'_>,
    key: Key,
    tree: &str,
    idname: &str,
) -> Result<()> {
    let Some(resource) = (if idname == "CompositorNodeSwitchView" { Some(&Resource::Scene) }
        else { stock_node(tree, idname).and_then(|schema| schema.5.as_ref()) })
    else {
        return Ok(());
    };
    let address = match resource {
        Resource::Scene => {
            let Some(scene) = super::scene(e.file) else {
                return Ok(());
            };
            e.int(Key::id(scene.old()), "id.us", scene.int("id.us") + 1)?;
            scene.old()
        }
        Resource::VectorFont => geometry::builtin_font(e)?.old(),
    };
    e.ptr(key, "id", address)
}

struct Binding<'a> {
    spec: &'static Property,
    path: Cow<'static, str>,
    field: Record<'a>,
    width: usize,
    len: usize,
    owned: Option<u64>,
}

fn node_schema(record: Record<'_>, owner: u64) -> Option<&'static NodeSchema> {
    let owner = record.file().get(owner)?;
    let tree = if owner.ty() == "bNodeTree" {
        owner
    } else {
        owner.follow("nodetree").or_else(|| owner.follow("compositing_node_group"))?
    };
    stock_node(tree.string("idname"), record.string("idname"))
}

fn lookup<'a>(mut owner: Record<'a>, owner_id: u64, path: &str, write: bool) -> Option<Binding<'a>> {
    let mut storage = String::new();
    let mut table_type = owner.ty();
    let mut owned = None;
    let mut segments = path.split('.').peekable();
    while let Some(name) = segments.next() {
        let node_spec = (table_type == "bNode")
            .then(|| node_schema(owner, owner_id)?.2.get(name))
            .flatten();
        let subtype = match (table_type, name) {
            ("Tex", "use_flip_axis") => match owner.int("type") {
                5 => properties("Tex/5")?.get(name),
                8 => properties("Tex/8")?.get(name),
                _ => None,
            },
            _ => None,
        };
        let (spec, parent, id_prefix) = match node_spec
            .or(subtype)
            .or_else(|| properties(table_type).and_then(|ty| ty.get(name)))
            .or_else(|| {
                ((table_type.starts_with("Space") || table_type == "View3D")
                    && owner.field("spacetype").is_some())
                    .then(|| properties("SpaceLink")?.get(name)).flatten()
            })
        {
            Some(spec) if spec.owner == "storage" => {
                let parent = owner.follow("storage")?;
                owned = Some(parent.old());
                (spec, parent, "")
            }
            Some(spec) => (spec, owner, ""),
            None if table_type == "bConstraint" => {
                let parent = owner.follow("data")?;
                let spec = properties(parent.ty())?.get(name)?;
                owned = Some(parent.old());
                (spec, parent, "")
            }
            None if table_type == owner.ty() => {
                if let Some(base) = owner.field("modifier").filter(|v| v.ty() == "ModifierData")
                    && let Some(spec) = properties("ModifierData")?.get(name)
                {
                    (spec, base, "modifier.")
                } else {
                    (properties("ID")?.get(name)?, owner.field("id")?, "id.")
                }
            }
            None => return None,
        };
        if spec.k == 'n' && spec.f.is_empty() {
            if segments.peek().is_none() {
                return Some(Binding {
                    spec,
                    path: Cow::Borrowed(""),
                    field: owner,
                    width: 0,
                    len: 0,
                    owned,
                });
            }
            table_type = spec.t.as_str();
            continue;
        }
        if !spec.g.is_empty() && !spec.g.contains(&parent.int("type")) {
            return None;
        }
        let field = parent.field(&spec.f)?;
        let (head, leaf) = spec.f.rsplit_once('.').unwrap_or(("", &spec.f));
        let dna = owner.file().dna();
        let def = dna.field(dna.find(parent.field(head)?.ty())?, leaf)?;
        let len = if spec.length_field.is_empty() {
            spec.n
        } else {
            usize::try_from(parent.int(&spec.length_field))
                .ok()
                .filter(|n| *n > 0)?
        };
        let count = if spec.b != 0 { 1 } else { len.max(1) };
        let arity_matches = if spec.partial {
            spec.start + count <= def.count
        } else {
            count == def.count
        };
        let compatible = match spec.k {
            'n' | 'p' => {
                def.count == 1
                    && (field.ty() == spec.t
                        || (node_spec.is_some() && matches!(field.ty(), "ID" | "void")))
                    && def.pointer == (spec.k == 'p')
            }
            's' => field.ty() == "char" && (!def.pointer || spec.r != 0 || spec.allocated),
            'f' => field.ty() == "float" && !def.pointer && arity_matches,
            'i' | 'b' | 'e' => {
                !def.pointer
                    && matches!(
                        field.ty(),
                        "bool"
                            | "char"
                            | "uchar"
                            | "short"
                            | "ushort"
                            | "int"
                            | "uint"
                            | "int8_t"
                            | "uint8_t"
                            | "int16_t"
                            | "uint16_t"
                            | "int32_t"
                            | "uint32_t"
                            | "int64_t"
                            | "uint64_t"
                            | "long"
                            | "ulong"
                    )
                    && arity_matches
                    && matches!(def.size / def.count, 1 | 2 | 4 | 8)
            }
            _ => false,
        };
        if !compatible {
            return None;
        }
        if segments.peek().is_none() {
            let path = if !write || (storage.is_empty() && id_prefix.is_empty()) {
                Cow::Borrowed(spec.f.as_str())
            } else {
                storage.push_str(id_prefix);
                storage.push_str(&spec.f);
                Cow::Owned(storage)
            };
            return Some(Binding {
                spec,
                path,
                field,
                width: def.size / def.count,
                len,
                owned,
            });
        }
        if spec.k != 'n' {
            return None;
        }
        if write {
            storage.push_str(id_prefix);
            storage.push_str(&spec.f);
            storage.push('.');
        }
        owner = field;
        table_type = owner.ty();
    }
    None
}

impl Binding<'_> {
    fn boolean(&self, i: usize) -> bool {
        let raw = self
            .field
            .at(if self.spec.b != 0 {
                0
            } else {
                self.spec.start + i
            })
            .map_or(0, |v| v.int(""));
        let yes = match self.spec.m {
            Some(mask) if self.spec.b != 0 => raw & (mask << i) != 0,
            Some(mask) => raw & mask != 0,
            None => raw != 0,
        };
        yes != (self.spec.v != 0)
    }

    fn value(&self) -> Result<Value> {
        let s = self.spec;
        let component = |i| match s.k {
            'b' => json!(self.boolean(i)),
            'f' => json!(self.field.at(s.start + i).map_or(0., |v| v.float(""))),
            _ => json!(self.field.at(s.start + i).map_or(0, |v| v.int(""))),
        };
        Ok(match s.k {
            'b' | 'i' | 'f' if self.len > 0 => Value::Array((0..self.len).map(component).collect()),
            'b' | 'i' | 'f' => component(0),
            's' => {
                let text = self.field.string("");
                if s.decode.is_empty() {
                    json!(text)
                } else {
                    json!(
                        s.decode.get(text).ok_or_else(|| ShimError::value(
                            "unrecognized stored RNA enum string"
                        ))?
                    )
                }
            }
            'e' => {
                let raw = self.field.int("") & s.m.unwrap_or(-1);
                if s.a != 0 {
                    Value::Array(
                        s.e.iter()
                            .filter(|(_, bit)| *bit != 0 && raw & bit == *bit)
                            .map(|(name, _)| json!(name))
                            .collect(),
                    )
                } else if let Some((name, _)) = s.e.iter().find(|(_, code)| *code == raw) {
                    json!(name)
                } else {
                    // Blender reads a stored value outside the item list as "".
                    json!("")
                }
            }
            _ => return Err(ShimError::missing("not a scalar RNA property")),
        })
    }

    fn scalar_bits(&self, i: usize, value: &Value) -> Result<u64> {
        let s = self.spec;
        Ok(match s.k {
            'b' => {
                let yes = value
                    .as_bool()
                    .ok_or_else(|| ShimError::value("expected boolean"))?
                    != (s.v != 0);
                if let Some(mask) = s.m {
                    let raw = self.field.at(s.start + i).map_or(0, |v| v.int(""));
                    (if yes { raw | mask } else { raw & !mask }) as u64
                } else {
                    u64::from(yes)
                }
            }
            'i' => {
                let value = value
                    .as_i64()
                    .ok_or_else(|| ShimError::value("expected integer"))?;
                value.clamp(s.l as i64, s.h as i64) as u64
            }
            'f' => {
                let value = value
                    .as_f64()
                    .filter(|v| v.is_finite())
                    .ok_or_else(|| ShimError::value("expected finite number"))?;
                u64::from((value.clamp(s.l, s.h) as f32).to_bits())
            }
            'e' => {
                let choice = |value: &Value| {
                    let name = value
                        .as_str()
                        .ok_or_else(|| ShimError::value("expected enum identifier"))?;
                    s.e.iter()
                        .find(|(id, _)| id == name)
                        .map(|(_, n)| *n)
                        .ok_or_else(|| {
                            ShimError::value(format!("unknown enum identifier {name:?}"))
                        })
                };
                let value = if s.a != 0 {
                    value
                        .as_array()
                        .ok_or_else(|| ShimError::value("expected enum flags"))?
                        .iter()
                        .try_fold(0, |bits, v| choice(v).map(|n| bits | n))?
                } else {
                    choice(value)?
                };
                let raw = s.m.map_or(0, |mask| self.field.int("") & !mask);
                (raw | value) as u64
            }
            _ => return Err(ShimError::read_only("not a writable scalar RNA property")),
        })
    }
}

pub(super) fn enum_identifier(record: Record<'_>, owner: u64, path: &str) -> Option<&'static str> {
    let b = lookup(record, owner, path, false)?;
    if b.spec.k != 'e' || b.spec.a != 0 {
        return None;
    }
    let raw = b.field.int("") & b.spec.m.unwrap_or(-1);
    b.spec.e.iter().find(|(_, value)| *value == raw).map(|(id, _)| id.as_str())
}

pub(super) fn get(record: Record<'_>, owner: u64, path: &str) -> Option<Result<Value>> {
    lookup(record, owner, path, false)
        .filter(|b| !matches!(b.spec.k, 'p' | 'n'))
        .map(|b| b.value())
}

/// Resolve the latest inline field of an editable item, whose array can move or be replaced.
pub(super) fn write_inline(
    edit: &mut Edit<'_>,
    key: Key,
    row_ty: &str,
    index: usize,
    prefix: &str,
    record: Record<'_>,
    path: &str,
    value: &Value,
) -> Result<()> {
    let b = lookup(record, key.owner, path, true).ok_or_else(|| ShimError::missing(path))?;
    if b.spec.r != 0 || matches!(b.spec.k, 'n' | 'p') || b.spec.allocated {
        return Err(ShimError::read_only(path));
    }
    let path = if prefix.is_empty() {
        Cow::Borrowed(b.path.as_ref())
    } else {
        Cow::Owned(format!("{prefix}.{}", b.path))
    };
    let (offset, width, stride) = geometry::field_layout(edit, row_ty, &path)?;
    let endian = edit.file.header().endian;
    let offset = index * stride + offset;
    let dest = &mut edit.bytes_mut(key)?[offset..offset + width];
    if b.spec.k == 's' {
        let text = value
            .as_str()
            .filter(|s| !s.contains('\0'))
            .ok_or_else(|| ShimError::value("expected text"))?;
        let end = text.floor_char_boundary(text.len().min(dest.len().saturating_sub(1)));
        dest.fill(0);
        dest[..end].copy_from_slice(&text.as_bytes()[..end]);
    } else if b.spec.b != 0 {
        let enable = value
            .as_bool()
            .ok_or_else(|| ShimError::value("expected boolean"))?;
        let mask = b.spec.m.unwrap_or(1) as u64;
        let before = b.field.int("") as u64;
        store(
            dest,
            if enable != (b.spec.v != 0) {
                before | mask
            } else {
                before & !mask
            },
            endian,
        );
    } else {
        let items = if b.len == 0 {
            std::slice::from_ref(value)
        } else {
            value
                .as_array()
                .filter(|a| a.len() == b.len)
                .ok_or_else(|| ShimError::value("invalid vector"))?
        };
        for (i, value) in items.iter().enumerate() {
            let start = (b.spec.start + i) * b.width;
            store(
                &mut dest[start..start + b.width],
                b.scalar_bits(i, value)?,
                endian,
            );
        }
    }
    Ok(())
}

/// The value limits `rna_Itasc_update` enforces.
fn clamp_itasc(e: &mut super::Edit<'_>, key: Key) -> Result<()> {
    let itasc = e.value(key)?;
    let precision = itasc.float("precision").max(0.0001);
    let min_step = itasc.float("minstep").max(0.001);
    let max_step = itasc.float("maxstep").max(min_step);
    let feedback = itasc.float("feedback").clamp(0.01, 100.0);
    let max_velocity = itasc.float("maxvel").clamp(0.01, 100.0);
    for (field, value) in [
        ("precision", precision),
        ("minstep", min_step),
        ("maxstep", max_step),
        ("feedback", feedback),
        ("maxvel", max_velocity),
    ] {
        e.floats(key, field, &[value])?;
    }
    Ok(())
}

pub(super) fn pointer(record: Record<'_>, owner: u64, path: &str) -> Option<u64> {
    lookup(record, owner, path, false)
        .filter(|b| b.spec.k == 'p')
        .map(|b| {
            if b.spec
                .guard
                .as_ref()
                .is_some_and(|(field, value)| record.int(field) != *value)
            {
                return 0;
            }
            let address = b.field.ptr("");
            if record.ty() == "bNode"
                && address != 0
                && b.spec.t != "ID"
                && record.get(address).is_none_or(|v| v.ty() != b.spec.t)
            {
                return 0;
            }
            address
        })
}

fn clear_node_id(e: &mut Edit<'_>, key: Key, record: Record<'_>) -> Result<()> {
    if let Some(id) = record.follow("id") {
        let floor = i64::from(id.int("id.flag") & (1 << 9) != 0);
        e.int(Key::id(id.old()), "id.us", (id.int("id.us") - 1).max(floor))?;
        e.ptr(key, "id", 0)?;
    }
    Ok(())
}

pub(super) fn store(dst: &mut [u8], bits: u64, endian: Endian) {
    match endian {
        Endian::Little => dst.copy_from_slice(&bits.to_le_bytes()[..dst.len()]),
        Endian::Big => dst.copy_from_slice(&bits.to_be_bytes()[8 - dst.len()..]),
    }
}

fn spreadsheet_geometry(record: Record<'_>) -> Result<Record<'_>> {
    if record.ty()!="SpaceSpreadsheet"{return Err(ShimError::value("expected a Spreadsheet editor"));}
    record.field("geometry_id").ok_or_else(||ShimError::missing("Spreadsheet table schema"))
}

fn spreadsheet_table<'a>(file: &ba_blend::Blend<'_>,space: Record<'a>,geometry: Record<'a>,object: u64) -> Option<Record<'a>> {
    super::animation::value_addr_array(file,space,"tables","num_tables").into_iter().filter_map(|addr|space.local_get(addr)).find(|row| {
        let Some(id)=row.follow("id") else{return false;};
        if id.ty()!="SpreadsheetTableIDGeometry"||["base.type","geometry_component_type","attribute_domain","object_eval_state","layer_index"]
            .iter().any(|field|id.int(field)!=geometry.int(field)){return false;}
        let mut stored=id.list("viewer_path.path");
        if geometry.int("object_eval_state")!=2 {
            return stored.next().is_some_and(|elem|elem.ty()=="IDViewerPathElem"&&elem.ptr("id")==object)&&stored.next().is_none();
        }
        let mut active=geometry.list("viewer_path.path");
        loop {
            match (stored.next(),active.next()) {
                (None,None)=>break,
                (Some(a),Some(b)) if spreadsheet_path_elem_eq(a,b)=>{}
                _=>return false,
            }
        }
        id.array("instance_ids").map(|v|v.int("reference_index")).eq(geometry.array("instance_ids").map(|v|v.int("reference_index")))
            &&SPREADSHEET_BUNDLE_FIELDS.iter().all(|field| {
                id.array(field).map(|r|r.string("identifier")).eq(geometry.array(field).map(|r|r.string("identifier")))
            })
    })
}

fn spreadsheet_path_elem_eq(a: Record<'_>,b: Record<'_>) -> bool {
    a.ty()==b.ty()&&match a.ty(){
        "IDViewerPathElem"=>a.ptr("id")==b.ptr("id"),
        "ModifierViewerPathElem"=>a.int("modifier_uid")==b.int("modifier_uid"),
        "GroupNodeViewerPathElem"|"ViewerNodeViewerPathElem"=>a.int("node_id")==b.int("node_id"),
        "SimulationZoneViewerPathElem"=>a.int("sim_output_node_id")==b.int("sim_output_node_id"),
        "RepeatZoneViewerPathElem"=>a.int("repeat_output_node_id")==b.int("repeat_output_node_id"),
        "ForeachGeometryElementZoneViewerPathElem"=>a.int("zone_output_node_id")==b.int("zone_output_node_id"),
        "EvaluateClosureNodeViewerPathElem"=>a.int("evaluate_node_id")==b.int("evaluate_node_id")
            &&a.int("source_output_node_id")==b.int("source_output_node_id")&&a.ptr("source_node_tree")==b.ptr("source_node_tree"),
        _=>false,
    }
}

const SPREADSHEET_BUNDLE_FIELDS: &[&str;2]=&["viewer_item_bundle_path.bundle_path","geometry_bundle_path.bundle_path"];

struct SpreadsheetGeometry {
    bytes: Vec<u8>,
    object: u64,
    viewer: Option<SpreadsheetViewerIdentity>,
}

struct SpreadsheetViewerIdentity {
    path: Vec<(String,Vec<u8>,Option<String>)>,
    instances: Vec<u8>,
    bundles: [Vec<String>;2],
}

impl SpreadsheetGeometry {
    fn new(geometry: Record<'_>,object: u64) -> Self {
        let viewer=(geometry.int("object_eval_state")==2).then(||SpreadsheetViewerIdentity {
            path:geometry.list("viewer_path.path").map(|elem| {
                (elem.ty().to_owned(),elem.bytes().to_vec(),(elem.ptr("base.ui_name")!=0).then(||elem.string("base.ui_name").to_owned()))
            }).collect(),
            instances:geometry.data("instance_ids").unwrap_or_default().to_vec(),
            bundles:SPREADSHEET_BUNDLE_FIELDS.map(|field|geometry.array(field).map(|elem|elem.string("identifier").to_owned()).collect()),
        });
        Self {bytes:geometry.bytes().to_vec(),object,viewer}
    }

    fn write(self,e: &mut Edit<'_>,owner: u64) -> Result<Key> {
        let id=e.add(owner,"SpreadsheetTableIDGeometry",1)?;
        e.bytes_mut(id)?.copy_from_slice(&self.bytes);
        for path in ["viewer_path.path.first","viewer_path.path.last","instance_ids","viewer_item_bundle_path.bundle_path","geometry_bundle_path.bundle_path"] {e.ptr(id,path,0)?;}
        let Some(viewer)=self.viewer else{
            for path in ["viewer_item_identifier","instance_ids_num","viewer_item_bundle_path.bundle_path_num","geometry_bundle_path.bundle_path_num",
                "viewer_item_bundle_path.closure_input_output","geometry_bundle_path.closure_input_output","geometry_item_type"] {e.int(id,path,0)?;}
            let elem=e.add(owner,"IDViewerPathElem",1)?;
            e.ptr(elem,"id",self.object)?;
            e.push(id,"viewer_path.path",elem)?;
            return Ok(id);
        };
        for (ty,bytes,name) in viewer.path {
            let new=e.add(owner,&ty,1)?;
            e.bytes_mut(new)?.copy_from_slice(&bytes);
            e.ptr(new,"base.next",0)?;
            e.ptr(new,"base.prev",0)?;
            let name=if let Some(name)=name{e.c_string(owner,&name)?.old}else{0};
            e.ptr(new,"base.ui_name",name)?;
            e.push(id,"viewer_path.path",new)?;
        }
        if !viewer.instances.is_empty() {
            let instances=e.add(owner,"SpreadsheetInstanceID",viewer.instances.len()/4)?;
            e.bytes_mut(instances)?.copy_from_slice(&viewer.instances);
            e.ptr(id,"instance_ids",instances.old)?;
        }
        let width=e.file.header().pointer_size;
        let endian=e.file.header().endian;
        for (field,elems) in SPREADSHEET_BUNDLE_FIELDS.iter().zip(viewer.bundles) {
            if elems.is_empty(){continue;}
            let array=e.add(owner,"SpreadsheetBundlePathElem",elems.len())?;
            for (i,elem) in elems.iter().enumerate(){
                let text=e.c_string(owner,elem)?.old;
                let bytes=match endian{Endian::Little=>text.to_le_bytes(),Endian::Big=>text.to_be_bytes()};
                let bytes=match endian{Endian::Little=>&bytes[..width],Endian::Big=>&bytes[8-width..]};
                e.bytes_mut(array)?[i*width..(i+1)*width].copy_from_slice(bytes);
            }
            e.ptr(id,field,array.old)?;
        }
        Ok(id)
    }
}

impl NativeEngine {
    /// Add stock socket defaults when no native declaration supplies the node's sockets.
    pub fn populate_stock_node_sockets(&mut self, tree: Handle, node: Handle) -> Result<()> {
        let tree_type = self.value(tree)?.string("idname");
        let shader = tree_type == "ShaderNodeTree";
        let node_type = self.value(node)?.string("idname").to_owned();
        let Some(sockets) = stock_node_sockets(tree_type, &node_type) else {
            return Ok(());
        };
        self.writable(node)?;
        self.edit(|e| {
            let switch = node_type == "CompositorNodeSwitchView";
            if switch && let Some(scene) = e.value(node.key)?.follow("id") {
                for view in scene.list("r.views").filter(|v| v.int("viewflag") & 1 == 0) {
                    let name = view.string("name");
                    let mut decl = sockets[0][0].clone();
                    decl.name = name.to_owned();
                    decl.identifier = name.to_owned();
                    geometry::add_socket(e, node.key, true, &decl)?;
                }
            }
            for (i, sockets) in sockets.iter().enumerate() {
                if switch && i == 0 { continue; }
                // The serialized declaration places the internal LightIndex first,
                // but newly created Blender shader nodes expose it after the public inputs.
                let light_index = (i == 0 && shader)
                    .then(|| sockets.split_first())
                    .flatten()
                    .filter(|(first, _)| first.identifier == "LightIndex");
                if let Some((first, rest)) = light_index {
                    for socket in rest.iter().chain(std::iter::once(first)) {
                        geometry::add_socket(e, node.key, true, socket)?;
                    }
                } else {
                    for socket in sockets {
                        geometry::add_socket(e, node.key, i == 0, socket)?;
                    }
                }
            }
            Ok(())
        })
    }

    /// Inline RNA records use their owner's handle plus a property prefix.
    pub fn generated_rna_subrecord(&self, h: Handle, path: &str) -> Result<Option<&'static str>> {
        Ok(lookup(self.value(h)?, h.owner(), path, false)
            .filter(|b| b.spec.k == 'n')
            .map(|b| b.spec.t.as_str()))
    }

    pub fn take_rna_warnings(&mut self) -> Vec<String> {
        std::mem::take(&mut self.doc.pending_rna_warnings)
    }

    pub(super) fn warn_node_authoring(&mut self, node: Handle, feature: &str) -> Result<()> {
        let record = self.value(node)?;
        let warning = format!(
            "{} ({}): {feature} is saved for Blender; native evaluation is not verified",
            record.string("name"),
            record.string("idname")
        );
        let warnings = &mut self.doc.pending_rna_warnings;
        if warnings.len() < 20 && !warnings.contains(&warning) {
            warnings.push(warning);
        }
        Ok(())
    }

    pub(super) fn warn_stored_rna(&mut self, owner: Handle, feature: &str) -> Result<()> {
        let record = self.value(owner)?;
        let warning = format!(
            "{} ({}): {feature} is saved for Blender; native evaluation is not verified",
            record.id_name(),
            record.ty()
        );
        let warnings = &mut self.doc.pending_rna_warnings;
        if warnings.len() < 20 && !warnings.contains(&warning) {
            warnings.push(warning);
        }
        Ok(())
    }

    fn warn_generated_rna(&mut self, label: String, spec: &Property) {
        if spec.silent || self.doc.pending_rna_warnings.len() >= 20 {
            return;
        }
        let warning = match &spec.u {
            Some(update) => format!(
                "{label} was stored in SDNA; Blender's {update} update is not run by this binding"
            ),
            None => format!("{label} was stored in SDNA; its native evaluation is not verified"),
        };
        let warnings = &mut self.doc.pending_rna_warnings;
        if !warnings.contains(&warning) {
            warnings.push(warning);
        }
    }

    /// `rna_Pose_ik_solver_set`: the solver's parameter block follows it.
    fn set_ik_solver(&mut self, h: Handle, solver: i64) -> Result<()> {
        let pose = self.value(h)?;
        if pose.int("iksolver") == solver {
            return Ok(());
        }
        let param = pose.ptr("ikparam");
        self.edit(|e| {
            if param != 0 {
                e.ptr(h.key, "ikparam", 0)?;
                e.delete(Key::data(h.owner(), param))?;
            }
            e.int(h.key, "iksolver", solver)?;
            if solver == 1 {
                // `BKE_pose_itasc_init`.
                let itasc = e.add(h.owner(), "bItasc", 1)?;
                for (field, value) in [
                    ("iksolver", 1),
                    ("numiter", 100),
                    ("numstep", 4),
                    ("solver", 0),
                    ("flag", 1 | 2),
                ] {
                    e.int(itasc, field, value)?;
                }
                for (field, value) in [
                    ("precision", 0.005),
                    ("minstep", 0.01),
                    ("maxstep", 0.06),
                    ("feedback", 20.0),
                    ("maxvel", 50.0),
                    ("dampmax", 0.5),
                    ("dampeps", 0.15),
                ] {
                    e.floats(itasc, field, &[value])?;
                }
                e.ptr(h.key, "ikparam", itasc.old)?;
            }
            Ok(())
        })
    }

    pub(crate) fn generated_rna_read_only(&self, h: Handle, path: &str) -> bool {
        let Ok(record) = self.value(h) else { return false };
        lookup(record, h.owner(), path, true).is_some_and(|binding| binding.spec.r != 0)
    }

    pub(super) fn set_generated_rna(
        &mut self,
        h: Handle,
        path: &str,
        value: &Value,
        index: Option<i32>,
    ) -> Result<bool> {
        let record = self.value(h)?;
        let Some(b) = lookup(record, h.owner(), path, true) else {
            return Ok(false);
        };
        let s = b.spec;
        if s.r != 0 || matches!(s.k, 'p' | 'n') {
            return Err(ShimError::read_only(path));
        }
        if record.ty() == "bPose" && path == "ik_solver" {
            let solver = match value.as_str() {
                Some("LEGACY") => 0,
                Some("ITASC") => 1,
                _ => return Err(ShimError::value("unknown enum identifier")),
            };
            self.set_ik_solver(h, solver)?;
            return Ok(true);
        }
        let label = (!s.silent).then(|| format!("{}.{}", record.ty(), path));
        let mut updated_sockets = false;
        let dna_path = b.path.clone();
        let key = b.owned.map_or(h.key, |old| Key::data(h.owner(), old));
        if s.k == 's' {
            let text = value
                .as_str()
                .filter(|s| !s.contains('\0'))
                .ok_or_else(|| ShimError::value("expected a string without NUL"))?;
            let text = if s.encode.is_empty() {
                text
            } else {
                s.encode
                    .get(text)
                    .ok_or_else(|| ShimError::value("unknown enum identifier"))?
            };
            if s.accepted_strings
                .as_ref()
                .is_some_and(|strings| !strings.iter().any(|value| value == text))
            {
                return Ok(true);
            }
            if s.allocated {
                let old = b.field.ptr("");
                if text != b.field.string("") {
                    self.edit(|e| {
                        let address = if text.is_empty() {
                            0
                        } else {
                            e.c_string(h.owner(), text)?.old()
                        };
                        e.ptr(key, &dna_path, address)?;
                        if old != 0 {
                            e.delete(Key::data(h.owner(), old))?;
                        }
                        Ok(())
                    })?;
                }
            } else {
                let end = text
                    .floor_char_boundary(text.len().min(b.field.bytes().len().saturating_sub(1)));
                self.edit(|e| e.string(key, &dna_path, &text[..end]))?;
            }
        } else {
            let first = index.map_or(Ok(0), |i| {
                usize::try_from(i).map_err(|_| ShimError::range(path))
            })?;
            let items: &[Value] = if b.len != 0 {
                let array = value
                    .as_array()
                    .filter(|items| items.len() == b.len)
                    .ok_or_else(|| ShimError::value(format!("expected {} components", b.len)))?;
                if index.is_some() {
                    std::slice::from_ref(array.get(first).ok_or_else(|| ShimError::range(path))?)
                } else {
                    array
                }
            } else {
                std::slice::from_ref(value)
            };
            if first + items.len() > b.len.max(1) {
                return Err(ShimError::range(path));
            }
            let mut bytes = b.field.bytes().to_vec();
            let endian = b.field.header().endian;
            let mut authored_scalar = None;
            if s.b != 0 {
                let mut bits = b.field.int("") as u64;
                for (i, value) in (first..).zip(items) {
                    let yes = value
                        .as_bool()
                        .ok_or_else(|| ShimError::value("expected boolean"))?;
                    let mask = (s.m.unwrap_or(1) as u64) << i;
                    bits = if yes != (s.v != 0) {
                        bits | mask
                    } else {
                        bits & !mask
                    };
                }
                store(&mut bytes, bits, endian);
            } else {
                for (i, value) in (first..).zip(items) {
                    let start = (s.start + i) * b.width;
                    let bits = b.scalar_bits(i, value)?;
                    if b.len == 0 {
                        authored_scalar = Some((&*dna_path, bits as i64));
                    }
                    store(&mut bytes[start..start + b.width], bits, endian);
                }
            }
            let changed = bytes != b.field.bytes();
            let text_path = if changed
                && value == "EXTERNAL"
                && s.effects
                    .iter()
                    .any(|effect| matches!(effect, Effect::TextSource(_)))
            {
                record
                    .follow("id")
                    .filter(|id| id.ty() == "Text")
                    .map(|text| {
                        let path = self.text_filepath(self.handle(Key::id(text.old()))?)?;
                        self.rebase_id_path(path, text, h.owner())
                    })
                    .transpose()?
                    .unwrap_or_default()
            } else {
                String::new()
            };
            self.edit(|e| {
                let record = e.value(h.key)?;
                if s.exclusive {
                    let enabled = value.as_bool().unwrap();
                    let mut fallback = record;
                    let mut active = false;
                    for dir in ["prev", "next"] {
                        let mut other = record.follow(dir);
                        while let Some(sibling) = other {
                            if sibling.string("idname") == record.string("idname") {
                                if dir == "prev" {
                                    fallback = sibling;
                                }
                                if sibling.int("flag") & 64 != 0 {
                                    active = true;
                                    if enabled {
                                        e.int(
                                            Key::data(h.owner(), sibling.old()),
                                            "flag",
                                            sibling.int("flag") & !64,
                                        )?;
                                    }
                                }
                            }
                            other = sibling.follow(dir);
                        }
                    }
                    // Blender's tree update selects the first output again
                    // if disabling an output would leave none active.
                    let retain =
                        enabled || (s.reselect && !active && fallback.old() == record.old());
                    if !enabled && s.reselect && !active && fallback.old() != record.old() {
                        e.int(
                            Key::data(h.owner(), fallback.old()),
                            "flag",
                            fallback.int("flag") | 64,
                        )?;
                    }
                    e.int(
                        h.key,
                        "flag",
                        (record.int("flag") & !64) | if retain { 64 } else { 0 },
                    )?;
                } else if changed {
                    e.field(key, &dna_path)?.copy_from_slice(&bytes);
                    if record.ty() == "bItasc" {
                        clamp_itasc(e, key)?;
                    }
                    if record.ty() == "SpaceButs" && path == "context" {
                        e.field(key, "mainbuser")?.copy_from_slice(&bytes);
                    }
                    if !s.effects.is_empty() {
                        let storage = e.value(key)?;
                        for effect in &s.effects {
                            match effect {
                                Effect::TextSource(path) => {
                                    e.string(key, path, &text_path)?;
                                    clear_node_id(e, h.key, record)?;
                                }
                                Effect::ClearId => clear_node_id(e, h.key, record)?,
                                Effect::ClearBits(path, mask) => {
                                    e.int(key, path, storage.int(path) & !mask)?;
                                }
                                Effect::FreeString(path) => {
                                    let address = storage.ptr(path);
                                    if address != 0 {
                                        e.ptr(key, path, 0)?;
                                        e.delete(Key::data(h.owner(), address))?;
                                    }
                                }
                                Effect::ClearString(path) => e.string(key, path, "")?,
                            }
                        }
                    }
                }
                if record.ty() == "bNode" {
                    updated_sockets = super::shader_nodes::update_socket_availability(
                        e, h.key, path, value, authored_scalar,
                    )?;
                }
                Ok(())
            })?;
        }
        self.note_animated_write(h, path, index.unwrap_or(-1));
        if !updated_sockets && let Some(label) = label {
            self.warn_generated_rna(label, s);
        }
        Ok(true)
    }

    pub fn spreadsheet_row_filters(&self, space: Handle) -> Result<Vec<Handle>> {
        let record = self.value(space)?;
        if record.ty() != "SpaceSpreadsheet" {
            return Err(ShimError::value("expected a Spreadsheet editor"));
        }
        record.list("row_filters").map(|r| self.handle(Key::data(space.owner(), r.old()))).collect()
    }

    pub fn spreadsheet_viewer_path(&self, space: Handle) -> Result<Option<(Handle,Value)>> {
        let space=self.value(space)?;
        if space.ty()!="SpaceSpreadsheet"{return Err(ShimError::value("expected a Spreadsheet editor"));}
        let mut path=space.list("geometry_id.viewer_path.path");
        let Some(object)=path.next().and_then(|row|row.follow("id")).filter(|ob|ob.ty()=="Object") else{return Ok(None);};
        let Some(uid)=path.next().filter(|row|row.ty()=="ModifierViewerPathElem").map(|row|row.int("modifier_uid")) else{return Ok(None);};
        if !object.list("modifiers").any(|m|m.int("modifier.persistent_uid")==uid){return Ok(None);}
        let mut groups=Vec::new();
        let mut zones=Vec::new();
        let mut viewer=None;
        for row in path {
            let label=row.string("base.ui_name");
            match row.ty() {
                "GroupNodeViewerPathElem"=>{
                    let id=row.int("node_id");
                    groups.push(id);
                    zones.push(json!(["GROUP",id]));
                }
                "ViewerNodeViewerPathElem"=>viewer=Some((row.int("node_id"),label)),
                "SimulationZoneViewerPathElem"=>zones.push(json!(["SIMULATION",row.int("sim_output_node_id")])),
                "RepeatZoneViewerPathElem"=>zones.push(json!(["REPEAT",row.int("repeat_output_node_id"),row.int("iteration")])),
                "ForeachGeometryElementZoneViewerPathElem"=>zones.push(json!(["FOREACH",row.int("zone_output_node_id"),row.int("index")])),
                "EvaluateClosureNodeViewerPathElem"=>zones.push(json!(["CLOSURE",row.int("evaluate_node_id"),row.int("source_output_node_id")])),
                _=>return Ok(None),
            }
        }
        let Some((node,label))=viewer else{return Ok(None);};
        let elements=|field|space.array(field).map(|item|item.string("identifier")).collect::<Vec<_>>();
        Ok(Some((self.handle(Key::id(object.old()))?,json!({
            "modifier":uid,"groups":groups,"node":node,"label":label,"zones":zones,
            "item":space.int("geometry_id.viewer_item_identifier"),
            "bundle":elements("geometry_id.viewer_item_bundle_path.bundle_path"),
            "geometry_bundle":elements("geometry_id.geometry_bundle_path.bundle_path"),
            "geometry_is_bundle":space.int("geometry_id.geometry_item_type")==1,
            "geometry_closure":space.int("geometry_id.geometry_bundle_path.closure_input_output"),
            "closure":space.int("geometry_id.viewer_item_bundle_path.closure_input_output")
        }))))
    }

    pub fn spreadsheet_column_layout(&self,space: Handle,object: Handle) -> Result<Value> {
        let window=self.value(space)?;
        let geom=spreadsheet_geometry(window)?;
        let object=self.value(object)?;
        let table=spreadsheet_table(self.document(),window,geom,object.old());
        let columns=table.into_iter().flat_map(|t| {
            super::animation::value_addr_array(self.document(),t,"columns","num_columns").into_iter().filter_map(move |addr|t.local_get(addr))
        });
        Ok(Value::Array(columns.filter_map(|col| {
            let name=col.follow("id")?.string("name");
            let width=col.float("width");
            (!name.is_empty()&&width.is_finite()&&width>0.).then(||json!([name,width]))
        }).collect()))
    }

    pub fn set_spreadsheet_column_layout(&mut self,space: Handle,object: Handle,rows: &Value) -> Result<()> {
        let window=self.value(space)?;
        let geom=spreadsheet_geometry(window)?;
        if self.value(object)?.ty()!="Object"{return Err(ShimError::value("Spreadsheet table requires an object"));}
        let owner=space.owner();
        let tables=super::animation::value_addr_array(self.document(),window,"tables","num_tables");
        let table=spreadsheet_table(self.document(),window,geom,object.old());
        let clock=window.int("table_use_clock").saturating_add(1).min(u32::MAX as i64);
        let mut existing=BTreeMap::new();
        let mut addresses=Vec::new();
        if let Some(table)=table {
            for addr in super::animation::value_addr_array(self.document(),table,"columns","num_columns") {
                if let Some(name)=table.local_get(addr).and_then(|column|column.follow("id")).map(|id|id.string("name")) {
                    existing.insert(name,addr);
                    addresses.push(addr);
                }
            }
        }
        if geom.int("object_eval_state")==2 && geom.list("viewer_path.path").next().is_none_or(|id|id.ptr("id")!=object.old()){
            return Err(ShimError::value("Spreadsheet Viewer no longer belongs to the displayed object"));
        }
        let rows=rows.as_array().ok_or_else(||ShimError::value("expected Spreadsheet columns"))?;
        let mut seen=std::collections::HashSet::new();
        let mut layout=Vec::with_capacity(rows.len());
        for row in rows {
            let name=row[0].as_str().filter(|s|!s.is_empty()&&!s.contains('\0')).ok_or_else(||ShimError::value("invalid Spreadsheet column name"))?;
            let width=row[1].as_f64().filter(|w|w.is_finite()&&(0.1..=1024.).contains(w)).ok_or_else(||ShimError::value("invalid Spreadsheet column width"))? as f32;
            if !seen.insert(name){return Err(ShimError::value("duplicate Spreadsheet column"));}
            layout.push((name,width,existing.get(name).copied()));
        }
        let table=table.map(|table|table.old());
        let new=table.is_none().then(||SpreadsheetGeometry::new(geom,object.old()));
        self.edit(move |e| {
            let table=if let Some(table)=table {Key::data(owner,table)}else{
                let id=new.expect("new table identity").write(e,owner)?;
                let table=e.add(owner,"SpreadsheetTable",1)?;
                e.ptr(table,"id",id.old)?;
                let mut tables=tables;
                tables.push(table.old);
                super::animation::write_ptr_array(e,owner,space.key,"tables","num_tables",&tables)?;
                table
            };
            let column_clock=e.value(table)?.int("column_use_clock").saturating_add(layout.len() as i64).min(u32::MAX as i64);
            let mut order=Vec::with_capacity(layout.len().max(addresses.len()));
            for (i,(name,width,addr)) in layout.into_iter().enumerate(){
                let column=if let Some(addr)=addr{Key::data(owner,addr)}else{
                    let id=e.add(owner,"SpreadsheetColumnID",1)?;
                    let text=e.c_string(owner,name)?;
                    e.ptr(id,"name",text.old)?;
                    let column=e.add(owner,"SpreadsheetColumn",1)?;
                    e.ptr(column,"id",id.old)?;
                    column
                };
                e.floats(column,"width",&[width])?;
                e.int(column,"last_used",column_clock.saturating_sub(i as i64))?;
                order.push(column.old);
            }
            let current:std::collections::HashSet<_>=order.iter().copied().collect();
            order.extend(addresses.into_iter().filter(|addr|!current.contains(addr)));
            let flags=e.value(table)?.int("flag");
            e.int(table,"flag",flags|1)?;
            e.int(table,"last_used",clock)?;
            e.int(table,"column_use_clock",column_clock)?;
            e.int(space.key,"table_use_clock",clock)?;
            super::animation::write_ptr_array(e,owner,table,"columns","num_columns",&order)
        })
    }

    pub fn spreadsheet_pinned_object(&self, space: Handle) -> Result<Option<Handle>> {
        let record = self.value(space)?;
        if record.ty() != "SpaceSpreadsheet" {
            return Err(ShimError::value("expected a Spreadsheet editor"));
        }
        if record.int("flag") & 1 == 0 { return Ok(None); }
        let Some(element) = record.follow("geometry_id.viewer_path.path.first").filter(|v| v.ty() == "IDViewerPathElem") else {
            return Ok(None);
        };
        element.follow("id").filter(|v| v.ty() == "Object").map(|ob|self.handle(Key::id(ob.old()))).transpose()
    }

    pub(super) fn set_generated_rna_pointer(
        &mut self,
        h: Handle,
        path: &str,
        target: Option<Handle>,
    ) -> Result<bool> {
        let record = self.value(h)?;
        let Some(b) = lookup(record, h.owner(), path, true).filter(|b| b.spec.k == 'p') else {
            return Ok(false);
        };
        let s = b.spec;
        if s.r != 0 {
            return Err(ShimError::read_only(path));
        }
        self.writable(h)?;
        self.check_driven_indexed(h, path, None)?;
        if s.guard
            .as_ref()
            .is_some_and(|(field, value)| record.int(field) != *value)
        {
            return Ok(true);
        }
        if let Some(target) = target {
            let v = self.value(target)?;
            if s.x != 0 && target.old() == h.owner() {
                return Err(ShimError::value(format!(
                    "{path} cannot refer to its owning ID"
                )));
            }
            if v.ty() != s.t && !(s.t == "ID" && v.field("id.name").is_some()) {
                return Err(ShimError::value(format!(
                    "{path} expects a {} pointer",
                    s.t
                )));
            }
            if target.key.is_data() && target.owner() != h.owner() {
                return Err(ShimError::value(
                    "an owned record cannot be referenced by another datablock",
                ));
            }
        } else if s.q != 0 {
            return Err(ShimError::value(format!("{path} cannot be null")));
        }
        let prev = b.field.ptr("");
        let key = b.owned.map_or(h.key, |old| Key::data(h.owner(), old));
        let next = target.map_or(0, Handle::old);
        if prev == next {
            return Ok(true);
        }
        let label = (!s.silent).then(|| format!("{}.{}", record.ty(), path));
        let clear_pin = record.ty() == "SpaceButs" && path == "pin_id" && next == 0;
        self.edit(|e| {
            e.ptr(key, &b.path, next)?;
            if clear_pin {
                let flags = e.value(key)?.int("flag");
                e.int(key, "flag", flags & !2)?;
            }
            if s.c != 0 {
                for (address, delta) in [(prev, -1), (next, 1)] {
                    let key = Key::id(address);
                    if address != 0
                        && let Ok(id) = e.value(key)
                        && id.field("id.us").is_some()
                    {
                        let min = i64::from(id.int("id.flag") & (1 << 9) != 0);
                        e.int(key, "id.us", (id.int("id.us") + delta).max(min))?;
                    }
                }
            }
            Ok(())
        })?;
        if let Some(label) = label {
            self.warn_generated_rna(label, s);
        }
        Ok(true)
    }
}
