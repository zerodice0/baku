//! Render passes, view layers and compositor nodes.

use super::{
    Key, Result,
    geometry::{self, SocketDecl},
    int_if, socket_type_from_idname,
};
use crate::dom::{Handle, NativeEngine, ShimError, render::LAYER_PASSES};

const EFFECTS: &str = "compositor_effects";
const ACTIVE: i64 = 1 << 2;
const SELECTOR: i64 = 1 << 3;

impl NativeEngine {
    pub fn scene_compositor_effects(&self, scene: Handle) -> Result<Vec<Handle>> {
        let value = self.value(scene)?;
        if value.field(EFFECTS).is_none() { return Err(ShimError::unsupported("this .blend schema has no scene compositor effect stack")); }
        value.list(EFFECTS).map(|effect| self.handle(Key::data(scene.owner(), effect.old()))).collect()
    }

    pub fn add_scene_compositor_effect(&mut self, scene: Handle, name: &str, source: Option<Handle>) -> Result<Handle> {
        self.writable(scene)?;
        let effects = self.scene_compositor_effects(scene)?;
        let source = source.map(|h| self.value(h)).transpose()?;
        if source.is_some_and(|v| v.ptr("system_properties") != 0) {
            return Err(ShimError::unsupported("duplicating a compositor effect with configured input properties is not supported"));
        }
        let scene_record = self.value(scene)?;
        let used = scene_record.list(EFFECTS).map(|e| e.string("name")).collect();
        let name = crate::dom::ids::view_layers::unique_name(&used, name).into_owned();
        let node_group = source.map_or(0, |v| v.ptr("node_group"));
        let flags = source.map_or(3 | SELECTOR, |v| v.int("flags")) | ACTIVE;
        let expanded = source.map_or(1, |v| v.int("ui_panel_data_expansion"));
        let key = self.edit(|e| {
            let key = e.add(scene.owner(), "SceneCompositorEffect", 1)?;
            e.string(key, "name", &name)?;
            e.int(key, "flags", flags)?;
            e.int(key, "ui_panel_data_expansion", expanded)?;
            e.ptr(key, "node_group", node_group)?;
            for previous in effects {
                let flags = e.value(previous.key)?.int("flags");
                if flags & ACTIVE != 0 { e.int(previous.key, "flags", flags & !ACTIVE)?; }
            }
            e.push(scene.key, EFFECTS, key)?;
            Ok(key)
        })?;
        self.handle(key)
    }

    pub fn activate_scene_compositor_effect(&mut self, scene: Handle, active: Handle) -> Result<()> {
        self.writable(scene)?;
        let effects = self.scene_compositor_effects(scene)?;
        self.edit(|e| {
            for effect in effects {
                let flags = e.value(effect.key)?.int("flags");
                let next = if effect == active { flags | ACTIVE } else { flags & !ACTIVE };
                if next != flags { e.int(effect.key, "flags", next)?; }
            }
            Ok(())
        })
    }

    pub fn remove_scene_compositor_effect(&mut self, scene: Handle, effect: Handle) -> Result<()> {
        self.writable(scene)?;
        let value = self.value(effect)?;
        if value.ptr("system_properties") != 0 {
            return Err(ShimError::unsupported("removing a compositor effect with configured input properties is not supported"));
        }
        let active = value.int("flags") & ACTIVE != 0;
        let other = self.scene_compositor_effects(scene)?.into_iter().find(|&h| h != effect);
        self.edit(|e| {
            if let Some(replacement) = other.filter(|_| active) {
                let flags = e.value(replacement.key)?.int("flags");
                e.int(replacement.key, "flags", flags | ACTIVE)?;
            }
            e.unlink(scene.key, EFFECTS, effect.key)?;
            if other.is_none() && e.value(scene.key)?.ptr("compositing_node_group") != 0 {
                e.ptr(scene.key, "compositing_node_group", 0)?;
            }
            e.delete(effect.key)
        })
    }

    pub fn move_scene_compositor_effect(&mut self, scene: Handle, mut effects: Vec<Handle>, from: usize, to: usize) -> Result<()> {
        self.writable(scene)?;
        if from >= effects.len() || to >= effects.len() { return Err(ShimError::value("Index is out of range")); }
        if from == to { return Ok(()); }
        let effect = effects.remove(from);
        effects.insert(to, effect);
        self.edit(|e| {
            e.ptr(scene.key, "compositor_effects.first", effects[0].old())?;
            e.ptr(scene.key, "compositor_effects.last", effects[effects.len() - 1].old())?;
            for (i, effect) in effects.iter().enumerate() {
                e.ptr(effect.key, "previous", i.checked_sub(1).map_or(0, |p| effects[p].old()))?;
                e.ptr(effect.key, "next", effects.get(i + 1).map_or(0, |h| h.old()))?;
            }
            Ok(())
        })
    }

