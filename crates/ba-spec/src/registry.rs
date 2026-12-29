use crate::schema::CommandSpec;
use crate::specs;
use std::{collections::BTreeMap, sync::LazyLock};

type Index = BTreeMap<&'static str, &'static CommandSpec>;

static COMMANDS: LazyLock<Index> = LazyLock::new(|| {
    specs::command_specs().map(|s| (s.name.as_str(), s)).collect()
});

static CLI_ALIASES: LazyLock<Index> = LazyLock::new(|| {
    specs::script_function_specs()
        .filter(|s| matches!(s.category.as_str(), "cloth" | "softbody"))
        .map(|s| (s.name.as_str(), s))
        .collect()
});

pub struct SpecRegistry {
    index: &'static LazyLock<Index>,
}

impl SpecRegistry {
    pub fn load_all() -> Self {
        Self { index: &COMMANDS }
    }

    /// Borrow the command spec without building the complete index.
    pub fn command(name: &str) -> Option<&'static CommandSpec> {
        specs::command(name)
    }

    /// Resolve the same names as `describable`, without loading unrelated families.
    pub fn lookup_describable(name: &str) -> Option<&'static CommandSpec> {
        Self::command(name)
            .or_else(|| {
                let (family, command) = name.split_once('_')?;
                if name.contains('.') {
                    return None;
                }
                Self::command(&format!("{family}.{command}")).or_else(|| {
                    // Grouped commands: `anim_clip_set_length` is `anim.clip.set_length`.
                    let (group, leaf) = command.split_once('_')?;
                    Self::command(&format!("{family}.{group}.{leaf}"))
                })
            })
            .or_else(|| specs::script_function(name))
    }

    /// A script function's spec (bulk.*), which describe shows like a command's.
    pub fn script_function(&self, name: &str) -> Option<&CommandSpec> {
        specs::script_function(name)
    }

    /// What describe resolves: a command by name or MCP tool name, else a script function.
    pub fn describable(&self, name: &str) -> Option<&CommandSpec> {
        self.get(name)
            .or_else(|| self.script_function(name))
            .or_else(|| self.get_by_mcp_name(name))
    }

    /// Fast single-command lookup without building the full command registry.
    pub fn find_command(name: &str) -> Option<CommandSpec> {
        specs::find_spec(name)
    }

    pub fn get(&self, name: &str) -> Option<&CommandSpec> {
        Self::command(name)
    }

    pub fn get_by_mcp_name(&self, mcp_name: &str) -> Option<&CommandSpec> {
        if mcp_name.contains('.') {
            return None;
        }
        self.index.values().copied().find(|s| {
            s.name.bytes().map(|b| if b == b'.' { b'_' } else { b }).eq(mcp_name.bytes())
        })
    }

    pub fn all(&self) -> Vec<&CommandSpec> {
        self.index.values().copied().collect()
    }

    /// Commands routed through ba_exec instead of dedicated MCP tools.
    /// Use an explicit allowlist: future commands need their own review.
    pub fn via_exec(name: &str) -> bool {
        name.starts_with("anim.") || name.starts_with("rig.")
            || matches!(
            name,
            "texture.extract"
                | "texture.project"
                | "texture.delight"
                | "image.stats"
                | "image.diff"
                | "image.resize"
                | "export.glb"
                | "mesh.sculpt_strokes"
                | "mesh.remesh"
                | "mesh.boolean"
                | "mesh.inspect"
                | "mesh.decimate"
                | "bake.cycles"
                | "bake.maps"
                | "bake.snow"
                | "mesh.from_buffers"
                | "mesh.compare"
                | "mesh.evaluate"
                | "spatial.clearance"
                | "spatial.section"
                | "spatial.lasso"
                | "scene.lint"
                | "rigid.solve"
                | "snow.solve"
                | "rigid.presets"
                | "macro.save"
                | "macro.record"
                | "macro.list"
                | "macro.show"
                | "macro.rm"
                | "macro.run"
                | "mocap.import_bvh"
                | "mocap.import_smpl"
                | "mocap.apply_bmot"
                | "mocap.export_bmot"
                | "mocap.info"
        )
    }

    /// CLI/daemon diagnostics need no dedicated tool: agents can call them via script.run.
    pub fn mcp_commands(&self) -> Vec<&CommandSpec> {
        self.index.values().copied()
            .filter(|s| !Self::via_exec(&s.name))
            .collect()
    }

    pub fn names(&self) -> Vec<String> {
        self.index.keys().map(|&name| name.to_owned()).collect()
    }

    /// CLI aliases backed by script functions, not additional wire commands.
    pub fn cli_aliases(&self) -> impl Iterator<Item = &CommandSpec> {
        CLI_ALIASES.values().copied()
    }

    pub fn by_category(&self) -> BTreeMap<String, Vec<&CommandSpec>> {
        let mut grouped: BTreeMap<String, Vec<&CommandSpec>> = BTreeMap::new();
        for s in self.index.values().copied() {
            grouped.entry(s.category.clone()).or_default().push(s);
        }
        grouped
    }

    pub fn search(&self, query: &str) -> Vec<&CommandSpec> {
        let q = query.to_lowercase();
        self.index.values().copied()
            .filter(|s| {
                s.name.to_lowercase().contains(&q)
                    || s.summary.to_lowercase().contains(&q)
                    || s.description.to_lowercase().contains(&q)
                    || s.category.to_lowercase().contains(&q)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn individual_lookup_agrees_with_the_index() {
        let registry = SpecRegistry::load_all();
        for spec in registry.index.values().copied().chain(specs::script_function_specs()) {
            let expected = serde_json::to_value(spec).unwrap();
            let lookup = |name: &str| {
                serde_json::to_value(SpecRegistry::lookup_describable(name).unwrap()).unwrap()
            };
            assert_eq!(lookup(&spec.name), expected, "{}", spec.name);
            if registry.get(&spec.name).is_some() {
                assert_eq!(lookup(&spec.mcp_tool_name()), expected, "{}", spec.name);
            }
        }
        assert!(SpecRegistry::lookup_describable("bulk_mesh_upload").is_none());
    }
}
