use super::{Handle, NativeEngine, Result, ShimError, edit::{Key, write_uint}};
use ba_blend::Value;
use std::{collections::{BTreeMap, HashMap, HashSet, VecDeque},sync::Arc};

const CLOSED: u16 = 1;
const SELECTED: u16 = 2;
const ACTIVE: u16 = 1 << 9;

// Blender displays the Main lists in DNA_ID.h's eID_Index order.
const MAIN_LISTS: &[(&str, &str)] = &[
    ("LI","libraries"), ("AC","actions"), ("GD","grease_pencils_v2"), ("NT","node_groups"),
    ("VF","fonts"), ("TX","texts"), ("SO","sounds"), ("MS","masks"), ("IM","images"),
    ("MC","movieclips"), ("TE","textures"), ("MA","materials"), ("LS","linestyles"),
    ("WO","worlds"), ("CF","cache_files"), ("PA","particles"), ("KE","shape_keys"),
    ("AR","armatures"), ("ME","meshes"), ("CU","curves"), ("MB","metaballs"),
    ("CV","hair_curves"), ("PT","pointclouds"), ("VO","volumes"), ("LT","lattices"),
    ("LA","lights"), ("CA","cameras"), ("SK","speakers"), ("LP","lightprobes"),
    ("GP","grease_pencils"), ("OB","objects"), ("GR","collections"), ("PL","palettes"),
    ("PC","paint_curves"), ("BR","brushes"), ("SC","scenes"), ("SR","screens"),
    ("WS","workspaces"), ("WM","window_managers"),
];

fn id_library(value: Value<'_>) -> u64 {
    value.ptr(if value.ty() == "ID" { "lib" } else { "id.lib" })
}

fn id_group_name<'a>(schema: OutlinerRnaSchema, property: &'a str) -> &'a str {
    schema("BlendData").and_then(|props| props.iter().find(|p| p.identifier == property))
        .map_or(property, |p| p.name.as_str())
}

pub(super) fn sort_names(mut a: &[u8], mut b: &[u8]) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    while let (Some((&x, rest_a)), Some((&y, rest_b))) = (a.split_first(), b.split_first()) {
        if x.is_ascii_digit() && y.is_ascii_digit() {
            let n = a.iter().take_while(|v| v.is_ascii_digit()).count();
            let m = b.iter().take_while(|v| v.is_ascii_digit()).count();
            let d = a[..n].iter().take_while(|&&v| v == b'0').count();
            let e = b[..m].iter().take_while(|&&v| v == b'0').count();
            let result = (n - d).cmp(&(m - e)).then_with(|| a[d..n].cmp(&b[e..m]));
            if result != Ordering::Equal { return result; }
            a = &a[n..];
            b = &b[m..];
        } else {
            let result = x.to_ascii_lowercase().cmp(&y.to_ascii_lowercase());
            if result != Ordering::Equal { return result; }
            a = rest_a;
            b = rest_b;
        }
    }
    a.len().cmp(&b.len())
}

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
struct StoreKey { id: u64, kind: i16, nr: i16 }

#[derive(Clone, Copy)]
struct Stored { key: StoreKey, flag: u16, flag_offset: usize }

/// A displayed occurrence of an ID or one of its subordinate items.
#[derive(Clone)]
pub struct OutlinerRow {
    pub rna: Option<Box<OutlinerRnaTarget>>,
    pub value_field: Option<Box<OutlinerValueField>>,
    pub lazy_children: bool,
    key: StoreKey,
    slot: Option<usize>,
    parent: Option<usize>,
    depth: usize,
    flag: u16,
    initial: u16,
    exposed: bool,
    pub target: Option<Handle>,
    pub collection: Option<Handle>,
    pub layer_collection: Option<Handle>,
    pub owner: Option<Handle>,
    pub label: String,
}

impl OutlinerRow {
    pub fn selected(&self) -> bool { self.flag & SELECTED != 0 }
    pub fn active(&self) -> bool { self.flag & ACTIVE != 0 }
    pub fn closed(&self) -> bool { self.flag & CLOSED != 0 }
    pub fn renaming(&self) -> bool { self.flag & (1 << 2) != 0 }
    pub fn kind(&self) -> i16 { self.key.kind }
    pub fn parent(&self) -> Option<usize> { self.parent }
    pub fn depth(&self) -> usize { self.depth }
    pub fn index(&self) -> i16 { self.key.nr }
    pub fn set(&mut self, bits: u16, enabled: bool) {
        if enabled { self.flag |= bits; } else { self.flag &= !bits; }
    }
    pub fn select(&mut self, selected: bool) { self.set(SELECTED, selected); }
    pub fn activate(&mut self, active: bool) { self.set(ACTIVE, active); }
    pub fn close(&mut self, closed: bool) { self.set(CLOSED, closed); }
}

#[derive(Clone)]
pub struct OutlinerValueField {
    pub identifier: String,
    pub element: Option<usize>,
    pub pointer: bool,
}

#[derive(Clone)]
pub struct OutlinerRnaTarget {
    pub id: Handle,
    pub path: String,
    pub index: i32,
}

#[derive(Clone, serde::Deserialize)]
pub struct OutlinerRnaProperty {
    pub identifier: String,
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub subtype: String,
    #[serde(default)]
    pub fixed_type: Option<String>,
    #[serde(default)]
    pub array_length: i32,
    #[serde(default)]
    pub is_readonly: bool,
    #[serde(default)]
    pub is_hidden: bool,
    #[serde(default)]
    pub is_animatable: Option<bool>,
}

pub type OutlinerRnaSchema = fn(&str) -> Option<&'static [OutlinerRnaProperty]>;

#[derive(Clone, Copy, Debug)]
pub enum OutlinerRequest {
    FocusFilter { area: Handle, header: Handle, space: Handle },
    OpenOrphans { scene: Handle },
    RelocateId { id: Handle },
    RelocateLibrary { library: Handle },
}


pub struct OutlinerTree {
    pub rows: Vec<OutlinerRow>,
    stored: Vec<Stored>,
    space: Handle,
    store: u64,
    data: u64,
    sync: bool,
}

pub struct OutlinerPage {
    pub tree: OutlinerTree,
    pub visible: Vec<usize>,
}

#[derive(Default)]
pub(super) struct OutlinerPages {
    generation: u64,
    views: HashMap<(Handle,Handle),Arc<OutlinerPage>>,
}

impl OutlinerTree {
    pub fn visible(&self) -> Vec<usize> {
        let mut rows = Vec::new();
        let mut blocked = None;
        for (i, row) in self.rows.iter().enumerate() {
            if blocked.is_some_and(|depth| row.depth > depth) { continue; }
            blocked = None;
            if !row.exposed { continue; }
            rows.push(i);
            if row.closed() { blocked = Some(row.depth); }
        }
        rows
    }

    pub fn closed_icons(&self, engine: &NativeEngine, index: usize) -> Vec<(&OutlinerRow, usize)> {
        let root = &self.rows[index];
        if !root.closed() || root.kind() == 20 || root.kind() == 0 &&
            root.target.is_some_and(|id| engine.kind(id).is_ok_and(|kind| kind.code() == "SC"))
        {
            return Vec::new();
        }
        let rank = |code| MAIN_LISTS.iter().position(|&(id, _)| id == code).unwrap_or(MAIN_LISTS.len());
        let object_rank = rank("OB");
        let collection_rank = rank("GR");
        let mut icons = Vec::new();
        let mut merged = BTreeMap::<(usize, i64), (&OutlinerRow, usize)>::new();
        let mut bones_depth = None;
        let mut grease_depth = None;
        for row in self.rows[index + 1..].iter().take_while(|row| row.depth > root.depth) {
            if !row.exposed { continue; }
            let direct = row.parent == Some(index);
            if bones_depth.is_some_and(|depth| row.depth <= depth) { bones_depth = None; }
            if grease_depth.is_some_and(|depth| row.depth <= depth) { grease_depth = None; }
            let bone = matches!(row.kind(), 5 | 6 | 14);
            let grease = row.kind() == 48;
            if direct && bone { bones_depth = Some(row.depth); }
            if direct && grease { grease_depth = Some(row.depth); }
            let key = match row.kind() {
                0 => {
                    let code = row.target.and_then(|id| engine.kind(id).ok()).map_or("", |kind| kind.code());
                    let id_type = rank(code);
                    if !direct && id_type != object_rank { continue; }
                    let subtype = if id_type == object_rank {
                        row.target.and_then(|id| engine.value(id).ok()).map_or(0, |v| v.int("type"))
                    } else { 0 };
                    (id_type, subtype)
                }
                48 if grease_depth.is_some() => {
                    if row.target.and_then(|id| engine.value(id).ok()).is_some_and(|v| v.ty() == "GreasePencilLayerTreeGroup") { continue; }
                    (rank("GP"), 0)
                }
                5 | 6 | 14 if bones_depth.is_some() => (collection_rank, 0),
                _ if !direct => continue,
                1 | 3 | 19 | 36..=40 | 44..=46 | 50 | 52 => (collection_rank, 0),
                _ => { icons.push((row, 1)); continue; }
            };
            let entry = merged.entry(key).or_insert((row, 0));
            entry.1 += 1;
            if row.active() && !entry.0.active() { entry.0 = row; }
        }
        icons.extend(merged.into_values());
        icons
    }

