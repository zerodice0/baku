use crate::editor::Space;
use egui::{Color32, CornerRadius, FontId, Frame, Margin, Stroke, TextStyle, Vec2, style::WidgetVisuals};
use serde_json::Value;
use std::{collections::{HashMap,HashSet},sync::Arc};

// Blender release/datafiles/userdef/userdef_default_theme.c, Default theme.
pub(crate) const TOP:Color32=Color32::from_gray(0x18);
pub(crate) const TAB:Color32=Color32::from_gray(0x1d);
pub(crate) const HEADER:Color32=Color32::from_gray(0x30);
pub(crate) const EDGE:Color32=Color32::from_gray(0x18);
pub(crate) const HOVER:Color32=Color32::from_gray(0x3d);
pub(crate) const SELECTED:Color32=Color32::from_rgb(0x47,0x72,0xb3);
pub(crate) const FOREGROUND:Color32=Color32::from_gray(0xe6);
pub(crate) const SUBDUED:Color32=Color32::from_gray(0x98);
pub(crate) const UNIT:f32=20.0;
pub(crate) const SIDEBAR_WIDTH:f32=280.0;
pub(crate) const COMPACT_PANEL_WIDTH:f32=160.0;
pub(crate) const PANEL_HEADER_HEIGHT:f32=25.0;
pub(crate) const PANEL_HEADER:Color32=Color32::from_gray(0x3d);
pub(crate) const PANEL_BODY:Color32=Color32::from_gray(0x3d);
pub(crate) const PANEL_SUB_BODY:Color32=Color32::from_black_alpha(0x1f);
pub(crate) const PANEL_OUTLINE:Color32=Color32::from_gray(0x4a);
pub(crate) const BOX:Color32=Color32::from_black_alpha(0x22);
pub(crate) const HEADER_HEIGHT:f32=26.0;

pub(crate) fn background(space:Space)->Color32 {
    Color32::from_gray(match space {
        Space::View3d=>0x3d,Space::Outliner|Space::AssetBrowser|Space::Spreadsheet|Space::FileBrowser=>0x28,
        Space::Node=>0x1a,Space::Sequence=>0x18,Space::Text=>0x23,Space::Console|Space::Info=>0x1d,
        _=>0x30,
    })
}

pub(crate) fn region_header(space: Space) -> Color32 {
    match space {
        Space::Outliner => Color32::from_gray(0x28),
        Space::Node => Color32::from_gray(0x1a),
        _ => HEADER,
    }
}

pub(crate) struct Appearance {
    pub top:Color32,
    pub status:Color32,
    pub status_text:Color32,
    pub header:Color32,
    pub panel:Color32,
    pub border:Color32,
    pub area_border_width:f32,
    pub line_width_adjustment:i32,
    text:Color32,
    selected:Color32,
    selected_text:Color32,
    option_selected:Color32,
    button:Color32,
    outline:Color32,
    menu:Color32,
    scale:f32,
    pub pie_radius:f32,
    translate_interface:bool,
    editors:HashMap<Space,Color32>,
    addons:HashSet<String>,
}

impl Default for Appearance {
    fn default()->Self{
        Self{top:TOP,status:TOP,status_text:Color32::from_gray(0x83),header:HEADER,panel:TAB,border:EDGE,area_border_width:2.0,line_width_adjustment:0,text:FOREGROUND,selected:SELECTED,
            selected_text:Color32::WHITE,option_selected:Color32::from_rgb(0x47,0x72,0xb3),
            button:Color32::from_gray(0x54),outline:HOVER,menu:TOP,
            scale:1.0,pie_radius:100.0,translate_interface:true,editors:HashMap::new(),addons:HashSet::new()}
    }
}

