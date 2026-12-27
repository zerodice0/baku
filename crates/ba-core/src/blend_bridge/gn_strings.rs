//! String and geometry-set utility nodes.

use super::*;
use simzone_components::{Component, has_component, kind, select_component};

fn text_list(items: impl IntoIterator<Item = String>) -> Value {
    Value::List(Rc::new(items.into_iter().map(Value::Text).collect()), 7)
}

/// Unicode case mapping, one character at a time as `BLI_str_utf32_char_to_upper` does.
pub(in crate::blend_bridge) fn set_case(text: &str, upper: bool) -> String {
    text.chars()
        .map(|c| {
            let mut mapped = if upper { c.to_uppercase().collect::<Vec<_>>() } else { c.to_lowercase().collect::<Vec<_>>() };
            if mapped.len() == 1 { mapped.remove(0) } else { c }
        })
        .collect()
}

/// The longest prefix `fast_float::from_chars` accepts, with its value.
pub(in crate::blend_bridge) fn parse_float(text: &str) -> Option<(f32, usize)> {
    let lower = text.to_ascii_lowercase();
    let sign = usize::from(text.starts_with('-'));
    for word in ["infinity", "inf", "nan"] {
        if lower[sign..].starts_with(word) {
            let end = sign + word.len();
            return Some((lower[..end].parse().ok()?, end));
        }
    }
    let bytes = text.as_bytes();
    let digits = |mut at: usize| {
        while bytes.get(at).is_some_and(u8::is_ascii_digit) {
            at += 1;
        }
        at
    };
    let mut end = digits(sign);
    let mut count = end - sign;
    if bytes.get(end) == Some(&b'.') {
        let fraction = digits(end + 1);
        count += fraction - end - 1;
        end = fraction;
    }
    if count == 0 {
        return None;
    }
    if matches!(bytes.get(end), Some(b'e' | b'E')) {
        let at = end + 1 + usize::from(matches!(bytes.get(end + 1), Some(b'+' | b'-')));
        if digits(at) > at {
            end = digits(at);
        }
    }
    Some((text[..end].parse().ok()?, end))
}

/// The longest prefix `std::from_chars` accepts in `base`, with its value.
pub(in crate::blend_bridge) fn parse_int(text: &str, base: u32) -> Option<(i32, usize)> {
    let sign = usize::from(text.starts_with('-'));
    let end = sign + text[sign..].chars().take_while(|c| c.is_digit(base)).count();
    (end > sign).then(|| i32::from_str_radix(&text[..end], base).ok().map(|v| (v, end))).flatten()
}

pub(in crate::blend_bridge) fn format_radix(value: i32, base: u32) -> String {
    let mut digits = Vec::new();
    let mut rest = value.unsigned_abs();
    loop {
        digits.push(char::from_digit(rest % base, base).unwrap_or('0'));
        rest /= base;
        if rest == 0 {
            break;
        }
    }
    if value < 0 {
        digits.push('-');
    }
    digits.iter().rev().collect()
}

impl Interp<'_, '_> {
    /// The values of a multi-input socket, in link order.
    fn multi_input(&mut self, frame: &Rc<Frame>, index: usize, id: &str) -> Result<Vec<Value>> {
        let tree = frame.tree.clone();
        let socket = find_input(&tree.nodes[index], &[id])?;
        let links = tree.links_to.get(&socket.old).map_or(&[][..], Vec::as_slice);
        let mut values = Vec::with_capacity(links.len());
        let asked = self.missing.len();
        for link in links {
            let from = *tree.by_old.get(&link.from_node).context("dangling link")?;
            if let Ok(value) = self.output(frame, from, link.from_socket) {
                values.push(value);
            }
        }
        ensure!(self.missing.len() == asked, "input not evaluated yet");
        Ok(values)
    }

