//! Geometry group interface and its mirrors on group nodes.

use super::{EncodedField, RecordData, SocketDecl, field_layout, node_tree, sync_sockets};
use crate::dom::{Edit, Handle, Key, Kind, NativeEngine, Result, ShimError};
use ba_blend::Value as Record;
use std::collections::HashSet;

const INPUT: i64 = 1;
const OUTPUT: i64 = 2;

fn root(tree: Record<'_>) -> Result<Record<'_>> {
    tree.field("tree_interface.root_panel")
        .ok_or_else(|| ShimError::missing("missing group interface"))
}

fn item_rank(item: Record<'_>) -> u8 {
    if item.ty() == "bNodeTreeInterfacePanel" {
        2
    } else if item.int("flag") & OUTPUT != 0 {
        0
    } else {
        1
    }
}

fn children(panel: Record<'_>) -> Vec<u64> {
    panel
        .pointers("items_array")
        .take(panel.int("items_num").max(0) as usize)
        .collect()
}

pub(in crate::dom) fn walk(tree: Record<'_>) -> Result<Vec<(Option<u64>, u64)>> {
    let mut out = Vec::new();
    let mut pending = children(root(tree)?)
        .into_iter()
        .rev()
        .map(|addr| (None, addr))
        .collect::<Vec<_>>();
    let mut seen = HashSet::new();
    while let Some((parent, addr)) = pending.pop() {
        if !seen.insert(addr) {
            return Err(ShimError::invalid(
                "cyclic or repeated group interface item",
            ));
        }
        let item = tree
            .get(addr)
            .ok_or_else(|| ShimError::removed("missing group interface item"))?;
        if item.ty() == "bNodeTreeInterfacePanel" {
            pending.extend(children(item).into_iter().rev().map(|c| (Some(addr), c)));
        }
        out.push((parent, addr));
    }
    Ok(out)
}

fn panel<'a>(tree: Record<'a>, parent: Option<u64>) -> Result<Record<'a>> {
    if let Some(addr) = parent {
        tree.get(addr)
            .filter(|p| p.ty() == "bNodeTreeInterfacePanel")
            .ok_or_else(|| ShimError::value("expected a parent interface panel"))
    } else {
        root(tree)
    }
}

fn replace_array(
    e: &mut Edit<'_>,
    tree: Key,
    parent: Option<u64>,
    old: u64,
    children: &[u64],
) -> Result<()> {
    let new = if children.is_empty() {
        0
    } else {
        let bytes: Vec<u8> = children.iter().flat_map(|a| a.to_le_bytes()).collect();
        e.raw(tree.owner, &bytes)?.old
    };
    if let Some(parent) = parent {
        let key = Key::data(tree.owner, parent);
        e.ptr(key, "items_array", new)?;
        e.int(key, "items_num", children.len() as i64)?;
    } else {
        e.ptr(tree, "tree_interface.root_panel.items_array", new)?;
        e.int(
            tree,
            "tree_interface.root_panel.items_num",
            children.len() as i64,
        )?;
    }
    if old != 0 {
        e.delete(Key::data(tree.owner, old))?;
    }
    Ok(())
}

pub(in crate::dom) fn set_text(
    e: &mut Edit<'_>,
    key: Key,
    field: &str,
    text: &str,
    old: u64,
) -> Result<()> {
    if text.contains('\0') {
        return Err(ShimError::value(format!(
            "group interface {field} contains NUL"
        )));
    }
    let mut bytes = Vec::with_capacity(text.len() + 1);
    bytes.extend_from_slice(text.as_bytes());
    bytes.push(0);
    let ptr = e.raw(key.owner, &bytes)?.old;
    e.ptr(key, field, ptr)?;
    if old != 0 {
        e.delete(Key::data(key.owner, old))?;
    }
    Ok(())
}

