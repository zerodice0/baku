//! Node-group drivers whose evaluated values are already stored on the
//! node socket defaults. A group with any other animation, or a driver
//! whose target no longer matches its stored default, is declined.

use anyhow::{Result, bail, ensure};
use ba_blend::{
    Blend, Value,
    material::{NodeTree, SocketValue},
};

pub(super) fn property<'a>(group: Value<'a>, name: &str) -> Option<Value<'a>> {
    group
        .list("data.group")
        .find(|prop| prop.ty() == "IDProperty" && prop.string("name") == name)
}

pub(super) fn number(prop: Value<'_>) -> Option<f64> {
    let endian = prop.header().endian;
    let word = |field: &str| -> Option<u32> {
        Some(endian.u32(prop.field(field)?.bytes().get(..4)?.try_into().ok()?))
    };
    match prop.int("type") {
        1 => Some(prop.int("data.val") as i32 as f64),
        2 => Some(f32::from_bits(word("data.val")?) as f64),
        8 => Some(f64::from_bits((u64::from(word("data.val2")?) << 32) | u64::from(word("data.val")?))),
        10 => Some(f64::from(prop.int("data.val") != 0)),
        _ => None,
    }
}

fn idprop(id: Value<'_>, name: &str) -> Option<f64> {
    number(property(id.follow("id.properties")?, name)?)
}

#[derive(Clone, Copy)]
pub(super) enum ModifierInputs<'a> {
    Nested(Option<Value<'a>>),
    Legacy(Value<'a>),
}

impl<'a> ModifierInputs<'a> {
    pub(super) fn read(modifier: Value<'a>) -> Option<Self> {
        if let Some(root) = modifier.follow("modifier.system_properties") {
            return Some(Self::Nested(property(root, "inputs")));
        }
        modifier
            .follow("settings_legacy.properties")
            .or_else(|| modifier.follow("settings.properties"))
            .map(Self::Legacy)
    }

    pub(super) fn socket(self, identifier: &str) -> (Option<Value<'a>>, Option<String>, bool) {
        match self {
            Self::Nested(Some(inputs)) => {
                let Some(input) = property(inputs, identifier) else {
                    return (None, None, false);
                };
                let mode = property(input, "type").and_then(number).unwrap_or(1.0) as i32;
                (
                    property(input, "value"),
                    (mode == 2).then(|| property(input, "attribute_name")
                        .map_or_else(String::new, |prop| prop.string("data.pointer").to_owned())),
                    mode > 2,
                )
            }
            Self::Nested(None) => (None, None, false),
            Self::Legacy(inputs) => (
                property(inputs, identifier),
                property(inputs, &format!("{identifier}_use_attribute"))
                    .and_then(number)
                    .filter(|&mode| mode != 0.0)
                    .map(|_| property(inputs, &format!("{identifier}_attribute_name"))
                        .map_or_else(String::new, |prop| prop.string("data.pointer").to_owned())),
                false,
            ),
        }
    }
}

pub(super) fn vector<const N: usize>(prop: Value<'_>) -> Option<[f32; N]> {
    if prop.int("type") != 5 || prop.int("len") != N as i64 {
        return None;
    }
    let bytes = prop.data("data.pointer")?;
    let endian = prop.header().endian;
    let mut out = [0.0; N];
    match prop.int("subtype") {
        2 => {
            let words = bytes.get(..N * 4)?.as_chunks::<4>().0;
            for (value, &word) in out.iter_mut().zip(words) {
                *value = endian.f32(word);
            }
        }
        8 => {
            let words = bytes.get(..N * 8)?.as_chunks::<8>().0;
            for (value, &word) in out.iter_mut().zip(words) {
                *value = f64::from_bits(endian.u64(word)) as f32;
            }
        }
        _ => return None,
    }
    Some(out)
}

fn parse_data_path(path: &str) -> Option<(String, usize)> {
    let rest = path.strip_prefix("nodes[\"")?;
    let end = rest.find("\"]")?;
    let name = rest[..end].to_owned();
    let rest = rest[end + 2..].strip_prefix(".inputs[")?;
    let end = rest.find("]")?;
    let index = rest[..end].parse().ok()?;
    rest[end + 1..].strip_prefix(".default_value")?;
    Some((name, index))
}

fn property_name(path: &str) -> Option<&str> {
    let p = path.strip_prefix("[\"")?;
    p.strip_suffix("\"]")
}

pub(super) fn validate(file: &Blend<'_>, group: Value<'_>, tree: &NodeTree) -> Result<()> {
    let Some(adt) = group.follow("adt") else {
        return Ok(());
    };
    ensure!(
        adt.ty() == "AnimData"
            && adt.ptr("action") == 0
            && adt.ptr("tmpact") == 0
            && adt.list("nla_tracks").next().is_none(),
        "animated node group"
    );
    for fc in adt.list("drivers") {
        let path = fc.string("rna_path");
        let Some((node_name, input_index)) = parse_data_path(path) else {
            bail!("animated node group");
        };
        ensure!(fc.int("array_index") == 0, "animated node group");
        let Some(driver) = fc.follow("driver") else {
            bail!("animated node group");
        };
        ensure!(driver.int("type") == 1, "animated node group");
        let expr = driver.string("expression").trim();
        let mut vars = driver.list("variables");
        let Some(var) = vars.next() else {
            bail!("animated node group");
        };
        ensure!(vars.next().is_none(), "animated node group");
        let value = if var.string("name") == expr {
            ensure!(
                var.int("type") == 0 && var.int("num_targets") == 1,
                "animated node group"
            );
            let target = var
                .field("targets")
                .and_then(|t| t.at(0))
                .ok_or_else(|| anyhow::anyhow!("animated node group"))?;
            let Some(prop) = property_name(target.string("rna_path")) else {
                bail!("animated node group");
            };
            let Some(id) = target.follow("id") else {
                bail!("animated node group");
            };
            let Some(v) = idprop(id, prop) else {
                bail!("animated node group");
            };
            v as f32
        } else {
            let Ok(v) = expr.parse::<f32>() else {
                bail!("animated node group");
            };
            v
        };
        let Some(node) = tree.nodes.iter().find(|n| n.name == node_name) else {
            bail!("animated node group");
        };
        let Some(socket) = node.inputs.get(input_index) else {
            bail!("animated node group");
        };
        let matches = match (&socket.default, socket.type_code) {
            (SocketValue::Float(v), _) => (*v - value).abs() <= 1e-5,
            (SocketValue::Int(v), _) => *v == value as i32,
            (SocketValue::Bool(v), _) => *v == (value != 0.0),
            _ => false,
        };
        ensure!(matches, "animated node group");
        let _ = file;
    }
    Ok(())
}