impl Appearance {
    pub fn read(data:&Value)->Self {
        let mut theme=Self::default();
        let color=|value:&Value|{
            let channels=value.as_array()?;
            let byte=|i:usize|u8::try_from(channels.get(i)?.as_u64()?).ok();
            Some(Color32::from_rgb(byte(0)?,byte(1)?,byte(2)?))
        };
        theme.area_border_width=data["border_width"].as_f64().unwrap_or(2.0) as f32;
        theme.line_width_adjustment=data["ui_line_width"].as_i64().unwrap_or(0) as i32;
        let colors=&data["colors"];
        for (key,current) in [
            ("top",&mut theme.top),("status",&mut theme.status),("status_text",&mut theme.status_text),
            ("header",&mut theme.header),("panel",&mut theme.panel),
            ("border",&mut theme.border),("text",&mut theme.text),("selected",&mut theme.selected),
            ("selected_text",&mut theme.selected_text),("option_selected",&mut theme.option_selected),
            ("button",&mut theme.button),("outline",&mut theme.outline),("menu",&mut theme.menu),
        ] {
            if let Some(value)=color(&colors[key]){*current=value;}
        }
        let editors=&data["editors"];
        for (name,space) in [
            ("View3d",Space::View3d),("Image",Space::Image),("Uv",Space::Uv),("Node",Space::Node),
            ("Sequence",Space::Sequence),("Clip",Space::Clip),("DopeSheet",Space::DopeSheet),("Graph",Space::Graph),
            ("Nla",Space::Nla),("Text",Space::Text),("Console",Space::Console),("Info",Space::Info),
            ("Outliner",Space::Outliner),("Properties",Space::Properties),("FileBrowser",Space::FileBrowser),
            ("AssetBrowser",Space::AssetBrowser),("Spreadsheet",Space::Spreadsheet),("Preferences",Space::Preferences),
        ] {
            if let Some(value)=color(&editors[name]){theme.editors.insert(space,value);}
        }
        theme.scale=data["scale"].as_f64().filter(|n|n.is_finite()&&*n>0.0).map_or(1.0,|n|n.clamp(0.25,4.0) as f32);
        theme.pie_radius=data["pie_radius"].as_u64().map_or(100.0,|radius|radius as f32);
        theme.translate_interface=data["translate_interface"].as_bool().unwrap_or(true);
        theme.addons=data["addons"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect();
        theme
    }

    pub fn background(&self,space:Space)->Color32 {self.editors.get(&space).copied().unwrap_or_else(||background(space))}

    pub fn install(&self,ctx:&egui::Context){
        ctx.set_zoom_factor(self.scale);
        ctx.global_style_mut(|style|{
            let vis=&mut style.visuals;
            vis.panel_fill=self.header;
            vis.extreme_bg_color=self.panel;
            vis.text_edit_bg_color=Some(self.panel);
            vis.window_fill=self.menu;
            vis.window_stroke=Stroke::new(1.0,self.border);
            vis.override_text_color=Some(self.text);
            vis.weak_text_color=Some(self.text.gamma_multiply(0.68));
            vis.selection.bg_fill=self.selected;
            vis.selection.stroke=Stroke::new(1.0,self.selected_text);
            let outline=Stroke::new(1.0,self.outline);
            vis.widgets.noninteractive=widget(self.header,outline,self.text);
            vis.widgets.inactive=widget(self.button,outline,self.text);
            vis.widgets.hovered=widget(self.selected,outline,self.selected_text);
            vis.widgets.active=widget(self.selected,outline,self.selected_text);
            vis.widgets.open=widget(self.panel,outline,self.text);
        });
        ctx.data_mut(|data|{
            data.insert_temp(egui::Id::new("studio.option_selected"), self.option_selected);
            data.insert_temp(egui::Id::new("studio.ui_line_width"), self.line_width_adjustment);
            data.insert_temp(egui::Id::new("studio.addons"),Arc::new(self.addons.clone()));
            data.insert_temp(egui::Id::new("studio.translate_interface"),self.translate_interface);
        });
    }
}

pub(crate) fn checkbox<'a>(ui: &mut egui::Ui, checked: &'a mut bool, label: impl egui::IntoAtoms<'a>) -> egui::Response {
    ui.scope(|ui| {
        if *checked {
            let color = ui.data(|data| data.get_temp::<Color32>(egui::Id::new("studio.option_selected")))
                .unwrap_or(Color32::from_rgb(0x47,0x72,0xb3));
            ui.visuals_mut().widgets.inactive.bg_fill = color;
        }
        ui.checkbox(checked, label)
    }).inner
}

pub(crate) fn addon_enabled(ctx:&egui::Context,module:&str)->bool {
    ctx.data(|data|data.get_temp::<Arc<HashSet<String>>>(egui::Id::new("studio.addons")))
        .is_none_or(|addons|addons.contains(module))
}

pub(crate) struct Translations {messages:HashMap<String,String>}

impl Translations {
    fn id()->egui::Id {egui::Id::new("studio.translations")}
    pub fn install(ctx:&egui::Context,data:&Value){
        #[cfg(target_os="linux")]
        install_locale_font(ctx,data["locale"].as_str().unwrap_or(""));
        let messages=data["messages"].as_object().into_iter().flatten()
            .filter_map(|(key,value)|Some((key.clone(),value.as_str()?.to_owned()))).collect();
        ctx.data_mut(|data|data.insert_temp(Self::id(),Arc::new(Self{messages})));
    }
    pub fn get(ctx:&egui::Context)->Option<Arc<Self>> {
        ctx.data(|data|if data.get_temp::<bool>(egui::Id::new("studio.translate_interface"))==Some(false){None}
            else{data.get_temp(Self::id())})
    }
    pub fn message<'a>(&'a self,context:&str,msgid:&'a str)->&'a str {
        if !context.is_empty()&&context!="*"&&let Some(value)=self.messages.get(&format!("{context}\u{4}{msgid}")){
            return value;
        }
        self.messages.get(msgid).map_or(msgid,String::as_str)
    }
}

