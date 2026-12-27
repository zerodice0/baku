//! Packed little-endian Studio editor data (node editor) over `BKU2`.

use super::{BufDec, BufEnc, check};
use std::io;

#[derive(Clone, Debug, PartialEq)]
pub struct NodesRequest {
    pub window: Option<u64>,
    pub area: u32,
    pub known: u64,
}

impl NodesRequest {
    pub(super) fn encode(&self, out: &mut BufEnc) -> io::Result<()> {
        match self.window {
            Some(w) => {
                out.u8(1);
                out.u64(w);
            }
            None => out.u8(0),
        }
        out.u32(self.area);
        out.u64(self.known);
        Ok(())
    }

    pub(super) fn decode(input: &mut BufDec<'_>) -> io::Result<Self> {
        let window = match input.u8()? {
            0 => None,
            1 => Some(input.u64()?),
            _ => return Err(io::Error::new(io::ErrorKind::InvalidData, "unknown studio window tag")),
        };
        let area = input.u32()?;
        let known = input.u64()?;
        Ok(Self { window, area, known })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Null,
    Number(f64),
    Bool(bool),
    Text(String),
    Array(Vec<f64>),
}

impl Value {
    pub fn from_json(v: &serde_json::Value) -> Self {
        match v {
            serde_json::Value::Number(n) => n.as_f64().map_or(Value::Null, Value::Number),
            serde_json::Value::Bool(b) => Value::Bool(*b),
            serde_json::Value::String(s) => Value::Text(s.clone()),
            serde_json::Value::Array(a) => {
                let mut out = Vec::with_capacity(a.len());
                for item in a {
                    let Some(n) = item.as_f64() else { return Value::Null };
                    out.push(n);
                }
                Value::Array(out)
            }
            _ => Value::Null,
        }
    }

    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Number(n) => Some(*n),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Text(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[f64]> {
        match self {
            Value::Array(a) => Some(a),
            _ => None,
        }
    }

    pub fn to_json(&self) -> serde_json::Value {
        match self {
            Value::Null => serde_json::Value::Null,
            Value::Number(n) => serde_json::json!(n),
            Value::Bool(b) => serde_json::json!(b),
            Value::Text(s) => serde_json::json!(s),
            Value::Array(a) => serde_json::json!(a),
        }
    }

    fn encode(&self, out: &mut BufEnc) -> io::Result<()> {
        match self {
            Value::Null => out.u8(0),
            Value::Number(n) => {
                out.u8(1);
                out.f64(*n)?;
            }
            Value::Bool(b) => {
                out.u8(2);
                out.bool(*b);
            }
            Value::Text(s) => {
                out.u8(3);
                out.str(s)?;
            }
            Value::Array(a) => {
                out.u8(4);
                out.count(a.len())?;
                for &n in a {
                    out.f64(n)?;
                }
            }
        }
        Ok(())
    }

    fn decode(d: &mut BufDec<'_>) -> io::Result<Self> {
        Ok(match d.u8()? {
            0 => Value::Null,
            1 => Value::Number(d.f64()?),
            2 => Value::Bool(d.bool()?),
            3 => Value::Text(d.str()?),
            4 => Value::Array(d.vec(|d| d.f64())?),
            _ => return Err(io::Error::new(io::ErrorKind::InvalidData, "unknown studio value tag")),
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SocketRow {
    pub identifier: String,
    pub name: String,
    pub kind: String,
    pub hidden: bool,
    pub multi: bool,
    pub value: Value,
    pub display_shape: String,
    pub direction: bool,
    pub factor: bool,
    pub choices: Option<Vec<(String, String)>>,
    pub transform_menu: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct OptionRow {
    pub key: String,
    pub label: String,
    pub value: Value,
    pub choices: Vec<(String, String)>,
    pub image: bool,
    pub subtype: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PanelRow {
    pub id: i64,
    pub parent: Option<i64>,
    pub title: String,
    pub closed: bool,
    pub sockets: Vec<String>,
    pub collapsed: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct NodeData {
    pub name: String,
    pub title: String,
    pub kind: String,
    pub label: String,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub selected: bool,
    pub collapsed: bool,
    pub muted: bool,
    pub color: Option<[f32; 4]>,
    pub group_name: Option<String>,
    pub panels: Option<Vec<PanelRow>>,
    pub inputs: Vec<SocketRow>,
    pub outputs: Vec<SocketRow>,
    pub time: Option<f64>,
    pub warnings: Vec<String>,
    pub viewer: bool,
    pub show_options: bool,
    pub parent: Option<u32>,
    pub label_size: f32,
    pub preview: bool,
    pub active_output: bool,
    pub options: Option<Vec<OptionRow>>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LinkRow {
    pub from_node: u32,
    pub to_node: u32,
    pub muted: bool,
    pub invalid: bool,
    pub order: i64,
    pub hidden: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Zone {
    pub input: u32,
    pub output: u32,
    pub members: Vec<u32>,
    pub children: Vec<u32>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WireStyle {
    pub curving: f32,
    pub dash: f32,
    pub links: Vec<(i64, bool)>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DocHeader {
    pub tree: String,
    pub kind: String,
    pub readonly: bool,
    pub path: Vec<(String, String)>,
    pub view: Option<[f32; 4]>,
    pub shader: String,
    pub subtype: String,
    pub engine: String,
    pub light: bool,
    pub show_path: bool,
    pub owner: [String; 3],
    pub active: Option<u32>,
    pub overlays: bool,
    pub timing: bool,
    pub wires: bool,
    pub backdrop: bool,
    pub sidebar: bool,
    pub toolbar: bool,
    pub shelf: bool,
    pub tool: String,
    pub group: bool,
    pub groups: Vec<String>,
    pub zones: Vec<Zone>,
    pub wire_style: WireStyle,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Doc {
    pub header: DocHeader,
    pub nodes: Vec<NodeData>,
    pub links: Vec<(LinkRow, String, String)>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    pub header: Vec<u8>,
    pub nodes: Vec<Vec<u8>>,
    pub links: Vec<u8>,
}

pub const REPLY_SAME: u8 = 0;
pub const REPLY_FULL: u8 = 1;
pub const REPLY_DELTA: u8 = 2;

/// Node and link counts follow the document, so they are bounded by the payload rather than by
/// the interface array limit.
impl BufEnc {
    fn long(&mut self, n: usize) -> io::Result<()> {
        self.u32(u32::try_from(n).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "studio count"))?);
        Ok(())
    }
}

impl BufDec<'_> {
    fn long(&mut self) -> io::Result<usize> { Ok(self.u32()? as usize) }
}

fn encode_pairs(out: &mut BufEnc, pairs: &[(String, String)]) -> io::Result<()> {
    out.count(pairs.len())?;
    for (a, b) in pairs {
        out.str(a)?;
        out.str(b)?;
    }
    Ok(())
}

fn decode_pairs(d: &mut BufDec<'_>) -> io::Result<Vec<(String, String)>> {
    let n = d.count()?;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        out.push((d.str()?, d.str()?));
    }
    Ok(out)
}

fn encode_socket(out: &mut BufEnc, s: &SocketRow) -> io::Result<()> {
    out.str(&s.identifier)?;
    out.str(&s.name)?;
    out.str(&s.kind)?;
    out.bool(s.hidden);
    out.bool(s.multi);
    s.value.encode(out)?;
    out.str(&s.display_shape)?;
    out.bool(s.direction);
    out.bool(s.factor);
    match &s.choices {
        None => out.u8(0),
        Some(c) => {
            out.u8(1);
            encode_pairs(out, c)?;
        }
    }
    out.bool(s.transform_menu);
    Ok(())
}

fn decode_socket(d: &mut BufDec<'_>) -> io::Result<SocketRow> {
    Ok(SocketRow {
        identifier: d.str()?,
        name: d.str()?,
        kind: d.str()?,
        hidden: d.bool()?,
        multi: d.bool()?,
        value: Value::decode(d)?,
        display_shape: d.str()?,
        direction: d.bool()?,
        factor: d.bool()?,
        choices: match d.u8()? {
            0 => None,
            1 => Some(decode_pairs(d)?),
            _ => return Err(io::Error::new(io::ErrorKind::InvalidData, "unknown studio choices tag")),
        },
        transform_menu: d.bool()?,
    })
}

fn encode_sockets(out: &mut BufEnc, list: &[SocketRow]) -> io::Result<()> {
    out.count(list.len())?;
    for s in list {
        encode_socket(out, s)?;
    }
    Ok(())
}

fn decode_sockets(d: &mut BufDec<'_>) -> io::Result<Vec<SocketRow>> {
    let n = d.count()?;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        out.push(decode_socket(d)?);
    }
    Ok(out)
}

pub fn encode_node(n: &NodeData) -> io::Result<Vec<u8>> {
    let mut out = BufEnc::default();
    out.str(&n.name)?;
    out.str(&n.title)?;
    out.str(&n.kind)?;
    out.str(&n.label)?;
    out.f32(n.x)?;
    out.f32(n.y)?;
    out.f32(n.width)?;
    out.f32(n.height)?;
    out.bool(n.selected);
    out.bool(n.collapsed);
    out.bool(n.muted);
    match n.color {
        None => out.u8(0),
        Some(c) => {
            out.u8(1);
            for x in c {
                out.f32(x)?;
            }
        }
    }
    match &n.group_name {
        None => out.u8(0),
        Some(g) => {
            out.u8(1);
            out.str(g)?;
        }
    }
    match &n.panels {
        None => out.u8(0),
        Some(rows) => {
            out.u8(1);
            out.count(rows.len())?;
            for r in rows {
                out.u32(r.id as u32);
                match r.parent {
                    None => out.u8(0),
                    Some(p) => {
                        out.u8(1);
                        out.u32(p as u32);
                    }
                }
                out.str(&r.title)?;
                out.bool(r.closed);
                out.count(r.sockets.len())?;
                for s in &r.sockets {
                    out.str(s)?;
                }
                out.bool(r.collapsed);
            }
        }
    }
    encode_sockets(&mut out, &n.inputs)?;
    encode_sockets(&mut out, &n.outputs)?;
    match n.time {
        None => out.u8(0),
        Some(t) => {
            out.u8(1);
            out.f64(t)?;
        }
    }
    out.count(n.warnings.len())?;
    for w in &n.warnings {
        out.str(w)?;
    }
    out.bool(n.viewer);
    out.bool(n.show_options);
    match n.parent {
        None => out.u8(0),
        Some(p) => {
            out.u8(1);
            out.u32(p);
        }
    }
    out.f32(n.label_size)?;
    out.bool(n.preview);
    out.bool(n.active_output);
    match &n.options {
        None => out.u8(0),
        Some(rows) => {
            out.u8(1);
            out.count(rows.len())?;
            for r in rows {
                out.str(&r.key)?;
                out.str(&r.label)?;
                r.value.encode(&mut out)?;
                encode_pairs(&mut out, &r.choices)?;
                out.bool(r.image);
                match &r.subtype {
                    None => out.u8(0),
                    Some(s) => {
                        out.u8(1);
                        out.str(s)?;
                    }
                }
            }
        }
    }
    Ok(out.bytes)
}

pub fn decode_node(bytes: &[u8]) -> io::Result<NodeData> {
    let mut d = BufDec::new(bytes);
    let node = NodeData {
        name: d.str()?,
        title: d.str()?,
        kind: d.str()?,
        label: d.str()?,
        x: d.f32()?,
        y: d.f32()?,
        width: d.f32()?,
        height: d.f32()?,
        selected: d.bool()?,
        collapsed: d.bool()?,
        muted: d.bool()?,
        color: match d.u8()? {
            0 => None,
            1 => Some([d.f32()?, d.f32()?, d.f32()?, d.f32()?]),
            _ => return Err(io::Error::new(io::ErrorKind::InvalidData, "unknown studio color tag")),
        },
        group_name: match d.u8()? {
            0 => None,
            1 => Some(d.str()?),
            _ => return Err(io::Error::new(io::ErrorKind::InvalidData, "unknown studio group tag")),
        },
        panels: match d.u8()? {
            0 => None,
            1 => {
                let n = d.count()?;
                let mut rows = Vec::with_capacity(n);
                for _ in 0..n {
                    let id = d.u32()? as i64;
                    let parent = match d.u8()? {
                        0 => None,
                        1 => Some(d.u32()? as i64),
                        _ => return Err(io::Error::new(io::ErrorKind::InvalidData, "unknown studio panel parent tag")),
                    };
                    let title = d.str()?;
                    let closed = d.bool()?;
                    let ns = d.count()?;
                    let mut sockets = Vec::with_capacity(ns);
                    for _ in 0..ns {
                        sockets.push(d.str()?);
                    }
                    rows.push(PanelRow { id, parent, title, closed, sockets, collapsed: d.bool()? });
                }
                Some(rows)
            }
            _ => return Err(io::Error::new(io::ErrorKind::InvalidData, "unknown studio panels tag")),
        },
        inputs: decode_sockets(&mut d)?,
        outputs: decode_sockets(&mut d)?,
        time: match d.u8()? {
            0 => None,
            1 => Some(d.f64()?),
            _ => return Err(io::Error::new(io::ErrorKind::InvalidData, "unknown studio time tag")),
        },
        warnings: {
            let n = d.count()?;
            let mut out = Vec::with_capacity(n);
            for _ in 0..n {
                out.push(d.str()?);
            }
            out
        },
        viewer: d.bool()?,
        show_options: d.bool()?,
        parent: match d.u8()? {
            0 => None,
            1 => Some(d.u32()?),
            _ => return Err(io::Error::new(io::ErrorKind::InvalidData, "unknown studio parent tag")),
        },
        label_size: d.f32()?,
        preview: d.bool()?,
        active_output: d.bool()?,
        options: match d.u8()? {
            0 => None,
            1 => {
                let n = d.count()?;
                let mut rows = Vec::with_capacity(n);
                for _ in 0..n {
                    let key = d.str()?;
                    let label = d.str()?;
                    let value = Value::decode(&mut d)?;
                    let choices = decode_pairs(&mut d)?;
                    let image = d.bool()?;
                    let subtype = match d.u8()? {
                        0 => None,
                        1 => Some(d.str()?),
                        _ => return Err(io::Error::new(io::ErrorKind::InvalidData, "unknown studio subtype tag")),
                    };
                    rows.push(OptionRow { key, label, value, choices, image, subtype });
                }
                Some(rows)
            }
            _ => return Err(io::Error::new(io::ErrorKind::InvalidData, "unknown studio options tag")),
        },
    };
    d.finish()?;
    Ok(node)
}

pub fn encode_links(links: &[(LinkRow, String, String)]) -> io::Result<Vec<u8>> {
    let mut out = BufEnc::default();
    out.long(links.len())?;
    for (row, from, to) in links {
        out.u32(row.from_node);
        out.str(from)?;
        out.u32(row.to_node);
        out.str(to)?;
        out.bool(row.muted);
        out.bool(row.invalid);
        out.u32(row.order as u32);
        out.bool(row.hidden);
    }
    Ok(out.bytes)
}

pub fn decode_links(bytes: &[u8]) -> io::Result<Vec<(LinkRow, String, String)>> {
    let mut d = BufDec::new(bytes);
    let n = d.long()?;
    check(n <= d.remaining(), "studio link count")?;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let from_node = d.u32()?;
        let from = d.str()?;
        let to_node = d.u32()?;
        let to = d.str()?;
        let muted = d.bool()?;
        let invalid = d.bool()?;
        let order = d.u32()? as i32 as i64;
        let hidden = d.bool()?;
        out.push((LinkRow { from_node, to_node, muted, invalid, order, hidden }, from, to));
    }
    d.finish()?;
    Ok(out)
}

pub fn encode_header(h: &DocHeader) -> io::Result<Vec<u8>> {
    let mut out = BufEnc::default();
    out.str(&h.tree)?;
    out.str(&h.kind)?;
    out.bool(h.readonly);
    out.count(h.path.len())?;
    for (a, b) in &h.path {
        out.str(a)?;
        out.str(b)?;
    }
    match h.view {
        None => out.u8(0),
        Some(view) => {
            out.u8(1);
            for v in view {
                out.f32(v)?;
            }
        }
    }
    out.str(&h.shader)?;
    out.str(&h.subtype)?;
    out.str(&h.engine)?;
    out.bool(h.light);
    out.bool(h.show_path);
    for s in &h.owner {
        out.str(s)?;
    }
    match h.active {
        None => out.u8(0),
        Some(i) => {
            out.u8(1);
            out.u32(i);
        }
    }
    out.bool(h.overlays);
    out.bool(h.timing);
    out.bool(h.wires);
    out.bool(h.backdrop);
    out.bool(h.sidebar);
    out.bool(h.toolbar);
    out.bool(h.shelf);
    out.str(&h.tool)?;
    out.bool(h.group);
    out.count(h.groups.len())?;
    for g in &h.groups {
        out.str(g)?;
    }
    out.count(h.zones.len())?;
    for z in &h.zones {
        out.u32(z.input);
        out.u32(z.output);
        out.count(z.members.len())?;
        for &m in &z.members {
            out.u32(m);
        }
        out.count(z.children.len())?;
        for &c in &z.children {
            out.u32(c);
        }
    }
    let w = &h.wire_style;
    out.f32(w.curving)?;
    out.f32(w.dash)?;
    out.long(w.links.len())?;
    for &(flags, field) in &w.links {
        out.u32(flags as u32);
        out.bool(field);
    }
    Ok(out.bytes)
}

pub fn decode_header(bytes: &[u8]) -> io::Result<DocHeader> {
    let mut d = BufDec::new(bytes);
    let header = DocHeader {
        tree: d.str()?,
        kind: d.str()?,
        readonly: d.bool()?,
        path: {
            let n = d.count()?;
            let mut out = Vec::with_capacity(n);
            for _ in 0..n {
                out.push((d.str()?, d.str()?));
            }
            out
        },
        view: match d.u8()? {
            0 => None,
            1 => Some([d.f32()?, d.f32()?, d.f32()?, d.f32()?]),
            _ => return Err(io::Error::new(io::ErrorKind::InvalidData, "unknown studio view tag")),
        },
        shader: d.str()?,
        subtype: d.str()?,
        engine: d.str()?,
        light: d.bool()?,
        show_path: d.bool()?,
        owner: [d.str()?, d.str()?, d.str()?],
        active: match d.u8()? {
            0 => None,
            1 => Some(d.u32()?),
            _ => return Err(io::Error::new(io::ErrorKind::InvalidData, "unknown studio active tag")),
        },
        overlays: d.bool()?,
        timing: d.bool()?,
        wires: d.bool()?,
        backdrop: d.bool()?,
        sidebar: d.bool()?,
        toolbar: d.bool()?,
        shelf: d.bool()?,
        tool: d.str()?,
        group: d.bool()?,
        groups: {
            let n = d.count()?;
            let mut out = Vec::with_capacity(n);
            for _ in 0..n {
                out.push(d.str()?);
            }
            out
        },
        zones: {
            let n = d.count()?;
            let mut out = Vec::with_capacity(n);
            for _ in 0..n {
                let input = d.u32()?;
                let output = d.u32()?;
                let nm = d.count()?;
                let mut members = Vec::with_capacity(nm);
                for _ in 0..nm {
                    members.push(d.u32()?);
                }
                let nc = d.count()?;
                let mut children = Vec::with_capacity(nc);
                for _ in 0..nc {
                    children.push(d.u32()?);
                }
                out.push(Zone { input, output, members, children });
            }
            out
        },
        wire_style: {
            let curving = d.f32()?;
            let dash = d.f32()?;
            let n = d.long()?;
            check(n <= d.remaining(), "studio wire count")?;
            let mut links = Vec::with_capacity(n);
            for _ in 0..n {
                links.push((d.u32()? as i32 as i64, d.bool()?));
            }
            WireStyle { curving, dash, links }
        },
    };
    d.finish()?;
    Ok(header)
}

/// Wire payload of a changed or full node document.
pub fn encode_reply_full(serial: u64, snap: &Snapshot) -> io::Result<Vec<u8>> {
    let mut out = BufEnc::default();
    out.u8(REPLY_FULL);
    out.u64(serial);
    out.raw_bytes(&snap.header)?;
    out.long(snap.nodes.len())?;
    for node in &snap.nodes {
        out.raw_bytes(node)?;
    }
    out.raw_bytes(&snap.links)?;
    Ok(out.bytes)
}

pub fn encode_reply_same(serial: u64) -> Vec<u8> {
    let mut out = BufEnc::default();
    out.u8(REPLY_SAME);
    out.u64(serial);
    out.bytes
}

pub fn encode_reply_delta(
    serial: u64, header: &[u8], first: usize, changed: &[&[u8]], total: usize, links: Option<&[u8]>,
) -> io::Result<Vec<u8>> {
    let mut out = BufEnc::default();
    out.u8(REPLY_DELTA);
    out.u64(serial);
    out.raw_bytes(header)?;
    out.long(total)?;
    out.long(first)?;
    out.long(changed.len())?;
    for node in changed {
        out.raw_bytes(node)?;
    }
    match links {
        None => out.u8(0),
        Some(links) => {
            out.u8(1);
            out.raw_bytes(links)?;
        }
    }
    Ok(out.bytes)
}

/// Client-side decoded reply applied to the window's current document.
pub enum ReplyUpdate {
    Same(u64),
    Full(u64, Doc),
    Delta(u64, DocHeader, usize, Vec<NodeData>, usize, Option<Vec<(LinkRow, String, String)>>),
}

pub fn decode_reply(bytes: &[u8]) -> io::Result<ReplyUpdate> {
    let mut d = BufDec::new(bytes);
    let kind = d.u8()?;
    let serial = d.u64()?;
    let update = match kind {
        REPLY_SAME => ReplyUpdate::Same(serial),
        REPLY_FULL => {
            let header = decode_header(&d.bytes()?)?;
            let count = d.long()?;
            check(count <= d.remaining(), "studio node count")?;
            let mut nodes = Vec::with_capacity(count);
            for _ in 0..count {
                nodes.push(decode_node(&d.bytes()?)?);
            }
            let links = decode_links(&d.bytes()?)?;
            ReplyUpdate::Full(serial, Doc { header, nodes, links })
        }
        REPLY_DELTA => {
            let header = decode_header(&d.bytes()?)?;
            let total = d.long()?;
            let first = d.long()?;
            let count = d.long()?;
            check(count <= d.remaining(), "studio delta count")?;
            let mut changed = Vec::with_capacity(count);
            for _ in 0..count {
                changed.push(decode_node(&d.bytes()?)?);
            }
            let links = match d.u8()? {
                0 => None,
                1 => Some(decode_links(&d.bytes()?)?),
                _ => return Err(io::Error::new(io::ErrorKind::InvalidData, "unknown studio links tag")),
            };
            ReplyUpdate::Delta(serial, header, first, changed, total, links)
        }
        _ => return Err(io::Error::new(io::ErrorKind::InvalidData, "unknown studio reply kind")),
    };
    d.finish()?;
    Ok(update)
}
