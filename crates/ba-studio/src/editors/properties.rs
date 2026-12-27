use crate::editor::{Cx, Editor, Space};
use crate::fields::{self, group, text};
use crate::layout_data::{self, icons};
use egui::{Button, Color32, Frame, Layout, Margin, Rect, ScrollArea, Sense, Ui, UiBuilder, pos2, vec2};
use serde_json::{Value, json};

const TABS: [(&str, &str, &str, u8); 21] = [
    ("TOOL", "Active Tool", "TOOL_SETTINGS", 0),
    ("RENDER", "Render", "RENDER_STILL", 1), ("OUTPUT", "Output", "OUTPUT", 1),
    ("SCENE", "Scene", "SCENE_DATA", 1), ("VIEW_LAYER", "View Layer", "RENDERLAYERS", 1),
    ("COMPOSITOR", "Compositor", "NODE_COMPOSITING", 1), ("WORLD", "World", "WORLD", 1),
    ("COLLECTION", "Collection", "OUTLINER_COLLECTION", 2),
    ("OBJECT", "Object", "OBJECT_DATA", 3), ("MODIFIER", "Modifiers", "MODIFIER", 3),
    ("SHADERFX", "Effects", "SHADERFX", 3), ("PARTICLES", "Particles", "PARTICLES", 3),
    ("PHYSICS", "Physics", "PHYSICS", 3), ("CONSTRAINT", "Constraints", "CONSTRAINT", 3),
    ("DATA", "Data", "MESH_DATA", 3), ("BONE", "Bone", "BONE_DATA", 3),
    ("BONE_CONSTRAINT", "Bone Constraints", "CONSTRAINT_BONE", 3),
    ("MATERIAL", "Material", "MATERIAL", 3), ("TEXTURE", "Texture", "TEXTURE", 4),
    ("STRIP", "Strip", "SEQUENCE", 5), ("STRIP_MODIFIER", "Strip Modifiers", "MODIFIER", 5),
];
const TAB_STATE: &str = r#"
const space=C.window.screen.areas[params.area]?.spaces[0];
return ((C)=>{
    const safe=f=>{try{return !!f()}catch{return false}};
    const pin=space?.use_pin_id?space.pin_id:null,pinType=pin?.id_type;
    const o=C.object, type=o?.type;
    const scene=!pin||pinType==='SCENE';
    const ob=!pin||pinType==='OBJECT';
    const mesh=type==='MESH', gp=type==='GREASEPENCIL';
    const collection=pinType==='COLLECTION'||scene&&safe(()=>C.collection&&C.collection!==C.scene.collection);
    const data=ob&&!!o||['MESH','CURVE','ARMATURE','META','LATTICE','CAMERA','LIGHT','SPEAKER','LIGHT_PROBE',
        'GREASEPENCIL','CURVES','POINTCLOUD','VOLUME','FONT'].includes(pinType);
    const bone=pinType==='ARMATURE'||ob&&type==='ARMATURE';
    const sequencer=C.workspace?.sequencer_scene;
    const strip=scene&&safe(()=>pinType==='SCENE'?C.active_strip:sequencer?.sequence_editor?.active_strip);
    const texture=(!pin||pinType==='TEXTURE'||pinType==='OBJECT')&&safe(()=>C.texture||C.texture_user);
    const modifiers=ob&&['EMPTY','MESH','CURVE','FONT','SURFACE','LATTICE','GREASEPENCIL','CURVES','POINTCLOUD','VOLUME'].includes(type);
    const material=pinType==='MATERIAL'||ob&&['MESH','CURVE','FONT','SURFACE','META','CURVES','GREASEPENCIL','POINTCLOUD','VOLUME'].includes(type);
    return {context:space?.studio_context_tab??space?.context,search:space?.search_filter??'',object:type,visible:{
        TOOL:true,RENDER:scene,OUTPUT:scene,SCENE:scene,VIEW_LAYER:scene,COMPOSITOR:scene,WORLD:scene||pinType==='WORLD',
        COLLECTION:collection,OBJECT:ob&&!!o,MODIFIER:modifiers,SHADERFX:ob&&gp,PARTICLES:pinType==='PARTICLE'||ob&&mesh,
        PHYSICS:ob&&!!o,CONSTRAINT:ob&&!!o,DATA:data,
        BONE:bone,BONE_CONSTRAINT:ob&&safe(()=>C.active_pose_bone),MATERIAL:material,TEXTURE:texture,STRIP:strip,STRIP_MODIFIER:strip&&!!sequencer
    }};
})(space?.studio_context??C);
"#;