pub(in crate::dom) fn socket_type(idname: &str) -> Result<i16> {
    Ok(match idname {
        "NodeSocketVirtual" => -1,
        "NodeSocketFont" => 19,
        "NodeSocketScene" => 20,
        "NodeSocketText" => 21,
        "NodeSocketMask" => 22,
        "NodeSocketSound" => 23,
        "NodeSocketIntVector"
        | "NodeSocketIntVectorXYZ"
        | "NodeSocketIntVector2D"
        | "NodeSocketIntVector3D" => 24,
        "NodeSocketVector2D" | "NodeSocketVector4D" => 1,
        _ => super::super::socket_type_from_idname(idname)?,
    })
}

pub(in crate::dom) fn socket_value_type(code: i16) -> Option<&'static str> {
    super::socket_default_type(code).or(match code {
        19 => Some("bNodeSocketValueFont"),
        20 => Some("bNodeSocketValueScene"),
        21 => Some("bNodeSocketValueText"),
        22 => Some("bNodeSocketValueMask"),
        23 => Some("bNodeSocketValueSound"),
        24 => Some("bNodeSocketValueIntVector"),
        _ => None,
    })
}

pub(in crate::dom) fn new_value(e: &mut Edit<'_>, owner: u64, code: i16) -> Result<u64> {
    let Some(ty) = socket_value_type(code) else {
        return Ok(0);
    };
    let value = e.add(owner, ty, 1)?;
    super::super::init_socket_value(e, value, code)?;
    if code == 15 {
        e.int(value, "value", -1)?;
    }
    if code == 24 {
        e.int(value, "dimensions", 3)?;
        e.int(value, "min", i64::from(i32::MIN))?;
        e.int(value, "max", i64::from(i32::MAX))?;
    }
    Ok(value.old)
}

pub(in crate::dom) fn simple_socket(
    idname: &str,
    identifier: &str,
    name: &str,
    input: bool,
) -> Result<SocketDecl> {
    Ok(SocketDecl {
        idname: idname.to_owned(),
        identifier: identifier.to_owned(),
        name: name.to_owned(),
        code: socket_type(idname)?,
        flag: 64,
        limit: if input { 1 } else { 4095 },
        default: None,
        id_value: None,
    })
}

fn socket_decl(socket: Record<'_>, input: bool) -> Result<SocketDecl> {
    let mut decl = simple_socket(
        socket.string("socket_type"),
        socket.string("identifier"),
        socket.string("name"),
        input,
    )?;
    if let Some(value) = socket.follow("socket_data") {
        let fields = [
            "subtype",
            "value",
            "value_euler",
            "min",
            "max",
            "dimensions",
        ]
        .into_iter()
        .filter(|&p| !(p == "value" && super::id_socket_type(value.ty()).is_some()))
        .filter_map(|p| {
            value.field(p).map(|f| {
                (
                    p.to_owned(),
                    EncodedField::Bytes(f.bytes().iter().map(|b| format!("{b:02x}")).collect()),
                )
            })
        })
        .collect();
        decl.default = Some(RecordData(value.ty().to_owned(), vec![fields]));
        if super::id_socket_type(value.ty()).is_some() {
            decl.id_value = Some(value.ptr("value"));
        }
    }
    Ok(decl)
}

impl NativeEngine {
    pub fn geometry_interface_items(&self, tree: Handle) -> Result<Vec<Handle>> {
        walk(self.value(tree)?)?
            .into_iter()
            .map(|(_, addr)| self.handle(Key::data(tree.owner(), addr)))
            .collect()
    }

    pub fn geometry_interface_parent(&self, item: Handle) -> Result<Option<Handle>> {
        let tree = node_tree(self, item)?;
        let v = self.value(tree)?;
        let (parent, _) = walk(v)?
            .into_iter()
            .find(|(_, addr)| *addr == item.old())
            .ok_or_else(|| ShimError::missing("interface item not in this tree"))?;
        parent
            .map(|p| self.handle(Key::data(tree.owner(), p)))
            .transpose()
    }

