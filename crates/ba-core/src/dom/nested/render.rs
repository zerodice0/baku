//! Render passes, view layers and compositor nodes.

use super::{
    Key, Result,
    geometry::{self, SocketDecl, modifier::{add_property,member,prop_array,prop_child,property_json,write_value}},
    int_if, socket_type_from_idname,
};
use crate::dom::{Handle, NativeEngine, ShimError, render::LAYER_PASSES};

const EFFECTS: &str = "compositor_effects";
const ACTIVE: i64 = 1 << 2;
const SELECTOR: i64 = 1 << 3;
const EFFECT_PROPERTIES: &str = "system_properties";

fn effect_input_kind(data: ba_blend::Value<'_>) -> Option<(&'static str,usize)> {
    Some(match data.ty() {
        "bNodeSocketValueFloat"=>("FLOAT",1),
        "bNodeSocketValueInt"=>("INT",1),
        "bNodeSocketValueBoolean"=>("BOOL",1),
        "bNodeSocketValueMenu"=>("MENU",1),
        "bNodeSocketValueRGBA"=>("COLOR",4),
        "bNodeSocketValueVector"=>("VECTOR",match data.int("dimensions"){2=>2,4=>4,_=>3}),
        "bNodeSocketValueIntVector"=>("INT_VECTOR",if data.int("dimensions")==2{2}else{3}),
        "bNodeSocketValueRotation"=>("ROTATION",3),
        "bNodeSocketValueString"=>("STRING",0),
        _=>return None,
    })
}

fn effect_property_matches(property: ba_blend::Value<'_>,data: ba_blend::Value<'_>) -> bool {
    let ty=property.int("type");
    match effect_input_kind(data) {
        Some(("FLOAT",_))=>matches!(ty,2|8),
        Some(("BOOL",_))=>matches!(ty,1|10),
        Some(("INT"|"MENU",_))=>ty==1,
        Some(("STRING",_))=>ty==0,
        Some(("INT_VECTOR",length))=>ty==5&&property.int("len")==length as i64&&property.int("subtype")==1,
        Some((_,length))=>ty==5&&property.int("len")==length as i64&&matches!(property.int("subtype"),2|8),
        None=>false,
    }
}

fn effect_input_default(data: ba_blend::Value<'_>, length: usize) -> Option<serde_json::Value> {
    if data.ty()=="bNodeSocketValueVector" {
        let values=data.floats::<4>("value");
        Some(serde_json::json!(&values[..length]))
    }else{geometry::value_json(data)}
}

fn effect_properties<'a>(edit: &mut crate::dom::Edit<'a>,effect: Handle) -> Result<(Key,Option<ba_blend::Value<'a>>)> {
    let old=edit.value(effect.key)?.follow(EFFECT_PROPERTIES);
    let root=if let Some(root)=old {Key::data(effect.owner(),root.old())}else{
        let root=add_property(edit,effect.owner(),"SceneCompositorEffectProperties",6)?;
        edit.ptr(effect.key,EFFECT_PROPERTIES,root.old)?;
        root
    };
    Ok((root,old))
}

impl NativeEngine {
    pub fn scene_compositor_effects(&self, scene: Handle) -> Result<Vec<Handle>> {
        let value = self.value(scene)?;
        if value.field(EFFECTS).is_none() { return Err(ShimError::unsupported("this .blend schema has no scene compositor effect stack")); }
        value.list(EFFECTS).map(|effect| self.handle(Key::data(scene.owner(), effect.old()))).collect()
    }

