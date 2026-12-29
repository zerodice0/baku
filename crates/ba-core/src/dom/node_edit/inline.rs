//! Blender's shader tree inliner: groups, reroutes and muted nodes are flattened, nodes whose
//! inputs are all constant are folded into the value they output, and every other node feeding
//! a shader output is copied once per group instance.
use super::*;
use crate::blend_bridge::{ColumnKind, FieldColumn, FieldNode, FieldResult, evaluate_field_node};

/// The group node path leading to a tree instance.
type Context = Vec<Handle>;

enum Origin {
    Node(Context, Handle, String),
    Value(Handle),
    Constant([f32; 4]),
}

/// Unmuted links of each visited tree, by the input socket they enter.
type Incoming = HashMap<Handle, HashMap<Handle, Link>>;

fn copied_by_inliner(idname: &str) -> bool {
    idname.starts_with("ShaderNodeBsdf") || idname.starts_with("ShaderNodeVolume") || matches!(idname,
        "ShaderNodeEmission" | "ShaderNodeMixShader" | "ShaderNodeAddShader" | "ShaderNodeBackground"
        | "ShaderNodeHoldout" | "ShaderNodeSubsurfaceScattering" | "ShaderNodeEeveeSpecular" | "ShaderNodeTexImage"
        | "ShaderNodeTexEnvironment" | "ShaderNodeTexSky" | "ShaderNodeTexCoord" | "ShaderNodeAttribute"
        | "ShaderNodeUVMap" | "ShaderNodeVertexColor" | "ShaderNodeNewGeometry" | "ShaderNodeObjectInfo"
        | "ShaderNodeCameraData" | "ShaderNodeLightPath" | "ShaderNodeFresnel" | "ShaderNodeLayerWeight"
        | "ShaderNodeNormalMap" | "ShaderNodeTangent" | "ShaderNodeWireframe" | "ShaderNodeParticleInfo"
        | "ShaderNodeHairInfo" | "ShaderNodeBevel" | "ShaderNodeAmbientOcclusion")
}

fn output_node(idname: &str) -> bool {
    matches!(idname, "ShaderNodeOutputMaterial" | "ShaderNodeOutputWorld" | "ShaderNodeOutputLight"
        | "ShaderNodeOutputAOV" | "ShaderNodeOutputLineStyle")
}

impl NativeEngine {
    fn inline_socket(&self, node: Handle, list: &str, identifier: &str) -> Result<Option<Handle>> {
        Ok(self.collection_items(node, list)?.into_iter()
            .find(|&s| self.value(s).is_ok_and(|v| v.string("identifier") == identifier)))
    }

    fn inline_origin(&self, source: Handle, incoming: &mut Incoming, mut context: Context, mut socket: Handle) -> Result<Origin> {
        let mut seen = HashSet::new();
        loop {
            if !seen.insert((context.clone(), socket)) { return Err(ShimError::value("node link cycle")); }
            let tree = match context.last() {
                Some(&group) => self.ptr(group, "node_tree")?.ok_or_else(|| ShimError::missing("node group tree"))?,
                None => source,
            };
            let links = match incoming.entry(tree) {
                std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::hash_map::Entry::Vacant(entry) => entry.insert(self.node_editor_links(tree)?
                    .into_iter().filter(|link| !link.muted).map(|link| (link.input, link)).collect()),
            };
            let Some(&link) = links.get(&socket) else { return Ok(Origin::Value(socket)); };
            let node = link.from;
            let record = self.value(node)?;
            let identifier = self.value(link.output)?.string("identifier").to_owned();
            if record.int("flag") & (1 << 9) != 0 {
                match self.muted_input(node, link.output, links)? {
                    Some(input) => { socket = input; continue; }
                    None => return Ok(Origin::Value(link.input)),
                }
            }
            match record.string("idname") {
                "NodeReroute" => {
                    socket = self.collection_items(node, "inputs")?.into_iter().next()
                        .ok_or_else(|| ShimError::missing("reroute input"))?;
                }
                "NodeGroupInput" => {
                    let Some(group) = context.pop() else { return Ok(Origin::Value(link.input)); };
                    socket = self.inline_socket(group, "inputs", &identifier)?
                        .ok_or_else(|| ShimError::missing("group node input"))?;
                }
                "ShaderNodeGroup" => {
                    let Some(inner) = self.ptr(node, "node_tree")? else { return Ok(Origin::Value(link.input)); };
                    let outputs = self.nodes(inner)?.into_iter()
                        .filter(|&n| self.value(n).is_ok_and(|v| v.string("idname") == "NodeGroupOutput"))
                        .collect::<Vec<_>>();
                    let output = outputs.iter().copied()
                        .find(|&n| self.value(n).is_ok_and(|v| v.int("flag") & (1 << 6) != 0))
                        .or_else(|| outputs.first().copied());
                    let Some(output) = output else { return Ok(Origin::Value(link.input)); };
                    socket = self.inline_socket(output, "inputs", &identifier)?
                        .ok_or_else(|| ShimError::missing("group output socket"))?;
                    if context.contains(&node) { return Err(ShimError::value("recursive node group")); }
                    context.push(node);
                }
                _ => {
                    return Ok(match self.inline_constant(source, incoming, &context, node, link.output)? {
                        Some(constant) => Origin::Constant(constant),
                        None => Origin::Node(context, node, identifier),
                    });
                }
            }
        }
    }