    pub fn assign_scene_compositor_effect_tree(&mut self, effect: Handle, tree: Handle, selector: bool) -> Result<()> {
        self.writable(effect)?;
        let row = self.value(effect)?;
        if row.ptr("system_properties") != 0 {
            return Err(ShimError::unsupported("replacing a compositor effect's configured input properties is not supported"));
        }
        let old = row.ptr("node_group");
        let flags = (row.int("flags") & !SELECTOR) | if selector { SELECTOR } else { 0 };
        self.edit(|e| {
            if old != tree.old() {
                e.ptr(effect.key, "node_group", tree.old())?;
            }
            e.int(effect.key, "flags", flags)
        })
    }

    pub fn create_scene_effect_tree(&mut self) -> Result<Handle> {
        let tree = self.create_node_group("Scene Compositor", "CompositorNodeTree")?;
        let (source, ..) = self.tree_interface_new_socket(tree, "Image", "INPUT", "NodeSocketColor", "")?;
        let (destination, ..) = self.tree_interface_new_socket(tree, "Image", "OUTPUT", "NodeSocketColor", "")?;
        let output = self.create_node_at(tree, "NodeGroupOutput", "Group Output", [200.0, 100.0])?;
        let input = self.create_node_at(tree, "NodeGroupInput", "Group Input", [-290.0, 100.0])?;
        let inlet = self.create_input_socket(output, "NodeSocketColor", &destination, "Image")?;
        let outlet = self.create_output_socket(input, "NodeSocketColor", &source, "Image")?;
        self.create_link(tree, input, outlet, output, inlet)?;
        self.edit(|e| {
            let traits = e.add(tree.old(), "CompositorNodeAssetTraits", 1)?;
            e.int(traits, "flag", 1 << 1)?;
            e.ptr(tree.key, "compositor_node_asset_traits", traits.old)
        })?;
        Ok(tree)
    }

    pub fn set_compositor_menu_default(&mut self, socket: Handle, value: i32) -> Result<()> {
        let s = self.value(socket)?;
        if s.string("idname") != "NodeSocketMenu" {
            return Err(ShimError::value("expected a compositor menu socket"));
        }
        let key = Key::data(socket.owner(), s.ptr("default_value"));
        self.writable(socket)?;
        self.edit(|e| e.int(key, "value", i64::from(value)))
    }

    pub fn set_compositor_vector_dimensions(&mut self, socket: Handle, n: i32) -> Result<()> {
        let s = self.value(socket)?;
        if s.int("type") != 1 || !(2..=4).contains(&n) {
            return Err(ShimError::value("expected a 2–4 dimensional vector socket"));
        }
        let key = Key::data(socket.owner(), s.ptr("default_value"));
        self.writable(socket)?;
        self.edit(|e| int_if(e, key, "bNodeSocketValueVector", "dimensions", i64::from(n)))
    }

