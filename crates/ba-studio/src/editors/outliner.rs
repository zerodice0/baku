use crate::client::OpContext;
use crate::editor::{Cx, Editor, Space};
use crate::fields::{self, Options, property};
use crate::layout_data::icons;
use egui::{Align, Align2, Color32, Layout, Rect, ScrollArea, Sense, Stroke, Ui, UiBuilder, pos2, vec2};
use serde_json::{Value, json};

type Restriction=(&'static str,&'static str,&'static str,[&'static str;2]);
const COLUMNS: &[Restriction] = &[
    ("show_restrict_column_enable","exclude","Include",["CHECKBOX_HLT","CHECKBOX_DEHLT"]),
    ("show_restrict_column_select","hide_select","Selectable",["RESTRICT_SELECT_OFF","RESTRICT_SELECT_ON"]),
    ("show_restrict_column_hide","hide_local","Hide in View Layer",["HIDE_OFF","HIDE_ON"]),
    ("show_restrict_column_viewport","hide_viewport","Viewport",["RESTRICT_VIEW_OFF","RESTRICT_VIEW_ON"]),
    ("show_restrict_column_render","hide_render","Render",["RESTRICT_RENDER_OFF","RESTRICT_RENDER_ON"]),
    ("show_restrict_column_holdout","holdout","Holdout",["HOLDOUT_OFF","HOLDOUT_ON"]),
    ("show_restrict_column_indirect_only","indirect_only","Indirect Only",["INDIRECT_ONLY_OFF","INDIRECT_ONLY_ON"]),
];
const STATE_QUERY: &str = r#"
const s=C.window.screen.areas[params.area]?.spaces[0];
const display=s?.display_mode,view=display==='VIEW_LAYER',scenes=display==='SCENES';
const mode=(view||scenes)&&s.show_mode_column,shift=view&&s.use_filter_collection&&!s.use_filter_view_layers;
return {display, users:(display==='LIBRARIES'||display==='ORPHAN_DATA')&&s.show_users_column,
    objectMode:mode, indent:Number(mode)-Number(shift), columns:params.columns.map((k,i)=>(view||scenes&&i>0&&i<5)&&s?.[k])};
"#;
const ROWS: &str = r#"
const s=C.window.screen.areas[params.area]?.spaces[0],[count,rows,labels]=s?.studio_outliner_page(params.start,params.end,!!params.labels)??[0,[]];
const get=(o,k)=>{try{return o?.[k]}catch{return null}};
const active=C.object?.session_uid;
return {
    count, labels, page:params.page,
    rows:rows.map(r=>{
        const o=r.target,l=r.layer,c=r.collection,t=get(o,'id_type');
        const fields={};
        for(const k of params.columns){
            if(r.kind===40)continue;
            fields[k]=k==='hide_local'?l?get(l,'hide_viewport'):o?.hide_get?.():
                ['exclude','holdout','indirect_only'].includes(k)?get(l,k):get(c??o,k);
        }
        const f=r.value_field, owner=o??D;
        const field=f&&(!r.has_children||r.closed)?{...f,defined:!!o,
            name:f.pointer?get(get(owner,f.identifier),'name')??'':null}:null;
        return {index:r.index,depth:r.depth,label:r.label,kind:r.kind,stripType:r.strip_type,closed:r.closed,children:r.has_children,field,
            selected:r.selected,active:r.active,renaming:r.renaming,property:r.property,idType:t,
            layer:!!l,collection:!!c,name:get(o,'name'),mode:params.mode?get(o,'mode'):null,
            objectType:t==='OBJECT'||t==='LIGHT'||t==='CURVE'?get(o,'type'):null,
            activeObject:t==='OBJECT'&&get(o,'session_uid')===active,
            objectSelected:t==='OBJECT'&&o?.select_get?.(),
            previews:r.closed_children?.map(child=>({kind:child.kind,label:child.label,stripType:child.strip_type,count:child.count,
                idType:get(child.target,'id_type'),objectType:get(child.target,'type')})),
            users:params.users?get(o,'users'):null,fields};
    })
};
"#;

#[derive(Clone)]
struct Drag { area: usize, row: u64, revision: u64 }

pub struct Outliner {
    space: Space,
    rename: Option<(u64,String)>,
    page: Option<String>,
    count: usize,
    focus_search: bool,
    value_column: Option<(u64, egui::FontId, f32)>,
}

