//! Render passes, view layers and compositor nodes.

use super::{
    Key, Result,
    geometry::{self, SocketDecl},
    int_if, socket_type_from_idname,
};
use crate::dom::{Handle, NativeEngine, ShimError, render::LAYER_PASSES};

impl NativeEngine {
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