    pub fn editor_mark_inspect_output(&mut self, tree: Handle, identifier: &str) -> Result<()> {
        let item = self.geometry_interface_items(tree)?.into_iter()
            .find(|&h| self.value(h).is_ok_and(|v| v.string("identifier") == identifier))
            .ok_or_else(|| ShimError::missing("inspect output socket"))?;
        self.edit(|edit| {
            let flags = edit.value(item.key)?.int("flag") | (1 << 7);
            edit.int(item.key, "flag", flags)
        })
    }

    pub fn node_editor_interface_active(&self, tree: Handle) -> Result<Option<Handle>> {
        let raw = self.value(tree)?;
        let active = usize::try_from(raw.int("tree_interface.active_index")).ok();
        let items = walk(raw)?;
        active.and_then(|i| items.get(i)).map(|&(_, old)| self.handle(Key::data(tree.owner(), old))).transpose()
    }

    pub fn node_editor_interface_add(&mut self, tree: Handle, kind: &str) -> Result<()> {
        let active = self.node_editor_interface_active(tree)?;
        let (parent, after) = match active {
            Some(h) if self.value(h)?.ty() == "bNodeTreeInterfacePanel" => (Some(h), None),
            Some(h) => (self.geometry_interface_parent(h)?, Some(h)),
            None => (None, None),
        };
        let socket = match kind {
            "INPUT" => Some(("NodeSocketFloat", false)),
            "OUTPUT" => Some(("NodeSocketFloat", true)),
            "PANEL" => None,
            _ => return Err(ShimError::value(format!("unknown item_type={kind:?}"))),
        };
        self.transaction(|e| {
            let item = e.geometry_interface_new(tree, parent, if socket.is_some() { "Socket" } else { "Panel" }, "", socket, false)?;
            if let Some(after) = after {
                e.node_editor_place_interface_after(tree, item, parent, after)?;
            }
            e.node_editor_set_active_interface(tree, item)
        })
    }

    pub fn node_editor_interface_panel_without_toggle(&self, tree: Handle) -> Result<Option<Handle>> {
        let Some(active) = self.node_editor_interface_active(tree)? else { return Ok(None); };
        let view = self.value(active)?;
        if view.ty() != "bNodeTreeInterfacePanel" { return Ok(None); }
        let existing = children(view).into_iter().filter_map(|old| view.get(old)).any(|item| {
            item.ty() == "bNodeTreeInterfaceSocket" && item.int("flag") & (1 << 8) != 0
        });
        Ok((!existing).then_some(active))
    }

    pub fn node_editor_panel_toggle_target(&self, tree: Handle, unlink: bool) -> Result<Option<(Handle, Handle)>> {
        let Some(active) = self.node_editor_interface_active(tree)? else { return Ok(None); };
        let value = self.value(active)?;
        let panel = if unlink {
            if value.ty() != "bNodeTreeInterfacePanel" { return Ok(None); }
            active
        } else {
            if value.ty() != "bNodeTreeInterfaceSocket" || value.string("socket_type") != "NodeSocketBool"
                || value.int("flag") & (INPUT | OUTPUT) != INPUT
            { return Ok(None); }
            let Some(panel) = self.geometry_interface_parent(active)? else { return Ok(None); };
            panel
        };
        let value = self.value(panel)?;
        let first = children(value).into_iter().next().and_then(|old| value.get(old));
        let toggle = first.filter(|first| first.ty() == "bNodeTreeInterfaceSocket" && first.int("flag") & (1 << 8) != 0);
        if unlink {
            toggle.map(|v| self.handle(Key::data(tree.owner(), v.old())).map(|socket| (panel, socket))).transpose()
        } else {
            Ok(toggle.is_none().then_some((panel, active)))
        }
    }