    #[inline(never)]
    pub(super) fn string_node(&mut self, frame: &Rc<Frame>, index: usize, out: &Socket) -> Result<Value> {
        let tree = frame.tree.clone();
        let node = &tree.nodes[index];
        match node.idname.as_str() {
            "GeometryNodeStringJoin" => {
                let delimiter = self.text(frame, index, "Delimiter")?;
                let mut parts = Vec::new();
                for value in self.multi_input(frame, index, "Strings")? {
                    match value {
                        Value::Text(text) => parts.push(text),
                        _ => bail!("expected a string input"),
                    }
                }
                Ok(Value::Text(parts.join(&delimiter)))
            }
            "FunctionNodeValueToString" => {
                let text = match node.custom1 {
                    0 => {
                        let value = self.float_input(frame, index, "Value")?;
                        let decimals = self.int_input(frame, index, "Decimals")?.max(0) as usize;
                        format!("{value:.decimals$}")
                    }
                    6 => {
                        let value = self.int_input(frame, index, "Value")?;
                        let base = self.int_input(frame, index, "Base")?;
                        let padding = self.int_input(frame, index, "Padding")?.max(0) as usize;
                        let Some(base) = u32::try_from(base).ok().filter(|b| (2..=36).contains(b)) else {
                            return Ok(Value::Text(String::new()));
                        };
                        let mut text = format_radix(value, base);
                        if padding > text.len() {
                            ensure!(padding <= i32::MAX as usize / 2, "string padding is too large");
                            let at = usize::from(text.starts_with('-'));
                            text.insert_str(at, &"0".repeat(padding - text.len()));
                        }
                        text
                    }
                    _ => bail!("unsupported value to string type"),
                };
                Ok(Value::Text(text))
            }
            "FunctionNodeStringToValue" => {
                let text = self.text(frame, index, "String")?;
                let (value, length) = match node.custom1 {
                    0 => parse_float(&text).map_or((Scalar::Float(0.0), 0), |(v, end)| (Scalar::Float(v), end)),
                    6 => {
                        let base = self.int_input(frame, index, "Base")?;
                        u32::try_from(base).ok().filter(|b| (2..=36).contains(b))
                            .and_then(|base| parse_int(&text, base))
                            .map_or((Scalar::Int(0), 0), |(v, end)| (Scalar::Int(v), end))
                    }
                    _ => bail!("unsupported string to value type"),
                };
                Ok(literal(if out.identifier == "Length" {
                    Scalar::Int(text[..length].chars().count() as i32)
                } else {
                    value
                }))
            }
            "FunctionNodeSetStringCase" => {
                let text = self.text(frame, index, "String")?;
                let mode = self.int_input(frame, index, "Case")?;
                Ok(Value::Text(set_case(&text, mode == 0)))
            }
            "FunctionNodeSplitString" => {
                let text = self.text(frame, index, "String")?;
                let separator = self.text(frame, index, "Separator")?;
                Ok(if separator.is_empty() {
                    text_list([text])
                } else {
                    text_list(text.split(separator.as_str()).map(str::to_owned))
                })
            }
            "GeometryNodeGetAttributeNames" => {
                let geo = self.geo(frame, index, &["Geometry"])?;
                let data_type = if self.bool_input(frame, index, "Filter Data Type")? {
                    Some(self.int_input(frame, index, "Data Type")?)
                } else { None };
                let domain = if self.bool_input(frame, index, "Filter Domain")? {
                    Some(self.int_input(frame, index, "Domain")?)
                } else { None };
                let mut names = std::collections::BTreeSet::new();
                if let Some(geo) = geo {
                    attribute_names(&geo, data_type, domain, &mut names);
                }
                Ok(text_list(names))
            }
            "GeometryNodeGetGeometryComponent" => {
                let geo = self.geo(frame, index, &["Geometry"])?;
                // `GeometryComponent::Type`: mesh, point cloud, instances, volume, curve, grease pencil.
                let wanted = self.int_input(frame, index, "Type")?;
                let component = match wanted {
                    0 => Some(Component::Mesh),
                    1 => Some(Component::Points),
                    3 => Some(Component::Volume),
                    4 => Some(Component::Curves),
                    5 => Some(Component::Layers),
                    _ => None,
                };
                let found = match (&geo, component) {
                    (Some(geo), Some(component)) => select_component(geo, component, self.remaining)?,
                    (Some(geo), None) if wanted == 2 && geo.instances.is_some() =>
                        simzone_components::combine(Vec::new(), geo.instances.clone(), self.remaining)?,
                    _ => None,
                };
                if out.identifier == "Exists" {
                    return Ok(literal(Scalar::Bool(found.is_some())));
                }
                if out.identifier == "Component" {
                    return Ok(Value::Geo(found));
                }
                let Some(geo) = geo else { return Ok(Value::Geo(None)) };
                if found.is_none() || !self.bool_input(frame, index, "Remove")? {
                    return Ok(Value::Geo(Some(geo)));
                }
                let mut rest = Vec::new();
                for part in [Component::Mesh, Component::Points, Component::Volume, Component::Curves, Component::Layers] {
                    if Some(part) != component && let Some(kept) = select_component(&geo, part, self.remaining)? {
                        rest.push(kept);
                    }
                }
                let instances = if wanted == 2 { None } else { geo.instances.clone() };
                Ok(Value::Geo(simzone_components::combine(rest, instances, self.remaining)?))
            }
            "GeometryNodeSetGeometryName" => Ok(Value::Geo(self.geo(frame, index, &["Geometry"])?)),
            "GeometryNodeWarning" => {
                let show = self.bool_input(frame, index, "Show")?;
                Ok(literal(Scalar::Bool(show)))
            }
            "GeometryNodeIsViewport" => Ok(literal(Scalar::Bool(
                self.file.evaluation() != ba_blend::scene::InstanceMode::Render))),
            other => bail!("unsupported string node {other}"),
        }
    }
}

fn attribute_names(geo: &Geo, data_type: Option<i32>, domain: Option<i32>, names: &mut std::collections::BTreeSet<String>) {
    // `eAttrType` follows `bke::AttrType`.
    let type_of = |data: &Data| match data {
        Data::Bool(_) => 0,
        Data::Int(_) => 3,
        Data::Float(_) => 5,
        Data::Vector(_) => 7,
        Data::Matrix(_) => 8,
    };
    for geo in std::iter::once(geo).chain(geo.components.iter().map(Rc::as_ref)) {
        let mut add = |name: &str, at: i32, ty: i32| {
            if !name.starts_with('.') && data_type.is_none_or(|t| t == ty) && domain.is_none_or(|d| d == at) {
                names.insert(name.to_owned());
            }
        };
        if has_component(geo) {
            let curves = kind(geo) == Component::Curves;
            add("position", 0, 7);
            for attr in &geo.attrs {
                let at = match attr.domain {
                    Domain::Point => 0,
                    Domain::Edge => 1,
                    Domain::Face if curves => 4,
                    Domain::Face => 2,
                    Domain::Corner => 3,
                };
                if let Some(name) = attr.name.strip_prefix(".ba_col_rgb.") {
                    add(name, at, 10);
                } else if let Some(name) = attr.name.strip_prefix(".ba_uv.").or_else(|| attr.name.strip_prefix(".ba_f2.")) {
                    add(name, at, 6);
                } else {
                    add(&attr.name, at, type_of(&attr.data));
                }
            }
        }
        if let Some(instances) = &geo.instances {
            add("position", 5, 7);
            add("instance_transform", 5, 8);
            for attr in &instances.attrs {
                add(&attr.name, 5, type_of(&attr.data));
            }
        }
    }
}