    /// The input a muted node passes through to `output`, as `internal_links_update` picks it.
    fn muted_input(&self, node: Handle, output: Handle, links: &HashMap<Handle, Link>) -> Result<Option<Handle>> {
        let kind = self.value(output)?.int("type");
        let mut selected = None;
        let mut priority = -1;
        let mut linked = false;
        for input in self.collection_items(node, "inputs")? {
            let record = self.value(input)?;
            if record.int("flag") & (8 | (1 << 9)) != 0 { continue; }
            let rank = match (kind, record.int("type")) {
                (1, 1) | (2, 2) => 4,
                (1 | 2, 0) => 3,
                (1 | 2, 6) => 2,
                (1 | 2, 4) => 1,
                (0, 0) | (6, 6) | (4, 4) => 5,
                (0, 6) | (6, 0) | (4, 6) => 4,
                (0 | 6, 4) | (4, 0) => 3,
                (0 | 6 | 4, 2) => 2,
                (0 | 6 | 4, 1) => 1,
                (o, i) if o == i => 1,
                _ => continue,
            };
            let has_link = links.contains_key(&input);
            if rank > priority || (has_link && !linked) {
                selected = Some(input);
                priority = rank;
                linked = has_link;
            }
        }
        Ok(selected)
    }

    /// The value `output` of `node` folds to when every input is constant. Textures, and nodes
    /// that read the shading point, are never constant.
    fn inline_constant(
        &self, source: Handle, incoming: &mut Incoming, context: &Context, node: Handle, output: Handle,
    ) -> Result<Option<[f32; 4]>> {
        let idname = self.value(node)?.string("idname").to_owned();
        if copied_by_inliner(&idname) || output_node(&idname) || idname.starts_with("ShaderNodeTex")
            || ColumnKind::of_socket(self.value(output)?.int("type")).is_none()
        {
            return Ok(None);
        }
        let mut inputs = Vec::new();
        let mut columns = Vec::new();
        for socket in self.collection_items(node, "inputs")? {
            let record = self.value(socket)?;
            if record.int("flag") & 8 != 0 { continue; }
            let Some(kind) = ColumnKind::of_socket(record.int("type")) else { return Ok(None); };
            let value = match self.inline_origin(source, incoming, context.clone(), socket)? {
                Origin::Value(from) if from == socket => continue,
                Origin::Value(from) => self.socket_constant(from)?,
                Origin::Constant(value) => value,
                Origin::Node(..) => return Ok(None),
            };
            inputs.push((socket.old(), kind));
            columns.push(FieldColumn::Single(value));
        }
        let tree = match context.last() {
            Some(&group) => self.ptr(group, "node_tree")?.ok_or_else(|| ShimError::missing("node group tree"))?,
            None => source,
        };
        let spec = FieldNode {
            tree: tree.old(), node: node.old(), output: output.old(), inputs, constants: Vec::new(),
        };
        // A node the evaluator cannot fold is copied.
        Ok(match evaluate_field_node(self.document(), &spec, &columns, None, 1) {
            Ok(FieldResult::Pixels(pixels)) => pixels.first().copied(),
            _ => None,
        })
    }

    fn socket_constant(&self, socket: Handle) -> Result<[f32; 4]> {
        let record = self.value(socket)?;
        let value = record.follow("default_value").ok_or_else(|| ShimError::missing("socket value"))?;
        Ok(match value.ty() {
            "bNodeSocketValueRGBA" | "bNodeSocketValueVector" => value.floats::<4>("value"),
            "bNodeSocketValueInt" | "bNodeSocketValueBoolean" => [value.int("value") as f32, 0.0, 0.0, 0.0],
            _ => [value.float("value"), 0.0, 0.0, 0.0],
        })
    }