    pub fn node_editor_change_panel_toggle(&mut self, tree: Handle, unlink: bool) -> Result<bool> {
        let Some((panel, socket)) = self.node_editor_panel_toggle_target(tree, unlink)? else { return Ok(false); };
        let name = self.value(panel)?.string("name").to_owned();
        self.transaction(|e| {
            if !unlink { e.geometry_interface_move(tree, socket, Some(panel), 0)?; }
            e.set_str(socket, "name", &name)?;
            let active = if unlink { socket } else { panel };
            let items = e.geometry_interface_items(tree)?;
            e.edit(|edit| {
                for item in items {
                    let v = edit.value(item.key)?;
                    let old = v.int("flag");
                    let select = if v.ty() == "bNodeTreeInterfacePanel" { 16 } else { 1 << 11 };
                    let mut flag = old & !select;
                    if item == socket {
                        flag = if unlink { flag & !(1 << 8) } else { flag | (1 << 8) };
                    }
                    if flag != old { edit.int(item.key, "flag", flag)?; }
                }
                Ok(())
            })?;
            e.node_editor_set_active_interface(tree, active)?;
            Ok(true)
        })
    }

    pub fn node_editor_interface_add_panel_toggle(&mut self, tree: Handle) -> Result<bool> {
        let Some(panel) = self.node_editor_interface_panel_without_toggle(tree)? else { return Ok(false); };
        let name = self.value(panel)?.string("name").to_owned();
        self.transaction(|e| {
            let socket = e.geometry_interface_new(tree,Some(panel),&name,"",Some(("NodeSocketBool",false)),false)?;
            e.edit(|edit| edit.int(socket.key,"flag",INPUT | (1 << 8)))?;
            e.geometry_interface_move(tree,socket,Some(panel),0)?;
            e.node_editor_set_active_interface(tree,panel)?;
            Ok(true)
        })
    }

    pub fn node_editor_interface_duplicate(&mut self, tree: Handle) -> Result<()> {
        let item = self.node_editor_interface_active(tree)?
            .ok_or_else(|| ShimError::missing("node interface has no active item"))?;
        let parent = self.geometry_interface_parent(item)?;
        self.transaction(|e| {
            let copied = e.copy_editor_interface_item(tree, item, parent)?;
            e.node_editor_place_interface_after(tree, copied, parent, item)?;
            e.node_editor_set_active_interface(tree, copied)
        })
    }

    /// `NodeTreeInterface.copy`: a copy of the item placed right after it.
    pub fn geometry_interface_copy(&mut self, tree: Handle, item: Handle) -> Result<Handle> {
        self.writable(tree)?;
        checked_item(tree, item, &walk(self.value(tree)?)?)?;
        let parent = self.geometry_interface_parent(item)?;
        self.transaction(|e| {
            let copied = e.copy_editor_interface_item(tree, item, parent)?;
            e.node_editor_place_interface_after(tree, copied, parent, item)?;
            Ok(copied)
        })
    }

    pub fn node_editor_interface_remove(&mut self, tree: Handle) -> Result<()> {
        let item = self.node_editor_interface_active(tree)?
            .ok_or_else(|| ShimError::missing("node interface has no active item"))?;
        let original = self.value(tree)?.int("tree_interface.active_index");
        self.transaction(|e| {
            e.geometry_interface_remove(tree, item, true)?;
            let total = walk(e.value(tree)?)?.len().saturating_sub(1) as i64;
            e.edit(|edit| edit.int(tree.key, "tree_interface.active_index", original.clamp(0, total)))
        })
    }

    fn node_editor_place_interface_after(&mut self, tree: Handle, item: Handle, parent: Option<Handle>, after: Handle) -> Result<()> {
        let view = self.value(tree)?;
        let children = children(panel(view, parent.map(Handle::old))?);
        let position = children.into_iter().filter(|&old| old != item.old())
            .position(|old| old == after.old())
            .ok_or_else(|| ShimError::missing("active item is not in the interface panel"))?;
        self.geometry_interface_move(tree, item, parent, position + 1)
    }

    fn node_editor_set_active_interface(&mut self, tree: Handle, item: Handle) -> Result<()> {
        let index = walk(self.value(tree)?)?.iter().position(|&(_, old)| old == item.old())
            .ok_or_else(|| ShimError::missing("new interface item is missing"))?;
        self.edit(|e| e.int(tree.key, "tree_interface.active_index", index as i64))
    }