impl Outliner {
    pub fn new(space: Space) -> Self {Self {space,rename:None,page:None,count:0,focus_search:false,value_column:None}}
}

impl Editor for Outliner {
    fn space(&self) -> Space {self.space}

    fn focus_filter(&mut self) -> bool {self.focus_search=true;true}

    fn body(&mut self,ui: &mut Ui,cx: &mut Cx<'_>) {
        let area=cx.area;
        if std::mem::take(&mut self.focus_search){
            // The header's filter field takes the focus when it draws next.
            ui.data_mut(|data|data.insert_temp(egui::Id::new(("studio.focus-filter",area)),true));
        }
        let Some(state)=state(cx) else {return;};
        let columns: Vec<_>=COLUMNS.iter().zip(state["columns"].as_array().into_iter().flatten())
            .filter_map(|(col,on)|(on==true).then_some(*col)).collect();
        let revision=cx.client.revision();
        let h=crate::theme::UNIT;
        let data_api=state["display"]=="DATA_API";
        let font=egui::TextStyle::Body.resolve(ui.style());
        let key=format!("outliner:rows:{area}");
        let owner=fields::space(area);
        let indent=state["indent"].as_f64().unwrap_or(0.) as f32*h;
        if ui.rect_contains_pointer(ui.max_rect())&&ui.input(|i|i.pointer.button_clicked(egui::PointerButton::Extra1)) {
            cx.client.op("outliner.show_active",json!({}),area);
        }
        ui.spacing_mut().item_spacing.y=0.;
        ScrollArea::vertical().id_salt(("outliner",area)).show_viewport(ui,|ui,view| {
            let clip=ui.clip_rect();
            let origin=ui.max_rect().left_top();
            let offset=2.;
            let top=((view.top()-offset)/h).floor().max(0.) as usize;
            let bottom=((view.bottom()-offset)/h).ceil().max(0.) as usize;
            let stripe=Color32::from_white_alpha(4);
            for i in (top..bottom).filter(|i|i%2==1) {
                let y=origin.y+offset+i as f32*h;
                ui.painter().rect_filled(Rect::from_min_max(pos2(clip.left(),y),pos2(clip.right(),y+h)),0.,stripe);
            }
            let keys:Vec<_>=columns.iter().map(|(_,p,_,_)|*p).collect();
            let page=format!("{top}:{bottom}:{keys:?}:{}:{}:{data_api}:{font:?}",state["users"],state["objectMode"]);
            if self.page.as_deref()!=Some(&page) {
                self.page=Some(page.clone());
                cx.client.invalidate(&key);
            }
            let labels=data_api&&self.value_column.as_ref().is_none_or(|(rev,f,_)|*rev!=revision||*f!=font);
            let result=cx.client.panel_query_versioned(&key,ROWS,json!({"area":area,"start":top,"end":bottom,"labels":labels,
                "columns":keys,"users":state["users"],"mode":state["objectMode"],"page":page}),
                crate::client::PanelReadScope::MeshSelectionInvariant);
            let Some((version,Ok(result)))=result else {
                ui.set_min_height(offset+self.count as f32*h);
                ui.spinner();
                return;
            };
            if result["page"]!=page{
                cx.client.invalidate(&key);
                ui.ctx().request_repaint();
                ui.set_min_height(offset+self.count as f32*h);
                ui.spinner();
                return;
            }
            self.count=result["count"].as_u64().unwrap_or_default() as usize;
            ui.set_min_height(offset+self.count as f32*h);
            if self.count==0 {self.rename=None;}
            if labels&&version==revision&&let Some(labels)=result["labels"].as_array() {
                let width=labels.iter().filter_map(|row|{
                    let label=row[0].as_str()?;
                    let depth=row[1].as_u64()? as f32;
                    let icon=if row[2]==true{h+2.}else{0.};
                    Some((depth+1.)*h+icon+ui.painter().layout_no_wrap(label.to_owned(),font.clone(),Color32::WHITE).rect.width())
                }).fold(0.,f32::max);
                self.value_column=Some((version,font,(15.*h).max(width+2.5*h)));
            }
            let rows=result["rows"].as_array().cloned().unwrap_or_default();
            let values=data_api.then(|| {
                let x=origin.x+2.+self.value_column.as_ref().map_or(15.*h,|(_,_,x)|*x);
                let line=Stroke::new(1.,Color32::from_black_alpha(52));
                for x in [x,x+7.5*h] {
                    ui.painter().line_segment([pos2(x,clip.top()),pos2(x,clip.bottom())],line);
                }
                x
            });
            let mut trace=version==revision&&crate::redraw_trace::enabled("outliner");
            for (i,row) in rows.iter().enumerate() {
                let y=origin.y+offset+(top+i) as f32*h;
                let rect=Rect::from_min_max(pos2(origin.x,y),pos2(clip.right(),y+h));
                let mut row_ui=ui.new_child(UiBuilder::new().id_salt(("row",row["index"].as_u64()))
                    .max_rect(rect).layout(Layout::left_to_right(Align::Center)));
                row_ui.set_clip_rect(clip.intersect(rect));
                if version!=revision {row_ui.disable();}
                self.draw_row(&mut row_ui,cx,&owner,row,&columns,version,rect,indent,values);
                if trace&&row["idType"]=="OBJECT"&&clip.intersects(rect) {
                    crate::redraw_trace::drawn(&row_ui,"outliner",area,fields::text(row,"label"));
                    trace=false;
                }
            }
        });
    }
}