    fn inline_outputs(&self, tree: Handle, context: &mut Context, outputs: &mut Vec<(Context, Handle)>) -> Result<()> {
        for node in self.nodes(tree)? {
            let record = self.value(node)?;
            let idname = record.string("idname");
            // Only outputs for every render engine are inlined.
            if output_node(idname) && record.int("custom1") == 0 { outputs.push((context.clone(), node)); }
            if idname == "ShaderNodeGroup" && let Some(inner) = self.ptr(node, "node_tree")? {
                if context.len() >= 128 || context.contains(&node) { return Err(ShimError::value("recursive node group")); }
                context.push(node);
                self.inline_outputs(inner, context, outputs)?;
                context.pop();
            }
        }
        Ok(())
    }

    /// The Python InlineShaderNodes helper owns a runtime tree outside the scene's Main.
    pub fn apidata_inline_shader(&self, owner: Handle) -> Result<(Self, Handle)> {
        use crate::dom::Kind;
        let kind = self.kind(owner)?;
        if !matches!(kind, Kind::Material | Kind::World | Kind::Light) {
            return Err(ShimError::rna_type("expected a material, world, or light"));
        }
        let mut copy = Self::from_document(self.doc.clone());
        copy.doc.cache = std::sync::Arc::new(Default::default());
        let tree = copy.transaction(|e| {
            if e.node_tree(owner)?.is_none() {
                match kind {
                    Kind::Material => e.enable_nodes(owner)?,
                    Kind::World => e.enable_world_nodes(owner)?,
                    Kind::Light => e.initialize_light_nodes(owner)?,
                    _ => unreachable!(),
                }
            }
            let source = e.node_tree(owner)?.ok_or_else(|| ShimError::missing("shader node tree"))?;
            let name = format!("NT{} Inlined", e.value(source)?.id_name());
            let tree = e.create_node_group(&name, "ShaderNodeTree")?;
            e.editor_inline_shader_tree(source, tree)?;
            e.apidata_id_tag(tree, "is_runtime_data", true)?;
            Ok(tree)
        })?;
        Ok((copy, tree))
    }