    fn copy_editor_interface_item(&mut self, tree: Handle, item: Handle, parent: Option<Handle>) -> Result<Handle> {
        let raw = self.value(item)?;
        let name = self.get_json(item, "name")?;
        let description = self.get_json(item, "description")?;
        let flags = raw.int("flag");
        let nested = if raw.ty() == "bNodeTreeInterfacePanel" { children(raw) } else { Vec::new() };
        let socket_type = (raw.ty() == "bNodeTreeInterfaceSocket")
            .then(|| self.get_json(item, "socket_type"))
            .transpose()?;
        let default_attr = if socket_type.is_some() { self.get_json(item, "default_attribute_name")? } else { serde_json::Value::Null };
        let copy = self.geometry_interface_new(
            tree, parent, name.as_str().unwrap_or_default(), description.as_str().unwrap_or_default(),
            socket_type.as_ref().and_then(|v| v.as_str()).map(|ty| (ty, flags & OUTPUT != 0)), flags & 1 != 0,
        )?;
        self.edit(|e| {
            let source = e.value(item.key)?;
            e.int(copy.key, "flag", flags)?;
            for field in ["attribute_domain", "structure_type", "default_input", "default_input_quaternion"] {
                if let Some(value) = source.field(field) {
                    e.field(copy.key, field)?.copy_from_slice(value.bytes());
                }
            }
            if let (Some(input), Some(output)) = (source.follow("socket_data"), e.value(copy.key)?.follow("socket_data")) {
                let bytes = e.bytes_mut(Key::data(copy.owner(), output.old()))?;
                if bytes.len() != input.bytes().len() { return Err(ShimError::unsupported("cannot duplicate this interface default layout")); }
                bytes.copy_from_slice(input.bytes());
            }
            if let Some(text) = default_attr.as_str().filter(|x| !x.is_empty()) {
                set_text(e, copy.key, "default_attribute_name", text, 0)?;
            }
            Ok(())
        })?;
        for old in nested {
            self.copy_editor_interface_item(tree, self.handle(Key::data(tree.owner(), old))?, Some(copy))?;
        }
        self.refresh_geometry_interface(tree)?;
        Ok(copy)
    }