    pub fn subtree_end(&self, index: usize) -> usize {
        let depth = self.rows[index].depth;
        index + 1 + self.rows[index + 1..].iter().take_while(|row| row.depth > depth).count()
    }

    pub fn selected_rows(&self) -> impl Iterator<Item = &OutlinerRow> {
        self.rows.iter().filter(|row| row.exposed && row.selected())
    }

    pub fn open_selected_rows(&self) -> impl Iterator<Item = &OutlinerRow> {
        let mut closed = None;
        self.rows.iter().filter(move |row| {
            if closed.is_some_and(|depth| depth < row.depth) { return false; }
            closed = None;
            if !row.exposed { return false; }
            if row.closed() { closed = Some(row.depth); }
            row.selected()
        })
    }

    pub fn active(&self) -> Option<usize> {
        self.rows.iter().position(|row| row.exposed && row.active())
    }

    pub fn open_to(&mut self, index: usize) {
        let mut parent = self.rows[index].parent;
        while let Some(index) = parent {
            let row = &mut self.rows[index];
            row.close(false);
            parent = row.parent;
        }
    }
}

struct Builder<'a> {
    engine: &'a NativeEngine,
    rows: Vec<OutlinerRow>,
    stored: &'a [Stored],
    available: HashMap<StoreKey, VecDeque<usize>>,
    filter: i64,
    restrict: i64,
    sort: i64,
    state: i64,
}

impl<'a> Builder<'a> {
    fn id(&self, old: u64) -> Option<Handle> { self.engine.handle(Key::id(old)).ok() }
    fn owned(&self, owner: u64, old: u64) -> Option<Handle> {
        self.engine.handle(Key::data(owner, old)).ok()
    }

    fn row(&mut self, key: StoreKey, parent: Option<usize>, target: Option<Handle>, label: &str, mut flag: u16) -> usize {
        let slot = self.available.get_mut(&key).and_then(VecDeque::pop_front);
        if let Some(i) = slot { flag = self.stored[i].flag; }
        let i = self.rows.len();
        self.rows.push(OutlinerRow {
            key, slot, parent, depth: parent.map_or(0, |p| self.rows[p].depth + 1),
            flag, initial: flag, exposed: true, target, collection: None, layer_collection: None,
            owner: None, label: label.into(), rna: None, value_field: None, lazy_children: false,
        });
        i
    }

    fn id_row(&mut self, value: Value<'_>, parent: Option<usize>) -> usize {
        let old = value.old();
        self.row(StoreKey { id: old, kind: 0, nr: 0 }, parent, self.id(old), value.id_name(), CLOSED)
    }

    fn sub(&mut self, id: Handle, parent: usize, kind: i16, nr: i16, target: Option<Handle>, label: &str) -> usize {
        let row = self.row(StoreKey { id: id.old(), kind, nr }, Some(parent), target, label, CLOSED);
        self.rows[row].owner = Some(id);
        row
    }

    fn contents(&mut self, value: Value<'a>, object: Handle, root: usize) {
        if value.ty() == "Object" && self.filter & (1 << 3) != 0 { return; }
        if let Some(adt) = value.follow("adt") && self.filter & (1 << 22) == 0 {
            let node = self.sub(object, root, 15, 0, self.owned(object.old(), adt.old()), "Animation");
            if let Some(action) = adt.follow("action") { self.id_row(action, Some(node)); }
        }
        match value.ty() {
            "Mesh" | "Curve" | "Curves" | "MetaBall" | "Volume" | "PointCloud" | "GreasePencil"
                if self.filter & (1 << 25) == 0 => {
                self.material_children(value, object, root);
            }
            "bGPdata" => {
                for (i, layer) in value.list("layers").enumerate() {
                    self.sub(object, root, 37, i as i16, self.owned(object.old(), layer.old()), layer.string("info"));
                }
            }
            "GreasePencil" => self.gp_nodes(object, None, root),
            "FreestyleLineStyle" => {
                for (index, old) in value.pointers("mtex").enumerate() {
                    let Some(v) = value.local_get(old).and_then(|slot| slot.follow("tex")) else { continue; };
                    self.row(StoreKey { id: v.old(), kind: 0, nr: index as i16 }, Some(root),
                        self.id(v.old()), v.id_name(), CLOSED);
                }
            }
            _ => {}
        }
        if value.ty() != "Object" || self.filter & (1 << 3) != 0 { return; }
        let data = value.follow("data");
        let pose_mode = value.int("mode") & (1 << 6) != 0;
        if let Some(pose) = value.follow("pose") && self.filter & (1 << 30) == 0 {
            let group = self.sub(object, root, 13, 0, None, "Pose");
            if pose_mode && data.is_some_and(|v| v.ptr("edbo") == 0) {
                self.parented_records(object, group, 14, pose.list("chanbase"));
            }
        }
        if let Some(data) = data && self.filter & (1 << 21) == 0 {
            let node = self.id_row(data, Some(root));
            if let Some(id) = self.id(data.old()) {
                self.contents(data, id, node);
                if data.ty() == "bArmature" {
                    if let Some(edit_bones) = data.follow("edbo") {
                        self.parented_records(id, node, 6, edit_bones.list(""));
                    } else if !pose_mode {
                        self.bones(id, node, data.list("bonebase"), &mut 0);
                    }
                }
            }
        }
        if self.filter & (1 << 25) == 0 {
            self.material_children(value, object, root);
        }
        for (list, label, base, kind, filter) in [
            ("constraints", "Constraints", 7, 8, 23), ("modifiers", "Modifiers", 9, 10, 27), ("shader_fx", "Effects", 42, 43, 29),
        ] {
            if self.filter & (1 << filter) != 0 { continue; }
            let mut items = value.list(list).peekable();
            if items.peek().is_none() { continue; }
            let group = self.sub(object, root, base, 0, None, label);
            for (i, child) in items.enumerate() {
                let name = match list { "modifiers" => child.string("modifier.name"), "shader_fx" => child.string("shaderfx.name"), _ => child.string("name") };
                let name = if name.is_empty() { child.string("name") } else { name };
                self.sub(object, group, kind, i as i16, self.owned(object.old(), child.old()), name);
            }
        }
    }

    fn material_children(&mut self, value: Value<'a>, owner: Handle, parent: usize) {
        for (index, old) in value.pointers("mat").take(value.int("totcol").max(0) as usize).enumerate() {
            let Some(id) = self.id(old) else { continue; };
            let Ok(material) = self.engine.value(id) else { continue; };
            let row = self.row(StoreKey { id: old, kind: 0, nr: index as i16 }, Some(parent),
                Some(id), material.id_name(), CLOSED);
            self.rows[row].owner = Some(owner);
        }
    }

    fn bones(&mut self, id: Handle, parent: usize, items: impl Iterator<Item = Value<'a>>, nr: &mut i16) {
        for bone in items {
            let row = self.sub(id, parent, 5, *nr, self.owned(id.old(), bone.old()), bone.string("name"));
            *nr = nr.wrapping_add(1);
            self.bones(id, row, bone.list("childbase"), nr);
        }
    }

