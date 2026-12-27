use super::{BlenderNode, Socket, SocketValue as V};
use crate::{blend_bridge::eval::nodes_mesh::gn_strings::{format_radix, parse_float, parse_int, set_case}, format_string::{Item, format}};

pub(super) fn string_node(id: &str) -> bool {
    matches!(id, "FunctionNodeFindInString" | "FunctionNodeFormatString" | "FunctionNodeInputSpecialCharacters" |
        "FunctionNodeInputString" | "FunctionNodeMatchString" | "FunctionNodeReplaceString" | "FunctionNodeReverseString" |
        "FunctionNodeSetStringCase" | "FunctionNodeSliceString" | "FunctionNodeStringLength" | "FunctionNodeStringToValue" |
        "FunctionNodeTrimString" | "FunctionNodeValueToString")
}

pub(super) fn input_string(storage: ba_blend::Value<'_>) -> V {
    let bytes = storage.data("string").unwrap_or_default();
    let text = bytes.split(|&byte| byte == 0).next().unwrap_or_default();
    V::String(String::from_utf8_lossy(text).into_owned())
}

pub(super) fn fallback(socket: &Socket) -> V {
    match socket.type_code {
        0 => V::Float(0.), 1 => V::Vector([0.;4]), 2 => V::Color([0.,0.,0.,1.]),
        4 => V::Bool(false), 6 => V::Int(0), 7 => V::String(String::new()), 20 => V::Menu(0), _ => V::None,
    }
}

pub(super) fn number(v: &V) -> Option<f32> {
    match *v {
        V::Int(v) | V::Menu(v) => Some(v as f32), V::Bool(v) => Some(f32::from(v)), V::Float(v) => Some(v),
        V::Vector([x,y,z,_]) => Some((x+y+z)/3.), V::Color([r,g,b,_]) => Some(r*0.2126+g*0.7152+b*0.0722),
        _ => None,
    }
}

pub(super) fn boolean(v: &V) -> Option<bool> {
    match *v {
        V::Vector([x,y,z,_]) => Some(x != 0. || y != 0. || z != 0.),
        _ => number(v).map(|v| v > 0.),
    }
}

pub(super) fn integer(v: &V) -> Option<i32> {
    match *v { V::Int(v) | V::Menu(v) => Some(v), _ => number(v).map(|x| x as i32) }
}

pub(super) fn string_op(node: &BlenderNode, out: &Socket, args: &[(&Socket, &V)]) -> Option<V> {
    let arg = |name: &str| args.iter().find_map(|&(socket,value)|
        (socket.identifier == name || socket.name == name).then_some(value));
    let text = |name: &str| match arg(name)? { V::String(value) => Some(value.as_str()), _ => None };
    let int = |name: &str| integer(arg(name)?);
    let boolean = |name: &str| number(arg(name)?).map(|v| v > 0.);
    let as_int = |n: usize| V::Int(n.min(i32::MAX as usize) as i32);
    Some(match node.idname.as_str() {
        "FunctionNodeInputSpecialCharacters" => V::String(if out.identifier == "Tab" { "\t" } else { "\n" }.into()),
        "FunctionNodeStringLength" => as_int(text("String")?.split('\0').next()?.chars().count()),
        "FunctionNodeReverseString" => V::String(text("String")?.chars().rev().collect()),
        "FunctionNodeSetStringCase" => V::String(set_case(text("String")?,int("Case")? == 0)),
        "FunctionNodeSliceString" => {
            let value = text("String")?;
            let mut chars = value.char_indices();
            let start = int("Position")?.max(0) as usize;
            let len = int("Length")?.max(0) as usize;
            let begin = chars.nth(start).map_or(value.len(),|(p,_)| p);
            let end = if len == 0 { begin } else { chars.nth(len-1).map_or(value.len(),|(p,_)| p) };
            V::String(value[begin..end].into())
        }
        "FunctionNodeTrimString" => {
            let chars = text("Characters")?;
            let whitespace = boolean("Whitespace")?;
            let trim = |c: char| chars.contains(c) || whitespace && matches!(c,' '|'\t'|'\n'|'\r');
            let mut value = text("String")?;
            if boolean("Start")? { value = value.trim_start_matches(trim); }
            if boolean("End")? { value = value.trim_end_matches(trim); }
            V::String(value.into())
        }
        "FunctionNodeReplaceString" => {
            let (value,find,replace) = (text("String")?,text("Find")?,text("Replace")?);
            if find.is_empty() { V::String(value.into()) } else { V::String(value.replace(find,replace)) }
        }
        "FunctionNodeMatchString" => {
            let (value,key) = (text("String")?,text("Key")?);
            V::Bool(match int("Operation")? { 0 => value.starts_with(key), 1 => value.ends_with(key), 2 => value.contains(key), _ => false })
        }
        "FunctionNodeFindInString" => {
            let (value, search) = (text("String")?,text("Search")?);
            if value.is_empty() || search.is_empty() { V::Int(0) }
            else if out.identifier == "Count" { as_int(value.matches(search).count()) }
            else {
                let offset = if int("Mode")? == 1 { value.rfind(search) } else { value.find(search) };
                as_int(value[..offset.unwrap_or(value.len())].chars().count())
            }
        }
        "FunctionNodeStringToValue" => {
            let value = text("String")?;
            let (numeric,end) = if node.custom1 == 6 {
                let base = int("Base")? as u32;
                (2..=36).contains(&base).then(|| parse_int(value,base)).flatten().map_or((V::Int(0),0),|(v,end)| (V::Int(v),end))
            } else {
                parse_float(value).map_or((V::Float(0.),0),|(v,end)| (V::Float(v),end))
            };
            if out.identifier == "Length" { as_int(value[..end].chars().count()) } else { numeric }
        }
        "FunctionNodeValueToString" => {
            if node.custom1 == 6 {
                let base = int("Base")? as u32;
                if !(2..=36).contains(&base) { return Some(V::String(String::new())); }
                let mut text = format_radix(int("Value")?,base);
                let padding = int("Padding")?.max(0) as usize;
                if padding > text.len() {
                    let at = usize::from(text.starts_with('-'));
                    text.insert_str(at,&"0".repeat(padding-text.len()));
                }
                V::String(text)
            } else {
                let precision = int("Decimals")?.max(0) as usize;
                let value = number(arg("Value")?)?;
                V::String(format!("{value:.precision$}"))
            }
        }
        "FunctionNodeFormatString" => {
            let template = text("Format")?;
            let items = args.iter().skip(1).map(|&(s,v)| Some((s.name.clone(),match s.type_code {
                0 => Item::Float(number(v)?), 6 => Item::Int(integer(v)?),
                7 => { let V::String(value) = v else { return None; }; Item::Text(value.clone()) }
                _ => return None,
            }))).collect::<Option<Vec<_>>>()?;
            V::String(format(template,&items).unwrap_or_default())
        }
        _ => return None,
    })
}