    pub fn add_scene_compositor_effect(&mut self, scene: Handle, name: &str, source: Option<Handle>) -> Result<Handle> {
        self.writable(scene)?;
        let effects = self.scene_compositor_effects(scene)?;
        let source_handle=source;
        let source = source.map(|h| self.value(h)).transpose()?;
        let properties=source.zip(source_handle).and_then(|(row,h)|{
            let old=row.ptr(EFFECT_PROPERTIES);
            (old!=0).then(||Key::data(h.owner(),old))
        });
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
            if let Some(properties)=properties {
                let copy=crate::dom::custom::copy_property_tree(e,properties,scene.owner())?;
                e.ptr(key,EFFECT_PROPERTIES,copy.old)?;
            }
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
        let properties=value.ptr(EFFECT_PROPERTIES);
        let active = value.int("flags") & ACTIVE != 0;
        let other = self.scene_compositor_effects(scene)?.into_iter().find(|&h| h != effect);
        self.edit(|e| {
            if let Some(replacement) = other.filter(|_| active) {
                let flags = e.value(replacement.key)?.int("flags");
                e.int(replacement.key, "flags", flags | ACTIVE)?;
            }
            if properties!=0 {
                crate::dom::custom::delete_property_tree(e,Key::data(effect.owner(),properties))?;
            }
            e.unlink(scene.key, EFFECTS, effect.key)?;
            if other.is_none() && e.value(scene.key)?.ptr("compositing_node_group") != 0 {
                e.ptr(scene.key, "compositing_node_group", 0)?;
            }
            e.delete(effect.key)
        })
    }

    pub fn rename_scene_compositor_effect(&mut self,effect: Handle,name: &str) -> Result<()> {
        self.writable(effect)?;
        let scene=self.value(self.handle(Key::id(effect.owner()))?)?;
        if scene.ty()!="Scene"||!scene.list(EFFECTS).any(|row|row.old()==effect.old()) {
            return Err(ShimError::value("expected a scene compositor effect"));
        }
        let used=scene.list(EFFECTS).filter(|row|row.old()!=effect.old()).map(|row|row.string("name")).collect();
        let name=if name.is_empty(){"Scene Effect"}else{&name[..name.floor_char_boundary(63.min(name.len()))]};
        let name=crate::dom::ids::view_layers::unique_name(&used,name).into_owned();
        let current=self.value(effect)?.string("name");
        if current==name{return Ok(());}
        let old_prefix=format!("compositor_effects[{}]",serde_json::json!(current));
        let new_prefix=format!("compositor_effects[{}]",serde_json::json!(name));
        let rename=|path: &str|path.strip_prefix(&old_prefix).map(|suffix|format!("{new_prefix}{suffix}"));
        let mut paths=std::collections::HashMap::new();
        let path_field=crate::dom::animation::fcurve_path_field(self.document())?;
        if let Some(animation)=ba_blend::rig::anim_data(scene) {
            let own=[(animation.action,animation.slot_handle),(animation.temporary_action,animation.temporary_slot)];
            let actions=own.into_iter().chain(animation.strips().map(|strip|(strip.action,strip.slot_handle)))
                .filter(|(action,_)|*action!=0).collect::<std::collections::HashSet<_>>();
            for (address,slot) in actions {
                if self.document().get(address).is_none_or(|v|v.ptr("id.lib")!=0){continue;}
                let Some(action)=self.document().action(address) else{continue;};
                for curve in action.fcurves.iter().chain(action.slot_fcurves(slot)){
                    if let Some(path)=rename(&curve.rna_path)&&let Some(raw)=self.document().get(curve.old){
                        paths.insert(Key::data(address,curve.old),(raw.ptr(path_field),path));
                    }
                }
            }
        }
        if let Some(animation)=scene.follow("adt") {
            for curve in animation.list("drivers"){
                if let Some(path)=rename(curve.string(path_field)){
                    paths.insert(Key::data(scene.old(),curve.old()),(curve.ptr(path_field),path));
                }
            }
        }
        let targets=crate::dom::animation::renamed_driver_targets(self.document(),scene.old(),rename);
        self.edit(|e|{
            e.string(effect.key,"name",&name)?;
            for (curve,(old,path)) in paths {
                crate::dom::animation::write_text_field(e,curve.owner,curve,"FCurve",path_field,&path)?;
                if old!=0{e.delete(Key::data(curve.owner,old))?;}
            }
            for (var,slot,path) in targets {
                crate::dom::animation::write_driver_target_path(e,var,slot,&path)?;
            }
            Ok(())
        })
    }

