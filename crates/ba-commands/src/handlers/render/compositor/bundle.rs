use std::sync::Arc;

use super::{CommandError, Compiler, Record, SOCKET_UNAVAILABLE, Step, ValueType, context::Value, label, pixels};

#[derive(Clone, Default)]
pub(super) struct Bundle(Option<Arc<Vec<(String, Member)>>>);

#[derive(Clone)]
enum Member {
    Input { scope: usize, socket: u64 },
    Bundle(Bundle),
}

impl Bundle {
    fn get(&self, name: &str) -> Option<&Member> {
        self.0.as_ref()?.iter().find_map(|(key, item)| (key == name).then_some(item))
    }

    fn replace(&mut self, name: &str, member: Option<Member>) {
        if self.0.is_none() && member.is_none() { return; }
        let items = Arc::make_mut(self.0.get_or_insert_with(|| Arc::new(Vec::new())));
        if let Some(i) = items.iter().position(|(key, _)| key == name) {
            if let Some(member) = member { items[i].1 = member; }
            else { items.remove(i); }
        } else if let Some(member) = member {
            items.push((name.to_owned(), member));
        }
    }
}

fn socket<'a>(node: Record<'a>, id: &str) -> Option<Record<'a>> {
    node.list("inputs").find(|s| s.string("identifier") == id && s.int("flag") & SOCKET_UNAVAILABLE == 0)
}

fn key_valid(name: &str) -> bool {
    !name.is_empty() && name.trim() == name && !name.contains(['/', '*', '&', '|', '"', '^', '~', '!', ',', '{', '}', '(', ')', '+', '$', '#', '@', '[', ']', ';', ':', '?', '<', '>', '.', '-', '%', '\\', '='])
}

impl<'a> Compiler<'a> {
    pub(super) fn combine_bundle(&mut self, scope: usize, node: Record<'a>) -> usize {
        let mut keys = Bundle::default();
        for input in node.list("inputs") {
            let name = input.string("name");
            if input.int("flag") & SOCKET_UNAVAILABLE == 0 && input.string("idname") != "NodeSocketVirtual"
                && key_valid(name) && keys.get(name).is_none()
            {
                keys.replace(name, Some(Member::Input { scope, socket: input.old() }));
            }
        }
        self.push(Step::Bundle(keys))
    }

    fn bundle_from_step(&self, index: usize) -> Bundle {
        match &self.steps[index] { Step::Bundle(bundle) => bundle.clone(), _ => Bundle::default() }
    }

    fn nested_bundle(&mut self, member: &Member) -> Result<Bundle, CommandError> {
        match member {
            Member::Bundle(bundle) => Ok(bundle.clone()),
            Member::Input { scope, socket } => {
                let Some(input) = self.eng.document().get(*socket).filter(|s| s.int("type") == 17) else {
                    return Ok(Bundle::default());
                };
                let i = self.input(*scope, input, ValueType::Bundle)?;
                Ok(self.bundle_from_step(i))
            }
        }
    }

    fn lookup_member(&mut self, mut bundle: Bundle, path: &[&str]) -> Result<Option<Member>, CommandError> {
        let Some((last, parents)) = path.split_last() else { return Ok(None); };
        for parent in parents {
            let Some(member) = bundle.get(parent) else { return Ok(None); };
            bundle = self.nested_bundle(member)?;
        }
        Ok(bundle.get(last).cloned())
    }

    fn update_bundle(&mut self, mut bundle: Bundle, path: &[&str], entry: Option<Member>) -> Result<Bundle, CommandError> {
        let Some((last, head)) = path.split_last() else { return Ok(bundle); };
        let mut parents = Vec::with_capacity(head.len());
        for &parent in head {
            let child = match bundle.get(parent) {
                Some(member) => self.nested_bundle(member)?,
                None if entry.is_none() => return Ok(bundle),
                None => Bundle::default(),
            };
            parents.push((parent, bundle));
            bundle = child;
        }
        bundle.replace(last, entry);
        for (parent, mut previous) in parents.into_iter().rev() {
            previous.replace(parent, Some(Member::Bundle(bundle)));
            bundle = previous;
        }
        Ok(bundle)
    }

