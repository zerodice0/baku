//! Stacks, trees and node inputs for templates whose record carries only the
//! call: the studio lists them itself. A record with children replaces these.

use super::Renderer;
use crate::client::{Client, OpContext};
use crate::fields::{self, Options, group, property, query};
use egui::Ui;
use serde_json::{Value, json};

impl Renderer<'_, '_> {
    /// The modifier, constraint, effect or strip modifier stack of the area.
    pub(super) fn stack(&mut self, ui: &mut Ui, kind: &str) {
        let area = self.cx.area;
        let context = format!("{}.studio_context", fields::space(area));
        let bone = self.tab_is_bone_constraint();
        let path = match kind {
            "template_modifiers" => format!("{context}.object.modifiers"),
            "template_constraints" if bone => format!("{context}.active_pose_bone.constraints"),
            "template_constraints" => format!("{context}.object.constraints"),
            "template_shaderfx" => format!("{context}.object.shader_effects"),
            _ => format!("{context}.active_strip.modifiers"),
        };
        let key = format!("record:stack:{area}:{kind}:{bone}");
        let source = format!("try{{return Array.from({path}??[],m=>m.name)}}catch{{return []}}");
        let Some(names) = query(self.cx, &key, &source, json!({})).and_then(Value::as_array).cloned() else {
            ui.spinner();
            return;
        };
        for name in names.iter().filter_map(Value::as_str) {
            let owner = fields::named(&path, name);
            group(ui, (&owner, "stack"), name, true, |ui| {
                self.all(ui, &owner, &["type", "is_active", "is_valid", "is_override_data", "execution_time", "show_expanded"]);
                if ui.button("Remove").clicked() {
                    let mut members = json!({});
                    let (operator, args) = match kind {
                        "template_modifiers" => ("object.modifier_remove", json!({"modifier": name})),
                        "template_shaderfx" => ("object.shaderfx_remove", json!({"shaderfx": name})),
                        "template_constraints" => {
                            members = json!({"constraint": Client::rna_path(&owner)});
                            ("constraint.delete", json!({"constraint": name, "owner": if bone { "BONE" } else { "OBJECT" }}))
                        }
                        _ => ("sequencer.strip_modifier_remove", json!({"name": name})),
                    };
                    self.cx.client.op_in(operator, args, OpContext { area, region: "WINDOW", exec: "EXEC_DEFAULT", members });
                }
            });
        }
    }

    fn tab_is_bone_constraint(&mut self) -> bool {
        let area = self.cx.area;
        let source = "return C.window.screen.areas[params.area]?.spaces[0]?.context==='BONE_CONSTRAINT'";
        query(self.cx, &format!("record:bone-tab:{area}"), source, json!({"area": area}))
            .is_some_and(|value| value == true)
    }

    fn all(&mut self, ui: &mut Ui, owner: &str, omit: &[&str]) {
        let source = format!("return {owner}?.bl_rna?.properties?.filter(p=>p.type!=='COLLECTION'&&!p.is_readonly\
            &&p.identifier!=='rna_type').map(p=>p.identifier)??[]");
        let Some(ids) = query(self.cx, &format!("record:props:{owner}"), &source, json!({}))
            .and_then(Value::as_array).cloned() else { return };
        for id in ids.iter().filter_map(Value::as_str).filter(|id| !omit.contains(id)) {
            property(ui, self.cx, owner, id, Options::default());
        }
    }

    /// The active node's settings and unlinked input values.
    pub(super) fn node_inputs(&mut self, ui: &mut Ui) {
        let area = self.cx.area;
        let node = format!("{}.edit_tree.nodes.active", fields::space(area));
        let source = format!("const n={node};return n?[n.name,n.inputs.values().map((s,i)=>\
            [i,s.name,!s.is_linked&&!s.hide&&s.enabled&&s.default_value!==undefined]).filter(r=>r[2])]:null");
        let Some(found) = query(self.cx, &format!("record:node-inputs:{area}"), &source, json!({})).cloned() else { return };
        if found.is_null() {
            return;
        }
        self.all(ui, &node, &["name", "label", "location", "location_absolute", "width", "height", "parent",
            "select", "hide", "color", "use_custom_color", "warning_propagation"]);
        for row in found[1].as_array().into_iter().flatten() {
            let owner = format!("{node}.inputs[{}]", row[0]);
            let options = Options { label: row[1].as_str(), ..Options::default() };
            property(ui, self.cx, &owner, "default_value", options);
        }
    }

    /// Rows of a tree template; a click makes the row active.
    pub(super) fn rows(&mut self, ui: &mut Ui, kind: &str) {
        let area = self.cx.area;
        let interface = format!("{}.edit_tree.interface", fields::space(area));
        let (collection, active) = match kind {
            "template_bone_collection_tree" => ("C.object.data.collections_all", "C.object.data.collections.active"),
            "template_shape_key_tree" => ("C.object.data.shape_keys.key_blocks", "C.object.active_shape_key"),
            "template_grease_pencil_layer_tree" => ("C.object.data.layers", "C.object.data.layers.active"),
            _ => ("", ""),
        };
        let source = if collection.is_empty() {
            format!("const c={interface};return c.items_tree.values().map((x,i)=>[x.name,\
                `{interface}.items_tree[${{i}}]`,x===c.active])")
        } else {
            format!("const a={active};return Array.from({collection}??[],x=>[x.name,\
                `{collection}[${{JSON.stringify(x.name)}}]`,x===a])")
        };
        let Some(found) = query(self.cx, &format!("record:rows:{area}:{kind}"), &source, json!({}))
            .and_then(Value::as_array).cloned() else { return };
        for row in &found {
            let (Some(name), Some(item)) = (row[0].as_str(), row[1].as_str()) else { continue };
            if ui.selectable_label(row[2] == true, name).clicked() {
                self.activate(kind, item);
            }
        }
    }
}