impl Outliner {
    fn draw_row(&mut self,ui: &mut Ui,cx: &mut Cx<'_>,owner: &str,row: &Value,columns: &[Restriction],revision: u64,rect: Rect,indent: f32,values: Option<f32>) {
        let Some(index)=row["index"].as_u64() else {return;};
        let area=cx.area;
        let row_path=format!("{owner}.studio_outliner_rows[{index}]");
        let label=fields::text(row,"label");
        let current=revision==cx.client.revision();
        if current&&row["renaming"]!=true&&self.rename.as_ref().is_some_and(|(active,_)|*active==index){self.rename=None;}
        let unit=crate::theme::UNIT;
        let depth=row["depth"].as_u64().unwrap_or_default();
        let row_end=values.unwrap_or(rect.right()-unit*columns.len() as f32-4.).min(rect.right()).max(rect.left());
        if let Some(x)=values && x<rect.right() && let Some(field)=row["field"].as_object() {
            let value_rect=Rect::from_min_max(pos2(x+1.,rect.top()),pos2(x+unit*7.5-1.,rect.bottom()-1.));
            let mut value_ui=ui.new_child(UiBuilder::new().id_salt("value").max_rect(value_rect).layout(Layout::left_to_right(Align::Center)));
            value_ui.set_clip_rect(ui.clip_rect().intersect(value_rect));
            value_ui.spacing_mut().interact_size.y=value_rect.height();
            let identifier=field["identifier"].as_str().unwrap_or_default();
            if field["pointer"]==true {
                value_ui.add_enabled(false,egui::Button::new(field["name"].as_str().unwrap_or_default()));
            } else {
                let value_owner=if field["defined"]==true {format!("{row_path}.target")}else{"D".into()};
                property(&mut value_ui,cx,&value_owner,identifier,Options{
                    label:Some(""),index:field["element"].as_u64().map(|v|v as usize),..Options::default()
                });
            }
        }
        let x=rect.left()+2.+indent+depth as f32*unit;
        let branch=Color32::from_white_alpha(39);
        if depth>1 {
            let bx=x-unit/2.;
            ui.painter().line_segment([pos2(bx,rect.top()),pos2(bx,rect.bottom())],Stroke::new(1.,branch));
        }
        let arrow=Rect::from_min_size(pos2(x,rect.top()),vec2(unit,unit));
        let item=Rect::from_min_max(pos2((x+unit).min(row_end),rect.top()),pos2(row_end,rect.bottom()));
        if row["children"]==true && row["kind"]!=40 && arrow.right()<=row_end {
            let closed=row["closed"]==true;
            let icon=if closed {"RIGHTARROW"}else{"DOWNARROW_HLT"};
            if let Some(image)=icons::image(ui,icon){image.paint_at(ui,Rect::from_center_size(arrow.center(),vec2(16.,16.)));}
            if ui.interact(arrow,ui.id().with("open"),Sense::click()).clicked() {
                row_op(cx,"outliner.item_openclose",json!({"all":ui.input(|i|i.modifiers.shift)}),json!({"target_row":index}));
            }
        }
        {
            let mut content=ui.new_child(UiBuilder::new().id_salt("content").max_rect(item).layout(Layout::left_to_right(Align::Center)));
            content.set_clip_rect(ui.clip_rect().intersect(item));
            content.spacing_mut().item_spacing.x=0.;
            let ui=&mut content;
            if current&&row["renaming"]==true && let Some(name)=row["name"].as_str() {
                if self.rename.as_ref().is_none_or(|(active,_)|*active!=index){self.rename=Some((index,name.to_owned()));}
                let (_,input)=self.rename.as_mut().unwrap();
                let input_id=ui.id().with("rename");
                let r=ui.add(egui::TextEdit::singleline(input).id(input_id));
                if ui.input(|i|i.key_pressed(egui::Key::Escape)) {
                    row_op(cx,"outliner.item_rename",json!({"use_active":false}),json!({"target_row":index,"cancel":true}));
                }else if ui.input(|i|i.key_pressed(egui::Key::Enter))||r.lost_focus() {
                    row_op(cx,"outliner.item_rename",json!({"use_active":false}),json!({"target_row":index,"text":input.as_str()}));
                }else if !r.has_focus(){r.request_focus();}
            }else{
                let response=ui.interact(item,ui.id().with("item"),Sense::click_and_drag());
                if row["selected"]==true || response.hovered() {
                    let fill=if row["selected"]==true{ui.visuals().selection.bg_fill}else{Color32::from_white_alpha(14)};
                    ui.painter().rect_filled(item,0.,fill);
                }
                let icon=row_icon(row);
                if row["activeObject"]==true {
                    ui.painter().rect_filled(Rect::from_center_size(pos2(item.left()+unit/2.,item.center().y),vec2(unit-2.,unit-2.)),5.,Color32::from_white_alpha(30));
                }
                let start=item.left()+if let Some(image)=icons::image(ui,icon){
                    image.paint_at(ui,Rect::from_center_size(pos2(item.left()+unit/2.,item.center().y),vec2(16.,16.)));
                    unit+4.
                }else{2.};
                let ink=if row["objectSelected"]==true {
                    if row["activeObject"]==true{Color32::from_rgb(255,166,64)}else{Color32::from_rgb(238,128,48)}
                }else{ui.visuals().text_color()};
                let font=egui::TextStyle::Body.resolve(ui.style());
                let name=ui.painter().text(pos2(start,item.center().y),Align2::LEFT_CENTER,label,font,ink);
                let mut previews_x=name.right()+unit-4.;
                if row["kind"]!=0||row["idType"]!="SCENE" {
                    for preview in row["previews"].as_array().into_iter().flatten() {
                        if previews_x+unit>row_end {break;}
                        if let Some(image)=icons::image(ui,row_icon(preview)){
                            let rect=Rect::from_min_size(pos2(previews_x,item.top()),vec2(unit,unit));
                            image.paint_at(ui,rect.shrink(2.));
                            if let Some(count)=preview["count"].as_u64().filter(|&count|count>1) {
                                ui.painter().text(rect.right_bottom()-vec2(1.,1.),Align2::RIGHT_BOTTOM,count.to_string(),
                                    egui::FontId::proportional(9.),ui.visuals().text_color());
                            }
                            ui.interact(rect,ui.id().with(("preview",previews_x.to_bits())),Sense::hover())
                                .on_hover_text(fields::text(preview,"label"));
                            previews_x+=unit;
                        }
                    }
                }
                ui.add_space((previews_x-item.left()).min(item.width()));
                if response.clicked(){
                    let mods=ui.input(|i|i.modifiers);
                    row_op(cx,"outliner.item_activate",json!({"extend":mods.command,"extend_range":mods.shift,"recurse":false}),json!({"target_row":index}));
                }
                if response.double_clicked()&&row["name"].is_string(){
                    self.rename=None;
                    row_op(cx,"outliner.item_rename",json!({"use_active":false}),json!({"target_row":index}));
                }
                response.context_menu(|ui| {
                    if row["name"].is_string() {
                        if ui.button("Rename").clicked() {
                            self.rename=None;
                            row_op(cx,"outliner.item_rename",json!({"use_active":false}),json!({"target_row":index}));
                            ui.close();
                        }
                    }
                    if ui.button("Expand One Level").clicked(){cx.client.op("outliner.show_one_level",json!({"open":true}),area);ui.close();}
                    if ui.button("Collapse One Level").clicked(){cx.client.op("outliner.show_one_level",json!({"open":false}),area);ui.close();}
                });
                response.dnd_set_drag_payload(Drag {area,row:index,revision});
                if let Some(payload)=response.dnd_release_payload::<Drag>().filter(|p|p.area==area&&p.row!=index&&p.revision==revision){
                    let rect=response.rect;
                    let y=ui.input(|i|i.pointer.interact_pos()).map_or(rect.center().y,|p|p.y);
                    let placement=if y<rect.top()+rect.height()*0.25 {"BEFORE"}else if y>rect.bottom()-rect.height()*0.25 {"AFTER"}else{"INTO"};
                    let mods=ui.input(|i|i.modifiers);
                    row_op(cx,"outliner.item_drag_drop",json!({}),json!({"source_row":payload.row,"target_row":index,
                        "placement":placement,"shift":mods.shift,"ctrl":mods.ctrl,"alt":mods.alt}));
                }
            }
            if let Some(prop)=row["property"].as_str().filter(|p|p.bytes().all(|b|b.is_ascii_alphanumeric()||b==b'_')) {
                property(ui,cx,&format!("{row_path}.owner"),prop,Options {label:Some(""),..Options::default()});
            }
            if let Some(mode)=row["mode"].as_str().filter(|&mode|mode!="OBJECT"){ui.weak(mode);}
            if let Some(users)=row["users"].as_u64(){ui.weak(users.to_string());}
        }
        let right=Rect::from_min_max(pos2(row_end,rect.top()),rect.max);
            let mut restrictions=ui.new_child(UiBuilder::new().id_salt("restrictions").max_rect(right).layout(Layout::right_to_left(Align::Center)));
            restrictions.set_clip_rect(ui.clip_rect().intersect(right));
            restrictions.spacing_mut().item_spacing.x=0.;
            restrictions.spacing_mut().button_padding.x=0.;
            restrictions.add_space(4.);
            for &(_,prop,title,marks) in columns.iter().rev() {
                    let ui=&mut restrictions;
                    let Some(value)=row["fields"][prop].as_bool() else {ui.add_space(unit);continue;};
                    let layer=matches!(prop,"exclude"|"holdout"|"indirect_only"|"hide_local");
                    let button=egui::Button::new(icons::rich(ui,marks[usize::from(value)],"")).frame_when_inactive(false);
                    if ui.add_sized([unit,unit],button).on_hover_text(title).clicked() {
                        if prop=="hide_local"&&row["layer"]!=true {
                            cx.client.edit(title,&format!("({row_path}.target).hide_set(params.hide)"),json!({"hide":!value}));
                        }else{
                            let member=if layer {"layer"}else if row["collection"]==true{"collection"}else{"target"};
                            cx.client.set(&format!("{row_path}.{member}"),if prop=="hide_local"{"hide_viewport"}else{prop},json!(!value));
                        }
                    }
            }
    }
}
fn row_icon(row: &Value) -> &'static str {
    match row["kind"].as_u64().unwrap_or_default() {
        1 | 2 | 33 => "NLA",
        3 | 4 => "GROUP_VERTEX",
        5 | 6 | 14 => "BONE_DATA",
        7 | 8 => "CONSTRAINT",
        9 | 10 => "MODIFIER",
        13 => "POSE_HLT",
        15 => "ANIM_DATA",
        16 => "DRIVER",
        19 | 20 => "RENDERLAYERS",
        24 | 25 => "BONE_DATA",
        26 => match row["stripType"].as_u64() {
            Some(0) => "FILE_IMAGE",
            Some(1) => "SEQ_STRIP_META",
            Some(2) => "SCENE_DATA",
            Some(3) => "FILE_MOVIE",
            Some(4) => "SOUND",
            Some(6) => "TRACKER",
            Some(7) => "MOD_MASK",
            Some(8 | 13 | 16 | 25) => "ARROW_LEFTRIGHT",
            Some(28 | 31) => "COLOR",
            Some(41) => "FONT_DATA",
            Some(9..=12 | 14 | 26 | 29 | 30 | 40 | 42) => "SHADERFX",
            _ => "DOT",
        },
        27 => "LIBRARY_DATA_DIRECT",
        28 => "SEQ_STRIP_DUPLICATE",
        29 => "PARTICLES",
        30 if row["label"]=="Blend-File Data" => "BLENDER",
        31 | 32 | 36 | 47 => "",
        37 | 48 => "GREASEPENCIL",
        38..=40 => "OUTLINER_COLLECTION",
        41 => "OBJECT_DATA",
        42 | 43 => "SHADERFX",
        45 | 46 => "LIBRARY_DATA_OVERRIDE",
        49 => "NODETREE",
        50 => "ACTION",
        51 | 52 => "SHAPEKEY_DATA",
        _ => match fields::text(row,"idType") {
            "OBJECT"=>match fields::text(row,"objectType") {
                "CAMERA"=>"OUTLINER_OB_CAMERA","LIGHT"=>"OUTLINER_OB_LIGHT","MESH"=>"OUTLINER_OB_MESH",
                "CURVE"=>"OUTLINER_OB_CURVE","ARMATURE"=>"OUTLINER_OB_ARMATURE","EMPTY"=>"OUTLINER_OB_EMPTY",
                "CURVES"=>"OUTLINER_OB_CURVES","GREASEPENCIL"=>"OUTLINER_OB_GREASE_PENCIL","VOLUME"=>"OUTLINER_OB_VOLUME",
                "FONT"=>"OUTLINER_OB_FONT","POINTCLOUD"=>"OUTLINER_OB_POINTCLOUD","LATTICE"=>"OUTLINER_OB_LATTICE",
                "META"=>"OUTLINER_OB_META","SURFACE"=>"OUTLINER_OB_SURFACE","SPEAKER"=>"OUTLINER_OB_SPEAKER",
                "LIGHT_PROBE"=>"OUTLINER_OB_LIGHTPROBE",_=>"OBJECT_DATA",
            },
            "SCENE"=>"SCENE_DATA","COLLECTION"=>"OUTLINER_COLLECTION","MESH"=>"OUTLINER_DATA_MESH","CAMERA"=>"OUTLINER_DATA_CAMERA",
            "LIGHT"=>match fields::text(row,"objectType") {
                "POINT"=>"LIGHT_POINT","SUN"=>"LIGHT_SUN","SPOT"=>"LIGHT_SPOT","AREA"=>"LIGHT_AREA",_=>"OUTLINER_DATA_LIGHT",
            },
            "MATERIAL"=>"MATERIAL_DATA","WORLD"=>"WORLD_DATA","ACTION"=>"ACTION","IMAGE"=>"IMAGE_DATA",
            "ARMATURE"=>"OUTLINER_DATA_ARMATURE","CURVE"=>"OUTLINER_DATA_CURVE","CURVES"=>"OUTLINER_DATA_CURVES","LATTICE"=>"OUTLINER_DATA_LATTICE",
            "GREASEPENCIL"=>"GREASEPENCIL","TEXT"=>"TEXT","LIBRARY"=>"LIBRARY_DATA_DIRECT",
            "NODETREE"=>"NODETREE","SOUND"=>"OUTLINER_DATA_SPEAKER","VOLUME"=>"OUTLINER_DATA_VOLUME","TEXTURE"=>"TEXTURE_DATA",
            "LINESTYLE"=>"LINE_DATA","PALETTE"=>"COLOR","WORKSPACE" | "SCREEN"=>"WORKSPACE",
            _=>"",
        },
    }
}

fn state(cx: &mut Cx<'_>) -> Option<Value> {
    let area=cx.area;
    cx.client.panel_query(&format!("outliner:state:{area}"),STATE_QUERY,json!({"area":area,"columns":COLUMNS.iter().map(|c|c.0).collect::<Vec<_>>() }),
        crate::client::PanelReadScope::MeshSelectionInvariant).and_then(|r|r.as_ref().ok()).cloned()
}

fn row_op(cx: &mut Cx<'_>,id: &str,args: Value,event: Value) {
    cx.client.op_in(id,args,OpContext {area:cx.area,region:"WINDOW",exec:"INVOKE_DEFAULT",members:json!({"event":event})});
}