    fn scene_effect_input_sockets(&self,effect: Handle) -> Result<Vec<Handle>> {
        let row=self.value(effect)?;
        if row.ty()!="SceneCompositorEffect" {return Err(ShimError::value("expected a scene compositor effect"));}
        let Some(tree)=row.follow("node_group") else{return Ok(Vec::new());};
        Ok(self.geometry_interface_items(self.handle(Key::id(tree.old()))?)?.into_iter().filter(|&h|{
            self.value(h).is_ok_and(|s|s.ty()=="bNodeTreeInterfaceSocket"&&s.int("flag")&1!=0)
        }).skip(1).filter(|&h|self.value(h).is_ok_and(|s|s.int("flag")&8==0)).collect())
    }

    pub fn studio_scene_effect_inputs(&self,effect: Handle) -> Result<serde_json::Value> {
        use serde_json::json;
        let row=self.value(effect)?;
        if row.ty()!="SceneCompositorEffect"{return Err(ShimError::value("expected a scene compositor effect"));}
        let Some(tree)=row.follow("node_group") else{return Ok(json!([]));};
        let panel_values=row.follow(EFFECT_PROPERTIES).and_then(|group|member(group,"panels"));
        let mut inputs=Vec::new();
        let mut first=true;
        for (parent,old) in geometry::interface::walk(tree)? {
            let Some(socket)=tree.get(old) else{continue;};
            if socket.ty()=="bNodeTreeInterfacePanel" {
                let id=format!("open_{}",socket.int("identifier"));
                let open=panel_values.and_then(|group|member(group,&id)).map_or(socket.int("flag")&1==0,|prop|prop.int("data.val")!=0);
                inputs.push(json!({"id":id,"name":socket.string("name"),"kind":"PANEL",
                    "key":old.to_string(),"parent":parent.map(|v|v.to_string()),"open":open}));
                continue;
            }
            if socket.ty()!="bNodeTreeInterfaceSocket"||socket.int("flag")&1==0{continue;}
            if std::mem::take(&mut first)||socket.int("flag")&8!=0{continue;}
            let id=socket.string("identifier");
            let Some(data)=socket.follow("socket_data") else{continue;};
            let Some((kind,length))=effect_input_kind(data) else{continue;};
            let value=crate::compositor::effect_input(row,id).filter(|&p|effect_property_matches(p,data)).and_then(property_json)
                .or_else(||effect_input_default(data,length));
            let mut input=json!({"id":id,"name":socket.string("name"),"kind":kind,"value":value,
                "parent":parent.map(|v|v.to_string())});
            if kind=="MENU" {
                let items=self.geometry_tree_menu_items(tree,id)?;
                if items.is_empty(){continue;}
                input["items"]=json!(items);
            }
            inputs.push(input);
        }
        let values:std::collections::HashMap<&str,crate::compositor::usage::Known>=inputs.iter().filter_map(|input|{
            use crate::compositor::usage::Known;
            let value=&input["value"];
            let known=match input["kind"].as_str()? {
                "FLOAT"=>Known::Float(value.as_f64()? as f32),
                "INT"|"MENU"=>Known::Int(value.as_i64()?),
                "BOOL"=>Known::Bool(value.as_bool().or_else(||value.as_i64().map(|v|v!=0))?),
                "VECTOR"=>{
                    let v=value.as_array().filter(|v|v.len()==3)?;
                    Known::Vector([v[0].as_f64()? as f32,v[1].as_f64()? as f32,v[2].as_f64()? as f32])
                }
                _=>return None,
            };
            Some((input["id"].as_str()?,known))
        }).collect();
        let usage=crate::compositor::usage::group_input_usage(tree,&|id|
            values.get(id).copied().unwrap_or(crate::compositor::usage::Known::Unknown));
        drop(values);
        for input in &mut inputs {
            let Some(row)=input["id"].as_str().and_then(|id|usage.get(id)).copied() else{continue;};
            input["used"]=json!(row.used);
            input["visible"]=json!(row.visible);
        }
        Ok(json!(inputs))
    }