    /// Add a socket when `socket` is Some((idname, output)), or a panel otherwise.
    pub fn geometry_interface_new(
        &mut self,
        tree: Handle,
        parent: Option<Handle>,
        name: &str,
        description: &str,
        socket: Option<(&str, bool)>,
        collapsed: bool,
    ) -> Result<Handle> {
        self.writable(tree)?;
        let view = self.value(tree)?;
        if view.ty() != "bNodeTree" {
            return Err(ShimError::value("expected a node tree"));
        }
        let shader = view.string("idname") == "ShaderNodeTree";
        let items = walk(view)?;
        let parent = checked_parent(tree, parent, &items)?;
        let panel = panel(view, parent)?;
        let addr = panel.ptr("items_array");
        let mut kids = children(panel);
        let uid = view.int("tree_interface.next_uid").max(0);
        let uid = (uid..i64::from(i32::MAX))
            .find(|i| {
                items.iter().all(|&(_, item)| {
                    view.get(item).is_some_and(|v| match v.ty() {
                        "bNodeTreeInterfaceSocket" => {
                            v.string("identifier") != format!("Socket_{i}")
                        }
                        "bNodeTreeInterfacePanel" => v.int("identifier") != *i,
                        _ => true,
                    })
                })
            })
            .ok_or_else(|| ShimError::range("group interface identifier space exhausted"))?;
        let rank = socket.map_or(2, |(_, output)| u8::from(!output));
        let pos = kids
            .iter()
            .position(|&id| view.get(id).is_some_and(|v| item_rank(v) > rank))
            .unwrap_or(kids.len());
        self.transaction(|e| {
            let key = e.edit(|edit| {
                let key = edit.add(
                    tree.owner(),
                    if socket.is_some() {
                        "bNodeTreeInterfaceSocket"
                    } else {
                        "bNodeTreeInterfacePanel"
                    },
                    1,
                )?;
                set_text(edit, key, "name", name, 0)?;
                if !description.is_empty() {
                    set_text(edit, key, "description", description, 0)?;
                }
                if let Some((idname, output)) = socket {
                    if !matches!(
                        idname,
                        "NodeSocketFloat"
                            | "NodeSocketInt"
                            | "NodeSocketBool"
                            | "NodeSocketVector"
                            | "NodeSocketColor"
                            | "NodeSocketRotation"
                            | "NodeSocketMatrix"
                            | "NodeSocketString"
                            | "NodeSocketMenu"
                            | "NodeSocketGeometry"
                            | "NodeSocketObject"
                            | "NodeSocketCollection"
                            | "NodeSocketImage"
                            | "NodeSocketMaterial"
                            | "NodeSocketFont"
                            | "NodeSocketSound"
                            | "NodeSocketBundle"
                            | "NodeSocketClosure"
                    ) && !(shader && idname == "NodeSocketShader") {
                        return Err(ShimError::value(format!(
                            "invalid group socket type {idname:?}"
                        )));
                    }
                    let code = socket_type(idname)?;
                    edit.int(key, "item.item_type", 1)?;
                    set_text(edit, key, "identifier", &format!("Socket_{uid}"), 0)?;
                    set_text(edit, key, "socket_type", idname, 0)?;
                    edit.int(key, "flag", if output { OUTPUT } else { INPUT })?;
                    let value = new_value(edit, tree.owner(), code)?;
                    edit.ptr(key, "socket_data", value)?;
                } else {
                    edit.int(key, "item.item_type", 0)?;
                    edit.int(key, "identifier", uid)?;
                    edit.int(key, "flag", i64::from(collapsed))?;
                }
                kids.insert(pos, key.old);
                replace_array(edit, tree.key, parent, addr, &kids)?;
                edit.int(tree.key, "tree_interface.next_uid", uid + 1)?;
                Ok(key)
            })?;
            e.refresh_geometry_interface(tree)?;
            e.handle(key)
        })
    }

    pub fn geometry_interface_move(
        &mut self,
        tree: Handle,
        item: Handle,
        parent: Option<Handle>,
        position: usize,
    ) -> Result<()> {
        self.writable(tree)?;
        let view = self.value(tree)?;
        let items = walk(view)?;
        let prev = checked_item(tree, item, &items)?;
        let next = checked_parent(tree, parent, &items)?;
        let mut ancestor = next;
        while let Some(old) = ancestor {
            if old == item.old() {
                return Err(ShimError::value("an interface panel cannot contain itself"));
            }
            ancestor = items
                .iter()
                .find(|&&(_, item)| item == old)
                .and_then(|&(p, _)| p);
        }
        let from = panel(view, prev)?;
        let to = panel(view, next)?;
        let (from_array, to_array) = (from.ptr("items_array"), to.ptr("items_array"));
        let mut src = children(from);
        src.retain(|&addr| addr != item.old());
        let mut dst = if prev == next {
            src.clone()
        } else {
            children(to)
        };
        let rank = item_rank(self.value(item)?);
        let first = dst
            .iter()
            .position(|&addr| view.get(addr).is_some_and(|v| item_rank(v) >= rank))
            .unwrap_or(dst.len());
        let last = dst
            .iter()
            .position(|&addr| view.get(addr).is_some_and(|v| item_rank(v) > rank))
            .unwrap_or(dst.len());
        let pos = position.clamp(first, last);
        dst.insert(pos, item.old());
        self.transaction(|e| {
            e.edit(|edit| {
                if prev != next {
                    replace_array(edit, tree.key, prev, from_array, &src)?;
                }
                replace_array(edit, tree.key, next, to_array, &dst)
            })?;
            e.refresh_geometry_interface(tree)
        })
    }

