use super::{Action, ActionType, Binding, navigation::{Axis, Fly, FlyDirection, Grab, Haptic, HapticMode,
    InputRegion, Motion, Operation, TeleportOptions, Trigger}};
use std::{collections::BTreeMap, sync::atomic::{AtomicU32, Ordering}};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind { Map, Item, Binding, UserPath, ComponentPath }

impl Kind {
    pub fn name(self) -> &'static str {
        match self { Self::Map => "XrActionMap", Self::Item => "XrActionMapItem", Self::Binding => "XrActionMapBinding",
            Self::UserPath => "XrUserPath", Self::ComponentPath => "XrComponentPath" }
    }
    pub fn collection(self) -> &'static str {
        match self { Self::Map => "actionmaps", Self::Item => "actionmap_items", Self::Binding => "bindings",
            Self::UserPath => "user_paths", Self::ComponentPath => "component_paths" }
    }
    pub fn from_collection(name: &str) -> Option<Self> {
        [Self::Map, Self::Item, Self::Binding, Self::UserPath, Self::ComponentPath].into_iter().find(|k| k.collection() == name)
    }
    fn parent(self) -> Option<Self> {
        match self { Self::Map => None, Self::Item => Some(Self::Map), Self::Binding | Self::UserPath => Some(Self::Item),
            Self::ComponentPath => Some(Self::Binding) }
    }
    fn path(self) -> bool { matches!(self, Self::UserPath | Self::ComponentPath) }
}

#[derive(Clone, Debug)]
pub enum Value {
    Text(String), Int(i32), Float(f32), Bool(bool), Vec2([f32; 2]), Vec3([f32; 3]), Vec4([f32; 4]),
}

impl Value {
    pub fn text(&self) -> Option<&str> { if let Self::Text(s) = self { Some(s) } else { None } }
    pub fn flag(&self) -> bool { matches!(self, Self::Bool(true)) }
    pub fn float(&self, default: f32) -> f32 {
        match self { Self::Int(n) => *n as f32, Self::Float(n) => *n, _ => default }
    }
}

#[derive(Clone)]
pub struct Record {
    pub kind: Kind,
    pub name: String,
    parent: u32,
    fields: BTreeMap<&'static str, Value>,
    children: Vec<u32>,
    operator: BTreeMap<String, Value>,
}