pub struct Properties {
    space: Space,
    tab: usize,
    searched: String,
}

impl Properties {
    pub fn new(space: Space) -> Self {
        Self { space, tab: 8, searched: String::new() }
    }
}

impl Editor for Properties {
    fn space(&self) -> Space { self.space }

    fn body(&mut self, ui: &mut Ui, cx: &mut Cx<'_>) {
        let area = cx.area;
        let rev=cx.client.revision();
        let state=cx.client.panel_query_versioned(&format!("properties:tabs:{area}"),TAB_STATE,json!({"area":area}),
            crate::client::PanelReadScope::MeshSelectionInvariant);
        let Some((version,Ok(state)))=state else{ui.spinner();return;};
        let viewport_tab = text(state, "context");
        let object_type = text(state, "object");
        let light_or_camera = matches!(object_type, "CAMERA" | "LIGHT");
        let data_icon = match object_type {
            "CAMERA" => Some("CAMERA_DATA"), "LIGHT" => Some("LIGHT_DATA"),
            "CURVE" => Some("CURVE_DATA"), "ARMATURE" => Some("ARMATURE_DATA"),
            _ => None,
        };
        let visibility = TABS.map(|(id, _, _, _)| state["visible"][id] == true);
        let search = text(state, "search").to_owned();
        if version==rev {
            let visible=|tab: &str|TABS.iter().zip(visibility).position(|(&(id,_,_,_),visible)|id==tab&&visible);
            let shading=matches!(viewport_tab,"MATERIAL"|"WORLD"|"TEXTURE")||viewport_tab=="DATA"&&light_or_camera;
            self.tab=visible(viewport_tab)
                .or_else(||if shading {
                    visible("MATERIAL").or_else(||if light_or_camera {visible("DATA")}else{None})
                        .or_else(||visible("WORLD")).or_else(||visible("RENDER"))
                }else{visible("OBJECT")})
                .or_else(||["RENDER","SCENE","WORLD","DATA","MATERIAL","TEXTURE","PARTICLES","BONE","VIEW_LAYER"]
                    .into_iter().find_map(visible))
                .unwrap_or(0);
        }
        let mut visible_tabs = [""; TABS.len()];
        let mut count = 0;
        for (&(id, _, _, _), visible) in TABS.iter().zip(visibility) {
            if visible {
                visible_tabs[count] = id;
                count += 1;
            }
        }
        let results = layout_data::property_search(cx, &visible_tabs[..count], &search);
        let matches = results.as_deref().and_then(|result| result.as_ref().ok())
            .and_then(|node| node.get("matches")).map(|value| value.list());
        let has_match = |id: &str| matches.unwrap_or_default().iter()
            .any(|item| item.list().first().and_then(|part| part.as_str()) == Some(id));
        if search.is_empty() {
            self.searched.clear();
        } else if matches.is_some() && self.searched != search && version == rev {
            self.searched.clone_from(&search);
            if self.tab != 0 && !has_match(TABS[self.tab].0) {
                let next = (self.tab + 1..TABS.len()).chain(1..self.tab)
                    .find(|&i| has_match(TABS[i].0));
                if let Some(next) = next {
                    self.tab = next;
                    cx.client.set(&fields::space(area), "context", json!(TABS[next].0));
                }
            }
        }
        let (rect, _)=ui.allocate_exact_size(ui.available_size(),Sense::hover());
        let x=(rect.left()+28.).min(rect.right());
        let tabs=Rect::from_min_max(rect.min,pos2(x,rect.bottom()));
        let content=Rect::from_min_max(pos2(x,rect.top()),rect.max);
        ui.painter().rect_filled(tabs,0.,ui.visuals().extreme_bg_color);
        ui.painter().vline(x,tabs.y_range(),egui::Stroke::new(1.,crate::theme::EDGE));
        let mut rail=ui.new_child(UiBuilder::new().id_salt("properties-tabs").max_rect(tabs)
            .layout(Layout::top_down(egui::Align::Center)));
        rail.set_clip_rect(tabs);
        rail.spacing_mut().item_spacing.y=1.;
        ScrollArea::vertical().scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden).show(&mut rail,|ui|{
            ui.add_space(5.);
            let mut group=None;
            for (i, &(id, label, icon, section)) in TABS.iter().enumerate() {
                if !visibility[i] {continue;}
                if group.is_some_and(|last|last!=section){ui.add_space(6.);}
                group=Some(section);
                let icon=if id=="DATA" {data_icon.unwrap_or(icon)}else{icon};
                let active=self.tab==i;
                let button=Button::new(icons::rich(ui,icon,"")).min_size(vec2(25.,26.))
                    .fill(if active {Color32::from_gray(0x36)} else {Color32::TRANSPARENT})
                    .stroke(egui::Stroke::NONE).frame_when_inactive(active);
                let response = if matches.is_some() && !has_match(id) {
                    ui.scope(|ui| { ui.multiply_opacity(0.5); ui.add(button) }).inner
                } else {
                    ui.add(button)
                }.on_hover_text(label);
                response.widget_info(||egui::WidgetInfo::selected(egui::Role::Button,true,active,label));
                if response.clicked() {
                    self.tab=i;
                    cx.client.set(&fields::space(area),"context",json!(id));
                }
            }
        });
        if ui.rect_contains_pointer(tabs)
            && let Some(delta)=ui.input(|i|i.events.iter().find_map(|event|match event {
                egui::Event::MouseWheel{delta,modifiers,..} if modifiers.ctrl&&delta.y!=0.=>Some(delta.y),
                _=>None,
            }))
        {
            cx.client.op("screen.space_context_cycle",json!({"direction":if delta>0.{"PREV"}else{"NEXT"}}),area);
        }
        let mut main=ui.new_child(UiBuilder::new().id_salt("properties-panels").max_rect(content));
        main.set_clip_rect(content);
        ScrollArea::vertical().id_salt(("properties",area,self.tab)).show(&mut main,|ui|{
            Frame::new().inner_margin(Margin::symmetric(9,8)).show(ui,|ui|{
                ui.set_min_width(ui.available_width());
                let tab=TABS[self.tab].0;
                let search = if tab == "TOOL" { "" } else { &search };
                layout_data::draw(ui,cx,layout_data::Request{context:tab,search,..layout_data::Request::region("WINDOW")});
                addon_panels(ui,cx,tab);
            });
        });
    }
}