    fn parented_records(&mut self, id: Handle, parent: usize, kind: i16, items: impl Iterator<Item = Value<'a>>) {
        let items: Vec<_> = items.enumerate().collect();
        let known: HashSet<_> = items.iter().map(|(_, value)| value.old()).collect();
        let mut kids: HashMap<u64, Vec<(usize, Value<'_>)>> = HashMap::new();
        for (nr, value) in items {
            let parent = value.ptr("parent");
            kids.entry(if known.contains(&parent) { parent } else { 0 }).or_default().push((nr, value));
        }
        fn append(builder: &mut Builder<'_>, id: Handle, parent: usize, kind: i16, key: u64,
            kids: &mut HashMap<u64, Vec<(usize, Value<'_>)>>) {
            for (nr, v) in kids.remove(&key).into_iter().flatten() {
                let row = builder.sub(id, parent, kind, nr as i16, builder.owned(id.old(), v.old()), v.string("name"));
                if kind == 14 {
                    let mut constraints = v.list("constraints").peekable();
                    if constraints.peek().is_some() {
                        let list = builder.sub(id, row, 7, 0, None, "Constraints");
                        for constraint in constraints {
                            builder.sub(id, list, 8, 1000i16.wrapping_add(nr as i16),
                                builder.owned(id.old(), constraint.old()), constraint.string("name"));
                        }
                    }
                }
                append(builder, id, row, kind, v.old(), kids);
            }
        }
        append(self, id, parent, kind, 0, &mut kids);
    }

    fn gp_nodes(&mut self, id: Handle, group: Option<Handle>, parent: usize) {
        if self.filter & (1 << 21) != 0 { return; }
        for node in self.engine.gp_nodes(id, group, "roots").unwrap_or_default().into_iter().rev() {
            let Ok(v) = self.engine.value(node) else { continue; };
            let name = self.engine.get_json(node, "name").ok();
            let row = self.row(StoreKey { id: node.old(), kind: 48, nr: 0 }, Some(parent), Some(node),
                name.as_ref().and_then(serde_json::Value::as_str).unwrap_or(""), CLOSED);
            self.rows[row].owner = Some(id);
            if v.ty() == "GreasePencilLayerTreeGroup" { self.gp_nodes(id, Some(node), row); }
        }
    }

    fn strip_row(&mut self, id: Handle, parent: Option<usize>, strip: Value<'a>) {
        let row = self.row(StoreKey { id: strip.old(), kind: 26, nr: 0 }, parent,
            self.owned(id.old(), strip.old()), super::nested::vse::name(strip), CLOSED);
        self.rows[row].owner = Some(id);
        match strip.int("type") {
            1 => {
                for child in strip.list("seqbase") { self.strip_row(id, Some(row), child); }
            }
            8..=16 | 25..=31 | 40..=42 => {}
            _ => {
                if let Some(data) = strip.follow("data") {
                    let path = data.string("dirpath");
                    self.sub(id, row, 27, 0, self.owned(id.old(), data.old()),
                        if path.is_empty() { "Strip None" } else { path });
                }
            }
        }
    }

    fn sequencer(&mut self, scene: Handle, editing: Value<'a>) {
        let container = editing.follow("current_meta_strip").unwrap_or(editing);
        let mut files = HashMap::<&str, Vec<Value<'a>>>::new();
        let filename = |strip: Value<'a>| strip.follow("data").and_then(|data| data.follow("stripdata"))
            .map(|element| element.string("filename"));
        for strip in container.list("seqbase") {
            if let Some(name) = filename(strip) { files.entry(name).or_default().push(strip); }
        }
        for strip in container.list("seqbase") {
            if let Some(name) = filename(strip) && files.get(name).is_some_and(|strips| strips.len() > 1) {
                let strips = files.remove(name).unwrap();
                let row = self.row(StoreKey { id: strip.old(), kind: 28, nr: 0 }, None,
                    self.owned(scene.old(), strip.old()), name, CLOSED);
                self.rows[row].owner = Some(scene);
                if !name.is_empty() {
                    for strip in strips { self.strip_row(scene, Some(row), strip); }
                }
            } else if filename(strip).is_none_or(|name| files.remove(name).is_some()) {
                self.strip_row(scene, None, strip);
            }
        }
    }

    fn rna_struct(
        &mut self, schema: OutlinerRnaSchema, ty: &str, handle: Option<Handle>,
        owner: Option<Handle>, path: &str, parent: Option<usize>, index: i16,
    ) {
        let record = handle.and_then(|h| self.engine.value(h).ok());
        let real_id = handle.filter(|h| h.old() == h.owner() && record.is_some_and(|v| v.field("id.name").is_some()));
        let record_address = handle.map_or(0, Handle::old);
        let name = record.map_or("", |v| if real_id.is_some() { v.id_name() } else { v.string("name") });
        let label = if ty == "BlendData" { "Blend-File Data" } else if name.is_empty() { ty } else { name };
        let row = self.row(StoreKey { id: record_address, kind: 30, nr: index }, parent, handle,
            label, if index < 0 { 0 } else { CLOSED });
        let Some(props) = schema(ty) else { return; };
        self.rows[row].lazy_children = !props.is_empty() || handle.is_some_and(|h| self.engine.idprop_keys(h).is_ok_and(|keys| !keys.is_empty()));
        if self.rows[row].closed() { return; }
        let root = owner.or(real_id);
        let offset = if owner.is_none() && real_id.is_some() { "" } else { path };
        for (i, prop) in props.iter().enumerate() {
            if prop.is_hidden || i > i16::MAX as usize { continue; }
            let item = self.row(StoreKey { id: record_address, kind: 31, nr: i as i16 }, Some(row), handle, &prop.name, CLOSED);
            self.rows[item].lazy_children = prop.array_length > 0 || matches!(prop.kind.as_str(), "COLLECTION" | "POINTER");
            if (prop.array_length <= 0 || matches!(prop.subtype.as_str(), "COLOR" | "COLOR_GAMMA")) &&
                matches!(prop.kind.as_str(), "BOOLEAN" | "INT" | "FLOAT" | "ENUM" | "STRING" | "POINTER") {
                self.rows[item].value_field = Some(Box::new(OutlinerValueField {
                    identifier: prop.identifier.clone(), element: None, pointer: prop.kind == "POINTER",
                }));
            }
            let full = if offset.is_empty() { prop.identifier.clone() } else { format!("{offset}.{}", prop.identifier) };
            match prop.kind.as_str() {
                "COLLECTION" if !self.rows[item].closed() => {
                    let items = if let Some(handle) = handle {
                        self.engine.collection_items(handle, &prop.identifier).unwrap_or_default()
                    } else { self.engine.data_collection_items_for_outliner(&prop.identifier) };
                    for (index, member) in items.into_iter().take(i16::MAX as usize + 1).enumerate() {
                        let name = self.engine.get_json(member, "name").ok();
                        let name = name.as_ref().and_then(serde_json::Value::as_str).filter(|v| !v.is_empty());
                        let part = name.map_or_else(|| index.to_string(), |v| serde_json::Value::String(v.to_owned()).to_string());
                        let full = if root.is_some() { format!("{full}[{part}]") } else { String::new() };
                        let ty = self.rna_type_name(member, prop.fixed_type.as_deref());
                        self.rna_struct(schema, &ty, Some(member), root, &full, Some(item), index as i16);
                    }
                }
                "POINTER" if !self.rows[item].closed() && prop.identifier != "rna_type" => {
                    if let Some(target) = handle.and_then(|h| self.engine.ptr(h, &prop.identifier).ok().flatten()) {
                        let ty = self.rna_type_name(target, prop.fixed_type.as_deref());
                        self.rna_struct(schema, &ty, Some(target), root, &full, Some(item), -1);
                    }
                }
                "BOOLEAN" | "INT" | "FLOAT" | "ENUM" => {
                    let target = root.filter(|_| !prop.is_readonly && prop.is_animatable != Some(false));
                    if let Some(id) = target {
                        self.rows[item].rna = Some(Box::new(OutlinerRnaTarget {
                            id, path: full.clone(), index: if prop.array_length == 0 { 0 } else { -1 },
                        }));
                    }
                    if !self.rows[item].closed() && prop.kind != "ENUM" {
                        let axis = match prop.subtype.as_str() {
                            "QUATERNION" | "AXISANGLE" => b"WXYZ".as_slice(),
                            "TRANSLATION" | "DIRECTION" | "XYZ" | "XYZ_LENGTH" | "EULER" |
                            "VELOCITY" | "ACCELERATION" | "COORDS" | "PIXEL" => b"XYZW".as_slice(),
                            "COLOR" | "COLOR_GAMMA" => b"RGBA".as_slice(),
                            _ => &[],
                        };
                        for index in 0..prop.array_length.min(i32::from(i16::MAX) + 1) {
                            let label = axis.get(index as usize).map_or_else(|| format!("  {}", index + 1), |&c| format!("  {}", char::from(c)));
                            let item = self.row(StoreKey { id: record_address, kind: 32, nr: index as i16 }, Some(item), handle, &label, CLOSED);
                            self.rows[item].value_field = Some(Box::new(OutlinerValueField {
                                identifier: prop.identifier.clone(), element: Some(index as usize), pointer: false,
                            }));
                            if let Some(id) = target {
                                self.rows[item].rna = Some(Box::new(OutlinerRnaTarget { id, path: full.clone(), index }));
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        if let Some(handle) = handle && let Ok(keys) = self.engine.idprop_keys(handle) {
            let mut index = props.len();
            for name in keys {
                if props.iter().any(|prop| prop.identifier == name) { continue; }
                if index > i16::MAX as usize { break; }
                let item = self.row(StoreKey { id: record_address, kind: 31, nr: index as i16 },
                    Some(row), Some(handle), &name, CLOSED);
                index += 1;
                let escaped = serde_json::Value::String(name.clone()).to_string();
                let path = format!("{offset}[{escaped}]");
                if let (Some(id), Ok(value)) = (root, self.engine.idprop_get(handle, &name)) {
                    let numeric = |v: &serde_json::Value| v.is_number() || v.is_boolean();
                    let count = value.as_array().filter(|items| !items.is_empty() && items.iter().all(numeric))
                        .map_or(0, |a| a.len().min(i16::MAX as usize + 1));
                    if numeric(&value) || count != 0 {
                        self.rows[item].rna = Some(Box::new(OutlinerRnaTarget { id, path: path.clone(), index: if count == 0 { 0 } else { -1 } }));
                    }
                    self.rows[item].lazy_children = count != 0;
                    if !self.rows[item].closed() {
                        for index in 0..count {
                            let element = self.row(StoreKey { id: record_address, kind: 32, nr: index as i16 },
                                Some(item), Some(handle), &format!("  {}", index + 1), CLOSED);
                            self.rows[element].rna = Some(Box::new(OutlinerRnaTarget { id, path: path.clone(), index: index as i32 }));
                        }
                    }
                }
            }
        }
    }

    fn rna_type_name(&self, h: Handle, fixed: Option<&str>) -> String {
        let v = self.engine.value(h).ok().map_or("", |v| v.ty());
        match v {
            "bAction" => "Action",
            "bArmature" => "Armature",
            "bNodeTree" => "NodeTree",
            "bPose" => "Pose",
            "bPoseChannel" => "PoseBone",
            "bConstraint" => "Constraint",
            "bSound" => "Sound",
            "bScreen" => "Screen",
            "Tex" => "Texture",
            "Lamp" | "Light" => "Light",
            "VFont" => "VectorFont",
            "MetaBall" => "MetaBall",
            "wmWindowManager" => "WindowManager",
            _ => fixed.filter(|s| *s != "ID").unwrap_or(v),
        }.to_owned()
    }

    fn override_rows(&mut self, id: Handle, value: Value<'a>, parent: Option<usize>) {
        let Some(override_) = value.follow("id.override_library") else { return; };
        let row = self.row(StoreKey {id:id.old(),kind:44,nr:0}, parent, Some(id), value.id_name(), CLOSED);
        self.rows[row].owner = Some(id);
        let mut index = 0;
        for prop in override_.list("properties") {
            if self.filter & 32 == 0 && prop.list("operations").all(|op| op.int("flag") & 256 != 0) { continue; }
            let path = prop.string("rna_path");
            let property = self.sub(id, row, 45, index, self.owned(id.old(), prop.old()), path);
            index += 1;
            if prop.int("rna_prop_type") == 6 {
                for op in prop.list("operations") {
                    let label = op.string("subitem_local_name");
                    let label = if label.is_empty() { op.string("subitem_reference_name") } else { label };
                    self.sub(id, property, 46, index, self.owned(id.old(), op.old()), label);
                    index += 1;
                }
            }
        }
    }

    fn objects(&mut self, objects: impl Iterator<Item = Value<'a>>, parent: Option<usize>) {
        if self.filter & 4 != 0 { return; }
        let mut objects: Vec<_> = objects.collect();
        if self.sort == 1 { objects.sort_by(|a, b| sort_names(a.id_name().as_bytes(), b.id_name().as_bytes())); }
        let mut by_parent: HashMap<u64, Vec<Value<'_>>> = HashMap::new();
        let mut roots = Vec::new();
        if self.filter & 16 == 0 {
            let members = objects.iter().map(|v| v.old()).collect::<HashSet<_>>();
            for object in objects {
                let p = object.ptr("parent");
                if p != object.old() && members.contains(&p) {
                    by_parent.entry(p).or_default().push(object);
                } else { roots.push(object); }
            }
        } else { roots = objects; }
        fn append<'a>(builder: &mut Builder<'a>, object: Value<'a>, parent: Option<usize>, children: &mut HashMap<u64, Vec<Value<'a>>>) {
            let i = builder.id_row(object, parent);
            if let Some(id) = builder.id(object.old()) { builder.contents(object, id, i); }
            if let Some(kids) = children.remove(&object.old()) {
                for child in kids { append(builder, child, Some(i), children); }
            }
        }
        for object in roots { append(self, object, parent, &mut by_parent); }
        while let Some(old) = by_parent.keys().next().copied() {
            for object in by_parent.remove(&old).unwrap_or_default() { append(self, object, parent, &mut by_parent); }
        }
    }

    fn layer_object_visible(&self, value: Value<'_>, flag: i64, active: bool) -> bool {
        let bit = match value.int("type") {
            1 => 6, 25 => 7, 0 => 8, 10 => 9, 11 => 10, 26 | 30 => 20, _ => 11,
        };
        if self.filter & ((1 << 2) | (1 << bit)) != 0 { return false; }
        let state = match self.state {
            1 => flag & (1 << 4) != 0,
            2 => flag & (1 << 4) == 0,
            3 => flag & 1 != 0,
            4 => active,
            5 => flag & 4 != 0,
            _ => return true,
        };
        state ^ (self.filter & (1 << 14) != 0)
    }

    fn layer_object(&mut self, value: Value<'a>, parent: Option<usize>) {
        let i = self.id_row(value, parent);
        if let Some(id) = self.rows[i].target { self.contents(value, id, i); }
    }

    fn arrange_layer_rows(&mut self, start: usize, parent: Option<usize>, bases: &HashMap<u64, (i64, bool)>) {
        let mut source_collection = vec![None; self.rows.len() - start];
        let mut objects = HashMap::<u64, Value<'_>>::new();
        let mut have_parents = false;
        for i in start..self.rows.len() {
            let row = &self.rows[i];
            let collection = row.parent.filter(|&p| p >= start).and_then(|p| self.rows[p].collection.or(source_collection[p - start]));
            source_collection[i - start] = collection;
            if row.key.kind == 0
                && let Some(ob) = row.target.and_then(|h| self.engine.value(h).ok()).filter(|v| v.ty() == "Object")
            {
                if let std::collections::hash_map::Entry::Vacant(entry) = objects.entry(ob.old()) {
                    entry.insert(ob);
                    have_parents |= self.filter & 16 == 0 && ob.ptr("parent") != 0;
                }
            }
        }

        let mut extras = HashSet::new();
        if have_parents {
            let mut original = HashMap::<u64, Vec<usize>>::new();
            let mut order = Vec::new();
            for (i, row) in self.rows.iter().enumerate().skip(start) {
                if row.key.kind != 0 { continue; }
                let Some(old) = row.target.map(|h| h.old()).filter(|old| objects.contains_key(old)) else { continue; };
                let rows = original.entry(old).or_default();
                if rows.is_empty() { order.push(old); }
                rows.push(i);
            }
            let mut visited = HashSet::new();
            let mut chain = Vec::new();
            let mut all_rows = original.clone();
            for &object in &order {
                let mut current = object;
                while let Some(ob) = objects.get(&current) {
                    if !visited.insert(current) { break; }
                    chain.push(current);
                    current = ob.ptr("parent");
                }
                while let Some(old) = chain.pop() {
                    let child = objects[&old];
                    let Some(parents) = all_rows.get(&child.ptr("parent")).cloned() else { continue; };
                    for p in parents {
                        let collection = source_collection[p - start];
                        let existing = original[&old].iter().copied().find(|&i| self.rows[i].parent != Some(p)
                            && !self.rows[i].parent.is_some_and(|previous| extras.contains(&previous))
                            && self.rows[i].parent.is_none_or(|previous| self.rows[previous].collection.is_some() || Some(previous) == parent)
                            && source_collection[i - start] == collection);
                        if let Some(i) = existing {
                            self.rows[i].parent = Some(p);
                        } else {
                            let i = self.id_row(child, Some(p));
                            source_collection.push(collection);
                            extras.insert(i);
                            all_rows.entry(old).or_default().push(i);
                        }
                    }
                }
            }
        }

        let count = self.rows.len() - start;
        let mut lists = vec![Vec::new(); count + 1];
        for i in start..self.rows.len() {
            let slot = self.rows[i].parent.filter(|&p| p >= start).map_or(0, |p| p - start + 1);
            let object = self.rows[i].target.and_then(|h| objects.get(&h.old()));
            if let Some(ob) = object {
                let visible = bases.get(&ob.old()).is_some_and(|&(flag, active)| self.layer_object_visible(*ob, flag, active));
                if !visible { self.rows[i].exposed = false; }
            }
            lists[slot].push(i);
        }
        if self.sort != 0 {
            let mut indexes = HashMap::new();
            let mut fallback = HashMap::new();
            if self.sort == 2 {
                let mut seen = HashSet::new();
                for collection in source_collection.iter().flatten() {
                    if !seen.insert(*collection) { continue; }
                    let Ok(value) = self.engine.value(*collection) else { continue; };
                    for link in value.list("gobject") {
                        let old = link.ptr("ob");
                        let pair = if link.field("sort_index").is_some() { (link.int("sort_index"), link.int("parented_sort_index")) } else { (-1, -1) };
                        indexes.insert((collection.old(), old), pair);
                        fallback.entry(old).or_insert(pair);
                    }
                    for link in value.list("children") {
                        if link.field("sort_index").is_some() {
                            indexes.insert((collection.old(), link.ptr("collection")), (link.int("sort_index"), -1));
                        }
                    }
                }
            }
            for (slot, list) in lists.iter_mut().enumerate() {
                let parent_is_object = slot != 0 && self.rows[start + slot - 1].target.is_some_and(|h| objects.contains_key(&h.old()));
                let key = |i: usize| {
                    let row = &self.rows[i];
                    let object = row.target.is_some_and(|h| objects.contains_key(&h.old()));
                    let sortable = object || row.collection.is_some();
                    let order = if self.sort == 2 {
                        row.target.and_then(|h| source_collection[i - start]
                            .and_then(|col| indexes.get(&(col.old(), h.old())))
                            .or_else(|| fallback.get(&h.old())))
                            .map(|&(direct, nested)| if parent_is_object { nested } else { direct })
                            .filter(|&index| index >= 0).unwrap_or(i64::MAX)
                    } else { i64::MAX };
                    (!sortable, order, object, extras.contains(&i))
                };
                // Child IDs nested under an object follow its data, animation and modifier rows.
                list.sort_by(|&a, &b| {
                    let (skip_a, order_a, object_a, extra_a) = key(a);
                    let (skip_b, order_b, object_b, extra_b) = key(b);
                    skip_b.cmp(&skip_a).then_with(|| match (skip_a, skip_b) {
                        (true, true) => a.cmp(&b),
                        _ => order_a.cmp(&order_b).then(object_a.cmp(&object_b)).then(extra_a.cmp(&extra_b))
                            .then_with(|| sort_names(self.rows[a].label.as_bytes(), self.rows[b].label.as_bytes())),
                    })
                });
            }
        }

        let mut old: Vec<_> = self.rows.drain(start..).map(Some).collect();
        let mut pending: Vec<_> = lists[0].iter().rev().map(|&i| (i, parent)).collect();
        while let Some((i, parent)) = pending.pop() {
            let Some(mut row) = old[i - start].take() else { continue; };
            let next_parent = if row.exposed {
                let next = self.rows.len();
                row.parent = parent;
                row.depth = parent.map_or(0, |p| self.rows[p].depth + 1);
                self.rows.push(row);
                Some(next)
            } else { parent };
            pending.extend(lists[i - start + 1].iter().rev().filter_map(|&j| {
                (next_parent != parent || old[j - start].as_ref().is_some_and(|v| v.target.is_some_and(|h| objects.contains_key(&h.old()))))
                    .then_some((j, next_parent))
            }));
        }
    }

    fn layer_collection(&mut self, scene: Handle, layer: Value<'a>, parent: Option<usize>, root: bool) {
        let Some(collection) = layer.follow("collection") else { return; };
        let excluded = layer.int("flag") & 16 != 0;
        let node = if root || !excluded || self.restrict & 1 != 0 {
            let id = self.id(collection.old()).or_else(|| self.owned(scene.old(), collection.old()));
            let key = StoreKey { id: if root { scene.old() } else { collection.old() }, kind: if root { 40 } else { 38 }, nr: 0 };
            let flag = if collection.ptr("id.lib") != 0 || collection.ptr("id.override_library") != 0 { CLOSED } else { 0 };
            let node = self.row(key, parent, id, if root { "Scene Collection" } else { collection.id_name() }, flag);
            self.rows[node].collection = id;
            self.rows[node].layer_collection = self.owned(scene.old(), layer.old());
            if root { self.rows[node].close(false); }
            Some(node)
        } else { parent };
        for child in layer.list("layer_collections") { self.layer_collection(scene, child, node, false); }
        if !excluded && self.filter & 4 == 0 {
            for object in collection.list("gobject").filter_map(|link| link.follow("ob")) { self.layer_object(object, node); }
        }
    }

    fn collection(&mut self, value: Value<'a>, row: usize, objects: bool, path: &mut HashSet<u64>) {
        if !path.insert(value.old()) { return; }
        for child in value.list("children").filter_map(|link| link.follow("collection")) {
            if path.contains(&child.old()) { continue; }
            let item = self.id_row(child, Some(row));
            self.rows[item].collection = self.id(child.old());
            self.collection(child, item, objects, path);
        }
        if objects { self.objects(value.list("gobject").filter_map(|link| link.follow("ob")), Some(row)); }
        path.remove(&value.old());
    }

    fn scene_contents(&mut self, scene: Handle, value: Value<'a>, row: usize, scenes_mode: bool) -> Result<()> {
        let layers = self.sub(scene, row, 19, 0, None, "View Layers");
        for (i, layer) in value.list("view_layers").enumerate() {
            self.sub(scene, layers, 20, i as i16, self.owned(scene.old(), layer.old()), layer.string("name"));
        }
        if let Some(world) = value.follow("world") { self.id_row(world, Some(row)); }
        if let Some(root) = value.follow("master_collection") {
            let target = self.owned(scene.old(), root.old());
            let group = self.sub(scene, row, 39, 0, target, "Scene Collection");
            self.rows[group].collection = target;
            self.collection(root, group, !scenes_mode, &mut HashSet::new());
        }
        let objects = self.sub(scene, row, 41, 0, None, "Objects");
        let engine = self.engine;
        self.objects(engine.paths_scene_objects(scene)?.into_iter().filter_map(|id| engine.value(id).ok()), Some(objects));
        self.contents(value, scene, row);
        Ok(())
    }

    fn override_hierarchies(&mut self, schema: OutlinerRnaSchema) -> Result<()> {
        let file = self.engine.document();
        let mut ids = HashMap::new();
        let mut roots = HashMap::<(u64, usize), Vec<Value<'a>>>::new();
        for (kind, &(code, _)) in MAIN_LISTS.iter().enumerate() {
            for value in file.ids(code) {
                let Some(record) = value.follow("id.override_library").filter(|v| v.ptr("reference") != 0) else { continue; };
                let root = record.ptr("hierarchy_root");
                if root == 0 { continue; }
                ids.insert(value.old(), (root, value));
                if root == value.old() {
                    roots.entry((id_library(value), kind)).or_default().push(value);
                }
            }
        }
        let mut edges = HashMap::<u64, Vec<u64>>::new();
        if ids.len() > roots.values().map(Vec::len).sum::<usize>() {
            for (from, to) in ba_blend::linker::apidata_references(file)? {
                let Some(&(root, parent)) = ids.get(&from) else { continue; };
                let Some(&(same_root, child)) = ids.get(&to) else { continue; };
                if root != same_root || parent.ty() == "Object" && parent.ptr("parent") == to { continue; }
                let object_parent = child.ptr("parent");
                let target = if child.ty() == "Object" && ids.get(&object_parent).is_some_and(|&(other, _)| root == other) {
                    object_parent
                } else { to };
                if from != target { edges.entry(from).or_default().push(target); }
            }
            for object in file.ids("OB") {
                let Some(&(root, _)) = ids.get(&object.old()) else { continue; };
                let parent = object.ptr("parent");
                if ids.get(&parent).is_some_and(|&(other, _)|root == other) {
                    edges.entry(parent).or_default().push(object.old());
                }
            }
        }
        let current = self.row(StoreKey { id: 0, kind: 36, nr: -1 }, None, None, "Current File", 0);
        for library in std::iter::once(None).chain(file.ids("LI").map(Some)) {
            let address = library.map_or(0, |lib| lib.old());
            if !roots.keys().any(|&(lib, _)|lib == address) {
                if library.is_none() {
                    self.row(StoreKey { id: 0, kind: 36, nr: -2 }, Some(current), None, "No Library Overrides", CLOSED);
                }
                continue;
            }
            let owner = library.map_or(current, |lib|self.id_row(lib, None));
            for (kind, &(_, property)) in MAIN_LISTS.iter().enumerate() {
                let Some(group) = roots.remove(&(address, kind)) else { continue; };
                let parent = self.row(StoreKey { id: address, kind: 36, nr: kind as i16 },
                    Some(owner), None, id_group_name(schema, property), CLOSED);
                for value in group {
                    self.override_hierarchy_row(value, parent, &ids, &edges, &mut HashSet::new());
                }
            }
        }
        Ok(())
    }

    fn override_hierarchy_row(&mut self, value: Value<'a>, parent: usize,
        ids: &HashMap<u64, (u64, Value<'a>)>, edges: &HashMap<u64, Vec<u64>>, path: &mut HashSet<u64>)
    {
        let old = value.old();
        if !path.insert(old) { return; }
        let row = self.id_row(value, Some(parent));
        if let Some(children) = edges.get(&old) {
            if self.rows[row].closed() {
                self.rows[row].lazy_children = children.iter().any(|child| !path.contains(child));
            } else {
                let mut siblings = HashSet::new();
                for &child in children {
                    if siblings.insert(child) { self.override_hierarchy_row(ids[&child].1, row, ids, edges, path); }
                }
            }
        }
        path.remove(&old);
    }

    fn datablock_groups(&mut self, schema: OutlinerRnaSchema, mode: i64, filter_type: Option<u16>) -> Result<()> {
        let engine = self.engine;
        let file = engine.document();
        if mode == 7 {
            let mut visited = HashSet::new();
            self.library_tree(schema, None, None, filter_type, &mut visited)?;
            for library in file.ids("LI").filter(|library| library.ptr("archive_parent_library") == 0) {
                self.library_tree(schema, Some(library), None, filter_type, &mut visited)?;
            }
            for library in file.ids("LI") {
                self.library_tree(schema, Some(library), None, filter_type, &mut visited)?;
            }
            return Ok(());
        }
        for (nr, &(code, property)) in MAIN_LISTS.iter().enumerate() {
            if filter_type.is_some_and(|f| f != u16::from_le_bytes(code.as_bytes().try_into().unwrap())) { continue; }
            if mode == 14 && matches!(code, "LI" | "SC" | "WS" | "WM") { continue; }
            let show_system_overrides = self.filter & 32 != 0;
            let mut ids = file.ids(code).filter(|&v| {
                if mode == 14 {
                    let field = |name, nested| v.int(if v.ty() == "ID" { name } else { nested });
                    let fake = i64::from(field("flag", "id.flag") & (1 << 9) != 0);
                    let tag = field("tag", "id.tag");
                    let users = engine.doc.bulk_id_users(v.old()) - fake;
                    users <= i64::from(tag & (1 << 5) != 0 || tag & (1 << 4) != 0 && users == 1)
                } else {
                    id_library(v) == 0 && v.follow("id.override_library").is_some_and(|over| over.ptr("reference") != 0 &&
                        over.list("properties").any(|prop| show_system_overrides ||
                            prop.list("operations").any(|op| op.int("flag") & 256 == 0)))
                }
            }).peekable();
            if ids.peek().is_none() { continue; }
            let group = filter_type.is_none().then(|| self.row(StoreKey { id: 0, kind: 36, nr: nr as i16 },
                None, None, id_group_name(schema, property), if mode == 14 { CLOSED } else { 0 }));
            for value in ids {
                if mode == 14 { self.id_row(value, group); }
                else if let Some(id) = self.id(value.old()) { self.override_rows(id, value, group); }
            }
        }
        Ok(())
    }

    fn library_tree(&mut self, schema: OutlinerRnaSchema, library: Option<Value<'a>>, parent: Option<usize>,
                    filter_type: Option<u16>, visited: &mut HashSet<u64>) -> Result<()> {
        let address = library.map_or(0, |lib| lib.old());
        if !visited.insert(address) { return Ok(()); }
        let file = self.engine.document();
        let mut root = library.map(|lib| self.id_row(lib, parent));
        for (nr, &(code, property)) in MAIN_LISTS.iter().enumerate() {
            if code == "GD" || filter_type.is_some_and(|f| f != u16::from_le_bytes(code.as_bytes().try_into().unwrap())) {
                continue;
            }
            let mut ids = file.ids(code).filter(|&value| id_library(value) == address).peekable();
            if ids.peek().is_none() { continue; }
            let root = *root.get_or_insert_with(|| self.row(StoreKey { id: 0, kind: 36, nr: -1 }, None, None, "Current File", 0));
            let group = if filter_type.is_none() {
                self.row(StoreKey { id: address, kind: 36, nr: nr as i16 }, Some(root), None, id_group_name(schema, property), CLOSED)
            } else { root };
            for value in ids {
                let row = self.id_row(value, Some(group));
                let Some(id) = self.id(value.old()) else { continue; };
                match code {
                    "SC" => self.scene_contents(id, value, row, false)?,
                    "GR" => {
                        self.rows[row].collection = Some(id);
                        self.collection(value, row, true, &mut HashSet::new());
                    }
                    _ => self.contents(value, id, row),
                }
            }
        }
        if address != 0 {
            for child in file.ids("LI").filter(|lib| lib.ptr("archive_parent_library") == address) {
                self.library_tree(schema, Some(child), root, filter_type, visited)?;
            }
        }
        Ok(())
    }
}

impl NativeEngine {
    pub fn outliner_unlink_linestyle_texture(&mut self, line: Handle, index: usize, texture: Handle) -> Result<()> {
        self.writable(line)?;
        let value = self.value(line)?;
        if value.ty() != "FreestyleLineStyle" { return Err(ShimError::value("expected a Freestyle line style")); }
        let slot = value.pointers("mtex").nth(index).and_then(|old| value.local_get(old))
            .filter(|slot| slot.ptr("tex") == texture.old()).map(|slot| Key::data(line.old(), slot.old()));
        if let Some(slot) = slot { self.edit(|edit| edit.ptr(slot, "tex", 0))?; }
        Ok(())
    }

    pub fn outliner_delete_id(&mut self, id: Handle) -> Result<()> {
        if self.kind(id)? == super::Kind::Library {
            self.outliner_remove_library(id)
        } else if self.value(id)?.ty() == "ID" {
            self.edit(|e| {
                super::ids::clear_pointers(e, id.old(), &HashSet::new())?;
                e.delete(id.key)
            })
        } else if self.value(id)?.ptr("id.lib") != 0 {
            self.remove_id_impl(id, true, true).map(|_| ())
        } else {
            self.remove_unlinking(id).map(|_| ())
        }
    }

    pub fn outliner_toggle_modifier(&mut self, modifier: Handle, mask: i64) -> Result<()> {
        self.writable(modifier)?;
        let v = self.value(modifier)?;
        let field = if v.field("modifier.mode").is_some() { "modifier.mode" } else { "mode" };
        let mode = v.int(field);
        self.edit(|e| e.int(modifier.key, field, mode ^ mask))
    }

    pub fn outliner_animation_drivers(&mut self, animation: Handle, clear: bool) -> Result<()> {
        self.writable(animation)?;
        let v = self.value(animation)?;
        let owner = animation.owner();
        if clear {
            let root = v.ptr("drivers.first");
            if root == 0 { return Ok(()); }
            let owned = ba_blend::linker::apidata_owned_subtree(self.document(), owner, root)?;
            self.edit(|e| {
                e.ptr(animation.key, "drivers.first", 0)?;
                e.ptr(animation.key, "drivers.last", 0)?;
                for old in owned { e.delete(Key::data(owner, old))?; }
                Ok(())
            })?;
            return Ok(());
        }
        let curves = v.list("drivers").map(|curve| (curve.old(), curve.int("flag"), curve.ptr("driver"))).collect::<Vec<_>>();
        for (old, flags, channel) in curves {
            let curve = self.handle(Key::data(owner, old))?;
            if flags & (1 << 10) != 0 { self.edit(|e| e.int(curve.key, "flag", flags & !(1 << 10)))?; }
            if channel != 0 { self.driver_set_valid(curve, true)?; }
        }
        Ok(())
    }

    pub fn outliner_data_action(&mut self, scene: Handle, kind: i16, targets: &[Handle], action: &str) -> Result<()> {
        if kind == 30 {
            for &target in targets {
                if target.old() == target.owner() { self.outliner_select_linked(scene, target)?; }
            }
            return Ok(());
        }
        let (field, selected, hidden, hide_clears) = match kind {
            5 => ("flag", 1, 1 << 6, 1),
            6 => ("flag", 1, 1 << 10, 7),
            14 => ("flag", 7 << 6, 0, 7 << 6),
            26 => ("flag", 1, 1 << 5, 0),
            37 => ("flag", 1 << 5, 1, 0),
            _ => return Err(ShimError::value("unsupported Outliner data kind")),
        };
        let mut changes = Vec::with_capacity(targets.len());
        let mut active_strip = None;
        let strip_editor = self.value(scene)?.follow("ed");
        let strip_list = strip_editor.map(|v| v.follow("current_meta_strip").unwrap_or(v));
        let strip_members: HashSet<_> = if kind == 26 {
            strip_list.into_iter().flat_map(|v| v.list("seqbase")).map(Value::old).collect()
        } else { HashSet::new() };
        for &target in targets {
            if self.writable(target).is_err() { continue; }
            let value = self.value(target)?;
            if kind == 26 && !strip_members.contains(&target.old()) { continue; }
            let flags = value.int(field);
            let updated = match action {
                "SELECT" => { if kind == 26 { active_strip = Some(target); } flags | selected }
                "DESELECT" => flags & !selected,
                "HIDE" => (flags | hidden) & !hide_clears,
                "UNHIDE" => flags & !hidden,
                _ => return Err(ShimError::value("invalid Outliner data action")),
            };
            if updated != flags { changes.push((target.key, field, updated)); }
            if kind == 14 && matches!(action, "HIDE" | "UNHIDE") {
                let flags = value.int("drawflag");
                let updated = if action == "HIDE" { flags | 2 } else { flags & !2 };
                if updated != flags { changes.push((target.key, "drawflag", updated)); }
            }
        }
        let active = active_strip.zip(strip_editor).map(|(strip, ed)| (strip.old(), ed.old()));
        self.edit(|e| {
            for (key, field, flags) in changes { e.int(key, field, flags)?; }
            if let Some((strip, ed)) = active { e.ptr(Key::data(scene.old(), ed), "act_strip", strip)?; }
            Ok(())
        })
    }

    pub fn outliner_studio_page(&self, space: Handle, scene: Handle, schema: OutlinerRnaSchema) -> Result<Arc<OutlinerPage>> {
        let generation=self.doc_generation();
        let mut pages=self.outliner_pages.lock().unwrap_or_else(|err|err.into_inner());
        if pages.generation!=generation {
            pages.views.clear();
            pages.generation=generation;
        }
        if let Some(view)=pages.views.get(&(space,scene)){return Ok(Arc::clone(view));}
        let tree=self.outliner_tree(space,scene,schema)?;
        let view=Arc::new(OutlinerPage {visible:tree.visible(),tree});
        pages.views.insert((space,scene),Arc::clone(&view));
        Ok(view)
    }

    pub fn outliner_tree(&self, space: Handle, scene: Handle, schema: OutlinerRnaSchema) -> Result<OutlinerTree> {
        let record = self.value(space)?;
        if !matches!(record.ty(), "SpaceOutliner" | "SpaceOops") {
            return Err(ShimError::value("expected an Outliner space"));
        }
        let store = record.follow("treestore");
        let data = store.map_or(0, |v| v.ptr("data"));
        let stored = store.into_iter().flat_map(|store| store.array("data").take(store.int("usedelem").max(0) as usize))
            .filter_map(|v| Some(Stored {
                key: StoreKey { id: v.ptr("id"), kind: v.int("type") as i16, nr: v.int("nr") as i16 },
                flag: v.int("flag") as u16, flag_offset: v.field("flag")?.offset(),
            })).collect::<Vec<_>>();
        let mut available = HashMap::<StoreKey, VecDeque<usize>>::new();
        for (i, v) in stored.iter().enumerate() { available.entry(v.key).or_default().push_back(i); }
        let mode = record.int("outlinevis");
        let sync = matches!(mode, 0 | 15) && record.int("flag") & 32 != 0;
        let mut builder = Builder { engine: self, rows: Vec::new(), stored: &stored, available,
            filter: record.int("filter"), restrict: record.int("show_restrict_flags"),
            sort: if record.field("sort_method").is_some() { record.int("sort_method") } else { 1 },
            state: record.int("filter_state") };
        let sc = self.value(scene)?;
        match mode {
            15 => {
                for (i, layer) in sc.list("view_layers").enumerate() {
                    let parent = if builder.filter & (1 << 18) == 0 {
                        let target = builder.owned(scene.old(), layer.old());
                        Some(builder.row(StoreKey { id: scene.old(), kind: 20, nr: i as i16 }, None, target, layer.string("name"), 0))
                    } else {
                        if self.view_layer()?.old() != layer.old() { continue; }
                        None
                    };
                    let start = builder.rows.len();
                    let bases: HashMap<_, _> = layer.list("object_bases")
                        .map(|base| (base.ptr("object"), (base.int("flag"), base.old() == layer.ptr("basact")))).collect();
                    if builder.filter & (1 << 17) != 0 {
                        if builder.filter & 4 == 0 {
                            for object in layer.list("object_bases").filter_map(|base| base.follow("object")) {
                                builder.layer_object(object, parent);
                            }
                        }
                    } else if let Some(root) = layer.list("layer_collections").next() {
                        builder.layer_collection(scene, root, parent, true);
                    }
                    builder.arrange_layer_rows(start, parent, &bases);
                }
            }
            0 => {
                for sc in self.document().ids("SC") {
                    let Some(id) = builder.id(sc.old()) else { continue; };
                    let i = builder.id_row(sc, None);
                    if builder.rows[i].slot.is_none() { builder.rows[i].close(false); }
                    builder.scene_contents(id, sc, i, true)?;
                }
            }
            10 => {
                if let Some(workspace) = self.screen_workspace(None)
                    && let Some(scene) = self.screen_workspace_sequencer_scene(workspace)?
                    && let Some(ed) = self.value(scene)?.follow("ed")
                {
                    builder.sequencer(scene, ed);
                }
            }
            11 => builder.rna_struct(schema, "BlendData", None, None, "", None, -1),
            16 if record.int("lib_override_view_mode") == 1 => builder.override_hierarchies(schema)?,
            7 | 14 | 16 => {
                let filter = (builder.filter & (1 << 19) != 0).then(|| record.int("filter_id_type") as u16).filter(|&v| v != 0);
                builder.datablock_groups(schema, mode, filter)?;
            }
            _ => {}
        }
        let query = record.string("search_string");
        if !query.is_empty() {
            let settings = record.int("search_flags");
            let query = if settings & 1 == 0 { query.to_lowercase() } else { query.to_owned() };
            for i in (0..builder.rows.len()).rev() {
                let row = &mut builder.rows[i];
                let label = if settings & 1 == 0 { row.label.to_lowercase() } else { row.label.clone() };
                row.exposed = if settings & 2 == 0 { label.contains(&query) } else { label == query };
                row.set(16, row.exposed);
            }
            for i in (0..builder.rows.len()).rev() {
                if builder.rows[i].exposed && let Some(parent) = builder.rows[i].parent {
                    builder.rows[parent].exposed = true;
                }
            }
        }
        let rows = builder.rows;
        Ok(OutlinerTree { rows, stored, space, store: store.map_or(0, |v| v.old()), data, sync })
    }

    pub fn outliner_commit_tree(&mut self, tree: &OutlinerTree) -> Result<()> {
        self.writable(tree.space)?;
        let owner = tree.space.owner();
        let endian = self.document().header().endian;
        let mut last_changed_occurrence = HashMap::new();
        for (index, row) in tree.rows.iter().enumerate() {
            if row.slot.is_none() && row.flag != row.initial { last_changed_occurrence.insert(row.key, index); }
        }
        let needs_slot = |index, row: &OutlinerRow| row.slot.is_none()
            && last_changed_occurrence.get(&row.key).is_some_and(|&last| index <= last);
        let added = tree.rows.iter().enumerate().filter(|(index, row)| needs_slot(*index, row)).count();
        let old_data = Key::data(owner, tree.data);
        self.edit(|edit| {
            if added == 0 {
                for row in &tree.rows {
                    if let Some(i) = row.slot && tree.stored[i].flag != row.flag {
                        let mut bytes = [0; 2];
                        write_uint(endian, &mut bytes, u64::from(row.flag))?;
                        edit.patch_data(old_data, tree.stored[i].flag_offset, &bytes)?;
                    }
                }
                return Ok(());
            }
            let store = if tree.store == 0 { edit.add(owner, "TreeStore", 1)? } else { Key::data(owner, tree.store) };
            let count = tree.stored.len().checked_add(added).ok_or_else(|| ShimError::range("too many Outliner rows"))?;
            let data = edit.add(owner, "TreeStoreElem", count)?;
            let bytes = edit.bytes_mut(data)?;
            let stride = bytes.len() / count;
            let mut next = tree.stored.len();
            let mut write = |i: usize, key: StoreKey, flag: u16| -> Result<()> {
                let row = &mut bytes[i * stride..][..stride];
                write_uint(endian, &mut row[..2], u64::from(key.kind as u16))?;
                write_uint(endian, &mut row[2..4], u64::from(key.nr as u16))?;
                write_uint(endian, &mut row[4..6], u64::from(flag))?;
                write_uint(endian, &mut row[8..], key.id)
            };
            for (i, row) in tree.stored.iter().enumerate() { write(i, row.key, row.flag)?; }
            for (index, row) in tree.rows.iter().enumerate() {
                if let Some(slot) = row.slot {
                    write(slot, row.key, row.flag)?;
                } else if needs_slot(index, row) {
                    write(next, row.key, row.flag)?;
                    next += 1;
                }
            }
            edit.int(store, "usedelem", i64::try_from(count).map_err(|_| ShimError::range("too many Outliner rows"))?)?;
            edit.ptr(store, "data", data.old())?;
            edit.ptr(tree.space.key, "treestore", store.old())?;
            if tree.data != 0 { edit.delete(old_data)?; }
            Ok(())
        })
    }

    pub fn outliner_sync_selection(&mut self, tree: &OutlinerTree) -> Result<()> {
        if !tree.sync || tree.rows.is_empty() { return Ok(()); }
        let mut state = HashMap::new();
        let mut active = None;
        for row in &tree.rows {
            if row.key.kind != 0 || !row.exposed { continue; }
            let Some(object) = row.target else { continue; };
            if self.value(object)?.ty() != "Object" { continue; }
            *state.entry(object).or_insert(false) |= row.selected();
            if row.active() { active = Some(object); }
        }
        let layer = self.view_layer()?;
        let layer_record = self.value(layer)?;
        let view = super::view_data(Some(&self.doc.cache), layer.key, layer_record);
        let changes: Vec<_> = state.into_iter().flat_map(|(object, selected)| {
            view.bases_for(object.old()).iter().copied().enumerate().filter_map(move |(i, base)| {
                let flags = layer_record.local_get(base)?.int("flag");
                let select = selected && i == 0 && flags & 4 != 0;
                ((flags & 1 != 0) != select).then_some((base, select))
            })
        }).collect();
        let active_base = active.and_then(|h| view.bases_for(h.old()).first().copied());
        self.apply_view_selection(layer, &changes, active_base)
    }

    pub fn outliner_focus_filter(&mut self, area: Handle, space: Handle) -> Result<()> {
        let item = self.value(area)?.list("regionbase").find(|v| v.int("regiontype") == 1);
        if let Some(item) = item {
            let header = self.handle(Key::data(area.owner(), item.old()))?;
            self.editor_clipboard.outliner_request = Some(OutlinerRequest::FocusFilter { area, header, space });
        }
        Ok(())
    }

    pub fn outliner_open_orphans(&mut self, scene: Handle) {
        self.editor_clipboard.outliner_request = Some(OutlinerRequest::OpenOrphans { scene });
    }

    pub fn outliner_request_relocate(&mut self, id: Handle, library: bool) {
        self.editor_clipboard.outliner_request = Some(if library {
            OutlinerRequest::RelocateLibrary { library: id }
        } else { OutlinerRequest::RelocateId { id } });
    }

    pub fn outliner_pending_relocation(&self, library: bool) -> Option<Handle> {
        match self.editor_clipboard.outliner_request {
            Some(OutlinerRequest::RelocateLibrary { library: id }) if library => Some(id),
            Some(OutlinerRequest::RelocateId { id }) if !library => Some(id),
            _ => None,
        }
    }

    pub fn outliner_finish_relocation(&mut self, library: bool) {
        if self.outliner_pending_relocation(library).is_some() { self.editor_clipboard.outliner_request = None; }
    }

    pub fn take_outliner_request(&mut self) -> Option<OutlinerRequest> {
        self.editor_clipboard.outliner_request.take()
    }

    pub fn outliner_clear_filter(&mut self, space: Handle) -> Result<()> {
        self.writable(space)?;
        self.edit(|edit| edit.string(space.key, "search_string", ""))
    }

    pub fn outliner_scroll(&mut self, region: Handle, rows: usize, delta: f32) -> Result<()> {
        let v = self.value(region)?;
        let ymax = v.float("v2d.cur.ymax");
        let ymin = v.float("v2d.cur.ymin");
        const UNIT: f32 = 20.0;
        let lower = ymin.min(-UNIT * (rows + 1) as f32);
        let offset = if ymax + delta > -UNIT { -ymax }
            else if ymin + delta < lower { lower - ymin }
            else { delta };
        if offset == 0.0 { return Ok(()); }
        self.edit(|edit| {
            edit.floats(region.key, "v2d.cur.ymin", &[ymin + offset])?;
            edit.floats(region.key, "v2d.cur.ymax", &[ymax + offset])
        })
    }
}