impl Record {
    fn new(kind: Kind, parent: u32, name: String) -> Self {
        use Value::*;
        let fields = match kind {
            Kind::Map => BTreeMap::from([("selected_item", Int(0))]),
            Kind::Item => BTreeMap::from([
                ("type", Text("FLOAT".into())), ("op", Text(String::new())), ("op_mode", Text("PRESS".into())),
                ("bimanual", Bool(false)), ("pose_is_controller_grip", Bool(false)), ("pose_is_controller_aim", Bool(false)),
                ("haptic_name", Text(String::new())), ("haptic_match_user_paths", Bool(false)),
                ("haptic_duration", Float(0.)), ("haptic_frequency", Float(0.)), ("haptic_amplitude", Float(0.)),
                ("haptic_mode", Text("PRESS".into())), ("selected_binding", Int(0)),
            ]),
            Kind::Binding => BTreeMap::from([
                ("profile", Text(String::new())), ("threshold", Float(0.3)), ("axis0_region", Text("ANY".into())),
                ("axis1_region", Text("ANY".into())), ("pose_location", Vec3([0.; 3])), ("pose_rotation", Vec3([0.; 3])),
            ]),
            _ => BTreeMap::new(),
        };
        Self { kind, name, fields, parent, children: Vec::new(), operator: BTreeMap::new() }
    }
    pub fn fields(&self) -> impl Iterator<Item = (&'static str, &Value)> {
        self.fields.iter().map(|(&k, v)| (k, v))
    }
    pub fn text(&self, key: &str) -> Option<&str> { self.fields.get(key)?.text() }
    pub fn op_name(&self) -> &str {
        match self.text("op").unwrap_or("") {
            "wm.xr_navigation_grab" => "XR Navigation Grab",
            "wm.xr_navigation_fly" => "XR Navigation Fly",
            "wm.xr_navigation_teleport" => "XR Navigation Teleport",
            "wm.xr_navigation_reset" => "XR Navigation Reset",
            "wm.xr_navigation_swap_hands" => "XR Navigation Swap Hands",
            name => name,
        }
    }
    pub fn operator_field(&self, key: &str) -> Option<&Value> { self.operator.get(key) }
    pub fn operator_properties(&self) -> impl Iterator<Item = (&str, &Value)> {
        self.operator.iter().map(|(k,v)| (k.as_str(),v))
    }
    fn operation(&self) -> Operation {
        let flag = |key, default| self.operator_field(key).map_or(default, Value::flag);
        let number = |key, default| self.operator_field(key).map_or(default, |v| v.float(default));
        let float = |key| self.fields.get(key).map_or(0., |v| v.float(0.));
        let boolean = |key| self.fields.get(key).is_some_and(Value::flag);
        let array = |key, default| match self.operator_field(key) { Some(Value::Vec4(color)) => *color, _ => default };
        let motion = match self.text("op").unwrap_or("") {
            "wm.xr_navigation_grab" => Motion::Grab(Grab {
                location: flag("lock_location", false), elevation: flag("lock_location_z", false),
                rotation: flag("lock_rotation", false), upright: flag("lock_rotation_z", false), scale: flag("lock_scale", false),
            }),
            "wm.xr_navigation_fly" => Motion::Fly([false,true].map(|alt| {
                let key = |first,second| if alt { second } else { first };
                let interpolation = |key| match self.operator_field(key) {
                    Some(Value::Vec2([_, y])) => Some(y.clamp(0., 1.)), _ => None,
                };
                let [p, q] = ["speed_interpolation0", "speed_interpolation1"].map(interpolation);
                Fly { direction: self.operator_field(key("mode","alt_mode")).and_then(Value::text).and_then(FlyDirection::parse).unwrap_or_default(),
                    lock_elevation: flag(key("lock_location_z","alt_lock_location_z"), false),
                    lock_direction: flag(key("lock_direction","alt_lock_direction"), false),
                    frame_based: flag("speed_frame_based", false), turn_factor: number("turn_speed_factor",1./3.).clamp(0., 1.),
                    fly_factor: number("fly_speed_factor",1./3.).clamp(0., 1.), threshold: 0.,
                    interpolation: (p.is_some() || q.is_some()).then(|| [p.unwrap_or(0.), q.unwrap_or(1.)]),
                    snap_threshold: number("snap_turn_threshold",0.95).clamp(0., 1.),
                    snap: true, invert: false, turn_amount: std::f32::consts::FRAC_PI_6, turn_speed: std::f32::consts::FRAC_PI_2 }
            })),
            "wm.xr_navigation_teleport" => Motion::Teleport(TeleportOptions {
                selectable: flag("selectable_only", true), force: number("force", 8.5).max(0.), range: number("range", 0.15).max(0.),
                line_width: number("ray_line_width", 6.).max(0.), dest_width: number("destination_indicator_width", 0.18).max(0.),
                colors: [array("miss_color", [1.,0.35,0.35,1.]), array("hit_color", [0.4,0.6,0.9,1.]),
                    array("fallback_color", [0.5,0.45,0.8,1.])],
            }),
            "wm.xr_navigation_reset" => Motion::Reset([flag("location",true),flag("rotation",true),flag("scale",true)]),
            "wm.xr_navigation_swap_hands" => Motion::Swap,
            _ => Motion::None,
        };
        let trigger = match self.text("op_mode") { Some("MODAL") => Trigger::Modal, Some("RELEASE") => Trigger::Release, _ => Trigger::Press };
        let haptic = self.text("haptic_name").filter(|name| !name.is_empty()).map(|name| Haptic {
            action: name.to_owned(), use_input_path: boolean("haptic_match_user_paths"),
            effect: [float("haptic_duration"), float("haptic_frequency"), float("haptic_amplitude")],
            mode: match self.text("haptic_mode") {
                Some("RELEASE") => HapticMode::Release, Some("PRESS_RELEASE") => HapticMode::Both,
                Some("REPEAT") => HapticMode::Repeat, _ => HapticMode::Press,
            },
        });
        Operation { trigger, bimanual: boolean("bimanual"), motion, haptic }
    }

