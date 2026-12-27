//! One record format for every interface tree a session draws: the bundled
//! `bl_ui` classes, views with items, and add-on panels. Producers build the JSON
//! form `{"type": "row", "props": {...}, "children": [...]}`; [`Node::from_json`]
//! converts it and [`encode`] packs it for the client.

use serde::{Deserialize, Serialize};

const VERSION: u8 = 1;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum Value {
    #[default]
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    List(Vec<Value>),
    Map(Vec<(String, Value)>),
}

impl Value {
    pub fn get(&self, key: &str) -> Option<&Value> {
        match self {
            Self::Map(entries) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
    pub fn as_str(&self) -> Option<&str> {
        match self { Self::Str(s) => Some(s), _ => None }
    }
    pub fn as_bool(&self) -> Option<bool> {
        match self { Self::Bool(b) => Some(*b), _ => None }
    }
    pub fn as_i64(&self) -> Option<i64> {
        match self { Self::Int(n) => Some(*n), Self::Float(f) if f.fract() == 0.0 => Some(*f as i64), _ => None }
    }
    pub fn as_f64(&self) -> Option<f64> {
        match self { Self::Int(n) => Some(*n as f64), Self::Float(f) => Some(*f), _ => None }
    }
    pub fn list(&self) -> &[Value] {
        match self { Self::List(v) => v, _ => &[] }
    }
    pub fn entries(&self) -> &[(String, Value)] {
        match self { Self::Map(v) => v, _ => &[] }
    }

    pub fn from_json(json: &serde_json::Value) -> Self {
        use serde_json::Value as J;
        match json {
            J::Null => Self::Null,
            J::Bool(b) => Self::Bool(*b),
            J::Number(n) => n.as_i64().map_or_else(|| Self::Float(n.as_f64().unwrap_or(f64::NAN)), Self::Int),
            J::String(s) => Self::Str(s.clone()),
            J::Array(v) => Self::List(v.iter().map(Self::from_json).collect()),
            J::Object(m) => Self::Map(m.iter().map(|(k, v)| (k.clone(), Self::from_json(v))).collect()),
        }
    }

    pub fn to_json(&self) -> serde_json::Value {
        use serde_json::Value as J;
        match self {
            Self::Null => J::Null,
            Self::Bool(b) => J::Bool(*b),
            Self::Int(n) => J::from(*n),
            Self::Float(f) => serde_json::Number::from_f64(*f).map_or(J::Null, J::Number),
            Self::Str(s) => J::String(s.clone()),
            Self::List(v) => J::Array(v.iter().map(Self::to_json).collect()),
            Self::Map(m) => J::Object(m.iter().map(|(k, v)| (k.clone(), v.to_json())).collect()),
        }
    }
}

/// One layout item. `kind` names the `UILayout` method that produced it
/// (`row`, `prop`, `operator`, `template_list`, `view`, ...); `props` holds its
/// arguments and layout state, omitting defaults.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Node {
    pub kind: String,
    pub props: Vec<(String, Value)>,
    pub children: Vec<Node>,
}

impl Node {
    pub fn new(kind: &str) -> Self {
        Self { kind: kind.to_owned(), ..Self::default() }
    }
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.props.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }
    pub fn str(&self, key: &str) -> &str {
        self.get(key).and_then(Value::as_str).unwrap_or("")
    }
    pub fn flag(&self, key: &str, default: bool) -> bool {
        self.get(key).and_then(Value::as_bool).unwrap_or(default)
    }
    pub fn num(&self, key: &str) -> Option<f64> {
        self.get(key).and_then(Value::as_f64)
    }
    pub fn set(&mut self, key: &str, value: Value) {
        match self.props.iter_mut().find(|(k, _)| k == key) {
            Some(entry) => entry.1 = value,
            None => self.props.push((key.to_owned(), value)),
        }
    }

    pub fn from_json(json: &serde_json::Value) -> Option<Self> {
        let kind = json.get("type")?.as_str()?.to_owned();
        let props = json.get("props").and_then(serde_json::Value::as_object).map_or_else(Vec::new, |m| {
            m.iter().map(|(k, v)| (k.clone(), Value::from_json(v))).collect()
        });
        let children = json.get("children").and_then(serde_json::Value::as_array).map_or_else(
            || Some(Vec::new()),
            |v| v.iter().map(Self::from_json).collect(),
        )?;
        Some(Self { kind, props, children })
    }
}

pub fn encode(root: &Node) -> Result<Vec<u8>, postcard::Error> {
    postcard::to_extend(root, vec![VERSION])
}

pub fn decode(bytes: &[u8]) -> Result<Node, postcard::Error> {
    match bytes.split_first() {
        Some((&VERSION, rest)) => postcard::from_bytes(rest),
        _ => Err(postcard::Error::DeserializeBadEncoding),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed_record_round_trips_the_json_form() {
        let json = serde_json::json!({"type": "column", "props": {"use_property_split": true}, "children": [
            {"type": "prop", "props": {"owner": "bpy.data.objects[\"Cube\"]", "id": "location",
                "rna": {"type": "FLOAT", "value": [1.0, -2.5, 0.0], "min": -10}}},
        ]});
        let node = Node::from_json(&json).unwrap();
        assert_eq!(decode(&encode(&node).unwrap()).unwrap(), node);
        assert!(decode(&[VERSION + 1]).is_err());
    }
}