fn addon_panels(ui: &mut Ui,cx: &mut Cx<'_>,tab: &str) {
    let area=cx.area;
    let key=format!("properties:addon:panels:{area}");
    let code=r#"
if (!bpy.utils.registered_panels().length)return [];
const window=C.window,screen=window?.screen,area=screen?.areas[params.area],region=area?.regions.find(r=>r.type==='WINDOW');
if (!region)return [];
return bpy.utils.registered_panels({...area.spaces.active.studio_panel_context,area,region,window,screen})
  .filter(p=>!p.region_type||p.region_type==='WINDOW');
"#;
    let Some(panels)=cx.client.panel_query(&key,code,json!({"area":area}),crate::client::PanelReadScope::Contextual)
        .and_then(|r|r.as_ref().ok()).and_then(Value::as_array) else{return;};
    let panels=panels.iter().filter(|p|text(p,"context").is_empty()||text(p,"context").eq_ignore_ascii_case(tab)).cloned().collect::<Vec<_>>();
    addon_group(ui,cx,&panels,"",&mut Vec::new());
}

fn addon_group(ui: &mut Ui,cx: &mut Cx<'_>,panels: &[Value],parent: &str,seen: &mut Vec<String>) {
    for panel in panels.iter().filter(|panel|text(panel,"parent_id")==parent) {
        let id=text(panel,"id");
        if id.is_empty()||seen.iter().any(|x|x==id) {continue;}
        seen.push(id.to_owned());
        let label=text(panel,"label");
        group(ui,id,if label.is_empty(){id}else{label},false,|ui| {
            if fields::visible(ui,ui.spacing().interact_size.y) {
                layout_data::layout(ui,cx,&panel["layout"]);
            }
            addon_group(ui,cx,panels,id,seen);
        });
        seen.pop();
    }
}