#[cfg(target_os="linux")]
fn install_locale_font(ctx:&egui::Context,locale:&str){
    let language=locale.split(['_','-','.']).next().unwrap_or("");
    let language=match language{
        "ja"=>"ja","ko"=>"ko",
        "zh" if locale.contains("TW")||locale.contains("HK")||locale.contains("Hant")=>"zh-tw",
        "zh"=>"zh-cn",
        _=>"",
    };
    let id=egui::Id::new("studio.font_language");
    let previous=ctx.data_mut(|data|{
        let previous=data.get_temp::<&'static str>(id).unwrap_or("");
        data.insert_temp(id,language);
        previous
    });
    if previous==language{return;}
    let mut fonts=blender_fonts();
    if !language.is_empty()
        && let Ok(output)=std::process::Command::new("fc-match")
            .args(["-f","%{file}\n%{index}","--",&format!("sans-serif:lang={language}")]).output()
        && output.status.success()
        && let Ok(result)=std::str::from_utf8(&output.stdout)
        && let Some((file,index))=result.split_once('\n')
        && let Ok(bytes)=std::fs::read(file)
    {
        let mut font=egui::FontData::from_owned(bytes);
        font.index=index.parse::<u32>().unwrap_or(0)&0xffff;
        fonts.font_data.insert("studio.locale".into(),Arc::new(font));
        for family in [egui::FontFamily::Proportional,egui::FontFamily::Monospace] {
            fonts.families.entry(family).or_default().push("studio.locale".into());
        }
    }
    ctx.set_fonts(fonts);
}

fn widget(fill:Color32,stroke:Stroke,text:Color32)->WidgetVisuals {
    WidgetVisuals{bg_fill:fill,weak_bg_fill:fill,bg_stroke:stroke,fg_stroke:Stroke::new(1.0,text),
        corner_radius:CornerRadius::same(4),expansion:0.0}
}

fn blender_fonts() -> egui::FontDefinitions {
    let mut fonts = egui::FontDefinitions::default();
    let name = "Blender Inter";
    fonts.font_data.insert(name.into(), Arc::new(egui::FontData::from_static(include_bytes!("blender_ui/Inter.ttf"))));
    fonts.families.entry(egui::FontFamily::Proportional).or_default().insert(0, name.into());
    fonts
}

pub(crate) fn apply(ctx:&egui::Context){
    ctx.set_theme(egui::Theme::Dark);
    ctx.set_fonts(blender_fonts());
    ctx.global_style_mut(|style| {
        use TextStyle::*;
        style.text_styles=[(Small,FontId::proportional(11.0)),(Body,FontId::proportional(11.0)),
            (Button,FontId::proportional(11.0)),(Heading,FontId::proportional(11.0)),
            (Monospace,FontId::monospace(12.0))].into();
        style.spacing.item_spacing=egui::vec2(4.0,2.0);
        style.spacing.interact_size=egui::vec2(0.0,UNIT);
        style.spacing.button_padding=egui::vec2(6.0,2.0);
        style.spacing.window_margin=Margin::same(8);
        style.spacing.menu_margin=Margin::same(4);
        style.animation_time=0.0;
        style.visuals.text_cursor.blink=false;
        style.visuals.panel_fill=HEADER;
        style.visuals.extreme_bg_color=TAB;
        style.visuals.text_edit_bg_color=Some(TAB);
        style.visuals.window_fill=TOP;
        style.visuals.window_stroke=Stroke::new(1.0,Color32::from_gray(0x24));
        style.visuals.window_corner_radius=CornerRadius::same(6);
        style.visuals.menu_corner_radius=CornerRadius::same(4);
        style.visuals.hyperlink_color=Color32::from_rgb(0x85,0xad,0xf0);
        style.visuals.weak_text_color=Some(SUBDUED);
        style.visuals.selection.bg_fill=SELECTED;
        style.visuals.selection.stroke=Stroke::new(1.0,Color32::WHITE);
        let outline=Stroke::new(1.0,HOVER);
        let widgets=&mut style.visuals.widgets;
        widgets.noninteractive=widget(HEADER,outline,FOREGROUND);
        widgets.inactive=widget(Color32::from_gray(0x54),outline,FOREGROUND);
        widgets.hovered=widget(SELECTED,outline,Color32::WHITE);
        widgets.active=widget(SELECTED,outline,Color32::WHITE);
        widgets.open=widget(HOVER,outline,Color32::WHITE);
    });
}

pub(crate) fn bar(fill:Color32)->Frame { Frame::new().fill(fill) }

pub(crate) fn menus(ui:&mut egui::Ui) {
    let style=ui.style_mut();
    style.spacing.item_spacing=Vec2::ZERO;
    style.visuals.widgets.inactive.weak_bg_fill=Color32::TRANSPARENT;
    style.visuals.widgets.inactive.bg_stroke=Stroke::NONE;
}