    pub fn refresh_compositor_render_layer(&mut self, node: Handle) -> Result<()> {
        let n = self.value(node)?;
        if n.string("idname") != "CompositorNodeRLayers" {
            return Err(ShimError::value("expected a Render Layers node"));
        }
        let scene = n.follow("id").unwrap_or(self.value(self.active_scene()?)?);
        let layer = usize::try_from(n.int("custom1"))
            .ok()
            .and_then(|i| scene.list("view_layers").nth(i));
        let mut passes = vec![
            ("Image".to_owned(), "NodeSocketColor", 0),
            ("Alpha".to_owned(), "NodeSocketFloat", 0),
        ];
        if let Some(v) = layer {
            if crate::dom::render::freestyle::is_separate(scene, v) {
                passes.push((
                    crate::dom::render::freestyle::PASS_NAME.to_owned(),
                    "NodeSocketColor",
                    0,
                ));
            }
            for pass in LAYER_PASSES {
                if pass.name == "Combined" || v.int("passflag") & pass.flag == 0 {
                    continue;
                }
                let (socket, dimensions) = match pass.channels.len() {
                    1 => ("NodeSocketFloat", 0),
                    n if pass.data => ("NodeSocketVector", n as i32),
                    _ => ("NodeSocketColor", 0),
                };
                passes.push((pass.name.to_owned(), socket, dimensions));
            }
            let layer = self.handle(Key::data(scene.old(), v.old()))?;
            if crate::dom::render::layer_shadow_catcher(self, layer) {
                passes.push(("Shadow Catcher".to_owned(), "NodeSocketColor", 0));
            }
            for aov in v.list("aovs").filter(|v| v.int("flag") & 1 == 0) {
                let kind = if aov.int("type") == 0 {
                    "NodeSocketFloat"
                } else {
                    "NodeSocketColor"
                };
                passes.push((aov.string("name").to_owned(), kind, 0));
            }
            for group in v.list("lightgroups") {
                passes.push((group.string("name").to_owned(), "NodeSocketColor", 0));
            }
        }
        const UNAVAILABLE: i64 = 1 << 3;
        const LINKED: i64 = 1 << 2;
        let mut names = std::collections::HashSet::new();
        passes.retain(|(name, ..)| names.insert(name.clone()));
        let mut desired = Vec::with_capacity(passes.len());
        for (name, kind, _) in &passes {
            desired.push(SocketDecl {
                idname: (*kind).to_owned(),
                identifier: name.clone(),
                name: name.clone(),
                code: socket_type_from_idname(kind)?,
                flag: 1,
                limit: 4095,
                default: None,
                id_value: None,
            });
        }
        // Preserve the connected sockets Blender keeps when a pass becomes unavailable.
        for s in n.list("outputs").filter(|s| s.int("flag") & LINKED != 0) {
            if !names.contains(s.string("identifier")) {
                desired.push(SocketDecl {
                    idname: s.string("idname").to_owned(),
                    identifier: s.string("identifier").to_owned(),
                    name: s.string("name").to_owned(),
                    code: s.int("type") as i16,
                    flag: s.int("flag") | UNAVAILABLE,
                    limit: s.int("limit"),
                    default: None,
                    id_value: None,
                });
            }
        }
        let matches = |(s, d): (ba_blend::Value<'_>, &SocketDecl)| {
            s.string("identifier") == d.identifier
                && s.string("idname") == d.idname
                && s.int("flag") & UNAVAILABLE == d.flag & UNAVAILABLE
        };
        let changed = n.list("outputs").count() != desired.len()
            || !n.list("outputs").zip(&desired).all(matches);
        self.transaction(|engine| {
            if changed {
                let tree = geometry::node_tree(engine, node)?;
                geometry::sync_sockets(engine, tree, node, [&[], &desired])?;
            }
            for (socket, (_, kind, dims)) in engine.outputs(node)?.into_iter().zip(passes) {
                let value = engine.value(socket)?.follow("default_value");
                if kind == "NodeSocketColor"
                    && value.is_some_and(|v| v.floats::<4>("value") != [0.8, 0.8, 0.8, 1.])
                {
                    engine.set_socket_color(socket, [0.8, 0.8, 0.8, 1.])?;
                } else if dims != 0 && value.is_none_or(|v| v.int("dimensions") != i64::from(dims))
                {
                    engine.set_compositor_vector_dimensions(socket, dims)?;
                }
            }
            Ok(())
        })
    }

    pub fn refresh_compositor_render_layers(&mut self) -> Result<()> {
        let mut records: Vec<_> = self
            .document()
            .ids("NT")
            .filter(|t| t.string("idname") == "CompositorNodeTree")
            .flat_map(|t| t.list("nodes").map(move |n| (t.old(), n)))
            .collect();
        records.extend(
            self.document()
                .ids("SC")
                .filter_map(|s| s.follow("nodetree").map(|t| (s.old(), t)))
                .flat_map(|(owner, t)| t.list("nodes").map(move |n| (owner, n))),
        );
        let keys: Vec<_> = records
            .into_iter()
            .filter(|(_, n)| n.string("idname") == "CompositorNodeRLayers")
            .map(|(owner, n)| Key::data(owner, n.old()))
            .collect();
        for key in keys {
            let node = self.handle(key)?;
            if self.writable(node).is_ok() {
                self.refresh_compositor_render_layer(node)?;
            }
        }
        Ok(())
    }

    pub fn init_compositor_rgb_curves(&mut self, node: Handle) -> Result<()> {
        self.init_curve_mapping(node, 4, 0., 1.)?;
        let old = self.value(node)?.ptr("storage");
        if old == 0 {
            return Err(ShimError::unsupported("missing RGB Curves storage"));
        }
        self.edit(|e| e.int(Key::data(node.owner(), old), "flag", 1 | (1 << 4)))
    }
}
