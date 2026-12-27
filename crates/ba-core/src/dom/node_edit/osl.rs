use super::{Handle, Key, NativeEngine, Result, ShimError};
use crate::blend_bridge::osl::compiler::{self, DefaultValue, Input};
use std::collections::HashMap;

impl NativeEngine {
    /// Compile first, then update only this script's sockets and storage.
    /// Returns compiler reports and external source bytecode for the caller to save.
    pub fn editor_update_osl(
        &mut self, tree: Handle, node: Handle, filename: &str, source: Option<&str>,
        precompiled: bool, internal: bool,
    ) -> Result<(String, Option<String>)> {
        self.writable(tree)?;
        let record = self.value(node)?;
        if record.string("idname") != "ShaderNodeScript" || !self.nodes(tree)?.contains(&node) {
            return Err(ShimError::value("expected a ShaderNodeScript in the editing tree"));
        }
        let storage = record.follow("storage").ok_or_else(|| ShimError::missing("script node storage"))?;
        let storage = Key::data(node.owner(), storage.old());
        let input = match source {
            Some(code) if precompiled => Input::Bytecode(code),
            Some(code) => Input::Source(code),
            None => Input::Module,
        };
        let compilation = compiler::compile(filename, input).map_err(ShimError::unsupported)?;
        let reply = compilation.reply().map_err(ShimError::value)?;
        self.transaction(|e| {
            for (output, list) in [(false, "inputs"), (true, "outputs")] {
                let mut sockets = e.collection_items(node, list)?.into_iter().map(|socket| {
                    Ok((e.value(socket)?.string("identifier").to_owned(), socket))
                }).collect::<Result<HashMap<_, _>>>()?;
                for p in reply.parameters.iter().filter(|p| p.output == output) {
                    let boolean = matches!(p.widget, "boolean" | "checkBox");
                    let ty = match p.kind {
                        1 => "NodeSocketShader", 2 => "NodeSocketColor", 3..=5 => "NodeSocketVector",
                        6 if boolean => "NodeSocketBool", 6 => "NodeSocketInt", 7 => "NodeSocketFloat",
                        8 => "NodeSocketString", _ => continue,
                    };
                    let id = &p.name[..p.name.floor_char_boundary(p.name.len().min(63))];
                    let label = if p.label.is_empty() { p.name } else { p.label };
                    let label = &label[..label.floor_char_boundary(label.len().min(63))];
                    let hide = matches!(p.default, DefaultValue::None) || p.widget == "null";
                    if let Some(existing) = sockets.remove(id) {
                        if e.value(existing)?.string("idname") == ty {
                            if e.value(existing)?.string("name") != label {
                                e.set_str(existing, "name", label)?;
                            }
                            if !output && (e.value(existing)?.int("flag") & 128 != 0) != hide {
                                e.set_bool(existing, "hide_value", hide)?;
                            }
                            continue;
                        }
                        e.remove_socket(tree, node, existing)?;
                    }
                    let socket = e.create_socket(node, !output, ty, id, label)?;
                    match p.default {
                        DefaultValue::None => (),
                        DefaultValue::Int(v) if boolean => e.set_socket_bool(socket, v != 0)?,
                        DefaultValue::Int(v) => e.set_socket_int(socket, v)?,
                        DefaultValue::Float(v) => e.set_socket_float(socket, v)?,
                        DefaultValue::Triple([r, g, b]) if p.kind == 2 => e.set_socket_color(socket, [r, g, b, 1.])?,
                        DefaultValue::Triple(v) => e.set_socket_vector(socket, v)?,
                        DefaultValue::String(v) => e.set_socket_string(socket, v)?,
                    }
                    if hide { e.set_bool(socket, "hide_value", true)?; }
                }
                for socket in sockets.into_values() { e.remove_socket(tree, node, socket)?; }
            }
            e.edit(|edit| {
                let old = edit.value(storage)?.ptr("bytecode");
                let ptr = if internal {
                    let hash = blake3::hash(reply.bytecode.as_bytes()).to_hex();
                    edit.string(storage, "bytecode_hash", &hash.as_str()[..32])?;
                    edit.c_string(node.owner(), reply.bytecode)?.old
                } else {
                    edit.string(storage, "bytecode_hash", "")?;
                    0
                };
                edit.ptr(storage, "bytecode", ptr)?;
                if old != 0 {
                    let old = Key::data(node.owner(), old);
                    if edit.bytes(old).is_ok() { edit.delete(old)?; }
                }
                Ok(())
            })
        })?;
        Ok((reply.messages.to_owned(), (!internal && !precompiled && source.is_some()).then(|| reply.bytecode.to_owned())))
    }
}