    /// Fill `target` with the flattened nodes that feed the shader outputs of `source`.
    pub fn editor_inline_shader_tree(&mut self, source: Handle, target: Handle) -> Result<()> {
        let mut outputs = Vec::new();
        self.inline_outputs(source, &mut Vec::new(), &mut outputs)?;
        let mut incoming = Incoming::new();
        // Post order over the used nodes, visiting the last input first as Blender's stack does.
        let mut order: Vec<(Context, Handle)> = Vec::new();
        let mut inputs: HashMap<(Context, Handle), Vec<(Handle, Origin)>> = HashMap::new();
        let mut done = HashSet::new();
        let mut pending = outputs.iter().cloned().map(|(c, n)| (c, n, false)).collect::<Vec<_>>();
        while let Some((context, node, ready)) = pending.pop() {
            let key = (context.clone(), node);
            if done.contains(&key) { continue; }
            if ready {
                done.insert(key.clone());
                order.push(key);
                continue;
            }
            let idname = self.value(node)?.string("idname").to_owned();
            if !output_node(&idname) && !copied_by_inliner(&idname) {
                return Err(ShimError::unsupported(format!("constant folding {idname} while inlining a shader node tree")));
            }
            if pending.iter().any(|(c, n, ready)| *ready && *n == node && *c == context) {
                return Err(ShimError::value("node link cycle"));
            }
            let mut sources = Vec::new();
            for socket in self.collection_items(node, "inputs")? {
                if self.value(socket)?.int("flag") & 8 != 0 { continue; }
                sources.push((socket, self.inline_origin(source, &mut incoming, context.clone(), socket)?));
            }
            pending.push((context, node, true));
            for (_, origin) in &sources {
                if let Origin::Node(context, node, _) = origin { pending.push((context.clone(), *node, false)); }
            }
            inputs.insert(key, sources);
        }
        // Outputs are created after every node they read.
        let is_output = |key: &(Context, Handle)| outputs.contains(key);
        let mut sorted = order.iter().filter(|key| !is_output(key)).collect::<Vec<_>>();
        sorted.extend(order.iter().filter(|key| is_output(key)));
        let mut copies = HashMap::new();
        for (index, key) in sorted.iter().enumerate() {
            let node = key.1;
            let identifier = index as i64 + 1;
            let name = self.value(node)?.string("name").to_owned();
            let name = if is_output(key) { name } else {
                let prefixed = format!("{identifier}_{name}");
                if prefixed.len() < 64 { prefixed } else { name }
            };
            let blocks = self.edit(|edit| {
                let mut copy = NodeCopy::new(node.owner(), target.owner());
                copy.add(edit, node.old(), false)?;
                copy.fix(edit)?;
                let raw = edit.value(node.key)?;
                let new = copy.blocks[&node.old()].0;
                edit.string(new, "name", &name)?;
                edit.int(new, "identifier", identifier)?;
                edit.ptr(new, "parent", 0)?;
                edit.ptr(new, "next", 0)?;
                edit.ptr(new, "prev", 0)?;
                for socket in raw.list("inputs").chain(raw.list("outputs")) {
                    let s = copy.blocks[&socket.old()].0;
                    edit.ptr(s, "link", 0)?;
                    edit.int(s, "flag", socket.int("flag") & !SOCKET_LINKED)?;
                }
                edit.push(target.key, "nodes", new)?;
                Ok(copy.blocks)
            })?;
            copies.insert((*key).clone(), blocks);
        }
        for key in &sorted {
            let Some(sources) = inputs.get(*key) else { continue; };
            for (socket, origin) in sources {
                let input = self.handle(copies[*key][&socket.old()].0)?;
                let node = self.handle(copies[*key][&key.1.old()].0)?;
                match origin {
                    Origin::Node(context, from, identifier) => {
                        let source = &copies[&(context.clone(), *from)];
                        let output = self.inline_socket(*from, "outputs", identifier)?
                            .ok_or_else(|| ShimError::missing("linked output socket"))?;
                        let (from, output) = (self.handle(source[&from.old()].0)?, self.handle(source[&output.old()].0)?);
                        self.create_link(target, from, output, node, input)?;
                    }
                    Origin::Value(value) if value != socket => {
                        let source = self.value(*value)?.follow("default_value");
                        let destination = self.value(input)?.follow("default_value");
                        let (Some(source), Some(destination)) = (source, destination) else { continue; };
                        if source.ty() != destination.ty() {
                            return Err(ShimError::unsupported("converting a group input value while inlining"));
                        }
                        let from = Key::data(value.owner(), source.old());
                        let to = Key::data(input.owner(), destination.old());
                        self.edit(|edit| {
                            let bytes = edit.value(from)?.bytes().to_vec();
                            edit.bytes_mut(to)?.copy_from_slice(&bytes);
                            Ok(())
                        })?;
                    }
                    Origin::Value(_) => {}
                    Origin::Constant(constant) => {
                        let record = self.value(input)?;
                        let Some(destination) = record.follow("default_value") else { continue; };
                        let ty = destination.ty().to_owned();
                        let to = Key::data(input.owner(), destination.old());
                        let constant = *constant;
                        self.edit(|edit| match ty.as_str() {
                            "bNodeSocketValueInt" | "bNodeSocketValueBoolean" => edit.int(to, "value", constant[0] as i64),
                            "bNodeSocketValueRGBA" | "bNodeSocketValueVector" => edit.floats(to, "value", &constant)
                                .or_else(|_| edit.floats(to, "value", &constant[..3])),
                            _ => edit.floats(to, "value", &constant[..1]),
                        })?;
                    }
                }
            }
        }
        self.inline_layout(target)
    }

    /// Columns right to left by distance from the sinks, as Blender's rough layout does.
    fn inline_layout(&mut self, tree: Handle) -> Result<()> {
        let nodes = self.nodes(tree)?;
        let mut targets: HashMap<Handle, Vec<Handle>> = HashMap::new();
        for link in self.node_editor_links(tree)? { targets.entry(link.from).or_default().push(link.to); }
        let mut depths: HashMap<Handle, usize> = HashMap::new();
        let mut rows: HashMap<usize, usize> = HashMap::new();
        for &root in &nodes {
            let mut pending = vec![(root, false)];
            while let Some((node, ready)) = pending.pop() {
                if depths.contains_key(&node) { continue; }
                let next = targets.get(&node).map_or(&[][..], Vec::as_slice);
                if !ready {
                    pending.push((node, true));
                    pending.extend(next.iter().rev().map(|&n| (n, false)));
                    continue;
                }
                let depth = next.iter().map(|n| depths.get(n).map_or(0, |d| d + 1)).max().unwrap_or(0);
                depths.insert(node, depth);
                let row = rows.entry(depth).or_insert(0);
                let at = [200. - depth as f32 * 200., -(*row as f32) * 300.];
                *row += 1;
                self.edit(|edit| edit.floats(node.key, "location", &at))?;
            }
        }
        Ok(())
    }
}