    fn vec3(&self, key: &str) -> [f32; 3] {
        match self.fields.get(key) { Some(Value::Vec3(value)) => *value, _ => [0.; 3] }
    }
}

pub struct Maps {
    maps: Vec<u32>,
    records: BTreeMap<u32, Record>,
    pub active: i32,
    pub selected: i32,
}

impl Default for Maps {
    fn default() -> Self { Self { maps: Vec::new(), records: BTreeMap::new(), active: 0, selected: 0 } }
}

impl Maps {
    pub fn record(&self, id: u32) -> Option<&Record> { self.records.get(&id) }

    pub fn list(&self, parent: u32, kind: Kind) -> impl Iterator<Item = (u32, &Record)> {
        let items = if parent == 0 && kind == Kind::Map { &self.maps[..] }
            else { self.records.get(&parent).map_or(&[][..], |record| record.children.as_slice()) };
        items.iter().filter_map(move |&id| self.records.get(&id).filter(|record| record.kind == kind).map(|record| (id, record)))
    }

    pub fn find(&self, parent: u32, kind: Kind, name: &str) -> Option<u32> {
        self.list(parent, kind).find_map(|(id, record)| (record.name == name).then_some(id))
    }

    fn name(&self, name: &str, parent: u32, kind: Kind, except: u32) -> String {
        let limit = match kind { Kind::ComponentPath => 191, Kind::UserPath => 63, _ => 63 };
        fn prefix(text: &str, limit: usize) -> &str { &text[..text.floor_char_boundary(limit.min(text.len()))] }
        let name = prefix(name, limit);
        let exists = |name: &str| self.list(parent, kind).any(|(id, record)| id != except && record.name == name);
        if kind.path() || !exists(name) { return name.to_owned(); }
        let fallback = match kind { Kind::Map => "actionmap", Kind::Item => "action", Kind::Binding => "binding", _ => unreachable!() };
        for base in [name,fallback] {
            for i in 1_u32.. {
                let suffix=i.to_string();
                if base.len()+suffix.len()>limit { break; }
                let name=format!("{base}{suffix}");
                if !exists(&name) { return name; }
            }
        }
        unreachable!()
    }