    pub fn geometry_interface_remove(
        &mut self,
        tree: Handle,
        item: Handle,
        move_contents: bool,
    ) -> Result<()> {
        self.writable(tree)?;
        let view = self.value(tree)?;
        let items = walk(view)?;
        let parent = checked_item(tree, item, &items)?;
        let p = panel(view, parent)?;
        let removed = self.value(item)?;
        let mut siblings = children(p);
        let at = siblings
            .iter()
            .position(|&addr| addr == item.old())
            .ok_or_else(|| ShimError::missing("missing interface item"))?;
        let mut doomed = vec![removed];
        siblings.remove(at);
        if removed.ty() == "bNodeTreeInterfacePanel" {
            if move_contents {
                siblings.splice(at..at, children(removed));
                siblings.sort_by_key(|&addr| view.get(addr).map_or(u8::MAX, item_rank));
            } else {
                let mut pending = children(removed);
                while let Some(addr) = pending.pop() {
                    let v = view
                        .get(addr)
                        .ok_or_else(|| ShimError::missing("missing interface item"))?;
                    if v.ty() == "bNodeTreeInterfacePanel" {
                        pending.extend(children(v));
                    }
                    doomed.push(v);
                }
            }
        }
        let array = p.ptr("items_array");
        let mut delete = Vec::new();
        for v in doomed {
            for f in [
                "name",
                "description",
                "identifier",
                "socket_type",
                "default_attribute_name",
                "socket_data",
                "items_array",
            ] {
                let addr = v.ptr(f);
                if addr != 0 {
                    delete.push(Key::data(tree.owner(), addr));
                }
            }
            delete.push(Key::data(tree.owner(), v.old()));
        }
        self.transaction(|e| {
            e.edit(|edit| {
                replace_array(edit, tree.key, parent, array, &siblings)?;
                for key in delete {
                    edit.delete(key)?;
                }
                Ok(())
            })?;
            e.refresh_geometry_interface(tree)
        })
    }

    pub fn editor_ensure_node_panel_state(&mut self, node: Handle, id: i32, closed: bool) -> Result<()> {
        self.writable(node)?;
        let value=self.value(node)?;
        if value.ty()!="bNode" {return Err(ShimError::value("expected a node"));}
        let id=i64::from(id);
        let mut states=value.array("panel_states_array").map(|row|(row.int("identifier"),row.int("flag")&1!=0)).collect::<Vec<_>>();
        if states.iter().any(|&(existing,_)|existing==id) {return Ok(());}
        states.push((id,closed));
        self.sync_group_node_panels(node,&states)
    }

    fn sync_group_node_panels(&mut self, node: Handle, panels: &[(i64,bool)]) -> Result<()> {
        let value = self.value(node)?;
        let old = value.ptr("panel_states_array");
        let saved = value.array("panel_states_array").map(|row| (row.int("identifier"),row.int("flag"))).collect::<Vec<_>>();
        if saved.iter().map(|&(id,_)| id).eq(panels.iter().map(|&(id,_)| id)) { return Ok(()); }
        let flags = saved.into_iter().collect::<std::collections::HashMap<_,_>>();
        self.edit(|edit| {
            let new = if panels.is_empty() {
                0
            } else {
                let (id,_,stride) = field_layout(edit,"bNodePanelState","identifier")?;
                let (flag,_,_) = field_layout(edit,"bNodePanelState","flag")?;
                let endian = edit.file.header().endian;
                let array = edit.add(node.owner(),"bNodePanelState",panels.len())?;
                let bytes = edit.bytes_mut(array)?;
                for (row,&(identifier,default_closed)) in bytes.chunks_exact_mut(stride).zip(panels) {
                    let identifier32 = identifier as i32;
                    row[id..id+4].copy_from_slice(&match endian {
                        ba_blend::Endian::Little => identifier32.to_le_bytes(),
                        ba_blend::Endian::Big => identifier32.to_be_bytes(),
                    });
                    row[flag] = flags.get(&identifier).map_or(u8::from(default_closed),|&flag| flag as u8);
                }
                array.old
            };
            edit.ptr(node.key,"panel_states_array",new)?;
            edit.int(node.key,"num_panel_states",panels.len() as i64)?;
            if old != 0 { edit.delete(Key::data(node.owner(),old))?; }
            Ok(())
        })
    }