    pub(super) fn selected_bundle_input(
        &mut self, scope: usize, node: Record<'a>,
    ) -> Result<Option<Record<'a>>, CommandError> {
        let kind = node.string("idname");
        let label = match kind {
            "GeometryNodeSwitch" => "Switch",
            "GeometryNodeIndexSwitch" => "Index",
            _ => "Menu",
        };
        let selector = if let Some(input) = socket(node, label) {
            let index = self.input(scope, input, ValueType::from_socket(input))?;
            self.constant_input(index, &mut Default::default()).map_or(0, |p| p[0] as i32)
        } else { 0 };
        Ok(match kind {
            "GeometryNodeSwitch" => socket(node, if selector == 0 { "False" } else { "True" }),
            "GeometryNodeIndexSwitch" => usize::try_from(selector).ok().and_then(|i| {
                node.list("inputs").filter(|s| s.int("flag") & SOCKET_UNAVAILABLE == 0
                    && s.string("identifier").starts_with("Item_")).nth(i)
            }),
            _ => socket(node, &format!("Item_{selector}")),
        })
    }

    pub(super) fn selected_bundle(
        &mut self, scope: usize, node: Record<'a>, output: Record<'a>,
    ) -> Result<usize, CommandError> {
        if let Some(input) = self.selected_bundle_input(scope, node)? {
            return self.input(scope, input, ValueType::Bundle);
        }
        Ok(self.default_input(output, ValueType::Bundle, ValueType::Bundle))
    }

    pub(super) fn bundle_item(
        &mut self, scope: usize, node: Record<'a>, output: Record<'a>, wanted: ValueType,
    ) -> Result<usize, CommandError> {
        let id = node.string("idname");
        let bundle = if let Some(input) = socket(node, "Bundle") {
            let index = self.input(scope, input, ValueType::Bundle)?;
            self.bundle_from_step(index)
        } else { Bundle::default() };
        let mut path = Vec::new();
        let text;
        if id == "NodeSeparateBundle" {
            path.push(output.string("name"));
        } else if let Some(Value::Text(value)) = self.context_value(scope, node, "Path")? {
            text = value;
            if !text.is_empty() {
                path.extend(text.strip_suffix('/').unwrap_or(&text).split('/'));
                if !path.iter().all(|name| key_valid(name)) {
                    self.warnings.push(format!("{}: Invalid bundle path", label(node)));
                    path.clear();
                }
            }
        }
        if id == "NodeStoreBundleItem" {
            let bundle = if let Some(item) = socket(node, "Item") {
                self.update_bundle(bundle, &path, Some(Member::Input { scope, socket: item.old() }))?
            } else { bundle };
            return Ok(self.push(Step::Bundle(bundle)));
        }
        let item = self.lookup_member(bundle.clone(), &path)?;
        match (id, output.string("identifier")) {
            ("NodeGetBundleItem", "Exists") => Ok(self.push(Step::Constant(pixels::scalar(u8::from(item.is_some()) as f32)))),
            ("NodeGetBundleItem", "Bundle") => {
                let remove = if let Some(remove) = socket(node, "Remove") {
                    let index = self.input(scope, remove, ValueType::Bool)?;
                    self.constant_input(index, &mut Default::default()).is_some_and(|p| p[0] != 0.)
                } else { false };
                let bundle = if remove && item.is_some() { self.update_bundle(bundle, &path, None)? } else { bundle };
                Ok(self.push(Step::Bundle(bundle)))
            }
            _ => match item {
                Some(Member::Input { scope, socket }) => {
                    if let Some(input) = self.eng.document().get(socket) { return self.input(scope, input, wanted); }
                    Ok(self.default_input(output, wanted, wanted))
                }
                Some(Member::Bundle(bundle)) if wanted == ValueType::Bundle => Ok(self.push(Step::Bundle(bundle))),
                _ => Ok(self.default_input(output, wanted, wanted)),
            },
        }
    }
}
