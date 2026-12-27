use super::*;
use std::path::Path;

fn script_node(e: &NativeEngine, t: &Targets) -> Rna<Option<Handle>> {
    let tree = super::tree(e, t)?;
    Ok(t.member("node").filter(|&node| e.value(node).is_ok_and(|v| v.string("idname") == "ShaderNodeScript"))
        .or(t.active_node).or(e.node_tree_active_get(tree)?))
}

pub(super) fn poll(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    editable(e, t, mode)
        && t.scene(e).and_then(|scene| e.value(scene)).is_ok_and(|v| v.string("r.engine") == "CYCLES")
        && script_node(e, t).ok().flatten().and_then(|node| e.value(node).ok()).is_some_and(|node| {
            node.string("idname") == "ShaderNodeScript" && (node.ptr("id") != 0
                || node.follow("storage").is_some_and(|storage| !storage.string("filepath").is_empty()))
        })
}

pub(super) fn run(run: &mut Run<'_>, _: &Map<String, Value>, t: &Targets, reports: &mut Vec<String>) -> Rna<&'static str> {
    if run.policy.confined() {
        return Err(ShimError::unsupported("OSL worker compilation requires a caller-authorized script"));
    }
    let e = &mut *run.engine;
    let tree = super::tree(e, t)?;
    let Some(node) = script_node(e, t)? else { return Ok(CANCELLED); };
    let data = e.value(node)?.follow("storage").ok_or_else(|| ShimError::missing("script node storage"))?;
    let internal = data.int("mode") == 0;
    let (filename, source, precompiled) = if internal {
        let Some(text) = e.ptr(node, "id")? else { return Ok(CANCELLED); };
        (e.value(text)?.id_name().to_owned(), Some(e.text_string(text)?), false)
    } else {
        let raw = data.string("filepath");
        if raw.is_empty() { return Ok(CANCELLED); }
        let extension = Path::new(raw).extension().and_then(|ext| ext.to_str());
        match extension {
            Some("osl" | "oso") => {
                let expanded = crate::expand_path(raw, &e.file_path()).map_err(|error| ShimError::value(error.message))?;
                let resolved = run.jail.resolve("OSL source", &expanded, false).map_err(ShimError::value)?;
                let filename = resolved.to_str().ok_or_else(|| ShimError::value("OSL source path is not UTF-8"))?;
                let source = run.jail.read(filename).map_err(|err| ShimError::value(err.message))?;
                (filename.to_owned(), Some(source), extension == Some("oso"))
            }
            None if !raw.contains(['/', '\\']) => (raw.to_owned(), None, false),
            _ => return Err(ShimError::value("External shader script must have .osl or .oso extension, or be a module name")),
        }
    };
    let (messages, sidecar) = e.editor_update_osl(tree, node, &filename, source.as_deref(), precompiled, internal)?;
    if let Some(bytecode) = sidecar {
        let path = Path::new(&filename).with_extension("oso");
        let path = path.to_str().ok_or_else(|| ShimError::value("OSL bytecode path is not UTF-8"))?;
        if let Err(error) = crate::native_script_ops::vm::fs_write(run, "OSL bytecode", path, bytecode.as_bytes()) {
            reports.push(format!("Failed to write .oso next to the external .osl: {}", error.message));
        }
    }
    if !messages.is_empty() { reports.push(messages); }
    Ok(FINISHED)
}