    /// Reconcile sockets by interface identifier, dropping links only when a socket is removed.
    pub fn sync_group_node_sockets(&mut self, node: Handle, tree: Option<Handle>) -> Result<()> {
        let host = node_tree(self, node)?;
        let idname = self.value(node)?.string("idname");
        let group_io = matches!(idname, "NodeGroupInput" | "NodeGroupOutput");
        let mut inputs = Vec::new();
        let mut outputs = Vec::new();
        let mut panels = Vec::new();
        if let Some(tree) = tree {
            for h in self.geometry_interface_items(tree)? {
                let item = self.value(h)?;
                if item.ty() == "bNodeTreeInterfacePanel" && !group_io {
                    panels.push((item.int("identifier"),item.int("flag") & 1 != 0));
                }
                if item.ty() != "bNodeTreeInterfaceSocket" {
                    continue;
                }
                let is_out = item.int("flag") & OUTPUT != 0;
                match idname {
                    "NodeGroupInput" if !is_out => outputs.push(socket_decl(item, false)?),
                    "NodeGroupOutput" if is_out => inputs.push(socket_decl(item, true)?),
                    "NodeGroupInput" | "NodeGroupOutput" => {}
                    _ if is_out => outputs.push(socket_decl(item, false)?),
                    _ => inputs.push(socket_decl(item, true)?),
                }
            }
        }
        if group_io {
            let input = idname == "NodeGroupInput";
            let view = self.value(node)?;
            let legacy_type = if input { 7 } else { 8 };
            if view.int("type") != legacy_type {
                let mut flags = view.int("flag") & !(1 << 4);
                if !input {
                    let active_elsewhere = self.value(host)?.list("nodes").any(|v| {
                        v.old() != node.old()
                            && v.string("idname") == "NodeGroupOutput"
                            && v.int("flag") & 64 != 0
                    });
                    if !active_elsewhere {
                        flags |= 64;
                    }
                }
                self.edit(|edit| {
                    edit.int(node.key, "type", legacy_type)?;
                    edit.int(node.key, "flag", flags)
                })?;
            }
            if input {
                outputs.push(simple_socket("NodeSocketVirtual", "__extend__", "", false)?);
            } else {
                inputs.push(simple_socket("NodeSocketVirtual", "__extend__", "", true)?);
            }
        }
        self.transaction(|e| {
            sync_sockets(e,host,node,[&inputs,&outputs])?;
            if !group_io { e.sync_group_node_panels(node,&panels)?; }
            Ok(())
        })
    }

    pub(in crate::dom) fn refresh_geometry_interface(&mut self, tree: Handle) -> Result<()> {
        for candidate in self.items(Kind::ShaderNodeTree) {
            for node in self.nodes(candidate)? {
                let value = self.value(node)?;
                if (candidate == tree
                    && matches!(value.string("idname"), "NodeGroupInput" | "NodeGroupOutput"))
                    || (matches!(value.string("idname"),"GeometryNodeGroup" | "ShaderNodeGroup" | "CompositorNodeGroup" | "TextureNodeGroup")
                        && value.ptr("id") == tree.old())
                {
                    self.sync_group_node_sockets(node, Some(tree))?;
                }
            }
        }
        Ok(())
    }
}

fn checked_item(tree: Handle, h: Handle, items: &[(Option<u64>, u64)]) -> Result<Option<u64>> {
    if h.owner() == tree.owner() {
        if let Some(&(parent, _)) = items.iter().find(|(_, addr)| *addr == h.old()) {
            return Ok(parent);
        }
    }
    Err(ShimError::value(
        "interface item does not belong to this tree",
    ))
}

fn checked_parent(
    tree: Handle,
    h: Option<Handle>,
    items: &[(Option<u64>, u64)],
) -> Result<Option<u64>> {
    h.map(|h| checked_item(tree, h, items).map(|_| h.old()))
        .transpose()
}