    pub fn studio_set_scene_effect_input(&mut self,effect: Handle,id: &str,value: &serde_json::Value) -> Result<()> {
        self.writable(effect)?;
        if let Some(panel_id)=id.strip_prefix("open_").and_then(|id|id.parse::<i64>().ok()) {
            let row=self.value(effect)?;
            if row.ty()!="SceneCompositorEffect"{return Err(ShimError::value("expected a scene compositor effect"));}
            let tree=row.follow("node_group").ok_or_else(||ShimError::missing("compositor node group"))?;
            if !geometry::interface::walk(tree)?.into_iter().any(|(_,old)|tree.get(old)
                .is_some_and(|item|item.ty()=="bNodeTreeInterfacePanel"&&item.int("identifier")==panel_id)){
                return Err(ShimError::missing("compositor interface panel"));
            }
            return self.edit(|edit|{
                let (root,old)=effect_properties(edit,effect)?;
                let previous=old.and_then(|r|member(r,"panels"));
                let panels=prop_child(edit,root,old,"panels",6)?;
                let property=prop_child(edit,panels,previous,id,10)?;
                write_value(edit,property,"bNodeSocketValueBoolean",value,None)
            });
        }
        let handle=self.scene_effect_input_sockets(effect)?.into_iter()
            .find(|&h|self.value(h).is_ok_and(|s|s.string("identifier")==id))
            .ok_or_else(||ShimError::missing("scene compositor effect input"))?;
        let data=self.value(handle)?.follow("socket_data").ok_or_else(||ShimError::missing("compositor socket data"))?;
        let Some((kind,length))=effect_input_kind(data) else{return Err(ShimError::unsupported("this compositor input type"));};
        let ty=data.ty().to_owned();
        let menu_value=if kind=="MENU" {
            let tree=self.value(effect)?.follow("node_group").ok_or_else(||ShimError::missing("compositor node group"))?;
            let items=self.geometry_tree_menu_items(tree,id)?;
            let token=value.as_str().ok_or_else(||ShimError::value("expected menu identifier"))?;
            Some(serde_json::json!(Self::geometry_menu_code(token,&items)?))
        }else{None};
        let value=menu_value.as_ref().unwrap_or(value);
        self.edit(|edit|{
            let (root,old)=effect_properties(edit,effect)?;
            let old_inputs=old.and_then(|r|member(r,"inputs"));
            let inputs=prop_child(edit,root,old,"inputs",6)?;
            let old_socket=old_inputs.and_then(|r|member(r,id));
            let socket=prop_child(edit,inputs,old_inputs,id,6)?;
            let previous=old_socket.and_then(|r|member(r,"value"));
            let property=prop_child(edit,socket,old_socket,"value",2)?;
            if let Some(previous)=previous.filter(|r|matches!(r.int("type"),0|5)&&r.ptr("data.pointer")!=0) {
                edit.delete(Key::data(effect.owner(),previous.ptr("data.pointer")))?;
            }
            if matches!(kind,"VECTOR"|"INT_VECTOR"|"ROTATION") {
                let expected=||ShimError::value("invalid compositor input vector");
                let values=value.as_array().filter(|a|a.len()==length).ok_or_else(expected)?;
                let mut bytes=[0;16];
                for (slot,element) in bytes.chunks_exact_mut(4).zip(values) {
                    let data=if kind=="INT_VECTOR" {
                        element.as_i64().and_then(|n|i32::try_from(n).ok()).ok_or_else(expected)?.to_le_bytes()
                    }else{
                        element.as_f64().map(|n|n as f32).filter(|v|v.is_finite()).ok_or_else(expected)?.to_le_bytes()
                    };
                    slot.copy_from_slice(&data);
                }
                prop_array(edit,property,&bytes[..length*4],kind=="INT_VECTOR")
            }else{write_value(edit,property,&ty,value,None)}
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

    pub fn assign_scene_compositor_effect_tree(&mut self,effect: Handle,tree: Option<Handle>,selector: bool) -> Result<()> {
        self.writable(effect)?;
        if let Some(tree)=tree {
            let record=self.value(tree)?;
            if record.ty()!="bNodeTree"||record.string("idname")!="CompositorNodeTree"
                ||record.follow("compositor_node_asset_traits").is_some_and(|traits|traits.int("flag")&2==0)
            {
                return Err(ShimError::value("expected a Compositor Node Tree"));
            }
        }
        let row=self.value(effect)?;
        let address=tree.map_or(0,Handle::old);
        let old=row.ptr("node_group");
        let mut obsolete=Vec::new();
        if old!=address&&let Some(tree)=tree&&let Some(properties)=row.follow(EFFECT_PROPERTIES) {
            let mut inputs=std::collections::HashMap::new();
            let mut panels=std::collections::HashSet::new();
            for item in self.geometry_interface_items(tree)? {
                let item=self.value(item)?;
                match item.ty() {
                    "bNodeTreeInterfaceSocket" if item.int("flag")&1!=0=>{
                        if let Some(data)=item.follow("socket_data"){inputs.insert(item.string("identifier"),data);}
                    }
                    "bNodeTreeInterfacePanel"=>{panels.insert(format!("open_{}",item.int("identifier")));}
                    _=>{}
                }
            }
            for (name,is_input) in [("inputs",true),("panels",false)] {
                let Some(group)=member(properties,name) else{continue;};
                for child in group.list("data.group") {
                    let identifier=child.string("name");
                    let keep=if is_input {
                        inputs.get(identifier).is_some_and(|data|{
                            member(child,"value").is_some_and(|value|effect_property_matches(value,*data))
                        })
                    }else{panels.contains(identifier)};
                    if !keep{obsolete.push((Key::data(effect.owner(),group.old()),Key::data(effect.owner(),child.old())));}
                }
            }
        }
        let flags = (row.int("flags") & !SELECTOR) | if selector { SELECTOR } else { 0 };
        self.edit(|e| {
            let endian=e.file.header().endian;
            for (group,child) in obsolete {
                let len=crate::dom::authoring::read_uint_slice(endian,e.field(group,"len")?) as i64;
                e.unlink(group,"data.group",child)?;
                e.int(group,"len",len-1)?;
                crate::dom::custom::delete_property_tree(e,child)?;
            }
            if old!=address {
                e.ptr(effect.key,"node_group",address)?;
            }
            e.int(effect.key, "flags", flags)
        })
    }

    pub fn create_scene_effect_tree(&mut self) -> Result<Handle> {
        let tree = self.create_node_group("Scene Compositor", "CompositorNodeTree")?;
        self.tree_interface_new_socket(tree, "Image", "INPUT", "NodeSocketColor", "")?;
        self.tree_interface_new_socket(tree, "Image", "OUTPUT", "NodeSocketColor", "")?;
        let output = self.create_node_at(tree, "NodeGroupOutput", "Group Output", [200.0, 100.0])?;
        let input = self.create_node_at(tree, "NodeGroupInput", "Group Input", [-290.0, 100.0])?;
        self.sync_group_node_sockets(output, Some(tree))?;
        self.sync_group_node_sockets(input, Some(tree))?;
        self.create_link(tree, input, self.find_socket(input, "Image")?, output, self.find_socket(output, "Image")?)?;
        self.set_bool(output, "select", true)?;
        self.set_bool(input, "select", true)?;
        self.node_tree_active_set(tree, Some(input))?;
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