    fn insert(&mut self, record: Record) -> Option<u32> {
        static NEXT: AtomicU32 = AtomicU32::new(1);
        let id = NEXT.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1)).ok()?;
        if record.parent == 0 { self.maps.push(id); }
        else { self.records.get_mut(&record.parent)?.children.push(id); }
        self.records.insert(id, record);
        Some(id)
    }

    fn parent_matches(&self, parent: u32, kind: Kind) -> bool {
        kind.parent() == self.record(parent).map(|r| r.kind) && (parent == 0 || self.record(parent).is_some())
    }

    pub fn new_record(&mut self, parent: u32, kind: Kind, name: &str, replace: bool) -> Option<u32> {
        if !self.parent_matches(parent, kind) { return None; }
        if replace && !kind.path() && let Some(id) = self.find(parent, kind, name) {
            let record=self.records.get_mut(&id)?;
            if kind == Kind::Map {
                let children=std::mem::take(&mut record.children);
                record.fields.insert("selected_item",Value::Int(0));
                for child in children {self.remove_tree(child);}
            } else if kind == Kind::Item { record.operator.clear(); }
            return Some(id);
        }
        self.insert(Record::new(kind, parent, self.name(name, parent, kind, 0)))
    }

    pub fn duplicate(&mut self, parent: u32, kind: Kind, source: u32) -> Option<u32> {
        if !self.parent_matches(parent, kind) { return None; }
        let mut record = self.record(source)?.clone();
        if record.kind != kind { return None; }
        record.name = self.name(&record.name, parent, kind, 0);
        record.parent = parent;
        let children = std::mem::take(&mut record.children);
        let id = self.insert(record)?;
        for child in children { self.duplicate(id, self.record(child)?.kind, child)?; }
        Some(id)
    }

    fn remove_tree(&mut self, id: u32) {
        if let Some(record) = self.records.remove(&id) {
            for child in record.children { self.remove_tree(child); }
        }
    }

    pub fn remove(&mut self, parent: u32, kind: Kind, id: u32) -> bool {
        if !self.record(id).is_some_and(|r| r.parent == parent && r.kind == kind) { return false; }
        let index=self.list(parent,kind).position(|(row,_)|row==id).unwrap() as i32;
        self.remove_tree(id);
        if parent == 0 {
            self.maps.remove(index as usize);
            if index <= self.active { self.active=(self.active-1).max(0); }
            if index <= self.selected { self.selected=(self.selected-1).max(0); }
        } else if let Some(record) = self.records.get_mut(&parent) {
            record.children.retain(|&item| item != id);
            let key=match kind {Kind::Item=>"selected_item",Kind::Binding=>"selected_binding",_=>""};
            if let Some(Value::Int(selected))=record.fields.get_mut(key) && index<=*selected {
                *selected=(*selected-1).max(0);
            }
        }
        true
    }

    pub fn set(&mut self, id: u32, field: &str, mut value: Value) -> bool {
        let Some(record) = self.record(id) else { return false; };
        if field == if record.kind.path() { "path" } else { "name" } {
            let Some(name) = value.text() else { return false; };
            let name = self.name(name, record.parent, record.kind, id);
            self.records.get_mut(&id).unwrap().name = name;
            return true;
        }
        let Some(previous) = record.fields.get(field) else { return false; };
        if std::mem::discriminant(previous) != std::mem::discriminant(&value) { return false; }
        match &mut value {
            Value::Text(text) => {
                let choices: &[_] = match field {
                    "type" => &["FLOAT", "VECTOR2D", "POSE", "VIBRATION"],
                    "op_mode" => &["PRESS", "RELEASE", "MODAL"],
                    "haptic_mode" => &["PRESS", "RELEASE", "PRESS_RELEASE", "REPEAT"],
                    "axis0_region" | "axis1_region" => &["ANY", "POSITIVE", "NEGATIVE"],
                    _ => &[],
                };
                if !choices.is_empty() && !choices.contains(&text.as_str()) { return false; }
                text.truncate(text.floor_char_boundary(if field == "profile" { 255 } else { 63 }));
            }
            Value::Float(n) if matches!(field, "threshold" | "haptic_amplitude") => *n = n.clamp(0., 1.),
            Value::Float(n) => *n = n.max(0.),
            Value::Int(n) => *n = (*n).clamp(i16::MIN as i32, i16::MAX as i32),
            _ => (),
        }
        let record = self.records.get_mut(&id).unwrap();
        if field == "op" && record.text("op") != value.text() { record.operator.clear(); }
        *record.fields.get_mut(field).unwrap() = value;
        true
    }

    pub fn operator_set(&mut self, id: u32, field: String, value: Value) -> bool {
        let Some(record) = self.records.get_mut(&id).filter(|r| r.kind == Kind::Item && r.text("op").is_some_and(|s| !s.is_empty()))
            else { return false; };
        record.operator.insert(field, value);
        true
    }

    pub fn action(&self, id: u32) -> Option<Action> {
        let item = self.record(id)?;
        let kind = match item.text("type")? { "VECTOR2D" => ActionType::Vector, "POSE" => ActionType::Pose,
            "VIBRATION" => ActionType::Vibration, _ => ActionType::Float };
        Some(Action { name: item.name.clone(), kind, user_paths: self.list(id, Kind::UserPath).map(|(_, r)| r.name.clone()).collect(),
            operation: item.operation() })
    }

    pub fn binding(&self, id: u32) -> Option<Binding> {
        let record = self.record(id)?;
        Some(Binding { profile: record.text("profile")?.to_owned(),
            components: self.list(id, Kind::ComponentPath).map(|(_, r)| r.name.clone()).collect(),
            pose_location: record.vec3("pose_location"), pose_rotation: record.vec3("pose_rotation"),
            input: InputRegion { threshold: record.fields.get("threshold").map_or(0., |v| v.float(0.)),
                axes: [Axis::parse(record.text("axis0_region")), Axis::parse(record.text("axis1_region"))] } })
    }
}
